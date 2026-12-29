//! The screen-side host of lead mode (design sections 7 and 9): the link
//! listener, the tool facade, one executor thread that runs delegated tasks
//! one at a time, and the events the screen shows.
//!
//! It lives in the core so the same host is driven by the chat screen, by the
//! unit tests and by `crates/onerig/tests/lead_mode.rs`; the run machinery is
//! reached through a `Runner` the caller builds.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::halt::Halt;
use crate::plan::{Plan, Task};
use crate::run::{self, Env, NewRun};
use crate::runner::Usage;
use crate::store::{LogEntry, LogRecord, StateEvent};
use crate::worktree::Git;

use super::{
    CheckInfo, Conn, LeadRuntime, LeadTools, Listener, PausedInfo, ReviewInfo, TaskOutcome,
    TaskSpec, TaskState, describe_call, token_eq,
};

/// What the host tells the screen: one variant per thing the owner sees.
#[derive(Debug, Clone)]
pub enum HostEvent {
    /// A delegated run's log record, for the milestones and the panel.
    Record(LogRecord),
    TaskStarted {
        task: String,
        run: String,
    },
    TaskDone {
        task: String,
        outcome: Box<TaskOutcome>,
    },
    /// One line for a tool call, before its answer exists.
    ToolLine(String),
    /// The lead is waiting in `ask_owner`.
    Question {
        text: String,
        choices: Vec<String>,
    },
}

/// Everything a host is built from.
pub struct HostConfig<'a> {
    pub config: &'a Config,
    pub session_dir: &'a Path,
    pub session_id: &'a str,
    pub repo: &'a Path,
    pub data_home: &'a Path,
    pub stop: &'a Halt,
}

/// Builds the `Runner` a task's run uses; `None` when the lanes cannot be
/// built, which ends the executor.
pub type RunnerFactory =
    Box<dyn Fn(&Config) -> Option<Box<dyn crate::runner::Runner + Send>> + Send>;

pub struct Host {
    pub tools: Arc<LeadTools>,
    events: Receiver<HostEvent>,
    /// A sender of our own, so `stop` can end the executor without waiting
    /// for every other clone of the tools to drop.
    queue: Sender<TaskSpec>,
    stop: Arc<AtomicBool>,
    session_dir: PathBuf,
    accept: Option<JoinHandle<()>>,
    executor: Option<JoinHandle<()>>,
}

impl Host {
    pub fn start(cfg: HostConfig<'_>, make_runner: RunnerFactory) -> Result<Host, String> {
        let (queue, tasks) = channel::<TaskSpec>();
        let (events_tx, events) = channel::<HostEvent>();
        let limits = super::LeadLimits::of(cfg.config);
        let tokens = super::turn::LeadSession::read(cfg.session_dir)
            .map(|saved| saved.tokens)
            .unwrap_or(0);
        let tools = Arc::new(LeadTools::new(
            cfg.session_dir,
            limits,
            tokens,
            queue.clone(),
        ));
        let make_runner = Arc::new(Mutex::new(make_runner));
        tools.set_runtime(LeadRuntime {
            config: cfg.config.clone(),
            repo: cfg.repo.to_path_buf(),
            session_dir: cfg.session_dir.to_path_buf(),
            data_home: cfg.data_home.to_path_buf(),
            stop: cfg.stop.clone(),
            make_runner: Arc::clone(&make_runner),
        });
        let listener = Listener::bind(
            cfg.session_dir,
            cfg.data_home,
            cfg.session_id,
            std::process::id(),
        )
        .map_err(|error| format!("cannot open the lead link: {error}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let accept = {
            let tools = Arc::clone(&tools);
            let stop = Arc::clone(&stop);
            let tx = events_tx.clone();
            let token = listener.endpoint().token.clone();
            thread::spawn(move || accept_loop(listener, token, tools, tx, stop))
        };
        let executor = {
            let config = cfg.config.clone();
            let halt = cfg.stop.clone();
            let repo = cfg.repo.to_path_buf();
            let data_home = cfg.data_home.to_path_buf();
            let tx = events_tx;
            let tools = Arc::clone(&tools);
            thread::spawn(move || {
                let env = RunEnv {
                    config: &config,
                    halt: &halt,
                    repo: &repo,
                    data_home: &data_home,
                };
                run_tasks(&env, tasks, &tx, &tools, &make_runner);
            })
        };
        Ok(Host {
            tools,
            events,
            queue,
            stop,
            session_dir: cfg.session_dir.to_path_buf(),
            accept: Some(accept),
            executor: Some(executor),
        })
    }

    /// The screen's events; drained by the tab's own loop.
    pub fn events(&self) -> &Receiver<HostEvent> {
        &self.events
    }

    /// Wakes and closes the listener, stops parked calls, and waits for the
    /// executor. Queued tasks see the stopping screen and start nothing.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // A connection of our own wakes the blocking `accept`.
        let _ = super::wake(&self.session_dir);
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
        self.tools.stop();
        // The executor leaves on an empty id; a closed channel would need every
        // tools clone gone, and the tools outlive this call in a handler thread.
        let _ = self.queue.send(TaskSpec {
            id: String::new(),
            title: String::new(),
            instructions: String::new(),
            acceptance: Vec::new(),
            lane: None,
            branch: None,
            base: None,
        });
        if let Some(handle) = self.executor.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    listener: Listener,
    token: String,
    tools: Arc<LeadTools>,
    tx: Sender<HostEvent>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        let Ok(conn) = listener.accept() else {
            break;
        };
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let token = token.clone();
        let tools = Arc::clone(&tools);
        let tx = tx.clone();
        thread::spawn(move || handle(conn, &token, &tools, &tx));
    }
    listener.close();
}

