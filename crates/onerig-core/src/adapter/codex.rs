//! OpenAI's Codex CLI (`codex exec`) pointed at DeepSeek's Responses API or a
//! model gateway on this computer, as a worker (design section 9.3). The
//! output shapes are those captured in `tests/fixtures/codex/`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{
    Adapter, Output, Spawn, TagParser, add_account_env, append_schema_instruction,
    classify_error_text, exit_message, json_lines, prepend_role, structured_or_done,
};

const PARSER: TagParser = TagParser {
    tag_key: "type",
    start_tag: "thread.started",
    step_tag: "item.completed",
    step_payload_key: "item",
    parse_step: item_event,
};
use crate::config::{CodexProvider, Effort, HarnessKind, Lane};
use crate::runner::{HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Role, Usage};

/// DeepSeek documents its Codex integration for this version and later.
const MIN_VERSION: (u64, u64) = (0, 164);
const KEY_VARIABLE: &str = "DEEPSEEK_API_KEY";
/// The variable a gateway lane's key is sent in; onerig reads no secret.
const GATEWAY_KEY_VARIABLE: &str = "ONERIG_GATEWAY_KEY";

const QUOTA_SIGNS: [&str; 9] = [
    "status 402",
    "status 429",
    "insufficient balance",
    "usage_limit_exceeded",
    "usage limit",
    "rate_limit_exceeded",
    "rate limit",
    "budget has been exceeded",
    "budget_exceeded",
];
const AUTH_SIGNS: [&str; 5] = [
    "status 401",
    "status 403",
    "unauthorized",
    "api key",
    "invalid proxy server token",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Codex {
    bin: String,
    provider: CodexProvider,
    model: String,
    /// The lane's gateway URL, ending in `/v1`; `None` on the other providers.
    base_url: Option<String>,
    /// The key sent to a gateway lane, ours or another one's.
    gateway_key: String,
    /// The lane's own `CODEX_HOME` (DeepSeek and gateway lanes); `~/.codex` is
    /// used for OpenAI.
    home: PathBuf,
    /// An OpenAI lane's account folder, kept apart from `home` (step 13).
    account_home: Option<PathBuf>,
    /// The lane's reasoning effort; only an OpenAI lane takes one.
    effort: Option<Effort>,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
}

impl Codex {
    /// `data_home` is onerig's data directory; the lane's Codex home goes below it.
    pub fn new(name: &str, lane: &Lane, data_home: &Path) -> Codex {
        let provider = lane.provider.unwrap_or(CodexProvider::Deepseek);
        Codex {
            bin: lane.bin.clone(),
            provider,
            model: lane.model.clone().unwrap_or_default(),
            base_url: lane.base_url.clone(),
            gateway_key: crate::gateway::lane_key(lane, data_home),
            home: data_home.join("onerig").join("codex").join(name),
            account_home: lane
                .account
                .as_deref()
                .map(|account| crate::config::account_home(data_home, HarnessKind::Codex, account)),
            effort: if provider == CodexProvider::Openai {
                lane.effort
            } else {
                None
            },
            idle_timeout: lane.idle_timeout,
        }
    }

    fn command(&self, args: &[&str]) -> Spawn {
        let home = || ("CODEX_HOME".to_string(), self.home.display().to_string());
        let env_set = match self.provider {
            CodexProvider::Deepseek => vec![home()],
            CodexProvider::Gateway => vec![
                home(),
                (GATEWAY_KEY_VARIABLE.to_string(), self.gateway_key.clone()),
            ],
            CodexProvider::Openai => Vec::new(),
        };
        let mut spawn = Spawn {
            program: self.bin.clone().into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env_set,
            ..Spawn::default()
        };
        add_account_env(&mut spawn, HarnessKind::Codex, self.account_home.as_deref());
        spawn
    }

    /// Without a model catalog Codex uses fallback metadata, which works; a
    /// catalog entry would need its own long system prompt.
    fn config_toml(&self) -> String {
        match self.provider {
            CodexProvider::Deepseek => format!(
                "model = \"{model}\"\n\
                 model_provider = \"deepseek\"\n\n\
                 [model_providers.deepseek]\n\
                 name = \"deepseek\"\n\
                 base_url = \"https://api.deepseek.com/\"\n\
                 wire_api = \"responses\"\n\
                 env_key = \"{KEY_VARIABLE}\"\n",
                model = self.model
            ),
            CodexProvider::Gateway => format!(
                "model = \"{model}\"\n\
                 model_provider = \"gateway\"\n\n\
                 [model_providers.gateway]\n\
                 name = \"gateway\"\n\
                 base_url = \"{base_url}\"\n\
                 wire_api = \"responses\"\n\
                 env_key = \"{GATEWAY_KEY_VARIABLE}\"\n",
                model = self.model,
                base_url = self.base_url.as_deref().unwrap_or_default(),
            ),
            CodexProvider::Openai => String::new(),
        }
    }

    /// The version and `exec --help` checks every provider shares.
    fn check_version_and_help(
        &self,
        version: &Output,
        help: &Output,
    ) -> Result<String, ProbeError> {
        let line = version.stdout.first().cloned().unwrap_or_default();
        if parse_version(&line).is_none_or(|v| v < MIN_VERSION) {
            return Err(ProbeError::Unsupported(format!(
                "{} reports {line:?}; onerig needs Codex 0.164 or later",
                self.bin
            )));
        }
        if !help.stdout.iter().any(|l| l.contains("--json")) {
            return Err(ProbeError::Unsupported(format!(
                "`{} exec` has no --json option",
                self.bin
            )));
        }
        Ok(line)
    }

    /// `exec` or `exec resume <id>`, the flags every job shares, and the OpenAI
    /// lane's own flags. DeepSeek and gateway lanes bring their own
    /// `CODEX_HOME` config and must read it.
    fn head_args(&self, job: &Job) -> Vec<String> {
        let mut args = resume_args(job);
        args.extend(["--json".to_string(), "--skip-git-repo-check".to_string()]);
        if self.provider == CodexProvider::Openai {
            args.push("--ignore-user-config".to_string());
            if let Some(effort) = self.effort {
                args.extend([
                    "-c".to_string(),
                    format!("model_reasoning_effort=\"{}\"", effort.as_str()),
                ]);
            }
            if !keeps_session(job) {
                args.push("--ephemeral".to_string());
            }
        }
        args
    }

    /// The `CODEX_HOME` config file, which only DeepSeek and gateway lanes read.
    fn config_files(&self) -> Vec<(PathBuf, String)> {
        match self.provider {
            CodexProvider::Deepseek | CodexProvider::Gateway => {
                vec![(self.home.join("config.toml"), self.config_toml())]
            }
            CodexProvider::Openai => Vec::new(),
        }
    }

    /// Codex's own screen as the lead (`onerig lead`): the sandbox only reads and
    /// Codex asks the owner for more; with `yolo` off it asks before each onerig
    /// tool too.
    pub fn lead_screen(&self, run_dir: &Path, yolo: bool) -> Spawn {
        let mut args = Vec::new();
        if let Some(effort) = self.effort {
            args.extend([
                "-c".to_string(),
                format!("model_reasoning_effort=\"{}\"", effort.as_str()),
            ]);
        }
        // A JSON string is also a TOML one, and it keeps the role on one line.
        let role = serde_json::to_string(&crate::lead::native_role()).unwrap_or_default();
        args.extend(["-c".to_string(), format!("developer_instructions={role}")]);
        if let Some((command, server_args)) = crate::lead::turn::mcp_server(run_dir) {
            let approval = if yolo { "approve" } else { "prompt" };
            args.extend(lead_mcp_overrides(
                &command,
                &server_args,
                &["delegate", "wait"],
                approval,
            ));
        }
        args.extend(["--sandbox".to_string(), "read-only".to_string()]);
        args.extend(["--model".to_string(), self.model.clone()]);
        let mut spawn = self.command(&[]);
        spawn.args = args;
        spawn.files = self.config_files();
        spawn
    }

    /// The `--output-schema` file, which only an OpenAI lane gets: a gateway's
    /// model may not honour it, so the schema goes in the prompt there.
    fn schema_file(&self, job: &Job) -> Option<(PathBuf, String)> {
        let schema = job.schema?;
        (self.provider == CodexProvider::Openai).then(|| {
            let path = schema_file_path(job);
            (path, schema.to_string())
        })
    }
}

/// The sandbox a job may write in; only the worker writes, and a yolo lead
/// needs the whole machine for a merge or a push.
fn sandbox_for(job: &Job) -> &'static str {
    match job.role {
        Role::Worker => "workspace-write",
        Role::Lead if job.yolo => "danger-full-access",
        Role::Lead | Role::Planner | Role::Reviewer => "read-only",
    }
}

