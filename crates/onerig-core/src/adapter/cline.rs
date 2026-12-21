//! The Cline CLI (`cline --json --yolo`) as a worker
//! (`docs/designs/cline/design_draft.md`). Every shape here is read from
//! output recorded with 3.0.77 (`tests/fixtures/cline/`, see its README.md).
//! Cline's plan mode still runs commands that write files, so `config.rs`
//! refuses a Cline lane for the planner and the reviewer.

use serde_json::Value;

use super::{
    Adapter, Output, Spawn, classify_error_text, exit_message, first_string, json_lines,
    patch_target, usd_micros,
};
use crate::config::Lane;
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Usage,
};

const NAME: &str = "Cline";

/// The command line of this adapter runs on every 3.x checked (3.0.3 and
/// 3.0.77); 2.x was another program with other flags.
const MIN_MAJOR: u64 = 3;

/// `--json` refuses a run without a prompt argument, even with one on stdin.
/// Cline puts stdin after this line, so the hand-over has no length limit.
const LEAD_IN: &str = "Do the task that follows.";

/// Cline refuses to start in a folder nobody has trusted at its own screen,
/// which a worktree made for a run never is. The second keeps Cline from
/// replacing itself while a job runs.
const JOB_ENV: [(&str, &str); 2] = [
    ("CLINE_TRUST_WORKSPACE", "1"),
    ("CLINE_NO_AUTO_UPDATE", "1"),
];

/// The tool a `--yolo` run must call to end; its `summary` is the answer.
const SUBMIT: &str = "submit_and_exit";

/// Limits as providers word them, and Cline's own two plans. No bare status
/// numbers: a message may hold any number.
const QUOTA_SIGNS: [&str; 10] = [
    "rate limit",
    "rate_limit",
    "too many requests",
    "quota",
    "insufficient credits",
    "insufficient_credits",
    "insufficient balance",
    "usage limit",
    "clinepass limit",
    "free limit reached",
];
const AUTH_SIGNS: [&str; 5] = [
    "unauthorized",
    "incorrect api key",
    "invalid api key",
    "re-authentication",
    "not subscribed",
];

