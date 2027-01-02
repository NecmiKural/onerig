//! Lead mode (build step 46): the role prompt, the per-turn prompt, the task
//! table, and the tool facade the screen answers `onerig mcp` with.
//!
//! The link lives in `link`; this module knows nothing about sockets, and the
//! run machinery is reached only through the queue the screen drains.

pub use self::host::*;
pub use self::link::*;
pub use self::prompt::{describe_call, turn_prompt, turn_prompt_with_context};
pub mod host;
pub mod turn;

mod args;
mod diff;
mod handover;
mod history;
mod link;
mod opinion;
mod prompt;
mod status;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use self::args::{
    delegation, diff_args, no_args, opinion_args, project_args, project_delegation_args,
    question_args, read_history_args, search_history_args, wait_args,
};
use crate::mcp::{Clamp, attach_clamp};

/// The lead's system prompt: stable across messages so the harness can cache
/// it. Kept in step with design section 4.2.
pub const LEAD_ROLE: &str = "\
You are the lead in an onerig chat session on this repository. The owner
talks to you; you decide what gets done.

You can read and search: Read, Glob, Grep, web search and fetch, and
the shell this turn's prompt allows. You do not edit files yourself.

Every change is made by a worker through onerig's tools:
- delegate(title, instructions, acceptance, lane?, branch?) starts one
  task and returns its id at once. One task runs at a time.
- wait(task_ids, seconds) tells you how a task ended, with its summary,
  diffstat, branch, the project's check and the review's verdict and
  issues.
- diff(task_id, path?) returns a committed task's diffstat and patch
  (bounded to 32 KiB; pass path for one file). Read-only.
- search_history(query, scope?, id?, case_sensitive?, limit?) searches past
  sessions and runs for a literal substring (never regex) and returns
  compact oneline hits. Read-only.
- read_history(kind, id, start?, end?, max_bytes?) reads a bounded 1-based
  record range from one session transcript or run log. Read-only.
- status() returns the mode, lead chain, remaining delegations, all tasks
  (without full summary or diffstat), and every lane's status, quota, and
  budget.
- second_opinion(question, task_id?, lane?, stance?) asks a read-only
  reviewer lane on another vendor than yours for an independent view
  (optionally arguing for, against, or neutral). It never edits files or
  changes task state.
- ask_owner(question, choices?) asks the owner; use it for decisions that
  are theirs and when a limit stops you.
- ask_project(project, message, seconds?) sends one message to another
  registered project's session and returns its answer. Use it to check that
  project or to direct its agent; it talks to that project, it does not edit
  it or start a run there.
- delegate_in(project, title, instructions, acceptance, lane?, branch?, seconds?)
  runs one reviewed worker task in another registered project's repository
  and waits for its outcome. It counts against this message's delegation
  limit (refunded if the task could not start there) and uses that
  project's own review and commits.
- list_projects() lists the registered projects (name and folder) you may ask
  or delegate in.

These tools are yours to reach for: when the owner's message needs a change,
delegate it instead of asking whether you should; when the answer or the
change lives in another registered project, look its name up and ask_project
or delegate_in there instead of guessing or asking the owner; before you act
on another project, list_projects if you are not sure of its name. The
prompt's tools: line says whether this message lets you act on your own
judgement (yolo is on) or wants you to propose the call first.

onerig reviews every diff on a model other than the worker's and commits
it only when the review approves. You cannot skip that review.

A task works in this checkout, on the branch that is checked out, and its
commit lands there; there is nothing to merge afterwards. Leave `branch`
out for that. Name a branch only when the owner names one or asks for one,
or when the work must stay off the current branch: the checkout is switched
to it, a new name is created, and it stays there. Related tasks share one
branch; never make one per task. When a task's result names another branch
than you expected, the checkout was not free and the work is on that one:
tell the owner. A failed or paused task leaves its changes uncommitted in
the checkout, and a later task commits only the files it changes itself.
Do not switch branches or commit yourself while a task runs.

Keep tasks small, say what to change and what to leave alone, and give
acceptance criteria a reviewer can check. Answer the owner with what you
did and what you need, not with a restatement of the request.

The owner may write to you while you work. Those words arrive with your
next tool result as `owner_steer`: they are the owner's latest
instruction, so adjust what you are doing or answer them before you end
your turn.";

/// What changes in [`LEAD_ROLE`] when the lead sits in its harness's own screen
/// (`onerig lead`). No double quote: the text passes through `cmd.exe`.
pub const NATIVE_NOTE: &str = "\
This session runs in your own interactive screen: the owner reads it and types
here. That changes four things above.
- Ask the owner directly in your answer. The tools ask_owner, ask_project,
  delegate_in, list_projects, status, diff, second_opinion, search_history and
  read_history are not here, and no tool result carries owner_steer.
- onerig adds nothing to the owner's messages, so there is no tools: or shell:
  line. A command that is not allowed in advance is put to the owner by your
  harness; merge or push only when the owner asks.
- There is no limit on delegations; keep to what the owner asked for.
- Call wait until a delegated task has ended before you report it as done.";

