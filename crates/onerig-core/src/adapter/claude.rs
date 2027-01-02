//! Claude Code (`claude -p`) as planner and reviewer (design section 9.1).
//! The output shapes are those captured in `tests/fixtures/claude/`.

use serde_json::Value;

use super::{
    Adapter, Output, Spawn, add_account_env, exit_message, first_string, json_lines, lane_fields,
    probe_with, role_prompt, usd_micros,
};
use crate::config::{Effort, HarnessKind, Lane};
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaEvent, QuotaReport,
    QuotaWindow, QuotaWindowReport, Role, Usage,
};

/// Variables that would make a child act as part of another Claude Code
/// session, or send it to a custom endpoint instead of the user's login.
const REMOVED_ENV: [&str; 4] = [
    "CLAUDECODE",
    "AI_AGENT",
    "CLAUDE_CODE_ENTRYPOINT",
    "ANTHROPIC_*",
];

/// Tool input fields that name what a tool worked on, in order of preference.
const TOOL_TARGETS: [&str; 4] = ["file_path", "pattern", "command", "path"];

/// The tool through which Claude delivers a `--json-schema` answer.
const ANSWER_TOOL: &str = "StructuredOutput";

const AUTH_SIGNS: [&str; 6] = [
    "not logged in",
    "/login",
    "invalid api key",
    "oauth token has expired",
    "invalid proxy server token",
    "authentication_error",
];

/// A LiteLLM gateway reports a spent budget as HTTP 422 with type
/// `budget_exceeded`, and a spent rate limit as HTTP 429.
const QUOTA_SIGNS: [&str; 4] = [
    "budget has been exceeded",
    "budget_exceeded",
    "ratelimiterror",
    "rate_limit_error",
];

/// Stops Claude from picking up a caller's global `CLAUDE.md` subagent delegation rules.
const STANDALONE_NOTE: &str = "You are running inside onerig as a standalone job. Complete your role directly with your allowed tools; never delegate to subagents or external worker CLIs.";

/// Hooks stay off, but settings files, `CLAUDE.md`, skills, plugins and MCP
/// servers load, as in the owner's own sessions (design section 2).
const HOOKS_OFF: &str = r#"{"disableAllHooks":true}"#;

/// Bash rules a worker gets on top of the user-question denial. `rm` is left
/// to the shared guard, whose rule depends on the targets. `git push` stays
/// denied unless the owner turned `[run] worker_push` on.
const WORKER_DISALLOWED: [&str; 4] = [
    "Bash(sudo:*)",
    "Bash(git push:*)",
    "Bash(git reset --hard:*)",
    "Bash(git clean -f:*)",
];

/// The worker rules without the push block, for `[run] worker_push`.
const WORKER_PUSH_ALLOWED: [&str; 3] = [
    "Bash(sudo:*)",
    "Bash(git reset --hard:*)",
    "Bash(git clean -f:*)",
];

/// The read-only git commands a lead may run without being asked.
const LEAD_GIT: [&str; 5] = [
    "Bash(git log:*)",
    "Bash(git diff:*)",
    "Bash(git status:*)",
    "Bash(git show:*)",
    "Bash(git grep:*)",
];

fn tool_args(role: Role) -> Vec<&'static str> {
    match role {
        // dontAsk denies whatever is not pre-approved; some Claude Code versions
        // deny even read-only tools, so they are approved explicitly. `Skill`
        // needs no rule; `ToolSearch` defers the MCP tool schemas until a call.
        Role::Planner | Role::Reviewer => vec![
            "--tools",
            "Read",
            "Glob",
            "Grep",
            "Skill",
            "--allowedTools",
            "Read",
            "Glob",
            "Grep",
        ],
        Role::Worker => vec![
            "--tools",
            "Read",
            "Edit",
            "Write",
            "Glob",
            "Grep",
            "Bash",
            "Skill",
            "ToolSearch",
            "--allowedTools",
            "Read",
            "Edit",
            "Write",
            "Glob",
            "Grep",
            "Bash",
        ],
        // The lead reads, searches and runs five read-only git commands; its
        // changes go through onerig's MCP tools (step 46).
        Role::Lead => {
            let mut args = vec![
                "--tools",
                "Read",
                "Glob",
                "Grep",
                "Bash",
                "WebSearch",
                "WebFetch",
                "Skill",
                "ToolSearch",
                "--allowedTools",
                "Read",
                "Glob",
                "Grep",
                "WebSearch",
                "WebFetch",
                "mcp__onerig__delegate",
                "mcp__onerig__wait",
                "mcp__onerig__ask_owner",
                "mcp__onerig__ask_project",
                "mcp__onerig__delegate_in",
                "mcp__onerig__list_projects",
                "mcp__onerig__status",
                "mcp__onerig__diff",
                "mcp__onerig__second_opinion",
                "mcp__onerig__search_history",
                "mcp__onerig__read_history",
            ];
            args.extend(LEAD_GIT);
            args
        }
    }
}

/// `dontAsk`, or `bypassPermissions` for a yolo lead, which may run any
/// command, a merge or a push included (lead design 3.3a).
fn permission_mode(job: &Job) -> &'static str {
    if job.role == Role::Lead && job.yolo {
        "bypassPermissions"
    } else {
        "dontAsk"
    }
}

fn disallowed_args(role: Role, push_allowed: bool) -> Vec<&'static str> {
    let mut values = vec!["--disallowedTools", "AskUserQuestion", "Agent"];
    if role == Role::Worker {
        values.extend(if push_allowed {
            WORKER_PUSH_ALLOWED.as_slice()
        } else {
            WORKER_DISALLOWED.as_slice()
        });
    }
    if role == Role::Lead {
        // A lead asks the owner through onerig's `ask_owner`, and delegates
        // through onerig rather than through a subagent.
        values.push("Task");
    }
    values
}

/// The role's instructions plus the standalone note, and the folder's
/// `AGENTS.md`, which Claude Code never reads itself.
fn system_note(job: &Job) -> String {
    let mut note = match role_prompt(job.role) {
        Some(role) => format!("{role}\n\n{STANDALONE_NOTE}"),
        None => STANDALONE_NOTE.to_string(),
    };
    if let Some(agents) = agents_note(&job.cwd) {
        note.push_str("\n\n");
        note.push_str(&agents);
    }
    note
}

/// The MCP flags a role adds after its tool lists; a worker takes the owner's
/// servers as they are.
fn mcp_args(role: Role, mcp_path: &str) -> Vec<&str> {
    match role {
        // The owner's servers must not reach a read-only role.
        Role::Planner | Role::Reviewer => vec!["--strict-mcp-config"],
        // Only onerig's own server, beside the owner's; `lead::turn` writes
        // the file.
        Role::Lead => vec!["--mcp-config", mcp_path],
        Role::Worker => Vec::new(),
    }
}

use std::path::{Path, PathBuf};

use super::claude_context::{ClaudeHome, agents_note, mcp_allow_rules};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claude {
    bin: String,
    model: String,
    effort: Effort,
    ultracode: bool,
    base_url: Option<String>,
    /// The key sent to a gateway lane, ours or another one's.
    gateway_key: String,
    /// The lane's own `CLAUDE_CONFIG_DIR` on an account lane.
    account_home: Option<PathBuf>,
    /// Where Claude Code's configuration lives, when it can be found.
    home: Option<ClaudeHome>,
    /// `[run] worker_push`: the worker's rules let `git push` through.
    worker_push: bool,
    /// The lane's own idle limit (`lanes.<name>.idle_timeout`).
    idle_timeout: Option<std::time::Duration>,
}