/// Whether the job's session survives the run: only a worker or lead that was
/// asked to persist keeps one.
fn keeps_session(job: &Job) -> bool {
    job.persist && (job.role == Role::Worker || job.role == Role::Lead)
}

/// `exec` with a resumed session id, or a fresh `exec`.
fn resume_args(job: &Job) -> Vec<String> {
    match job.resume.as_deref() {
        Some(id) => vec!["exec".to_string(), "resume".to_string(), id.to_string()],
        None => vec!["exec".to_string()],
    }
}

/// `exec resume` has no `--sandbox`; its config override works there.
fn sandbox_args(job: &Job, sandbox: &str) -> Vec<String> {
    if job.resume.is_some() {
        vec!["-c".to_string(), format!("sandbox_mode=\"{sandbox}\"")]
    } else {
        vec!["--sandbox".to_string(), sandbox.to_string()]
    }
}

/// Every tool onerig serves to a lead job.
const LEAD_TOOLS: [&str; 11] = [
    "delegate",
    "wait",
    "ask_owner",
    "ask_project",
    "delegate_in",
    "list_projects",
    "status",
    "diff",
    "second_opinion",
    "search_history",
    "read_history",
];

/// The lead's MCP overrides, read from the `mcp-client.json` `lead::turn`
/// wrote before every turn; without it the lead runs without onerig's tools
/// rather than guessing at a path. Other roles get nothing.
fn lead_args(job: &Job) -> Vec<String> {
    if job.role != Role::Lead {
        return Vec::new();
    }
    crate::lead::turn::mcp_server(&job.run_dir)
        .map(|(command, server_args)| {
            lead_mcp_overrides(&command, &server_args, &LEAD_TOOLS, "approve")
        })
        .unwrap_or_default()
}

/// Whether the key variable is set. Only the environment of a child can be
/// asked, so the check is a command of its own; Windows has no `/bin/sh`.
fn key_check(variable: &str) -> Spawn {
    let (program, flag, test) = if cfg!(windows) {
        (
            "cmd",
            "/C",
            format!("if defined {variable} (exit 0) else (exit 1)"),
        )
    } else {
        ("/bin/sh", "-c", format!("[ -n \"${variable}\" ]"))
    };
    Spawn {
        program: program.into(),
        args: vec![flag.into(), test],
        ..Spawn::default()
    }
}

impl Adapter for Codex {
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        self.idle_timeout
    }
    fn probe_spawns(&self) -> Vec<Spawn> {
        let version = self.command(&["--version"]);
        let help = self.command(&["exec", "--help"]);
        match self.provider {
            CodexProvider::Deepseek => vec![version, help, key_check(KEY_VARIABLE)],
            // A gateway lane has no sign-in or key to check: only --version and
            // `exec --help` run, and the gateway is asked nothing.
            CodexProvider::Gateway => vec![version, help],
            CodexProvider::Openai => vec![version, help, self.command(&["login", "status"])],
        }
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        match self.provider {
            CodexProvider::Deepseek => {
                let [version, help, key] = outputs else {
                    return Err(ProbeError::Unsupported(
                        "unexpected probe outputs".to_string(),
                    ));
                };
                let version = self.check_version_and_help(version, help)?;
                if key.exit_code != Some(0) {
                    return Err(ProbeError::NotLoggedIn(format!(
                        "{KEY_VARIABLE} is not set; export it in the shell that runs onerig"
                    )));
                }
                Ok(Probe { version })
            }
            CodexProvider::Gateway => {
                let [version, help] = outputs else {
                    return Err(ProbeError::Unsupported(
                        "unexpected probe outputs".to_string(),
                    ));
                };
                Ok(Probe {
                    version: self.check_version_and_help(version, help)?,
                })
            }
            CodexProvider::Openai => {
                let [version, help, login] = outputs else {
                    return Err(ProbeError::Unsupported(
                        "unexpected probe outputs".to_string(),
                    ));
                };
                let version = self.check_version_and_help(version, help)?;
                if login.exit_code != Some(0) {
                    return Err(ProbeError::NotLoggedIn(format!(
                        "Codex is not logged in; run `{} login`",
                        self.bin
                    )));
                }
                Ok(Probe { version })
            }
        }
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        let mut args = self.head_args(job);
        args.extend(sandbox_args(job, sandbox_for(job)));
        args.extend(lead_args(job));
        args.extend(["--model".to_string(), self.model.clone()]);
        let mut files = self.config_files();
        if let Some((path, schema)) = self.schema_file(job) {
            args.extend(["--output-schema".to_string(), path.display().to_string()]);
            files.push((path, schema));
        }
        args.push("-".to_string());
        let mut spawn = self.command(&[]);
        spawn.args = args;
        spawn.stdin = Some(prompt_for_job(self.provider, job));
        spawn.files = files;
        spawn
    }

    fn interactive(
        &self,
        model: Option<&str>,
        session: Option<&str>,
        prompt: &str,
    ) -> Option<Spawn> {
        let effort_arg = self
            .effort
            .map(|effort| format!("model_reasoning_effort=\"{}\"", effort.as_str()));
        let mut args: Vec<&str> = Vec::new();
        if let Some(value) = &effort_arg {
            args.extend(["-c", value.as_str()]);
        }
        match session {
            // `codex resume <id> "<prompt>"` takes the message after the id.
            Some(id) => args.extend(["resume", id]),
            None => {
                if let Some(model) = model {
                    args.extend(["--model", model]);
                }
            }
        }
        args.push(prompt);
        let mut spawn = self.command(&args);
        if matches!(
            self.provider,
            CodexProvider::Deepseek | CodexProvider::Gateway
        ) {
            spawn
                .files
                .push((self.home.join("config.toml"), self.config_toml()));
        }
        Some(spawn)
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        if value["type"] == "thread.started" {
            let mut events = vec![HarnessEvent::Started {
                model: Some(self.model.clone()),
            }];
            if let Some(id) = value["thread_id"].as_str() {
                events.push(HarnessEvent::Session { id: id.to_string() });
            }
            return events;
        }
        if value["type"] == "turn.completed" {
            return turn_usage(&value["usage"]).into_iter().collect();
        }
        PARSER.parse(&self.model, line)
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        if lines.iter().any(|v| v["type"] == "turn.completed") {
            let text = last_message(&lines);
            return structured_or_done("codex", job, text);
        }
        let message = final_error(&lines)
            .unwrap_or_else(|| exit_message("codex ended without finishing its turn", output));
        classify_error_text(&QUOTA_SIGNS, &AUTH_SIGNS, message)
    }
}

