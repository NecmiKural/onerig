//! Interactive chat screen loop, session replay, background workers, and
//! `/model` config persistence (design sections 5, 6, 8 and 9).

mod config_cmd;
pub mod format;
mod lead_mode;
mod memory_cmd;
pub mod picker;
mod remote;
mod remote_model;
mod remote_web;
pub mod render;
pub mod sessions;
pub mod state;
mod style;
mod tabs;
mod terminal;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use onerig_core::config::{self, Config, HarnessKind, SessionModels};
use onerig_core::halt::Halt;
use onerig_core::plan::owner_plan;
use onerig_core::run::{self, Env, NewRun};
use onerig_core::session::{SessionDir, TranscriptEntry, TranscriptRecord, messages, session_runs};
use onerig_core::store::{Lock, LogEntry, LogRecord, RunDir, StateEvent};
use onerig_core::turn::{ActiveRun, Proposal, TurnPrompt, TurnResult, run_turn};
use onerig_core::worktree::Git;
use ratatui::crossterm::event::{
    self, Event, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};

use crate::chat::format::{LogFormatter, pause_reason_word};
use crate::chat::picker::{fetch_agy_models, fetch_opencode_models};
use crate::chat::state::{Chat, CommandAction};
use crate::chat::tabs::Screen;
use crate::lanes::{Lanes, vendor_terms_warning};

const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub struct ChatContext {
    pub config: Config,
    pub config_path: PathBuf,
    /// `remote.toml` beside the global configuration, whatever file the
    /// screen's own configuration came from.
    pub remote_path: PathBuf,
    pub main_repo: PathBuf,
    pub data_home: PathBuf,
    pub stop: Halt,
    pub exe: PathBuf,
    /// The folder is not a git repository, so a run locks it while it works.
    pub plain_folder: bool,
    /// One session per tab, the last one active; never empty.
    pub sessions: Vec<SessionDir>,
    pub resume: bool,
    /// The line `update::result_line` gave when an update restarted onerig.
    pub update_result: Option<String>,
}

/// Why the screen closed.
#[derive(Debug, PartialEq, Eq)]
pub enum ChatExit {
    Quit,
    Update {
        sessions: Vec<String>,
        /// The phone or web page asked, so no failure waits for Enter.
        from_remote: bool,
    },
}

enum BgEvent {
    MainRecord(LogRecord),
    MainTurnDone(Lanes, TurnResult),
    MainRunDone(Lanes, Box<Result<run::Finished, run::RunError>>),
    MainPanicked(String),
    SideTurnDone(TurnResult),
    SidePanicked(String),
    Models(onerig_core::config::HarnessKind, Vec<(String, String)>),
    LeadTurnDone(
        Lanes,
        Box<Result<onerig_core::lead::turn::LeadAnswer, String>>,
    ),
    LeadTurnPanicked(String),
}

/// What every tab is built from: the configuration and its path, the folder
/// the sessions live in, the root halt (signals set its quit flag), and the
/// binary `/update` installs.
#[derive(Clone)]
struct TabBase {
    config: Config,
    config_path: PathBuf,
    remote_path: PathBuf,
    main_repo: PathBuf,
    data_home: PathBuf,
    stop: Halt,
    exe: PathBuf,
    plain_folder: bool,
    allow_fake: bool,
    installed_harnesses: Vec<HarnessKind>,
}

pub fn run(ctx: ChatContext) -> anyhow::Result<ChatExit> {
    open_screen(ctx)?.run()
}

/// The screen with one tab per session, the last one active. Tabs are built
/// before the terminal changes, so a held lock stops here.
fn open_screen(ctx: ChatContext) -> anyhow::Result<Screen> {
    let allow_fake = std::env::var_os("ONERIG_TEST").is_some()
        || ctx
            .config
            .lanes
            .values()
            .any(|lane| lane.harness == HarnessKind::Fake);
    let installed_harnesses = detect_installed_harnesses();
    let base = TabBase {
        config: ctx.config,
        config_path: ctx.config_path,
        remote_path: ctx.remote_path,
        main_repo: ctx.main_repo,
        data_home: ctx.data_home,
        stop: ctx.stop,
        exe: ctx.exe,
        plain_folder: ctx.plain_folder,
        allow_fake,
        installed_harnesses,
    };
    let tabs = open_tabs(&base, ctx.sessions, ctx.resume)?;
    let mut screen = Screen::new(base, tabs);
    screen.update_result = ctx.update_result;
    Ok(screen)
}

fn detect_installed_harnesses() -> Vec<HarnessKind> {
    harness_candidates()
        .into_iter()
        .filter(|kind| onerig_core::process::which(Path::new(kind.name())).is_some())
        .collect()
}

/// The harnesses `/model` can offer, taken from the catalog so a harness
/// added there is looked for here too.
fn harness_candidates() -> Vec<HarnessKind> {
    onerig_core::catalog::ALL_HARNESSES
        .iter()
        .map(|choice| choice.kind())
        .collect()
}

fn open_tabs(base: &TabBase, sessions: Vec<SessionDir>, resume: bool) -> anyhow::Result<Vec<Tab>> {
    sessions
        .into_iter()
        .map(|session| Tab::new(base, session, resume))
        .collect()
}

/// Where the remote target tab sends what happens in it: the Telegram sender
/// when it is live, and the web page's buffer when it is live.
#[derive(Clone)]
struct OutboundTap {
    telegram: Option<(i64, Sender<crate::remote::Outbound>)>,
    web: Option<Arc<Mutex<crate::remote::web::WebState>>>,
    /// The Telegram topic of the tab, when it has one (design 11.5).
    thread: Option<i64>,
}

impl OutboundTap {
    fn send(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some((chat_id, tx)) = &self.telegram {
            let _ = tx.send(crate::remote::Outbound::Text {
                chat_id: *chat_id,
                thread: self.thread,
                text: text.to_string(),
            });
        }
        self.send_web(text);
    }

    /// Telegram needs a long text in parts; the web page takes it whole.
    fn send_parts(&self, text: &str) {
        if let Some((chat_id, tx)) = &self.telegram {
            for part in crate::remote::split_outbound(text) {
                let _ = tx.send(crate::remote::Outbound::Text {
                    chat_id: *chat_id,
                    thread: self.thread,
                    text: part,
                });
            }
        }
        self.send_web(text);
    }

    fn send_web(&self, text: &str) {
        if let Some(state) = &self.web
            && let Ok(mut state) = state.lock()
        {
            state.push_outbound(text);
        }
    }
}

/// One session and its workers, with the session lock held for its life.
struct Tab {
    config: Config,
    config_path: PathBuf,
    main_repo: PathBuf,
    data_home: PathBuf,
    main_halt: Halt,
    session: SessionDir,
    /// Held for the tab's life; releasing it is the drop of this field.
    _lock: Lock,
    /// The folder is not a git repository.
    plain_folder: bool,
    session_models: Option<SessionModels>,
    transcript: Vec<TranscriptRecord>,
    raw_seq: u64,
    chat: Chat,
    formatter: LogFormatter,
    runner: Option<Lanes>,
    main_thread: Option<JoinHandle<()>>,
    side_thread: Option<JoinHandle<()>>,
    record_next_run: Option<bool>,
    agy_fetched: bool,
    opencode_fetched: bool,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    /// The remote line already recorded, so starting its planner turn must
    /// not record a second owner message.
    owner_recorded: bool,
    /// Set only on the remote target tab; what it does is sent to the phone.
    outbound: Option<OutboundTap>,
    /// A project revision `/config undo` showed and `/config undo yes` restores.
    pending_undo: Option<config_cmd::PendingUndo>,
    /// Explicit custom title persisted in `title.txt` (overrides `owner_title`).
    custom_title: Option<String>,
    /// Whether the tab's Telegram topic still carries a generic `"session N"`
    /// placeholder and should be renamed automatically on the first message.
    auto_title_topic: bool,
    /// The binary a lead's MCP server is started from.
    exe: PathBuf,
    /// The tab's link and task executor (step 46), started with the first
    /// lead turn and stopped with the tab.
    lead: Option<lead_mode::LeadMode>,
    /// Whether the "no lane can lead" notice was shown.
    lead_notice: bool,
}

