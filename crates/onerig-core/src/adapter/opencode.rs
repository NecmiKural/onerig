//! OpenCode CLI (`opencode run --format json`) adapter for workers, planners,
//! and reviewers using OpenCode Go or configured providers.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    Adapter, Output, Spawn, add_account_env, append_schema_instruction, classify_error_text,
    exit_message, json_lines, lane_fields, overflow, prepend_role, probe_with, structured_or_done,
    usd_micros,
};
use crate::config::{HarnessKind, Lane};
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, QuotaWindow,
    QuotaWindowReport, Role, Usage,
};

/// The provider name onerig adds to OpenCode's configuration for a gateway.
const GATEWAY_PROVIDER: &str = "onerig-gateway";

/// OpenCode Go's plan usage endpoint (rolling 5h, weekly and monthly windows,
/// used percent and reset time). Authenticated with the same API key as
/// inference; it is not under the inference base, so it is fixed here.
const GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";

const QUOTA_SIGNS: [&str; 11] = [
    "429",
    "rate limit",
    "rate_limit",
    "quota",
    "usage limit",
    "usage_limit",
    "insufficient balance",
    "too many requests",
    "credit",
    "budget has been exceeded",
    "budget_exceeded",
];

const AUTH_SIGNS: [&str; 9] = [
    "401",
    "403",
    "unauthorized",
    "not authenticated",
    "invalid api key",
    "api key",
    "auth login",
    "authentication",
    "invalid proxy server token",
];

/// OpenCode 2.4.1's own context-overflow phrases, its `On` list, each written
/// as the pieces that must appear in order (design section 6.2).
const OVERFLOW_PHRASES: &[&[&str]] = &[
    &["prompt is too long"],
    &["input is too long for requested model"],
    &["input is too long for the requested model"],
    &["input is too long for selected model"],
    &["input is too long for the selected model"],
    &["too large for the model", "configured input limit"],
    &["exceeded this model context window limit"],
    &["exceeds the context window"],
    &["exceeds ", "maximum context length of "],
    &["exceeds ", "maximum context length ("],
    &["exceeds ", "maximum context length("],
    &["input token count", "exceeds the maximum"],
    &["number of input tokens exceeds maximum length"],
    &["tokens in request more than max tokens allowed"],
    &["maximum prompt length is "],
    &["reduce the length of the messages"],
    &["requested input length ", "exceeds maximum input length"],
    &["maximum context length is ", " tokens"],
    &["exceeds ", "maximum allowed input length of ", " token"],
    &["input", "is longer than the model", "context length"],
    &["exceeds the limit of "],
    &["exceeds the available context size"],
    &["greater than the context length"],
    &["`inputs` tokens + `max_new_tokens` must be <= "],
    &["context window exceeds limit"],
    &["context window exceeded"],
    &["exceeded model token limit"],
    &["context_length_exceeded"],
    &["context length exceeded"],
    &["context_length exceeded"],
    &["context length_exceeded"],
    &["context length is only ", " tokens"],
    &["input length", "exceeds", "context length"],
    &["prompt too long"],
    &["prompt exceeds max length"],
    &["prompt 超长"],
    &["too large for model with ", " maximum context length"],
    &["prompt has ", "but the configured context size is "],
    &["model_context_window_exceeded"],
    &["range of input length should be"],
    &["too many tokens"],
    &["token limit exceeded"],
    &["request_too_large"],
];

/// OpenCode 2.4.1's `Un` list, but for its two throttling prefixes (shared,
/// in `overflow.rs`), plus five onerig adds because a daily token or spend
/// limit must stay Quota: a message that matches one of these is not an
/// overflow although an overflow phrase is in it.
const NON_OVERFLOW_PHRASES: &[&[&str]] = &[
    &["rate limit"],
    &["too many requests"],
    &["max_tokens must be less than"],
    &["max tokens must be less than"],
    &["too many tokens", "please wait"],
    &["quota"],
    &["billing"],
    &["insufficient"],
    &["credit"],
    &["budget"],
];

/// Worker-only bash permissions, layered on top of `--auto`. `rm` is left to
/// the shared guard, whose rule depends on the targets. `git push` stays
/// denied unless the owner turned `[run] worker_push` on, which lifts the
/// block here, in the Claude worker rules and in the PATH guard together.
fn worker_permissions(push_allowed: bool) -> Value {
    let mut bash = json!({
        "*": "allow",
        "sudo *": "deny",
        "git reset --hard*": "deny",
        "git clean -f*": "deny"
    });
    if !push_allowed {
        bash["git push*"] = json!("deny");
    }
    json!({ "permission": { "bash": bash } })
}

/// The `OPENCODE_CONFIG_CONTENT` of a gateway lane: onerig's own OpenAI-
/// compatible provider, carrying the gateway's model, plus a worker's bash
/// permissions. Built with `serde_json` so a model name cannot break it.
fn gateway_config(
    base_url: &str,
    model: &str,
    key: &str,
    worker: bool,
    push_allowed: bool,
) -> Value {
    let mut config = json!({
        "enabled_providers": [GATEWAY_PROVIDER],
        "small_model": format!("{GATEWAY_PROVIDER}/{model}"),
        "provider": {
            GATEWAY_PROVIDER: {
                "npm": "@ai-sdk/openai-compatible",
                "name": "onerig gateway",
                "options": {
                    "baseURL": base_url,
                    "apiKey": key
                },
                "models": { (model): {} }
            }
        }
    });
    if worker {
        config["permission"] = worker_permissions(push_allowed)["permission"].clone();
    }
    config
}

