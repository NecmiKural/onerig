//! Hermes Agent (`hermes chat --oneshot --format stream-json`) as a worker
//! (`docs/designs/hermes/design_draft.md`). The stream shape is read from
//! upstream's `hermes_cli/stream_json.py` and checked against output recorded
//! on the owner's Windows computer (`tests/fixtures/hermes/`, see its
//! README.md). onerig does not drive it: `lanes.rs` refuses a Hermes lane
//! because a one-shot Hermes turn runs in the Hermes gateway process, which
//! onerig cannot stop (design 3.10).

use serde_json::Value;

use super::{
    Adapter, Output, Spawn, append_schema_instruction, classify_error_text, exit_message,
    first_string, json_lines, prepend_role, structured_or_done,
};
use crate::config::Lane;
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Usage,
};

/// Provisional: replaced by the texts of the captured failure runs. No bare
/// status numbers: a traceback's `line 401` must not pause the run.
const QUOTA_SIGNS: [&str; 5] = [
    "http 429",
    "rate limit",
    "rate_limit",
    "quota",
    "insufficient credits",
];
const AUTH_SIGNS: [&str; 4] = [
    "http 401",
    "unauthorized",
    "invalid api key",
    "no credential",
];

/// Commands and file tools only: no memory, delegation, clarify, web,
/// skills, cron or messaging toolsets.
const TOOLSETS: &str = "terminal,file";

/// Tool input fields that name what a tool worked on, in order of preference;
/// `search_files` has both a pattern and a folder, and the pattern says more.
const TOOL_TARGETS: [&str; 3] = ["command", "pattern", "path"];

/// Python on Windows reads and writes pipes in the ANSI code page; Hermes
/// writes its JSON lines unescaped.
const UTF8: (&str, &str) = ("PYTHONUTF8", "1");

/// A Hermes Kanban worker's variables add the board's toolset and change the
/// exit codes; a job onerig starts is no such worker.
const REMOVED_ENV: &str = "HERMES_KANBAN_*";

const REFUSED: &str = "Hermes refused onerig's command line (a Hermes older than \
                       --oneshot, --query-file, --format stream-json, --ignore-rules and \
                       --source exits like this)";

const NAME: &str = "Hermes";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hermes {
    bin: String,
    model: String,
}

impl Hermes {
    pub fn new(lane: &Lane) -> Hermes {
        Hermes {
            bin: lane.bin.clone(),
            model: lane.model.clone().unwrap_or_default(),
        }
    }

    fn command(&self, args: Vec<String>) -> Spawn {
        Spawn {
            program: self.bin.as_str().into(),
            args,
            env_set: vec![(UTF8.0.to_string(), UTF8.1.to_string())],
            env_remove: vec![REMOVED_ENV.to_string()],
            ..Spawn::default()
        }
    }

    /// `init` comes before Hermes knows its session, so both fields may be empty.
    fn init_events(&self, init: &Value) -> Vec<HarnessEvent> {
        let model = init["model"]
            .as_str()
            .filter(|model| !model.is_empty())
            .unwrap_or(&self.model);
        let started = HarnessEvent::Started {
            model: Some(model.to_string()),
        };
        std::iter::once(started)
            .chain(session_event(init))
            .collect()
    }
}

