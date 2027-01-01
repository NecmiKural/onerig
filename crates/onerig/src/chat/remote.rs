//! The chat screen's side of remote control (design sections 2.2 to 2.8):
//! starting the Telegram threads, pairing, the target tab, inbound commands
//! and the outbound taps. Everything here is an `impl Screen` block so
//! `tabs.rs` stays the tab bar and the event loop.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use onerig_core::config::WorkMode;
use serde_json::Value;

use super::project_cmd::ProjectCmd;
use super::remote_web::{WebControl, WebStatus, open_lanes_lines};
use super::render::RemoteBadge;
use super::report_cmd::{diff_summary, usage_summary};
use super::sessions::{SessionEntry, SessionResolve, list_recent_sessions, resolve_session_target};
use super::state::RemoteAction;
use super::tabs::Screen;
use super::{Folder, OutboundTap, Tab, config_cmd, folder_name, now_ms};
use crate::remote::pairing::{PairResult, Pairing};
use crate::remote::telegram::{
    RealClock, STATE_POLLING, STATE_RETRYING, UreqBot, run_poller, run_sender,
};
use crate::remote::{
    self, Accepted, BotEvent, Dropped, MAX_CHOICES, Offer, Outbound, PHONE_COMMANDS, RemoteCommand,
    RemoteConfig, RemoteModelCmd, RemoteModelScope, TelegramConfig, TopicEntry, TopicMap,
};

/// What to do when the bot token is missing: onerig reads it only at start.
/// Telegram drops a chat-action typing indicator after about five seconds;
/// the screen re-sends it at this interval while the tab is working.
const TYPING_REFRESH_MS: u64 = 4_000;
const TOKEN_MISSING: &str = "ONERIG_TELEGRAM_TOKEN is not set; onerig reads it only at start, so quit and start onerig with your bot token in it (README: Remote control).";

/// The toast for a tap whose list is no longer the current one.
const OLD_TAP: &str = "that list is old; send the command again";
/// The toast for a tap that arrives during a raw session.
const PAUSED_TAP: &str = "remote control is paused";
/// How long `shutdown` lets the sender empty the queue after an update: at
/// most `SENDER_POLLS` looks, one every `SENDER_POLL` (three seconds in all).
const SENDER_POLLS: u32 = 60;
const SENDER_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RemoteStatus {
    Telegram,
    Retrying,
    Stopped(String),
    Off,
    Unpaired,
}

/// A tab that waits for its topic: the reply thread of the command that
/// opened it, the session of the tab that handled the command, and the
/// answer's subject (design 11.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingTopic {
    reply: Option<i64>,
    origin: String,
    what: String,
    /// The name the topic is created with.
    name: String,
    /// The folder of the tab the topic is for (design projects 5.3).
    repo: PathBuf,
}

/// The screen's side of remote control: the paired configuration, the two
/// channels, and the pairing offers. The threads are kept only so they are
/// not joined at shutdown; they stop on their shared flags by themselves.
pub(super) struct RemoteControl {
    pub(super) config: RemoteConfig,
    path: PathBuf,
    pub(super) status: RemoteStatus,
    pub(super) pairing: Option<Pairing>,
    pub(super) first_name: Option<String>,
    pub(super) ignored: usize,
    #[allow(dead_code)] // tests inject updates through it
    update_tx: Sender<Value>,
    update_rx: Receiver<Value>,
    #[allow(dead_code)] // tests inject states through it
    state_tx: Sender<String>,
    state_rx: Receiver<String>,
    /// Results from the bot threads (getMe, setMySettings, design 11.1).
    event_tx: Sender<BotEvent>,
    event_rx: Receiver<BotEvent>,
    /// Topic mode as the bot last said; `None` until getMe answers.
    pub(super) topics: Option<bool>,
    pub(super) username: Option<String>,
    /// The topic map, or why it could not be read; routing is off on `Err`.
    pub(super) topic_map: Result<TopicMap, String>,
    out_tx: Sender<Outbound>,
    out_rx: Option<Receiver<Outbound>>,
    /// The buttons last sent to the phone, one per reply thread; a tap names
    /// an offer and a choice (design 11.4).
    pub(super) offers: std::collections::BTreeMap<Option<i64>, Offer>,
    /// The tabs waiting for their topic, by session id (design 11.4).
    pub(super) pending_topics: std::collections::BTreeMap<String, PendingTopic>,
    stop: Arc<AtomicBool>,
    /// The sender, kept apart so `shutdown` can wait for what it queued.
    sender: Option<JoinHandle<()>>,
    _threads: Vec<JoinHandle<()>>,
    pub(super) web: Option<WebControl>,
    telegram_started: bool,
}

impl RemoteControl {
    pub(super) fn badge(&self) -> Option<RemoteBadge> {
        if matches!(self.status, RemoteStatus::Off) {
            return None;
        }
        match (self.telegram_live(), self.web_live()) {
            (true, true) => Some(RemoteBadge::TelegramWeb),
            (true, false) if matches!(self.status, RemoteStatus::Retrying) => {
                Some(RemoteBadge::Retrying)
            }
            (true, false) => Some(RemoteBadge::Telegram),
            (false, true) => Some(RemoteBadge::Web),
            (false, false) => None,
        }
    }

    fn telegram_live(&self) -> bool {
        matches!(self.status, RemoteStatus::Telegram | RemoteStatus::Retrying)
    }

    fn telegram_tap(&self) -> Option<(i64, Sender<Outbound>)> {
        if !self.telegram_live() {
            return None;
        }
        self.config
            .telegram
            .as_ref()
            .map(|telegram| (telegram.chat_id, self.out_tx.clone()))
    }

    fn status_text(&self) -> String {
        if matches!(self.status, RemoteStatus::Off) {
            return "off".to_string();
        }
        match (self.telegram_live(), self.web_live()) {
            (true, true) => "telegram+web".to_string(),
            (true, false) if matches!(self.status, RemoteStatus::Retrying) => {
                "retrying".to_string()
            }
            (true, false) => "telegram".to_string(),
            (false, true) => "web".to_string(),
            (false, false) => self.telegram_state_text(),
        }
    }

    fn telegram_state_text(&self) -> String {
        match &self.status {
            RemoteStatus::Telegram => "polling".to_string(),
            RemoteStatus::Retrying => "retrying".to_string(),
            RemoteStatus::Stopped(reason) => format!("stopped: {reason}"),
            RemoteStatus::Off => "off".to_string(),
            RemoteStatus::Unpaired if self.config.telegram.is_some() => "not paired".to_string(),
            RemoteStatus::Unpaired => "not configured".to_string(),
        }
    }

    /// Waits for the sender to send what it queued on quit, for at most three
    /// seconds; a thread still running is left alone, never joined.
    pub(super) fn wait_for_sender(&mut self) {
        if let Some(sender) = self.sender.as_ref() {
            poll_until(|| sender.is_finished(), SENDER_POLLS, SENDER_POLL);
        }
    }
}

/// Looks at `done` at most `polls` times and sleeps `pause` after each look
/// that finds it false. Counting looks, not comparing clock readings, keeps
/// the limit exact.
fn poll_until(done: impl Fn() -> bool, polls: u32, pause: Duration) {
    for _ in 0..polls {
        if done() {
            return;
        }
        std::thread::sleep(pause);
    }
}

/// The topic map beside `remote.toml`, for the paired chat; an empty map when
/// there is no Telegram pairing to key it by (design section 11.2).
fn load_topic_map(path: &Path, config: &RemoteConfig) -> Result<TopicMap, String> {
    match &config.telegram {
        Some(telegram) => remote::load_topics(&remote::topics_path(path), telegram.chat_id),
        None => Ok(TopicMap::default()),
    }
}

/// Where one Telegram message belongs (design section 11.3).
enum TopicRoute {
    /// Topic routing is off: 26c's target tab.
    Target,
    /// Outside topics, as in 26c.
    Outside,
    /// A tab of this folder has the topic's session.
    Tab(usize),
    /// The topic's session is in this folder but no tab holds it; the folder
    /// is the one `open_topic_session` opens it in.
    Closed(i64, String, Folder),
    /// The topic is a session of another folder.
    OtherFolder(PathBuf),
    /// No entry for the thread.
    NotMapped(i64),
}

/// The commands answered in a tab, and not run when the target has a topic.
fn runs_in_tab(command: &RemoteCommand) -> bool {
    matches!(
        command,
        RemoteCommand::Planner(_)
            | RemoteCommand::Lane { .. }
            | RemoteCommand::Btw(_)
            | RemoteCommand::Go(_)
            | RemoteCommand::Stop
            | RemoteCommand::Diff(_)
            | RemoteCommand::Usage
            | RemoteCommand::Queue(_)
            | RemoteCommand::Mute(_)
            | RemoteCommand::Title(_)
    )
}

/// Commands from an unmapped topic that answer globally without opening a
/// session tab.
fn is_unmapped_global(command: &RemoteCommand) -> bool {
    if let RemoteCommand::Project(cmd) = command {
        return !matches!(cmd, ProjectCmd::Open { .. });
    }
    matches!(
        command,
        RemoteCommand::Help
            | RemoteCommand::Status
            | RemoteCommand::Profile(_)
            | RemoteCommand::Mode(_)
            | RemoteCommand::Yolo(_)
            | RemoteCommand::Settings(..)
            | RemoteCommand::Clean { .. }
            | RemoteCommand::Update { .. }
            | RemoteCommand::Pair(_)
            | RemoteCommand::Tab(_)
            | RemoteCommand::Refused(_)
            | RemoteCommand::Resume(None)
    )
}

/// The refusal for a command that would run in a tab that has its own topic.
fn own_topic_line(number: usize, link: Option<String>) -> String {
    match link {
        Some(link) => format!("tab {number} has its own topic: {link}"),
        None => format!("tab {number} has its own topic; write in it"),
    }
}

/// The answer for a tab that has just got a topic of its own (design 11.4).
fn made_topic_line(number: usize, what: &str, link: Option<String>) -> String {
    let mut line = format!("tab {number}: {what} in its own topic");
    if let Some(link) = link {
        line.push_str(": ");
        line.push_str(&link);
    }
    line
}

/// The answer for a tab the bot could not give a topic (design 11.4).
fn no_topic_line(number: usize, what: &str) -> String {
    format!("tab {number}: {what}, without a topic; /tab {number} reaches it outside topics")
}

impl Screen {
    /// Starts Telegram control after the screen is built, never from `new`,
    /// so tests never touch the network.
    pub(super) fn start_remote(&mut self) {
        self.start_remote_with_token(remote::telegram_token());
    }

    fn start_remote_with_token(&mut self, token: Option<String>) {
        let config = match self.read_remote_config() {
            Ok(config) => config,
            Err(err) => {
                self.say(&format!("remote control is off: {err}"));
                return;
            }
        };
        let telegram = config.telegram.is_some();
        let web = config.web.is_some();
        if !telegram && !web {
            return;
        }
        let telegram_token = if telegram { token } else { None };
        if telegram && telegram_token.is_none() {
            let message = if web {
                format!("telegram control is off: {TOKEN_MISSING}")
            } else {
                format!("remote control is off: {TOKEN_MISSING}")
            };
            self.say(&message);
            if !web {
                return;
            }
        }
        self.install_remote(config, telegram_token);
    }

    pub(super) fn read_remote_config(&self) -> anyhow::Result<RemoteConfig> {
        remote::load(&self.base.remote_path)
    }

    fn install_remote(&mut self, config: RemoteConfig, token: Option<String>) {
        let (update_tx, update_rx) = mpsc::channel();
        let (state_tx, state_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::channel();
        let topic_map = load_topic_map(&self.base.remote_path, &config);
        let stop = Arc::new(AtomicBool::new(false));
        let web_config = config.web.clone();
        let status = if config.telegram.is_some() {
            if token.is_some() {
                RemoteStatus::Telegram
            } else {
                RemoteStatus::Stopped(TOKEN_MISSING.to_string())
            }
        } else {
            RemoteStatus::Unpaired
        };
        self.remote = Some(RemoteControl {
            config,
            path: self.base.remote_path.clone(),
            status,
            pairing: None,
            first_name: None,
            ignored: 0,
            update_tx,
            update_rx,
            state_tx,
            state_rx,
            event_tx,
            event_rx,
            topics: None,
            username: None,
            topic_map,
            out_tx,
            out_rx: Some(out_rx),
            offers: std::collections::BTreeMap::new(),
            pending_topics: std::collections::BTreeMap::new(),
            stop,
            sender: None,
            _threads: Vec::new(),
            web: None,
            telegram_started: false,
        });
        self.remote_target = self.active;
        if let Some(web_config) = web_config {
            self.start_web(web_config);
        }
        if let Some(token) = token {
            self.spawn_telegram_threads(token);
        }
        self.refresh_remote_taps();
        self.sync_web_status();
    }

    /// Starts the Telegram poller and sender, once. `/remote pair` may call it
    /// after a screen that began with the web page alone.
    fn spawn_telegram_threads(&mut self, token: String) {
        let halt = self.base.stop.clone();
        let Some(remote) = &mut self.remote else {
            return;
        };
        if remote.telegram_started {
            return;
        }
        let Some(out_rx) = remote.out_rx.take() else {
            return;
        };
        let update_tx = remote.update_tx.clone();
        let state_tx = remote.state_tx.clone();
        let event_tx = remote.event_tx.clone();
        let stop = remote.stop.clone();
        let menu = remote
            .config
            .telegram
            .as_ref()
            .map(|telegram| telegram.chat_id);
        let poller_stop = stop.clone();
        let poller_update = update_tx.clone();
        let poller_state = state_tx.clone();
        let poller_event = event_tx.clone();
        let poller_token = token.clone();
        let poller = std::thread::spawn(move || {
            let mut api = UreqBot::new(poller_token);
            let quit = move || {
                poller_stop.load(Ordering::Relaxed) || halt.quit_flag().load(Ordering::Relaxed)
            };
            run_poller(
                &mut api,
                &RealClock,
                menu.map(|chat_id| (chat_id, PHONE_COMMANDS)),
                &quit,
                &mut |update| {
                    let _ = poller_update.send(update);
                },
                &mut |state| {
                    let _ = poller_state.send(state.to_string());
                },
                &mut |event| {
                    let _ = poller_event.send(event);
                },
            );
        });
        let halt = self.base.stop.clone();
        let sender = std::thread::spawn(move || {
            let mut api = UreqBot::new(token);
            let quit =
                move || stop.load(Ordering::Relaxed) || halt.quit_flag().load(Ordering::Relaxed);
            run_sender(&mut api, &out_rx, &RealClock, &quit, &mut |event| {
                let _ = event_tx.send(event);
            });
        });
        remote._threads.push(poller);
        remote.sender = Some(sender);
        remote.telegram_started = true;
    }

    /// `/remote pair` may start the poller for the first time: before pairing
    /// there is no `[telegram]` table yet, so `run` starts nothing.
    fn ensure_remote_for_pairing(&mut self, index: usize) -> bool {
        let refusal = self
            .remote
            .as_ref()
            .and_then(|remote| match &remote.status {
                RemoteStatus::Off => {
                    Some("remote control is off until onerig restarts".to_string())
                }
                RemoteStatus::Stopped(reason) => Some(format!("remote control stopped: {reason}")),
                _ => None,
            });
        if let Some(text) = refusal {
            self.say_to(index, &text);
            return false;
        }
        if self.remote.is_some() {
            let started = self
                .remote
                .as_ref()
                .is_some_and(|remote| remote.telegram_started);
            if !started {
                match remote::telegram_token() {
                    Some(token) => self.spawn_telegram_threads(token),
                    None if self.remote.as_ref().is_some_and(RemoteControl::web_live) => {
                        self.say_to(index, &format!("telegram control is off: {TOKEN_MISSING}"));
                        return false;
                    }
                    None => {}
                }
            }
            return true;
        }
        let config = match self.read_remote_config() {
            Ok(config) => config,
            Err(err) => {
                self.say_to(index, &format!("remote control is off: {err}"));
                return false;
            }
        };
        let Some(token) = remote::telegram_token() else {
            self.say_to(index, &format!("remote control is off: {TOKEN_MISSING}"));
            return false;
        };
        self.install_remote(config, Some(token));
        true
    }

    pub(super) fn refresh_remote_taps(&mut self) {
        let threads: Vec<Option<i64>> = (0..self.tabs.len())
            .map(|index| self.tab_thread(index))
            .collect();
        let telegram = self.remote.as_ref().and_then(RemoteControl::telegram_tap);
        let web = self.remote.as_ref().and_then(RemoteControl::web_state);
        let target = self.remote_target;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            tab.outbound = if index == target {
                (telegram.is_some() || web.is_some()).then(|| OutboundTap {
                    telegram: telegram.clone(),
                    web: web.clone(),
                    thread: threads[index],
                })
            } else if let Some(thread) = threads[index] {
                telegram.clone().map(|telegram| OutboundTap {
                    telegram: Some(telegram),
                    web: None,
                    thread: Some(thread),
                })
            } else {
                None
            };
        }
    }

    pub(super) fn drain_remote(&mut self) -> bool {
        let mut changed = self.drain_bot_events();
        while let Some(update) = self
            .remote
            .as_ref()
            .and_then(|remote| remote.update_rx.try_recv().ok())
        {
            changed = true;
            self.on_remote_update(update);
        }
        while let Some(state) = self
            .remote
            .as_ref()
            .and_then(|remote| remote.state_rx.try_recv().ok())
        {
            changed = true;
            self.on_remote_state(&state);
        }
        changed |= self.drain_web();
        self.sync_web_status();
        self.tick_progress();
        changed
    }

    /// The screen's part of a lead's question: the tab left `question_offer`
    /// when the host asked, and the screen sends the text with its choices as
    /// buttons on the phone (a tap answers the question with the choice's own
    /// words, the way typing them would), plus the text on the web page.
    pub(super) fn flush_question_offers(&mut self) {
        for index in 0..self.tabs.len() {
            let Some((prompt, choices)) = self.tabs[index].question_offer.take() else {
                continue;
            };
            let Some(outbound) = &self.tabs[index].outbound else {
                continue;
            };
            let thread = outbound.thread;
            let telegram = outbound.telegram.clone();
            let kept: Vec<String> = choices.into_iter().take(MAX_CHOICES).collect();
            let offer = Offer::answer(kept.clone(), now_ms());
            let offer_id = offer.id.clone();
            if let Some(remote) = &mut self.remote {
                remote.offers.insert(thread, offer);
            }
            if let Some((chat_id, tx)) = telegram {
                let _ = tx.send(Outbound::Choices {
                    chat_id,
                    thread,
                    text: prompt.clone(),
                    offer: offer_id,
                    labels: kept,
                    quiet: self.tabs[index].chat.is_muted(now_ms()),
                });
            }
            if let Some(state) = self.remote.as_ref().and_then(RemoteControl::web_state)
                && let Ok(mut state) = state.lock()
            {
                state.push_outbound(&prompt);
            }
        }
    }