/// Tool input fields that name what a tool worked on, in order of preference.
const TOOL_TARGETS: [&str; 4] = ["path", "command", "cmd", "url"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cline {
    bin: String,
    /// `<provider>/<model>`, as the lane names it.
    model: String,
    effort: Option<&'static str>,
    account: Option<std::path::PathBuf>,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
}

impl Cline {
    pub fn new(lane: &Lane, data_home: &std::path::Path) -> Cline {
        let (bin, model, _, _, account) =
            super::lane_fields(crate::config::HarnessKind::Cline, lane, data_home);
        Cline {
            bin,
            model,
            effort: lane.effort.map(crate::config::Effort::as_str),
            account,
            idle_timeout: lane.idle_timeout,
        }
    }

    fn command(&self, args: Vec<String>) -> Spawn {
        let mut spawn = Spawn {
            program: self.bin.as_str().into(),
            args,
            env_set: JOB_ENV
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
            ..Spawn::default()
        };
        super::add_account_env(
            &mut spawn,
            crate::config::HarnessKind::Cline,
            self.account.as_deref(),
        );
        spawn
    }

    /// Provider, model and thinking level, shared by a job and `/raw`.
    fn model_args(&self, model: &str) -> Vec<String> {
        let mut args = Vec::new();
        if let Some((provider, model)) = split_model(model) {
            args.extend(["-P", provider, "-m", model].map(str::to_string));
        }
        if let Some(effort) = self.effort {
            args.extend(["--thinking", effort].map(str::to_string));
        }
        args
    }

    fn agent_events(&self, event: &Value) -> Vec<HarnessEvent> {
        match event["type"].as_str() {
            Some("iteration_start") if event["iteration"] == 1 => vec![HarnessEvent::Started {
                model: Some(self.model.clone()),
            }],
            Some("content_start") if event["contentType"] == "tool" => tool_events(event),
            // `content_start` streams the same text as deltas; the end has it whole.
            Some("content_end") if event["contentType"] == "text" => text_event(&event["text"]),
            _ => Vec::new(),
        }
    }
}

/// `openrouter/google/gemini-3-pro` to `openrouter` and `google/gemini-3-pro`:
/// a Cline model id may hold slashes, its provider id never does.
pub(crate) fn split_model(model: &str) -> Option<(&str, &str)> {
    model
        .split_once('/')
        .filter(|(provider, id)| !provider.is_empty() && !id.is_empty())
}

fn text_event(text: &Value) -> Vec<HarnessEvent> {
    text.as_str()
        .filter(|text| !text.trim().is_empty())
        .map(|text| HarnessEvent::Text {
            text: text.to_string(),
        })
        .into_iter()
        .collect()
}

/// One tool line per command of a `run_commands` call and one for any other
/// tool. The closing `submit_and_exit` is the answer, not work on the task.
fn tool_events(event: &Value) -> Vec<HarnessEvent> {
    let name = event["toolName"].as_str().unwrap_or("tool");
    let input = &event["input"];
    if name == SUBMIT {
        return text_event(&input["summary"]);
    }
    let details = match input["commands"].as_array() {
        Some(commands) if !commands.is_empty() => commands.iter().map(command_line).collect(),
        _ => vec![tool_detail(input)],
    };
    details
        .into_iter()
        .map(|detail| HarnessEvent::Tool {
            name: name.to_string(),
            detail,
        })
        .collect()
}

/// A command is one shell string, or a program with its argument list.
fn command_line(command: &Value) -> String {
    let words = std::iter::once(&command["command"])
        .chain(command["args"].as_array().into_iter().flatten())
        .filter_map(Value::as_str);
    match command.as_str() {
        Some(line) => line.to_string(),
        None => words.collect::<Vec<_>>().join(" "),
    }
}

/// `read_files` names several files and `search_codebase` several patterns;
/// `apply_patch` carries its file inside the patch.
fn tool_detail(input: &Value) -> String {
    if let Some(files) = input["files"].as_array() {
        return joined(
            files
                .iter()
                .map(|file| file["path"].as_str().or(file.as_str())),
        );
    }
    if let Some(queries) = input["queries"].as_array() {
        return joined(queries.iter().map(Value::as_str));
    }
    match input["input"].as_str().and_then(patch_target) {
        Some(file) => file,
        None => first_string(input, &TOOL_TARGETS),
    }
}

fn joined<'a>(parts: impl Iterator<Item = Option<&'a str>>) -> String {
    parts.flatten().collect::<Vec<_>>().join(", ")
}

/// Cline's `inputTokens` is the whole prompt, cache reads and writes included,
/// but they are priced apart, so they are moved out. A cost of 0 beside real
/// tokens means that Cline has no price for the model, not that it was free.
fn usage_of(result: &Value) -> Option<Usage> {
    let usage = &result["usage"];
    usage.as_object()?;
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let cache_read = count("cacheReadTokens");
    let cache_write = count("cacheWriteTokens");
    Some(Usage {
        input: count("inputTokens").saturating_sub(cache_read.saturating_add(cache_write)),
        output: count("outputTokens"),
        cache_read,
        cache_write,
        cost_micros: usage["totalCost"]
            .as_f64()
            .filter(|cost| *cost > 0.0)
            .and_then(usd_micros),
    })
}

