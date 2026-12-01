//! The screen around the tabs: the event loop that drains every tab's
//! background work, the update check, and the shutdown that releases every
//! session lock (design section 6.9). The tab strip itself is part B.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use onerig_core::config::Config;
use onerig_core::session::SessionDir;
use onerig_core::store::LockError;
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{Event, KeyEvent};

use super::render::{TabLabel, View};
use super::sessions::{SessionPick, SessionPicker, list_sessions};
use super::state::CommandAction;
use super::{
    ChatExit, Tab, TabBase, TerminalEvent, classify_event, join_thread, new_session_id,
    read_terminal_event, render,
};
use crate::update;

pub(super) struct Screen {
    pub(super) base: TabBase,
    pub(super) tabs: Vec<Tab>,
    pub(super) active: usize,
    pub(super) exit: ChatExit,
    update_thread: Option<JoinHandle<()>>,
    update_rx: Receiver<String>,
    pub(super) update_tx: Sender<String>,
    update_note: Option<String>,
    pub(super) sessions: Option<SessionPicker>,
}

impl Screen {
    /// The last tab is the active one: it is the one the command line opened.
    pub(super) fn new(base: TabBase, tabs: Vec<Tab>) -> Screen {
        let active = tabs.len().saturating_sub(1);
        let (update_tx, update_rx) = mpsc::channel();
        Screen {
            base,
            tabs,
            active,
            exit: ChatExit::Quit,
            update_thread: None,
            update_rx,
            update_tx,
            update_note: None,
            sessions: None,
        }
    }

    /// The whole screen at a terminal: the daily check runs beside the event
    /// loop, and the shutdown joins every tab before the terminal is restored.
    pub(super) fn run(mut self) -> anyhow::Result<ChatExit> {
        self.start_update_check();
        let mut terminal = ratatui::init();
        let result = self.event_loop(&mut terminal);
        self.shutdown();
        ratatui::restore();
        result?;
        Ok(self.exit)
    }

    /// The daily check; started from `run`, not `new`, so tests never touch
    /// the network.
    pub(super) fn start_update_check(&mut self) {
        if !update::check_enabled(std::env::var_os(update::NO_CHECK_ENV).as_deref()) {
            return;
        }
        let tx = self.update_tx.clone();
        self.update_thread = Some(update::spawn_check(
            self.base.exe.clone(),
            self.base.data_home.clone(),
            self.base.stop.with_shared_quit(),
            move |latest| {
                let _ = tx.send(latest);
            },
        ));
    }

    pub(super) fn event_loop<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> anyhow::Result<()> {
        self.run_loop(terminal, read_terminal_event)
    }