    /// Drops a question's buttons once its question is answered or declined
    /// (typed in the terminal too), so a late tap cannot send the choice as a
    /// new message.
    pub(super) fn drop_answered_question_offers(&mut self) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        for tab in &self.tabs {
            if tab.chat.pending_question.is_some() {
                continue;
            }
            let Some(outbound) = &tab.outbound else {
                continue;
            };
            let thread = outbound.thread;
            if remote.offers.get(&thread).is_some_and(Offer::is_answer) {
                remote.offers.remove(&thread);
            }
        }
    }

    /// Keeps each tab's one progress line on the phone in step with what the
    /// tab is doing: sent when it changes (a new minute, a new step), removed
    /// when the tab stops working. A working tab also sends Telegram's typing
    /// indicator again every few seconds, before its five seconds lapse.
    /// Nothing is sent while no remote is live.
    fn tick_progress(&mut self) {
        let now = now_ms();
        for tab in &mut self.tabs {
            let Some(outbound) = &tab.outbound else {
                tab.progress_text = None;
                tab.typing_sent = None;
                continue;
            };
            if tab.chat.main_busy.is_some() || tab.chat.side_busy {
                let due = tab
                    .typing_sent
                    .is_none_or(|sent| now.saturating_sub(sent) >= TYPING_REFRESH_MS);
                if due {
                    outbound.typing();
                    tab.typing_sent = Some(now);
                }
            } else {
                tab.typing_sent = None;
            }
            let text = tab.chat.progress_text();
            if text == tab.progress_text {
                continue;
            }
            outbound.progress(text.as_deref());
            tab.progress_text = text;
        }
    }

    /// Drains the results from the bot threads before the updates, so the
    /// first update after start already sees topic mode (design 11.1).
    fn drain_bot_events(&mut self) -> bool {
        let mut changed = false;
        while let Some(event) = self
            .remote
            .as_ref()
            .and_then(|remote| remote.event_rx.try_recv().ok())
        {
            changed = true;
            self.on_bot_event(event);
        }
        changed
    }

    fn on_bot_event(&mut self, event: BotEvent) {
        match event {
            BotEvent::SendFailed { thread, error } => self.on_send_failed(thread, error),
            BotEvent::Me { topics, username } => self.on_me(topics, username),
            BotEvent::SettingsSaved { topics, ok } => self.on_settings_saved(topics, ok),
            BotEvent::ThreadGone { thread } => {
                onerig_core::debuglog::record(
                    &self.base.data_home,
                    "remote",
                    "thread_gone",
                    serde_json::json!({ "thread": thread }),
                );
                self.on_thread_gone(thread);
            }
            BotEvent::TopicMade { session, thread } => {
                onerig_core::debuglog::record(
                    &self.base.data_home,
                    "remote",
                    "topic_made",
                    serde_json::json!({ "session": session, "thread": thread }),
                );
                self.on_topic_made(&session, thread);
            }
            BotEvent::TopicFailed { session } => {
                onerig_core::debuglog::record(
                    &self.base.data_home,
                    "remote",
                    "topic_failed",
                    serde_json::json!({ "session": session }),
                );
                self.on_topic_failed(&session);
            }
            BotEvent::TopicRenameFailed { thread, name } => {
                self.on_topic_rename_failed(thread, &name)
            }
            BotEvent::PhotoFetched {
                thread,
                caption,
                bytes,
            } => self.on_photo_fetched(thread, caption, bytes),
        }
    }

    fn on_send_failed(&mut self, thread: Option<i64>, error: crate::remote::telegram::ApiError) {
        onerig_core::debuglog::record(
            &self.base.data_home,
            "remote",
            "send_failed",
            serde_json::json!({ "thread": thread, "error": error.to_string() }),
        );
        let index = thread
            .and_then(|id| self.mapped_tab(id)?.1)
            .unwrap_or(self.active);
        self.say_to(
            index,
            &format!("Telegram delivery failed ({error}). Check the reply here."),
        );
    }

    fn on_me(&mut self, topics: bool, username: Option<String>) {
        if let Some(remote) = &mut self.remote {
            remote.topics = Some(topics);
            remote.username = username;
        }
        self.refresh_remote_taps();
    }

    fn on_settings_saved(&mut self, topics: bool, ok: bool) {
        if ok && let Some(remote) = &mut self.remote {
            remote.topics = Some(topics);
        }
        self.refresh_remote_taps();
        let line = match (ok, topics) {
            (true, true) => "remote topics on: each topic in the bot's chat is a session",
            (true, false) => "remote topics off",
            (false, _) => "the bot did not change its topic mode",
        };
        self.say(line);
    }

    /// The topic map entry of `thread` and the open tab it maps to.
    fn mapped_tab(&self, thread: i64) -> Option<(TopicEntry, Option<usize>)> {
        let entry = self
            .remote
            .as_ref()
            .and_then(|remote| remote.topic_map.as_ref().ok())
            .and_then(|map| map.get(thread))?
            .clone();
        let tab = self
            .tabs
            .iter()
            .position(|tab| tab.is(&entry.repo, &entry.session));
        Some((entry, tab))
    }

    /// The owner deleted a topic: unmap it and tell its tab and the chat
    /// outside topics (design 11.5).
    fn on_thread_gone(&mut self, thread: i64) {
        let Some((entry, tab)) = self.mapped_tab(thread) else {
            return;
        };
        self.unmap_topic(thread);
        let Some(index) = tab else {
            return;
        };
        let note = format!(
            "the topic of tab {} was deleted; /resume {} gives it a new one",
            index + 1,
            entry.session
        );
        self.say_to(index, &note);
        self.tell_phone_outside(&note);
    }

    /// A topic rename failed: say it on the open tab that topic maps to, or
    /// outside topics when none is open.
    fn on_topic_rename_failed(&mut self, thread: i64, name: &str) {
        let line = format!("the Telegram topic could not be renamed to \"{name}\"");
        match self.mapped_tab(thread).and_then(|(_, tab)| tab) {
            Some(index) => self.say_to(index, &line),
            None => self.say(&line),
        }
    }

    /// A title the tab got while its topic was being made (`/title`, or the
    /// first owner message) reaches the topic now; a topic made with that
    /// name already is left alone.
    fn name_made_topic(&mut self, index: usize, thread: i64, created: Option<&str>) {
        let Some(title) = self.tabs[index].effective_title() else {
            return;
        };
        self.tabs[index].auto_title_topic = false;
        let name = remote::topic_name(Some(&title), index + 1);
        if created != Some(name.as_str()) {
            self.send_topic_rename(thread, name);
        }
    }

    /// The bot made the pending session's topic: map it and answer (design
    /// 11.4).
    fn on_topic_made(&mut self, session: &str, thread: i64) {
        let link = self.topic_link(thread);
        let repo = self.pending_repo(session);
        let entry = TopicEntry {
            repo: repo.clone(),
            session: session.to_string(),
        };
        self.change_topic(|map| map.insert(thread, entry));
        let created = self
            .remote
            .as_ref()
            .and_then(|remote| remote.pending_topics.get(session))
            .map(|pending| pending.name.clone());
        if let Some(index) = self.tabs.iter().position(|tab| tab.is(&repo, session)) {
            self.name_made_topic(index, thread, created.as_deref());
        }
        self.answer_pending(session, |number, what| {
            made_topic_line(number, what, link.clone())
        });
    }

    /// The folder of the tab waiting for `session`'s topic; the launch folder
    /// when no tab is waiting for it.
    fn pending_repo(&self, session: &str) -> PathBuf {
        self.remote
            .as_ref()
            .and_then(|remote| remote.pending_topics.get(session))
            .map_or_else(
                || self.base.main_repo.clone(),
                |pending| pending.repo.clone(),
            )
    }

    /// The bot could not make the pending session's topic: answer outside
    /// topics (design 11.4).
    fn on_topic_failed(&mut self, session: &str) {
        self.answer_pending(session, no_topic_line);
    }

    /// Answers the tab waiting for `session`, on the tab that took the
    /// command (or the new tab when that one is gone) and on the phone in the
    /// command's reply thread (design 11.4).
    fn answer_pending(&mut self, session: &str, line: impl FnOnce(usize, &str) -> String) {
        let pending = self
            .remote
            .as_mut()
            .and_then(|remote| remote.pending_topics.remove(session));
        let Some(pending) = pending else {
            return;
        };
        let Some(index) = self.tabs.iter().position(|tab| tab.session_id() == session) else {
            return;
        };
        let text = line(index + 1, &pending.what);
        let said_on = self
            .tabs
            .iter()
            .position(|tab| tab.session_id() == pending.origin)
            .unwrap_or(index);
        self.say_to(said_on, &text);
        self.with_reply(pending.reply, |screen| screen.tell_phone(&text));
    }

    /// Answers everything the phone queued during a raw session instead of
    /// running it.
    pub(super) fn decline_queued_remote(&mut self) {
        self.declining_remote = true;
        self.drain_remote();
        self.declining_remote = false;
    }

    fn on_remote_state(&mut self, state: &str) {
        let mut stopped = None;
        let web_live = self.remote.as_ref().is_some_and(RemoteControl::web_live);
        if let Some(remote) = &mut self.remote {
            if matches!(remote.status, RemoteStatus::Off | RemoteStatus::Stopped(_)) {
                return;
            }
            match state {
                STATE_POLLING => {
                    remote.status = if remote.config.telegram.is_some() {
                        RemoteStatus::Telegram
                    } else {
                        RemoteStatus::Unpaired
                    };
                }
                STATE_RETRYING => {
                    remote.status = RemoteStatus::Retrying;
                    remote.offers.clear();
                }
                other => {
                    remote.status = RemoteStatus::Stopped(other.to_string());
                    remote.stop.store(true, Ordering::Relaxed);
                    stopped = Some(if web_live {
                        format!("telegram control stopped: {other}")
                    } else {
                        format!("remote control stopped: {other}")
                    });
                }
            }
        }
        self.refresh_remote_taps();
        if let Some(text) = stopped {
            self.say(&text);
        }
    }

    fn on_remote_update(&mut self, update: Value) {
        let active = self.remote.as_ref().is_some_and(|remote| {
            !matches!(remote.status, RemoteStatus::Off | RemoteStatus::Stopped(_))
        });
        if !active {
            return;
        }
        if self.try_pairing(&update) {
            return;
        }
        let Some(telegram) = self
            .remote
            .as_ref()
            .and_then(|remote| remote.config.telegram.clone())
        else {
            return;
        };
        match remote::accept(&update, &telegram, now_ms()) {
            Ok(accepted) => self.on_accepted(accepted, &telegram.lanes),
            Err(dropped) => self.count_dropped(dropped),
        }
    }

    /// The bot's own topic is not a message to count (design 11.3).
    fn count_dropped(&mut self, dropped: Dropped) {
        if matches!(dropped, Dropped::OwnTopic) {
            return;
        }
        if let Some(remote) = &mut self.remote {
            remote.ignored += 1;
        }
    }

    fn on_accepted(&mut self, accepted: Accepted, lanes: &[String]) {
        match accepted {
            Accepted::Message {
                first_name,
                text,
                thread,
                ..
            } => {
                if let Some(remote) = &mut self.remote {
                    remote.first_name = Some(first_name);
                }
                let command = remote::parse_command(&text, lanes);
                self.handle_telegram(thread, command, &text);
            }
            Accepted::Photo {
                first_name,
                file_id,
                caption,
                thread,
                ..
            } => self.handle_accepted_photo(first_name, file_id, caption, thread),
            Accepted::Tap {
                callback_id,
                data,
                thread,
                ..
            } => self.handle_remote_tap(thread, callback_id, data),
            Accepted::TopicCreated {
                thread, implicit, ..
            } => {
                self.handle_topic_created(thread, implicit);
            }
        }
    }

    /// Queues a photo download unless the message is declined or misrouted.
    fn handle_accepted_photo(
        &mut self,
        first_name: String,
        file_id: String,
        caption: String,
        thread: Option<i64>,
    ) {
        if let Some(remote) = &mut self.remote {
            remote.first_name = Some(first_name);
        }
        if self.tabs.is_empty() {
            return;
        }
        self.ensure_remote_target();
        if self.declining_remote {
            self.with_reply(thread, |screen| {
                screen.tell_phone("not run: onerig was in a raw session")
            });
            return;
        }
        if let Some(refusal) = self.photo_pre_refusal(thread) {
            self.with_reply(thread, |screen| screen.tell_phone(&refusal));
            return;
        }
        if let Some(remote) = &self.remote {
            let _ = remote.out_tx.send(Outbound::DownloadPhoto {
                file_id,
                thread,
                caption,
            });
        }
    }

    /// Refusals that can be decided before downloading the photo bytes.
    fn photo_pre_refusal(&self, thread: Option<i64>) -> Option<String> {
        match self.topic_route(thread) {
            TopicRoute::OtherFolder(repo) => Some(self.other_folder_line(&repo)),
            TopicRoute::Outside => {
                let target = self.remote_target;
                self.tab_thread(target)
                    .map(|target_thread| own_topic_line(target + 1, self.topic_link(target_thread)))
            }
            _ => None,
        }
    }

    /// Saves a downloaded photo into its target tab's attachments and dispatches it.
    fn on_photo_fetched(
        &mut self,
        thread: Option<i64>,
        caption: String,
        bytes: Result<Vec<u8>, crate::remote::telegram::ApiError>,
    ) {
        if self.tabs.is_empty() {
            return;
        }
        if self.declining_remote {
            self.with_reply(thread, |screen| {
                screen.tell_phone("not run: onerig was in a raw session")
            });
            return;
        }
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) => {
                self.with_reply(thread, |screen| {
                    screen.tell_phone(&format!("could not download the image ({error})"))
                });
                return;
            }
        };
        let Some(index) = self.resolve_photo_tab(thread) else {
            return;
        };
        let dir =
            crate::attachments::dir(&self.tabs[index].main_repo, &self.tabs[index].session_id());
        let path = match crate::attachments::save(&dir, &bytes) {
            Ok(path) => path,
            Err(err) => {
                self.with_reply(thread, |screen| {
                    screen.tell_phone(&format!("image was not attached: {err}"))
                });
                return;
            }
        };
        let text = crate::attachments::message(&caption, &[("[image 1]".to_string(), path)]);
        let lanes = self
            .remote
            .as_ref()
            .and_then(|remote| remote.config.telegram.as_ref())
            .map(|telegram| telegram.lanes.clone())
            .unwrap_or_default();
        let command = remote::parse_command(&text, &lanes);
        self.with_reply(thread, |screen| {
            screen.run_remote_command(index, command, &text, false)
        });
    }

    /// Finds or opens the tab that receives a downloaded Telegram photo.
    fn resolve_photo_tab(&mut self, thread: Option<i64>) -> Option<usize> {
        self.ensure_remote_target();
        if let Some(refusal) = self.photo_pre_refusal(thread) {
            self.with_reply(thread, |screen| screen.tell_phone(&refusal));
            return None;
        }
        match self.topic_route(thread) {
            TopicRoute::Target | TopicRoute::Outside => Some(self.remote_target),
            TopicRoute::Tab(index) => Some(index),
            TopicRoute::Closed(t, session, folder) => self.with_reply(thread, |screen| {
                screen.reopen_topic_session(t, &session, folder)
            }),
            TopicRoute::NotMapped(t) => {
                self.with_reply(thread, |screen| screen.open_topic_tab(t, true))
            }
            TopicRoute::OtherFolder(_) => None,
        }
    }

    /// A tap on a button: answered at once, then its typed line runs exactly
    /// as if it had been typed (design sections 4.2 and 4.3).
    fn handle_remote_tap(&mut self, thread: Option<i64>, callback_id: String, data: String) {
        if self.declining_remote {
            self.queue_answer(callback_id, Some(PAUSED_TAP.to_string()));
            return;
        }
        let Some(line) = self.take_offer_line(thread, &data) else {
            self.queue_answer(callback_id, Some(OLD_TAP.to_string()));
            return;
        };
        self.queue_answer(callback_id, None);
        let lanes = self
            .remote
            .as_ref()
            .and_then(|remote| remote.config.telegram.as_ref())
            .map(|telegram| telegram.lanes.clone())
            .unwrap_or_default();
        let command = remote::parse_command(&line, &lanes);
        self.handle_telegram(thread, command, &line);
    }

    /// The typed line of a tap on the offer of its own thread, clearing only
    /// that slot when honoured (design 11.4).
    fn take_offer_line(&mut self, thread: Option<i64>, data: &str) -> Option<String> {
        let remote = self.remote.as_mut()?;
        let offer = remote.offers.get(&thread)?;
        let line = offer.honour(data, now_ms())?;
        remote.offers.remove(&thread);
        Some(line)
    }

    fn queue_answer(&self, callback_id: String, text: Option<String>) {
        if let Some(remote) = &self.remote {
            let _ = remote.out_tx.send(Outbound::Answer { callback_id, text });
        }
    }

    pub(super) fn clear_remote_offer(&mut self) {
        if let Some(remote) = &mut self.remote {
            remote.offers.remove(&None);
        }
    }

    /// True when a pairing offer took the update, whether it paired or not.
    fn try_pairing(&mut self, update: &Value) -> bool {
        if self
            .remote
            .as_ref()
            .is_none_or(|remote| remote.pairing.is_none())
        {
            return false;
        }
        // A message without a pairing code goes through the usual checks, so
        // an already paired owner is still answered while an offer is open.
        let Some(code) = pair_code(update) else {
            return false;
        };
        let result = self
            .remote
            .as_mut()
            .and_then(|remote| remote.pairing.as_mut())
            .map(|pairing| pairing.try_code(&code, update, now_ms()));
        let Some(result) = result else {
            return true;
        };
        match result {
            PairResult::Paired {
                chat_id,
                user_id,
                first_name,
            } => self.finish_pairing(chat_id, user_id, first_name),
            PairResult::Wrong => self.say("remote pairing: wrong code"),
            PairResult::Expired => {
                if let Some(remote) = &mut self.remote {
                    remote.pairing = None;
                }
                self.say("remote pairing code expired; type /remote pair for a new one");
            }
            PairResult::Exhausted => {
                if let Some(remote) = &mut self.remote {
                    remote.pairing = None;
                }
                self.say("remote pairing closed after three wrong codes");
            }
        }
        true
    }

    fn finish_pairing(&mut self, chat_id: i64, user_id: i64, first_name: String) {
        let mut saved = None;
        if let Some(remote) = &mut self.remote {
            let lanes = remote
                .config
                .telegram
                .as_ref()
                .map(|telegram| telegram.lanes.clone())
                .unwrap_or_default();
            remote.config.telegram = Some(TelegramConfig {
                chat_id,
                user_id,
                lanes,
            });
            remote.first_name = Some(first_name.clone());
            remote.pairing = None;
            remote.status = RemoteStatus::Telegram;
            remote.topic_map = Ok(TopicMap::new(chat_id));
            let _ = remote::clear_topics(&remote::topics_path(&remote.path));
            saved = Some(remote::save(&remote.path, &remote.config));
        }
        onerig_core::debuglog::record(
            &self.base.data_home,
            "remote",
            "paired",
            serde_json::json!({ "chat": chat_id, "user": user_id }),
        );
        self.refresh_remote_taps();
        if let Some(remote) = &self.remote {
            let _ = remote.out_tx.send(Outbound::Commands { chat_id });
        }
        match saved {
            Some(Err(err)) => self.say(&format!(
                "remote paired with {first_name}, but cannot write remote.toml: {err}"
            )),
            _ => self.say(&format!("remote paired with {first_name}")),
        }
    }

    pub(super) fn handle_remote_command(&mut self, command: RemoteCommand, raw: &str) {
        if self.tabs.is_empty() {
            return;
        }
        self.ensure_remote_target();
        let index = self.remote_target;
        if self.declining_remote {
            self.remote_record_and_answer(index, raw, "not run: onerig was in a raw session");
            return;
        }
        self.run_remote_command(index, command, raw, false);
    }

    /// Runs `run` with `thread` as the reply thread, restoring the previous
    /// one afterwards (design 11.3).
    pub(super) fn with_reply<T>(
        &mut self,
        thread: Option<i64>,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = self.remote_reply;
        self.remote_reply = thread;
        let result = run(self);
        self.remote_reply = previous;
        result
    }

    /// Routes one message by its topic (design section 11.3).
    fn handle_telegram(&mut self, thread: Option<i64>, command: RemoteCommand, raw: &str) {
        self.with_reply(thread, |screen| screen.route_telegram(thread, command, raw));
    }

    fn route_telegram(&mut self, thread: Option<i64>, command: RemoteCommand, raw: &str) {
        if self.tabs.is_empty() {
            return;
        }
        if self.declining_remote {
            self.handle_remote_command(command, raw);
            return;
        }
        match self.topic_route(thread) {
            TopicRoute::Target => self.handle_remote_command(command, raw),
            TopicRoute::Outside => self.handle_outside_topics(command, raw),
            TopicRoute::Tab(index) => self.handle_in_topic(index, command, raw),
            TopicRoute::Closed(thread, session, folder) => {
                self.open_topic_session(thread, &session, folder, command, raw);
            }
            TopicRoute::OtherFolder(repo) => self.answer_other_folder(&repo),
            TopicRoute::NotMapped(thread) => self.handle_unmapped_topic(thread, command, raw),
        }
    }

    /// A topic nobody mapped: global/control commands answer without opening
    /// a session tab, `/new` and `/resume <id>` claim the topic, and work
    /// commands open and map a tab on demand.
    fn handle_unmapped_topic(&mut self, thread: i64, command: RemoteCommand, raw: &str) {
        if is_unmapped_global(&command) {
            self.run_on_target(command, raw);
            return;
        }
        match command {
            RemoteCommand::Model(cmd) => self.handle_unmapped_model(thread, cmd, raw),
            RemoteCommand::New(title) | RemoteCommand::Title(title @ Some(_)) => {
                let _ = self.open_topic_tab_with_title(thread, true, title.as_deref());
            }
            RemoteCommand::Project(ProjectCmd::Open { name, title }) => {
                self.open_topic_project(thread, &name, title.as_deref());
            }
            RemoteCommand::Title(None)
            | RemoteCommand::Diff(_)
            | RemoteCommand::Usage
            | RemoteCommand::Mute(_) => {
                self.tell_phone("no session in this topic yet; send a message or /title <name>");
            }
            RemoteCommand::Resume(Some(query)) => self.handle_unmapped_resume(thread, &query, raw),
            other => {
                if let Some(index) = self.open_topic_tab(thread, true) {
                    self.handle_in_topic(index, other, raw);
                }
            }
        }
    }

    fn run_on_target(&mut self, command: RemoteCommand, raw: &str) {
        self.ensure_remote_target();
        let target = self.remote_target;
        self.run_remote_command(target, command, raw, false);
    }

    fn handle_unmapped_model(&mut self, thread: i64, cmd: RemoteModelCmd, raw: &str) {
        if matches!(cmd, RemoteModelCmd::Reset) {
            self.tell_phone("no session override outside a session topic");
            return;
        }
        let opens_session = cmd.scope() == Some(RemoteModelScope::Session);
        if opens_session {
            if let Some(index) = self.open_topic_tab(thread, true) {
                self.handle_in_topic(index, RemoteCommand::Model(cmd), raw);
            }
            return;
        }
        self.run_on_target(RemoteCommand::Model(cmd), raw);
    }

    fn handle_unmapped_resume(&mut self, thread: i64, query: &str, raw: &str) {
        let id = match resolve_session_target(
            &self.base.main_repo,
            &self.open_tabs_as_entries(&self.base.main_repo),
            query,
        ) {
            SessionResolve::Exact(id) => id,
            SessionResolve::Ambiguous(matches) => {
                self.ensure_remote_target();
                let choices = self.resume_choices(&matches);
                self.remote_offer(
                    self.remote_target,
                    raw,
                    &format!("multiple sessions match \"{query}\":"),
                    choices,
                );
                return;
            }
            SessionResolve::NotFound => {
                self.tell_phone(&format!("no session matching \"{query}\""));
                return;
            }
        };
        let active = self.active;
        let opened = self.open_session(&id);
        self.active = active;
        let index = match opened {
            Ok(index) => index,
            Err(err) => {
                self.tell_phone(&err);
                return;
            }
        };
        if let Some(other) = self.tab_thread(index) {
            let line = made_topic_line(index + 1, &format!("session {id}"), self.topic_link(other));
            self.tell_phone(&line);
            return;
        }
        self.map_topic(thread, index);
        let title = self.tabs[index].effective_title();
        let name = remote::topic_name(title.as_deref(), index + 1);
        self.send_topic_rename(thread, name);
        if title.is_none() {
            self.tabs[index].auto_title_topic = true;
        }
        let line = format!("tab {}: session {id}", index + 1);
        self.say_to(index, &line);
        self.tell_phone(&line);
    }

    /// The map, only while both the bot and the file say topics are on.
    fn topic_routing(&self) -> Option<&TopicMap> {
        let remote = self.remote.as_ref()?;
        if remote.topics != Some(true) {
            return None;
        }
        remote.topic_map.as_ref().ok()
    }

    fn topic_route(&self, thread: Option<i64>) -> TopicRoute {
        let Some(map) = self.topic_routing() else {
            return TopicRoute::Target;
        };
        let Some(thread) = thread else {
            return TopicRoute::Outside;
        };
        let Some(entry) = map.get(thread) else {
            return TopicRoute::NotMapped(thread);
        };
        if let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.is(&entry.repo, &entry.session))
        {
            return TopicRoute::Tab(index);
        }
        match self.reopenable_folder(&entry.repo) {
            Some(folder) => TopicRoute::Closed(thread, entry.session.clone(), folder),
            None => TopicRoute::OtherFolder(entry.repo.clone()),
        }
    }

    /// The folder a topic of `repo` may reopen its session in: the launch
    /// folder, or a registered project's folder; `None` when neither, or when
    /// the registry cannot be read (design projects 5.3).
    fn reopenable_folder(&self, repo: &Path) -> Option<Folder> {
        if repo == self.base.main_repo {
            return Some(self.base.launch_folder());
        }
        let projects = onerig_core::projects::Projects::load(&self.base.projects_path).ok()?;
        let (name, _) = projects.iter().find(|(_, folder)| *folder == repo)?;
        self.project_folder(&projects, name).ok()
    }

    /// The topic of the tab at `index`, when it has one.
    fn tab_thread(&self, index: usize) -> Option<i64> {
        let map = self.topic_routing()?;
        let tab = self.tabs.get(index)?;
        map.thread_of(&tab.main_repo, &tab.session_id())
    }

    /// Whether answers should stay out of "your messages go to tab N" lines
    /// (design 11.5).
    pub(super) fn topics_in_use(&self) -> bool {
        self.remote
            .as_ref()
            .is_some_and(|remote| match remote.topics {
                Some(on) => on,
                None => remote
                    .topic_map
                    .as_ref()
                    .is_ok_and(|map| self.map_in_use(map)),
            })
    }

    /// Whether `map` has a topic of the launch folder or of an open tab.
    fn map_in_use(&self, map: &TopicMap) -> bool {
        map.has_repo_where(|repo| {
            repo == self.base.main_repo || self.tabs.iter().any(|tab| tab.main_repo == repo)
        })
    }

    /// A message outside topics: still the target tab in 26c, unless that tab
    /// has a topic of its own (design section 11.3).
    fn handle_outside_topics(&mut self, command: RemoteCommand, raw: &str) {
        self.ensure_remote_target();
        let target = self.remote_target;
        if let Some(thread) = self.tab_thread(target)
            && runs_in_tab(&command)
        {
            let line = own_topic_line(target + 1, self.topic_link(thread));
            self.remote_record_and_answer(target, raw, &line);
            return;
        }
        self.run_remote_command(target, command, raw, false);
    }

    fn handle_in_topic(&mut self, index: usize, command: RemoteCommand, raw: &str) {
        if matches!(command, RemoteCommand::Tab(_)) {
            self.remote_record_and_answer(index, raw, "in a topic, the topic is the tab");
            return;
        }
        self.run_remote_command(index, command, raw, true);
    }

    /// A topic of a session no tab holds: open it in the entry's folder, then
    /// handle the message in that tab (design section 11.3).
    fn open_topic_session(
        &mut self,
        thread: i64,
        session: &str,
        folder: Folder,
        command: RemoteCommand,
        raw: &str,
    ) {
        if let Some(index) = self.reopen_topic_session(thread, session, folder) {
            self.handle_in_topic(index, command, raw);
        }
    }

    /// Reopens a closed session for `thread`, unmapping it if its folder is gone.
    fn reopen_topic_session(
        &mut self,
        thread: i64,
        session: &str,
        folder: Folder,
    ) -> Option<usize> {
        let active = self.active;
        let opened = self.open_session_in(folder.clone(), session);
        self.active = active;
        match opened {
            Ok(index) => Some(index),
            Err(err) => {
                if onerig_core::session::SessionDir::open(&folder.repo, session).is_err() {
                    self.unmap_topic(thread);
                }
                self.tell_phone(&err);
                None
            }
        }
    }

    /// A topic nobody mapped, made in Telegram or while onerig was closed.
    fn open_topic_tab(&mut self, thread: i64, rename: bool) -> Option<usize> {
        self.open_topic_tab_with_title(thread, rename, None)
    }

    fn open_topic_tab_with_title(
        &mut self,
        thread: i64,
        rename: bool,
        title: Option<&str>,
    ) -> Option<usize> {
        let active = self.active;
        let opened = self.new_tab_with_title(title);
        self.finish_topic_tab(thread, rename, active, opened)
    }

    /// Opens a tab in `folder` as the topic's session; `/project <name>` names
    /// the project's folder.
    fn open_topic_tab_in(
        &mut self,
        thread: i64,
        rename: bool,
        folder: Folder,
        title: Option<&str>,
    ) -> Option<usize> {
        let active = self.active;
        let opened = self.new_tab_in(folder, title);
        self.finish_topic_tab(thread, rename, active, opened)
    }

    fn finish_topic_tab(
        &mut self,
        thread: i64,
        rename: bool,
        active: usize,
        opened: Result<usize, String>,
    ) -> Option<usize> {
        self.active = active;
        let index = match opened {
            Ok(index) => index,
            Err(err) => {
                self.tell_phone(&err);
                return None;
            }
        };
        self.map_topic(thread, index);
        if rename {
            let effective = self.tabs[index].effective_title();
            let name = remote::topic_name(effective.as_deref(), index + 1);
            self.send_topic_rename(thread, name);
            if effective.is_none() {
                self.tabs[index].auto_title_topic = true;
            }
        }
        let label = self.tabs[index]
            .custom_title
            .as_deref()
            .unwrap_or("new session");
        let line = format!("tab {}: {label}", index + 1);
        self.say_to(index, &line);
        self.tell_phone(&line);
        Some(index)
    }

    pub(super) fn sync_tab_topic_title(&self, index: usize, title: &str) {
        if let Some(thread) = self.tab_thread(index) {
            self.send_topic_rename(thread, remote::topic_name(Some(title), index + 1));
        }
    }

    pub(super) fn maybe_auto_rename_topic(&mut self, index: usize) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        if !tab.auto_title_topic || tab.custom_title.is_some() {
            return;
        }
        let Some(title) = tab.owner_title() else {
            return;
        };
        tab.auto_title_topic = false;
        self.sync_tab_topic_title(index, &title);
    }

    fn send_topic_rename(&self, thread: i64, name: String) {
        if let Some(chat_id) = self.telegram_chat_id()
            && let Some(remote) = &self.remote
        {
            let _ = remote.out_tx.send(Outbound::RenameTopic {
                chat_id,
                thread,
                name,
            });
        }
    }

    fn handle_topic_created(&mut self, thread: i64, implicit: bool) {
        self.with_reply(Some(thread), |screen| {
            screen.open_created_topic(thread, implicit)
        });
    }

    fn open_created_topic(&mut self, thread: i64, implicit: bool) {
        if implicit || self.declining_remote || self.tabs.is_empty() {
            return;
        }
        let Some(map) = self.topic_routing() else {
            return;
        };
        if map.get(thread).is_some() {
            return;
        }
        self.open_topic_tab(thread, false);
    }

    fn telegram_chat_id(&self) -> Option<i64> {
        self.remote
            .as_ref()
            .and_then(|remote| remote.config.telegram.as_ref())
            .map(|telegram| telegram.chat_id)
    }

    fn map_topic(&mut self, thread: i64, index: usize) {
        let entry = TopicEntry {
            repo: self.tabs[index].main_repo.clone(),
            session: self.tabs[index].session_id(),
        };
        self.change_topic(|map| map.insert(thread, entry));
    }

    fn unmap_topic(&mut self, thread: i64) {
        self.change_topic(|map| map.remove(thread));
    }

    /// Changes the map and writes it when the change was real; a map that
    /// could not be read is never written (design section 11.2).
    fn change_topic(&mut self, change: impl FnOnce(&mut TopicMap) -> bool) {
        let saved = {
            let Some(remote) = &mut self.remote else {
                return;
            };
            let Ok(map) = &mut remote.topic_map else {
                return;
            };
            if !change(map) {
                return;
            }
            remote::save_topics(&remote::topics_path(&remote.path), map)
        };
        if let Err(err) = saved {
            self.say(&format!("cannot write remote-topics.json: {err}"));
        }
        self.refresh_remote_taps();
    }

    fn topic_link(&self, thread: i64) -> Option<String> {
        let username = self.remote.as_ref()?.username.as_ref()?;
        Some(format!("https://t.me/{username}/{thread}"))
    }

    fn other_folder_line(&self, repo: &Path) -> String {
        format!(
            "this topic is a session in {}; onerig runs in {}",
            folder_name(repo),
            folder_name(&self.base.main_repo)
        )
    }

    fn answer_other_folder(&mut self, repo: &Path) {
        let line = self.other_folder_line(repo);
        self.tell_phone(&line);
    }

    fn run_remote_command(
        &mut self,
        index: usize,
        command: RemoteCommand,
        raw: &str,
        in_mapped_topic: bool,
    ) {
        if let Some(line) = submitted_line(&command) {
            self.remote_submit(index, raw, &line);
            return;
        }
        self.dispatch_remote_command(index, command, raw, in_mapped_topic);
    }

    fn dispatch_remote_command(
        &mut self,
        index: usize,
        command: RemoteCommand,
        raw: &str,
        in_mapped_topic: bool,
    ) {
        if let Some(answer) = self.remote_answer(index, &command) {
            self.remote_record_and_answer(index, raw, &answer);
            return;
        }
        match command {
            RemoteCommand::Tab(number) => self.handle_remote_tab_command(index, raw, number),
            RemoteCommand::Go(id) => self.handle_remote_go_command(index, raw, id),
            RemoteCommand::Title(title) => self.handle_remote_title(index, raw, title.as_deref()),
            RemoteCommand::Clean { confirm } => {
                self.tabs[index].append_remote_line(raw);
                self.request_clean(index, confirm, true);
            }
            command @ (RemoteCommand::New(_)
            | RemoteCommand::Resume(_)
            | RemoteCommand::Project(_)) => self.dispatch_open_command(index, raw, command),
            command @ (RemoteCommand::Profile(_)
            | RemoteCommand::Mode(_)
            | RemoteCommand::Yolo(_)
            | RemoteCommand::Settings(..)
            | RemoteCommand::Model(_)
            | RemoteCommand::Update { .. }) => {
                self.dispatch_change_command(index, raw, in_mapped_topic, command)
            }
            _ => {}
        }
    }

    /// The commands that open or resume a tab: `/new`, `/resume` and `/project`.
    fn dispatch_open_command(&mut self, index: usize, raw: &str, command: RemoteCommand) {
        match command {
            RemoteCommand::New(title) => self.handle_remote_new(index, raw, title.as_deref()),
            RemoteCommand::Resume(id) => self.handle_remote_resume_command(index, raw, id),
            RemoteCommand::Project(cmd) => self.dispatch_project_command(index, raw, cmd),
            _ => {}
        }
    }

    /// `/project`: listing and opening answer from the registry; adding,
    /// renaming and removing run the screen's own command on the tab.
    fn dispatch_project_command(&mut self, index: usize, raw: &str, cmd: ProjectCmd) {
        match cmd {
            ProjectCmd::List => self.remote_project_offer(index, raw),
            ProjectCmd::Open { name, title } => {
                self.handle_remote_project(index, raw, &name, title.as_deref())
            }
            ProjectCmd::Add { .. } | ProjectCmd::Rename { .. } | ProjectCmd::Remove { .. } => {
                self.remote_submit(index, raw, raw)
            }
        }
    }

    /// The commands that change something and share the same refusals.
    fn dispatch_change_command(
        &mut self,
        index: usize,
        raw: &str,
        in_mapped_topic: bool,
        command: RemoteCommand,
    ) {
        match command {
            RemoteCommand::Profile(name) => self.handle_remote_profile_command(index, raw, name),
            RemoteCommand::Mode(mode) => self.handle_remote_mode_command(index, raw, mode),
            RemoteCommand::Yolo(wanted) => self.handle_remote_yolo_command(index, raw, wanted),
            RemoteCommand::Settings(key, value) => {
                let words = [Some("/settings".to_string()), key, value];
                let line = words.into_iter().flatten().collect::<Vec<_>>().join(" ");
                self.remote_change(index, raw, line)
            }
            RemoteCommand::Model(cmd) => self.handle_remote_model(index, raw, in_mapped_topic, cmd),
            RemoteCommand::Update { now } => self.handle_remote_update_command(index, raw, now),
            _ => {}
        }
    }

    /// The commands that only answer with a text of their own.
    fn remote_answer(&self, index: usize, command: &RemoteCommand) -> Option<String> {
        match command {
            RemoteCommand::Diff(task) => Some(diff_summary(&self.tabs[index], *task)),
            RemoteCommand::Usage => Some(usage_summary(&self.tabs[index].chat)),
            RemoteCommand::Help => Some(remote::help_text()),
            RemoteCommand::Status => Some(self.remote_status_text()),
            RemoteCommand::Refused(reason) => Some(reason.clone()),
            RemoteCommand::Pair(_) => Some("not from remote control".to_string()),
            _ => None,
        }
    }

    fn handle_remote_tab_command(&mut self, index: usize, raw: &str, number: Option<u32>) {
        match number {
            Some(number) => self.handle_remote_tab(index, raw, number),
            None => self.remote_tab_offer(index, raw),
        }
    }

    fn handle_remote_go_command(&mut self, index: usize, raw: &str, id: Option<String>) {
        match id {
            Some(id) => self.handle_remote_go(index, raw, &id),
            None => self.remote_go_offer(index, raw),
        }
    }

    fn handle_remote_tab(&mut self, index: usize, raw: &str, number: u32) {
        let target = usize::try_from(number)
            .ok()
            .and_then(|number| number.checked_sub(1));
        let Some(target) = target.filter(|target| *target < self.tabs.len()) else {
            self.remote_record_and_answer(index, raw, &format!("no tab {number}"));
            return;
        };
        self.remote_open_tab(index, raw, target, &format!("remote target: tab {number}"));
    }

    fn handle_remote_new(&mut self, index: usize, raw: &str, title: Option<&str>) {
        let active = self.active;
        let folder = self.tabs[index].folder();
        let opened = self.new_tab_in(folder, title);
        let what = match &opened {
            Ok(new) => self.tabs[*new]
                .custom_title
                .clone()
                .unwrap_or_else(|| "new session".to_string()),
            Err(_) => "new session".to_string(),
        };
        self.remote_opened(index, raw, active, opened, &what);
    }

    /// The registry read for the phone; a broken file's line is the error.
    fn project_folder_named(&self, name: &str) -> Result<Folder, String> {
        let projects = onerig_core::projects::Projects::load(&self.base.projects_path)
            .map_err(|err| err.to_string())?;
        self.project_folder(&projects, name)
    }

    /// `/project <name> [<title>]`: the phone's `/new` in the project's folder.
    fn handle_remote_project(&mut self, index: usize, raw: &str, name: &str, title: Option<&str>) {
        let folder = match self.project_folder_named(name) {
            Ok(folder) => folder,
            Err(err) => {
                self.remote_record_and_answer(index, raw, &err);
                return;
            }
        };
        let stored = folder.project.clone().unwrap_or_else(|| name.to_string());
        let what = format!("new session in {stored}");
        let active = self.active;
        let opened = self.new_tab_in(folder, title);
        let what = match &opened {
            Ok(new) => self.tabs[*new].custom_title.clone().unwrap_or(what),
            Err(_) => what,
        };
        self.remote_opened(index, raw, active, opened, &what);
    }

    /// `/project <name>` in a topic nobody mapped: makes it the topic's session.
    fn open_topic_project(&mut self, thread: i64, name: &str, title: Option<&str>) {
        match self.project_folder_named(name) {
            Ok(folder) => {
                let _ = self.open_topic_tab_in(thread, true, folder, title);
            }
            Err(err) => self.tell_phone(&err),
        }
    }

    /// A bare `/project`: the screen's list text, and a button per project.
    fn remote_project_offer(&mut self, index: usize, raw: &str) {
        let projects = match onerig_core::projects::Projects::load(&self.base.projects_path) {
            Ok(projects) => projects,
            Err(err) => {
                self.remote_record_and_answer(index, raw, &err.to_string());
                return;
            }
        };
        let text = self.projects_text(&projects, index);
        if projects.is_empty() {
            self.remote_record_and_answer(index, raw, &text);
            return;
        }
        let choices: Vec<(String, String)> = projects
            .iter()
            .map(|(name, _)| (name.to_string(), format!("/project {name}")))
            .collect();
        self.remote_offer(index, raw, &text, choices);
    }

    fn handle_remote_title(&mut self, index: usize, raw: &str, title: Option<&str>) {
        let Some(raw_title) = title else {
            let line = self.tabs[index].title_status_line();
            self.remote_record_and_answer(index, raw, &line);
            return;
        };
        match self.tabs[index].set_custom_title(raw_title) {
            Ok(cleaned) => {
                self.sync_tab_topic_title(index, &cleaned);
                self.remote_record_and_answer(index, raw, &format!("title: {cleaned}"));
            }
            Err(err) => self.remote_record_and_answer(index, raw, &err),
        }
    }

    fn handle_remote_resume_command(&mut self, index: usize, raw: &str, id: Option<String>) {
        match id {
            Some(id) => self.handle_remote_resume(index, raw, &id),
            None => self.remote_resume_offer(index, raw),
        }
    }

    fn handle_remote_resume(&mut self, index: usize, raw: &str, query: &str) {
        let folder = self.tabs[index].folder();
        match resolve_session_target(
            &folder.repo,
            &self.open_tabs_as_entries(&folder.repo),
            query,
        ) {
            SessionResolve::Exact(id) => {
                let active = self.active;
                let opened = self.open_session_in(folder, &id);
                self.remote_opened(index, raw, active, opened, &format!("session {id}"));
            }
            SessionResolve::Ambiguous(matches) => {
                let choices = self.resume_choices(&matches);
                self.remote_offer(
                    index,
                    raw,
                    &format!("multiple sessions match \"{query}\":"),
                    choices,
                );
            }
            SessionResolve::NotFound => {
                self.remote_record_and_answer(
                    index,
                    raw,
                    &format!("no session matching \"{query}\""),
                );
            }
        }
    }

    /// The open tabs of `repo`, for `/resume` to resolve titles against.
    pub(super) fn open_tabs_as_entries(&self, repo: &Path) -> Vec<SessionEntry> {
        self.tabs
            .iter()
            .filter(|tab| tab.main_repo == repo)
            .map(|tab| SessionEntry {
                id: tab.session_id(),
                title: tab.title(),
            })
            .collect()
    }

    fn resume_choices(&self, sessions: &[SessionEntry]) -> Vec<(String, String)> {
        sessions
            .iter()
            .map(|session| {
                let time = onerig_core::store::run_id_ms(&session.id)
                    .map(onerig_core::store::local_time_text)
                    .unwrap_or_else(|| session.id.clone());
                let open = self
                    .tabs
                    .iter()
                    .position(|tab| tab.session_id() == session.id)
                    .map(|at| format!("(tab {}) ", at + 1))
                    .unwrap_or_default();
                (
                    format!("{time} {open}{}", session.title),
                    format!("/resume {}", session.id),
                )
            })
            .collect()
    }

    /// Puts the screen's active tab back and moves the phone to the tab just
    /// opened, or records the error in the old target tab.
    fn remote_opened(
        &mut self,
        index: usize,
        raw: &str,
        active: usize,
        opened: Result<usize, String>,
        what: &str,
    ) {
        match opened {
            Ok(new) => {
                self.active = active;
                if self.topic_routing().is_some() {
                    self.remote_opened_in_topics(index, raw, new, what);
                } else {
                    let answer = format!("tab {}: {what}; your messages go there now", new + 1);
                    self.remote_open_tab(index, raw, new, &answer);
                }
            }
            Err(err) => self.remote_record_and_answer(index, raw, &err),
        }
    }

    /// A tab opened while topics are on: answer in its topic, or ask the bot
    /// for one (design 11.4).
    fn remote_opened_in_topics(&mut self, index: usize, raw: &str, new: usize, what: &str) {
        if let Some(thread) = self.tab_thread(new) {
            let line = made_topic_line(new + 1, what, self.topic_link(thread));
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        let Some(chat_id) = self.telegram_chat_id() else {
            self.remote_record_and_answer(index, raw, &no_topic_line(new + 1, what));
            return;
        };
        self.tabs[index].append_remote_line(raw);
        let session = self.tabs[new].session_id();
        let title = self.tabs[new].effective_title();
        let name = remote::topic_name(title.as_deref(), new + 1);
        let pending = PendingTopic {
            reply: self.remote_reply,
            origin: self.tabs[index].session_id(),
            what: what.to_string(),
            name: name.clone(),
            repo: self.tabs[new].main_repo.clone(),
        };
        if title.is_none() {
            self.tabs[new].auto_title_topic = true;
        }
        if let Some(remote) = &mut self.remote {
            remote.pending_topics.insert(session.clone(), pending);
            let _ = remote.out_tx.send(Outbound::CreateTopic {
                chat_id,
                name,
                session,
            });
        }
    }

    /// A bare `/resume`: a button for each of the newest saved sessions, of the
    /// tab's own folder (a project tab names it on the first line).
    fn remote_resume_offer(&mut self, index: usize, raw: &str) {
        let repo = self.tabs[index].main_repo.clone();
        let sessions = list_recent_sessions(&repo, 10);
        if sessions.is_empty() {
            self.remote_record_and_answer(index, raw, "no earlier sessions");
            return;
        }
        let text = self.resume_offer_text(index);
        let choices = self.resume_choices(&sessions);
        self.remote_offer(index, raw, &text, choices);
    }

    /// The first lines of a `/resume` offer; a project tab names its folder.
    fn resume_offer_text(&self, index: usize) -> String {
        if self.tabs[index].main_repo == self.base.main_repo {
            return "open which session?".to_string();
        }
        format!(
            "sessions in {}:\nopen which session?",
            self.tabs[index].project_label()
        )
    }

    /// Why the phone may not change the configuration of tab `index` now, if
    /// it may not.
    pub(super) fn remote_change_refusal(&self, index: usize) -> Option<String> {
        if let Some(line) = self.busy_line(index) {
            return Some(line);
        }
        if self
            .tabs
            .get(index)
            .is_some_and(|tab| tab.chat.picker.is_some())
        {
            return Some("the model picker is open on the screen".to_string());
        }
        None
    }

    fn handle_remote_profile_command(&mut self, index: usize, raw: &str, name: Option<String>) {
        match name {
            Some(name) => self.handle_remote_profile(index, raw, &name),
            None => self.remote_profile_offer(index, raw),
        }
    }

    fn handle_remote_profile(&mut self, index: usize, raw: &str, name: &str) {
        self.remote_change(index, raw, format!("/profile {name}"));
    }

    /// A bare `/profile`: a button for each saved profile, the current one marked.
    fn remote_profile_offer(&mut self, index: usize, raw: &str) {
        let config = self.base.config.clone();
        if config.profiles.is_empty() {
            self.remote_record_and_answer(
                index,
                raw,
                "no saved profiles; save one on the screen with /profile save <name>",
            );
            return;
        }
        let choices: Vec<(String, String)> = config
            .profiles
            .iter()
            .map(|(name, profile)| {
                let marker = if config_cmd::profile_is_active(profile, &config) {
                    " *"
                } else {
                    ""
                };
                (format!("{name}{marker}"), format!("/profile {name}"))
            })
            .collect();
        self.remote_offer(
            index,
            raw,
            "switch to which profile? (* is the current one)",
            choices,
        );
    }

    fn handle_remote_mode_command(&mut self, index: usize, raw: &str, mode: Option<WorkMode>) {
        match mode {
            Some(mode) => self.handle_remote_mode(index, raw, mode),
            None => self.remote_mode_offer(index, raw),
        }
    }

    fn handle_remote_mode(&mut self, index: usize, raw: &str, mode: WorkMode) {
        self.remote_change(index, raw, format!("/mode {}", mode.name()));
    }

    /// A bare `/mode`: one button per mode, the current one marked.
    fn remote_mode_offer(&mut self, index: usize, raw: &str) {
        let current = self.base.config.run.mode;
        let text = format!("{}\nswitch to:", config_cmd::mode_text(&self.tabs[index]));
        let choices: Vec<(String, String)> = [WorkMode::Lead, WorkMode::Pipeline]
            .into_iter()
            .map(|mode| {
                let marker = if mode == current { " *" } else { "" };
                (
                    format!("{}{marker}", mode.name()),
                    format!("/mode {}", mode.name()),
                )
            })
            .collect();
        self.remote_offer(index, raw, &text, choices);
    }

    /// `/yolo`: show or switch whether the lead may run any command.
    fn handle_remote_yolo_command(&mut self, index: usize, raw: &str, wanted: Option<bool>) {
        match wanted {
            Some(wanted) => self.handle_remote_yolo(index, raw, wanted),
            None => self.remote_yolo_offer(index, raw),
        }
    }

    fn handle_remote_yolo(&mut self, index: usize, raw: &str, wanted: bool) {
        let word = if wanted { "on" } else { "off" };
        self.remote_change(index, raw, format!("/yolo {word}"));
    }

    /// Submits the line a phone command stands for, after the tab's refusals.
    fn remote_change(&mut self, index: usize, raw: &str, line: String) {
        if let Some(line) = self.remote_change_refusal(index) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        self.remote_submit(index, raw, &line);
    }

    /// A bare `/yolo`: two buttons, the current one marked.
    fn remote_yolo_offer(&mut self, index: usize, raw: &str) {
        let current = self.base.config.lead.yolo;
        let text = format!("{}\nswitch to:", config_cmd::yolo_text(&self.tabs[index]));
        let choices: Vec<(String, String)> = [true, false]
            .into_iter()
            .map(|wanted| {
                let word = if wanted { "on" } else { "off" };
                let marker = if wanted == current { " *" } else { "" };
                (format!("{word}{marker}"), format!("/yolo {word}"))
            })
            .collect();
        self.remote_offer(index, raw, &text, choices);
    }

    /// `/update`: answers what the update check knows, with one button.
    fn remote_update_offer(&mut self, index: usize, raw: &str) {
        let current = env!("CARGO_PKG_VERSION");
        let text = match &self.update_note {
            Some(latest) if crate::update::is_newer(current, latest) => {
                format!("onerig {current}; {latest} is out")
            }
            _ => format!("onerig {current}; no newer version known"),
        };
        self.remote_offer(
            index,
            raw,
            &text,
            vec![("update now".to_string(), "/update now".to_string())],
        );
    }

    fn handle_remote_update_command(&mut self, index: usize, raw: &str, now: bool) {
        if !now {
            self.remote_update_offer(index, raw);
            return;
        }
        if let Some(line) = self.remote_change_refusal(index) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        if self.request_update(index, true) {
            self.tell_phone(&updating_line());
            self.quit_pending = true;
        } else {
            self.send_pushed(index, before);
        }
    }

    /// Records the raw line on the old target tab and moves the phone to
    /// `new`, leaving the screen's active tab where it was.
    fn remote_open_tab(&mut self, index: usize, raw: &str, new: usize, answer: &str) {
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        self.remote_target = new;
        self.refresh_remote_taps();
        self.sync_web_status();
        self.say_to(index, answer);
        self.send_pushed(index, before);
    }

    fn handle_remote_go(&mut self, index: usize, raw: &str, id: &str) {
        let waiting = self.tabs[index].chat.waiting_plan.is_some()
            && self.tabs[index].chat.waiting_plan_id.as_deref() == Some(id);
        if !waiting {
            self.remote_record_and_answer(index, raw, "that plan is no longer the one waiting");
            return;
        }
        self.remote_submit(index, raw, "/go");
    }

    /// A bare `/go`: a button for the plan waiting in the target tab, or a
    /// plain answer when there is none.
    fn remote_go_offer(&mut self, index: usize, raw: &str) {
        let number = index + 1;
        let id = self.tabs[index].chat.waiting_plan_id.clone();
        let waiting = self.tabs[index].chat.waiting_plan.is_some();
        match id {
            Some(id) if waiting => self.remote_offer(
                index,
                raw,
                &format!("plan {id} is waiting in tab {number}"),
                vec![(format!("approve plan {id}"), format!("/go {id}"))],
            ),
            _ => self.remote_record_and_answer(
                index,
                raw,
                &format!("no plan is waiting in tab {number}"),
            ),
        }
    }

    /// A bare `/tab`: a button for each tab, the target marked.
    fn remote_tab_offer(&mut self, index: usize, raw: &str) {
        let target = self.remote_target;
        let choices: Vec<(String, String)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(position, tab)| {
                let marker = if position == target { " *" } else { "" };
                (
                    format!("{}. {}{marker}", position + 1, tab.session_id()),
                    format!("/tab {}", position + 1),
                )
            })
            .collect();
        self.remote_offer(
            index,
            raw,
            "send the next messages to which tab? (* is the target now)",
            choices,
        );
    }

    /// Records the remote line, shows the text in the tab, makes the offer and
    /// sends it: buttons on the phone, the numbered typed forms on the page.
    pub(super) fn remote_offer(
        &mut self,
        index: usize,
        raw: &str,
        text: &str,
        choices: Vec<(String, String)>,
    ) {
        self.tabs[index].append_remote_line(raw);
        self.send_remote_offer(index, text, choices);
    }

    /// Shows the text in the tab, makes the offer and sends it without
    /// appending a new remote command line.
    pub(super) fn send_remote_offer(
        &mut self,
        index: usize,
        text: &str,
        choices: Vec<(String, String)>,
    ) {
        let (kept, rest) = choices.split_at(MAX_CHOICES.min(choices.len()));
        let page = format!("{text}{}", choice_lines(&choices));
        let text = format!("{text}{}", choice_lines(rest));
        let lines: Vec<String> = kept.iter().map(|(_, line)| line.clone()).collect();
        let labels: Vec<String> = kept.iter().map(|(label, _)| label.clone()).collect();
        let offer = Offer::new(lines, now_ms());
        let offer_id = offer.id.clone();
        let thread = self.remote_reply;
        if let Some(remote) = &mut self.remote {
            remote.offers.insert(thread, offer);
        }
        self.say_to(index, &text);
        if let Some((chat_id, tx)) = self.remote.as_ref().and_then(RemoteControl::telegram_tap) {
            let _ = tx.send(Outbound::Choices {
                chat_id,
                thread,
                text: text.clone(),
                offer: offer_id,
                labels,
                quiet: false,
            });
        }
        if let Some(state) = self.remote.as_ref().and_then(RemoteControl::web_state)
            && let Ok(mut state) = state.lock()
        {
            state.push_outbound(&page);
        }
    }

    fn remote_submit(&mut self, index: usize, raw: &str, line: &str) {
        self.tabs[index].append_remote_line(raw);
        self.maybe_auto_rename_topic(index);
        let before = self.tabs[index].chat.push_count;
        let action = {
            let tab = &mut self.tabs[index];
            let config = tab.config.clone();
            tab.chat.submit_text(line, &config)
        };
        let new_turn = matches!(
            action,
            super::state::CommandAction::SendPlanner(_) | super::state::CommandAction::Steer(_)
        );
        if index < self.tabs.len() {
            self.tabs[index].owner_recorded = true;
            let _ = self.handle_action_on(index, action);
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.owner_recorded = false;
                if new_turn && tab.chat.main_busy.is_some() {
                    self.tell_phone_as(self.remote_reply, "Working on it.", true);
                }
            }
        }
        self.send_pushed(index, before);
    }

    pub(super) fn remote_record_and_answer(&mut self, index: usize, raw: &str, answer: &str) {
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        self.say_to(index, answer);
        self.send_pushed(index, before);
    }

    /// Sends the lines a remote command pushed on its target tab. The remote
    /// line itself was recorded before the marker, so the phone does not get
    /// its own message echoed back.
    pub(super) fn send_pushed(&mut self, index: usize, before: u64) {
        let text = {
            let tab = &self.tabs[index];
            let added = usize::try_from(tab.chat.push_count.saturating_sub(before)).unwrap_or(0);
            if added == 0 {
                return;
            }
            let start = tab.chat.lines.len().saturating_sub(added);
            tab.chat.lines[start..]
                .iter()
                .map(|line| line.strip_prefix("onerig  ").unwrap_or(line))
                .collect::<Vec<_>>()
                .join("\n")
        };
        self.tell_phone(&text);
    }

    pub(super) fn tell_phone(&self, text: &str) {
        self.tell_phone_as(self.remote_reply, text, false);
    }

    /// The phone line that always goes outside topics (design 11.5).
    fn tell_phone_outside(&self, text: &str) {
        self.tell_phone_as(None, text, false);
    }

    /// `quiet`: the phone shows the text without a sound.
    fn tell_phone_as(&self, thread: Option<i64>, text: &str, quiet: bool) {
        if text.is_empty() {
            return;
        }
        let Some(remote) = &self.remote else {
            return;
        };
        if let Some((chat_id, tx)) = remote.telegram_tap() {
            let _ = tx.send(Outbound::Text {
                chat_id,
                thread,
                text: text.to_string(),
                quiet,
            });
        }
        if let Some(state) = remote.web_state()
            && let Ok(mut state) = state.lock()
        {
            state.push_outbound(text);
        }
    }

    fn remote_status_text(&self) -> String {
        let mut lines = self.remote_status_header();
        lines.extend(self.topic_status_lines());
        lines.push("tabs:".to_string());
        for (index, tab) in self.tabs.iter().enumerate() {
            lines.push(self.status_tab_line(index, tab));
        }
        lines.join("\n")
    }

    /// One `/status` tab line: a project tab's line starts with the project
    /// name, as the tab bar does (design projects 5.4).
    fn status_tab_line(&self, index: usize, tab: &Tab) -> String {
        let marker = if index == self.remote_target {
            " *"
        } else {
            ""
        };
        let number = index + 1;
        let status = tab_remote_status(tab);
        if tab.main_repo == self.base.main_repo {
            format!("  {number}. {}{marker}  {status}", tab.session_id())
        } else {
            format!(
                "  {number}. {}·{}{marker}  {status}",
                tab.project_label(),
                tab.session_id()
            )
        }
    }

    /// The topic mode and a broken map, right after the status header.
    fn topic_status_lines(&self) -> Vec<String> {
        let Some(remote) = &self.remote else {
            return Vec::new();
        };
        if remote.config.telegram.is_none() {
            return Vec::new();
        }
        let mut lines = vec![match remote.topics {
            Some(true) => "topics: on".to_string(),
            Some(false) => "topics: off".to_string(),
            None => "topics: unknown: getMe has not answered yet".to_string(),
        }];
        if let Err(reason) = &remote.topic_map {
            lines.push(format!("topic routing is off: {reason}"));
        }
        lines
    }

    fn remote_status_header(&self) -> Vec<String> {
        match &self.remote {
            Some(remote) => {
                let mut lines = vec![format!("remote: {}", remote.status_text())];
                if let Some(first_name) = &remote.first_name {
                    lines.push(format!("remote paired: {first_name}"));
                }
                if remote.config.telegram.is_some() {
                    lines.push(format!("telegram: {}", remote.telegram_state_text()));
                }
                lines.extend(self.web_status_lines());
                lines.extend(open_lanes_lines(&remote.config));
                lines.push(format!("remote target: tab {}", self.remote_target + 1));
                lines.push(format!("remote: {} messages ignored", remote.ignored));
                lines
            }
            None => {
                let config = self.read_remote_config().ok();
                let configured = config
                    .as_ref()
                    .is_some_and(|config| config.telegram.is_some() || config.web.is_some());
                let telegram = config
                    .as_ref()
                    .is_some_and(|config| config.telegram.is_some());
                let state = if configured && telegram && remote::telegram_token().is_none() {
                    format!("remote control is off: {TOKEN_MISSING}")
                } else if configured {
                    "remote control is off".to_string()
                } else {
                    "remote control is not configured".to_string()
                };
                vec![state]
            }
        }
    }

    pub(super) fn handle_remote_action_on(&mut self, index: usize, action: RemoteAction) {
        match action {
            RemoteAction::Status => {
                let text = self.remote_status_text();
                self.say_to(index, &text);
            }
            RemoteAction::Off => self.remote_off(index),
            RemoteAction::Pair => self.remote_pair(index),
            RemoteAction::PairWeb => self.remote_pair_web(index),
            RemoteAction::Unpair => self.remote_unpair(index),
            RemoteAction::UnpairWeb => self.remote_unpair_web(index),
            RemoteAction::Topics(on) => self.remote_topics(index, on),
            setting => self.write_remote_setting(index, setting),
        }
    }

    /// The actions that write `remote.toml`.
    fn write_remote_setting(&mut self, index: usize, action: RemoteAction) {
        match action {
            RemoteAction::Web { listen, host_names } => {
                self.remote_web_on(index, listen, host_names);
            }
            RemoteAction::WebOff => self.remote_web_off(index),
            RemoteAction::Lanes(lanes) => self.remote_lanes(index, lanes),
            _ => {}
        }
    }

    /// `/remote topics on|off`: the screen never calls the API, so the sender
    /// asks the bot and `SettingsSaved` reports back (design 11.1).
    fn remote_topics(&mut self, index: usize, on: bool) {
        let live = self
            .remote
            .as_ref()
            .is_some_and(RemoteControl::telegram_live);
        if !live {
            self.say_to(index, "telegram control is not running");
            return;
        }
        if !on {
            if let Some(remote) = &mut self.remote {
                remote.topics = Some(false);
            }
            self.refresh_remote_taps();
        }
        if let Some(remote) = &self.remote {
            let _ = remote.out_tx.send(Outbound::Settings { topics: on });
        }
        let line = if on {
            "remote topics: asking the bot to turn them on"
        } else {
            "remote topics off; asking the bot to turn them off"
        };
        self.say_to(index, line);
    }

    fn remote_off(&mut self, index: usize) {
        let Some(remote) = &mut self.remote else {
            self.say_to(index, "remote control is not running");
            return;
        };
        remote.stop.store(true, Ordering::Relaxed);
        if let Some(web) = &mut remote.web {
            web.stop.store(true, Ordering::Relaxed);
            web.status = WebStatus::Off;
        }
        remote.status = RemoteStatus::Off;
        remote.pairing = None;
        self.refresh_remote_taps();
        self.say_to(index, "remote control off until onerig restarts");
    }

    fn remote_pair(&mut self, index: usize) {
        if !self.ensure_remote_for_pairing(index) {
            return;
        }
        let code = match &mut self.remote {
            Some(remote) => {
                let pairing = Pairing::offer(now_ms());
                let code = pairing.code().to_string();
                remote.pairing = Some(pairing);
                code
            }
            None => return,
        };
        self.say_to(
            index,
            &format!("remote pairing code: {code} (valid for 5 minutes)"),
        );
    }

    fn remote_unpair(&mut self, index: usize) {
        let mut config = match self.read_remote_config() {
            Ok(config) => config,
            Err(err) => {
                self.say_to(index, &format!("cannot read remote.toml: {err}"));
                return;
            }
        };
        let was_paired = config.telegram.is_some();
        config.telegram = None;
        let saved = remote::save(&self.base.remote_path, &config);
        if let Some(remote) = &mut self.remote {
            let stopped = matches!(remote.status, RemoteStatus::Off | RemoteStatus::Stopped(_));
            remote.config = config;
            remote.first_name = None;
            remote.pairing = None;
            remote.topic_map = Ok(TopicMap::default());
            if !stopped {
                remote.status = RemoteStatus::Unpaired;
            }
        }
        let _ = remote::clear_topics(&remote::topics_path(&self.base.remote_path));
        self.refresh_remote_taps();
        match saved {
            Err(err) => self.say_to(index, &format!("cannot write remote.toml: {err}")),
            Ok(()) if was_paired => self.say_to(index, "remote unpaired"),
            Ok(()) => self.say_to(index, "remote control is not paired"),
        }
    }

    fn ensure_remote_target(&mut self) {
        if self.tabs.is_empty() || self.remote_target < self.tabs.len() {
            return;
        }
        self.remote_target = self.active.min(self.tabs.len() - 1);
        self.refresh_remote_taps();
        self.sync_web_status();
        self.tell_phone(&format!(
            "remote target closed; now tab {}",
            self.remote_target + 1
        ));
    }

    pub(super) fn say_to(&mut self, index: usize, text: &str) {
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.chat.push_system(text);
        }
    }

    #[cfg(test)]
    pub(super) fn install_test_remote(
        &mut self,
        config: RemoteConfig,
        path: PathBuf,
    ) -> Receiver<Outbound> {
        let (update_tx, update_rx) = mpsc::channel();
        let (state_tx, state_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::channel();
        let topic_map = load_topic_map(&path, &config);
        let status = if config.telegram.is_some() {
            RemoteStatus::Telegram
        } else {
            RemoteStatus::Unpaired
        };
        self.remote = Some(RemoteControl {
            config,
            path,
            status,
            pairing: None,
            first_name: None,
            ignored: 0,
            update_tx,
            update_rx,
            state_tx,
            state_rx,
            event_tx,
            event_rx,
            topics: None,
            username: None,
            topic_map,
            out_tx,
            out_rx: None,
            offers: std::collections::BTreeMap::new(),
            pending_topics: std::collections::BTreeMap::new(),
            stop: Arc::new(AtomicBool::new(false)),
            sender: None,
            _threads: Vec::new(),
            web: None,
            telegram_started: false,
        });
        self.remote_target = self.active;
        self.refresh_remote_taps();
        out_rx
    }

    #[cfg(test)]
    fn inject<T>(&self, sender: Option<&Sender<T>>, value: T) {
        if let Some(sender) = sender {
            let _ = sender.send(value);
        }
    }

    #[cfg(test)]
    pub(super) fn inject_remote_update(&self, update: Value) {
        let sender = self.remote.as_ref().map(|remote| &remote.update_tx);
        self.inject(sender, update);
    }

    #[cfg(test)]
    pub(super) fn inject_remote_state(&self, state: &str) {
        self.inject(
            self.remote.as_ref().map(|remote| &remote.state_tx),
            state.to_string(),
        );
    }

    #[cfg(test)]
    pub(super) fn inject_bot_event(&self, event: BotEvent) {
        self.inject(self.remote.as_ref().map(|remote| &remote.event_tx), event);
    }

    #[cfg(test)]
    pub(super) fn remote_pairing_code(&self) -> Option<String> {
        self.remote
            .as_ref()
            .and_then(|remote| remote.pairing.as_ref())
            .map(|pairing| pairing.code().to_string())
    }

    pub(super) fn remote_badge(&self) -> Option<RemoteBadge> {
        self.remote.as_ref().and_then(RemoteControl::badge)
    }

    pub(super) fn stop_remote(&self) {
        if let Some(remote) = &self.remote {
            remote.stop.store(true, Ordering::Relaxed);
            if let Some(web) = &remote.web {
                web.stop.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Keeps the target valid after `close_tab` removed `index`.
    pub(super) fn remote_after_close(&mut self, index: usize, was_target: bool) {
        if was_target {
            self.remote_target = self.active;
            self.refresh_remote_taps();
            self.sync_web_status();
            self.tell_phone(&format!(
                "remote target closed; now tab {}",
                self.remote_target + 1
            ));
        } else if index < self.remote_target {
            self.remote_target -= 1;
        }
    }
}

/// One `\n<label>: <typed line>` line per choice, for the text and the page.
fn choice_lines(choices: &[(String, String)]) -> String {
    choices
        .iter()
        .map(|(label, line)| format!("\n{label}: {line}"))
        .collect()
}

/// The line the phone gets when an update closes the screen, shared by the
/// phone's `/update now` and the screen's own `/update`.
pub(super) fn updating_line() -> String {
    format!(
        "updating onerig {}; back in about a minute",
        env!("CARGO_PKG_VERSION")
    )
}

/// The line a submitted command would have typed, if it is one of them.
fn submitted_line(command: &RemoteCommand) -> Option<String> {
    match command {
        RemoteCommand::Stop => Some("/stop".to_string()),
        RemoteCommand::Btw(question) => Some(format!("/btw {question}")),
        RemoteCommand::Queue(rest) => Some(format!("/queue {rest}")),
        RemoteCommand::Mute(rest) => Some(format!("/mute {rest}")),
        RemoteCommand::Lane { lane, task } => Some(format!("@{lane} {task}")),
        RemoteCommand::Planner(text) => Some(text.clone()),
        RemoteCommand::Help
        | RemoteCommand::Status
        | RemoteCommand::Diff(_)
        | RemoteCommand::Usage
        | RemoteCommand::New(_)
        | RemoteCommand::Resume(_)
        | RemoteCommand::Title(_)
        | RemoteCommand::Tab(_)
        | RemoteCommand::Go(_)
        | RemoteCommand::Model(_)
        | RemoteCommand::Profile(_)
        | RemoteCommand::Project(_)
        | RemoteCommand::Mode(_)
        | RemoteCommand::Yolo(_)
        | RemoteCommand::Settings(..)
        | RemoteCommand::Clean { .. }
        | RemoteCommand::Update { .. }
        | RemoteCommand::Pair(_)
        | RemoteCommand::Refused(_) => None,
    }
}

fn pair_code(update: &Value) -> Option<String> {
    let text = update.get("message")?.get("text")?.as_str()?;
    let rest = text.trim().strip_prefix("/pair")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let code = rest.trim();
    if code.is_empty() || code.contains(char::is_whitespace) {
        return None;
    }
    Some(code.to_string())
}

pub(super) fn tab_remote_status(tab: &Tab) -> String {
    let busy = tab
        .chat
        .main_busy
        .clone()
        .or_else(|| tab.chat.side_busy.then(|| "btw".to_string()))
        .unwrap_or_else(|| "idle".to_string());
    let mut parts = vec![busy];
    if let Some(id) = &tab.chat.waiting_plan_id {
        parts.push(format!("plan {id} waiting"));
    }
    if let Some(run) = &tab.chat.active_run {
        let id = run
            .run_id
            .as_ref()
            .map(|id| format!(" {id}"))
            .unwrap_or_default();
        let phase = run.phase.clone().unwrap_or_else(|| "run".to_string());
        parts.push(format!("run{id} {phase}"));
    }
    if !tab.chat.later.is_empty() {
        parts.push(format!("{} queued", tab.chat.later.len()));
    }
    if tab.chat.is_muted(now_ms()) {
        parts.push("muted".to_string());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::state::CommandAction;
    use crate::chat::tabs::CloseOutcome;
    use crate::chat::test_support::{fixture, git_repo};
    use onerig_core::plan::{Plan, VerdictKind};
    use onerig_core::runner::HarnessEvent;
    use onerig_core::session::{SessionDir, TranscriptEntry, TranscriptRecord};
    use onerig_core::store::{LogEntry, LogRecord, PauseReason, StateEvent};
    use onerig_core::turn::Proposal;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn open(case: &crate::chat::test_support::Fixture, ids: &[&str]) -> Vec<Tab> {
        ids.iter()
            .map(|id| {
                let session = SessionDir::create(&case.base.main_repo, id).unwrap();
                Tab::new(&case.base, session, false).unwrap()
            })
            .collect()
    }

    /// One owner line in a session the fixture already made.
    fn write_entry(case: &crate::chat::test_support::Fixture, id: &str, title: &str) {
        let session = SessionDir::open(&case.base.main_repo, id).unwrap();
        session
            .append(&TranscriptRecord {
                ts: 1,
                entry: TranscriptEntry::Owner {
                    text: title.to_string(),
                    btw: false,
                    remote: false,
                },
            })
            .unwrap();
    }

    /// A session saved on disk with one owner line, for `/resume`.
    fn saved_session(case: &crate::chat::test_support::Fixture, id: &str, title: &str) {
        SessionDir::create(&case.base.main_repo, id).unwrap();
        write_entry(case, id, title);
    }

    /// A `projects.toml` holding `name = folder`.
    fn register_project(case: &crate::chat::test_support::Fixture, name: &str, folder: &Path) {
        let mut projects = onerig_core::projects::Projects::load(&case.base.projects_path).unwrap();
        projects.add(name, folder.to_path_buf()).unwrap();
        projects.save(&case.base.projects_path).unwrap();
    }

    /// A paired screen on tab 1, ready for the phone to name tabs.
    fn phone_screen(
        case: &crate::chat::test_support::Fixture,
        ids: &[&str],
    ) -> (Screen, Receiver<Outbound>) {
        let mut screen = Screen::new(case.base.clone(), open(case, ids));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();
        (screen, out)
    }

    /// A session of `repo` saved with one owner line, for `/resume`.
    fn saved_session_in(repo: &Path, id: &str, title: &str) {
        SessionDir::create(repo, id).unwrap();
        let session = SessionDir::open(repo, id).unwrap();
        session
            .append(&TranscriptRecord {
                ts: 1,
                entry: TranscriptEntry::Owner {
                    text: title.to_string(),
                    btw: false,
                    remote: false,
                },
            })
            .unwrap();
    }

    /// The texts the phone was sent, joined (a bare offer's text rides on its
    /// `Choices` outbound).
    fn sent_text(queued: &[Outbound]) -> String {
        queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, .. } | Outbound::Choices { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A tab for a session that exists or is made now.
    fn tab_for(case: &crate::chat::test_support::Fixture, id: &str) -> Tab {
        let session = SessionDir::create(&case.base.main_repo, id)
            .or_else(|_| SessionDir::open(&case.base.main_repo, id))
            .unwrap();
        Tab::new(&case.base, session, false).unwrap()
    }

    fn proposal() -> Proposal {
        Proposal {
            goal: "Add a file".into(),
            plan: Plan {
                branch: None,
                tasks: Vec::new(),
            },
        }
    }

    /// A profile whose chains differ from the fixture's `[roles]`.
    fn cheap_profile() -> onerig_core::config::Profile {
        onerig_core::config::Profile {
            roles: onerig_core::config::Roles {
                planner: vec!["plan".into()],
                reviewer: vec!["w1".into()],
                worker: vec!["w1".into()],
                lead: vec!["plan".into()],
            },
            mode: None,
        }
    }

    /// The fixture's config for `/model`: a Claude planner with effort and
    /// ultracode, an OpenCode worker lane with a fake fail-over lane.
    fn model_config(case: &mut crate::chat::test_support::Fixture) {
        let script = case.base.config.lanes["w1"].script.clone().unwrap();
        let text = format!(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"w1\", \"w2\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\neffort = \"high\"\n\
             ultracode = true\nbin = \"/nonexistent/claude\"\n\n\
             [lanes.review]\nharness = \"fake\"\nscript = '{}'\n\n\
             [lanes.w1]\nharness = \"opencode\"\nmodel = \"opencode-go/deepseek-v4.1-flash\"\n\
             bin = \"/nonexistent/opencode\"\n\n\
             [lanes.w2]\nharness = \"fake\"\nscript = '{}'\n",
            script.display(),
            script.display()
        );
        case.base.config = onerig_core::config::parse(&text, true).unwrap();
    }

    /// A paired screen on tab 1; tabs never start a real model fetch in tests.
    fn model_screen(
        case: &crate::chat::test_support::Fixture,
        ids: &[&str],
    ) -> (Screen, Receiver<Outbound>) {
        let tabs = open(case, ids);
        let mut screen = Screen::new(case.base.clone(), tabs);
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();
        (screen, out)
    }

    #[test]
    fn a_working_tab_keeps_one_progress_line_on_the_phone() {
        let case = fixture(vec![]);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        screen.tabs[0].chat.main_busy = Some("lead".into());
        screen.tabs[0].chat.busy_since = Some(Instant::now() - Duration::from_secs(24 * 60));
        screen.tabs[0]
            .chat
            .push_system("lead → ask_project PMS \"Approved\" — waiting");

        let progress = |out: &Receiver<Outbound>| -> Vec<Outbound> {
            outbound_all(out)
                .into_iter()
                .filter(|outbound| !matches!(outbound, Outbound::Typing { .. }))
                .collect()
        };

        screen.drain_remote();
        let sent = progress(&out);
        assert_eq!(sent.len(), 1, "{sent:?}");
        let Outbound::Progress {
            chat_id,
            thread,
            text,
        } = &sent[0]
        else {
            panic!("not a progress line: {sent:?}")
        };
        assert_eq!(*chat_id, 700);
        assert_eq!(*thread, None);
        assert_eq!(
            text.as_deref(),
            Some("⏳ Working — 24 min — ask_project PMS \"Approved\" — waiting")
        );

        // The same line again sends nothing.
        screen.drain_remote();
        assert!(progress(&out).is_empty());

        // A new minute is one update.
        screen.tabs[0].chat.busy_since = Some(Instant::now() - Duration::from_secs(25 * 60));
        screen.drain_remote();
        let sent = progress(&out);
        assert!(
            matches!(&sent[0], Outbound::Progress { text: Some(text), .. } if text.contains("25 min")),
            "{sent:?}"
        );

        // The tab stops working: the line is removed.
        screen.tabs[0].chat.main_busy = None;
        screen.drain_remote();
        let sent = progress(&out);
        assert!(
            matches!(&sent[0], Outbound::Progress { text: None, .. }),
            "{sent:?}"
        );
    }

    #[test]
    fn a_working_tab_shows_typing_on_the_phone_every_four_seconds() {
        let case = fixture(vec![]);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        screen.tabs[0].chat.main_busy = Some("lead".into());

        screen.drain_remote();
        let sent = outbound_all(&out);
        assert!(
            sent.iter().any(|outbound| matches!(
                outbound,
                Outbound::Typing {
                    chat_id: 700,
                    thread: None
                }
            )),
            "the first working tick sends typing: {sent:?}"
        );

        // Not again before four seconds pass.
        screen.drain_remote();
        let sent = outbound_all(&out);
        assert!(
            !sent
                .iter()
                .any(|outbound| matches!(outbound, Outbound::Typing { .. })),
            "no typing within the refresh interval: {sent:?}"
        );

        // Four seconds later it repeats, before the five-second indicator lapses.
        screen.tabs[0].typing_sent = Some(now_ms().saturating_sub(TYPING_REFRESH_MS));
        screen.drain_remote();
        let sent = outbound_all(&out);
        assert!(
            sent.iter()
                .any(|outbound| matches!(outbound, Outbound::Typing { .. })),
            "typing repeats after four seconds: {sent:?}"
        );

        // When the tab stops working nothing more is sent.
        screen.tabs[0].chat.main_busy = None;
        screen.drain_remote();
        let _ = outbound_all(&out);
        screen.drain_remote();
        let sent = outbound_all(&out);
        assert!(sent.is_empty(), "an idle tab sends no typing: {sent:?}");
    }

    fn paired_remote() -> RemoteConfig {
        RemoteConfig {
            telegram: Some(TelegramConfig {
                chat_id: 700,
                user_id: 800,
                lanes: Vec::new(),
            }),
            web: None,
        }
    }

    fn update_text(chat_id: i64, user_id: i64, kind: &str, text: &str) -> Value {
        json!({
            "update_id": 1,
            "message": {
                "message_id": 1,
                "date": now_ms() / 1000,
                "chat": { "id": chat_id, "type": kind },
                "from": { "id": user_id, "is_bot": false, "first_name": "Owner" },
                "text": text
            }
        })
    }

    fn update_tap(chat_id: i64, user_id: i64, kind: &str, data: &str) -> Value {
        json!({
            "update_id": 2,
            "callback_query": {
                "id": "cb1",
                "from": { "id": user_id, "is_bot": false, "first_name": "Owner" },
                "message": {
                    "message_id": 1,
                    "chat": { "id": chat_id, "type": kind }
                },
                "data": data
            }
        })
    }

    fn state_record(event: StateEvent) -> LogRecord {
        LogRecord {
            ts: 0,
            task: None,
            attempt: None,
            lane: None,
            entry: LogEntry::State(event),
        }
    }

    fn outbound_text(rx: &Receiver<Outbound>) -> Vec<String> {
        rx.try_iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, .. } => Some(text),
                Outbound::Progress { .. }
                | Outbound::Typing { .. }
                | Outbound::Choices { .. }
                | Outbound::Answer { .. }
                | Outbound::Commands { .. }
                | Outbound::Settings { .. }
                | Outbound::RenameTopic { .. }
                | Outbound::CreateTopic { .. }
                | Outbound::DownloadPhoto { .. } => None,
            })
            .collect()
    }

    fn outbound_all(rx: &Receiver<Outbound>) -> Vec<Outbound> {
        rx.try_iter().collect()
    }

    fn offer_choices(queued: &[Outbound]) -> Vec<String> {
        queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Choices { labels, .. } => Some(labels.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// The offer waiting in one reply thread's slot.
    fn offer_in(screen: &Screen, thread: Option<i64>) -> Offer {
        screen
            .remote
            .as_ref()
            .unwrap()
            .offers
            .get(&thread)
            .cloned()
            .unwrap()
    }

    /// The owner's text in a topic of the paired chat (design 11.3).
    fn update_in_topic(text: &str, thread: i64) -> Value {
        let mut update = update_text(700, 800, "private", text);
        if let Some(message) = update["message"].as_object_mut() {
            message.insert("message_thread_id".to_string(), json!(thread));
            message.insert("is_topic_message".to_string(), json!(true));
        }
        update
    }

    /// A `forum_topic_created` service message from the owner.
    fn topic_created(thread: i64, implicit: bool) -> Value {
        json!({
            "update_id": 3,
            "message": {
                "message_id": 2,
                "message_thread_id": thread,
                "is_topic_message": true,
                "date": now_ms() / 1000,
                "chat": { "id": 700, "type": "private" },
                "from": { "id": 800, "is_bot": false, "first_name": "Owner" },
                "forum_topic_created": {
                    "name": "a topic",
                    "icon_color": 0,
                    "is_name_implicit": implicit
                }
            }
        })
    }

    /// The bot's own `forum_topic_created`, which the screen does not count.
    fn bot_topic_created(thread: i64) -> Value {
        let mut update = topic_created(thread, false);
        if let Some(message) = update["message"].as_object_mut() {
            message.insert(
                "from".to_string(),
                json!({ "id": 900, "is_bot": true, "first_name": "onerig_bot" }),
            );
        }
        update
    }

    /// A paired screen that has already heard getMe (topic mode on).
    /// A tap on a button in a topic of the paired chat (design 11.4).
    fn tap_in_topic(thread: i64, data: &str) -> Value {
        let mut update = update_tap(700, 800, "private", data);
        if let Some(message) = update["callback_query"]["message"].as_object_mut() {
            message.insert("message_thread_id".to_string(), json!(thread));
            message.insert("is_topic_message".to_string(), json!(true));
        }
        update
    }

    fn texts_and_quiet(queued: &[Outbound]) -> Vec<(String, bool)> {
        queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, quiet, .. } => Some((text.clone(), *quiet)),
                _ => None,
            })
            .collect()
    }

    fn text_threads(queued: &[Outbound]) -> Vec<(Option<i64>, String)> {
        queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { thread, text, .. } => Some((*thread, text.clone())),
                _ => None,
            })
            .collect()
    }

    fn created_topics(queued: &[Outbound]) -> Vec<(i64, String, String)> {
        queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::CreateTopic {
                    chat_id,
                    name,
                    session,
                } => Some((*chat_id, name.clone(), session.clone())),
                _ => None,
            })
            .collect()
    }

    fn topic_screen(
        case: &crate::chat::test_support::Fixture,
        ids: &[&str],
    ) -> (Screen, Receiver<Outbound>) {
        let (mut screen, out) = model_screen(case, ids);
        screen.inject_bot_event(BotEvent::Me {
            topics: true,
            username: Some("onerig_bot".into()),
        });
        screen.drain_all();
        (screen, out)
    }

    fn topic_map(screen: &Screen) -> &TopicMap {
        screen.remote.as_ref().unwrap().topic_map.as_ref().unwrap()
    }

    /// Maps `thread` to `session` of `repo` in an installed screen's map.
    fn map_topic_on(screen: &mut Screen, repo: &Path, thread: i64, session: &str) {
        screen
            .remote
            .as_mut()
            .unwrap()
            .topic_map
            .as_mut()
            .unwrap()
            .insert(
                thread,
                TopicEntry {
                    repo: repo.to_path_buf(),
                    session: session.to_string(),
                },
            );
    }

    /// Writes the screen's map beside `remote.toml`.
    fn save_map(screen: &Screen, case: &crate::chat::test_support::Fixture) {
        let path = remote::topics_path(&case.base.remote_path);
        remote::save_topics(&path, topic_map(screen)).unwrap();
    }

    fn phone(out: &Receiver<Outbound>) -> String {
        outbound_text(out).join("\n")
    }

    #[test]
    fn submitted_line_names_the_four_commands_sent_to_the_tab() {
        assert_eq!(
            submitted_line(&RemoteCommand::Stop),
            Some("/stop".to_string())
        );
        assert_eq!(
            submitted_line(&RemoteCommand::Btw("why?".to_string())),
            Some("/btw why?".to_string())
        );
        assert_eq!(
            submitted_line(&RemoteCommand::Lane {
                lane: "work".to_string(),
                task: "fix it".to_string(),
            }),
            Some("@work fix it".to_string())
        );
        assert_eq!(
            submitted_line(&RemoteCommand::Planner("hello".to_string())),
            Some("hello".to_string())
        );

        for command in [
            RemoteCommand::Help,
            RemoteCommand::Status,
            RemoteCommand::New(None),
            RemoteCommand::New(Some("auth".to_string())),
            RemoteCommand::Resume(None),
            RemoteCommand::Resume(Some("20261201-101500-ab12".to_string())),
            RemoteCommand::Title(None),
            RemoteCommand::Title(Some("auth".to_string())),
            RemoteCommand::Tab(Some(2)),
            RemoteCommand::Tab(None),
            RemoteCommand::Go(Some("abcd".to_string())),
            RemoteCommand::Go(None),
            RemoteCommand::Profile(None),
            RemoteCommand::Profile(Some("cheap".to_string())),
            RemoteCommand::Update { now: false },
            RemoteCommand::Update { now: true },
            RemoteCommand::Pair("123456".to_string()),
            RemoteCommand::Refused("no".to_string()),
        ] {
            assert_eq!(submitted_line(&command), None, "{command:?}");
        }
    }

    #[test]
    fn a_refusal_for_the_target_tab_appears_on_that_tab_not_the_active_one() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 1;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "@pi run it"));
        screen.drain_all();

        let target = screen.tabs[0].chat.lines.join("\n");
        let active = screen.tabs[1].chat.lines.join("\n");
        assert!(
            target.contains("@pi is not open to remote control"),
            "{target}"
        );
        assert!(!active.contains("@pi is not open"), "{active}");
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("@pi is not open to remote control"), "{sent}");
    }

    #[test]
    fn a_stale_go_id_is_refused_and_the_waiting_id_approves() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.tabs[0].chat.waiting_plan = Some(proposal());
        screen.tabs[0].chat.waiting_plan_id = Some("abcd".into());
        screen.tabs[0].runner = None;

        screen.inject_remote_update(update_text(700, 800, "private", "/go zzzz"));
        screen.drain_all();
        assert!(screen.tabs[0].chat.waiting_plan.is_some());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("that plan is no longer the one waiting")
        );

        screen.inject_remote_update(update_text(700, 800, "private", "/go abcd"));
        screen.drain_all();
        assert!(screen.tabs[0].chat.waiting_plan.is_none());
        assert!(screen.tabs[0].chat.waiting_plan_id.is_none());
    }

    #[test]
    fn commands_queued_during_a_raw_session_are_answered_and_not_run() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.tabs[0].chat.waiting_plan = Some(proposal());
        screen.tabs[0].chat.waiting_plan_id = Some("abcd".into());
        screen.tabs[0].runner = None;

        screen.inject_remote_update(update_text(700, 800, "private", "please work"));
        screen.inject_remote_update(update_text(700, 800, "private", "/go abcd"));
        screen.decline_queued_remote();

        assert!(screen.tabs[0].chat.waiting_plan.is_some());
        assert!(screen.tabs[0].chat.main_busy.is_none());
        let sent = outbound_text(&out).join("\n");
        assert_eq!(
            sent.matches("not run: onerig was in a raw session").count(),
            2,
            "{sent}"
        );
    }

    #[test]
    fn a_raw_session_shows_in_the_tab_status() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs[0].chat.main_busy = Some("raw w1 in progress".to_string());

        let status = tab_remote_status(&screen.tabs[0]);

        assert!(status.contains("raw w1 in progress"), "{status}");
    }

    #[test]
    fn a_closed_target_falls_back_to_the_active_tab_and_tells_the_phone() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 1;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        assert_eq!(screen.close_tab(0), CloseOutcome::Closed);

        assert_eq!(screen.remote_target, screen.active);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("remote target closed"), "{sent}");
    }

    #[test]
    fn remote_toml_is_read_beside_the_global_config_and_model_saves_leave_it_alone() {
        let case = fixture(vec![]);
        crate::remote::save(&case.base.remote_path, &paired_remote()).unwrap();
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.base.config_path = case.base.main_repo.join("elsewhere.toml");

        let config = screen.read_remote_config().unwrap();
        assert_eq!(config.telegram.unwrap().chat_id, 700);

        let before = std::fs::read(&case.base.remote_path).unwrap();
        let config = screen.base.config.clone();
        screen
            .handle_action(CommandAction::SaveConfig(config, "test".into()))
            .unwrap();
        assert_eq!(std::fs::read(&case.base.remote_path).unwrap(), before);
    }

    #[test]
    fn outbound_sends_only_the_listed_kinds_and_only_for_the_target() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 1;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.tabs[0].append_record(TranscriptEntry::Planner {
            text: "answer".into(),
            plan: None,
            btw: false,
        });
        screen.tabs[1].append_record(TranscriptEntry::Planner {
            text: "other tab".into(),
            plan: None,
            btw: false,
        });
        assert_eq!(outbound_text(&out), ["answer"]);

        screen.tabs[0].append_record(TranscriptEntry::System {
            text: "not sent".into(),
        });
        assert!(outbound_text(&out).is_empty());

        let long = "x".repeat(4_000);
        screen.tabs[0].append_record(TranscriptEntry::Planner {
            text: long.clone(),
            plan: Some(proposal()),
            btw: false,
        });
        let parts = outbound_text(&out);
        assert!(parts.len() > 1, "{parts:?}");
        let whole = parts.concat();
        assert!(whole.contains(&long));
        let id = screen.tabs[0].chat.waiting_plan_id.clone().unwrap();
        assert!(
            whole.ends_with(&format!("reply /go {id} to approve")),
            "{whole}"
        );

        for event in [
            StateEvent::Run {
                run_id: "r1".into(),
                goal: "goal".into(),
                branch: "b".into(),
            },
            StateEvent::Verdict {
                verdict: VerdictKind::Approve,
                summary: "good".into(),
                issues: Vec::new(),
            },
            StateEvent::Paused {
                reason: PauseReason::Quota,
                message: "wait".into(),
            },
            StateEvent::Done { branch: "b".into() },
        ] {
            screen.tabs[0].on_main_record(&state_record(event));
        }
        let quiet = true;
        assert_eq!(
            texts_and_quiet(&outbound_all(&out)),
            [
                ("run r1 started: goal".to_string(), quiet),
                ("reviewer: approve — good".to_string(), quiet),
                ("paused (quota): wait".to_string(), !quiet),
                ("run done: b".to_string(), !quiet),
            ]
        );

        let tool = LogRecord {
            ts: 0,
            task: None,
            attempt: None,
            lane: None,
            entry: LogEntry::Harness(HarnessEvent::Tool {
                name: "Read".into(),
                detail: "file".into(),
            }),
        };
        screen.tabs[0].on_main_record(&tool);
        assert!(outbound_text(&out).is_empty());
    }

    #[test]
    fn remote_help_shows_the_commands_and_sends_them_to_the_phone() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/help"));
        screen.drain_all();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("/help  list these commands"), "{lines}");
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("/help  list these commands"), "{sent}");
        assert!(sent.contains("plain text goes to the planner"), "{sent}");
    }

    #[test]
    fn a_remote_stop_is_submitted_to_the_target_tab() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/stop"));
        screen.drain_all();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /stop"), "{lines}");
        assert!(screen.tabs[0].main_thread.is_none());
        assert!(screen.tabs[0].chat.main_busy.is_none());
        assert!(screen.remote.is_some());
    }

    #[test]
    fn a_remote_tab_moves_the_target_and_a_missing_tab_is_named() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/tab 2"));
        screen.drain_all();

        assert_eq!(screen.remote_target, 1);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("remote target: tab 2"), "{sent}");

        screen.inject_remote_update(update_text(700, 800, "private", "/tab 5"));
        screen.drain_all();

        assert_eq!(screen.remote_target, 1);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("no tab 5"), "{sent}");
    }

    #[test]
    fn a_remote_new_opens_a_third_tab_and_moves_the_phone_there() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.remote_target, 2);
        assert_eq!(screen.active, 0);
        let old = screen.tabs[0].chat.lines.join("\n");
        assert!(old.contains("you (remote): /new"), "{old}");
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("tab 3: new session; your messages go there now"),
            "{sent}"
        );
    }

    #[test]
    fn a_bare_project_lists_each_project_and_offers_a_button_for_it() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "pms", &case.base.main_repo);
        register_project(&case, "other", &other);
        let (mut screen, out) = phone_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/project"));
        screen.drain_all();

        let queued = outbound_all(&out);
        let sent = sent_text(&queued);
        assert!(sent.contains("projects ("), "{sent}");
        assert!(sent.contains("pms"), "{sent}");
        assert_eq!(
            offer_choices(&queued),
            ["other", "pms"],
            "a button per project, sorted by name"
        );
        let offer = offer_in(&screen, None);
        let now = now_ms();
        assert_eq!(
            offer.honour(&format!("{} 1", offer.id), now),
            Some("/project other".to_string())
        );
        assert_eq!(
            offer.honour(&format!("{} 2", offer.id), now),
            Some("/project pms".to_string())
        );

        let data = format!("{} 1", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].main_repo, other);
        assert_eq!(screen.remote_target, 1);
    }

    #[test]
    fn a_bare_project_with_none_registered_says_so_and_offers_nothing() {
        let case = fixture(vec![]);
        let (mut screen, out) = phone_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/project"));
        screen.drain_all();

        let queued = outbound_all(&out);
        let sent = sent_text(&queued);
        assert!(
            sent.contains("no projects yet; /project add <name> [<folder>] registers one"),
            "{sent}"
        );
        assert!(offer_choices(&queued).is_empty(), "{:?}", queued.len());
    }

    #[test]
    fn a_remote_project_opens_a_tab_in_that_folder_and_targets_it() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, out) = phone_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/project other"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.remote_target, 1);
        assert_eq!(screen.active, 0);
        assert_eq!(screen.tabs[1].main_repo, other);
        assert_eq!(screen.tabs[1].project.as_deref(), Some("other"));
        assert_eq!(
            screen.tabs[1].session.path().parent().unwrap(),
            other.join(".onerig").join("sessions")
        );
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("tab 2: new session in other; your messages go there now"),
            "{sent}"
        );
    }

    #[test]
    fn a_remote_project_that_is_not_registered_is_named() {
        let case = fixture(vec![]);
        let (mut screen, out) = phone_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/project nope"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 1);
        assert_eq!(screen.remote_target, 0);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("no project named nope; /project lists them"),
            "{sent}"
        );
    }

    #[test]
    fn a_remote_project_add_registers_the_folder_and_works_while_a_tab_is_busy() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        let (mut screen, out) = phone_screen(&case, &["s1", "s2"]);
        screen.tabs[1].chat.main_busy = Some("run".into());

        let line = format!("/project add other {}", other.display());
        screen.inject_remote_update(update_text(700, 800, "private", &line));
        screen.drain_all();

        let saved = onerig_core::projects::Projects::load(&case.base.projects_path).unwrap();
        assert_eq!(saved.find("other"), Some(("other", other.as_path())));
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains(&format!("added other: {}", other.display())),
            "{sent}"
        );
    }

    #[test]
    fn a_remote_new_in_a_project_tab_stays_in_that_folder() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, _out) = phone_screen(&case, &["s1"]);
        screen.inject_remote_update(update_text(700, 800, "private", "/project other"));
        screen.drain_all();

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.remote_target, 2);
        assert_eq!(screen.tabs[2].main_repo, other);
        assert_eq!(screen.tabs[2].project.as_deref(), Some("other"));
    }

    #[test]
    fn resume_in_a_project_tab_lists_and_opens_that_folders_sessions() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        saved_session_in(&other, "20260101-000000-aaaa", "older work");
        let (mut screen, out) = phone_screen(&case, &["s1"]);
        screen.inject_remote_update(update_text(700, 800, "private", "/project other"));
        screen.drain_all();

        screen.inject_remote_update(update_text(700, 800, "private", "/resume"));
        screen.drain_all();

        let queued = outbound_all(&out);
        let sent = sent_text(&queued);
        let list = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Text { text, .. } | Outbound::Choices { text, .. }
                    if text.contains("open which session?") =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no session offer in {sent}"));
        assert!(list.starts_with("sessions in other:"), "{list}");
        let choices = offer_choices(&queued);
        assert_eq!(choices.len(), 1, "{choices:?}");
        assert!(choices[0].contains("older work"), "{choices:?}");

        let offer = offer_in(&screen, None);
        let data = format!("{} 1", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.remote_target, 2);
        assert_eq!(screen.tabs[2].main_repo, other);
        assert_eq!(screen.tabs[2].session_id(), "20260101-000000-aaaa");
    }

    #[test]
    fn resume_in_a_project_tab_ignores_a_launch_tabs_session() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, out) = phone_screen(&case, &["s1"]);
        screen.tabs[0].set_custom_title("fix login").unwrap();
        screen.inject_remote_update(update_text(700, 800, "private", "/project other"));
        screen.drain_all();
        let _ = outbound_all(&out);

        screen.inject_remote_update(update_text(700, 800, "private", "/resume fix"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2, "no launch-folder tab is opened");
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("no session matching \"fix\""), "{sent}");
        assert!(!sent.contains("fix login"), "{sent}");
    }

    #[test]
    fn a_remote_project_answers_the_stored_name_not_the_typed_one() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "pms", &other);
        let (mut screen, out) = phone_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/project PMS"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].project.as_deref(), Some("pms"));
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("tab 2: new session in pms; your messages go there now"),
            "{sent}"
        );
    }

    #[test]
    fn remote_status_names_a_project_tabs_project_before_its_id() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, out) = phone_screen(&case, &["s1"]);
        screen.inject_remote_update(update_text(700, 800, "private", "/project other"));
        screen.drain_all();
        let _ = outbound_all(&out);

        screen.inject_remote_update(update_text(700, 800, "private", "/status"));
        screen.drain_all();

        let sent = outbound_text(&out).join("\n");
        let line = sent
            .lines()
            .find(|line| line.contains("other·"))
            .unwrap_or_else(|| panic!("no project tab line in {sent}"));
        assert!(
            line.starts_with(&format!("  2. other·{}", screen.tabs[1].session_id())),
            "{line}"
        );
        assert!(line.contains(" *"), "the target tab is marked: {line}");
        let launch = sent
            .lines()
            .find(|line| line.trim_start().starts_with("1. "))
            .unwrap_or_else(|| panic!("no launch tab line in {sent}"));
        assert!(!launch.contains('*'), "the other tab is not: {launch}");
        assert!(sent.contains("  1. s1"), "{sent}");
    }

    #[test]
    fn a_remote_resume_of_a_missing_session_keeps_the_tabs_and_the_target() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/resume 20261201-101500-ab12",
        ));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.remote_target, 0);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("cannot open session 20261201-101500-ab12"),
            "{sent}"
        );
    }

    #[test]
    fn a_bare_resume_offers_the_saved_sessions_newest_first_and_marks_open_tabs() {
        let case = fixture(vec![]);
        saved_session(&case, "20261201-101500-ab12", "the older job");
        let tabs = vec![tab_for(&case, "s1"), tab_for(&case, "20261201-101600-ab13")];
        write_entry(&case, "20261201-101600-ab13", "the newer job");
        let mut screen = Screen::new(case.base.clone(), tabs);
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/resume"));
        screen.drain_all();

        let time = |id: &str| {
            onerig_core::store::local_time_text(onerig_core::store::run_id_ms(id).unwrap())
        };
        let queued = outbound_all(&out);
        assert_eq!(
            offer_choices(&queued),
            [
                format!("{} (tab 2) the newer job", time("20261201-101600-ab13")),
                format!("{} the older job", time("20261201-101500-ab12")),
            ]
        );

        let offer = offer_in(&screen, None);
        let data = format!("{} 2", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.remote_target, 2);
        assert_eq!(screen.active, 0);
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("you (remote): /resume 20261201-101500-ab12"),
            "{lines}"
        );
        let queued = outbound_all(&out);
        assert_eq!(
            queued.first().cloned(),
            Some(Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: None,
            })
        );
    }

    #[test]
    fn resuming_a_session_already_open_targets_its_tab_and_opens_nothing() {
        let case = fixture(vec![]);
        let tabs = vec![tab_for(&case, "s1"), tab_for(&case, "20261201-101600-ab13")];
        let mut screen = Screen::new(case.base.clone(), tabs);
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/resume 20261201-101600-ab13",
        ));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.remote_target, 1);
        assert_eq!(screen.active, 0);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("tab 2: session 20261201-101600-ab13; your messages go there now"),
            "{sent}"
        );
    }

    #[test]
    fn a_bare_resume_with_no_saved_sessions_says_so() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/resume"));
        screen.drain_all();

        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("no earlier sessions"), "{sent}");
    }

    #[test]
    fn a_bare_profile_with_no_saved_profiles_says_how_to_save_one() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/profile"));
        screen.drain_all();

        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("no saved profiles; save one on the screen with /profile save <name>"),
            "{sent}"
        );
    }

    #[test]
    fn a_bare_profile_offers_the_profiles_and_marks_the_current_one() {
        let mut case = fixture(vec![]);
        let best = case.base.config.roles.clone();
        case.base.config.profiles.insert(
            "best".into(),
            onerig_core::config::Profile {
                roles: best,
                mode: None,
            },
        );
        case.base
            .config
            .profiles
            .insert("cheap".into(), cheap_profile());
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/profile"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["best *", "cheap"]);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains("switch to which profile? (* is the current one)"),
            "{text}"
        );
    }

    #[test]
    fn a_remote_profile_switch_applies_the_profile_and_keeps_a_revision() {
        let mut case = fixture(vec![]);
        let cheap = cheap_profile();
        case.base
            .config
            .profiles
            .insert("cheap".into(), cheap.clone());
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();
        let path = screen.tabs[0].config_path.clone();
        let data = screen.tabs[0].data_home.clone();

        screen.inject_remote_update(update_text(700, 800, "private", "/profile cheap"));
        screen.drain_all();

        for tab in &screen.tabs {
            assert_eq!(tab.config.roles, cheap.roles);
        }
        assert_eq!(screen.base.config.roles, cheap.roles);
        let revisions = onerig_core::config_history::list(&data, &path).unwrap();
        assert_eq!(revisions[0].summary, "profile cheap");
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /profile cheap"), "{lines}");
        assert!(outbound_text(&out).join("\n").contains("profile cheap"));
    }

    #[test]
    fn tapping_the_cheap_profile_switch_answers_the_tap_first() {
        let mut case = fixture(vec![]);
        let cheap = cheap_profile();
        case.base
            .config
            .profiles
            .insert("cheap".into(), cheap.clone());
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/profile"));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let _ = out.try_iter().count();

        screen.inject_remote_update(update_tap(700, 800, "private", &format!("{} 1", offer.id)));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            queued.first().cloned(),
            Some(Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: None,
            })
        );
        for tab in &screen.tabs {
            assert_eq!(tab.config.roles, cheap.roles);
        }
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /profile cheap"), "{lines}");
    }

    #[test]
    fn a_profile_switch_is_refused_while_work_or_a_picker_holds_the_screen() {
        let mut case = fixture(vec![]);
        case.base
            .config
            .profiles
            .insert("cheap".into(), cheap_profile());
        let before = case.base.config.roles.clone();

        let mut target_busy = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = target_busy.install_test_remote(paired_remote(), case.base.remote_path.clone());
        target_busy.active = 0;
        target_busy.remote_target = 0;
        target_busy.refresh_remote_taps();
        target_busy.tabs[0].chat.main_busy = Some("plan".into());
        target_busy.inject_remote_update(update_text(700, 800, "private", "/profile cheap"));
        target_busy.drain_all();
        assert_eq!(target_busy.tabs[0].config.roles, before);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("busy: plan — wait or /stop it"), "{sent}");

        let mut other_busy = Screen::new(case.base.clone(), open(&case, &["s3", "s4"]));
        let out = other_busy.install_test_remote(paired_remote(), case.base.remote_path.clone());
        other_busy.active = 0;
        other_busy.remote_target = 0;
        other_busy.refresh_remote_taps();
        other_busy.tabs[1].chat.main_busy = Some("run".into());
        other_busy.inject_remote_update(update_text(700, 800, "private", "/profile cheap"));
        other_busy.drain_all();
        assert_eq!(other_busy.tabs[0].config.roles, before);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("busy: tab 2 works"), "{sent}");

        let mut picker_open = Screen::new(case.base.clone(), open(&case, &["s5"]));
        let out = picker_open.install_test_remote(paired_remote(), case.base.remote_path.clone());
        picker_open.active = 0;
        picker_open.remote_target = 0;
        picker_open.refresh_remote_taps();
        picker_open.tabs[0]
            .chat
            .open_picker(&picker_open.base.config);
        picker_open.inject_remote_update(update_text(700, 800, "private", "/profile cheap"));
        picker_open.drain_all();
        assert_eq!(picker_open.tabs[0].config.roles, before);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("the model picker is open on the screen"),
            "{sent}"
        );
    }

    #[test]
    fn a_missing_profile_passes_the_screens_refusal_to_the_phone() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        let before = screen.tabs[0].config.roles.clone();

        screen.inject_remote_update(update_text(700, 800, "private", "/profile nope"));
        screen.drain_all();

        assert_eq!(screen.tabs[0].config.roles, before);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("cannot switch profile:"), "{sent}");
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /profile nope"), "{lines}");
    }

    #[test]
    fn a_bare_model_roles_reply_names_the_mode_and_the_lead_chain() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model"));
        screen.drain_all();

        let queued = outbound_all(&out);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(text.contains("mode: lead\n"), "{text}");
        assert!(
            text.contains("lead: plan [claude · opus (high, ultracode)]"),
            "{text}"
        );
        assert!(offer_choices(&queued).contains(&"lead".to_string()));
    }

    #[test]
    fn a_phone_lead_edit_offers_only_harnesses_that_can_lead() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model lead 1"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["Claude Code", "OpenCode"]);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(text.contains("lead #1: plan [claude"), "{text}");
        assert!(text.contains("which harness?"), "{text}");
    }

    #[test]
    fn a_phone_lead_edit_with_a_harness_that_cannot_lead_changes_nothing() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        let before = screen.base.config.clone();

        screen.inject_remote_update(update_text(700, 800, "private", "/model lead agy"));
        screen.drain_all();

        assert_eq!(screen.base.config, before);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("only claude, codex, opencode or copilot can lead"),
            "{sent}"
        );
    }

    #[test]
    fn a_bare_mode_offers_lead_and_pipeline_with_the_current_one_marked() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/mode"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["lead", "pipeline *"]);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains("mode: pipeline (messages go to the planner, /go starts the run)"),
            "{text}"
        );
        assert!(text.contains("switch to:"), "{text}");
    }

    #[test]
    fn a_phone_mode_switch_changes_the_screen_base_config() {
        let mut case = fixture(vec![]);
        case.base.config.run.mode = onerig_core::config::WorkMode::Lead;
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/mode pipeline"));
        screen.drain_all();

        assert_eq!(
            screen.base.config.run.mode,
            onerig_core::config::WorkMode::Pipeline
        );
        assert_eq!(
            screen.tabs[0].config.run.mode,
            onerig_core::config::WorkMode::Pipeline
        );
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /mode pipeline"), "{lines}");
    }

    #[test]
    fn a_bare_yolo_offers_on_and_off_with_the_current_one_marked() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/yolo"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["on *", "off"]);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains("yolo: on (the lead may run any command, merge and push included)"),
            "{text}"
        );
        assert!(text.contains("switch to:"), "{text}");
    }

    #[test]
    fn a_phone_yolo_switch_changes_the_screen_base_config() {
        let mut case = fixture(vec![]);
        case.base.config.lead.yolo = true;
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/yolo off"));
        screen.drain_all();

        assert!(!screen.base.config.lead.yolo);
        assert!(!screen.tabs[0].config.lead.yolo);
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /yolo off"), "{lines}");
    }

    #[test]
    fn a_bare_model_offers_each_role_with_its_chain() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            queued
                .iter()
                .filter(|outbound| matches!(outbound, Outbound::Choices { .. }))
                .count(),
            1
        );
        assert_eq!(
            offer_choices(&queued),
            ["planner", "reviewer", "worker", "lead"]
        );
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(text.contains("scope: default config"), "{text}");
        assert!(
            text.contains("planner: plan [claude · opus (high, ultracode)]"),
            "{text}"
        );
        assert!(text.contains("reviewer: review [fake]"), "{text}");
        assert!(text.contains("worker: w1 → w2"), "{text}");
        assert!(text.contains("lead: plan [claude"), "{text}");
        assert!(text.contains("change which role?"), "{text}");
    }

    #[test]
    fn a_bare_model_role_shows_its_fail_over_chain() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            offer_choices(&queued),
            ["1. w1", "2. w2", "+ add fallback", "← roles"]
        );
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains("worker fail-over chain (default config):"),
            "{text}"
        );
        assert!(
            text.contains("1. w1 [opencode · opencode-go/deepseek-v4.1-flash]"),
            "{text}"
        );
        assert!(text.contains("2. w2 [fake]"), "{text}");
        assert!(text.contains("pick a lane or add a fallback:"), "{text}");
    }

    #[test]
    fn model_refuses_slots_whose_lane_the_phone_cannot_change() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model reviewer 1"));
        screen.drain_all();

        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("reviewer #1: review [fake] — change it on the screen"),
            "{sent}"
        );

        let mut case = fixture(vec![]);
        model_config(&mut case);
        if let Some(lane) = case.base.config.lanes.get_mut("w1") {
            lane.base_url = Some("http://127.0.0.1:3425".to_string());
        }
        let (mut screen, out) = model_screen(&case, &["s1"]);
        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 1"));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["↓ move down", "remove"]);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains(
                "worker #1: w1 [opencode/gateway · opencode-go/deepseek-v4.1-flash]\n\
                 change its model on the screen, or reorder/remove here:"
            ),
            "{text}"
        );

        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut lane = case.base.config.lanes["w2"].clone();
        lane.harness = onerig_core::config::HarnessKind::Command;
        lane.command = vec!["/opt/llm".to_string()];
        lane.bin = "/opt/llm".to_string();
        lane.model = None;
        case.base.config.lanes.insert("shell".to_string(), lane);
        case.base.config.roles.worker = vec!["shell".to_string()];
        let (mut screen, out) = model_screen(&case, &["s1"]);
        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 1"));
        screen.drain_all();
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("worker #1: shell [command · /opt/llm] — change it on the screen"),
            "{sent}"
        );
    }

    #[test]
    fn a_model_slot_offers_configured_and_installed_harnesses() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 1"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            offer_choices(&queued),
            ["Claude Code", "OpenCode", "↓ move down", "remove"]
        );
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains("worker #1: w1 [opencode · opencode-go/deepseek-v4.1-flash]"),
            "{text}"
        );
        assert!(text.contains("which harness, or reorder/remove?"), "{text}");

        let (mut installed, out) = model_screen(&case, &["s2"]);
        installed.base.installed_harnesses = vec![
            onerig_core::config::HarnessKind::Codex,
            onerig_core::config::HarnessKind::OpenCode,
        ];
        installed.inject_remote_update(update_text(700, 800, "private", "/model worker 1"));
        installed.drain_all();
        assert_eq!(
            offer_choices(&outbound_all(&out)),
            ["Claude Code", "Codex", "OpenCode", "↓ move down", "remove"]
        );
    }

    #[test]
    fn model_codex_offers_sub_providers_and_deepseek_saves_codex_deepseek() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker codex"));
        screen.drain_all();
        assert_eq!(offer_choices(&outbound_all(&out)), ["OpenAI", "DeepSeek"]);

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker codex deepseek",
        ));
        screen.drain_all();
        let expected: Vec<String> =
            onerig_core::catalog::default_models(onerig_core::catalog::ProviderId::CodexDeepseek)
                .iter()
                .map(|m| (*m).to_string())
                .collect();
        assert_eq!(offer_choices(&outbound_all(&out)), expected);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            &format!("/model worker codex deepseek {}", expected[0]),
        ));
        screen.drain_all();
        let worker = &screen.tabs[0].config.roles.worker;
        let lane = &screen.tabs[0].config.lanes[&worker[0]];
        assert_eq!(lane.harness, onerig_core::config::HarnessKind::Codex);
        assert_eq!(
            lane.provider,
            Some(onerig_core::config::CodexProvider::Deepseek)
        );
        assert_eq!(lane.model.as_deref(), Some(expected[0].as_str()));
    }

    #[test]
    fn model_claude_offers_models_then_efforts_and_saves_effort() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model planner claude sonnet",
        ));
        screen.drain_all();
        assert_eq!(
            offer_choices(&outbound_all(&out)),
            ["low", "medium", "high", "xhigh", "max", "ultracode → off"]
        );

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model planner claude sonnet extra",
        ));
        screen.drain_all();
        let tab = &screen.tabs[0].config;
        let lane = &tab.lanes[&tab.roles.planner[0]];
        assert_eq!(lane.model.as_deref(), Some("sonnet"));
        assert_eq!(lane.effort, Some(onerig_core::config::Effort::Xhigh));
        assert!(lane.ultracode);

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(700, 800, "private", "/model planner claude"));
        screen.drain_all();
        assert!(!offer_choices(&outbound_all(&out)).is_empty());

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model planner claude nope",
        ));
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model planner claude sonnet nope",
        ));
        screen.drain_all();
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("no model nope for claude"), "{sent}");
        assert!(sent.contains("unknown effort nope"), "{sent}");
    }

    #[test]
    fn a_model_opencode_offer_lists_groups_then_models() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker opencode"));
        screen.drain_all();

        let defaults: Vec<(String, String)> =
            onerig_core::catalog::default_models(onerig_core::catalog::ProviderId::OpenCode)
                .iter()
                .map(|m| ((*m).to_string(), (*m).to_string()))
                .collect();
        let groups = onerig_core::catalog::opencode_groups(&defaults);
        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), groups);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(text.contains("worker #1 opencode: which group?"), "{text}");

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            &format!("/model worker opencode {}", groups[0]),
        ));
        screen.drain_all();
        let expected: Vec<String> =
            onerig_core::catalog::opencode_models_in_group(&defaults, &groups[0])
                .into_iter()
                .map(|(_, label)| label)
                .collect();
        assert_eq!(offer_choices(&outbound_all(&out)), expected);

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker opencode opencode-go nope",
        ));
        screen.drain_all();
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("no model nope for opencode opencode-go"),
            "{sent}"
        );

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker opencode opencode-go kimi-k3.1-pro",
        ));
        screen.drain_all();
        let worker = &screen.tabs[0].config.roles.worker;
        assert_eq!(
            screen.tabs[0].config.lanes[&worker[0]].model.as_deref(),
            Some("opencode-go/kimi-k3.1-pro")
        );
    }

    #[test]
    fn antigravity_direct_is_allowed_across_all_roles_when_risk_accepted_and_refused_otherwise() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model planner antigravity",
        ));
        screen.drain_all();
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains(
                "antigravity direct requires accepting vendor terms once via /model on the screen"
            ),
            "{sent}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker antigravity gemini-4-neon-high",
        ));
        screen.drain_all();
        let w = &screen.tabs[0].config.lanes[&screen.tabs[0].config.roles.worker[0]];
        assert_eq!(w.harness, onerig_core::config::HarnessKind::Agy);
        assert_eq!(w.mode, onerig_core::config::Mode::Handover);

        let mut accepted = fixture(vec![]);
        model_config(&mut accepted);
        let mut agy = accepted.base.config.lanes["w2"].clone();
        agy.harness = onerig_core::config::HarnessKind::Agy;
        agy.mode = onerig_core::config::Mode::Direct;
        agy.model = Some("gemini-4-neon-high".to_string());
        agy.script = None;
        agy.accept_vendor_terms_risk = true;
        accepted.base.config.lanes.insert("w2".to_string(), agy);
        let (mut screen, _out) = model_screen(&accepted, &["s2"]);
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model planner antigravity gemini-4-neon-high",
        ));
        screen.drain_all();
        let p = &screen.tabs[0].config.lanes[&screen.tabs[0].config.roles.planner[0]];
        assert_eq!(p.harness, onerig_core::config::HarnessKind::Agy);
        assert_eq!(p.mode, onerig_core::config::Mode::Direct);
        assert!(p.accept_vendor_terms_risk);

        let (mut base_only, _out2) = model_screen(&accepted, &["s3"]);
        base_only.tabs[0].config.roles.worker.retain(|n| n != "w2");
        base_only.tabs[0].config.lanes.remove("w2");
        base_only.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model session planner antigravity gemini-4-neon-high",
        ));
        base_only.drain_all();
        let p_sess = &base_only.tabs[0].config.lanes[&base_only.tabs[0].config.roles.planner[0]];
        assert_eq!(p_sess.harness, onerig_core::config::HarnessKind::Agy);
        assert_eq!(p_sess.mode, onerig_core::config::Mode::Direct);
        assert!(p_sess.accept_vendor_terms_risk);
    }

    #[test]
    fn a_fetched_agy_model_offers_its_label_and_saves_its_id() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut lane = case.base.config.lanes["w2"].clone();
        lane.harness = onerig_core::config::HarnessKind::Agy;
        lane.mode = onerig_core::config::Mode::Handover;
        lane.model = Some("gemini-4-pro".to_string());
        lane.script = None;
        case.base.config.lanes.insert("w2".to_string(), lane);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        let state = screen.install_test_web(
            crate::remote::WebConfig {
                listen: "127.0.0.1:8766".to_string(),
                host_names: Vec::new(),
                lanes: Vec::new(),
                allow_any_address: false,
            },
            &case.base.data_home,
        );
        screen.tabs[0].chat.models.insert(
            onerig_core::catalog::ProviderId::AgyDirect,
            vec![("gemini-4-pro".to_string(), "Gemini 4 Pro".to_string())],
        );

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker antigravity",
        ));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["Gemini 4 Pro"]);
        let page = state.lock().unwrap().outbound_texts().join("\n");
        assert!(
            page.contains("/model default worker 1 antigravity gemini-4-pro"),
            "{page}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker antigravity gemini-4-pro",
        ));
        screen.drain_all();

        let worker = &screen.tabs[0].config.roles.worker;
        let lane = &screen.tabs[0].config.lanes[&worker[0]];
        assert_eq!(lane.harness, onerig_core::config::HarnessKind::Agy);
        assert_eq!(lane.mode, onerig_core::config::Mode::Handover);
        assert_eq!(lane.model.as_deref(), Some("gemini-4-pro"));
    }

    #[test]
    fn a_phone_session_save_that_a_reopen_would_ignore_is_refused() {
        let mut case = fixture(vec![]);
        crate::chat::test_support::command_chain_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model session worker claude opus high",
        ));
        screen.drain_all();

        assert!(screen.tabs[0].session_models.is_none());
        assert!(
            SessionDir::open(&case.base.main_repo, "s1")
                .unwrap()
                .read_models(true)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            screen.tabs[0].config.lanes["wc"].model.as_deref(),
            Some("sonnet")
        );
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("cannot save session models"), "{sent}");
        assert!(!sent.contains("/model reset restores"), "{sent}");
    }

    #[test]
    fn a_remote_model_choice_saves_the_first_lane_and_keeps_the_chain() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1", "s2"]);
        let path = screen.tabs[0].config_path.clone();
        let data = screen.tabs[0].data_home.clone();

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker opencode opencode-go/kimi-k3.1-pro",
        ));
        screen.drain_all();

        for tab in &screen.tabs {
            let worker = &tab.config.roles.worker;
            assert_eq!(worker.first().map(String::as_str), Some("w1"));
            assert_eq!(worker.last().map(String::as_str), Some("w2"));
            let lane = &tab.config.lanes[&worker[0]];
            assert_eq!(lane.model.as_deref(), Some("opencode-go/kimi-k3.1-pro"));
        }
        let revisions = onerig_core::config_history::list(&data, &path).unwrap();
        assert_eq!(
            revisions[0].summary,
            "worker #1: opencode opencode-go/kimi-k3.1-pro (from remote control)"
        );
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("you (remote): /model worker opencode opencode-go/kimi-k3.1-pro"),
            "{lines}"
        );
        assert_eq!(
            lines
                .matches("you (remote): /model worker opencode opencode-go/kimi-k3.1-pro")
                .count(),
            1,
            "{lines}"
        );
        let queued = outbound_all(&out);
        let sent = queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            sent.contains(
                "saved config: worker #1: opencode opencode-go/kimi-k3.1-pro (from remote control)"
            ),
            "{sent}"
        );
        assert!(
            sent.contains("/config undo on the screen reverts it"),
            "{sent}"
        );
        assert_eq!(
            offer_choices(&queued),
            ["1. w1", "2. w2", "+ add fallback", "← roles"]
        );
    }

    #[test]
    fn a_remote_planner_choice_keeps_its_effort_and_ultracode() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, _out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model planner claude sonnet high",
        ));
        screen.drain_all();

        let tab = &screen.tabs[0].config;
        let lane = &tab.lanes[&tab.roles.planner[0]];
        assert_eq!(lane.model.as_deref(), Some("sonnet"));
        assert_eq!(lane.effort, Some(onerig_core::config::Effort::High));
        assert!(lane.ultracode);
    }

    #[test]
    fn tapping_a_model_choice_saves_it_and_answers_the_tap_first() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker opencode"));
        screen.drain_all();
        let group_offer = offer_in(&screen, None);
        let groups = offer_choices(&outbound_all(&out));
        let picked_group = groups.iter().position(|g| g == "opencode-go").unwrap() + 1;
        let _ = out.try_iter().count();

        screen.inject_remote_update(update_tap(
            700,
            800,
            "private",
            &format!("{} {picked_group}", group_offer.id),
        ));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let labels = offer_choices(&outbound_all(&out));
        let picked = labels
            .iter()
            .position(|label| label == "kimi-k3.1-pro")
            .unwrap()
            + 1;
        let _ = out.try_iter().count();

        screen.inject_remote_update(update_tap(
            700,
            800,
            "private",
            &format!("{} {picked}", offer.id),
        ));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            queued.first().cloned(),
            Some(Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: None,
            })
        );
        let worker = &screen.tabs[0].config.roles.worker;
        assert_eq!(
            screen.tabs[0].config.lanes[&worker[0]].model.as_deref(),
            Some("opencode-go/kimi-k3.1-pro")
        );
    }

    #[test]
    fn a_model_the_provider_does_not_list_is_refused_and_saves_nothing() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        let before = screen.tabs[0].config.clone();

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker opencode nope",
        ));
        screen.drain_all();

        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains(
                "no model nope for opencode; /model default worker 1 opencode lists them"
            ),
            "{sent}"
        );
        assert_eq!(screen.tabs[0].config, before);
    }

    #[test]
    fn a_model_change_is_refused_while_work_or_a_picker_holds_the_screen() {
        let command = "/model worker opencode opencode-go/kimi-k3.1-pro";

        let mut case = fixture(vec![]);
        model_config(&mut case);
        let before = case.base.config.clone();
        let (mut target_busy, out) = model_screen(&case, &["s1", "s2"]);
        target_busy.tabs[0].chat.main_busy = Some("plan".into());
        target_busy.inject_remote_update(update_text(700, 800, "private", command));
        target_busy.drain_all();
        assert_eq!(target_busy.tabs[0].config, before);
        let queued = outbound_all(&out);
        let sent = queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(sent.contains("busy: plan — wait or /stop it"), "{sent}");
        assert!(offer_choices(&queued).is_empty(), "{queued:?}");

        let mut case = fixture(vec![]);
        model_config(&mut case);
        let before = case.base.config.clone();
        let (mut other_busy, out) = model_screen(&case, &["s3", "s4"]);
        other_busy.tabs[1].chat.main_busy = Some("run".into());
        other_busy.inject_remote_update(update_text(700, 800, "private", command));
        other_busy.drain_all();
        assert_eq!(other_busy.tabs[0].config, before);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("busy: tab 2 works"), "{sent}");

        let mut case = fixture(vec![]);
        model_config(&mut case);
        let before = case.base.config.clone();
        let (mut picker_open, out) = model_screen(&case, &["s5"]);
        picker_open.tabs[0]
            .chat
            .open_picker(&picker_open.base.config);
        picker_open.inject_remote_update(update_text(700, 800, "private", command));
        picker_open.drain_all();
        assert_eq!(picker_open.tabs[0].config, before);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("the model picker is open on the screen"),
            "{sent}"
        );
    }

    #[test]
    fn per_topic_session_model_override_saves_independently_reopens_and_resets() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let tabs = open(&case, &["s1", "s2"]);
        let mut screen = Screen::new(case.base.clone(), tabs);
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.remote.as_mut().unwrap().topics = Some(true);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s1");
        map_topic_on(&mut screen, &case.base.main_repo, 67, "s2");
        screen.refresh_remote_taps();

        // Another tab working must not block a session-scoped /model edit.
        screen.tabs[1].chat.main_busy = Some("run".into());

        screen.inject_remote_update(update_in_topic("/model", 66));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Choices { text, .. } if text.contains("scope: this session")
            )),
            "{queued:?}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_in_topic("/model worker claude sonnet high", 66));
        screen.drain_all();
        assert!(screen.tabs[0].session_models.is_some());
        assert_eq!(
            screen.tabs[0].config.lanes[&screen.tabs[0].config.roles.worker[0]].harness,
            onerig_core::config::HarnessKind::Claude
        );
        assert_eq!(
            screen.tabs[0].config.lanes[&screen.tabs[0].config.roles.worker[0]]
                .model
                .as_deref(),
            Some("sonnet")
        );
        assert!(screen.tabs[1].session_models.is_none());
        assert_eq!(
            screen.tabs[1].config.roles.worker,
            screen.base.config.roles.worker
        );

        // Closing the tab and messaging its topic reopens with models.toml intact.
        screen.tabs[1].chat.main_busy = None;
        assert_eq!(screen.close_tab(0), CloseOutcome::Closed);
        // Retry briefly if a parallel test child inherited the lock fd, as the screen-side twin does.
        let start = std::time::Instant::now();
        let reopened = loop {
            screen.inject_remote_update(update_in_topic("/stop", 66));
            screen.drain_all();
            if let Some(index) = screen.tabs.iter().position(|tab| tab.session_id() == "s1") {
                break index;
            }
            let sent = outbound_text(&out).join("\n");
            assert!(
                sent.contains("is open in another onerig"),
                "s1 did not reopen: {sent}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "s1 did not reopen: {sent}"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(screen.tabs[reopened].session_models.is_some());
        assert_eq!(
            screen.tabs[reopened].config.lanes[&screen.tabs[reopened].config.roles.worker[0]]
                .model
                .as_deref(),
            Some("sonnet")
        );

        // /model reset clears the per-session override back to default.
        screen.inject_remote_update(update_in_topic("/model reset", 66));
        screen.drain_all();
        assert!(screen.tabs[reopened].session_models.is_none());
        assert_eq!(
            screen.tabs[reopened].config.roles.worker,
            screen.base.config.roles.worker
        );
    }

    fn tap_label(screen: &mut Screen, out: &Receiver<Outbound>, thread: Option<i64>, label: &str) {
        let offer = offer_in(screen, thread);
        let labels = offer_choices(&outbound_all(out));
        let picked = labels
            .iter()
            .position(|item| item == label)
            .unwrap_or_else(|| panic!("no button {label:?} in {labels:?}"))
            + 1;
        let data = format!("{} {picked}", offer.id);
        let update = match thread {
            Some(id) => tap_in_topic(id, &data),
            None => update_tap(700, 800, "private", &data),
        };
        screen.inject_remote_update(update);
        screen.drain_all();
    }

    #[test]
    fn adding_a_fallback_by_tapping_saves_slot_two_and_three_and_refreshes_chain() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        let first_name = screen.base.config.roles.worker[0].clone();
        let first_model = screen.base.config.lanes[&first_name].model.clone();

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker"));
        screen.drain_all();
        tap_label(&mut screen, &out, None, "+ add fallback");
        let queued = outbound_all(&out);
        let add_text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            add_text.contains("worker: add fallback lane (#3)"),
            "{add_text}"
        );
        screen.inject_remote_update(update_tap(
            700,
            800,
            "private",
            &format!(
                "{} {}",
                offer_in(&screen, None).id,
                offer_choices(&queued)
                    .iter()
                    .position(|item| item == "Claude Code")
                    .unwrap()
                    + 1
            ),
        ));
        screen.drain_all();
        tap_label(&mut screen, &out, None, "sonnet");
        tap_label(&mut screen, &out, None, "high");

        let queued = outbound_all(&out);
        let worker = &screen.tabs[0].config.roles.worker;
        assert_eq!(worker.len(), 3);
        assert_eq!(worker[0], first_name);
        assert_eq!(screen.tabs[0].config.lanes[&worker[0]].model, first_model);
        let added = &screen.tabs[0].config.lanes[&worker[2]];
        assert_eq!(added.harness, onerig_core::config::HarnessKind::Claude);
        assert_eq!(added.model.as_deref(), Some("sonnet"));
        assert_eq!(added.effort, Some(onerig_core::config::Effort::High));
        assert_eq!(
            offer_choices(&queued),
            [
                "1. w1".to_string(),
                "2. w2".to_string(),
                format!("3. {}", worker[2]),
                "+ add fallback".to_string(),
                "← roles".to_string(),
            ]
        );
        let saved_text = queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            saved_text.contains("worker added #3: claude sonnet (high)"),
            "{saved_text}"
        );
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert_eq!(
            lines
                .matches("you (remote): /model default worker add claude sonnet high")
                .count(),
            1,
            "{lines}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker add opencode opencode-go kimi-k3.1-pro",
        ));
        screen.drain_all();
        assert_eq!(screen.tabs[0].config.roles.worker.len(), 4);
        assert_eq!(
            screen.tabs[0].config.lanes[&screen.tabs[0].config.roles.worker[3]]
                .model
                .as_deref(),
            Some("opencode-go/kimi-k3.1-pro")
        );
    }

    #[test]
    fn adding_a_fallback_in_a_topic_stays_in_session_scope() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let tabs = open(&case, &["s1"]);
        let mut screen = Screen::new(case.base.clone(), tabs);
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.remote.as_mut().unwrap().topics = Some(true);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s1");
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_in_topic("/model worker", 66));
        screen.drain_all();
        tap_label(&mut screen, &out, Some(66), "+ add fallback");
        tap_label(&mut screen, &out, Some(66), "Claude Code");
        tap_label(&mut screen, &out, Some(66), "sonnet");
        tap_label(&mut screen, &out, Some(66), "medium");

        assert_eq!(screen.base.config.roles.worker.len(), 2);
        assert_eq!(screen.tabs[0].config.roles.worker.len(), 3);
        let third = &screen.tabs[0].config.roles.worker[2];
        assert_eq!(
            screen.tabs[0].config.lanes[third].model.as_deref(),
            Some("sonnet")
        );
        assert!(screen.tabs[0].session_models.is_some());
    }

    #[test]
    fn editing_slot_two_leaves_slot_one_and_adding_works_after_a_fake_lane() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker 2 claude sonnet medium",
        ));
        screen.drain_all();
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("worker #2: w2 [fake] — change it on the screen"),
            "{sent}"
        );

        let mut editable = fixture(vec![]);
        model_config(&mut editable);
        let w1 = editable.base.config.lanes["w1"].clone();
        editable.base.config.lanes.insert("w2".to_string(), w1);
        let (mut screen, out) = model_screen(&editable, &["s2"]);
        let first_name = screen.base.config.roles.worker[0].clone();
        let first_model = screen.base.config.lanes[&first_name].model.clone();

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker 2 claude sonnet medium",
        ));
        screen.drain_all();
        let worker = &screen.tabs[0].config.roles.worker;
        assert_eq!(worker[0], first_name);
        assert_eq!(screen.tabs[0].config.lanes[&worker[0]].model, first_model);
        assert_eq!(
            screen.tabs[0].config.lanes[&worker[1]].model.as_deref(),
            Some("sonnet")
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model reviewer add claude sonnet low",
        ));
        screen.drain_all();
        let reviewer = &screen.tabs[0].config.roles.reviewer;
        assert_eq!(reviewer.len(), 2);
        assert_eq!(reviewer[0], "review");
        assert_eq!(
            screen.tabs[0].config.lanes[&reviewer[1]].model.as_deref(),
            Some("sonnet")
        );

        // Editing slot 2 on planner/lead works through the same path once present.
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model lead add claude sonnet high",
        ));
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model lead 2 claude haiku low",
        ));
        screen.drain_all();
        let lead = &screen.tabs[0].config.roles.lead;
        assert_eq!(lead.len(), 2);
        assert_eq!(
            screen.tabs[0].config.lanes[&lead[1]].model.as_deref(),
            Some("haiku")
        );
    }

    #[test]
    fn out_of_range_model_slot_is_refused_without_changing_config() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        let before = screen.tabs[0].config.clone();

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 3"));
        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 9"));
        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            "/model worker 9 claude sonnet high",
        ));
        screen.drain_all();

        assert_eq!(screen.tabs[0].config, before);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("worker has no lane #3 (chain has 2); /model default worker lists them"),
            "{sent}"
        );
        assert_eq!(
            sent.matches("worker has no lane #9 (chain has 2); /model default worker lists them")
                .count(),
            2,
            "{sent}"
        );
        assert!(!sent.contains("change it on the screen"), "{sent}");
    }

    #[test]
    fn unmapped_topic_opens_tab_only_for_session_scoped_chain_commands() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(topic_created(95, true));
        screen.inject_remote_update(update_in_topic("/model worker", 95));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 1);
        let queued = outbound_all(&out);
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Choices { text, .. }
                    if text.contains("worker fail-over chain (default config):")
            )),
            "{queued:?}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_in_topic("/model session worker", 95));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        let queued = outbound_all(&out);
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Choices { text, .. }
                    if text.contains("worker fail-over chain (this session):")
            )),
            "{queued:?}"
        );
    }

    #[test]
    fn reordering_and_removing_chain_lanes_by_tapping_saves_and_refreshes_chain() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker"));
        screen.drain_all();
        tap_label(&mut screen, &out, None, "1. w1");
        tap_label(&mut screen, &out, None, "↓ move down");

        assert_eq!(screen.base.config.roles.worker, ["w2", "w1"]);
        assert_eq!(screen.tabs[0].config.roles.worker, ["w2", "w1"]);
        let queued = outbound_all(&out);
        let refreshed = offer_choices(&queued);
        assert_eq!(refreshed, ["1. w2", "2. w1", "+ add fallback", "← roles"]);
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert_eq!(
            lines
                .matches("you (remote): /model default worker 1 down")
                .count(),
            1,
            "{lines}"
        );

        let second = refreshed.iter().position(|label| label == "2. w1").unwrap() + 1;
        screen.inject_remote_update(update_tap(
            700,
            800,
            "private",
            &format!("{} {second}", offer_in(&screen, None).id),
        ));
        screen.drain_all();
        tap_label(&mut screen, &out, None, "↑ move up");
        assert_eq!(screen.base.config.roles.worker, ["w1", "w2"]);

        tap_label(&mut screen, &out, None, "2. w2");
        tap_label(&mut screen, &out, None, "remove");
        assert_eq!(screen.base.config.roles.worker, ["w1"]);
        assert_eq!(
            offer_choices(&outbound_all(&out)),
            ["1. w1", "+ add fallback", "← roles"]
        );
    }

    #[test]
    fn reordering_and_removing_in_a_topic_stays_in_session_scope() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let tabs = open(&case, &["s1"]);
        let mut screen = Screen::new(case.base.clone(), tabs);
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.remote.as_mut().unwrap().topics = Some(true);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s1");
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_in_topic("/model worker 2 up", 66));
        screen.drain_all();
        assert_eq!(screen.base.config.roles.worker, ["w1", "w2"]);
        assert_eq!(screen.tabs[0].config.roles.worker, ["w2", "w1"]);
        assert!(screen.tabs[0].session_models.is_some());

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_in_topic("/model worker 2 remove", 66));
        screen.drain_all();
        assert_eq!(screen.base.config.roles.worker, ["w1", "w2"]);
        assert_eq!(screen.tabs[0].config.roles.worker, ["w2"]);
    }

    #[test]
    fn chain_edit_refuses_invalid_moves_out_of_range_and_busy_screen() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, out) = model_screen(&case, &["s1"]);
        let before = screen.tabs[0].config.clone();

        for cmd in [
            "/model worker 1 up",
            "/model worker 2 down",
            "/model reviewer 1 remove",
            "/model worker 9 remove",
        ] {
            screen.inject_remote_update(update_text(700, 800, "private", cmd));
        }
        screen.drain_all();
        assert_eq!(screen.tabs[0].config, before);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("worker #1 is already first"), "{sent}");
        assert!(sent.contains("worker #2 is already last"), "{sent}");
        assert!(
            sent.contains("at least one active lane must remain"),
            "{sent}"
        );
        assert!(
            sent.contains("worker has no lane #9 (chain has 2); /model default worker lists them"),
            "{sent}"
        );
        assert!(!sent.contains("worker order:"), "{sent}");

        let _ = out.try_iter().count();
        screen.tabs[0].chat.main_busy = Some("plan".into());
        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 2 up"));
        screen.drain_all();
        assert_eq!(screen.tabs[0].config, before);
        let queued = outbound_all(&out);
        let sent = queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(sent.contains("busy: plan — wait or /stop it"), "{sent}");
        assert!(offer_choices(&queued).is_empty(), "{queued:?}");

        let _ = out.try_iter().count();
        screen.tabs[0].chat.main_busy = None;
        screen.tabs[0].chat.open_picker(&screen.base.config);
        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 2 up"));
        screen.drain_all();
        assert_eq!(screen.tabs[0].config, before);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("the model picker is open on the screen"),
            "{sent}"
        );
    }

    #[test]
    fn screen_only_lane_in_a_multi_lane_chain_can_be_reordered_and_removed() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        case.base.config.lanes.get_mut("w1").unwrap().base_url =
            Some("http://127.0.0.1:3425".to_string());
        let (mut screen, out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/model worker 1"));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["↓ move down", "remove"]);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains("change its model on the screen, or reorder/remove here:"),
            "{text}"
        );

        screen.inject_remote_update(update_tap(
            700,
            800,
            "private",
            &format!("{} 1", offer_in(&screen, None).id),
        ));
        screen.drain_all();
        assert_eq!(screen.base.config.roles.worker, ["w2", "w1"]);

        tap_label(&mut screen, &out, None, "2. w1");
        tap_label(&mut screen, &out, None, "remove");
        assert_eq!(screen.base.config.roles.worker, ["w2"]);
    }

    #[test]
    fn unmapped_topic_opens_tab_only_for_session_chain_edit() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let (mut screen, _out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(topic_created(95, true));
        screen.inject_remote_update(update_in_topic("/model default worker 2 up", 95));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 1);
        assert_eq!(screen.base.config.roles.worker, ["w2", "w1"]);

        screen.inject_remote_update(update_in_topic("/model session worker 2 up", 95));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].config.roles.worker, ["w1", "w2"]);
        assert_eq!(screen.base.config.roles.worker, ["w2", "w1"]);
    }

    #[test]
    fn a_bare_tab_offers_every_tab_to_the_phone_and_the_page() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();
        let state = screen.install_test_web(
            crate::remote::WebConfig {
                listen: "127.0.0.1:8765".to_string(),
                host_names: Vec::new(),
                lanes: Vec::new(),
                allow_any_address: false,
            },
            &case.base.data_home,
        );

        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["1. s1 *", "2. s2"]);
        let page = state.lock().unwrap().outbound_texts();
        assert_eq!(
            page,
            [
                "send the next messages to which tab? (* is the target now)\n1. s1 *: /tab 1\n2. s2: /tab 2"
            ]
        );
    }

    #[test]
    fn tapping_a_tab_choice_moves_the_target_and_answers_the_tap() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let _ = out.try_iter().count();

        let data = format!("{} 2", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /tab 2"), "{lines}");
        assert_eq!(screen.remote_target, 1);
        let queued = outbound_all(&out);
        assert_eq!(
            queued.first().cloned(),
            Some(Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: None,
            })
        );
    }

    #[test]
    fn tapping_the_same_choice_again_is_answered_as_old() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let data = format!("{} 2", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();
        let _ = out.try_iter().count();

        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            queued,
            vec![Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: Some(OLD_TAP.to_string()),
            }]
        );
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert_eq!(lines.matches("you (remote): /tab 2").count(), 1, "{lines}");
    }

    #[test]
    fn a_tap_after_retrying_or_a_new_tab_is_old() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let _ = out.try_iter().count();
        screen.inject_remote_state(STATE_RETRYING);
        screen.drain_all();

        let data = format!("{} 1", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: Some(OLD_TAP.to_string()),
            }),
            "{queued:?}"
        );
        assert_eq!(screen.remote_target, 0);
        assert!(
            !screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("you (remote): /tab 1")
        );

        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();
        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let _ = out.try_iter().count();
        screen
            .handle_action_on(0, CommandAction::NewTab(None))
            .unwrap();

        let data = format!("{} 1", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: Some(OLD_TAP.to_string()),
            }),
            "{queued:?}"
        );
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn a_tap_during_a_raw_session_says_remote_control_is_paused() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let _ = out.try_iter().count();

        let data = format!("{} 2", offer.id);
        screen.inject_remote_update(update_tap(700, 800, "private", &data));
        screen.decline_queued_remote();

        let queued = outbound_all(&out);
        assert_eq!(
            queued,
            vec![Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: Some(PAUSED_TAP.to_string()),
            }]
        );
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn a_bare_go_offers_the_waiting_plan_or_says_there_is_none() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/go"));
        screen.drain_all();

        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("no plan is waiting in tab 1"), "{sent}");

        screen.tabs[0].chat.waiting_plan = Some(proposal());
        screen.tabs[0].chat.waiting_plan_id = Some("abcd".into());
        screen.tabs[0].runner = None;
        screen.inject_remote_update(update_text(700, 800, "private", "/go"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(offer_choices(&queued), ["approve plan abcd"]);
    }

    #[test]
    fn a_paired_owner_sending_pair_is_told_it_is_not_a_remote_command() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/pair 123456"));
        screen.drain_all();

        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("not from remote control"), "{sent}");
    }

    #[test]
    fn hidden_characters_from_the_phone_reach_no_agent_and_the_phone_is_told() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        let text = "/btw why\u{E0072}\u{E006D}?";
        screen.inject_remote_update(update_text(700, 800, "private", text));
        screen.drain_all();

        let recorded = format!("{:?}", screen.tabs[0].session.read_transcript().unwrap());
        assert!(recorded.contains("why?"), "{recorded}");
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("took 2 hidden characters"), "{sent}");
    }

    #[test]
    fn a_bare_btw_from_the_phone_answers_with_its_usage_and_runs_nothing() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/btw"));
        screen.drain_all();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("usage: /btw <question>"), "{lines}");
        assert!(screen.tabs[0].chat.main_busy.is_none());
        assert!(!screen.tabs[0].chat.side_busy);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("usage: /btw <question>"), "{sent}");
    }

    #[test]
    fn pairing_from_the_phone_queues_the_menu_for_that_chat() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out =
            screen.install_test_remote(RemoteConfig::default(), case.base.remote_path.clone());

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Pair))
            .unwrap();
        let code = screen.remote_pairing_code().unwrap();
        screen.inject_remote_update(update_text(700, 800, "private", &format!("/pair {code}")));
        screen.drain_all();

        let queued: Vec<Outbound> = out.try_iter().collect();
        assert!(
            queued.contains(&Outbound::Commands { chat_id: 700 }),
            "{queued:?}"
        );
    }

    #[test]
    fn pairing_from_the_phone_writes_both_ids_and_unpair_removes_them() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.install_test_remote(RemoteConfig::default(), case.base.remote_path.clone());

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Pair))
            .unwrap();
        let code = screen.remote_pairing_code().unwrap();
        assert_eq!(code.len(), 6);
        screen.inject_remote_update(update_text(700, 800, "private", &format!("/pair {code}")));
        screen.drain_all();

        let config = crate::remote::load(&case.base.remote_path).unwrap();
        let telegram = config.telegram.unwrap();
        assert_eq!((telegram.chat_id, telegram.user_id), (700, 800));
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("remote paired with Owner")
        );

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Unpair))
            .unwrap();
        assert!(
            crate::remote::load(&case.base.remote_path)
                .unwrap()
                .telegram
                .is_none()
        );
    }

    #[test]
    fn an_open_pairing_offer_still_answers_the_paired_owner() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Pair))
            .unwrap();

        screen.inject_remote_update(update_text(700, 800, "private", "/status"));
        screen.drain_all();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("tabs:"), "{lines}");
        assert!(screen.remote_pairing_code().is_some());
    }

    #[test]
    fn a_group_chat_cannot_pair() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.install_test_remote(RemoteConfig::default(), case.base.remote_path.clone());
        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Pair))
            .unwrap();
        let code = screen.remote_pairing_code().unwrap();

        screen.inject_remote_update(update_text(700, 800, "group", &format!("/pair {code}")));
        screen.drain_all();

        assert!(
            crate::remote::load(&case.base.remote_path)
                .unwrap()
                .telegram
                .is_none()
        );
        assert!(screen.tabs[0].chat.lines.join("\n").contains("wrong code"));
    }

    #[test]
    fn no_token_means_remote_is_off_and_says_so() {
        let case = fixture(vec![]);
        crate::remote::save(&case.base.remote_path, &paired_remote()).unwrap();
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen.start_remote_with_token(None);

        assert!(screen.remote.is_none());
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("ONERIG_TELEGRAM_TOKEN is not set"),
            "{lines}"
        );
        assert!(
            lines.contains("quit and start onerig with your bot token"),
            "{lines}"
        );
    }

    #[test]
    fn remote_status_without_a_remote_file_says_not_configured() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let before = screen.tabs[0].chat.lines.len();

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();

        let header = screen.remote_status_header();
        assert_eq!(
            header.first().map(String::as_str),
            Some("remote control is not configured")
        );
        assert_eq!(
            screen.tabs[0].chat.lines[before],
            "onerig  remote control is not configured"
        );
        assert!(
            !screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("ONERIG_TELEGRAM_TOKEN")
        );
    }

    #[test]
    fn remote_status_with_only_a_web_page_says_off_without_the_token() {
        let case = fixture(vec![]);
        std::fs::write(&case.base.remote_path, "[web]\nlisten = \"127.0.0.1:0\"\n").unwrap();
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let before = screen.tabs[0].chat.lines.len();

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();

        let header = screen.remote_status_header();
        assert_eq!(
            header.first().map(String::as_str),
            Some("remote control is off")
        );
        assert_eq!(
            screen.tabs[0].chat.lines[before],
            "onerig  remote control is off"
        );
        assert!(
            !header
                .iter()
                .any(|line| line.contains("ONERIG_TELEGRAM_TOKEN")),
            "{header:?}"
        );
    }

    #[test]
    fn remote_status_with_a_paired_telegram_and_no_token_says_how_to_fix_it() {
        let case = fixture(vec![]);
        crate::remote::save(&case.base.remote_path, &paired_remote()).unwrap();
        let screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        let header = screen.remote_status_header();

        let status = header.first().map(String::as_str).unwrap();
        assert_eq!(status, format!("remote control is off: {TOKEN_MISSING}"));
        assert!(status.contains("quit and start onerig"), "{status}");
    }

    #[test]
    fn pairing_without_a_token_says_how_to_fix_it() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Pair))
            .unwrap();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains(
                "remote control is off: ONERIG_TELEGRAM_TOKEN is not set; onerig reads it only at start"
            ),
            "{lines}"
        );
        assert!(lines.contains("quit and start onerig"), "{lines}");
    }

    #[test]
    fn pairing_with_only_a_web_page_says_the_telegram_token_is_missing() {
        let case = fixture(vec![]);
        std::fs::write(&case.base.remote_path, "[web]\nlisten = \"127.0.0.1:0\"\n").unwrap();
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.start_remote();
        assert!(screen.remote.as_ref().is_some_and(RemoteControl::web_live));

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Pair))
            .unwrap();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("telegram control is off:"), "{lines}");
        assert!(lines.contains("quit and start onerig"), "{lines}");
        screen.stop_remote();
        std::thread::sleep(Duration::from_millis(300));
    }

    #[test]
    fn no_remote_file_says_nothing_about_remote() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let before = screen.tabs[0].chat.lines.clone();

        screen.start_remote_with_token(None);

        assert_eq!(screen.tabs[0].chat.lines, before);
        assert!(screen.remote.is_none());
    }

    #[test]
    fn the_remote_status_lists_tabs_and_counts_ignored_messages() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 999, "private", "hello"));
        screen.inject_remote_update(update_text(700, 800, "private", "/status"));
        screen.drain_all();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("remote: telegram"), "{lines}");
        assert!(lines.contains("remote target: tab 1"), "{lines}");
        assert!(lines.contains("remote: 1 messages ignored"), "{lines}");
        assert!(lines.contains("tabs:"), "{lines}");
        assert!(lines.contains("s1"), "{lines}");
    }

    #[test]
    fn an_update_result_is_said_in_the_active_tab_and_sent_with_its_target() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.update_result = Some("updated onerig from 0.2.8 to 0.2.9".into());

        screen.report_update_result();

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("updated onerig from 0.2.8 to 0.2.9"),
            "{lines}"
        );
        assert_eq!(
            outbound_text(&out),
            vec!["updated onerig from 0.2.8 to 0.2.9\nyour messages go to tab 1"]
        );

        screen.update_result = None;
        screen.report_update_result();
        assert!(outbound_text(&out).is_empty());
    }

    #[test]
    fn remote_states_change_the_badge_and_a_stop_says_why() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_state(STATE_POLLING);
        screen.drain_all();
        assert_eq!(
            screen.remote.as_ref().unwrap().badge(),
            Some(RemoteBadge::Telegram)
        );

        screen.inject_remote_state(STATE_RETRYING);
        screen.drain_all();
        assert_eq!(
            screen.remote.as_ref().unwrap().badge(),
            Some(RemoteBadge::Retrying)
        );

        screen.inject_remote_state("the Telegram token was refused");
        screen.drain_all();
        assert!(screen.remote.as_ref().unwrap().badge().is_none());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("the Telegram token was refused")
        );
    }

    #[test]
    fn remote_off_stops_the_badge_and_ignores_later_updates() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Off))
            .unwrap();
        assert_eq!(screen.remote.as_ref().unwrap().badge(), None);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("remote control off until onerig restarts")
        );

        screen.inject_remote_state(STATE_POLLING);
        screen.inject_remote_update(update_text(700, 800, "private", "/status"));
        screen.drain_all();

        assert_eq!(screen.remote.as_ref().unwrap().badge(), None);
        assert!(
            !screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("remote: telegram")
        );
    }

    /// The binary under a cargo install root: `install_root` succeeds and
    /// nothing runs cargo.
    fn cargo_installed(case: &mut crate::chat::test_support::Fixture) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("onerig");
        std::fs::write(&exe, "").unwrap();
        std::fs::write(
            root.path().join(".crates2.json"),
            r#"{"installs":{"onerig 0.2.4 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        )
        .unwrap();
        case.base.exe = exe;
        root
    }

    fn updating_text() -> String {
        format!(
            "updating onerig {}; back in about a minute",
            env!("CARGO_PKG_VERSION")
        )
    }

    #[test]
    fn a_bare_update_offers_one_button_and_says_what_is_known() {
        let mut case = fixture(vec![]);
        let _root = cargo_installed(&mut case);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/update"));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            queued
                .iter()
                .filter(|outbound| matches!(outbound, Outbound::Choices { .. }))
                .count(),
            1
        );
        assert_eq!(offer_choices(&queued), ["update now"]);
        let text = queued
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains(&format!(
                "onerig {}; no newer version known",
                env!("CARGO_PKG_VERSION")
            )),
            "{text}"
        );

        screen.update_note = Some("9.9.9".to_string());
        screen.inject_remote_update(update_text(700, 800, "private", "/update"));
        screen.drain_all();

        let text = outbound_all(&out)
            .iter()
            .find_map(|outbound| match outbound {
                Outbound::Choices { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(
            text.contains(&format!(
                "onerig {}; 9.9.9 is out",
                env!("CARGO_PKG_VERSION")
            )),
            "{text}"
        );
    }

    #[test]
    fn update_now_closes_the_screen_and_tells_the_phone_first() {
        let mut case = fixture(vec![]);
        let _root = cargo_installed(&mut case);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 1;
        screen.remote_target = 0;
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_text(700, 800, "private", "/update now"));
        screen.drain_all();

        assert!(screen.quit_pending);
        assert_eq!(
            screen.exit,
            crate::chat::ChatExit::Update {
                sessions: vec!["s2".into(), "s1".into()],
                from_remote: true,
            }
        );
        assert_eq!(outbound_text(&out).join("\n"), updating_text());
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        assert!(!screen.apply_frame(&mut terminal, None).unwrap());
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /update now"), "{lines}");
    }

    #[test]
    fn tapping_the_update_button_answers_first_and_runs_update_now() {
        let mut case = fixture(vec![]);
        let _root = cargo_installed(&mut case);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.active = 0;
        screen.remote_target = 0;
        screen.refresh_remote_taps();
        screen.inject_remote_update(update_text(700, 800, "private", "/update"));
        screen.drain_all();
        let offer = offer_in(&screen, None);
        let _ = out.try_iter().count();

        screen.inject_remote_update(update_tap(700, 800, "private", &format!("{} 1", offer.id)));
        screen.drain_all();

        let queued = outbound_all(&out);
        assert_eq!(
            queued.first().cloned(),
            Some(Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: None,
            })
        );
        assert!(screen.quit_pending);
        assert!(matches!(
            screen.exit,
            crate::chat::ChatExit::Update {
                from_remote: true,
                ..
            }
        ));
        let texts: Vec<String> = queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(texts.join("\n"), updating_text());
    }

    #[test]
    fn update_now_is_refused_while_work_or_a_picker_holds_the_screen() {
        let mut case = fixture(vec![]);
        let _root = cargo_installed(&mut case);

        let mut target_busy = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let out = target_busy.install_test_remote(paired_remote(), case.base.remote_path.clone());
        target_busy.active = 0;
        target_busy.remote_target = 0;
        target_busy.refresh_remote_taps();
        target_busy.tabs[0].chat.main_busy = Some("plan".into());
        target_busy.inject_remote_update(update_text(700, 800, "private", "/update now"));
        target_busy.drain_all();
        assert!(!target_busy.quit_pending);
        assert_eq!(target_busy.exit, crate::chat::ChatExit::Quit);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("busy: plan — wait or /stop it"), "{sent}");

        let mut other_busy = Screen::new(case.base.clone(), open(&case, &["s3", "s4"]));
        let out = other_busy.install_test_remote(paired_remote(), case.base.remote_path.clone());
        other_busy.active = 0;
        other_busy.remote_target = 0;
        other_busy.refresh_remote_taps();
        other_busy.tabs[1].chat.main_busy = Some("run".into());
        other_busy.inject_remote_update(update_text(700, 800, "private", "/update now"));
        other_busy.drain_all();
        assert!(!other_busy.quit_pending);
        assert_eq!(other_busy.exit, crate::chat::ChatExit::Quit);
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("busy: tab 2 works"), "{sent}");

        let mut picker_open = Screen::new(case.base.clone(), open(&case, &["s5"]));
        let out = picker_open.install_test_remote(paired_remote(), case.base.remote_path.clone());
        picker_open.active = 0;
        picker_open.remote_target = 0;
        picker_open.refresh_remote_taps();
        picker_open.tabs[0]
            .chat
            .open_picker(&picker_open.base.config);
        picker_open.inject_remote_update(update_text(700, 800, "private", "/update now"));
        picker_open.drain_all();
        assert!(!picker_open.quit_pending);
        assert_eq!(picker_open.exit, crate::chat::ChatExit::Quit);
        let sent = outbound_text(&out).join("\n");
        assert!(
            sent.contains("the model picker is open on the screen"),
            "{sent}"
        );
    }

    #[test]
    fn update_now_without_a_cargo_install_tells_the_phone_the_screens_refusal() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());

        screen.inject_remote_update(update_text(700, 800, "private", "/update now"));
        screen.drain_all();

        assert!(!screen.quit_pending);
        assert_eq!(screen.exit, crate::chat::ChatExit::Quit);
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("not installed with cargo install"),
            "{lines}"
        );
        let sent = outbound_text(&out).join("\n");
        assert!(sent.contains("not installed with cargo install"), "{sent}");
    }

    #[test]
    fn poll_until_stops_at_the_first_true_look_or_after_the_last_poll() {
        let looks = std::cell::Cell::new(0);
        poll_until(
            || {
                looks.set(looks.get() + 1);
                false
            },
            3,
            Duration::ZERO,
        );
        assert_eq!(looks.get(), 3);

        looks.set(0);
        poll_until(
            || {
                looks.set(looks.get() + 1);
                looks.get() == 2
            },
            3,
            Duration::ZERO,
        );
        assert_eq!(looks.get(), 2);
    }

    #[test]
    fn shutdown_waits_for_the_sender_only_when_an_update_closes_the_screen() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        screen.exit = crate::chat::ChatExit::Update {
            sessions: vec!["s1".into()],
            from_remote: true,
        };
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = tx.send(());
        });
        screen.remote.as_mut().unwrap().sender = Some(handle);

        let start = Instant::now();
        screen.shutdown();
        let elapsed = start.elapsed();

        assert!(
            elapsed >= Duration::from_millis(150),
            "shutdown returned before the sender ended: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(2_000),
            "shutdown waited too long: {elapsed:?}"
        );
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok());

        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        let finished = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&finished);
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            done.store(true, Ordering::Relaxed);
        });
        screen.remote.as_mut().unwrap().sender = Some(handle);

        let start = Instant::now();
        screen.shutdown();
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_millis(500),
            "a normal quit waited for the sender: {elapsed:?}"
        );
        assert!(!finished.load(Ordering::Relaxed));
    }

    #[test]
    fn quitting_does_not_join_the_remote_threads() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            let _ = tx.send(());
        });
        screen.remote.as_mut().unwrap()._threads.push(handle);

        let start = Instant::now();
        screen.shutdown();
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_millis(500),
            "shutdown waited: {elapsed:?}"
        );
        let handle = screen.remote.as_mut().unwrap()._threads.pop().unwrap();
        handle.join().unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn me_is_drained_before_an_update_that_came_with_it() {
        let case = fixture(vec![]);
        let (mut screen, _out) = model_screen(&case, &["s1"]);

        screen.inject_remote_update(update_in_topic("/stop", 55));
        screen.inject_bot_event(BotEvent::Me {
            topics: true,
            username: Some("onerig_bot".into()),
        });
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2, "the update saw topic mode on");
        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /stop"), "{lines}");
    }

    #[test]
    fn a_bot_event_alone_is_a_change_to_draw() {
        let case = fixture(vec![]);
        let (mut screen, _out) = model_screen(&case, &["s1"]);
        assert!(!screen.drain_remote());

        screen.inject_bot_event(BotEvent::Me {
            topics: false,
            username: None,
        });

        assert!(screen.drain_remote());
        assert_eq!(screen.remote.as_ref().unwrap().topics, Some(false));
        assert!(!screen.drain_remote());
    }

    #[test]
    fn settings_saved_switches_the_mode() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1"]);
        assert_eq!(screen.remote.as_ref().unwrap().topics, Some(true));

        screen.inject_bot_event(BotEvent::SettingsSaved {
            topics: false,
            ok: false,
        });
        screen.drain_all();
        assert_eq!(screen.remote.as_ref().unwrap().topics, Some(true));
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("the bot did not change its topic mode")
        );

        screen.inject_bot_event(BotEvent::SettingsSaved {
            topics: false,
            ok: true,
        });
        screen.drain_all();
        assert_eq!(screen.remote.as_ref().unwrap().topics, Some(false));
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("remote topics off")
        );

        screen.inject_bot_event(BotEvent::SettingsSaved {
            topics: true,
            ok: true,
        });
        screen.drain_all();
        assert_eq!(screen.remote.as_ref().unwrap().topics, Some(true));
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("remote topics on: each topic in the bot's chat is a session")
        );
    }

    #[test]
    fn remote_topics_on_and_off_queue_the_settings() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen
            .handle_action(CommandAction::Remote(RemoteAction::Topics(true)))
            .unwrap();
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::Settings { topics: true }),
            "{queued:?}"
        );
        assert_eq!(
            screen.remote.as_ref().unwrap().topics,
            Some(true),
            "on leaves the mode as the bot last said"
        );

        screen
            .handle_action(CommandAction::Remote(RemoteAction::Topics(false)))
            .unwrap();
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::Settings { topics: false }),
            "{queued:?}"
        );
        assert_eq!(screen.remote.as_ref().unwrap().topics, Some(false));

        let case = fixture(vec![]);
        let mut bare = Screen::new(case.base.clone(), open(&case, &["s1"]));
        bare.handle_action(CommandAction::Remote(RemoteAction::Topics(true)))
            .unwrap();
        let lines = bare.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("telegram control is not running"), "{lines}");

        let case = fixture(vec![]);
        let (mut stopped, _out) = topic_screen(&case, &["s1"]);
        stopped.remote.as_mut().unwrap().status = RemoteStatus::Off;
        stopped
            .handle_action(CommandAction::Remote(RemoteAction::Topics(true)))
            .unwrap();
        let lines = stopped.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("telegram control is not running"), "{lines}");
    }

    #[test]
    fn remote_status_shows_the_topic_mode_and_a_broken_map() {
        let case = fixture(vec![]);
        let (mut unknown, _out) = model_screen(&case, &["s1"]);
        unknown
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        let lines = unknown.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("topics: unknown: getMe has not answered yet"),
            "{lines}"
        );

        let case = fixture(vec![]);
        let (mut on, _out) = topic_screen(&case, &["s1"]);
        on.handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        let lines = on.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("topics: on"), "{lines}");

        let case = fixture(vec![]);
        let path = remote::topics_path(&case.base.remote_path);
        std::fs::write(&path, "not json").unwrap();
        let (mut broken, _out) = topic_screen(&case, &["s1"]);
        broken
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Status))
            .unwrap();
        let lines = broken.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("topic routing is off:"), "{lines}");

        broken.inject_remote_update(update_in_topic("/status", 55));
        broken.drain_all();
        assert_eq!(broken.tabs.len(), 1, "routing is off on a corrupt map");
        let lines = broken.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /status"), "{lines}");
    }

    #[test]
    fn a_message_outside_topics_goes_to_the_target_when_it_has_no_topic() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        screen.tabs[0].runner = None;

        screen.inject_remote_update(update_text(700, 800, "private", "please work"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("you (remote): please work"), "{lines}");
        let other = screen.tabs[1].chat.lines.join("\n");
        assert!(!other.contains("please work"), "{other}");
    }

    #[test]
    fn plain_text_outside_topics_is_refused_when_the_target_has_a_topic() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        screen.tabs[0].runner = None;
        map_topic_on(&mut screen, &case.base.main_repo, 55, "s1");

        for text in ["hello", "/stop", "/btw x", "/go abcd"] {
            screen.inject_remote_update(update_text(700, 800, "private", text));
            screen.drain_all();
            let lines = screen.tabs[0].chat.lines.join("\n");
            assert!(
                lines.contains("tab 1 has its own topic: https://t.me/onerig_bot/55"),
                "{text}: {lines}"
            );
        }
        assert!(screen.tabs[0].chat.main_busy.is_none());
        assert_eq!(screen.tabs.len(), 2);

        screen.inject_remote_update(update_text(700, 800, "private", "/status"));
        screen.drain_all();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("remote: telegram"), "{lines}");
    }

    #[test]
    fn a_remote_turn_acknowledges_start_then_sends_the_answer_in_its_topic() {
        let case = fixture(vec![json!({
            "lane": "plan",
            "outcome": { "type": "done", "text": "", "structured": {
                "reply": "Ready.", "goal": "", "tasks": []
            }}
        })]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        screen.tabs[1].config.run.mode = onerig_core::config::WorkMode::Pipeline;
        screen.inject_remote_update(update_in_topic("Status?", 66));
        screen.drain_remote();
        let in_topic = |text: &str, quiet| Outbound::Text {
            chat_id: 700,
            thread: Some(66),
            text: text.into(),
            quiet,
        };
        let texts = |queued: Vec<Outbound>| -> Vec<Outbound> {
            queued
                .into_iter()
                .filter(|outbound| matches!(outbound, Outbound::Text { .. }))
                .collect()
        };
        let before = texts(outbound_all(&out));
        screen.tabs[1].main_thread.take().unwrap().join().unwrap();
        screen.drain_all();
        assert_eq!(before, [in_topic("Working on it.", true)]);
        assert_eq!(texts(outbound_all(&out)), [in_topic("Ready.", false)]);
    }

    #[test]
    fn a_waiting_lead_and_an_answer_reach_their_own_topics() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 55, "s1");
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();

        screen.tabs[1].on_host_event(onerig_core::lead::HostEvent::Question {
            text: "Which branch?".into(),
            choices: vec!["main".into(), "dev".into()],
        });
        screen.tabs[0].append_record(TranscriptEntry::Planner {
            text: "done".into(),
            plan: None,
            btw: false,
        });
        screen.flush_question_offers();

        let queued = outbound_all(&out);
        assert_eq!(text_threads(&queued), [(Some(55), "done".into())]);
        let choices: Vec<(Option<i64>, String, Vec<String>)> = queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Choices {
                    thread,
                    text,
                    labels,
                    ..
                } => Some((*thread, text.clone(), labels.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            choices,
            [(
                Some(66),
                "Lead asks: Which branch?\nmain\ndev\nReply here to answer.".into(),
                vec!["main".into(), "dev".into()],
            )]
        );
    }

    #[test]
    fn a_tap_on_a_question_button_answers_with_its_words() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        screen.tabs[1].on_host_event(onerig_core::lead::HostEvent::Question {
            text: "Which branch?".into(),
            choices: vec!["main".into(), "dev".into()],
        });
        screen.flush_question_offers();
        let offer = offer_in(&screen, Some(66));
        let _ = outbound_all(&out);

        screen.inject_remote_update(tap_in_topic(66, &format!("{} 2", offer.id)));
        screen.drain_remote();

        // The tapped choice runs as the owner's text, and the question is
        // still open, so that text is the answer to it.
        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(lines.contains("you (remote): dev"), "{lines}");
        let queued = outbound_all(&out);
        assert!(
            queued
                .iter()
                .any(|outbound| matches!(outbound, Outbound::Answer { text: None, .. })),
            "the honoured tap clears its button: {queued:?}"
        );
    }

    #[test]
    fn an_answered_question_drops_its_buttons() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        screen.tabs[1].on_host_event(onerig_core::lead::HostEvent::Question {
            text: "Which branch?".into(),
            choices: vec!["main".into(), "dev".into()],
        });
        screen.flush_question_offers();
        assert!(
            screen
                .remote
                .as_ref()
                .unwrap()
                .offers
                .contains_key(&Some(66))
        );

        // The owner answered in the terminal instead.
        screen.tabs[1].chat.pending_question = None;
        screen.drop_answered_question_offers();

        assert!(
            !screen
                .remote
                .as_ref()
                .unwrap()
                .offers
                .contains_key(&Some(66)),
            "the buttons stop working once the question is answered"
        );
    }

    #[test]
    fn a_failed_turn_reports_only_a_safe_summary_to_its_topic() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        let tab = &mut screen.tabs[1];
        let runner = tab.runner.take().unwrap();
        tab.on_lead_turn_done(runner, Err("private details".into()));
        assert_eq!(
            text_threads(&outbound_all(&out)),
            [(
                Some(66),
                "lead turn failed. See the terminal for details.".into()
            ),]
        );
    }

    #[test]
    fn a_timed_out_turn_names_its_timeout_on_the_phone() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        let tab = &mut screen.tabs[1];
        let runner = tab.runner.take().unwrap();
        tab.on_lead_turn_done(runner, Err("still running after 2h".into()));
        assert_eq!(
            text_threads(&outbound_all(&out)),
            [(Some(66), "lead turn failed: still running after 2h".into()),]
        );
    }

    /// A committed delegated task, as the host reports it.
    fn committed_outcome() -> onerig_core::lead::TaskOutcome {
        let mut outcome = onerig_core::lead::TaskOutcome::running("rt1", "r1", "onerig/r1");
        outcome.state = onerig_core::lead::TaskState::Committed;
        outcome.commit = Some("abc1234".into());
        outcome.review = Some(onerig_core::lead::ReviewInfo {
            verdict: "approve".into(),
            summary: "ok".into(),
            issues: vec![],
        });
        outcome
    }

    #[test]
    fn diff_and_usage_answer_in_the_topic_and_open_no_tab() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();

        screen.inject_remote_update(update_in_topic("/diff", 66));
        screen.inject_remote_update(update_in_topic("/usage", 66));
        screen.inject_remote_update(update_in_topic("/usage", 99));
        screen.drain_all();

        let sent = text_threads(&outbound_all(&out));
        let [(first, diff), (second, usage), (third, none)] = &sent[..] else {
            panic!("three answers: {sent:?}");
        };
        assert_eq!([*first, *second, *third], [Some(66), Some(66), Some(99)]);
        assert!(diff.contains("no run in this folder yet"), "{diff}");
        assert!(usage.contains("session: nothing used yet"), "{usage}");
        assert!(none.contains("no session in this topic yet"), "{none}");
        assert_eq!(screen.tabs.len(), 2);
    }

    #[test]
    fn queue_and_mute_from_the_phone_act_on_the_topics_tab() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        screen.tabs[1].chat.main_busy = Some("run".into());
        // An open question takes typed words, but these two are never its answer.
        screen.tabs[1]
            .chat
            .open_question("which?".into(), vec!["a".into()]);
        outbound_all(&out);

        screen.inject_remote_update(update_in_topic("/queue then the docs", 66));
        screen.inject_remote_update(update_in_topic("/mute 2h", 66));
        screen.inject_remote_update(update_in_topic("/mute 2h", 99));
        screen.drain_all();

        assert_eq!(screen.tabs[1].chat.later, ["then the docs"]);
        assert!(screen.tabs[1].chat.pending_question.is_some());
        let sent = text_threads(&outbound_all(&out));
        let [(_, queued), (_, muted), (_, none)] = &sent[..] else {
            panic!("three answers: {sent:?}");
        };
        assert_eq!(queued, "queued as 1 — goes on when run finishes");
        assert!(muted.starts_with("muted until 2"), "{muted}");
        assert!(none.contains("no session in this topic yet"), "{none}");
        let status = tab_remote_status(&screen.tabs[1]);
        assert!(status.ends_with("1 queued · muted"), "{status}");

        // What rings on any other day is silent now, long texts and questions too.
        screen.tabs[1].tap("an answer");
        screen.tabs[1].tap_parts("a plan");
        screen.tabs[1].question_offer = Some(("which?".into(), vec!["a".into()]));
        screen.flush_question_offers();
        let quiet: Vec<bool> = outbound_all(&out)
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Text { quiet, .. } | Outbound::Choices { quiet, .. } => Some(*quiet),
                _ => None,
            })
            .collect();
        assert_eq!(quiet, [true, true, true]);
    }

    #[test]
    fn a_finished_task_is_told_to_its_topic() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        let tab = &mut screen.tabs[1];
        tab.on_lead_task_done("t4", committed_outcome());
        let mut stopped = committed_outcome();
        stopped.state = onerig_core::lead::TaskState::Stopped;
        tab.on_lead_task_done("t5", stopped);

        let queued = outbound_all(&out);
        assert!(
            text_threads(&queued)
                .iter()
                .all(|(thread, _)| *thread == Some(66))
        );
        assert_eq!(
            texts_and_quiet(&queued),
            [
                (
                    "lead → task T4 committed abc1234 · review approve".into(),
                    true
                ),
                ("lead → task T5 stopped".into(), false),
            ]
        );
        assert!(screen.tabs[1].ring, "the owner is told the work ended");
    }

    #[test]
    fn lead_tool_lines_mirror_quietly_to_topic_and_web_except_ask_owner_waiting() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        let web = screen.install_test_web(
            crate::remote::WebConfig {
                listen: "127.0.0.1:8767".to_string(),
                host_names: Vec::new(),
                lanes: Vec::new(),
                allow_any_address: false,
            },
            &case.base.data_home,
        );
        screen.remote_target = 1;
        screen.refresh_remote_taps();

        let tab = &mut screen.tabs[1];
        for line in [
            "lead → delegate  \"Fix\" · queued",
            "lead → second_opinion \"Safe?\" — asking",
            "lead → ask_owner refused: no question",
            "lead → ask_owner \"Which?\" — waiting",
        ] {
            tab.on_host_event(onerig_core::lead::HostEvent::ToolLine(line.into()));
        }

        let expected = [
            "lead → delegate  \"Fix\" · queued",
            "lead → second_opinion \"Safe?\" — asking",
            "lead → ask_owner refused: no question",
        ];
        let queued = outbound_all(&out);
        assert_eq!(
            text_threads(&queued),
            expected
                .iter()
                .map(|line| (Some(66), (*line).to_string()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            texts_and_quiet(&queued),
            expected
                .iter()
                .map(|line| ((*line).to_string(), true))
                .collect::<Vec<_>>()
        );
        assert_eq!(web.lock().unwrap().outbound_texts(), expected);
        assert!(
            tab.chat
                .lines
                .iter()
                .any(|line| line.contains("lead → ask_owner \"Which?\" — waiting")),
            "terminal still shows the ask_owner waiting line"
        );
    }

    #[test]
    fn answering_and_declining_a_lead_question_mirror_quietly_to_remote() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        assert!(screen.tabs[1].ensure_lead());

        screen.tabs[1].chat.open_question("Which?".into(), vec![]);
        screen.tabs[1].answer_question("main");
        screen.tabs[1].chat.open_question("Again?".into(), vec![]);
        screen.tabs[1].decline_question();

        let queued = outbound_all(&out);
        assert_eq!(
            text_threads(&queued),
            [
                (Some(66), "lead → ask_owner answered: \"main\"".into()),
                (Some(66), "lead → ask_owner declined".into()),
            ]
        );
        assert_eq!(
            texts_and_quiet(&queued),
            [
                ("lead → ask_owner answered: \"main\"".into(), true),
                ("lead → ask_owner declined".into(), true),
            ]
        );
        screen.tabs[1].close();
    }

    #[test]
    fn cross_project_lead_tool_lines_mirror_quietly_to_remote() {
        let case = fixture(vec![
            serde_json::json!({
                "lane": "plan",
                "outcome": {
                    "type": "done",
                    "text": "ok",
                    "structured": { "reply": "ok", "goal": "", "tasks": [] }
                }
            }),
            serde_json::json!({
                "lane": "work",
                "outcome": { "type": "done", "text": "done", "structured": null }
            }),
            serde_json::json!({
                "lane": "rev",
                "outcome": {
                    "type": "done",
                    "text": "ok",
                    "structured": { "verdict": "approve", "summary": "ok", "issues": [] }
                }
            }),
        ]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        map_topic_on(&mut screen, &case.base.main_repo, 55, "s1");
        screen.refresh_remote_taps();

        let (tx, _rx) = std::sync::mpsc::channel();
        let tools = std::sync::Arc::new(onerig_core::lead::LeadTools::new(
            screen.tabs[0].session.path(),
            onerig_core::lead::LeadLimits {
                delegations: 2,
                token_cap: None,
                ask_seconds: 30,
                yolo: true,
            },
            0,
            tx,
        ));
        let make_ask = |id: u64, project: &str| onerig_core::lead::ProjectAsk {
            id,
            project: project.into(),
            message: "check".into(),
            taken: true,
            answer: None,
        };
        let make_del = |id: u64, project: &str| onerig_core::lead::ProjectDelegation {
            id,
            project: project.into(),
            title: "fix".into(),
            instructions: "do it".into(),
            acceptance: vec!["ok".into()],
            lane: None,
            branch: None,
            taken: true,
            outcome: None,
        };

        // 1. ask_project refusal (unknown project)
        screen.serve_project_ask_with(0, std::sync::Arc::clone(&tools), make_ask(1, "missing"));
        // 2. ask_project accepted (opens tab 2 in `other`)
        screen.serve_project_ask_with(0, std::sync::Arc::clone(&tools), make_ask(2, "other"));
        if let Some(handle) = screen.tabs[1].main_thread.take() {
            let _ = handle.join();
        }
        screen.tabs[1].drain_bg();
        // 3. delegate_in refusal (unknown project)
        screen.serve_project_delegation_with(
            0,
            std::sync::Arc::clone(&tools),
            make_del(3, "missing"),
        );
        // 4. delegate_in refusal (target tab has no runner ready)
        let saved_runner = screen.tabs[1].runner.take();
        screen.serve_project_delegation_with(
            0,
            std::sync::Arc::clone(&tools),
            make_del(4, "other"),
        );
        screen.tabs[1].runner = saved_runner;
        // 5. delegate_in accepted
        screen.serve_project_delegation_with(
            0,
            std::sync::Arc::clone(&tools),
            make_del(5, "other"),
        );
        if let Some(handle) = screen.tabs[1].main_thread.take() {
            let _ = handle.join();
        }
        screen.tabs[1].drain_bg();

        let queued = outbound_all(&out);
        let texts = texts_and_quiet(&queued);
        let expected_prefixes = [
            "lead → ask_project missing refused:",
            "lead → ask_project other in tab 2: waiting for its answer",
            "lead → delegate_in missing refused:",
            "lead → delegate_in other refused: project other has no runner ready",
            "lead → delegate_in other \"fix\" in tab 2: running",
        ];
        assert_eq!(texts.len(), expected_prefixes.len(), "{texts:?}");
        for ((text, quiet), prefix) in texts.iter().zip(expected_prefixes) {
            assert!(
                text.starts_with(prefix),
                "got {text:?}, expected {prefix:?}"
            );
            assert!(*quiet, "expected quiet for {text:?}");
        }
        assert!(
            text_threads(&queued)
                .iter()
                .all(|(thread, _)| *thread == Some(55))
        );
    }

    #[test]
    fn a_lead_turn_with_no_message_still_says_it_ended() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        let tab = &mut screen.tabs[1];
        let runner = tab.runner.take().unwrap();
        let answer = onerig_core::lead::turn::LeadAnswer {
            lane: "claude".into(),
            text: "   \n".into(),
            session: None,
            usage: onerig_core::runner::Usage::default(),
            steps: Vec::new(),
        };

        tab.on_lead_turn_done(runner, Ok(answer));

        assert_eq!(
            text_threads(&outbound_all(&out)),
            [(Some(66), "lead finished its turn with no message".into())]
        );
    }

    #[test]
    fn a_planner_timeout_names_itself_on_the_phone() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        let tab = &mut screen.tabs[1];
        let runner = tab.runner.take().unwrap();

        tab.on_main_turn_done(
            runner,
            onerig_core::turn::TurnResult::Failed("still running after 30m".into()),
        );

        assert_eq!(
            text_threads(&outbound_all(&out)),
            [(
                Some(66),
                "planner turn failed: still running after 30m".into()
            )]
        );
    }

    #[test]
    fn a_delivery_failure_is_visible_only_on_the_affected_tab() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.inject_bot_event(BotEvent::SendFailed {
            thread: Some(66),
            error: crate::remote::telegram::ApiError::Timeout,
        });
        screen.drain_all();
        let warning = "Telegram delivery failed (timeout)";
        assert!(screen.tabs[1].chat.lines.join("\n").contains(warning));
        assert!(!screen.tabs[0].chat.lines.join("\n").contains(warning));
        assert!(outbound_all(&out).is_empty());
    }

    #[test]
    fn a_topic_mapped_to_an_open_tab_is_handled_by_that_tab() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");

        screen.inject_remote_update(update_in_topic("/stop", 66));
        screen.drain_all();

        let second = screen.tabs[1].chat.lines.join("\n");
        assert!(second.contains("you (remote): /stop"), "{second}");
        let first = screen.tabs[0].chat.lines.join("\n");
        assert!(!first.contains("you (remote): /stop"), "{first}");
        assert_eq!(screen.remote_target, 0);
        assert_eq!(screen.active, 0);
    }

    #[test]
    fn tab_is_refused_in_a_topic() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");

        screen.inject_remote_update(update_in_topic("/tab 2", 66));
        screen.drain_all();

        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(
            lines.contains("in a topic, the topic is the tab"),
            "{lines}"
        );
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn the_busy_refusal_applies_to_the_topics_tab() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.tabs[1].chat.main_busy = Some("run".into());

        screen.inject_remote_update(update_in_topic("/profile x", 66));
        screen.drain_all();

        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(lines.contains("busy: run"), "{lines}");
    }

    #[test]
    fn a_topic_of_a_closed_session_opens_it_in_a_tab() {
        let case = fixture(vec![]);
        let session = "20261201-101500-ab12";
        saved_session(&case, session, "work");
        let (mut screen, _out) = topic_screen(&case, &["s1"]);
        map_topic_on(&mut screen, &case.base.main_repo, 77, session);

        screen.inject_remote_update(update_in_topic("/status", 77));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /status"), "{lines}");
        assert_eq!(screen.active, 0);
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn a_held_session_keeps_its_topic_and_a_gone_one_loses_it() {
        let case = fixture(vec![]);
        let held = "20261201-101500-ab12";
        let gone = "20261201-101500-cdef";
        saved_session(&case, held, "held");
        let mut map = TopicMap::new(700);
        map.insert(
            77,
            TopicEntry {
                repo: case.base.main_repo.clone(),
                session: held.into(),
            },
        );
        map.insert(
            78,
            TopicEntry {
                repo: case.base.main_repo.clone(),
                session: gone.into(),
            },
        );
        remote::save_topics(&remote::topics_path(&case.base.remote_path), &map).unwrap();
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        let held_dir = SessionDir::open(&case.base.main_repo, held).unwrap();
        let _lock = held_dir.lock().unwrap();

        screen.inject_remote_update(update_in_topic("/status", 77));
        screen.drain_all();
        let sent = phone(&out);
        assert!(sent.contains("is open in another onerig"), "{sent}");
        assert!(topic_map(&screen).get(77).is_some(), "the mapping stays");

        screen.inject_remote_update(update_in_topic("/status", 78));
        screen.drain_all();
        assert!(
            topic_map(&screen).get(78).is_none(),
            "a gone session is unmapped"
        );
        let text = std::fs::read_to_string(remote::topics_path(&case.base.remote_path)).unwrap();
        assert!(!text.contains(gone), "{text}");
    }

    #[test]
    fn a_topic_of_another_folder_is_answered_with_both_folders() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        let other = case.base.main_repo.parent().unwrap().join("elsewhere");
        map_topic_on(&mut screen, &other, 79, "s1");

        screen.inject_remote_update(update_in_topic("/status", 79));
        screen.drain_all();

        let sent = phone(&out);
        assert!(
            sent.contains("this topic is a session in elsewhere; onerig runs in repo"),
            "{sent}"
        );
        assert_eq!(screen.tabs.len(), 1);
    }

    #[test]
    fn project_in_a_topic_maps_its_made_topic_under_the_projects_folder() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        map_topic_on(&mut screen, &case.base.main_repo, 55, "s1");

        screen.inject_remote_update(update_in_topic("/project other", 55));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].main_repo, other);
        let session = screen.tabs[1].session_id();
        assert!(
            created_topics(&outbound_all(&out))
                .iter()
                .any(|(_, _, made)| made == &session),
            "the bot is asked for the new session's topic"
        );

        screen.inject_bot_event(BotEvent::TopicMade {
            session: session.clone(),
            thread: 56,
        });
        screen.drain_all();

        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        let entry = saved.get(56).expect("the made topic is mapped");
        assert_eq!(entry.repo, other, "mapped under the project's folder");
        assert_eq!(entry.session, session);

        screen.inject_remote_update(update_in_topic("/status", 56));
        screen.drain_all();

        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /status"), "{lines}");
        let launch = screen.tabs[0].chat.lines.join("\n");
        assert!(!launch.contains("you (remote): /status"), "{launch}");
    }

    #[test]
    fn a_topic_of_a_registered_projects_closed_session_reopens_it_there() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let id = "20261201-101500-ab12";
        saved_session_in(&other, id, "work");
        let (mut screen, _out) = topic_screen(&case, &["s1"]);
        map_topic_on(&mut screen, &other, 77, id);

        screen.inject_remote_update(update_in_topic("/status", 77));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        let tab = &screen.tabs[1];
        assert_eq!(tab.main_repo, other, "opened in the project's folder");
        assert_eq!(tab.project.as_deref(), Some("other"));
        assert_eq!(tab.session_id(), id);
        let lines = tab.chat.lines.join("\n");
        assert!(lines.contains("you (remote): /status"), "{lines}");
    }

    #[test]
    fn an_unregistered_folders_closed_session_topic_is_answered_as_another_folder() {
        let case = fixture(vec![]);
        let elsewhere = case.base.main_repo.parent().unwrap().join("unregistered");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        map_topic_on(&mut screen, &elsewhere, 79, "gone");

        screen.inject_remote_update(update_in_topic("/status", 79));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 1, "nothing is opened");
        let sent = phone(&out);
        assert!(
            sent.contains("this topic is a session in unregistered; onerig runs in repo"),
            "{sent}"
        );
    }

    #[test]
    fn after_a_project_is_removed_its_open_tabs_topic_still_works() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let closed = "20261201-101500-cdef";
        saved_session_in(&other, closed, "older work");
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        screen.inject_remote_update(update_text(700, 800, "private", "/project other"));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        let open = screen.tabs[1].session_id();
        map_topic_on(&mut screen, &other, 70, &open);
        map_topic_on(&mut screen, &other, 71, closed);
        let _ = outbound_all(&out);

        screen.inject_remote_update(update_text(700, 800, "private", "/project remove other"));
        screen.drain_all();
        let saved = onerig_core::projects::Projects::load(&case.base.projects_path).unwrap();
        assert!(saved.is_empty(), "the project is gone");

        screen.inject_remote_update(update_in_topic("/status", 70));
        screen.drain_all();
        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /status"), "{lines}");

        screen.inject_remote_update(update_in_topic("/status", 71));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2, "the closed session opens nothing");
        let sent = phone(&out);
        assert!(
            sent.contains("this topic is a session in other; onerig runs in repo"),
            "{sent}"
        );
    }

    #[test]
    fn new_in_a_project_tabs_topic_opens_there_and_maps_its_made_topic() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        screen.inject_remote_update(update_text(700, 800, "private", "/project other"));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        let project_session = screen.tabs[1].session_id();
        map_topic_on(&mut screen, &other, 60, &project_session);
        let _ = outbound_all(&out);

        screen.inject_remote_update(update_in_topic("/new", 60));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.tabs[2].main_repo, other);
        assert_eq!(screen.tabs[2].project.as_deref(), Some("other"));
        let session = screen.tabs[2].session_id();
        assert!(
            created_topics(&outbound_all(&out))
                .iter()
                .any(|(_, _, made)| made == &session),
            "the bot is asked for the new session's topic"
        );

        screen.inject_bot_event(BotEvent::TopicMade {
            session: session.clone(),
            thread: 61,
        });
        screen.drain_all();

        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        let entry = saved.get(61).expect("the made topic is mapped");
        assert_eq!(entry.repo, other, "mapped with the project's folder");
        assert_eq!(entry.session, session);
    }

    #[test]
    fn topics_in_use_counts_a_topic_of_an_open_project_tab() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        let (mut screen, _out) = topic_screen(&case, &["s1"]);
        let folder = Folder::new(&other, false, Some("other"));
        let index = screen.new_tab_in(folder, None).unwrap();
        let session = screen.tabs[index].session_id();
        map_topic_on(&mut screen, &other, 66, &session);
        screen.remote.as_mut().unwrap().topics = None;

        assert!(
            screen.topics_in_use(),
            "an open project tab's topic counts, the mode is unknown"
        );
    }

    #[test]
    fn an_unmapped_topic_opens_a_new_tab_maps_it_and_renames_it() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);

        screen.inject_remote_update(update_in_topic("/stop", 88));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 3);
        let lines = screen.tabs[2].chat.lines.join("\n");
        assert!(lines.contains("you (remote): /stop"), "{lines}");
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 88,
                name: "session 3".into(),
            }),
            "{queued:?}"
        );
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Text { text, .. } if text.contains("tab 3: new session")
            )),
            "{queued:?}"
        );
        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        assert_eq!(
            saved.get(88).map(|entry| entry.session.clone()),
            Some(screen.tabs[2].session_id())
        );
        assert_eq!(screen.active, 0);
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn a_new_tab_that_fails_maps_nothing() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        let blocked = case.base.main_repo.parent().unwrap().join("blocked");
        std::fs::write(&blocked, "not a folder").unwrap();
        screen.base.main_repo = blocked.join("repo");

        screen.inject_remote_update(update_in_topic("/stop", 88));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 1);
        let sent = phone(&out);
        assert!(sent.contains("cannot open a new tab"), "{sent}");
        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        assert!(saved.get(88).is_none(), "nothing is mapped");
    }

    #[test]
    fn a_topic_created_by_the_owner_opens_a_tab_and_an_implicit_name_is_renamed() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(topic_created(90, false));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        let queued = outbound_all(&out);
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Text { text, .. } if text.contains("tab 2: new session")
            )),
            "{queued:?}"
        );
        assert!(
            !queued
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "an explicit name is not renamed: {queued:?}"
        );
        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        assert_eq!(
            saved.get(90).map(|entry| entry.session.clone()),
            Some(screen.tabs[1].session_id())
        );

        screen.inject_remote_update(topic_created(90, false));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2, "a mapped topic opens nothing");

        let case = fixture(vec![]);
        let (mut implicit, out) = topic_screen(&case, &["s1"]);
        implicit.inject_remote_update(topic_created(91, true));
        implicit.drain_all();
        assert_eq!(
            implicit.tabs.len(),
            1,
            "an implicit topic waits until session work arrives"
        );
        implicit.inject_remote_update(update_in_topic("/stop", 91));
        implicit.drain_all();
        assert_eq!(implicit.tabs.len(), 2);
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 91,
                name: "session 2".into(),
            }),
            "{queued:?}"
        );
    }

    #[test]
    fn global_commands_in_unmapped_topic_open_no_tab_and_new_resume_claim_it() {
        let case = fixture(vec![]);
        let closed_id = "20261201-101500-ab99";
        drop(onerig_core::session::SessionDir::create(&case.base.main_repo, closed_id).unwrap());
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(topic_created(95, true));
        for cmd in ["/pair 123456", "/status", "/help", "/model", "/model reset"] {
            screen.inject_remote_update(update_in_topic(cmd, 95));
        }
        screen.drain_all();
        assert_eq!(
            screen.tabs.len(),
            1,
            "control/global commands in an unmapped topic never open empty tabs"
        );
        let queued = outbound_all(&out);
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Text { text, .. }
                    if text.contains("no session override outside a session topic")
            )),
            "{queued:?}"
        );
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Choices { text, .. } if text.contains("scope: default config")
            )),
            "{queued:?}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_in_topic("/new", 95));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 0);
        assert_eq!(
            remote::load_topics(&remote::topics_path(&case.base.remote_path), 700)
                .unwrap()
                .get(95)
                .map(|entry| entry.session.clone()),
            Some(screen.tabs[1].session_id())
        );

        screen.inject_remote_update(update_in_topic(&format!("/resume {closed_id}"), 96));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.tabs[2].session_id(), closed_id);
        assert_eq!(screen.active, 0);
        assert_eq!(
            remote::load_topics(&remote::topics_path(&case.base.remote_path), 700)
                .unwrap()
                .get(96)
                .map(|entry| entry.session.clone()),
            Some(closed_id.to_string())
        );
    }

    #[test]
    fn a_bare_project_and_project_add_in_an_unmapped_topic_open_no_tab() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_in_topic("/project", 95));
        screen.inject_remote_update(update_in_topic(
            &format!("/project add other {}", other.display()),
            95,
        ));
        screen.drain_all();

        assert_eq!(
            screen.tabs.len(),
            1,
            "a bare /project and /project add open no tab"
        );
        assert!(
            topic_map(&screen).get(95).is_none(),
            "neither claims the topic"
        );
        let sent = phone(&out);
        assert!(sent.contains("no projects yet"), "{sent}");
        assert!(
            sent.contains(&format!("added other: {}", other.display())),
            "{sent}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_in_topic("/project other", 95));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2, "/project <name> opens one");
    }

    #[test]
    fn project_in_an_unmapped_topic_opens_maps_and_renames_it() {
        let case = fixture(vec![]);
        let other = git_repo(case._tmp.path(), "other");
        register_project(&case, "other", &other);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_in_topic("/project other", 88));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        let tab = &screen.tabs[1];
        assert_eq!(tab.main_repo, other);
        assert_eq!(tab.project.as_deref(), Some("other"));
        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        let entry = saved.get(88).unwrap();
        assert_eq!(entry.session, tab.session_id());
        assert_eq!(entry.repo, other);
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 88,
                name: "session 2".into(),
            }),
            "{queued:?}"
        );
        assert!(
            queued.iter().any(|outbound| matches!(
                outbound,
                Outbound::Text { text, .. } if text.contains("tab 2: new session")
            )),
            "{queued:?}"
        );
        assert_eq!(screen.active, 0);
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn an_unknown_project_in_an_unmapped_topic_is_named_and_opens_nothing() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_in_topic("/project nope", 89));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 1);
        assert!(topic_map(&screen).get(89).is_none());
        let sent = phone(&out);
        assert!(
            sent.contains("no project named nope; /project lists them"),
            "{sent}"
        );
    }

    #[test]
    fn the_bots_own_topic_is_not_counted() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(bot_topic_created(92));
        screen.drain_all();
        assert_eq!(screen.remote.as_ref().unwrap().ignored, 0);
        assert_eq!(screen.tabs.len(), 1);

        screen.inject_remote_update(update_text(700, 999, "private", "hello"));
        screen.drain_all();
        assert_eq!(screen.remote.as_ref().unwrap().ignored, 1);
    }

    #[test]
    fn during_a_raw_session_no_topic_opens_a_tab() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_in_topic("/status", 93));
        screen.inject_remote_update(topic_created(94, false));
        screen.decline_queued_remote();

        assert_eq!(screen.tabs.len(), 1);
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert_eq!(
            lines
                .matches("not run: onerig was in a raw session")
                .count(),
            1,
            "{lines}"
        );
    }

    #[test]
    fn pairing_and_unpairing_clear_the_topic_map() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let _out = screen.install_test_remote(paired_remote(), case.base.remote_path.clone());
        map_topic_on(&mut screen, &case.base.main_repo, 55, "s1");
        save_map(&screen, &case);

        screen.finish_pairing(700, 800, "Owner".into());

        assert_eq!(
            screen.remote.as_ref().unwrap().topic_map,
            Ok(TopicMap::new(700))
        );
        assert!(!remote::topics_path(&case.base.remote_path).exists());

        map_topic_on(&mut screen, &case.base.main_repo, 66, "s1");
        save_map(&screen, &case);
        screen.remote_unpair(0);

        assert_eq!(
            screen.remote.as_ref().unwrap().topic_map,
            Ok(TopicMap::default())
        );
        assert!(!remote::topics_path(&case.base.remote_path).exists());
    }

    #[test]
    fn answers_go_into_the_incoming_thread() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");

        screen.inject_remote_update(update_in_topic("/status", 66));
        screen.drain_all();

        let queued = outbound_all(&out);
        let in_topic = text_threads(&queued);
        assert!(!in_topic.is_empty(), "{queued:?}");
        assert!(
            in_topic.iter().all(|(thread, _)| *thread == Some(66)),
            "{in_topic:?}"
        );
        assert!(screen.remote_reply.is_none(), "{:?}", screen.remote_reply);

        let _ = out.try_iter().count();
        screen.inject_remote_update(update_text(700, 800, "private", "/status"));
        screen.drain_all();

        let queued = outbound_all(&out);
        let outside = text_threads(&queued);
        assert!(!outside.is_empty(), "{queued:?}");
        assert!(
            outside.iter().all(|(thread, _)| thread.is_none()),
            "{outside:?}"
        );
        assert!(screen.remote_reply.is_none(), "{:?}", screen.remote_reply);
    }

    #[test]
    fn a_new_topic_is_answered_in_that_topic() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(topic_created(90, false));
        screen.drain_all();

        let queued = outbound_all(&out);
        let answer = text_threads(&queued)
            .into_iter()
            .find(|(_, text)| text.contains("tab 2: new session"));
        let (thread, text) = answer.expect("the new tab is announced");
        assert_eq!(thread, Some(90), "{text}");
    }

    #[test]
    fn two_threads_offers_are_independent() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.tabs[1].chat.waiting_plan = Some(proposal());
        screen.tabs[1].chat.waiting_plan_id = Some("abcd".into());
        screen.tabs[1].runner = None;

        screen.inject_remote_update(update_in_topic("/go", 66));
        screen.drain_all();
        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();

        let queued = outbound_all(&out);
        let choices: Vec<(Option<i64>, String)> = queued
            .iter()
            .filter_map(|outbound| match outbound {
                Outbound::Choices { thread, offer, .. } => Some((*thread, offer.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(choices.len(), 2, "{queued:?}");
        assert!(choices.iter().any(|(thread, _)| *thread == Some(66)));
        assert!(choices.iter().any(|(thread, _)| thread.is_none()));

        let (topic_id, none_id) = (offer_in(&screen, Some(66)).id, offer_in(&screen, None).id);
        let _ = out.try_iter().count();

        screen.inject_remote_update(tap_in_topic(66, &format!("{none_id} 2")));
        screen.drain_all();

        assert!(
            screen.tabs[1].chat.waiting_plan.is_some(),
            "another thread's tap must not run"
        );
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::Answer {
                callback_id: "cb1".to_string(),
                text: Some(OLD_TAP.to_string()),
            }),
            "{queued:?}"
        );

        let _ = out.try_iter().count();
        screen.inject_remote_update(tap_in_topic(66, &format!("{topic_id} 1")));
        screen.drain_all();

        assert!(screen.tabs[1].chat.waiting_plan.is_none());
        let offers = &screen.remote.as_ref().unwrap().offers;
        assert!(!offers.contains_key(&Some(66)));
        assert!(offers.contains_key(&None));
    }

    #[test]
    fn retrying_clears_every_offer_slot() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.tabs[1].chat.waiting_plan = Some(proposal());
        screen.tabs[1].chat.waiting_plan_id = Some("abcd".into());
        screen.tabs[1].runner = None;

        screen.inject_remote_update(update_in_topic("/go", 66));
        screen.drain_all();
        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();
        assert_eq!(screen.remote.as_ref().unwrap().offers.len(), 2);

        screen.inject_remote_state(STATE_RETRYING);
        screen.drain_all();

        assert!(screen.remote.as_ref().unwrap().offers.is_empty());
    }

    #[test]
    fn a_tab_opening_clears_only_the_none_slot() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.tabs[1].chat.waiting_plan = Some(proposal());
        screen.tabs[1].chat.waiting_plan_id = Some("abcd".into());
        screen.tabs[1].runner = None;

        screen.inject_remote_update(update_in_topic("/go", 66));
        screen.drain_all();
        screen.inject_remote_update(update_text(700, 800, "private", "/tab"));
        screen.drain_all();
        assert!(screen.remote.as_ref().unwrap().offers.contains_key(&None));
        assert!(
            screen
                .remote
                .as_ref()
                .unwrap()
                .offers
                .contains_key(&Some(66))
        );

        screen
            .handle_action_on(0, CommandAction::NewTab(None))
            .unwrap();

        let offers = &screen.remote.as_ref().unwrap().offers;
        assert!(!offers.contains_key(&None));
        assert!(offers.contains_key(&Some(66)));
    }

    #[test]
    fn each_mapped_tab_sends_into_its_own_topic() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2", "s3"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        map_topic_on(&mut screen, &case.base.main_repo, 67, "s3");
        screen.install_test_web(
            crate::remote::WebConfig {
                listen: "127.0.0.1:8767".to_string(),
                host_names: Vec::new(),
                lanes: Vec::new(),
                allow_any_address: false,
            },
            &case.base.data_home,
        );

        for (index, text) in [(0, "in s1"), (1, "in s2"), (2, "in s3")] {
            screen.tabs[index].append_record(TranscriptEntry::Planner {
                text: text.into(),
                plan: None,
                btw: false,
            });
        }

        let queued = outbound_all(&out);
        assert_eq!(
            text_threads(&queued),
            [
                (None, "in s1".to_string()),
                (Some(66), "in s2".to_string()),
                (Some(67), "in s3".to_string()),
            ]
        );
        assert!(
            screen.tabs[0]
                .outbound
                .as_ref()
                .is_some_and(|tap| tap.web.is_some()),
            "the target keeps the web part"
        );
        for tab in &screen.tabs[1..] {
            assert!(
                tab.outbound.as_ref().is_some_and(|tap| tap.web.is_none()),
                "a topic tab is Telegram only"
            );
        }
    }

    #[test]
    fn topic_mode_off_sends_no_thread() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.refresh_remote_taps();
        assert_eq!(
            screen.tabs[1].outbound.as_ref().and_then(|tap| tap.thread),
            Some(66)
        );

        screen
            .handle_action_on(0, CommandAction::Remote(RemoteAction::Topics(false)))
            .unwrap();
        let _ = out.try_iter().count();

        screen.tabs[1].append_record(TranscriptEntry::Planner {
            text: "in s2".into(),
            plan: None,
            btw: false,
        });
        assert!(
            outbound_all(&out).is_empty(),
            "a non-target topic tab sends nothing with routing off"
        );

        screen.tabs[0].append_record(TranscriptEntry::Planner {
            text: "in s1".into(),
            plan: None,
            btw: false,
        });
        assert_eq!(
            text_threads(&outbound_all(&out)),
            [(None, "in s1".to_string())]
        );
    }

    #[test]
    fn a_deleted_topic_is_unmapped_and_noted_outside_topics() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        save_map(&screen, &case);
        screen.refresh_remote_taps();
        assert!(topic_map(&screen).get(66).is_some());

        screen.inject_bot_event(BotEvent::ThreadGone { thread: 66 });
        screen.drain_all();

        assert!(topic_map(&screen).get(66).is_none());
        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        assert!(saved.get(66).is_none());
        assert!(screen.tabs[1].outbound.is_none(), "no topic, no tap");
        let note = "the topic of tab 2 was deleted; /resume s2 gives it a new one";
        let lines = screen.tabs[1].chat.lines.join("\n");
        assert!(lines.contains(note), "{lines}");
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::Text {
                quiet: false,
                chat_id: 700,
                thread: None,
                text: note.to_string(),
            }),
            "{queued:?}"
        );
    }

    #[test]
    fn the_update_result_leaves_out_the_target_in_topic_mode() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        screen.update_result = Some("updated onerig from 0.2.8 to 0.2.9".into());

        screen.report_update_result();

        assert_eq!(
            text_threads(&outbound_all(&out)),
            [(None, "updated onerig from 0.2.8 to 0.2.9".to_string())]
        );

        screen.remote.as_mut().unwrap().topics = Some(false);
        screen.update_result = Some("updated onerig from 0.2.9 to 0.3.0".into());
        screen.report_update_result();

        assert_eq!(
            text_threads(&outbound_all(&out)),
            [(
                None,
                "updated onerig from 0.2.9 to 0.3.0\nyour messages go to tab 1".to_string()
            )]
        );
    }

    #[test]
    fn a_closed_tab_and_a_new_tab_refresh_the_taps() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_in_topic("/stop", 88));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(
            screen.tabs[1].outbound.as_ref().and_then(|tap| tap.thread),
            Some(88)
        );

        assert_eq!(screen.close_tab(1), CloseOutcome::Closed);

        assert!(
            screen
                .tabs
                .iter()
                .all(|tab| tab.outbound.as_ref().and_then(|tap| tap.thread) != Some(88)),
            "the closed tab's thread leaves the taps"
        );
    }

    #[test]
    fn topics_in_use_follows_the_mode_and_the_map() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1"]);
        assert!(screen.topics_in_use(), "the bot said topics are on");

        map_topic_on(&mut screen, &case.base.main_repo, 66, "s1");
        screen.remote.as_mut().unwrap().topics = Some(false);
        assert!(!screen.topics_in_use(), "the mode says off");

        screen.remote.as_mut().unwrap().topics = None;
        assert!(
            screen.topics_in_use(),
            "an unknown mode with a topic of this folder"
        );

        let case = fixture(vec![]);
        let (mut other, _out) = topic_screen(&case, &["s1"]);
        other.remote.as_mut().unwrap().topics = None;
        let elsewhere = case.base.main_repo.parent().unwrap().join("elsewhere");
        map_topic_on(&mut other, &elsewhere, 66, "s1");
        assert!(
            !other.topics_in_use(),
            "another folder's topic says nothing about this one"
        );
    }

    #[test]
    fn a_gone_thread_that_is_not_mapped_changes_nothing() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        save_map(&screen, &case);
        let path = remote::topics_path(&case.base.remote_path);
        let before = topic_map(&screen).clone();
        let before_file = std::fs::read_to_string(&path).unwrap();

        screen.inject_bot_event(BotEvent::ThreadGone { thread: 99 });
        screen.drain_all();

        assert_eq!(topic_map(&screen), &before);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before_file);
        assert!(outbound_all(&out).is_empty());
        assert!(
            !screen.tabs[1].chat.lines.join("\n").contains("was deleted"),
            "no note for a topic nobody mapped"
        );
    }

    #[test]
    fn new_in_topic_mode_waits_for_the_topic_and_links_it() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 0);
        assert_eq!(screen.remote_target, 0, "the remote does not move");
        let session = screen.tabs[1].session_id();
        let queued = outbound_all(&out);
        assert_eq!(
            created_topics(&queued),
            vec![(700, "session 2".to_string(), session.clone())]
        );
        assert!(
            text_threads(&queued)
                .iter()
                .all(|(_, text)| !text.contains("tab 2")),
            "the answer waits for the topic: {queued:?}"
        );

        screen.inject_bot_event(BotEvent::TopicMade {
            session: session.clone(),
            thread: 91,
        });
        screen.drain_all();

        assert_eq!(
            topic_map(&screen).get(91).map(|entry| &entry.session),
            Some(&session)
        );
        let saved = remote::load_topics(&remote::topics_path(&case.base.remote_path), 700).unwrap();
        assert_eq!(
            saved.get(91).map(|entry| &entry.session),
            Some(&session),
            "the topic reaches the file"
        );
        assert_eq!(
            screen.tabs[1].outbound.as_ref().and_then(|tap| tap.thread),
            Some(91)
        );
        let line = "tab 2: new session in its own topic: https://t.me/onerig_bot/91";
        let queued = outbound_all(&out);
        assert!(
            text_threads(&queued).contains(&(None, line.to_string())),
            "{queued:?}"
        );
        let first = screen.tabs[0].chat.lines.join("\n");
        assert!(first.contains(line), "{first}");
    }

    /// `/new` sent in topic 66 of a paired screen: the new tab's session.
    fn new_in_topic_66(
        case: &crate::chat::test_support::Fixture,
    ) -> (Screen, Receiver<Outbound>, String) {
        let (mut screen, out) = topic_screen(case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 66, "s2");
        screen.inject_remote_update(update_in_topic("/new", 66));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 3);
        let session = screen.tabs[2].session_id();
        (screen, out, session)
    }

    #[test]
    fn new_in_a_topic_is_answered_in_that_topic() {
        let case = fixture(vec![]);
        let (mut screen, out, session) = new_in_topic_66(&case);

        assert_eq!(
            created_topics(&outbound_all(&out)),
            vec![(700, "session 3".to_string(), session.clone())]
        );

        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 92,
        });
        screen.drain_all();

        let queued = outbound_all(&out);
        assert!(
            text_threads(&queued).contains(&(
                Some(66),
                "tab 3: new session in its own topic: https://t.me/onerig_bot/92".to_string()
            )),
            "{queued:?}"
        );
    }

    #[test]
    fn the_answer_is_said_on_the_tab_that_took_the_command() {
        let case = fixture(vec![]);
        let (mut screen, _out, session) = new_in_topic_66(&case);

        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 92,
        });
        screen.drain_all();

        let line = "tab 3: new session in its own topic: https://t.me/onerig_bot/92";
        let origin = screen.tabs[1].chat.lines.join("\n");
        assert!(origin.contains(line), "{origin}");
        let opened = screen.tabs[2].chat.lines.join("\n");
        assert!(!opened.contains(line), "{opened}");
    }

    #[test]
    fn a_topic_for_an_origin_that_closed_is_said_on_the_new_tab() {
        let case = fixture(vec![]);
        let (mut screen, _out, session) = new_in_topic_66(&case);
        assert_eq!(screen.close_tab(1), CloseOutcome::Closed);
        assert_eq!(screen.tabs.len(), 2, "another tab is left");

        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 92,
        });
        screen.drain_all();

        let line = "tab 2: new session in its own topic: https://t.me/onerig_bot/92";
        let new_tab = screen.tabs[1].chat.lines.join("\n");
        assert!(new_tab.contains(line), "{new_tab}");
    }

    #[test]
    fn a_failed_topic_leaves_the_tab_outside_topics() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();
        let session = screen.tabs[1].session_id();
        let before = topic_map(&screen).clone();
        let _ = outbound_all(&out);

        screen.inject_bot_event(BotEvent::TopicFailed { session });
        screen.drain_all();

        let queued = outbound_all(&out);
        let line = "tab 2: new session, without a topic; /tab 2 reaches it outside topics";
        assert!(
            text_threads(&queued).contains(&(None, line.to_string())),
            "{queued:?}"
        );
        assert_eq!(topic_map(&screen), &before, "the map is unchanged");
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn a_new_tab_without_a_paired_chat_stays_outside_topics() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1"]);
        screen.remote.as_mut().unwrap().config.telegram = None;

        let active = screen.active;
        let opened = screen.new_tab_with_title(None);
        screen.remote_opened(0, "/new", active, opened, "new session");

        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("tab 2: new session, without a topic; /tab 2 reaches it outside topics"),
            "{lines}"
        );
    }

    #[test]
    fn resume_links_the_topic_a_session_already_has() {
        let session = "20261201-101500-ab12";
        let case = fixture(vec![]);
        saved_session(&case, session, "work");
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        map_topic_on(&mut screen, &case.base.main_repo, 67, session);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            &format!("/resume {session}"),
        ));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].session_id(), session);
        let queued = outbound_all(&out);
        assert!(created_topics(&queued).is_empty(), "{queued:?}");
        assert!(
            text_threads(&queued).contains(&(
                None,
                format!("tab 2: session {session} in its own topic: https://t.me/onerig_bot/67")
            )),
            "{queued:?}"
        );
        assert_eq!(screen.remote_target, 0);
    }

    #[test]
    fn resume_names_a_new_topic_after_the_session_title() {
        let session = "20261201-101500-ab12";
        let case = fixture(vec![]);
        saved_session(&case, session, "fix the parser\nmore");
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(
            700,
            800,
            "private",
            &format!("/resume {session}"),
        ));
        screen.drain_all();

        assert_eq!(screen.tabs[1].session_id(), session);
        let queued = outbound_all(&out);
        assert_eq!(
            created_topics(&queued),
            vec![(700, "fix the parser".to_string(), session.to_string())]
        );

        screen.inject_bot_event(BotEvent::TopicMade {
            session: session.to_string(),
            thread: 91,
        });
        screen.drain_all();

        let queued = outbound_all(&out);
        assert!(
            text_threads(&queued).contains(&(
                None,
                format!("tab 2: session {session} in its own topic: https://t.me/onerig_bot/91")
            )),
            "{queued:?}"
        );
    }

    #[test]
    fn new_with_topics_off_moves_the_target_as_before() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        screen.remote.as_mut().unwrap().topics = Some(false);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.remote_target, 1);
        let queued = outbound_all(&out);
        assert!(created_topics(&queued).is_empty(), "{queued:?}");
        assert!(
            text_threads(&queued).contains(&(
                None,
                "tab 2: new session; your messages go there now".to_string()
            )),
            "{queued:?}"
        );
    }

    #[test]
    fn a_topic_made_after_its_tab_closed_is_mapped_without_an_answer() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();
        let session = screen.tabs[1].session_id();
        assert_eq!(screen.close_tab(1), CloseOutcome::Closed);
        let _ = outbound_all(&out);

        screen.inject_bot_event(BotEvent::TopicMade {
            session: session.clone(),
            thread: 91,
        });
        screen.drain_all();

        assert_eq!(
            topic_map(&screen).get(91).map(|entry| &entry.session),
            Some(&session)
        );
        assert!(
            text_threads(&outbound_all(&out)).is_empty(),
            "a closed tab is not answered"
        );
    }

    #[test]
    fn remote_title_shows_sets_persists_and_renames_topic() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);
        map_topic_on(&mut screen, &case.base.main_repo, 55, "s1");

        screen.inject_remote_update(update_in_topic("/title", 55));
        screen.drain_all();
        assert!(
            outbound_text(&out)
                .join("\n")
                .contains("session s1: untitled — /title <name> to set one")
        );

        screen.inject_remote_update(update_in_topic("/title   fix   login ", 55));
        screen.drain_all();

        assert_eq!(screen.tabs[0].title(), "fix login");
        assert_eq!(
            screen.tabs[0].session.read_title().unwrap(),
            Some("fix login".to_string())
        );
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 55,
                name: "fix login".to_string(),
            }),
            "{queued:?}"
        );
        assert!(
            text_threads(&queued).contains(&(Some(55), "title: fix login".to_string())),
            "{queued:?}"
        );
    }

    #[test]
    fn a_title_set_while_the_topic_is_made_names_the_topic() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();
        let session = screen.tabs[1].session_id();
        let _ = outbound_all(&out);

        screen
            .handle_action_on(1, CommandAction::Title(Some("late name".into())))
            .unwrap();
        assert!(
            !outbound_all(&out)
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "the topic does not exist yet"
        );

        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 91,
        });
        screen.drain_all();

        assert!(
            outbound_all(&out).contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 91,
                name: "late name".to_string(),
            }),
            "the late title reaches the made topic"
        );
        assert!(!screen.tabs[1].auto_title_topic);
    }

    #[test]
    fn remote_new_with_title_creates_named_topic_and_skips_auto_rename() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new Billing Audit"));
        screen.drain_all();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].title(), "Billing Audit");
        assert!(!screen.tabs[1].auto_title_topic);
        let session = screen.tabs[1].session_id();
        let queued = outbound_all(&out);
        assert_eq!(
            created_topics(&queued),
            vec![(700, "Billing Audit".to_string(), session.clone())]
        );

        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 91,
        });
        screen.drain_all();
        let made = outbound_all(&out);
        assert!(
            !made
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "the topic was made with that name: {made:?}"
        );

        screen.tabs[1].runner = None;
        screen.inject_remote_update(update_in_topic("first planner message", 91));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "named topic must not be overwritten: {queued:?}"
        );
        assert_eq!(screen.tabs[1].title(), "Billing Audit");
    }

    #[test]
    fn remote_new_untitled_auto_renames_topic_once_on_first_planner_message() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();
        assert!(screen.tabs[1].auto_title_topic);
        let session = screen.tabs[1].session_id();
        let _ = outbound_all(&out);

        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 91,
        });
        screen.drain_all();
        let _ = outbound_all(&out);

        screen.tabs[1].runner = None;
        screen.inject_remote_update(update_in_topic("add retry logic\nsecond line", 91));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 91,
                name: "add retry logic".to_string(),
            }),
            "{queued:?}"
        );
        assert!(!screen.tabs[1].auto_title_topic);

        screen.inject_remote_update(update_in_topic("second message", 91));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "second message must not rename topic again: {queued:?}"
        );
    }

    #[test]
    fn a_failed_topic_rename_is_said_on_its_tab() {
        let case = fixture(vec![]);
        let (mut screen, _out) = topic_screen(&case, &["s1", "s2"]);
        map_topic_on(&mut screen, &case.base.main_repo, 55, "s2");

        screen.inject_bot_event(BotEvent::TopicRenameFailed {
            thread: 55,
            name: "fix login".to_string(),
        });
        screen.drain_all();

        let line = "the Telegram topic could not be renamed to \"fix login\"";
        let mapped = screen.tabs[1].chat.lines.join("\n");
        assert!(mapped.contains(line), "{mapped}");
        let other = screen.tabs[0].chat.lines.join("\n");
        assert!(!other.contains(line), "{other}");
    }

    #[test]
    fn a_blank_first_message_keeps_the_automatic_topic_rename() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();
        let session = screen.tabs[1].session_id();
        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 91,
        });
        screen.drain_all();
        let _ = outbound_all(&out);

        screen.tabs[1].runner = None;
        screen.inject_remote_update(update_in_topic("\u{200B}", 91));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "a blank line must not name the topic: {queued:?}"
        );
        assert!(screen.tabs[1].auto_title_topic);

        screen.inject_remote_update(update_in_topic("add retry logic", 91));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 91,
                name: "add retry logic".to_string(),
            }),
            "{queued:?}"
        );
    }

    #[test]
    fn remote_new_untitled_then_title_keeps_custom_title_on_first_message() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_text(700, 800, "private", "/new"));
        screen.drain_all();
        let session = screen.tabs[1].session_id();
        screen.inject_bot_event(BotEvent::TopicMade {
            session,
            thread: 91,
        });
        screen.drain_all();
        let _ = outbound_all(&out);

        screen.inject_remote_update(update_in_topic("/title custom name", 91));
        screen.drain_all();
        assert!(!screen.tabs[1].auto_title_topic);
        let _ = outbound_all(&out);

        screen.tabs[1].runner = None;
        screen.inject_remote_update(update_in_topic("first planner message", 91));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "custom /title must not be overwritten: {queued:?}"
        );
        assert_eq!(screen.tabs[1].title(), "custom name");
    }

    #[test]
    fn manual_telegram_topic_is_not_auto_renamed_on_first_message() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(topic_created(90, false));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        assert!(!screen.tabs[1].auto_title_topic);
        let _ = outbound_all(&out);

        screen.tabs[1].runner = None;
        screen.inject_remote_update(update_in_topic("first planner message", 90));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|outbound| matches!(outbound, Outbound::RenameTopic { .. })),
            "manually named topic must not be auto-renamed: {queued:?}"
        );
    }

    #[test]
    fn unmapped_topic_handles_bare_title_and_title_with_name() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        screen.inject_remote_update(update_in_topic("/title", 88));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 1);
        assert!(
            outbound_text(&out)
                .join("\n")
                .contains("no session in this topic yet")
        );

        screen.inject_remote_update(update_in_topic("/title fresh work", 88));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].title(), "fresh work");
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 88,
                name: "fresh work".to_string(),
            }),
            "{queued:?}"
        );
    }

    #[test]
    fn remote_resume_resolves_titles_ambiguity_buttons_and_blocks_traversal() {
        let case = fixture(vec![]);
        saved_session(&case, "20261201-101500-ab11", "first owner line");
        SessionDir::open(&case.base.main_repo, "20261201-101500-ab11")
            .unwrap()
            .write_title("Auth Bug")
            .unwrap();
        saved_session(&case, "20261202-101500-ab12", "billing work");
        SessionDir::open(&case.base.main_repo, "20261202-101500-ab12")
            .unwrap()
            .write_title("Auth Flow")
            .unwrap();

        let (mut screen, out) = topic_screen(&case, &["s1"]);

        // Traversal fails safely without matching anything.
        screen.inject_remote_update(update_text(700, 800, "private", "/resume ../x"));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 1);
        assert!(
            outbound_text(&out)
                .join("\n")
                .contains("no session matching \"../x\"")
        );

        // Unique substring match opens the session directly.
        screen.inject_remote_update(update_text(700, 800, "private", "/resume bug"));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].session_id(), "20261201-101500-ab11");
        let _ = outbound_all(&out);

        // Ambiguous match inside an unmapped topic offers buttons, and tapping claims the topic.
        screen.inject_remote_update(update_in_topic("/resume auth", 95));
        screen.drain_all();
        let queued = outbound_all(&out);
        let labels = offer_choices(&queued);
        assert_eq!(labels.len(), 2, "{queued:?}");
        let offer = offer_in(&screen, Some(95));
        let flow_index = labels
            .iter()
            .position(|label| label.contains("Auth Flow"))
            .unwrap()
            + 1;

        screen.inject_remote_update(tap_in_topic(95, &format!("{} {flow_index}", offer.id)));
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.tabs[2].session_id(), "20261202-101500-ab12");
        let queued = outbound_all(&out);
        assert!(
            queued.contains(&Outbound::RenameTopic {
                chat_id: 700,
                thread: 95,
                name: "Auth Flow".to_string(),
            }),
            "{queued:?}"
        );
    }

    fn update_photo(thread: Option<i64>, file_id: &str, caption: Option<&str>) -> Value {
        let mut message = json!({
            "message_id": 10,
            "date": now_ms() / 1000,
            "chat": { "id": 700, "type": "private" },
            "from": { "id": 800, "is_bot": false, "first_name": "Owner" },
            "photo": [{ "file_id": file_id, "file_size": 1200, "width": 100, "height": 100 }],
        });
        if let Some(caption) = caption {
            message["caption"] = json!(caption);
        }
        if let Some(thread) = thread {
            message["is_topic_message"] = json!(true);
            message["message_thread_id"] = json!(thread);
        }
        json!({ "update_id": 1, "message": message })
    }

    const FAKE_PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-bytes";

    #[test]
    fn a_telegram_photo_queues_download_saves_under_session_and_attaches_to_message() {
        let case = fixture(vec![]);
        let (mut screen, out) = phone_screen(&case, &["s1"]);

        screen.inject_remote_update(update_photo(None, "photo-1", Some("fix this button")));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert_eq!(
            queued,
            vec![Outbound::DownloadPhoto {
                file_id: "photo-1".to_string(),
                thread: None,
                caption: "fix this button".to_string(),
            }]
        );

        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: None,
            caption: "fix this button".to_string(),
            bytes: Ok(FAKE_PNG.to_vec()),
        });
        screen.drain_all();

        let dir = crate::attachments::dir(&screen.tabs[0].main_repo, "s1");
        let files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert_eq!(std::fs::read(&files[0]).unwrap(), FAKE_PNG);
        let text = screen.tabs[0].chat.lines.join("\n");
        assert!(text.contains("fix this button"), "{text}");
        assert!(text.contains("[image 1]"), "{text}");
        assert!(
            text.contains(&files[0].display().to_string()),
            "{text} missing {}",
            files[0].display()
        );
    }

    #[test]
    fn a_captionless_photo_and_an_open_lane_photo_dispatch_properly() {
        let case = fixture(vec![]);
        let (mut screen, out) = phone_screen(&case, &["s1"]);
        if let Some(remote) = &mut screen.remote {
            remote.config.telegram.as_mut().unwrap().lanes = vec!["w1".to_string()];
        }

        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: None,
            caption: String::new(),
            bytes: Ok(FAKE_PNG.to_vec()),
        });
        screen.drain_all();
        let text = screen.tabs[0].chat.lines.join("\n");
        assert!(text.contains("See the attached image(s)"), "{text}");

        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: None,
            caption: "@w1 update this".to_string(),
            bytes: Ok(FAKE_PNG.to_vec()),
        });
        screen.drain_all();
        let text = screen.tabs[0].chat.lines.join("\n");
        assert!(text.contains("@w1 update this"), "{text}");
        let _ = outbound_all(&out);
    }

    #[test]
    fn photo_download_and_invalid_bytes_report_errors_without_attaching() {
        let case = fixture(vec![]);
        let (mut screen, out) = phone_screen(&case, &["s1"]);

        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: None,
            caption: "nope".to_string(),
            bytes: Err(crate::remote::telegram::ApiError::TooLarge),
        });
        screen.drain_all();
        assert_eq!(
            outbound_text(&out),
            vec!["could not download the image (file is over 10 MB)"]
        );

        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: None,
            caption: "nope".to_string(),
            bytes: Ok(b"not an image".to_vec()),
        });
        screen.drain_all();
        assert_eq!(
            outbound_text(&out),
            vec!["image was not attached: not a PNG, JPEG, GIF or WebP image"]
        );
        assert!(!crate::attachments::dir(&screen.tabs[0].main_repo, "s1").exists());
    }

    #[test]
    fn raw_session_and_misrouted_topic_photos_refuse_before_downloading() {
        let case = fixture(vec![]);
        let (mut screen, out) = topic_screen(&case, &["s1"]);

        // Raw session declines before downloading and ignores late PhotoFetched.
        screen.declining_remote = true;
        screen.inject_remote_update(update_photo(None, "p-raw", Some("hi")));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|m| matches!(m, Outbound::DownloadPhoto { .. }))
        );
        assert!(sent_text(&queued).contains("raw session"));

        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: None,
            caption: "late".to_string(),
            bytes: Ok(FAKE_PNG.to_vec()),
        });
        screen.drain_all();
        assert!(sent_text(&outbound_all(&out)).contains("raw session"));
        screen.declining_remote = false;

        // Mapped topic routes the photo to that session; outside refuses without downloading.
        screen.map_topic(50, 0);
        screen.inject_remote_update(update_photo(None, "p-out", Some("outside")));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|m| matches!(m, Outbound::DownloadPhoto { .. }))
        );
        assert!(sent_text(&queued).contains("tab 1 has its own topic"));

        // Another folder's topic refuses without downloading.
        let other = tempfile::tempdir().unwrap();
        let other_repo = other.path().to_path_buf();
        screen.change_topic(|map| {
            map.insert(
                60,
                TopicEntry {
                    repo: other_repo.clone(),
                    session: "20261201-101500-ff99".to_string(),
                },
            )
        });
        screen.inject_remote_update(update_photo(Some(60), "p-other", Some("hi")));
        screen.drain_all();
        let queued = outbound_all(&out);
        assert!(
            !queued
                .iter()
                .any(|m| matches!(m, Outbound::DownloadPhoto { .. }))
        );
        assert!(sent_text(&queued).contains("this topic is a session in"));

        // Mapped topic saves under that tab's session.
        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: Some(50),
            caption: "in topic".to_string(),
            bytes: Ok(FAKE_PNG.to_vec()),
        });
        screen.drain_all();
        assert!(crate::attachments::dir(&screen.tabs[0].main_repo, "s1").is_dir());

        // Unmapped topic opens and maps a new tab.
        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: Some(77),
            caption: "new topic".to_string(),
            bytes: Ok(FAKE_PNG.to_vec()),
        });
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tab_thread(1), Some(77));
        let new_id = screen.tabs[1].session_id();
        assert!(crate::attachments::dir(&screen.tabs[1].main_repo, &new_id).is_dir());

        // Closed topic session reopens it and attaches.
        saved_session(&case, "20261203-101500-cc01", "closed session");
        let main_repo = screen.base.main_repo.clone();
        screen.change_topic(|map| {
            map.insert(
                88,
                TopicEntry {
                    repo: main_repo.clone(),
                    session: "20261203-101500-cc01".to_string(),
                },
            )
        });
        screen.inject_bot_event(BotEvent::PhotoFetched {
            thread: Some(88),
            caption: "reopen me".to_string(),
            bytes: Ok(FAKE_PNG.to_vec()),
        });
        screen.drain_all();
        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.tabs[2].session_id(), "20261203-101500-cc01");
        assert!(crate::attachments::dir(&main_repo, "20261203-101500-cc01").is_dir());
        let _ = outbound_all(&out);
    }

    #[test]
    fn a_remote_clean_offers_a_button_and_tapping_it_removes_the_worktree() {
        let case = fixture(vec![]);
        let (mut screen, out) = phone_screen(&case, &["s1"]);
        let repo = screen.base.main_repo.clone();
        let data = screen.base.data_home.clone();
        let old = crate::chat::clean_cmd::tests::make_finished_worktree(
            &repo,
            &data,
            "20260101-000000-0001",
            "old finished run",
        );
        let _latest = crate::chat::clean_cmd::tests::make_finished_worktree(
            &repo,
            &data,
            "20260101-000000-0002",
            "latest run",
        );

        screen.inject_remote_update(update_text(700, 800, "private", "/clean"));
        let start = std::time::Instant::now();
        let mut offer_id = None;
        while start.elapsed() < Duration::from_secs(5) && offer_id.is_none() {
            screen.drain_all();
            for msg in out.try_iter() {
                if let Outbound::Choices {
                    offer,
                    labels,
                    text,
                    ..
                } = msg
                {
                    assert!(text.contains("goes   20260101-000000-0001"), "{text}");
                    assert!(text.contains("stays  20260101-000000-0002"), "{text}");
                    assert_eq!(labels, vec!["Remove 1 worktree".to_string()]);
                    offer_id = Some(offer);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let offer_id = offer_id.expect("/clean offer button");
        assert!(old.worktree.exists());

        screen.inject_remote_update(update_tap(700, 800, "private", &format!("{offer_id} 1")));
        let start = std::time::Instant::now();
        let mut removed = false;
        while start.elapsed() < Duration::from_secs(5) && !removed {
            screen.drain_all();
            for msg in out.try_iter() {
                if let Outbound::Text { text, .. } = msg
                    && text.contains("removed")
                {
                    assert!(text.contains(&old.branch), "{text}");
                    removed = true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(removed, "expected removal confirmation message");
        assert!(!old.worktree.exists());

        // Re-running /clean when only the kept latest run remains sends text, no button offer.
        screen.inject_remote_update(update_text(700, 800, "private", "/clean"));
        let start = std::time::Instant::now();
        let mut saw_text = false;
        while start.elapsed() < Duration::from_secs(5) && !saw_text {
            screen.drain_all();
            for msg in out.try_iter() {
                assert!(
                    !matches!(msg, Outbound::Choices { .. }),
                    "unexpected button offer: {msg:?}"
                );
                if let Outbound::Text { text, .. } = msg
                    && text.contains("stays  20260101-000000-0002")
                {
                    assert!(!text.contains("/clean yes"), "{text}");
                    saw_text = true;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_text, "expected kept-only scan message");
    }
}