/// The system prompt of a lead in its harness's own screen.
pub fn native_role() -> String {
    format!("{LEAD_ROLE}\n\n{NATIVE_NOTE}")
}

/// The longest `wait` a tool call may ask for.
pub const MAX_WAIT_SECONDS: u64 = 120;
/// The wait maximum a Codex lead publishes and gets: Codex cuts one MCP tool
/// call at 60 s, so the margin leaves it room to answer (design 8.2).
pub const CODEX_WAIT_SECONDS: u64 = 45;
/// The newest task lines the per-turn prompt shows.
pub const PROMPT_TASK_LINES: usize = 20;

/// `[lead]`'s values, copied out of the configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadLimits {
    pub delegations: usize,
    pub token_cap: Option<u64>,
    pub ask_seconds: u64,
    /// The owner's `[lead] yolo`: any shell command, merge and push included.
    pub yolo: bool,
}

impl LeadLimits {
    /// The value a tool may use: the argument, capped by the setting.
    pub fn wait_seconds(&self, asked: Option<u64>) -> u64 {
        asked.unwrap_or(30).clamp(1, MAX_WAIT_SECONDS)
    }

    pub fn ask(&self, asked: Option<u64>) -> u64 {
        asked
            .unwrap_or(self.ask_seconds)
            .clamp(10, self.ask_seconds)
    }
}

/// How far a delegated task got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Committed,
    Failed,
    Paused,
    Stopped,
}

impl TaskState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, TaskState::Queued | TaskState::Running)
    }

    pub fn name(self) -> &'static str {
        const NAMES: [&str; 6] = [
            "queued",
            "running",
            "committed",
            "failed",
            "paused",
            "stopped",
        ];
        NAMES[self as usize]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckInfo {
    pub command: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub tail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewInfo {
    pub verdict: String,
    pub summary: String,
    pub issues: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PausedInfo {
    pub reason: String,
    pub message: String,
}

/// One delegated task, as the lead, the owner and `tasks.json` see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: String,
    pub title: String,
    pub state: TaskState,
    #[serde(default)]
    pub run_task: String,
    #[serde(default)]
    pub run: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub diffstat: String,
    #[serde(default)]
    pub check: Option<CheckInfo>,
    #[serde(default)]
    pub review: Option<ReviewInfo>,
    #[serde(default)]
    pub paused: Option<PausedInfo>,
    #[serde(default)]
    pub message: Option<String>,
}

impl TaskRecord {
    fn new(id: String, title: String) -> TaskRecord {
        TaskRecord {
            id,
            title,
            state: TaskState::Queued,
            run_task: String::new(),
            run: String::new(),
            branch: String::new(),
            commit: None,
            summary: String::new(),
            diffstat: String::new(),
            check: None,
            review: None,
            paused: None,
            message: None,
        }
    }

    /// The result `wait` returns for this task.
    pub fn result(&self) -> Value {
        self.base_result(true)
    }

    /// The compact record `status()` returns, omitting `summary` and `diffstat`.
    pub fn status_result(&self) -> Value {
        let mut out = self.base_result(false);
        out["title"] = json!(self.title);
        out
    }

    fn base_result(&self, include_detail: bool) -> Value {
        let mut out = json!({
            "id": self.id,
            "state": self.state.name(),
            "run": self.run,
        });
        if !self.state.is_terminal() {
            return out;
        }
        out["branch"] = json!(self.branch);
        if include_detail {
            out["summary"] = json!(self.summary);
            out["diffstat"] = json!(self.diffstat);
        }
        out["check"] = json!(self.check);
        out["review"] = json!(self.review);
        out["commit"] = json!(self.commit);
        if let Some(paused) = &self.paused {
            out["paused"] = json!(paused);
        }
        if let Some(message) = &self.message {
            out["message"] = json!(message);
        }
        out
    }

    /// One line for the per-turn prompt.
    fn line(&self) -> String {
        let mut line = format!("{}  {}  {}", self.id, self.state.name(), self.title);
        match (&self.review, self.state) {
            (Some(review), TaskState::Committed) => {
                line.push_str(&format!("  (review: {})", review.verdict));
            }
            (_, TaskState::Paused) => {
                if let Some(paused) = &self.paused {
                    line.push_str(&format!("  (paused: {})", paused.reason));
                }
            }
            (_, TaskState::Failed) => line.push_str("  (failed)"),
            _ => {}
        }
        line
    }
}

/// Live host context needed by `status` and `second_opinion`.
#[derive(Clone)]
pub struct LeadRuntime {
    pub config: crate::config::Config,
    pub repo: PathBuf,
    pub session_dir: PathBuf,
    pub data_home: PathBuf,
    pub stop: crate::halt::Halt,
    pub make_runner: Arc<Mutex<RunnerFactory>>,
}

/// What `delegate` hands the executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    pub id: String,
    pub title: String,
    pub instructions: String,
    pub acceptance: Vec<String>,
    pub lane: Option<String>,
    /// The branch the lead named for the task, if it named one.
    pub branch: Option<String>,
    /// Where a branch of the task's own starts: the session's latest done
    /// branch, or the last task this message committed.
    pub base: Option<String>,
}

