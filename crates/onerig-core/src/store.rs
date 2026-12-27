//! What a run keeps on disk (design section 12): its state, its plan, its log
//! and its lock, plus the run id and time formats.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::Roles;
use crate::plan::{Issue, Plan, VerdictKind};
use crate::prompt::Step;
use crate::runner::{HarnessEvent, Outcome, Role, Usage};

/// Version of the `state.json` and `plan.json` format other tools may read.
/// Within one version fields are only added.
pub const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub v: u32,
    pub run_id: String,
    pub goal: String,
    /// Unix milliseconds; set on every write.
    pub updated_at: u64,
    /// The main checkout.
    pub repo: PathBuf,
    /// Where the run works: the checkout it was started in, or a worktree of
    /// its own.
    pub worktree: PathBuf,
    /// The branch the run commits to; empty for a plain folder.
    pub branch: String,
    /// The run works in a checkout it did not make for itself, so it commits
    /// only what its tasks changed and never moves the branch back. Absent on
    /// a run in a worktree of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_place: bool,
    /// The owner named the run's branch, so a planner's choice is ignored,
    /// also when the run was paused before it had a plan.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub branch_given: bool,
    /// The plain-folder history branch `onerig/<run id>`; empty for a git run.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shadow_branch: String,
    /// The plain-folder start snapshot's hash; empty for a git run.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shadow_start: String,
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<Paused>,
    /// 1-based position in the plan's tasks; `None` before the first task.
    pub task_index: Option<usize>,
    /// What the current task's changes are measured against: the worktree's
    /// `HEAD` when the task started, or in place a snapshot of the checkout.
    pub task_base: Option<String>,
    /// In place, the commit that was checked out when the current task
    /// started; the snapshot in `task_base` also holds uncommitted changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_head: Option<String>,
    /// The task's running attempt number, 1-based; never reset by resume.
    pub attempt: Option<u32>,
    /// What the attempt budget counts; resume and a new task set it to 0.
    pub attempts_used: u32,
    pub lane: Option<String>,
    pub unknown_streak: u32,
    /// Lanes skipped for the current task.
    pub skipped: Vec<String>,
    pub last_end: Option<LastEnd>,
    /// True between an approve verdict and the task commit.
    pub approved: bool,
    pub issues: Vec<Issue>,
    pub last_output_tail: String,
    /// What the last worker attempt did, for the next hand-over.
    #[serde(default)]
    pub last_steps: Vec<Step>,
    /// The harness session of the task's last worker attempt, when it kept one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<TaskSession>,
    /// The last worker session the run saw, kept across pauses as a pointer
    /// for copass (step 15b); a new task clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_worker_session: Option<WorkerSession>,
    /// Numbers every job of the run; names the raw log files.
    pub job_seq: u64,
    pub lanes: BTreeMap<String, LaneMark>,
    /// Tokens and known cost of each lane's jobs (step 14a); state format stays 1.
    #[serde(default)]
    pub usage: BTreeMap<String, UsageTotals>,
    /// The known-cost allowance in millionths of a dollar; `None` without
    /// `[run] max_cost_usd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_allowance_micros: Option<u64>,
    /// The chains a `--profile` run uses in place of `[roles]`; state format
    /// stays 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_roles: Option<Roles>,
    /// The profile a `--profile` run started from, for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_profile: Option<String>,
    /// The kibitzer's trap lines for this run: one cheap call per run, kept so
    /// a resumed run does not pay for it twice (kibitzer design section 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kibitz: Option<String>,
    /// The worktree's `HEAD` when the run's first task started: what `/rewind
    /// 1` goes back to (rewind design section 3). Absent on a run started
    /// before it was recorded, and on a plain folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// Whether `[worktree] on_create` ran in the worktree as it is now; false
    /// again once `on_finish` ran or the worktree had to be made anew.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worktree_ready: bool,
    /// A fingerprint of the task diff the last `revise` verdict judged.
    /// When the reviewer would be shown the very same diff again, the run
    /// pauses as `stuck` instead of paying for another identical review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_diff: Option<String>,
}

/// Tokens by kind, known cost and the number of unpriced jobs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Known cost in millionths of a dollar.
    pub cost_micros: u64,
    /// Jobs whose cost was unknown.
    pub unpriced: u64,
}

impl UsageTotals {
    /// Adds one job's usage and its cost, counting it as unpriced when `None`.
    pub fn add_job(&mut self, usage: &Usage, cost_micros: Option<u64>) {
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        self.cache_read = self.cache_read.saturating_add(usage.cache_read);
        self.cache_write = self.cache_write.saturating_add(usage.cache_write);
        match cost_micros {
            Some(cost) => self.cost_micros = self.cost_micros.saturating_add(cost),
            None => self.unpriced = self.unpriced.saturating_add(1),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// One short line for a panel: tokens in and out, cache reads and cost.
    pub fn summary(&self) -> String {
        format!("{} {}", self.tokens_line(), self.cost_line())
    }

    pub fn tokens_line(&self) -> String {
        format!(
            "in {} out {} (cache {} read)",
            self.input, self.output, self.cache_read
        )
    }

    pub fn cost_line(&self) -> String {
        let mut text = money(self.cost_micros);
        if self.unpriced > 0 {
            let noun = if self.unpriced == 1 { "job" } else { "jobs" };
            text.push_str(&format!(" + {} {noun} unpriced", self.unpriced));
        }
        text
    }
}

/// `$0.42`: millionths of a dollar with two decimals.
pub fn money(micros: u64) -> String {
    format!("${:.2}", micros as f64 / 1_000_000.0)
}

/// `950`, `12.4k`, `1.1M`: a token count as one row can carry it.
pub fn tokens_text(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..1_000_000 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.2}M", count as f64 / 1_000_000.0),
    }
}

/// A worker session a harness may continue on the lane that ran it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSession {
    pub lane: String,
    pub id: String,
    /// The lane's account when the session was stored; `None` for the
    /// harness's usual login (step 13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The last usage this session reported, for a resumed job's difference.
    #[serde(default)]
    pub usage: Usage,
}

/// The last worker's own session in the run, which copass can read back
/// (step 15b). Unlike `TaskSession` it is not cleared by a pause, since it is
/// only a pointer for copass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerSession {
    pub lane: String,
    /// The lane's account when the session was stored; `None` for the
    /// harness's usual login (step 13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Planning,
    Executing,
    Reviewing,
    Paused,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    pub reason: PauseReason,
    pub resume_phase: Phase,
    pub message: String,
    /// Earliest known reset time, unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    NoLane,
    Handover,
    Quota,
    Auth,
    AttemptsExhausted,
    JobFailed,
    GitError,
    Interrupted,
    /// The run's known cost reached its allowance (step 14a).
    CostLimit,
    /// The owner took the run back to an earlier task (rewind design 4).
    Rewound,
    /// The reviewer asked for changes twice on the same diff: the next
    /// attempt would loop, so the run pauses for the owner to step in.
    Stuck,
}