/// Codex's `input_tokens` includes the cached part, so the cached tokens are
/// moved to `cache_read` and only the rest counts as plain input.
fn turn_usage(usage: &Value) -> Option<HarnessEvent> {
    usage.as_object()?;
    let input = usage["input_tokens"].as_u64().unwrap_or(0);
    let cached = usage["cached_input_tokens"].as_u64().unwrap_or(0);
    Some(HarnessEvent::Usage(Usage {
        input: input.saturating_sub(cached),
        output: usage["output_tokens"].as_u64().unwrap_or(0),
        cache_read: cached,
        cache_write: 0,
        cost_micros: None,
    }))
}

/// Codex reads MCP servers from config, so the lead gets onerig through `-c`.
/// `tool_timeout_sec` 960 lets `ask_owner` wait up to its 900 s maximum
/// (Codex defaults a tool call to 60 s), `default_tools_approval_mode`
/// `approval` (`approve` in a job, because `codex exec` cannot ask),
/// `enabled_tools` keeps to `tools`, and `--wait-max` 45 keeps `wait` under the
/// default cut in case the timeout is not honoured.
fn lead_mcp_overrides(
    command: &str,
    args: &[String],
    tools: &[&str],
    approval: &str,
) -> Vec<String> {
    let mut server_args = args.to_vec();
    server_args.push("--wait-max".to_string());
    server_args.push(crate::lead::CODEX_WAIT_SECONDS.to_string());
    let command = serde_json::to_string(command).unwrap_or_default();
    let server_args = serde_json::to_string(&server_args).unwrap_or_default();
    let tools = serde_json::to_string(tools).unwrap_or_default();
    let mut overrides = Vec::with_capacity(10);
    for value in [
        format!("mcp_servers.onerig.command={command}"),
        format!("mcp_servers.onerig.args={server_args}"),
        "mcp_servers.onerig.tool_timeout_sec=960".to_string(),
        format!("mcp_servers.onerig.default_tools_approval_mode=\"{approval}\""),
        format!("mcp_servers.onerig.enabled_tools={tools}"),
    ] {
        overrides.extend(["-c".to_string(), value]);
    }
    overrides
}

fn schema_file_path(job: &Job) -> PathBuf {
    let stem = job
        .raw_log
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("job");
    job.run_dir.join(format!("{stem}.schema.json"))
}

fn prompt_for_job(provider: CodexProvider, job: &Job) -> String {
    let mut prompt = prepend_role(job.role, &job.prompt);
    if let Some(schema) = job.schema {
        match provider {
            // The gateway's model may not honour `--output-schema`.
            CodexProvider::Deepseek | CodexProvider::Gateway => {
                append_schema_instruction(&mut prompt, schema);
            }
            CodexProvider::Openai => {}
        }
    }
    prompt
}

/// Parses `codex debug models` stdout lines into `(slug, display_name)`
/// pairs, in priority order: a JSON object `{"models":[...]}` spread over
/// lines, keeping only the models the picker may list.
pub fn parse_models(stdout: &[String]) -> Vec<(String, String)> {
    let Ok(value) = serde_json::from_str::<Value>(&stdout.join("\n")) else {
        return Vec::new();
    };
    let Some(models) = value["models"].as_array() else {
        return Vec::new();
    };
    let mut entries: Vec<(Option<i64>, (String, String))> = models
        .iter()
        .filter(|model| model["visibility"].as_str() == Some("list"))
        .filter_map(|model| {
            let slug = model["slug"].as_str().filter(|slug| !slug.is_empty())?;
            let name = model["display_name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(slug);
            Some((
                model["priority"].as_i64(),
                (slug.to_string(), name.to_string()),
            ))
        })
        .collect();
    // A stable sort keeps the catalog's order for equal priorities, and an
    // entry without a priority goes after every entry that has one.
    entries.sort_by_key(|(priority, _)| priority.map_or((true, 0), |value| (false, value)));
    entries.into_iter().map(|(_, entry)| entry).collect()
}

/// Parses the same `codex debug models` output as [`parse_models`] into each
/// listed model's reasoning levels and default. Unknown words (`ultra`,
/// `persistent`) are dropped; a model left with no known level is left out.
pub fn parse_model_efforts(
    stdout: &[String],
) -> std::collections::BTreeMap<String, crate::catalog::ModelEffort> {
    use crate::catalog::{ModelEffort, parse_effort};
    let mut efforts = std::collections::BTreeMap::new();
    let Ok(value) = serde_json::from_str::<Value>(&stdout.join("\n")) else {
        return efforts;
    };
    let Some(models) = value["models"].as_array() else {
        return efforts;
    };
    for model in models {
        if model["visibility"].as_str() != Some("list") {
            continue;
        }
        let Some(slug) = model["slug"].as_str().filter(|slug| !slug.is_empty()) else {
            continue;
        };
        let levels: Vec<Effort> = model["supported_reasoning_levels"]
            .as_array()
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|level| parse_effort(level["effort"].as_str()?))
                    .collect()
            })
            .unwrap_or_default();
        if levels.is_empty() {
            continue;
        }
        let default = model["default_reasoning_level"]
            .as_str()
            .and_then(parse_effort);
        efforts.insert(slug.to_string(), ModelEffort { levels, default });
    }
    efforts
}

/// `codex-cli 0.171.0` to `(0, 171)`.
fn parse_version(line: &str) -> Option<(u64, u64)> {
    let version = line.split_whitespace().last()?;
    let mut parts = version.split('.').map(|p| p.parse::<u64>().ok());
    Some((parts.next()??, parts.next()??))
}