/// How the executor reports a task back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutcome {
    pub state: TaskState,
    pub run_task: String,
    pub run: String,
    pub branch: String,
    pub commit: Option<String>,
    pub summary: String,
    pub diffstat: String,
    pub check: Option<CheckInfo>,
    pub review: Option<ReviewInfo>,
    pub paused: Option<PausedInfo>,
    pub message: Option<String>,
    pub tokens: u64,
}

impl TaskOutcome {
    /// The report the executor sends before the run starts.
    pub fn running(run_task: &str, run: &str, branch: &str) -> TaskOutcome {
        TaskOutcome {
            state: TaskState::Running,
            run_task: run_task.to_string(),
            run: run.to_string(),
            branch: branch.to_string(),
            commit: None,
            summary: String::new(),
            diffstat: String::new(),
            check: None,
            review: None,
            paused: None,
            message: None,
            tokens: 0,
        }
    }
}

/// A question put to another registered project's session. The screen takes it
/// once, opens (or finds) that project's tab, sends the message in as a planner
/// turn, and answers with that turn's reply — the cross-project design,
/// `docs/designs/cross-project/design_draft.md` section 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAsk {
    pub id: u64,
    pub project: String,
    pub message: String,
    /// Set once the screen has taken it, so it is served once.
    pub taken: bool,
    pub answer: Option<Result<String, String>>,
}

/// A worker task delegated into another registered project's repository. The
/// screen takes it once, opens or reuses that project's tab, starts a reviewed
/// run there, and reports the finished [`TaskOutcome`] back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDelegation {
    pub id: u64,
    pub project: String,
    pub title: String,
    pub instructions: String,
    pub acceptance: Vec<String>,
    pub lane: Option<String>,
    pub branch: Option<String>,
    pub taken: bool,
    pub outcome: Option<Result<TaskOutcome, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Question {
    text: String,
    choices: Vec<String>,
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    declined: bool,
}

impl Question {
    /// The placeholder used when no question was left to take.
    fn declined() -> Question {
        Question {
            text: String::new(),
            choices: Vec::new(),
            answer: None,
            declined: true,
        }
    }
}

struct Inner {
    limits: LeadLimits,
    /// The lead session's tokens from earlier messages.
    session_tokens: u64,
    /// The message's finished tasks' tokens.
    message_tokens: u64,
    used_delegations: usize,
    base: Option<String>,
    next: u32,
    tasks: BTreeMap<String, TaskRecord>,
    question: Option<Question>,
    /// At most one project is asked at a time, as one owner question is.
    project_ask: Option<ProjectAsk>,
    /// At most one cross-project delegation waits at a time.
    project_delegation: Option<ProjectDelegation>,
    next_ask: u64,
    /// `projects.toml`, for `list_projects`; set by the host that starts a
    /// lead session.
    projects_path: Option<std::path::PathBuf>,
    runtime: Option<LeadRuntime>,
    active_lead_lane: Option<String>,
    stopping: bool,
    queue: Sender<TaskSpec>,
    /// Owner words sent while the turn runs, waiting for the next tool
    /// result (`owner_steer`).
    steer: Vec<String>,
}

impl Inner {
    fn terminal(&self, ids: &[String]) -> bool {
        ids.iter().all(|id| match self.tasks.get(id) {
            Some(task) => task.state.is_terminal(),
            None => true,
        })
    }

    fn tasks_json(&self, ids: &[String]) -> Value {
        let mut known = Vec::new();
        let mut unknown = Vec::new();
        for id in ids {
            match self.tasks.get(id) {
                Some(task) => known.push(task.result()),
                None => unknown.push(id.clone()),
            }
        }
        json!({ "tasks": known, "unknown": unknown })
    }

    fn over_cap(&self) -> bool {
        self.limits
            .token_cap
            .is_some_and(|cap| self.session_tokens + self.message_tokens >= cap)
    }

    fn project_ask_slot(&mut self) -> Option<(u64, &mut Option<Result<String, String>>)> {
        let ask = self.project_ask.as_mut()?;
        Some((ask.id, &mut ask.answer))
    }

    fn project_delegation_slot(
        &mut self,
    ) -> Option<(u64, &mut Option<Result<TaskOutcome, String>>)> {
        let ProjectDelegation { id, outcome, .. } = self.project_delegation.as_mut()?;
        Some((*id, outcome))
    }
}

/// The screen-side tool facade: the message budget, the task table, the open
/// `ask_owner`, and the queue the executor drains.
pub struct LeadTools {
    inner: Mutex<Inner>,
    ready: Condvar,
    file: PathBuf,
    idle_pause: crate::process::IdlePause,
}

impl LeadTools {
    /// `session_lead_tokens` is the cumulative figure from `lead.json`.
    pub fn new(
        session_dir: &Path,
        limits: LeadLimits,
        session_lead_tokens: u64,
        queue: Sender<TaskSpec>,
    ) -> LeadTools {
        let tools = LeadTools {
            inner: Mutex::new(Inner {
                limits,
                session_tokens: session_lead_tokens,
                message_tokens: 0,
                used_delegations: 0,
                base: None,
                next: 1,
                tasks: BTreeMap::new(),
                question: None,
                project_ask: None,
                project_delegation: None,
                next_ask: 0,
                projects_path: None,
                runtime: None,
                active_lead_lane: None,
                stopping: false,
                queue,
                steer: Vec::new(),
            }),
            ready: Condvar::new(),
            file: session_dir.join("tasks.json"),
            idle_pause: crate::process::IdlePause::new(),
        };
        tools.load();
        tools
    }

