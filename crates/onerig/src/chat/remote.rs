//! The chat screen's side of remote control (design sections 2.2 to 2.8):
//! starting the Telegram threads, pairing, the target tab, inbound commands
//! and the outbound taps. Everything here is an `impl Screen` block so
//! `tabs.rs` stays the tab bar and the event loop.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use serde_json::Value;

use super::render::RemoteBadge;
use super::state::RemoteAction;
use super::tabs::Screen;
use super::{OutboundTap, Tab, now_ms};
use crate::remote::pairing::{PairResult, Pairing};
use crate::remote::telegram::{
    RealClock, STATE_POLLING, STATE_RETRYING, UreqBot, run_poller, run_sender,
};
use crate::remote::{self, Outbound, RemoteCommand, RemoteConfig, TelegramConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteStatus {
    Telegram,
    Retrying,
    Stopped(String),
    Off,
    Unpaired,
}

/// The screen's side of remote control: the paired configuration, the two
/// channels, and the pairing offer. The threads are kept only so they are not
/// joined at shutdown; they stop on the shared flag by themselves.
pub(super) struct RemoteControl {
    config: RemoteConfig,
    path: PathBuf,
    status: RemoteStatus,
    pairing: Option<Pairing>,
    first_name: Option<String>,
    ignored: usize,
    #[allow(dead_code)] // tests inject updates through it
    update_tx: Sender<Value>,
    update_rx: Receiver<Value>,
    #[allow(dead_code)] // tests inject states through it
    state_tx: Sender<String>,
    state_rx: Receiver<String>,
    out_tx: Sender<Outbound>,
    stop: Arc<AtomicBool>,
    _threads: Vec<JoinHandle<()>>,
}

impl RemoteControl {
    fn badge(&self) -> Option<RemoteBadge> {
        match self.status {
            RemoteStatus::Telegram => Some(RemoteBadge::Telegram),
            RemoteStatus::Retrying => Some(RemoteBadge::Retrying),
            RemoteStatus::Stopped(_) | RemoteStatus::Off | RemoteStatus::Unpaired => None,
        }
    }

    fn is_live(&self) -> bool {
        matches!(self.status, RemoteStatus::Telegram | RemoteStatus::Retrying)
    }

    fn chat_id(&self) -> Option<i64> {
        self.config
            .telegram
            .as_ref()
            .map(|telegram| telegram.chat_id)
    }

    fn status_text(&self) -> String {
        match &self.status {
            RemoteStatus::Telegram => "telegram".to_string(),
            RemoteStatus::Retrying => "retrying".to_string(),
            RemoteStatus::Stopped(reason) => format!("stopped: {reason}"),
            RemoteStatus::Off => "off".to_string(),
            RemoteStatus::Unpaired => "not paired".to_string(),
        }
    }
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
        if config.telegram.is_none() {
            return;
        }
        let Some(token) = token else {
            self.say("remote control is off: ONERIG_TELEGRAM_TOKEN is not set");
            return;
        };
        self.install_remote(config, token);
    }

    fn read_remote_config(&self) -> anyhow::Result<RemoteConfig> {
        remote::load(&self.base.remote_path)
    }

    fn install_remote(&mut self, config: RemoteConfig, token: String) {
        let (update_tx, update_rx) = mpsc::channel();
        let (state_tx, state_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let status = if config.telegram.is_some() {
            RemoteStatus::Telegram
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
            update_tx: update_tx.clone(),
            update_rx,
            state_tx: state_tx.clone(),
            state_rx,
            out_tx,
            stop: stop.clone(),
            _threads: Vec::new(),
        });
        self.remote_target = self.active;
        self.spawn_remote_threads(token, update_tx, state_tx, out_rx, stop);
        self.refresh_remote_taps();
    }

    fn spawn_remote_threads(
        &mut self,
        token: String,
        update_tx: Sender<Value>,
        state_tx: Sender<String>,
        out_rx: Receiver<Outbound>,
        stop: Arc<AtomicBool>,
    ) {
        let halt = self.base.stop.clone();
        let poller_stop = stop.clone();
        let poller_update = update_tx.clone();
        let poller_state = state_tx.clone();
        let poller_token = token.clone();
        let poller = std::thread::spawn(move || {
            let mut api = UreqBot::new(poller_token);
            let quit = move || {
                poller_stop.load(Ordering::Relaxed) || halt.quit_flag().load(Ordering::Relaxed)
            };
            run_poller(
                &mut api,
                &RealClock,
                &quit,
                &mut |update| {
                    let _ = poller_update.send(update);
                },
                &mut |state| {
                    let _ = poller_state.send(state.to_string());
                },
            );
        });
        let halt = self.base.stop.clone();
        let sender = std::thread::spawn(move || {
            let mut api = UreqBot::new(token);
            let quit =
                move || stop.load(Ordering::Relaxed) || halt.quit_flag().load(Ordering::Relaxed);
            run_sender(&mut api, &out_rx, &RealClock, &quit);
        });
        if let Some(remote) = &mut self.remote {
            remote._threads.push(poller);
            remote._threads.push(sender);
        }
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
            self.say_to(
                index,
                "remote control is off: ONERIG_TELEGRAM_TOKEN is not set",
            );
            return false;
        };
        self.install_remote(config, token);
        true
    }

    fn refresh_remote_taps(&mut self) {
        let tap = self
            .remote
            .as_ref()
            .filter(|remote| remote.is_live())
            .and_then(|remote| {
                remote.chat_id().map(|chat_id| OutboundTap {
                    chat_id,
                    tx: remote.out_tx.clone(),
                })
            });
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            tab.outbound = if index == self.remote_target {
                tap.clone()
            } else {
                None
            };
        }
    }

    pub(super) fn drain_remote(&mut self) -> bool {
        let mut changed = false;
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
        changed
    }

    fn on_remote_state(&mut self, state: &str) {
        let mut stopped = None;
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
                STATE_RETRYING => remote.status = RemoteStatus::Retrying,
                other => {
                    remote.status = RemoteStatus::Stopped(other.to_string());
                    remote.stop.store(true, Ordering::Relaxed);
                    stopped = Some(format!("remote control stopped: {other}"));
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
            Ok(accepted) => {
                if let Some(remote) = &mut self.remote {
                    remote.first_name = Some(accepted.first_name);
                }
                let command = remote::parse_command(&accepted.text, &telegram.lanes);
                self.handle_remote_command(command, &accepted.text);
            }
            Err(_) => {
                if let Some(remote) = &mut self.remote {
                    remote.ignored += 1;
                }
            }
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
            saved = Some(remote::save(&remote.path, &remote.config));
        }
        self.refresh_remote_taps();
        match saved {
            Some(Err(err)) => self.say(&format!(
                "remote paired with {first_name}, but cannot write remote.toml: {err}"
            )),
            _ => self.say(&format!("remote paired with {first_name}")),
        }
    }

    fn handle_remote_command(&mut self, command: RemoteCommand, raw: &str) {
        if self.tabs.is_empty() {
            return;
        }
        self.ensure_remote_target();
        let index = self.remote_target;
        match command {
            RemoteCommand::Status => {
                let answer = self.remote_status_text();
                self.remote_record_and_answer(index, raw, &answer);
            }
            RemoteCommand::Tab(number) => self.handle_remote_tab(index, raw, number),
            RemoteCommand::Go(id) => self.handle_remote_go(index, raw, &id),
            RemoteCommand::Stop => self.remote_submit(index, raw, "/stop"),
            RemoteCommand::Btw(question) => {
                self.remote_submit(index, raw, &format!("/btw {question}"));
            }
            RemoteCommand::Lane { lane, task } => {
                self.remote_submit(index, raw, &format!("@{lane} {task}"));
            }
            RemoteCommand::Planner(text) => self.remote_submit(index, raw, &text),
            RemoteCommand::Refused(reason) => {
                self.remote_record_and_answer(index, raw, &reason);
            }
            RemoteCommand::Pair(_) => {
                self.remote_record_and_answer(index, raw, "not from remote control");
            }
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
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        self.remote_target = target;
        self.refresh_remote_taps();
        self.say_to(index, &format!("remote target: tab {number}"));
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

    fn remote_submit(&mut self, index: usize, raw: &str, line: &str) {
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        let action = {
            let tab = &mut self.tabs[index];
            let config = tab.config.clone();
            tab.chat.submit_text(line, &config)
        };
        if index < self.tabs.len() {
            self.tabs[index].owner_recorded = true;
            let _ = self.handle_action_on(index, action);
            if let Some(tab) = self.tabs.get_mut(index) {
                tab.owner_recorded = false;
            }
        }
        self.send_pushed(index, before);
    }

    fn remote_record_and_answer(&mut self, index: usize, raw: &str, answer: &str) {
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        self.say_to(index, answer);
        self.send_pushed(index, before);
    }

    /// Sends the lines a remote command pushed on its target tab. The remote
    /// line itself was recorded before the marker, so the phone does not get
    /// its own message echoed back.
    fn send_pushed(&mut self, index: usize, before: u64) {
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

    fn tell_phone(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(remote) = &self.remote
            && remote.is_live()
            && let Some(chat_id) = remote.chat_id()
        {
            let _ = remote.out_tx.send(Outbound {
                chat_id,
                text: text.to_string(),
            });
        }
    }

    fn remote_status_text(&self) -> String {
        let mut lines = self.remote_status_header();
        lines.push("tabs:".to_string());
        for (index, tab) in self.tabs.iter().enumerate() {
            let marker = if index == self.remote_target {
                " *"
            } else {
                ""
            };
            lines.push(format!(
                "  {}. {}{marker}  {}",
                index + 1,
                tab.session_id(),
                tab_remote_status(tab)
            ));
        }
        lines.join("\n")
    }

    fn remote_status_header(&self) -> Vec<String> {
        match &self.remote {
            Some(remote) => {
                let mut lines = vec![format!("remote: {}", remote.status_text())];
                if let Some(first_name) = &remote.first_name {
                    lines.push(format!("remote paired: {first_name}"));
                }
                lines.push(format!("remote target: tab {}", self.remote_target + 1));
                lines.push(format!("remote: {} messages ignored", remote.ignored));
                lines
            }
            None => {
                let configured = self
                    .read_remote_config()
                    .ok()
                    .and_then(|config| config.telegram)
                    .is_some();
                let state = if configured && remote::telegram_token().is_none() {
                    "remote control is off: ONERIG_TELEGRAM_TOKEN is not set"
                } else if configured {
                    "remote control is off"
                } else {
                    "remote control is not configured"
                };
                vec![state.to_string()]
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
            RemoteAction::Unpair => self.remote_unpair(index),
        }
    }

    fn remote_off(&mut self, index: usize) {
        let Some(remote) = &mut self.remote else {
            self.say_to(index, "remote control is not running");
            return;
        };
        remote.stop.store(true, Ordering::Relaxed);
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
            if !stopped {
                remote.status = RemoteStatus::Unpaired;
            }
        }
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
        let (out_tx, out_rx) = mpsc::channel();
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
            update_tx: update_tx.clone(),
            update_rx,
            state_tx: state_tx.clone(),
            state_rx,
            out_tx,
            stop: Arc::new(AtomicBool::new(false)),
            _threads: Vec::new(),
        });
        self.remote_target = self.active;
        self.refresh_remote_taps();
        out_rx
    }

    #[cfg(test)]
    pub(super) fn inject_remote_update(&self, update: Value) {
        if let Some(remote) = &self.remote {
            let _ = remote.update_tx.send(update);
        }
    }

    #[cfg(test)]
    pub(super) fn inject_remote_state(&self, state: &str) {
        if let Some(remote) = &self.remote {
            let _ = remote.state_tx.send(state.to_string());
        }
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
        }
    }

    /// Keeps the target valid after `close_tab` removed `index`.
    pub(super) fn remote_after_close(&mut self, index: usize, was_target: bool) {
        if was_target {
            self.remote_target = self.active;
            self.refresh_remote_taps();
            self.tell_phone(&format!(
                "remote target closed; now tab {}",
                self.remote_target + 1
            ));
        } else if index < self.remote_target {
            self.remote_target -= 1;
        }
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

fn tab_remote_status(tab: &Tab) -> String {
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
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::state::CommandAction;
    use crate::chat::tabs::CloseOutcome;
    use crate::chat::test_support::fixture;
    use onerig_core::plan::{Plan, VerdictKind};
    use onerig_core::runner::HarnessEvent;
    use onerig_core::session::{SessionDir, TranscriptEntry};
    use onerig_core::store::{LogEntry, LogRecord, PauseReason, StateEvent};
    use onerig_core::turn::Proposal;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn open(case: &crate::chat::test_support::Fixture, ids: &[&str]) -> Vec<Tab> {
        ids.iter()
            .map(|id| {
                let session = SessionDir::create(&case.base.main_repo, id).unwrap();
                Tab::new(&case.base, session, false).unwrap()
            })
            .collect()
    }

    fn proposal() -> Proposal {
        Proposal {
            goal: "Add a file".into(),
            plan: Plan { tasks: Vec::new() },
        }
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
        rx.try_iter().map(|outbound| outbound.text).collect()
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
        let milestones = outbound_text(&out);
        assert_eq!(
            milestones,
            [
                "run r1 started: goal",
                "reviewer: approve — good",
                "paused (quota): wait",
                "run done: b",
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
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("ONERIG_TELEGRAM_TOKEN is not set")
        );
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
}