impl Adapter for Hermes {
    fn probe_spawns(&self) -> Vec<Spawn> {
        vec![self.command(vec!["--version".to_string()])]
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        let [version] = outputs else {
            return Err(ProbeError::Unsupported(
                "unexpected probe outputs".to_string(),
            ));
        };
        let line = first_line(&version.stdout);
        if version.exit_code != Some(0) || !line.bytes().any(|b| b.is_ascii_digit()) {
            return Err(ProbeError::Unsupported(format!(
                "`{} --version` gave no version",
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
        // Only workers reach Hermes; any other role gets the same call, with
        // its role prompt and schema instruction in the message. No `--yolo`:
        // Hermes's own approval of dangerous commands stays on (design 3.2).
        let mut args: Vec<String> = [
            "chat",
            "--oneshot",
            "--query-file",
            "-",
            "--format",
            "stream-json",
            "--ignore-rules",
            "--source",
            "tool",
            "-t",
            TOOLSETS,
            "-m",
            &self.model,
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
        if let Some(id) = job.resume.as_deref() {
            args.extend(["--resume".to_string(), id.to_string()]);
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

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match value["type"].as_str() {
            Some("system") if value["subtype"] == "init" => self.init_events(&value),
            // `text` deltas are left out: the runner prints and joins every
            // text event as a line of its own, and `result` repeats the reply.
            Some("tool_use") => vec![HarnessEvent::Tool {
                name: value["name"].as_str().unwrap_or_default().to_string(),
                detail: first_string(&value["input"], &TOOL_TARGETS),
            }],
            Some("result") => result_events(&value),
            _ => Vec::new(),
        }
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        let Some(result) = lines.iter().rev().find(|v| v["type"] == "result") else {
            return classify(no_result(output));
        };
        if let Some(error) = result["error"].as_str().filter(|error| !error.is_empty()) {
            return classify(error.to_string());
        }
        let code = result["exit_code"]
            .as_i64()
            .or(output.exit_code.map(i64::from));
        if code != Some(0) {
            // The stderr tail is shown but not classified: it ends with the
            // session line and may hold a traceback.
            return Outcome::failed(FailureKind::Unknown, exit_message("Hermes stopped", output));
        }
        structured_or_done(NAME, job, answer(result, &lines))
    }
}

fn session_event(line: &Value) -> Option<HarnessEvent> {
    line["session_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(|id| HarnessEvent::Session { id: id.to_string() })
}

/// The whole reply as one text event, the session, and the job's tokens.
fn result_events(result: &Value) -> Vec<HarnessEvent> {
    let text = result["text"]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(|text| HarnessEvent::Text {
            text: text.to_string(),
        });
    text.into_iter()
        .chain(session_event(result))
        .chain(result_usage(&result["tokens"]))
        .collect()
}

/// Hermes's `input` is the whole prompt, cache reads and writes included,
/// but `cost_micros` prices those separately, so they are moved out.
fn result_usage(tokens: &Value) -> Option<HarnessEvent> {
    tokens.as_object()?;
    let input = tokens["input"].as_u64().unwrap_or(0);
    let cache_read = tokens["cache_read"].as_u64().unwrap_or(0);
    let cache_write = tokens["cache_write"].as_u64().unwrap_or(0);
    Some(HarnessEvent::Usage(Usage {
        input: input.saturating_sub(cache_read.saturating_add(cache_write)),
        output: tokens["output"].as_u64().unwrap_or(0),
        cache_read,
        cache_write,
        cost_micros: None,
    }))
}

/// Exit code 2 with no stream is argparse refusing a flag, which the
/// `--version` probe cannot see.
fn no_result(output: &Output) -> String {
    let prefix = if output.exit_code == Some(2) {
        REFUSED
    } else {
        "Hermes ended without a result"
    };
    exit_message(prefix, output)
}

/// `result.text` is the whole final reply; the deltas are a fallback.
fn answer(result: &Value, lines: &[Value]) -> String {
    match result["text"].as_str().filter(|text| !text.is_empty()) {
        Some(text) => text.to_string(),
        None => lines
            .iter()
            .filter(|v| v["type"] == "text")
            .filter_map(|v| v["text"].as_str())
            .collect(),
    }
}

fn classify(message: String) -> Outcome {
    classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message)
}

fn first_line(stdout: &[String]) -> String {
    stdout
        .iter()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    //! The fixtures are real output recorded on Windows with CRLF line ends,
    //! except `error.jsonl`, which is hand-written because no capture stands
    //! for an HTTP 429.

    use super::*;
    use crate::config::{HarnessKind, Mode};
    use crate::plan::VERDICT_SCHEMA;
    use crate::prompt::REVIEWER_ROLE;
    use crate::runner::{FailureKind, Role};
    use serde_json::json;
    use std::path::PathBuf;

    const PONG: &str = include_str!("../../tests/fixtures/hermes/pong.jsonl");
    const TASK: &str = include_str!("../../tests/fixtures/hermes/task.jsonl");
    const ERROR: &str = include_str!("../../tests/fixtures/hermes/error.jsonl");
    const BAD_MODEL: &str = include_str!("../../tests/fixtures/hermes/bad-model.jsonl");
    const BAD_MODEL_ERR: &str = include_str!("../../tests/fixtures/hermes/bad-model.err");
    const NO_YOLO: &str = include_str!("../../tests/fixtures/hermes/no-yolo.jsonl");
    const NO_YOLO_ERR: &str = include_str!("../../tests/fixtures/hermes/no-yolo.err");
    const NO_HOME: &str = include_str!("../../tests/fixtures/hermes/no-home.jsonl");
    const NO_HOME_ERR: &str = include_str!("../../tests/fixtures/hermes/no-home.err");
    const NO_QUERY: &str = include_str!("../../tests/fixtures/hermes/no-query.jsonl");
    const NO_QUERY_ERR: &str = include_str!("../../tests/fixtures/hermes/no-query.err");
    const KILL: &str = include_str!("../../tests/fixtures/hermes/kill.jsonl");
    const KILL_ERR: &str = include_str!("../../tests/fixtures/hermes/kill.err");
    const SLICE1: &str = include_str!("../../tests/fixtures/hermes/slice1.jsonl");
    const UTF8_ON: &str = include_str!("../../tests/fixtures/hermes/utf8-on.jsonl");
    const UTF8_OFF: &str = include_str!("../../tests/fixtures/hermes/utf8-off.jsonl");
    const SAFE: &str = include_str!("../../tests/fixtures/hermes/safe.jsonl");

    fn lane(bin: &str) -> Lane {
        Lane {
            harness: HarnessKind::Hermes,
            bin: bin.into(),
            provider: None,
            model: Some("deepseek-v4-flash".into()),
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
            budget: None,
        }
    }

    fn hermes() -> Hermes {
        Hermes::new(&lane("hermes"))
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

    fn lines(values: &[Value]) -> String {
        values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn result(fields: Value) -> Value {
        let mut line = json!({ "type": "result", "session_id": "s1", "text": "" });
        for (key, value) in fields.as_object().unwrap() {
            line[key] = value.clone();
        }
        line
    }

    fn failed(outcome: Outcome) -> (FailureKind, String) {
        match outcome {
            Outcome::Failed { kind, message, .. } => (kind, message),
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[test]
    fn spawn_runs_a_one_shot_stream_json_chat_with_the_prompt_on_stdin() {
        let spawn = hermes().spawn(&worker());

        assert_eq!(spawn.program, PathBuf::from("hermes"));
        assert_eq!(
            spawn.args,
            [
                "chat",
                "--oneshot",
                "--query-file",
                "-",
                "--format",
                "stream-json",
                "--ignore-rules",
                "--source",
                "tool",
                "-t",
                "terminal,file",
                "-m",
                "deepseek-v4-flash",
            ]
        );
        assert!(!spawn.args.iter().any(|arg| arg == "--yolo"));
        assert_eq!(spawn.stdin.as_deref(), Some("the task"));
        assert_eq!(spawn.env_set, [("PYTHONUTF8".to_string(), "1".to_string())]);
        assert_eq!(spawn.env_remove, ["HERMES_KANBAN_*"]);
        assert!(spawn.files.is_empty());
        assert!(spawn.dirs.is_empty());
    }

    #[test]
    fn spawn_resumes_a_kept_session_and_uses_the_lanes_own_program() {
        let spawn = Hermes::new(&lane("/opt/hermes/bin/hermes")).spawn(&job(
            Role::Worker,
            None,
            Some("20261206_101500_a1b2c3"),
        ));

        assert_eq!(spawn.program, PathBuf::from("/opt/hermes/bin/hermes"));
        assert_eq!(
            spawn.args[spawn.args.len() - 2..],
            ["--resume", "20261206_101500_a1b2c3"]
        );
    }

    #[test]
    fn a_job_of_another_role_carries_its_role_prompt_and_schema_instruction() {
        let spawn = hermes().spawn(&job(Role::Reviewer, Some(VERDICT_SCHEMA), None));
        let stdin = spawn.stdin.unwrap();

        assert!(stdin.starts_with(REVIEWER_ROLE), "{stdin}");
        assert!(stdin.contains("\n\nthe task\n\n"), "{stdin}");
        assert!(stdin.ends_with(VERDICT_SCHEMA), "{stdin}");
    }

    #[test]
    fn the_pong_stream_starts_once_and_reports_the_reply_session_and_tokens_at_the_end() {
        let events: Vec<Vec<HarnessEvent>> = PONG.lines().map(|l| hermes().parse(l)).collect();

        assert_eq!(
            events,
            [
                vec![HarnessEvent::Started {
                    model: Some("deepseek-v4-flash".into())
                }],
                vec![],
                vec![
                    HarnessEvent::Text {
                        text: "pong".into()
                    },
                    HarnessEvent::Session {
                        id:
                            "local-9175f1fe263f2fa1877e3acfa5694f2d6a6f3dc3f04398e4f8c546bec81fb2bf"
                                .into()
                    },
                    HarnessEvent::Usage(Usage {
                        input: 13_468,
                        output: 4,
                        cache_read: 384,
                        cache_write: 0,
                        cost_micros: None,
                    }),
                ],
            ]
        );
    }

    #[test]
    fn init_falls_back_to_the_lanes_model_and_reports_a_known_session() {
        let adapter = Hermes::new(&Lane {
            model: Some("lane-model".into()),
            ..lane("hermes")
        });

        assert_eq!(
            adapter.parse(r#"{"type":"system","subtype":"init","model":"","session_id":"s9"}"#),
            [
                HarnessEvent::Started {
                    model: Some("lane-model".into())
                },
                HarnessEvent::Session { id: "s9".into() },
            ]
        );
        assert!(
            adapter
                .parse(r#"{"type":"system","subtype":"other","model":"m"}"#)
                .is_empty()
        );
    }

    #[test]
    fn the_task_stream_shows_each_tool_once_from_its_start_line() {
        let tools: Vec<HarnessEvent> = TASK
            .lines()
            .flat_map(|l| hermes().parse(l))
            .filter(|event| matches!(event, HarnessEvent::Tool { .. }))
            .collect();
        let tool = |name: &str, detail: &str| HarnessEvent::Tool {
            name: name.into(),
            detail: detail.into(),
        };

        assert_eq!(
            tools,
            [
                tool("read_file", "/work\\calc.py"),
                tool("read_file", "/work\\test_calc.py"),
                tool("patch", "/work\\calc.py"),
                tool("write_file", "/work\\test_calc.py"),
                tool(
                    "terminal",
                    "cd \"/work\" && python3 -m unittest test_calc -v 2>&1"
                ),
            ]
        );
    }

    #[test]
    fn a_tool_is_named_by_its_command_then_pattern_then_path() {
        let adapter = hermes();
        let detail = |input: Value| match &adapter
            .parse(&json!({ "type": "tool_use", "name": "t", "input": input }).to_string())[..]
        {
            [HarnessEvent::Tool { detail, .. }] => detail.clone(),
            other => panic!("{other:?}"),
        };

        assert_eq!(detail(json!({ "path": "a.py", "command": "ls" })), "ls");
        assert_eq!(detail(json!({ "path": "src", "pattern": "fn" })), "fn");
        assert_eq!(detail(json!({ "path": "a.py" })), "a.py");
        assert_eq!(detail(json!({ "query": "x" })), "");
        assert_eq!(
            adapter.parse(r#"{"type":"tool_use"}"#),
            [HarnessEvent::Tool {
                name: String::new(),
                detail: String::new()
            }]
        );
    }

    #[test]
    fn deltas_tool_results_unknown_lines_and_garbage_yield_nothing_and_crlf_still_parses() {
        let adapter = hermes();

        assert!(adapter.parse(r#"{"type":"text","text":"po"}"#).is_empty());
        assert!(
            adapter
                .parse(r#"{"type":"tool_result","name":"terminal","output":"ok"}"#)
                .is_empty()
        );
        assert!(adapter.parse(r#"{"type":"reasoning"}"#).is_empty());
        assert!(
            adapter
                .parse("session_id: 20261206_101500_a1b2c3")
                .is_empty()
        );
        // The process driver strips `\r` already; a Windows line must parse even so.
        assert_eq!(
            adapter.parse("{\"type\": \"system\", \"subtype\": \"init\", \"model\": \"m\"}\r"),
            [HarnessEvent::Started {
                model: Some("m".into())
            }]
        );
    }

    #[test]
    fn a_result_without_text_session_or_tokens_reports_only_what_it_has() {
        let adapter = hermes();

        assert_eq!(
            adapter.parse(r#"{"type":"result","session_id":"","text":"","tokens":{}}"#),
            [HarnessEvent::Usage(Usage::default())]
        );
        assert!(
            adapter
                .parse(r#"{"type":"result","text":"","tokens":null}"#)
                .is_empty()
        );
        assert_eq!(
            adapter.parse(r#"{"type":"result","tokens":{"input":10,"cache_read":30}}"#),
            [HarnessEvent::Usage(Usage {
                input: 0,
                cache_read: 30,
                ..Usage::default()
            })]
        );
    }

    #[test]
    fn the_input_count_leaves_out_both_cache_reads_and_cache_writes() {
        // Upstream's `input` is `session_prompt_tokens`: input + cache_read + cache_write.
        assert_eq!(
            hermes().parse(
                r#"{"type":"result","tokens":{"input":100,"output":7,"cache_read":30,"cache_write":20}}"#
            ),
            [HarnessEvent::Usage(Usage {
                input: 50,
                output: 7,
                cache_read: 30,
                cache_write: 20,
                cost_micros: None,
            })]
        );
    }

    #[test]
    fn a_completed_turn_is_done_with_the_results_whole_reply() {
        assert_eq!(
            hermes().outcome(&worker(), &out(PONG, Some(0), "")),
            Outcome::Done {
                text: "pong".into(),
                structured: None
            }
        );
        // The joined text deltas start with two newlines and miss one newline
        // inside the reply; result.text is the reply kept.
        assert_eq!(
            hermes().outcome(&worker(), &out(TASK, Some(0), "")),
            Outcome::Done {
                text: "Done.\n\n- calc.py: added `subtract(a, b)` returning `a - b`.\n\
                       - test_calc.py: created (didn't exist) with two unittest cases \
                       \u{2014} 5-3=2 and 3-5=-2.\n\
                       - Test run: `python3 -m unittest test_calc -v` \u{2192} Ran 2 tests, OK."
                    .into(),
                structured: None
            }
        );
    }

    #[test]
    fn a_bad_model_failure_is_reported_with_the_providers_message() {
        let expected_error = "HTTP 400: Model no-such-model-xyz isn't included in OpenCode Go. \
                              See the models it includes at https://opencode.ai/console/go.";

        assert_eq!(
            hermes().parse(BAD_MODEL.lines().next().unwrap()),
            [HarnessEvent::Started {
                model: Some("no-such-model-xyz".into())
            }]
        );
        assert_eq!(
            failed(hermes().outcome(&worker(), &out(BAD_MODEL, Some(1), BAD_MODEL_ERR))),
            (FailureKind::Unknown, expected_error.into())
        );
    }

    #[test]
    fn a_blocked_tool_result_still_completes_the_turn() {
        let last: Value = serde_json::from_str(NO_YOLO.lines().last().unwrap()).unwrap();
        let text = last["text"].as_str().unwrap();
        assert!(
            text.starts_with("Added `multiply(a, b)` to calc.py"),
            "{text}"
        );

        assert_eq!(
            hermes().outcome(&worker(), &out(NO_YOLO, Some(0), NO_YOLO_ERR)),
            Outcome::Done {
                text: text.into(),
                structured: None
            }
        );
    }

    #[test]
    fn a_broken_install_with_no_stream_names_the_module_error() {
        let (kind, message) =
            failed(hermes().outcome(&worker(), &out(NO_HOME, Some(1), NO_HOME_ERR)));

        assert_eq!(kind, FailureKind::Unknown);
        assert_eq!(
            message,
            format!(
                "Hermes ended without a result (exit code 1): {}",
                NO_HOME_ERR.trim()
            )
        );
        assert!(
            message.ends_with("ModuleNotFoundError: No module named 'ruamel'"),
            "{message}"
        );
    }

    #[test]
    fn a_missing_query_is_refused_as_an_old_hermes() {
        assert_eq!(
            failed(hermes().outcome(&worker(), &out(NO_QUERY, Some(2), NO_QUERY_ERR))),
            (
                FailureKind::Unknown,
                format!(
                    "{REFUSED} (exit code 2): Error: --format stream-json requires -q/--query."
                )
            )
        );
    }

    #[test]
    fn a_killed_run_stops_after_a_tool_use_with_no_result_and_no_session() {
        let events: Vec<HarnessEvent> = KILL.lines().flat_map(|l| hermes().parse(l)).collect();
        let tool = |name: &str, detail: &str| HarnessEvent::Tool {
            name: name.into(),
            detail: detail.into(),
        };

        assert_eq!(
            events,
            [
                HarnessEvent::Started {
                    model: Some("deepseek-v4-flash".into())
                },
                tool(
                    "terminal",
                    "python -c \"import time; [print(i, flush=True) or time.sleep(1) for i in \
                     range(90)]\" > ticks.txt"
                ),
                tool("write_file", "/work\\ticks.py"),
                tool(
                    "terminal",
                    "cd \"/work\" && time python ticks.py > ticks.txt"
                ),
            ]
        );
        assert_eq!(
            failed(hermes().outcome(&worker(), &out(KILL, None, KILL_ERR))),
            (
                FailureKind::Unknown,
                format!(
                    "Hermes ended without a result (a signal): {}",
                    KILL_ERR.trim()
                )
            )
        );
    }

    #[test]
    fn the_slice_one_command_line_reads_one_file_and_replies_heron() {
        let tools: Vec<HarnessEvent> = SLICE1
            .lines()
            .flat_map(|l| hermes().parse(l))
            .filter(|event| matches!(event, HarnessEvent::Tool { .. }))
            .collect();

        assert_eq!(
            tools,
            [HarnessEvent::Tool {
                name: "read_file".into(),
                detail: "notes.txt".into()
            }]
        );
        assert_eq!(
            hermes().outcome(&worker(), &out(SLICE1, Some(0), "")),
            Outcome::Done {
                text: "heron".into(),
                structured: None
            }
        );
    }

    #[test]
    fn utf8_output_keeps_the_reply_intact_with_and_without_pythonutf8() {
        for stream in [UTF8_OFF, UTF8_ON] {
            assert_eq!(
                hermes().outcome(&worker(), &out(stream, Some(0), "")),
                Outcome::Done {
                    text: "héron ✓ 鷺".into(),
                    structured: None
                }
            );
        }
    }

    #[test]
    fn safe_mode_names_the_model_on_its_init_line() {
        assert_eq!(
            hermes().parse(SAFE.lines().next().unwrap()),
            [HarnessEvent::Started {
                model: Some("deepseek-v4.1-flash".into())
            }]
        );
    }

    #[test]
    fn an_empty_result_text_falls_back_to_the_deltas_joined_byte_for_byte() {
        let stream = lines(&[
            json!({ "type": "text", "text": "po" }),
            json!({ "type": "text", "text": " ng\n" }),
            result(json!({ "exit_code": 0 })),
        ]);

        assert_eq!(
            hermes().outcome(&worker(), &out(&stream, Some(0), "")),
            Outcome::Done {
                text: "po ng\n".into(),
                structured: None
            }
        );
    }

    #[test]
    fn a_rate_limit_error_is_a_quota_failure() {
        assert_eq!(
            failed(hermes().outcome(&worker(), &out(ERROR, Some(1), ""))),
            (
                FailureKind::Quota,
                "HTTP 429: Rate limit exceeded for deepseek-v4-flash".into()
            )
        );
    }

    #[test]
    fn a_missing_or_refused_credential_is_an_auth_failure() {
        for error in [
            "HTTPStatusError: HTTP 401 Unauthorized",
            "no credential is configured for it",
        ] {
            let stream = lines(&[result(json!({ "exit_code": 1, "error": error }))]);
            let (kind, message) = failed(hermes().outcome(&worker(), &out(&stream, Some(1), "")));

            assert_eq!(kind, FailureKind::Auth);
            assert_eq!(message, error);
        }
    }

    #[test]
    fn a_non_zero_exit_code_without_an_error_fails_with_the_stderr_tail_unread() {
        let stream = lines(&[result(json!({ "exit_code": 130, "text": "half" }))]);
        let stderr = "File \"agent.py\", line 401, in run: HTTP 429 seen earlier\nsession_id: s1";

        assert_eq!(
            failed(hermes().outcome(&worker(), &out(&stream, Some(130), stderr))),
            (
                FailureKind::Unknown,
                format!("Hermes stopped (exit code 130): {stderr}")
            )
        );
    }

    #[test]
    fn an_error_fails_the_turn_even_with_exit_code_zero_and_an_empty_error_does_not() {
        let errored = lines(&[result(json!({ "exit_code": 0, "error": "boom" }))]);
        let empty = lines(&[result(json!({ "exit_code": 0, "error": "", "text": "ok" }))]);

        assert_eq!(
            failed(hermes().outcome(&worker(), &out(&errored, Some(0), ""))),
            (FailureKind::Unknown, "boom".into())
        );
        assert_eq!(
            hermes().outcome(&worker(), &out(&empty, Some(0), "")),
            Outcome::Done {
                text: "ok".into(),
                structured: None
            }
        );
    }

    #[test]
    fn a_result_without_an_exit_code_is_judged_by_the_process() {
        let stream = lines(&[result(json!({ "text": "ok" }))]);

        assert_eq!(
            hermes().outcome(&worker(), &out(&stream, Some(0), "")),
            Outcome::Done {
                text: "ok".into(),
                structured: None
            }
        );
        assert_eq!(
            failed(hermes().outcome(&worker(), &out(&stream, Some(1), ""))).0,
            FailureKind::Unknown
        );
    }

    #[test]
    fn exit_code_two_without_a_stream_names_the_flags_an_older_hermes_lacks() {
        let stderr = "hermes: error: unrecognized arguments: --ignore-rules";
        let (kind, message) = failed(hermes().outcome(&worker(), &out("", Some(2), stderr)));

        assert_eq!(kind, FailureKind::Unknown);
        assert!(
            message.starts_with("Hermes refused onerig's command line (a Hermes older than"),
            "{message}"
        );
        assert!(
            message.ends_with(&format!("(exit code 2): {stderr}")),
            "{message}"
        );
    }

    #[test]
    fn without_a_result_the_stderr_is_classified() {
        let crash = "Traceback (most recent call last):\n  File \"cli.py\", line 401, in main";

        assert_eq!(
            failed(hermes().outcome(&worker(), &out("", Some(1), crash))),
            (
                FailureKind::Unknown,
                format!("Hermes ended without a result (exit code 1): {crash}")
            )
        );
        assert_eq!(
            failed(hermes().outcome(&worker(), &out("", None, "HTTP 429 Too Many Requests"))).0,
            FailureKind::Quota
        );
        assert_eq!(
            failed(hermes().outcome(&worker(), &out("", Some(1), "Invalid API key"))).0,
            FailureKind::Auth
        );
    }

    #[test]
    fn a_schema_job_needs_a_json_object_in_the_reply() {
        let schema_job = job(Role::Reviewer, Some(VERDICT_SCHEMA), None);
        let with_json = lines(&[result(
            json!({ "exit_code": 0, "text": "{\"verdict\":\"accept\"}" }),
        )]);

        assert_eq!(
            hermes().outcome(&schema_job, &out(&with_json, Some(0), "")),
            Outcome::Done {
                text: "{\"verdict\":\"accept\"}".into(),
                structured: Some(json!({ "verdict": "accept" }))
            }
        );
        assert_eq!(
            failed(hermes().outcome(&schema_job, &out(PONG, Some(0), ""))),
            (
                FailureKind::Unknown,
                "Hermes gave no structured answer".into()
            )
        );
    }

    #[test]
    fn the_probe_reads_the_first_line_of_hermes_version() {
        let adapter = hermes();
        let spawns = adapter.probe_spawns();

        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].program, PathBuf::from("hermes"));
        assert_eq!(spawns[0].args, ["--version"]);
        assert_eq!(
            adapter.probe_result(&[out("\nHermes Agent v0.24.0\nPython 3.12", Some(0), "")]),
            Ok(Probe {
                version: "Hermes Agent v0.24.0".into()
            })
        );
    }

    #[test]
    fn a_failed_or_versionless_probe_is_unsupported() {
        let adapter = hermes();
        let unsupported = |outputs: &[Output]| {
            matches!(
                adapter.probe_result(outputs),
                Err(ProbeError::Unsupported(_))
            )
        };

        assert!(unsupported(&[out("Hermes Agent v0.24.0", Some(1), "")]));
        assert!(unsupported(&[out("Hermes Agent", Some(0), "")]));
        assert!(unsupported(&[out("", Some(0), "")]));
        assert!(unsupported(&[]));
        assert!(unsupported(&[out("1", Some(0), ""), out("1", Some(0), "")]));
    }

    #[test]
    fn slice_one_has_no_quota_cost_interactive_screen_or_own_idle_limit() {
        let adapter = hermes();

        assert_eq!(adapter.quota_spawn(), None);
        assert_eq!(adapter.quota_result(&out("{}", Some(0), "")), None);
        assert!(!adapter.reports_cost());
        assert_eq!(adapter.interactive(Some("m"), Some("s"), "hi"), None);
        assert_eq!(adapter.idle_timeout(), None);
    }
}