fn load_valid_session_models(
    base: &TabBase,
    session: &SessionDir,
) -> Result<Option<SessionModels>, String> {
    let models = session
        .read_models(base.allow_fake)
        .map_err(|err| format!("cannot read session models.toml: {err}"))?;
    let Some(models) = models else {
        return Ok(None);
    };
    config::validate_session_models_with_fake(&models, &base.config, base.allow_fake)
        .map_err(|err| format!("ignoring untrusted session models.toml: {err}"))?;
    Ok(Some(models))
}

impl Tab {
    fn new(base: &TabBase, session: SessionDir, resume: bool) -> anyhow::Result<Tab> {
        let lock = session.lock()?;
        let main_halt = base.stop.with_shared_quit();
        let (tx, rx) = mpsc::channel();
        let (mut session_models, mut session_warning) =
            match load_valid_session_models(base, &session) {
                Ok(models) => (models, None),
                Err(err) => (None, Some(err)),
            };
        let (effective_config, runner) = match &session_models {
            Some(models) => {
                let candidate = config::apply_session_models(&base.config, models);
                match Lanes::build(&candidate, &main_halt, &base.main_repo, &base.data_home) {
                    Ok(runner) => (candidate, runner),
                    Err(err) => {
                        session_models = None;
                        session_warning = Some(format!(
                            "ignoring session models.toml (cannot build lanes): {err}"
                        ));
                        (
                            base.config.clone(),
                            Lanes::build(
                                &base.config,
                                &main_halt,
                                &base.main_repo,
                                &base.data_home,
                            )?,
                        )
                    }
                }
            }
            None => (
                base.config.clone(),
                Lanes::build(&base.config, &main_halt, &base.main_repo, &base.data_home)?,
            ),
        };
        let guard_warning = runner.guard_warning().map(str::to_string);
        let raw_seq = session.next_raw_log_seq();
        let session_usage = session.read_usage()?;
        let custom_title = session.read_title().ok().flatten();
        let mut chat = Chat::new(&effective_config);
        chat.has_session_models = session_models.is_some();
        let mut tab = Tab {
            chat,
            config: effective_config,
            config_path: base.config_path.clone(),
            main_repo: base.main_repo.clone(),
            data_home: base.data_home.clone(),
            main_halt,
            session,
            _lock: lock,
            plain_folder: base.plain_folder,
            session_models,
            transcript: Vec::new(),
            raw_seq,
            formatter: LogFormatter::default(),
            runner: Some(runner),
            main_thread: None,
            side_thread: None,
            record_next_run: None,
            agy_fetched: false,
            opencode_fetched: false,
            tx,
            rx,
            owner_recorded: false,
            outbound: None,
            pending_undo: None,
            custom_title,
            auto_title_topic: false,
            exe: base.exe.clone(),
            lead: None,
            lead_notice: false,
        };
        tab.chat.session_usage = session_usage;
        tab.chat
            .refresh_quota(&tab.config, &tab.data_home, now_ms());
        if resume {
            tab.replay_session()?;
        }
        if let Some(warning) = session_warning {
            tab.chat.push_system(&warning);
        }
        if let Some(warning) = vendor_terms_warning(&tab.config) {
            tab.chat.push_system(&warning);
        }
        if let Some(warning) = crate::lanes::cost_warning(&tab.config, &tab.data_home) {
            tab.chat.push_system(&warning);
        }
        if let Some(warning) = guard_warning {
            tab.chat.push_system(&warning);
        }
        Ok(tab)
    }

    fn replay_session(&mut self) -> anyhow::Result<()> {
        let records = self.session.read_transcript()?;
        for record in &records {
            self.chat.apply_transcript(&record.entry);
            if let TranscriptEntry::Run { run, .. } = &record.entry {
                self.replay_run(run);
            }
        }
        self.transcript = records;
        Ok(())
    }

    fn replay_run(&mut self, run_id: &str) {
        let Ok(dir) = RunDir::open(&self.main_repo, run_id) else {
            return;
        };
        self.formatter = LogFormatter::default();
        if let Ok(plan) = dir.read_plan() {
            self.formatter.load_plan(&plan);
        }
        if let Ok(logs) = dir.read_log() {
            for log in &logs {
                self.chat.apply_log(log, &mut self.formatter);
            }
        }
    }

    fn drain_bg(&mut self) -> bool {
        let mut changed = false;
        while let Some(event) = self.lead.as_ref().and_then(|lead| lead.event()) {
            changed = true;
            self.on_host_event(event);
        }
        while let Ok(msg) = self.rx.try_recv() {
            changed = true;
            self.on_bg(msg);
        }
        changed
    }

    fn on_bg(&mut self, msg: BgEvent) {
        match msg {
            BgEvent::MainRecord(record) => self.on_main_record(&record),
            BgEvent::MainTurnDone(runner, result) => self.on_main_turn_done(runner, result),
            BgEvent::MainRunDone(runner, result) => self.on_main_run_done(runner, *result),
            BgEvent::MainPanicked(err) => self.on_main_panic(&err),
            BgEvent::SideTurnDone(result) => self.on_side_turn_done(result),
            BgEvent::SidePanicked(err) => self.on_side_panic(&err),
            BgEvent::Models(kind, models) => self.chat.set_harness_models(kind, models),
            BgEvent::LeadTurnDone(runner, result) => self.on_lead_turn_done(runner, *result),
            BgEvent::LeadTurnPanicked(err) => self.on_lead_turn_panicked(&err),
        }
    }

