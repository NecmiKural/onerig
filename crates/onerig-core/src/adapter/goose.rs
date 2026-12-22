//! The goose CLI (`goose run --output-format stream-json`) as a worker
//! (`docs/designs/goose/design_draft.md`). Every shape here is read from
//! output recorded with 1.64.0 (`tests/fixtures/goose/`, see its README.md).
//! goose has no read-only mode, so `config.rs` refuses a goose lane for the
//! planner and the reviewer.

use std::cell::RefCell;

use serde_json::Value;

use super::cline::split_model;
use super::{
    Adapter, Output, Spawn, classify_error_text, exit_message, first_string, json_lines, usd_micros,
};
use crate::config::{HarnessKind, Lane};
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Usage,
};

const NAME: &str = "goose";

/// The only version recorded; older ones were not tried.
const MIN_VERSION: (u64, u64) = (1, 64);

/// Any mode but `auto` ends a run at its first tool call, and the variable wins
/// over the owner's file. Naming a session costs a model call.
const JOB_ENV: [(&str, &str); 2] = [
    ("GOOSE_MODE", "auto"),
    ("GOOSE_DISABLE_SESSION_NAMING", "true"),
];

/// Limits as goose and its providers word them. No bare status numbers: a
/// message may hold any number.
const QUOTA_SIGNS: [&str; 8] = [
    "rate limit",
    "rate_limit",
    "too many requests",
    "quota",
    "insufficient credits",
    "insufficient_credits",
    "insufficient balance",
    "usage limit",
];
const AUTH_SIGNS: [&str; 6] = [
    "authentication failed",
    "unauthorized",
    "incorrect api key",
    "invalid api key",
    "configuration value not found",
    "no provider configured",
];

/// What goose says, with exit code 0, after four answers without any content.
const EMPTY_ANSWER: &str = "The model returned an empty response";

/// Tool arguments that name what a tool worked on, in order of preference.
const TOOL_TARGETS: [&str; 4] = ["path", "command", "source", "name"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goose {
    bin: String,
    /// `<provider>/<model>`, as the lane names it.
    model: String,
    effort: Option<&'static str>,
    account: Option<std::path::PathBuf>,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
    stream: RefCell<Stream>,
}

/// What the running job's lines have said so far. goose writes a text in
/// pieces, one line each, which are joined by their message id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Stream {
    started: bool,
    id: String,
    text: String,
}

impl Stream {
    fn take_text(&mut self) -> Option<HarnessEvent> {
        Some(std::mem::take(&mut self.text))
            .filter(|text| !text.trim().is_empty())
            .map(|text| HarnessEvent::Text { text })
    }

    /// Adds a piece; gives the text before it when that was another message's.
    fn add(&mut self, id: &str, piece: &str) -> Option<HarnessEvent> {
        let before = (self.id != id).then(|| self.take_text()).flatten();
        self.id = id.to_string();
        self.text.push_str(piece);
        before
    }
}

impl Goose {
    pub fn new(lane: &Lane, data_home: &std::path::Path) -> Goose {
        let (bin, model, _, _, account) = super::lane_fields(HarnessKind::Goose, lane, data_home);
        Goose {
            bin,
            model,
            effort: lane.effort.map(crate::config::Effort::as_str),
            account,
            idle_timeout: lane.idle_timeout,
            stream: RefCell::default(),
        }
    }

    fn command(&self, args: Vec<String>, env: &[(&str, &str)]) -> Spawn {
        let effort = self.effort.map(|effort| ("GOOSE_THINKING_EFFORT", effort));
        let mut spawn = Spawn {
            program: self.bin.as_str().into(),
            args,
            env_set: env
                .iter()
                .copied()
                .chain(effort)
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            ..Spawn::default()
        };
        super::add_account_env(&mut spawn, HarnessKind::Goose, self.account.as_deref());
        spawn
    }