    pub fn idle_pause(&self) -> crate::process::IdlePause {
        self.idle_pause.clone()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads `tasks.json`, stopping whatever a dead screen left in flight.
    fn load(&self) {
        let Ok(text) = std::fs::read_to_string(&self.file) else {
            return;
        };
        let Ok(mut saved) = serde_json::from_str::<SavedTasks>(&text) else {
            return;
        };
        let mut inner = self.lock();
        inner.next = saved.next.max(1);
        for task in &mut saved.tasks {
            if !task.state.is_terminal() {
                task.state = TaskState::Stopped;
                task.message = Some("the screen restarted".to_string());
            }
        }
        inner.tasks = saved.tasks.into_iter().map(|t| (t.id.clone(), t)).collect();
    }

    fn save(&self, inner: &Inner) {
        let saved = SavedTasks {
            v: 1,
            next: inner.next,
            tasks: inner.tasks.values().cloned().collect(),
        };
        if let Ok(text) = serde_json::to_string(&saved) {
            let _ = crate::store::write_text_atomically(&self.file, &text);
        }
    }

    /// Starts an owner message: a fresh budget, and the base branch its
    /// delegated tasks start from.
    pub fn begin_message(&self, base: Option<String>) {
        let mut inner = self.lock();
        inner.used_delegations = 0;
        inner.message_tokens = 0;
        inner.base = base;
        inner.stopping = false;
        // Words left from the last turn are this message's text now.
        inner.steer.clear();
    }

    /// Owner words that arrive while a lead turn runs: they ride along with
    /// the next tool result under `owner_steer`, so the lead can steer
    /// mid-turn. False when the link is stopping; the caller keeps them
    /// queued for a turn of their own.
    pub fn steer(&self, text: &str) -> bool {
        let mut inner = self.lock();
        if inner.stopping {
            return false;
        }
        inner.steer.push(text.to_string());
        self.ready.notify_all();
        true
    }

    /// The steered words no tool result has carried yet, oldest first.
    pub fn steer_pending(&self) -> Vec<String> {
        self.lock().steer.clone()
    }

    /// Drops unsent steered words; the owner stopped the turn.
    pub fn clear_steer(&self) {
        self.lock().steer.clear();
    }

    fn take_steer(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().steer)
    }

    /// Wakes every parked call; a new message clears it.
    pub fn stop(&self) {
        let mut inner = self.lock();
        inner.stopping = true;
        if let Some(question) = &mut inner.question {
            question.declined = true;
        }
        self.ready.notify_all();
    }

    pub fn stopping(&self) -> bool {
        self.lock().stopping
    }

    /// Adds a finished lead job's tokens to the session's total.
    pub fn record_lead_tokens(&self, tokens: u64) {
        let mut inner = self.lock();
        inner.session_tokens = inner.session_tokens.saturating_add(tokens);
        self.save(&inner);
    }

    /// The lead session's tokens so far, for `lead.json`.
    pub fn lead_tokens(&self) -> u64 {
        self.lock().session_tokens
    }

    pub fn tasks(&self) -> Vec<TaskRecord> {
        self.lock().tasks.values().cloned().collect()
    }

    /// The question the tab should show, if one is open.
    pub fn open_question(&self) -> Option<(String, Vec<String>)> {
        let inner = self.lock();
        inner
            .question
            .as_ref()
            .filter(|q| q.answer.is_none() && !q.declined)
            .map(|q| (q.text.clone(), q.choices.clone()))
    }

    /// The owner's next message answers the open question. `false` when none.
    pub fn answer(&self, text: &str) -> bool {
        let mut inner = self.lock();
        let Some(question) = &mut inner.question else {
            return false;
        };
        question.answer = Some(text.to_string());
        self.ready.notify_all();
        true
    }

    pub fn decline(&self) -> bool {
        let mut inner = self.lock();
        let Some(question) = &mut inner.question else {
            return false;
        };
        question.declined = true;
        self.ready.notify_all();
        true
    }

    /// The executor's report: running, then finished.
    pub fn finish(&self, id: &str, outcome: TaskOutcome) {
        let mut inner = self.lock();
        let next_base = {
            let Some(task) = inner.tasks.get_mut(id) else {
                return;
            };
            task.state = outcome.state;
            task.run_task = outcome.run_task;
            task.run = outcome.run;
            task.branch = outcome.branch;
            task.commit = outcome.commit;
            task.summary = outcome.summary;
            task.diffstat = outcome.diffstat;
            task.check = outcome.check;
            task.review = outcome.review;
            task.paused = outcome.paused;
            task.message = outcome.message;
            // The next task builds on a committed one, inside the same
            // message. Its commit is the base, not its branch: a branch
            // the owner merged and deleted while the message ran made
            // `worktree add` fail with `invalid reference`, while the
            // commit is still reachable from the branch it was merged
            // into. A task with no recorded commit keeps its branch.
            (task.state == TaskState::Committed)
                .then(|| {
                    task.commit
                        .clone()
                        .filter(|commit| !commit.is_empty())
                        .unwrap_or_else(|| task.branch.clone())
                })
                .filter(|base| !base.is_empty())
        };
        inner.message_tokens = inner.message_tokens.saturating_add(outcome.tokens);
        if let Some(branch) = next_base {
            inner.base = Some(branch);
        }
        self.save(&inner);
        self.ready.notify_all();
    }