/// Error items are warnings (such as the missing model catalog) and are left out.
fn item_event(item: &Value) -> Option<HarnessEvent> {
    match item["type"].as_str()? {
        "agent_message" => Some(HarnessEvent::Text {
            text: item["text"].as_str()?.to_string(),
        }),
        "command_execution" => Some(HarnessEvent::Tool {
            name: "shell".to_string(),
            detail: item["command"].as_str()?.to_string(),
        }),
        "file_change" => {
            let paths: Vec<&str> = item["changes"]
                .as_array()?
                .iter()
                .filter_map(|change| change["path"].as_str())
                .collect();
            Some(HarnessEvent::Tool {
                name: "edit".to_string(),
                detail: paths.join(", "),
            })
        }
        _ => None,
    }
}

fn last_message(lines: &[Value]) -> String {
    lines
        .iter()
        .rev()
        .find(|v| v["type"] == "item.completed" && v["item"]["type"] == "agent_message")
        .and_then(|v| v["item"]["text"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// The failed turn's error, or the last error that is not a retry notice.
fn final_error(lines: &[Value]) -> Option<String> {
    let failed_turn = lines
        .iter()
        .rev()
        .find(|v| v["type"] == "turn.failed")
        .and_then(|v| v["error"]["message"].as_str());
    let last_error = || {
        lines
            .iter()
            .rev()
            .filter(|v| v["type"] == "error")
            .filter_map(|v| v["message"].as_str())
            .find(|m| !m.starts_with("Reconnecting"))
    };
    failed_turn.or_else(last_error).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Effort, HarnessKind, Mode};
    use crate::runner::{FailureKind, Role};
    use serde_json::json;

    const TASK: &str = include_str!("../../tests/fixtures/codex/deepseek-task.jsonl");
    const AUTH: &str = include_str!("../../tests/fixtures/codex/deepseek-auth-failure.jsonl");

    fn codex_with(provider: CodexProvider, model: &str) -> Codex {
        codex_with_effort(provider, model, None)
    }

    fn codex_with_effort(provider: CodexProvider, model: &str, effort: Option<Effort>) -> Codex {
        let lane = Lane {
            harness: HarnessKind::Codex,
            bin: "codex".into(),
            provider: Some(provider),
            model: Some(model.into()),
            base_url: None,
            account: None,
            effort,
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
        };
        Codex::new("deepseek", &lane, Path::new("/data"))
    }

    fn codex() -> Codex {
        codex_with(CodexProvider::Deepseek, "deepseek-flash")
    }

    fn codex_gateway() -> Codex {
        codex_gateway_in(Path::new("/data"))
    }

    fn codex_gateway_in(data_home: &Path) -> Codex {
        let lane = Lane {
            harness: HarnessKind::Codex,
            bin: "codex".into(),
            provider: Some(CodexProvider::Gateway),
            model: Some("group/gpt-anywhere".into()),
            base_url: Some("http://127.0.0.1:3425/v1".into()),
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
        };
        Codex::new("gateway", &lane, data_home)
    }

    fn codex_account(account: &str) -> Codex {
        let lane = Lane {
            harness: HarnessKind::Codex,
            bin: "codex".into(),
            provider: Some(CodexProvider::Openai),
            model: Some("gpt-5.4".into()),
            base_url: None,
            account: Some(account.into()),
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
        };
        Codex::new("gpt", &lane, Path::new("/data"))
    }

    /// The lane's codex home, built the same way `Codex::new` builds it.
    fn home_of(name: &str) -> PathBuf {
        Path::new("/data").join("onerig").join("codex").join(name)
    }

    fn home() -> PathBuf {
        home_of("deepseek")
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

    fn output(text: &str, exit_code: Option<i32>) -> Output {
        Output {
            exit_code,
            stdout: text.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        }
    }

    fn answer(line: &str) -> Output {
        Output {
            exit_code: Some(0),
            stdout: vec![line.into()],
            stderr_tail: String::new(),
        }
    }

    #[test]
    fn a_task_runs_in_its_own_codex_home_pointed_at_deepseek() {
        let spawn = codex().spawn(&job());

        assert_eq!(spawn.program, PathBuf::from("codex"));
        assert_eq!(
            spawn.args.join(" "),
            "exec --json --skip-git-repo-check --sandbox workspace-write --model deepseek-flash -"
        );
        assert_eq!(spawn.stdin.as_deref(), Some("the task"));
        assert_eq!(
            spawn.env_set,
            [("CODEX_HOME".to_string(), home().display().to_string())]
        );
        let (path, config) = &spawn.files[0];
        assert_eq!(path, &home().join("config.toml"));
        assert!(config.starts_with("model = \"deepseek-flash\"\nmodel_provider = \"deepseek\"\n"));
        assert!(config.contains("base_url = \"https://api.deepseek.com/\"\nwire_api = \"responses\"\nenv_key = \"DEEPSEEK_API_KEY\"\n"));
        assert!(!config.contains("sk-"));
    }

    #[test]
    fn an_openai_account_lane_uses_its_own_codex_home_and_drops_api_keys() {
        let adapter = codex_account("work");
        let home = crate::config::account_home(Path::new("/data"), HarnessKind::Codex, "work");
        let value = home.display().to_string();

        let spawn = adapter.spawn(&job());
        assert_eq!(spawn.env_set, [("CODEX_HOME".to_string(), value.clone())]);
        assert_eq!(
            spawn.env_remove,
            ["CODEX_API_KEY".to_string(), "OPENAI_API_KEY".to_string()]
        );
        assert_eq!(spawn.dirs, std::slice::from_ref(&home));
        for probe in adapter.probe_spawns() {
            assert_eq!(probe.env_set, [("CODEX_HOME".to_string(), value.clone())]);
        }
        assert_eq!(spawn.files.len(), 0);
    }

    #[test]
    fn interactive_resumes_a_session_and_names_the_model_on_a_fresh_one() {
        let fresh = codex().interactive(Some("o3"), None, "hello").unwrap();
        let resumed = codex()
            .interactive(Some("o3"), Some("th_1"), "hello")
            .unwrap();

        assert_eq!(fresh.args, ["--model", "o3", "hello"]);
        assert_eq!(resumed.args, ["resume", "th_1", "hello"]);
        for spawn in [fresh, resumed] {
            assert_eq!(spawn.program, PathBuf::from("codex"));
            assert_eq!(spawn.files.len(), 1);
            assert_eq!(spawn.files[0].0, home().join("config.toml"));
        }
    }

    #[test]
    fn an_openai_interactive_spawn_has_no_config_file() {
        let spawn = codex_with(CodexProvider::Openai, "gpt-5.4")
            .interactive(None, None, "hello")
            .unwrap();

        assert_eq!(spawn.args, ["hello"]);
        assert!(spawn.files.is_empty());
    }

    #[test]
    fn a_resumed_worker_moves_to_exec_resume_and_replaces_the_sandbox_flag() {
        let resumed = codex().spawn(&job_with(Some("th_123"), true));
        assert_eq!(
            resumed.args,
            [
                "exec",
                "resume",
                "th_123",
                "--json",
                "--skip-git-repo-check",
                "-c",
                "sandbox_mode=\"workspace-write\"",
                "--model",
                "deepseek-flash",
                "-",
            ]
        );
        assert_eq!(resumed.stdin.as_deref(), Some("the task"));
        assert_eq!(
            resumed.env_set,
            [("CODEX_HOME".to_string(), home().display().to_string())]
        );
    }

    #[test]
    fn a_persisted_openai_worker_drops_ephemeral_and_a_resumed_one_keeps_the_rest() {
        let adapter = codex_with(CodexProvider::Openai, "gpt-5.4");
        let cold = adapter.spawn(&job());
        let persisted = adapter.spawn(&job_with(None, true));
        let resumed = adapter.spawn(&job_with(Some("th_123"), true));

        assert!(cold.args.contains(&"--ephemeral".to_string()));
        assert!(!persisted.args.contains(&"--ephemeral".to_string()));
        assert!(persisted.args.contains(&"--ignore-user-config".to_string()));
        assert!(!resumed.args.contains(&"--ephemeral".to_string()));
        assert!(resumed.args.contains(&"--ignore-user-config".to_string()));
        assert_eq!(&resumed.args[..3], ["exec", "resume", "th_123"]);
        assert_eq!(resumed.args.last().map(String::as_str), Some("-"));
    }

    #[test]
    fn planner_and_reviewer_sessions_are_never_persisted() {
        for role in [Role::Planner, Role::Reviewer] {
            let spawn = codex_with(CodexProvider::Openai, "gpt-5.4").spawn(&Job {
                role,
                persist: true,
                ..job()
            });

            assert!(spawn.args.contains(&"--ephemeral".to_string()), "{role:?}");
        }
    }

    #[test]
    fn a_gateway_lane_gets_its_own_home_key_and_responses_provider() {
        let schema = r#"{"type":"object"}"#;
        let planner_job = Job {
            role: Role::Planner,
            schema: Some(schema),
            ..job()
        };
        let gateway_home = home_of("gateway");

        let spawn = codex_gateway().spawn(&planner_job);

        assert_eq!(
            spawn.env_set,
            [
                ("CODEX_HOME".to_string(), gateway_home.display().to_string()),
                ("ONERIG_GATEWAY_KEY".to_string(), "onerig".to_string()),
            ]
        );
        assert!(!spawn.args.contains(&"--ignore-user-config".to_string()));
        assert!(!spawn.args.contains(&"--ephemeral".to_string()));
        assert!(!spawn.args.contains(&"--output-schema".to_string()));
        assert!(
            spawn.stdin.as_deref().unwrap().contains("JSON Schema"),
            "{:?}",
            spawn.stdin
        );
        let (path, config) = &spawn.files[0];
        assert_eq!(spawn.files.len(), 1);
        assert_eq!(path, &gateway_home.join("config.toml"));
        assert_eq!(
            config,
            "model = \"group/gpt-anywhere\"\n\
             model_provider = \"gateway\"\n\n\
             [model_providers.gateway]\n\
             name = \"gateway\"\n\
             base_url = \"http://127.0.0.1:3425/v1\"\n\
             wire_api = \"responses\"\n\
             env_key = \"ONERIG_GATEWAY_KEY\"\n"
        );
    }

    #[test]
    fn a_gateway_lane_with_a_token_sends_it_as_the_key() {
        let home = tempfile::tempdir().unwrap();
        crate::gateway::write_endpoint(home.path(), "127.0.0.1:3425").unwrap();
        std::fs::write(crate::gateway::token_path(home.path()), "t0k3n").unwrap();
        let gateway_home = home.path().join("onerig").join("codex").join("gateway");

        let spawn = codex_gateway_in(home.path()).spawn(&job());

        assert_eq!(
            spawn.env_set,
            [
                ("CODEX_HOME".to_string(), gateway_home.display().to_string()),
                ("ONERIG_GATEWAY_KEY".to_string(), "t0k3n".to_string()),
            ]
        );
    }

    #[test]
    fn a_gateway_probe_runs_version_and_help_only_and_passes_without_a_key() {
        let adapter = codex_gateway();
        let spawns = adapter.probe_spawns();
        let gateway_home = home_of("gateway");

        assert_eq!(spawns.len(), 2, "{spawns:?}");
        assert_eq!(spawns[0].args, ["--version"]);
        assert_eq!(spawns[1].args, ["exec", "--help"]);
        assert_eq!(
            spawns[0].env_set,
            [
                ("CODEX_HOME".to_string(), gateway_home.display().to_string()),
                ("ONERIG_GATEWAY_KEY".to_string(), "onerig".to_string()),
            ]
        );
        assert_eq!(
            adapter.probe_result(&[answer("codex-cli 0.171.0"), answer("      --json")]),
            Ok(Probe {
                version: "codex-cli 0.171.0".into()
            })
        );
        assert!(matches!(
            adapter.probe_result(&[answer("codex-cli 0.163.9"), answer("--json")]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[answer("codex-cli 0.171.0"), answer("no flags")]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[answer("codex-cli 0.171.0")]),
            Err(ProbeError::Unsupported(_))
        ));
    }

    #[test]
    fn the_captured_task_streams_messages_commands_and_edits_and_ends_done() {
        let adapter = codex();

        let events: Vec<HarnessEvent> = TASK.lines().flat_map(|l| adapter.parse(l)).collect();
        let outcome = adapter.outcome(&job(), &output(TASK, Some(0)));

        assert_eq!(
            events[0],
            HarnessEvent::Started {
                model: Some("deepseek-flash".into())
            }
        );
        assert_eq!(
            events[1],
            HarnessEvent::Session {
                id: "01a209c1-0785-7a00-8701-3ef42f1c5e75".into()
            }
        );
        assert!(events.contains(&HarnessEvent::Tool {
            name: "shell".into(),
            detail: "/bin/zsh -c 'cat calc.py'".into()
        }));
        assert!(events.contains(&HarnessEvent::Tool {
            name: "edit".into(),
            detail: "/work/toy/calc.py, /work/toy/test_calc.py".into()
        }));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, HarnessEvent::Text { text } if text.contains("metadata")))
        );
        assert!(
            matches!(outcome, Outcome::Done { text, structured: None } if text.starts_with("Implemented `subtract(a, b)`"))
        );
    }

    #[test]
    fn the_captured_turn_reports_its_usage_with_cached_tokens_apart() {
        let adapter = codex();
        let turn = TASK
            .lines()
            .find(|l| serde_json::from_str::<Value>(l).unwrap()["type"] == "turn.completed")
            .unwrap();
        let item = TASK
            .lines()
            .find(|l| serde_json::from_str::<Value>(l).unwrap()["type"] == "item.completed")
            .unwrap();

        assert_eq!(
            adapter.parse(turn),
            [HarnessEvent::Usage(Usage {
                input: 15_476,
                output: 1_859,
                cache_read: 62_848,
                cache_write: 0,
                cost_micros: None,
            })]
        );
        assert!(!adapter.parse(item).iter().any(usage_event));
        assert!(!adapter.reports_cost());
    }

    fn usage_event(event: &HarnessEvent) -> bool {
        matches!(event, HarnessEvent::Usage(_))
    }

    #[test]
    fn the_captured_invalid_key_is_an_auth_failure_after_the_retries() {
        let outcome = codex().outcome(&job(), &output(AUTH, Some(1)));

        assert!(
            matches!(outcome, Outcome::Failed { kind: FailureKind::Auth, message, .. }
            if message.starts_with("unexpected status 401 Unauthorized"))
        );
    }

    #[test]
    fn an_empty_balance_is_quota_and_other_errors_are_unknown() {
        let balance = json!({ "type": "turn.failed", "error": { "message":
            "unexpected status 402 Payment Required: Insufficient Balance" } })
        .to_string();
        let rate_limit = json!({ "type": "turn.failed", "error": { "message":
            "unexpected status 429 Too Many Requests: rate_limit_exceeded" } })
        .to_string();
        let overloaded =
            json!({ "type": "error", "message": "unexpected status 503 Service Unavailable" })
                .to_string();

        let quota = codex().outcome(&job(), &output(&balance, Some(1)));
        let chatgpt_quota = codex_with(CodexProvider::Openai, "gpt-5.4")
            .outcome(&job(), &output(&rate_limit, Some(1)));
        let unknown = codex().outcome(&job(), &output(&overloaded, Some(1)));

        assert!(matches!(
            quota,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(matches!(
            chatgpt_quota,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(
            matches!(unknown, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message.contains("503"))
        );
    }

    #[test]
    fn litellm_budget_rate_limit_and_auth_errors_are_classified() {
        let budget = json!({ "type": "turn.failed", "error": { "message":
            "unexpected status 422 Unprocessable Entity: Budget has been exceeded! \
             Current cost: 0.2, Max budget: 0.1" } })
        .to_string();
        let rate_limit = json!({ "type": "turn.failed", "error": { "message":
            "litellm.RateLimitError: AnthropicException - Rate limit reached" } })
        .to_string();
        let auth = json!({ "type": "turn.failed", "error": { "message":
            "Authentication Error, Invalid proxy server token passed" } })
        .to_string();
        let unprocessable = json!({ "type": "turn.failed", "error": { "message":
            "unexpected status 422 Unprocessable Entity: model does not support tools" } })
        .to_string();

        let budget = codex().outcome(&job(), &output(&budget, Some(1)));
        let rate_limit = codex().outcome(&job(), &output(&rate_limit, Some(1)));
        let auth = codex().outcome(&job(), &output(&auth, Some(1)));
        let unprocessable = codex().outcome(&job(), &output(&unprocessable, Some(1)));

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

    #[test]
    fn a_context_overflow_text_from_codex_stays_unknown_until_a_capture_shows_it() {
        let text = json!({ "type": "turn.failed", "error": { "message":
            "context window exceeded" } })
        .to_string();

        let outcome = codex().outcome(&job(), &output(&text, Some(1)));

        assert!(
            matches!(&outcome, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message == "context window exceeded"),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_run_that_never_finished_its_turn_reports_its_exit_and_stderr() {
        let mut ended = output("{\"type\":\"turn.started\"}", Some(2));
        ended.stderr_tail = "panic\n".into();

        let outcome = codex().outcome(&job(), &ended);
        let killed = codex().outcome(&job(), &output("", None));

        assert!(
            matches!(outcome, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message == "codex ended without finishing its turn (exit code 2): panic")
        );
        assert!(matches!(killed, Outcome::Failed { message, .. }
            if message == "codex ended without finishing its turn (a signal)"));
    }

    fn probe(version: &str, help: &str, key_exit: i32) -> [Output; 3] {
        let out = |line: &str, exit| Output {
            exit_code: Some(exit),
            stdout: vec![line.into()],
            stderr_tail: String::new(),
        };
        [out(version, 0), out(help, 0), out("", key_exit)]
    }

    #[test]
    fn the_probe_needs_a_recent_codex_with_json_output_and_the_key() {
        let adapter = codex();

        assert_eq!(
            adapter.probe_result(&probe("codex-cli 0.171.0", "      --json", 0)),
            Ok(Probe {
                version: "codex-cli 0.171.0".into()
            })
        );
        assert!(matches!(
            adapter.probe_result(&probe("codex-cli 0.163.9", "--json", 0)),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&probe("garbage", "--json", 0)),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&probe("codex-cli 0.171.0", "no flags", 0)),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(
            matches!(adapter.probe_result(&probe("codex-cli 0.171.0", "--json", 1)), Err(ProbeError::NotLoggedIn(m)) if m.starts_with("DEEPSEEK_API_KEY"))
        );
        assert!(matches!(
            adapter.probe_result(&[]),
            Err(ProbeError::Unsupported(_))
        ));
    }

    #[test]
    fn the_key_check_reads_the_variable_without_printing_it() {
        let spawns = codex().probe_spawns();
        let expected = if cfg!(windows) {
            vec![
                "/C".to_string(),
                "if defined DEEPSEEK_API_KEY (exit 0) else (exit 1)".to_string(),
            ]
        } else {
            vec!["-c".to_string(), "[ -n \"$DEEPSEEK_API_KEY\" ]".to_string()]
        };

        assert_eq!(spawns[2].args, expected);
        assert_eq!(codex().quota_spawn(), None);
    }

    fn model_lines(value: Value) -> Vec<String> {
        value.to_string().lines().map(str::to_string).collect()
    }

    #[test]
    fn parse_models_keeps_only_entries_the_picker_lists() {
        let lines = model_lines(json!({ "models": [
            { "slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list", "priority": 1 },
            { "slug": "gpt-hidden", "display_name": "Hidden", "visibility": "hide", "priority": 0 },
            { "slug": "", "display_name": "No Slug", "visibility": "list", "priority": 2 },
            { "slug": "gpt-6-sol", "display_name": "GPT-6 Sol", "visibility": "list", "priority": 3 }
        ] }));

        assert_eq!(
            parse_models(&lines),
            [
                ("gpt-6.2-sol".to_string(), "GPT-6.2 Sol".to_string()),
                ("gpt-6-sol".to_string(), "GPT-6 Sol".to_string()),
            ]
        );
    }

    #[test]
    fn parse_models_orders_by_integer_priority_and_puts_missing_on_last() {
        let lines = model_lines(json!({ "models": [
            { "slug": "third", "visibility": "list", "priority": 30 },
            { "slug": "no-priority", "visibility": "list" },
            { "slug": "first", "visibility": "list", "priority": 10 },
            { "slug": "second-a", "visibility": "list", "priority": 20 },
            { "slug": "second-b", "visibility": "list", "priority": 20 }
        ] }));

        assert_eq!(
            parse_models(&lines),
            [
                ("first".to_string(), "first".to_string()),
                ("second-a".to_string(), "second-a".to_string()),
                ("second-b".to_string(), "second-b".to_string()),
                ("third".to_string(), "third".to_string()),
                ("no-priority".to_string(), "no-priority".to_string()),
            ]
        );
    }

    #[test]
    fn parse_models_uses_the_slug_when_the_display_name_is_missing() {
        let lines = model_lines(json!({ "models": [
            { "slug": "gpt-6-sol", "visibility": "list", "priority": 1 },
            { "slug": "gpt-6-luna", "display_name": "", "visibility": "list", "priority": 2 }
        ] }));

        assert_eq!(
            parse_models(&lines),
            [
                ("gpt-6-sol".to_string(), "gpt-6-sol".to_string()),
                ("gpt-6-luna".to_string(), "gpt-6-luna".to_string()),
            ]
        );
    }

    #[test]
    fn parse_models_reads_garbage_and_empty_output_as_no_models() {
        assert_eq!(parse_models(&["not json".to_string()]), Vec::new());
        assert_eq!(parse_models(&[]), Vec::new());
        assert_eq!(
            parse_models(&model_lines(json!({ "error": { "message": "no" } }))),
            Vec::new()
        );
    }

    const EFFORT_OVERRIDE: [&str; 2] = ["-c", "model_reasoning_effort=\"high\""];

    fn has_effort_override(args: &[String]) -> bool {
        args.windows(2).any(|w| w == EFFORT_OVERRIDE)
    }

    #[test]
    fn an_openai_lanes_effort_rides_on_fresh_resumed_and_lead_exec_spawns() {
        let adapter = codex_with_effort(CodexProvider::Openai, "gpt-6.3-astra", Some(Effort::High));
        let fresh = adapter.spawn(&job());
        let resumed = adapter.spawn(&job_with(Some("th_123"), true));
        let lead = adapter.spawn(&lead_job(Path::new("/r")));

        for spawn in [&fresh, &resumed, &lead] {
            assert!(has_effort_override(&spawn.args), "{:?}", spawn.args);
        }
    }

    #[test]
    fn an_openai_lanes_effort_comes_before_resume_or_model_in_interactive() {
        let adapter = codex_with_effort(CodexProvider::Openai, "gpt-6.3-astra", Some(Effort::High));

        let fresh = adapter.interactive(Some("o3"), None, "hello").unwrap();
        let resumed = adapter
            .interactive(Some("o3"), Some("th_1"), "hello")
            .unwrap();

        assert_eq!(
            fresh.args,
            [
                "-c",
                "model_reasoning_effort=\"high\"",
                "--model",
                "o3",
                "hello"
            ]
        );
        assert_eq!(
            resumed.args,
            [
                "-c",
                "model_reasoning_effort=\"high\"",
                "resume",
                "th_1",
                "hello"
            ]
        );
    }

    #[test]
    fn an_effort_never_appears_for_none_deepseek_or_gateway_lanes() {
        for adapter in [
            codex_with_effort(CodexProvider::Openai, "gpt-6.3-astra", None),
            codex_with_effort(
                CodexProvider::Deepseek,
                "deepseek-flash",
                Some(Effort::High),
            ),
            codex_with_effort(
                CodexProvider::Gateway,
                "group/gpt-anywhere",
                Some(Effort::High),
            ),
        ] {
            let spawn = adapter.spawn(&job());
            assert!(!has_effort_override(&spawn.args), "{:?}", spawn.args);
            let interactive = adapter.interactive(Some("m"), None, "hello").unwrap();
            assert!(
                !interactive
                    .args
                    .iter()
                    .any(|arg| arg.contains("model_reasoning_effort")),
                "{:?}",
                interactive.args
            );
        }
    }

    #[test]
    fn parse_model_efforts_reads_listed_levels_and_drops_unknown_words() {
        let lines = model_lines(json!({ "models": [
            {
                "slug": "gpt-6.3-astra",
                "visibility": "list",
                "supported_reasoning_levels": [
                    { "effort": "low" },
                    { "effort": "medium" },
                    { "effort": "high" },
                    { "effort": "xhigh" },
                    { "effort": "max" },
                    { "effort": "ultra" },
                    { "effort": "persistent" }
                ],
                "default_reasoning_level": "low"
            },
            {
                "slug": "gpt-hidden",
                "visibility": "hide",
                "supported_reasoning_levels": [{ "effort": "high" }]
            },
            {
                "slug": "gpt-ultra",
                "visibility": "list",
                "supported_reasoning_levels": [{ "effort": "ultra" }]
            }
        ] }));

        let efforts = parse_model_efforts(&lines);

        assert_eq!(efforts.len(), 1, "{efforts:?}");
        let known = &efforts["gpt-6.3-astra"];
        assert_eq!(
            known.levels,
            [
                Effort::Low,
                Effort::Medium,
                Effort::High,
                Effort::Xhigh,
                Effort::Max
            ]
        );
        assert_eq!(known.default, Some(Effort::Low));
    }

    #[test]
    fn parse_model_efforts_reads_garbage_and_empty_output_as_empty() {
        assert!(parse_model_efforts(&["not json".to_string()]).is_empty());
        assert!(parse_model_efforts(&[]).is_empty());
        assert!(
            parse_model_efforts(&model_lines(json!({ "error": { "message": "no" } }))).is_empty()
        );
    }

    #[test]
    fn versions_are_read_from_the_last_word() {
        assert_eq!(parse_version("codex-cli 0.171.0"), Some((0, 171)));
        assert_eq!(parse_version("1.2"), Some((1, 2)));
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("codex x.y"), None);
    }

    #[test]
    fn openai_provider_uses_default_codex_home_and_login_status() {
        let adapter = codex_with(CodexProvider::Openai, "gpt-5.4");
        let probes = adapter.probe_spawns();

        assert_eq!(probes[2].program, PathBuf::from("codex"));
        assert_eq!(probes[2].args, ["login", "status"]);
        assert!(probes[2].env_set.is_empty());
        assert!(matches!(
            adapter.probe_result(&probe("codex-cli 0.171.0", "--json", 1)),
            Err(ProbeError::NotLoggedIn(m)) if m.contains("codex login")
        ));
    }

    #[test]
    fn planner_role_uses_read_only_sandbox_and_schema_per_provider() {
        let schema = r#"{"type":"object"}"#;
        let planner_job = Job {
            role: Role::Planner,
            schema: Some(schema),
            ..job()
        };

        let openai_spawn = codex_with(CodexProvider::Openai, "gpt-5.4").spawn(&planner_job);
        let deepseek_spawn = codex().spawn(&planner_job);

        assert!(openai_spawn.env_set.is_empty());
        assert!(
            openai_spawn
                .args
                .contains(&"--ignore-user-config".to_string())
        );
        assert!(openai_spawn.args.contains(&"--ephemeral".to_string()));
        assert!(openai_spawn.args.contains(&"read-only".to_string()));
        assert!(openai_spawn.args.contains(&"--output-schema".to_string()));
        assert_eq!(
            openai_spawn.files[0].0,
            Path::new("/r").join("raw-1.schema.json")
        );
        assert_eq!(openai_spawn.files[0].1, schema);
        assert!(
            openai_spawn
                .stdin
                .as_deref()
                .unwrap()
                .starts_with("You are the planner")
        );

        assert!(deepseek_spawn.args.contains(&"read-only".to_string()));
        assert!(
            deepseek_spawn
                .stdin
                .as_deref()
                .unwrap()
                .contains("JSON Schema")
        );
    }

    #[test]
    fn schema_outcome_extracts_json_or_fails_unknown() {
        let schema_job = Job {
            role: Role::Planner,
            schema: Some(r#"{"type":"object"}"#),
            ..job()
        };
        let valid = [
            json!({"type":"item.completed","item":{"type":"agent_message","text":"```json\n{\"tasks\":[]}\n```"}}).to_string(),
            json!({"type":"item.completed","item":{"type":"command_execution","command":"ls"}}).to_string(),
            json!({"type":"turn.completed"}).to_string(),
        ]
        .join("\n");
        let invalid = [
            json!({"type":"item.completed","item":{"type":"agent_message","text":"no json"}})
                .to_string(),
            json!({"type":"turn.completed"}).to_string(),
        ]
        .join("\n");

        let ok = codex().outcome(&schema_job, &output(&valid, Some(0)));
        let bad = codex().outcome(&schema_job, &output(&invalid, Some(0)));

        assert_eq!(
            ok,
            Outcome::Done {
                text: "```json\n{\"tasks\":[]}\n```".into(),
                structured: Some(json!({"tasks": []})),
            }
        );
        assert!(matches!(
            bad,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));
    }

    fn lead_job(run_dir: &Path) -> Job {
        Job {
            role: Role::Lead,
            run_dir: run_dir.to_path_buf(),
            ..job_with(None, true)
        }
    }

    fn mcp_overrides() -> [&'static str; 5] {
        [
            "mcp_servers.onerig.command=\"/opt/onerig\"",
            "mcp_servers.onerig.args=[\"mcp\",\"--session\",\"s1\",\"--wait-max\",\"45\"]",
            "mcp_servers.onerig.tool_timeout_sec=960",
            "mcp_servers.onerig.default_tools_approval_mode=\"approve\"",
            "mcp_servers.onerig.enabled_tools=[\"delegate\",\"wait\",\"ask_owner\",\"ask_project\",\"delegate_in\",\"list_projects\",\"status\",\"diff\",\"second_opinion\",\"search_history\",\"read_history\"]",
        ]
    }

    #[test]
    fn a_codex_lead_gets_onerig_through_config_overrides_before_the_model() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        let spawn = codex().spawn(&lead_job(dir.path()));

        let mut expected = vec![
            "exec",
            "--json",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
        ];
        for value in mcp_overrides() {
            expected.extend(["-c", value]);
        }
        expected.extend(["--model", "deepseek-flash", "-"]);
        assert_eq!(spawn.args, expected);
    }

    #[test]
    fn a_codex_lead_screen_takes_the_role_and_two_tools_and_no_prompt() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_native_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1")
            .unwrap();

        let args = codex().lead_screen(dir.path(), true).args;

        let role = args[1].strip_prefix("developer_instructions=").unwrap();
        assert!(!role.contains('\n'), "one line for codex.cmd: {role}");
        assert_eq!(
            serde_json::from_str::<String>(role).unwrap(),
            crate::lead::native_role()
        );
        let mut expected = vec!["-c", args[1].as_str()];
        for value in [
            "mcp_servers.onerig.command=\"/opt/onerig\"",
            "mcp_servers.onerig.args=[\"mcp\",\"--session\",\"s1\",\"--native\",\"--wait-max\",\"45\"]",
            "mcp_servers.onerig.tool_timeout_sec=960",
            "mcp_servers.onerig.default_tools_approval_mode=\"approve\"",
            "mcp_servers.onerig.enabled_tools=[\"delegate\",\"wait\"]",
        ] {
            expected.extend(["-c", value]);
        }
        expected.extend(["--sandbox", "read-only", "--model", "deepseek-flash"]);
        assert_eq!(args, expected);
    }

    #[test]
    fn a_codex_lead_screen_without_yolo_asks_before_a_tool() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_native_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1")
            .unwrap();

        let args = codex().lead_screen(dir.path(), false).args;

        assert!(
            args.iter()
                .any(|arg| arg == "mcp_servers.onerig.default_tools_approval_mode=\"prompt\""),
            "{args:?}"
        );
    }

    #[test]
    fn a_resumed_codex_lead_keeps_the_overrides_and_the_sandbox_mode() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();
        let job = Job {
            resume: Some("th_123".to_string()),
            ..lead_job(dir.path())
        };

        let spawn = codex().spawn(&job);

        let mut expected = vec![
            "exec",
            "resume",
            "th_123",
            "--json",
            "--skip-git-repo-check",
            "-c",
            "sandbox_mode=\"read-only\"",
        ];
        for value in mcp_overrides() {
            expected.extend(["-c", value]);
        }
        expected.extend(["--model", "deepseek-flash", "-"]);
        assert_eq!(spawn.args, expected);
    }

    #[test]
    fn a_yolo_lead_gets_the_full_access_sandbox_fresh_and_resumed() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        let fresh = codex().spawn(&Job {
            yolo: true,
            ..lead_job(dir.path())
        });
        assert!(
            fresh
                .args
                .windows(2)
                .any(|w| w == ["--sandbox", "danger-full-access"]),
            "{:?}",
            fresh.args
        );

        let resumed = codex().spawn(&Job {
            yolo: true,
            resume: Some("th_123".to_string()),
            ..lead_job(dir.path())
        });
        assert!(
            resumed
                .args
                .windows(2)
                .any(|w| w == ["-c", "sandbox_mode=\"danger-full-access\""]),
            "{:?}",
            resumed.args
        );
        assert!(
            !resumed.args.iter().any(|a| a == "--sandbox"),
            "{:?}",
            resumed.args
        );

        // A worker with the flag keeps its workspace sandbox.
        let worker = codex().spawn(&Job {
            yolo: true,
            ..job_with(None, false)
        });
        assert!(
            worker
                .args
                .windows(2)
                .any(|w| w == ["--sandbox", "workspace-write"]),
            "{:?}",
            worker.args
        );
    }

    #[test]
    fn only_the_lead_role_gets_the_onerig_config_overrides() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        let spawn = codex().spawn(&Job {
            role: Role::Planner,
            ..lead_job(dir.path())
        });

        assert!(
            !spawn
                .args
                .iter()
                .any(|arg| arg.contains("mcp_servers.onerig")),
            "{:?}",
            spawn.args
        );
    }

    #[test]
    fn a_codex_lead_without_the_config_file_gets_no_overrides() {
        let dir = tempfile::tempdir().unwrap();

        let spawn = codex().spawn(&lead_job(dir.path()));

        assert!(
            !spawn
                .args
                .iter()
                .any(|arg| arg.contains("mcp_servers.onerig")),
            "{:?}",
            spawn.args
        );
    }
}
