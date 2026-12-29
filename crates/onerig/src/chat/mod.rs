//! Interactive chat screen loop, session replay, background workers, and
//! `/model` config persistence (design sections 5, 6, 8 and 9).

pub(crate) mod clean_cmd;
mod config_cmd;
pub(crate) mod diff_view;
pub mod format;
pub(crate) mod lead_mode;
mod memory_cmd;
pub mod models;
pub(super) mod palette;
pub mod picker;
pub(crate) mod project_cmd;
mod queue_cmd;
mod remote;
mod remote_model;
mod remote_web;
pub(super) mod render;
pub(crate) mod report_cmd;
pub(super) mod rewind_cmd;
pub mod sessions;
pub mod state;
mod style;
mod tabs;
mod terminal;
mod village;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use onerig_core::catalog::ProviderId;
use onerig_core::config::{self, Config, HarnessKind, SessionModels};
use onerig_core::halt::Halt;
use onerig_core::plan::owner_plan;
use onerig_core::run::{self, Env, NewRun};
use onerig_core::session::{SessionDir, TranscriptEntry, TranscriptRecord, messages, session_runs};
use onerig_core::store::{Lock, LogEntry, LogRecord, RunDir, StateEvent};
use onerig_core::turn::{ActiveRun, LastWork, Proposal, TurnPrompt, TurnResult, run_turn};
use onerig_core::worktree::Git;
use ratatui::crossterm::event::{
    self, Event, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};

use crate::chat::format::{LogFormatter, pause_reason_word, turn_failure_line};
use crate::chat::models::{FETCHED_PROVIDERS, Fetched, ModelFetch, model_fetcher};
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
    /// `projects.toml` beside the global configuration (design projects 2.1).
    pub projects_path: PathBuf,
    pub main_repo: PathBuf,
    /// Where the screen was started: `main_repo`, or one of its linked
    /// worktrees.
    pub checkout: PathBuf,
    pub data_home: PathBuf,
    pub stop: Halt,
    pub exe: PathBuf,
    /// The folder is not a git repository, so a run locks it while it works.
    pub plain_folder: bool,
    /// One session per tab, the last one active; never empty.
    pub sessions: Vec<(Folder, SessionDir)>,
    /// What the command line could not reopen, said on the active tab once the
    /// screen is built (design projects 7).
    pub start_notes: Vec<String>,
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
    Models(ProviderId, Fetched),
    LeadTurnDone(
        Lanes,
        Box<Result<onerig_core::lead::turn::LeadAnswer, String>>,
    ),
    LeadTurnPanicked(String),
}

/// Where a tab works (design projects 4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    /// As `ensure_session_repo` resolved it: a main checkout or a plain folder.
    pub repo: PathBuf,
    pub plain_folder: bool,
    /// The registered project name the tab was opened under.
    pub project: Option<String>,
}

impl Folder {
    /// A folder with the registered project name it was opened under.
    pub(crate) fn new(repo: &Path, plain_folder: bool, project: Option<&str>) -> Folder {
        Folder {
            repo: repo.to_path_buf(),
            plain_folder,
            project: project.map(str::to_string),
        }
    }
}

/// What every tab is built from: the configuration and its path, the folder
/// the sessions live in, the root halt (signals set its quit flag), and the
/// binary `/update` installs.
#[derive(Clone)]
struct TabBase {
    config: Config,
    config_path: PathBuf,
    remote_path: PathBuf,
    projects_path: PathBuf,
    main_repo: PathBuf,
    /// The checkout of `main_repo` the screen was started in.
    checkout: PathBuf,
    data_home: PathBuf,
    stop: Halt,
    exe: PathBuf,
    plain_folder: bool,
    /// The launch folder's registered project name, looked up when the screen
    /// opens.
    launch_project: Option<String>,
    allow_fake: bool,
    installed_harnesses: Vec<HarnessKind>,
}

impl TabBase {
    /// The folder the screen was started in.
    fn launch_folder(&self) -> Folder {
        Folder::new(
            &self.main_repo,
            self.plain_folder,
            self.launch_project.as_deref(),
        )
    }

    /// Where a tab on `repo` works.
    fn checkout_for(&self, repo: &Path) -> PathBuf {
        if repo == self.main_repo {
            self.checkout.clone()
        } else {
            repo.to_path_buf()
        }
    }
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
    let launch_project = onerig_core::projects::Projects::load(&ctx.projects_path)
        .ok()
        .and_then(|projects| projects.name_of(&ctx.main_repo).map(str::to_string));
    let base = TabBase {
        config: ctx.config,
        config_path: ctx.config_path,
        remote_path: ctx.remote_path,
        projects_path: ctx.projects_path,
        main_repo: ctx.main_repo,
        checkout: ctx.checkout,
        data_home: ctx.data_home,
        stop: ctx.stop,
        exe: ctx.exe,
        plain_folder: ctx.plain_folder,
        launch_project,
        allow_fake,
        installed_harnesses,
    };
    let tabs = open_tabs(&base, ctx.sessions, ctx.resume)?;
    let mut screen = Screen::new(base, tabs);
    for note in &ctx.start_notes {
        screen.say(note);
    }
    onerig_core::debuglog::record(
        &screen.base.data_home,
        "app",
        "open",
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "folder": folder_name(&screen.base.main_repo),
            "mode": screen.base.config.run.mode.name(),
            "sessions": screen.tabs.len(),
            "resume": ctx.resume,
        }),
    );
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