    /// One tool call from the link. `Err` is the sentence the lead sees.
    /// Steered owner words ride along with the value of the next call.
    pub fn call(&self, tool: &str, args: &Value) -> Result<Value, String> {
        let mut out = self.dispatch(tool, args)?;
        let steered = self.take_steer();
        if !steered.is_empty() {
            out["owner_steer"] = json!(steered);
        }
        Ok(out)
    }

    fn dispatch(&self, tool: &str, args: &Value) -> Result<Value, String> {
        if let Some(result) = self.dispatch_aux(tool, args) {
            return result;
        }
        match tool {
            "delegate" => self.delegate(args),
            "wait" => self.wait(args),
            "ask_owner" => self.ask_owner(args),
            "status" => self.status(args),
            "diff" => self.diff(args),
            "second_opinion" => self.second_opinion(args),
            other => Err(format!("there is no tool named {other}")),
        }
    }

    fn dispatch_aux(&self, tool: &str, args: &Value) -> Option<Result<Value, String>> {
        match tool {
            "ask_project" => Some(self.ask_project(args)),
            "delegate_in" => Some(self.delegate_in(args)),
            "list_projects" => Some(self.list_projects(args)),
            "search_history" => Some(self.search_history(args)),
            "read_history" => Some(self.read_history(args)),
            _ => None,
        }
    }

    fn delegate(&self, args: &Value) -> Result<Value, String> {
        let request = delegation(args)?;
        let mut inner = self.lock();
        check_can_delegate(&inner)?;
        let id = format!("t{}", inner.next);
        let spec = TaskSpec {
            id: id.clone(),
            title: request.title.clone(),
            instructions: request.instructions,
            acceptance: request.acceptance,
            lane: request.lane,
            branch: request.branch,
            base: inner.base.clone(),
        };
        if inner.queue.send(spec).is_err() {
            return Err("the task runner is gone; the screen is closing".to_string());
        }
        inner.next += 1;
        inner.used_delegations += 1;
        inner.tasks.insert(
            id.clone(),
            TaskRecord::new(id.clone(), request.title.clone()),
        );
        self.save(&inner);
        self.ready.notify_all();
        let mut out = json!({
            "task_id": id,
            "state": "queued",
            "message": format!("delegated {}: {title}", id.to_uppercase(), title = request.title),
        });
        // `onerig lead` sets no limit; a count of 2^64 would only puzzle it.
        if inner.limits.delegations != usize::MAX {
            out["delegations_left"] = json!(inner.limits.delegations - inner.used_delegations);
        }
        Ok(out)
    }

