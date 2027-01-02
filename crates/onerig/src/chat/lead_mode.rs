//! The chat screen's lead mode (design sections 7, 9 and 10): a thin adapter
//! from the core `Host`'s events to the tab's channel, the runner the host
//! runs tasks with, and the tab methods that show the host's events and start
//! a lead turn.

use std::path::Path;
use std::sync::Arc;
use std::thread;

use onerig_core::config::Config;
use onerig_core::halt::Halt;
use onerig_core::lead::turn::LeadAnswer;
use onerig_core::lead::{Host, HostConfig, HostEvent, LeadTools, TaskOutcome, TaskState};
use onerig_core::session::{TranscriptEntry, messages, session_runs};
use onerig_core::store::{LogEntry, LogRecord, StateEvent};

use super::{BgEvent, Tab, join_thread, now_ms, panic_text};
use crate::lanes::Lanes;

/// One tab's lead machinery, or `onerig lead`'s. Dropped or stopped with it.
pub(crate) struct LeadMode {
    host: Host,
}

/// What one tab's lead link is built from: the tab's config, session and
/// folders, its root halt, and the `projects.toml` `list_projects` reads.
pub(crate) struct LeadStart<'a> {
    pub config: &'a Config,
    pub session_dir: &'a Path,
    pub session_id: &'a str,
    pub halt: &'a Halt,
    pub repo: &'a Path,
    pub data_home: &'a Path,
    pub projects_path: &'a Path,
}

impl LeadMode {
    pub fn start(start: LeadStart<'_>) -> Result<LeadMode, String> {
        let LeadStart {
            config,
            session_dir,
            session_id,
            halt,
            repo,
            data_home,
            projects_path,
        } = start;
        let build_halt = halt.clone();
        let build_repo = repo.to_path_buf();
        let build_data = data_home.to_path_buf();
        let make_runner = Box::new(move |task_config: &Config| {
            Lanes::build(task_config, &build_halt, &build_repo, &build_data)
                .ok()
                .map(|runner| Box::new(runner) as Box<dyn onerig_core::runner::Runner + Send>)
        });
        let host = Host::start(
            HostConfig {
                config,
                session_dir,
                session_id,
                repo,
                data_home,
                stop: halt,
            },
            make_runner,
        )?;
        host.tools.set_projects_path(projects_path.to_path_buf());
        Ok(LeadMode { host })
    }

    pub fn tools(&self) -> Arc<LeadTools> {
        Arc::clone(&self.host.tools)
    }

    /// One host event, when there is one. Called from the tab's own loop.
    pub fn event(&self) -> Option<HostEvent> {
        self.host.events().try_recv().ok()
    }

    pub fn stop(&mut self) {
        self.host.stop();
    }
}

impl Tab {
    /// The lanes of `roles.lead` that can actually lead: automatic, and a
    /// harness that takes an MCP server and resumes a session.
    pub(super) fn lead_lanes(&self) -> Vec<String> {
        self.config
            .roles
            .lead
            .iter()
            .filter(|name| {
                self.config.lanes.get(*name).is_some_and(|lane| {
                    !lane.is_off() && !lane.is_manual() && lane.harness.can_lead()
                })
            })
            .cloned()
            .collect()
    }

    /// Starts the tab's link and executor once.
    pub(super) fn ensure_lead(&mut self) -> bool {
        if self.lead.is_some() {
            return true;
        }
        let session_id = self.session_id();
        match LeadMode::start(LeadStart {
            config: &self.config,
            session_dir: self.session.path(),
            session_id: &session_id,
            halt: &self.main_halt,
            repo: &self.checkout,
            data_home: &self.data_home,
            projects_path: &onerig_core::projects::path(&self.config_path),
        }) {
            Ok(mode) => {
                self.lead = Some(mode);
                true
            }
            Err(error) => {
                self.chat.push_system(&error);
                false
            }
        }
    }