/// The summary of the last `submit_and_exit`, else the run's closing text.
fn answer(result: &Value, lines: &[Value]) -> String {
    lines
        .iter()
        .rev()
        .map(|line| &line["event"])
        .find(|event| event["type"] == "content_start" && event["toolName"] == SUBMIT)
        .and_then(|event| event["input"]["summary"].as_str())
        .or(result["text"].as_str())
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// A failed model call. The texts for a spent allowance go first, because
/// Cline's `auth` class also covers a provider's 403 for one.
fn failed_run(result: &Value, lines: &[Value]) -> Outcome {
    let message = result["text"].as_str().unwrap_or_default().trim();
    let message = if message.is_empty() {
        let reason = result["finishReason"].as_str().unwrap_or("no reason");
        format!("{NAME} stopped: {reason}")
    } else {
        message.to_string()
    };
    let class = lines
        .iter()
        .rev()
        .find_map(|line| line["event"]["errorClass"].as_str());
    if class == Some("context_window_exceeded") {
        return Outcome::failed(FailureKind::ContextOverflow, message);
    }
    match classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message) {
        Outcome::Failed {
            kind: FailureKind::Unknown,
            message,
            ..
        } if class == Some("auth") => Outcome::failed(FailureKind::Auth, message),
        outcome => outcome,
    }
}

/// Why a run ended without a `run_result`: Cline writes its reason to stderr
/// as one JSON line.
fn no_result(output: &Output) -> Outcome {
    let said = output
        .stderr_tail
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["type"] == "error")
        .and_then(|line| line["message"].as_str().map(str::to_string));
    let message =
        said.unwrap_or_else(|| exit_message(&format!("{NAME} printed no result"), output));
    classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message)
}

/// The major version in `3.0.77`; 2.x printed a sentence around its number.
fn major_version(line: &str) -> Option<u64> {
    let (major, rest) = line.trim().split_once('.')?;
    rest.starts_with(|c: char| c.is_ascii_digit())
        .then(|| major.parse().ok())?
}

