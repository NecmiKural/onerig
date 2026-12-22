//! Harness adapters. An adapter knows one harness's command line and output
//! format. Every method is pure: it starts nothing and reads nothing, so an
//! adapter is tested with captured output alone. The one exception is
//! `quota`: a harness whose usage endpoint has no CLI command (OpenCode Go)
//! reads its credential file and calls the endpoint there.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{HarnessKind, Lane};
use crate::prompt::{PLANNER_ROLE, REVIEWER_ROLE};
use crate::runner::{
    FailureKind, HarnessEvent, Job, Outcome, Probe, ProbeError, QuotaReport, Role,
};

pub(crate) fn role_prompt(role: Role) -> Option<&'static str> {
    match role {
        Role::Lead => Some(crate::lead::LEAD_ROLE),
        Role::Planner => Some(PLANNER_ROLE),
        Role::Reviewer => Some(REVIEWER_ROLE),
        Role::Worker => None,
    }
}

pub(crate) fn prepend_role(role: Role, prompt: &str) -> String {
    match role_prompt(role) {
        Some(prefix) => format!("{prefix}\n\n{prompt}"),
        None => prompt.to_string(),
    }
}

/// The first of `keys` holding a string in a tool's `input`, else empty: what
/// a tool line names as the tool's target.
pub(crate) fn first_string(input: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| input[*key].as_str())
        .unwrap_or_default()
        .to_string()
}

/// The first file an `apply_patch` payload names.
pub(crate) fn patch_target(patch: &str) -> Option<String> {
    ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
        .iter()
        .find_map(|marker| {
            patch
                .lines()
                .find_map(|line| line.strip_prefix(marker))
                .map(|path| path.trim().to_string())
        })
}

pub(crate) fn json_lines(stdout: &[String]) -> Vec<Value> {
    stdout
        .iter()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Millionths of a dollar from a dollar amount, rounded. A negative or
/// non-finite amount yields `None`.
pub(crate) use crate::config::usd_micros;

pub(crate) struct TagParser {
    pub tag_key: &'static str,
    pub start_tag: &'static str,
    pub step_tag: &'static str,
    pub step_payload_key: &'static str,
    pub parse_step: fn(&Value) -> Option<HarnessEvent>,
}

impl TagParser {
    pub fn parse(&self, model: &str, line: &str) -> Vec<HarnessEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let event = match value[self.tag_key].as_str() {
            Some(tag) if tag == self.start_tag => Some(HarnessEvent::Started {
                model: Some(model.to_string()),
            }),
            Some(tag) if tag == self.step_tag => (self.parse_step)(&value[self.step_payload_key]),
            _ => None,
        };
        event.into_iter().collect()
    }
}

pub(crate) fn exit_message(prefix: &str, output: &Output) -> String {
    let exit = output
        .exit_code
        .map_or("a signal".to_string(), |code| format!("exit code {code}"));
    let tail = output.stderr_tail.trim();
    if tail.is_empty() {
        format!("{prefix} ({exit})")
    } else {
        format!("{prefix} ({exit}): {tail}")
    }
}

pub(crate) fn classify_error_text(
    quota_signs: &[&str],
    auth_signs: &[&str],
    message: String,
) -> Outcome {
    let lower = message.to_lowercase();
    let kind = if quota_signs.iter().any(|sign| lower.contains(sign)) {
        FailureKind::Quota
    } else if auth_signs.iter().any(|sign| lower.contains(sign)) {
        FailureKind::Auth
    } else {
        FailureKind::Unknown
    };
    Outcome::failed(kind, message)
}

pub(crate) fn append_schema_instruction(prompt: &mut String, schema: &str) {
    prompt.push_str("\n\nAnswer with ONLY a JSON object matching this JSON Schema:\n");
    prompt.push_str(schema);
}

pub(crate) fn structured_or_done(harness: &str, job: &Job, text: String) -> Outcome {
    if job.schema.is_none() {
        return Outcome::Done {
            text,
            structured: None,
        };
    }
    match extract_json_object(&text) {
        Some(value) => Outcome::Done {
            text,
            structured: Some(value),
        },
        None => Outcome::failed(
            FailureKind::Unknown,
            format!("{harness} gave no structured answer"),
        ),
    }
}