impl Claude {
    /// `data_home` is onerig's data directory; an account's login goes below it.
    pub fn new(lane: &Lane, data_home: &Path) -> Claude {
        let (bin, model, base_url, gateway_key, account_home) =
            lane_fields(HarnessKind::Claude, lane, data_home);
        let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        let home_dir = std::env::var_os("HOME").map(PathBuf::from);
        let home = ClaudeHome::resolve(
            account_home.as_deref(),
            env_dir.as_deref(),
            home_dir.as_deref(),
        );
        Claude {
            bin,
            model,
            effort: lane.effort.unwrap_or(Effort::Medium),
            ultracode: lane.ultracode,
            base_url,
            gateway_key,
            account_home,
            home,
            worker_push: false,
            idle_timeout: lane.idle_timeout,
        }
    }

    /// Lets a worker run `git push`; `[run] worker_push`.
    pub fn with_worker_push(mut self, push_allowed: bool) -> Claude {
        self.worker_push = push_allowed;
        self
    }

    /// One `mcp__<server>` rule per server a worker or a lead would load; the
    /// other roles stay on onerig's own configuration.
    fn server_rules(&self, job: &Job) -> Vec<String> {
        match (&self.home, job.role) {
            (Some(home), Role::Worker | Role::Lead) => mcp_allow_rules(home, &job.cwd),
            _ => Vec::new(),
        }
    }

    fn command(&self, args: &[&str]) -> Spawn {
        let mut spawn = Spawn {
            program: self.bin.clone().into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env_remove: REMOVED_ENV.iter().map(|v| v.to_string()).collect(),
            ..Spawn::default()
        };
        add_account_env(
            &mut spawn,
            HarnessKind::Claude,
            self.account_home.as_deref(),
        );
        spawn
    }

    /// The `--effort` value: the lane's level, or ultracode above them all.
    fn effort_arg(&self) -> &'static str {
        if self.ultracode {
            "ultracode"
        } else {
            self.effort.as_str()
        }
    }

    /// Claude Code's own screen as the lead (`onerig lead`). The owner is at the
    /// keyboard, so their own permission mode and hooks apply; with `yolo` off
    /// Claude asks before each `delegate`. The role goes in a file because npm's
    /// `claude.cmd` cannot take a text of several lines.
    pub fn lead_screen(&self, run_dir: &Path, cwd: &Path, yolo: bool) -> Spawn {
        let mut role = crate::lead::native_role();
        if let Some(agents) = agents_note(cwd) {
            role.push_str("\n\n");
            role.push_str(&agents);
        }
        let role_path = run_dir.join("lead-role.md");
        let role_arg = role_path.to_string_lossy();
        let mcp_path = run_dir.join("mcp-client.json");
        let mcp_arg = mcp_path.to_string_lossy();
        let mut args = vec![
            "--model",
            &self.model,
            "--effort",
            self.effort_arg(),
            "--append-system-prompt-file",
            &role_arg,
            "--tools",
            "Read",
            "Glob",
            "Grep",
            "Bash",
            "WebSearch",
            "WebFetch",
            "Skill",
            "ToolSearch",
            "AskUserQuestion",
            "--allowedTools",
            "Read",
            "Glob",
            "Grep",
            "WebSearch",
            "WebFetch",
            "mcp__onerig__wait",
        ];
        if yolo {
            args.push("mcp__onerig__delegate");
        }
        args.extend(LEAD_GIT);
        args.extend(["--disallowedTools", "Agent", "Task"]);
        args.extend(["--mcp-config", &mcp_arg]);
        let mut spawn = self.command(&args);
        self.add_gateway_env(&mut spawn);
        spawn.files.push((role_path, role));
        spawn
    }

    /// The gateway's three variables, on a lane that sits behind one.
    fn add_gateway_env(&self, spawn: &mut Spawn) {
        if let Some(url) = &self.base_url {
            // Ours gets the token; another gateway the fallback.
            spawn.env_set.extend([
                ("ANTHROPIC_BASE_URL".to_string(), url.clone()),
                ("ANTHROPIC_AUTH_TOKEN".to_string(), self.gateway_key.clone()),
                (
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(),
                    self.model.clone(),
                ),
            ]);
        }
    }
}

impl Adapter for Claude {
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        self.idle_timeout
    }
    fn probe_spawns(&self) -> Vec<Spawn> {
        probe_with(
            |args| self.command(args),
            self.base_url.is_some(),
            &["auth", "status", "--json"],
        )
    }

    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError> {
        if self.base_url.is_some() {
            return version_probe(&self.bin, outputs);
        }
        let [version, auth] = outputs else {
            return Err(ProbeError::Unsupported(
                "unexpected probe outputs".to_string(),
            ));
        };
        let probe = checked_version(&self.bin, version)?;
        // The status also holds the account's email and organisation; only
        // the login flag is read, and nothing of it is kept.
        let logged_in = serde_json::from_str::<Value>(&auth.stdout.join("\n"))
            .is_ok_and(|status| status["loggedIn"] == Value::Bool(true));
        if !logged_in {
            return Err(ProbeError::NotLoggedIn(format!(
                "Claude Code is not logged in; run `{} auth login`",
                self.bin
            )));
        }
        Ok(probe)
    }

    fn quota_spawn(&self) -> Option<Spawn> {
        None
    }

    fn quota_result(&self, _output: &Output) -> Option<QuotaReport> {
        None
    }

    fn spawn(&self, job: &Job) -> Spawn {
        // Hooks stay off, but the owner's CLAUDE.md, skills, plugins and MCP
        // servers load as in the owner's own sessions; a worker or a lead also
        // gets one allow rule per server onerig can name.
        let server_rules = self.server_rules(job);
        let mcp_path = job.run_dir.join("mcp-client.json");
        let mcp_path = mcp_path.to_string_lossy();
        let mut args = vec![
            "-p",
            "--settings",
            HOOKS_OFF,
            "--model",
            &self.model,
            "--effort",
            self.effort_arg(),
            "--output-format",
            "stream-json",
            "--verbose",
        ];
        if let Some(schema) = job.schema {
            args.extend(["--json-schema", schema]);
        }
        let system_note = system_note(job);
        args.extend(["--permission-mode", permission_mode(job)]);
        // Only a worker or a lead may keep a session; every other role is
        // pinned fresh even if a caller passes `persist`.
        if !(job.persist && matches!(job.role, Role::Worker | Role::Lead)) {
            args.push("--no-session-persistence");
        }
        args.extend(["--append-system-prompt", &system_note]);
        args.extend(tool_args(job.role));
        args.extend(server_rules.iter().map(String::as_str));
        args.extend(disallowed_args(job.role, self.worker_push));
        args.extend(mcp_args(job.role, &mcp_path));
        if let Some(id) = job.resume.as_deref() {
            args.extend(["--resume", id]);
        }
        let mut spawn = Spawn {
            stdin: Some(job.prompt.clone()),
            ..self.command(&args)
        };
        self.add_gateway_env(&mut spawn);
        spawn
    }

    fn interactive(
        &self,
        model: Option<&str>,
        session: Option<&str>,
        prompt: &str,
    ) -> Option<Spawn> {
        let mut args: Vec<&str> = Vec::new();
        if let Some(model) = model {
            args.extend(["--model", model]);
        }
        if let Some(id) = session {
            args.extend(["--resume", id]);
        }
        args.push(prompt);
        let mut spawn = self.command(&args);
        self.add_gateway_env(&mut spawn);
        Some(spawn)
    }

    fn parse(&self, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match (value["type"].as_str(), value["subtype"].as_str()) {
            (Some("system"), Some("init")) => {
                let mut events = vec![HarnessEvent::Started {
                    model: value["model"].as_str().map(str::to_string),
                }];
                if let Some(id) = value["session_id"].as_str() {
                    events.push(HarnessEvent::Session { id: id.to_string() });
                }
                events
            }
            (Some("assistant"), _) => content_events(&value["message"]["content"]),
            (Some("rate_limit_event"), _) => quota_events(&value["rate_limit_info"]),
            (Some("result"), _) => {
                let mut events = denial_events(&value["permission_denials"]);
                if let Some(usage) = result_usage(&value) {
                    events.push(usage);
                }
                events
            }
            _ => Vec::new(),
        }
    }

    fn outcome(&self, job: &Job, output: &Output) -> Outcome {
        let lines = json_lines(&output.stdout);
        if let Some(outcome) = rejected_limit(&lines) {
            return outcome;
        }
        match lines.iter().rev().find(|v| v["type"] == "result") {
            Some(result) => from_result(job, result),
            None => classify_message(exit_message("claude ended without a result", output)),
        }
    }

    fn reports_cost(&self) -> bool {
        true
    }
}