    /// One event from the tab's lead host (step 46).
    fn on_host_event(&mut self, event: onerig_core::lead::HostEvent) {
        use onerig_core::lead::HostEvent;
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

    fn on_lead_task_done(&mut self, task: &str, outcome: onerig_core::lead::TaskOutcome) {
        // The host already gave the record to the tools; this is the display.
        let line = task_line(task, &outcome);
        self.append_record(TranscriptEntry::System { text: line.clone() });
        self.chat.push_system(&line);
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    fn on_lead_turn_done(
        &mut self,
        runner: Lanes,
        result: Result<onerig_core::lead::turn::LeadAnswer, String>,
    ) {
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

    fn on_lead_turn_panicked(&mut self, err: &str) {
        self.clear_lead_session();
        self.on_main_panic(&format!("lead turn {err}"));
    }

    fn on_main_record(&mut self, record: &LogRecord) {
        if let LogEntry::State(StateEvent::Run { run_id, .. }) = &record.entry
            && let Some(from_owner) = self.record_next_run.take()
        {
            self.append_record(TranscriptEntry::Run {
                run: run_id.clone(),
                from_owner,
                lead: false,
            });
        }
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

    fn on_main_turn_done(&mut self, runner: Lanes, result: TurnResult) {
        self.runner = Some(runner);
        join_thread(&mut self.main_thread);
        self.chat.main_busy = None;
        self.finish_turn(result, false);
    }

    fn on_side_turn_done(&mut self, result: TurnResult) {
        join_thread(&mut self.side_thread);
        self.chat.side_busy = false;
        self.finish_turn(result, true);
    }

    fn finish_turn(&mut self, result: TurnResult, btw: bool) {
        match result {
            TurnResult::Answered(answer) => {
                let usage = answer.usage;
                self.append_record(TranscriptEntry::Planner {
                    text: answer.reply,
                    plan: answer.proposal,
                    btw,
                });
                if !usage.is_all_zero() {
                    let cost = onerig_core::config::job_cost(Some(&usage), None);
                    self.chat.add_session_usage(&usage, cost);
                    self.save_session_usage();
                }
            }
            TurnResult::Failed(err) => {
                self.append_record(TranscriptEntry::System {
                    text: format!("planner turn failed: {err}"),
                });
            }
            TurnResult::Stopped => {
                self.append_record(TranscriptEntry::System {
                    text: "planner turn stopped".into(),
                });
            }
        }
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    fn save_session_usage(&mut self) {
        if let Err(error) = self.session.write_usage(&self.chat.session_usage) {
            self.chat
                .push_system(&format!("cannot save session usage: {error}"));
        }
    }

    fn on_main_run_done(&mut self, runner: Lanes, result: Result<run::Finished, run::RunError>) {
        self.runner = Some(runner);
        join_thread(&mut self.main_thread);
        self.chat.main_busy = None;
        if let Err(err) = result {
            self.append_record(TranscriptEntry::System {
                text: format!("run error: {err}"),
            });
        }
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    fn on_main_panic(&mut self, err: &str) {
        join_thread(&mut self.main_thread);
        self.chat.main_busy = None;
        self.rebuild_runner();
        self.append_record(TranscriptEntry::System {
            text: format!("worker panicked: {err}"),
        });
    }

    fn on_side_panic(&mut self, err: &str) {
        join_thread(&mut self.side_thread);
        self.chat.side_busy = false;
        self.append_record(TranscriptEntry::System {
            text: format!("side turn panicked: {err}"),
        });
    }

    fn append_remote_line(&mut self, text: &str) {
        self.append_record(TranscriptEntry::Owner {
            text: text.to_string(),
            btw: false,
            remote: true,
        });
    }

    fn handle_action(&mut self, action: CommandAction) -> anyhow::Result<bool> {
        match action {
            CommandAction::None => {}
            CommandAction::Quit => return Ok(true),
            CommandAction::StopMain => {
                self.main_halt.stop();
                if let Some(lead) = &self.lead {
                    lead.tools().stop();
                }
            }
            CommandAction::OpenModelPicker => self.open_model_picker(),
            CommandAction::SaveConfig(new_cfg, summary) => {
                self.apply_new_config(new_cfg, &summary);
            }
            CommandAction::Update => {}
            other => self.dispatch_work_action(other),
        }
        Ok(false)
    }

    fn dispatch_work_action(&mut self, action: CommandAction) {
        match action {
            CommandAction::SendPlanner(text) => self.send_text(text),
            CommandAction::AnswerQuestion(text) => self.answer_question(&text),
            CommandAction::DeclineQuestion => self.decline_question(),
            CommandAction::Btw(text) => {
                let snapshot = self.chat.active_run_snapshot();
                self.start_planner_turn(text, true, snapshot);
            }
            CommandAction::Go => self.handle_go(),
            CommandAction::DirectLane { lane, text } => self.handle_direct_lane(&lane, &text),
            CommandAction::None
            | CommandAction::OpenModelPicker
            | CommandAction::SaveConfig(_, _)
            | CommandAction::SaveSessionConfig(_, _)
            | CommandAction::ResetSessionConfig
            | CommandAction::ConfigHistory
            | CommandAction::ConfigUndo
            | CommandAction::ConfigUndoYes
            | CommandAction::Profiles
            | CommandAction::ProfileApply(_)
            | CommandAction::ProfileSave(_)
            | CommandAction::StopMain
            | CommandAction::Update
            | CommandAction::Quit
            | CommandAction::NewTab(_)
            | CommandAction::NextTab
            | CommandAction::PrevTab
            | CommandAction::SwitchTab(_)
            | CommandAction::CloseTab
            | CommandAction::OpenSessions
            | CommandAction::Title(_)
            | CommandAction::ToggleMouse
            | CommandAction::Raw { .. }
            | CommandAction::Memory
            | CommandAction::MemoryAdd { .. }
            | CommandAction::MemoryEdit
            | CommandAction::Remote(_) => {}
        }
    }

    /// Plain text: a lead turn when lead mode has a lane that can lead, today's
    /// planner turn otherwise (design sections 3.5 and 4).
    fn send_text(&mut self, text: String) {
        if self.config.run.mode == onerig_core::config::WorkMode::Lead {
            if self.lead_lanes().is_empty() {
                if !self.lead_notice {
                    self.lead_notice = true;
                    self.chat.push_system(
                        "lead mode: no lane in roles.lead can lead (claude can); running the planner \
                         for this message. Set mode = \"pipeline\" to make that the default.",
                    );
                }
                self.start_planner_turn(text, false, None);
                return;
            }
            self.start_lead_turn(text);
            return;
        }
        self.start_planner_turn(text, false, None);
    }

    /// The lanes of `roles.lead` that can actually lead: automatic, and a
    /// harness that takes an MCP server and resumes a session.
    fn lead_lanes(&self) -> Vec<String> {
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
        match lead_mode::LeadMode::start(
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

    fn start_lead_turn(&mut self, text: String) {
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

    fn answer_question(&mut self, text: &str) {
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

    fn decline_question(&mut self) {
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

    fn open_model_picker(&mut self) {
        self.chat.open_picker(&self.config);
        self.fetch_models(onerig_core::config::HarnessKind::Agy);
        self.fetch_models(onerig_core::config::HarnessKind::OpenCode);
    }

    /// Starts the target tab's model fetch for a harness that has one, once.
    fn fetch_models(&mut self, kind: onerig_core::config::HarnessKind) {
        match kind {
            onerig_core::config::HarnessKind::Agy => spawn_model_fetch(
                &mut self.agy_fetched,
                bin_for(&self.config, kind),
                kind,
                fetch_agy_models,
                &self.tx,
            ),
            onerig_core::config::HarnessKind::OpenCode => spawn_model_fetch(
                &mut self.opencode_fetched,
                bin_for(&self.config, kind),
                kind,
                fetch_opencode_models,
                &self.tx,
            ),
            _ => {}
        }
    }

    /// Checks profiles, keeps the current file as a revision, and saves; true
    /// means both the save and this tab's rebuild happened, so the screen can
    /// rebuild the other tabs too.
    fn apply_new_config(&mut self, new_cfg: Config, summary: &str) -> bool {
        if let Err(err) = config::check_profiles(&new_cfg) {
            self.chat.push_system(&format!("cannot save config: {err}"));
            return false;
        }
        if let Err(err) =
            onerig_core::config_history::keep(&self.data_home, &self.config_path, summary)
        {
            self.chat
                .push_system(&format!("cannot keep a config revision: {err}"));
            return false;
        }
        if let Err(err) = config::save(&self.config_path, &new_cfg) {
            self.chat.push_system(&format!("cannot save config: {err}"));
            return false;
        }
        if self.is_project_config() {
            let approved = std::fs::read(&self.config_path).and_then(|bytes| {
                onerig_core::project_config::approve(&self.data_home, &self.main_repo, &bytes)
            });
            if let Err(err) = approved {
                self.chat.push_system(&format!(
                    "cannot record the saved project configuration as approved: {err}"
                ));
            }
        }
        match Lanes::build(&new_cfg, &self.main_halt, &self.main_repo, &self.data_home) {
            Ok(runner) => {
                self.install_config(new_cfg, runner);
                self.append_record(TranscriptEntry::System {
                    text: format!("saved config: {summary}"),
                });
                true
            }
            Err(err) => {
                self.chat
                    .push_system(&format!("cannot rebuild lanes: {err}"));
                false
            }
        }
    }

    fn apply_session_config(&mut self, new_cfg: Config, summary: &str, base: &TabBase) -> bool {
        let models = config::session_models_from_config(&new_cfg);
        if let Err(err) = config::check_session_models(&models, &base.config, base.allow_fake) {
            self.chat.push_system(&format!(
                "cannot save session models: {err}\nsession models keep every lane of every role chain; save this change to the default configuration instead"
            ));
            return false;
        }
        let runner = match Lanes::build(&new_cfg, &self.main_halt, &self.main_repo, &self.data_home)
        {
            Ok(runner) => runner,
            Err(err) => {
                self.chat
                    .push_system(&format!("cannot rebuild lanes: {err}"));
                return false;
            }
        };
        if let Err(err) = self.session.write_models(&models) {
            self.chat
                .push_system(&format!("cannot save session models: {err}"));
            return false;
        }
        self.session_models = Some(models);
        self.install_config(new_cfg, runner);
        self.append_record(TranscriptEntry::System {
            text: format!("saved session models: {summary}"),
        });
        true
    }

    fn reset_session_config(&mut self, base_config: &Config) -> bool {
        let runner = match Lanes::build(
            base_config,
            &self.main_halt,
            &self.main_repo,
            &self.data_home,
        ) {
            Ok(runner) => runner,
            Err(err) => {
                self.chat.push_system(&format!(
                    "cannot reset session models: cannot rebuild lanes: {err}"
                ));
                return false;
            }
        };
        if let Err(err) = self.session.clear_models() {
            self.chat
                .push_system(&format!("cannot clear session models: {err}"));
            return false;
        }
        self.session_models = None;
        self.install_config(base_config.clone(), runner);
        self.append_record(TranscriptEntry::System {
            text: "reset session models to default config".to_string(),
        });
        true
    }

    fn install_config(&mut self, config: Config, runner: Lanes) {
        self.pending_undo = None;
        self.config = config;
        self.runner = Some(runner);
        self.chat.has_session_models = self.session_models.is_some();
        self.chat.refresh_config(&self.config);
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    fn is_project_config(&self) -> bool {
        self.config_path == onerig_core::project_config::local_path(&self.main_repo)
    }

    /// Takes a configuration this tab wrote: no file write, just this tab's
    /// runner and panel.
    fn adopt_config(&mut self, config: Config) {
        match Lanes::build(&config, &self.main_halt, &self.main_repo, &self.data_home) {
            Ok(runner) => self.install_config(config, runner),
            Err(err) => self
                .chat
                .push_system(&format!("cannot rebuild runner: {err}")),
        }
    }

    /// Takes a configuration saved by another tab: an open `/model` picker
    /// holds the old copy and must close, and the tab says why it changed.
    fn reload_config(&mut self, base_config: &Config) {
        let closed_picker = self.chat.picker.take().is_some();
        let effective = match &self.session_models {
            Some(models) => config::apply_session_models(base_config, models),
            None => base_config.clone(),
        };
        self.adopt_config(effective);
        let text = if closed_picker {
            "the configuration changed in another tab; the /model picker was closed"
        } else {
            "the configuration changed in another tab"
        };
        self.chat.push_system(text);
    }

    /// Explicit custom title when set, otherwise the first non-btw owner line.
    fn effective_title(&self) -> Option<String> {
        self.custom_title.clone().or_else(|| self.owner_title())
    }

    /// The custom title, the first line of the first non-btw owner message, or `new session`.
    fn title(&self) -> String {
        self.effective_title()
            .unwrap_or_else(|| "new session".to_string())
    }

    /// The first line of the first non-btw owner message, when there is one.
    fn owner_title(&self) -> Option<String> {
        crate::chat::sessions::owner_title(&self.transcript)
    }

    fn title_status_line(&self) -> String {
        if let Some(title) = &self.custom_title {
            format!("session {}: {title}", self.session_id())
        } else if let Some(title) = self.owner_title() {
            format!("session {}: {title} (auto)", self.session_id())
        } else {
            format!(
                "session {}: untitled — /title <name> to set one",
                self.session_id()
            )
        }
    }

    fn set_custom_title(&mut self, raw: &str) -> Result<String, String> {
        let cleaned = onerig_core::session::sanitize_title(raw).map_err(|err| err.to_string())?;
        self.session
            .write_title(&cleaned)
            .map_err(|err| format!("cannot save title: {err}"))?;
        self.custom_title = Some(cleaned.clone());
        self.auto_title_topic = false;
        Ok(cleaned)
    }

    fn start_planner_turn(&mut self, text: String, btw: bool, active: Option<ActiveRun>) {
        if !btw && self.runner.is_none() {
            return;
        }
        if !std::mem::take(&mut self.owner_recorded) {
            self.append_record(TranscriptEntry::Owner {
                text,
                btw,
                remote: false,
            });
        }
        let runs = session_runs(&self.main_repo, &self.transcript);
        let msgs = messages(&self.transcript);
        let waiting = if btw {
            None
        } else {
            self.chat.waiting_plan.clone()
        };
        let config = self.config.clone();
        let memory = config
            .memory
            .read
            .then(|| onerig_core::memory::for_prompt(&self.main_repo))
            .flatten();
        let raw_dir = self.session.path().to_path_buf();
        let mut seq = self.raw_seq;
        self.raw_seq += 2;
        let tx = self.tx.clone();
        if btw {
            self.chat.side_busy = true;
            let side_halt = self.main_halt.with_shared_quit();
            let Ok(mut side_runner) =
                Lanes::build(&config, &side_halt, &self.main_repo, &self.data_home)
            else {
                self.chat.side_busy = false;
                self.chat.push_system("cannot build runner for /btw");
                return;
            };
            let data_home = self.data_home.clone();
            self.side_thread = Some(thread::spawn(move || {
                let prompt = TurnPrompt {
                    messages: &msgs,
                    waiting: None,
                    active_run: active.as_ref(),
                    retry_error: None,
                    memory,
                };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_turn(
                        &config,
                        &mut side_runner,
                        &side_halt,
                        &runs.planner_cwd,
                        &raw_dir,
                        &data_home,
                        &mut seq,
                        &prompt,
                        &mut |_| {},
                    )
                }));
                let msg = match outcome {
                    Ok(res) => BgEvent::SideTurnDone(res),
                    Err(p) => BgEvent::SidePanicked(panic_text(p)),
                };
                let _ = tx.send(msg);
            }));
            return;
        }
        self.main_halt.clear_stop();
        let Some(mut runner) = self.runner.take() else {
            return;
        };
        self.chat.main_busy = Some("planner".into());
        let halt = self.main_halt.clone();
        let data_home = self.data_home.clone();
        self.main_thread = Some(thread::spawn(move || {
            let prompt = TurnPrompt {
                messages: &msgs,
                waiting: waiting.as_ref(),
                active_run: None,
                retry_error: None,
                memory,
            };
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_turn(
                    &config,
                    &mut runner,
                    &halt,
                    &runs.planner_cwd,
                    &raw_dir,
                    &data_home,
                    &mut seq,
                    &prompt,
                    &mut |_| {},
                )
            }));
            let msg = match outcome {
                Ok(res) => BgEvent::MainTurnDone(runner, res),
                Err(p) => BgEvent::MainPanicked(panic_text(p)),
            };
            let _ = tx.send(msg);
        }));
    }

    fn handle_go(&mut self) {
        if let Some(proposal) = self.chat.waiting_plan.take() {
            self.chat.waiting_plan_id = None;
            self.start_run(proposal.goal, proposal.plan, false);
            return;
        }
        self.chat.waiting_plan_id = None;
        if self.config.run.mode == onerig_core::config::WorkMode::Lead {
            // A delegated task is the lead's to resume, never `/go`'s.
            self.chat
                .push_system("no waiting plan; the lead's tasks are resumed by the lead");
            return;
        }
        let runs = session_runs(&self.main_repo, &self.transcript);
        if let Some(run_id) = runs.latest_resumable {
            self.resume_run(run_id);
        } else {
            self.chat.push_system("no waiting plan or paused run");
        }
    }

    fn handle_direct_lane(&mut self, lane: &str, text: &str) {
        match owner_plan(lane, text) {
            Ok(plan) => {
                let goal = plan.tasks[0].instructions.clone();
                self.start_run(goal, plan, true);
            }
            Err(err) => self.chat.push_system(&format!("invalid task: {err}")),
        }
    }

    fn start_run(&mut self, goal: String, plan: onerig_core::plan::Plan, from_owner: bool) {
        self.main_halt.clear_stop();
        let Some(mut runner) = self.runner.take() else {
            return;
        };
        let runs = session_runs(&self.main_repo, &self.transcript);
        self.formatter = LogFormatter::default();
        self.formatter.load_plan(&plan);
        self.record_next_run = Some(from_owner);
        self.chat.main_busy = Some("run".into());
        let config = self.config.clone();
        let cwd = self.main_repo.clone();
        let data = self.data_home.clone();
        let halt = self.main_halt.clone();
        let tx = self.tx.clone();
        self.main_thread = Some(thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let git = Git::new();
                let mut sink = |record: &LogRecord| {
                    let _ = tx.send(BgEvent::MainRecord(record.clone()));
                };
                let env = Env {
                    git: &git,
                    runner: &mut runner,
                    clock: &now_ms,
                    pid: std::process::id(),
                    stop: &halt,
                    sink: &mut sink,
                    data_home: &data,
                };
                run::start_with(
                    &config,
                    &cwd,
                    NewRun {
                        goal: &goal,
                        plan: Some(plan),
                        base: runs.latest_done_branch.as_deref(),
                    },
                    env,
                )
            }));
            let msg = match res {
                Ok(out) => BgEvent::MainRunDone(runner, Box::new(out)),
                Err(p) => BgEvent::MainPanicked(panic_text(p)),
            };
            let _ = tx.send(msg);
        }));
    }

    fn resume_run(&mut self, run_id: String) {
        self.main_halt.clear_stop();
        let Some(mut runner) = self.runner.take() else {
            return;
        };
        self.formatter = LogFormatter::default();
        if let Ok(dir) = RunDir::open(&self.main_repo, &run_id)
            && let Ok(plan) = dir.read_plan()
        {
            self.formatter.load_plan(&plan);
        }
        self.record_next_run = None;
        self.chat.main_busy = Some("resuming run".into());
        let config = self.config.clone();
        let cwd = self.main_repo.clone();
        let data = self.data_home.clone();
        let halt = self.main_halt.clone();
        let tx = self.tx.clone();
        self.main_thread = Some(thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let git = Git::new();
                let mut sink = |record: &LogRecord| {
                    let _ = tx.send(BgEvent::MainRecord(record.clone()));
                };
                let env = Env {
                    git: &git,
                    runner: &mut runner,
                    clock: &now_ms,
                    pid: std::process::id(),
                    stop: &halt,
                    sink: &mut sink,
                    data_home: &data,
                };
                run::resume(&config, &cwd, Some(&run_id), env)
            }));
            let msg = match res {
                Ok(out) => BgEvent::MainRunDone(runner, Box::new(out)),
                Err(p) => BgEvent::MainPanicked(panic_text(p)),
            };
            let _ = tx.send(msg);
        }));
    }

    fn append_record(&mut self, entry: TranscriptEntry) {
        let rec = TranscriptRecord {
            ts: now_ms(),
            entry: entry.clone(),
        };
        if let Err(err) = self.session.append(&rec) {
            self.chat
                .push_system(&format!("transcript write error: {err}"));
        }
        self.transcript.push(rec);
        self.chat.apply_transcript(&entry);
        self.tap_record(&entry);
    }

    fn tap_record(&self, entry: &TranscriptEntry) {
        let TranscriptEntry::Planner { text, plan, btw } = entry else {
            return;
        };
        if let Some(proposal) = plan
            && !*btw
        {
            let id = self.chat.waiting_plan_id.clone().unwrap_or_default();
            self.tap_parts(&proposal_text(text, proposal, &id));
            return;
        }
        self.tap(text);
    }

    fn tap_milestone(&self, record: &LogRecord) {
        let LogEntry::State(event) = &record.entry else {
            return;
        };
        let line = match event {
            StateEvent::Run { run_id, goal, .. } => {
                format!("run {run_id} started: {goal}")
            }
            StateEvent::Verdict {
                verdict, summary, ..
            } => {
                let word = match verdict {
                    onerig_core::plan::VerdictKind::Approve => "approve",
                    onerig_core::plan::VerdictKind::Revise => "revise",
                };
                format!("reviewer: {word} — {summary}")
            }
            StateEvent::Paused { reason, message } => {
                format!("paused ({}): {message}", pause_reason_word(*reason))
            }
            StateEvent::Done { branch } => format!("run done: {branch}"),
            StateEvent::Failed { message } => format!("run failed: {message}"),
            _ => return,
        };
        self.tap(&line);
    }

    fn tap(&self, text: &str) {
        if let Some(tap) = &self.outbound {
            tap.send(text);
        }
    }

    fn tap_parts(&self, text: &str) {
        if let Some(tap) = &self.outbound {
            tap.send_parts(text);
        }
    }

    fn rebuild_runner(&mut self) {
        match Lanes::build(
            &self.config,
            &self.main_halt,
            &self.main_repo,
            &self.data_home,
        ) {
            Ok(runner) => self.runner = Some(runner),
            Err(err) => self
                .chat
                .push_system(&format!("cannot rebuild runner: {err}")),
        }
    }

    /// Stops and joins only this tab's threads. The quit flag is the screen's,
    /// and the session lock is released when the tab is dropped.
    fn close(&mut self) {
        self.main_halt.stop();
        join_thread(&mut self.main_thread);
        join_thread(&mut self.side_thread);
        if let Some(mut lead) = self.lead.take() {
            lead.stop();
        }
    }

    /// Whether this tab's main action or its `/btw` turn is running. The
    /// screen refuses screen-wide commands while any tab works.
    fn works(&self) -> bool {
        self.chat.main_busy.is_some() || self.chat.side_busy
    }

    /// The session folder's name, which identifies the tab.
    fn session_id(&self) -> String {
        self.session
            .path()
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    }

    /// Plans a raw session in this tab's latest run (or in the repository),
    /// with the run or folder lock already held.
    fn prepare_raw(&self, lane: Option<&str>, copass: bool) -> Result<crate::raw::RawRun, String> {
        let runs = session_runs(&self.main_repo, &self.transcript);
        let run = runs
            .latest_resumable
            .as_deref()
            .map(|id| crate::raw::prepare_run(&self.main_repo, id, &self.config.memory))
            .transpose()
            .map_err(|error| error.to_string())?
            .flatten();
        let session = self.session_id();
        let context = crate::raw::RawContext {
            config: &self.config,
            data_home: &self.data_home,
            repo: &self.main_repo,
            plain_folder: self.plain_folder,
            session: Some(session.as_str()),
            handover: copass.then_some(crate::raw::Handover::Copass),
            run,
        };
        let plan = crate::raw::plan(lane, &context).map_err(|error| error.to_string())?;
        crate::raw::RawRun::begin(plan, &context).map_err(|error| error.to_string())
    }
}