/// A subprocess call, described but not started.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Spawn {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The end of the command line, passed on exactly as written after `args`:
    /// `cmd.exe` does not read the `\"` that std writes for a quote. Only
    /// Windows has such a line, so this is ignored elsewhere.
    pub raw_tail: Option<String>,
    pub env_set: Vec<(String, String)>,
    /// Variable names to remove; a trailing `*` removes every variable with that prefix.
    pub env_remove: Vec<String>,
    pub stdin: Option<String>,
    /// Files the driver writes before it starts the process.
    pub files: Vec<(PathBuf, String)>,
    /// Folders the driver creates (mode 0700 on Unix) before it starts.
    pub dirs: Vec<PathBuf>,
}

/// Everything a finished process produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Output {
    pub exit_code: Option<i32>,
    pub stdout: Vec<String>,
    pub stderr_tail: String,
}

/// One value per lane, built from that lane's configuration.
/// `Send` so a runner holding adapters can work on a background thread.
pub trait Adapter: Send {
    fn probe_spawns(&self) -> Vec<Spawn>;
    fn probe_result(&self, outputs: &[Output]) -> Result<Probe, ProbeError>;
    fn quota_spawn(&self) -> Option<Spawn>;
    fn quota_result(&self, output: &Output) -> Option<QuotaReport>;
    /// Remaining quota the adapter fetches itself, for a harness with no
    /// quota command. Tried before `quota_spawn`; `None` means "ask the
    /// spawn path" (or no report).
    fn quota(&self) -> Option<QuotaReport> {
        None
    }
    fn spawn(&self, job: &Job) -> Spawn;
    /// The harness's own interactive command for `/raw`: the same program and
    /// environment its jobs use, an optional model and kept session, and the
    /// first message. `None` for a lane with no interactive screen.
    fn interactive(
        &self,
        _model: Option<&str>,
        _session: Option<&str>,
        _prompt: &str,
    ) -> Option<Spawn> {
        None
    }
    /// One stdout line to zero or more events. Unknown lines yield nothing.
    fn parse(&self, line: &str) -> Vec<HarnessEvent>;
    /// The outcome of a job that ended by itself.
    fn outcome(&self, job: &Job, output: &Output) -> Outcome;
    /// Tokens and cost the harness wrote to a file, read after the process
    /// ends. A harness whose stream only carries a cumulative figure reports
    /// the run's own count here instead.
    fn job_usage(&self, _job: &Job) -> Option<crate::runner::Usage> {
        None
    }
    /// The events a job's stream does not carry by itself, asked for once its
    /// process has ended, however it ended.
    fn finish(&self, _job: &Job) -> Vec<HarnessEvent> {
        Vec::new()
    }
    /// Whether a job's stream carries what it cost, in the harness's own currency.
    fn reports_cost(&self) -> bool {
        false
    }
    /// A lane's own idle limit for its jobs, when it sets one.
    fn idle_timeout(&self) -> Option<std::time::Duration> {
        None
    }
}

pub mod agy;
pub mod claude;
mod claude_context;
pub mod cline;
pub mod codex;
pub mod command;
pub mod copilot;
pub mod freehand;
pub mod goose;
pub mod hermes;
pub mod opencode;
pub(crate) mod overflow;
pub mod pi;

/// The variable that points `harness` at an account folder (step 13).
pub fn account_variable(harness: HarnessKind) -> Option<&'static str> {
    match harness {
        HarnessKind::Claude => Some("CLAUDE_CONFIG_DIR"),
        HarnessKind::Codex => Some("CODEX_HOME"),
        HarnessKind::OpenCode => Some("XDG_DATA_HOME"),
        HarnessKind::Freehand => Some("FREEHAND_HOME"),
        HarnessKind::Cline => Some("CLINE_DATA_DIR"),
        HarnessKind::Goose => Some("GOOSE_PATH_ROOT"),
        HarnessKind::Agy
        | HarnessKind::Pi
        | HarnessKind::Hermes
        | HarnessKind::Copilot
        | HarnessKind::Command
        | HarnessKind::Fake => None,
    }
}

