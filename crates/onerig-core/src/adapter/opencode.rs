//! OpenCode CLI (`opencode run --format json`) adapter for workers, planners,
//! and reviewers using OpenCode Go or configured providers.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{
    Adapter, Output, Spawn, append_schema_instruction, classify_error_text, exit_message,
    json_lines, prepend_role, structured_or_done,
};
use crate::config::Lane;
use crate::runner::{HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Role};

const QUOTA_SIGNS: [&str; 9] = [
    "429",
    "rate limit",
    "rate_limit",
    "quota",
    "usage limit",
    "usage_limit",
    "insufficient balance",
    "too many requests",
    "credit",
];

const AUTH_SIGNS: [&str; 8] = [
    "401",
    "403",
    "unauthorized",
    "not authenticated",
    "invalid api key",
    "api key",
    "auth login",
    "authentication",
];

/// Worker-only bash permissions, layered on top of `--auto`. `rm` is left to
/// the shared guard, whose rule depends on the targets.
const WORKER_CONFIG: &str = "{\"permission\":{\"bash\":{\"*\":\"allow\",\"sudo *\":\"deny\",\"git push*\":\"deny\",\"git reset --hard*\":\"deny\",\"git clean -f*\":\"deny\"}}}";

pub struct OpenCode {
    bin: String,
    model: String,
}

impl OpenCode {
    pub fn new(lane: &Lane) -> OpenCode {
        OpenCode {
            bin: lane.bin.clone(),
            model: lane.model.clone().unwrap_or_default(),
        }
    }

    fn command(&self, args: &[&str]) -> Spawn {
        Spawn {
            program: self.bin.as_str().into(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            ..Spawn::default()
        }
    }
}

impl Adapter for OpenCode {
    fn probe_spawns(&self) -> Vec<Spawn> {
        vec![self.command(&["--version"]), self.command(&["models"])]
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
        if models.exit_code != Some(0) {
            return Err(ProbeError::Unsupported(format!(
                "`{} models` failed",
                self.bin
            )));
        }
        let listed = parse_models(&models.stdout);
        if listed.is_empty() {
            return Err(ProbeError::NotLoggedIn(format!(
                "OpenCode has no available models; run `{} auth login`",
                self.bin
            )));
        }
        let base_model = self.model.split('#').next().unwrap_or(&self.model);
        if !listed.iter().any(|(id, _)| id == base_model) {
            return Err(ProbeError::Unsupported(format!(
                "opencode does not offer model {}; run `{} models`",
                self.model, self.bin
            )));
        }
        Ok(Probe {
            version: version.stdout.first().cloned().unwrap_or_default(),
        })
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        let agent = match job.role {
            Role::Planner | Role::Reviewer => "plan",
            Role::Worker => "build",
        };
        let mut args = vec![
            "run",
            "--format",
            "json",
            "--archived",
            "--standalone",
            "--agent",
            agent,
            "-m",
            &self.model,
        ];
        if job.role == Role::Worker {
            args.push("--auto");
        }
        let mut prompt = prepend_role(job.role, &job.prompt);
        if let Some(schema) = job.schema {
            append_schema_instruction(&mut prompt, schema);
        }
        let mut spawn = Spawn {
            stdin: Some(prompt),
            ..self.command(&args)
        };
        if job.role == Role::Worker {
            spawn.env_set.push((
                "OPENCODE_CONFIG_CONTENT".to_string(),
                WORKER_CONFIG.to_string(),
            ));
        }
        spawn
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let event = match value["type"].as_str() {
            Some("step_start") => Some(HarnessEvent::Started {
                model: Some(self.model.clone()),
            }),
            Some("tool_use") => tool_event(&value["part"]),
            Some("text") => value["part"]["text"]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .map(|t| HarnessEvent::Text {
                    text: t.to_string(),
                }),
            _ => None,
        };
        event.into_iter().collect()
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        if let Some(msg) = last_error(&lines) {
            return classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, msg);
        }
        let text = last_text(&lines);
        if output.exit_code == Some(0)
            && (lines.iter().any(|v| v["type"] == "step_finish") || !text.is_empty())
        {
            return structured_or_done("opencode", job, text);
        }
        classify_error_text(
            &QUOTA_SIGNS,
            &AUTH_SIGNS,
            exit_message("opencode ended without finishing its turn", output),
        )
    }
}

