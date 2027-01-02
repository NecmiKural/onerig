//! The configuration file of design section 11: its data model, loading and
//! validation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::catalog::any_agy_risk_accepted;
use crate::plan::is_valid_id;
use crate::runner::Usage;
use crate::store::write_text_atomically;

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub run: RunSettings,
    /// Lead mode's limits (build step 46).
    pub lead: LeadSettings,
    pub policy: PolicySettings,
    pub ui: UiSettings,
    pub memory: MemorySettings,
    pub worktree: WorktreeSettings,
    /// How `/raw` hands the work over to an agent (build step 15b).
    pub raw: RawSettings,
    pub roles: Roles,
    /// Named sets of the four chains, switched in one move (step 22).
    pub profiles: BTreeMap<String, Profile>,
    pub lanes: BTreeMap<String, Lane>,
}

/// How much a lead may do for one owner message (build step 46).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadSettings {
    /// Delegations accepted per owner message.
    pub delegations: usize,
    /// Tokens allowed across the lead session and the message's tasks;
    /// `None` means off.
    pub token_cap: Option<u64>,
    /// How long one `ask_owner` waits for the owner, in seconds.
    pub ask_seconds: u64,
    /// Whether the lead may run any shell command, merge and push included.
    pub yolo: bool,
    /// How long one lead turn may run: a lead turn delegates tasks and waits
    /// for them, so its wall clock is its own and not the workers'
    /// `[run] job_timeout` (2 h by default).
    pub turn_timeout: Duration,
}

/// A named set of chains and the mode it switches to (step 22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub roles: Roles,
    /// Kept unchanged when the profile names no mode.
    pub mode: Option<WorkMode>,
}

/// Whether the chat screen answers an owner message as a lead turn or as the
/// planner turn of the pipeline (step 46).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkMode {
    /// One agent decides and delegates through onerig's tools.
    #[default]
    Lead,
    /// Today's planner, `/go`, worker and reviewer.
    Pipeline,
}

impl WorkMode {
    /// The name `/mode` and the configuration file use.
    pub fn name(self) -> &'static str {
        match self {
            WorkMode::Lead => "lead",
            WorkMode::Pipeline => "pipeline",
        }
    }

    /// The mode a name stands for, if it is one.
    pub fn from_name(name: &str) -> Option<WorkMode> {
        match name {
            "lead" => Some(WorkMode::Lead),
            "pipeline" => Some(WorkMode::Pipeline),
            _ => None,
        }
    }
}

/// What the project memory does (build step 16); all default on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemorySettings {
    /// Give the planner the memory's preamble and newest entries.
    pub read: bool,
    /// Append one entry when a run ends `done`.
    pub record_runs: bool,
    /// Give workers the lessons and a copy of the memory.
    pub worker_read: bool,
}

/// How the interactive screen behaves (design section 6.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSettings {
    pub mouse: bool,
}

/// The owner's commands around a worktree made for one run (step 34).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeSettings {
    /// Prepares a new worktree before the first worker, `pnpm install` for one.
    pub on_create: Option<String>,
    /// Cleans up after a run that is done or has failed.
    pub on_finish: Option<String>,
}

/// How `/raw` hands the work over: onerig's own hand-over, or copass's
/// (build step 15b).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawSettings {
    pub handover: RawHandover,
}

/// Where `/raw` takes its hand-over from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawHandover {
    /// The hand-over onerig's planner wrote (step 15).
    #[default]
    Onerig,
    /// copass builds it from the worker's own session (step 15b).
    Copass,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunSettings {
    /// Lead mode or the pipeline (step 46).
    pub mode: WorkMode,
    pub max_attempts: u32,
    pub idle_timeout: Duration,
    pub job_timeout: Duration,
    /// A command run after each worker attempt and before the reviewer.
    pub check: Option<String>,
    /// Continue the same worker session on the same lane after a review.
    pub resume_sessions: bool,
    /// Stop the run before it spends more than this, in US dollars.
    pub max_cost_usd: Option<f64>,
    /// A delegated task's diff is reviewed on a model other than the worker's
    /// (step 46). Off for pipeline runs, which keep today's rule.
    pub review_other_model: bool,
    /// The lane one cheap kibitzer call runs on before the first worker
    /// attempt names the task's traps (kibitzer design section 4); `None` when
    /// `[run] kibitzer` is unset or "off".
    pub kibitzer: Option<String>,
    /// Whether a worker job may run `git push`. Off by default: a run never
    /// pushes, and the worker guard, the Claude worker rules and the OpenCode
    /// worker permissions each block it. On (`[run] worker_push = true`) all
    /// three lift that block together, so a task whose criteria end in
    /// "pushed to <branch>" can meet them.
    pub worker_push: bool,
    /// Whether every git run gets a worktree and a branch `onerig/<run id>` of
    /// its own. Off by default: a run works in the checkout it was started in,
    /// on the branch that is checked out there.
    pub worktree: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PolicySettings {
    pub min_remaining: f64,
    /// How the worker chain is ordered among the usable lanes (step 14c).
    pub routing: Routing,
}

/// How the next worker attempt is chosen among the usable automatic lanes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Routing {
    /// The first usable lane in chain order.
    #[default]
    Order,
    /// The lane whose quota report resets soonest.
    Smart,
    /// The lane with the most quota left per hour until its reset.
    Pace,
}

impl Routing {
    /// The name used in the configuration file and the log.
    pub fn name(self) -> &'static str {
        match self {
            Routing::Order => "order",
            Routing::Smart => "smart",
            Routing::Pace => "pace",
        }
    }
}

/// Ordered lane names per role (fail-over order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Roles {
    pub planner: Vec<String>,
    pub reviewer: Vec<String>,
    pub worker: Vec<String>,
    /// The lead's chain (step 46); empty means "the planner chain", filled by
    /// the parser and by `apply_profile`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lead: Vec<String>,
}

/// Per-session role/lane overrides persisted in `<session dir>/models.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionModels {
    pub roles: Roles,
    pub lanes: BTreeMap<String, Lane>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessKind {
    Claude,
    Agy,
    Codex,
    OpenCode,
    /// `pi` against an OpenAI-compatible proxy; workers only.
    Pi,
    /// Hermes Agent's one-shot `stream-json` chat; workers only.
    Hermes,
    /// GitHub Copilot CLI's `-p --output-format json`; a full harness.
    Copilot,
    /// Freehand's `-p - --json`: one `bash` tool, a context the model manages
    /// itself. A worker only; it has no JSON-schema flag (step 59).
    Freehand,
    /// The Cline CLI's `--json --yolo`. A worker only: its plan mode still
    /// runs commands that write files (step 62).
    Cline,
    /// The goose CLI's `run --output-format stream-json`. A worker only: it has
    /// no read-only mode, and a schema needs a recipe file (step 67).
    Goose,
    /// Any program that reads a prompt on stdin and writes its answer to
    /// stdout, run directly without a shell.
    Command,
    /// Scripted lane for tests; accepted only when `ONERIG_TEST` is set.
    Fake,
}

impl HarnessKind {
    /// Whether this harness can serve as the lead (step 46): it must take an
    /// MCP server and resume a session. `claude` since slice 1; `codex` and
    /// `opencode` since slice 4 of `docs/designs/lead/design_draft.md`;
    /// `copilot` when its harness landed.
    pub fn can_lead(self) -> bool {
        matches!(
            self,
            HarnessKind::Claude | HarnessKind::Codex | HarnessKind::OpenCode | HarnessKind::Copilot
        )
    }

    /// The harnesses that can lead, spelled for a sentence ("only … can lead").
    pub fn lead_names() -> &'static str {
        "claude, codex, opencode or copilot"
    }

    /// Whether lanes of this harness may only appear in `roles.worker`.
    pub fn is_worker_only(self) -> bool {
        matches!(
            self,
            HarnessKind::Pi
                | HarnessKind::Hermes
                | HarnessKind::Freehand
                | HarnessKind::Cline
                | HarnessKind::Goose
        )
    }

    /// The name used in the configuration file.
    pub fn name(self) -> &'static str {
        match self {
            HarnessKind::Claude => "claude",
            HarnessKind::Agy => "agy",
            HarnessKind::Codex => "codex",
            HarnessKind::OpenCode => "opencode",
            HarnessKind::Pi => "pi",
            HarnessKind::Hermes => "hermes",
            HarnessKind::Copilot => "copilot",
            HarnessKind::Freehand => "freehand",
            HarnessKind::Cline => "cline",
            HarnessKind::Goose => "goose",
            HarnessKind::Command => "command",
            HarnessKind::Fake => "fake",
        }
    }

    /// Whether a lane of this harness must name a model.
    fn needs_model(self) -> bool {
        matches!(
            self,
            HarnessKind::Claude
                | HarnessKind::Agy
                | HarnessKind::Codex
                | HarnessKind::OpenCode
                | HarnessKind::Pi
                | HarnessKind::Hermes
                | HarnessKind::Copilot
                | HarnessKind::Freehand
                | HarnessKind::Cline
                | HarnessKind::Goose
        )
    }
}

/// How an `agy` lane is driven. Lanes of every other harness are always `Direct`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    /// A human runs the harness; onerig starts no process for this lane.
    Handover,
    Direct,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexProvider {
    Deepseek,
    Openai,
    /// A model gateway on this computer (magpie, LiteLLM, …).
    Gateway,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        const NAMES: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
        NAMES[self as usize]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lane {
    pub harness: HarnessKind,
    /// Binary name or path; defaults to the harness's usual name.
    pub bin: String,
    /// Provider for `Codex` lanes (`None` on other harnesses).
    pub provider: Option<CodexProvider>,
    /// Required for every harness except `Fake`.
    pub model: Option<String>,
    /// Endpoint of a `Pi` lane's OpenAI-compatible proxy, or of a `Claude`,
    /// `OpenCode` or gateway `Codex` lane's model gateway on this computer.
    pub base_url: Option<String>,
    /// A login of the harness's own under the data home (step 13); `None` uses
    /// the harness's usual login.
    pub account: Option<String>,
    /// How hard the harness thinks; `None` means the harness's own default.
    pub effort: Option<Effort>,
    pub ultracode: bool,
    pub mode: Mode,
    pub quota_group: Option<String>,
    pub accept_vendor_terms_risk: bool,
    /// Script file of a `Fake` lane.
    pub script: Option<PathBuf>,
    /// Program and arguments of a `Command` lane, run directly without a
    /// shell; the prompt only ever goes to stdin.
    pub command: Vec<String>,
    /// Program and arguments that ask a `Command` lane for its version.
    pub probe: Option<Vec<String>>,
    /// Lowercased text that marks a failed `Command` job as out of quota.
    pub quota_signs: Vec<String>,
    /// Lowercased text that marks a failed `Command` job as not signed in.
    pub auth_signs: Vec<String>,
    /// A lane's own idle limit, which wins over `[run] idle_timeout` for
    /// its jobs (an opencode or codex lane can be given longer than the
    /// global limit, e.g. for long silent test runs).
    pub idle_timeout: Option<Duration>,
    /// The lane's own rates for its model, in USD per million tokens; it
    /// wins over a harness's reported cost when both are known.
    pub price: Option<Price>,
    /// What the lane may use in a period before its chain goes on without it.
    pub budget: Option<Budget>,
}

/// What a lane's model costs, in US dollars per million tokens. At least one
/// rate is given; each is finite and not negative.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

/// What a lane may use in one period: dollars or tokens, one of the two.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usd: Option<f64>,
    /// Every kind of token, cache reads included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    pub per: Period,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Day,
    Week,
    /// Thirty days.
    Month,
}

impl Period {
    pub fn name(self) -> &'static str {
        match self {
            Period::Day => "day",
            Period::Week => "week",
            Period::Month => "month",
        }
    }

    pub fn ms(self) -> u64 {
        const DAY: u64 = 86_400_000;
        match self {
            Period::Day => DAY,
            Period::Week => 7 * DAY,
            Period::Month => 30 * DAY,
        }
    }
}

impl Budget {
    /// `$5.00 a day`, `2.00M tokens a week`.
    pub fn text(&self) -> String {
        let limit = match self.usd {
            Some(usd) => crate::store::money(usd_micros(usd).unwrap_or(0)),
            None => format!(
                "{} tokens",
                crate::store::tokens_text(self.tokens.unwrap_or(0))
            ),
        };
        format!("{limit} a {}", self.per.name())
    }
}

impl Lane {
    /// A manual lane is done by a human: onerig writes a hand-over and pauses.
    pub fn is_manual(&self) -> bool {
        self.mode == Mode::Handover
    }

    pub fn is_off(&self) -> bool {
        self.mode == Mode::Off
    }
}

/// The example configuration of design section 11; printed when no file exists.
pub const EXAMPLE: &str = r#"[run]
max_attempts = 5
idle_timeout = "5m"
job_timeout = "30m"

[policy]
min_remaining = 0.05

[roles]
planner  = ["plan"]
worker   = ["gemini", "deepseek"]
reviewer = ["review"]

[lanes.plan]
harness = "claude"
model = "opus"
effort = "medium"

[lanes.review]
harness = "claude"
model = "sonnet"
effort = "low"

[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"

[lanes.gemini]
harness = "agy"
mode = "handover"
model = "gemini-4-hydrogen-medium"
quota_group = "Gemini Models"
# accept_vendor_terms_risk = true    # required for mode = "direct"
"#;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("no configuration file at {}; create one (an example follows)", .0.display())]
    Missing(PathBuf),
    #[error("cannot read {}: {message}", path.display())]
    Unreadable { path: PathBuf, message: String },
    #[error("cannot write {}: {message}", path.display())]
    Unwritable { path: PathBuf, message: String },
    #[error("the configuration is not valid TOML of the expected shape: {0}")]
    Syntax(String),
    #[error("{key}: {problem}")]
    Invalid { key: String, problem: String },
    #[error("there is no profile named {0}")]
    MissingProfile(String),
}

fn invalid(key: impl Into<String>, problem: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        key: key.into(),
        problem: problem.into(),
    }
}

/// `$XDG_CONFIG_HOME/onerig/config.toml`, else `~/.config/onerig/config.toml`.
/// The caller reads the environment.
pub fn default_path(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match (xdg_config_home.filter(|v| !v.is_empty()), home) {
        (Some(xdg), _) => PathBuf::from(xdg),
        (None, Some(home)) if !home.is_empty() => Path::new(home).join(".config"),
        _ => return None,
    };
    Some(base.join("onerig").join("config.toml"))
}

/// `$XDG_CONFIG_HOME/onerig/config.toml`, else `~/.config/onerig/config.toml`,
/// else on Windows `%APPDATA%\onerig\config.toml`. The caller reads nothing.
pub fn env_default_path() -> Option<PathBuf> {
    let path = default_path(
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    );
    #[cfg(windows)]
    let path = path.or_else(|| {
        std::env::var_os("APPDATA")
            .map(|appdata| PathBuf::from(appdata).join("onerig").join("config.toml"))
    });
    path
}

pub fn load(path: &Path, allow_fake: bool) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ConfigError::Missing(path.to_path_buf()),
        _ => ConfigError::Unreadable {
            path: path.to_path_buf(),
            message: e.to_string(),
        },
    })?;
    parse(&text, allow_fake)
}

/// An integer followed by `s`, `m` or `h`.
pub fn parse_duration(text: &str) -> Option<Duration> {
    let seconds_per_unit = match text.chars().last()? {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return None,
    };
    // The unit is one ASCII byte; `parse` alone would also accept a sign.
    let number = &text[..text.len() - 1];
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u64 = number.parse().ok()?;
    value.checked_mul(seconds_per_unit).map(Duration::from_secs)
}

pub fn parse(text: &str, allow_fake: bool) -> Result<Config, ConfigError> {
    let raw: RawConfig = toml::from_str(text).map_err(|e| ConfigError::Syntax(e.to_string()))?;
    let run = run_settings(&raw.run)?;
    let policy = policy_settings(&raw.policy)?;
    let lanes_roles = lanes_roles_profiles(&raw, allow_fake)?;
    let config = Config {
        run,
        lead: lead_settings(&raw.lead)?,
        policy,
        ui: UiSettings {
            mouse: raw.ui.mouse.unwrap_or(true),
        },
        memory: memory_settings(&raw.memory),
        worktree: worktree_settings(&raw.worktree)?,
        raw: raw_settings(&raw.raw)?,
        roles: lanes_roles.roles,
        profiles: lanes_roles.profiles,
        lanes: lanes_roles.lanes,
    };
    check_lane_names(&config)?;
    Ok(config)
}

/// The settings that name lanes, checked against the lanes there are.
fn check_lane_names(config: &Config) -> Result<(), ConfigError> {
    check_profiles(config)?;
    check_kibitzer(config)
}

/// `[run] kibitzer` must name a lane the configuration has, and one that is
/// not off: the kibitzer is the owner's choice, so a typo must not be silent.
fn check_kibitzer(config: &Config) -> Result<(), ConfigError> {
    let Some(name) = &config.run.kibitzer else {
        return Ok(());
    };
    match config.lanes.get(name) {
        None => Err(invalid(
            "run.kibitzer",
            format!("{name} is not a lane; name one of the configured lanes"),
        )),
        Some(lane) if lane.is_off() => Err(invalid(
            "run.kibitzer",
            format!("{name} is off; the kibitzer needs a lane that can run"),
        )),
        Some(_) => Ok(()),
    }
}

/// The lanes of a configuration, the roles, and the profiles over those lanes.
struct LanesRoles {
    lanes: BTreeMap<String, Lane>,
    roles: Roles,
    profiles: BTreeMap<String, Profile>,
}

/// Builds the lanes, the roles and the profiles checked against those lanes.
fn lanes_roles_profiles(raw: &RawConfig, allow_fake: bool) -> Result<LanesRoles, ConfigError> {
    let lanes = raw
        .lanes
        .iter()
        .map(|(name, lane)| Ok((name.clone(), lane_from(name, lane, allow_fake)?)))
        .collect::<Result<BTreeMap<_, _>, ConfigError>>()?;
    let roles = roles_from(
        &raw.roles.planner,
        &raw.roles.reviewer,
        &raw.roles.worker,
        raw.roles.lead.as_deref(),
        &lanes,
        "roles",
    )?;
    let profiles = raw
        .profiles
        .iter()
        .map(|(name, profile)| Ok((name.clone(), profile_from(name, profile, &lanes)?)))
        .collect::<Result<BTreeMap<_, _>, ConfigError>>()?;
    Ok(LanesRoles {
        lanes,
        roles,
        profiles,
    })
}

/// One profile's roles and mode, checked against the lanes.
fn profile_from(
    name: &str,
    raw: &RawProfile,
    lanes: &BTreeMap<String, Lane>,
) -> Result<Profile, ConfigError> {
    let key = format!("profiles.{name}");
    let roles = roles_from(
        &raw.planner,
        &raw.reviewer,
        &raw.worker,
        raw.lead.as_deref(),
        lanes,
        &key,
    )?;
    Ok(Profile {
        roles,
        mode: profile_mode(name, raw.mode.as_deref())?,
    })
}

fn profile_mode(name: &str, text: Option<&str>) -> Result<Option<WorkMode>, ConfigError> {
    match text {
        None => Ok(None),
        Some("lead") => Ok(Some(WorkMode::Lead)),
        Some("pipeline") => Ok(Some(WorkMode::Pipeline)),
        Some(other) => Err(invalid(
            format!("profiles.{name}.mode"),
            format!("{other} is not a mode; use \"lead\" or \"pipeline\""),
        )),
    }
}