    fn wait(&self, args: &Value) -> Result<Value, String> {
        let req = wait_args(args)?;
        let ids = req.task_ids;
        let mut inner = self.lock();
        if ids.iter().any(|id| !inner.tasks.contains_key(id)) {
            let missing: Vec<&str> = ids
                .iter()
                .filter(|id| !inner.tasks.contains_key(*id))
                .map(String::as_str)
                .collect();
            return Err(format!("wait: there is no task {}", missing.join(", ")));
        }
        let _pause = self.idle_pause.enter();
        let seconds = inner.limits.wait_seconds(req.seconds);
        let clamp = clamp_seconds(req.seconds, seconds);
        let deadline = Instant::now() + Duration::from_secs(seconds);
        let mut steered = false;
        loop {
            if inner.terminal(&ids) || inner.stopping {
                break;
            }
            // The owner wrote while the lead waits: hand it over now, not
            // after the wait's timeout.
            if !inner.steer.is_empty() {
                steered = true;
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (guard, _) = self
                .ready
                .wait_timeout(inner, left)
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
        }
        let mut out = inner.tasks_json(&ids);
        out["timed_out"] = json!(!inner.terminal(&ids) && !inner.stopping && !steered);
        attach_clamp(&mut out, clamp);
        Ok(out)
    }

    fn ask_owner(&self, args: &Value) -> Result<Value, String> {
        let (text, choices, asked_seconds) = question_args(args)?;
        let mut inner = self.lock();
        if inner.stopping {
            return Ok(declined_answer());
        }
        if another_question_waiting(&inner) {
            return Err("ask_owner: a question is already waiting for the owner".to_string());
        }
        let seconds = inner.limits.ask(asked_seconds);
        let clamp = clamp_seconds(asked_seconds, seconds);
        let deadline = Instant::now() + Duration::from_secs(seconds);
        inner.question = Some(Question {
            text,
            choices,
            answer: None,
            declined: false,
        });
        self.ready.notify_all();
        inner = self.wait_for_answer(inner, deadline);
        let question = inner.question.take().unwrap_or_else(Question::declined);
        self.save(&inner);
        let mut out = question_answer(question, inner.stopping);
        attach_clamp(&mut out, clamp);
        Ok(out)
    }

    /// Where `projects.toml` lives, read by `list_projects` (once, by the host).
    pub fn set_projects_path(&self, path: std::path::PathBuf) {
        self.lock().projects_path = Some(path);
    }

    /// Attaches the live host runtime used by `status` and `second_opinion`.
    pub fn set_runtime(&self, runtime: LeadRuntime) {
        self.lock().runtime = Some(runtime);
    }

    /// Refreshes the runtime configuration after settings change on screen.
    pub fn set_config(&self, config: crate::config::Config) {
        if let Some(runtime) = &mut self.lock().runtime {
            runtime.config = config;
        }
    }

    /// Records the lane currently acting as lead so `second_opinion` skips its vendor.
    pub fn set_active_lead_lane(&self, lane: Option<String>) {
        self.lock().active_lead_lane = lane;
    }

    /// `status`: session mode, lead chain, delegation budget, tasks, and lanes.
    fn status(&self, args: &Value) -> Result<Value, String> {
        no_args("status", args)?;
        let inner = self.lock();
        Ok(status::build_status(&inner, host::now_ms()))
    }

    /// `diff`: a committed task's diffstat and patch, read-only.
    fn diff(&self, args: &Value) -> Result<Value, String> {
        let req = diff_args(args)?;
        let (repo, task) = {
            let inner = self.lock();
            let runtime = inner
                .runtime
                .as_ref()
                .ok_or_else(|| "diff: no live host runtime is attached".to_string())?;
            let task = inner
                .tasks
                .get(&req.task_id)
                .cloned()
                .ok_or_else(|| format!("diff: there is no task {}", req.task_id))?;
            (runtime.repo.clone(), task)
        };
        diff::read_diff(&repo, &task, req.path.as_deref())
    }

    /// The repository of the attached live host runtime.
    fn runtime_repo(&self, tool: &str) -> Result<PathBuf, String> {
        let inner = self.lock();
        inner
            .runtime
            .as_ref()
            .map(|runtime| runtime.repo.clone())
            .ok_or_else(|| format!("{tool}: no live host runtime is attached"))
    }

    /// `search_history`: literal substring search across sessions and runs.
    fn search_history(&self, args: &Value) -> Result<Value, String> {
        let req = search_history_args(args)?;
        let repo = self.runtime_repo("search_history")?;
        history::search_history(&repo, &req)
    }

    /// `read_history`: bounded 1-based record range from one session or run.
    fn read_history(&self, args: &Value) -> Result<Value, String> {
        let req = read_history_args(args)?;
        let repo = self.runtime_repo("read_history")?;
        history::read_history(&repo, &req)
    }

    /// `second_opinion`: asks a read-only reviewer lane on another vendor than
    /// the lead. Drops the `LeadTools` lock before invoking the reviewer CLI.
    fn second_opinion(&self, args: &Value) -> Result<Value, String> {
        let req = opinion_args(args)?;
        let (runtime, active_lead_lane, task) = {
            let inner = self.lock();
            let runtime = inner
                .runtime
                .clone()
                .ok_or_else(|| "second_opinion: no live host runtime is attached".to_string())?;
            let task = match &req.task_id {
                Some(id) => Some(
                    inner
                        .tasks
                        .get(id)
                        .cloned()
                        .ok_or_else(|| format!("second_opinion: there is no task {id}"))?,
                ),
                None => None,
            };
            (runtime, inner.active_lead_lane.clone(), task)
        };
        let lead_lane = opinion::resolve_lead_lane(
            &runtime.config,
            active_lead_lane.as_deref(),
            &runtime.session_dir,
        );
        let _pause = self.idle_pause.enter();
        opinion::run_opinion(&runtime, self, lead_lane.as_deref(), req, task)
    }

    /// `list_projects`: the registry `projects.toml` holds, so a lead can name
    /// a project for `ask_project` without guessing.
    fn list_projects(&self, args: &Value) -> Result<Value, String> {
        no_args("list_projects", args)?;
        let path =
            self.lock().projects_path.clone().ok_or_else(|| {
                "list_projects: this session has no projects registry".to_string()
            })?;
        let projects = crate::projects::Projects::load(&path)
            .map_err(|err| format!("list_projects: {err}"))?;
        let list: Vec<Value> = projects
            .iter()
            .map(|(name, folder)| json!({ "name": name, "folder": folder.display().to_string() }))
            .collect();
        Ok(json!({ "projects": list }))
    }

    /// `ask_project`: one message to another registered project's session, and
    /// that session's reply. The screen does the asking; this blocks the same
    /// way `ask_owner` does, until the screen answers or the deadline passes.
    fn ask_project(&self, args: &Value) -> Result<Value, String> {
        let (project, message, asked_seconds) = project_args(args)?;
        let mut inner = self.lock();
        if inner.stopping {
            return Ok(project_answer(None, Some("stopping".to_string())));
        }
        if inner.project_ask.is_some() {
            return Err(
                "ask_project: another project is already being asked; wait for its answer"
                    .to_string(),
            );
        }
        let seconds = inner.limits.ask(asked_seconds);
        let clamp = clamp_seconds(asked_seconds, seconds);
        let deadline = Instant::now() + Duration::from_secs(seconds);
        inner.next_ask += 1;
        let id = inner.next_ask;
        inner.project_ask = Some(ProjectAsk {
            id,
            project,
            message,
            taken: false,
            answer: None,
        });
        self.ready.notify_all();
        inner = self.wait_until(inner, deadline, |state| {
            state
                .project_ask
                .as_ref()
                .is_some_and(|ask| ask.answer.is_some() || state.stopping)
        });
        let ask = inner.project_ask.take();
        self.save(&inner);
        let answer = ask.and_then(|ask| {
            ask.answer
                .inspect(|_| {})
                .or_else(|| (!inner.stopping).then(|| Err(format!("no answer in {seconds} s"))))
        });
        let mut out = match answer {
            Some(Ok(reply)) => project_answer(Some(reply), None),
            Some(Err(reason)) => project_answer(None, Some(reason)),
            None => project_answer(None, Some("stopping".to_string())),
        };
        attach_clamp(&mut out, clamp);
        Ok(out)
    }

    /// `delegate_in`: runs one reviewed worker task in another registered
    /// project's repository and waits for its outcome. Counts against the
    /// message's delegation limit; refunded if the task cannot start there.
    fn delegate_in(&self, args: &Value) -> Result<Value, String> {
        let req = project_delegation_args(args)?;
        let project = req.project.clone();
        let mut inner = self.lock();
        check_can_delegate(&inner)?;
        if inner.project_delegation.is_some() {
            return Err(
                "delegate_in: another cross-project task is already running; wait for it"
                    .to_string(),
            );
        }
        let seconds = inner.limits.ask(req.seconds);
        let clamp = clamp_seconds(req.seconds, seconds);
        let deadline = Instant::now() + Duration::from_secs(seconds);
        inner.used_delegations += 1;
        inner.next_ask += 1;
        let id = inner.next_ask;
        inner.project_delegation = Some(ProjectDelegation {
            id,
            project: req.project,
            title: req.task.title,
            instructions: req.task.instructions,
            acceptance: req.task.acceptance,
            lane: req.task.lane,
            branch: req.task.branch,
            taken: false,
            outcome: None,
        });
        self.ready.notify_all();
        inner = self.wait_until(inner, deadline, |state| {
            state
                .project_delegation
                .as_ref()
                .is_some_and(|pending| pending.outcome.is_some() || state.stopping)
        });
        let outcome = inner
            .project_delegation
            .take()
            .and_then(|pending| pending.outcome);
        let mut out = self.finish_project_delegation(&mut inner, &project, seconds, outcome);
        attach_clamp(&mut out, clamp);
        Ok(out)
    }

    fn finish_project_delegation(
        &self,
        inner: &mut Inner,
        project: &str,
        seconds: u64,
        outcome: Option<Result<TaskOutcome, String>>,
    ) -> Value {
        match outcome {
            Some(Ok(done)) => {
                inner.message_tokens = inner.message_tokens.saturating_add(done.tokens);
                self.save(inner);
                delegation_result(project, &done, inner)
            }
            Some(Err(reason)) => {
                inner.used_delegations = inner.used_delegations.saturating_sub(1);
                json!({ "delegated": false, "project": project, "error": reason })
            }
            None => {
                let stopping = inner.stopping;
                let error = if stopping {
                    "stopping".to_string()
                } else {
                    format!("still running in {project} after {seconds} s")
                };
                json!({ "delegated": true, "project": project, "timed_out": !stopping, "error": error })
            }
        }
    }

    /// Parks until `done(inner)` is true or `deadline` passes.
    fn wait_until<'a>(
        &'a self,
        mut inner: MutexGuard<'a, Inner>,
        deadline: Instant,
        mut done: impl FnMut(&Inner) -> bool,
    ) -> MutexGuard<'a, Inner> {
        let _pause = self.idle_pause.enter();
        loop {
            if done(&inner) {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (guard, _) = self
                .ready
                .wait_timeout(inner, left)
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
        }
        inner
    }