/// The lead's part of `OPENCODE_CONFIG_CONTENT`: onerig's MCP server and the
/// read-only permissions the claude lead gets. OpenCode starts MCP servers
/// from its configuration, so the lead gets onerig here. `timeout` is in
/// milliseconds and OpenCode 2.4.1 defaults an MCP request to 5000, which
/// would cut `wait` and `ask_owner`, so 960000 covers `ask_owner` up to its
/// 900 s maximum. Without `codemode: false` OpenCode 2.6.6 shows the model
/// only the name `onerig`, and its tools have to be searched for and called
/// from a script. A lead without yolo reads and runs five read-only git
/// commands like the claude lead; with yolo it may run any command, a merge
/// or a push included, and still makes changes only through `delegate`.
/// `edit`, `task` and `todowrite` stay denied either way. These are 1.x key
/// names; OpenCode 2.4.6 still migrates them on load (`mcp.servers`,
/// `permissions` with `shell` and `subagent`). Built with `serde_json` so no
/// command or argument can break it.
fn lead_config(command: &str, args: &[String], yolo: bool) -> Value {
    let command: Vec<&str> = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect();
    let bash = if yolo {
        json!({ "*": "allow" })
    } else {
        git_reading_or("deny")
    };
    json!({
        "mcp": {
            "onerig": {
                "type": "local",
                "command": command,
                "enabled": true,
                "codemode": false,
                "timeout": 960000
            }
        },
        "permission": {
            "edit": "deny",
            "task": "deny",
            "todowrite": "deny",
            "webfetch": "allow",
            "websearch": "allow",
            "bash": bash
        }
    })
}

/// Bash rules that allow five read-only git commands and answer `rest` to every
/// other command.
fn git_reading_or(rest: &str) -> Value {
    json!({
        "*": rest,
        "git log*": "allow",
        "git diff*": "allow",
        "git status*": "allow",
        "git show*": "allow",
        "git grep*": "allow"
    })
}

pub struct OpenCode {
    bin: String,
    model: String,
    base_url: Option<String>,
    /// The key sent to a gateway lane, ours or another one's.
    gateway_key: String,
    /// The lane's own `XDG_DATA_HOME` on an account lane.
    account_home: Option<PathBuf>,
    /// `[run] worker_push`: the worker's bash rules let `git push` through.
    worker_push: bool,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
}

impl OpenCode {
    /// `data_home` is onerig's data directory; an account's login goes below it.
    pub fn new(lane: &Lane, data_home: &Path) -> OpenCode {
        let (bin, model, base_url, gateway_key, account_home) =
            lane_fields(HarnessKind::OpenCode, lane, data_home);
        OpenCode {
            bin,
            model,
            base_url,
            gateway_key,
            account_home,
            worker_push: false,
            idle_timeout: lane.idle_timeout,
        }
    }

    /// Lets a worker's bash rules run `git push`; `[run] worker_push`.
    pub fn with_worker_push(mut self, push_allowed: bool) -> OpenCode {
        self.worker_push = push_allowed;
        self
    }

    /// The OpenCode API key for a Go-plan lane: the `opencode-go/` provider
    /// talks to opencode.ai with the key OpenCode stores under `opencode` (or
    /// `opencode-go`) in its data dir's `auth.json`. A gateway lane or another
    /// provider has no Go plan to ask about.
    fn usage_key(&self) -> Option<String> {
        if self.base_url.is_some() || !self.model.starts_with("opencode-go/") {
            return None;
        }
        let path = usage_auth_path(self.account_home.as_deref())?;
        let text = std::fs::read_to_string(path).ok()?;
        usage_key_from_auth(&text)
    }

    /// OpenCode's own screen as the lead (`onerig lead`). The screen takes no
    /// `--agent` and no prompt file, so the role is the default agent of the
    /// inline configuration; it names its model because the owner's
    /// configuration may name one per agent. OpenCode reads these rules after
    /// the owner's and the last match wins, so with `yolo` they leave shell to
    /// the owner's own; without it OpenCode asks before each command and each
    /// `delegate`.
    pub fn lead_screen(&self, run_dir: &Path, yolo: bool) -> Spawn {
        let mut permission = json!({
            "edit": "deny",
            "task": "deny",
            "onerig_wait": "allow",
            "onerig_delegate": if yolo { "allow" } else { "ask" }
        });
        if !yolo {
            permission["bash"] = git_reading_or("ask");
        }
        let mut config = self
            .config_content(Role::Lead, None, yolo)
            .unwrap_or_else(|| json!({}));
        config["model"] = json!(self.model_arg());
        config["default_agent"] = json!("onerig");
        config["agent"] = json!({
            "onerig": {
                "mode": "primary",
                "description": "Leads the work and hands every change to onerig's workers",
                "model": self.model_arg(),
                "prompt": crate::lead::native_role(),
                "permission": permission
            }
        });
        if let Some((command, args)) = crate::lead::turn::mcp_server(run_dir) {
            config["mcp"] = lead_config(&command, &args, yolo)["mcp"].clone();
        }
        // Only a private server reads the variable (see `interactive`).
        let mut spawn = self.command(&["--standalone"]);
        spawn
            .env_set
            .push(("OPENCODE_CONFIG_CONTENT".to_string(), config.to_string()));
        spawn
    }