/// A gateway lane has no sign-in to check: only `--version` runs.
fn version_probe(bin: &str, outputs: &[Output]) -> Result<Probe, ProbeError> {
    let [version] = outputs else {
        return Err(ProbeError::Unsupported(
            "unexpected probe outputs".to_string(),
        ));
    };
    checked_version(bin, version)
}

fn checked_version(bin: &str, version: &Output) -> Result<Probe, ProbeError> {
    if version.exit_code != Some(0) {
        return Err(ProbeError::Unsupported(format!("`{bin} --version` failed")));
    }
    Ok(Probe {
        version: version.stdout.first().cloned().unwrap_or_default(),
    })
}

/// Claude lists the tool calls its rules refused on the result line; each
/// becomes a blocked event, named by its command, else its tool.
fn denial_events(denials: &Value) -> Vec<HarnessEvent> {
    denials
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| HarnessEvent::Blocked {
            command: entry["tool_input"]["command"]
                .as_str()
                .or_else(|| entry["tool_name"].as_str())
                .unwrap_or("a denied tool")
                .to_string(),
        })
        .collect()
}

/// The result line carries the job's tokens and the list price of the work.
/// The per-message usage on assistant lines is not added: the result sums it.
fn result_usage(result: &Value) -> Option<HarnessEvent> {
    result["usage"].as_object()?;
    let usage = &result["usage"];
    Some(HarnessEvent::Usage(Usage {
        input: usage["input_tokens"].as_u64().unwrap_or(0),
        output: usage["output_tokens"].as_u64().unwrap_or(0),
        cache_read: usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
        cache_write: usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
        cost_micros: result["total_cost_usd"].as_f64().and_then(usd_micros),
    }))
}

fn content_events(content: &Value) -> Vec<HarnessEvent> {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| match block["type"].as_str() {
            Some("text") => Some(HarnessEvent::Text {
                text: block["text"].as_str()?.to_string(),
            }),
            Some("tool_use") if block["name"] != ANSWER_TOOL => Some(HarnessEvent::Tool {
                name: block["name"].as_str()?.to_string(),
                detail: first_string(&block["input"], &TOOL_TARGETS),
            }),
            _ => None,
        })
        .collect()
}

/// One `rate_limit_event`: every window in `unifiedWindows`, and the one the
/// event itself is about when it is not among them. `rejected` counts as 0; any
/// other window without a `utilization` is skipped rather than read as full.
fn quota_events(info: &Value) -> Vec<HarnessEvent> {
    let overage = info["isUsingOverage"].as_bool() == Some(true)
        || info["overageStatus"].as_str() != Some("rejected");
    let mut windows: Vec<QuotaWindowReport> = info["unifiedWindows"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, window)| quota_window(window_kind(key), window))
        .collect();
    let own = info["rateLimitType"]
        .as_str()
        .and_then(|kind| quota_window(window_kind(kind), info))
        .filter(|own| windows.iter().all(|window| window.window != own.window));
    windows.extend(own);
    if windows.is_empty() {
        return Vec::new();
    }
    vec![HarnessEvent::Quota(QuotaEvent { windows, overage })]
}

fn quota_window(kind: QuotaWindow, window: &Value) -> Option<QuotaWindowReport> {
    let reset_at = window["resetsAt"].as_u64().map(|seconds| seconds * 1000);
    let utilization = window["utilization"].as_f64();
    // Without a reset time a bare refusal would be stored as spent for good.
    let spent = window["status"] == "rejected" && (utilization.is_some() || reset_at.is_some());
    let remaining = if spent { 0.0 } else { 1.0 - utilization? };
    Some(QuotaWindowReport {
        window: kind,
        remaining_fraction: remaining.clamp(0.0, 1.0),
        reset_at,
    })
}

fn window_kind(name: &str) -> QuotaWindow {
    match name {
        "five_hour" => QuotaWindow::FiveHour,
        "seven_day" => QuotaWindow::SevenDay,
        "seven_day_opus" => QuotaWindow::SevenDayOpus,
        "seven_day_sonnet" => QuotaWindow::SevenDaySonnet,
        _ => QuotaWindow::Other,
    }
}

/// A rate-limit event with status `rejected` means the plan's limit is used up.
fn rejected_limit(lines: &[Value]) -> Option<Outcome> {
    let info = lines
        .iter()
        .filter(|v| v["type"] == "rate_limit_event")
        .map(|v| &v["rate_limit_info"])
        .find(|info| info["status"] == "rejected")?;
    let window = info["rateLimitType"].as_str().unwrap_or("usage");
    Some(Outcome::Failed {
        kind: FailureKind::Quota,
        message: format!("Claude {window} limit reached"),
        reset_at: info["resetsAt"].as_u64().map(|seconds| seconds * 1000),
    })
}

fn from_result(job: &Job, result: &Value) -> Outcome {
    let text = result["result"].as_str().unwrap_or_default().to_string();
    if result["subtype"] == "success" && result["is_error"] == Value::Bool(false) {
        let structured = Some(result["structured_output"].clone()).filter(|v| !v.is_null());
        if job.schema.is_some() && structured.is_none() {
            return Outcome::failed(
                FailureKind::Unknown,
                "Claude gave no structured answer".to_string(),
            );
        }
        return Outcome::Done { text, structured };
    }
    failed_result(result, text)
}

/// A result line that is an error: its API status, then its text, decide the kind.
fn failed_result(result: &Value, text: String) -> Outcome {
    let message = if text.is_empty() {
        format!(
            "Claude stopped: {}",
            result["subtype"].as_str().unwrap_or("error")
        )
    } else {
        text
    };
    if result["api_error_status"] == 429 {
        return Outcome::failed(FailureKind::Quota, message);
    }
    // LiteLLM reports a spent budget as 422 (older versions used 429); a 422
    // for any other reason stays unknown.
    if result["api_error_status"] == 422 && quota_sign(&message) {
        return Outcome::failed(FailureKind::Quota, message);
    }
    if is_context_overflow(result, &message) {
        return Outcome::failed(FailureKind::ContextOverflow, message);
    }
    classify_message(message)
}

/// Claude Code 2.1.337 uses `Prompt is too long` as the text of every context
/// overflow (it tests it with `startsWith`), lists `prompt_too_long` among its
/// terminal reasons, and writes `Prompt is too long · automatic compaction
/// failed: <cause>` when a compaction fails. Only an error result gets here.
fn is_context_overflow(result: &Value, message: &str) -> bool {
    result["terminal_reason"] == "prompt_too_long" || message.starts_with("Prompt is too long")
}

fn quota_sign(message: &str) -> bool {
    let lower = message.to_lowercase();
    QUOTA_SIGNS.iter().any(|sign| lower.contains(sign))
}

