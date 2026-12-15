//! GitHub Copilot CLI (`copilot -p --output-format json`) as a harness.
//! Every shape here is taken from output recorded with Copilot CLI 1.0.105 on
//! the owner's Mac (`tests/fixtures/copilot/`, see its README.md): the JSONL
//! stream, the final `result` line, the per-run usage file and the failures.
//! The prompt goes on stdin, as for Claude Code and Hermes.

use std::path::PathBuf;

use serde_json::Value;

use super::{
    Adapter, Output, Spawn, append_schema_instruction, classify_error_text, exit_message,
    first_string, json_lines, prepend_role, structured_or_done,
};
use crate::config::{Effort, Lane};
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Role, Usage,
};

/// Text that marks a failed run as out of quota. The CLI reports its weekly
/// limit as `session.error` with `errorCode` `user_weekly_rate_limited` and
/// status 429; the rest cover older builds and the stderr paths.
const QUOTA_SIGNS: [&str; 8] = [
    "rate limit",
    "rate_limit",
    "user_weekly_rate_limited",
    "statuscode\":429",
    "\"statuscode\": 429",
    "quota",
    "premium request limit",
    "reached your limit",
];

/// Text that marks a failed run as not signed in.
const AUTH_SIGNS: [&str; 6] = [
    "authenticate",
    "not logged in",
    "bad credentials",
    "unauthorized",
    "authentication token",
    "sign in",
];

/// Tool input fields that name what a tool worked on, in order of preference.
const TOOL_TARGETS: [&str; 5] = ["command", "path", "pattern", "url", "query"];

/// The read-only git commands a non-yolo lead may run, matching Claude Code's
/// five (lead design 3.3a).
const LEAD_SHELL: [&str; 5] = [
    "shell(git log:*)",
    "shell(git diff:*)",
    "shell(git status:*)",
    "shell(git show:*)",
    "shell(git grep:*)",
];

/// A stand-in MCP call's default cut, kept under Copilot's tool-call limit.
const WAIT_MAX_SECONDS: u32 = 45;

/// The CLI would trust every folder on `COPILOT_ALLOW_ALL=true`, hooks
/// included; onerig decides what a job may run.
const REMOVED_ENV: &str = "COPILOT_ALLOW_ALL";

const NAME: &str = "Copilot";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copilot {
    bin: String,
    model: String,
    effort: Option<Effort>,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
}

impl Copilot {
    pub fn new(lane: &Lane) -> Copilot {
        Copilot {
            bin: lane.bin.clone(),
            model: lane.model.clone().unwrap_or_default(),
            effort: lane.effort,
            idle_timeout: lane.idle_timeout,
        }
    }

    fn command(&self, args: Vec<String>) -> Spawn {
        Spawn {
            program: self.bin.as_str().into(),
            args,
            env_remove: vec![REMOVED_ENV.to_string()],
            ..Spawn::default()
        }
    }

    /// The per-run usage file, named after the job's raw log so a retry gets
    /// its own file.
    fn usage_path(job: &Job) -> PathBuf {
        let stem = job
            .raw_log
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("job");
        job.run_dir.join(format!("copilot-usage-{stem}.json"))
    }

    /// What a role may do. A worker may use every tool; a planner or reviewer
    /// is read-only; a lead reads, searches and runs five git commands, and
    /// with `yolo` may run anything.
    fn permission_args(&self, job: &Job, has_lead_server: bool) -> Vec<String> {
        match job.role {
            Role::Planner | Role::Reviewer => ["write", "shell", "url"]
                .iter()
                .flat_map(|kind| ["--deny-tool".to_string(), (*kind).to_string()])
                .collect(),
            Role::Worker => vec!["--allow-all-tools".to_string()],
            Role::Lead if job.yolo => vec!["--allow-all".to_string()],
            Role::Lead => {
                let mut args = vec!["--allow-tool".to_string(), "url".to_string()];
                for rule in LEAD_SHELL {
                    args.extend(["--allow-tool".to_string(), rule.to_string()]);
                }
                if has_lead_server {
                    args.extend(["--allow-tool".to_string(), "onerig".to_string()]);
                }
                args.extend(["--deny-tool".to_string(), "write".to_string()]);
                args
            }
        }
    }

    /// The lead's onerig server, read back from the `mcp-client.json` the
    /// lead turn writes; `None` outside a lead or without that file.
    fn lead_server(job: &Job) -> Option<(String, Vec<String>)> {
        (job.role == Role::Lead).then(|| crate::lead::turn::mcp_server(&job.run_dir))?
    }
}