impl Adapter for Cline {
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        self.idle_timeout
    }

    fn probe_spawns(&self) -> Vec<Spawn> {
        vec![self.command(vec!["--version".to_string()])]
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        let [version] = outputs else {
            return Err(ProbeError::Unsupported(
                "unexpected probe outputs".to_string(),
            ));
        };
        let line = version
            .stdout
            .iter()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        if version.exit_code != Some(0) || major_version(line).is_none_or(|v| v < MIN_MAJOR) {
            return Err(ProbeError::Unsupported(format!(
                "`{} --version` said {line:?}; onerig needs the Cline CLI {MIN_MAJOR}.0 or newer \
                 (npm install -g cline)",
                self.bin
            )));
        }
        Ok(Probe {
            version: line.to_string(),
        })
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        // Cline has no usage command; a spent allowance fails the job.
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        // `--yolo` is Cline's unattended mode: the file and command tools
        // alone, no subagents, and no hub process left behind. A job never
        // resumes: `--id` opens the screen, so no session is ever reported.
        let mut args = vec!["--json".to_string(), "--yolo".to_string()];
        args.extend(self.model_args(&self.model));
        args.push(LEAD_IN.to_string());
        Spawn {
            stdin: Some(job.prompt.clone()),
            ..self.command(args)
        }
    }

    fn interactive(
        &self,
        model: Option<&str>,
        _session: Option<&str>,
        prompt: &str,
    ) -> Option<Spawn> {
        let mut args = self.model_args(model.unwrap_or(&self.model));
        args.extend(["-i", prompt].map(str::to_string));
        Some(self.command(args))
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match value["type"].as_str() {
            Some("agent_event") => self.agent_events(&value["event"]),
            // The `usage` events before it count one model call each.
            Some("run_result") => usage_of(&value)
                .map(HarnessEvent::Usage)
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        let Some(result) = lines.iter().rfind(|line| line["type"] == "run_result") else {
            return no_result(output);
        };
        if result["finishReason"] != "completed" {
            return failed_run(result, &lines);
        }
        if job.schema.is_some() {
            return Outcome::failed(
                FailureKind::Unknown,
                format!("{NAME} is a worker only, so it cannot answer in a schema"),
            );
        }
        Outcome::Done {
            text: answer(result, &lines),
            structured: None,
        }
    }

    fn reports_cost(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, HarnessKind};
    use serde_json::json;
    use std::path::{Path, PathBuf};

    // Recorded with Cline 3.0.77 (`tests/fixtures/cline/README.md`).
    const TASK: &str = include_str!("../../tests/fixtures/cline/task.jsonl");
    const AUTH: &str = include_str!("../../tests/fixtures/cline/auth.jsonl");
    const CREDITS: &str = include_str!("../../tests/fixtures/cline/credits.jsonl");
    const RATE_LIMIT: &str = include_str!("../../tests/fixtures/cline/rate-limit.jsonl");
    const OVERFLOW: &str = include_str!("../../tests/fixtures/cline/overflow.jsonl");
    const STOPPED: &str = include_str!("../../tests/fixtures/cline/stopped.jsonl");
    const UNTRUSTED: &str = include_str!("../../tests/fixtures/cline/untrusted.err");

    /// The `cl` lane of a parsed configuration; `extra` lands in its table.
    fn cline(extra: &str) -> Cline {
        let text = format!(
            "[roles]\nplanner = [\"p\"]\nreviewer = [\"p\"]\nworker = [\"cl\"]\n\
             [lanes.p]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.cl]\nharness = \"cline\"\nmodel = \"openrouter/google/gemini-3-pro\"\n{extra}"
        );
        let config: Config = crate::config::parse(&text, false).expect("a valid configuration");
        assert_eq!(config.lanes["cl"].harness, HarnessKind::Cline);
        Cline::new(&config.lanes["cl"], Path::new("/data"))
    }

    fn job(schema: Option<&'static str>) -> Job {
        Job {
            role: crate::runner::Role::Worker,
            prompt: "the task\nin two lines".to_string(),
            cwd: PathBuf::from("/r"),
            run_dir: PathBuf::from("/r/.onerig/runs/r1"),
            raw_log: PathBuf::from("/r/.onerig/runs/r1/w1.jsonl"),
            schema,
            resume: None,
            persist: false,
            yolo: false,
        }
    }

    fn output(exit_code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            exit_code: Some(exit_code),
            stdout: stdout.lines().map(str::to_string).collect(),
            stderr_tail: stderr.to_string(),
        }
    }

    fn events(stream: &str) -> Vec<HarnessEvent> {
        let cline = cline("");
        stream.lines().flat_map(|line| cline.parse(line)).collect()
    }

    fn tool(name: &str, detail: &str) -> HarnessEvent {
        HarnessEvent::Tool {
            name: name.to_string(),
            detail: detail.to_string(),
        }
    }

    fn tool_call(name: &str, input: Value) -> Vec<HarnessEvent> {
        let line = json!({"type": "agent_event", "event": {
            "type": "content_start", "contentType": "tool", "toolName": name, "input": input,
        }});
        cline("").parse(&line.to_string())
    }

    #[track_caller]
    fn failure(outcome: Outcome) -> (FailureKind, String) {
        match outcome {
            Outcome::Failed { kind, message, .. } => (kind, message),
            Outcome::Done { text, .. } => panic!("expected a failure, got {text:?}"),
        }
    }

    #[test]
    fn a_worker_reads_its_task_on_stdin_after_a_fixed_prompt_argument() {
        let spawn = cline("").spawn(&job(None));

        assert_eq!(spawn.program, PathBuf::from("cline"));
        assert_eq!(
            spawn.args,
            [
                "--json",
                "--yolo",
                "-P",
                "openrouter",
                "-m",
                "google/gemini-3-pro",
                "Do the task that follows.",
            ]
        );
        assert_eq!(spawn.stdin.as_deref(), Some("the task\nin two lines"));
        assert_eq!(
            spawn.env_set,
            [
                ("CLINE_TRUST_WORKSPACE".to_string(), "1".to_string()),
                ("CLINE_NO_AUTO_UPDATE".to_string(), "1".to_string()),
            ]
        );
        assert!(spawn.env_remove.is_empty());
        assert!(spawn.dirs.is_empty());
        assert!(spawn.files.is_empty());
    }

    #[test]
    fn effort_and_account_reach_the_command() {
        let cline = cline("bin = \"/opt/cline\"\neffort = \"xhigh\"\naccount = \"work\"\n");
        let spawn = cline.spawn(&job(None));

        assert_eq!(spawn.program, PathBuf::from("/opt/cline"));
        assert_eq!(
            &spawn.args[6..],
            ["--thinking", "xhigh", "Do the task that follows."]
        );
        let home = crate::config::account_home(Path::new("/data"), HarnessKind::Cline, "work");
        assert!(
            spawn
                .env_set
                .contains(&("CLINE_DATA_DIR".to_string(), home.display().to_string()))
        );
        assert!(spawn.env_remove.contains(&"OPENROUTER_API_KEY".to_string()));
        assert_eq!(spawn.dirs, [home]);
    }

    #[test]
    fn a_session_id_is_never_reported_because_a_job_cannot_resume() {
        assert!(
            !events(TASK)
                .iter()
                .any(|event| matches!(event, HarnessEvent::Session { .. }))
        );

        let mut resumed = job(None);
        resumed.resume = Some("1797889140634_fi4lx".to_string());
        assert_eq!(cline("").spawn(&resumed), cline("").spawn(&job(None)));
    }

    #[test]
    fn interactive_opens_the_screen_with_the_first_message() {
        let cline = cline("effort = \"low\"\n");

        let own = cline.interactive(None, Some("s1"), "hello").unwrap();
        assert_eq!(
            own.args,
            [
                "-P",
                "openrouter",
                "-m",
                "google/gemini-3-pro",
                "--thinking",
                "low",
                "-i",
                "hello",
            ]
        );
        assert_eq!(own.stdin, None);

        let other = cline
            .interactive(Some("deepseek/deepseek-flash"), None, "hello")
            .unwrap();
        assert_eq!(&other.args[..4], ["-P", "deepseek", "-m", "deepseek-flash"]);
    }

    #[test]
    fn a_model_splits_at_its_first_slash_and_needs_both_halves() {
        assert_eq!(split_model("a/b/c"), Some(("a", "b/c")));
        assert_eq!(split_model("a/b"), Some(("a", "b")));
        for text in ["a", "/b", "a/", ""] {
            assert_eq!(split_model(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_captured_task_yields_its_text_tools_answer_and_usage() {
        assert_eq!(
            events(TASK),
            [
                HarnessEvent::Started {
                    model: Some("openrouter/google/gemini-3-pro".to_string()),
                },
                HarnessEvent::Text {
                    text: "I will read the file first.".to_string(),
                },
                tool("read_files", "/work/calc.py"),
                tool("editor", "/work/calc.py"),
                tool(
                    "run_commands",
                    "python3 -c 'import calc; print(calc.subtract(3, 1))'",
                ),
                HarnessEvent::Text {
                    text: "Added subtract to calc.py and checked it returns 2.".to_string(),
                },
                // 4,006 input tokens, 1,600 of them cache reads; the endpoint
                // has no price, and Cline then says 0.
                HarnessEvent::Usage(Usage {
                    input: 2_406,
                    output: 80,
                    cache_read: 1_600,
                    cache_write: 0,
                    cost_micros: None,
                }),
            ]
        );
    }

    #[test]
    fn a_priced_run_reports_its_cost_and_moves_cache_writes_out_of_the_input() {
        let line = json!({"type": "run_result", "usage": {
            "inputTokens": 100, "outputTokens": 5, "cacheReadTokens": 60,
            "cacheWriteTokens": 30, "totalCost": 0.0125,
        }});

        assert_eq!(
            cline("").parse(&line.to_string()),
            [HarnessEvent::Usage(Usage {
                input: 10,
                output: 5,
                cache_read: 60,
                cache_write: 30,
                cost_micros: Some(12_500),
            })]
        );
        assert_eq!(
            cline("").parse(r#"{"type":"run_result","usage":{"inputTokens":7}}"#),
            [HarnessEvent::Usage(Usage {
                input: 7,
                ..Usage::default()
            })]
        );
        assert!(cline("").parse(r#"{"type":"run_result"}"#).is_empty());
        assert!(cline("").reports_cost());
    }

    #[test]
    fn each_command_is_a_tool_line_of_its_own() {
        assert_eq!(
            tool_call(
                "run_commands",
                json!({"commands": ["ls -la", {"command": "cargo", "args": ["test", "-q"]}]}),
            ),
            [
                tool("run_commands", "ls -la"),
                tool("run_commands", "cargo test -q"),
            ]
        );
        assert_eq!(
            tool_call("run_commands", json!({"command": "pwd"})),
            [tool("run_commands", "pwd")]
        );
        assert_eq!(
            tool_call("run_commands", json!({"commands": []})),
            [tool("run_commands", "")]
        );
    }

    #[test]
    fn a_tool_line_names_its_files_patterns_or_patched_file() {
        for (name, input, detail) in [
            (
                "read_files",
                json!({"files": [{"path": "/w/a.rs", "start_line": 1}, "/w/b.rs"]}),
                "/w/a.rs, /w/b.rs",
            ),
            (
                "search_codebase",
                json!({"queries": ["fn main", "todo"]}),
                "fn main, todo",
            ),
            (
                "apply_patch",
                json!({"input": "*** Begin Patch\n*** Update File: /w/c.rs\n@@\n*** End Patch"}),
                "/w/c.rs",
            ),
            ("other", json!({"input": "plain"}), ""),
            ("other", json!({"url": "https://x"}), "https://x"),
        ] {
            assert_eq!(tool_call(name, input), [tool(name, detail)], "{detail}");
        }
    }

    #[test]
    fn deltas_reasoning_later_turns_and_unknown_lines_say_nothing() {
        for line in [
            "not json",
            r#"{"type":"hook_event"}"#,
            r#"{"type":"agent_event","event":{"type":"iteration_start","iteration":2}}"#,
            r#"{"type":"agent_event","event":{"type":"content_start","contentType":"text","text":"a"}}"#,
            r#"{"type":"agent_event","event":{"type":"content_end","contentType":"reasoning","text":"a"}}"#,
            r#"{"type":"agent_event","event":{"type":"content_end","contentType":"text","text":" "}}"#,
            r#"{"type":"agent_event","event":{"type":"content_end","contentType":"tool","toolName":"editor"}}"#,
            r#"{"type":"agent_event","event":{"type":"usage","inputTokens":5}}"#,
        ] {
            assert!(cline("").parse(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn a_finished_run_answers_with_its_submitted_summary() {
        let outcome = cline("").outcome(&job(None), &output(0, TASK, ""));

        assert_eq!(
            outcome,
            Outcome::Done {
                text: "Added subtract to calc.py and checked it returns 2.".to_string(),
                structured: None,
            }
        );

        let plain = r#"{"type":"run_result","finishReason":"completed","text":" All good. "}"#;
        assert_eq!(
            cline("").outcome(&job(None), &output(0, plain, "")),
            Outcome::Done {
                text: "All good.".to_string(),
                structured: None,
            }
        );
    }

    #[test]
    fn a_schema_job_is_refused_rather_than_answered_in_prose() {
        let (kind, message) = failure(cline("").outcome(&job(Some("{}")), &output(0, TASK, "")));

        assert_eq!(kind, FailureKind::Unknown);
        assert!(message.contains("worker only"), "{message}");
    }

    #[test]
    fn the_captured_failures_are_told_apart() {
        for (stream, kind, text) in [
            (AUTH, FailureKind::Auth, "Incorrect API key"),
            (CREDITS, FailureKind::Quota, "Insufficient credits"),
            (RATE_LIMIT, FailureKind::Quota, "Rate limit reached"),
            (OVERFLOW, FailureKind::ContextOverflow, "context window"),
        ] {
            let (found, message) = failure(cline("").outcome(&job(None), &output(1, stream, "")));

            assert_eq!(found, kind, "{message}");
            assert!(message.contains(text), "{message}");
        }
    }

    #[test]
    fn a_run_stopped_from_outside_is_no_answer() {
        let stopped = Output {
            exit_code: None, // ended by the signal
            ..output(0, STOPPED, "")
        };
        let (kind, message) = failure(cline("").outcome(&job(None), &stopped));

        assert_eq!(kind, FailureKind::Unknown);
        assert_eq!(message, "Starting something long.");

        let silent = r#"{"type":"run_result","finishReason":"mistake_limit","text":""}"#;
        let (_, message) = failure(cline("").outcome(&job(None), &output(1, silent, "")));
        assert_eq!(message, "Cline stopped: mistake_limit");
    }

    /// A failed run with this error class and message.
    fn failed(class: &str, message: &str) -> (FailureKind, String) {
        let stream = [
            json!({"type": "agent_event", "event": {"type": "error", "errorClass": class}}),
            json!({"type": "run_result", "finishReason": "error", "text": message}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        failure(cline("").outcome(&job(None), &output(1, &stream, "")))
    }

    #[test]
    fn a_spent_allowance_wins_over_the_auth_class_and_the_class_over_no_sign() {
        let limit = "You have reached your weekly ClinePass limit. Please try again later.";

        assert_eq!(failed("auth", limit).0, FailureKind::Quota);
        assert_eq!(failed("auth", "Forbidden").0, FailureKind::Auth);
        assert_eq!(failed("unknown", "Forbidden").0, FailureKind::Unknown);
        assert_eq!(
            failed("unknown", "Invalid API key given").0,
            FailureKind::Auth
        );
    }

    #[test]
    fn a_run_without_a_result_says_what_cline_wrote_to_stderr() {
        let (kind, message) = failure(cline("").outcome(&job(None), &output(1, "", UNTRUSTED)));

        assert_eq!(kind, FailureKind::Unknown);
        assert!(
            message.starts_with("/work is not a trusted folder."),
            "{message}"
        );

        let (_, message) =
            failure(cline("").outcome(&job(None), &output(127, "", "cline: not found")));
        assert_eq!(
            message,
            "Cline printed no result (exit code 127): cline: not found"
        );
    }

    #[test]
    fn the_probe_wants_cline_3_or_newer() {
        let cline = cline("");
        assert_eq!(cline.probe_spawns()[0].args, ["--version"]);

        let probe = |code: i32, text: &str| cline.probe_result(&[output(code, text, "")]);
        assert_eq!(probe(0, "3.0.77").unwrap().version, "3.0.77");
        assert_eq!(probe(0, "\n4.1.0\n").unwrap().version, "4.1.0");
        for (code, text) in [
            (0, "2.18.0"),
            (0, "Cline CLI version: 2.16.0"),
            (0, "3."),
            (0, ""),
            (1, "3.0.77"),
        ] {
            let error = probe(code, text).unwrap_err().to_string();
            assert!(error.contains("needs the Cline CLI 3.0"), "{error}");
        }
        assert!(cline.probe_result(&[]).is_err());
    }

    #[test]
    fn there_is_no_quota_command() {
        assert!(cline("").quota_spawn().is_none());
        assert!(cline("").quota_result(&output(0, "", "")).is_none());
    }

    #[test]
    fn a_lane_idle_limit_is_kept() {
        assert_eq!(cline("").idle_timeout(), None);
        assert_eq!(
            cline("idle_timeout = \"20m\"\n").idle_timeout(),
            Some(std::time::Duration::from_secs(1_200))
        );
    }
}