    pub(super) fn start_lead_turn(&mut self, text: String) {
        if !self.ensure_lead() {
            // ensure_lead already said why the link did not open; the message
            // is still answered, by the plain planner, so it is not lost.
            self.chat
                .push_system("lead mode: running the planner for this message");
            self.start_planner_turn(text, false, None);
            return;
        }
        let Some(tools) = self.lead.as_ref().map(|lead| lead.tools()) else {
            return;
        };
        if !std::mem::take(&mut self.owner_recorded) {
            self.append_record(TranscriptEntry::Owner {
                text: text.clone(),
                btw: false,
                remote: false,
            });
        }
        let runs = session_runs(&self.main_repo, &self.transcript);
        tools.begin_message(runs.latest_done_branch.clone());
        let saved = onerig_core::lead::turn::LeadSession::read(self.session.path());
        let conversation = self.prior_conversation(&text);
        let memory = self
            .config
            .memory
            .read
            .then(|| onerig_core::memory::for_prompt(&self.main_repo))
            .flatten();
        let mut lead_config = self.config.clone();
        lead_config.run.idle_timeout = onerig_core::lead::turn::idle_limit(&self.config);
        lead_config.run.job_timeout = onerig_core::lead::turn::turn_limit(&self.config);
        let session_id = self.session_id();
        let exe = self.exe.clone();
        let session_dir = self.session.path().to_path_buf();
        let owner_message = text.clone();
        let halt = self.main_halt.clone();
        let tx = self.tx.clone();
        // The checkout the tasks work in, never a finished run's worktree
        // that planner_cwd prefers: that may be gone by the next turn, and
        // the lead's own shell belongs where the owner works.
        let cwd = self.checkout.clone();
        let Ok(mut runner) = Lanes::build(&lead_config, &halt, &self.main_repo, &self.data_home)
            .map(|lanes| lanes.with_idle_pause(tools.idle_pause()))
        else {
            self.chat.push_system("cannot build the lead's lanes");
            return;
        };
        self.main_halt.clear_stop();
        self.chat.main_busy = Some("lead".into());
        self.main_thread = Some(thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut turn = onerig_core::lead::turn::LeadTurn {
                    config: &lead_config,
                    runner: &mut runner,
                    stop: &halt,
                    cwd: &cwd,
                    session_dir: &session_dir,
                    exe: &exe,
                    session_id: &session_id,
                    saved,
                    owner_message: &owner_message,
                    tools: &tools,
                    conversation: conversation.as_deref(),
                    memory: memory.as_deref(),
                };
                let result = onerig_core::lead::turn::run_turn(&mut turn, &mut |_| {});
                (runner, result)
            }));
            let msg = match outcome {
                Ok((runner, result)) => BgEvent::LeadTurnDone(runner, Box::new(result)),
                Err(panic) => BgEvent::LeadTurnPanicked(panic_text(panic)),
            };
            let _ = tx.send(msg);
        }));
    }

    /// The newest messages of a session that predates lead mode, so the first
    /// lead turn starts with what was said.
    #[cfg(test)]
    fn conversation_tail(&self) -> String {
        format_conversation(&messages(&self.transcript))
    }

    /// The conversation before the current owner message, when there is one.
    fn prior_conversation(&self, current: &str) -> Option<String> {
        let messages = messages(&self.transcript);
        let prior = match messages.last() {
            Some(last) if last.from_owner && last.text == current => {
                &messages[..messages.len() - 1]
            }
            _ => &messages[..],
        };
        let text = format_conversation(prior);
        (!text.is_empty()).then_some(text)
    }

    pub(super) fn answer_question(&mut self, text: &str) {
        let Some(lead) = &self.lead else {
            return;
        };
        lead.tools().answer(text);
        self.chat.close_question();
        if !self.owner_recorded {
            self.append_record(TranscriptEntry::Owner {
                text: text.to_string(),
                btw: false,
                remote: false,
            });
        }
        let line = format!("lead → ask_owner answered: \"{text}\"");
        self.append_record(TranscriptEntry::System { text: line.clone() });
        self.chat.push_system(&line);
        self.tap_as(&line, true);
    }

    pub(super) fn decline_question(&mut self) {
        let Some(lead) = &self.lead else {
            return;
        };
        lead.tools().decline();
        self.chat.close_question();
        let line = "lead → ask_owner declined";
        self.append_record(TranscriptEntry::System {
            text: line.to_string(),
        });
        self.chat.push_system(line);
        self.tap_as(line, true);
    }

    /// One event from the tab's lead host (step 46).
    pub(super) fn on_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::Record(record) => self.on_lead_record(&record),
            HostEvent::TaskStarted { run, .. } => {
                self.append_record(TranscriptEntry::Run {
                    run,
                    from_owner: false,
                    lead: true,
                });
            }
            HostEvent::TaskDone { task, outcome } => self.on_lead_task_done(&task, *outcome),
            HostEvent::ToolLine(line) => self.on_lead_tool_line(line),
            HostEvent::Question { text, choices } => {
                onerig_core::debuglog::record(
                    &self.data_home,
                    "lead",
                    "question",
                    serde_json::json!({
                        "session": self.session_id(),
                        "text": onerig_core::debuglog::clip(&text, 240),
                        "choices": choices
                            .iter()
                            .map(|choice| onerig_core::debuglog::clip(choice, 100))
                            .collect::<Vec<_>>(),
                    }),
                );
                let mut prompt = format!("Lead asks: {text}");
                for choice in &choices {
                    prompt.push('\n');
                    prompt.push_str(choice);
                }
                prompt.push_str("\nReply here to answer.");
                if self.outbound.is_some() && !choices.is_empty() {
                    // The screen sends these choices as buttons on the phone,
                    // the way every other choice is sent (the question's offer).
                    self.question_offer = Some((prompt, choices.clone()));
                } else {
                    self.tap(&prompt);
                }
                self.chat.open_question(text, choices);
                self.chat
                    .push_system("the lead waits for an answer: type it, or Esc to decline");
            }
        }
    }

    fn on_lead_tool_line(&mut self, line: String) {
        onerig_core::debuglog::record(
            &self.data_home,
            "lead",
            "tool",
            serde_json::json!({
                "session": self.session_id(),
                "line": onerig_core::debuglog::clip(&line, 240),
            }),
        );
        self.chat.push_system(&line);
        if should_tap_tool_line(&line) {
            self.tap_as(&line, true);
        }
    }

    fn on_lead_record(&mut self, record: &LogRecord) {
        self.chat.apply_log(record, &mut self.formatter);
        if let LogEntry::State(StateEvent::JobUsage {
            usage, cost_micros, ..
        }) = &record.entry
        {
            self.chat.add_session_usage(usage, *cost_micros);
            self.chat
                .refresh_quota(&self.config, &self.data_home, now_ms());
            self.save_session_usage();
        }
        self.tap_milestone(record);
    }

    pub(super) fn on_lead_task_done(&mut self, task: &str, outcome: TaskOutcome) {
        // The host already gave the record to the tools; this is the display.
        let line = task_line(task, &outcome);
        self.mark_finished();
        self.append_record(TranscriptEntry::System { text: line.clone() });
        self.chat.push_system(&line);
        // The phone hears a delegated task's end (committed or paused) even
        // when the lead has not finished its own turn yet; a commit is one more
        // step, so it makes no sound.
        self.tap_as(&line, outcome.state == TaskState::Committed);
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    pub(super) fn on_lead_turn_done(&mut self, runner: Lanes, result: Result<LeadAnswer, String>) {
        self.runner = Some(runner);
        join_thread(&mut self.main_thread);
        self.chat.main_busy = None;
        self.chat.work_failed = result.is_err();
        self.trim_delivered_steers();
        self.chat.close_question();
        self.mark_finished();
        match result {
            Ok(answer) => {
                let usage = answer.usage;
                let total = usage.tokens();
                let tokens = if let Some(lead) = &self.lead {
                    lead.tools().record_lead_tokens(total);
                    lead.tools().lead_tokens()
                } else {
                    total
                };
                let account = self
                    .config
                    .lanes
                    .get(&answer.lane)
                    .and_then(|lane| lane.account.clone());
                let saved = onerig_core::lead::turn::LeadSession {
                    v: 1,
                    lane: answer.lane,
                    account,
                    session: answer.session,
                    tokens,
                    steps: answer.steps,
                };
                if let Err(error) = saved.write(self.session.path()) {
                    self.chat
                        .push_system(&format!("cannot save lead.json: {error}"));
                }
                // A turn that ends with no words still tells the owner it
                // ended: the phone gets the note instead of silence.
                if answer.text.trim().is_empty() {
                    let line = "lead finished its turn with no message";
                    self.append_record(TranscriptEntry::System {
                        text: line.to_string(),
                    });
                    self.tap(line);
                }
                self.append_record(TranscriptEntry::Planner {
                    text: answer.text,
                    plan: None,
                    btw: false,
                });
                if !usage.is_all_zero() {
                    let cost = onerig_core::config::job_cost(Some(&usage), None);
                    self.chat.add_session_usage(&usage, cost);
                    self.save_session_usage();
                }
            }
            Err(error) if error == "stopped" => {
                self.clear_lead_session();
                self.tap("lead turn stopped");
                self.append_record(TranscriptEntry::System {
                    text: "lead turn stopped".into(),
                });
            }
            Err(error) => {
                self.clear_lead_session();
                self.tap(&super::format::turn_failure_line("lead", &error));
                self.append_record(TranscriptEntry::System {
                    text: format!("lead turn failed: {error}"),
                });
            }
        }
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    /// A killed or failed turn may leave a session with a tool call and no
    /// result; the next message starts cold, as step 18 does for workers.
    fn clear_lead_session(&mut self) {
        let Some(saved) = onerig_core::lead::turn::LeadSession::read(self.session.path()) else {
            return;
        };
        let cleared = onerig_core::lead::turn::LeadSession {
            session: None,
            ..saved
        };
        let _ = cleared.write(self.session.path());
    }

    pub(super) fn on_lead_turn_panicked(&mut self, err: &str) {
        self.clear_lead_session();
        self.chat.close_question();
        self.on_main_panic(&format!("lead turn {err}"));
        self.trim_delivered_steers();
    }

    /// Steered words the lead already saw in a tool result need no turn of
    /// their own; the ones it never saw stay queued and are sent next.
    pub(super) fn trim_delivered_steers(&mut self) {
        if let Some(lead) = &self.lead {
            self.queue = lead.tools().steer_pending();
        }
    }
}

/// Formats the newest twelve messages as the conversation tail.
fn format_conversation(msgs: &[onerig_core::turn::ChatMessage]) -> String {
    let mut lines: Vec<String> = msgs
        .iter()
        .rev()
        .take(12)
        .map(|message| {
            let who = if message.from_owner {
                "owner"
            } else {
                "planner"
            };
            format!("{who}: {}", message.text)
        })
        .collect();
    lines.reverse();
    let mut text = lines.join("\n");
    if text.chars().count() > 8000 {
        text = text.chars().skip(text.chars().count() - 8000).collect();
    }
    text
}

/// The line a finished delegated task shows, and the one the transcript keeps.
pub(crate) fn task_line(task: &str, outcome: &TaskOutcome) -> String {
    let id = task.to_uppercase();
    match outcome.state {
        TaskState::Committed => format!(
            "lead → task {id} committed {} · review {}",
            outcome.commit.as_deref().unwrap_or("?"),
            outcome
                .review
                .as_ref()
                .map(|review| review.verdict.as_str())
                .unwrap_or("none")
        ),
        TaskState::Paused => format!(
            "lead → task {id} paused ({})",
            outcome
                .paused
                .as_ref()
                .map(|paused| paused.reason.as_str())
                .unwrap_or("unknown")
        ),
        TaskState::Failed => {
            let why = outcome.message.as_deref().unwrap_or("failed");
            format!("lead → task {id} failed: {why}")
        }
        TaskState::Stopped => format!("lead → task {id} stopped"),
        TaskState::Queued | TaskState::Running => {
            format!("lead → task {id} {}", outcome.state.name())
        }
    }
}

/// Whether a lead tool line should also be mirrored quietly to Telegram and
/// the web page. `ask_owner` is skipped while waiting because
/// `HostEvent::Question` immediately sends the full prompt (and buttons)
/// right after it; an `ask_owner refused:` line is still mirrored.
fn should_tap_tool_line(line: &str) -> bool {
    !line.starts_with("lead → ask_owner \"")
}

#[cfg(test)]
mod tests;