/// Parses `opencode models` output lines into `(model_id, model_id)` pairs,
/// keeping `opencode-go/...` entries first.
pub fn parse_models(stdout: &[String]) -> Vec<(String, String)> {
    let mut go_models = Vec::new();
    let mut other_models = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in stdout {
        let line = raw.rsplit('\r').next().unwrap_or(raw).trim();
        if !is_opencode_model(line) || !seen.insert(line.to_string()) {
            continue;
        }
        let entry = (line.to_string(), line.to_string());
        if line.starts_with("opencode-go/") {
            go_models.push(entry);
        } else {
            other_models.push(entry);
        }
    }
    go_models.extend(other_models);
    go_models
}

fn is_opencode_model(line: &str) -> bool {
    let Some((provider, model)) = line.split_once('/') else {
        return false;
    };
    !provider.is_empty()
        && !model.is_empty()
        && line.chars().all(|c| !c.is_whitespace() && !c.is_control())
}

fn tool_event(part: &Value) -> Option<HarnessEvent> {
    let name = part["tool"].as_str()?;
    let input = &part["state"]["input"];
    let detail = ["path", "filePath", "command", "pattern", "query"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .or_else(|| part["state"]["title"].as_str())
        .unwrap_or_default();
    Some(HarnessEvent::Tool {
        name: name.to_string(),
        detail: detail.to_string(),
    })
}

fn last_text(lines: &[Value]) -> String {
    lines
        .iter()
        .rev()
        .find(|v| v["type"] == "text")
        .and_then(|v| v["part"]["text"].as_str())
        .unwrap_or_default()
        .to_string()
}

fn last_error(lines: &[Value]) -> Option<String> {
    lines
        .iter()
        .rev()
        .filter(|v| v["type"] == "error")
        .find_map(|v| {
            v["error"]["message"]
                .as_str()
                .or_else(|| v["message"].as_str())
        })
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Effort, HarnessKind, Mode};
    use crate::runner::FailureKind;
    use serde_json::json;

    const TASK: &str = include_str!("../../tests/fixtures/opencode/task.jsonl");
    const ERROR: &str = include_str!("../../tests/fixtures/opencode/error.jsonl");

    fn opencode_with(model: &str) -> OpenCode {
        OpenCode::new(&Lane {
            harness: HarnessKind::OpenCode,
            bin: "opencode".into(),
            provider: None,
            model: Some(model.into()),
            base_url: None,
            effort: Effort::Medium,
            ultracode: false,
            mode: Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: false,
            script: None,
        })
    }

    fn opencode() -> OpenCode {
        opencode_with("opencode-go/deepseek-v4.1-flash")
    }

    fn job(role: Role, schema: Option<&'static str>) -> Job {
        Job {
            role,
            prompt: "the task".into(),
            cwd: "/w".into(),
            run_dir: "/r".into(),
            raw_log: "/r/raw-1.log".into(),
            schema,
        }
    }

    fn out(text: &str, exit_code: Option<i32>) -> Output {
        Output {
            exit_code,
            stdout: text.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        }
    }

    #[test]
    fn probe_checks_version_and_configured_model_including_variants() {
        let adapter = opencode_with("opencode-go/deepseek-v4.1-flash#high");
        assert_eq!(adapter.probe_spawns().len(), 2);
        assert!(adapter.quota_spawn().is_none());
        assert!(adapter.quota_result(&out("", Some(0))).is_none());

        let models = out(
            "opencode/big-pickle\nopencode-go/deepseek-v4.1-flash\n",
            Some(0),
        );
        let probe = adapter
            .probe_result(&[out("opencode v2.4.1", Some(0)), models.clone()])
            .unwrap();
        assert_eq!(probe.version, "opencode v2.4.1");

        assert!(matches!(
            adapter.probe_result(&[out("", Some(0))]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[out("", Some(1)), models.clone()]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[out("v1", Some(0)), out("", Some(1))]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[out("v1", Some(0)), out("header only", Some(0))]),
            Err(ProbeError::NotLoggedIn(_))
        ));
        assert!(matches!(
            opencode_with("opencode-go/missing").probe_result(&[out("v1", Some(0)), models]),
            Err(ProbeError::Unsupported(_))
        ));
    }

    #[test]
    fn parse_models_puts_opencode_go_first_and_skips_noise() {
        let raw: Vec<String> = [
            "",
            "header without slash",
            "/no-provider",
            "no-model/",
            "has space/model",
            "opencode/big-pickle",
            "opencode-go/deepseek-v4.1-flash",
            "opencode-go/deepseek-v4.1-flash",
            "opencode-go/deepseek-v4-pro",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let parsed = parse_models(&raw);
        let ids: Vec<&str> = parsed.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "opencode-go/deepseek-v4.1-flash",
                "opencode-go/deepseek-v4-pro",
                "opencode/big-pickle",
            ]
        );
    }

    #[test]
    fn spawn_selects_agent_auto_and_schema_by_role() {
        let worker = opencode().spawn(&job(Role::Worker, None));
        assert_eq!(worker.program, std::path::PathBuf::from("opencode"));
        assert_eq!(
            worker.args,
            [
                "run",
                "--format",
                "json",
                "--archived",
                "--standalone",
                "--agent",
                "build",
                "-m",
                "opencode-go/deepseek-v4.1-flash",
                "--auto",
            ]
        );
        assert_eq!(worker.stdin.as_deref(), Some("the task"));

        let planner = opencode().spawn(&job(Role::Planner, Some(r#"{"type":"object"}"#)));
        assert!(planner.args.windows(2).any(|w| w == ["--agent", "plan"]));
        assert!(!planner.args.iter().any(|a| a == "--auto"));
        let stdin = planner.stdin.unwrap();
        assert!(stdin.starts_with("You are the planner"));
        assert!(stdin.contains("JSON Schema"));
    }

    #[test]
    fn worker_spawns_carry_the_bash_permission_config_and_planners_do_not() {
        const CONFIG: &str = "{\"permission\":{\"bash\":{\"*\":\"allow\",\"sudo *\":\"deny\",\"git push*\":\"deny\",\"git reset --hard*\":\"deny\",\"git clean -f*\":\"deny\"}}}";
        let worker = opencode().spawn(&job(Role::Worker, None));
        assert!(
            worker
                .env_set
                .iter()
                .any(|(key, value)| key == "OPENCODE_CONFIG_CONTENT" && value == CONFIG)
        );

        let planner = opencode().spawn(&job(Role::Planner, None));
        assert!(
            !planner
                .env_set
                .iter()
                .any(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        );
    }

    #[test]
    fn captured_fixtures_parse_events_outcomes_and_classify_failures() {
        let adapter = opencode();
        let events: Vec<HarnessEvent> = TASK.lines().flat_map(|l| adapter.parse(l)).collect();
        assert_eq!(
            events,
            [
                HarnessEvent::Started {
                    model: Some("opencode-go/deepseek-v4.1-flash".into()),
                },
                HarnessEvent::Tool {
                    name: "read".into(),
                    detail: "/work/Cargo.toml".into(),
                },
                HarnessEvent::Started {
                    model: Some("opencode-go/deepseek-v4.1-flash".into()),
                },
                HarnessEvent::Text {
                    text: "0.2.3".into(),
                },
            ]
        );
        assert!(adapter.parse("not json").is_empty());

        let ok = adapter.outcome(&job(Role::Worker, None), &out(TASK, Some(0)));
        assert_eq!(
            ok,
            Outcome::Done {
                text: "0.2.3".into(),
                structured: None,
            }
        );

        let schema_line = json!({"type":"text","part":{"text":r#"{"tasks":[]}"#}}).to_string();
        assert_eq!(
            adapter.outcome(&job(Role::Planner, Some("{}")), &out(&schema_line, Some(0)),),
            Outcome::Done {
                text: r#"{"tasks":[]}"#.into(),
                structured: Some(json!({"tasks": []})),
            }
        );

        let missing_model = adapter.outcome(&job(Role::Worker, None), &out(ERROR, Some(1)));
        assert!(matches!(
            missing_model,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));

        let quota =
            json!({"type":"error","error":{"message":"429 Rate limit reached"}}).to_string();
        assert!(matches!(
            adapter.outcome(&job(Role::Worker, None), &out(&quota, Some(1))),
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));

        let auth = adapter.outcome(
            &job(Role::Worker, None),
            &Output {
                exit_code: Some(1),
                stdout: Vec::new(),
                stderr_tail: "401 Unauthorized".into(),
            },
        );
        assert!(matches!(
            auth,
            Outcome::Failed {
                kind: FailureKind::Auth,
                ..
            }
        ));

        // Partial text with non-zero exit must fail; step_finish alone with exit 0 succeeds; empty stdout fails.
        assert!(matches!(
            adapter.outcome(&job(Role::Worker, None), &out(&schema_line, Some(1))),
            Outcome::Failed { .. }
        ));
        let step_finish_only = json!({"type":"step_finish"}).to_string();
        assert!(matches!(
            adapter.outcome(&job(Role::Worker, None), &out(&step_finish_only, Some(0))),
            Outcome::Done { .. }
        ));
        let start_only = json!({"type":"step_start"}).to_string();
        assert!(matches!(
            adapter.outcome(&job(Role::Worker, None), &out(&start_only, Some(0))),
            Outcome::Failed { .. }
        ));
    }
}
