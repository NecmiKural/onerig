//! Lead mode (build step 46): the role prompt, the per-turn prompt, the task
//! table, and the tool facade the screen answers `onerig mcp` with.
//!
//! The link lives in `link`; this module knows nothing about sockets, and the
//! run machinery is reached only through the queue the screen drains.

pub use self::host::*;
pub use self::link::*;
pub mod host;
pub mod turn;

mod link;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The lead's system prompt: stable across messages so the harness can cache
/// it. Kept in step with design section 4.2.
pub const LEAD_ROLE: &str = "\
You are the lead in an onerig chat session on this repository. The owner
talks to you; you decide what gets done.

You can read and search: Read, Glob, Grep, web search and fetch, and
read-only git (git log, git diff, git status, git show, git grep). You
cannot change files yourself and you have no other shell.

Every change is made by a worker through onerig's tools:
- delegate(title, instructions, acceptance, lane?) starts one task and
  returns its id at once. One task runs at a time.
- wait(task_ids, seconds) tells you how a task ended, with its summary,
  diffstat, branch, the project's check and the review's verdict and
  issues.
- ask_owner(question, choices?) asks the owner; use it for decisions that
  are theirs and when a limit stops you.

onerig reviews every diff on a model other than the worker's and commits
it only when the review approves. You cannot skip that, merge or push.

Keep tasks small, say what to change and what to leave alone, and give
acceptance criteria a reviewer can check. Answer the owner with what you
did and what you need, not with a restatement of the request.";

/// The longest `wait` a tool call may ask for.
pub const MAX_WAIT_SECONDS: u64 = 120;
/// The newest task lines the per-turn prompt shows.
pub const PROMPT_TASK_LINES: usize = 20;

/// `[lead]`'s values, copied out of the configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeadLimits {
    pub delegations: usize,
    pub token_cap: Option<u64>,
    pub ask_seconds: u64,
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
        let mut out = json!({
            "id": self.id,
            "state": self.state.name(),
            "run": self.run,
        });
        if !self.state.is_terminal() {
            return out;
        }
        out["branch"] = json!(self.branch);
        out["summary"] = json!(self.summary);
        out["diffstat"] = json!(self.diffstat);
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

/// What `delegate` hands the executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSpec {
    pub id: String,
    pub title: String,
    pub instructions: String,
    pub acceptance: Vec<String>,
    pub lane: Option<String>,
    /// The session's latest done branch when the message started.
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Question {
    text: String,
    choices: Vec<String>,
    #[serde(default)]
    answer: Option<String>,
    #[serde(default)]
    declined: bool,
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
    stopping: bool,
    queue: Sender<TaskSpec>,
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
}