    fn message_events(&self, message: &Value) -> Vec<HarnessEvent> {
        let mut stream = self.stream.borrow_mut();
        let mut events = Vec::new();
        if !std::mem::replace(&mut stream.started, true) {
            events.push(HarnessEvent::Started {
                model: Some(self.model.clone()),
            });
        }
        for content in contents(message) {
            if let Some(piece) = answer_piece(message, content) {
                events.extend(stream.add(message_id(message), piece));
            } else if let Some(tool) = tool_event(content) {
                events.extend(stream.take_text());
                events.push(tool);
            }
        }
        events
    }
}

fn model_args(model: &str) -> Vec<String> {
    split_model(model)
        .map(|(provider, model)| ["--provider", provider, "--model", model].map(str::to_string))
        .into_iter()
        .flatten()
        .collect()
}

fn resume_args(session: &str) -> [String; 3] {
    ["--resume", "--name", session].map(str::to_string)
}

/// The name goose keeps a job's session under: the run's folder and the job's
/// raw log, which no other job shares.
fn session_name(job: &Job) -> String {
    let run = job.run_dir.file_name().unwrap_or_default();
    let log = job.raw_log.file_stem().unwrap_or_default();
    format!("onerig-{}-{}", run.display(), log.display())
}

fn contents(message: &Value) -> impl Iterator<Item = &Value> {
    message["content"].as_array().into_iter().flatten()
}

fn message_id(message: &Value) -> &str {
    message["id"].as_str().unwrap_or_default()
}

/// A piece of what the model says; a tool's result has the role `user`.
fn answer_piece<'a>(message: &Value, content: &'a Value) -> Option<&'a str> {
    (message["role"] == "assistant" && content["type"] == "text")
        .then(|| content["text"].as_str())
        .flatten()
}

fn tool_event(content: &Value) -> Option<HarnessEvent> {
    let call = &content["toolCall"]["value"];
    (content["type"] == "toolRequest").then_some(())?;
    Some(HarnessEvent::Tool {
        name: call["name"].as_str()?.to_string(),
        detail: first_string(&call["arguments"], &TOOL_TARGETS),
    })
}

/// goose's `input_tokens` is the whole prompt, cache reads and writes included,
/// but they are priced apart, so they are moved out.
fn usage_of(complete: &Value) -> Usage {
    let count = |key: &str| complete[key].as_u64().unwrap_or(0);
    let cache_read = count("cache_read_input_tokens");
    let cache_write = count("cache_write_input_tokens");
    Usage {
        input: count("input_tokens").saturating_sub(cache_read.saturating_add(cache_write)),
        output: count("output_tokens"),
        cache_read,
        cache_write,
        cost_micros: complete["cost_usd"]
            .as_f64()
            .filter(|cost| *cost > 0.0)
            .and_then(usd_micros),
    }
}

/// Every content of a run's messages, in order.
fn all_contents(lines: &[Value]) -> impl Iterator<Item = &Value> {
    lines.iter().flat_map(|line| contents(&line["message"]))
}

/// A spent balance: goose only notes it, and then ends as if it had finished.
fn out_of_credits(lines: &[Value]) -> Option<Outcome> {
    let note = all_contents(lines).find(|c| c["notificationType"] == "creditsExhausted")?;
    Some(Outcome::failed(
        FailureKind::Quota,
        format!(
            "{NAME} says the provider is out of credits: {}",
            note["msg"].as_str().unwrap_or_default()
        ),
    ))
}

/// A run that ended with an error. The kind of the last error content is
/// `other` for a rate limit, so the text decides first. A full context is
/// repaired by goose itself; only a run that failed after one overflowed.
fn failed_run(error: &Value, lines: &[Value]) -> Outcome {
    let text = error["error"].as_str().unwrap_or_default();
    let text = text.strip_prefix("Ran into this error: ").unwrap_or(text);
    let message = text.split("\n\n").next().unwrap_or_default().to_string();
    let kinds: Vec<&str> = all_contents(lines)
        .filter(|content| content["type"] == "error")
        .filter_map(|content| content["kind"].as_str())
        .collect();
    match classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message) {
        Outcome::Failed {
            kind: FailureKind::Unknown,
            message,
            ..
        } if kinds.contains(&"contextLengthExceeded") => {
            Outcome::failed(FailureKind::ContextOverflow, message)
        }
        Outcome::Failed {
            kind: FailureKind::Unknown,
            message,
            ..
        } if kinds.last() == Some(&"authentication") => Outcome::failed(FailureKind::Auth, message),
        outcome => outcome,
    }
}