fn join_thread(slot: &mut Option<JoinHandle<()>>) {
    if let Some(handle) = slot.take() {
        let _ = handle.join();
    }
}

fn read_terminal_event() -> anyhow::Result<Option<Event>> {
    event::poll(POLL_INTERVAL)?
        .then(read_next_event)
        .transpose()
}

fn read_next_event() -> anyhow::Result<Event> {
    Ok(event::read()?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalEvent {
    Key(ratatui::crossterm::event::KeyEvent),
    Click { column: u16, row: u16 },
    Scroll { up: bool },
    Resize,
    Ignore,
}

fn classify_event(ev: Event) -> TerminalEvent {
    match ev {
        Event::Key(key) if key.kind == KeyEventKind::Press => TerminalEvent::Key(key),
        Event::Mouse(mouse) => mouse_event(mouse),
        Event::Resize(_, _) => TerminalEvent::Resize,
        _ => TerminalEvent::Ignore,
    }
}

fn mouse_event(mouse: MouseEvent) -> TerminalEvent {
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => TerminalEvent::Click {
            column: mouse.column,
            row: mouse.row,
        },
        MouseEventKind::ScrollUp => TerminalEvent::Scroll { up: true },
        MouseEventKind::ScrollDown => TerminalEvent::Scroll { up: false },
        _ => TerminalEvent::Ignore,
    }
}

fn spawn_model_fetch(
    fetched: &mut bool,
    bin: String,
    kind: onerig_core::config::HarnessKind,
    fetch: fn(&str) -> Vec<(String, String)>,
    tx: &Sender<BgEvent>,
) {
    if *fetched {
        return;
    }
    *fetched = true;
    let tx = tx.clone();
    thread::spawn(move || {
        let models = fetch(&bin);
        if !models.is_empty() {
            let _ = tx.send(BgEvent::Models(kind, models));
        }
    });
}

fn bin_for(config: &Config, kind: onerig_core::config::HarnessKind) -> String {
    config
        .lanes
        .values()
        .find(|l| l.harness == kind)
        .map_or_else(|| kind.name().to_string(), |l| l.bin.clone())
}

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "worker thread panicked".to_string()
    }
}