/// One authenticated request: a tool line first, then the tool's answer.
fn handle(mut conn: Conn, token: &str, tools: &LeadTools, tx: &Sender<HostEvent>) {
    let Ok(request) = conn.read_request() else {
        let _ = conn.reply_error("bad request");
        return;
    };
    if !token_eq(token, &request.token) {
        let _ = conn.reply_error("unauthorized");
        return;
    }
    let _ = tx.send(HostEvent::ToolLine(describe_call(
        &request.tool,
        &request.args,
    )));
    if request.tool == "ask_owner" {
        let text = request.args["question"].as_str().unwrap_or_default();
        let choices = request
            .args
            .get("choices")
            .and_then(|choices| choices.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let _ = tx.send(HostEvent::Question {
            text: text.to_string(),
            choices,
        });
    }
    match tools.call(&request.tool, &request.args) {
        // `Conn::reply` adds the envelope; the tool's value is the result.
        Ok(result) => {
            let _ = conn.reply(&result);
        }
        Err(error) => {
            let _ = tx.send(HostEvent::ToolLine(format!(
                "lead → {} refused: {error}",
                request.tool
            )));
            let _ = conn.reply_error(&error);
        }
    }
}

/// What one executor thread needs, so `run_tasks` keeps a short signature.
struct RunEnv<'a> {
    config: &'a Config,
    halt: &'a Halt,
    repo: &'a Path,
    data_home: &'a Path,
}

fn run_tasks(
    env: &RunEnv<'_>,
    tasks: Receiver<TaskSpec>,
    tx: &Sender<HostEvent>,
    tools: &Arc<LeadTools>,
    make_runner: &Arc<Mutex<RunnerFactory>>,
) {
    let mut task_config = env.config.clone();
    task_config.run.review_other_model = true;
    let Some(mut runner) = ({
        let factory = make_runner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        factory(&task_config)
    }) else {
        return;
    };
    while let Ok(spec) = tasks.recv() {
        if spec.id.is_empty() {
            break;
        }
        let outcome = if env.halt.is_set() {
            stopped("the run was stopped before it started")
        } else {
            run_one(
                &task_config,
                runner.as_mut(),
                env.halt,
                env.repo,
                env.data_home,
                &spec,
                tx,
            )
        };
        // The tools learn first, so a parked `wait` wakes even when no screen
        // is draining the events (tests drive the host without one).
        tools.finish(&spec.id, outcome.clone());
        let _ = tx.send(HostEvent::TaskDone {
            task: spec.id,
            outcome: Box::new(outcome),
        });
    }
    let _ = runner;
}

fn run_one(
    config: &Config,
    runner: &mut dyn crate::runner::Runner,
    halt: &Halt,
    repo: &Path,
    data_home: &Path,
    spec: &TaskSpec,
    tx: &Sender<HostEvent>,
) -> TaskOutcome {
    let plan = Plan {
        branch: None,
        tasks: vec![Task {
            id: "lead-1".to_string(),
            title: spec.title.clone(),
            instructions: spec.instructions.clone(),
            acceptance: spec.acceptance.clone(),
            lane: spec.lane.clone(),
            from_owner: false,
        }],
    };
    let git = Git::new();
    let mut capture = RunCapture::default();
    let task_id = spec.id.clone();
    let clock = now_ms;
    let result: Result<run::Finished, String> = {
        let mut sink = |record: &LogRecord| {
            capture.observe(record);
            if let LogEntry::State(StateEvent::Run { run_id, .. }) = &record.entry {
                let _ = tx.send(HostEvent::TaskStarted {
                    task: task_id.clone(),
                    run: run_id.clone(),
                });
            }
            let _ = tx.send(HostEvent::Record(record.clone()));
        };
        let env = Env {
            git: &git,
            runner,
            clock: &clock,
            pid: std::process::id(),
            stop: halt,
            sink: &mut sink,
            data_home,
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run::start_with(
                config,
                repo,
                NewRun {
                    goal: &spec.title,
                    plan: Some(plan),
                    base: spec.base.as_deref(),
                    branch: spec.branch.as_deref(),
                },
                env,
            )
            .map_err(|error| error.to_string())
        }))
        .unwrap_or_else(|panic| Err(panic_text(panic)))
    };
    capture.into_outcome(&git, result.as_ref().map_err(String::as_str))
}