/// The credentials in onerig's environment that would override an account's
/// own login.
pub fn account_removals(harness: HarnessKind) -> &'static [&'static str] {
    const CLAUDE: [&str; 1] = ["CLAUDE_CODE_OAUTH_TOKEN"];
    const CODEX: [&str; 2] = ["CODEX_API_KEY", "OPENAI_API_KEY"];
    const OPENCODE: [&str; 2] = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY"];
    const FREEHAND: [&str; 2] = ["ANTHROPIC_API_KEY", "OPENAI_API_KEY"];
    // Cline reads its provider's key from here when the account has none.
    const CLINE: [&str; 4] = [
        "ANTHROPIC_API_KEY",
        "CLINE_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
    ];
    // goose takes a provider's key from here before its own files.
    const GOOSE: [&str; 5] = [
        "ANTHROPIC_API_KEY",
        "DEEPSEEK_API_KEY",
        "GOOGLE_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
    ];
    match harness {
        HarnessKind::Claude => &CLAUDE,
        HarnessKind::Codex => &CODEX,
        HarnessKind::OpenCode => &OPENCODE,
        HarnessKind::Freehand => &FREEHAND,
        HarnessKind::Cline => &CLINE,
        HarnessKind::Goose => &GOOSE,
        HarnessKind::Agy
        | HarnessKind::Pi
        | HarnessKind::Hermes
        | HarnessKind::Copilot
        | HarnessKind::Command
        | HarnessKind::Fake => &[],
    }
}

/// The variables that put `harness` in an account folder. goose keeps its keys
/// in the system keyring, which every folder shares, unless it is told not to.
pub fn account_env(harness: HarnessKind, home: &Path) -> Vec<(String, String)> {
    let folder = account_variable(harness).map(|name| (name, home.display().to_string()));
    let keyring =
        (harness == HarnessKind::Goose).then(|| ("GOOSE_DISABLE_KEYRING", "1".to_string()));
    folder
        .into_iter()
        .chain(keyring)
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

/// Adds an account lane's folder to a spawn: the harness variable, the
/// credentials it must not inherit, and the folder created before it starts.
pub fn add_account_env(spawn: &mut Spawn, harness: HarnessKind, home: Option<&Path>) {
    let (Some(home), Some(_)) = (home, account_variable(harness)) else {
        return;
    };
    spawn.env_set.extend(account_env(harness, home));
    spawn.env_remove.extend(
        account_removals(harness)
            .iter()
            .map(|name| (*name).to_string()),
    );
    spawn.dirs.push(home.to_path_buf());
}

/// Extracts a JSON object from raw or fenced/prose-wrapped model output.
pub fn extract_json_object(text: &str) -> Option<serde_json::Value> {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed)
        && value.is_object()
    {
        return Some(value);
    }
    trimmed.match_indices('{').find_map(|(start, _)| {
        serde_json::Deserializer::from_str(&trimmed[start..])
            .into_iter::<serde_json::Value>()
            .next()?
            .ok()
            .filter(serde_json::Value::is_object)
    })
}

/// The fields every lane-backed adapter takes from a lane, in one place.
pub(crate) fn lane_fields(
    kind: HarnessKind,
    lane: &Lane,
    data_home: &Path,
) -> (String, String, Option<String>, String, Option<PathBuf>) {
    (
        lane.bin.clone(),
        lane.model.clone().unwrap_or_default(),
        lane.base_url.clone(),
        crate::gateway::lane_key(lane, data_home),
        lane.account
            .as_deref()
            .map(|account| crate::config::account_home(data_home, kind, account)),
    )
}

/// The version probe, plus the harness's own probe unless a base URL is set.
pub(crate) fn probe_with(
    command: impl Fn(&[&str]) -> Spawn,
    has_base_url: bool,
    extra: &[&str],
) -> Vec<Spawn> {
    let version = command(&["--version"]);
    if has_base_url {
        return vec![version];
    }
    vec![version, command(extra)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_hermes_or_copilot_lane_has_no_account_variable_and_removes_nothing() {
        for harness in [HarnessKind::Hermes, HarnessKind::Copilot] {
            assert_eq!(account_variable(harness), None);
            assert!(account_removals(harness).is_empty());

            let mut spawn = Spawn::default();
            add_account_env(&mut spawn, harness, Some(Path::new("/a")));
            assert_eq!(spawn, Spawn::default());
        }
    }

    #[test]
    fn extract_json_object_handles_raw_fenced_and_prose_wrapped_objects() {
        assert_eq!(
            extract_json_object(r#" {"a": 1} "#),
            Some(json!({ "a": 1 }))
        );
        assert_eq!(
            extract_json_object("Here is the plan:\n```json\n{\"tasks\": []}\n```\nDone {note}."),
            Some(json!({ "tasks": [] }))
        );
        assert_eq!(extract_json_object("[1, 2, 3]"), None);
        assert_eq!(extract_json_object("no json here {broken}"), None);
    }
}