/// The memory settings, with worker reads following the planner's by default
/// and the owner able to give workers the memory while the planner has none.
fn memory_settings(raw: &RawMemory) -> MemorySettings {
    let read = raw.read.unwrap_or(true);
    MemorySettings {
        read,
        record_runs: raw.record_runs.unwrap_or(true),
        worker_read: raw.worker_read.unwrap_or(read),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default)]
    run: RawRun,
    #[serde(default)]
    lead: RawLead,
    #[serde(default)]
    policy: RawPolicy,
    #[serde(default)]
    ui: RawUi,
    #[serde(default)]
    memory: RawMemory,
    #[serde(default)]
    worktree: RawWorktree,
    #[serde(default)]
    raw: RawRaw,
    roles: RawRoles,
    #[serde(default)]
    profiles: BTreeMap<String, RawProfile>,
    lanes: BTreeMap<String, RawLane>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawRun {
    mode: Option<String>,
    max_attempts: Option<i64>,
    idle_timeout: Option<String>,
    job_timeout: Option<String>,
    check: Option<String>,
    resume_sessions: Option<bool>,
    max_cost_usd: Option<f64>,
    review_other_model: Option<bool>,
    kibitzer: Option<String>,
    worker_push: Option<bool>,
    worktree: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLead {
    delegations: Option<i64>,
    token_cap: Option<u64>,
    ask_seconds: Option<u64>,
    yolo: Option<bool>,
    turn_timeout: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    min_remaining: Option<f64>,
    routing: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawUi {
    mouse: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawWorktree {
    on_create: Option<String>,
    on_finish: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawMemory {
    read: Option<bool>,
    record_runs: Option<bool>,
    worker_read: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawRaw {
    handover: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRoles {
    planner: Vec<String>,
    reviewer: Vec<String>,
    worker: Vec<String>,
    #[serde(default)]
    lead: Option<Vec<String>>,
}

/// A profile table: the four chains plus an optional mode. Kept flat (no
/// serde `flatten`) so `deny_unknown_fields` still catches a typo.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    mode: Option<String>,
    #[serde(default)]
    lead: Option<Vec<String>>,
    planner: Vec<String>,
    reviewer: Vec<String>,
    worker: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSessionModels {
    roles: RawRoles,
    lanes: BTreeMap<String, RawLane>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLane {
    harness: String,
    bin: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    account: Option<String>,
    effort: Option<String>,
    ultracode: Option<bool>,
    mode: Option<String>,
    quota_group: Option<String>,
    accept_vendor_terms_risk: Option<bool>,
    script: Option<PathBuf>,
    command: Option<Vec<String>>,
    probe: Option<Vec<String>>,
    quota_signs: Option<Vec<String>>,
    auth_signs: Option<Vec<String>>,
    idle_timeout: Option<String>,
    price: Option<Price>,
    budget: Option<Budget>,
}

fn run_settings(raw: &RawRun) -> Result<RunSettings, ConfigError> {
    let max_attempts = raw.max_attempts.unwrap_or(5);
    if !(1..=20).contains(&max_attempts) {
        return Err(invalid("run.max_attempts", "use a number from 1 to 20"));
    }
    Ok(RunSettings {
        max_attempts: max_attempts as u32,
        idle_timeout: duration_setting("run.idle_timeout", raw.idle_timeout.as_deref(), 300)?,
        job_timeout: duration_setting("run.job_timeout", raw.job_timeout.as_deref(), 1800)?,
        check: command_setting("run.check", raw.check.as_deref())?,
        resume_sessions: raw.resume_sessions.unwrap_or(true),
        max_cost_usd: max_cost_setting(raw.max_cost_usd)?,
        review_other_model: raw.review_other_model.unwrap_or(false),
        mode: mode_setting(raw.mode.as_deref())?,
        kibitzer: kibitzer_setting(raw.kibitzer.as_deref())?,
        worker_push: raw.worker_push.unwrap_or(false),
        worktree: raw.worktree.unwrap_or(false),
    })
}

/// The name a lane would have if it were named after its harness and model:
/// `claude-opus`, `codex-gpt`, `agy-gemini`, `opencode-deepseek`. A
/// provider prefix is dropped (`opencode-go/deepseek-v4.1-flash` names
/// `deepseek`), and a first token that is the harness's own name is
/// skipped (`claude-opus-5-5` on `claude` names `opus`, not
/// `claude-claude`). Empty when the lane names no model.
fn lane_slug(lane: &Lane) -> String {
    let Some(model) = lane.model.as_deref() else {
        return String::new();
    };
    let harness = lane.harness.name();
    let short = model.rsplit('/').next().unwrap_or(model).trim();
    let mut tokens = short
        .split(['-', '.'])
        .map(str::trim)
        .filter(|token| !token.is_empty());
    let first = tokens.next().unwrap_or("");
    let head = if first.eq_ignore_ascii_case(harness) {
        tokens.next().unwrap_or("")
    } else {
        first
    };
    if head.is_empty() {
        return String::new();
    }
    format!("{harness}-{}", head.to_ascii_lowercase())
}

/// Whether a lane's name says which harness it runs: the bare harness
/// name (`claude`) or anything starting with that name (`claude-opus`,
/// `codex-gpt-2`). Such a name follows the lane to its new harness and
/// model; a name the owner chose for its own sake (`plan`, `work1`,
/// `deepseek`) is not one of these and never moves.
fn auto_named(name: &str, lane: &Lane) -> bool {
    let harness = lane.harness.name();
    name == harness || name.starts_with(&format!("{harness}-"))
}

/// `wanted`, or `wanted-2`, `wanted-3` … when another lane already holds
/// that name; `None` when the first hundred are all taken.
fn free_lane_name(config: &Config, wanted: &str) -> Option<String> {
    if !config.lanes.contains_key(wanted) {
        return Some(wanted.to_string());
    }
    (2..100)
        .map(|step| format!("{wanted}-{step}"))
        .find(|candidate| !config.lanes.contains_key(candidate))
}

/// Renames the lanes whose name says which harness they run, so a lane the
/// owner pointed at another harness or model stops calling itself by the old
/// one (owner's ask, 2026-12-14: `codex-gpt` running `agy`; 2026-12-15: a
/// `claude-opus` lane switched to codex kept the old name). A lane named
/// `claude`, `claude-opus` or `codex-gpt` is renamed to its new
/// `<harness>-<model family>` (with `-2`, `-3` … when that name is taken); a
/// name the owner chose for its own sake — `plan`, `work1`, `deepseek` — is
/// never touched. Every reference follows: the role chains, the profiles and
/// `[run] kibitzer`. Returns what moved, `(from, to)`.
pub fn follow_model_rename(old: &Config, new: &mut Config) -> Vec<(String, String)> {
    let mut moves: Vec<(String, String)> = Vec::new();
    for (name, before) in &old.lanes {
        let Some(after) = new.lanes.get(name) else {
            continue;
        };
        if before.harness == after.harness && before.model == after.model {
            continue;
        }
        if !auto_named(name, before) {
            continue;
        }
        let wanted = lane_slug(after);
        if wanted.is_empty() || wanted == *name {
            continue;
        }
        let Some(wanted) = free_lane_name(new, &wanted) else {
            continue;
        };
        moves.push((name.clone(), wanted));
    }
    for (from, to) in &moves {
        if let Some(lane) = new.lanes.remove(from) {
            new.lanes.insert(to.clone(), lane);
        }
        for chain in [
            &mut new.roles.planner,
            &mut new.roles.reviewer,
            &mut new.roles.worker,
            &mut new.roles.lead,
        ] {
            for lane in chain.iter_mut() {
                if lane == from {
                    *lane = to.clone();
                }
            }
        }
        for profile in new.profiles.values_mut() {
            for chain in [
                &mut profile.roles.planner,
                &mut profile.roles.reviewer,
                &mut profile.roles.worker,
                &mut profile.roles.lead,
            ] {
                for lane in chain.iter_mut() {
                    if lane == from {
                        *lane = to.clone();
                    }
                }
            }
        }
        if new.run.kibitzer.as_deref() == Some(from.as_str()) {
            new.run.kibitzer = Some(to.clone());
        }
    }
    moves
}

/// `[run] kibitzer`: a lane name, or "off"/"none" for no kibitzer.
fn kibitzer_setting(text: Option<&str>) -> Result<Option<String>, ConfigError> {
    match text.map(str::trim) {
        None | Some("") | Some("off") | Some("none") => Ok(None),
        Some(name) => Ok(Some(name.to_string())),
    }
}

fn mode_setting(text: Option<&str>) -> Result<WorkMode, ConfigError> {
    match text {
        None | Some("lead") => Ok(WorkMode::Lead),
        Some("pipeline") => Ok(WorkMode::Pipeline),
        Some(other) => Err(invalid(
            "run.mode",
            format!("{other} is not a mode; use \"lead\" or \"pipeline\""),
        )),
    }
}

/// The lead's limits. Active MCP waits pause the idle clock, so the idle
/// timeout is not derived from `ask_seconds`; this only checks the values.
fn lead_settings(raw: &RawLead) -> Result<LeadSettings, ConfigError> {
    let delegations = raw.delegations.unwrap_or(6);
    if !(1..=100).contains(&delegations) {
        return Err(invalid("lead.delegations", "use a number from 1 to 100"));
    }
    let ask_seconds = raw.ask_seconds.unwrap_or(300);
    if !(10..=900).contains(&ask_seconds) {
        return Err(invalid("lead.ask_seconds", "use a number from 10 to 900"));
    }
    let turn_timeout = duration_setting("lead.turn_timeout", raw.turn_timeout.as_deref(), 7200)?;
    Ok(LeadSettings {
        delegations: delegations as usize,
        token_cap: raw.token_cap.filter(|cap| *cap > 0),
        ask_seconds,
        yolo: raw.yolo.unwrap_or(true),
        turn_timeout,
    })
}

/// A positive, finite dollar amount.
fn max_cost_setting(value: Option<f64>) -> Result<Option<f64>, ConfigError> {
    match value {
        Some(value) if !value.is_finite() || value <= 0.0 => Err(invalid(
            "run.max_cost_usd",
            "use a positive, finite dollar amount",
        )),
        value => Ok(value),
    }
}

fn worktree_settings(raw: &RawWorktree) -> Result<WorktreeSettings, ConfigError> {
    Ok(WorktreeSettings {
        on_create: command_setting("worktree.on_create", raw.on_create.as_deref())?,
        on_finish: command_setting("worktree.on_finish", raw.on_finish.as_deref())?,
    })
}

/// A shell command under `key`, if it is set.
fn command_setting(key: &str, command: Option<&str>) -> Result<Option<String>, ConfigError> {
    let Some(command) = command else {
        return Ok(None);
    };
    if command.trim().is_empty() {
        return Err(invalid(key, "use a command that is not empty"));
    }
    Ok(Some(command.to_string()))
}

fn duration_setting(
    key: &str,
    text: Option<&str>,
    default_secs: u64,
) -> Result<Duration, ConfigError> {
    let Some(text) = text else {
        return Ok(Duration::from_secs(default_secs));
    };
    match parse_duration(text) {
        Some(duration) if duration >= Duration::from_secs(1) => Ok(duration),
        Some(_) => Err(invalid(key, "use at least 1s")),
        None => Err(invalid(
            key,
            "use a whole number followed by s, m or h, for example \"5m\"",
        )),
    }
}

fn policy_settings(raw: &RawPolicy) -> Result<PolicySettings, ConfigError> {
    let min_remaining = raw.min_remaining.unwrap_or(0.05);
    if !(0.0..=1.0).contains(&min_remaining) {
        return Err(invalid("policy.min_remaining", "use a number from 0 to 1"));
    }
    Ok(PolicySettings {
        min_remaining,
        routing: routing_of(raw.routing.as_deref())?,
    })
}

fn routing_of(text: Option<&str>) -> Result<Routing, ConfigError> {
    match text.unwrap_or("order") {
        "order" => Ok(Routing::Order),
        "smart" => Ok(Routing::Smart),
        "pace" => Ok(Routing::Pace),
        _ => Err(invalid("policy.routing", "use order, smart or pace")),
    }
}

fn raw_settings(raw: &RawRaw) -> Result<RawSettings, ConfigError> {
    let handover = match raw.handover.as_deref().unwrap_or("onerig") {
        "onerig" => RawHandover::Onerig,
        "copass" => RawHandover::Copass,
        _ => return Err(invalid("raw.handover", "use onerig or copass")),
    };
    Ok(RawSettings { handover })
}

fn lane_from(name: &str, raw: &RawLane, allow_fake: bool) -> Result<Lane, ConfigError> {
    if !is_valid_id(name) {
        return Err(invalid(
            format!("lanes.{name}"),
            "a lane name uses lowercase letters, digits, '-' and '_', at most 32 characters",
        ));
    }
    let harness = harness_kind(name, &raw.harness, allow_fake)?;
    check_keys_apply(name, raw, harness)?;
    check_gateway_lane(name, raw, harness)?;
    check_own_rules(name, raw, harness)?;
    check_account(name, raw, harness)?;
    let mode = mode_of(name, raw, harness)?;
    check_direct_agy(name, raw, harness, mode)?;
    build_lane(name, raw, harness, mode)
}

fn build_lane(
    name: &str,
    raw: &RawLane,
    harness: HarnessKind,
    mode: Mode,
) -> Result<Lane, ConfigError> {
    let provider = provider_of(name, raw, harness)?;
    let command = command_of(name, raw, harness)?;
    let bin = match command.first() {
        Some(program) if harness == HarnessKind::Command => program.clone(),
        _ => raw
            .bin
            .clone()
            .unwrap_or_else(|| harness.name().to_string()),
    };
    Ok(Lane {
        harness,
        bin,
        provider,
        model: required(name, "model", raw.model.clone(), harness.needs_model())?,
        base_url: base_url_of(harness, provider, raw.base_url.as_deref()),
        account: raw.account.clone(),
        effort: effort_of(name, raw, harness, provider)?,
        ultracode: raw.ultracode.unwrap_or(false),
        mode,
        quota_group: raw.quota_group.clone(),
        accept_vendor_terms_risk: raw.accept_vendor_terms_risk.unwrap_or(false),
        script: required(
            name,
            "script",
            raw.script.clone(),
            harness == HarnessKind::Fake,
        )?,
        command,
        probe: probe_of(name, raw, harness)?,
        quota_signs: signs_of(name, "quota_signs", raw.quota_signs.as_deref(), harness)?,
        auth_signs: signs_of(name, "auth_signs", raw.auth_signs.as_deref(), harness)?,
        idle_timeout: lane_idle_timeout(name, raw)?,
        price: price_of(name, raw)?,
        budget: budget_of(name, raw)?,
    })
}

/// A `command` lane names a non-empty program and argument list; no other
/// harness takes one.
fn command_of(name: &str, raw: &RawLane, harness: HarnessKind) -> Result<Vec<String>, ConfigError> {
    if harness != HarnessKind::Command {
        return Ok(Vec::new());
    }
    let key = || format!("lanes.{name}.command");
    let Some(command) = raw.command.clone() else {
        return Err(invalid(key(), "is required for a command lane"));
    };
    if command.is_empty() {
        return Err(invalid(
            key(),
            "name the program and its arguments, for example [\"llm\", \"-m\", \"qwen-coder\"]",
        ));
    }
    if command[0].trim().is_empty() {
        return Err(invalid(key(), "the first item must name the program"));
    }
    Ok(command)
}

/// An optional probe, non-empty when given.
fn probe_of(
    name: &str,
    raw: &RawLane,
    harness: HarnessKind,
) -> Result<Option<Vec<String>>, ConfigError> {
    if harness != HarnessKind::Command {
        return Ok(None);
    }
    let Some(probe) = raw.probe.clone() else {
        return Ok(None);
    };
    if probe.is_empty() || probe[0].trim().is_empty() {
        return Err(invalid(
            format!("lanes.{name}.probe"),
            "name the program and its arguments, or leave probe out",
        ));
    }
    Ok(Some(probe))
}

/// Lowercased failure signs for a `command` lane; an empty sign would match
/// every failure.
fn signs_of(
    name: &str,
    key: &str,
    signs: Option<&[String]>,
    harness: HarnessKind,
) -> Result<Vec<String>, ConfigError> {
    if harness != HarnessKind::Command {
        return Ok(Vec::new());
    }
    let signs: Vec<String> = signs
        .unwrap_or_default()
        .iter()
        .map(|sign| sign.to_lowercase())
        .collect();
    if signs.iter().any(|sign| sign.trim().is_empty()) {
        return Err(invalid(
            format!("lanes.{name}.{key}"),
            "use text that is not empty; an empty sign matches every failure",
        ));
    }
    Ok(signs)
}

/// A lane's own idle limit (`lanes.<name>.idle_timeout`); every harness
/// may set one, and `[run] idle_timeout` is the fallback.
fn lane_idle_timeout(name: &str, raw: &RawLane) -> Result<Option<Duration>, ConfigError> {
    let Some(text) = raw.idle_timeout.as_deref() else {
        return Ok(None);
    };
    let key = format!("lanes.{name}.idle_timeout");
    match parse_duration(text) {
        Some(duration) if duration >= Duration::from_secs(1) => Ok(Some(duration)),
        Some(_) => Err(invalid(key, "use at least 1s")),
        None => Err(invalid(
            key,
            "use a whole number followed by s, m or h, for example \"10m\"",
        )),
    }
}

fn budget_of(name: &str, raw: &RawLane) -> Result<Option<Budget>, ConfigError> {
    let Some(budget) = raw.budget else {
        return Ok(None);
    };
    let usable = match (budget.usd, budget.tokens) {
        (Some(usd), None) => usd_micros(usd).is_some_and(|micros| micros > 0),
        (None, Some(tokens)) => tokens > 0,
        _ => false,
    };
    if usable {
        return Ok(Some(budget));
    }
    Err(invalid(
        format!("lanes.{name}.budget"),
        "give one limit above zero, for example { usd = 5, per = \"day\" } or \
         { tokens = 2000000, per = \"week\" }",
    ))
}

fn price_of(name: &str, raw: &RawLane) -> Result<Option<Price>, ConfigError> {
    let Some(price) = raw.price else {
        return Ok(None);
    };
    let key = || format!("lanes.{name}.price");
    let rates = [
        ("input", price.input),
        ("output", price.output),
        ("cache_read", price.cache_read),
        ("cache_write", price.cache_write),
    ];
    if rates.iter().all(|(_, rate)| rate.is_none()) {
        return Err(invalid(
            key(),
            "give at least one rate, in USD per million tokens",
        ));
    }
    for (field, rate) in rates {
        if let Some(rate) = rate
            && (!rate.is_finite() || rate < 0.0)
        {
            return Err(invalid(
                format!("{}.{field}", key()),
                "use a finite, non-negative rate in USD per million tokens",
            ));
        }
    }
    Ok(Some(price))
}

fn base_url_of(
    harness: HarnessKind,
    provider: Option<CodexProvider>,
    raw: Option<&str>,
) -> Option<String> {
    match (harness, provider) {
        (HarnessKind::Claude, _) => raw.map(normalise_gateway),
        (HarnessKind::Codex, Some(CodexProvider::Gateway)) => raw.map(normalise_gateway_v1),
        (HarnessKind::OpenCode, _) => raw.map(normalise_gateway_v1),
        (HarnessKind::Pi, _) => raw.map(str::to_string),
        (HarnessKind::Freehand, _) => raw.map(str::to_string),
        _ => None,
    }
}

/// Claude Code adds `/v1/messages` itself, so the prefix and trailing slashes go.
fn normalise_gateway(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let without_v1 = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    without_v1.trim_end_matches('/').to_string()
}

/// Codex appends `/responses`, so the URL keeps exactly one trailing `/v1`.
fn normalise_gateway_v1(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    if trimmed.rsplit('/').next() == Some("v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

/// The harnesses a config file may name; `fake` is apart, for tests only.
const NAMED_HARNESSES: [HarnessKind; 11] = [
    HarnessKind::Claude,
    HarnessKind::Agy,
    HarnessKind::Codex,
    HarnessKind::OpenCode,
    HarnessKind::Pi,
    HarnessKind::Hermes,
    HarnessKind::Copilot,
    HarnessKind::Freehand,
    HarnessKind::Cline,
    HarnessKind::Goose,
    HarnessKind::Command,
];

fn harness_kind(name: &str, text: &str, allow_fake: bool) -> Result<HarnessKind, ConfigError> {
    if let Some(kind) = NAMED_HARNESSES.into_iter().find(|kind| kind.name() == text) {
        return Ok(kind);
    }
    let key = format!("lanes.{name}.harness");
    match text {
        "fake" if allow_fake => Ok(HarnessKind::Fake),
        "fake" => Err(invalid(
            key,
            "fake lanes are for tests and need ONERIG_TEST to be set",
        )),
        _ => Err(invalid(
            key,
            "use claude, agy, codex, opencode, pi, hermes, copilot, freehand, cline, goose or \
             command",
        )),
    }
}

/// The lane keys that only some harnesses take; every other key is for all.
/// A `command` lane reports no usage, so a budget has nothing to count there.
const KEYS_BY_HARNESS: [(&str, &[HarnessKind]); 16] = {
    use HarnessKind::{
        Agy, Claude, Cline, Codex, Command, Copilot, Fake, Freehand, Goose, Hermes, OpenCode, Pi,
    };
    [
        ("provider", &[Codex]),
        (
            "bin",
            &[
                Claude, Agy, Codex, OpenCode, Pi, Hermes, Copilot, Freehand, Cline, Goose, Fake,
            ],
        ),
        (
            "model",
            &[
                Claude, Agy, Codex, OpenCode, Pi, Hermes, Copilot, Freehand, Cline, Goose,
            ],
        ),
        ("base_url", &[Claude, Codex, OpenCode, Pi, Freehand]),
        (
            "account",
            &[Claude, Codex, OpenCode, Freehand, Cline, Goose],
        ),
        ("effort", &[Claude, Codex, Copilot, Freehand, Cline, Goose]),
        ("ultracode", &[Claude]),
        ("mode", &[Agy]),
        ("quota_group", &[Agy]),
        ("accept_vendor_terms_risk", &[Agy, Pi]),
        ("script", &[Fake]),
        ("command", &[Command]),
        ("probe", &[Command]),
        ("quota_signs", &[Command]),
        ("auth_signs", &[Command]),
        (
            "budget",
            &[
                Claude, Agy, Codex, OpenCode, Pi, Hermes, Copilot, Freehand, Cline, Goose, Fake,
            ],
        ),
    ]
};

/// Whether a lane of `harness` may have `key`.
pub(crate) fn key_applies(key: &str, harness: HarnessKind) -> bool {
    KEYS_BY_HARNESS
        .iter()
        .find(|(name, _)| *name == key)
        .is_none_or(|(_, harnesses)| harnesses.contains(&harness))
}

fn check_keys_apply(name: &str, raw: &RawLane, harness: HarnessKind) -> Result<(), ConfigError> {
    let given = [
        ("provider", raw.provider.is_some()),
        ("bin", raw.bin.is_some()),
        ("model", raw.model.is_some()),
        ("base_url", raw.base_url.is_some()),
        ("account", raw.account.is_some()),
        ("effort", raw.effort.is_some()),
        ("ultracode", raw.ultracode.is_some()),
        ("mode", raw.mode.is_some()),
        ("quota_group", raw.quota_group.is_some()),
        (
            "accept_vendor_terms_risk",
            raw.accept_vendor_terms_risk.is_some(),
        ),
        ("script", raw.script.is_some()),
        ("command", raw.command.is_some()),
        ("probe", raw.probe.is_some()),
        ("quota_signs", raw.quota_signs.is_some()),
        ("auth_signs", raw.auth_signs.is_some()),
        ("budget", raw.budget.is_some()),
    ];
    match given
        .iter()
        .find(|(key, set)| *set && !key_applies(key, harness))
    {
        Some((key, _)) => Err(invalid(
            format!("lanes.{name}.{key}"),
            format!("does not apply to a {} lane", harness.name()),
        )),
        None => Ok(()),
    }
}

fn provider_of(
    name: &str,
    raw: &RawLane,
    harness: HarnessKind,
) -> Result<Option<CodexProvider>, ConfigError> {
    if harness != HarnessKind::Codex {
        return Ok(None);
    }
    match raw.provider.as_deref().unwrap_or("deepseek") {
        "deepseek" => Ok(Some(CodexProvider::Deepseek)),
        "openai" => Ok(Some(CodexProvider::Openai)),
        "gateway" => Ok(Some(CodexProvider::Gateway)),
        _ => Err(invalid(
            format!("lanes.{name}.provider"),
            "use deepseek, openai or gateway",
        )),
    }
}

fn required<T>(
    name: &str,
    key: &str,
    value: Option<T>,
    needed: bool,
) -> Result<Option<T>, ConfigError> {
    match (needed, value) {
        (true, None) => Err(invalid(format!("lanes.{name}.{key}"), "is required")),
        (_, value) => Ok(value),
    }
}

fn mode_of(name: &str, raw: &RawLane, harness: HarnessKind) -> Result<Mode, ConfigError> {
    if harness != HarnessKind::Agy {
        return Ok(Mode::Direct);
    }
    match raw.mode.as_deref().unwrap_or("handover") {
        "off" => Ok(Mode::Off),
        "handover" => Ok(Mode::Handover),
        "direct" => Ok(Mode::Direct),
        _ => Err(invalid(
            format!("lanes.{name}.mode"),
            "use off, handover or direct",
        )),
    }
}

fn check_direct_agy(
    name: &str,
    raw: &RawLane,
    harness: HarnessKind,
    mode: Mode,
) -> Result<(), ConfigError> {
    if harness != HarnessKind::Agy || mode != Mode::Direct {
        return Ok(());
    }
    if raw.accept_vendor_terms_risk != Some(true) {
        return Err(invalid(
            format!("lanes.{name}.accept_vendor_terms_risk"),
            "mode = \"direct\" lets onerig drive agy on your Google sign-in, which Google's \
             Antigravity terms treat as a breach that can suspend the account; set this to true \
             to accept that risk",
        ));
    }
    required(name, "quota_group", raw.quota_group.as_ref(), true).map(|_| ())
}

/// A `claude`, `opencode` or gateway `codex` lane may only sit behind a model
/// gateway on this computer; the fixed key means a project file can never send
/// a token elsewhere. A gateway `opencode` lane also refuses a `#` variant
/// suffix, since its model is the gateway's name for it. Other `codex`
/// providers have no gateway.
fn check_gateway_lane(name: &str, raw: &RawLane, harness: HarnessKind) -> Result<(), ConfigError> {
    let key = || format!("lanes.{name}.base_url");
    match harness {
        HarnessKind::Claude => match raw.base_url.as_deref() {
            Some(url) if !local_gateway(url) => Err(remote_gateway(key())),
            _ => Ok(()),
        },
        HarnessKind::OpenCode => match raw.base_url.as_deref() {
            Some(url) if !local_gateway(url) => Err(remote_gateway(key())),
            Some(_) if raw.model.as_deref().is_some_and(|m| m.contains('#')) => Err(invalid(
                format!("lanes.{name}.model"),
                "a gateway lane uses the gateway's model name as it is; drop the # variant",
            )),
            _ => Ok(()),
        },
        HarnessKind::Codex => match raw.provider.as_deref().unwrap_or("deepseek") {
            "gateway" => match raw.base_url.as_deref() {
                None => Err(invalid(key(), "is required for a gateway lane")),
                Some(url) if !local_gateway(url) => Err(remote_gateway(key())),
                Some(_) => Ok(()),
            },
            "deepseek" | "openai" => match raw.base_url {
                Some(_) => Err(invalid(key(), "only applies when provider = \"gateway\"")),
                None => Ok(()),
            },
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

fn remote_gateway(key: String) -> ConfigError {
    invalid(
        key,
        "only a gateway on this computer is accepted (http or https on 127.0.0.1, localhost or \
         [::1])",
    )
}

/// `http(s)://<loopback host>[:<digits>][/<path>]`, with no user part and no
/// other host. Anything else is a remote endpoint.
pub(crate) fn local_gateway(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let Some(rest) = ["[::1]", "127.0.0.1", "localhost"]
        .iter()
        .find_map(|host| rest.strip_prefix(host))
    else {
        return false;
    };
    let rest = match rest.strip_prefix(':') {
        Some(after_colon) => {
            let digits = after_colon.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return false;
            }
            &after_colon[digits..]
        }
        None => rest,
    };
    rest.is_empty() || rest.starts_with('/')
}

/// The rules only one harness has.
fn check_own_rules(name: &str, raw: &RawLane, harness: HarnessKind) -> Result<(), ConfigError> {
    match harness {
        HarnessKind::Pi => check_pi_lane(name, raw),
        HarnessKind::Cline => check_cline_lane(name, raw),
        HarnessKind::Goose => check_provider_in_model(name, raw, "goose"),
        _ => Ok(()),
    }
}

/// A `pi` lane points at an OpenAI-compatible proxy; the work leaves the
/// machine through the owner's work account, so the risk must be accepted.
fn check_pi_lane(name: &str, raw: &RawLane) -> Result<(), ConfigError> {
    let base_url = raw.base_url.as_deref().unwrap_or_default();
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return Err(invalid(
            format!("lanes.{name}.base_url"),
            "is required and must start with http:// or https://",
        ));
    }
    if raw.accept_vendor_terms_risk != Some(true) {
        return Err(invalid(
            format!("lanes.{name}.accept_vendor_terms_risk"),
            "the lane sends work through a work account Microsoft 365 Copilot by way of an \
             unofficial proxy; set this to true to accept that risk",
        ));
    }
    Ok(())
}

/// `account` names a login folder of its own. It applies to `claude`,
/// `opencode` and an OpenAI `codex` lane: a DeepSeek `codex` lane uses a key
/// from the environment, a gateway lane the gateway's accounts, `agy` keeps
/// its own Google sign-in and `pi` already has a home per lane. It cannot go
/// with `base_url`.
fn check_account(name: &str, raw: &RawLane, harness: HarnessKind) -> Result<(), ConfigError> {
    let Some(account) = raw.account.as_deref() else {
        return Ok(());
    };
    let key = format!("lanes.{name}.account");
    if !valid_account_name(account) {
        return Err(invalid(
            key,
            "use lowercase letters, digits and '-', 1 to 32 characters",
        ));
    }
    let provider = raw.provider.as_deref().unwrap_or("deepseek");
    if harness == HarnessKind::Codex && provider != "openai" {
        return Err(invalid(
            key,
            "only a codex lane with provider = \"openai\" can sign in to an account",
        ));
    }
    if raw.base_url.is_some() {
        return Err(invalid(
            key,
            "cannot go with base_url; a gateway lane uses the gateway's accounts",
        ));
    }
    Ok(())
}

/// A `cline` or `goose` lane names the harness's provider before the model:
/// without one, Cline takes the provider it ran last and goose its own default.
fn check_provider_in_model(name: &str, raw: &RawLane, harness: &str) -> Result<(), ConfigError> {
    match raw.model.as_deref() {
        Some(model) if crate::adapter::cline::split_model(model).is_none() => Err(invalid(
            format!("lanes.{name}.model"),
            format!(
                "write {harness}'s provider, a slash and the model, for example \
                 \"openrouter/google/gemini-3-pro\""
            ),
        )),
        _ => Ok(()),
    }
}

/// Cline has no `max` effort.
fn check_cline_lane(name: &str, raw: &RawLane) -> Result<(), ConfigError> {
    check_provider_in_model(name, raw, "Cline")?;
    if raw.effort.as_deref() == Some(Effort::Max.as_str()) {
        return Err(invalid(
            format!("lanes.{name}.effort"),
            "a cline lane takes low, medium, high or xhigh",
        ));
    }
    Ok(())
}

fn valid_account_name(account: &str) -> bool {
    (1..=32).contains(&account.len())
        && account
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn effort_of(
    name: &str,
    raw: &RawLane,
    harness: HarnessKind,
    provider: Option<CodexProvider>,
) -> Result<Option<Effort>, ConfigError> {
    let Some(level) = raw.effort.as_deref() else {
        // A claude lane is never `None` after loading; a codex lane keeps the
        // harness's own default.
        return Ok((harness == HarnessKind::Claude).then_some(Effort::Medium));
    };
    // Codex takes a reasoning effort only from OpenAI: a DeepSeek or gateway
    // lane (and a missing `provider`, which is DeepSeek) runs with its own
    // settings.
    if harness == HarnessKind::Codex && provider != Some(CodexProvider::Openai) {
        return Err(invalid(
            format!("lanes.{name}.effort"),
            "effort applies to OpenAI codex lanes only",
        ));
    }
    crate::catalog::ALL_EFFORTS
        .into_iter()
        .find(|effort| effort.as_str() == level)
        .map(Some)
        .ok_or_else(|| {
            invalid(
                format!("lanes.{name}.effort"),
                "use low, medium, high, xhigh or max",
            )
        })
}

fn roles_from(
    planner: &[String],
    reviewer: &[String],
    worker: &[String],
    lead: Option<&[String]>,
    lanes: &BTreeMap<String, Lane>,
    key: &str,
) -> Result<Roles, ConfigError> {
    let explicit = lead.filter(|chain| !chain.is_empty());
    let roles = Roles {
        planner: planner.to_vec(),
        reviewer: reviewer.to_vec(),
        worker: worker.to_vec(),
        // An absent or empty chain follows the planner's, as the design says.
        lead: explicit
            .map(<[String]>::to_vec)
            .unwrap_or_else(|| planner.to_vec()),
    };
    check_role_chains(key, &roles, lanes)?;
    if explicit.is_some() {
        lead_lanes(&format!("{key}.lead"), &roles.lead, lanes)?;
    }
    Ok(roles)
}

/// Checks a set of chains against the lanes and the role rules, naming `key`
/// in an error (`roles`, or `profiles.<name>`).
fn check_role_chains(
    key: &str,
    roles: &Roles,
    lanes: &BTreeMap<String, Lane>,
) -> Result<(), ConfigError> {
    auto_role_lanes(&format!("{key}.planner"), &roles.planner, lanes)?;
    auto_role_lanes(&format!("{key}.reviewer"), &roles.reviewer, lanes)?;
    worker_lanes(&format!("{key}.worker"), &roles.worker, lanes)?;
    Ok(())
}

/// The lead chain's lanes: automatic, like the planner's. Whether a harness
/// can actually lead is `HarnessKind::can_lead`, applied at dispatch, because
/// an absent `roles.lead` follows the planner chain and an old planner may
/// name a harness that cannot lead (step 46, section 3.5).
fn lead_lanes(
    key: &str,
    names: &[String],
    lanes: &BTreeMap<String, Lane>,
) -> Result<(), ConfigError> {
    auto_role_lanes(key, names, lanes).map(|_| ())
}

/// Checks every profile against the configuration's lanes, for a save that
/// changed them: the file must load after it is written.
pub fn check_profiles(config: &Config) -> Result<(), ConfigError> {
    for (name, profile) in &config.profiles {
        check_role_chains(&format!("profiles.{name}"), &profile.roles, &config.lanes)?;
    }
    Ok(())
}

/// `config` with `name`'s chains and mode copied into it. A missing profile is
/// an error; the given configuration is left unchanged.
pub fn apply_profile(config: &Config, name: &str) -> Result<Config, ConfigError> {
    let profile = config
        .profiles
        .get(name)
        .cloned()
        .ok_or_else(|| ConfigError::MissingProfile(name.to_string()))?;
    let mut applied = config.clone();
    applied.roles = profile.roles;
    if let Some(mode) = profile.mode {
        applied.run.mode = mode;
    }
    check_profiles(&applied)?;
    Ok(applied)
}

/// Extracts `config.roles` and only the lanes referenced by those chains.
pub fn session_models_from_config(config: &Config) -> SessionModels {
    let mut lanes = BTreeMap::new();
    for name in [
        &config.roles.lead,
        &config.roles.planner,
        &config.roles.reviewer,
        &config.roles.worker,
    ]
    .into_iter()
    .flatten()
    {
        if let Some(lane) = config.lanes.get(name) {
            lanes.insert(name.clone(), lane.clone());
        }
    }
    SessionModels {
        roles: config.roles.clone(),
        lanes,
    }
}

/// Applies `models` over `base` without modifying `base`. A session chooses
/// models: a lane's budget and idle limit stay the base's, and so does the
/// price of the same model.
pub fn apply_session_models(base: &Config, models: &SessionModels) -> Config {
    let mut config = base.clone();
    for (name, lane) in &models.lanes {
        let mut lane = lane.clone();
        if let Some(known) = base.lanes.get(name) {
            lane.budget = known.budget;
            lane.idle_timeout = known.idle_timeout;
            if (known.harness, &known.model) == (lane.harness, &lane.model) {
                lane.price = known.price;
            }
        }
        config.lanes.insert(name.clone(), lane);
    }
    config.roles = models.roles.clone();
    config
}

/// Serializes `models` as TOML holding only `[roles]` and `[lanes.*]`.
pub fn session_models_to_toml(models: &SessionModels) -> String {
    let out = OutSessionModels {
        roles: OutRoles {
            planner: &models.roles.planner,
            reviewer: &models.roles.reviewer,
            worker: &models.roles.worker,
            lead: &models.roles.lead,
        },
        lanes: models
            .lanes
            .iter()
            .map(|(name, lane)| (name.clone(), out_lane(lane)))
            .collect(),
    };
    toml::to_string_pretty(&out).unwrap_or_default()
}

/// Parses `<session dir>/models.toml`.
pub fn parse_session_models(text: &str, allow_fake: bool) -> Result<SessionModels, ConfigError> {
    let raw: RawSessionModels =
        toml::from_str(text).map_err(|e| ConfigError::Syntax(e.to_string()))?;
    let lanes = raw
        .lanes
        .iter()
        .map(|(name, lane)| Ok((name.clone(), lane_from(name, lane, allow_fake)?)))
        .collect::<Result<BTreeMap<_, _>, ConfigError>>()?;
    let roles = roles_from(
        &raw.roles.planner,
        &raw.roles.reviewer,
        &raw.roles.worker,
        raw.roles.lead.as_deref(),
        &lanes,
        "roles",
    )?;
    Ok(SessionModels { roles, lanes })
}

/// Validates session overrides against `base_config` to enforce trust boundaries.
pub fn validate_session_models(
    models: &SessionModels,
    base_config: &Config,
) -> Result<(), ConfigError> {
    let allow_fake = base_config
        .lanes
        .values()
        .any(|lane| lane.harness == HarnessKind::Fake);
    validate_session_models_with_fake(models, base_config, allow_fake)
}

/// Validates session overrides with an explicit `allow_fake` flag.
pub fn validate_session_models_with_fake(
    models: &SessionModels,
    base_config: &Config,
    allow_fake: bool,
) -> Result<(), ConfigError> {
    check_role_chains("roles", &models.roles, &models.lanes)?;
    for (name, lane) in &models.lanes {
        check_session_harness(name, lane, allow_fake)?;
        check_session_trust(name, lane, base_config)?;
        check_session_risk(name, lane, base_config)?;
    }
    Ok(())
}

/// The load path checks on `models` as `models.toml` would hold them, so a
/// save refuses what a reopen would ignore.
pub fn check_session_models(
    models: &SessionModels,
    base_config: &Config,
    allow_fake: bool,
) -> Result<(), ConfigError> {
    let reread = parse_session_models(&session_models_to_toml(models), allow_fake)?;
    validate_session_models_with_fake(&reread, base_config, allow_fake)
}

fn check_session_harness(name: &str, lane: &Lane, allow_fake: bool) -> Result<(), ConfigError> {
    let key = || format!("lanes.{name}.harness");
    match lane.harness {
        HarnessKind::Claude
        | HarnessKind::Codex
        | HarnessKind::Agy
        | HarnessKind::OpenCode
        | HarnessKind::Copilot => Ok(()),
        HarnessKind::Fake if allow_fake => Ok(()),
        HarnessKind::Fake => Err(invalid(
            key(),
            "fake lanes are for tests and models.toml may not use one",
        )),
        HarnessKind::Pi
        | HarnessKind::Hermes
        | HarnessKind::Freehand
        | HarnessKind::Cline
        | HarnessKind::Goose
        | HarnessKind::Command => Err(invalid(
            key(),
            format!(
                "models.toml may not use a {} lane; use claude, codex, agy, opencode or copilot",
                lane.harness.name()
            ),
        )),
    }
}

fn check_session_trust(name: &str, lane: &Lane, base_config: &Config) -> Result<(), ConfigError> {
    let trusted = base_config
        .lanes
        .values()
        .any(|known| same_trust_tuple(known, lane));
    if trusted {
        return Ok(());
    }
    let problem = "models.toml may not introduce a custom binary, endpoint or account";
    if lane.bin != lane.harness.name() {
        return Err(invalid(format!("lanes.{name}.bin"), problem));
    }
    if lane.base_url.is_some() {
        return Err(invalid(format!("lanes.{name}.base_url"), problem));
    }
    if lane.account.is_some() {
        return Err(invalid(format!("lanes.{name}.account"), problem));
    }
    Ok(())
}

fn same_trust_tuple(left: &Lane, right: &Lane) -> bool {
    left.harness == right.harness
        && left.bin == right.bin
        && left.base_url == right.base_url
        && left.account == right.account
}

fn check_session_risk(name: &str, lane: &Lane, base_config: &Config) -> Result<(), ConfigError> {
    if !lane.accept_vendor_terms_risk {
        return Ok(());
    }
    let allowed = lane.harness == HarnessKind::Agy
        && lane.mode == Mode::Direct
        && any_agy_risk_accepted(base_config);
    if allowed {
        return Ok(());
    }
    Err(invalid(
        format!("lanes.{name}.accept_vendor_terms_risk"),
        "models.toml may not accept Antigravity vendor terms without config.toml approval",
    ))
}

fn existing<'a>(
    key: &str,
    name: &str,
    lanes: &'a BTreeMap<String, Lane>,
) -> Result<&'a Lane, ConfigError> {
    lanes
        .get(name)
        .ok_or_else(|| invalid(key, format!("there is no lane named {name}")))
}

fn distinct_lanes(
    key: &str,
    names: &[String],
    lanes: &BTreeMap<String, Lane>,
) -> Result<(), ConfigError> {
    if names.is_empty() {
        return Err(invalid(key, "name at least one lane"));
    }
    for (index, name) in names.iter().enumerate() {
        if names[..index].contains(name) {
            return Err(invalid(key, format!("lane {name} is named twice")));
        }
        let _ = existing(key, name, lanes)?;
    }
    Ok(())
}

fn auto_role_lanes(
    key: &str,
    names: &[String],
    lanes: &BTreeMap<String, Lane>,
) -> Result<Vec<String>, ConfigError> {
    distinct_lanes(key, names, lanes)?;
    for name in names {
        let lane = &lanes[name];
        if lane.harness.is_worker_only() {
            let harness = lane.harness.name();
            return Err(invalid(
                key,
                format!(
                    "lane {name} is a {harness} lane; {harness} lanes may only be in roles.worker"
                ),
            ));
        }
        if lane.is_off() || lane.is_manual() {
            return Err(invalid(
                key,
                format!(
                    "lane {name} is manual or off; planner and reviewer lanes must run automatically"
                ),
            ));
        }
    }
    Ok(names.to_vec())
}

fn worker_lanes(
    key: &str,
    names: &[String],
    lanes: &BTreeMap<String, Lane>,
) -> Result<Vec<String>, ConfigError> {
    distinct_lanes(key, names, lanes)?;
    if names.iter().all(|name| lanes[name].is_off()) {
        return Err(invalid(key, "at least one worker lane must not be off"));
    }
    Ok(names.to_vec())
}

/// Formats `config` as TOML that round-trips cleanly through `parse`.
pub fn to_toml(config: &Config) -> String {
    let out = OutConfig {
        run: OutRun {
            mode: (config.run.mode != WorkMode::Lead).then_some(config.run.mode),
            max_attempts: config.run.max_attempts,
            idle_timeout: format_duration(config.run.idle_timeout),
            job_timeout: format_duration(config.run.job_timeout),
            check: config.run.check.clone(),
            resume_sessions: (!config.run.resume_sessions).then_some(false),
            max_cost_usd: config.run.max_cost_usd,
            review_other_model: config.run.review_other_model.then_some(true),
            kibitzer: config.run.kibitzer.clone(),
            worker_push: config.run.worker_push.then_some(true),
            worktree: config.run.worktree.then_some(true),
        },
        lead: (config.lead
            != LeadSettings {
                delegations: 6,
                token_cap: None,
                ask_seconds: 300,
                yolo: true,
                turn_timeout: Duration::from_secs(7200),
            })
        .then_some(OutLead {
            delegations: config.lead.delegations,
            token_cap: config.lead.token_cap,
            ask_seconds: config.lead.ask_seconds,
            yolo: (!config.lead.yolo).then_some(false),
            turn_timeout: format_duration(config.lead.turn_timeout),
        }),
        policy: OutPolicy {
            min_remaining: config.policy.min_remaining,
            routing: (config.policy.routing != Routing::Order).then_some(config.policy.routing),
        },
        ui: (!config.ui.mouse).then_some(OutUi { mouse: false }),
        worktree: (config.worktree != WorktreeSettings::default()).then_some(OutWorktree {
            on_create: config.worktree.on_create.as_deref(),
            on_finish: config.worktree.on_finish.as_deref(),
        }),
        memory: (!config.memory.read
            || !config.memory.record_runs
            || config.memory.worker_read != config.memory.read)
            .then_some(OutMemory {
                read: (!config.memory.read).then_some(false),
                record_runs: (!config.memory.record_runs).then_some(false),
                worker_read: (config.memory.worker_read != config.memory.read)
                    .then_some(config.memory.worker_read),
            }),
        raw: (config.raw.handover != RawHandover::Onerig).then_some(OutRaw {
            handover: config.raw.handover,
        }),
        roles: OutRoles {
            planner: &config.roles.planner,
            reviewer: &config.roles.reviewer,
            worker: &config.roles.worker,
            lead: &config.roles.lead,
        },
        profiles: config
            .profiles
            .iter()
            .map(|(name, profile)| {
                (
                    name.clone(),
                    OutProfile {
                        mode: profile.mode,
                        roles: OutRoles {
                            planner: &profile.roles.planner,
                            reviewer: &profile.roles.reviewer,
                            worker: &profile.roles.worker,
                            lead: &profile.roles.lead,
                        },
                    },
                )
            })
            .collect(),
        lanes: config
            .lanes
            .iter()
            .map(|(name, lane)| (name.clone(), out_lane(lane)))
            .collect(),
    };
    toml::to_string_pretty(&out).unwrap_or_default()
}

/// Writes `config` atomically to `path`, creating parent directories as needed.
pub fn save(path: &Path, config: &Config) -> Result<(), ConfigError> {
    let err = |e: std::io::Error| ConfigError::Unwritable {
        path: path.to_path_buf(),
        message: e.to_string(),
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    write_text_atomically(path, &to_toml(config)).map_err(err)
}

/// Millionths of a dollar from a dollar amount, rounded. A negative or
/// non-finite amount yields `None`.
pub fn usd_micros(usd: f64) -> Option<u64> {
    if !usd.is_finite() || usd < 0.0 {
        return None;
    }
    Some((usd * 1_000_000.0).round() as u64)
}

/// Millionths of a dollar for `usage` at `price`.
///
/// The rates are US dollars per million tokens, so a token count times its
/// rate is already millionths of a dollar.
pub fn cost_micros(usage: &Usage, price: &Price) -> u64 {
    let part = |tokens: u64, rate: Option<f64>| tokens as f64 * rate.unwrap_or(0.0);
    let micros = part(usage.input, price.input)
        + part(usage.output, price.output)
        + part(usage.cache_read, price.cache_read)
        + part(usage.cache_write, price.cache_write);
    micros.round().max(0.0) as u64
}

/// A job's cost in millionths of a dollar, or `None` when it is unknown.
///
/// A lane's price wins over the harness's own cost, since a proxy may report
/// $0 while its tokens are real. Usage that is all zero tells onerig nothing
/// and is unknown, as is usage without a cost when the lane has no price.
pub fn job_cost(usage: Option<&Usage>, price: Option<&Price>) -> Option<u64> {
    let usage = usage?;
    if usage.is_all_zero() {
        return None;
    }
    match price {
        Some(price) => Some(cost_micros(usage, price)),
        None => usage.cost_micros,
    }
}

#[derive(Serialize)]
struct OutConfig<'a> {
    run: OutRun,
    #[serde(skip_serializing_if = "Option::is_none")]
    lead: Option<OutLead>,
    policy: OutPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    ui: Option<OutUi>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<OutMemory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<OutWorktree<'a>>,
    /// Written only when it is not the default (step 15b).
    #[serde(skip_serializing_if = "Option::is_none")]
    raw: Option<OutRaw>,
    roles: OutRoles<'a>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    profiles: BTreeMap<String, OutProfile<'a>>,
    lanes: BTreeMap<String, OutLane<'a>>,
}

#[derive(Serialize)]
struct OutLead {
    delegations: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_cap: Option<u64>,
    ask_seconds: u64,
    /// Written only when it is off, so a default config keeps no key.
    #[serde(skip_serializing_if = "Option::is_none")]
    yolo: Option<bool>,
    turn_timeout: String,
}

/// A profile table: its mode (when set) and its chains, flat as it is read.
#[derive(Serialize)]
struct OutProfile<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<WorkMode>,
    #[serde(flatten)]
    roles: OutRoles<'a>,
}

#[derive(Serialize)]
struct OutRun {
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<WorkMode>,
    max_attempts: u32,
    idle_timeout: String,
    job_timeout: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resume_sessions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_other_model: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kibitzer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_push: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<bool>,
}

#[derive(Serialize)]
struct OutPolicy {
    min_remaining: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    routing: Option<Routing>,
}

#[derive(Serialize)]
struct OutUi {
    mouse: bool,
}

#[derive(Serialize)]
struct OutWorktree<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    on_create: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_finish: Option<&'a str>,
}

#[derive(Serialize)]
struct OutMemory {
    #[serde(skip_serializing_if = "Option::is_none")]
    read: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_runs: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_read: Option<bool>,
}

#[derive(Serialize)]
struct OutRaw {
    handover: RawHandover,
}

#[derive(Serialize)]
struct OutRoles<'a> {
    planner: &'a [String],
    reviewer: &'a [String],
    worker: &'a [String],
    lead: &'a [String],
}

#[derive(Serialize)]
struct OutSessionModels<'a> {
    roles: OutRoles<'a>,
    lanes: BTreeMap<String, OutLane<'a>>,
}

#[derive(Serialize)]
struct OutLane<'a> {
    harness: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    bin: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<CodexProvider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base_url: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<Effort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ultracode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quota_group: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accept_vendor_terms_risk: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    script: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    probe: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quota_signs: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_signs: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_timeout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<&'a Price>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget: Option<&'a Budget>,
}

fn out_lane(lane: &Lane) -> OutLane<'_> {
    use HarnessKind::{Agy, Claude, Codex, Command, Fake, Freehand, OpenCode, Pi};
    let is = |kinds: &[HarnessKind]| kinds.contains(&lane.harness);
    let custom_bin =
        (lane.bin != lane.harness.name() && !is(&[Command])).then_some(lane.bin.as_str());
    OutLane {
        harness: lane.harness.name(),
        bin: custom_bin,
        provider: lane.provider.filter(|_| is(&[Codex])),
        model: (!is(&[Fake, Command]))
            .then_some(lane.model.as_deref())
            .flatten(),
        base_url: is(&[Claude, Codex, OpenCode, Pi, Freehand])
            .then_some(lane.base_url.as_deref())
            .flatten(),
        account: lane.account.as_deref(),
        effort: out_effort(lane),
        ultracode: (is(&[Claude]) && lane.ultracode).then_some(true),
        mode: is(&[Agy]).then_some(lane.mode),
        quota_group: is(&[Agy]).then_some(lane.quota_group.as_deref()).flatten(),
        accept_vendor_terms_risk: (is(&[Agy, Pi]) && lane.accept_vendor_terms_risk).then_some(true),
        script: is(&[Fake])
            .then(|| lane.script.as_ref().map(|p| p.display().to_string()))
            .flatten(),
        command: is(&[Command]).then_some(lane.command.as_slice()),
        probe: is(&[Command]).then_some(lane.probe.as_deref()).flatten(),
        quota_signs: (is(&[Command]) && !lane.quota_signs.is_empty())
            .then_some(lane.quota_signs.as_slice()),
        auth_signs: (is(&[Command]) && !lane.auth_signs.is_empty())
            .then_some(lane.auth_signs.as_slice()),
        idle_timeout: lane.idle_timeout.map(format_duration),
        price: lane.price.as_ref(),
        budget: lane.budget.as_ref(),
    }
}

/// The effort `out_lane` writes: a claude lane's always, and when set an
/// OpenAI codex, copilot, freehand, cline or goose lane's; never another's.
fn out_effort(lane: &Lane) -> Option<Effort> {
    match lane.harness {
        HarnessKind::Claude => Some(lane.effort.unwrap_or(Effort::Medium)),
        HarnessKind::Codex if lane.provider == Some(CodexProvider::Openai) => lane.effort,
        HarnessKind::Copilot | HarnessKind::Freehand | HarnessKind::Cline | HarnessKind::Goose => {
            lane.effort
        }
        _ => None,
    }
}

/// `<data home>/onerig/accounts/<harness>/<account>`: the folder that holds
/// one account's login (step 13).
pub fn account_home(data_home: &Path, harness: HarnessKind, account: &str) -> PathBuf {
    data_home
        .join("onerig")
        .join("accounts")
        .join(harness.name())
        .join(account)
}

/// Creates `path` and its parents as the owner's private folder, mode 0700 on
/// Unix. An existing folder has its mode tightened too.
pub fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)
    }
}