    fn command(&self, args: &[&str]) -> Spawn {
        let mut spawn = Spawn {
            program: self.bin.as_str().into(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
            ..Spawn::default()
        };
        add_account_env(
            &mut spawn,
            HarnessKind::OpenCode,
            self.account_home.as_deref(),
        );
        spawn
    }

    /// The model id OpenCode is asked for: onerig's provider on a gateway lane.
    fn model_arg(&self) -> String {
        self.requested_model(&self.model)
    }

    /// The model id OpenCode is asked for when `model` is named.
    fn requested_model(&self, model: &str) -> String {
        match self.base_url {
            Some(_) => format!("{GATEWAY_PROVIDER}/{model}"),
            None => model.to_string(),
        }
    }

    /// The `OPENCODE_CONFIG_CONTENT` for `role`: every role on a gateway lane,
    /// only the worker's permissions otherwise, and the lead's MCP server plus
    /// permissions when `lead` names it.
    fn config_content(
        &self,
        role: Role,
        lead: Option<&(String, Vec<String>)>,
        yolo: bool,
    ) -> Option<Value> {
        let base = match &self.base_url {
            Some(url) => Some(gateway_config(
                url,
                &self.model,
                &self.gateway_key,
                role == Role::Worker,
                self.worker_push,
            )),
            None if role == Role::Worker => Some(worker_permissions(self.worker_push)),
            None => None,
        };
        match (role, lead) {
            (Role::Lead, Some((command, args))) => Some(with_lead(base, command, args, yolo)),
            _ => base,
        }
    }
}

/// `base`, or an empty object, with the lead's MCP server and permissions.
fn with_lead(base: Option<Value>, command: &str, args: &[String], yolo: bool) -> Value {
    let mut config = base.unwrap_or_else(|| json!({}));
    let lead = lead_config(command, args, yolo);
    config["mcp"] = lead["mcp"].clone();
    config["permission"] = lead["permission"].clone();
    config
}

impl Adapter for OpenCode {
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        self.idle_timeout
    }
    fn probe_spawns(&self) -> Vec<Spawn> {
        // Without `--standalone`, `models` answers from the background service,
        // which never sees this process's environment or an account's data home.
        probe_with(
            |args| self.command(args),
            self.base_url.is_some(),
            &["models", "--standalone"],
        )
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        if self.base_url.is_some() {
            return single_version_probe(&self.bin, outputs);
        }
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

    fn quota(&self) -> Option<QuotaReport> {
        let key = self.usage_key()?;
        let body = fetch_go_usage(&key)?;
        parse_go_usage(&body, crate::quota::now_ms())
    }

    fn spawn(&self, job: &Job) -> Spawn {
        let agent = match job.role {
            Role::Lead | Role::Planner | Role::Reviewer => "plan",
            Role::Worker => "build",
        };
        let model = self.model_arg();
        let mut args = vec![
            "run",
            "--format",
            "json",
            "--archived",
            // Only a private server reads OPENCODE_CONFIG_CONTENT (see `interactive`).
            "--standalone",
            "--agent",
            agent,
            "-m",
            &model,
        ];
        if job.role == Role::Worker {
            args.push("--auto");
        }
        if let Some(id) = job.resume.as_deref() {
            args.extend(["--session", id]);
        }
        // The lead's server is the `mcp-client.json` `lead::turn` wrote.
        let lead = (job.role == Role::Lead)
            .then(|| crate::lead::turn::mcp_server(&job.run_dir))
            .flatten();
        let mut prompt = prepend_role(job.role, &job.prompt);
        if let Some(schema) = job.schema {
            append_schema_instruction(&mut prompt, schema);
        }
        let mut spawn = Spawn {
            stdin: Some(prompt),
            ..self.command(&args)
        };
        if let Some(config) = self.config_content(job.role, lead.as_ref(), job.yolo) {
            spawn
                .env_set
                .push(("OPENCODE_CONFIG_CONTENT".to_string(), config.to_string()));
        }
        spawn
    }

    fn interactive(
        &self,
        model: Option<&str>,
        session: Option<&str>,
        prompt: &str,
    ) -> Option<Spawn> {
        // OpenCode 2 reads OPENCODE_CONFIG_CONTENT in its server: without a
        // private server the screen joins the background service, which never
        // sees this process's environment (the worker's denials, the gateway).
        let mut args = vec!["--standalone"];
        if let Some(id) = session {
            args.extend(["--session", id]);
        }
        args.extend(["--prompt", prompt]);
        let mut spawn = self.command(&args);
        let mut config = self
            .config_content(Role::Worker, None, false)
            .unwrap_or_else(|| json!({}));
        // Only `opencode run` takes `-m`; the screen (2.6.6) refuses to start
        // with it.
        if let Some(model) = model {
            config["model"] = json!(self.requested_model(model));
        }
        spawn
            .env_set
            .push(("OPENCODE_CONFIG_CONTENT".to_string(), config.to_string()));
        Some(spawn)
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match value["type"].as_str() {
            Some("step_start") => {
                let mut events = vec![HarnessEvent::Started {
                    model: Some(self.model.clone()),
                }];
                if let Some(id) = value["sessionID"].as_str() {
                    events.push(HarnessEvent::Session { id: id.to_string() });
                }
                events
            }
            Some("tool_use") => tool_event(&value["part"]).into_iter().collect(),
            Some("step_finish") => step_usage(&value["part"]).into_iter().collect(),
            Some("text") => value["part"]["text"]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .map(|t| HarnessEvent::Text {
                    text: t.to_string(),
                })
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        if let Some((error_type, msg)) = last_error(&lines) {
            if is_context_overflow(&error_type, &msg) {
                return Outcome::failed(FailureKind::ContextOverflow, msg);
            }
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

    fn reports_cost(&self) -> bool {
        true
    }
}

/// A gateway lane asks the gateway nothing: only `--version` ran, and the
/// gateway's model list would only echo onerig's own configuration.
fn single_version_probe(bin: &str, outputs: &[Output]) -> Result<Probe, ProbeError> {
    let [version] = outputs else {
        return Err(ProbeError::Unsupported(
            "unexpected probe outputs".to_string(),
        ));
    };
    if version.exit_code != Some(0) {
        return Err(ProbeError::Unsupported(format!("`{bin} --version` failed")));
    }
    Ok(Probe {
        version: version.stdout.first().cloned().unwrap_or_default(),
    })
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

/// A `step_finish` part reports that step's usage. No captured fixture has a
/// usage yet, so the field names (`tokens.input`, `output`, `cache.read`,
/// `cache.write` and `cost`) are unchecked until the live run shows them.
fn step_usage(part: &Value) -> Option<HarnessEvent> {
    let tokens = &part["tokens"];
    tokens.as_object()?;
    Some(HarnessEvent::Usage(Usage {
        input: tokens["input"].as_u64().unwrap_or(0),
        output: tokens["output"].as_u64().unwrap_or(0),
        cache_read: tokens["cache"]["read"].as_u64().unwrap_or(0),
        cache_write: tokens["cache"]["write"].as_u64().unwrap_or(0),
        cost_micros: part["cost"].as_f64().and_then(usd_micros),
    }))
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

/// The last error event's type and message; a line without a message is
/// skipped, as before.
fn last_error(lines: &[Value]) -> Option<(String, String)> {
    lines
        .iter()
        .rev()
        .filter(|v| v["type"] == "error")
        .find_map(|v| {
            let message = v["error"]["message"]
                .as_str()
                .or_else(|| v["message"].as_str())?;
            Some((
                v["error"]["type"].as_str().unwrap_or_default().to_string(),
                message.to_string(),
            ))
        })
}

/// Whether this error event is a context overflow: a `provider.invalid-request`
/// whose message holds an `On` phrase and no `Un` one. Checked before the quota
/// and auth signs, since a token count can hold `429`.
fn is_context_overflow(error_type: &str, message: &str) -> bool {
    error_type == "provider.invalid-request"
        && overflow::is_overflow(message, OVERFLOW_PHRASES, NON_OVERFLOW_PHRASES)
}

/// OpenCode's `auth.json` in a data root (`$XDG_DATA_HOME/opencode`, else
/// `~/.local/share/opencode`, with the macOS and Windows fallbacks OpenCode
/// may use). An account lane reads its own store, never the default login.
fn usage_auth_path(account_home: Option<&Path>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = account_home {
        candidates.push(home.join("opencode").join("auth.json"));
    } else {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
            candidates.push(PathBuf::from(xdg).join("opencode").join("auth.json"));
        }
        if let Some(home) = user_home() {
            candidates.push(home.join(".local/share/opencode/auth.json"));
            candidates.push(
                home.join("Library/Application Support/opencode")
                    .join("auth.json"),
            );
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
            candidates.push(PathBuf::from(local).join("opencode").join("auth.json"));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// `$HOME`, else `$USERPROFILE`.
fn user_home() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

/// The API key in OpenCode's `auth.json`: `opencode-go` first, then
/// `opencode`, whatever the entry's `type` says as long as it holds a key.
fn usage_key_from_auth(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    ["opencode-go", "opencode"].iter().find_map(|name| {
        value
            .get(*name)?
            .get("key")?
            .as_str()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
    })
}

/// Fetches the usage endpoint with the lane's API key; any network or HTTP
/// failure is "no report", never an error for the lane.
fn fetch_go_usage(key: &str) -> Option<String> {
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_secs(8)))
        .build()
        .into();
    let mut response = agent
        .get(GO_USAGE_URL)
        .header("authorization", format!("Bearer {key}"))
        .header("user-agent", "onerig")
        .call()
        .ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    response.body_mut().read_to_string().ok()
}

/// A reset timestamp such as `2026-12-30T00:21:09.000Z` (the endpoint sends
/// milliseconds) or `...09Z`.
fn iso_reset_ms(text: &str) -> Option<u64> {
    let text = text.trim();
    let base = text
        .strip_suffix('Z')
        .or_else(|| text.strip_suffix("+00:00"))?;
    let seconds = base.split('.').next()?;
    crate::store::parse_utc_ms(&format!("{seconds}Z"))
}

/// A JSON number or a numeric string, as the endpoint's lenient fields allow.
fn value_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

/// One usage window: its used `percent` (0-100) becomes what is left, and
/// both the ISO `resetsAt` and the `reset_in_sec` variants are read.
fn go_window(window: &Value, now_ms: u64) -> Option<(f64, Option<u64>)> {
    let percent = ["percent", "usagePercent", "usage_percent"]
        .iter()
        .find_map(|name| window.get(*name))
        .and_then(value_f64)?;
    let reset_at = ["resetsAt", "resetAt"]
        .iter()
        .find_map(|name| window.get(*name).and_then(Value::as_str))
        .and_then(iso_reset_ms)
        .or_else(|| {
            ["reset_in_sec", "resets_in_seconds"]
                .iter()
                .find_map(|name| window.get(*name))
                .and_then(value_f64)
                .filter(|seconds| *seconds > 0.0)
                .map(|seconds| now_ms + (seconds * 1000.0) as u64)
        });
    Some(((1.0 - percent / 100.0).clamp(0.0, 1.0), reset_at))
}

/// Parses an OpenCode Go usage body into the tightest current window. The
/// body may wrap its windows in `usage` or `windows`; `useBalance` means a
/// Zen balance covers the overage.
fn parse_go_usage(text: &str, now_ms: u64) -> Option<QuotaReport> {
    let body: Value = serde_json::from_str(text).ok()?;
    let source = ["usage", "windows"]
        .iter()
        .find_map(|name| body.get(*name).filter(|value| value.is_object()))
        .unwrap_or(&body);
    let windows: Vec<QuotaWindowReport> = [
        ("rolling", QuotaWindow::FiveHour),
        ("weekly", QuotaWindow::SevenDay),
        ("monthly", QuotaWindow::ThirtyDay),
    ]
    .into_iter()
    .filter_map(|(name, window)| {
        let (remaining_fraction, reset_at) = go_window(source.get(name)?, now_ms)?;
        Some(QuotaWindowReport {
            window,
            remaining_fraction,
            reset_at,
        })
    })
    .collect();
    if windows.is_empty() {
        return None;
    }
    let overage = body
        .get("useBalance")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    crate::quota::tightest(&windows, overage, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{HarnessKind, Mode};
    use crate::runner::FailureKind;
    use serde_json::json;

    const TASK: &str = include_str!("../../tests/fixtures/opencode/task.jsonl");
    const ERROR: &str = include_str!("../../tests/fixtures/opencode/error.jsonl");
    const GATEWAY_GROUP_OUT: &str =
        include_str!("../../tests/fixtures/opencode/gateway-group-out.jsonl");
    const GATEWAY_OUT_SOON: &str =
        include_str!("../../tests/fixtures/opencode/gateway-out-soon.jsonl");
    const GATEWAY_CUT: &str = include_str!("../../tests/fixtures/opencode/gateway-cut.jsonl");
    const GATEWAY_FIRST_ERROR: &str =
        include_str!("../../tests/fixtures/opencode/gateway-first-error.jsonl");
    const OVERFLOW: &str = include_str!("../../tests/fixtures/opencode/overflow.jsonl");

    fn opencode_with(model: &str) -> OpenCode {
        OpenCode::new(
            &Lane {
                harness: HarnessKind::OpenCode,
                bin: "opencode".into(),
                provider: None,
                model: Some(model.into()),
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
            },
            Path::new("/data"),
        )
    }

    fn gateway_with(model: &str) -> OpenCode {
        gateway_with_in(model, Path::new("/data"))
    }

    fn gateway_with_in(model: &str, data_home: &Path) -> OpenCode {
        OpenCode::new(
            &Lane {
                harness: HarnessKind::OpenCode,
                bin: "opencode".into(),
                provider: None,
                model: Some(model.into()),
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
            },
            data_home,
        )
    }

    fn opencode_account(account: &str) -> OpenCode {
        OpenCode::new(
            &Lane {
                harness: HarnessKind::OpenCode,
                bin: "opencode".into(),
                provider: None,
                model: Some("opencode-go/deepseek-v4.1-flash".into()),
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
            },
            Path::new("/data"),
        )
    }

    fn gateway() -> OpenCode {
        gateway_with("group/coder-anywhere")
    }

    fn config_of(spawn: &Spawn) -> Value {
        let (_, value) = spawn
            .env_set
            .iter()
            .find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
            .expect("the spawn carries OPENCODE_CONFIG_CONTENT");
        serde_json::from_str(value).expect("OPENCODE_CONFIG_CONTENT is valid JSON")
    }

    fn opencode() -> OpenCode {
        opencode_with("opencode-go/deepseek-v4.1-flash")
    }

    fn job(role: Role, schema: Option<&'static str>) -> Job {
        job_with(role, schema, None)
    }

    fn job_with(role: Role, schema: Option<&'static str>, resume: Option<&str>) -> Job {
        Job {
            role,
            prompt: "the task".into(),
            cwd: "/w".into(),
            run_dir: "/r".into(),
            raw_log: "/r/raw-1.log".into(),
            schema,
            resume: resume.map(str::to_string),
            persist: false,
            yolo: false,
        }
    }

    /// A lead job whose run directory is `run_dir`; the lead reads its MCP
    /// server from `mcp-client.json` there.
    fn lead_job(run_dir: &Path, resume: Option<&str>) -> Job {
        Job {
            run_dir: run_dir.to_path_buf(),
            ..job_with(Role::Lead, None, resume)
        }
    }

    fn out(text: &str, exit_code: Option<i32>) -> Output {
        Output {
            exit_code,
            stdout: text.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        }
    }

    fn error_line(kind: &str, message: &str) -> String {
        json!({ "type": "error", "error": { "type": kind, "message": message } }).to_string()
    }

    #[test]
    fn go_usage_parses_the_tightest_window_with_its_reset() {
        let body = r#"{"usage":{"rolling":{"status":"ok","percent":6,"resetsAt":"2026-12-17T02:21:56.000Z"},"weekly":{"status":"ok","percent":71,"resetsAt":"2026-12-21T00:00:00.000Z"},"monthly":{"status":"ok","percent":91,"resetsAt":"2026-12-30T00:21:09.000Z"}}}"#;
        let now = crate::store::parse_utc_ms("2026-12-17T01:00:00Z").unwrap();

        let report = parse_go_usage(body, now).unwrap();

        assert!((report.remaining_fraction - 0.09).abs() < 1e-9);
        assert_eq!(report.window, Some(QuotaWindow::ThirtyDay));
        assert_eq!(
            report.reset_at,
            crate::store::parse_utc_ms("2026-12-30T00:21:09Z")
        );
        assert!(!report.overage);
    }

    #[test]
    fn go_usage_reads_balance_overage_lenient_fields_and_flat_bodies() {
        let body = r#"{"rolling":{"usage_percent":"25","reset_in_sec":600},"useBalance":true}"#;

        let report = parse_go_usage(body, 1_000_000).unwrap();

        assert_eq!(report.remaining_fraction, 0.75);
        assert_eq!(report.window, Some(QuotaWindow::FiveHour));
        assert_eq!(report.reset_at, Some(1_600_000));
        assert!(report.overage);
        assert!(parse_go_usage("{}", 1_000_000).is_none());
        assert!(parse_go_usage("not json", 1_000_000).is_none());
    }

    #[test]
    fn the_go_usage_key_prefers_opencode_go_then_opencode() {
        assert_eq!(
            usage_key_from_auth(
                r#"{"opencode":{"type":"api","key":"zen"},"opencode-go":{"type":"api","key":"go"}}"#
            ),
            Some("go".into())
        );
        assert_eq!(
            usage_key_from_auth(r#"{"opencode":{"type":"api","key":" zen "}}"#),
            Some("zen".into())
        );
        assert_eq!(
            usage_key_from_auth(r#"{"opencode":{"type":"oauth"}}"#),
            None
        );
    }

    #[test]
    fn only_an_opencode_go_lane_without_a_gateway_asks_the_usage_endpoint() {
        assert!(opencode_with("opencode/big-pickle").usage_key().is_none());
        assert!(
            gateway_with("opencode-go/deepseek-v4.1-flash")
                .usage_key()
                .is_none()
        );
    }

    #[test]
    fn probe_checks_version_and_configured_model_including_variants() {
        let adapter = opencode_with("opencode-go/deepseek-v4.1-flash#high");
        let spawns = adapter.probe_spawns();
        assert_eq!(spawns.len(), 2);
        assert_eq!(spawns[1].args, ["models", "--standalone"]);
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
    fn an_account_lane_points_jobs_and_probes_at_its_own_data_home() {
        let adapter = opencode_account("work");
        let home = crate::config::account_home(Path::new("/data"), HarnessKind::OpenCode, "work");
        let value = home.display().to_string();

        let job_spawn = adapter.spawn(&job(Role::Worker, None));
        assert_eq!(
            job_spawn.env_set[0],
            ("XDG_DATA_HOME".to_string(), value.clone())
        );
        assert_eq!(
            job_spawn.env_remove,
            [
                "ANTHROPIC_API_KEY".to_string(),
                "OPENAI_API_KEY".to_string()
            ]
        );
        assert_eq!(job_spawn.dirs, std::slice::from_ref(&home));
        for spawn in adapter.probe_spawns() {
            assert_eq!(
                spawn.env_set[0],
                ("XDG_DATA_HOME".to_string(), value.clone())
            );
        }
        assert!(
            !opencode()
                .spawn(&job(Role::Worker, None))
                .dirs
                .iter()
                .any(|d| d == &home)
        );
    }

    #[test]
    fn a_resumed_worker_adds_the_session_flag_to_the_full_command() {
        let cold = opencode().spawn(&job(Role::Worker, None));
        let resumed = opencode().spawn(&job_with(Role::Worker, None, Some("ses_123")));

        let split = resumed.args.len() - 2;
        assert_eq!(&resumed.args[..split], cold.args.as_slice());
        assert_eq!(&resumed.args[split..], ["--session", "ses_123"]);
        assert_eq!(resumed.env_set, cold.env_set);
        assert_eq!(resumed.stdin, cold.stdin);
    }

    #[test]
    fn interactive_names_the_model_in_its_configuration_not_on_the_command_line() {
        let spawn = opencode()
            .interactive(
                Some("opencode-go/deepseek-v4.1-flash"),
                Some("ses_123"),
                "hello",
            )
            .unwrap();

        assert_eq!(
            spawn.args,
            ["--standalone", "--session", "ses_123", "--prompt", "hello",]
        );
        assert_eq!(spawn.program, std::path::PathBuf::from("opencode"));
        assert_eq!(spawn.stdin, None);
        let config = config_of(&spawn);
        assert_eq!(config["model"], "opencode-go/deepseek-v4.1-flash");
        assert_eq!(config["permission"]["bash"]["sudo *"], "deny");
        assert_eq!(config["permission"]["bash"]["git push*"], "deny");
        assert_eq!(config["permission"]["bash"]["*"], "allow");
        assert_eq!(config.get("provider"), None);
    }

    #[test]
    fn a_gateway_interactive_model_goes_through_onerig_gateway() {
        let spawn = gateway()
            .interactive(Some("group/coder-anywhere"), None, "hello")
            .unwrap();

        assert_eq!(spawn.args, ["--standalone", "--prompt", "hello"]);
        let config = config_of(&spawn);
        assert_eq!(config["model"], "onerig-gateway/group/coder-anywhere");
        assert_eq!(config["enabled_providers"], json!(["onerig-gateway"]));
        assert_eq!(config["permission"]["bash"]["*"], "allow");
    }

    #[test]
    fn interactive_without_a_model_or_session_sends_only_the_prompt() {
        let spawn = opencode().interactive(None, None, "hello").unwrap();

        assert_eq!(spawn.args, ["--standalone", "--prompt", "hello"]);
        assert_eq!(spawn.stdin, None);
        let config = config_of(&spawn);
        assert_eq!(config.get("model"), None);
        assert_eq!(config["permission"]["bash"]["*"], "allow");
    }

    #[test]
    fn worker_spawns_carry_the_bash_permission_config_and_planners_do_not() {
        let worker = opencode().spawn(&job(Role::Worker, None));
        let config = config_of(&worker);
        assert_eq!(config["permission"]["bash"]["sudo *"], "deny");
        assert_eq!(config["permission"]["bash"]["git push*"], "deny");
        assert_eq!(config["permission"]["bash"]["*"], "allow");
        assert_eq!(config.get("provider"), None);

        let planner = opencode().spawn(&job(Role::Planner, None));
        assert!(
            !planner
                .env_set
                .iter()
                .any(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        );
    }

    #[test]
    fn a_lead_job_carries_the_mcp_server_and_the_lead_permissions() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        let spawn = opencode().spawn(&lead_job(dir.path(), None));

        let config = config_of(&spawn);
        assert_eq!(
            config["mcp"]["onerig"],
            json!({
                "type": "local",
                "command": ["/opt/onerig", "mcp", "--session", "s1"],
                "enabled": true,
                "codemode": false,
                "timeout": 960000
            })
        );
        assert_eq!(config["permission"]["edit"], "deny");
        assert_eq!(config["permission"]["bash"]["*"], "deny");
        assert_eq!(config["permission"]["bash"]["git log*"], "allow");
        assert!(spawn.args.windows(2).any(|w| w == ["--agent", "plan"]));
        assert!(!spawn.args.iter().any(|a| a == "--auto"));
    }

    #[test]
    fn a_yolo_lead_may_run_any_bash_command_but_still_edits_nothing() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();
        let mut job = lead_job(dir.path(), None);
        job.yolo = true;

        let spawn = opencode().spawn(&job);

        let config = config_of(&spawn);
        assert_eq!(config["permission"]["bash"], json!({ "*": "allow" }));
        assert_eq!(config["permission"]["edit"], "deny");
        assert_eq!(config["permission"]["task"], "deny");
        assert_eq!(config["permission"]["todowrite"], "deny");
    }

    fn lead_screen(opencode: &OpenCode, yolo: bool) -> Spawn {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_native_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1")
            .unwrap();
        opencode.lead_screen(dir.path(), yolo)
    }

    #[test]
    fn a_lead_screen_starts_on_an_agent_with_the_role_and_onerigs_tools() {
        let spawn = lead_screen(&opencode(), true);

        assert_eq!(spawn.args, ["--standalone"]);
        let config = config_of(&spawn);
        assert_eq!(config["default_agent"], "onerig");
        assert_eq!(config["model"], "opencode-go/deepseek-v4.1-flash");
        let agent = &config["agent"]["onerig"];
        assert_eq!(agent["mode"], "primary");
        assert_eq!(agent["model"], config["model"]);
        assert_eq!(agent["prompt"], crate::lead::native_role());
        // No bash rule: ours would win over the owner's own denials.
        assert_eq!(
            agent["permission"],
            json!({
                "edit": "deny",
                "task": "deny",
                "onerig_wait": "allow",
                "onerig_delegate": "allow"
            })
        );
        assert_eq!(
            config["mcp"]["onerig"]["command"],
            json!(["/opt/onerig", "mcp", "--session", "s1", "--native"])
        );
        assert_eq!(config["mcp"]["onerig"]["codemode"], false);
        assert_eq!(config.get("provider"), None);
        assert_eq!(config.get("permission"), None);
    }

    #[test]
    fn a_lead_screen_without_yolo_asks_before_shell_and_delegate() {
        let config = config_of(&lead_screen(&opencode(), false));

        let permission = &config["agent"]["onerig"]["permission"];
        assert_eq!(permission["onerig_delegate"], "ask");
        assert_eq!(permission["onerig_wait"], "allow");
        assert_eq!(permission["bash"]["*"], "ask");
        assert_eq!(permission["bash"]["git status*"], "allow");
    }

    #[test]
    fn a_gateway_lead_screen_keeps_its_provider() {
        let config = config_of(&lead_screen(&gateway(), true));

        assert_eq!(config["enabled_providers"], json!(["onerig-gateway"]));
        assert_eq!(config["model"], "onerig-gateway/group/coder-anywhere");
        assert_eq!(config["agent"]["onerig"]["model"], config["model"]);
    }

    #[test]
    fn a_resumed_lead_job_adds_its_session_and_keeps_the_config() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        let resumed = opencode().spawn(&lead_job(dir.path(), Some("ses_123")));

        let config = config_of(&resumed);
        assert_eq!(config["mcp"]["onerig"]["command"][0], "/opt/onerig");
        assert_eq!(
            &resumed.args[resumed.args.len() - 2..],
            ["--session", "ses_123"]
        );
    }

    #[test]
    fn a_gateway_lead_lane_keeps_its_provider_and_adds_the_mcp_server() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();

        let spawn = gateway().spawn(&lead_job(dir.path(), None));

        let config = config_of(&spawn);
        assert_eq!(config["enabled_providers"], json!(["onerig-gateway"]));
        assert_eq!(config["mcp"]["onerig"]["command"][3], "s1");
        assert_eq!(config["permission"]["edit"], "deny");
    }

    #[test]
    fn a_planner_with_the_lead_server_file_gets_no_config_on_a_plain_lane() {
        let dir = tempfile::tempdir().unwrap();
        crate::lead::turn::write_mcp_config(dir.path(), Path::new("/opt/onerig"), "s1").unwrap();
        let mut planner = job(Role::Planner, None);
        planner.run_dir = dir.path().to_path_buf();

        let spawn = opencode().spawn(&planner);

        assert!(
            !spawn
                .env_set
                .iter()
                .any(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        );
    }

    #[test]
    fn a_lead_job_without_the_server_file_gets_no_config_on_a_plain_lane() {
        let dir = tempfile::tempdir().unwrap();

        let spawn = opencode().spawn(&lead_job(dir.path(), None));

        assert!(
            !spawn
                .env_set
                .iter()
                .any(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        );
    }

    #[test]
    fn a_gateway_lane_gets_its_provider_for_every_role_and_workers_also_a_permission() {
        let adapter = gateway();
        for role in [Role::Planner, Role::Reviewer, Role::Worker] {
            let spawn = adapter.spawn(&job(role, None));
            assert!(
                spawn
                    .args
                    .windows(2)
                    .any(|w| w == ["-m", "onerig-gateway/group/coder-anywhere"]),
                "{role:?}"
            );
            let config = config_of(&spawn);
            assert_eq!(config["enabled_providers"], json!(["onerig-gateway"]));
            assert_eq!(config["small_model"], "onerig-gateway/group/coder-anywhere");
            let provider = &config["provider"]["onerig-gateway"];
            assert_eq!(provider["npm"], "@ai-sdk/openai-compatible");
            assert_eq!(provider["name"], "onerig gateway");
            assert_eq!(provider["options"]["baseURL"], "http://127.0.0.1:3425/v1");
            assert_eq!(provider["options"]["apiKey"], "onerig");
            assert_eq!(provider["models"]["group/coder-anywhere"], json!({}));
            assert_eq!(config.get("permission").is_some(), role == Role::Worker);
        }
        let worker = adapter.spawn(&job(Role::Worker, None));
        assert_eq!(
            config_of(&worker)["permission"],
            worker_permissions(false)["permission"]
        );
    }

    #[test]
    fn worker_push_lifts_the_git_push_deny_and_keeps_the_rest() {
        let blocked = config_of(&opencode().spawn(&job(Role::Worker, None)));
        assert_eq!(blocked["permission"]["bash"]["git push*"], "deny");

        let allowed = config_of(
            &opencode()
                .with_worker_push(true)
                .spawn(&job(Role::Worker, None)),
        );
        let bash = &allowed["permission"]["bash"];
        assert!(bash.get("git push*").is_none(), "{bash}");
        assert_eq!(bash["*"], "allow");
        assert_eq!(bash["sudo *"], "deny");
        assert_eq!(bash["git reset --hard*"], "deny");
        assert_eq!(bash["git clean -f*"], "deny");

        // The gateway lane's worker permissions follow the same switch.
        let gateway = config_of(
            &gateway()
                .with_worker_push(true)
                .spawn(&job(Role::Worker, None)),
        );
        assert!(gateway["permission"]["bash"].get("git push*").is_none());
    }

    #[test]
    fn a_gateway_lane_with_a_token_configures_the_key() {
        let home = tempfile::tempdir().unwrap();
        crate::gateway::write_endpoint(home.path(), "127.0.0.1:3425").unwrap();
        std::fs::write(crate::gateway::token_path(home.path()), "t0k3n").unwrap();

        let spawn =
            gateway_with_in("group/coder-anywhere", home.path()).spawn(&job(Role::Worker, None));

        let config = config_of(&spawn);
        assert_eq!(
            config["provider"]["onerig-gateway"]["options"]["apiKey"],
            "t0k3n"
        );
    }

    #[test]
    fn a_gateway_lane_keeps_the_json_valid_for_a_model_with_a_quote() {
        let spawn = gateway_with(r#"group/we"ird"#).spawn(&job(Role::Planner, None));
        let config = config_of(&spawn);

        assert_eq!(
            config["provider"]["onerig-gateway"]["models"][r#"group/we"ird"#],
            json!({})
        );
        assert!(
            spawn
                .args
                .windows(2)
                .any(|w| w == ["-m", r#"onerig-gateway/group/we"ird"#])
        );
    }

    #[test]
    fn a_gateway_probe_runs_only_the_version_spawn_and_passes_on_it() {
        let adapter = gateway();
        let spawns = adapter.probe_spawns();

        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].args, ["--version"]);
        assert_eq!(
            adapter
                .probe_result(&[out("opencode v2.4.1", Some(0))])
                .unwrap()
                .version,
            "opencode v2.4.1"
        );
        assert!(matches!(
            adapter.probe_result(&[]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[out("", Some(1))]),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[out("v1", Some(0)), out("opencode-go/m", Some(0))]),
            Err(ProbeError::Unsupported(_))
        ));
    }

    #[test]
    fn litellm_budget_rate_limit_and_auth_errors_are_classified() {
        let adapter = opencode();
        let budget = json!({ "type": "error", "error": { "message":
            "Budget has been exceeded! Current cost: 0.2, Max budget: 0.1" } })
        .to_string();
        let rate_limit = json!({ "type": "error", "error": { "message":
            "litellm.RateLimitError: Rate limit reached" } })
        .to_string();
        let auth = json!({ "type": "error", "error": { "message":
            "Authentication Error, Invalid proxy server token passed" } })
        .to_string();
        let unprocessable = json!({ "type": "error", "error": { "message":
            "422 Unprocessable Entity: model does not support tools" } })
        .to_string();

        let budget = adapter.outcome(&job(Role::Worker, None), &out(&budget, Some(1)));
        let rate_limit = adapter.outcome(&job(Role::Worker, None), &out(&rate_limit, Some(1)));
        let auth = adapter.outcome(&job(Role::Worker, None), &out(&auth, Some(1)));
        let unprocessable =
            adapter.outcome(&job(Role::Worker, None), &out(&unprocessable, Some(1)));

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
    fn the_harness_check_runs_through_the_gateway_are_classified_as_recorded() {
        // The fixtures come from crates/onerig-gateway/examples/harness_check.rs.
        let adapter = gateway();
        let cases = [
            (
                "gateway-group-out",
                GATEWAY_GROUP_OUT,
                1,
                FailureKind::Quota,
            ),
            ("gateway-out-soon", GATEWAY_OUT_SOON, 1, FailureKind::Quota),
            ("gateway-cut", GATEWAY_CUT, 1, FailureKind::Quota),
            (
                "gateway-first-error",
                GATEWAY_FIRST_ERROR,
                1,
                FailureKind::Unknown,
            ),
        ];
        for (name, lines, exit_code, kind) in cases {
            let outcome = adapter.outcome(&job(Role::Worker, None), &out(lines, Some(exit_code)));
            assert!(
                matches!(outcome, Outcome::Failed { kind: actual, .. } if actual == kind),
                "{name}: {outcome:?}"
            );
        }
    }

    #[test]
    fn a_provider_context_overflow_is_its_own_kind_but_rate_limits_are_not() {
        let adapter = opencode();
        let message =
            "prompt has 213,429 tokens, but the configured context size is 200,000 tokens";
        let fixture = adapter.outcome(&job(Role::Worker, None), &out(OVERFLOW, Some(1)));
        let counted = adapter.outcome(
            &job(Role::Worker, None),
            &out(&error_line("provider.invalid-request", message), Some(1)),
        );
        let other_type = adapter.outcome(
            &job(Role::Worker, None),
            &out(&error_line("provider.rate-limit", message), Some(1)),
        );
        let unrelated = adapter.outcome(
            &job(Role::Worker, None),
            &out(
                &error_line("provider.invalid-request", "model does not support tools"),
                Some(1),
            ),
        );
        let rate_limit = adapter.outcome(
            &job(Role::Worker, None),
            &out(
                &error_line("provider.invalid-request", "rate limit: too many tokens"),
                Some(1),
            ),
        );
        let max_tokens = adapter.outcome(
            &job(Role::Worker, None),
            &out(
                &error_line(
                    "provider.invalid-request",
                    "max_tokens must be less than 8192",
                ),
                Some(1),
            ),
        );

        assert!(
            matches!(
                &fixture,
                Outcome::Failed {
                    kind: FailureKind::ContextOverflow,
                    ..
                }
            ),
            "{fixture:?}"
        );
        assert!(
            matches!(&counted, Outcome::Failed { kind: FailureKind::ContextOverflow, message, .. }
            if message == "prompt has 213,429 tokens, but the configured context size is 200,000 tokens"),
            "{counted:?}"
        );
        for outcome in [other_type, unrelated, rate_limit, max_tokens] {
            assert!(
                !matches!(
                    outcome,
                    Outcome::Failed {
                        kind: FailureKind::ContextOverflow,
                        ..
                    }
                ),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_daily_token_or_spend_limit_is_not_a_context_overflow() {
        let adapter = opencode();
        let daily = error_line(
            "provider.invalid-request",
            "Daily token limit exceeded, check your quota",
        );
        let spend = error_line(
            "provider.invalid-request",
            "This request exceeds the limit of 5 dollars budget",
        );

        for message in [daily, spend] {
            let outcome = adapter.outcome(&job(Role::Worker, None), &out(&message, Some(1)));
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
        let overflow = adapter.outcome(&job(Role::Worker, None), &out(OVERFLOW, Some(1)));
        assert!(
            matches!(
                overflow,
                Outcome::Failed {
                    kind: FailureKind::ContextOverflow,
                    ..
                }
            ),
            "{overflow:?}"
        );
    }

    #[test]
    fn the_overflow_and_non_overflow_phrases_are_lower_case_and_never_empty() {
        overflow::check_phrases(&[OVERFLOW_PHRASES, NON_OVERFLOW_PHRASES]);
    }

    #[test]
    fn a_step_finish_reports_the_steps_tokens_and_cost_from_its_part() {
        let adapter = opencode();
        let step = json!({
            "type": "step_finish",
            "part": {
                "type": "step-finish",
                "tokens": {
                    "input": 120,
                    "output": 30,
                    "cache": { "read": 50, "write": 10 },
                },
                "cost": 0.001234,
            },
        })
        .to_string();
        let fixture = TASK
            .lines()
            .find(|l| serde_json::from_str::<Value>(l).unwrap()["type"] == "step_finish")
            .unwrap();

        assert_eq!(
            adapter.parse(&step),
            [HarnessEvent::Usage(Usage {
                input: 120,
                output: 30,
                cache_read: 50,
                cache_write: 10,
                cost_micros: Some(1_234),
            })]
        );
        assert!(!adapter.parse(fixture).iter().any(usage_event));
        assert!(adapter.reports_cost());
    }

    fn usage_event(event: &HarnessEvent) -> bool {
        matches!(event, HarnessEvent::Usage(_))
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
                HarnessEvent::Session {
                    id: "ses_dd5ef5d5affeOtx6MlDV0QzbII".into(),
                },
                HarnessEvent::Tool {
                    name: "read".into(),
                    detail: "/work/Cargo.toml".into(),
                },
                HarnessEvent::Started {
                    model: Some("opencode-go/deepseek-v4.1-flash".into()),
                },
                HarnessEvent::Session {
                    id: "ses_dd5ef5d5affeOtx6MlDV0QzbII".into(),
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

    #[test]
    fn an_opencode_lane_reports_its_own_idle_timeout_to_the_runner() {
        let adapter = OpenCode::new(
            &Lane {
                harness: HarnessKind::OpenCode,
                bin: "opencode".into(),
                provider: None,
                model: Some("opencode-go/deepseek-v4.1-flash".into()),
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
                idle_timeout: Some(std::time::Duration::from_secs(900)),
                price: None,
                budget: None,
            },
            Path::new("/data"),
        );

        assert_eq!(
            adapter.idle_timeout(),
            Some(std::time::Duration::from_secs(900))
        );
        assert_eq!(opencode().idle_timeout(), None);
    }
}