    /// The project ask waiting for the screen, once: `taken` makes a second
    /// look see nothing.
    pub fn take_project_ask(&self) -> Option<ProjectAsk> {
        take_pending(self.lock().project_ask.as_mut(), |ask| &mut ask.taken)
    }

    /// The screen's answer to the ask — the other session's reply, or the
    /// reason it could not be asked. `false` when the id is not the open ask.
    pub fn answer_project(&self, id: u64, outcome: Result<String, String>) -> bool {
        let slot = Inner::project_ask_slot;
        self.answer_slot(id, outcome, slot)
    }

    /// The cross-project delegation waiting for the screen, once.
    pub fn take_project_delegation(&self) -> Option<ProjectDelegation> {
        take_pending(self.lock().project_delegation.as_mut(), |req| {
            &mut req.taken
        })
    }

    /// Records the finished [`TaskOutcome`] (or start refusal) for a
    /// cross-project delegation. `false` when `id` is not the open delegation.
    pub fn answer_project_delegation(&self, id: u64, outcome: Result<TaskOutcome, String>) -> bool {
        self.answer_slot(id, outcome, |inner| inner.project_delegation_slot())
    }

    fn answer_slot<R>(
        &self,
        id: u64,
        value: R,
        fields: impl FnOnce(&mut Inner) -> Option<(u64, &mut Option<R>)>,
    ) -> bool {
        let mut inner = self.lock();
        let Some((item_id, answer)) = fields(&mut inner) else {
            return false;
        };
        if item_id != id {
            return false;
        }
        *answer = Some(value);
        self.ready.notify_all();
        true
    }

