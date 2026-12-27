//! The `pi` CLI against an OpenAI-compatible proxy, as a worker (design
//! sections 10.1 and 10.2). pi's behaviour is documented but not yet observed
//! on this machine, so every test below is built from JSON lines by hand.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    Adapter, Output, Spawn, classify_error_text, first_string, json_lines, overflow, usd_micros,
};
use crate::config::Lane;
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Role, Usage,
};

const QUOTA_SIGNS: [&str; 7] = [
    "peruserthrottled",
    "throttl",
    "quota",
    "rate limit",
    "429",
    "budget has been exceeded",
    "budget_exceeded",
];
const AUTH_SIGNS: [&str; 6] = [
    "401",
    "403",
    "unauthorized",
    "sign in",
    "login",
    "invalid proxy server token",
];

/// `@mariozechner/pi-ai` 0.73.1's `OVERFLOW_PATTERNS`
/// (`dist/utils/overflow.js`), each as the pieces that must appear in order.
const OVERFLOW_PHRASES: &[&[&str]] = &[
    &["prompt is too long"],
    &["request_too_large"],
    &["input is too long for requested model"],
    &["exceeds the context window"],
    &["input token count", "exceeds the maximum"],
    &["maximum prompt length is "],
    &["reduce the length of the messages"],
    &["maximum context length is ", " tokens"],
    &["exceeds the limit of "],
    &["exceeds the available context size"],
    &["greater than the context length"],
    &["context window exceeds limit"],
    &["exceeded model token limit"],
    &["too large for model with "],
    &["model_context_window_exceeded"],
    &["prompt too long; exceeded"],
    &["context_length_exceeded"],
    &["context length exceeded"],
    &["too many tokens"],
    &["token limit exceeded"],
];

/// pi's `NON_OVERFLOW_PATTERNS` (0.73.1), but for its two throttling
/// prefixes (shared, in `overflow.rs`), plus five onerig adds because a daily
/// token or spend limit must stay Quota; they win over the list above.
const NON_OVERFLOW_PHRASES: &[&[&str]] = &[
    &["rate limit"],
    &["too many requests"],
    &["quota"],
    &["billing"],
    &["insufficient"],
    &["credit"],
    &["budget"],
];

const PROVIDER: &str = "onerig";
const TOOLS: &str = "read,grep,find,ls,edit,write";
const FINAL_MESSAGE: &str = "Follow the onerig task above.";
const HOME_VARIABLE: &str = "PI_CODING_AGENT_DIR";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pi {
    bin: String,
    model: String,
    base_url: String,
    /// The lane's own pi agent directory, holding `models.json`.
    home: PathBuf,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
}

impl Pi {
    /// `data_home` is onerig's data directory; the lane's pi home goes below it.
    pub fn new(name: &str, lane: &Lane, data_home: &Path) -> Pi {
        Pi {
            bin: lane.bin.clone(),
            model: lane.model.clone().unwrap_or_default(),
            base_url: lane.base_url.clone().unwrap_or_default(),
            home: data_home.join("onerig").join("pi").join(name),
            idle_timeout: lane.idle_timeout,
        }
    }

    /// One provider named `onerig` that points pi at the lane's proxy.
    fn models_json(&self) -> String {
        json!({
            "providers": {
                "onerig": {
                    "baseUrl": self.base_url,
                    "api": "openai-completions",
                    "apiKey": "not-needed",
                    "compat": {
                        "supportsDeveloperRole": false,
                        "supportsReasoningEffort": false,
                        "supportsUsageInStreaming": false,
                    },
                    "models": [{ "id": self.model, "name": format!("{} through onerig", self.model) }],
                }
            }
        })
        .to_string()
    }

    fn models_file(&self) -> (PathBuf, String) {
        (self.home.join("models.json"), self.models_json())
    }

    fn command(&self, args: Vec<String>) -> Spawn {
        Spawn {
            program: self.bin.as_str().into(),
            args,
            env_set: vec![(HOME_VARIABLE.to_string(), self.home.display().to_string())],
            files: vec![self.models_file()],
            ..Spawn::default()
        }
    }
}