    pub(super) fn run_loop<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        mut next_event: impl FnMut() -> anyhow::Result<Option<Event>>,
    ) -> anyhow::Result<()> {
        let _ = terminal.draw(|frame| render::render(&self.view(), frame));
        while !self.quit_requested() {
            let ev = next_event()?;
            if !self.apply_frame(terminal, ev)? {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn quit_requested(&self) -> bool {
        self.base.stop.quit_flag().load(Ordering::Relaxed)
    }

    pub(super) fn apply_frame<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        ev: Option<Event>,
    ) -> anyhow::Result<bool> {
        let mut dirty = self.drain_all();
        let quit = match ev.map(classify_event).unwrap_or(TerminalEvent::Ignore) {
            TerminalEvent::Key(key) => {
                dirty = true;
                self.on_key(key)?
            }
            TerminalEvent::Resize => {
                dirty = true;
                false
            }
            TerminalEvent::Ignore => false,
        };
        if dirty && !quit {
            let _ = terminal.draw(|frame| render::render(&self.view(), frame));
        }
        Ok(!quit && !self.quit_requested())
    }

    /// Keys reach the session list while it is open and the active tab
    /// otherwise; the screen answers the tab commands and the update check.
    fn on_key(&mut self, key: KeyEvent) -> anyhow::Result<bool> {
        if self.sessions.is_some() {
            return Ok(self.on_session_key(key));
        }
        let action = {
            // The tab's own configuration: `/model` updates it, not the base.
            let tab = &mut self.tabs[self.active];
            tab.chat.handle_key(key, &tab.config)
        };
        self.handle_action(action)
    }

    fn on_session_key(&mut self, key: KeyEvent) -> bool {
        let pick = match &mut self.sessions {
            Some(picker) => picker.handle_key(key),
            None => return false,
        };
        match pick {
            SessionPick::None => false,
            SessionPick::Close => {
                self.sessions = None;
                false
            }
            SessionPick::Open(id) => {
                self.sessions = None;
                self.open_session(&id);
                false
            }
        }
    }

    fn handle_action(&mut self, action: CommandAction) -> anyhow::Result<bool> {
        if let Some(quit) = self.tab_command(&action) {
            return Ok(quit);
        }
        if self.refused(&action) {
            return Ok(false);
        }
        match action {
            CommandAction::Update => Ok(self.request_update()),
            CommandAction::SaveConfig(config, summary) => {
                self.save_config(config, &summary);
                Ok(false)
            }
            other => self.tabs[self.active].handle_action(other),
        }
    }

    /// The screen's own commands, `Some(quit)` when the action was one of them.
    fn tab_command(&mut self, action: &CommandAction) -> Option<bool> {
        match action {
            CommandAction::Quit => Some(true),
            CommandAction::CloseTab => Some(self.close_tab()),
            CommandAction::NewTab => {
                self.new_tab();
                Some(false)
            }
            CommandAction::NextTab => {
                self.cycle_tab(1);
                Some(false)
            }
            CommandAction::PrevTab => {
                self.cycle_tab(-1);
                Some(false)
            }
            CommandAction::SwitchTab(number) => {
                self.switch_tab(*number);
                Some(false)
            }
            CommandAction::OpenSessions => {
                self.open_sessions();
                Some(false)
            }
            _ => None,
        }
    }

    /// Actions another tab's work rules out, the refusal is already said.
    fn refused(&mut self, action: &CommandAction) -> bool {
        match action {
            CommandAction::OpenModelPicker | CommandAction::Update => self.refuse_other_tab_work(),
            CommandAction::Go | CommandAction::DirectLane { .. } => self.folder_in_use(),
            _ => false,
        }
    }

    fn new_tab(&mut self) {
        let session =
            match SessionDir::create(&self.base.main_repo, &new_session_id(std::process::id())) {
                Ok(session) => session,
                Err(err) => {
                    self.say(&format!("cannot open a new tab: {err}"));
                    return;
                }
            };
        let tab = Tab::new(&self.base, session, false);
        self.push_tab(tab, "cannot open a new tab");
    }

    fn open_session(&mut self, id: &str) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.session_id() == id) {
            self.active = index;
            return;
        }
        let session = match SessionDir::open(&self.base.main_repo, id) {
            Ok(session) => session,
            Err(err) => {
                self.say(&format!("cannot open session {id}: {err}"));
                return;
            }
        };
        // One lock attempt, by the tab itself: locking, unlocking and locking
        // again races with children other threads fork, which inherit the
        // lock file for a moment.
        match Tab::new(&self.base, session, true) {
            Err(err) if matches!(err.downcast_ref(), Some(LockError::Held { .. })) => {
                self.say(&format!("session {id} is open in another onerig"));
            }
            tab => self.push_tab(tab, &format!("cannot open session {id}")),
        }
    }

    fn push_tab(&mut self, tab: anyhow::Result<Tab>, error: &str) {
        match tab {
            Ok(mut tab) => {
                tab.chat.update_note.clone_from(&self.update_note);
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
            }
            Err(err) => self.say(&format!("{error}: {err}")),
        }
    }

    fn close_tab(&mut self) -> bool {
        let busy = {
            let chat = &self.tabs[self.active].chat;
            chat.main_busy
                .clone()
                .or_else(|| chat.side_busy.then(|| "btw".to_string()))
        };
        if let Some(action) = busy {
            self.say(&format!("busy: {action} — /stop it first"));
            return false;
        }
        self.tabs[self.active].close();
        self.tabs.remove(self.active);
        if self.tabs.is_empty() {
            return true;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        false
    }

    fn cycle_tab(&mut self, delta: isize) {
        let count = self.tabs.len();
        if count == 0 {
            return;
        }
        self.active = (self.active as isize + delta).rem_euclid(count as isize) as usize;
    }

    fn switch_tab(&mut self, number: usize) {
        match number.checked_sub(1) {
            Some(index) if index < self.tabs.len() => self.active = index,
            _ => self.say(&format!("no tab {number}")),
        }
    }

    fn open_sessions(&mut self) {
        self.sessions = Some(SessionPicker::new(list_sessions(&self.base.main_repo)));
    }

    fn save_config(&mut self, config: Config, summary: &str) {
        if !self.tabs[self.active].apply_new_config(config.clone(), summary) {
            return;
        }
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if index != self.active {
                tab.reload_config(&config);
            }
        }
        self.base.config = config;
    }

    /// True when another tab is working; the message names it.
    fn refuse_other_tab_work(&mut self) -> bool {
        match self.other_working_tab() {
            Some(number) => {
                self.say(&format!("busy: tab {number} works — wait or /stop it"));
                true
            }
            None => false,
        }
    }

    fn other_working_tab(&self) -> Option<usize> {
        self.tabs
            .iter()
            .enumerate()
            .find(|(index, tab)| *index != self.active && tab.works())
            .map(|(index, _)| index + 1)
    }

    /// True when a plain folder's only run is in another tab; the message
    /// names it and the action is dropped.
    fn folder_in_use(&mut self) -> bool {
        if !self.base.plain_folder {
            return false;
        }
        match self.other_run_tab() {
            Some(number) => {
                self.say(&format!("the folder is in use by tab {number}'s run"));
                true
            }
            None => false,
        }
    }

    fn other_run_tab(&self) -> Option<usize> {
        self.tabs
            .iter()
            .enumerate()
            .find(|(index, tab)| {
                *index != self.active
                    && matches!(tab.chat.main_busy.as_deref(), Some("run" | "resuming run"))
            })
            .map(|(index, _)| index + 1)
    }

    fn say(&mut self, text: &str) {
        self.tabs[self.active].chat.push_system(text);
    }

    fn drain_all(&mut self) -> bool {
        let mut changed = false;
        for tab in &mut self.tabs {
            changed |= tab.drain_bg();
        }
        changed | self.drain_updates()
    }

    /// A newer release is a note on every tab, whatever it was doing.
    fn drain_updates(&mut self) -> bool {
        let mut changed = false;
        while let Ok(note) = self.update_rx.try_recv() {
            self.update_note = Some(note);
            changed = true;
        }
        if changed {
            let note = self.update_note.clone();
            for tab in &mut self.tabs {
                tab.chat.update_note.clone_from(&note);
            }
        }
        changed
    }

    /// `/update` asks for an install and a restart; true means the screen
    /// quits. The restart reopens every tab, the active one last.
    pub(super) fn request_update(&mut self) -> bool {
        let active = &mut self.tabs[self.active];
        if active.chat.side_busy {
            active.chat.push_system("busy: btw — wait for its answer");
            return false;
        }
        if cfg!(windows) {
            active.chat.push_system(
                "/update is not ready on Windows yet: quit and run `cargo install onerig --locked`",
            );
            return false;
        }
        if let Err(message) = update::install_root(&self.base.exe) {
            active.chat.push_system(&message);
            return false;
        }
        let mut sessions: Vec<String> = self.tabs.iter().map(Tab::session_id).collect();
        let active_id = sessions.remove(self.active);
        sessions.push(active_id);
        self.exit = ChatExit::Update { sessions };
        true
    }

    /// Quits everything: the shared quit flag first, then every tab's threads,
    /// then the update check. Locks go with the tabs.
    pub(super) fn shutdown(&mut self) {
        self.base.stop.quit_flag().store(true, Ordering::Relaxed);
        for tab in &mut self.tabs {
            tab.close();
        }
        join_thread(&mut self.update_thread);
    }

    fn view(&self) -> View<'_> {
        View {
            chat: &self.tabs[self.active].chat,
            tabs: self
                .tabs
                .iter()
                .map(|tab| TabLabel {
                    title: tab.title(),
                    working: tab.works(),
                })
                .collect(),
            active: self.active,
            modal: self.sessions.as_ref().map(SessionPicker::view),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::test_support::fixture;
    use crate::chat::{ChatContext, open_screen};
    use onerig_core::plan::Plan;
    use onerig_core::session::{SessionDir, TranscriptEntry, TranscriptRecord};
    use onerig_core::store::{Lock, LockError};
    use onerig_core::turn::Proposal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use serde_json::json;
    use std::path::Path;
    use std::time::Duration;

    fn open(case: &crate::chat::test_support::Fixture, ids: &[&str]) -> Vec<Tab> {
        open_from(&case.base, ids)
    }

    fn open_from(base: &TabBase, ids: &[&str]) -> Vec<Tab> {
        ids.iter()
            .map(|id| {
                let session = SessionDir::create(&base.main_repo, id).unwrap();
                Tab::new(base, session, false).unwrap()
            })
            .collect()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn proposal() -> Proposal {
        Proposal {
            goal: "Add a file".into(),
            plan: Plan { tasks: Vec::new() },
        }
    }

    fn owner_record(text: &str) -> TranscriptRecord {
        TranscriptRecord {
            ts: 1,
            entry: TranscriptEntry::Owner {
                text: text.to_string(),
                btw: false,
            },
        }
    }

    fn session_with(repo: &Path, id: &str, text: &str) -> SessionDir {
        let session = SessionDir::create(repo, id).unwrap();
        session.append(&owner_record(text)).unwrap();
        session
    }

    fn wait_screen(screen: &mut Screen) {
        let start = std::time::Instant::now();
        while screen.tabs.iter().any(Tab::works) && start.elapsed() < Duration::from_secs(10) {
            screen.drain_all();
            std::thread::sleep(Duration::from_millis(10));
        }
        screen.drain_all();
        for tab in &screen.tabs {
            assert!(tab.chat.main_busy.is_none(), "main action never finished");
            assert!(!tab.chat.side_busy, "side action never finished");
        }
    }

    fn context(base: &TabBase, sessions: Vec<SessionDir>, resume: bool) -> ChatContext {
        ChatContext {
            config: base.config.clone(),
            config_path: base.config_path.clone(),
            main_repo: base.main_repo.clone(),
            data_home: base.data_home.clone(),
            stop: base.stop.clone(),
            exe: base.exe.clone(),
            plain_folder: false,
            sessions,
            resume,
        }
    }

    /// A lock dropped a moment ago can still look held: a child process forked
    /// by another test thread inherits the open lock file until the kernel
    /// closes it at `exec`. So a re-lock retries for a moment.
    fn relock(session: &SessionDir) -> Result<Lock, LockError> {
        let start = std::time::Instant::now();
        loop {
            match session.lock() {
                Err(LockError::Held { .. }) if start.elapsed() < Duration::from_secs(2) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => return other,
            }
        }
    }

    #[test]
    fn two_sessions_open_as_two_tabs_and_the_last_is_active() {
        let case = fixture(vec![]);
        let s1 = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let s2 = SessionDir::create(&case.base.main_repo, "s2").unwrap();

        let screen = open_screen(context(&case.base, vec![s1, s2], false)).unwrap();

        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 1);
    }

    #[test]
    fn a_session_locked_elsewhere_cannot_open_as_a_tab() {
        let case = fixture(vec![]);
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let held = session.lock().unwrap();

        let attempt = Tab::new(&case.base, session, false);

        assert!(attempt.is_err());
        drop(held);
    }

    #[test]
    fn closing_a_tab_releases_its_lock_and_leaves_quit_alone() {
        let case = fixture(vec![]);
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let mut tab = Tab::new(&case.base, session, false).unwrap();

        tab.close();

        let quit = case.base.stop.quit_flag().load(Ordering::Relaxed);
        drop(tab);
        let reopened = SessionDir::open(&case.base.main_repo, "s1").unwrap();
        let relocked = relock(&reopened);
        assert!(relocked.is_ok(), "{:?}", relocked.err());
        assert!(!quit);
    }

    #[test]
    fn quitting_stops_every_tab_and_releases_every_lock() {
        let case = fixture(vec![]);
        let repo = case.base.main_repo.clone();
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));

        screen.shutdown();

        assert!(screen.quit_requested());
        drop(screen);
        for id in ["s1", "s2"] {
            let session = SessionDir::open(&repo, id).unwrap();
            let relocked = relock(&session);
            assert!(relocked.is_ok(), "{id} stays locked: {:?}", relocked.err());
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn update_carries_every_open_session_with_the_active_one_last() {
        let mut case = fixture(vec![]);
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
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;

        assert!(screen.request_update());

        assert_eq!(
            screen.exit,
            ChatExit::Update {
                sessions: vec!["s2".into(), "s1".into()]
            }
        );
    }

    #[test]
    fn an_update_note_reaches_every_tab() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        screen.update_tx.send("9.9.9".into()).unwrap();
        screen.apply_frame(&mut terminal, None).unwrap();

        for tab in &screen.tabs {
            assert_eq!(tab.chat.update_note.as_deref(), Some("9.9.9"));
        }
    }

    #[test]
    fn tab_commands_add_cycle_and_refuse_unknown_tabs() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        screen
            .apply_frame(&mut terminal, Some(Event::Key(ctrl('t'))))
            .unwrap();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 1);

        screen.handle_action(CommandAction::NextTab).unwrap();
        assert_eq!(screen.active, 0);
        screen.handle_action(CommandAction::NextTab).unwrap();
        assert_eq!(screen.active, 1);
        screen.handle_action(CommandAction::NextTab).unwrap();
        assert_eq!(screen.active, 0);
        screen.handle_action(CommandAction::PrevTab).unwrap();
        assert_eq!(screen.active, 1);

        screen.handle_action(CommandAction::SwitchTab(5)).unwrap();
        assert_eq!(screen.active, 1);
        assert!(
            screen.tabs[1]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("no tab 5")
        );
    }

    #[test]
    fn closing_a_working_tab_is_refused_and_an_idle_tab_releases_its_lock() {
        let case = fixture(vec![]);
        let repo = case.base.main_repo.clone();
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));

        screen.tabs[1].chat.main_busy = Some("run".into());
        assert!(!screen.handle_action(CommandAction::CloseTab).unwrap());
        assert_eq!(screen.tabs.len(), 2);
        assert!(
            screen.tabs[1]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("busy: run — /stop it first")
        );

        screen.tabs[1].chat.main_busy = None;
        assert!(!screen.handle_action(CommandAction::CloseTab).unwrap());
        assert_eq!(screen.tabs.len(), 1);
        assert_eq!(screen.tabs[0].session_id(), "s1");
        assert_eq!(screen.active, 0);
        let reopened = SessionDir::open(&repo, "s2").unwrap();
        let relocked = relock(&reopened);
        assert!(relocked.is_ok(), "{:?}", relocked.err());
    }

    #[test]
    fn closing_the_last_tab_quits_the_frame() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        for ch in "/close".chars() {
            let keep = screen
                .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Char(ch)))))
                .unwrap();
            assert!(keep, "typing {ch} quit the screen");
        }
        let quit = screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();

        assert!(!quit);
        assert!(screen.tabs.is_empty());
    }

    #[test]
    fn screen_commands_are_refused_while_another_tab_works() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[1].chat.main_busy = Some("run".into());

        screen
            .handle_action(CommandAction::OpenModelPicker)
            .unwrap();
        assert!(screen.tabs[0].chat.picker.is_none());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("busy: tab 2 works")
        );

        screen.handle_action(CommandAction::Update).unwrap();
        assert_eq!(screen.exit, ChatExit::Quit);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("busy: tab 2 works")
        );
    }

    #[test]
    fn a_plain_folder_refuses_go_while_another_tab_runs() {
        let case = fixture(vec![]);
        let mut base = case.base.clone();
        base.plain_folder = true;
        let mut screen = Screen::new(base, open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[0].chat.waiting_plan = Some(proposal());
        screen.tabs[1].chat.main_busy = Some("run".into());

        screen.handle_action(CommandAction::Go).unwrap();

        assert!(screen.tabs[0].chat.waiting_plan.is_some());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("the folder is in use by tab 2's run")
        );
    }

    #[test]
    fn the_session_list_opens_switches_and_reports_a_lock_elsewhere() {
        let case = fixture(vec![]);
        let repo = case.base.main_repo.clone();
        drop(session_with(&repo, "20260101-000000-aaaa", "older work"));
        drop(session_with(&repo, "20260102-000000-bbbb", "newer work"));
        let mut screen = Screen::new(case.base.clone(), open(&case, &["current"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        screen.handle_action(CommandAction::OpenSessions).unwrap();
        assert!(screen.sessions.is_some());
        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 1);
        assert!(screen.sessions.is_none());
        assert!(
            screen.tabs[1]
                .chat
                .lines
                .iter()
                .any(|line| line.contains("newer work"))
        );

        screen.handle_action(CommandAction::SwitchTab(1)).unwrap();
        assert_eq!(screen.active, 0);
        screen.handle_action(CommandAction::OpenSessions).unwrap();
        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 1);

        let locked = SessionDir::create(&repo, "20260103-000000-cccc").unwrap();
        locked.append(&owner_record("locked work")).unwrap();
        let held = locked.lock().unwrap();
        screen.handle_action(CommandAction::OpenSessions).unwrap();
        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();
        assert_eq!(screen.tabs.len(), 2);
        assert!(
            screen.tabs[screen.active]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("is open in another onerig")
        );
        drop(held);
    }

    #[test]
    fn saving_the_config_rebuilds_every_tab_from_it() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        let mut updated = screen.base.config.clone();
        updated.run.max_attempts = 7;

        screen
            .handle_action(CommandAction::SaveConfig(
                updated.clone(),
                "max_attempts=7".into(),
            ))
            .unwrap();

        assert_eq!(screen.tabs[1].config.run.max_attempts, 7);
        assert_eq!(screen.base.config.run.max_attempts, 7);
    }

    #[test]
    fn two_tabs_each_answer_their_own_planner_turn() {
        let answer = |reply: &str| {
            json!({
                "lane": "plan",
                "outcome": { "type": "done", "text": "", "structured": {
                    "reply": reply, "goal": "", "tasks": []
                } }
            })
        };
        let case = fixture(vec![answer("alpha answer"), answer("beta answer")]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));

        screen.tabs[0]
            .handle_action(CommandAction::SendPlanner("first question".into()))
            .unwrap();
        screen.tabs[1]
            .handle_action(CommandAction::SendPlanner("second question".into()))
            .unwrap();
        wait_screen(&mut screen);

        let first = screen.tabs[0].chat.lines.join("\n");
        let second = screen.tabs[1].chat.lines.join("\n");
        assert!(first.contains("first question"), "first: {first}");
        assert!(!first.contains("second question"), "first: {first}");
        assert!(second.contains("second question"), "second: {second}");
        assert!(!second.contains("first question"), "second: {second}");
        let answers = ["alpha answer", "beta answer"];
        let first_answers = answers.iter().filter(|text| first.contains(**text)).count();
        let second_answers = answers
            .iter()
            .filter(|text| second.contains(**text))
            .count();
        assert_eq!(first_answers, 1, "first: {first}");
        assert_eq!(second_answers, 1, "second: {second}");
    }

    #[test]
    fn screen_commands_quit_and_none_pass_through() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;

        assert!(screen.handle_action(CommandAction::Quit).unwrap());

        let lines = screen.tabs[0].chat.lines.len();
        assert!(!screen.handle_action(CommandAction::None).unwrap());
        assert_eq!(screen.active, 0);
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[0].chat.lines.len(), lines);
        assert!(screen.tabs[0].chat.input.is_empty());

        screen.handle_action(CommandAction::PrevTab).unwrap();
        assert_eq!(screen.active, 1);
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol().to_string())
            .collect()
    }

    fn screen_rows(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
        (0..buffer.area.height)
            .map(|y| row_text(buffer, y))
            .collect()
    }

    #[test]
    fn a_key_redraws_the_screen_and_an_empty_frame_does_not() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Char('a')))))
            .unwrap();
        let drawn = terminal.backend().buffer().clone();
        let y = (0..drawn.area.height)
            .find(|&y| row_text(&drawn, y).contains('›'))
            .expect("the input row is on screen");
        assert!(
            row_text(&drawn, y).contains("› a"),
            "row: {}",
            row_text(&drawn, y)
        );

        // Nothing changed and nothing arrived: no redraw, so a direct state
        // change never reaches the screen.
        screen.tabs[screen.active].chat.input = "abc".into();
        screen.tabs[screen.active].chat.cursor = 3;
        assert!(screen.apply_frame(&mut terminal, None).unwrap());

        let after = terminal.backend().buffer().clone();
        assert_eq!(row_text(&after, y), row_text(&drawn, y));
        assert!(!row_text(&after, y).contains("abc"));
    }

    #[test]
    fn a_resize_redraws_the_screen_at_its_new_size() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Char('a')))))
            .unwrap();
        terminal.backend_mut().resize(60, 20);
        assert!(
            screen
                .apply_frame(&mut terminal, Some(Event::Resize(60, 20)))
                .unwrap()
        );

        let drawn = screen_rows(terminal.backend().buffer());
        let mut fresh = Terminal::new(TestBackend::new(60, 20)).unwrap();
        fresh
            .draw(|frame| render::render(&screen.view(), frame))
            .unwrap();
        assert_eq!(drawn, screen_rows(fresh.backend().buffer()));
    }

    #[test]
    fn a_frame_keeps_running_for_keys_resizes_and_empty_polls() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        assert!(screen.apply_frame(&mut terminal, None).unwrap());
        assert!(
            screen
                .apply_frame(&mut terminal, Some(Event::Resize(90, 24)))
                .unwrap()
        );
        assert!(
            screen
                .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Char('x')))))
                .unwrap()
        );

        screen.tabs[screen.active].chat.input.clear();
        screen.tabs[screen.active].chat.cursor = 0;
        assert!(
            !screen
                .apply_frame(&mut terminal, Some(Event::Key(ctrl('d'))))
                .unwrap()
        );
    }

    #[test]
    fn run_loop_stops_after_the_key_that_quits() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let calls = std::cell::Cell::new(0);

        screen
            .run_loop(&mut terminal, || {
                calls.set(calls.get() + 1);
                assert_eq!(calls.get(), 1, "the loop polled after the quit key");
                Ok(Some(Event::Key(ctrl('d'))))
            })
            .unwrap();

        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn run_loop_draws_once_and_returns_when_quit_is_already_set() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.base.stop.quit_flag().store(true, Ordering::Relaxed);
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        screen
            .run_loop(&mut terminal, || {
                panic!("the loop polled after the quit flag")
            })
            .unwrap();

        assert!(row_text(terminal.backend().buffer(), 0).contains("onerig"));
    }

    #[test]
    fn tab_screen_commands_keep_the_screen_running() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;

        for action in [
            CommandAction::NewTab,
            CommandAction::NextTab,
            CommandAction::PrevTab,
            CommandAction::SwitchTab(1),
            CommandAction::OpenSessions,
            CommandAction::CloseTab,
        ] {
            assert!(
                !screen.handle_action(action.clone()).unwrap(),
                "{action:?} quit the screen"
            );
        }
        assert_eq!(screen.tabs.len(), 2);
    }

    #[test]
    fn a_refused_or_saved_action_keeps_the_screen_running() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[1].chat.main_busy = Some("run".into());

        assert!(
            !screen
                .handle_action(CommandAction::OpenModelPicker)
                .unwrap()
        );
        assert!(screen.tabs[0].chat.picker.is_none());

        screen.tabs[1].chat.main_busy = None;
        let config = screen.base.config.clone();
        assert!(
            !screen
                .handle_action(CommandAction::SaveConfig(config, "unchanged".into()))
                .unwrap()
        );
    }

    #[test]
    fn every_session_list_key_keeps_the_screen_running() {
        let case = fixture(vec![]);
        let repo = case.base.main_repo.clone();
        drop(session_with(&repo, "20260101-000000-aaaa", "older work"));
        let mut screen = Screen::new(case.base.clone(), open(&case, &["current"]));

        assert!(!screen.on_session_key(key(KeyCode::Esc)));

        screen.handle_action(CommandAction::OpenSessions).unwrap();
        for code in [KeyCode::Up, KeyCode::Char('a')] {
            assert!(
                !screen.on_session_key(key(code)),
                "{code:?} quit the screen"
            );
            assert!(screen.sessions.is_some(), "{code:?} closed the list");
        }

        assert!(!screen.on_session_key(key(KeyCode::Esc)));
        assert!(screen.sessions.is_none());

        screen.handle_action(CommandAction::OpenSessions).unwrap();
        assert!(!screen.on_session_key(key(KeyCode::Enter)));
        assert!(screen.sessions.is_none());
        assert_eq!(screen.tabs.len(), 2);
    }

    #[test]
    fn previous_tab_steps_back_from_the_second_of_three() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2", "s3"]));
        screen.active = 1;

        assert!(!screen.handle_action(CommandAction::PrevTab).unwrap());

        assert_eq!(screen.active, 0);
    }

    #[test]
    fn tab_cycling_wraps_at_both_ends() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2", "s3"]));

        screen.active = 2;
        assert!(!screen.handle_action(CommandAction::NextTab).unwrap());
        assert_eq!(screen.active, 0);

        screen.active = 0;
        assert!(!screen.handle_action(CommandAction::PrevTab).unwrap());
        assert_eq!(screen.active, 2);
    }

    #[test]
    fn switch_tab_accepts_the_last_number_and_refuses_one_past_it() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;

        assert!(!screen.handle_action(CommandAction::SwitchTab(2)).unwrap());
        assert_eq!(screen.active, 1);

        assert!(!screen.handle_action(CommandAction::SwitchTab(3)).unwrap());
        assert_eq!(screen.active, 1);
        assert!(
            screen.tabs[1]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("no tab 3")
        );
    }

    #[test]
    fn an_update_that_cannot_start_keeps_the_screen_running() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen.tabs[0].chat.side_busy = true;
        assert!(!screen.request_update());
        assert_eq!(screen.exit, ChatExit::Quit);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("busy: btw")
        );

        screen.tabs[0].chat.side_busy = false;
        assert!(!screen.request_update());
        assert_eq!(screen.exit, ChatExit::Quit);
        // Windows says it is not ready before it looks at the install.
        let refusal = if cfg!(windows) {
            "not ready on Windows"
        } else {
            "not installed with cargo install"
        };
        assert!(screen.tabs[0].chat.lines.last().unwrap().contains(refusal));
    }

    #[test]
    fn idle_tabs_do_not_refuse_the_model_picker_or_go() {
        let case = fixture(vec![]);
        let mut base = case.base.clone();
        base.plain_folder = true;
        let mut screen = Screen::new(base, open(&case, &["s1", "s2"]));
        screen.active = 0;

        assert!(
            !screen
                .handle_action(CommandAction::OpenModelPicker)
                .unwrap()
        );
        assert!(screen.tabs[0].chat.picker.is_some());

        assert!(!screen.handle_action(CommandAction::Go).unwrap());
        let last = screen.tabs[0].chat.lines.last().unwrap();
        assert!(last.contains("no waiting plan"), "line: {last}");
        assert!(!last.contains("the folder is in use"), "line: {last}");
    }

    #[test]
    fn a_working_active_tab_does_not_refuse_its_own_screen_commands() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[0].chat.main_busy = Some("planner".into());

        assert!(
            !screen
                .handle_action(CommandAction::OpenModelPicker)
                .unwrap()
        );

        assert!(screen.tabs[0].chat.picker.is_some());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .iter()
                .all(|line| !line.contains("busy: tab"))
        );
    }

    #[test]
    fn the_active_tabs_run_does_not_lock_a_plain_folder() {
        let case = fixture(vec![]);
        let mut base = case.base.clone();
        base.plain_folder = true;
        let mut screen = Screen::new(base, open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[0].chat.main_busy = Some("run".into());

        assert!(!screen.folder_in_use());
    }

    #[test]
    fn a_new_tab_starts_with_an_empty_transcript() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        assert!(!screen.handle_action(CommandAction::NewTab).unwrap());

        assert_eq!(screen.tabs.len(), 2);
        let tab = screen.tabs.last().unwrap();
        assert!(tab.transcript.is_empty());
        assert!(
            tab.chat
                .lines
                .iter()
                .all(|line| !line.contains("owner → planner"))
        );
    }

    #[test]
    fn cycling_an_empty_screen_does_nothing() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs.clear();

        screen.cycle_tab(1);
        screen.cycle_tab(-1);

        assert!(screen.tabs.is_empty());
    }
}