fn classify_message(message: String) -> Outcome {
    let lower = message.to_lowercase();
    if QUOTA_SIGNS.iter().any(|sign| lower.contains(sign)) {
        return Outcome::failed(FailureKind::Quota, message);
    }
    if AUTH_SIGNS.iter().any(|sign| lower.contains(sign)) {
        return Outcome::failed(
            FailureKind::Auth,
            format!(
                "{message} (if Claude Code was just updated, print mode may no longer use the \
                 subscription login)"
            ),
        );
    }
    Outcome::failed(FailureKind::Unknown, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{HarnessKind, Mode};
    use crate::plan::{PLAN_SCHEMA, VERDICT_SCHEMA, VerdictKind, parse_plan, parse_verdict};
    use serde_json::json;

    const PLAN: &str = include_str!("../../tests/fixtures/claude/plan.jsonl");
    const REVIEW: &str = include_str!("../../tests/fixtures/claude/review.jsonl");
    const GATEWAY_GROUP_OUT: &str =
        include_str!("../../tests/fixtures/claude/gateway-group-out.jsonl");
    const GATEWAY_OUT_SOON: &str =
        include_str!("../../tests/fixtures/claude/gateway-out-soon.jsonl");
    const GATEWAY_CUT: &str = include_str!("../../tests/fixtures/claude/gateway-cut.jsonl");
    const GATEWAY_FIRST_ERROR: &str =
        include_str!("../../tests/fixtures/claude/gateway-first-error.jsonl");
    const OVERFLOW: &str = include_str!("../../tests/fixtures/claude/overflow.jsonl");

    /// A test Claude never reads the owner's real `~/.claude`.
    fn claude() -> Claude {
        let mut adapter = Claude::new(
            &Lane {
                harness: HarnessKind::Claude,
                bin: "claude".into(),
                provider: None,
                model: Some("sonnet".into()),
                base_url: None,
                account: None,
                effort: Some(Effort::Low),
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
        );
        adapter.home = None;
        adapter
    }

    fn gateway() -> Claude {
        gateway_in(Path::new("/data"))
    }

    fn gateway_in(data_home: &Path) -> Claude {
        let mut adapter = Claude::new(
            &Lane {
                harness: HarnessKind::Claude,
                bin: "claude".into(),
                provider: None,
                model: Some("group/opus-anywhere".into()),
                base_url: Some("http://127.0.0.1:3425".into()),
                account: None,
                effort: Some(Effort::Low),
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
        );
        adapter.home = None;
        adapter
    }

    fn account(account: &str) -> Claude {
        let mut adapter = Claude::new(
            &Lane {
                harness: HarnessKind::Claude,
                bin: "claude".into(),
                provider: None,
                model: Some("opus".into()),
                base_url: None,
                account: Some(account.into()),
                effort: Some(Effort::Low),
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
        );
        adapter.home = None;
        adapter
    }

    #[test]
    fn a_gateway_lane_spawns_with_the_three_variables_and_still_removes_anthropic_ones() {
        let spawn = gateway().spawn(&job(Role::Worker, None));

        assert_eq!(
            spawn.env_set,
            [
                (
                    "ANTHROPIC_BASE_URL".to_string(),
                    "http://127.0.0.1:3425".to_string()
                ),
                ("ANTHROPIC_AUTH_TOKEN".to_string(), "onerig".to_string()),
                (
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(),
                    "group/opus-anywhere".to_string()
                ),
            ]
        );
        assert_eq!(
            spawn.env_remove,
            [
                "CLAUDECODE",
                "AI_AGENT",
                "CLAUDE_CODE_ENTRYPOINT",
                "ANTHROPIC_*"
            ]
        );
        assert!(
            spawn
                .args
                .windows(2)
                .any(|w| w == ["--model", "group/opus-anywhere"])
        );
    }

    #[test]
    fn a_gateway_lane_with_a_token_sends_it_as_the_auth_token() {
        let home = tempfile::tempdir().unwrap();
        crate::gateway::write_endpoint(home.path(), "127.0.0.1:3425").unwrap();
        std::fs::write(crate::gateway::token_path(home.path()), "t0k3n").unwrap();

        let spawn = gateway_in(home.path()).spawn(&job(Role::Worker, None));

        assert_eq!(
            spawn.env_set,
            [
                (
                    "ANTHROPIC_BASE_URL".to_string(),
                    "http://127.0.0.1:3425".to_string()
                ),
                ("ANTHROPIC_AUTH_TOKEN".to_string(), "t0k3n".to_string()),
                (
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(),
                    "group/opus-anywhere".to_string()
                ),
            ]
        );
    }

    #[test]
    fn a_lane_without_a_gateway_sets_no_variables() {
        let spawn = claude().spawn(&job(Role::Worker, None));

        assert!(spawn.env_set.is_empty());
        assert!(
            !spawn
                .env_remove
                .iter()
                .any(|v| v == "CLAUDE_CODE_OAUTH_TOKEN")
        );
        assert!(spawn.dirs.is_empty());
    }

    #[test]
    fn an_account_lane_points_jobs_and_probes_at_its_own_config_dir() {
        let adapter = account("work");
        let home = crate::config::account_home(Path::new("/data"), HarnessKind::Claude, "work");
        let value = home.display().to_string();

        let job_spawn = adapter.spawn(&job(Role::Worker, None));
        assert_eq!(
            job_spawn.env_set,
            [("CLAUDE_CONFIG_DIR".to_string(), value.clone())]
        );
        assert!(
            job_spawn
                .env_remove
                .contains(&"CLAUDE_CODE_OAUTH_TOKEN".to_string())
        );
        assert_eq!(job_spawn.dirs, std::slice::from_ref(&home));
        for spawn in adapter.probe_spawns() {
            assert_eq!(
                spawn.env_set,
                [("CLAUDE_CONFIG_DIR".to_string(), value.clone())]
            );
        }
    }

    #[test]
    fn a_gateway_probe_runs_only_the_version_spawn_and_needs_no_login() {
        let adapter = gateway();
        let spawns = adapter.probe_spawns();

        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].args, ["--version"]);
        assert!(!spawns[0].args.iter().any(|arg| arg == "auth"));
        let version = Output {
            exit_code: Some(0),
            stdout: vec!["2.1.330 (Claude Code)".into()],
            stderr_tail: String::new(),
        };
        assert_eq!(
            adapter.probe_result(&[version]),
            Ok(Probe {
                version: "2.1.330 (Claude Code)".into()
            })
        );
    }

    #[test]
    fn effort_xhigh_max_and_ultracode_pass_expected_flags() {
        let lane = |effort, ultracode| Lane {
            harness: HarnessKind::Claude,
            bin: "claude".into(),
            provider: None,
            model: Some("opus".into()),
            base_url: None,
            account: None,
            effort: Some(effort),
            ultracode,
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
        let spawn = |effort, ultracode| {
            let mut adapter = Claude::new(&lane(effort, ultracode), Path::new("/data"));
            adapter.home = None;
            adapter.spawn(&job(Role::Planner, None))
        };
        let xhigh = spawn(Effort::Xhigh, false);
        let max = spawn(Effort::Max, false);
        let ultra = spawn(Effort::Medium, true);
        assert!(xhigh.args.windows(2).any(|w| w == ["--effort", "xhigh"]));
        assert!(max.args.windows(2).any(|w| w == ["--effort", "max"]));
        assert!(
            ultra
                .args
                .windows(2)
                .any(|w| w == ["--effort", "ultracode"])
        );
    }

    fn job(role: Role, schema: Option<&'static str>) -> Job {
        job_with(role, schema, None, false)
    }

    fn job_with(
        role: Role,
        schema: Option<&'static str>,
        resume: Option<&str>,
        persist: bool,
    ) -> Job {
        Job {
            role,
            prompt: "the prompt".into(),
            cwd: "/w".into(),
            run_dir: "/r".into(),
            raw_log: "/r/raw-1.log".into(),
            schema,
            resume: resume.map(str::to_string),
            persist,
            yolo: false,
        }
    }

    fn output(lines: &str) -> Output {
        Output {
            exit_code: Some(0),
            stdout: lines.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        }
    }

    fn output_with_exit(lines: &str, exit_code: i32) -> Output {
        Output {
            exit_code: Some(exit_code),
            ..output(lines)
        }
    }

    fn line(value: Value) -> String {
        value.to_string()
    }

    fn usage_event(event: &HarnessEvent) -> bool {
        matches!(event, HarnessEvent::Usage(_))
    }

    #[test]
    fn a_lead_gets_the_read_only_tools_the_mcp_server_and_its_session() {
        let spawn = claude().spawn(&job_with(Role::Lead, None, Some("ses_1"), true));
        let args = spawn.args.join(" ");
        assert!(
            args.starts_with(r#"-p --settings {"disableAllHooks":true} --model sonnet"#),
            "{args}"
        );
        assert!(!args.contains("--safe-mode"), "{args}");
        assert!(!args.contains("--restricted"), "{args}");
        assert!(!args.contains("--no-session-persistence"), "{args}");
        assert!(args.contains("--mcp-config "), "{args}");
        assert!(args.contains("mcp-client.json"), "{args}");
        // The owner's servers load beside onerig's own.
        assert!(!args.contains("--strict-mcp-config"), "{args}");
        let tools = [
            "--tools",
            "Read",
            "Glob",
            "Grep",
            "Bash",
            "WebSearch",
            "WebFetch",
            "Skill",
            "ToolSearch",
            "--allowedTools",
            "Read",
            "Glob",
            "Grep",
            "WebSearch",
            "WebFetch",
            "mcp__onerig__delegate",
            "mcp__onerig__wait",
            "mcp__onerig__ask_owner",
            "mcp__onerig__ask_project",
            "mcp__onerig__delegate_in",
            "mcp__onerig__list_projects",
            "mcp__onerig__status",
            "mcp__onerig__diff",
            "mcp__onerig__second_opinion",
            "mcp__onerig__search_history",
            "mcp__onerig__read_history",
        ]
        .join(" ");
        assert!(args.contains(&tools), "{args}");
        for pattern in [
            "Bash(git log:*)",
            "Bash(git diff:*)",
            "Bash(git status:*)",
            "Bash(git show:*)",
            "Bash(git grep:*)",
        ] {
            assert!(args.contains(pattern), "{pattern} missing: {args}");
        }
        assert!(
            args.contains("--disallowedTools AskUserQuestion Agent Task"),
            "{args}"
        );
        assert!(args.ends_with("--resume ses_1"), "{args}");
        assert!(!args.contains("--json-schema"), "{args}");
    }

    #[test]
    fn only_a_yolo_lead_bypasses_permissions() {
        let mut job = job_with(Role::Lead, None, Some("ses_1"), true);
        job.yolo = true;
        let args = claude().spawn(&job).args;
        assert!(
            args.windows(2)
                .any(|w| w == ["--permission-mode", "bypassPermissions"]),
            "{args:?}"
        );
        assert!(!args.iter().any(|a| a == "dontAsk"), "{args:?}");
        assert!(
            args.windows(2).any(|w| w == ["--settings", HOOKS_OFF]),
            "{args:?}"
        );
        // A lead without yolo, and a worker with the flag, keep dontAsk.
        let mut off = job_with(Role::Lead, None, Some("ses_1"), true);
        off.yolo = false;
        let mut worker = job_with(Role::Worker, None, None, true);
        worker.yolo = true;
        for job in [off, worker] {
            let args = claude().spawn(&job).args;
            assert!(
                args.windows(2)
                    .any(|w| w == ["--permission-mode", "dontAsk"]),
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_planner_call_is_read_only_structured_and_free_of_the_callers_session() {
        let spawn = claude().spawn(&job(Role::Planner, Some(PLAN_SCHEMA)));

        let args = spawn.args.join(" ");
        assert_eq!(spawn.program, std::path::PathBuf::from("claude"));
        assert!(args.starts_with(
            r#"-p --settings {"disableAllHooks":true} --model sonnet --effort low --output-format stream-json --verbose --json-schema "#
        ));
        assert!(!args.contains("--safe-mode"), "{args}");
        assert!(!args.contains("--restricted"), "{args}");
        assert!(args.contains("--permission-mode dontAsk --no-session-persistence --append-system-prompt You are the planner"));
        assert!(args.contains("never delegate to subagents"));
        // dontAsk denies whatever is not pre-approved, read-only tools included
        // in some Claude Code versions, so the planner's tools are allowed too.
        // A planner gets no MCP server: only onerig's configuration counts.
        assert!(args.ends_with(
            "--tools Read Glob Grep Skill --allowedTools Read Glob Grep \
             --disallowedTools AskUserQuestion Agent --strict-mcp-config"
        ));
        assert_eq!(spawn.stdin.as_deref(), Some("the prompt"));
        assert_eq!(
            spawn.env_remove,
            [
                "CLAUDECODE",
                "AI_AGENT",
                "CLAUDE_CODE_ENTRYPOINT",
                "ANTHROPIC_*"
            ]
        );
    }

    #[test]
    fn a_call_without_a_schema_or_a_role_leaves_schema_out_and_keeps_standalone_note() {
        let spawn = claude().spawn(&job(Role::Worker, None));

        assert!(!spawn.args.iter().any(|a| a == "--json-schema"));
        let args = spawn.args.join(" ");
        assert!(args.contains("--append-system-prompt You are running inside onerig"));
        assert!(args.contains("--tools Read Edit Write Glob Grep Bash Skill ToolSearch"));
        assert!(args.contains("--allowedTools Read Edit Write Glob Grep Bash"));
        // A worker gets no MCP flags of its own; the owner's servers load and
        // their tools are deferred by `ToolSearch`.
        assert!(!args.contains("--strict-mcp-config"), "{args}");
        assert!(!args.contains("--mcp-config"), "{args}");
        assert!(args.ends_with(
            "--disallowedTools AskUserQuestion Agent Bash(sudo:*) Bash(git push:*) \
             Bash(git reset --hard:*) Bash(git clean -f:*)"
        ));
    }

    #[test]
    fn an_interactive_session_takes_the_model_the_session_and_then_the_prompt() {
        let spawn = claude()
            .interactive(Some("opus"), Some("abc"), "hi")
            .unwrap();

        assert_eq!(spawn.args, ["--model", "opus", "--resume", "abc", "hi"]);
        assert_eq!(claude().interactive(None, None, "hi").unwrap().args, ["hi"]);
    }

    #[test]
    fn each_role_gets_its_own_mcp_flags() {
        assert_eq!(
            mcp_args(Role::Planner, "/r/mcp-client.json"),
            ["--strict-mcp-config"]
        );
        assert_eq!(
            mcp_args(Role::Reviewer, "/r/mcp-client.json"),
            ["--strict-mcp-config"]
        );
        assert_eq!(
            mcp_args(Role::Lead, "/r/mcp-client.json"),
            ["--mcp-config", "/r/mcp-client.json"]
        );
        assert!(mcp_args(Role::Worker, "/r/mcp-client.json").is_empty());
    }

    /// A Claude whose owner configuration names one user server and one
    /// server of an enabled plugin.
    fn owner_configuration(root: &Path) -> Claude {
        let folder = root.join("plugin-folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(root.join(".claude/plugins")).unwrap();
        let write = |path: std::path::PathBuf, value: Value| {
            std::fs::write(path, value.to_string()).unwrap();
        };
        write(
            root.join(".claude.json"),
            json!({ "mcpServers": { "docs": { "command": "docs" } } }),
        );
        write(
            root.join(".claude/settings.json"),
            json!({ "enabledPlugins": { "mem@market": true } }),
        );
        write(
            root.join(".claude/plugins/installed_plugins.json"),
            json!({ "plugins": { "mem@market": [{ "installPath": folder }] } }),
        );
        write(
            folder.join(".mcp.json"),
            json!({ "mcpServers": { "mem-search": { "command": "mem" } } }),
        );
        let mut adapter = claude();
        adapter.home = ClaudeHome::resolve(None, None, Some(root));
        adapter
    }

    #[test]
    fn a_worker_gets_an_allow_rule_for_every_server_the_owners_configuration_names() {
        let root = tempfile::tempdir().unwrap();
        let adapter = owner_configuration(root.path());

        let args = adapter.spawn(&job(Role::Worker, None)).args.join(" ");

        assert!(
            args.contains(
                "--allowedTools Read Edit Write Glob Grep Bash mcp__docs \
                 mcp__plugin_mem_mem-search --disallowedTools"
            ),
            "{args}"
        );
    }

    #[test]
    fn a_planner_gets_no_server_rule_even_with_the_owners_configuration() {
        let root = tempfile::tempdir().unwrap();
        let adapter = owner_configuration(root.path());

        // A planner stays on onerig's own configuration: no server, no rule.
        let args = adapter.spawn(&job(Role::Planner, None)).args.join(" ");

        assert!(!args.contains("mcp__"), "{args}");
        assert!(args.contains("--strict-mcp-config"), "{args}");
    }

    #[test]
    fn a_jobs_system_prompt_carries_the_folders_agents_md() {
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(cwd.path().join("AGENTS.md"), "Always run the gates.").unwrap();
        let mut planner = job(Role::Planner, None);
        planner.cwd = cwd.path().to_path_buf();

        let spawn = claude().spawn(&planner);
        let at = spawn
            .args
            .iter()
            .position(|a| a == "--append-system-prompt")
            .unwrap();
        let note = &spawn.args[at + 1];

        assert!(note.starts_with("You are the planner"), "{note}");
        assert!(note.contains("never delegate to subagents"), "{note}");
        assert!(note.contains("Always run the gates."), "{note}");
    }

    #[test]
    fn a_lead_screen_is_the_owners_own_session_with_the_role_and_the_tools() {
        let cwd = tempfile::tempdir().unwrap();
        std::fs::write(cwd.path().join("AGENTS.md"), "Always run the gates.").unwrap();
        let run_dir = cwd.path().join("s1");

        let spawn = claude().lead_screen(&run_dir, cwd.path(), true);

        let role_path = run_dir.join("lead-role.md");
        let role_arg = role_path.to_string_lossy().into_owned();
        let mcp_arg = run_dir
            .join("mcp-client.json")
            .to_string_lossy()
            .into_owned();
        let expected = [
            "--model",
            "sonnet",
            "--effort",
            "low",
            "--append-system-prompt-file",
            &role_arg,
            "--tools",
            "Read",
            "Glob",
            "Grep",
            "Bash",
            "WebSearch",
            "WebFetch",
            "Skill",
            "ToolSearch",
            "AskUserQuestion",
            "--allowedTools",
            "Read",
            "Glob",
            "Grep",
            "WebSearch",
            "WebFetch",
            "mcp__onerig__wait",
            "mcp__onerig__delegate",
            "Bash(git log:*)",
            "Bash(git diff:*)",
            "Bash(git status:*)",
            "Bash(git show:*)",
            "Bash(git grep:*)",
            "--disallowedTools",
            "Agent",
            "Task",
            "--mcp-config",
            &mcp_arg,
        ];
        assert_eq!(spawn.args, expected);
        let (path, role) = &spawn.files[0];
        assert_eq!(path, &role_path);
        assert!(role.starts_with(&crate::lead::native_role()), "{role}");
        assert!(role.contains("Always run the gates."), "{role}");
    }

    #[test]
    fn a_lead_screen_without_yolo_leaves_delegate_to_the_owner() {
        let dir = tempfile::tempdir().unwrap();

        let args = claude().lead_screen(dir.path(), dir.path(), false).args;

        assert!(!args.iter().any(|arg| arg == "mcp__onerig__delegate"));
        assert!(args.iter().any(|arg| arg == "mcp__onerig__wait"));
    }

    #[test]
    fn a_resumed_worker_adds_only_the_resume_flags_to_a_persisted_spawn() {
        let cold = claude().spawn(&job_with(Role::Worker, None, None, true));
        let resumed = claude().spawn(&job_with(Role::Worker, None, Some("ses_123"), true));

        assert!(!cold.args.iter().any(|a| a == "--no-session-persistence"));
        let split = resumed.args.len() - 2;
        assert_eq!(&resumed.args[..split], cold.args.as_slice());
        assert_eq!(&resumed.args[split..], ["--resume", "ses_123"]);
    }

    #[test]
    fn planner_and_reviewer_sessions_are_never_persisted() {
        for role in [Role::Planner, Role::Reviewer] {
            let spawn = claude().spawn(&job_with(role, None, None, true));

            assert!(
                spawn.args.iter().any(|a| a == "--no-session-persistence"),
                "{role:?}"
            );
        }
    }

    #[test]
    fn an_unpersisted_worker_session_is_not_kept() {
        let spawn = claude().spawn(&job_with(Role::Worker, None, None, false));

        assert!(spawn.args.iter().any(|a| a == "--no-session-persistence"));
    }

    #[test]
    fn worker_spawns_carry_the_destructive_bash_rules_and_planners_do_not() {
        let worker = claude().spawn(&job(Role::Worker, None));
        let tail: Vec<&str> = worker.args[worker.args.len() - 6..]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            tail,
            [
                "AskUserQuestion",
                "Agent",
                "Bash(sudo:*)",
                "Bash(git push:*)",
                "Bash(git reset --hard:*)",
                "Bash(git clean -f:*)",
            ]
        );

        let planner = claude().spawn(&job(Role::Planner, None));
        assert!(!planner.args.iter().any(|a| a == "Bash(sudo:*)"));
        assert!(!planner.args.iter().any(|a| a == "Bash(git push:*)"));
    }

    #[test]
    fn worker_push_lifts_the_git_push_rule_for_a_worker() {
        let worker = claude()
            .with_worker_push(true)
            .spawn(&job(Role::Worker, None));

        assert!(!worker.args.iter().any(|a| a == "Bash(git push:*)"));
        assert!(worker.args.iter().any(|a| a == "Bash(sudo:*)"));
        assert!(worker.args.iter().any(|a| a == "Bash(git reset --hard:*)"));
        assert!(worker.args.iter().any(|a| a == "Bash(git clean -f:*)"));

        // A planner never carried the worker rules, with or without the switch.
        let planner = claude()
            .with_worker_push(true)
            .spawn(&job(Role::Planner, None));
        assert!(!planner.args.iter().any(|a| a == "Bash(sudo:*)"));
    }

    #[test]
    fn the_captured_plan_streams_the_model_and_the_tools_but_not_the_answer_tool() {
        let adapter = claude();

        let events: Vec<HarnessEvent> = PLAN.lines().flat_map(|l| adapter.parse(l)).collect();

        assert_eq!(
            events,
            [
                HarnessEvent::Started {
                    model: Some("claude-sonnet-5-5".into())
                },
                HarnessEvent::Session {
                    id: "6304c8ab-df1c-448d-b763-eddecbdf2b50".into()
                },
                HarnessEvent::Tool {
                    name: "Glob".into(),
                    detail: "**/*.py".into()
                },
                HarnessEvent::Quota(QuotaEvent {
                    windows: vec![
                        QuotaWindowReport {
                            window: QuotaWindow::FiveHour,
                            remaining_fraction: 1.0 - 0.3,
                            reset_at: Some(1_795_473_000_000),
                        },
                        QuotaWindowReport {
                            window: QuotaWindow::SevenDay,
                            remaining_fraction: 1.0 - 0.68,
                            reset_at: Some(1_795_899_600_000),
                        },
                    ],
                    overage: false,
                }),
                HarnessEvent::Tool {
                    name: "Read".into(),
                    detail: "/work/toy/calc.py".into()
                },
                HarnessEvent::Tool {
                    name: "Read".into(),
                    detail: "/work/toy/test_calc.py".into()
                },
                HarnessEvent::Usage(Usage {
                    input: 6,
                    output: 514,
                    cache_read: 15_414,
                    cache_write: 1_291,
                    cost_micros: Some(11_857),
                }),
            ]
        );
    }

    #[test]
    fn a_rate_limit_event_without_unified_windows_uses_its_own_info() {
        let text = line(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed_warning", "rateLimitType": "five_hour",
            "utilization": 0.25, "resetsAt": 1_795_473_000u64,
            "overageStatus": "rejected", "isUsingOverage": false
        } }));

        let events = claude().parse(&text);

        assert_eq!(
            events,
            [HarnessEvent::Quota(QuotaEvent {
                windows: vec![QuotaWindowReport {
                    window: QuotaWindow::FiveHour,
                    remaining_fraction: 0.75,
                    reset_at: Some(1_795_473_000_000),
                }],
                overage: false,
            })]
        );
    }

    #[test]
    fn a_rejected_window_counts_as_zero_and_a_window_without_utilization_is_skipped() {
        let text = line(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "rejected", "unifiedWindows": {
                "five_hour": { "status": "rejected", "utilization": 0.4, "resetsAt": 5u64 },
                "seven_day": { "status": "allowed" }
            },
            "overageStatus": "rejected"
        } }));

        let events = claude().parse(&text);

        assert_eq!(
            events,
            [HarnessEvent::Quota(QuotaEvent {
                windows: vec![QuotaWindowReport {
                    window: QuotaWindow::FiveHour,
                    remaining_fraction: 0.0,
                    reset_at: Some(5_000),
                }],
                overage: false,
            })]
        );
    }

    #[test]
    fn a_rejected_model_week_is_reported_even_when_only_the_event_names_it() {
        let text = line(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "rejected", "rateLimitType": "seven_day_opus", "resetsAt": 9u64,
            "unifiedWindows": { "seven_day": { "status": "allowed", "utilization": 0.5 } },
            "overageStatus": "rejected"
        } }));

        let events = claude().parse(&text);

        let report = |window, remaining_fraction, reset_at| QuotaWindowReport {
            window,
            remaining_fraction,
            reset_at,
        };
        assert_eq!(
            events,
            [HarnessEvent::Quota(QuotaEvent {
                windows: vec![
                    report(QuotaWindow::SevenDay, 0.5, None),
                    report(QuotaWindow::SevenDayOpus, 0.0, Some(9_000)),
                ],
                overage: false,
            })]
        );
    }

    #[test]
    fn each_window_name_has_its_own_kind() {
        for (name, kind) in [
            ("five_hour", QuotaWindow::FiveHour),
            ("seven_day", QuotaWindow::SevenDay),
            ("seven_day_opus", QuotaWindow::SevenDayOpus),
            ("seven_day_sonnet", QuotaWindow::SevenDaySonnet),
            ("seven_day_omelette", QuotaWindow::Other),
        ] {
            assert_eq!(window_kind(name), kind, "{name}");
        }
    }

    #[test]
    fn overage_in_use_is_reported_with_the_windows() {
        let using = line(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "rateLimitType": "seven_day", "utilization": 0.9,
            "isUsingOverage": true, "overageStatus": "rejected"
        } }));
        let allowed = line(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "rateLimitType": "seven_day", "utilization": 0.9, "overageStatus": "allowed"
        } }));

        for text in [using, allowed] {
            let events = claude().parse(&text);

            assert_eq!(
                events,
                [HarnessEvent::Quota(QuotaEvent {
                    windows: vec![QuotaWindowReport {
                        window: QuotaWindow::SevenDay,
                        remaining_fraction: 0.09999999999999998,
                        reset_at: None,
                    }],
                    overage: true,
                })]
            );
        }
    }

    #[test]
    fn a_rate_limit_event_with_no_usable_window_reports_nothing() {
        let text = line(json!({ "type": "rate_limit_event", "rate_limit_info": {
            "status": "allowed", "rateLimitType": "seven_day"
        } }));

        assert!(claude().parse(&text).is_empty());
    }

    #[test]
    fn only_the_result_line_reports_usage() {
        let adapter = claude();
        let result = PLAN
            .lines()
            .find(|l| serde_json::from_str::<Value>(l).unwrap()["type"] == "result")
            .unwrap();
        let assistant = PLAN
            .lines()
            .find(|l| serde_json::from_str::<Value>(l).unwrap()["type"] == "assistant")
            .unwrap();

        assert_eq!(
            adapter.parse(result),
            [HarnessEvent::Usage(Usage {
                input: 6,
                output: 514,
                cache_read: 15_414,
                cache_write: 1_291,
                cost_micros: Some(11_857),
            })]
        );
        assert!(!adapter.parse(assistant).iter().any(usage_event));
        assert!(adapter.reports_cost());
    }

    #[test]
    fn the_captured_plan_and_review_end_with_usable_answers() {
        let adapter = claude();

        let plan = adapter.outcome(&job(Role::Planner, Some(PLAN_SCHEMA)), &output(PLAN));
        let review = adapter.outcome(&job(Role::Reviewer, Some(VERDICT_SCHEMA)), &output(REVIEW));

        let Outcome::Done {
            structured: Some(plan),
            ..
        } = plan
        else {
            panic!("{plan:?}")
        };
        let Outcome::Done {
            structured: Some(review),
            ..
        } = review
        else {
            panic!("{review:?}")
        };
        assert_eq!(parse_plan(&plan).unwrap().tasks[0].id, "add-subtract");
        assert_eq!(
            parse_verdict(&review).unwrap().verdict,
            VerdictKind::Approve
        );
    }

    #[test]
    fn a_rejected_rate_limit_is_quota_with_its_reset_time() {
        let text = [
            line(json!({ "type": "rate_limit_event", "rate_limit_info":
                { "status": "rejected", "resetsAt": 1_795_899_600u64, "rateLimitType": "seven_day" } })),
            line(json!({ "type": "result", "subtype": "error_during_execution", "is_error": true })),
        ]
        .join("\n");

        let outcome = claude().outcome(&job(Role::Planner, None), &output(&text));

        assert_eq!(
            outcome,
            Outcome::Failed {
                kind: FailureKind::Quota,
                message: "Claude seven_day limit reached".into(),
                reset_at: Some(1_795_899_600_000),
            }
        );
    }

    #[test]
    fn an_allowed_warning_is_not_a_failure() {
        let text = [
            line(json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed_warning" } })),
            line(json!({ "type": "result", "subtype": "success", "is_error": false, "result": "ok" })),
        ]
        .join("\n");

        let outcome = claude().outcome(&job(Role::Worker, None), &output(&text));

        assert_eq!(
            outcome,
            Outcome::Done {
                text: "ok".into(),
                structured: None
            }
        );
    }

    #[test]
    fn the_harness_check_runs_through_the_gateway_are_classified_as_recorded() {
        // The fixtures come from crates/onerig-gateway/examples/harness_check.rs.
        let adapter = gateway();
        // `None` is the cut run, which finishes with a plain answer.
        let cases = [
            (
                "gateway-group-out",
                GATEWAY_GROUP_OUT,
                1,
                Some(FailureKind::Quota),
            ),
            (
                "gateway-out-soon",
                GATEWAY_OUT_SOON,
                1,
                Some(FailureKind::Quota),
            ),
            ("gateway-cut", GATEWAY_CUT, 0, None),
            (
                "gateway-first-error",
                GATEWAY_FIRST_ERROR,
                1,
                Some(FailureKind::Unknown),
            ),
        ];
        for (name, lines, exit_code, kind) in cases {
            let outcome = adapter.outcome(
                &job(Role::Worker, None),
                &output_with_exit(lines, exit_code),
            );
            match kind {
                Some(kind) => assert!(
                    matches!(outcome, Outcome::Failed { kind: actual, .. } if actual == kind),
                    "{name}: {outcome:?}"
                ),
                None => assert_eq!(
                    outcome,
                    Outcome::Done {
                        text: "ok".into(),
                        structured: None
                    },
                    "{name}"
                ),
            }
        }
    }

    #[test]
    fn an_api_429_is_quota_and_a_login_problem_is_auth() {
        let limited = line(
            json!({ "type": "result", "subtype": "success", "is_error": true,
                                    "api_error_status": 429, "result": "API Error: 429" }),
        );
        let logged_out = line(
            json!({ "type": "result", "subtype": "success", "is_error": true,
                                       "result": "Not logged in · Please run /login" }),
        );

        let limited = claude().outcome(&job(Role::Planner, None), &output(&limited));
        let logged_out = claude().outcome(&job(Role::Planner, None), &output(&logged_out));

        assert!(matches!(
            limited,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(
            matches!(&logged_out, Outcome::Failed { kind: FailureKind::Auth, message, .. }
            if message.starts_with("Not logged in") && message.contains("print mode"))
        );
    }

    #[test]
    fn a_context_overflow_from_claude_is_its_own_failure_kind() {
        let fixture = claude().outcome(&job(Role::Worker, None), &output_with_exit(OVERFLOW, 1));
        let error = |result: &str, reason: &str| {
            line(
                json!({ "type": "result", "subtype": "error_during_execution",
                         "is_error": true, "result": result, "terminal_reason": reason }),
            )
        };
        let overflows = [
            error("Prompt is too long", ""),
            error("Prompt is too long · automatic compaction failed: x", ""),
            error("API Error: 400 the request was refused", "prompt_too_long"),
        ];
        let unrelated = error("API Error: 400 Prompt is too long", "api_error");
        let success = line(
            json!({ "type": "result", "subtype": "success", "is_error": false,
                                   "result": "Prompt is too long is the message I saw" }),
        );

        assert!(
            matches!(&fixture, Outcome::Failed { kind: FailureKind::ContextOverflow, message, .. }
            if message == "Prompt is too long"),
            "{fixture:?}"
        );
        for text in &overflows {
            let outcome = claude().outcome(&job(Role::Worker, None), &output(text));
            assert!(
                matches!(
                    &outcome,
                    Outcome::Failed {
                        kind: FailureKind::ContextOverflow,
                        ..
                    }
                ),
                "{outcome:?}"
            );
        }
        let unrelated = claude().outcome(&job(Role::Worker, None), &output(&unrelated));
        assert!(
            matches!(
                &unrelated,
                Outcome::Failed {
                    kind: FailureKind::Unknown,
                    ..
                }
            ),
            "{unrelated:?}"
        );
        assert!(matches!(
            claude().outcome(&job(Role::Worker, None), &output(&success)),
            Outcome::Done { .. }
        ));
    }

    #[test]
    fn a_litellm_budget_overrun_is_quota_and_an_unrelated_422_is_unknown() {
        let budget = line(
            json!({ "type": "result", "subtype": "success", "is_error": true,
                    "api_error_status": 422,
                    "result": "Budget has been exceeded! Current cost: 0.42, Max budget: 0.40" }),
        );
        let other = line(
            json!({ "type": "result", "subtype": "success", "is_error": true,
                    "api_error_status": 422,
                    "result": "API Error: 422 Unprocessable Entity" }),
        );

        let budget = claude().outcome(&job(Role::Planner, None), &output(&budget));
        let other = claude().outcome(&job(Role::Planner, None), &output(&other));

        assert!(matches!(
            budget,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(
            matches!(other, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message.contains("422"))
        );
    }

    #[test]
    fn litellm_rate_limit_and_auth_errors_classify_by_their_type() {
        let limited = line(
            json!({ "type": "result", "subtype": "success", "is_error": true,
                    "result": "litellm.RateLimitError: AnthropicException - Rate limit reached" }),
        );
        let auth = line(
            json!({ "type": "result", "subtype": "success", "is_error": true,
                    "result": "Authentication Error, Invalid proxy server token passed. \
                               Double check your proxy admin key" }),
        );

        let limited = claude().outcome(&job(Role::Planner, None), &output(&limited));
        let auth = claude().outcome(&job(Role::Planner, None), &output(&auth));

        assert!(matches!(
            limited,
            Outcome::Failed {
                kind: FailureKind::Quota,
                ..
            }
        ));
        assert!(
            matches!(&auth, Outcome::Failed { kind: FailureKind::Auth, message, .. }
            if message.starts_with("Authentication Error"))
        );
    }

    #[test]
    fn a_success_without_the_requested_structured_answer_is_unusable() {
        let text = line(
            json!({ "type": "result", "subtype": "success", "is_error": false, "result": "prose" }),
        );

        let outcome = claude().outcome(&job(Role::Reviewer, Some(VERDICT_SCHEMA)), &output(&text));

        assert!(matches!(
            outcome,
            Outcome::Failed {
                kind: FailureKind::Unknown,
                ..
            }
        ));
    }

    #[test]
    fn an_error_result_without_text_names_its_subtype() {
        let text =
            line(json!({ "type": "result", "subtype": "error_max_turns", "is_error": true }));

        let outcome = claude().outcome(&job(Role::Planner, None), &output(&text));

        assert!(
            matches!(outcome, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message == "Claude stopped: error_max_turns")
        );
    }

    #[test]
    fn a_run_without_a_result_reports_its_exit_and_stderr() {
        let mut ended = output("not json\n");
        ended.exit_code = Some(1);
        ended.stderr_tail = "Error: Invalid API key\n".into();
        let silent = Output {
            exit_code: None,
            stdout: vec![],
            stderr_tail: String::new(),
        };

        let with_stderr = claude().outcome(&job(Role::Planner, None), &ended);
        let killed = claude().outcome(&job(Role::Planner, None), &silent);

        assert!(matches!(
            with_stderr,
            Outcome::Failed {
                kind: FailureKind::Auth,
                ..
            }
        ));
        assert!(
            matches!(killed, Outcome::Failed { kind: FailureKind::Unknown, message, .. }
            if message == "claude ended without a result (a signal)")
        );
    }

    #[test]
    fn a_result_line_turns_each_permission_denial_into_a_blocked_event() {
        let text = line(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "ok",
            "permission_denials": [
                { "tool_name": "Bash", "tool_use_id": "t1",
                  "tool_input": { "command": "git push origin main" } },
                { "tool_name": "Write", "tool_use_id": "t2",
                  "tool_input": { "file_path": "/x" } }
            ]
        }));

        let events = claude().parse(&text);

        assert_eq!(
            events,
            [
                HarnessEvent::Blocked {
                    command: "git push origin main".into()
                },
                HarnessEvent::Blocked {
                    command: "Write".into()
                },
            ]
        );
    }

    #[test]
    fn other_lines_and_blocks_produce_no_events() {
        let adapter = claude();
        let thinking = line(
            json!({ "type": "assistant", "message": { "content": [{ "type": "thinking" }] } }),
        );
        let text = line(
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "hi" }] } }),
        );

        assert!(adapter.parse("garbage").is_empty());
        assert!(adapter.parse(&line(json!({ "type": "user" }))).is_empty());
        assert!(adapter.parse(&thinking).is_empty());
        assert_eq!(
            adapter.parse(&text),
            [HarnessEvent::Text { text: "hi".into() }]
        );
    }

    fn probe_outputs(version_exit: i32, auth: &str) -> [Output; 2] {
        [
            Output {
                exit_code: Some(version_exit),
                stdout: vec!["2.1.330 (Claude Code)".into()],
                stderr_tail: String::new(),
            },
            Output {
                exit_code: Some(0),
                stdout: vec![auth.into()],
                stderr_tail: String::new(),
            },
        ]
    }

    #[test]
    fn the_probe_needs_a_version_and_a_login_and_keeps_nothing_else() {
        let adapter = claude();
        let account = r#"{"loggedIn": true, "email": "someone@example.invalid"}"#;

        assert_eq!(
            adapter.probe_result(&probe_outputs(0, account)),
            Ok(Probe {
                version: "2.1.330 (Claude Code)".into()
            })
        );
        assert!(matches!(
            adapter.probe_result(&probe_outputs(0, r#"{"loggedIn": false}"#)),
            Err(ProbeError::NotLoggedIn(_))
        ));
        assert!(matches!(
            adapter.probe_result(&probe_outputs(1, account)),
            Err(ProbeError::Unsupported(_))
        ));
        assert!(matches!(
            adapter.probe_result(&[]),
            Err(ProbeError::Unsupported(_))
        ));
        assert_eq!(adapter.probe_spawns()[1].args, ["auth", "status", "--json"]);
        assert_eq!(adapter.quota_spawn(), None);
    }
}