/// How the last worker attempt ended; gives the next hand-over its reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LastEnd {
    Quota,
    Timeout,
    Failed,
    Interrupted,
    Revise,
    /// The project's own check before review failed.
    Check,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LaneMark {
    #[serde(default)]
    pub exhausted: bool,
    /// Unix milliseconds; `None` with `exhausted` means until the next resume.
    #[serde(default)]
    pub exhausted_until: Option<u64>,
    /// When the mark was set, so a newer quota report can clear it.
    #[serde(default)]
    pub marked_at: Option<u64>,
}

/// One line of `log.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    /// Unix milliseconds.
    pub ts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(flatten)]
    pub entry: LogEntry,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum LogEntry {
    State(StateEvent),
    Policy(PolicyEvent),
    Harness(HarnessEvent),
    Outcome(Outcome),
}

/// When a `[worktree]` command runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeHook {
    /// Before the first job that works in a new worktree.
    OnCreate,
    /// After the run is done or has failed.
    OnFinish,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StateEvent {
    /// Written when a run starts or resumes, so a reader of the log knows it.
    Run {
        run_id: String,
        goal: String,
        branch: String,
    },
    Plan {
        tasks: usize,
        #[serde(default)]
        titles: Vec<String>,
    },
    Phase {
        phase: Phase,
    },
    Verdict {
        verdict: VerdictKind,
        summary: String,
        issues: Vec<Issue>,
    },
    /// The project's own check, run after a worker attempt and before review.
    Check {
        command: String,
        passed: bool,
        exit_code: Option<i32>,
        tail: String,
    },
    /// A `[worktree]` command that ran (step 34).
    Worktree {
        hook: WorktreeHook,
        command: String,
        passed: bool,
        exit_code: Option<i32>,
        tail: String,
    },
    /// One finished job's usage, so a reader need not add the raw events.
    JobUsage {
        lane: String,
        role: Role,
        usage: Usage,
        cost_micros: Option<u64>,
        /// How long the job took; absent on a record written before it was
        /// measured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
    },
    Commit {
        hash: String,
        title: String,
    },
    Paused {
        reason: PauseReason,
        message: String,
    },
    Done {
        branch: String,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PolicyEvent {
    /// What a harness reported about its quota before a lane was chosen.
    Quota {
        lane: String,
        remaining_fraction: f64,
        reset_at: Option<u64>,
    },
    Probe {
        lane: String,
        ok: bool,
        message: String,
    },
    LaneSelected {
        lane: String,
        manual: bool,
        /// The routing mode in force, when it is not `order` (step 14c).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        routing: Option<crate::config::Routing>,
    },
    LaneExhausted {
        lane: String,
        until: Option<u64>,
    },
    LaneSkipped {
        lane: String,
    },
    Handover {
        path: PathBuf,
    },
    /// A worker job continued a harness session on its lane.
    Resumed {
        lane: String,
        session: String,
    },
    /// The project memory was appended to or changed under a run.
    Memory {
        message: String,
    },
    /// The owner rewound the run: the task it is back at, and the commits it
    /// left behind.
    Rewound {
        to_task: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dropped: Vec<String>,
    },
    /// The run could not work in the checkout, so it has a worktree and a
    /// branch of its own; the reason is a clause.
    OwnBranch {
        branch: String,
        reason: String,
    },
    /// The kibitzer's one call: its lane and the lines it kept, or why it gave
    /// none (the run goes on either way).
    Kibitz {
        lane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skipped: Option<String>,
    },
}

const MS_PER_DAY: u64 = 86_400_000;

/// `YYYYMMDD-HHMMSS-<4 hex>` in UTC. The hex digits mix the clock and the
/// process id so two runs started in the same second differ.
pub fn run_id(now_ms: u64, pid: u32) -> String {
    let (year, month, day) = civil_from_days(now_ms / MS_PER_DAY);
    let mix = ((now_ms % 1000) as u32).wrapping_mul(2_654_435_761) ^ pid;
    format!(
        "{year:04}{month:02}{day:02}-{}-{:04x}",
        format_time(now_ms).replace(':', ""),
        mix & 0xffff
    )
}

/// True for exactly the form `run_id` makes: `YYYYMMDD-HHMMSS-<4 lowercase hex>`.
pub fn is_run_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 20 || bytes[8] != b'-' || bytes[15] != b'-' {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    digits(0..8)
        && digits(9..15)
        && bytes[16..20]
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

/// The UTC milliseconds a `run_id` names (to the second); `None` for any other
/// text or an impossible date or time.
pub fn run_id_ms(id: &str) -> Option<u64> {
    if !is_run_id(id) {
        return None;
    }
    parse_utc_ms(&format!(
        "{}-{}-{}T{}:{}:{}Z",
        &id[0..4],
        &id[4..6],
        &id[6..8],
        &id[9..11],
        &id[11..13],
        &id[13..15]
    ))
}

/// `HH:MM:SS` in UTC.
pub fn format_time(now_ms: u64) -> String {
    let seconds = (now_ms % MS_PER_DAY) / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// `YYYY-MM-DD HH:MM` in the machine's local time.
pub fn local_time_text(at_ms: u64) -> String {
    local_time_text_with_offset(at_ms, local_offset_seconds(at_ms))
}

/// `YYYY-MM-DD HH:MM`, with the offset given in seconds east of UTC.
pub fn local_time_text_with_offset(at_ms: u64, offset_seconds: i64) -> String {
    let shifted = (at_ms as i64).saturating_add(offset_seconds.saturating_mul(1000));
    let shifted = shifted.max(0) as u64;
    let (year, month, day) = civil_from_days(shifted / MS_PER_DAY);
    let seconds = (shifted % MS_PER_DAY) / 1000;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60
    )
}

#[cfg(unix)]
fn local_offset_seconds(at_ms: u64) -> i64 {
    // SAFETY: localtime_r writes into a zeroed tm and reads a valid time_t.
    unsafe {
        let seconds = (at_ms / 1000) as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut tm).is_null() {
            0
        } else {
            tm.tm_gmtoff
        }
    }
}

/// Windows has no libc equivalent here; times print in UTC.
#[cfg(not(unix))]
fn local_offset_seconds(_at_ms: u64) -> i64 {
    0
}

/// `YYYY-MM-DDTHH:MM:SSZ` to unix milliseconds; `None` for any other form.
pub fn parse_utc_ms(text: &str) -> Option<u64> {
    let [year, month, day, hour, minute, second] = utc_fields(text)?;
    let ranges = [
        (month, 1, 12),
        (day, 1, 31),
        (hour, 0, 23),
        (minute, 0, 59),
        (second, 0, 59),
    ];
    if !ranges
        .iter()
        .all(|&(value, low, high)| (low..=high).contains(&value))
    {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    Some((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000)
}

/// The six numbers of a timestamp in exactly the form `YYYY-MM-DDTHH:MM:SSZ`.
fn utc_fields(text: &str) -> Option<[u64; 6]> {
    let bytes = text.as_bytes();
    let separators = [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, b'Z'),
    ];
    if bytes.len() != 20 || separators.iter().any(|&(i, c)| bytes[i] != c) {
        return None;
    }
    let spans = [(0, 4), (5, 7), (8, 10), (11, 13), (14, 16), (17, 19)];
    let mut fields = [0u64; 6];
    for (field, (from, to)) in fields.iter_mut().zip(spans) {
        let digits = &text[from..to];
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *field = digits.parse().ok()?;
    }
    Some(fields)
}

/// The inverse of `civil_from_days`, for dates from 1970 on.
fn days_from_civil(year: u64, month: u64, day: u64) -> Option<u64> {
    let year = year.checked_sub(u64::from(month <= 2))?;
    let era = year / 400;
    let year_of_era = year % 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    (era * 146_097 + day_of_era).checked_sub(719_468)
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// `civil_from_days`, for non-negative days).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("there is no run {0} in this repository")]
    NoRun(String),
    #[error("run {0} already exists")]
    Exists(String),
    #[error("{}: {message}", path.display())]
    Io { path: PathBuf, message: String },
    #[error("{} is not a file onerig can read: {message}", path.display())]
    Format { path: PathBuf, message: String },
    #[error("{} has format version {found}, which this onerig does not know; upgrade onerig", path.display())]
    Version { path: PathBuf, found: u64 },
}

pub(crate) fn io_error(path: &Path, error: std::io::Error) -> StoreError {
    build_store_error(true, path, error)
}

pub(crate) fn format_error(path: &Path, error: impl std::fmt::Display) -> StoreError {
    build_store_error(false, path, error)
}

fn build_store_error(is_io: bool, path: &Path, error: impl std::fmt::Display) -> StoreError {
    let path = path.to_path_buf();
    let message = error.to_string();
    if is_io {
        StoreError::Io { path, message }
    } else {
        StoreError::Format { path, message }
    }
}

pub(crate) fn append_jsonl(path: &Path, value: &impl Serialize) -> Result<(), StoreError> {
    let line = serde_json::to_string(value).map_err(|e| format_error(path, e))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    writeln!(file, "{line}").map_err(|e| io_error(path, e))
}

pub(crate) fn open_dir(path: PathBuf, id: &str) -> Result<PathBuf, StoreError> {
    if path.is_dir() {
        Ok(path)
    } else {
        Err(StoreError::NoRun(id.to_string()))
    }
}

pub(crate) fn create_sub_dir(root: &Path, id: &str) -> Result<PathBuf, StoreError> {
    std::fs::create_dir_all(root).map_err(|e| io_error(root, e))?;
    let path = root.join(id);
    match std::fs::create_dir(&path) {
        Ok(()) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(StoreError::Exists(id.to_string()))
        }
        Err(e) => Err(io_error(&path, e)),
    }
}

/// `<repo>/.onerig/runs`.
pub fn runs_root(repo: &Path) -> PathBuf {
    repo.join(".onerig").join("runs")
}

/// One run's directory, `<repo>/.onerig/runs/<run id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunDir {
    path: PathBuf,
}

impl RunDir {
    pub fn create(repo: &Path, run_id: &str) -> Result<RunDir, StoreError> {
        let path = create_sub_dir(&runs_root(repo), run_id)?;
        Ok(RunDir { path })
    }

    pub fn open(repo: &Path, run_id: &str) -> Result<RunDir, StoreError> {
        let path = open_dir(runs_root(repo).join(run_id), run_id)?;
        Ok(RunDir { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn handover_path(&self, task_index: usize, attempt: u32) -> PathBuf {
        self.archive_path(task_index, attempt, "")
    }

    /// The short prompt a resumed worker got, archived beside its hand-over.
    pub fn resumed_path(&self, task_index: usize, attempt: u32) -> PathBuf {
        self.archive_path(task_index, attempt, ".resumed")
    }

    /// The hand-over a fresh session got after the resumed one overflowed,
    /// beside the attempt's own: `handover-<task>-<attempt>.cold.md`.
    pub fn cold_handover_path(&self, task_index: usize, attempt: u32) -> PathBuf {
        self.handover_path(task_index, attempt)
            .with_extension("cold.md")
    }

    fn archive_path(&self, task_index: usize, attempt: u32, kind: &str) -> PathBuf {
        self.path
            .join(format!("handover-{task_index}-{attempt}{kind}.md"))
    }

    pub fn raw_log_path(&self, job_seq: u64) -> PathBuf {
        self.path.join(format!("raw-{job_seq}.log"))
    }

    /// The previous attempt's whole text, kept beside the state's tail.
    pub fn last_output_path(&self) -> PathBuf {
        self.path.join("last-output.txt")
    }

    /// The failed check's whole output, kept beside its issue note.
    pub fn last_check_path(&self) -> PathBuf {
        self.path().join("last-check.txt")
    }

    fn state_path(&self) -> PathBuf {
        self.path.join("state.json")
    }

    fn plan_path(&self) -> PathBuf {
        self.path.join("plan.json")
    }

    /// Replaces `state.json` atomically: a reader sees the old or the new file.
    pub fn write_state(&self, state: &State) -> Result<(), StoreError> {
        write_atomically(&self.state_path(), state)
    }

    pub fn read_state(&self) -> Result<State, StoreError> {
        let path = self.state_path();
        let value: serde_json::Value = read_json(&path)?;
        let found = value
            .get("v")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if found != u64::from(STATE_VERSION) {
            return Err(StoreError::Version { path, found });
        }
        serde_json::from_value(value).map_err(|e| format_error(&path, e))
    }

    pub fn write_plan(&self, plan: &Plan) -> Result<(), StoreError> {
        write_atomically(&self.plan_path(), plan)
    }

    pub fn read_plan(&self) -> Result<Plan, StoreError> {
        read_json(&self.plan_path())
    }

    pub fn append_log(&self, record: &LogRecord) -> Result<(), StoreError> {
        append_jsonl(&self.path.join("log.jsonl"), record)
    }

    pub fn read_log(&self) -> Result<Vec<LogRecord>, StoreError> {
        read_jsonl(&self.path.join("log.jsonl"))
    }
}

fn write_atomically(path: &Path, value: &impl Serialize) -> Result<(), StoreError> {
    let text = serde_json::to_string_pretty(value).map_err(|e| format_error(path, e))?;
    write_text_atomically(path, &text).map_err(|e| io_error(path, e))
}

/// Replaces `path` atomically with `text`, appending a trailing newline if absent.
pub fn write_text_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let temporary = PathBuf::from(tmp_name);
    let mut file = File::create(&temporary)?;
    file.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        file.write_all(b"\n")?;
    }
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

/// Replaces `path` atomically through a temporary file whose name is unique to
/// this process and this call, so two writers cannot share one temporary.
pub(crate) fn write_text_atomically_unique(path: &Path, text: &str) -> std::io::Result<()> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| std::io::Error::other(error.to_string()))?;
    let suffix: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let temporary = path.with_extension(format!("tmp-{}-{suffix}", std::process::id()));
    let mut file = File::create(&temporary)?;
    file.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        file.write_all(b"\n")?;
    }
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, StoreError> {
    let text = std::fs::read_to_string(path).map_err(|e| io_error(path, e))?;
    serde_json::from_str(&text).map_err(|e| format_error(path, e))
}

/// Reads newline-delimited JSON records, returning empty if `path` does not exist.
pub(crate) fn read_jsonl<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>, StoreError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_error(path, e)),
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).map_err(|e| format_error(path, e)))
        .collect()
}