/// Why a run ended without a result: goose writes that as plain text, on
/// stdout for a missing key and on stderr for a session it does not know.
fn no_result(output: &Output) -> Outcome {
    let said = output
        .stdout
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('{'))
        .collect::<Vec<_>>()
        .join(" ");
    let message = if said.is_empty() {
        exit_message(&format!("{NAME} printed no result"), output)
    } else {
        said
    };
    classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message)
}

/// The whole text of the last message the model wrote.
fn answer(lines: &[Value]) -> String {
    let pieces: Vec<(&str, &str)> = lines
        .iter()
        .map(|line| &line["message"])
        .flat_map(|message| {
            contents(message)
                .filter_map(|content| Some((message_id(message), answer_piece(message, content)?)))
        })
        .collect();
    let last = pieces.last().map(|(id, _)| *id);
    pieces
        .iter()
        .filter(|(id, _)| Some(*id) == last)
        .map(|(_, piece)| *piece)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Major and minor in ` 1.64.0`.
fn version_of(line: &str) -> Option<(u64, u64)> {
    let mut numbers = line.split('.').map(str::parse);
    Some((numbers.next()?.ok()?, numbers.next()?.ok()?))
}

impl Adapter for Goose {
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        self.idle_timeout
    }

    fn probe_spawns(&self) -> Vec<Spawn> {
        vec![self.command(vec!["--version".to_string()], &[])]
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
        if version.exit_code != Some(0) || version_of(line).is_none_or(|v| v < MIN_VERSION) {
            let (major, minor) = MIN_VERSION;
            return Err(ProbeError::Unsupported(format!(
                "`{} --version` said {line:?}; onerig needs the goose CLI {major}.{minor} or \
                 newer (https://github.com/aaif-goose/goose)",
                self.bin
            )));
        }
        Ok(Probe {
            version: line.to_string(),
        })
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        // goose has no usage command; a spent allowance fails the job.
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        self.stream.take();
        // Without `-q` a banner comes before the JSON.
        let mut args = ["run", "-i", "-", "-q", "--output-format", "stream-json"]
            .map(str::to_string)
            .to_vec();
        args.extend(model_args(&self.model));
        match &job.resume {
            Some(session) => args.extend(resume_args(session)),
            None if job.persist => args.extend(["--name".to_string(), session_name(job)]),
            None => args.push("--no-session".to_string()),
        }
        Spawn {
            stdin: Some(job.prompt.clone()),
            ..self.command(args, &JOB_ENV)
        }
    }

    fn interactive(
        &self,
        model: Option<&str>,
        session: Option<&str>,
        prompt: &str,
    ) -> Option<Spawn> {
        let mut args = ["run", "-s", "-t", prompt].map(str::to_string).to_vec();
        args.extend(model_args(model.unwrap_or(&self.model)));
        args.extend(session.map(resume_args).into_iter().flatten());
        // Not `JOB_ENV`: at the screen the owner's own mode counts.
        Some(self.command(args, &[]))
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let text = || self.stream.borrow_mut().take_text().into_iter();
        match value["type"].as_str() {
            Some("message") => self.message_events(&value["message"]),
            Some("complete") => text()
                .chain([HarnessEvent::Usage(usage_of(&value))])
                .collect(),
            Some("error") => text().collect(),
            _ => Vec::new(),
        }
    }

    fn finish(&self, job: &Job) -> Vec<HarnessEvent> {
        let mut stream = self.stream.take();
        // A session goose never opened is not one to continue.
        let session = (stream.started && (job.persist || job.resume.is_some())).then(|| {
            HarnessEvent::Session {
                id: job.resume.clone().unwrap_or_else(|| session_name(job)),
            }
        });
        stream.take_text().into_iter().chain(session).collect()
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        let last = |kind: &str| lines.iter().rfind(|line| line["type"] == kind);
        if let Some(outcome) = out_of_credits(&lines) {
            return outcome;
        }
        if let Some(error) = last("error") {
            return failed_run(error, &lines);
        }
        if last("complete").is_none() {
            return no_result(output);
        }
        let text = answer(&lines);
        if text.starts_with(EMPTY_ANSWER) {
            return Outcome::failed(FailureKind::Unknown, text);
        }
        if job.schema.is_some() {
            return Outcome::failed(
                FailureKind::Unknown,
                format!("{NAME} is a worker only, so it cannot answer in a schema"),
            );
        }
        Outcome::Done {
            text,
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
    use crate::config::Config;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    // Recorded with goose 1.64.0 (`tests/fixtures/goose/README.md`).
    const TASK: &str = include_str!("../../tests/fixtures/goose/task.jsonl");
    const CREDITS: &str = include_str!("../../tests/fixtures/goose/credits.jsonl");
    const AUTH: &str = include_str!("../../tests/fixtures/goose/auth.jsonl");
    const RATE_LIMIT: &str = include_str!("../../tests/fixtures/goose/rate-limit.jsonl");
    const OVERFLOW: &str = include_str!("../../tests/fixtures/goose/overflow.jsonl");
    const COMPACTED: &str = include_str!("../../tests/fixtures/goose/compacted.jsonl");
    const EMPTY: &str = include_str!("../../tests/fixtures/goose/empty.jsonl");
    const NO_KEY: &str = include_str!("../../tests/fixtures/goose/no-key.txt");

    /// The `gs` lane of a parsed configuration; `extra` lands in its table.
    fn goose(extra: &str) -> Goose {
        let text = format!(
            "[roles]\nplanner = [\"p\"]\nreviewer = [\"p\"]\nworker = [\"gs\"]\n\
             [lanes.p]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.gs]\nharness = \"goose\"\nmodel = \"openrouter/google/gemini-3-pro\"\n{extra}"
        );
        let config: Config = crate::config::parse(&text, false).expect("a valid configuration");
        Goose::new(&config.lanes["gs"], Path::new("/data"))
    }

    fn job(persist: bool, resume: Option<&str>) -> Job {
        Job {
            role: crate::runner::Role::Worker,
            prompt: "the task\nin two lines".to_string(),
            cwd: PathBuf::from("/r"),
            run_dir: PathBuf::from("/r/.onerig/runs/r1"),
            raw_log: PathBuf::from("/r/.onerig/runs/r1/raw-3.log"),
            schema: None,
            resume: resume.map(str::to_string),
            persist,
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

    fn feed(goose: &Goose, stream: &str) -> Vec<HarnessEvent> {
        stream.lines().flat_map(|line| goose.parse(line)).collect()
    }

    fn text(text: &str) -> HarnessEvent {
        HarnessEvent::Text {
            text: text.to_string(),
        }
    }

    fn tool(name: &str, detail: &str) -> HarnessEvent {
        HarnessEvent::Tool {
            name: name.to_string(),
            detail: detail.to_string(),
        }
    }

    fn session(id: &str) -> HarnessEvent {
        HarnessEvent::Session { id: id.to_string() }
    }

    /// A line with one piece of the model's text.
    fn piece(id: &str, text: &str) -> String {
        json!({"type": "message", "message": {
            "id": id, "role": "assistant", "content": [{"type": "text", "text": text}],
        }})
        .to_string()
    }

    #[track_caller]
    fn failure(exit_code: i32, stdout: &str, stderr: &str) -> (FailureKind, String) {
        let outcome = goose("").outcome(&job(true, None), &output(exit_code, stdout, stderr));
        match outcome {
            Outcome::Failed { kind, message, .. } => (kind, message),
            Outcome::Done { text, .. } => panic!("expected a failure, got {text:?}"),
        }
    }

    #[test]
    fn a_worker_reads_its_task_on_stdin_and_keeps_its_session_by_name() {
        let own = [
            "run",
            "-i",
            "-",
            "-q",
            "--output-format",
            "stream-json",
            "--provider",
            "openrouter",
            "--model",
            "google/gemini-3-pro",
        ];
        for (job, session) in [
            (job(true, None), vec!["--name", "onerig-r1-raw-3"]),
            (
                job(true, Some("onerig-r1-raw-1")),
                vec!["--resume", "--name", "onerig-r1-raw-1"],
            ),
            (job(false, None), vec!["--no-session"]),
        ] {
            let spawn = goose("").spawn(&job);

            assert_eq!(spawn.program, PathBuf::from("goose"));
            assert_eq!(spawn.args, [&own[..], &session[..]].concat());
            assert_eq!(spawn.stdin.as_deref(), Some("the task\nin two lines"));
            assert_eq!(
                spawn.env_set,
                [
                    ("GOOSE_MODE".to_string(), "auto".to_string()),
                    (
                        "GOOSE_DISABLE_SESSION_NAMING".to_string(),
                        "true".to_string()
                    ),
                ]
            );
            assert!(spawn.env_remove.is_empty());
            assert!(spawn.dirs.is_empty());
        }
    }

    #[test]
    fn effort_and_account_reach_the_environment() {
        let goose = goose("bin = \"/opt/goose\"\neffort = \"max\"\naccount = \"work\"\n");
        let home = crate::config::account_home(Path::new("/data"), HarnessKind::Goose, "work");
        let own = [
            ("GOOSE_THINKING_EFFORT", "max".to_string()),
            ("GOOSE_PATH_ROOT", home.display().to_string()),
            ("GOOSE_DISABLE_KEYRING", "1".to_string()),
        ]
        .map(|(name, value)| (name.to_string(), value));

        let spawn = goose.spawn(&job(true, None));
        assert_eq!(spawn.program, PathBuf::from("/opt/goose"));
        assert_eq!(&spawn.env_set[2..], own);
        assert!(spawn.env_remove.contains(&"OPENROUTER_API_KEY".to_string()));
        assert_eq!(spawn.dirs, [home]);

        // At the screen the owner's own mode counts, so only these are set.
        let screen = goose.interactive(None, None, "hello").unwrap();
        assert_eq!(screen.env_set, own);
    }

    #[test]
    fn interactive_opens_the_screen_with_the_first_message_and_a_kept_session() {
        let own = goose("").interactive(None, None, "hello").unwrap();
        assert_eq!(
            own.args,
            [
                "run",
                "-s",
                "-t",
                "hello",
                "--provider",
                "openrouter",
                "--model",
                "google/gemini-3-pro",
            ]
        );
        assert_eq!(own.stdin, None);

        let other = goose("")
            .interactive(Some("deepseek/flash"), Some("s1"), "hello")
            .unwrap();
        assert_eq!(
            &other.args[4..],
            [
                "--provider",
                "deepseek",
                "--model",
                "flash",
                "--resume",
                "--name",
                "s1"
            ]
        );
    }

    #[test]
    fn the_captured_task_yields_whole_texts_tools_and_usage() {
        let goose = goose("");
        let step = || text("Writing the file.");

        assert_eq!(
            feed(&goose, TASK),
            [
                HarnessEvent::Started {
                    model: Some("openrouter/google/gemini-3-pro".to_string()),
                },
                step(),
                tool("tree", "."),
                step(),
                tool("shell", "type calc.py"),
                step(),
                tool("edit", "calc.py"),
                step(),
                tool("write", "test_calc.py"),
                step(),
                tool("shell", "python test_calc.py"),
                text("All done: hello.txt is there."),
                // 21,000 input tokens, 8,400 of them cache reads.
                HarnessEvent::Usage(Usage {
                    input: 12_600,
                    output: 420,
                    cache_read: 8_400,
                    cache_write: 0,
                    cost_micros: None,
                }),
            ]
        );
        assert_eq!(goose.finish(&job(true, None)), [session("onerig-r1-raw-3")]);
    }

    #[test]
    fn a_text_is_given_on_when_another_message_starts_or_the_run_ends() {
        let goose = goose("");
        goose.parse(&piece("a", "one "));
        goose.parse(&piece("a", "two"));

        assert_eq!(goose.parse(&piece("b", "three")), [text("one two")]);
        assert_eq!(
            goose.finish(&job(true, Some("kept"))),
            [text("three"), session("kept")]
        );

        // An error line ends the text too, and blank text says nothing.
        goose.parse(&piece("c", "four"));
        assert_eq!(goose.parse(r#"{"type":"error"}"#), [text("four")]);
        goose.parse(&piece("d", " \n"));
        assert!(goose.parse(r#"{"type":"error"}"#).is_empty());
    }

    #[test]
    fn a_stopped_jobs_text_does_not_reach_the_next_job() {
        let goose = goose("");
        goose.parse(&piece("a", "left over"));

        goose.spawn(&job(true, None));

        assert!(goose.finish(&job(true, None)).is_empty());
    }

    #[test]
    fn a_session_is_reported_only_when_goose_opened_and_kept_one() {
        let goose = goose("");
        assert!(goose.finish(&job(true, None)).is_empty());

        goose.parse(&piece("a", "x"));
        assert_eq!(goose.finish(&job(false, None)), [text("x")]);
    }

    #[test]
    fn a_priced_run_reports_its_cost_and_moves_cache_writes_out_of_the_input() {
        let line = json!({"type": "complete", "input_tokens": 100, "output_tokens": 5,
            "cache_read_input_tokens": 60, "cache_write_input_tokens": 30, "cost_usd": 0.0125});

        assert_eq!(
            goose("").parse(&line.to_string()),
            [HarnessEvent::Usage(Usage {
                input: 10,
                output: 5,
                cache_read: 60,
                cache_write: 30,
                cost_micros: Some(12_500),
            })]
        );
        assert!(goose("").reports_cost());

        // A zero is no price, so the lane's own `price` still applies.
        let free = r#"{"type":"complete","input_tokens":1,"cost_usd":0.0}"#;
        assert_eq!(
            goose("").parse(free),
            [HarnessEvent::Usage(Usage {
                input: 1,
                ..Usage::default()
            })]
        );
    }

    #[test]
    fn results_notices_errors_and_unknown_lines_say_nothing() {
        let goose = goose("");
        goose.parse(&piece("a", " "));
        for content in [
            json!({"type": "toolResponse", "toolResult": {"status": "success"}}),
            json!({"type": "toolRequest", "toolCall": {"status": "error", "error": "bad"}}),
            json!({"type": "systemNotification", "notificationType": "inlineMessage", "msg": "x"}),
            json!({"type": "error", "kind": "other", "message": "x"}),
            json!({"type": "thinking", "thinking": "x"}),
        ] {
            let line = json!({"type": "message", "message": {
                "id": "b", "role": "assistant", "content": [content],
            }});
            assert!(goose.parse(&line.to_string()).is_empty(), "{line}");
        }
        let from_user = json!({"type": "message", "message": {
            "id": "u", "role": "user", "content": [{"type": "text", "text": "the task"}],
        }});
        for line in [
            "not json",
            r#"{"type":"notification"}"#,
            &from_user.to_string(),
        ] {
            assert!(goose.parse(line).is_empty(), "{line}");
        }
        assert!(goose.finish(&job(false, None)).is_empty());
    }

    #[test]
    fn a_finished_run_answers_with_its_last_message_even_after_a_compaction() {
        for stream in [TASK, COMPACTED] {
            assert_eq!(
                goose("").outcome(&job(true, None), &output(0, stream, "")),
                Outcome::Done {
                    text: "All done: hello.txt is there.".to_string(),
                    structured: None,
                }
            );
        }
    }

    #[test]
    fn the_captured_failures_are_told_apart() {
        for (exit_code, stream, kind, text) in [
            // goose calls these two a success.
            (
                0,
                CREDITS,
                FailureKind::Quota,
                "goose says the provider is out of credits: Please",
            ),
            (
                0,
                EMPTY,
                FailureKind::Unknown,
                "The model returned an empty response",
            ),
            (
                1,
                AUTH,
                FailureKind::Auth,
                "Authentication error: Authentication failed",
            ),
            (
                1,
                RATE_LIMIT,
                FailureKind::Quota,
                "Rate limit exceeded: Rate limit reached",
            ),
            (
                1,
                OVERFLOW,
                FailureKind::ContextOverflow,
                "Ran into this error trying to compact",
            ),
            (
                1,
                NO_KEY,
                FailureKind::Auth,
                "error: Error Configuration value not found",
            ),
        ] {
            let (found, message) = failure(exit_code, stream, "");

            assert_eq!(found, kind, "{message}");
            assert!(message.starts_with(text), "{message}");
            assert!(!message.contains('\n'), "{message}");
        }
    }

    /// A failed run whose last error content has this kind.
    fn failed(kind: &str, message: &str) -> FailureKind {
        let content = json!({"type": "error", "kind": kind, "message": message});
        let stream = [
            json!({"type": "message", "message": {"id": "e", "role": "assistant", "content": [content]}}),
            json!({"type": "error", "error": message}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        failure(1, &stream, "").0
    }

    #[test]
    fn the_text_decides_before_the_kind() {
        let limit = "You exceeded your current quota";

        assert_eq!(failed("authentication", limit), FailureKind::Quota);
        assert_eq!(failed("contextLengthExceeded", limit), FailureKind::Quota);
        assert_eq!(failed("authentication", "Forbidden"), FailureKind::Auth);
        assert_eq!(failed("other", "Forbidden"), FailureKind::Unknown);
    }

    #[test]
    fn a_run_without_a_result_says_what_goose_wrote_or_how_it_ended() {
        let lost = "Error: No session found with name 'x'";
        assert_eq!(
            failure(1, "", lost),
            (
                FailureKind::Unknown,
                format!("goose printed no result (exit code 1): {lost}")
            )
        );

        let stopped = Output {
            exit_code: None, // ended by the signal
            ..output(0, &piece("a", "half"), "")
        };
        assert_eq!(
            goose("").outcome(&job(true, None), &stopped),
            Outcome::failed(FailureKind::Unknown, "goose printed no result (a signal)")
        );
    }

    #[test]
    fn a_schema_job_is_refused_rather_than_answered_in_prose() {
        let asked = Job {
            schema: Some("{}"),
            ..job(false, None)
        };
        let outcome = goose("").outcome(&asked, &output(0, TASK, ""));

        assert!(
            matches!(&outcome, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
                if message.contains("worker only")),
            "{outcome:?}"
        );
    }

    #[test]
    fn the_probe_wants_goose_1_64_or_newer() {
        let goose = goose("");
        assert_eq!(goose.probe_spawns()[0].args, ["--version"]);

        let probe = |code: i32, text: &str| goose.probe_result(&[output(code, text, "")]);
        for text in [" 1.64.0", "\n1.100.2\n", "2.0.0"] {
            assert_eq!(probe(0, text).unwrap().version, text.trim());
        }
        for (code, text) in [
            (0, "1.63.9"),
            (0, "1.9.0"),
            (0, "goose"),
            (0, ""),
            (1, "1.64.0"),
        ] {
            let error = probe(code, text).unwrap_err().to_string();
            assert!(error.contains("needs the goose CLI 1.64"), "{error}");
        }
        assert!(goose.probe_result(&[]).is_err());
    }

    #[test]
    fn there_is_no_quota_command_and_a_lane_idle_limit_is_kept() {
        let goose = goose("idle_timeout = \"20m\"\n");

        assert!(goose.quota_spawn().is_none());
        assert!(goose.quota_result(&output(0, "", "")).is_none());
        assert_eq!(
            goose.idle_timeout(),
            Some(std::time::Duration::from_secs(1_200))
        );
    }
}