impl Adapter for Pi {
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        self.idle_timeout
    }
    fn probe_spawns(&self) -> Vec<Spawn> {
        vec![
            self.command(vec!["--version".to_string()]),
            self.command(vec!["--list-models".to_string(), PROVIDER.to_string()]),
        ]
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        let [version, models] = outputs else {
            return Err(ProbeError::Unsupported(
                "unexpected probe outputs".to_string(),
            ));
        };
        if version.exit_code != Some(0) {
            return Err(ProbeError::Unsupported(format!(
                "`{} --version` failed",
                self.bin
            )));
        }
        let listed = models.exit_code == Some(0)
            && models.stdout.iter().any(|line| line.contains(&self.model));
        if !listed {
            return Err(ProbeError::Unsupported(format!(
                "model {} is not listed by pi for {}",
                self.model, self.base_url
            )));
        }
        Ok(Probe {
            version: first_line(&version.stdout),
        })
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        // Planner and reviewer jobs never reach pi; should one, it gets the
        // same call.
        // A worker sees only onerig's prompt: none of the owner's skills,
        // extensions, MCP servers, templates or AGENTS.md files, and no
        // trust-gated files of a cloned project.
        let persist = job.role == Role::Worker && job.persist;
        let mut args: Vec<String> = ["--mode", "json"].iter().map(|a| a.to_string()).collect();
        if persist {
            args.extend(["--session-dir".to_string(), self.home.display().to_string()]);
        } else {
            args.push("--no-session".to_string());
        }
        if let Some(id) = job.resume.as_deref() {
            args.extend(["--session".to_string(), id.to_string()]);
        }
        args.extend(
            [
                "--no-skills",
                "--no-extensions",
                "--no-mcp",
                "--no-prompt-templates",
                "--no-context-files",
                "--no-approve",
                "--provider",
                PROVIDER,
                "--model",
                &self.model,
                "--tools",
                TOOLS,
            ]
            .iter()
            .map(|arg| arg.to_string()),
        );
        args.push(FINAL_MESSAGE.to_string());
        Spawn {
            stdin: Some(job.prompt.clone()),
            ..self.command(args)
        }
    }

    fn interactive(
        &self,
        model: Option<&str>,
        session: Option<&str>,
        prompt: &str,
    ) -> Option<Spawn> {
        // The lane's own agent directory and provider, as its jobs have them.
        let mut args: Vec<String> = vec![
            "--session-dir".to_string(),
            self.home.display().to_string(),
            "--provider".to_string(),
            PROVIDER.to_string(),
        ];
        if let Some(model) = model {
            args.extend(["--model".to_string(), model.to_string()]);
        }
        if let Some(id) = session {
            args.extend(["--session".to_string(), id.to_string()]);
        }
        args.push(prompt.to_string());
        Some(self.command(args))
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let event = match value["type"].as_str() {
            Some("session") => value["id"]
                .as_str()
                .map(|id| HarnessEvent::Session { id: id.to_string() }),
            // pi 1.5.0 puts a tool's arguments in `tool_execution_start`; its
            // `tool_execution_end` carries only the result. Counting both would
            // print every tool twice, so the line comes from the start.
            Some("tool_execution_start") => Some(HarnessEvent::Tool {
                name: value["toolName"].as_str().unwrap_or_default().to_string(),
                detail: first_string(&value["args"], &["path", "command", "pattern"]),
            }),
            // Once per job: every assistant turn opens its own message_start.
            Some("agent_start") => Some(HarnessEvent::Started {
                model: Some(self.model.clone()),
            }),
            // The same usage repeats on message_update, turn_end and agent_end;
            // only the assistant's own message_end counts, once per turn.
            Some("message_end") if value["message"]["role"] == "assistant" => {
                message_usage(&value["message"]["usage"])
            }
            _ => None,
        };
        event.into_iter().collect()
    }

    fn outcome(&self, _job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        let Some(answer) = last_assistant_message(&lines) else {
            return classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, unanswered(output));
        };
        if output.exit_code == Some(0) && answer["stopReason"] == "stop" {
            return Outcome::Done {
                text: text_blocks(answer),
                structured: None,
            };
        }
        let message = answer["errorMessage"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "pi ended with stopReason {}",
                    answer["stopReason"].as_str().unwrap_or("an unknown reason")
                )
            });
        if is_context_overflow(answer, &message) {
            return Outcome::failed(FailureKind::ContextOverflow, message);
        }
        classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message)
    }

    fn reports_cost(&self) -> bool {
        true
    }
}