/// Directory entry names inside `root`, sorted descending; empty if `root` does not exist.
pub(crate) fn sorted_entries(root: &Path) -> Result<Vec<String>, StoreError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_error(root, e)),
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    Ok(ids)
}

/// The newest run whose state can be read, whatever its phase. Runs that
/// cannot be read are skipped.
pub fn latest_run(repo: &Path) -> Result<Option<State>, StoreError> {
    for id in sorted_entries(&runs_root(repo))? {
        if let Ok(state) = RunDir::open(repo, &id).and_then(|dir| dir.read_state()) {
            return Ok(Some(state));
        }
    }
    Ok(None)
}

/// The greatest run id whose phase is neither done nor failed. Runs that
/// cannot be read are skipped.
pub fn latest_resumable(repo: &Path) -> Result<Option<String>, StoreError> {
    Ok(resumable_runs(repo)?.into_iter().next())
}

/// Every run id whose phase is neither done nor failed, newest first.
/// Runs that cannot be read are skipped.
pub fn resumable_runs(repo: &Path) -> Result<Vec<String>, StoreError> {
    Ok(sorted_entries(&runs_root(repo))?
        .into_iter()
        .filter(|id| is_resumable(repo, id))
        .collect())
}

/// Every readable run state of the folder, newest first.
pub fn runs(repo: &Path) -> Result<Vec<State>, StoreError> {
    Ok(sorted_entries(&runs_root(repo))?
        .into_iter()
        .filter_map(|id| {
            RunDir::open(repo, &id)
                .and_then(|dir| dir.read_state())
                .ok()
        })
        .collect())
}