    /// Parks until the question is answered, declined, or the deadline passes.
    fn wait_for_answer<'a>(
        &'a self,
        inner: MutexGuard<'a, Inner>,
        deadline: Instant,
    ) -> MutexGuard<'a, Inner> {
        self.wait_until(inner, deadline, |state| {
            state
                .question
                .as_ref()
                .is_some_and(|q| q.answer.is_some() || q.declined || state.stopping)
        })
    }

    /// The per-turn prompt's task lines, newest first.
    pub fn prompt_tasks(&self) -> Vec<String> {
        let inner = self.lock();
        let mut lines = Vec::new();
        let mut tasks: Vec<&TaskRecord> = inner.tasks.values().collect();
        tasks.reverse();
        for task in tasks.iter().take(PROMPT_TASK_LINES) {
            lines.push(task.line());
        }
        if tasks.len() > PROMPT_TASK_LINES {
            lines.push(format!(
                "… and {} older tasks",
                tasks.len() - PROMPT_TASK_LINES
            ));
        }
        lines
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedTasks {
    v: u32,
    next: u32,
    #[serde(default)]
    tasks: Vec<TaskRecord>,
}

/// The refusals that stop a delegation before anything is queued.
fn check_can_delegate(inner: &Inner) -> Result<(), String> {
    refuse_stopping(inner)?;
    refuse_delegation_limit(inner)?;
    refuse_token_cap(inner)
}

fn refuse_stopping(inner: &Inner) -> Result<(), String> {
    if inner.stopping {
        return Err("the chat screen is stopping; no task was started".to_string());
    }
    Ok(())
}

fn refuse_delegation_limit(inner: &Inner) -> Result<(), String> {
    if inner.used_delegations >= inner.limits.delegations {
        return Err(format!(
            "delegation limit reached ({} per owner message); ask the owner with ask_owner, or finish this message",
            inner.limits.delegations
        ));
    }
    Ok(())
}

fn refuse_token_cap(inner: &Inner) -> Result<(), String> {
    if inner.over_cap() {
        return Err(
            "token cap reached for this message; ask the owner with ask_owner, or finish this message"
                .to_string(),
        );
    }
    Ok(())
}

fn another_question_waiting(inner: &Inner) -> bool {
    inner
        .question
        .as_ref()
        .is_some_and(|q| q.answer.is_none() && !q.declined)
}

/// The `ask_project` result: the other session's reply, or why there is none.
fn project_answer(reply: Option<String>, error: Option<String>) -> Value {
    match (reply, error) {
        (Some(answer), _) => json!({ "answered": true, "answer": answer }),
        (_, Some(reason)) => json!({ "answered": false, "error": reason }),
        (None, None) => json!({ "answered": false, "error": "no answer" }),
    }
}

/// The `delegate_in` result when the target project's run finished.
fn delegation_result(project: &str, done: &TaskOutcome, inner: &Inner) -> Value {
    let mut out = json!({
        "delegated": true,
        "project": project,
        "timed_out": false,
        "state": done.state.name(),
        "run": done.run,
        "branch": done.branch,
        "commit": done.commit,
        "summary": done.summary,
        "diffstat": done.diffstat,
        "check": done.check,
        "review": done.review,
    });
    if let Some(paused) = &done.paused {
        out["paused"] = json!(paused);
    }
    if let Some(message) = &done.message {
        out["message"] = json!(message);
    }
    if inner.limits.delegations != usize::MAX {
        out["delegations_left"] = json!(
            inner
                .limits
                .delegations
                .saturating_sub(inner.used_delegations)
        );
    }
    out
}

fn take_pending<T: Clone>(
    slot: Option<&mut T>,
    taken: impl FnOnce(&mut T) -> &mut bool,
) -> Option<T> {
    let item = slot?;
    let flag = taken(item);
    if *flag {
        return None;
    }
    *flag = true;
    Some(item.clone())
}

fn declined_answer() -> Value {
    json!({ "answered": false, "declined": true })
}

fn question_answer(question: Question, stopping: bool) -> Value {
    match (question.answer, question.declined || stopping) {
        (Some(answer), false) => json!({ "answered": true, "answer": answer }),
        _ => declined_answer(),
    }
}

fn clamp_seconds(asked: Option<u64>, applied: u64) -> Option<Clamp> {
    asked
        .filter(|&requested| requested != applied)
        .map(|requested| Clamp::seconds(requested, applied))
}

#[cfg(test)]
mod tests;