impl Adapter for Copilot {
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        self.idle_timeout
    }
    fn probe_spawns(&self) -> Vec<Spawn> {
        vec![
            self.command(vec!["--version".to_string()]),
            self.command(vec!["--help".to_string()]),
        ]
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        let [version, help] = outputs else {
            return Err(ProbeError::Unsupported(
                "unexpected probe outputs".to_string(),
            ));
        };
        let line = version
            .stdout
            .iter()
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_string())
            .unwrap_or_default();
        if version.exit_code != Some(0) || !line.bytes().any(|b| b.is_ascii_digit()) {
            return Err(ProbeError::Unsupported(format!(
                "`{} --version` gave no version",
                self.bin
            )));
        }
        let help_text = help.stdout.join("\n");
        if help.exit_code != Some(0) || !help_text.contains("--output-format") {
            return Err(ProbeError::Unsupported(format!(
                "`{} --help` has no --output-format; onerig needs Copilot CLI 1.0 or later",
                self.bin
            )));
        }
        Ok(Probe { version: line })
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        let mut args: Vec<String> = [
            "--output-format",
            "json",
            "--model",
            &self.model,
            "--no-ask-user",
            // Subagents would work outside the role's tool rules and hide
            // their cost; onerig's lead delegates through its own MCP tools.
            "--excluded-tools",
            "task",
            "--no-auto-update",
            "--no-color",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
        if let Some(effort) = self.effort {
            args.extend([
                "--reasoning-effort".to_string(),
                effort.as_str().to_string(),
            ]);
        }
        args.extend([
            "--usage-output-file".to_string(),
            Self::usage_path(job).to_string_lossy().into_owned(),
        ]);
        let server = Self::lead_server(job);
        args.extend(self.permission_args(job, server.is_some()));
        if let Some((command, server_args)) = &server {
            args.extend([
                "--additional-mcp-config".to_string(),
                lead_config(command, server_args).to_string(),
            ]);
        }
        if let Some(id) = job.resume.as_deref() {
            args.push(format!("--resume={id}"));
        }
        let mut prompt = prepend_role(job.role, &job.prompt);
        if let Some(schema) = job.schema {
            append_schema_instruction(&mut prompt, schema);
        }
        Spawn {
            stdin: Some(prompt),
            ..self.command(args)
        }
    }

    fn interactive(
        &self,
        model: Option<&str>,
        session: Option<&str>,
        prompt: &str,
    ) -> Option<Spawn> {
        let mut args: Vec<String> = Vec::new();
        let model = model.unwrap_or(&self.model);
        args.extend(["--model".to_string(), model.to_string()]);
        if let Some(id) = session {
            args.push(format!("--resume={id}"));
        }
        args.extend(["-i".to_string(), prompt.to_string()]);
        Some(self.command(args))
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match value["type"].as_str() {
            Some("session.tools_updated") => started(&value["data"]["model"]),
            Some("assistant.message") => message_events(&value["data"]),
            Some("tool.execution_start") => vec![HarnessEvent::Tool {
                name: value["data"]["toolName"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                detail: tool_detail(&value["data"]["arguments"]),
            }],
            Some("tool.execution_complete") => blocked_events(&value["data"]),
            Some("result") => value["sessionId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(|id| HarnessEvent::Session { id: id.to_string() })
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        let error = lines.iter().rev().find(|v| v["type"] == "session.error");
        let Some(result) = lines.iter().rev().find(|v| v["type"] == "result") else {
            let message = error
                .and_then(error_message)
                .unwrap_or_else(|| no_result(output));
            return classify_failure(error, message);
        };
        let code = result["exitCode"]
            .as_i64()
            .or(output.exit_code.map(i64::from));
        if code != Some(0) {
            let message = error
                .and_then(error_message)
                .unwrap_or_else(|| exit_message("Copilot stopped", output));
            return classify_failure(error, message);
        }
        structured_or_done(NAME, job, answer(&lines))
    }

    /// The per-run usage file: unlike `session.usage_checkpoint`, it counts
    /// only this process, so a resumed session is not billed twice.
    fn job_usage(&self, job: &Job) -> Option<Usage> {
        let text = std::fs::read_to_string(Self::usage_path(job)).ok()?;
        let value = serde_json::from_str::<Value>(&text).ok()?;
        let usage = token_usage(&value["tokenDetails"]);
        (!usage.is_all_zero()).then_some(usage)
    }
}

/// The usage file's `tokenDetails` shape: input excludes the cache counts.
fn token_usage(details: &Value) -> Usage {
    let count = |name: &str| details[name]["tokenCount"].as_u64().unwrap_or(0);
    Usage {
        input: count("input"),
        output: count("output"),
        cache_read: count("cache_read"),
        cache_write: count("cache_write"),
        cost_micros: None,
    }
}

/// `session.tools_updated` is the one event that names the chosen model; an
/// `--model auto` run resolves it there before the first call.
fn started(model: &Value) -> Vec<HarnessEvent> {
    model
        .as_str()
        .filter(|model| !model.is_empty())
        .map(|model| HarnessEvent::Started {
            model: Some(model.to_string()),
        })
        .into_iter()
        .collect()
}

/// The assistant's answer text. Deltas are left out because the full
/// `assistant.message` repeats them; a tool-call message has no content.
fn message_events(data: &Value) -> Vec<HarnessEvent> {
    data["content"]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(|text| HarnessEvent::Text {
            text: text.to_string(),
        })
        .into_iter()
        .collect()
}

/// What a tool worked on: `bash` names its command, `view` its path, `glob`
/// its pattern, and `apply_patch` carries its patch as one string.
fn tool_detail(arguments: &Value) -> String {
    match arguments {
        Value::String(text) => patch_target(text).unwrap_or_else(|| first_line(text)),
        // An MCP tool's arguments are its own schema; its first string is
        // still a better line than none.
        Value::Object(fields) => {
            let named = first_string(arguments, &TOOL_TARGETS);
            if named.is_empty() {
                fields
                    .values()
                    .find_map(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            } else {
                named
            }
        }
        _ => String::new(),
    }
}

fn patch_target(patch: &str) -> Option<String> {
    ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
        .iter()
        .find_map(|marker| {
            patch
                .lines()
                .find_map(|line| line.strip_prefix(marker))
                .map(|path| path.trim().to_string())
        })
}

fn first_line(text: &str) -> String {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_string())
        .unwrap_or_default()
}

/// A denied tool call leaves no tool name in its completion; the rule the CLI
/// names is the most useful thing left.
fn blocked_events(data: &Value) -> Vec<HarnessEvent> {
    if data["success"].as_bool() != Some(false) || data["error"]["code"] != "denied" {
        return Vec::new();
    }
    let message = data["error"]["message"].as_str().unwrap_or_default();
    vec![HarnessEvent::Blocked {
        command: denied_command(message),
    }]
}

fn denied_command(message: &str) -> String {
    message
        .split("rules:")
        .nth(1)
        .and_then(|rest| rest.split('`').nth(1))
        .map(str::to_string)
        .unwrap_or_else(|| "a tool call (no interactive approval was available)".to_string())
}

/// The whole answer: the last `final_answer` message, else the last non-empty
/// assistant message. `result` carries no text.
fn answer(lines: &[Value]) -> String {
    let last = |phase: Option<&str>| {
        lines
            .iter()
            .rev()
            .filter(|v| v["type"] == "assistant.message")
            .filter(|v| phase.is_none_or(|phase| v["data"]["phase"] == phase))
            .find_map(|v| {
                v["data"]["content"]
                    .as_str()
                    .filter(|text| !text.is_empty())
            })
    };
    last(Some("final_answer"))
        .or_else(|| last(None))
        .unwrap_or_default()
        .to_string()
}

/// A `session.error`'s own message, without the stack trace.
fn error_message(error: &Value) -> Option<String> {
    error["data"]["message"]
        .as_str()
        .filter(|message| !message.is_empty())
        .map(str::to_string)
}

/// The stream's `session.error` decides quota and auth; the stderr text is the
/// fallback for a run that wrote no JSON at all.
fn classify_failure(error: Option<&Value>, message: String) -> Outcome {
    match error.and_then(|error| error_kind(&error["data"])) {
        Some(kind) => Outcome::failed(kind, message),
        None => classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message),
    }
}

/// The kind a structured `session.error` names, before any text is read.
fn error_kind(data: &Value) -> Option<FailureKind> {
    match data["errorType"].as_str() {
        Some("rate_limit") => Some(FailureKind::Quota),
        Some("auth" | "authentication" | "not_logged_in") => Some(FailureKind::Auth),
        _ => match data["statusCode"].as_i64() {
            Some(429) => Some(FailureKind::Quota),
            Some(401) => Some(FailureKind::Auth),
            _ => None,
        },
    }
}

/// Exit status 1 with no stream is the CLI refusing before it starts (a bad
/// model, a bad token); both print the reason on stderr.
fn no_result(output: &Output) -> String {
    exit_message("Copilot ended without a result", output)
}

/// The lead's `mcp-client.json` entry, in the shape
/// `--additional-mcp-config` takes. The wait cut keeps `wait` under Copilot's
/// tool timeout.
fn lead_config(command: &str, args: &[String]) -> Value {
    let mut args = args.to_vec();
    if !args.iter().any(|arg| arg == "--wait-max") {
        args.push("--wait-max".to_string());
        args.push(WAIT_MAX_SECONDS.to_string());
    }
    serde_json::json!({
        "mcpServers": {
            "onerig": {
                "type": "stdio",
                "command": command,
                "args": args,
                "tools": ["*"],
            }
        }
    })
}

#[cfg(test)]
mod tests {
    //! The fixtures are real output from Copilot CLI 1.0.105, trimmed to the
    //! events this adapter reads (paths under the capture folder are `/work`
    //! and `/capture`). `rate-limit.jsonl`'s error line is real; its result
    //! line is hand-written because no live run was rate-limited.

    use super::*;
    use crate::config::{HarnessKind, Mode};
    use crate::plan::VERDICT_SCHEMA;
    use crate::prompt::{PLANNER_ROLE, REVIEWER_ROLE};
    use crate::runner::Role;

    const PONG: &str = include_str!("../../tests/fixtures/copilot/pong.jsonl");
    const TASK: &str = include_str!("../../tests/fixtures/copilot/task.jsonl");
    const RESUME: &str = include_str!("../../tests/fixtures/copilot/resume.jsonl");
    const DENY: &str = include_str!("../../tests/fixtures/copilot/deny.jsonl");
    const MCP: &str = include_str!("../../tests/fixtures/copilot/mcp.jsonl");
    const BAD_MODEL: &str = include_str!("../../tests/fixtures/copilot/bad-model.jsonl");
    const BAD_MODEL_ERR: &str = include_str!("../../tests/fixtures/copilot/bad-model.err");
    const BAD_TOKEN: &str = include_str!("../../tests/fixtures/copilot/bad-token.jsonl");
    const BAD_TOKEN_ERR: &str = include_str!("../../tests/fixtures/copilot/bad-token.err");
    const RATE_LIMIT: &str = include_str!("../../tests/fixtures/copilot/rate-limit.jsonl");
    const USAGE: &str = include_str!("../../tests/fixtures/copilot/usage.json");

    fn lane() -> Lane {
        Lane {
            harness: HarnessKind::Copilot,
            bin: "copilot".into(),
            provider: None,
            model: Some("auto".into()),
            base_url: None,
            account: None,
            effort: None,
            ultracode: false,
            mode: Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: false,
            script: None,
            command: Vec::new(),
            probe: None,
            quota_signs: Vec::new(),
            auth_signs: Vec::new(),
            idle_timeout: None,
            price: None,
        }
    }

    fn copilot() -> Copilot {
        Copilot::new(&lane())
    }

    fn job(role: Role, schema: Option<&'static str>, resume: Option<&str>) -> Job {
        Job {
            role,
            prompt: "the task".into(),
            cwd: "/w".into(),
            run_dir: "/r".into(),
            raw_log: "/r/raw-1.log".into(),
            schema,
            resume: resume.map(str::to_string),
            persist: true,
            yolo: false,
        }
    }

    fn worker() -> Job {
        job(Role::Worker, None, None)
    }

    fn out(text: &str, exit_code: Option<i32>, stderr: &str) -> Output {
        Output {
            exit_code,
            stdout: text.lines().map(str::to_string).collect(),
            stderr_tail: stderr.into(),
        }
    }

    fn failed(outcome: Outcome) -> (FailureKind, String) {
        match outcome {
            Outcome::Failed { kind, message, .. } => (kind, message),
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    fn events(stream: &str) -> Vec<HarnessEvent> {
        stream
            .lines()
            .flat_map(|line| copilot().parse(line))
            .collect()
    }

    #[test]
    fn a_worker_runs_jsonl_from_stdin_with_every_tool_allowed() {
        let spawn = copilot().spawn(&worker());

        assert_eq!(spawn.program, PathBuf::from("copilot"));
        let flags = [
            "--output-format",
            "json",
            "--model",
            "auto",
            "--no-ask-user",
            "--excluded-tools",
            "task",
            "--no-auto-update",
            "--no-color",
            "--usage-output-file",
        ];
        assert_eq!(
            spawn.args[..flags.len()],
            flags,
            "the flags before the path"
        );
        // The usage file is the run's folder joined with the file's name; a
        // Windows path spells that join with its own separator, so compare the
        // parts rather than the whole string.
        let usage = std::path::Path::new(&spawn.args[flags.len()]);
        assert_eq!(usage.parent(), Some(std::path::Path::new("/r")));
        assert_eq!(usage.file_name().unwrap(), "copilot-usage-raw-1.json");
        assert_eq!(spawn.args[flags.len() + 1], "--allow-all-tools");
        assert_eq!(spawn.stdin.as_deref(), Some("the task"));
        assert_eq!(spawn.env_remove, ["COPILOT_ALLOW_ALL"]);
        assert!(spawn.files.is_empty());
        assert!(spawn.dirs.is_empty());
    }

    #[test]
    fn a_lane_effort_becomes_the_reasoning_flag() {
        let adapter = Copilot::new(&Lane {
            effort: Some(Effort::Xhigh),
            ..lane()
        });

        let args = adapter.spawn(&worker()).args;

        let index = args
            .iter()
            .position(|arg| arg == "--reasoning-effort")
            .unwrap();
        assert_eq!(args[index + 1], "xhigh");
    }

    #[test]
    fn a_job_without_an_effort_writes_no_reasoning_flag() {
        assert!(
            !copilot()
                .spawn(&worker())
                .args
                .iter()
                .any(|arg| arg == "--reasoning-effort")
        );
    }

    #[test]
    fn spawn_resumes_a_kept_session() {
        let spawn = copilot().spawn(&job(
            Role::Worker,
            None,
            Some("4f1c2b9e-0d3a-4a1e-9f6c-2b7d8e9a0c1d"),
        ));

        assert_eq!(
            spawn.args.last().map(String::as_str),
            Some("--resume=4f1c2b9e-0d3a-4a1e-9f6c-2b7d8e9a0c1d")
        );
    }

    #[test]
    fn a_planner_is_read_only_without_a_blanket_allow() {
        let args = copilot().spawn(&job(Role::Planner, None, None)).args;

        assert!(
            !args.iter().any(|arg| arg == "--allow-all-tools"),
            "{args:?}"
        );
        assert!(!args.iter().any(|arg| arg == "--allow-tool"), "{args:?}");
        assert_eq!(args.iter().filter(|arg| *arg == "--deny-tool").count(), 3);
        assert!(args.windows(2).any(|pair| pair == ["--deny-tool", "write"]));
        assert!(args.windows(2).any(|pair| pair == ["--deny-tool", "shell"]));
        assert!(args.windows(2).any(|pair| pair == ["--deny-tool", "url"]));
    }

    #[test]
    fn a_reviewer_carries_its_role_prompt_and_schema_instruction() {
        let spawn = copilot().spawn(&job(Role::Reviewer, Some(VERDICT_SCHEMA), None));
        let stdin = spawn.stdin.unwrap();

        assert!(stdin.starts_with(REVIEWER_ROLE), "{stdin}");
        assert!(stdin.contains("\n\nthe task\n\n"), "{stdin}");
        assert!(stdin.ends_with(VERDICT_SCHEMA), "{stdin}");
    }

    #[test]
    fn a_planner_carries_the_planner_role_prompt() {
        let stdin = copilot()
            .spawn(&job(Role::Planner, None, None))
            .stdin
            .unwrap();

        assert!(stdin.starts_with(PLANNER_ROLE), "{stdin}");
    }

    #[test]
    fn a_lead_without_yolo_may_read_search_and_run_five_git_commands() {
        let args = copilot().spawn(&job(Role::Lead, None, None)).args;

        assert!(!args.iter().any(|arg| arg == "--allow-all"), "{args:?}");
        assert!(
            !args.iter().any(|arg| arg == "--allow-all-tools"),
            "{args:?}"
        );
        for rule in LEAD_SHELL {
            assert!(
                args.windows(2).any(|pair| pair == ["--allow-tool", rule]),
                "{args:?}"
            );
        }
        assert!(args.windows(2).any(|pair| pair == ["--allow-tool", "url"]));
        assert!(
            !args
                .windows(2)
                .any(|pair| pair == ["--allow-tool", "onerig"])
        );
        assert!(args.windows(2).any(|pair| pair == ["--deny-tool", "write"]));
    }

    #[test]
    fn a_yolo_lead_gets_every_permission_and_no_denies() {
        let lead = Job {
            yolo: true,
            ..job(Role::Lead, None, None)
        };

        let args = copilot().spawn(&lead).args;

        assert!(args.iter().any(|arg| arg == "--allow-all"), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "--deny-tool"), "{args:?}");
    }

    #[test]
    fn a_lead_gets_onerig_over_mcp_with_a_wait_cut() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), std::path::Path::new("/opt/onerig"), "s1")
            .unwrap();
        let lead = Job {
            role: Role::Lead,
            run_dir: dir.path().to_path_buf(),
            ..job(Role::Lead, None, None)
        };

        let spawn = copilot().spawn(&lead);
        let index = spawn
            .args
            .iter()
            .position(|arg| arg == "--additional-mcp-config")
            .expect("the lead config");
        let config: Value = serde_json::from_str(&spawn.args[index + 1]).unwrap();

        assert_eq!(config["mcpServers"]["onerig"]["type"], "stdio");
        assert_eq!(config["mcpServers"]["onerig"]["command"], "/opt/onerig");
        assert_eq!(
            config["mcpServers"]["onerig"]["args"],
            serde_json::json!(["mcp", "--session", "s1", "--wait-max", "45"])
        );
        assert_eq!(
            config["mcpServers"]["onerig"]["tools"],
            serde_json::json!(["*"])
        );
        assert!(
            spawn
                .args
                .windows(2)
                .any(|pair| pair == ["--allow-tool", "onerig"]),
            "{:?}",
            spawn.args
        );
    }

    #[test]
    fn a_lead_turn_that_left_no_mcp_config_gets_no_server() {
        let dir = tempfile::tempdir().unwrap();
        let lead = Job {
            role: Role::Lead,
            run_dir: dir.path().to_path_buf(),
            ..job(Role::Lead, None, None)
        };

        let args = copilot().spawn(&lead).args;

        assert!(!args.iter().any(|arg| arg == "--additional-mcp-config"));
        assert!(
            !args
                .windows(2)
                .any(|pair| pair == ["--allow-tool", "onerig"])
        );
    }

    #[test]
    fn a_worker_never_gets_an_extra_mcp_server() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), std::path::Path::new("/opt/onerig"), "s1")
            .unwrap();
        let worker = Job {
            run_dir: dir.path().to_path_buf(),
            ..worker()
        };

        assert!(
            !copilot()
                .spawn(&worker)
                .args
                .iter()
                .any(|arg| arg == "--additional-mcp-config")
        );
    }

    #[test]
    fn the_pong_stream_starts_with_the_chosen_model_and_ends_with_the_session() {
        assert_eq!(
            events(PONG),
            [
                HarnessEvent::Started {
                    model: Some("mai-code-2-flash".into())
                },
                HarnessEvent::Text {
                    text: "pong".into()
                },
                HarnessEvent::Session {
                    id: "22a99a02-8785-4b24-8d32-c5b300225be6".into()
                },
            ]
        );
    }

    #[test]
    fn a_resumed_stream_reports_the_same_session() {
        assert_eq!(
            events(RESUME),
            [
                HarnessEvent::Started {
                    model: Some("mai-code-2-flash".into())
                },
                HarnessEvent::Text {
                    text: "subtract".into()
                },
                HarnessEvent::Session {
                    id: "6edc794f-41f2-4111-97a2-f1743076b14a".into()
                },
            ]
        );
    }

    #[test]
    fn the_task_stream_shows_each_tool_with_what_it_touched() {
        let tools: Vec<HarnessEvent> = events(TASK)
            .into_iter()
            .filter(|event| matches!(event, HarnessEvent::Tool { .. }))
            .collect();
        let tool = |name: &str, detail: &str| HarnessEvent::Tool {
            name: name.into(),
            detail: detail.into(),
        };

        assert_eq!(
            tools,
            [
                tool("view", "/work/calc.py"),
                tool("view", "/work/notes.txt"),
                tool("glob", "**/test*.py"),
                tool("apply_patch", "/work/calc.py"),
            ]
        );
    }

    #[test]
    fn a_successful_tool_completion_is_not_a_blocked_event() {
        assert!(
            copilot()
                .parse(r#"{"type":"tool.execution_complete","data":{"success":true}}"#)
                .is_empty()
        );
    }

    #[test]
    fn an_ordinary_failed_tool_call_is_not_a_blocked_event() {
        let line = r#"{"type":"tool.execution_complete","data":{"success":false,"error":{"code":"tool_error","message":"boom"}}}"#;

        assert!(copilot().parse(line).is_empty());
    }

    #[test]
    fn a_denied_tool_call_reports_the_rule_that_denied_it() {
        let blocked: Vec<HarnessEvent> = events(DENY)
            .into_iter()
            .filter(|event| matches!(event, HarnessEvent::Blocked { .. }))
            .collect();

        assert_eq!(
            blocked,
            [HarnessEvent::Blocked {
                command: "shell".into()
            }]
        );
    }

    #[test]
    fn an_mcp_tool_is_named_and_shows_its_first_argument() {
        let tools: Vec<HarnessEvent> = events(MCP)
            .into_iter()
            .filter(|event| matches!(event, HarnessEvent::Tool { .. }))
            .collect();

        assert_eq!(
            tools,
            [HarnessEvent::Tool {
                name: "onerig-echo".into(),
                detail: "hello".into(),
            }]
        );
    }

    #[test]
    fn an_object_argument_is_named_by_command_then_path_then_pattern_then_url() {
        assert_eq!(
            tool_detail(&serde_json::json!({"command": "ls", "path": "a"})),
            "ls"
        );
        assert_eq!(
            tool_detail(&serde_json::json!({"path": "a", "pattern": "b"})),
            "a"
        );
        assert_eq!(
            tool_detail(&serde_json::json!({"pattern": "b", "url": "u"})),
            "b"
        );
        assert_eq!(tool_detail(&serde_json::json!({"url": "u"})), "u");
        assert_eq!(tool_detail(&serde_json::json!({})), "");
    }

    #[test]
    fn a_patch_argument_names_the_file_it_edits_and_another_string_its_first_line() {
        let patch = "*** Begin Patch\n*** Update File: /work/a.rs\n@@\n*** End Patch\n";

        assert_eq!(tool_detail(&Value::String(patch.into())), "/work/a.rs");
        assert_eq!(tool_detail(&Value::String("one\ntwo".into())), "one");
    }

    #[test]
    fn unknown_lines_and_deltas_yield_no_events() {
        assert!(copilot().parse("not json").is_empty());
        assert!(
            copilot()
                .parse(r#"{"type":"assistant.message_delta","data":{"deltaContent":"po"}}"#)
                .is_empty()
        );
        assert!(
            copilot()
                .parse(r#"{"type":"session.error","data":{"message":"x"}}"#)
                .is_empty()
        );
        assert!(
            copilot()
                .parse(r#"{"type":"session.tools_updated","data":{}}"#)
                .is_empty()
        );
    }

    #[test]
    fn a_completed_job_answers_with_its_final_answer() {
        assert_eq!(
            copilot().outcome(&worker(), &out(TASK, Some(0), "")),
            Outcome::Done {
                text: "done".into(),
                structured: None
            }
        );
    }

    #[test]
    fn a_note_after_the_final_answer_does_not_replace_it() {
        let stream = concat!(
            r#"{"type":"assistant.message","data":{"phase":"final_answer","content":"the answer"}}"#,
            "\n",
            r#"{"type":"assistant.message","data":{"content":"a note"}}"#,
            "\n",
            r#"{"type":"result","sessionId":"s1","exitCode":0}"#
        );

        assert_eq!(
            copilot().outcome(&worker(), &out(stream, Some(0), "")),
            Outcome::Done {
                text: "the answer".into(),
                structured: None
            }
        );
    }

    #[test]
    fn a_non_final_message_does_not_replace_the_final_answer() {
        let stream = concat!(
            r#"{"type":"assistant.message","data":{"content":"let me look"}}"#,
            "\n",
            r#"{"type":"assistant.message","data":{"phase":"final_answer","content":"the answer"}}"#,
            "\n",
            r#"{"type":"result","sessionId":"s1","exitCode":0}"#
        );

        assert_eq!(
            copilot().outcome(&worker(), &out(stream, Some(0), "")),
            Outcome::Done {
                text: "the answer".into(),
                structured: None
            }
        );
    }

    #[test]
    fn an_answer_without_a_final_answer_phase_is_still_the_answer() {
        let stream = concat!(
            r#"{"type":"assistant.message","data":{"content":"the answer"}}"#,
            "\n",
            r#"{"type":"result","sessionId":"s1","exitCode":0}"#
        );

        assert_eq!(
            copilot().outcome(&worker(), &out(stream, Some(0), "")),
            Outcome::Done {
                text: "the answer".into(),
                structured: None
            }
        );
    }

    #[test]
    fn a_structured_job_reads_the_final_answers_json() {
        let job = job(Role::Planner, Some(VERDICT_SCHEMA), None);
        let stream = concat!(
            r#"{"type":"assistant.message","data":{"phase":"final_answer","content":"{\"verdict\":\"approve\"}"}}"#,
            "\n",
            r#"{"type":"result","sessionId":"s1","exitCode":0}"#
        );

        assert_eq!(
            copilot().outcome(&job, &out(stream, Some(0), "")),
            Outcome::Done {
                text: "{\"verdict\":\"approve\"}".into(),
                structured: Some(serde_json::json!({"verdict": "approve"})),
            }
        );
    }

    #[test]
    fn prose_for_a_structured_job_is_a_failure() {
        let job = job(Role::Reviewer, Some(VERDICT_SCHEMA), None);

        let (kind, message) = failed(copilot().outcome(&job, &out(PONG, Some(0), "")));

        assert_eq!(kind, FailureKind::Unknown);
        assert_eq!(message, "Copilot gave no structured answer");
    }

    #[test]
    fn a_rate_limit_is_quota_with_the_cli_message() {
        let (kind, message) = failed(copilot().outcome(&worker(), &out(RATE_LIMIT, Some(1), "")));

        assert_eq!(kind, FailureKind::Quota);
        assert!(message.contains("weekly rate limit"), "{message}");
    }

    #[test]
    fn a_bad_model_is_unknown_and_keeps_the_stderr_tail() {
        let (kind, message) =
            failed(copilot().outcome(&worker(), &out(BAD_MODEL, Some(1), BAD_MODEL_ERR)));

        assert_eq!(kind, FailureKind::Unknown);
        assert!(message.contains("onerig-no-such-model"), "{message}");
        assert!(message.contains("is not available"), "{message}");
    }

    #[test]
    fn a_bad_token_is_auth() {
        let (kind, message) =
            failed(copilot().outcome(&worker(), &out(BAD_TOKEN, Some(1), BAD_TOKEN_ERR)));

        assert_eq!(kind, FailureKind::Auth);
        assert!(message.contains("401"), "{message}");
    }

    #[test]
    fn a_structured_auth_error_is_auth_and_a_401_is_too() {
        let auth =
            r#"{"type":"session.error","data":{"errorType":"auth","message":"sign in first"}}"#;
        let status = r#"{"type":"session.error","data":{"statusCode":401,"message":"bad token"}}"#;

        assert_eq!(
            failed(copilot().outcome(&worker(), &out(auth, Some(1), ""))).0,
            FailureKind::Auth
        );
        assert_eq!(
            failed(copilot().outcome(&worker(), &out(status, Some(1), ""))).0,
            FailureKind::Auth
        );
    }

    #[test]
    fn an_unstructured_error_falls_back_to_its_text() {
        let quota = r#"{"type":"session.error","data":{"message":"you reached your limit"}}"#;
        let auth = r#"{"type":"session.error","data":{"message":"please authenticate"}}"#;
        let unknown = r#"{"type":"session.error","data":{"message":"something odd"}}"#;

        assert_eq!(
            failed(copilot().outcome(&worker(), &out(quota, Some(1), ""))).0,
            FailureKind::Quota
        );
        assert_eq!(
            failed(copilot().outcome(&worker(), &out(auth, Some(1), ""))).0,
            FailureKind::Auth
        );
        assert_eq!(
            failed(copilot().outcome(&worker(), &out(unknown, Some(1), ""))).0,
            FailureKind::Unknown
        );
    }

    #[test]
    fn a_stream_with_no_result_keeps_the_exit_code() {
        let stream = r#"{"type":"session.tools_updated","data":{"model":"m"}}"#;

        let (kind, message) = failed(copilot().outcome(&worker(), &out(stream, Some(3), "boom")));

        assert_eq!(kind, FailureKind::Unknown);
        assert!(message.contains("exit code 3"), "{message}");
        assert!(message.contains("boom"), "{message}");
    }

    #[test]
    fn a_nonzero_result_is_a_failure_even_with_an_answer() {
        let stream = format!(
            "{PONG}\n{}",
            r#"{"type":"result","sessionId":"s","exitCode":2}"#
        );

        let (kind, _) = failed(copilot().outcome(&worker(), &out(&stream, Some(2), "")));

        assert_eq!(kind, FailureKind::Unknown);
    }

    #[test]
    fn the_probe_reads_the_version_and_needs_output_format_in_help() {
        let outputs = [
            out("GitHub Copilot CLI 1.0.105.\n", Some(0), ""),
            out("... --output-format <format> ...", Some(0), ""),
        ];

        assert_eq!(
            copilot().probe_result(&outputs),
            Ok(Probe {
                version: "GitHub Copilot CLI 1.0.105.".into()
            })
        );
    }

    #[test]
    fn an_old_cli_without_output_format_is_unsupported() {
        let outputs = [
            out("GitHub Copilot CLI 0.0.1.\n", Some(0), ""),
            out("no json here", Some(0), ""),
        ];

        assert!(matches!(
            copilot().probe_result(&outputs),
            Err(ProbeError::Unsupported(message)) if message.contains("--output-format")
        ));
    }

    #[test]
    fn a_missing_or_versionless_program_is_unsupported() {
        let no_version = [out("", Some(1), ""), out("--output-format", Some(0), "")];
        let no_number = [
            out("GitHub Copilot CLI", Some(0), ""),
            out("--output-format", Some(0), ""),
        ];

        assert!(matches!(
            copilot().probe_result(&no_version),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            copilot().probe_result(&no_number),
            Err(ProbeError::Unsupported(_))
        ));
    }

    #[test]
    fn the_usage_file_counts_the_runs_tokens() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("copilot-usage-raw-1.json"), USAGE).unwrap();
        let job = Job {
            run_dir: dir.path().to_path_buf(),
            ..worker()
        };

        assert_eq!(
            copilot().job_usage(&job),
            Some(Usage {
                input: 580,
                output: 18,
                cache_read: 43_520,
                cache_write: 0,
                cost_micros: None,
            })
        );
    }

    #[test]
    fn a_missing_or_empty_usage_file_reports_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let job = Job {
            run_dir: dir.path().to_path_buf(),
            ..worker()
        };

        assert_eq!(copilot().job_usage(&job), None);
        std::fs::write(
            dir.path().join("copilot-usage-raw-1.json"),
            r#"{"tokenDetails":{"input":{"tokenCount":0},"output":{"tokenCount":0},"cache_read":{"tokenCount":0},"cache_write":{"tokenCount":0}}}"#,
        )
        .unwrap();
        assert_eq!(copilot().job_usage(&job), None);
        std::fs::write(dir.path().join("copilot-usage-raw-1.json"), "not json").unwrap();
        assert_eq!(copilot().job_usage(&job), None);
    }

    #[test]
    fn interactive_starts_the_cli_with_the_prompt_and_a_kept_session() {
        let spawn = copilot()
            .interactive(Some("gpt-5.4"), Some("s1"), "hello")
            .unwrap();

        assert_eq!(
            spawn.args,
            ["--model", "gpt-5.4", "--resume=s1", "-i", "hello"]
        );
        assert_eq!(spawn.program, PathBuf::from("copilot"));
    }

    #[test]
    fn the_lead_config_keeps_an_existing_wait_cut() {
        let config = lead_config("/o", &["mcp".into(), "--wait-max".into(), "10".into()]);

        assert_eq!(
            config["mcpServers"]["onerig"]["args"],
            serde_json::json!(["mcp", "--wait-max", "10"])
        );
    }
}