/// The screen-side tool facade: the message budget, the task table, the open
/// `ask_owner`, and the queue the executor drains.
pub struct LeadTools {
    inner: Mutex<Inner>,
    ready: Condvar,
    file: PathBuf,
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
                stopping: false,
                queue,
            }),
            ready: Condvar::new(),
            file: session_dir.join("tasks.json"),
        };
        tools.load();
        tools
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
            // The next task builds on a committed one, inside the same message.
            (task.state == TaskState::Committed && !task.branch.is_empty())
                .then(|| task.branch.clone())
        };
        inner.message_tokens = inner.message_tokens.saturating_add(outcome.tokens);
        if let Some(branch) = next_base {
            inner.base = Some(branch);
        }
        self.save(&inner);
        self.ready.notify_all();
    }

    /// One tool call from the link. `Err` is the sentence the lead sees.
    pub fn call(&self, tool: &str, args: &Value) -> Result<Value, String> {
        match tool {
            "delegate" => self.delegate(args),
            "wait" => self.wait(args),
            "ask_owner" => self.ask_owner(args),
            other => Err(format!("there is no tool named {other}")),
        }
    }

    fn delegate(&self, args: &Value) -> Result<Value, String> {
        let title = string_arg(args, "title")?;
        if title.trim().is_empty() || title.chars().count() > 100 {
            return Err("delegate: give a title of 1 to 100 characters".to_string());
        }
        let instructions = string_arg(args, "instructions")?;
        if instructions.trim().is_empty() {
            return Err("delegate: give the worker instructions".to_string());
        }
        let acceptance = strings_arg(args, "acceptance")?;
        if acceptance.is_empty() || acceptance.iter().any(|a| a.trim().is_empty()) {
            return Err("delegate: give at least one acceptance criterion".to_string());
        }
        let lane = match args.get("lane") {
            None | Some(Value::Null) => None,
            Some(Value::String(lane)) if !lane.trim().is_empty() => Some(lane.clone()),
            Some(_) => return Err("delegate: lane must be a lane name".to_string()),
        };
        let mut inner = self.lock();
        if inner.stopping {
            return Err("the chat screen is stopping; no task was started".to_string());
        }
        if inner.used_delegations >= inner.limits.delegations {
            return Err(format!(
                "delegation limit reached ({} per owner message); ask the owner with ask_owner, or finish this message",
                inner.limits.delegations
            ));
        }
        if inner.over_cap() {
            return Err(
                "token cap reached for this message; ask the owner with ask_owner, or finish this message"
                    .to_string(),
            );
        }
        let id = format!("t{}", inner.next);
        let spec = TaskSpec {
            id: id.clone(),
            title: title.clone(),
            instructions,
            acceptance,
            lane,
            base: inner.base.clone(),
        };
        if inner.queue.send(spec).is_err() {
            return Err("the task runner is gone; the screen is closing".to_string());
        }
        inner.next += 1;
        inner.used_delegations += 1;
        inner
            .tasks
            .insert(id.clone(), TaskRecord::new(id.clone(), title.clone()));
        self.save(&inner);
        self.ready.notify_all();
        Ok(json!({
            "task_id": id,
            "state": "queued",
            "message": format!("delegated {}: {title}", id.to_uppercase()),
            "delegations_left": inner.limits.delegations - inner.used_delegations,
        }))
    }

    fn wait(&self, args: &Value) -> Result<Value, String> {
        let ids = strings_arg(args, "task_ids")?;
        if ids.is_empty() {
            return Err("wait: name at least one task id".to_string());
        }
        let mut inner = self.lock();
        if ids.iter().any(|id| !inner.tasks.contains_key(id)) {
            let missing: Vec<&str> = ids
                .iter()
                .filter(|id| !inner.tasks.contains_key(*id))
                .map(String::as_str)
                .collect();
            return Err(format!("wait: there is no task {}", missing.join(", ")));
        }
        let seconds = inner
            .limits
            .wait_seconds(args.get("seconds").and_then(Value::as_u64));
        let deadline = Instant::now() + Duration::from_secs(seconds);
        loop {
            if inner.terminal(&ids) || inner.stopping {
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
        out["timed_out"] = json!(!inner.terminal(&ids) && !inner.stopping);
        Ok(out)
    }

    fn ask_owner(&self, args: &Value) -> Result<Value, String> {
        let text = string_arg(args, "question")?;
        if text.trim().is_empty() {
            return Err("ask_owner: give a question".to_string());
        }
        let choices = match args.get("choices") {
            None | Some(Value::Null) => Vec::new(),
            Some(_) => strings_arg(args, "choices")?,
        };
        if choices.len() > 4 {
            return Err("ask_owner: give at most four choices".to_string());
        }
        let mut inner = self.lock();
        if inner.stopping {
            return Ok(json!({ "answered": false, "declined": true }));
        }
        if inner
            .question
            .as_ref()
            .is_some_and(|q| q.answer.is_none() && !q.declined)
        {
            return Err("ask_owner: a question is already waiting for the owner".to_string());
        }
        let seconds = inner
            .limits
            .ask(args.get("seconds").and_then(Value::as_u64));
        let deadline = Instant::now() + Duration::from_secs(seconds);
        inner.question = Some(Question {
            text,
            choices,
            answer: None,
            declined: false,
        });
        self.ready.notify_all();
        loop {
            let done = inner
                .question
                .as_ref()
                .is_some_and(|q| q.answer.is_some() || q.declined || inner.stopping);
            if done {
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
        let question = inner.question.take().unwrap_or(Question {
            text: String::new(),
            choices: Vec::new(),
            answer: None,
            declined: true,
        });
        self.save(&inner);
        match (question.answer, question.declined || inner.stopping) {
            (Some(answer), false) => Ok(json!({ "answered": true, "answer": answer })),
            _ => Ok(json!({ "answered": false, "declined": true })),
        }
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

fn string_arg(args: &Value, key: &str) -> Result<String, String> {
    match args.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        _ => Err(format!("{key} must be a string")),
    }
}

fn strings_arg(args: &Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                _ => Err(format!("{key} must be a list of strings")),
            })
            .collect(),
        _ => Err(format!("{key} must be a list of strings")),
    }
}

/// The one transcript line a tool call shows before its answer exists.
pub fn describe_call(tool: &str, args: &Value) -> String {
    match tool {
        "delegate" => {
            let title = args["title"].as_str().unwrap_or_default();
            format!("lead → delegate  \"{title}\" · queued")
        }
        "wait" => {
            let ids: Vec<&str> = args["task_ids"]
                .as_array()
                .map(|items| items.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            format!("lead → wait      {}", ids.join(", "))
        }
        "ask_owner" => {
            let question = args["question"].as_str().unwrap_or_default();
            format!("lead → ask_owner \"{question}\" — waiting")
        }
        other => format!("lead → {other}"),
    }
}

/// The lead turn's prompt: the owner's message, the task table, and the
/// message's limits. `conversation` is the tail of an older session's
/// transcript, used on the first lead turn only.
pub fn turn_prompt(
    owner: &str,
    tasks: &[String],
    limits: LeadLimits,
    tokens_used: u64,
    conversation: Option<&str>,
) -> String {
    let mut out = String::new();
    if let Some(conversation) = conversation.filter(|text| !text.trim().is_empty()) {
        out.push_str("# Conversation so far\n");
        out.push_str(conversation);
        out.push_str("\n\n");
    }
    out.push_str("# Owner message\n");
    out.push_str(owner.trim_end());
    out.push_str("\n\n# This session's tasks\n");
    if tasks.is_empty() {
        out.push_str("(none yet)\n");
    } else {
        for line in tasks {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("\n# This message\n");
    out.push_str(&format!("delegations allowed: {}\n", limits.delegations));
    if let Some(cap) = limits.token_cap {
        out.push_str(&format!("token cap: {cap}, used {tokens_used}\n"));
    }
    out
}

#[cfg(test)]
mod tests;
