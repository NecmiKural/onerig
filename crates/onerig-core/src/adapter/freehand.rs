//! Freehand (`freehand -p - --json`) as a worker. The event schema is read
//! from the installed 0.1.5 and checked against a recorded run
//! (`tests/fixtures/freehand/`, see its README.md for the command and for what
//! is still uncaptured). Freehand has no JSON-schema flag, so `lanes.rs`
//! refuses a Freehand lane for the planner and the reviewer: a worker's answer
//! is prose, and only a worker may answer in prose.

use serde_json::Value;

use super::{
    Adapter, Output, Spawn, classify_error_text, exit_message, first_string, json_lines, usd_micros,
};
use crate::config::Lane;
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Usage,
};

const NAME: &str = "Freehand";

/// The event schema this adapter reads. A `session` line naming another number
/// is a Freehand this adapter does not know, and its lines are left alone
/// rather than half-read.
const SCHEMA: u64 = 1;

/// A `base_url` on a Freehand lane means an OpenAI-compatible endpoint, which
/// is the provider Freehand's own `--provider` names for it, and the variable
/// its key is read from.
const GATEWAY_PROVIDER: &str = "openai-chat";
const KEY_VAR: &str = "OPENAI_API_KEY";

/// A finished run says its own status; the texts below cover the failures that
/// arrive as an `error` result before the harness classified them. The help
/// names one status for a spent allowance, which is checked by name, not by
/// these signs.
const QUOTA_SIGNS: [&str; 5] = [
    "usage limit",
    "rate limit",
    "429",
    "quota",
    "insufficient credit",
];
const AUTH_SIGNS: [&str; 5] = [
    "401",
    "not signed in",
    "no api key",
    "unauthorized",
    "invalid api key",
];