pub fn new_session_id(pid: u32) -> String {
    onerig_core::store::run_id(now_ms(), pid)
}

pub fn ensure_session_repo(cwd: &Path) -> anyhow::Result<(PathBuf, bool)> {
    let git = Git::new();
    let (main, is_git) = git.workspace(cwd)?;
    if is_git {
        git.preflight(&main)?;
        git.ensure_excluded(&main)?;
    }
    Ok((main, is_git))
}

/// The line a finished delegated task shows, and the one the transcript keeps.
fn task_line(task: &str, outcome: &onerig_core::lead::TaskOutcome) -> String {
    let id = task.to_uppercase();
    match outcome.state {
        onerig_core::lead::TaskState::Committed => format!(
            "lead → task {id} committed {} · review {}",
            outcome.commit.as_deref().unwrap_or("?"),
            outcome
                .review
                .as_ref()
                .map(|review| review.verdict.as_str())
                .unwrap_or("none")
        ),
        onerig_core::lead::TaskState::Paused => format!(
            "lead → task {id} paused ({})",
            outcome
                .paused
                .as_ref()
                .map(|paused| paused.reason.as_str())
                .unwrap_or("unknown")
        ),
        onerig_core::lead::TaskState::Failed => {
            let why = outcome.message.as_deref().unwrap_or("failed");
            format!("lead → task {id} failed: {why}")
        }
        onerig_core::lead::TaskState::Stopped => format!("lead → task {id} stopped"),
        onerig_core::lead::TaskState::Queued | onerig_core::lead::TaskState::Running => {
            format!("lead → task {id} {}", outcome.state.name())
        }
    }
}