/// One tab per session, each in the folder it was opened under.
fn open_tabs(
    base: &TabBase,
    sessions: Vec<(Folder, SessionDir)>,
    resume: bool,
) -> anyhow::Result<Vec<Tab>> {
    sessions
        .into_iter()
        .map(|(folder, session)| Tab::open_in(base, folder, session, resume))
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
    fn send(&self, text: &str, quiet: bool) {
        // Blank text (a turn that said nothing) sends nothing; the caller
        // that cares says so itself.
        if text.trim().is_empty() {
            return;
        }
        if let Some((chat_id, tx)) = &self.telegram {
            let _ = tx.send(crate::remote::Outbound::Text {
                chat_id: *chat_id,
                thread: self.thread,
                text: text.to_string(),
                quiet,
            });
        }
        self.send_web(text);
    }

    /// The phone's one progress line: `Some` shows it or edits it in place,
    /// `None` removes it. The web page shows its own working state.
    fn progress(&self, text: Option<&str>) {
        if let Some((chat_id, tx)) = &self.telegram {
            let _ = tx.send(crate::remote::Outbound::Progress {
                chat_id: *chat_id,
                thread: self.thread,
                text: text.map(str::to_string),
            });
        }
    }

    /// Telegram's typing indicator for this tab's chat or topic.
    fn typing(&self) {
        if let Some((chat_id, tx)) = &self.telegram {
            let _ = tx.send(crate::remote::Outbound::Typing {
                chat_id: *chat_id,
                thread: self.thread,
            });
        }
    }

    /// Telegram needs a long text in parts; the web page takes it whole.
    fn send_parts(&self, text: &str, quiet: bool) {
        if let Some((chat_id, tx)) = &self.telegram {
            for part in crate::remote::split_outbound(text) {
                let _ = tx.send(crate::remote::Outbound::Text {
                    chat_id: *chat_id,
                    thread: self.thread,
                    text: part,
                    quiet,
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
/// Which lead tool call this tab's next planner answer belongs to.
pub(super) struct ProjectReply {
    pub tools: std::sync::Arc<onerig_core::lead::LeadTools>,
    pub id: u64,
    pub project: String,
}

/// Which cross-project delegation this tab's running task belongs to.
pub(super) struct ProjectDelegateReply {
    pub tools: std::sync::Arc<onerig_core::lead::LeadTools>,
    pub id: u64,
    pub capture: onerig_core::lead::RunCapture,
}

struct Tab {
    config: Config,
    config_path: PathBuf,
    /// Where the sessions and runs are kept.
    main_repo: PathBuf,
    /// Where the work happens: the checkout the screen was started in, or
    /// `main_repo` for a tab on another project.
    checkout: PathBuf,
    data_home: PathBuf,
    main_halt: Halt,
    session: SessionDir,
    /// Held for the tab's life; releasing it is the drop of this field.
    _lock: Lock,
    /// The folder is not a git repository.
    plain_folder: bool,
    /// The registered project name this tab was opened under.
    project: Option<String>,
    /// The launch folder, which keys the screen's project-configuration
    /// approval.
    launch_repo: PathBuf,
    session_models: Option<SessionModels>,
    transcript: Vec<TranscriptRecord>,
    raw_seq: u64,
    chat: Chat,
    formatter: LogFormatter,
    runner: Option<Lanes>,
    main_thread: Option<JoinHandle<()>>,
    /// When the chat turn now running started, for the meter row it leaves.
    turn_started: Option<std::time::Instant>,
    side_thread: Option<JoinHandle<()>>,
    record_next_run: Option<bool>,
    model_fetches: BTreeSet<ProviderId>,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    /// The remote line already recorded, so starting its planner turn must
    /// not record a second owner message.
    owner_recorded: bool,
    /// Owner messages taken while the tab was busy (already in the
    /// transcript), oldest first: sent as the next turn when it is free.
    queue: Vec<String>,
    /// Set only on the remote target tab; what it does is sent to the phone.
    outbound: Option<OutboundTap>,
    /// A lead question waiting for the screen to send its choices as phone
    /// buttons: the prompt text and the choices. The screen takes it on its
    /// next drain.
    question_offer: Option<(String, Vec<String>)>,
    /// The progress line the phone currently shows for this tab, so a change
    /// is sent and the same line is not sent twice.
    progress_text: Option<String>,
    /// When Telegram's typing indicator was last sent for this tab, so the
    /// timer repeats it before the five-second indicator lapses.
    typing_sent: Option<u64>,
    /// A project revision `/config undo` showed and `/config undo yes` restores.
    pending_undo: Option<config_cmd::PendingUndo>,
    /// Explicit custom title persisted in `title.txt` (overrides `owner_title`).
    custom_title: Option<String>,
    /// A turn or a delegated task ended in this tab since the owner last
    /// looked at it: the tab bar shows a dot until the tab is visited.
    finished: bool,
    /// The same finish, still to be announced: the screen rings the bell once.
    pub(super) ring: bool,
    /// Whether the tab's Telegram topic still carries a generic `"session N"`
    /// placeholder and should be renamed automatically on the first message.
    auto_title_topic: bool,
    /// The binary a lead's MCP server is started from.
    exe: PathBuf,
    /// The tab's link and task executor (step 46), started with the first
    /// lead turn and stopped with the tab.
    lead: Option<lead_mode::LeadMode>,
    /// A project ask this tab is answering: the asking tab's lead tools and
    /// the ask's id (cross-project design section 2). The planner turn's reply
    /// goes back there when it ends.
    reply_to: Option<ProjectReply>,
    /// A cross-project `delegate_in` run currently active in this tab.
    delegated_reply: Option<ProjectDelegateReply>,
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

/// The session's models, with the warning when its `models.toml` is not
/// trusted.
fn load_session_models(
    base: &TabBase,
    session: &SessionDir,
) -> (Option<SessionModels>, Option<String>) {
    match load_valid_session_models(base, session) {
        Ok(models) => (models, None),
        Err(err) => (None, Some(err)),
    }
}

/// The lanes for a tab: the session's `models.toml` applied over the base
/// configuration, else the base configuration. A session file whose lanes
/// cannot be built is dropped with a warning.
fn session_lanes(
    base: &TabBase,
    folder: &Folder,
    main_halt: &Halt,
    session_models: &mut Option<SessionModels>,
    session_warning: &mut Option<String>,
) -> anyhow::Result<(Config, Lanes)> {
    let Some(models) = session_models.as_ref() else {
        let runner = Lanes::build(&base.config, main_halt, &folder.repo, &base.data_home)?;
        return Ok((base.config.clone(), runner));
    };
    let candidate = config::apply_session_models(&base.config, models);
    match Lanes::build(&candidate, main_halt, &folder.repo, &base.data_home) {
        Ok(runner) => Ok((candidate, runner)),
        Err(err) => {
            *session_models = None;
            *session_warning = Some(format!(
                "ignoring session models.toml (cannot build lanes): {err}"
            ));
            let runner = Lanes::build(&base.config, main_halt, &folder.repo, &base.data_home)?;
            Ok((base.config.clone(), runner))
        }
    }
}

impl Tab {
    /// A launch-folder tab: how the tests build the tabs they do not open
    /// through `open_screen`.
    #[cfg(test)]
    fn new(base: &TabBase, session: SessionDir, resume: bool) -> anyhow::Result<Tab> {
        Tab::open_in(base, base.launch_folder(), session, resume)
    }

    /// Opens `session` in `folder`; the tab keeps the launch folder only for
    /// the configuration approval.
    fn open_in(
        base: &TabBase,
        folder: Folder,
        session: SessionDir,
        resume: bool,
    ) -> anyhow::Result<Tab> {
        let lock = session.lock()?;
        let main_halt = base.stop.with_shared_quit();
        let (tx, rx) = mpsc::channel();
        let (mut session_models, mut session_warning) = load_session_models(base, &session);
        let (effective_config, runner) = session_lanes(
            base,
            &folder,
            &main_halt,
            &mut session_models,
            &mut session_warning,
        )?;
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
            checkout: base.checkout_for(&folder.repo),
            main_repo: folder.repo,
            data_home: base.data_home.clone(),
            main_halt,
            session,
            _lock: lock,
            plain_folder: folder.plain_folder,
            project: folder.project,
            launch_repo: base.main_repo.clone(),
            session_models,
            transcript: Vec::new(),
            raw_seq,
            formatter: LogFormatter::default(),
            runner: Some(runner),
            main_thread: None,
            turn_started: None,
            side_thread: None,
            record_next_run: None,
            model_fetches: BTreeSet::new(),
            tx,
            rx,
            owner_recorded: false,
            queue: Vec::new(),
            outbound: None,
            question_offer: None,
            finished: false,
            ring: false,
            progress_text: None,
            typing_sent: None,
            pending_undo: None,
            custom_title,
            auto_title_topic: false,
            exe: base.exe.clone(),
            lead: None,
            reply_to: None,
            delegated_reply: None,
            lead_notice: false,
        };
        tab.chat.session_usage = session_usage;
        tab.finish_open(resume, session_warning, guard_warning)?;
        Ok(tab)
    }

    /// The start-up lines every tab gets: quota, a replay, and the warnings.
    fn finish_open(
        &mut self,
        resume: bool,
        session_warning: Option<String>,
        guard_warning: Option<String>,
    ) -> anyhow::Result<()> {
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
        if resume {
            self.replay_session()?;
        }
        let warnings = [
            session_warning,
            vendor_terms_warning(&self.config),
            crate::lanes::cost_warning(&self.config, &self.data_home),
            guard_warning,
        ];
        for warning in warnings.into_iter().flatten() {
            self.chat.push_system(&warning);
        }
        Ok(())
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
        changed |= self.drain_queue();
        changed
    }

    /// Sends what the owner wrote while the tab was busy, now that nothing
    /// else runs on it: the words were recorded when they were taken, so
    /// the turn that starts must not record them a second time.
    fn drain_queue(&mut self) -> bool {
        if !self.is_idle() {
            return false;
        }
        if self.queue.is_empty() {
            return self.start_queued();
        }
        let text = std::mem::take(&mut self.queue).join("\n");
        self.owner_recorded = true;
        let action = self.chat.submit_text(&text, &self.config);
        if !matches!(action, CommandAction::SendPlanner(_)) {
            self.owner_recorded = false;
        }
        if let Err(error) = self.handle_action(action) {
            self.chat.push_system(&format!("queued message: {error}"));
        }
        true
    }

    /// Starts the next `/queue` message as a turn of its own.
    fn start_queued(&mut self) -> bool {
        if self.chat.later.is_empty() || self.chat.queue_waits().is_some() {
            return false;
        }
        let text = self.chat.later.remove(0);
        let line = format!("from the queue, {} left: {text}", self.chat.later.len());
        self.chat.push_system(&line);
        self.tap_as(&line, true);
        self.send_text(text);
        // A turn that cannot start must not take the rest of the queue along.
        self.chat.work_failed = self.chat.main_busy.is_none();
        true
    }

    /// Plain words typed while the tab is busy: shown and recorded at
    /// once, handed to a running lead through its next tool result, and
    /// kept in the queue in case the lead never looks again — then they
    /// go as the next message when the tab is free.
    fn steer_text(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if !std::mem::take(&mut self.owner_recorded) {
            self.append_record(TranscriptEntry::Owner {
                text: text.clone(),
                btw: false,
                remote: false,
            });
        }
        let busy = self.chat.main_busy.clone().unwrap_or_default();
        let steered = busy == "lead"
            && self
                .lead
                .as_ref()
                .is_some_and(|lead| lead.tools().steer(&text));
        if steered {
            self.chat
                .push_system("steering the lead — it gets this with its next tool result");
        } else {
            self.chat
                .push_system(&format!("queued — sent when {busy} finishes"));
        }
        self.queue.push(text);
    }

    fn on_bg(&mut self, msg: BgEvent) {
        match msg {
            BgEvent::MainRecord(record) => self.on_main_record(&record),
            BgEvent::MainTurnDone(runner, result) => self.on_main_turn_done(runner, result),
            BgEvent::MainRunDone(runner, result) => self.on_main_run_done(runner, *result),
            BgEvent::MainPanicked(err) => self.on_main_panic(&err),
            BgEvent::SideTurnDone(result) => self.on_side_turn_done(result),
            BgEvent::SidePanicked(err) => self.on_side_panic(&err),
            BgEvent::Models(provider, models) => self.chat.set_models(provider, models),
            BgEvent::LeadTurnDone(runner, result) => self.on_lead_turn_done(runner, *result),
            BgEvent::LeadTurnPanicked(err) => self.on_lead_turn_panicked(&err),
        }
    }

    fn on_main_record(&mut self, record: &LogRecord) {
        if let LogEntry::State(event) = &record.entry {
            self.log_state(event);
        }
        if let Some(reply) = &mut self.delegated_reply {
            reply.capture.observe(record);
        }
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
            self.chat
                .refresh_quota(&self.config, &self.data_home, now_ms());
        }
        self.tap_milestone(record);
    }

    fn on_main_turn_done(&mut self, runner: Lanes, result: TurnResult) {
        self.runner = Some(runner);
        join_thread(&mut self.main_thread);
        self.chat.main_busy = None;
        self.chat.work_failed = !matches!(result, TurnResult::Answered(_));
        self.finish_turn(result, false);
    }

    fn on_side_turn_done(&mut self, result: TurnResult) {
        join_thread(&mut self.side_thread);
        self.chat.side_busy = false;
        self.finish_turn(result, true);
    }

    fn finish_turn(&mut self, result: TurnResult, btw: bool) {
        self.mark_finished();
        let delegated_from = self.reply_to.as_ref().map(|reply| reply.project.clone());
        if let Some(reply_to) = self.reply_to.take() {
            let outcome = match &result {
                TurnResult::Answered(answer) => Ok(answer.reply.clone()),
                TurnResult::Failed(err) => {
                    Err(format!("project {} failed: {err}", reply_to.project))
                }
                TurnResult::Stopped => Err(format!("project {} stopped", reply_to.project)),
            };
            reply_to.tools.answer_project(reply_to.id, outcome);
        }
        let elapsed = self
            .turn_started
            .take()
            .map(|started| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        match result {
            TurnResult::Answered(answer) => {
                let usage = answer.usage;
                let proposed = answer.proposal.is_some();
                // A plan this turn proposes runs without `/go` when the tab
                // was handed the work by another project's lead, or when
                // `[lead] yolo` is on.
                let auto = if btw || !proposed {
                    None
                } else {
                    self.auto_plan_reason(delegated_from.as_deref())
                };
                // A turn that ends with no words still tells the owner it
                // ended: the phone gets the note instead of silence.
                if answer.reply.trim().is_empty() && !btw {
                    let line = "planner finished its turn with no message";
                    self.append_record(TranscriptEntry::System {
                        text: line.to_string(),
                    });
                    self.tap(line);
                }
                self.append_record_with(
                    TranscriptEntry::Planner {
                        text: answer.reply,
                        plan: answer.proposal,
                        btw,
                    },
                    auto.as_deref(),
                );
                if !usage.is_all_zero() {
                    let cost = onerig_core::config::job_cost(Some(&usage), None);
                    self.chat.add_session_usage(&usage, cost);
                    self.save_session_usage();
                    let role = if btw { "planner (btw)" } else { "planner" };
                    self.append_record(TranscriptEntry::System {
                        text: crate::chat::format::turn_meter_line(
                            role,
                            &usage,
                            cost,
                            elapsed,
                            answer.jobs,
                        ),
                    });
                }
                if let Some(reason) = auto {
                    self.approve_plan_now(&reason);
                }
            }
            TurnResult::Failed(err) => {
                self.tap(&turn_failure_line("planner", &err));
                self.append_record(TranscriptEntry::System {
                    text: format!("planner turn failed: {err}"),
                });
            }
            TurnResult::Stopped => {
                self.tap("planner turn stopped");
                self.append_record(TranscriptEntry::System {
                    text: "planner turn stopped".into(),
                });
            }
        }
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    /// Why a plan this turn proposes needs no `/go`: the owner's two rules
    /// (2026-12-15) — a tab answering another project's `ask_project` has been
    /// delegated the work, and with `[lead] yolo` on a plan runs by itself.
    /// `None` leaves the plan waiting for the owner's `/go`.
    fn auto_plan_reason(&self, delegated_from: Option<&str>) -> Option<String> {
        if let Some(project) = delegated_from {
            return Some(format!("delegated by {project}"));
        }
        self.config.lead.yolo.then(|| "yolo is on".to_string())
    }

    /// Starts the plan the turn just proposed without `/go`, saying why on the
    /// screen and the phone.
    fn approve_plan_now(&mut self, reason: &str) {
        let Some(proposal) = self.chat.waiting_plan.take() else {
            return;
        };
        let id = self.chat.waiting_plan_id.take().unwrap_or_default();
        let line = format!("plan {id} approved automatically ({reason})");
        self.tap_as(&line, true);
        self.append_record(TranscriptEntry::System { text: line });
        self.start_run(proposal.goal, proposal.plan, false);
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
        self.chat.work_failed =
            !matches!(&result, Ok(finished) if finished.exit == run::Exit::Done);
        if let Some(reply) = self.delegated_reply.take() {
            let outcome = match &result {
                Ok(finished) => reply.capture.into_outcome(&Git::new(), Ok(finished)),
                Err(err) => {
                    let msg = err.to_string();
                    reply.capture.into_outcome(&Git::new(), Err(&msg))
                }
            };
            reply.tools.answer_project_delegation(reply.id, Ok(outcome));
        }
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
        self.chat.work_failed = true;
        if let Some(reply) = self.delegated_reply.take() {
            let outcome = reply.capture.into_outcome(&Git::new(), Err(err));
            reply.tools.answer_project_delegation(reply.id, Ok(outcome));
        }
        self.rebuild_runner();
        self.tap("worker panicked. See the terminal for details.");
        self.append_record(TranscriptEntry::System {
            text: format!("worker panicked: {err}"),
        });
    }

    fn on_side_panic(&mut self, err: &str) {
        join_thread(&mut self.side_thread);
        self.chat.side_busy = false;
        self.tap("side turn panicked. See the terminal for details.");
        self.append_record(TranscriptEntry::System {
            text: format!("side turn panicked: {err}"),
        });
    }

    /// The next planner turn reads the transcript, so it gets the text without
    /// what `submit_text` takes out.
    fn append_remote_line(&mut self, text: &str) {
        self.append_record(TranscriptEntry::Owner {
            text: onerig_core::session::without_hidden(text).0,
            btw: false,
            remote: true,
        });
    }

    fn handle_action(&mut self, action: CommandAction) -> anyhow::Result<bool> {
        match action {
            CommandAction::None => {}
            CommandAction::Quit => return Ok(true),
            CommandAction::StopMain => self.stop_main(),
            CommandAction::OpenModelPicker => self.open_model_picker(),
            CommandAction::SaveConfig(new_cfg, summary) => {
                self.apply_new_config(new_cfg, &summary);
            }
            CommandAction::Update => {}
            other => self.dispatch_work_action(other),
        }
        Ok(false)
    }

    /// Stopped is stopped: words still waiting are not sent either.
    fn stop_main(&mut self) {
        self.main_halt.stop();
        if let Some(lead) = &self.lead {
            lead.tools().stop();
            lead.tools().clear_steer();
        }
        self.queue.clear();
        let dropped = std::mem::take(&mut self.chat.later).len();
        if dropped > 0 {
            self.chat
                .push_system(&format!("{dropped} queued message(s) dropped"));
        }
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
            CommandAction::Steer(text) => self.steer_text(text),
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
            | CommandAction::Mode(_)
            | CommandAction::Yolo(_)
            | CommandAction::Settings(..)
            | CommandAction::Project(_)
            | CommandAction::StopMain
            | CommandAction::Update
            | CommandAction::Quit
            | CommandAction::NewTab(_)
            | CommandAction::NextTab
            | CommandAction::PrevTab
            | CommandAction::SwitchTab(_)
            | CommandAction::CloseTab
            | CommandAction::OpenSessions
            | CommandAction::Resume(_)
            | CommandAction::Copy { .. }
            | CommandAction::Diff(_)
            | CommandAction::Corrections(_)
            | CommandAction::DebugLog(_)
            | CommandAction::Export(_)
            | CommandAction::Scroll { .. }
            | CommandAction::Palette
            | CommandAction::Rewind { .. }
            | CommandAction::Title(_)
            | CommandAction::ToggleMouse
            | CommandAction::Raw { .. }
            | CommandAction::Memory
            | CommandAction::MemoryAdd { .. }
            | CommandAction::MemoryEdit
            | CommandAction::Clean { .. }
            | CommandAction::Remote(_) => {}
        }
    }

    /// Plain text: a lead turn when lead mode has a lane that can lead, today's
    /// planner turn otherwise (design sections 3.5 and 4).
    /// True when the tab has nothing running and is not answering an ask, so
    /// another project's lead may put a planner turn on it.
    pub(super) fn is_idle(&self) -> bool {
        self.chat.main_busy.is_none()
            && !self.chat.side_busy
            && self.reply_to.is_none()
            && self.delegated_reply.is_none()
    }

    fn send_text(&mut self, text: String) {
        if self.config.run.mode == onerig_core::config::WorkMode::Lead {
            if self.lead_lanes().is_empty() {
                if !self.lead_notice {
                    self.lead_notice = true;
                    self.chat.push_system(&format!(
                        "lead mode: no lane in roles.lead can lead ({} can); running the planner \
                         for this message. Set mode = \"pipeline\" to make that the default.",
                        onerig_core::config::HarnessKind::lead_names()
                    ));
                }
                self.start_planner_turn(text, false, None);
                return;
            }
            self.start_lead_turn(text);
            return;
        }
        self.start_planner_turn(text, false, None);
    }

    fn open_model_picker(&mut self) {
        self.chat.open_picker(&self.config);
        for provider in FETCHED_PROVIDERS {
            self.fetch_models(provider);
        }
    }

    /// Starts this tab's model fetch for a provider with a live list, once.
    fn fetch_models(&mut self, provider: ProviderId) {
        let Some((kind, fetch)) = model_fetcher(provider) else {
            return;
        };
        spawn_model_fetch(
            &mut self.model_fetches,
            provider,
            bin_for(&self.config, kind),
            fetch,
            &self.tx,
        );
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
        onerig_core::debuglog::record(
            &self.data_home,
            "config",
            "saved",
            serde_json::json!({
                "session": self.session_id(),
                "summary": summary,
                "project": self.is_project_config(),
            }),
        );
        if self.is_project_config() {
            let approved = std::fs::read(&self.config_path).and_then(|bytes| {
                onerig_core::project_config::approve(&self.data_home, &self.launch_repo, &bytes)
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
        if let Some(lead) = &self.lead {
            lead.tools().set_config(self.config.clone());
        }
        self.runner = Some(runner);
        self.chat.has_session_models = self.session_models.is_some();
        self.chat.refresh_config(&self.config);
        self.chat
            .refresh_quota(&self.config, &self.data_home, now_ms());
    }

    fn is_project_config(&self) -> bool {
        self.config_path == onerig_core::project_config::local_path(&self.launch_repo)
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

    /// Where the planner reads: the checkout the next run works in, unless
    /// the session's last run left its work elsewhere. With `[run] worktree =
    /// true` that is always so, and the next run starts from that work.
    fn planner_cwd(&self, last_work: Option<&LastWork>) -> PathBuf {
        if self.config.run.worktree {
            return session_runs(&self.main_repo, &self.transcript).planner_cwd;
        }
        last_work.map_or_else(|| self.checkout.clone(), |work| work.folder.clone())
    }

    /// The last run's work when the checkout does not hold it: another
    /// worktree had the branch, or the checkout was busy. `None` as soon as it
    /// is merged, or its branch is checked out nowhere else.
    fn last_work(&self) -> Option<LastWork> {
        if self.config.run.worktree {
            return None;
        }
        let branch = session_runs(&self.main_repo, &self.transcript)
            .latest_done_branch
            .filter(|branch| !branch.is_empty())?;
        let git = Git::new();
        let folder = git.checkout_of(&self.main_repo, &branch).ok()??;
        let merged = |folder| git.is_ancestor(folder, &branch, "HEAD").unwrap_or(true);
        (folder != self.checkout && !merged(&self.checkout)).then(|| LastWork {
            folder,
            branch: branch.clone(),
            checkout: self.checkout.clone(),
        })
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
        let last_work = self.last_work();
        let planner_cwd = self.planner_cwd(last_work.as_ref());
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
            self.turn_started = Some(std::time::Instant::now());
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
                    last_work: last_work.as_ref(),
                };
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_turn(
                        &config,
                        &mut side_runner,
                        &side_halt,
                        &planner_cwd,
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
        self.turn_started = Some(std::time::Instant::now());
        let halt = self.main_halt.clone();
        let data_home = self.data_home.clone();
        self.main_thread = Some(thread::spawn(move || {
            let prompt = TurnPrompt {
                messages: &msgs,
                waiting: waiting.as_ref(),
                active_run: None,
                retry_error: None,
                memory,
                last_work: last_work.as_ref(),
            };
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_turn(
                    &config,
                    &mut runner,
                    &halt,
                    &planner_cwd,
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
        let _ = self.start_run_with(goal, plan, from_owner, None, false);
    }

    pub(super) fn start_project_delegation(
        &mut self,
        tools: std::sync::Arc<onerig_core::lead::LeadTools>,
        req: onerig_core::lead::ProjectDelegation,
    ) -> Result<(), String> {
        let plan = onerig_core::plan::Plan {
            branch: None,
            tasks: vec![onerig_core::plan::Task {
                id: "lead-1".to_string(),
                title: req.title.clone(),
                instructions: req.instructions,
                acceptance: req.acceptance,
                lane: req.lane,
                from_owner: false,
            }],
        };
        if !self.start_run_with(req.title, plan, false, req.branch, true) {
            return Err(format!("project {} has no runner ready", req.project));
        }
        self.delegated_reply = Some(ProjectDelegateReply {
            tools,
            id: req.id,
            capture: onerig_core::lead::RunCapture::default(),
        });
        Ok(())
    }

    fn start_run_with(
        &mut self,
        goal: String,
        plan: onerig_core::plan::Plan,
        from_owner: bool,
        branch: Option<String>,
        review_other_model: bool,
    ) -> bool {
        self.main_halt.clear_stop();
        let Some(mut runner) = self.runner.take() else {
            return false;
        };
        let runs = session_runs(&self.main_repo, &self.transcript);
        self.formatter = LogFormatter::default();
        self.formatter.load_plan(&plan);
        self.record_next_run = Some(from_owner);
        self.chat.main_busy = Some("run".into());
        let mut config = self.config.clone();
        if review_other_model {
            config.run.review_other_model = true;
        }
        let cwd = self.checkout.clone();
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
                        branch: branch.as_deref(),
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
        true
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
        self.append_record_with(entry, None);
    }

    /// `auto` is why a plan this record proposes runs without `/go`, said on
    /// the transcript's line and the phone's copy of it.
    fn append_record_with(&mut self, entry: TranscriptEntry, auto: Option<&str>) {
        let rec = TranscriptRecord {
            ts: now_ms(),
            entry: entry.clone(),
        };
        if let Err(err) = self.session.append(&rec) {
            self.chat
                .push_system(&format!("transcript write error: {err}"));
        }
        self.transcript.push(rec);
        self.chat.apply_transcript_with(&entry, auto);
        self.tap_record(&entry, auto);
        self.log_entry(&entry, auto);
    }

    /// One debug-log record per transcript entry, so `debug.log` reads like
    /// the conversation did: the owner's words, the reply, the plan it
    /// proposed, a run starting and every system note (meter rows, failures,
    /// automatic approvals).
    fn log_entry(&self, entry: &TranscriptEntry, auto: Option<&str>) {
        use onerig_core::debuglog::{clip, record};
        let session = self.session_id();
        let repo = folder_name(&self.main_repo);
        let fields = match entry {
            TranscriptEntry::Owner { text, btw, remote } => serde_json::json!({
                "session": session,
                "repo": repo,
                "text": clip(text, 200),
                "btw": btw,
                "remote": remote,
            }),
            TranscriptEntry::Planner { text, plan, btw } => {
                let plan = plan.as_ref().map(|proposal| {
                    serde_json::json!({
                        "goal": clip(&proposal.goal, 120),
                        "tasks": proposal.plan.tasks.len(),
                    })
                });
                serde_json::json!({
                    "session": session,
                    "repo": repo,
                    "text": clip(text, 200),
                    "btw": btw,
                    "plan": plan,
                    "auto": auto,
                })
            }
            TranscriptEntry::Run {
                run,
                from_owner,
                lead,
            } => serde_json::json!({
                "session": session,
                "repo": repo,
                "run": run,
                "from_owner": from_owner,
                "lead": lead,
            }),
            TranscriptEntry::System { text } => serde_json::json!({
                "session": session,
                "repo": repo,
                "text": clip(text, 240),
            }),
        };
        let event = match entry {
            TranscriptEntry::Owner { .. } => "owner",
            TranscriptEntry::Planner { .. } => "reply",
            TranscriptEntry::Run { .. } => "run_start",
            TranscriptEntry::System { .. } => "note",
        };
        record(&self.data_home, "chat", event, fields);
    }

    /// The run's milestones in the debug log: start, verdicts, pauses, the end.
    fn log_state(&self, event: &StateEvent) {
        use onerig_core::debuglog::{clip, record};
        let session = self.session_id();
        match event {
            StateEvent::Run { run_id, goal, .. } => record(
                &self.data_home,
                "run",
                "run",
                serde_json::json!({ "session": session, "run": run_id, "goal": clip(goal, 160) }),
            ),
            StateEvent::Verdict {
                verdict, summary, ..
            } => record(
                &self.data_home,
                "run",
                "verdict",
                serde_json::json!({
                    "session": session,
                    "verdict": match verdict {
                        onerig_core::plan::VerdictKind::Approve => "approve",
                        onerig_core::plan::VerdictKind::Revise => "revise",
                    },
                    "summary": clip(summary, 200),
                }),
            ),
            StateEvent::Paused { reason, message } => record(
                &self.data_home,
                "run",
                "paused",
                serde_json::json!({
                    "session": session,
                    "reason": pause_reason_word(*reason),
                    "message": clip(message, 200),
                }),
            ),
            StateEvent::Done { branch } => record(
                &self.data_home,
                "run",
                "done",
                serde_json::json!({ "session": session, "branch": branch }),
            ),
            StateEvent::Failed { message } => record(
                &self.data_home,
                "run",
                "failed",
                serde_json::json!({ "session": session, "message": clip(message, 200) }),
            ),
            _ => {}
        }
    }

    fn tap_record(&self, entry: &TranscriptEntry, auto: Option<&str>) {
        let TranscriptEntry::Planner { text, plan, btw } = entry else {
            return;
        };
        if let Some(proposal) = plan
            && !*btw
        {
            let id = self.chat.waiting_plan_id.clone().unwrap_or_default();
            self.tap_parts(&proposal_text(text, proposal, &id, auto));
            return;
        }
        self.tap(text);
    }

    fn tap_milestone(&self, record: &LogRecord) {
        let LogEntry::State(event) = &record.entry else {
            return;
        };
        // The steps on the way make no sound; an end or a pause does.
        let quiet = matches!(event, StateEvent::Run { .. } | StateEvent::Verdict { .. });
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
        self.tap_as(&line, quiet);
    }

    fn tap(&self, text: &str) {
        self.tap_as(text, false);
    }

    /// `quiet`: the phone shows the text without a sound, as it does for
    /// everything while the tab is muted.
    fn tap_as(&self, text: &str, quiet: bool) {
        if let Some(tap) = &self.outbound {
            tap.send(text, quiet || self.chat.is_muted(now_ms()));
        }
    }

    /// Something ended in this tab: its label keeps a dot until it is visited
    /// and the screen rings the terminal bell once.
    fn mark_finished(&mut self) {
        self.finished = true;
        self.ring = true;
    }

    fn tap_parts(&self, text: &str) {
        if let Some(tap) = &self.outbound {
            tap.send_parts(text, self.chat.is_muted(now_ms()));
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

    /// The run this tab shows, if it has one.
    fn run_id(&self) -> Option<String> {
        self.chat.active_run.as_ref()?.run_id.clone()
    }

    /// Where this tab works, and the project it was opened under.
    fn folder(&self) -> Folder {
        Folder::new(&self.main_repo, self.plain_folder, self.project.as_deref())
    }

    /// Whether this tab is the session `id` in `repo` (design projects 4.4).
    fn is(&self, repo: &Path, id: &str) -> bool {
        self.main_repo == repo && self.session_id() == id
    }

    /// The name a tab bar label shows for this tab's folder.
    fn project_label(&self) -> String {
        self.project
            .clone()
            .unwrap_or_else(|| folder_name(&self.main_repo))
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum TerminalEvent {
    Key(ratatui::crossterm::event::KeyEvent),
    Paste(String),
    Click { column: u16, row: u16 },
    Drag { column: u16, row: u16 },
    MouseUp,
    Scroll { up: bool },
    Resize,
    Ignore,
}

fn classify_event(ev: Event) -> TerminalEvent {
    match ev {
        Event::Key(key) if key.kind == KeyEventKind::Press => TerminalEvent::Key(key),
        Event::Paste(text) => TerminalEvent::Paste(text),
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
        MouseEventKind::Drag(MouseButton::Left) => TerminalEvent::Drag {
            column: mouse.column,
            row: mouse.row,
        },
        MouseEventKind::Up(MouseButton::Left) => TerminalEvent::MouseUp,
        MouseEventKind::ScrollUp => TerminalEvent::Scroll { up: true },
        MouseEventKind::ScrollDown => TerminalEvent::Scroll { up: false },
        _ => TerminalEvent::Ignore,
    }
}

fn spawn_model_fetch(
    fetched: &mut BTreeSet<ProviderId>,
    provider: ProviderId,
    bin: String,
    fetch: ModelFetch,
    tx: &Sender<BgEvent>,
) {
    if !fetched.insert(provider) {
        return;
    }
    // Tests never run codex debug models, the harness CLIs or call DeepSeek.
    if cfg!(test) {
        return;
    }
    let tx = tx.clone();
    thread::spawn(move || {
        let fetched = fetch(&bin);
        if !fetched.models.is_empty() {
            let _ = tx.send(BgEvent::Models(provider, fetched));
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
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let step = NEXT.fetch_add(1, Ordering::Relaxed);
    session_id_at(now_ms(), pid, step)
}

/// The session id of one millisecond, pid and step. `store::run_id` is unique
/// only within its millisecond, and its 16-bit suffix collides by birthday
/// over a day; the step keeps a `/new` right after a project tab apart, and
/// `create_session_in` retries when a folder is taken anyway.
pub fn session_id_at(now: u64, pid: u32, step: u32) -> String {
    onerig_core::store::run_id(now, pid.wrapping_add(step.wrapping_mul(0x9E37_79B9)))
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

/// The repository a session belongs to, the checkout its work happens in, and
/// whether they are git's; a plain folder is both.
pub fn session_folders(cwd: &Path) -> anyhow::Result<(PathBuf, PathBuf, bool)> {
    let (main, is_git) = ensure_session_repo(cwd)?;
    let checkout = if is_git {
        Git::new().checkout(cwd)?
    } else {
        main.clone()
    };
    Ok((main, checkout, is_git))
}

/// The last component of a folder's path, for a message naming a folder.
pub(super) fn folder_name(path: &Path) -> String {
    match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => path.display().to_string(),
    }
}

/// The phone's copy of one planner answer: the text, the plan it proposed and
/// — unless it runs on its own (`auto` says why) — the `/go` reply that starts
/// it.
fn proposal_text(answer: &str, proposal: &Proposal, id: &str, auto: Option<&str>) -> String {
    let mut text = String::new();
    if !answer.trim().is_empty() {
        text.push_str(answer.trim_end());
        text.push_str("\n\n");
    }
    text.push_str(&format!("plan: {}", proposal.goal));
    if let Some(branch) = &proposal.plan.branch {
        text.push_str(&format!("\nbranch: {branch}"));
    }
    for (index, task) in proposal.plan.tasks.iter().enumerate() {
        text.push_str(&format!("\nt{}: {}", index + 1, task.title));
    }
    match auto {
        Some(reason) => text.push_str(&format!("\nruns automatically ({reason})")),
        None => text.push_str(&format!("\nreply /go {id} to approve")),
    }
    text
}

use crate::remote::web::now_ms;

#[cfg(test)]
pub(super) mod test_support {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use serde_json::json;
    use std::process::Command;

    /// A temporary git repository with a fake-runner configuration, and the
    /// base every tab in these tests is built from.
    pub(super) struct Fixture {
        pub _tmp: tempfile::TempDir,
        pub base: TabBase,
    }

    /// A second git repository in the fixture's temp root, with one commit.
    pub(crate) fn git_repo(root: &Path, name: &str) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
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
        onerig_core::worktree::canonical(&repo).unwrap()
    }

    /// Types `line` into the screen as keys, then Enter.
    pub(super) fn type_line(screen: &mut Screen, terminal: &mut Terminal<TestBackend>, line: &str) {
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for ch in line.chars() {
            screen
                .apply_frame(terminal, Some(Event::Key(key(KeyCode::Char(ch)))))
                .unwrap();
        }
        screen
            .apply_frame(terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();
    }

    pub(super) fn fixture(steps: Vec<serde_json::Value>) -> Fixture {
        // The lead link's socket goes under the data home, and a socket path must
        // fit in about 100 bytes: macOS's own temporary directory is too deep.
        #[cfg(unix)]
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(unix))]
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
            projects_path: root.join("projects.toml"),
            checkout: repo.clone(),
            main_repo: repo,
            data_home: data,
            stop: Halt::new(),
            exe: PathBuf::from("/nonexistent/onerig"),
            plain_folder: false,
            launch_project: None,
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
    use crate::chat::models::ModelEfforts;
    use crate::chat::render::View;
    use crate::chat::tabs::Screen;
    use onerig_core::lead::Client;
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
                HarnessKind::Copilot,
            ]
        );
        assert!(!harness_candidates().contains(&HarnessKind::Hermes));
    }

    /// The context `open_screen` takes, with one launch-folder tab per
    /// session and the notes a failed restart left for it.
    fn context_with_notes(
        base: &TabBase,
        sessions: Vec<(Folder, SessionDir)>,
        start_notes: Vec<String>,
    ) -> ChatContext {
        ChatContext {
            config: base.config.clone(),
            config_path: base.config_path.clone(),
            remote_path: base.remote_path.clone(),
            projects_path: base.projects_path.clone(),
            main_repo: base.main_repo.clone(),
            checkout: base.checkout.clone(),
            data_home: base.data_home.clone(),
            stop: base.stop.clone(),
            exe: base.exe.clone(),
            plain_folder: false,
            sessions,
            resume: false,
            start_notes,
            update_result: None,
        }
    }

    #[test]
    fn start_notes_are_said_on_the_active_tab() {
        let case = fixture(vec![]);
        let launch = case.base.launch_folder();
        let s1 = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let s2 = SessionDir::create(&case.base.main_repo, "s2").unwrap();
        let note = "cannot reopen session gone: there is no such session";

        let screen = open_screen(context_with_notes(
            &case.base,
            vec![(launch.clone(), s1), (launch, s2)],
            vec![note.to_string()],
        ))
        .unwrap();

        assert_eq!(screen.active, 1);
        let lines = &screen.tabs[screen.active].chat.lines;
        assert!(lines.iter().any(|line| line.contains(note)), "{lines:?}");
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
                branch: None,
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
        // Declared first so it drops first: a stopping lead host wakes its
        // listener through the session folder, which `_tmp` removes.
        tab: Tab,
        base: TabBase,
        _tmp: tempfile::TempDir,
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
        // A direct-lane run with its review takes over 10s on a busy Windows runner.
        while tab.works() && start.elapsed() < Duration::from_secs(60) {
            tab.drain_bg();
            thread::sleep(Duration::from_millis(10));
        }
        tab.drain_bg();
        assert!(tab.chat.main_busy.is_none(), "main action never finished");
        assert!(!tab.chat.side_busy, "side action never finished");
    }

    /// Waits without sleeping: joins whichever turn thread ran, then drains.
    fn join_turns(tab: &mut Tab) {
        if let Some(handle) = tab.main_thread.take() {
            handle.join().unwrap();
        }
        if let Some(handle) = tab.side_thread.take() {
            handle.join().unwrap();
        }
        tab.drain_bg();
        assert!(tab.chat.main_busy.is_none(), "main action never finished");
        assert!(!tab.chat.side_busy, "side action never finished");
    }

    fn wait_for_file(path: &Path) {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if path.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{} never appeared", path.display());
    }

    /// A planner script step proposing one task: Add a.txt.
    fn one_task_proposal() -> serde_json::Value {
        json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": "One task.",
                "goal": "Add a file",
                "tasks": [{ "id": "t1", "title": "Add a.txt", "instructions": "write a", "acceptance": ["exists"] }]
            } }
        })
    }

    fn one_task_work() -> serde_json::Value {
        json!({
            "lane": "w1",
            "writes": [["a.txt", "done\n"]],
            "outcome": { "type": "done", "text": "ok", "structured": null }
        })
    }

    fn approve_step() -> serde_json::Value {
        json!({
            "lane": "review",
            "outcome": { "type": "done", "text": "", "structured": {
                "verdict": "approve", "summary": "Good."
            } }
        })
    }

    fn ran_a_run(tab: &Tab) -> bool {
        tab.transcript
            .iter()
            .any(|record| matches!(record.entry, TranscriptEntry::Run { .. }))
    }

    #[test]
    fn a_plan_runs_without_go_when_yolo_is_on() {
        let mut h = make_harness(
            vec![one_task_proposal(), one_task_work(), approve_step()],
            false,
            "s1",
        );
        assert!(h.tab.config.lead.yolo, "yolo is on by default");

        h.tab
            .handle_action(CommandAction::SendPlanner("add a.txt".into()))
            .unwrap();
        wait_idle(&mut h.tab);

        let lines = h.tab.chat.lines.join("\n");
        assert!(
            lines.contains("approved automatically (yolo is on)"),
            "{lines}"
        );
        assert!(lines.contains("runs automatically (yolo is on)"), "{lines}");
        assert!(!lines.contains("type /go"), "{lines}");
        assert!(
            h.tab.chat.waiting_plan.is_none(),
            "no plan was left waiting"
        );
        assert!(ran_a_run(&h.tab), "the run started on its own: {lines}");
    }

    fn git(folder: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(folder)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    }

    /// A linked worktree of the fixture's repository, on a new branch `topic`.
    fn link_topic(base: &TabBase) -> PathBuf {
        let linked = base.data_home.join("linked");
        let folder = linked.to_string_lossy().into_owned();
        git(
            &base.main_repo,
            &["worktree", "add", "-q", "-b", "topic", &folder],
        );
        linked
    }

    #[test]
    fn the_planner_reads_where_the_last_run_left_its_work_until_the_checkout_has_it() {
        let mut on_topic = one_task_proposal();
        on_topic["outcome"]["structured"]["branch"] = json!("topic");
        let mut h = make_harness(
            vec![
                on_topic,
                one_task_work(),
                approve_step(),
                answer("It writes a."),
                answer("Merged."),
            ],
            false,
            "s1",
        );
        let linked = link_topic(&h.base);
        let mut ask = |text: &str| {
            h.tab
                .handle_action(CommandAction::SendPlanner(text.into()))
                .unwrap();
            wait_idle(&mut h.tab);
        };

        ask("add a.txt on topic");
        assert!(linked.join("a.txt").exists());
        ask("what does it do?");
        git(&h.base.main_repo, &["merge", "-q", "topic"]);
        ask("and now?");

        let script = h.base.config.lanes["plan"].script.clone().unwrap();
        let jobs: Vec<serde_json::Value> =
            std::fs::read_to_string(onerig_core::fake::jobs_file(&script))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .filter(|job: &serde_json::Value| job["role"] == "planner")
                .collect();
        let read_in = |job: &serde_json::Value| PathBuf::from(job["cwd"].as_str().unwrap());
        let told = |job: &serde_json::Value| job["prompt"].as_str().unwrap().contains("last run");
        assert_eq!(read_in(&jobs[0]), h.base.main_repo);
        assert!(!told(&jobs[0]));
        assert_eq!(read_in(&jobs[1]), linked);
        assert!(told(&jobs[1]));
        assert_eq!(read_in(&jobs[2]), h.base.main_repo);
        assert!(!told(&jobs[2]));
    }

    #[test]
    fn a_chat_opened_in_a_linked_worktree_works_there() {
        let mut case = fixture(vec![one_task_proposal(), one_task_work(), approve_step()]);
        let linked = link_topic(&case.base);
        case.base.checkout = linked.clone();
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let mut tab = Tab::new(&case.base, session, false).unwrap();

        tab.handle_action(CommandAction::SendPlanner("add a.txt".into()))
            .unwrap();
        wait_idle(&mut tab);

        let lines = tab.chat.lines.join("\n");
        assert!(lines.contains("done: branch topic"), "{lines}");
        assert!(linked.join("a.txt").exists());
        assert!(!case.base.main_repo.join("a.txt").exists());
    }

    #[test]
    fn the_phones_plan_names_its_branch() {
        let mut proposal = proposal("Add a file");
        assert!(!proposal_text("", &proposal, "abcd", None).contains("branch"));

        proposal.plan.branch = Some("feat/api".into());

        assert!(proposal_text("", &proposal, "abcd", None).contains("\nbranch: feat/api\n"));
    }

    #[test]
    fn a_plan_waits_for_go_when_yolo_is_off_and_nothing_was_delegated() {
        let mut h = make_harness(vec![one_task_proposal()], false, "s1");
        h.tab.config.lead.yolo = false;

        h.tab
            .handle_action(CommandAction::SendPlanner("add a.txt".into()))
            .unwrap();
        wait_idle(&mut h.tab);

        let lines = h.tab.chat.lines.join("\n");
        assert!(lines.contains("type /go to approve and start"), "{lines}");
        assert!(!lines.contains("approved automatically"), "{lines}");
        assert!(h.tab.chat.waiting_plan.is_some(), "the plan still waits");
        assert!(!ran_a_run(&h.tab), "no run started");
    }

    #[test]
    fn words_typed_while_busy_are_queued_and_sent_as_the_next_turn() {
        let answer = json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": "Noted.", "goal": "", "tasks": []
            } }
        });
        let mut h = make_harness(vec![answer], false, "q1");
        h.tab.chat.main_busy = Some("run".into());

        h.tab
            .handle_action(CommandAction::Steer("and add b.txt".into()))
            .unwrap();

        assert_eq!(h.tab.queue, vec!["and add b.txt".to_string()]);
        assert!(h.tab.chat.main_busy.is_some(), "nothing starts while busy");
        assert!(
            h.tab
                .chat
                .lines
                .iter()
                .any(|line| line.contains("queued — sent when run finishes")),
            "{:?}",
            h.tab.chat.lines
        );
        let owners = |tab: &Tab| {
            tab.transcript
                .iter()
                .filter(|record| {
                    matches!(&record.entry, TranscriptEntry::Owner { text, .. }
                        if text == "and add b.txt")
                })
                .count()
        };
        assert_eq!(owners(&h.tab), 1, "shown and recorded at once");

        // The work in flight ends; the drain sends the queued words.
        h.tab.chat.main_busy = None;
        h.tab.drain_bg();
        assert!(
            h.tab.chat.main_busy.is_some(),
            "the queued message started a turn"
        );
        wait_idle(&mut h.tab);

        assert!(h.tab.queue.is_empty());
        assert_eq!(owners(&h.tab), 1, "recorded once, not again by the turn");
        assert!(
            h.tab.chat.lines.iter().any(|line| line.contains("Noted.")),
            "{:?}",
            h.tab.chat.lines
        );
    }

    fn planner_says(reply: &str) -> serde_json::Value {
        json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": reply, "goal": "", "tasks": []
            } }
        })
    }

    #[test]
    fn queued_messages_run_one_after_another_as_turns_of_their_own() {
        let mut h = make_harness(
            vec![planner_says("One."), planner_says("Two.")],
            false,
            "q3",
        );
        h.tab.chat.main_busy = Some("run".into());
        for line in ["/queue first", "/queue second"] {
            h.tab.chat.submit_text(line, &h.base.config);
        }
        assert!(!h.tab.drain_bg(), "nothing starts while the tab works");

        h.tab.chat.main_busy = None;
        h.tab.drain_bg();
        assert_eq!(h.tab.chat.later, ["second"], "one turn at a time");
        wait_idle(&mut h.tab);

        assert!(h.tab.chat.later.is_empty());
        let said: Vec<&str> = h
            .tab
            .transcript
            .iter()
            .filter_map(|record| match &record.entry {
                TranscriptEntry::Owner { text, .. } => Some(text.as_str()),
                TranscriptEntry::Planner { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["first", "One.", "second", "Two."]);
    }

    #[test]
    fn the_queue_waits_after_a_failure_and_while_a_plan_waits() {
        let mut h = make_harness(
            vec![planner_says("Back."), planner_says("Next.")],
            false,
            "q4",
        );
        h.tab.chat.later = vec!["next".into()];

        let runner = h.tab.runner.take().unwrap();
        h.tab
            .on_main_turn_done(runner, TurnResult::Failed("no quota".into()));
        assert!(!h.tab.drain_bg(), "the same failure would meet it");
        h.tab.chat.work_failed = false;
        h.tab.chat.waiting_plan = Some(Proposal {
            goal: "goal".into(),
            plan: owner_plan("w1", "task").unwrap(),
        });
        assert!(!h.tab.drain_bg(), "it would change the plan");
        h.tab.chat.waiting_plan = None;
        h.tab.chat.work_failed = true;

        // The owner's own message goes at once; when it ends well, so does the
        // queue.
        let action = h.tab.chat.submit_text("try again", &h.base.config);
        h.tab.handle_action(action).unwrap();
        wait_idle(&mut h.tab);
        assert!(h.tab.chat.later.is_empty());
        assert!(h.tab.chat.lines.iter().any(|line| line.contains("Next.")));
    }

    #[test]
    fn a_stop_drops_the_queue_and_says_how_much() {
        let mut h = make_harness(vec![], false, "q5");
        h.tab.chat.main_busy = Some("run".into());
        h.tab.chat.submit_text("/queue later", &h.base.config);

        h.tab.handle_action(CommandAction::StopMain).unwrap();

        assert!(h.tab.chat.later.is_empty());
        let last = h.tab.chat.lines.last().unwrap();
        assert!(last.contains("1 queued message(s) dropped"), "{last}");
    }

    #[test]
    fn a_stop_drops_the_queued_words_instead_of_sending_them() {
        let mut h = make_harness(vec![], false, "q2");
        h.tab.chat.main_busy = Some("run".into());
        h.tab
            .handle_action(CommandAction::Steer("never mind".into()))
            .unwrap();
        assert_eq!(h.tab.queue.len(), 1);

        h.tab.handle_action(CommandAction::StopMain).unwrap();
        h.tab.chat.main_busy = None;
        assert!(!h.tab.drain_bg(), "nothing was sent after the stop");
        assert!(h.tab.queue.is_empty());
        assert!(h.tab.chat.main_busy.is_none());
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
        // This flow is the manual one: a plan waits for the owner's /go.
        h.tab.config.lead.yolo = false;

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
        wait_for_file(&h.tab.checkout.join("a.txt"));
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
                .any(|l| l.contains("done: branch main"))
        );

        // Render with TestBackend.
        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let bar = crate::chat::render::tab_bar(
            &[crate::chat::render::TabLabel {
                title: "s1".into(),
                working: false,
                spin: 0,
                finished: false,
                asking: false,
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
        term.draw(|f| {
            render::render(&view, f);
        })
        .unwrap();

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
                .any(|l| l.contains("done: branch main"))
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

        // OpenModelPicker opens picker; tests never spawn a live fetch.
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
        assert_eq!(
            classify_event(Event::Paste("hello\r\nworld".into())),
            TerminalEvent::Paste("hello\r\nworld".into())
        );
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
        assert_eq!(
            classify(MouseEventKind::Drag(MouseButton::Left)),
            TerminalEvent::Drag { column: 7, row: 0 }
        );
        assert_eq!(
            classify(MouseEventKind::Up(MouseButton::Left)),
            TerminalEvent::MouseUp
        );
        for kind in [
            MouseEventKind::Down(MouseButton::Right),
            MouseEventKind::ScrollLeft,
            MouseEventKind::Moved,
        ] {
            assert_eq!(classify(kind), TerminalEvent::Ignore);
        }
    }

    #[test]
    fn a_fetched_model_list_reaches_the_open_picker() {
        let mut h = make_harness(vec![], false, "m1");
        assert!(!h.tab.handle_action(CommandAction::OpenModelPicker).unwrap());
        assert!(h.tab.chat.picker.is_some());
        for provider in FETCHED_PROVIDERS {
            assert!(
                h.tab.model_fetches.contains(&provider),
                "{provider:?} was not fetched"
            );
        }

        let models = vec![("deepseek-v4-pro".to_string(), "DeepSeek V4 Pro".to_string())];
        h.tab
            .tx
            .send(BgEvent::Models(
                ProviderId::CodexDeepseek,
                Fetched {
                    models: models.clone(),
                    efforts: ModelEfforts::new(),
                },
            ))
            .unwrap();
        h.tab.drain_bg();

        assert_eq!(
            h.tab.chat.models.get(&ProviderId::CodexDeepseek),
            Some(&models)
        );
    }

    #[test]
    fn a_fetched_codex_effort_reaches_the_open_picker() {
        let mut h = make_harness(vec![], false, "m2");
        assert!(!h.tab.handle_action(CommandAction::OpenModelPicker).unwrap());
        let model = "gpt-6.3-astra";
        let efforts = ModelEfforts::from([(
            model.to_string(),
            onerig_core::catalog::ModelEffort {
                levels: vec![onerig_core::config::Effort::Low],
                default: Some(onerig_core::config::Effort::Low),
            },
        )]);
        h.tab
            .tx
            .send(BgEvent::Models(
                ProviderId::CodexOpenai,
                Fetched {
                    models: vec![(model.to_string(), "GPT-6.3 Astra".to_string())],
                    efforts: efforts.clone(),
                },
            ))
            .unwrap();
        h.tab.drain_bg();
        assert_eq!(h.tab.chat.efforts, efforts);

        let config = h.tab.config.clone();
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let keys = [
            KeyCode::Enter, // planner chain
            KeyCode::Enter, // edit lane -> harness
            KeyCode::Down,  // Codex
            KeyCode::Enter, // provider step
            KeyCode::Enter, // OpenAI model list
            KeyCode::Enter, // effort step
        ];
        for code in keys {
            h.tab
                .chat
                .handle_key(KeyEvent::new(code, KeyModifiers::NONE), &config);
        }

        let view = h.tab.chat.picker.as_ref().unwrap().view();
        assert!(view.title.contains("effort"), "{}", view.title);
        assert_eq!(view.lines[0].text, "default (low)");
    }

    #[test]
    fn saving_a_project_local_config_records_it_as_approved() {
        let mut h = make_harness(vec![], false, "s4");
        let local = onerig_core::project_config::local_path(&h.tab.launch_repo);
        h.tab.config_path = local.clone();
        let mut updated = h.tab.config.clone();
        updated.run.max_attempts = 5;

        h.tab
            .handle_action(CommandAction::SaveConfig(updated, "max_attempts=5".into()))
            .unwrap();

        let bytes = std::fs::read(&local).unwrap();
        assert!(onerig_core::project_config::is_approved(
            &h.tab.data_home,
            &h.tab.launch_repo,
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
        join_turns(&mut h.tab);
        let joined = h.tab.chat.lines.join("\n");
        assert!(
            joined.contains("no lane in roles.lead can lead"),
            "{joined}"
        );
        assert!(joined.contains("alpha answer"), "{joined}");
        assert_eq!(
            h.tab.transcript.first().unwrap().entry,
            TranscriptEntry::Owner {
                text: "hello".into(),
                btw: false,
                remote: false,
            }
        );
        assert_eq!(
            h.tab.transcript.last().unwrap().entry,
            TranscriptEntry::Planner {
                text: "alpha answer".into(),
                plan: None,
                btw: false,
            }
        );

        h.tab
            .handle_action(CommandAction::SendPlanner("again".into()))
            .unwrap();
        join_turns(&mut h.tab);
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
        join_turns(&mut h.tab);

        let joined = h.tab.chat.lines.join("\n");
        assert!(joined.contains("alpha answer"), "{joined}");
        assert!(!h.tab.session.path().join("mcp.json").exists());
        assert_eq!(
            h.tab.transcript.first().unwrap().entry,
            TranscriptEntry::Owner {
                text: "hello".into(),
                btw: false,
                remote: false,
            }
        );
        assert_eq!(
            h.tab.transcript.last().unwrap().entry,
            TranscriptEntry::Planner {
                text: "alpha answer".into(),
                plan: None,
                btw: false,
            }
        );
    }

    #[test]
    fn go_in_lead_mode_leaves_resuming_to_the_lead() {
        let mut lead = make_lead_harness(vec![]);
        lead.tab.handle_action(CommandAction::Go).unwrap();
        let joined = lead.tab.chat.lines.join("\n");
        assert!(
            joined.contains("the lead's tasks are resumed by the lead"),
            "{joined}"
        );

        let mut pipeline = make_harness(vec![], false, "go2");
        pipeline.tab.handle_action(CommandAction::Go).unwrap();
        let joined = pipeline.tab.chat.lines.join("\n");
        assert!(joined.contains("no waiting plan or paused run"), "{joined}");
        assert!(!joined.contains("resumed by the lead"), "{joined}");
    }

    #[test]
    fn a_failed_config_revision_keeps_the_old_config() {
        let mut h = make_harness(vec![], false, "cfg1");
        std::fs::create_dir_all(&h.tab.data_home).unwrap();
        let blocked = h.tab.data_home.join("onerig");
        let _ = std::fs::remove_dir_all(&blocked);
        std::fs::write(&blocked, b"not a folder").unwrap();
        let mut updated = h.tab.config.clone();
        updated.run.max_attempts = 9;

        assert!(!h.tab.apply_new_config(updated, "max_attempts=9"));
        assert!(
            h.tab
                .chat
                .lines
                .last()
                .unwrap()
                .contains("cannot keep a config revision"),
            "{:?}",
            h.tab.chat.lines
        );
        assert_ne!(
            config::load(&h.tab.config_path, true)
                .unwrap()
                .run
                .max_attempts,
            9
        );
    }

    #[test]
    fn an_unwritable_config_path_is_reported() {
        let mut h = make_harness(vec![], false, "cfg2");
        let blocked = h.tab.data_home.join("blocked-config");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::copy(&h.tab.config_path, blocked.join("config.toml")).unwrap();
        // `config::save` writes `config.toml.tmp` first; a directory there
        // makes that write fail without touching the readable configuration.
        std::fs::create_dir_all(blocked.join("config.toml.tmp")).unwrap();
        h.tab.config_path = blocked.join("config.toml");
        let mut updated = h.tab.config.clone();
        updated.run.max_attempts = 9;

        assert!(!h.tab.apply_new_config(updated, "max_attempts=9"));
        assert!(
            h.tab
                .chat
                .lines
                .last()
                .unwrap()
                .contains("cannot save config"),
            "{:?}",
            h.tab.chat.lines
        );
    }

    #[test]
    fn draining_a_host_event_reports_the_change() {
        let mut h = make_lead_harness(vec![json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "ready", "structured": null }
        })]);
        h.tab.start_lead_turn("hello".into());
        h.tab.main_thread.take().unwrap().join().unwrap();
        // Drain the turn's own message first, so only a host event remains.
        h.tab.drain_bg();
        let client = Client::connect(h.tab.session.path()).unwrap();

        let _ = client.call("status", &json!({}), Duration::from_secs(10));

        assert!(h.tab.drain_bg());
        assert!(
            h.tab
                .chat
                .lines
                .iter()
                .any(|line| line.contains("lead → status")),
            "{:?}",
            h.tab.chat.lines
        );
        h.tab.close();
    }

    #[test]
    fn a_btw_turn_without_lanes_clears_the_busy_flag() {
        let mut h = make_harness(vec![], false, "btw1");
        h.tab.config.lanes.get_mut("plan").unwrap().harness = HarnessKind::Hermes;

        h.tab
            .handle_action(CommandAction::Btw("why?".into()))
            .unwrap();

        assert!(!h.tab.chat.side_busy);
        assert!(
            h.tab
                .chat
                .lines
                .last()
                .unwrap()
                .contains("cannot build runner for /btw"),
            "{:?}",
            h.tab.chat.lines
        );
    }
}