/// Tool input fields that name what the tool worked on, in order of preference;
/// the command says more about a shell call than its one-line description.
const TOOL_TARGETS: [&str; 3] = ["command", "description", "path"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freehand {
    bin: String,
    model: String,
    base_url: Option<String>,
    effort: Option<&'static str>,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
}

impl Freehand {
    pub fn new(lane: &Lane) -> Freehand {
        Freehand {
            bin: lane.bin.clone(),
            model: lane.model.clone().unwrap_or_default(),
            base_url: lane.base_url.clone(),
            effort: lane.effort.map(crate::config::Effort::as_str),
            idle_timeout: lane.idle_timeout,
        }
    }

    fn command(&self, args: Vec<String>) -> Spawn {
        Spawn {
            program: self.bin.as_str().into(),
            args,
            ..Spawn::default()
        }
    }

    /// One `--json` line to the events onerig shows. Freehand streams a small
    /// `text` delta per token group, so a reply arrives as many events, and its
    /// `result` line is where the usage sits.
    fn events(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        if value["type"].as_str() == Some("session") && value["schema"].as_u64() != Some(SCHEMA) {
            return Vec::new();
        }
        match value["type"].as_str() {
            Some("session") => {
                let mut events = vec![HarnessEvent::Started {
                    model: Some(self.model.clone()),
                }];
                if let Some(id) = value["id"].as_str().filter(|id| !id.is_empty()) {
                    events.push(HarnessEvent::Session { id: id.to_string() });
                }
                events
            }
            Some("text") => value["delta"]
                .as_str()
                .filter(|delta| !delta.is_empty())
                .map(|delta| HarnessEvent::Text {
                    text: delta.to_string(),
                })
                .into_iter()
                .collect(),
            Some("tool_start") => {
                let name = value["name"].as_str().unwrap_or("tool").to_string();
                let detail = first_string(&value["args"], &TOOL_TARGETS);
                vec![HarnessEvent::Tool { name, detail }]
            }
            Some("result") => usage_of(&value)
                .map(|usage| vec![HarnessEvent::Usage(usage)])
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

/// The usage block of a `result` line: Freehand counts a run's own calls and
/// tokens, and says what they cost in dollars.
fn usage_of(result: &Value) -> Option<Usage> {
    result["usage"].as_object()?;
    let usage = &result["usage"];
    Some(Usage {
        input: usage["input_tokens"].as_u64().unwrap_or(0),
        output: usage["output_tokens"].as_u64().unwrap_or(0),
        cache_read: usage["cached_tokens"].as_u64().unwrap_or(0),
        cache_write: usage["cache_write_tokens"].as_u64().unwrap_or(0),
        cost_micros: usage["cost_usd"].as_f64().and_then(usd_micros),
    })
}

/// The last `result` line of a finished run, if it printed one.
fn result_of(output: &Output) -> Option<Value> {
    json_lines(&output.stdout)
        .into_iter()
        .rfind(|value| value["type"].as_str() == Some("result"))
}

impl Adapter for Freehand {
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
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_string())
            .unwrap_or_default();
        let named = line
            .strip_prefix("freehand ")
            .unwrap_or(&line)
            .trim()
            .to_string();
        if version.exit_code != Some(0) || !named.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(ProbeError::Unsupported(format!(
                "`{} --version` gave no version",
                self.bin
            )));
        }
        Ok(Probe { version: named })
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        // Freehand has no quota command; a spent allowance arrives as a
        // `result` with the status `stopped_usage_limit`.
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        // `-p -` reads the task from stdin, so a hand-over of any size reaches
        // the harness without an argument limit.
        let mut args: Vec<String> = ["-p", "-", "--json"]
            .iter()
            .map(|arg| (*arg).to_string())
            .collect();
        if !self.model.is_empty() {
            args.push("--model".to_string());
            args.push(self.model.clone());
        }
        if let Some(effort) = self.effort {
            args.push("--effort".to_string());
            args.push(effort.to_string());
        }
        if let Some(base_url) = &self.base_url {
            args.extend(
                [
                    "--provider",
                    GATEWAY_PROVIDER,
                    "--api-base",
                    base_url.as_str(),
                    "--api-key-env",
                    KEY_VAR,
                ]
                .iter()
                .map(|arg| (*arg).to_string()),
            );
        }
        // A kept session continues with this job's message as its next turn.
        if let Some(id) = job.resume.as_deref() {
            args.push("--resume".to_string());
            args.push(id.to_string());
        }
        Spawn {
            stdin: Some(job.prompt.clone()),
            ..self.command(args)
        }
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        self.events(line)
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let Some(result) = result_of(output) else {
            return Outcome::failed(
                FailureKind::Unknown,
                format!(
                    "{NAME} printed no result; {}",
                    exit_message("it ended with", output)
                ),
            );
        };
        let summary = result["summary"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_string();
        match result["status"].as_str() {
            Some("done") => {
                if job.schema.is_some() {
                    return Outcome::failed(
                        FailureKind::Unknown,
                        format!("{NAME} has no schema flag, so it cannot answer in one"),
                    );
                }
                Outcome::Done {
                    text: summary,
                    structured: None,
                }
            }
            Some("stopped_usage_limit") => Outcome::failed(
                FailureKind::Quota,
                format!("{NAME} stopped at its usage limit: {summary}"),
            ),
            Some("error") => classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, summary),
            Some("interrupted") => {
                Outcome::failed(FailureKind::Unknown, "freehand was interrupted")
            }
            other => Outcome::failed(
                FailureKind::Unknown,
                format!("{NAME} ended with status {}", other.unwrap_or("none")),
            ),
        }
    }

    fn reports_cost(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Effort;

    /// The run recorded in `tests/fixtures/freehand/note.jsonl`: a real
    /// Freehand 0.1.5 stream, unedited.
    const CAPTURE: &str = include_str!("../../tests/fixtures/freehand/note.jsonl");

    fn lane() -> Lane {
        Lane {
            harness: crate::config::HarnessKind::Freehand,
            bin: "freehand".into(),
            provider: None,
            model: Some("gpt-5-codex".into()),
            base_url: None,
            account: None,
            effort: None,
            ultracode: false,
            mode: crate::config::Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: false,
            script: None,
            command: Vec::new(),
            probe: None,
            quota_signs: Vec::new(),
            auth_signs: Vec::new(),
            idle_timeout: None,
            price: None,
            budget: None,
        }
    }

    fn job() -> Job {
        Job {
            role: crate::runner::Role::Worker,
            prompt: "the task".to_string(),
            cwd: std::path::PathBuf::from("/r"),
            run_dir: std::path::PathBuf::from("/r/.onerig/runs/r1"),
            raw_log: std::path::PathBuf::from("/r/.onerig/runs/r1/w1.jsonl"),
            schema: None,
            resume: None,
            persist: false,
            yolo: false,
        }
    }

    fn events(stream: &str) -> Vec<HarnessEvent> {
        let freehand = Freehand::new(&lane());
        stream
            .lines()
            .flat_map(|line| freehand.parse(line))
            .collect()
    }

    #[test]
    fn a_worker_reads_its_task_on_stdin_and_asks_for_json() {
        let spawn = Freehand::new(&lane()).spawn(&job());

        assert_eq!(spawn.program, std::path::PathBuf::from("freehand"));
        assert_eq!(spawn.args, ["-p", "-", "--json", "--model", "gpt-5-codex"]);
        assert_eq!(spawn.stdin.as_deref(), Some("the task"));
        assert!(spawn.files.is_empty());
        assert!(spawn.dirs.is_empty());
        assert!(spawn.env_set.is_empty());
    }

    #[test]
    fn a_gateway_lane_names_its_endpoint_and_the_variable_the_key_comes_from() {
        let mut lane = lane();
        lane.base_url = Some("http://localhost:11434/v1".to_string());
        lane.effort = Some(Effort::High);

        let spawn = Freehand::new(&lane).spawn(&job());

        assert_eq!(
            spawn.args,
            [
                "-p",
                "-",
                "--json",
                "--model",
                "gpt-5-codex",
                "--effort",
                "high",
                "--provider",
                "openai-chat",
                "--api-base",
                "http://localhost:11434/v1",
                "--api-key-env",
                "OPENAI_API_KEY",
            ]
        );
    }

    #[test]
    fn a_kept_session_continues_with_this_jobs_message() {
        let mut job = job();
        job.resume = Some("20261214-071856-5c181d".to_string());

        let spawn = Freehand::new(&lane()).spawn(&job);

        assert_eq!(
            spawn.args,
            [
                "-p",
                "-",
                "--json",
                "--model",
                "gpt-5-codex",
                "--resume",
                "20261214-071856-5c181d",
            ]
        );
        assert_eq!(spawn.stdin.as_deref(), Some("the task"));
    }

    #[test]
    fn the_captured_stream_yields_a_started_session_text_tools_and_usage() {
        let events = events(CAPTURE);

        assert!(matches!(
            events.first(),
            Some(HarnessEvent::Started { model }) if model.as_deref() == Some("gpt-5-codex")
        ));
        assert!(matches!(
            &events[1],
            HarnessEvent::Session { id } if id == "20261214-071856-5c181d"
        ));
        let tool = events
            .iter()
            .find_map(|event| match event {
                HarnessEvent::Tool { name, detail } => Some((name.as_str(), detail.as_str())),
                _ => None,
            })
            .expect("a tool call");
        assert_eq!(tool.0, "bash");
        assert!(tool.1.contains("note.txt"), "the command names the file");
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(!text.is_empty(), "the reply arrives as deltas");
        let usage = events
            .iter()
            .find_map(|event| match event {
                HarnessEvent::Usage(usage) => Some(*usage),
                _ => None,
            })
            .expect("the result line carries the usage");
        assert_eq!(usage.input, 5_813);
        assert_eq!(usage.output, 225);
        assert_eq!(usage.cache_read, 0);
        assert_eq!(usage.cost_micros, Some(0));
    }

    #[test]
    fn a_model_call_a_tool_end_and_an_unknown_line_say_nothing() {
        let freehand = Freehand::new(&lane());

        assert!(
            freehand
                .parse(r#"{"type": "model_call", "turn": 3}"#)
                .is_empty()
        );
        assert!(
            freehand
                .parse(r#"{"type": "tool_end", "name": "bash", "result": "[exit 0, 0.1s]"}"#)
                .is_empty()
        );
        assert!(freehand.parse("not json at all").is_empty());
        assert!(freehand.parse(r#"{"type": "something_new"}"#).is_empty());
    }

    #[test]
    fn a_session_from_another_schema_is_left_alone() {
        let freehand = Freehand::new(&lane());

        assert!(
            freehand
                .parse(r#"{"type": "session", "schema": 2, "id": "x"}"#)
                .is_empty()
        );
        assert!(
            freehand
                .parse(r#"{"type": "text", "delta": "still read"}"#)
                .len()
                == 1
        );
    }

    #[test]
    fn a_done_result_is_the_summary_and_the_usage_comes_beside_it() {
        let output = Output {
            exit_code: Some(0),
            stdout: CAPTURE.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        };

        let outcome = Freehand::new(&lane()).outcome(&job(), &output);

        let Outcome::Done { text, structured } = outcome else {
            panic!("expected a done outcome, got {outcome:?}");
        };
        assert!(
            text.contains("(hangup and a job should keep running)"),
            "{text}"
        );
        assert!(structured.is_none());
    }

    #[test]
    fn a_spent_allowance_pauses_the_run() {
        let output = Output {
            exit_code: Some(1),
            stdout: vec![
                r#"{"type":"result","status":"stopped_usage_limit","summary":"usage limit reached, resets at 18:00"}"#
                    .to_string(),
            ],
            stderr_tail: String::new(),
        };

        let outcome = Freehand::new(&lane()).outcome(&job(), &output);

        assert!(matches!(
            outcome,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
    }

    #[test]
    fn a_missing_key_is_an_auth_failure_and_the_exit_code_is_kept() {
        let output = Output {
            exit_code: Some(2),
            stdout: vec![
                r#"{"type":"result","status":"error","summary":"Not signed in. Save an API key with `freehand login openai`."}"#
                    .to_string(),
            ],
            stderr_tail: String::new(),
        };

        let outcome = Freehand::new(&lane()).outcome(&job(), &output);

        assert!(matches!(
            outcome,
            Outcome::Failed {
                kind: FailureKind::Auth,
                ..
            }
        ));
    }

    #[test]
    fn a_run_that_printed_nothing_says_how_it_exited() {
        let output = Output {
            exit_code: Some(1),
            stdout: Vec::new(),
            stderr_tail: "OSError: no such file".to_string(),
        };

        let outcome = Freehand::new(&lane()).outcome(&job(), &output);

        let Outcome::Failed { message, .. } = outcome else {
            panic!("expected a failure");
        };
        assert!(message.contains("printed no result"), "{message}");
        assert!(message.contains("exit code 1"), "{message}");
    }

    #[test]
    fn a_schema_job_is_refused_rather_than_answered_in_prose() {
        let mut job = job();
        job.schema = Some("{}");
        let output = Output {
            exit_code: Some(0),
            stdout: vec![
                r#"{"type":"result","status":"done","summary":"prose","usage":{"input_tokens":1}}"#
                    .to_string(),
            ],
            stderr_tail: String::new(),
        };

        let outcome = Freehand::new(&lane()).outcome(&job, &output);

        assert!(matches!(
            outcome,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn the_probe_reads_the_version_and_refuses_a_line_without_one() {
        let freehand = Freehand::new(&lane());

        let ok = Output {
            exit_code: Some(0),
            stdout: vec!["freehand 0.1.5".to_string()],
            stderr_tail: String::new(),
        };
        assert_eq!(freehand.probe_result(&[ok]).unwrap().version, "0.1.5");

        let bad = Output {
            exit_code: Some(0),
            stdout: vec!["no version here".to_string()],
            stderr_tail: String::new(),
        };
        assert!(freehand.probe_result(&[bad]).is_err());
    }
}