/// `message_end` carries the turn's usage; pi's proxy may report it all zero.
fn message_usage(usage: &Value) -> Option<HarnessEvent> {
    usage.as_object()?;
    Some(HarnessEvent::Usage(Usage {
        input: usage["input"].as_u64().unwrap_or(0),
        output: usage["output"].as_u64().unwrap_or(0),
        cache_read: usage["cacheRead"].as_u64().unwrap_or(0),
        cache_write: usage["cacheWrite"].as_u64().unwrap_or(0),
        cost_micros: usage["cost"]["total"].as_f64().and_then(usd_micros),
    }))
}

fn first_line(stdout: &[String]) -> String {
    stdout
        .iter()
        .find(|line| !line.trim().is_empty())
        .cloned()
        .unwrap_or_default()
}

fn last_assistant_message(lines: &[Value]) -> Option<&Value> {
    lines
        .iter()
        .rev()
        .find(|v| v["type"] == "message_end" && v["message"]["role"] == "assistant")
        .map(|v| &v["message"])
}

fn text_blocks(message: &Value) -> String {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect()
}

fn unanswered(output: &Output) -> String {
    let exit = output
        .exit_code
        .map_or("a signal".to_string(), |code| code.to_string());
    let tail = output.stderr_tail.trim();
    if tail.is_empty() {
        format!("pi ended without an answer and exit code {exit}")
    } else {
        format!("pi ended without an answer and exit code {exit}: {tail}")
    }
}