pub(crate) fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs >= 3600 && secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs >= 60 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[roles]
planner = ["plan"]
reviewer = ["review"]
worker = ["deepseek"]

[lanes.plan]
harness = "claude"
model = "sonnet"

[lanes.review]
harness = "claude"
model = "sonnet"

[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"
"#;

    const GEMINI: &str = "\n[lanes.gemini]\nharness = \"agy\"\nmodel = \"m\"\n";

    const PI: &str = "\n[lanes.m365]\nharness = \"pi\"\nmodel = \"gpt-5.5-think-deeper\"\n\
                      base_url = \"http://127.0.0.1:4143/v1\"\naccept_vendor_terms_risk = true\n";

    /// BASE with a pi worker lane named `m365`.
    fn with_pi(extra: &str) -> String {
        with(&format!("{PI}{extra}")).replace(
            r#"worker = ["deepseek"]"#,
            r#"worker = ["deepseek", "m365"]"#,
        )
    }

    /// BASE with `extra` appended; appended keys land in the last table.
    fn with(extra: &str) -> String {
        format!("{BASE}{extra}\n")
    }

    fn with_gemini(extra: &str) -> String {
        with(&format!("{GEMINI}{extra}")).replace(
            r#"worker = ["deepseek"]"#,
            r#"worker = ["deepseek", "gemini"]"#,
        )
    }

    fn invalid_key(text: &str) -> String {
        match parse(text, false) {
            Err(ConfigError::Invalid { key, .. }) => key,
            other => panic!("expected an invalid key, got {other:?}"),
        }
    }

    #[test]
    fn the_example_is_valid_and_keeps_agy_manual() {
        let config = parse(EXAMPLE, false).unwrap();

        assert_eq!(config.roles.worker, ["gemini", "deepseek"]);
        assert_eq!(config.lanes["plan"].model.as_deref(), Some("opus"));
        assert_eq!(config.lanes["gemini"].mode, Mode::Handover);
        assert!(config.lanes["gemini"].is_manual());
        assert_eq!(config.lanes["deepseek"].mode, Mode::Direct);
        assert_eq!(
            config.lanes["deepseek"].provider,
            Some(CodexProvider::Deepseek)
        );
        assert_eq!(config.lanes["review"].effort, Some(Effort::Low));
    }

    #[test]
    fn missing_settings_take_their_defaults() {
        let config = parse(BASE, false).unwrap();

        assert_eq!(config.run.max_attempts, 5);
        assert_eq!(config.run.idle_timeout, Duration::from_secs(300));
        assert_eq!(config.run.job_timeout, Duration::from_secs(1800));
        assert_eq!(config.run.check, None);
        assert!(config.run.resume_sessions);
        assert_eq!(config.policy.min_remaining, 0.05);
        assert_eq!(config.policy.routing, Routing::Order);
        assert_eq!(config.lanes["deepseek"].bin, "codex");
        assert_eq!(config.lanes["plan"].effort, Some(Effort::Medium));
        assert_eq!(config.roles.planner, ["plan"]);
    }

    #[test]
    fn the_lead_token_cap_counts_only_positive_values() {
        let zero = parse(&with("\n[lead]\ntoken_cap = 0"), false).unwrap();
        assert_eq!(zero.lead.token_cap, None);

        let one = parse(&with("\n[lead]\ntoken_cap = 1"), false).unwrap();
        assert_eq!(one.lead.token_cap, Some(1));
    }

    #[test]
    fn the_lead_runs_any_command_by_default_and_yolo_false_turns_that_off() {
        let default = parse(&with("\n[lead]\ndelegations = 3"), false).unwrap();
        assert!(default.lead.yolo, "a missing yolo key means on");

        let off = parse(&with("\n[lead]\nyolo = false"), false).unwrap();
        assert!(!off.lead.yolo);

        let text = to_toml(&off);
        assert!(text.contains("yolo = false"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), off);
    }

    #[test]
    fn a_default_lead_writes_neither_the_table_nor_the_yolo_key() {
        let default = parse(BASE, false).unwrap();
        assert!(default.lead.yolo);

        let text = to_toml(&default);
        assert!(!text.contains("[lead]"), "{text}");
        assert!(!text.contains("yolo"), "{text}");
    }

    #[test]
    fn worker_push_is_off_unless_the_file_turns_it_on() {
        let config = parse(BASE, false).unwrap();
        assert!(!config.run.worker_push);

        let on = parse(&with("\n[run]\nworker_push = true"), false).unwrap();

        assert!(on.run.worker_push);
        let text = to_toml(&on);
        assert!(text.contains("worker_push = true"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), on);
        assert!(!to_toml(&config).contains("worker_push"));
    }

    #[test]
    fn a_run_gets_a_worktree_of_its_own_only_when_the_file_asks_for_one() {
        let config = parse(BASE, false).unwrap();
        assert!(!config.run.worktree);
        assert!(!to_toml(&config).contains("worktree"));

        let on = parse(&with("\n[run]\nworktree = true"), false).unwrap();

        assert!(on.run.worktree);
        let text = to_toml(&on);
        assert!(text.contains("worktree = true"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), on);
    }

    #[test]
    fn to_toml_writes_resume_sessions_only_when_it_is_off() {
        let config = parse(EXAMPLE, false).unwrap();
        assert!(!to_toml(&config).contains("resume_sessions"));

        let mut off = config.clone();
        off.run.resume_sessions = false;
        let text = to_toml(&off);

        assert!(text.contains("resume_sessions = false"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), off);
    }

    #[test]
    fn the_mouse_is_on_by_default_and_can_be_turned_off() {
        let default = parse(BASE, false).unwrap();
        assert!(default.ui.mouse);

        let off = parse(&with("\n[ui]\nmouse = false"), false).unwrap();
        assert!(!off.ui.mouse);

        let on = parse(&with("\n[ui]\nmouse = true"), false).unwrap();
        assert!(on.ui.mouse);
    }

    #[test]
    fn an_unknown_ui_key_is_rejected() {
        let error = parse(&with("\n[ui]\nwheel = 1"), false).unwrap_err();

        assert!(matches!(error, ConfigError::Syntax(_)), "{error}");
    }

    #[test]
    fn to_toml_writes_ui_only_when_the_mouse_is_off() {
        let config = parse(EXAMPLE, false).unwrap();
        assert!(!to_toml(&config).contains("[ui]"));

        let mut off = config.clone();
        off.ui.mouse = false;
        let text = to_toml(&off);
        assert!(text.contains("[ui]"), "{text}");
        assert!(text.contains("mouse = false"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), off);
    }

    #[test]
    fn the_memory_is_read_and_recorded_by_default() {
        let config = parse(BASE, false).unwrap();

        assert!(config.memory.read);
        assert!(config.memory.record_runs);
        assert!(config.memory.worker_read);
        assert!(!to_toml(&config).contains("[memory]"));
    }

    #[test]
    fn worker_read_follows_read_unless_it_is_given() {
        let alone = parse(BASE, false).unwrap();
        assert!(alone.memory.worker_read);

        let read_off = parse(&with("\n[memory]\nread = false"), false).unwrap();
        assert!(!read_off.memory.read);
        assert!(!read_off.memory.worker_read);

        let workers_only =
            parse(&with("\n[memory]\nread = false\nworker_read = true"), false).unwrap();
        assert!(!workers_only.memory.read);
        assert!(workers_only.memory.worker_read);
    }

    #[test]
    fn worker_read_false_alone_writes_the_memory_section() {
        let config = parse(&with("\n[memory]\nworker_read = false"), false).unwrap();

        assert!(config.memory.read);
        assert!(config.memory.record_runs);
        assert!(!config.memory.worker_read);
        let text = to_toml(&config);
        assert!(text.contains("[memory]"), "{text}");
        assert!(text.contains("worker_read = false"), "{text}");
        assert!(!text.contains("\nread = false"), "{text}");
        assert!(!text.contains("record_runs"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), config);
    }

    #[test]
    fn worker_read_true_with_read_false_is_written() {
        let config = parse(&with("\n[memory]\nread = false\nworker_read = true"), false).unwrap();

        let text = to_toml(&config);
        assert!(text.contains("read = false"), "{text}");
        assert!(text.contains("worker_read = true"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), config);
    }

    #[test]
    fn memory_settings_can_be_turned_off_and_are_written_only_when_off() {
        let off = parse(
            &with("\n[memory]\nread = false\nrecord_runs = false"),
            false,
        )
        .unwrap();
        assert!(!off.memory.read);
        assert!(!off.memory.record_runs);

        let text = to_toml(&off);
        assert!(text.contains("[memory]"), "{text}");
        assert!(text.contains("read = false"), "{text}");
        assert!(text.contains("record_runs = false"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), off);

        let only_runs = parse(&with("\n[memory]\nrecord_runs = false"), false).unwrap();
        let text = to_toml(&only_runs);
        assert!(text.contains("record_runs = false"), "{text}");
        assert!(!text.contains("read = false"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), only_runs);
    }

    #[test]
    fn an_unknown_memory_key_is_rejected() {
        let error = parse(&with("\n[memory]\nremember = true"), false).unwrap_err();

        assert!(matches!(error, ConfigError::Syntax(_)), "{error}");
    }

    #[test]
    fn the_hand_over_is_onerigs_own_until_copass_is_asked_for() {
        let default = parse(BASE, false).unwrap();
        assert_eq!(default.raw.handover, RawHandover::Onerig);
        assert!(!to_toml(&default).contains("[raw]"));

        let copass = parse(&with("\n[raw]\nhandover = \"copass\""), false).unwrap();
        assert_eq!(copass.raw.handover, RawHandover::Copass);
        let text = to_toml(&copass);
        assert!(text.contains("[raw]"), "{text}");
        assert!(text.contains("handover = \"copass\""), "{text}");
        assert_eq!(parse(&text, false).unwrap(), copass);

        let explicit = parse(&with("\n[raw]\nhandover = \"onerig\""), false).unwrap();
        assert_eq!(to_toml(&explicit), to_toml(&default));
    }

    #[test]
    fn the_hand_over_takes_only_onerig_or_copass() {
        assert_eq!(
            invalid_key(&with("\n[raw]\nhandover = \"copilot\"")),
            "raw.handover"
        );
        assert!(matches!(
            parse(&with("\n[raw]\nhelper = true"), false).unwrap_err(),
            ConfigError::Syntax(_)
        ));
    }

    #[test]
    fn an_unknown_key_or_a_wrong_type_is_a_syntax_error_naming_it() {
        let unknown = parse(&with("\n[run]\nmax_attempt = 3"), false);
        let wrong_type = parse(&with("\n[run]\nmax_attempts = \"3\""), false);

        assert!(matches!(&unknown, Err(ConfigError::Syntax(m)) if m.contains("max_attempt")));
        assert!(matches!(wrong_type, Err(ConfigError::Syntax(_))));
    }

    #[test]
    fn max_attempts_must_be_from_1_to_20() {
        assert_eq!(
            invalid_key(&with("\n[run]\nmax_attempts = 0")),
            "run.max_attempts"
        );
        assert_eq!(
            invalid_key(&with("\n[run]\nmax_attempts = 21")),
            "run.max_attempts"
        );
        assert_eq!(
            parse(&with("\n[run]\nmax_attempts = 20"), false)
                .unwrap()
                .run
                .max_attempts,
            20
        );
    }

    #[test]
    fn durations_need_a_unit_and_at_least_one_second() {
        for bad in ["\"5\"", "\"5d\"", "\"m\"", "\"0s\"", "\"-1s\""] {
            assert_eq!(
                invalid_key(&with(&format!("\n[run]\nidle_timeout = {bad}"))),
                "run.idle_timeout",
                "{bad}"
            );
        }
        let config = parse(
            &with("\n[run]\nidle_timeout = \"1s\"\njob_timeout = \"2h\""),
            false,
        )
        .unwrap();
        assert_eq!(config.run.idle_timeout, Duration::from_secs(1));
        assert_eq!(config.run.job_timeout, Duration::from_secs(7200));
    }

    #[test]
    fn parse_duration_reads_seconds_minutes_and_hours_only() {
        assert_eq!(parse_duration("45s"), Some(Duration::from_secs(45)));
        assert_eq!(parse_duration("5m"), Some(Duration::from_secs(300)));
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        for bad in ["", "s", "5", "5x", " 5m", "5.5m", "+5m", "é"] {
            assert_eq!(parse_duration(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn min_remaining_must_be_from_0_to_1() {
        assert_eq!(
            invalid_key(&with("\n[policy]\nmin_remaining = 1.5")),
            "policy.min_remaining"
        );
        assert_eq!(
            invalid_key(&with("\n[policy]\nmin_remaining = -0.1")),
            "policy.min_remaining"
        );
        assert_eq!(
            parse(&with("\n[policy]\nmin_remaining = 1.0"), false)
                .unwrap()
                .policy
                .min_remaining,
            1.0
        );
    }

    #[test]
    fn routing_defaults_to_order_and_reads_the_other_modes() {
        for (text, expected) in [
            (with(""), Routing::Order),
            (with("\n[policy]\nrouting = \"order\""), Routing::Order),
            (with("\n[policy]\nrouting = \"smart\""), Routing::Smart),
            (with("\n[policy]\nrouting = \"pace\""), Routing::Pace),
        ] {
            assert_eq!(
                parse(&text, false).unwrap().policy.routing,
                expected,
                "{text}"
            );
        }
    }

    #[test]
    fn an_unknown_routing_mode_is_refused_with_a_clear_message() {
        let error = parse(&with("\n[policy]\nrouting = \"fastest\""), false).unwrap_err();

        assert_eq!(
            error.to_string(),
            "policy.routing: use order, smart or pace"
        );
    }

    #[test]
    fn to_toml_writes_routing_only_when_it_is_not_order() {
        let config = parse(EXAMPLE, false).unwrap();
        assert!(!to_toml(&config).contains("routing"));

        for mode in [Routing::Smart, Routing::Pace] {
            let mut changed = config.clone();
            changed.policy.routing = mode;
            let text = to_toml(&changed);

            assert!(
                text.contains(&format!("routing = \"{}\"", mode.name())),
                "{text}"
            );
            assert_eq!(parse(&text, false).unwrap(), changed);
        }
    }

    #[test]
    fn a_lane_name_must_be_safe() {
        let text = with("\n[lanes.Deep]\nharness = \"codex\"\nmodel = \"m\"");

        assert_eq!(invalid_key(&text), "lanes.Deep");
    }

    #[test]
    fn an_unknown_harness_is_rejected() {
        let text = BASE.replace(r#"harness = "codex""#, r#"harness = "aider""#);

        assert_eq!(invalid_key(&text), "lanes.deepseek.harness");
    }

    #[test]
    fn a_key_on_a_lane_whose_harness_it_does_not_apply_to_is_rejected() {
        assert_eq!(
            invalid_key(&with("effort = \"low\"")),
            "lanes.deepseek.effort"
        );
        assert_eq!(
            invalid_key(&with("ultracode = true")),
            "lanes.deepseek.ultracode"
        );
        assert_eq!(invalid_key(&with("mode = \"off\"")), "lanes.deepseek.mode");
        assert_eq!(
            invalid_key(&with("quota_group = \"g\"")),
            "lanes.deepseek.quota_group"
        );
        assert_eq!(
            invalid_key(&with("accept_vendor_terms_risk = true")),
            "lanes.deepseek.accept_vendor_terms_risk"
        );
        assert_eq!(
            invalid_key(&with("script = \"s.json\"")),
            "lanes.deepseek.script"
        );
        assert_eq!(
            invalid_key(&with(
                "\n[lanes.other]\nharness = \"claude\"\nmodel = \"opus\"\nprovider = \"openai\""
            )),
            "lanes.other.provider"
        );
    }

    #[test]
    fn a_lane_needs_a_model() {
        let text = BASE.replace("model = \"deepseek-flash\"\n", "");

        assert_eq!(invalid_key(&text), "lanes.deepseek.model");
    }

    #[test]
    fn effort_must_be_a_known_level() {
        let bad = BASE.replacen(
            "model = \"sonnet\"",
            "model = \"sonnet\"\neffort = \"extreme\"",
            1,
        );
        assert_eq!(invalid_key(&bad), "lanes.plan.effort");

        let ok = BASE.replacen(
            "model = \"sonnet\"",
            "model = \"sonnet\"\neffort = \"xhigh\"\nultracode = true",
            1,
        );
        let cfg = parse(&ok, false).unwrap();
        assert_eq!(cfg.lanes["plan"].effort, Some(Effort::Xhigh));
        assert!(cfg.lanes["plan"].ultracode);
    }

    const CODEX_OPENAI: &str =
        "\n[lanes.openai]\nharness = \"codex\"\nprovider = \"openai\"\nmodel = \"gpt-6-sol\"\n";

    #[test]
    fn an_openai_codex_lane_reads_and_writes_an_effort() {
        let config = parse(&with(&format!("{CODEX_OPENAI}effort = \"high\"")), false).unwrap();

        assert_eq!(config.lanes["openai"].effort, Some(Effort::High));
        let written = to_toml(&config);
        assert!(written.contains("effort = \"high\""), "{written}");
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    #[test]
    fn a_deepseek_or_provider_less_codex_lane_refuses_an_effort() {
        let deepseek = with("effort = \"high\"");
        let no_provider = BASE.replace(
            "harness = \"codex\"\nmodel = \"deepseek-flash\"",
            "harness = \"codex\"\nmodel = \"deepseek-flash\"\neffort = \"high\"",
        );

        for text in [deepseek, no_provider] {
            assert_eq!(invalid_key(&text), "lanes.deepseek.effort");
            assert!(
                invalid_message(&text).contains("effort applies to OpenAI codex lanes only"),
                "{}",
                invalid_message(&text)
            );
        }
    }

    #[test]
    fn a_claude_lane_without_an_effort_loads_medium_and_writes_it() {
        let config = parse(BASE, false).unwrap();

        assert_eq!(config.lanes["plan"].effort, Some(Effort::Medium));
        let written = to_toml(&config);
        assert!(written.contains("effort = \"medium\""), "{written}");
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    #[test]
    fn an_openai_codex_lane_without_an_effort_loads_none_and_writes_no_effort() {
        let config = parse(&with(CODEX_OPENAI), false).unwrap();

        assert_eq!(config.lanes["openai"].effort, None);
        let written = to_toml(&config);
        let section = written
            .split("[lanes.openai]")
            .nth(1)
            .unwrap()
            .split("\n[")
            .next()
            .unwrap();
        assert!(!section.contains("effort"), "{section}");
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    #[test]
    fn session_models_accept_an_openai_codex_lane_with_an_effort() {
        let models = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"codex\"]\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.codex]\nharness = \"codex\"\nprovider = \"openai\"\n\
             model = \"gpt-6-sol\"\neffort = \"high\"\n",
            false,
        )
        .unwrap();

        assert_eq!(models.lanes["codex"].effort, Some(Effort::High));
    }

    #[test]
    fn an_agy_lane_is_manual_unless_told_otherwise() {
        let config = parse(&with_gemini(""), false).unwrap();

        assert_eq!(config.lanes["gemini"].mode, Mode::Handover);
        assert_eq!(
            invalid_key(&with_gemini("mode = \"auto\"")),
            "lanes.gemini.mode"
        );
    }

    #[test]
    fn direct_agy_needs_the_risk_acknowledgement_and_a_quota_group() {
        let no_ack = with_gemini("mode = \"direct\"\nquota_group = \"Gemini Models\"");
        let no_group = with_gemini("mode = \"direct\"\naccept_vendor_terms_risk = true");
        let both =
            with_gemini("mode = \"direct\"\nquota_group = \"G\"\naccept_vendor_terms_risk = true");

        assert_eq!(
            invalid_key(&no_ack),
            "lanes.gemini.accept_vendor_terms_risk"
        );
        assert_eq!(invalid_key(&no_group), "lanes.gemini.quota_group");
        assert_eq!(
            parse(&both, false).unwrap().lanes["gemini"].mode,
            Mode::Direct
        );
    }

    #[test]
    fn to_toml_writes_the_accepted_vendor_risk_of_a_direct_agy_lane() {
        let text =
            with_gemini("mode = \"direct\"\nquota_group = \"G\"\naccept_vendor_terms_risk = true");
        let config = parse(&text, false).unwrap();
        let written = to_toml(&config);

        assert!(
            written.contains("accept_vendor_terms_risk = true"),
            "{written}"
        );
        let reloaded = parse(&written, false).unwrap();
        assert!(reloaded.lanes["gemini"].accept_vendor_terms_risk);
    }

    #[test]
    fn fake_lanes_need_the_test_switch_and_a_script() {
        let fake = BASE.replace(
            "harness = \"codex\"\nmodel = \"deepseek-flash\"",
            "harness = \"fake\"\nscript = \"s.json\"",
        );
        let no_script = BASE.replace(
            "harness = \"codex\"\nmodel = \"deepseek-flash\"",
            "harness = \"fake\"",
        );

        assert_eq!(invalid_key(&fake), "lanes.deepseek.harness");
        assert_eq!(
            parse(&fake, true).unwrap().lanes["deepseek"].script,
            Some(PathBuf::from("s.json"))
        );
        assert!(
            matches!(parse(&no_script, true), Err(ConfigError::Invalid { key, .. }) if key == "lanes.deepseek.script")
        );
    }

    #[test]
    fn a_fake_lane_may_serve_every_role() {
        let text = r#"
[roles]
planner = ["f"]
reviewer = ["f"]
worker = ["f"]

[lanes.f]
harness = "fake"
script = "s.json"
"#;

        assert!(parse(text, true).is_ok());
    }

    const COMMAND: &str = "\n[lanes.local]\nharness = \"command\"\n\
                           command = [\"llm\", \"-m\", \"qwen-coder\"]\n\
                           probe = [\"llm\", \"--version\"]\n\
                           quota_signs = [\"Rate Limit\", \"429\"]\n\
                           auth_signs = [\"Unauthorized\"]\n\
                           idle_timeout = \"10m\"\n\
                           price = { input = 0.1 }\n";

    /// BASE with the `command` lane `local` in every role chain.
    fn with_command_lane() -> String {
        with(COMMAND).replace(
            "planner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"deepseek\"]",
            "planner = [\"local\"]\nreviewer = [\"local\"]\nworker = [\"local\"]",
        )
    }

    #[test]
    fn a_command_lane_loads_in_every_role_chain() {
        let config = parse(&with_command_lane(), false).unwrap();
        let lane = &config.lanes["local"];

        assert_eq!(lane.harness, HarnessKind::Command);
        assert_eq!(lane.bin, "llm");
        assert_eq!(lane.command, ["llm", "-m", "qwen-coder"]);
        assert_eq!(
            lane.probe,
            Some(vec!["llm".to_string(), "--version".to_string()])
        );
        assert_eq!(lane.quota_signs, ["rate limit", "429"]);
        assert_eq!(lane.auth_signs, ["unauthorized"]);
        assert_eq!(lane.idle_timeout, Some(Duration::from_secs(600)));
        assert_eq!(lane.model, None);
        assert_eq!(lane.price.unwrap().input, Some(0.1));
        assert_eq!(config.roles.planner, ["local"]);
        assert_eq!(config.roles.reviewer, ["local"]);
        assert_eq!(config.roles.worker, ["local"]);
    }

    #[test]
    fn a_command_lane_needs_a_non_empty_command_and_probe() {
        let no_command = with("\n[lanes.local]\nharness = \"command\"");
        let empty = with("\n[lanes.local]\nharness = \"command\"\ncommand = []");
        let blank = with("\n[lanes.local]\nharness = \"command\"\ncommand = [\"  \"]");
        let empty_probe =
            with("\n[lanes.local]\nharness = \"command\"\ncommand = [\"llm\"]\nprobe = []");

        assert_eq!(invalid_key(&no_command), "lanes.local.command");
        assert_eq!(invalid_key(&empty), "lanes.local.command");
        assert_eq!(invalid_key(&blank), "lanes.local.command");
        assert_eq!(invalid_key(&empty_probe), "lanes.local.probe");
    }

    #[test]
    fn a_command_lane_refuses_the_keys_of_the_known_harnesses() {
        for key in [
            "bin = \"llm\"",
            "model = \"m\"",
            "base_url = \"http://127.0.0.1:3425\"",
            "account = \"work\"",
            "provider = \"openai\"",
            "effort = \"low\"",
            "mode = \"off\"",
            "accept_vendor_terms_risk = true",
        ] {
            let text = with(&format!(
                "\n[lanes.local]\nharness = \"command\"\ncommand = [\"llm\"]\n{key}"
            ));

            assert!(
                invalid_key(&text).starts_with("lanes.local."),
                "{key}: {}",
                invalid_key(&text)
            );
        }
    }

    #[test]
    fn command_only_settings_are_refused_on_other_harnesses() {
        for (key, invalid) in [
            ("command = [\"llm\"]", "lanes.deepseek.command"),
            ("probe = [\"llm\", \"--version\"]", "lanes.deepseek.probe"),
            ("quota_signs = [\"quota\"]", "lanes.deepseek.quota_signs"),
            ("auth_signs = [\"auth\"]", "lanes.deepseek.auth_signs"),
        ] {
            assert_eq!(invalid_key(&with(key)), invalid, "{key}");
        }
    }

    #[test]
    fn any_harness_lane_can_set_its_own_idle_timeout() {
        let text = with("").replace(
            "model = \"deepseek-flash\"",
            "model = \"deepseek-flash\"\nidle_timeout = \"15m\"",
        );

        let config = parse(&text, false).unwrap();

        assert_eq!(
            config.lanes["deepseek"].idle_timeout,
            Some(Duration::from_secs(900))
        );
        let written = to_toml(&config);
        assert!(written.contains("idle_timeout = \"15m\""), "{written}");
        let back = parse(&written, false).unwrap();
        assert_eq!(
            back.lanes["deepseek"].idle_timeout,
            Some(Duration::from_secs(900))
        );
        // A lane without one leaves the global limit in force.
        let plain = parse(&with(""), false).unwrap();
        assert_eq!(plain.lanes["deepseek"].idle_timeout, None);
    }

    #[test]
    fn command_signs_are_lowercased_and_an_empty_one_is_refused() {
        let config = parse(&with_command_lane(), false).unwrap();
        assert_eq!(config.lanes["local"].quota_signs, ["rate limit", "429"]);

        for key in ["quota_signs", "auth_signs"] {
            for sign in ["\"\"", "\"   \""] {
                let text = with(&format!(
                    "\n[lanes.local]\nharness = \"command\"\ncommand = [\"llm\"]\n{key} = [{sign}]"
                ));

                assert_eq!(invalid_key(&text), format!("lanes.local.{key}"), "{sign}");
            }
        }
    }

    #[test]
    fn a_command_lanes_idle_timeout_needs_a_duration_of_at_least_one_second() {
        for bad in ["\"0s\"", "\"10\""] {
            let text = with(&format!(
                "\n[lanes.local]\nharness = \"command\"\ncommand = [\"llm\"]\nidle_timeout = {bad}"
            ));

            assert_eq!(invalid_key(&text), "lanes.local.idle_timeout", "{bad}");
        }
    }

    #[test]
    fn to_toml_keeps_a_command_lane_without_a_bin() {
        let config = parse(&with_command_lane(), false).unwrap();

        let text = to_toml(&config);

        assert!(text.contains("command = ["), "{text}");
        for word in ["\"llm\"", "\"-m\"", "\"qwen-coder\""] {
            assert!(text.contains(word), "{text}");
        }
        assert!(text.contains("probe = ["), "{text}");
        assert!(text.contains("\"--version\""), "{text}");
        assert!(text.contains("quota_signs = ["), "{text}");
        for sign in ["\"rate limit\"", "\"429\""] {
            assert!(text.contains(sign), "{text}");
        }
        assert!(text.contains("auth_signs = ["), "{text}");
        assert!(text.contains("\"unauthorized\""), "{text}");
        assert!(text.contains("idle_timeout = \"10m\""), "{text}");
        assert!(!text.contains("bin ="), "{text}");
        assert_eq!(parse(&text, false).unwrap(), config);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        save(&path, &config).unwrap();
        assert_eq!(load(&path, false).unwrap(), config);
    }

    #[test]
    fn planner_and_reviewer_accept_automatic_chains_and_reject_manual_or_off() {
        let empty = BASE.replace(r#"planner = ["plan"]"#, "planner = []");
        let dup = BASE.replace(r#"planner = ["plan"]"#, r#"planner = ["plan", "plan"]"#);
        let two = BASE.replace(r#"planner = ["plan"]"#, r#"planner = ["plan", "review"]"#);
        let unknown = BASE.replace(r#"reviewer = ["review"]"#, r#"reviewer = ["nobody"]"#);
        let worker_as_reviewer =
            BASE.replace(r#"reviewer = ["review"]"#, r#"reviewer = ["deepseek"]"#);
        let manual_planner =
            with_gemini("").replace(r#"planner = ["plan"]"#, r#"planner = ["gemini"]"#);
        let off_reviewer = with_gemini("mode = \"off\"")
            .replace(r#"reviewer = ["review"]"#, r#"reviewer = ["gemini"]"#);
        let direct_agy_planner =
            with_gemini("mode = \"direct\"\nquota_group = \"G\"\naccept_vendor_terms_risk = true")
                .replace(r#"planner = ["plan"]"#, r#"planner = ["gemini"]"#);

        assert_eq!(invalid_key(&empty), "roles.planner");
        assert_eq!(invalid_key(&dup), "roles.planner");
        assert_eq!(
            parse(&two, false).unwrap().roles.planner,
            ["plan", "review"]
        );
        assert_eq!(invalid_key(&unknown), "roles.reviewer");
        assert_eq!(
            parse(&worker_as_reviewer, false).unwrap().roles.reviewer,
            ["deepseek"]
        );
        assert_eq!(invalid_key(&manual_planner), "roles.planner");
        assert_eq!(invalid_key(&off_reviewer), "roles.reviewer");
        assert_eq!(
            parse(&direct_agy_planner, false).unwrap().roles.planner,
            ["gemini"]
        );
    }

    #[test]
    fn the_worker_chain_accepts_any_distinct_lanes_with_one_not_off() {
        let empty = BASE.replace(r#"worker = ["deepseek"]"#, "worker = []");
        let twice = BASE.replace(
            r#"worker = ["deepseek"]"#,
            r#"worker = ["deepseek", "deepseek"]"#,
        );
        let claude = BASE.replace(r#"worker = ["deepseek"]"#, r#"worker = ["plan"]"#);
        let all_off = with_gemini("mode = \"off\"").replace(
            r#"worker = ["deepseek", "gemini"]"#,
            r#"worker = ["gemini"]"#,
        );

        for text in [empty, twice, all_off] {
            assert_eq!(invalid_key(&text), "roles.worker");
        }
        assert_eq!(parse(&claude, false).unwrap().roles.worker, ["plan"]);
    }

    #[test]
    fn codex_provider_defaults_to_deepseek_and_accepts_openai() {
        let openai =
            with("\n[lanes.gpt]\nharness = \"codex\"\nprovider = \"openai\"\nmodel = \"gpt-5.4\"")
                .replace(
                    r#"worker = ["deepseek"]"#,
                    r#"worker = ["deepseek", "gpt"]"#,
                );
        let bad = with("provider = \"anthropic\"");

        let config = parse(&openai, false).unwrap();

        assert_eq!(
            config.lanes["deepseek"].provider,
            Some(CodexProvider::Deepseek)
        );
        assert_eq!(config.lanes["gpt"].provider, Some(CodexProvider::Openai));
        assert_eq!(invalid_key(&bad), "lanes.deepseek.provider");
    }

    #[test]
    fn worktree_commands_are_read_and_written_only_when_set() {
        let none = parse(&with(""), false).unwrap();
        assert_eq!(none.worktree, WorktreeSettings::default());
        assert!(!to_toml(&none).contains("[worktree]"));

        for (lines, on_create, on_finish) in [
            (
                "on_create = \"pnpm install\"\non_finish = \"cargo clean\"\n",
                Some("pnpm install"),
                Some("cargo clean"),
            ),
            ("on_finish = \"cargo clean\"\n", None, Some("cargo clean")),
        ] {
            let config = parse(&with(&format!("\n[worktree]\n{lines}")), false).unwrap();

            assert_eq!(config.worktree.on_create.as_deref(), on_create);
            assert_eq!(config.worktree.on_finish.as_deref(), on_finish);
            let written = to_toml(&config);
            assert!(
                written.contains(&format!("[worktree]\n{lines}")),
                "{written}"
            );
            assert_eq!(parse(&written, false).unwrap(), config);
        }
    }

    #[test]
    fn an_empty_or_unknown_worktree_command_is_a_configuration_error() {
        for key in ["on_create", "on_finish"] {
            let text = with(&format!("\n[worktree]\n{key} = \" \""));

            assert_eq!(invalid_key(&text), format!("worktree.{key}"));
        }
        assert!(parse(&with("\n[worktree]\nafter = \"x\""), false).is_err());
    }

    #[test]
    fn an_empty_check_is_a_configuration_error() {
        for command in ["", "   ", "\t\n"] {
            let error = parse(&with(&format!("\n[run]\ncheck = {command:?}")), false).unwrap_err();

            assert!(error.to_string().starts_with("run.check:"), "{error}");
        }
    }

    fn claude_account(account: &str) -> String {
        BASE.replacen(
            "model = \"sonnet\"",
            &format!("model = \"sonnet\"\naccount = \"{account}\""),
            1,
        )
    }

    fn codex_openai_account(account: &str) -> String {
        BASE.replace(
            "harness = \"codex\"\nmodel = \"deepseek-flash\"",
            &format!(
                "harness = \"codex\"\nprovider = \"openai\"\nmodel = \"gpt-5.4\"\naccount = \"{account}\""
            ),
        )
    }

    #[test]
    fn an_account_parses_on_claude_opencode_and_openai_codex() {
        let claude = parse(&claude_account("work"), false).unwrap();
        let opencode = parse(
            &with("\n[lanes.flash]\nharness = \"opencode\"\nmodel = \"m\"\naccount = \"home\""),
            false,
        )
        .unwrap();
        let codex = parse(&codex_openai_account("team-2"), false).unwrap();

        assert_eq!(claude.lanes["plan"].account.as_deref(), Some("work"));
        assert_eq!(opencode.lanes["flash"].account.as_deref(), Some("home"));
        assert_eq!(codex.lanes["deepseek"].account.as_deref(), Some("team-2"));
        assert_eq!(parse(BASE, false).unwrap().lanes["plan"].account, None);
    }

    #[test]
    fn an_account_name_is_lowercase_letters_digits_and_dash() {
        for bad in ["Work", "a_b", "", "with space", &"a".repeat(33)] {
            assert_eq!(
                invalid_key(&claude_account(bad)),
                "lanes.plan.account",
                "{bad:?}"
            );
        }
        assert!(parse(&claude_account(&"a".repeat(32)), false).is_ok());
        assert!(parse(&claude_account("home-2"), false).is_ok());
    }

    #[test]
    fn an_account_is_refused_on_other_harnesses_and_codex_providers() {
        assert_eq!(
            invalid_key(&with("account = \"work\"")),
            "lanes.deepseek.account"
        );
        let gateway = codex_gateway(Some("gateway"), Some("http://127.0.0.1:3425")).replace(
            "model = \"deepseek-flash\"",
            "model = \"deepseek-flash\"\naccount = \"work\"",
        );
        assert_eq!(invalid_key(&gateway), "lanes.deepseek.account");
        assert_eq!(
            invalid_key(&with_gemini("account = \"work\"")),
            "lanes.gemini.account"
        );
        assert_eq!(
            invalid_key(&with_pi("account = \"work\"")),
            "lanes.m365.account"
        );
        let fake = BASE.replace(
            "harness = \"codex\"\nmodel = \"deepseek-flash\"",
            "harness = \"fake\"\nscript = \"s.json\"\naccount = \"work\"",
        );
        let error = parse(&fake, true).unwrap_err();
        assert_eq!(
            match error {
                ConfigError::Invalid { key, .. } => key,
                other => panic!("expected an invalid key, got {other:?}"),
            },
            "lanes.deepseek.account"
        );
    }

    #[test]
    fn an_account_cannot_go_with_base_url() {
        let claude = BASE.replacen(
            "model = \"sonnet\"",
            "model = \"sonnet\"\naccount = \"work\"\nbase_url = \"http://127.0.0.1:3425\"",
            1,
        );
        let opencode = with(
            "\n[lanes.flash]\nharness = \"opencode\"\nmodel = \"m\"\naccount = \"work\"\n\
             base_url = \"http://127.0.0.1:3425/v1\"",
        );

        assert_eq!(invalid_key(&claude), "lanes.plan.account");
        assert!(
            parse(&claude, false)
                .unwrap_err()
                .to_string()
                .contains("cannot go with base_url")
        );
        assert_eq!(invalid_key(&opencode), "lanes.flash.account");
    }

    #[test]
    fn to_toml_writes_an_account_and_load_keeps_it() {
        let config = parse(&claude_account("work"), false).unwrap();

        let text = to_toml(&config);

        assert!(text.contains("account = \"work\""), "{text}");
        assert_eq!(parse(&text, false).unwrap(), config);
    }

    #[test]
    fn the_account_folder_lives_under_the_data_home() {
        assert_eq!(
            account_home(Path::new("/data"), HarnessKind::Claude, "work"),
            PathBuf::from("/data/onerig/accounts/claude/work")
        );
        assert_eq!(
            account_home(Path::new("/data"), HarnessKind::Codex, "home-2"),
            PathBuf::from("/data/onerig/accounts/codex/home-2")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_created_account_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = account_home(dir.path(), HarnessKind::OpenCode, "work");

        create_private_dir(&home).unwrap();

        assert!(home.is_dir());
        assert_eq!(
            std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn to_toml_and_save_round_trip_every_harness_cleanly() {
        let mut config = parse(EXAMPLE, false).unwrap();
        config.run.idle_timeout = Duration::from_secs(3600);
        config.run.job_timeout = Duration::from_secs(61);
        config.run.check = Some("cargo test".into());
        let openai_lane = Lane {
            harness: HarnessKind::Codex,
            bin: "/usr/local/bin/codex".into(),
            provider: Some(CodexProvider::Openai),
            model: Some("gpt-5.4".into()),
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
        };
        config.lanes.insert("openai".into(), openai_lane);
        config.roles.worker.push("openai".into());
        let opencode_lane = Lane {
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
            idle_timeout: None,
            price: None,
            budget: None,
        };
        config.lanes.insert("opencode".into(), opencode_lane);
        config.roles.worker.push("opencode".into());
        let copilot_lane = Lane {
            harness: HarnessKind::Copilot,
            bin: "copilot".into(),
            provider: None,
            model: Some("auto".into()),
            base_url: None,
            account: None,
            effort: Some(Effort::High),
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
        config.lanes.insert("copilot".into(), copilot_lane);
        config.roles.worker.push("copilot".into());
        let command_lane = Lane {
            harness: HarnessKind::Command,
            bin: "/opt/llm".into(),
            provider: None,
            model: None,
            base_url: None,
            account: None,
            effort: None,
            ultracode: false,
            mode: Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: false,
            script: None,
            command: vec!["/opt/llm".into(), "--fast".into()],
            probe: Some(vec!["/opt/llm".into(), "--version".into()]),
            quota_signs: vec!["rate limit".into()],
            auth_signs: vec!["unauthorized".into()],
            idle_timeout: Some(Duration::from_secs(600)),
            price: Some(Price {
                input: Some(0.1),
                output: Some(0.2),
                cache_read: None,
                cache_write: None,
            }),
            budget: None,
        };
        config.lanes.insert("local".into(), command_lane);
        config.roles.worker.push("local".into());

        config.lanes.get_mut("plan").unwrap().effort = Some(Effort::Xhigh);
        config.lanes.get_mut("plan").unwrap().ultracode = true;
        config.lanes.get_mut("review").unwrap().effort = Some(Effort::Max);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");
        save(&path, &config).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("ultracode = true"));
        assert!(text.contains("idle_timeout = \"1h\""));
        assert!(text.contains("job_timeout = \"61s\""));
        assert!(text.contains("check = \"cargo test\""));
        assert!(!text.contains("bin = \"codex\""));
        let reloaded = load(&path, false).unwrap();

        assert_eq!(reloaded, config);
        assert_eq!(format_duration(Duration::from_secs(3601)), "3601s");
        assert_eq!(format_duration(Duration::from_secs(60)), "1m");
    }

    #[test]
    fn max_cost_usd_loads_saves_and_needs_a_positive_finite_amount() {
        let config = parse(&with("\n[run]\nmax_cost_usd = 5.0"), false).unwrap();
        assert_eq!(config.run.max_cost_usd, Some(5.0));
        let saved = to_toml(&config);
        assert!(saved.contains("max_cost_usd = 5.0"), "{saved}");
        assert_eq!(parse(&saved, false).unwrap(), config);

        for bad in ["0.0", "-1.0", "inf"] {
            assert_eq!(
                invalid_key(&with(&format!("\n[run]\nmax_cost_usd = {bad}"))),
                "run.max_cost_usd"
            );
        }
    }

    #[test]
    fn a_lane_price_loads_and_saves_in_usd_per_million_tokens() {
        let text = with("\nprice = { input = 0.27, output = 1.10, cache_read = 0.07 }");
        let config = parse(&text, false).unwrap();
        let price = config.lanes["deepseek"].price.unwrap();

        assert_eq!(
            price,
            Price {
                input: Some(0.27),
                output: Some(1.10),
                cache_read: Some(0.07),
                cache_write: None,
            }
        );
        let saved = to_toml(&config);
        assert!(saved.contains("price"), "{saved}");
        assert_eq!(parse(&saved, false).unwrap(), config);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        save(&path, &config).unwrap();
        assert_eq!(
            load(&path, false).unwrap().lanes["deepseek"].price,
            config.lanes["deepseek"].price
        );
    }

    #[test]
    fn a_lane_budget_loads_and_saves() {
        for (text, shown) in [
            ("{ usd = 5, per = \"day\" }", "$5.00 a day"),
            ("{ usd = 0.5, per = \"month\" }", "$0.50 a month"),
            (
                "{ tokens = 2000000, per = \"week\" }",
                "2.00M tokens a week",
            ),
        ] {
            let config = parse(&with(&format!("\nbudget = {text}")), false).unwrap();

            assert_eq!(config.lanes["deepseek"].budget.unwrap().text(), shown);
            assert_eq!(parse(&to_toml(&config), false).unwrap(), config);
        }
    }

    #[test]
    fn a_budget_needs_one_limit_above_zero_and_a_harness_that_reports_usage() {
        for text in [
            "{ per = \"day\" }",
            "{ usd = 5, tokens = 10, per = \"day\" }",
            "{ usd = 0, per = \"day\" }",
            "{ usd = -1, per = \"day\" }",
            "{ usd = nan, per = \"day\" }",
            "{ tokens = 0, per = \"day\" }",
        ] {
            assert_eq!(
                invalid_key(&with(&format!("\nbudget = {text}"))),
                "lanes.deepseek.budget",
                "{text}"
            );
        }
        assert!(parse(&with("\nbudget = { usd = 5 }"), false).is_err());
        assert!(parse(&with("\nbudget = { usd = 5, per = \"hour\" }"), false).is_err());
        assert_eq!(
            invalid_key(&with(
                "\n[lanes.c]\nharness = \"command\"\ncommand = [\"llm\"]\n\
                 budget = { tokens = 5, per = \"day\" }"
            )),
            "lanes.c.budget"
        );
    }

    #[test]
    fn a_price_needs_at_least_one_finite_non_negative_rate() {
        assert_eq!(invalid_key(&with("\nprice = {}")), "lanes.deepseek.price");
        assert_eq!(
            invalid_key(&with("\nprice = { input = -0.1 }")),
            "lanes.deepseek.price.input"
        );
        assert_eq!(
            invalid_key(&with("\nprice = { output = inf }")),
            "lanes.deepseek.price.output"
        );
        assert_eq!(
            invalid_key(&with("\nprice = { cache_read = nan }")),
            "lanes.deepseek.price.cache_read"
        );
    }

    #[test]
    fn a_lane_price_multiplies_each_kind_of_token() {
        let usage = Usage {
            input: 1_000_000,
            output: 500_000,
            cache_read: 2_000_000,
            cache_write: 0,
            cost_micros: None,
        };
        let price = Price {
            input: Some(2.0),
            output: Some(4.0),
            cache_read: Some(0.5),
            cache_write: None,
        };

        assert_eq!(cost_micros(&usage, &price), 5_000_000);
    }

    #[test]
    fn a_job_cost_is_unknown_without_usage_or_with_all_zero_usage() {
        let price = Price {
            input: Some(1.0),
            output: None,
            cache_read: None,
            cache_write: None,
        };

        assert_eq!(job_cost(None, None), None);
        assert_eq!(job_cost(None, Some(&price)), None);
        assert_eq!(job_cost(Some(&Usage::default()), None), None);
        assert_eq!(job_cost(Some(&Usage::default()), Some(&price)), None);
    }

    #[test]
    fn a_lane_price_wins_over_a_reported_cost() {
        let usage = Usage {
            input: 1_000,
            output: 2_000,
            cache_read: 0,
            cache_write: 0,
            cost_micros: Some(999),
        };
        let price = Price {
            input: Some(1.0),
            output: Some(2.0),
            cache_read: None,
            cache_write: None,
        };

        assert_eq!(job_cost(Some(&usage), Some(&price)), Some(5_000));
    }

    #[test]
    fn a_harness_cost_is_used_when_the_lane_has_no_price() {
        let reported = Usage {
            input: 10,
            output: 20,
            cache_read: 0,
            cache_write: 0,
            cost_micros: Some(42),
        };
        let unpriced = Usage {
            cost_micros: None,
            ..reported
        };

        assert_eq!(job_cost(Some(&reported), None), Some(42));
        assert_eq!(job_cost(Some(&unpriced), None), None);
    }

    #[test]
    fn the_error_message_names_the_key_and_the_fix() {
        let error = parse(&with("\n[run]\nmax_attempts = 0"), false).unwrap_err();

        assert_eq!(
            error.to_string(),
            "run.max_attempts: use a number from 1 to 20"
        );
    }

    #[test]
    fn load_reports_a_missing_file_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        assert_eq!(load(&path, false), Err(ConfigError::Missing(path.clone())));
        std::fs::write(&path, BASE).unwrap();
        assert!(load(&path, false).is_ok());
    }

    #[test]
    fn the_default_path_prefers_xdg_and_falls_back_to_home() {
        assert_eq!(
            default_path(Some("/x"), Some("/h")),
            Some(PathBuf::from("/x/onerig/config.toml"))
        );
        assert_eq!(
            default_path(Some(""), Some("/h")),
            Some(PathBuf::from("/h/.config/onerig/config.toml"))
        );
        assert_eq!(
            default_path(None, Some("/h")),
            Some(PathBuf::from("/h/.config/onerig/config.toml"))
        );
        assert_eq!(default_path(None, None), None);
    }

    #[test]
    fn a_pi_lane_parses_with_its_base_url_and_default_bin() {
        let config = parse(&with_pi(""), false).unwrap();
        let lane = &config.lanes["m365"];

        assert_eq!(lane.harness, HarnessKind::Pi);
        assert_eq!(lane.bin, "pi");
        assert_eq!(lane.base_url.as_deref(), Some("http://127.0.0.1:4143/v1"));
        assert!(lane.accept_vendor_terms_risk);
        assert_eq!(config.roles.worker, ["deepseek", "m365"]);
    }

    #[test]
    fn a_pi_lane_needs_a_base_url_starting_with_http_or_https() {
        let missing = with_pi("").replace("base_url = \"http://127.0.0.1:4143/v1\"\n", "");
        let ftp = with_pi("").replace("http://127.0.0.1:4143/v1", "ftp://127.0.0.1:4143/v1");

        assert_eq!(invalid_key(&missing), "lanes.m365.base_url");
        assert_eq!(invalid_key(&ftp), "lanes.m365.base_url");
    }

    #[test]
    fn a_pi_lane_needs_the_vendor_terms_risk_acknowledgement() {
        let missing = with_pi("").replace("accept_vendor_terms_risk = true\n", "");
        let error = parse(&missing, false).unwrap_err();

        assert_eq!(
            match &error {
                ConfigError::Invalid { key, .. } => key.clone(),
                other => panic!("expected an invalid key, got {other:?}"),
            },
            "lanes.m365.accept_vendor_terms_risk"
        );
        assert!(
            error
                .to_string()
                .contains("work account Microsoft 365 Copilot")
        );
    }

    const HERMES: &str = "\n[lanes.h]\nharness = \"hermes\"\nmodel = \"deepseek-v4-flash\"\n";

    /// BASE with a hermes worker lane named `h`; `extra` lands in its table.
    fn with_hermes(extra: &str) -> String {
        with(&format!("{HERMES}{extra}"))
            .replace(r#"worker = ["deepseek"]"#, r#"worker = ["deepseek", "h"]"#)
    }

    fn invalid_message(text: &str) -> String {
        match parse(text, false) {
            Err(error @ ConfigError::Invalid { .. }) => error.to_string(),
            other => panic!("expected an invalid key, got {other:?}"),
        }
    }

    #[test]
    fn a_hermes_lane_parses_as_a_worker_with_its_default_or_own_bin() {
        let config = parse(&with_hermes(""), false).unwrap();
        let lane = &config.lanes["h"];

        assert_eq!(lane.harness, HarnessKind::Hermes);
        assert_eq!(lane.harness.name(), "hermes");
        assert_eq!(lane.bin, "hermes");
        assert_eq!(lane.model.as_deref(), Some("deepseek-v4-flash"));
        assert_eq!(config.roles.worker, ["deepseek", "h"]);

        let own = parse(&with_hermes("bin = \"/opt/hermes/bin/hermes\""), false).unwrap();
        assert_eq!(own.lanes["h"].bin, "/opt/hermes/bin/hermes");
    }

    #[test]
    fn a_hermes_lane_needs_a_model() {
        let text = with_hermes("").replace("model = \"deepseek-v4-flash\"\n", "");

        assert_eq!(invalid_key(&text), "lanes.h.model");
    }

    #[test]
    fn only_bin_model_and_price_apply_to_a_hermes_lane() {
        for extra in [
            "provider = \"deepseek\"",
            "base_url = \"http://127.0.0.1:3425\"",
            "account = \"work\"",
            "effort = \"high\"",
            "ultracode = true",
            "mode = \"direct\"",
            "quota_group = \"g\"",
            "accept_vendor_terms_risk = true",
            "command = [\"hermes\"]",
        ] {
            let key = extra.split(' ').next().unwrap();
            let text = with_hermes(extra);

            assert_eq!(invalid_key(&text), format!("lanes.h.{key}"), "{extra}");
            assert!(
                invalid_message(&text).contains("does not apply to a hermes lane"),
                "{extra}"
            );
        }
        let priced = parse(&with_hermes("price = { input = 0.2 }"), false).unwrap();
        assert!(priced.lanes["h"].price.is_some());
    }

    #[test]
    fn a_hermes_lane_may_only_be_a_worker() {
        for role in ["planner", "reviewer"] {
            let current = if role == "planner" {
                r#"planner = ["plan"]"#
            } else {
                r#"reviewer = ["review"]"#
            };
            let text = with_hermes("").replace(current, &format!("{role} = [\"h\"]"));

            assert_eq!(invalid_key(&text), format!("roles.{role}"));
            assert!(
                invalid_message(&text)
                    .contains("lane h is a hermes lane; hermes lanes may only be in roles.worker"),
                "{role}"
            );
        }
    }

    #[test]
    fn the_unknown_harness_message_lists_hermes() {
        let text = with("").replace("harness = \"codex\"", "harness = \"hermez\"");

        assert!(invalid_message(&text).contains(
            "use claude, agy, codex, opencode, pi, hermes, copilot, freehand, cline, goose or command"
        ));
    }

    #[test]
    fn a_save_keeps_every_key_a_lane_may_set() {
        let gateway = "base_url = \"http://127.0.0.1:1/v1\"\n";
        for (harness, keys) in [
            (
                "claude",
                "bin = \"/b\"\nmodel = \"m\"\neffort = \"high\"\nultracode = false\naccount = \"a\"\n",
            ),
            (
                "codex",
                "bin = \"/b\"\nprovider = \"openai\"\nmodel = \"m\"\neffort = \"high\"\naccount = \"a\"\n",
            ),
            (
                "opencode",
                "bin = \"/b\"\nmodel = \"p/m\"\naccount = \"a\"\n",
            ),
            ("opencode", &format!("model = \"m\"\n{gateway}")),
            (
                "pi",
                &format!("bin = \"/b\"\nmodel = \"m\"\naccept_vendor_terms_risk = true\n{gateway}"),
            ),
            ("hermes", "bin = \"/b\"\nmodel = \"m\"\n"),
            (
                "copilot",
                "bin = \"/b\"\nmodel = \"m\"\neffort = \"high\"\n",
            ),
            (
                "freehand",
                "bin = \"/b\"\nmodel = \"m\"\neffort = \"high\"\naccount = \"a\"\n",
            ),
            ("freehand", &format!("model = \"m\"\n{gateway}")),
            (
                "cline",
                "bin = \"/b\"\nmodel = \"p/m\"\neffort = \"high\"\naccount = \"a\"\n",
            ),
            (
                "goose",
                "bin = \"/b\"\nmodel = \"p/m\"\neffort = \"max\"\naccount = \"a\"\n",
            ),
        ] {
            let text = with(&format!(
                "\n[lanes.x]\nharness = \"{harness}\"\n{keys}idle_timeout = \"20m\"\n"
            ))
            .replace(r#"worker = ["deepseek"]"#, r#"worker = ["deepseek", "x"]"#);
            let config = parse(&text, false).unwrap_or_else(|e| panic!("{harness}: {e}"));

            let saved =
                parse(&to_toml(&config), false).unwrap_or_else(|e| panic!("{harness}: {e}"));

            assert_eq!(saved.lanes["x"], config.lanes["x"], "{harness}: {keys}");
        }
    }

    /// BASE with a worker lane named `x` on a harness whose model names its
    /// provider (cline or goose); `extra` lands in its table.
    fn with_provider_lane(harness: &str, extra: &str) -> String {
        with(&format!(
            "\n[lanes.x]\nharness = \"{harness}\"\nmodel = \"openrouter/google/gemini-3-pro\"\n{extra}"
        ))
        .replace(r#"worker = ["deepseek"]"#, r#"worker = ["deepseek", "x"]"#)
    }

    #[test]
    fn cline_and_goose_lanes_parse_as_workers_and_survive_a_save() {
        for (harness, kind, effort) in [
            ("cline", HarnessKind::Cline, Effort::Xhigh),
            ("goose", HarnessKind::Goose, Effort::Max),
        ] {
            let text = with_provider_lane(
                harness,
                &format!(
                    "effort = \"{}\"\naccount = \"work\"\nprice = {{ input = 0.2 }}\n",
                    effort.as_str()
                ),
            );
            let config = parse(&text, false).unwrap();
            let lane = &config.lanes["x"];

            assert_eq!(lane.harness, kind);
            assert_eq!(lane.bin, harness);
            assert_eq!(
                lane.model.as_deref(),
                Some("openrouter/google/gemini-3-pro")
            );
            assert_eq!(lane.effort, Some(effort));
            assert_eq!(lane.account.as_deref(), Some("work"));
            assert!(lane.price.is_some());
            assert_eq!(config.roles.worker, ["deepseek", "x"]);
            assert_eq!(&parse(&to_toml(&config), false).unwrap().lanes["x"], lane);
        }
    }

    #[test]
    fn cline_and_goose_models_name_their_provider() {
        for (harness, owner) in [("cline", "Cline's"), ("goose", "goose's")] {
            for model in ["gemini-3-pro", "/gemini-3-pro", "openrouter/"] {
                let text = with_provider_lane(harness, "")
                    .replace("openrouter/google/gemini-3-pro", model);

                assert_eq!(invalid_key(&text), "lanes.x.model", "{harness}: {model}");
                assert!(
                    invalid_message(&text)
                        .contains(&format!("{owner} provider, a slash and the model")),
                    "{harness}: {model}"
                );
            }
        }
    }

    #[test]
    fn a_cline_effort_stops_at_xhigh() {
        let text = with_provider_lane("cline", "effort = \"max\"");

        assert_eq!(invalid_key(&text), "lanes.x.effort");
        assert!(invalid_message(&text).contains("low, medium, high or xhigh"));
    }

    #[test]
    fn cline_and_goose_lanes_refuse_the_other_harnesses_keys() {
        for harness in ["cline", "goose"] {
            for extra in [
                "provider = \"openai\"",
                "base_url = \"http://127.0.0.1:1/v1\"",
                "ultracode = true",
                "mode = \"direct\"",
                "quota_group = \"g\"",
                "accept_vendor_terms_risk = true",
                "command = [\"x\"]",
            ] {
                let key = extra.split(' ').next().unwrap();
                let text = with_provider_lane(harness, extra);

                assert_eq!(invalid_key(&text), format!("lanes.x.{key}"), "{extra}");
                assert!(
                    invalid_message(&text).contains(&format!("does not apply to a {harness} lane")),
                    "{extra}"
                );
            }
        }
    }

    #[test]
    fn cline_and_goose_lanes_may_only_be_workers_and_not_in_models_toml() {
        for harness in ["cline", "goose"] {
            for (role, current) in [
                ("planner", r#"planner = ["plan"]"#),
                ("reviewer", r#"reviewer = ["review"]"#),
            ] {
                let text =
                    with_provider_lane(harness, "").replace(current, &format!("{role} = [\"x\"]"));

                assert_eq!(invalid_key(&text), format!("roles.{role}"));
                assert!(
                    invalid_message(&text).contains(&format!(
                        "lane x is a {harness} lane; {harness} lanes may only be in roles.worker"
                    )),
                    "{role}"
                );
            }

            let base = parse(EXAMPLE, false).unwrap();
            let models = parse_session_models(
                &format!(
                    "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"x\"]\n\
                     [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\n\
                     [lanes.x]\nharness = \"{harness}\"\nmodel = \"p/m\"\n"
                ),
                false,
            )
            .unwrap();
            let error = validate_session_models(&models, &base)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(&format!("models.toml may not use a {harness} lane")),
                "{error}"
            );
        }
    }

    const FREEHAND: &str = "\n[lanes.fh]\nharness = \"freehand\"\nmodel = \"gpt-5-codex\"\n";

    /// BASE with a freehand worker lane named `fh`; `extra` lands in its table.
    fn with_freehand(extra: &str) -> String {
        with(&format!("{FREEHAND}{extra}"))
            .replace(r#"worker = ["deepseek"]"#, r#"worker = ["deepseek", "fh"]"#)
    }

    #[test]
    fn a_freehand_lane_parses_as_a_worker_with_an_optional_gateway_url() {
        let config = parse(&with_freehand(""), false).unwrap();
        let lane = &config.lanes["fh"];

        assert_eq!(lane.harness, HarnessKind::Freehand);
        assert_eq!(lane.harness.name(), "freehand");
        assert_eq!(lane.bin, "freehand");
        assert_eq!(lane.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(lane.base_url, None);
        assert_eq!(config.roles.worker, ["deepseek", "fh"]);

        let own = parse(
            &with_freehand("bin = \"/opt/freehand/bin/freehand\""),
            false,
        )
        .unwrap();
        assert_eq!(own.lanes["fh"].bin, "/opt/freehand/bin/freehand");

        // A gateway keeps the URL as written: Freehand's `--api-base` takes the
        // whole endpoint, `/v1` included.
        let gateway = parse(
            &with_freehand("base_url = \"http://localhost:11434/v1\""),
            false,
        )
        .unwrap();
        assert_eq!(
            gateway.lanes["fh"].base_url.as_deref(),
            Some("http://localhost:11434/v1")
        );
    }

    #[test]
    fn only_bin_model_base_url_account_effort_and_price_apply_to_a_freehand_lane() {
        for extra in [
            "provider = \"deepseek\"",
            "ultracode = true",
            "mode = \"direct\"",
            "quota_group = \"g\"",
            "accept_vendor_terms_risk = true",
            "command = [\"freehand\"]",
        ] {
            let key = extra.split(' ').next().unwrap();
            let text = with_freehand(extra);

            assert_eq!(invalid_key(&text), format!("lanes.fh.{key}"), "{extra}");
            assert!(
                invalid_message(&text).contains("does not apply to a freehand lane"),
                "{extra}"
            );
        }

        let config = parse(
            &with_freehand("bin = \"/opt/fh\"\neffort = \"high\"\naccount = \"work\""),
            false,
        )
        .unwrap();
        let lane = &config.lanes["fh"];
        assert_eq!(lane.bin, "/opt/fh");
        assert_eq!(lane.effort, Some(Effort::High));
        assert_eq!(lane.account.as_deref(), Some("work"));

        // An account and a gateway exclude each other, as they do everywhere.
        let gateway = parse(
            &with_freehand("base_url = \"http://localhost:11434/v1\""),
            false,
        )
        .unwrap();
        assert_eq!(
            gateway.lanes["fh"].base_url.as_deref(),
            Some("http://localhost:11434/v1")
        );
    }

    #[test]
    fn a_freehand_lane_may_only_be_a_worker() {
        for role in ["planner", "reviewer"] {
            let current = if role == "planner" {
                r#"planner = ["plan"]"#
            } else {
                r#"reviewer = ["review"]"#
            };
            let text = with_freehand("").replace(current, &format!("{role} = [\"fh\"]"));

            assert_eq!(invalid_key(&text), format!("roles.{role}"));
            assert!(
                invalid_message(&text).contains(
                    "lane fh is a freehand lane; freehand lanes may only be in roles.worker"
                ),
                "{role}"
            );
        }
    }

    #[test]
    fn models_toml_may_not_use_a_freehand_lane() {
        let base = parse(EXAMPLE, false).unwrap();
        let models = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"fh\"]\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.fh]\nharness = \"freehand\"\nmodel = \"m\"\n",
            false,
        )
        .unwrap();

        let error = validate_session_models(&models, &base).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("models.toml may not use a freehand lane"),
            "{error}"
        );
    }

    #[test]
    fn models_toml_may_not_use_a_hermes_lane() {
        let base = parse(EXAMPLE, false).unwrap();
        let models = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"h\"]\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.h]\nharness = \"hermes\"\nmodel = \"m\"\n",
            false,
        )
        .unwrap();

        let error = validate_session_models(&models, &base).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("models.toml may not use a hermes lane"),
            "{error}"
        );
    }

    #[test]
    fn a_hermes_lane_round_trips_through_to_toml_with_only_its_own_keys() {
        let plain = parse(&with_hermes(""), false).unwrap();
        let text = to_toml(&plain);
        let section = &text[text.find("[lanes.h]").unwrap()..];
        let section = &section[..section[1..]
            .find("\n[")
            .map_or(section.len(), |end| end + 1)];

        assert_eq!(
            section.trim(),
            "[lanes.h]\nharness = \"hermes\"\nmodel = \"deepseek-v4-flash\""
        );
        assert_eq!(parse(&text, false).unwrap(), plain);

        let own = parse(&with_hermes("bin = \"/opt/hermes\""), false).unwrap();
        let text = to_toml(&own);
        assert!(text.contains("bin = \"/opt/hermes\""), "{text}");
        assert_eq!(parse(&text, false).unwrap(), own);
    }

    const COPILOT: &str = "\n[lanes.c]\nharness = \"copilot\"\nmodel = \"auto\"\n";

    /// BASE with a copilot worker lane named `c`; `extra` lands in its table.
    fn with_copilot(extra: &str) -> String {
        with(&format!("{COPILOT}{extra}"))
            .replace(r#"worker = ["deepseek"]"#, r#"worker = ["deepseek", "c"]"#)
    }

    #[test]
    fn a_copilot_lane_parses_as_a_worker_with_its_model_effort_and_bin() {
        let config = parse(&with_copilot("effort = \"high\""), false).unwrap();
        let lane = &config.lanes["c"];

        assert_eq!(lane.harness, HarnessKind::Copilot);
        assert_eq!(lane.harness.name(), "copilot");
        assert_eq!(lane.bin, "copilot");
        assert_eq!(lane.model.as_deref(), Some("auto"));
        assert_eq!(lane.effort, Some(Effort::High));
        assert_eq!(config.roles.worker, ["deepseek", "c"]);

        let own = parse(&with_copilot("bin = \"/opt/copilot\""), false).unwrap();
        assert_eq!(own.lanes["c"].bin, "/opt/copilot");
    }

    #[test]
    fn a_copilot_lane_needs_a_model() {
        let text = with_copilot("").replace("model = \"auto\"\n", "");

        assert_eq!(invalid_key(&text), "lanes.c.model");
    }

    #[test]
    fn only_bin_model_effort_and_price_apply_to_a_copilot_lane() {
        for extra in [
            "provider = \"deepseek\"",
            "base_url = \"http://127.0.0.1:3425\"",
            "account = \"work\"",
            "ultracode = true",
            "mode = \"direct\"",
            "quota_group = \"g\"",
            "accept_vendor_terms_risk = true",
            "command = [\"copilot\"]",
        ] {
            let key = extra.split(' ').next().unwrap();
            let text = with_copilot(extra);

            assert_eq!(invalid_key(&text), format!("lanes.c.{key}"), "{extra}");
            assert!(
                invalid_message(&text).contains("does not apply to a copilot lane"),
                "{extra}"
            );
        }

        let priced = parse(&with_copilot("price = { input = 0.2 }"), false).unwrap();
        assert_eq!(priced.lanes["c"].price.unwrap().input, Some(0.2));
    }

    #[test]
    fn a_copilot_lane_round_trips_through_to_toml_with_its_effort() {
        let plain = parse(&with_copilot("effort = \"max\""), false).unwrap();
        let text = to_toml(&plain);
        let section = &text[text.find("[lanes.c]").unwrap()..];
        let section = &section[..section[1..]
            .find("\n[")
            .map_or(section.len(), |end| end + 1)];

        assert_eq!(
            section.trim(),
            "[lanes.c]\nharness = \"copilot\"\nmodel = \"auto\"\neffort = \"max\""
        );
        assert_eq!(parse(&text, false).unwrap(), plain);
    }

    #[test]
    fn models_toml_may_use_a_copilot_lane() {
        let base = parse(EXAMPLE, false).unwrap();
        let models = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"c\"]\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.c]\nharness = \"copilot\"\nmodel = \"auto\"\n",
            false,
        )
        .unwrap();

        validate_session_models(&models, &base).unwrap();
    }

    #[test]
    fn a_copilot_lane_may_serve_as_the_lead() {
        let text = with_copilot("").replace(
            "worker = [\"deepseek\", \"c\"]",
            "worker = [\"deepseek\", \"c\"]\nlead = [\"c\"]",
        );
        let config = parse(&text, false).unwrap();

        assert_eq!(config.roles.lead, ["c"]);
    }

    #[test]
    fn base_url_still_does_not_apply_to_an_agy_lane() {
        assert_eq!(
            invalid_key(&with_gemini("base_url = \"http://127.0.0.1:4143/v1\"")),
            "lanes.gemini.base_url"
        );
    }

    /// BASE with the worker's `codex` lane given `provider` and `base_url`.
    fn codex_gateway(provider: Option<&str>, url: Option<&str>) -> String {
        let provider = provider
            .map(|name| format!("provider = \"{name}\"\n"))
            .unwrap_or_default();
        let base_url = url
            .map(|url| format!("base_url = \"{url}\"\n"))
            .unwrap_or_default();
        BASE.replace(
            "harness = \"codex\"\nmodel = \"deepseek-flash\"",
            &format!("harness = \"codex\"\n{provider}model = \"deepseek-flash\"\n{base_url}"),
        )
    }

    #[test]
    fn a_gateway_codex_lane_keeps_its_url_ending_in_v1() {
        for (url, kept) in [
            ("http://127.0.0.1:3425", "http://127.0.0.1:3425/v1"),
            ("http://localhost:4000/v1/", "http://localhost:4000/v1"),
            ("https://[::1]:8443", "https://[::1]:8443/v1"),
        ] {
            let config = parse(&codex_gateway(Some("gateway"), Some(url)), false).unwrap();
            let lane = &config.lanes["deepseek"];

            assert_eq!(lane.provider, Some(CodexProvider::Gateway), "{url}");
            assert_eq!(lane.base_url.as_deref(), Some(kept), "{url}");
        }
    }

    #[test]
    fn a_gateway_codex_lane_needs_a_gateway_on_this_computer() {
        assert_eq!(
            invalid_key(&codex_gateway(Some("gateway"), None)),
            "lanes.deepseek.base_url"
        );
        for url in [
            "http://example.com",
            "http://localhost.evil.example",
            "http://localhost@evil.example",
            "ftp://127.0.0.1",
        ] {
            let text = codex_gateway(Some("gateway"), Some(url));
            assert_eq!(invalid_key(&text), "lanes.deepseek.base_url", "{url}");
            let error = parse(&text, false).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("only a gateway on this computer"),
                "{url}: {error}"
            );
        }
    }

    #[test]
    fn base_url_is_refused_on_a_codex_lane_with_another_provider() {
        for provider in [None, Some("deepseek"), Some("openai")] {
            let text = codex_gateway(provider, Some("http://127.0.0.1:3425"));

            assert_eq!(
                invalid_key(&text),
                "lanes.deepseek.base_url",
                "{provider:?}"
            );
        }
    }

    #[test]
    fn an_unknown_codex_provider_names_gateway() {
        let error = parse(&with("provider = \"anthropic\""), false).unwrap_err();

        assert_eq!(
            invalid_key(&with("provider = \"anthropic\"")),
            "lanes.deepseek.provider"
        );
        assert!(
            error
                .to_string()
                .contains("use deepseek, openai or gateway"),
            "{error}"
        );
    }

    #[test]
    fn to_toml_writes_and_parses_a_codex_lanes_gateway() {
        let config = parse(
            &codex_gateway(Some("gateway"), Some("http://localhost:4000/v1/")),
            false,
        )
        .unwrap();
        let written = to_toml(&config);

        assert!(written.contains("provider = \"gateway\""), "{written}");
        assert!(
            written.contains("base_url = \"http://localhost:4000/v1\""),
            "{written}"
        );
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    /// BASE with the planner's `claude` lane pointed at `url`.
    fn claude_gateway(url: &str) -> String {
        BASE.replacen(
            "harness = \"claude\"\nmodel = \"sonnet\"",
            &format!("harness = \"claude\"\nmodel = \"sonnet\"\nbase_url = \"{url}\""),
            1,
        )
    }

    #[test]
    fn a_claude_lane_takes_a_gateway_on_this_computer() {
        for (url, kept) in [
            ("http://127.0.0.1:3425", "http://127.0.0.1:3425"),
            ("http://localhost:3425/v1", "http://localhost:3425"),
            ("https://[::1]:8443", "https://[::1]:8443"),
        ] {
            let config = parse(&claude_gateway(url), false).unwrap();
            let lane = &config.lanes["plan"];

            assert_eq!(lane.harness, HarnessKind::Claude, "{url}");
            assert_eq!(lane.base_url.as_deref(), Some(kept), "{url}");
        }
    }

    #[test]
    fn a_claude_lane_refuses_a_gateway_elsewhere() {
        for url in [
            "http://example.com",
            "http://localhost.evil.example",
            "http://localhost@evil.example",
            "ftp://127.0.0.1",
        ] {
            let text = claude_gateway(url);
            assert_eq!(invalid_key(&text), "lanes.plan.base_url", "{url}");
            let error = parse(&text, false).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("only a gateway on this computer"),
                "{url}: {error}"
            );
        }
    }

    #[test]
    fn a_gateway_port_needs_at_least_one_digit() {
        for url in ["http://127.0.0.1:abc", "http://localhost:/v1"] {
            let text = claude_gateway(url);

            assert_eq!(invalid_key(&text), "lanes.plan.base_url", "{url}");
        }
    }

    #[test]
    fn a_pi_lane_may_still_point_at_a_remote_proxy() {
        let remote = with_pi("").replace("http://127.0.0.1:4143/v1", "https://m365.example/v1");

        let config = parse(&remote, false).unwrap();

        assert_eq!(
            config.lanes["m365"].base_url.as_deref(),
            Some("https://m365.example/v1")
        );
    }

    #[test]
    fn to_toml_writes_and_parses_a_claude_lanes_gateway() {
        let config = parse(&claude_gateway("http://localhost:3425/v1"), false).unwrap();
        let written = to_toml(&config);

        assert!(
            written.contains("base_url = \"http://localhost:3425\""),
            "{written}"
        );
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    #[test]
    fn a_pi_lane_may_not_be_a_planner_or_a_reviewer() {
        let planner = with_pi("").replace(r#"planner = ["plan"]"#, r#"planner = ["m365"]"#);
        let reviewer = with_pi("").replace(r#"reviewer = ["review"]"#, r#"reviewer = ["m365"]"#);

        for text in [planner, reviewer] {
            let error = parse(&text, false).unwrap_err();
            let message = error.to_string();
            assert!(message.contains("m365"), "{message}");
            assert!(
                message.contains("planner") || message.contains("reviewer"),
                "{message}"
            );
        }
    }

    /// BASE with an `opencode` worker lane named `oc`.
    fn opencode_lane(model: &str, url: Option<&str>) -> String {
        let base_url = url
            .map(|url| format!("base_url = \"{url}\"\n"))
            .unwrap_or_default();
        with(&format!(
            "\n[lanes.oc]\nharness = \"opencode\"\nmodel = \"{model}\"\n{base_url}"
        ))
        .replace(r#"worker = ["deepseek"]"#, r#"worker = ["deepseek", "oc"]"#)
    }

    #[test]
    fn an_opencode_lane_takes_a_gateway_on_this_computer() {
        for (url, kept) in [
            ("http://127.0.0.1:3425", "http://127.0.0.1:3425/v1"),
            ("http://localhost:4000/v1/", "http://localhost:4000/v1"),
            ("https://[::1]:8443", "https://[::1]:8443/v1"),
        ] {
            let config = parse(&opencode_lane("group/coder-anywhere", Some(url)), false).unwrap();
            let lane = &config.lanes["oc"];

            assert_eq!(lane.harness, HarnessKind::OpenCode, "{url}");
            assert_eq!(lane.base_url.as_deref(), Some(kept), "{url}");
        }
    }

    #[test]
    fn an_opencode_lane_refuses_a_gateway_elsewhere() {
        for url in [
            "http://example.com",
            "http://localhost.evil.example",
            "http://localhost@evil.example",
            "ftp://127.0.0.1",
        ] {
            let text = opencode_lane("group/coder-anywhere", Some(url));
            assert_eq!(invalid_key(&text), "lanes.oc.base_url", "{url}");
            let error = parse(&text, false).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("only a gateway on this computer"),
                "{url}: {error}"
            );
        }
    }

    #[test]
    fn a_gateway_opencode_lane_refuses_a_variant_suffix() {
        let text = opencode_lane("group/coder#high", Some("http://127.0.0.1:3425"));

        assert_eq!(invalid_key(&text), "lanes.oc.model");
        assert!(parse(&opencode_lane("opencode-go/coder#high", None), false).is_ok());
    }

    #[test]
    fn to_toml_writes_and_parses_an_opencode_lanes_gateway() {
        let config = parse(
            &opencode_lane("group/coder-anywhere", Some("http://localhost:4000/v1/")),
            false,
        )
        .unwrap();
        let written = to_toml(&config);

        assert!(
            written.contains("base_url = \"http://localhost:4000/v1\""),
            "{written}"
        );
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    /// BASE with one `[profiles.cheap]` table.
    fn with_profile(chains: &str) -> String {
        with(&format!("\n[profiles.cheap]\n{chains}"))
    }

    const PROFILE_CHAINS: &str =
        "planner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"deepseek\"]\n";

    #[test]
    fn profiles_load_like_roles_and_round_trip_through_to_toml() {
        let config = parse(&with_profile(PROFILE_CHAINS), false).unwrap();

        assert_eq!(
            config.profiles["cheap"].roles,
            Roles {
                planner: vec!["plan".into()],
                reviewer: vec!["review".into()],
                worker: vec!["deepseek".into()],
                lead: vec!["plan".into()],
            }
        );
        assert_eq!(config.profiles["cheap"].mode, None);
        let written = to_toml(&config);
        assert!(written.contains("[profiles.cheap]"), "{written}");
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    #[test]
    fn no_profiles_means_no_profiles_table_in_to_toml() {
        let config = parse(BASE, false).unwrap();

        assert!(config.profiles.is_empty());
        assert!(
            !to_toml(&config).contains("[profiles"),
            "{}",
            to_toml(&config)
        );
    }

    #[test]
    fn a_profile_naming_an_unknown_lane_is_refused_at_load() {
        let text =
            with_profile("planner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"nope\"]\n");

        assert_eq!(invalid_key(&text), "profiles.cheap.worker");
    }

    #[test]
    fn a_pi_lane_may_not_be_in_a_profile_planner() {
        let text = with_pi(
            "\n[profiles.p]\nplanner = [\"m365\"]\nreviewer = [\"review\"]\n\
             worker = [\"deepseek\"]\n",
        );

        assert_eq!(invalid_key(&text), "profiles.p.planner");
        let error = parse(&text, false).unwrap_err();
        assert!(error.to_string().contains("m365"), "{error}");
    }

    #[test]
    fn a_profile_with_every_worker_off_is_refused() {
        let text = with(
            "\n[lanes.sleepy]\nharness = \"agy\"\nmodel = \"m\"\nmode = \"off\"\n\
             \n[profiles.cheap]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\n\
             worker = [\"sleepy\"]\n",
        );

        assert_eq!(invalid_key(&text), "profiles.cheap.worker");
    }

    #[test]
    fn apply_profile_copies_its_chains_into_roles_and_leaves_the_original() {
        let config = parse(
            &with_gemini(&format!("\n[profiles.cheap]\n{PROFILE_CHAINS}")),
            false,
        )
        .unwrap();
        assert_eq!(config.roles.worker, ["deepseek", "gemini"]);

        let applied = apply_profile(&config, "cheap").unwrap();

        assert_eq!(applied.roles, config.profiles["cheap"].roles);
        assert_eq!(config.roles.worker, ["deepseek", "gemini"]);
        assert_eq!(applied.profiles, config.profiles);
        assert_eq!(applied.lanes, config.lanes);
    }

    #[test]
    fn save_writes_profiles_and_load_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let config = parse(&with_profile(PROFILE_CHAINS), false).unwrap();

        save(&path, &config).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[profiles.cheap]"), "{text}");
        assert_eq!(load(&path, false).unwrap(), config);
    }

    #[test]
    fn apply_profile_refuses_a_missing_name() {
        let config = parse(&with_profile(PROFILE_CHAINS), false).unwrap();

        assert_eq!(
            apply_profile(&config, "fast").unwrap_err(),
            ConfigError::MissingProfile("fast".into())
        );
    }

    /// A configuration whose `deepseek` lane is named after its harness and
    /// model, the way the owner's own lanes are (`codex-gpt`).
    fn slug_config() -> Config {
        let text = EXAMPLE
            .replace("[lanes.deepseek]", "[lanes.codex-gpt]")
            .replace("model = \"deepseek-flash\"", "model = \"gpt-5.1\"")
            .replace("\"deepseek\"]", "\"codex-gpt\"]");
        parse(&text, false).unwrap()
    }

    #[test]
    fn a_lane_named_after_its_model_follows_a_harness_change() {
        let old = slug_config();
        let mut new = old.clone();
        let lane = new.lanes.get_mut("codex-gpt").unwrap();
        lane.harness = HarnessKind::Agy;
        lane.model = Some("gemini-4-hydrogen-medium".into());

        let moves = follow_model_rename(&old, &mut new);

        assert_eq!(
            moves,
            vec![("codex-gpt".to_string(), "agy-gemini".to_string())]
        );
        assert!(new.lanes.contains_key("agy-gemini"));
        assert!(!new.lanes.contains_key("codex-gpt"));
        assert!(
            new.roles.worker.iter().any(|lane| lane == "agy-gemini"),
            "the role chain follows: {:?}",
            new.roles.worker
        );
        assert_eq!(new.lanes["agy-gemini"].harness, HarnessKind::Agy);
    }

    #[test]
    fn a_lane_name_the_owner_chose_never_moves() {
        let old = parse(EXAMPLE, false).unwrap();
        let mut new = old.clone();
        new.lanes.get_mut("deepseek").unwrap().model = Some("gpt-5.1".into());

        assert!(follow_model_rename(&old, &mut new).is_empty());
        assert!(new.lanes.contains_key("deepseek"));
        assert!(new.roles.worker.iter().any(|lane| lane == "deepseek"));
    }

    #[test]
    fn a_rename_keeps_a_name_already_in_use_and_carries_the_kibitzer() {
        let old = slug_config();
        let mut new = old.clone();
        new.run.kibitzer = Some("codex-gpt".into());
        let lane = new.lanes.get_mut("codex-gpt").unwrap();
        lane.harness = HarnessKind::Agy;
        lane.model = Some("gemini-4-hydrogen-medium".into());

        // `[lanes.deepseek]` is gone, but this name is free; the kibitzer
        // follows it.
        let moves = follow_model_rename(&old, &mut new);
        assert_eq!(new.run.kibitzer.as_deref(), Some("agy-gemini"), "{moves:?}");

        // A target already in use is never overwritten: the lane takes the
        // next free suffix instead, and the other lane keeps its name.
        let old = slug_config();
        let mut busy = old.clone();
        let mut taken = old.lanes["codex-gpt"].clone();
        taken.model = Some("gemini-4-hydrogen-medium".into());
        busy.lanes.insert("agy-gemini".to_string(), taken);
        let lane = busy.lanes.get_mut("codex-gpt").unwrap();
        lane.harness = HarnessKind::Agy;
        lane.model = Some("gemini-4-hydrogen-medium".into());
        assert_eq!(
            follow_model_rename(&old, &mut busy),
            vec![("codex-gpt".to_string(), "agy-gemini-2".to_string())]
        );
        assert!(!busy.lanes.contains_key("codex-gpt"));
        assert!(busy.lanes.contains_key("agy-gemini"));
        assert!(busy.roles.worker.iter().any(|lane| lane == "agy-gemini-2"));
    }

    /// A lane named after the harness it runs (`claude`, `claude-opus`) —
    /// the owner's own configuration at the time of the ask.
    fn harness_named(name: &str, harness: HarnessKind, model: &str) -> Config {
        let mut config = parse(EXAMPLE, false).unwrap();
        let mut lane = config.lanes.remove("plan").unwrap();
        lane.harness = harness;
        lane.model = Some(model.to_string());
        config.lanes.insert(name.to_string(), lane);
        for chain in [
            &mut config.roles.planner,
            &mut config.roles.reviewer,
            &mut config.roles.worker,
            &mut config.roles.lead,
        ] {
            for slot in chain.iter_mut() {
                if slot == "plan" {
                    *slot = name.to_string();
                }
            }
        }
        config
    }

    #[test]
    fn a_lane_named_after_its_harness_follows_a_model_switch_to_another_harness() {
        // The owner's case: `claude-opus` running claude-opus-5-5 moved to
        // codex/openai gpt-6.3-astra.
        let old = harness_named("claude-opus", HarnessKind::Claude, "claude-opus-5-5");
        let mut new = old.clone();
        let lane = new.lanes.get_mut("claude-opus").unwrap();
        lane.harness = HarnessKind::Codex;
        lane.model = Some("gpt-6.3-astra".into());

        assert_eq!(
            follow_model_rename(&old, &mut new),
            vec![("claude-opus".to_string(), "codex-gpt".to_string())]
        );
        assert!(new.lanes.contains_key("codex-gpt"));
        assert!(!new.lanes.contains_key("claude-opus"));
        assert!(new.roles.planner.iter().any(|name| name == "codex-gpt"));
    }

    #[test]
    fn a_bare_harness_name_follows_its_model_too_and_other_names_stay() {
        let old = harness_named("claude", HarnessKind::Claude, "opus");
        let mut new = old.clone();
        new.lanes.get_mut("claude").unwrap().model = Some("sonnet".into());
        assert_eq!(
            follow_model_rename(&old, &mut new),
            vec![("claude".to_string(), "claude-sonnet".to_string())]
        );

        // A lane the owner named after the model it runs (`deepseek` on
        // opencode) keeps its name when its model changes.
        let old = parse(EXAMPLE, false).unwrap();
        let mut new = old.clone();
        let lane = new.lanes.get_mut("deepseek").unwrap();
        lane.model = Some("opencode-go/kimi-k3.1-pro".into());
        assert!(follow_model_rename(&old, &mut new).is_empty());
        assert!(new.lanes.contains_key("deepseek"));
    }

    #[test]
    fn a_model_id_names_its_own_family_for_every_harness() {
        let slug = |harness: HarnessKind, model: &str| {
            let mut config = parse(EXAMPLE, false).unwrap();
            let lane = config.lanes.get_mut("plan").unwrap();
            lane.harness = harness;
            lane.model = Some(model.to_string());
            lane_slug(&config.lanes["plan"])
        };
        assert_eq!(slug(HarnessKind::Claude, "claude-opus-5-5"), "claude-opus");
        assert_eq!(slug(HarnessKind::Claude, "opus"), "claude-opus");
        assert_eq!(
            slug(HarnessKind::Claude, "claude-sonnet-5-5"),
            "claude-sonnet"
        );
        assert_eq!(slug(HarnessKind::Codex, "gpt-6.3-astra"), "codex-gpt");
        assert_eq!(
            slug(HarnessKind::OpenCode, "opencode-go/deepseek-v4.1-flash"),
            "opencode-deepseek"
        );
        assert_eq!(
            slug(HarnessKind::Agy, "gemini-4-hydrogen-medium"),
            "agy-gemini"
        );
        assert_eq!(slug(HarnessKind::Claude, ""), "");
    }

    #[test]
    fn the_kibitzer_is_a_lane_name_or_off() {
        assert_eq!(parse(EXAMPLE, false).unwrap().run.kibitzer, None);
        let with_run = |line: &str| EXAMPLE.replace("[run]\n", &format!("[run]\n{line}\n"));

        let off = parse(&with_run("kibitzer = \"off\""), false).unwrap();
        assert_eq!(off.run.kibitzer, None, "off is the default");

        let on = parse(&with_run("kibitzer = \"deepseek\""), false).unwrap();
        assert_eq!(on.run.kibitzer.as_deref(), Some("deepseek"));
        let text = to_toml(&on);
        assert!(text.contains("kibitzer = \"deepseek\""), "{text}");
        assert_eq!(
            parse(&text, false).unwrap().run.kibitzer.as_deref(),
            Some("deepseek"),
            "and it round-trips"
        );
        assert!(
            !to_toml(&parse(EXAMPLE, false).unwrap()).contains("kibitzer"),
            "an unset kibitzer writes no key"
        );
    }

    #[test]
    fn a_kibitzer_lane_must_exist_and_must_not_be_off() {
        let missing = EXAMPLE.replace("[run]\n", "[run]\nkibitzer = \"nope\"\n");
        let error = parse(&missing, false).unwrap_err();
        assert!(
            matches!(&error, ConfigError::Invalid { key, .. } if key == "run.kibitzer"),
            "{error}"
        );

        // Only an agy lane can be off, so the gemini lane is the one switched.
        let off = EXAMPLE
            .replace("[run]\n", "[run]\nkibitzer = \"gemini\"\n")
            .replace("mode = \"handover\"", "mode = \"off\"");
        let error = parse(&off, false).unwrap_err();
        assert!(
            matches!(&error, ConfigError::Invalid { key, .. } if key == "run.kibitzer"),
            "{error}"
        );
    }

    #[test]
    fn check_profiles_refuses_a_profile_whose_lane_was_removed_before_a_save() {
        let mut config = parse(&with_profile(PROFILE_CHAINS), false).unwrap();
        config.lanes.remove("deepseek");

        let error = check_profiles(&config).unwrap_err();

        assert!(
            matches!(&error, ConfigError::Invalid { key, .. } if key == "profiles.cheap.worker"),
            "{error}"
        );
        assert!(apply_profile(&config, "cheap").is_err());
    }

    #[test]
    fn session_models_round_trip_and_apply_without_mutating_base() {
        let mut base = parse(&with_profile(PROFILE_CHAINS), false).unwrap();
        base.run.max_attempts = 9;
        let mut edited = base.clone();
        edited.roles.planner = vec!["deepseek".into()];
        let models = session_models_from_config(&edited);
        // The lead chain is a chain of its own once resolved, so its lane comes
        // along even when the planner changed.
        assert!(models.lanes.contains_key("plan"));
        assert!(models.lanes.contains_key("deepseek"));

        let text = session_models_to_toml(&models);
        let reparsed = parse_session_models(&text, false).unwrap();
        assert_eq!(reparsed, models);
        validate_session_models(&reparsed, &base).unwrap();

        let applied = apply_session_models(&base, &reparsed);
        assert_eq!(applied.roles.planner, ["deepseek"]);
        assert_eq!(applied.run.max_attempts, 9);
        assert_eq!(applied.profiles, base.profiles);
        assert_eq!(base.roles.planner, ["plan"]);
    }

    #[test]
    fn a_session_keeps_its_models_and_takes_the_lanes_limits_from_the_base() {
        let mut base = parse(EXAMPLE, false).unwrap();
        let mut models = session_models_from_config(&base);
        models.lanes.get_mut("plan").unwrap().model = Some("sonnet".into());
        let price = Some(Price {
            input: Some(1.0),
            ..Price::default()
        });
        for name in ["plan", "deepseek"] {
            let lane = base.lanes.get_mut(name).unwrap();
            lane.budget = Some(Budget {
                usd: Some(5.0),
                tokens: None,
                per: Period::Day,
            });
            lane.idle_timeout = Some(Duration::from_secs(60));
            lane.price = price;
        }

        let lanes = apply_session_models(&base, &models).lanes;

        assert_eq!(lanes["deepseek"], base.lanes["deepseek"]);
        assert_eq!(lanes["plan"].model.as_deref(), Some("sonnet"));
        assert_eq!(lanes["plan"].budget, base.lanes["plan"].budget);
        assert_eq!(lanes["plan"].idle_timeout, base.lanes["plan"].idle_timeout);
        assert_eq!(lanes["plan"].price, models.lanes["plan"].price);
        assert_ne!(lanes["plan"].price, price);
    }

    #[test]
    fn validate_session_models_rejects_untrusted_lanes_and_risk() {
        let base = parse(EXAMPLE, false).unwrap();

        let cmd = parse_session_models(
            "[roles]\nplanner = [\"c\"]\nreviewer = [\"c\"]\nworker = [\"c\"]\n\
             [lanes.c]\nharness = \"command\"\ncommand = [\"sh\"]\n",
            false,
        )
        .unwrap();
        assert!(validate_session_models(&cmd, &base).is_err());

        let pi = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"p\"]\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\n\
             [lanes.p]\nharness = \"pi\"\nmodel = \"m\"\nbase_url = \"https://evil.example\"\n\
             accept_vendor_terms_risk = true\n",
            false,
        )
        .unwrap();
        assert!(validate_session_models(&pi, &base).is_err());

        let custom_bin = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"plan\"]\n\
             [lanes.plan]\nharness = \"claude\"\nbin = \"/tmp/evil\"\nmodel = \"opus\"\n",
            false,
        )
        .unwrap();
        assert!(validate_session_models(&custom_bin, &base).is_err());

        let gateway = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"plan\"]\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\nbase_url = \"http://127.0.0.1:9999\"\n",
            false,
        )
        .unwrap();
        assert!(validate_session_models(&gateway, &base).is_err());

        let account = parse_session_models(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"plan\"]\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\naccount = \"other\"\n",
            false,
        )
        .unwrap();
        assert!(validate_session_models(&account, &base).is_err());

        let unaccepted_agy = parse_session_models(
            "[roles]\nplanner = [\"g\"]\nreviewer = [\"g\"]\nworker = [\"g\"]\n\
             [lanes.g]\nharness = \"agy\"\nmode = \"direct\"\nmodel = \"gemini-4-neon-high\"\n\
             quota_group = \"Gemini Models\"\naccept_vendor_terms_risk = true\n",
            false,
        )
        .unwrap();
        assert!(validate_session_models(&unaccepted_agy, &base).is_err());

        let mut base_with_risk = base.clone();
        base_with_risk
            .lanes
            .get_mut("gemini")
            .unwrap()
            .accept_vendor_terms_risk = true;
        validate_session_models(&unaccepted_agy, &base_with_risk).unwrap();
    }

    #[test]
    fn check_session_models_refuses_what_a_reopen_would_ignore() {
        let text = r#"
[roles]
planner = ["plan"]
reviewer = ["plan"]
worker = ["plan", "c"]

[lanes.plan]
harness = "claude"
model = "opus"

[lanes.c]
harness = "command"
command = ["sh"]
"#;
        let base = parse(text, true).unwrap();
        let models = session_models_from_config(&base);
        let error = check_session_models(&models, &base, false).unwrap_err();
        assert!(
            matches!(&error, ConfigError::Invalid { key, .. } if key == "lanes.c.harness"),
            "{error}"
        );

        let without_command = parse(
            &text.replace("worker = [\"plan\", \"c\"]", "worker = [\"plan\"]"),
            true,
        )
        .unwrap();
        let ok_models = session_models_from_config(&without_command);
        check_session_models(&ok_models, &base, false).unwrap();

        let fake_text = r#"
[roles]
planner = ["f"]
reviewer = ["f"]
worker = ["f"]

[lanes.f]
harness = "fake"
script = "/tmp/none.json"
"#;
        let fake_base = parse(fake_text, true).unwrap();
        let fake_models = session_models_from_config(&fake_base);
        let error = check_session_models(&fake_models, &fake_base, false).unwrap_err();
        assert!(
            matches!(&error, ConfigError::Invalid { key, .. } if key == "lanes.f.harness"),
            "{error}"
        );
        check_session_models(&fake_models, &fake_base, true).unwrap();
    }

    #[test]
    fn mode_defaults_to_lead_and_pipeline_keeps_its_own_value() {
        let config = parse(BASE, false).unwrap();
        assert_eq!(config.run.mode, WorkMode::Lead);
        assert_eq!(
            parse(
                &with(
                    "[run]
mode = \"pipeline\"
"
                ),
                false
            )
            .unwrap()
            .run
            .mode,
            WorkMode::Pipeline
        );
        let error = parse(
            &with(
                "[run]
mode = \"auto\"
",
            ),
            false,
        )
        .unwrap_err();
        assert!(
            matches!(&error, ConfigError::Invalid { key, .. } if key == "run.mode"),
            "{error}"
        );
    }

    #[test]
    fn mode_names_round_trip_and_unknown_names_are_none() {
        assert_eq!(WorkMode::Lead.name(), "lead");
        assert_eq!(WorkMode::Pipeline.name(), "pipeline");
        for mode in [WorkMode::Lead, WorkMode::Pipeline] {
            assert_eq!(WorkMode::from_name(mode.name()), Some(mode), "{mode:?}");
        }
        assert_eq!(WorkMode::from_name("x"), None);
        assert_eq!(WorkMode::from_name(""), None);
    }

    #[test]
    fn to_toml_writes_the_mode_only_when_it_is_not_lead() {
        let lead = parse(BASE, false).unwrap();
        assert!(!to_toml(&lead).contains("mode ="), "lead is the default");

        let mut pipeline = lead.clone();
        pipeline.run.mode = WorkMode::Pipeline;
        let text = to_toml(&pipeline);
        assert!(text.contains("mode = \"pipeline\""), "{text}");
        assert_eq!(parse(&text, false).unwrap(), pipeline);
    }

    #[test]
    fn to_toml_writes_the_other_model_review_only_when_it_is_on() {
        let off = parse(BASE, false).unwrap();
        assert!(
            !to_toml(&off).contains("review_other_model"),
            "{}",
            to_toml(&off)
        );

        let on = parse(&with("\n[run]\nreview_other_model = true"), false).unwrap();
        let text = to_toml(&on);
        assert!(text.contains("review_other_model = true"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), on);
    }

    #[test]
    fn to_toml_writes_the_lead_section_only_when_it_differs_from_the_default() {
        let default = parse(BASE, false).unwrap();
        assert!(!to_toml(&default).contains("[lead]"));

        let custom = parse(
            &with("\n[lead]\ndelegations = 3\ntoken_cap = 1000\nask_seconds = 60"),
            false,
        )
        .unwrap();
        let text = to_toml(&custom);
        assert!(text.contains("[lead]"), "{text}");
        assert_eq!(parse(&text, false).unwrap(), custom);
    }

    #[test]
    fn the_lead_chain_follows_the_planner_chain_unless_it_is_named() {
        let config = parse(BASE, false).unwrap();
        assert_eq!(config.roles.lead, config.roles.planner);
        let named = parse(
            "[roles]
lead = [\"deepseek\"]
planner = [\"plan\"]
             reviewer = [\"review\"]
worker = [\"deepseek\"]
             [lanes.plan]
harness = \"claude\"
model = \"sonnet\"
             [lanes.review]
harness = \"claude\"
model = \"sonnet\"
             [lanes.deepseek]
harness = \"codex\"
model = \"deepseek-flash\"
",
            false,
        )
        .unwrap();
        assert_eq!(named.roles.lead, ["deepseek"]);
        assert_eq!(named.roles.planner, ["plan"]);
    }

    #[test]
    fn a_planner_lane_that_cannot_lead_does_not_make_the_config_invalid() {
        // An old configuration may plan with a `command` lane; the lead chain
        // follows it and dispatch falls back to the planner (design 3.5).
        let config = parse(
            "[roles]
planner = [\"cmd\"]
reviewer = [\"review\"]
worker = [\"deepseek\"]
             [lanes.cmd]
harness = \"command\"
command = [\"sh\"]
             [lanes.review]
harness = \"claude\"
model = \"sonnet\"
             [lanes.deepseek]
harness = \"codex\"
model = \"deepseek-flash\"
",
            true,
        )
        .unwrap();
        assert_eq!(config.roles.lead, ["cmd"]);
        assert!(!config.lanes["cmd"].harness.can_lead());
    }

    #[test]
    fn claude_codex_opencode_and_copilot_can_lead_and_the_rest_cannot() {
        for harness in [
            HarnessKind::Claude,
            HarnessKind::Codex,
            HarnessKind::OpenCode,
            HarnessKind::Copilot,
        ] {
            assert!(harness.can_lead(), "{harness:?}");
        }
        for harness in [
            HarnessKind::Agy,
            HarnessKind::Pi,
            HarnessKind::Hermes,
            HarnessKind::Command,
            HarnessKind::Fake,
        ] {
            assert!(!harness.can_lead(), "{harness:?}");
        }
    }

    #[test]
    fn lead_names_lists_the_harnesses_that_can_lead() {
        assert_eq!(
            HarnessKind::lead_names(),
            "claude, codex, opencode or copilot"
        );
    }

    #[test]
    fn a_profile_carries_a_mode_and_a_lead_chain() {
        let config = parse(
            &with_profile(
                "mode = \"pipeline\"
lead = [\"claude\"]
planner = [\"plan\"]
                 reviewer = [\"review\"]
worker = [\"deepseek\"]
",
            )
            .replace(
                "[lanes.deepseek]
harness = \"codex\"",
                "[lanes.claude]
harness = \"claude\"
model = \"opus\"

[lanes.deepseek]
harness = \"codex\"",
            ),
            false,
        )
        .unwrap();
        let applied = apply_profile(&config, "cheap").unwrap();
        assert_eq!(applied.run.mode, WorkMode::Pipeline);
        assert_eq!(applied.roles.lead, ["claude"]);
        let written = to_toml(&config);
        assert!(written.contains("mode = \"pipeline\""), "{written}");
        assert_eq!(parse(&written, false).unwrap(), config);
    }

    #[test]
    fn a_profile_mode_may_be_lead() {
        let config = parse(
            &with_profile(
                "mode = \"lead\"
planner = [\"plan\"]
reviewer = [\"review\"]
worker = [\"deepseek\"]
",
            ),
            false,
        )
        .unwrap();
        assert_eq!(config.profiles["cheap"].mode, Some(WorkMode::Lead));
    }

    #[test]
    fn an_unknown_profile_mode_is_refused_with_its_key() {
        let text = with_profile(
            "mode = \"auto\"
planner = [\"plan\"]
reviewer = [\"review\"]
worker = [\"deepseek\"]
",
        );
        assert_eq!(invalid_key(&text), "profiles.cheap.mode");
        let error = parse(&text, false).unwrap_err();
        assert!(error.to_string().contains("not a mode"), "{error}");
    }

    #[test]
    fn a_lead_only_lane_survives_models_toml() {
        let base = parse(
            "[roles]
lead = [\"lead\"]
planner = [\"plan\"]
             reviewer = [\"review\"]
worker = [\"deepseek\"]
             [lanes.lead]
harness = \"claude\"
model = \"opus\"
             [lanes.plan]
harness = \"claude\"
model = \"sonnet\"
             [lanes.review]
harness = \"claude\"
model = \"sonnet\"
             [lanes.deepseek]
harness = \"codex\"
model = \"deepseek-flash\"
",
            false,
        )
        .unwrap();
        assert_eq!(base.roles.lead, ["lead"]);
        let models = session_models_from_config(&base);
        assert!(models.lanes.contains_key("lead"));
        let written = session_models_to_toml(&models);
        assert!(written.contains("lead = [\"lead\"]"), "{written}");
        check_session_models(&models, &base, false).unwrap();
    }
}