fn proposal_text(answer: &str, proposal: &Proposal, id: &str) -> String {
    let mut text = String::new();
    if !answer.trim().is_empty() {
        text.push_str(answer.trim_end());
        text.push_str("\n\n");
    }
    text.push_str(&format!("plan: {}", proposal.goal));
    for (index, task) in proposal.plan.tasks.iter().enumerate() {
        text.push_str(&format!("\nt{}: {}", index + 1, task.title));
    }
    text.push_str(&format!("\nreply /go {id} to approve"));
    text
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
pub(super) mod test_support {
    use super::*;
    use serde_json::json;
    use std::process::Command;

    /// A temporary git repository with a fake-runner configuration, and the
    /// base every tab in these tests is built from.
    pub(super) struct Fixture {
        pub _tmp: tempfile::TempDir,
        pub base: TabBase,
    }

    pub(super) fn fixture(steps: Vec<serde_json::Value>) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = onerig_core::worktree::canonical(tmp.path()).unwrap();
        let repo = root.join("repo");
        let data = root.join("data");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "t@example.invalid"]);
        std::fs::write(repo.join("README"), "hi\n").unwrap();
        git(&["add", "README"]);
        git(&["commit", "-q", "-m", "init"]);

        let script = root.join("script.json");
        std::fs::write(&script, json!({ "steps": steps }).to_string()).unwrap();
        let cfg_path = root.join("config.toml");
        let cfg_text = format!(
            "[run]\nmode = \"pipeline\"\n\n\
             [roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"w1\"]\n\n\
             [lanes.plan]\nharness = \"fake\"\nscript = '{}'\n\n\
             [lanes.review]\nharness = \"fake\"\nscript = '{}'\n\n\
             [lanes.w1]\nharness = \"fake\"\nscript = '{}'\n",
            script.display(),
            script.display(),
            script.display()
        );
        std::fs::write(&cfg_path, cfg_text).unwrap();
        let base = TabBase {
            config: config::load(&cfg_path, true).unwrap(),
            config_path: cfg_path,
            remote_path: root.join("remote.toml"),
            main_repo: repo,
            data_home: data,
            stop: Halt::new(),
            exe: PathBuf::from("/nonexistent/onerig"),
            plain_folder: false,
            allow_fake: true,
            installed_harnesses: Vec::new(),
        };
        Fixture { _tmp: tmp, base }
    }

    /// The fixture's configuration with a worker chain of a claude lane and
    /// a command lane, which `models.toml` may not hold.
    pub(super) fn command_chain_config(case: &mut Fixture) {
        let script = case.base.config.lanes["w1"].script.clone().unwrap();
        let text = format!(
            "[run]\nmode = \"pipeline\"\n\n\
             [roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"wc\", \"cmd\"]\n\n\
             [lanes.plan]\nharness = \"fake\"\nscript = '{}'\n\n\
             [lanes.review]\nharness = \"fake\"\nscript = '{}'\n\n\
             [lanes.wc]\nharness = \"claude\"\nmodel = \"sonnet\"\nbin = \"/nonexistent/claude\"\n\n\
             [lanes.cmd]\nharness = \"command\"\ncommand = [\"sh\"]\n",
            script.display(),
            script.display()
        );
        case.base.config = config::parse(&text, true).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::fixture;
    use super::*;
    use crate::chat::render::View;
    use crate::chat::tabs::Screen;
    use onerig_core::plan::{Plan, Task};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    #[test]
    fn installed_detection_looks_for_the_pickers_harnesses_and_not_yet_hermes() {
        assert_eq!(
            harness_candidates(),
            [
                HarnessKind::Claude,
                HarnessKind::Codex,
                HarnessKind::Agy,
                HarnessKind::OpenCode,
            ]
        );
        assert!(!harness_candidates().contains(&HarnessKind::Hermes));
    }

    /// A planner script step that only answers, with no proposal.
    fn answer(reply: &str) -> serde_json::Value {
        json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": reply, "goal": "", "tasks": []
            } }
        })
    }

    fn proposal(goal: &str) -> Proposal {
        Proposal {
            goal: goal.into(),
            plan: Plan {
                tasks: vec![Task {
                    id: "t1".into(),
                    title: "Do it".into(),
                    instructions: "Do it.".into(),
                    acceptance: vec!["Done".into()],
                    lane: None,
                    from_owner: false,
                }],
            },
        }
    }

    struct Harness {
        _tmp: tempfile::TempDir,
        base: TabBase,
        tab: Tab,
    }

    fn make_harness(steps: Vec<serde_json::Value>, resume: bool, session_id: &str) -> Harness {
        let case = fixture(steps);
        let session = if resume {
            SessionDir::open(&case.base.main_repo, session_id).unwrap()
        } else {
            SessionDir::create(&case.base.main_repo, session_id).unwrap()
        };
        let tab = Tab::new(&case.base, session, resume).unwrap();
        Harness {
            _tmp: case._tmp,
            base: case.base,
            tab,
        }
    }

    fn wait_idle(tab: &mut Tab) {
        let start = std::time::Instant::now();
        while tab.works() && start.elapsed() < Duration::from_secs(10) {
            tab.drain_bg();
            thread::sleep(Duration::from_millis(10));
        }
        tab.drain_bg();
        assert!(tab.chat.main_busy.is_none(), "main action never finished");
        assert!(!tab.chat.side_busy, "side action never finished");
    }

    fn wait_for_file(dir: &Path, name: &str) {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            let found = std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| e.path().join(name).exists());
            if found {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{name} never appeared");
    }

    #[test]
    fn scripted_session_runs_proposal_concurrent_btw_and_continues_cleanly() {
        let answer = json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": "It has README.", "goal": "", "tasks": []
            } }
        });
        let proposal = json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": "One task.",
                "goal": "Add a file",
                "tasks": [{ "id": "t1", "title": "Add a.txt", "instructions": "write a", "acceptance": ["exists"] }]
            } }
        });
        let hang_work = json!({ "lane": "w1", "hang": true, "writes": [["a.txt", "x\n"]] });
        let btw_answer = json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": "Still running t1.", "goal": "", "tasks": []
            } }
        });
        let finish_work = json!({
            "lane": "w1",
            "writes": [["a.txt", "done\n"]],
            "outcome": { "type": "done", "text": "ok", "structured": null }
        });
        let approve = json!({
            "lane": "review",
            "outcome": { "type": "done", "text": "", "structured": {
                "verdict": "approve", "summary": "Good."
            } }
        });

        let mut h = make_harness(
            vec![
                answer,
                proposal,
                hang_work,
                btw_answer,
                finish_work,
                approve,
            ],
            false,
            "s1",
        );

        h.tab
            .handle_action(CommandAction::SendPlanner("what is here?".into()))
            .unwrap();
        wait_idle(&mut h.tab);
        assert_eq!(h.tab.chat.waiting_plan, None);

        h.tab
            .handle_action(CommandAction::SendPlanner("add a.txt".into()))
            .unwrap();
        wait_idle(&mut h.tab);
        assert!(h.tab.chat.waiting_plan.is_some());

        // Start /go -> worker hangs after writing a.txt; send /btw mid-run, then /stop + /go resume.
        h.tab.handle_action(CommandAction::Go).unwrap();
        let wt_parent = h.tab.data_home.join("onerig/worktrees/repo");
        wait_for_file(&wt_parent, "a.txt");
        h.tab.drain_bg();
        assert!(h.tab.chat.active_run.is_some());

        h.tab
            .handle_action(CommandAction::Btw("progress?".into()))
            .unwrap();
        let btw_start = std::time::Instant::now();
        while h.tab.chat.side_busy && btw_start.elapsed() < Duration::from_secs(5) {
            h.tab.drain_bg();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!h.tab.chat.side_busy);
        assert!(
            h.tab
                .chat
                .lines
                .iter()
                .any(|l| l.contains("Still running t1.")),
            "lines: {:?}",
            h.tab.chat.lines
        );
        // Main run is still active until stopped!
        assert!(h.tab.chat.main_busy.is_some());

        h.tab.handle_action(CommandAction::StopMain).unwrap();
        wait_idle(&mut h.tab);

        // Resume paused run with /go -> finishes with commit!
        h.tab.handle_action(CommandAction::Go).unwrap();
        wait_idle(&mut h.tab);
        assert!(h.tab.chat.lines.iter().any(|l| l.contains("commit")));
        assert!(
            h.tab
                .chat
                .lines
                .iter()
                .any(|l| l.contains("done: branch onerig/"))
        );

        // Render with TestBackend.
        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let bar = crate::chat::render::tab_bar(
            &[crate::chat::render::TabLabel {
                title: "s1".into(),
                working: false,
            }],
            0,
            100,
        );
        let view = View {
            chat: &h.tab.chat,
            bar: bar.line,
            modal: None,
            remote: None,
        };
        term.draw(|f| render::render(&view, f)).unwrap();

        // Reopen with --continue (replay) and confirm transcript + run logs restore.
        let Harness {
            _tmp,
            base,
            mut tab,
        } = h;
        let repo = tab.main_repo.clone();
        tab.close();
        drop(tab);
        let replayed = Tab::new(&base, SessionDir::open(&repo, "s1").unwrap(), true).unwrap();
        assert!(
            replayed
                .chat
                .lines
                .iter()
                .any(|l| l.contains("Still running t1."))
        );
        assert!(
            replayed
                .chat
                .lines
                .iter()
                .any(|l| l.contains("done: branch onerig/"))
        );
        drop(_tmp);
    }

    #[test]
    fn model_picker_saves_config_and_refreshes_runner_and_panel() {
        let mut h = make_harness(vec![], false, "s2");
        let mut updated = h.tab.config.clone();
        updated.run.max_attempts = 7;

        h.tab
            .handle_action(CommandAction::SaveConfig(updated, "max_attempts=7".into()))
            .unwrap();

        let disk = config::load(&h.tab.config_path, true).unwrap();
        assert_eq!(disk.run.max_attempts, 7);
        assert!(
            h.tab
                .chat
                .lines
                .last()
                .unwrap()
                .contains("saved config: max_attempts=7")
        );
        let revisions =
            onerig_core::config_history::list(&h.tab.data_home, &h.tab.config_path).unwrap();
        assert_eq!(revisions[0].summary, "max_attempts=7");
    }

    #[test]
    fn actions_picker_direct_lane_panic_and_frame_loop_work() {
        let approve = json!({
            "lane": "review",
            "outcome": { "type": "done", "text": "", "structured": {
                "verdict": "approve", "summary": "ok"
            } }
        });
        let work = json!({
            "lane": "w1",
            "writes": [["direct.txt", "ok\n"]],
            "outcome": { "type": "done", "text": "done", "structured": null }
        });
        let mut h = make_harness(vec![work, approve], false, "s3");

        // OpenModelPicker opens picker (skipping live agy spawn when already flagged).
        h.tab.agy_fetched = true;
        assert!(!h.tab.handle_action(CommandAction::OpenModelPicker).unwrap());
        assert!(h.tab.chat.picker.is_some());
        h.tab.chat.picker = None;

        // DirectLane runs owner-directed task.
        h.tab
            .handle_action(CommandAction::DirectLane {
                lane: "w1".into(),
                text: "   ".into(),
            })
            .unwrap();
        assert!(h.tab.chat.lines.last().unwrap().contains("invalid task"));

        h.tab
            .handle_action(CommandAction::DirectLane {
                lane: "w1".into(),
                text: "write direct.txt".into(),
            })
            .unwrap();
        wait_idle(&mut h.tab);
        assert!(
            h.tab.chat.lines.iter().any(|l| l.contains("done: branch")),
            "chat lines: {:#?}",
            h.tab.chat.lines
        );

        // Frame loop & key press handling with TestBackend + panic/rebuild helpers.
        let root = h.base.stop.clone();
        let mut screen = Screen::new(h.base, vec![h.tab]);
        let mut term = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let quit_key = ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char('d'),
            ratatui::crossterm::event::KeyModifiers::CONTROL,
        );
        assert!(
            !screen
                .apply_frame(&mut term, Some(Event::Key(quit_key)))
                .unwrap()
        );
        assert!(screen.tabs[0].handle_action(CommandAction::Quit).unwrap());
        assert!(
            !screen.tabs[0]
                .handle_action(CommandAction::StopMain)
                .unwrap()
        );

        root.quit_flag()
            .store(true, std::sync::atomic::Ordering::Relaxed);
        screen.event_loop(&mut term).unwrap();
        root.quit_flag()
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let mut events = std::collections::VecDeque::from([
            Some(Event::FocusGained),
            Some(Event::Resize(100, 30)),
            Some(Event::Key(quit_key)),
        ]);
        screen
            .run_loop(&mut term, |_| Ok(events.pop_front().flatten()))
            .unwrap();
        screen.tabs[0].on_main_panic("boom");
        screen.tabs[0].on_side_panic("side boom");
        assert!(panic_text(Box::new("str err")).contains("str err"));
        assert!(panic_text(Box::new(String::from("owned err"))).contains("owned err"));
        assert_eq!(panic_text(Box::new(42usize)), "worker thread panicked");
        assert_eq!(classify_event(Event::FocusGained), TerminalEvent::Ignore);
        assert_eq!(classify_event(Event::Resize(80, 24)), TerminalEvent::Resize);
    }

    #[test]
    fn a_left_click_and_the_wheel_become_a_click_and_a_scroll() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

        let mouse = |kind| ratatui::crossterm::event::MouseEvent {
            kind,
            column: 7,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        let classify = |kind| classify_event(Event::Mouse(mouse(kind)));

        assert_eq!(
            classify(MouseEventKind::Down(MouseButton::Left)),
            TerminalEvent::Click { column: 7, row: 0 }
        );
        assert_eq!(
            classify(MouseEventKind::ScrollUp),
            TerminalEvent::Scroll { up: true }
        );
        assert_eq!(
            classify(MouseEventKind::ScrollDown),
            TerminalEvent::Scroll { up: false }
        );
        for kind in [
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::Down(MouseButton::Right),
            MouseEventKind::ScrollLeft,
            MouseEventKind::Moved,
        ] {
            assert_eq!(classify(kind), TerminalEvent::Ignore);
        }
    }

    #[test]
    fn saving_a_project_local_config_records_it_as_approved() {
        let mut h = make_harness(vec![], false, "s4");
        let local = onerig_core::project_config::local_path(&h.tab.main_repo);
        h.tab.config_path = local.clone();
        let mut updated = h.tab.config.clone();
        updated.run.max_attempts = 5;

        h.tab
            .handle_action(CommandAction::SaveConfig(updated, "max_attempts=5".into()))
            .unwrap();

        let bytes = std::fs::read(&local).unwrap();
        assert!(onerig_core::project_config::is_approved(
            &h.tab.data_home,
            &h.tab.main_repo,
            &bytes
        ));
    }

    #[test]
    fn each_proposal_gets_a_four_letter_id_and_a_revision_a_new_one() {
        let mut h = make_harness(vec![], false, "p1");

        h.tab.append_record(TranscriptEntry::Planner {
            text: "first".into(),
            plan: Some(proposal("one")),
            btw: false,
        });
        let first = h.tab.chat.waiting_plan_id.clone().unwrap();
        assert_eq!(first.len(), 4);
        assert!(first.bytes().all(|byte| byte.is_ascii_lowercase()));

        h.tab.append_record(TranscriptEntry::Planner {
            text: "revised".into(),
            plan: Some(proposal("two")),
            btw: false,
        });
        let revised = h.tab.chat.waiting_plan_id.clone().unwrap();
        assert_ne!(revised, first);

        h.tab.append_record(TranscriptEntry::Run {
            run: "r1".into(),
            from_owner: false,
            lead: false,
        });
        assert!(h.tab.chat.waiting_plan_id.is_none());
    }

    #[test]
    fn update_refuses_outside_a_cargo_install_and_btw_and_otherwise_exits() {
        let h = make_harness(vec![], false, "u1");
        let mut screen = Screen::new(h.base, vec![h.tab]);

        assert!(!screen.request_update(0, false));
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("not installed with cargo install")
        );

        screen.tabs[0].chat.side_busy = true;
        assert!(!screen.request_update(0, false));
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("busy: btw")
        );
        screen.tabs[0].chat.side_busy = false;

        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join(format!("onerig{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&exe, "").unwrap();
        std::fs::write(
            tmp.path().join(".crates2.json"),
            r#"{"installs":{"onerig 0.2.4 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        )
        .unwrap();
        screen.base.exe = exe;

        assert!(screen.request_update(0, false));
        assert_eq!(
            screen.exit,
            ChatExit::Update {
                sessions: vec!["u1".into()],
                from_remote: false,
            }
        );
    }
    #[test]
    fn planner_and_btw_read_the_memory_text_and_workers_get_only_the_lessons() {
        let work = json!({
            "lane": "w1",
            "writes": [["note.txt", "work\n"]],
            "outcome": { "type": "done", "text": "ok", "structured": null }
        });
        let approve = json!({
            "lane": "review",
            "outcome": { "type": "done", "text": "", "structured": {
                "verdict": "approve", "summary": "Good."
            } }
        });
        let answer = |reply: &str| {
            json!({
                "lane": "plan",
                "outcome": { "type": "done", "text": "", "structured": {
                    "reply": reply, "goal": "", "tasks": []
                } }
            })
        };
        let mut h = make_harness(
            vec![work, approve, answer("btw reply"), answer("planner reply")],
            false,
            "mem1",
        );
        let memory_path = onerig_core::memory::path(&h.base.main_repo);
        std::fs::create_dir_all(memory_path.parent().unwrap()).unwrap();
        std::fs::write(&memory_path, "# Project memory\n\nMARKER-PREAMBLE\n").unwrap();

        h.tab
            .handle_action(CommandAction::DirectLane {
                lane: "w1".into(),
                text: "write note.txt".into(),
            })
            .unwrap();
        wait_idle(&mut h.tab);
        h.tab
            .handle_action(CommandAction::Btw("progress?".into()))
            .unwrap();
        wait_idle(&mut h.tab);
        h.tab
            .handle_action(CommandAction::SendPlanner("what next?".into()))
            .unwrap();
        wait_idle(&mut h.tab);

        let script = h.tab.config.lanes["plan"].script.clone().unwrap();
        let jobs: Vec<serde_json::Value> =
            std::fs::read_to_string(onerig_core::fake::jobs_file(&script))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        let prompts = |role: &str| -> Vec<String> {
            jobs.iter()
                .filter(|job| job["role"] == role)
                .map(|job| job["prompt"].as_str().unwrap().to_string())
                .collect()
        };
        let planners = prompts("planner");
        assert!(planners.len() >= 2, "{planners:?}");
        for prompt in &planners {
            assert!(prompt.contains("MARKER-PREAMBLE"), "{prompt}");
        }
        assert!(planners.iter().any(|prompt| prompt.contains("progress?")));
        for prompt in prompts("worker") {
            assert!(prompt.contains("# Project lessons"), "{prompt}");
            assert!(!prompt.contains("MARKER-PREAMBLE"), "{prompt}");
        }
        for prompt in prompts("reviewer") {
            assert!(!prompt.contains("# Project lessons"), "{prompt}");
            assert!(!prompt.contains("MARKER-PREAMBLE"), "{prompt}");
        }
    }

    /// A tab whose configuration runs in lead mode on the fixture's lanes.
    fn make_lead_harness(steps: Vec<serde_json::Value>) -> Harness {
        let mut case = fixture(steps);
        case.base.config.run.mode = onerig_core::config::WorkMode::Lead;
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let tab = Tab::new(&case.base, session, false).unwrap();
        Harness {
            _tmp: case._tmp,
            base: case.base,
            tab,
        }
    }

    #[test]
    fn lead_mode_falls_back_to_the_planner_when_no_lane_can_lead() {
        let mut h = make_lead_harness(vec![answer("alpha answer"), answer("beta answer")]);

        h.tab
            .handle_action(CommandAction::SendPlanner("hello".into()))
            .unwrap();
        wait_idle(&mut h.tab);
        let joined = h.tab.chat.lines.join("\n");
        assert!(
            joined.contains("no lane in roles.lead can lead"),
            "{joined}"
        );
        assert!(joined.contains("alpha answer"), "{joined}");

        h.tab
            .handle_action(CommandAction::SendPlanner("again".into()))
            .unwrap();
        wait_idle(&mut h.tab);
        let joined = h.tab.chat.lines.join("\n");
        assert_eq!(
            joined.matches("no lane in roles.lead can lead").count(),
            1,
            "the notice is shown once per session: {joined}"
        );
    }

    #[test]
    fn pipeline_mode_keeps_the_planner_turn_and_opens_no_link() {
        let mut h = make_harness(vec![answer("alpha answer")], false, "s1");
        assert_eq!(
            h.base.config.run.mode,
            onerig_core::config::WorkMode::Pipeline
        );

        h.tab
            .handle_action(CommandAction::SendPlanner("hello".into()))
            .unwrap();
        wait_idle(&mut h.tab);

        let joined = h.tab.chat.lines.join("\n");
        assert!(joined.contains("alpha answer"), "{joined}");
        assert!(!h.tab.session.path().join("mcp.json").exists());
    }
}
