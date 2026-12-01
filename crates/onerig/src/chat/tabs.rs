//! The screen around the tabs: the event loop that drains every tab's
//! background work, the update check, and the shutdown that releases every
//! session lock (design section 6.9). The tab strip itself is part B.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{Event, KeyEvent};

use super::render::View;
use super::state::CommandAction;
use super::{
    ChatExit, Tab, TabBase, TerminalEvent, classify_event, join_thread, read_terminal_event, render,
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
        if dirty {
            let _ = terminal.draw(|frame| render::render(&self.view(), frame));
        }
        Ok(!quit && !self.quit_requested())
    }

    /// Keys reach the active tab; `/update` is the screen's to answer.
    fn on_key(&mut self, key: KeyEvent) -> anyhow::Result<bool> {
        let action = {
            // The tab's own configuration: `/model` updates it, not the base.
            let tab = &mut self.tabs[self.active];
            tab.chat.handle_key(key, &tab.config)
        };
        match action {
            CommandAction::Update => Ok(self.request_update()),
            other => self.tabs[self.active].handle_action(other),
        }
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
            titles: self.tabs.iter().map(Tab::session_id).collect(),
            active: self.active,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::test_support::fixture;
    use crate::chat::{ChatContext, open_screen};
    use onerig_core::session::SessionDir;
    use onerig_core::store::{Lock, LockError};
    use ratatui::backend::TestBackend;
    use std::time::Duration;

    fn open(case: &crate::chat::test_support::Fixture, ids: &[&str]) -> Vec<Tab> {
        ids.iter()
            .map(|id| {
                let session = SessionDir::create(&case.base.main_repo, id).unwrap();
                Tab::new(&case.base, session, false).unwrap()
            })
            .collect()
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
}