fn is_resumable(repo: &Path, run_id: &str) -> bool {
    RunDir::open(repo, run_id)
        .and_then(|dir| dir.read_state())
        .is_ok_and(|state| !matches!(state.phase, Phase::Done | Phase::Failed))
}

/// The newest run whose state has a plain-folder snapshot, whatever its phase.
/// Runs that cannot be read or have no snapshot are skipped.
pub fn latest_plain_run(folder: &Path) -> Result<Option<State>, StoreError> {
    for id in sorted_entries(&runs_root(folder))? {
        let Some(state) = RunDir::open(folder, &id)
            .and_then(|dir| dir.read_state())
            .ok()
        else {
            continue;
        };
        if !state.shadow_branch.is_empty() {
            return Ok(Some(state));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LockError {
    #[error("another onerig process is working on this run (lock {})", path.display())]
    Held { path: PathBuf },
    #[error(
        "process group {pgid}, started by an earlier onerig process, still exists and may still \
         be editing the files; stop it and try again (lock {})",
        path.display()
    )]
    OrphanGroup { pgid: i32, path: PathBuf },
    #[error("cannot use the lock file {}: {message}", path.display())]
    Io { path: PathBuf, message: String },
}

#[derive(Debug, Serialize, Deserialize)]
struct LockContent {
    pid: u32,
    pgid: Option<i32>,
}

/// Exclusive hold on a run, released by the kernel however the process ends.
#[derive(Debug)]
pub struct Lock {
    /// `None` only while `drop` closes it.
    file: Option<File>,
    path: PathBuf,
}

/// The lock files this process itself holds. A record lock belongs to the
/// process, so a second descriptor would take it again instead of reporting
/// `Held`; this keeps one lock per path inside the process.
fn held_paths() -> &'static Mutex<BTreeSet<PathBuf>> {
    static HELD: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// Takes the file's exclusive lock without blocking. On Unix this is a POSIX
/// record lock, not `flock`: a lock on an open file description is inherited
/// by a forked or spawned child, so a lock dropped just before the child execs
/// still looks held, and one tab reopening a session while another spawns a
/// harness fails; a record lock belongs to the process and no child inherits
/// it.
fn lock_exclusively(file: &File) -> Result<(), std::fs::TryLockError> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;

        // SAFETY: all-zero is a valid `flock`; the type and origin are filled
        // in here, and the range 0 to end of file is the whole file.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        lock.l_whence = libc::SEEK_SET as _;
        // SAFETY: `F_SETLK` reads the `flock` just filled in, takes no other
        // pointer, and the descriptor stays open for the call.
        match unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock) } {
            0 => Ok(()),
            _ => refused_lock(std::io::Error::last_os_error()),
        }
    }
    #[cfg(not(unix))]
    {
        file.try_lock()
    }
}

/// A refused record lock: another process holds the file.
#[cfg(unix)]
fn refused_lock(error: std::io::Error) -> Result<(), std::fs::TryLockError> {
    match error.raw_os_error() {
        Some(libc::EAGAIN | libc::EACCES) => Err(std::fs::TryLockError::WouldBlock),
        _ => Err(std::fs::TryLockError::Error(error)),
    }
}

/// The process group recorded in the lock file, if it holds one.
fn read_lock_pgid(file: &mut File) -> Option<i32> {
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    serde_json::from_str::<LockContent>(&text).ok()?.pgid
}

/// Records this process and its running child's group in the lock file.
fn write_lock_content(file: &mut File, path: &Path, pgid: Option<i32>) -> Result<(), LockError> {
    let content = LockContent {
        pid: std::process::id(),
        pgid,
    };
    let text = serde_json::to_string(&content).unwrap_or_default();
    let mut write = || -> std::io::Result<()> {
        file.seek(SeekFrom::Start(0))?;
        file.write_all(text.as_bytes())?;
        file.set_len(text.len() as u64)?;
        file.sync_data()
    };
    write().map_err(|e| LockError::Io {
        path: path.to_path_buf(),
        message: e.to_string(),
    })
}

impl Lock {
    pub fn acquire(run_dir: &RunDir) -> Result<Lock, LockError> {
        Self::acquire_file(run_dir.path().join("lock"))
    }