/// Whether the last assistant message is pi's own context overflow: `stopReason`
/// `error` and an `errorMessage` holding one of pi's overflow phrases and none
/// of its non-overflow ones. Checked before the quota signs, since a token count
/// can hold `429`.
fn is_context_overflow(answer: &Value, message: &str) -> bool {
    answer["stopReason"] == "error"
        && overflow::is_overflow(message, OVERFLOW_PHRASES, NON_OVERFLOW_PHRASES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{HarnessKind, Lane, Mode};
    use crate::runner::{FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, Role};
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};

    /// The lane's pi home, built the same way `Pi::new` builds it.
    fn home() -> PathBuf {
        Path::new("/data").join("onerig").join("pi").join("m365")
    }

    fn lane() -> Lane {
        Lane {
            harness: HarnessKind::Pi,
            bin: "pi".into(),
            provider: None,
            model: Some("gpt-5.5-think-deeper".into()),
            account: None,
            effort: None,
            ultracode: false,
            mode: Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: true,
            script: None,
            command: Vec::new(),
            probe: None,
            quota_signs: Vec::new(),
            auth_signs: Vec::new(),
            idle_timeout: None,
            price: None,
            budget: None,
            base_url: Some("http://127.0.0.1:4143/v1".into()),
        }
    }

    fn pi() -> Pi {
        Pi::new("m365", &lane(), Path::new("/data"))
    }

    fn job() -> Job {
        job_with(None, false)
    }

    fn job_with(resume: Option<&str>, persist: bool) -> Job {
        Job {
            role: Role::Worker,
            prompt: "the task".into(),
            cwd: "/w".into(),
            run_dir: "/r".into(),
            raw_log: "/r/raw-1.log".into(),
            schema: None,
            resume: resume.map(str::to_string),
            persist,
            yolo: false,
        }
    }

    fn out(lines: &[Value], exit_code: Option<i32>) -> Output {
        Output {
            exit_code,
            stdout: lines.iter().map(Value::to_string).collect(),
            stderr_tail: String::new(),
        }
    }

    fn text_out(text: &str, exit_code: Option<i32>) -> Output {
        Output {
            exit_code,
            stdout: text.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        }
    }

    fn assistant_end(stop_reason: &str, error: Option<&str>) -> Value {
        let mut message = json!({
            "role": "assistant",
            "content": [],
            "stopReason": stop_reason,
        });
        if let Some(error) = error {
            message["errorMessage"] = json!(error);
        }
        json!({ "type": "message_end", "message": message })
    }

    #[test]
    fn spawn_points_pi_at_its_lane_models_file_and_feeds_the_prompt_on_stdin() {
        let spawn = pi().spawn(&job());

        assert_eq!(spawn.program, PathBuf::from("pi"));
        assert_eq!(
            spawn.args,
            [
                "--mode",
                "json",
                "--no-session",
                "--no-skills",
                "--no-extensions",
                "--no-mcp",
                "--no-prompt-templates",
                "--no-context-files",
                "--no-approve",
                "--provider",
                "onerig",
                "--model",
                "gpt-5.5-think-deeper",
                "--tools",
                "read,grep,find,ls,edit,write",
                "Follow the onerig task above.",
            ]
        );
        assert_eq!(spawn.stdin.as_deref(), Some("the task"));
        assert_eq!(
            spawn.env_set,
            [(
                "PI_CODING_AGENT_DIR".to_string(),
                home().display().to_string()
            )]
        );
        assert_eq!(spawn.files.len(), 1);
        assert_eq!(spawn.files[0].0, home().join("models.json"));

        let models: Value = serde_json::from_str(&spawn.files[0].1).unwrap();
        let provider = &models["providers"]["onerig"];
        assert_eq!(provider["baseUrl"], "http://127.0.0.1:4143/v1");
        assert_eq!(provider["api"], "openai-completions");
        assert_eq!(provider["apiKey"], "not-needed");
        assert_eq!(provider["compat"]["supportsDeveloperRole"], false);
        assert_eq!(provider["compat"]["supportsReasoningEffort"], false);
        assert_eq!(provider["compat"]["supportsUsageInStreaming"], false);
        assert_eq!(provider["models"][0]["id"], "gpt-5.5-think-deeper");
        assert_eq!(
            provider["models"][0]["name"],
            "gpt-5.5-think-deeper through onerig"
        );
    }

    #[test]
    fn a_persisted_worker_keeps_its_session_in_the_lane_directory() {
        let spawn = pi().spawn(&job_with(None, true));

        assert!(!spawn.args.iter().any(|a| a == "--no-session"));
        assert!(
            spawn
                .args
                .windows(2)
                .any(|w| w == ["--session-dir", home().to_str().unwrap()])
        );
        assert_eq!(
            spawn.env_set,
            [(
                "PI_CODING_AGENT_DIR".to_string(),
                home().display().to_string()
            )]
        );
    }

    #[test]
    fn a_resumed_worker_adds_only_the_session_flags_to_a_persisted_spawn() {
        let cold = pi().spawn(&job_with(None, true));
        let resumed = pi().spawn(&job_with(Some("01a22f44"), true));

        let at = resumed
            .args
            .windows(2)
            .position(|pair| pair == ["--session", "01a22f44"])
            .unwrap();
        let mut without = resumed.args.clone();
        without.drain(at..at + 2);
        assert_eq!(without, cold.args);
        assert_eq!(resumed.stdin, cold.stdin);
        assert_eq!(resumed.files, cold.files);
    }

    #[test]
    fn planner_and_reviewer_sessions_are_never_persisted() {
        for role in [Role::Planner, Role::Reviewer] {
            let spawn = pi().spawn(&Job {
                role,
                persist: true,
                ..job()
            });

            assert!(spawn.args.iter().any(|a| a == "--no-session"), "{role:?}");
            assert!(!spawn.args.iter().any(|a| a == "--session-dir"));
        }
    }

    #[test]
    fn an_unpersisted_worker_keeps_no_session() {
        let spawn = pi().spawn(&job_with(None, false));

        assert!(spawn.args.iter().any(|a| a == "--no-session"));
        assert!(!spawn.args.iter().any(|a| a == "--session-dir"));
    }

    #[test]
    fn probe_runs_version_then_list_models_with_the_lane_directory() {
        let spawns = pi().probe_spawns();

        assert_eq!(spawns.len(), 2);
        assert_eq!(spawns[0].args, ["--version"]);
        assert_eq!(spawns[1].args, ["--list-models", "onerig"]);
        for spawn in &spawns {
            assert_eq!(
                spawn.env_set,
                [(
                    "PI_CODING_AGENT_DIR".to_string(),
                    home().display().to_string()
                )]
            );
            assert_eq!(spawn.files[0].0, home().join("models.json"));
        }
    }

    #[test]
    fn probe_accepts_a_listed_model_and_rejects_a_missing_one_or_a_failed_version() {
        let adapter = pi();
        let listed = text_out("onerig/gpt-5.5-think-deeper\n", Some(0));
        let version = text_out("\npi 0.9.0\n", Some(0));

        assert_eq!(
            adapter.probe_result(&[version.clone(), listed.clone()]),
            Ok(Probe {
                version: "pi 0.9.0".into()
            })
        );
        assert!(matches!(
            adapter.probe_result(&[version.clone(), text_out("onerig/other\n", Some(0))]),
            Err(ProbeError::Unsupported(m))
                if m == "model gpt-5.5-think-deeper is not listed by pi for http://127.0.0.1:4143/v1"
        ));
        assert!(matches!(
            adapter.probe_result(&[version.clone(), text_out("", Some(1))]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[text_out("pi 0.9.0", Some(1)), listed]),
            Err(ProbeError::Unsupported(m)) if m.contains("pi")
        ));
    }

    #[test]
    fn parse_reports_tool_paths_commands_and_assistant_starts_only() {
        let adapter = pi();
        let tool = |name: &str, args: Value| {
            json!({
                "type": "tool_execution_start",
                "toolName": name,
                "args": args,
            })
            .to_string()
        };

        assert_eq!(
            adapter.parse(
                &json!({
                    "type": "session",
                    "version": 3,
                    "id": "01a22f44-9aa8-77c8-8851-a30c8d453803",
                })
                .to_string()
            ),
            [HarnessEvent::Session {
                id: "01a22f44-9aa8-77c8-8851-a30c8d453803".into()
            }]
        );
        assert_eq!(
            adapter.parse(&tool("read", json!({"path": "/w/a.rs"}))),
            [HarnessEvent::Tool {
                name: "read".into(),
                detail: "/w/a.rs".into()
            }]
        );
        assert_eq!(
            adapter.parse(&tool("bash", json!({"command": "cargo test"}))),
            [HarnessEvent::Tool {
                name: "bash".into(),
                detail: "cargo test".into()
            }]
        );
        assert_eq!(
            adapter.parse(&tool("grep", json!({"pattern": "fn main"}))),
            [HarnessEvent::Tool {
                name: "grep".into(),
                detail: "fn main".into()
            }]
        );
        assert_eq!(
            adapter.parse(&tool("find", json!({}))),
            [HarnessEvent::Tool {
                name: "find".into(),
                detail: String::new()
            }]
        );

        let start = |role: &str| {
            json!({"type": "message_start", "message": {"role": role, "content": []}}).to_string()
        };
        assert_eq!(
            adapter.parse(&json!({"type": "agent_start"}).to_string()),
            [HarnessEvent::Started {
                model: Some("gpt-5.5-think-deeper".into())
            }]
        );
        assert!(adapter.parse(&start("assistant")).is_empty());
        assert!(adapter.parse(&start("user")).is_empty());
        assert!(adapter.parse("not json").is_empty());
        // The end of a tool carries no arguments; counting it too would print
        // the call twice.
        assert!(
            adapter
                .parse(
                    &json!({
                        "type": "tool_execution_end",
                        "toolName": "read",
                        "result": {"content": "x"},
                    })
                    .to_string()
                )
                .is_empty()
        );
    }

    #[test]
    fn outcome_joins_the_last_assistant_text_blocks() {
        let lines = [
            json!({"type": "message_start", "message": {"role": "assistant", "content": []}}),
            assistant_end("stop", None),
            json!({
                "type": "message_end",
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "all "},
                        {"type": "text", "text": "done"},
                    ],
                    "stopReason": "stop",
                },
            }),
        ];

        assert_eq!(
            pi().outcome(&job(), &out(&lines, Some(0))),
            Outcome::Done {
                text: "all done".into(),
                structured: None,
            }
        );
    }

    #[test]
    fn outcome_classifies_errors_by_their_message() {
        let quota = [assistant_end(
            "error",
            Some("PerUserThrottled: try again later"),
        )];
        let auth = [assistant_end("error", Some("401 Unauthorized"))];
        let length = [assistant_end("length", None)];

        assert!(matches!(
            pi().outcome(&job(), &out(&quota, Some(1))),
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(matches!(
            pi().outcome(&job(), &out(&auth, Some(1))),
            Outcome::Failed {
                kind: FailureKind::Auth,
                ..
            }
        ));
        assert!(matches!(pi().outcome(&job(), &out(&length, Some(1))),
            Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message == "pi ended with stopReason length"));
    }

    #[test]
    fn a_context_overflow_is_its_own_kind_and_throttling_stays_quota() {
        let overflow = [assistant_end(
            "error",
            Some("prompt is too long: 213429 tokens > 200000 maximum"),
        )];
        let throttling = [assistant_end(
            "error",
            Some("Throttling error: Too many tokens, please wait"),
        )];
        let rate_limit = [assistant_end("error", Some("rate limit: too many tokens"))];
        let no_body = [assistant_end("error", Some("400 (no body)"))];
        let not_an_error = [assistant_end("length", Some("prompt is too long"))];

        let overflow = pi().outcome(&job(), &out(&overflow, Some(1)));
        let throttling = pi().outcome(&job(), &out(&throttling, Some(1)));
        let rate_limit = pi().outcome(&job(), &out(&rate_limit, Some(1)));
        let no_body = pi().outcome(&job(), &out(&no_body, Some(1)));
        let not_an_error = pi().outcome(&job(), &out(&not_an_error, Some(1)));

        assert!(
            matches!(&overflow, Outcome::Failed { kind: FailureKind::ContextOverflow, message, .. }
            if message == "prompt is too long: 213429 tokens > 200000 maximum"),
            "{overflow:?}"
        );
        assert!(matches!(
            throttling,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(matches!(
            rate_limit,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(matches!(
            no_body,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));
        assert!(
            !matches!(
                not_an_error,
                Outcome::Failed {
                    kind: FailureKind::ContextOverflow,
                    ..
                }
            ),
            "{not_an_error:?}"
        );
    }

    #[test]
    fn a_daily_token_or_spend_limit_is_not_a_context_overflow() {
        let daily = [assistant_end(
            "error",
            Some("Daily token limit exceeded, check your quota"),
        )];
        let spend = [assistant_end(
            "error",
            Some("This request exceeds the limit of 5 dollars budget"),
        )];
        let overflow = [assistant_end(
            "error",
            Some("prompt is too long: 213429 tokens > 200000 maximum"),
        )];

        for message in [daily, spend] {
            let outcome = pi().outcome(&job(), &out(&message, Some(1)));
            assert!(
                !matches!(
                    &outcome,
                    Outcome::Failed {
                        kind: FailureKind::ContextOverflow,
                        ..
                    }
                ),
                "{outcome:?}"
            );
        }
        assert!(matches!(
            pi().outcome(&job(), &out(&overflow, Some(1))),
            Outcome::Failed {
                kind: FailureKind::ContextOverflow,
                ..
            }
        ));
    }

    #[test]
    fn the_overflow_and_non_overflow_phrases_are_lower_case_and_never_empty() {
        overflow::check_phrases(&[OVERFLOW_PHRASES, NON_OVERFLOW_PHRASES]);
    }

    #[test]
    fn litellm_budget_rate_limit_and_auth_errors_are_classified() {
        let budget = [assistant_end(
            "error",
            Some("Budget has been exceeded! Current cost: 0.2, Max budget: 0.1"),
        )];
        let rate_limit = [assistant_end(
            "error",
            Some("litellm.RateLimitError: AnthropicException - Rate limit reached"),
        )];
        let auth = [assistant_end(
            "error",
            Some("Authentication Error, Invalid proxy server token passed"),
        )];
        let unprocessable = [assistant_end(
            "error",
            Some("422 Unprocessable Entity: model does not support tools"),
        )];

        let budget = pi().outcome(&job(), &out(&budget, Some(1)));
        let rate_limit = pi().outcome(&job(), &out(&rate_limit, Some(1)));
        let auth = pi().outcome(&job(), &out(&auth, Some(1)));
        let unprocessable = pi().outcome(&job(), &out(&unprocessable, Some(1)));

        assert!(matches!(
            budget,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(matches!(
            rate_limit,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(matches!(
            auth,
            Outcome::Failed {
                kind: FailureKind::Auth,
                ..
            }
        ));
        assert!(matches!(
            unprocessable,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));
    }

    const LIVE: &str = include_str!("../../tests/fixtures/pi/task.jsonl");

    #[test]
    fn the_captured_stream_starts_once_names_every_tool_and_ends_with_the_assistants_text() {
        let pi = pi();

        let events: Vec<HarnessEvent> = LIVE
            .lines()
            .flat_map(|line| pi.parse(line))
            .filter(|event| !matches!(event, HarnessEvent::Usage(_)))
            .collect();
        let outcome = pi.outcome(&job(), &text_out(LIVE, Some(0)));

        // A six-tool task: pi opens each turn with a message_start, but onerig
        // reports the start once, from agent_start. Each tool is named once,
        // with what it touched.
        let started = HarnessEvent::Started {
            model: Some("gpt-5.5-think-deeper".into()),
        };
        let tool = |name: &str, detail: &str| HarnessEvent::Tool {
            name: name.into(),
            detail: detail.into(),
        };
        assert_eq!(
            events,
            [
                HarnessEvent::Session {
                    id: "01a22f44-9aa8-77c8-8851-a30c8d453803".into(),
                },
                started,
                tool("ls", "."),
                tool("read", "calc.py"),
                tool("read", "test_calc.py"),
                tool("edit", "calc.py"),
                tool("edit", "test_calc.py"),
                tool("read", "calc.py"),
            ]
        );
        assert!(
            matches!(&outcome, Outcome::Done { text, .. }
                if text.starts_with("Implemented the requested changes")),
            "{outcome:?}"
        );
    }

    #[test]
    fn only_an_assistant_message_end_reports_usage() {
        let pi = pi();
        let message = json!({
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [],
                "usage": {
                    "input": 11,
                    "output": 22,
                    "cacheRead": 33,
                    "cacheWrite": 44,
                    "cost": { "total": 0.001234 },
                },
            },
        })
        .to_string();
        let repeated = |kind: &str| {
            json!({
                "type": kind,
                "message": {
                    "role": "assistant",
                    "usage": { "input": 11, "output": 22, "cacheRead": 33, "cacheWrite": 44 },
                },
                "usage": { "input": 11, "output": 22, "cacheRead": 33, "cacheWrite": 44 },
            })
            .to_string()
        };
        let user = json!({
            "type": "message_end",
            "message": { "role": "user", "usage": { "input": 11, "output": 22 } },
        })
        .to_string();

        assert_eq!(
            pi.parse(&message),
            [HarnessEvent::Usage(Usage {
                input: 11,
                output: 22,
                cache_read: 33,
                cache_write: 44,
                cost_micros: Some(1_234),
            })]
        );
        assert!(pi.parse(&user).is_empty());
        assert!(pi.parse(&repeated("message_update")).is_empty());
        assert!(pi.parse(&repeated("turn_end")).is_empty());
        assert!(pi.parse(&repeated("agent_end")).is_empty());
        assert!(pi.reports_cost());
    }

    #[test]
    fn the_captured_streams_assistant_usage_adds_up_to_nothing() {
        let pi = pi();
        let mut total = Usage::default();
        let mut counted = 0;
        for line in LIVE.lines() {
            for event in pi.parse(line) {
                if let HarnessEvent::Usage(usage) = event {
                    total.add(usage);
                    counted += 1;
                }
            }
        }

        let assistant_ends = LIVE
            .lines()
            .filter(|line| {
                let value: Value = serde_json::from_str(line).unwrap();
                value["type"] == "message_end" && value["message"]["role"] == "assistant"
            })
            .count();
        assert_eq!(counted, assistant_ends);
        assert_eq!(
            total,
            Usage {
                cost_micros: Some(0),
                ..Usage::default()
            }
        );
    }

    #[test]
    fn outcome_without_an_assistant_message_names_the_exit_code() {
        let lines = [json!({
            "type": "message_end",
            "message": {"role": "user", "content": [], "stopReason": "stop"},
        })];

        let outcome = pi().outcome(&job(), &out(&lines, Some(3)));

        assert!(
            matches!(outcome, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message.contains("pi ended without an answer") && message.contains("3"))
        );
    }
}
