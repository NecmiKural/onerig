//! The chat screen's lead mode (design sections 7, 9 and 10): a thin adapter
//! from the core `Host`'s events to the tab's channel, the runner the host
//! runs tasks with, and the tab methods that show the host's events and start
//! a lead turn.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;

use onerig_core::config::Config;
use onerig_core::halt::Halt;
use onerig_core::lead::turn::LeadAnswer;
use onerig_core::lead::{Host, HostConfig, HostEvent, LeadTools, TaskOutcome, TaskState};
use onerig_core::session::{TranscriptEntry, messages, session_runs};
use onerig_core::store::{LogEntry, LogRecord, StateEvent};

use super::{BgEvent, Tab, join_thread, now_ms, panic_text};
use crate::lanes::Lanes;

/// One tab's lead machinery. Dropped or stopped with the tab.
pub(super) struct LeadMode {
    host: Host,
}

impl LeadMode {
    pub fn start(
        config: &Config,
        session_dir: &Path,
        session_id: &str,
        halt: &Halt,
        repo: &Path,
        data_home: &Path,
        tx: Sender<BgEvent>,
    ) -> Result<LeadMode, String> {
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
        // The tab polls the host's events itself; this channel is kept so a
        // later slice can send questions from the host without a new API.
        let _ = tx;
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
    fn ensure_lead(&mut self) -> bool {
        if self.lead.is_some() {
            return true;
        }
        let session_id = self.session_id();
        match LeadMode::start(
            &self.config,
            self.session.path(),
            &session_id,
            &self.main_halt,
            &self.main_repo,
            &self.data_home,
            self.tx.clone(),
        ) {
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
        // Only a session with no lead history needs the older conversation.
        let conversation = saved
            .as_ref()
            .filter(|saved| saved.session.is_some())
            .is_none()
            .then(|| self.conversation_tail());
        let mut lead_config = self.config.clone();
        lead_config.run.idle_timeout = onerig_core::lead::turn::idle_limit(&self.config);
        let session_id = self.session_id();
        let exe = self.exe.clone();
        let session_dir = self.session.path().to_path_buf();
        let owner_message = text.clone();
        let halt = self.main_halt.clone();
        let tx = self.tx.clone();
        let cwd = runs.planner_cwd.clone();
        let Ok(mut runner) = Lanes::build(&lead_config, &halt, &self.main_repo, &self.data_home)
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
    fn conversation_tail(&self) -> String {
        let messages = messages(&self.transcript);
        let mut lines: Vec<String> = messages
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

    pub(super) fn answer_question(&mut self, text: &str) {
        let Some(lead) = &self.lead else {
            return;
        };
        lead.tools().answer(text);
        self.chat.pending_question = None;
        self.append_record(TranscriptEntry::Owner {
            text: text.to_string(),
            btw: false,
            remote: false,
        });
        let line = format!("lead → ask_owner answered: \"{text}\"");
        self.append_record(TranscriptEntry::System { text: line.clone() });
        self.chat.push_system(&line);
    }

    pub(super) fn decline_question(&mut self) {
        let Some(lead) = &self.lead else {
            return;
        };
        lead.tools().decline();
        self.chat.pending_question = None;
        let line = "lead → ask_owner declined";
        self.append_record(TranscriptEntry::System {
            text: line.to_string(),
        });
        self.chat.push_system(line);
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
            HostEvent::ToolLine(line) => self.chat.push_system(&line),
            HostEvent::Question { text, choices } => {
                self.chat.pending_question = Some((text, choices));
                self.chat
                    .push_system("the lead waits for an answer: type it, or Esc to decline");
            }
        }
    }

    fn on_lead_record(&mut self, record: &LogRecord) {
        self.chat.apply_log(record, &mut self.formatter);
        if let LogEntry::State(StateEvent::JobUsage {
            usage, cost_micros, ..
        }) = &record.entry
        {
            self.chat.add_session_usage(usage, *cost_micros);
            self.save_session_usage();
        }
        self.tap_milestone(record);
    }

    fn on_lead_task_done(&mut self, task: &str, outcome: TaskOutcome) {
        // The host already gave the record to the tools; this is the display.
        let line = task_line(task, &outcome);
        self.append_record(TranscriptEntry::System { text: line.clone() });
        self.chat.push_system(&line);
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    pub(super) fn on_lead_turn_done(&mut self, runner: Lanes, result: Result<LeadAnswer, String>) {
        self.runner = Some(runner);
        join_thread(&mut self.main_thread);
        self.chat.main_busy = None;
        self.chat.pending_question = None;
        match result {
            Ok(answer) => {
                let usage = answer.usage;
                let total = usage.input + usage.output + usage.cache_read + usage.cache_write;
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
                };
                if let Err(error) = saved.write(self.session.path()) {
                    self.chat
                        .push_system(&format!("cannot save lead.json: {error}"));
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
                self.append_record(TranscriptEntry::System {
                    text: "lead turn stopped".into(),
                });
            }
            Err(error) => {
                self.clear_lead_session();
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
        self.on_main_panic(&format!("lead turn {err}"));
    }
}

/// The line a finished delegated task shows, and the one the transcript keeps.
fn task_line(task: &str, outcome: &TaskOutcome) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::test_support::fixture;
    use onerig_core::lead::{PausedInfo, ReviewInfo};
    use onerig_core::runner::Usage;
    use onerig_core::session::SessionDir;
    use serde_json::json;

    fn make_tab(steps: Vec<serde_json::Value>) -> (tempfile::TempDir, Tab) {
        let case = fixture(steps);
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let tab = Tab::new(&case.base, session, false).unwrap();
        (case._tmp, tab)
    }

    fn outcome(state: TaskState) -> TaskOutcome {
        let mut outcome = TaskOutcome::running("lead-1", "r1", "onerig/r1");
        outcome.state = state;
        outcome
    }

    fn lanes(tab: &Tab) -> Lanes {
        Lanes::build(&tab.config, &tab.main_halt, &tab.main_repo, &tab.data_home).unwrap()
    }

    fn save_lead_session(tab: &Tab) {
        onerig_core::lead::turn::LeadSession {
            v: 1,
            lane: "plan".into(),
            account: None,
            session: Some("ses_old".into()),
            tokens: 1,
        }
        .write(tab.session.path())
        .unwrap();
    }

    #[test]
    fn task_lines_name_every_state() {
        let mut committed = outcome(TaskState::Committed);
        committed.commit = Some("abc123".into());
        committed.review = Some(ReviewInfo {
            verdict: "approve".into(),
            summary: "ok".into(),
            issues: Vec::new(),
        });
        assert_eq!(
            task_line("t1", &committed),
            "lead → task T1 committed abc123 · review approve"
        );
        assert_eq!(
            task_line("t1", &outcome(TaskState::Committed)),
            "lead → task T1 committed ? · review none"
        );

        let mut paused = outcome(TaskState::Paused);
        paused.paused = Some(PausedInfo {
            reason: "quota".into(),
            message: "out".into(),
        });
        assert_eq!(task_line("t1", &paused), "lead → task T1 paused (quota)");
        assert_eq!(
            task_line("t1", &outcome(TaskState::Paused)),
            "lead → task T1 paused (unknown)"
        );

        let mut failed = outcome(TaskState::Failed);
        failed.message = Some("boom".into());
        assert_eq!(task_line("t1", &failed), "lead → task T1 failed: boom");
        assert_eq!(
            task_line("t1", &outcome(TaskState::Failed)),
            "lead → task T1 failed: failed"
        );

        assert_eq!(
            task_line("t1", &outcome(TaskState::Stopped)),
            "lead → task T1 stopped"
        );
        assert_eq!(
            task_line("t1", &outcome(TaskState::Queued)),
            "lead → task T1 queued"
        );
        assert_eq!(
            task_line("t1", &outcome(TaskState::Running)),
            "lead → task T1 running"
        );
    }

    #[test]
    fn host_events_show_records_tasks_tools_and_questions() {
        let (_tmp, mut tab) = make_tab(vec![]);

        tab.on_host_event(HostEvent::Record(LogRecord {
            ts: 1,
            task: None,
            attempt: None,
            lane: None,
            entry: LogEntry::State(StateEvent::Done {
                branch: "onerig/r1".into(),
            }),
        }));
        assert!(
            tab.chat
                .lines
                .last()
                .unwrap()
                .contains("done: branch onerig/r1"),
            "{:?}",
            tab.chat.lines
        );

        tab.on_host_event(HostEvent::TaskStarted {
            task: "t1".into(),
            run: "r1".into(),
        });
        assert_eq!(
            tab.transcript.last().unwrap().entry,
            TranscriptEntry::Run {
                run: "r1".into(),
                from_owner: false,
                lead: true,
            }
        );

        let mut done = outcome(TaskState::Failed);
        done.message = Some("boom".into());
        let line = task_line("t1", &done);
        tab.on_host_event(HostEvent::TaskDone {
            task: "t1".into(),
            outcome: Box::new(done),
        });
        assert_eq!(
            tab.transcript.last().unwrap().entry,
            TranscriptEntry::System { text: line.clone() }
        );
        assert!(
            tab.chat
                .lines
                .iter()
                .any(|chat_line| chat_line.ends_with(&line))
        );

        tab.on_host_event(HostEvent::ToolLine("lead → delegate".into()));
        assert_eq!(tab.chat.lines.last().unwrap(), "onerig  lead → delegate");

        tab.on_host_event(HostEvent::Question {
            text: "which?".into(),
            choices: vec!["a".into()],
        });
        assert_eq!(
            tab.chat.pending_question,
            Some(("which?".into(), vec!["a".into()]))
        );
        assert!(
            tab.chat
                .lines
                .last()
                .unwrap()
                .contains("the lead waits for an answer")
        );
    }

    #[test]
    fn a_done_lead_turn_saves_the_session_and_records_the_answer() {
        let (_tmp, mut tab) = make_tab(vec![]);
        let runner = lanes(&tab);
        let usage = Usage {
            input: 3,
            output: 4,
            ..Default::default()
        };
        tab.on_lead_turn_done(
            runner,
            Ok(LeadAnswer {
                lane: "plan".into(),
                text: "the answer".into(),
                session: Some("ses_1".into()),
                usage,
            }),
        );

        let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
        assert_eq!(saved.lane, "plan");
        assert_eq!(saved.session.as_deref(), Some("ses_1"));
        assert_eq!(saved.tokens, 7);
        assert_eq!(
            tab.transcript.last().unwrap().entry,
            TranscriptEntry::Planner {
                text: "the answer".into(),
                plan: None,
                btw: false,
            }
        );
    }

    #[test]
    fn a_stopped_lead_turn_clears_the_session_and_says_so() {
        let (_tmp, mut tab) = make_tab(vec![]);
        save_lead_session(&tab);

        tab.on_lead_turn_done(lanes(&tab), Err("stopped".into()));

        let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
        assert_eq!(saved.session, None);
        assert_eq!(
            tab.transcript.last().unwrap().entry,
            TranscriptEntry::System {
                text: "lead turn stopped".into(),
            }
        );
    }

    #[test]
    fn a_failed_lead_turn_clears_the_session_and_names_the_error() {
        let (_tmp, mut tab) = make_tab(vec![]);
        save_lead_session(&tab);

        tab.on_lead_turn_done(lanes(&tab), Err("boom".into()));

        let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
        assert_eq!(saved.session, None);
        assert_eq!(
            tab.transcript.last().unwrap().entry,
            TranscriptEntry::System {
                text: "lead turn failed: boom".into(),
            }
        );
    }

    #[test]
    fn the_conversation_tail_keeps_the_newest_twelve_messages() {
        let (_tmp, mut tab) = make_tab(vec![]);
        for index in 1..=15 {
            let text = format!("msg-{index:02}");
            if index % 2 == 0 {
                tab.append_record(TranscriptEntry::Planner {
                    text,
                    plan: None,
                    btw: false,
                });
            } else {
                tab.append_record(TranscriptEntry::Owner {
                    text,
                    btw: false,
                    remote: false,
                });
            }
        }

        let tail = tab.conversation_tail();
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.len(), 12, "{tail}");
        assert!(lines[0].ends_with("msg-04"), "{tail}");
        assert!(lines[11].ends_with("msg-15"), "{tail}");
        assert!(!tail.contains("msg-03"), "{tail}");
    }

    #[test]
    fn ensure_lead_starts_one_host_and_keeps_it() {
        let (_tmp, mut tab) = make_tab(vec![]);

        assert!(tab.ensure_lead());
        let tools = Arc::clone(&tab.lead.as_ref().unwrap().tools());
        assert!(tab.ensure_lead());
        let again = Arc::clone(&tab.lead.as_ref().unwrap().tools());

        assert!(Arc::ptr_eq(&tools, &again));
        assert!(tab.session.path().join("mcp.json").is_file());
        tab.close();
    }

    #[test]
    fn a_lead_turn_runs_on_the_fake_lane_and_lands_in_the_transcript() {
        let (_tmp, mut tab) = make_tab(vec![json!({
            "lane": "plan",
            "session": "ses_1",
            "outcome": { "type": "done", "text": "lead says hi", "structured": null }
        })]);

        tab.start_lead_turn("hello".into());
        tab.main_thread.take().unwrap().join().unwrap();
        tab.drain_bg();

        assert_eq!(
            tab.transcript.first().unwrap().entry,
            TranscriptEntry::Owner {
                text: "hello".into(),
                btw: false,
                remote: false,
            }
        );
        assert_eq!(
            tab.transcript.last().unwrap().entry,
            TranscriptEntry::Planner {
                text: "lead says hi".into(),
                plan: None,
                btw: false,
            }
        );
        let saved = onerig_core::lead::turn::LeadSession::read(tab.session.path()).unwrap();
        assert_eq!(saved.session.as_deref(), Some("ses_1"));
        assert!(
            tab.chat
                .lines
                .iter()
                .any(|line| line.contains("lead says hi")),
            "{:?}",
            tab.chat.lines
        );
        tab.close();
    }
}