    /// Takes an exclusive non-blocking lock on an arbitrary lock file path.
    pub fn acquire_file(path: PathBuf) -> Result<Lock, LockError> {
        let lock_io = |e: std::io::Error| LockError::Io {
            path: path.clone(),
            message: e.to_string(),
        };
        // Held across the checks below, so one path never gets two holders in
        // this process.
        let mut held = held_paths()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if held.contains(&path) {
            return Err(LockError::Held { path });
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(lock_io)?;
        if let Err(error) = lock_exclusively(&file) {
            return Err(match error {
                std::fs::TryLockError::WouldBlock => LockError::Held { path },
                std::fs::TryLockError::Error(error) => lock_io(error),
            });
        }
        if let Some(pgid) = read_lock_pgid(&mut file).filter(|&pgid| group_exists(pgid)) {
            return Err(LockError::OrphanGroup { pgid, path });
        }
        write_lock_content(&mut file, &path, None)?;
        held.insert(path.clone());
        Ok(Lock {
            file: Some(file),
            path,
        })
    }

    /// Records the running child's process group, or `None` once it is reaped.
    pub fn set_pgid(&mut self, pgid: Option<i32>) -> Result<(), LockError> {
        let Some(file) = self.file.as_mut() else {
            return Err(LockError::Io {
                path: self.path.clone(),
                message: "the lock file is closed".to_string(),
            });
        };
        write_lock_content(file, &self.path, pgid)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // The path leaves the table as the descriptor goes, under the same
        // lock an acquire takes, so no acquire sees a path gone while its
        // record lock is still held by this process.
        let mut held = held_paths()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.remove(&self.path);
        self.file.take();
    }
}

/// Signal 0 checks that a process group exists without touching it.
#[cfg(unix)]
fn group_exists(pgid: i32) -> bool {
    // 0 would address this process's own group and 1 every process.
    if pgid <= 1 {
        return false;
    }
    // SAFETY: kill with signal 0 sends nothing; it only checks the target.
    let result = unsafe { libc::kill(-pgid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// On Windows the recorded id is a process id, and a whole-word match keeps
/// `123` from matching the row of `1234`.
#[cfg(windows)]
fn group_exists(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    let filter = format!("PID eq {pid}");
    let Ok(output) = Command::new("tasklist")
        .args(["/FI", &filter, "/NH"])
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let id = pid.to_string();
    text.split(|c: char| !c.is_ascii_digit())
        .any(|word| word == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::FailureKind;
    use serde_json::json;

    // These are the log lines the design document shows; other tools and the
    // plain output depend on them.
    #[test]
    fn log_records_have_the_documented_shape() {
        let harness = LogRecord {
            ts: 1_763_929_001_000,
            task: Some(1),
            attempt: Some(1),
            lane: Some("deepseek".into()),
            entry: LogEntry::Harness(HarnessEvent::Tool {
                name: "edit".into(),
                detail: "src/http.rs".into(),
            }),
        };
        let policy = LogRecord {
            ts: 1_763_929_090_001,
            task: Some(1),
            attempt: None,
            lane: None,
            entry: LogEntry::Policy(PolicyEvent::LaneExhausted {
                lane: "deepseek".into(),
                until: None,
            }),
        };

        assert_eq!(
            serde_json::to_value(&harness).unwrap(),
            json!({ "ts": 1_763_929_001_000u64, "task": 1, "attempt": 1, "lane": "deepseek",
                    "kind": "harness", "data": { "type": "tool", "name": "edit", "detail": "src/http.rs" } })
        );
        assert_eq!(
            serde_json::to_value(&policy).unwrap(),
            json!({ "ts": 1_763_929_090_001u64, "task": 1,
                    "kind": "policy", "data": { "type": "lane_exhausted", "lane": "deepseek", "until": null } })
        );
    }

    #[test]
    fn a_lane_selected_entry_names_the_routing_mode_only_when_it_is_not_order() {
        let plain = PolicyEvent::LaneSelected {
            lane: "w1".into(),
            manual: false,
            routing: None,
        };
        let smart = PolicyEvent::LaneSelected {
            lane: "w1".into(),
            manual: false,
            routing: Some(crate::config::Routing::Smart),
        };

        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({ "type": "lane_selected", "lane": "w1", "manual": false })
        );
        assert_eq!(
            serde_json::to_value(&smart).unwrap(),
            json!({ "type": "lane_selected", "lane": "w1", "manual": false,
                    "routing": "smart" })
        );
    }

    #[test]
    fn a_log_record_survives_a_round_trip() {
        let record = LogRecord {
            ts: 5,
            task: Some(2),
            attempt: Some(3),
            lane: Some("gemini".into()),
            entry: LogEntry::Outcome(Outcome::Failed {
                kind: FailureKind::Quota,
                message: "empty".into(),
                reset_at: Some(9),
            }),
        };

        let line = serde_json::to_string(&record).unwrap();

        assert_eq!(serde_json::from_str::<LogRecord>(&line).unwrap(), record);
    }

    #[test]
    fn a_paused_state_reads_back_with_optional_fields_absent() {
        let text = json!({
            "v": 1, "run_id": "20261123-201500-a1f3", "goal": "g", "updated_at": 1,
            "repo": "/r", "worktree": "/w", "branch": "onerig/20261123-201500-a1f3",
            "phase": "paused",
            "paused": { "reason": "no_lane", "resume_phase": "executing", "message": "m" },
            "task_index": 2, "task_base": "3f2a", "attempt": 2, "attempts_used": 2,
            "lane": "deepseek", "unknown_streak": 0, "skipped": [], "last_end": "quota",
            "approved": false, "issues": [], "last_output_tail": "", "job_seq": 7,
            "lanes": { "deepseek": { "exhausted": true, "exhausted_until": null }, "gemini": {} }
        });

        let state: State = serde_json::from_value(text).unwrap();

        assert_eq!(state.phase, Phase::Paused);
        assert_eq!(state.paused.as_ref().unwrap().reason, PauseReason::NoLane);
        assert_eq!(state.paused.as_ref().unwrap().until, None);
        assert_eq!(state.last_end, Some(LastEnd::Quota));
        assert!(state.lanes["deepseek"].exhausted);
        assert_eq!(state.lanes["gemini"], LaneMark::default());
    }

    #[test]
    fn a_state_without_last_steps_still_loads() {
        let text = json!({
            "v": 1, "run_id": "20261123-201500-a1f3", "goal": "g", "updated_at": 1,
            "repo": "/r", "worktree": "/w", "branch": "onerig/20261123-201500-a1f3",
            "phase": "executing",
            "task_index": 1, "task_base": "3f2a", "attempt": 1, "attempts_used": 1,
            "lane": "deepseek", "unknown_streak": 0, "skipped": [], "last_end": "quota",
            "approved": false, "issues": [], "last_output_tail": "", "job_seq": 1,
            "lanes": {}
        });

        let state: State = serde_json::from_value(text).unwrap();

        assert!(state.last_steps.is_empty());
        assert!(state.session.is_none());
        assert!(state.last_worker_session.is_none());
        assert!(state.usage.is_empty());
        assert_eq!(state.cost_allowance_micros, None);
    }

    #[test]
    fn a_last_worker_session_reads_back_and_is_absent_when_unset() {
        let mut state = sample_state("r1", Phase::Paused);
        let without = serde_json::to_value(&state).unwrap();
        assert!(without.get("last_worker_session").is_none());

        state.last_worker_session = Some(WorkerSession {
            lane: "deepseek".into(),
            account: Some("work".into()),
            id: "ses_1".into(),
        });
        let value = serde_json::to_value(&state).unwrap();
        assert_eq!(
            value["last_worker_session"],
            json!({ "lane": "deepseek", "account": "work", "id": "ses_1" })
        );
        let back: State = serde_json::from_value(value).unwrap();
        assert_eq!(back.last_worker_session, state.last_worker_session);
    }

    #[test]
    fn a_session_stored_before_accounts_still_loads() {
        let session: TaskSession =
            serde_json::from_value(json!({ "lane": "w1", "id": "ses_1" })).unwrap();

        assert_eq!(session.account, None);
        assert_eq!(session.usage, Usage::default());
    }

    #[test]
    fn usage_totals_add_tokens_cost_and_unpriced_jobs() {
        let mut totals = UsageTotals::default();
        totals.add_job(
            &Usage {
                input: 10,
                output: 20,
                cache_read: 30,
                cache_write: 40,
                cost_micros: Some(1_000),
            },
            Some(1_000),
        );
        totals.add_job(
            &Usage {
                input: 1,
                output: 2,
                cache_read: 0,
                cache_write: 0,
                cost_micros: None,
            },
            None,
        );

        assert_eq!(
            totals,
            UsageTotals {
                input: 11,
                output: 22,
                cache_read: 30,
                cache_write: 40,
                cost_micros: 1_000,
                unpriced: 1,
            }
        );
        assert_eq!(
            totals.summary(),
            "in 11 out 22 (cache 30 read) $0.00 + 1 job unpriced"
        );
        assert_eq!(money(420_000), "$0.42");
    }

    #[test]
    fn state_usage_and_cost_allowance_round_trip() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let mut state = sample_state("r1", Phase::Executing);
        state.usage.insert(
            "deepseek".into(),
            UsageTotals {
                input: 10,
                output: 20,
                cache_read: 30,
                cache_write: 40,
                cost_micros: 500,
                unpriced: 2,
            },
        );
        state.cost_allowance_micros = Some(5_000_000);

        dir.write_state(&state).unwrap();

        assert_eq!(dir.read_state().unwrap(), state);
    }

    fn sample_state(run_id: &str, phase: Phase) -> State {
        State {
            v: STATE_VERSION,
            run_id: run_id.into(),
            goal: "g".into(),
            updated_at: 1,
            repo: "/r".into(),
            worktree: "/w".into(),
            branch: format!("onerig/{run_id}"),
            in_place: false,
            branch_given: false,
            shadow_branch: String::new(),
            shadow_start: String::new(),
            phase,
            paused: None,
            task_index: None,
            task_base: None,
            task_head: None,
            attempt: None,
            attempts_used: 0,
            lane: None,
            unknown_streak: 0,
            skipped: vec![],
            last_end: None,
            approved: false,
            issues: vec![],
            revised_diff: None,
            last_output_tail: String::new(),
            last_steps: vec![],
            session: None,
            last_worker_session: None,
            job_seq: 0,
            lanes: BTreeMap::new(),
            usage: BTreeMap::new(),
            cost_allowance_micros: None,
            run_roles: None,
            run_profile: None,
            kibitz: None,
            base_commit: None,
            worktree_ready: false,
        }
    }

    #[test]
    fn a_run_id_is_the_utc_date_and_time_plus_four_hex_digits() {
        let id = run_id(1_795_464_900_000, 4242);

        assert!(id.starts_with("20261123-201500-"), "{id}");
        assert_eq!(id.len(), "20261123-201500-a1f3".len());
        assert!(id[16..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn run_ids_get_calendar_edges_right() {
        let cases = [
            (0, "19700101-000000"),
            (1_709_210_096_000, "20240229-123456"),
            (1_767_225_599_000, "20251231-235959"),
            (1_767_225_600_000, "20260101-000000"),
            (4_107_542_400_000, "21000301-000000"),
        ];

        for (ms, expected) in cases {
            assert_eq!(&run_id(ms, 1)[..15], expected, "{ms}");
        }
    }

    #[test]
    fn run_ids_from_two_processes_in_the_same_second_differ() {
        assert_ne!(
            run_id(1_795_464_900_123, 100),
            run_id(1_795_464_900_123, 101)
        );
    }

    #[test]
    fn is_run_id_accepts_only_the_form_run_id_makes() {
        assert!(is_run_id(&run_id(1_795_464_900_000, 4242)));

        for text in [
            "../x",
            "20261201-101500",
            "20261201-101500-AB12",
            "20261201-101500-ab123",
            "20261201101500-ab12",
            "20261201-101500-ab12-extra",
            "20261201x101500-ab12",
            "20261201-101500xab12",
            "x0261201-101500-ab12",
        ] {
            assert!(!is_run_id(text), "{text}");
        }
    }

    #[test]
    fn run_id_ms_names_the_second_the_id_was_made() {
        let t = 1_795_464_901_123;
        assert_eq!(run_id_ms(&run_id(t, 7)), Some(t - t % 1000));
    }

    #[test]
    fn run_id_ms_refuses_impossible_dates_and_times() {
        assert_eq!(run_id_ms("20261332-101500-ab12"), None);
        assert_eq!(run_id_ms("20261201-246000-ab12"), None);
        assert_eq!(run_id_ms("../x"), None);
    }

    #[test]
    fn times_print_as_utc_clock_time() {
        assert_eq!(format_time(1_795_464_901_999), "20:15:01");
        assert_eq!(format_time(0), "00:00:00");
    }

    #[test]
    fn local_time_prints_the_date_and_moves_with_the_offset() {
        let utc = local_time_text_with_offset(1_795_464_901_999, 0);
        let ahead = local_time_text_with_offset(1_795_464_901_999, 2 * 3600);
        let behind = local_time_text_with_offset(1_795_464_901_999, -5 * 3600);

        assert_eq!(utc, "2026-11-23 20:15");
        assert_eq!(ahead, "2026-11-23 22:15");
        assert_eq!(behind, "2026-11-23 15:15");
        assert_eq!(local_time_text_with_offset(1_795_464_901_999, 0), utc);
    }

    #[test]
    fn a_run_directory_is_created_once_and_opened_after() {
        let repo = tempfile::tempdir().unwrap();

        let created = RunDir::create(repo.path(), "r1").unwrap();

        assert!(created.path().ends_with(".onerig/runs/r1"));
        assert_eq!(
            RunDir::create(repo.path(), "r1"),
            Err(StoreError::Exists("r1".into()))
        );
        assert_eq!(RunDir::open(repo.path(), "r1").unwrap(), created);
        assert_eq!(
            RunDir::open(repo.path(), "r2"),
            Err(StoreError::NoRun("r2".into()))
        );
    }

    #[test]
    fn run_files_are_named_as_documented() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();

        assert_eq!(
            dir.handover_path(2, 3).file_name().unwrap(),
            "handover-2-3.md"
        );
        assert_eq!(
            dir.resumed_path(2, 3).file_name().unwrap(),
            "handover-2-3.resumed.md"
        );
        assert_eq!(
            dir.cold_handover_path(3, 2).file_name().unwrap(),
            "handover-3-2.cold.md"
        );
        assert_eq!(dir.cold_handover_path(3, 2).parent(), Some(dir.path()));
        assert_eq!(dir.raw_log_path(7).file_name().unwrap(), "raw-7.log");
    }

    #[test]
    fn state_and_plan_are_written_and_read_back() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let mut state = sample_state("r1", Phase::Executing);
        state.session = Some(TaskSession {
            lane: "deepseek".into(),
            id: "ses_1".into(),
            account: Some("work".into()),
            usage: Usage::default(),
        });
        state.last_worker_session = Some(WorkerSession {
            lane: "deepseek".into(),
            account: Some("work".into()),
            id: "ses_1".into(),
        });
        let plan = Plan {
            branch: None,
            tasks: vec![],
        };

        dir.write_state(&state).unwrap();
        dir.write_plan(&plan).unwrap();

        assert_eq!(dir.read_state().unwrap(), state);
        assert_eq!(dir.read_plan().unwrap(), plan);
        assert!(!dir.path().join("state.json.tmp").exists());
    }

    #[test]
    fn a_state_of_another_version_is_refused() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let mut value = serde_json::to_value(sample_state("r1", Phase::Done)).unwrap();
        value["v"] = json!(2);
        std::fs::write(dir.path().join("state.json"), value.to_string()).unwrap();

        assert!(matches!(
            dir.read_state(),
            Err(StoreError::Version { found: 2, .. })
        ));
    }

    #[test]
    fn a_damaged_state_is_a_format_error() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        std::fs::write(dir.path().join("state.json"), "{\"v\": 1}").unwrap();

        assert!(matches!(dir.read_state(), Err(StoreError::Format { .. })));
    }

    #[test]
    fn log_records_are_appended_one_per_line() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let record = |tasks| LogRecord {
            ts: 1,
            task: None,
            attempt: None,
            lane: None,
            entry: LogEntry::State(StateEvent::Plan {
                tasks,
                titles: vec![],
            }),
        };

        dir.append_log(&record(1)).unwrap();
        dir.append_log(&record(2)).unwrap();

        assert_eq!(dir.read_log().unwrap(), [record(1), record(2)]);
        assert_eq!(
            RunDir::create(repo.path(), "r2")
                .unwrap()
                .read_log()
                .unwrap(),
            []
        );
    }

    #[test]
    fn the_latest_resumable_run_skips_finished_and_unreadable_runs() {
        let repo = tempfile::tempdir().unwrap();
        for (id, phase) in [
            ("r1", Phase::Paused),
            ("r2", Phase::Executing),
            ("r3", Phase::Done),
            ("r5", Phase::Failed),
        ] {
            RunDir::create(repo.path(), id)
                .unwrap()
                .write_state(&sample_state(id, phase))
                .unwrap();
        }
        RunDir::create(repo.path(), "r4").unwrap();

        assert_eq!(latest_resumable(repo.path()).unwrap(), Some("r2".into()));
    }

    #[test]
    fn resumable_runs_lists_every_unfinished_run_newest_first() {
        let repo = tempfile::tempdir().unwrap();
        for (id, phase) in [
            ("r1", Phase::Paused),
            ("r2", Phase::Executing),
            ("r3", Phase::Done),
            ("r5", Phase::Failed),
        ] {
            RunDir::create(repo.path(), id)
                .unwrap()
                .write_state(&sample_state(id, phase))
                .unwrap();
        }

        assert_eq!(
            resumable_runs(repo.path()).unwrap(),
            vec!["r2".to_string(), "r1".to_string()]
        );
        let states = runs(repo.path()).unwrap();
        assert_eq!(states.len(), 4);
        assert_eq!(states[0].run_id, "r5", "newest first");
        assert!(states.iter().any(|state| state.run_id == "r3"));
    }

    #[test]
    fn no_runs_means_nothing_to_resume() {
        let repo = tempfile::tempdir().unwrap();

        assert_eq!(latest_resumable(repo.path()).unwrap(), None);
    }

    #[test]
    fn the_latest_run_is_the_newest_readable_state() {
        let repo = tempfile::tempdir().unwrap();
        assert_eq!(latest_run(repo.path()).unwrap(), None);

        for (id, phase) in [("r1", Phase::Done), ("r2", Phase::Paused)] {
            RunDir::create(repo.path(), id)
                .unwrap()
                .write_state(&sample_state(id, phase))
                .unwrap();
        }
        // Newer, but with no state to read: skipped.
        RunDir::create(repo.path(), "r3").unwrap();

        assert_eq!(latest_run(repo.path()).unwrap().unwrap().run_id, "r2");
    }

    fn lock_content(dir: &RunDir) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("lock")).unwrap()).unwrap()
    }

    /// A descriptor copied into a child that survives `exec` (a child holds
    /// one between fork and exec) must not keep a dropped lock held.
    #[cfg(unix)]
    #[test]
    fn a_child_holding_a_copy_of_the_lock_file_does_not_keep_the_lock() {
        use std::os::fd::AsRawFd;

        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let lock = Lock::acquire(&dir).unwrap();

        // `dup`, with close-on-exec cleared, is a copy the child keeps after
        // `exec`: it holds the lock file open for as long as it runs.
        // SAFETY: `dup` and `fcntl` only read and copy the open descriptor.
        let inherited = unsafe { libc::dup(lock.file.as_ref().unwrap().as_raw_fd()) };
        assert!(inherited >= 0);
        // SAFETY: `inherited` is open here; 0 clears FD_CLOEXEC.
        unsafe { libc::fcntl(inherited, libc::F_SETFD, 0) };
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("1")
            .spawn()
            .unwrap();

        drop(lock);
        let reacquired = Lock::acquire(&dir);

        // SAFETY: the copy was made here and is not used again.
        unsafe { libc::close(inherited) };
        let _ = child.kill();
        let _ = child.wait();

        assert!(
            reacquired.is_ok(),
            "a child's copy of the descriptor kept the lock: {:?}",
            reacquired.err()
        );
    }

    /// Another process holding the file is reported as held, not as an error.
    #[cfg(unix)]
    #[test]
    fn a_lock_held_by_another_process_is_reported_held() {
        use std::ffi::CString;
        use std::io::Read;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;

        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let path = dir.path().join("lock");
        // Made before the fork, so the child only opens and locks it.
        File::create(&path).unwrap();
        let lock_path = CString::new(path.to_str().unwrap()).unwrap();
        let (ready, mut notify) = UnixStream::pair().unwrap();
        notify
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let ready_fd = ready.as_raw_fd();
        // SAFETY: sysconf only reads a limit; it runs before the fork.
        let max_fd = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) }.clamp(256, 65_536) as i32;

        // SAFETY: the child below only opens, locks, writes, closes and exits
        // through libc; it allocates nothing and touches no Rust state.
        let child = unsafe { libc::fork() };
        assert!(child >= 0, "fork failed");
        if child == 0 {
            // SAFETY: `lock_path` and `ready_fd` were made before the fork.
            unsafe {
                let fd = libc::open(lock_path.as_ptr(), libc::O_RDWR);
                if fd >= 0 {
                    // SAFETY: all-zero is a valid `flock` for a write lock on
                    // the whole file.
                    let mut lock: libc::flock = std::mem::zeroed();
                    lock.l_type = libc::F_WRLCK as _;
                    lock.l_whence = libc::SEEK_SET as _;
                    if libc::fcntl(fd, libc::F_SETLK, &lock) == 0 {
                        let byte = [1u8];
                        libc::write(ready_fd, byte.as_ptr().cast(), 1);
                        // The fork copied every descriptor of the test process,
                        // other tests' sockets and locks too; holding them while
                        // paused would make those tests see a live holder.
                        for other in 3..max_fd {
                            if other != fd {
                                libc::close(other);
                            }
                        }
                        libc::pause();
                    }
                }
                libc::_exit(1);
            }
        }

        let mut byte = [0u8; 1];
        Read::read_exact(&mut notify, &mut byte).expect("the holder never reported its lock");
        let attempt = Lock::acquire_file(path.clone());
        assert!(
            matches!(attempt, Err(LockError::Held { .. })),
            "{:?}",
            attempt.map(|_| ())
        );

        // SAFETY: `child` is this test's own child and has not been reaped.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert!(
            Lock::acquire_file(path).is_ok(),
            "the lock outlived the holder"
        );
    }

    #[test]
    fn a_held_lock_refuses_a_second_holder_until_it_is_dropped() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();

        let first = Lock::acquire(&dir).unwrap();

        assert!(matches!(Lock::acquire(&dir), Err(LockError::Held { .. })));
        drop(first);
        // Other tests fork children in parallel; a child between fork and exec
        // briefly holds a copy of the descriptor, and with it the lock.
        let reacquired = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            Lock::acquire(&dir).is_ok()
        });
        assert!(reacquired);
    }

    #[test]
    fn the_lock_records_the_pid_and_the_childs_group() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let lock = Lock::acquire(&dir).unwrap();
        drop(lock);

        assert_eq!(
            lock_content(&dir),
            json!({ "pid": std::process::id(), "pgid": null })
        );

        // Other tests fork children in parallel; a child between fork and exec
        // briefly holds a copy of the descriptor, and with it the lock.
        let mut lock = (0..200)
            .find_map(|_| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                Lock::acquire(&dir).ok()
            })
            .expect("the lock is free again");
        lock.set_pgid(Some(12345)).unwrap();
        drop(lock);
        assert_eq!(
            lock_content(&dir),
            json!({ "pid": std::process::id(), "pgid": 12345 })
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_recorded_group_that_still_exists_is_reported_not_signalled() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        // SAFETY: getpgrp has no preconditions.
        let own_group = unsafe { libc::getpgrp() };
        std::fs::write(
            dir.path().join("lock"),
            json!({ "pid": 1, "pgid": own_group }).to_string(),
        )
        .unwrap();

        let result = Lock::acquire(&dir);

        assert!(matches!(result, Err(LockError::OrphanGroup { pgid, .. }) if pgid == own_group));
    }

    #[cfg(windows)]
    #[test]
    fn a_running_process_id_counts_as_existing_and_a_freed_one_does_not() {
        assert!(group_exists(std::process::id() as i32));
        assert!(!group_exists(2_000_000_000));
    }

    #[test]
    fn a_recorded_group_that_is_gone_is_cleared() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        std::fs::write(
            dir.path().join("lock"),
            json!({ "pid": 1, "pgid": 2_000_000_000 }).to_string(),
        )
        .unwrap();

        let lock = Lock::acquire(&dir).unwrap();
        drop(lock);

        assert_eq!(lock_content(&dir)["pgid"], json!(null));
    }

    #[test]
    fn a_state_without_a_version_is_refused_as_version_zero() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        std::fs::write(dir.path().join("state.json"), "{}").unwrap();

        assert!(matches!(
            dir.read_state(),
            Err(StoreError::Version { found: 0, .. })
        ));
    }

    #[test]
    fn a_shorter_lock_content_replaces_a_longer_one_completely() {
        let repo = tempfile::tempdir().unwrap();
        let dir = RunDir::create(repo.path(), "r1").unwrap();
        let mut lock = Lock::acquire(&dir).unwrap();

        lock.set_pgid(Some(1_234_567)).unwrap();
        lock.set_pgid(None).unwrap();
        drop(lock);

        assert_eq!(lock_content(&dir)["pgid"], json!(null));
    }

    #[cfg(unix)]
    #[test]
    fn only_a_real_process_group_counts_as_existing() {
        // SAFETY: getpgrp has no preconditions.
        let own_group = unsafe { libc::getpgrp() };
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let child_pid = child.id() as i32;

        let results = [
            group_exists(0),
            group_exists(1),
            group_exists(own_group),
            group_exists(child_pid),
        ];
        child.kill().unwrap();
        child.wait().unwrap();

        // The child shares this process's group, so no group has its pid as id.
        assert_eq!(results, [false, false, true, false]);
    }

    #[test]
    fn utc_timestamps_parse_to_milliseconds_and_round_trip_with_the_run_id_date() {
        assert_eq!(
            parse_utc_ms("2026-11-23T20:15:00Z"),
            Some(1_795_464_900_000)
        );
        assert_eq!(
            parse_utc_ms("2024-02-29T12:34:56Z"),
            Some(1_709_210_096_000)
        );
        assert_eq!(parse_utc_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_utc_ms("2100-03-01T00:00:00Z"),
            Some(4_107_542_400_000)
        );
        assert_eq!(
            &run_id(parse_utc_ms("2026-01-01T00:00:00Z").unwrap(), 1)[..15],
            "20260101-000000"
        );
    }

    #[test]
    fn other_timestamp_forms_are_refused() {
        for text in [
            "",
            "2026-11-23 20:15:00Z",
            "2026-11-23T20:15:00",
            "2026-13-01T00:00:00Z",
            "2026-11-23T24:00:00Z",
            "2026-11-32T00:00:00Z",
            "2026-1x-23T20:15:00Z",
            "1969-12-31T23:59:59Z",
        ] {
            assert_eq!(parse_utc_ms(text), None, "{text}");
        }
    }

    #[test]
    fn write_text_atomically_normalizes_trailing_newline_and_io_error_is_io_variant() {
        let dir = tempfile::tempdir().unwrap();
        let no_nl = dir.path().join("a.txt");
        let has_nl = dir.path().join("b.txt");
        write_text_atomically(&no_nl, "hi").unwrap();
        write_text_atomically(&has_nl, "hi\n").unwrap();
        assert_eq!(std::fs::read_to_string(&no_nl).unwrap(), "hi\n");
        assert_eq!(std::fs::read_to_string(&has_nl).unwrap(), "hi\n");

        let err = read_json::<serde_json::Value>(&dir.path().join("missing.json")).unwrap_err();
        assert!(matches!(err, StoreError::Io { .. }));
    }
}