/// The reason as the configuration and the log spell it (`attempts_exhausted`).
fn pause_reason(reason: &crate::store::PauseReason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn panic_text(panic: Box<dyn std::any::Any + Send>) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()))
        .unwrap_or_else(|| "the task panicked".to_string())
}

fn stopped(message: &str) -> TaskOutcome {
    TaskOutcome {
        state: TaskState::Stopped,
        run_task: String::new(),
        run: String::new(),
        branch: String::new(),
        commit: None,
        summary: String::new(),
        diffstat: String::new(),
        check: None,
        review: None,
        paused: None,
        message: Some(message.to_string()),
        tokens: 0,
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// What a delegated run's caller keeps from its log records to build a [`TaskOutcome`].
#[derive(Default)]
pub struct RunCapture {
    commit: Option<String>,
    check: Option<CheckInfo>,
    review: Option<ReviewInfo>,
    tokens: u64,
}

impl RunCapture {
    pub fn observe(&mut self, record: &LogRecord) {
        match &record.entry {
            LogEntry::State(StateEvent::Commit { hash, .. }) => self.commit = Some(hash.clone()),
            LogEntry::State(StateEvent::Check {
                command,
                passed,
                exit_code,
                tail,
            }) => {
                self.check = Some(CheckInfo {
                    command: command.clone(),
                    passed: *passed,
                    exit_code: *exit_code,
                    tail: cut(tail, 1024),
                });
            }
            LogEntry::State(StateEvent::Verdict {
                verdict,
                summary,
                issues,
            }) => {
                self.review = Some(ReviewInfo {
                    verdict: format!("{verdict:?}").to_lowercase(),
                    summary: summary.clone(),
                    issues: issues
                        .iter()
                        .map(|issue| format!("{}: {}", issue.file, issue.note))
                        .collect(),
                });
            }
            LogEntry::State(StateEvent::JobUsage { usage, .. }) => self.add(usage),
            _ => {}
        }
    }

    pub fn into_outcome(self, git: &Git, result: Result<&run::Finished, &str>) -> TaskOutcome {
        match result {
            Ok(finished) => self.finished_outcome(git, finished),
            Err(error) => TaskOutcome {
                state: TaskState::Failed,
                run_task: "lead-1".to_string(),
                run: String::new(),
                branch: String::new(),
                commit: None,
                summary: String::new(),
                diffstat: String::new(),
                check: self.check,
                review: self.review,
                paused: None,
                message: Some(error.to_string()),
                tokens: self.tokens,
            },
        }
    }

    fn finished_outcome(self, git: &Git, finished: &run::Finished) -> TaskOutcome {
        let state = &finished.state;
        let diffstat = state
            .task_base
            .as_deref()
            .and_then(|base| git.task_diff(&state.worktree, base).ok())
            .map(|diff| cut(&diff.stat, 4096))
            .unwrap_or_default();
        TaskOutcome {
            state: match finished.exit {
                run::Exit::Done if self.commit.is_some() => TaskState::Committed,
                run::Exit::Done | run::Exit::Failed => TaskState::Failed,
                run::Exit::Paused => TaskState::Paused,
            },
            run_task: "lead-1".to_string(),
            run: finished.run_id.clone(),
            branch: state.branch.clone(),
            commit: self.commit,
            summary: cut(&state.last_output_tail, 4096),
            diffstat,
            check: self.check,
            review: self.review,
            paused: state.paused.as_ref().map(|paused| PausedInfo {
                reason: pause_reason(&paused.reason),
                message: paused.message.clone(),
            }),
            message: None,
            tokens: self.tokens,
        }
    }

    fn add(&mut self, usage: &Usage) {
        let total = usage.tokens();
        self.tokens = self.tokens.saturating_add(total);
    }
}

/// A text cut at `limit` bytes on a character boundary.
pub(super) fn cut(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests;
