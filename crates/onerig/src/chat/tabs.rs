//! The screen around the tabs: the event loop that drains every tab's
//! background work, the update check, and the shutdown that releases every
//! session lock (design section 6.9). The tab strip itself is part B.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use onerig_core::catalog::ProviderId;
use onerig_core::config::Config;
use onerig_core::session::{SessionDir, TranscriptEntry};
use onerig_core::store::{LockError, StoreError};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};

use super::clean_cmd::{self, CleanResult, CleanTarget};
use super::models::{FETCHED_PROVIDERS, Fetched, ModelEfforts, ModelLists};
use super::palette::{Palette, PaletteAction};
use super::remote::{RemoteControl, updating_line};
use super::render::{TabLabel, TabTarget, View, tab_bar};
use super::sessions::{
    SessionPick, SessionPicker, SessionResolve, label, list_sessions, resolve_session_target,
};
use super::state::CommandAction;
use super::terminal::TerminalGuard;
use super::{
    ChatExit, Folder, Tab, TabBase, TerminalEvent, classify_event, config_cmd, join_thread,
    new_session_id, read_terminal_event, render,
};
use crate::raw;
use crate::update;

/// How long a second `×` click is taken as the same double click.
/// How long a finished update check waits before the screen asks again;
/// the answer itself is cached for a day (`update::FRESH_SECS`).
const UPDATE_RECHECK: Duration = Duration::from_secs(30 * 60);

const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// How often the busy spinner turns while an action runs.
const ANIM_INTERVAL: Duration = Duration::from_millis(90);

/// The result of closing a tab, for `/close` and a `×` click alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseOutcome {
    Refused,
    Closed,
    Quit,
}

impl CloseOutcome {
    fn quits(self) -> bool {
        self == CloseOutcome::Quit
    }
}

/// What a suspended screen must do around a raw session.
pub(super) trait ScreenControl {
    fn set_mouse(&mut self, on: bool);
    fn suspend(&mut self);
    fn resume(&mut self);
}

impl ScreenControl for TerminalGuard {
    fn set_mouse(&mut self, on: bool) {
        TerminalGuard::set_mouse(self, on);
    }

    fn suspend(&mut self) {
        TerminalGuard::suspend(self);
    }

    fn resume(&mut self) {
        TerminalGuard::resume(self);
    }
}

/// Used by the tests and by any screen without a terminal to leave.
#[cfg(test)]
struct NoScreenControl;

#[cfg(test)]
impl ScreenControl for NoScreenControl {
    fn set_mouse(&mut self, _on: bool) {}
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
}

/// A planned raw session waiting for the loop to leave the screen.
pub(super) struct PendingRaw {
    index: usize,
    run: raw::RawRun,
}

/// A `/scroll` waiting for the loop to leave the alternate screen: the text
/// goes to the terminal's own screen, where its search and copy mode can
/// reach it, and onerig comes straight back.
pub(super) struct PendingScroll {
    index: usize,
    text: String,
    lines: usize,
}

/// A planned `/memory edit` waiting for the loop to leave the screen.
pub(super) struct PendingMemoryEdit {
    pub(super) index: usize,
    pub(super) parts: Vec<String>,
}

/// The sanitised title a new tab is saved with, before the session is made,
/// so an invalid title opens no tab.
fn cleaned_title(raw_title: Option<&str>) -> Result<Option<String>, String> {
    raw_title
        .map(|raw| onerig_core::session::sanitize_title(raw).map_err(|err| err.to_string()))
        .transpose()
}

/// A new session folder in `folder`, trying the next id when one is taken:
/// two tabs in one folder can be asked for in the same millisecond, and a
/// directory another onerig just made is taken too. `next_id` is passed in so
/// the retry can be tested without a clock.
fn create_session_in(
    folder: &super::Folder,
    mut next_id: impl FnMut() -> String,
) -> Result<SessionDir, String> {
    for _ in 0..8 {
        match SessionDir::create(&folder.repo, &next_id()) {
            Ok(session) => return Ok(session),
            Err(StoreError::Exists(_)) => std::thread::sleep(Duration::from_millis(1)),
            Err(err) => return Err(format!("cannot open a new tab: {err}")),
        }
    }
    Err("cannot open a new tab: no free session id after 8 tries".to_string())
}

pub(super) struct Screen {
    pub(super) base: TabBase,
    pub(super) tabs: Vec<Tab>,
    pub(super) active: usize,
    pub(super) exit: ChatExit,
    pub(super) mouse: bool,
    pub(super) targets: Vec<(Range<u16>, TabTarget)>,
    pub(super) last_mouse_close: Option<Instant>,
    /// When the busy spinners last turned, so the loop draws them on time.
    last_anim: Instant,
    update_thread: Option<JoinHandle<()>>,
    /// When the finished daily check makes way for the next one, so a screen
    /// left open picks up a release that appeared after it started.
    update_next_check: Option<Instant>,
    update_rx: Receiver<String>,
    pub(super) update_tx: Sender<String>,
    clean_rx: Receiver<CleanResult>,
    clean_tx: Sender<CleanResult>,
    clean_busy: bool,
    clean_pending: HashMap<PathBuf, Vec<String>>,
    pub(super) update_note: Option<String>,
    /// The line an update's restart handed to this screen.
    pub(super) update_result: Option<String>,
    pub(super) sessions: Option<SessionPicker>,
    /// Ctrl-K's command palette, over the active tab.
    pub(super) palette: Option<Palette>,
    /// The folder `/sessions` listed, so a pick opens there.
    sessions_folder: Option<Folder>,
    pub(super) remote: Option<RemoteControl>,
    pub(super) remote_target: usize,
    /// The thread of the Telegram update being handled (design 11.3).
    pub(super) remote_reply: Option<i64>,
    pub(super) raw_pending: Option<PendingRaw>,
    pub(super) scroll_pending: Option<PendingScroll>,
    pub(super) memory_edit_pending: Option<PendingMemoryEdit>,
    pub(super) declining_remote: bool,
    /// The screen is leaving for an update the phone asked for; the loop ends
    /// after the answer has been queued.
    pub(super) quit_pending: bool,
    /// A bell to ring after the next frame: a turn or a task ended.
    ring_pending: bool,
    pub(super) models: ModelLists,
    /// The codex models' levels, shared like the lists.
    pub(super) efforts: ModelEfforts,
    /// Where the last frame drew the conversation, in screen cells.
    conv_area: Rect,
    /// The conversation rows the last frame showed: `conv_start` is the
    /// first content row on screen and `conv_len` the conversation's
    /// rows in all, so a screen cell maps to a content position and a
    /// selection stays on its text while the conversation scrolls.
    conv_start: usize,
    conv_len: usize,
    /// Where the pointer was while the selection button is held, in
    /// screen cells; above or below the conversation it scrolls the
    /// view and grows the selection.
    drag_pointer: Option<(u16, u16)>,
}

impl Screen {
    /// The last tab is the active one: it is the one the command line opened.
    pub(super) fn new(base: TabBase, tabs: Vec<Tab>) -> Screen {
        let active = tabs.len().saturating_sub(1);
        let mouse = base.config.ui.mouse;
        let (update_tx, update_rx) = mpsc::channel();
        let (clean_tx, clean_rx) = mpsc::channel();
        Screen {
            base,
            tabs,
            active,
            exit: ChatExit::Quit,
            mouse,
            targets: Vec::new(),
            last_mouse_close: None,
            last_anim: Instant::now(),
            update_thread: None,
            update_next_check: None,
            update_rx,
            update_tx,
            clean_rx,
            clean_tx,
            clean_busy: false,
            clean_pending: HashMap::new(),
            update_note: None,
            update_result: None,
            sessions: None,
            palette: None,
            sessions_folder: None,
            remote: None,
            remote_target: active,
            remote_reply: None,
            raw_pending: None,
            scroll_pending: None,
            memory_edit_pending: None,
            declining_remote: false,
            quit_pending: false,
            ring_pending: false,
            models: ModelLists::new(),
            efforts: ModelEfforts::new(),
            conv_area: Rect::default(),
            conv_start: 0,
            conv_len: 0,
            drag_pointer: None,
        }
    }

    /// The whole screen at a terminal: the daily check runs beside the event
    /// loop, and the shutdown joins every tab before the terminal is restored.
    pub(super) fn run(mut self) -> anyhow::Result<ChatExit> {
        self.start_update_check();
        self.start_remote();
        self.report_update_result();
        let result = self.with_terminal();
        let reason = match &self.exit {
            ChatExit::Quit => "quit",
            ChatExit::Update { .. } => "update",
        };
        onerig_core::debuglog::record(
            &self.base.data_home,
            "app",
            "exit",
            serde_json::json!({ "reason": reason }),
        );
        result.map(|()| self.exit)
    }

    /// Sets the terminal up, runs the loop, and always stops the mouse reports
    /// and the tabs before the terminal is restored.
    fn with_terminal(&mut self) -> anyhow::Result<()> {
        let mut guard = TerminalGuard::enter(self.mouse)?;
        let result = Terminal::new(CrosstermBackend::new(std::io::stdout()))
            .map_err(anyhow::Error::from)
            .and_then(|mut terminal| {
                self.run_loop_with(&mut terminal, &mut guard, |_| read_terminal_event())
            });
        // Mouse reports must stop before the tabs are joined: a report must not
        // reach the shell or the onerig `/update` starts.
        guard.release_mouse();
        self.shutdown();
        drop(guard);
        result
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

    #[cfg(test)]
    pub(super) fn event_loop<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
    ) -> anyhow::Result<()> {
        self.run_loop(terminal, |_| read_terminal_event())
    }

    #[cfg(test)]
    pub(super) fn run_loop<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        mut next_event: impl FnMut(bool) -> anyhow::Result<Option<Event>>,
    ) -> anyhow::Result<()> {
        let mut control = NoScreenControl;
        self.run_loop_with(terminal, &mut control, &mut next_event)
    }

    pub(super) fn run_loop_with<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        control: &mut dyn ScreenControl,
        mut next_event: impl FnMut(bool) -> anyhow::Result<Option<Event>>,
    ) -> anyhow::Result<()> {
        self.draw(terminal);
        while !self.quit_requested() {
            control.set_mouse(self.mouse);
            let ev = next_event(self.mouse)?;
            if !self.apply_frame(terminal, ev)? {
                break;
            }
            if let Some(pending) = self.raw_pending.take() {
                self.execute_raw(terminal, control, pending);
            }
            if let Some(pending) = self.scroll_pending.take() {
                self.execute_scroll(terminal, control, pending);
            }
            if let Some(pending) = self.memory_edit_pending.take() {
                self.execute_memory_edit(terminal, control, pending);
            }
        }
        Ok(())
    }

    /// Draws one frame, building the tab bar from that frame's width and
    /// keeping its targets for the next click.
    pub(super) fn draw<B: Backend>(&mut self, terminal: &mut Terminal<B>) {
        self.sync_busy_clocks();
        let mut targets = Vec::new();
        let mut bounds = render::ScrollBounds::default();
        let _ = terminal.draw(|frame| {
            let (view, bar_targets) = self.view(frame.area().width);
            targets = bar_targets;
            bounds = render::render(&view, frame);
        });
        self.targets = targets;
        self.conv_area = bounds.area;
        self.conv_start = bounds.start;
        self.conv_len = bounds.total;
        // The conversation's own height is only known once it is drawn, and
        // the scroll it allows has to follow it, not its line count.
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.chat.max_scroll = bounds.max;
            tab.chat.page_rows = bounds.page;
            tab.chat.scroll_from_bottom = tab.chat.scroll_from_bottom.min(bounds.max);
        }
        if std::mem::take(&mut self.ring_pending) {
            ring_bell();
        }
    }

    /// Starts or clears each tab's busy clock with its own work, so the
    /// seconds beside the spinner are the action's.
    fn sync_busy_clocks(&mut self) {
        for tab in &mut self.tabs {
            tab.chat.sync_busy_clock();
        }
    }

    /// Turns every working tab's spinner once the interval has passed and
    /// draws it; true means a frame went out. A screen with nothing running
    /// stays quiet, so an idle onerig costs no redraws.
    fn animate<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> bool {
        self.sync_busy_clocks();
        if self.last_anim.elapsed() < ANIM_INTERVAL
            || !self.tabs.iter().any(|tab| tab.chat.is_busy())
        {
            return false;
        }
        self.last_anim = Instant::now();
        for tab in &mut self.tabs {
            tab.chat.spin = tab.chat.spin.wrapping_add(1);
        }
        self.draw(terminal);
        true
    }

    pub(super) fn quit_requested(&self) -> bool {
        self.base.stop.quit_flag().load(Ordering::Relaxed)
    }

    pub(super) fn apply_frame<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        ev: Option<Event>,
    ) -> anyhow::Result<bool> {
        let timed_out = ev.is_none();
        let drained = self.drain_all();
        let (changed, quit) =
            self.on_event(ev.map(classify_event).unwrap_or(TerminalEvent::Ignore))?;
        if !quit {
            if drained || changed {
                self.draw(terminal);
            } else if timed_out {
                // Nothing happened: a drag held past the conversation's
                // edge scrolls it, and the spinner is the only thing that
                // otherwise moves.
                if self.tick_selection_scroll() {
                    self.draw(terminal);
                } else {
                    self.animate(terminal);
                }
            }
        }
        Ok(!quit && !self.quit_requested() && !self.quit_pending)
    }

    /// Handles one terminal event. Returns (redraw, quit).
    fn on_event(&mut self, event: TerminalEvent) -> anyhow::Result<(bool, bool)> {
        match event {
            TerminalEvent::Key(key) => Ok((true, self.on_key(key)?)),
            TerminalEvent::Paste(text) => Ok((self.on_paste(&text)?, false)),
            TerminalEvent::Click { column, row } => Ok(self.on_mouse_down(column, row)),
            TerminalEvent::Drag { column, row } => Ok(self.on_mouse_drag(column, row)),
            TerminalEvent::MouseUp => Ok(self.on_mouse_up()),
            TerminalEvent::Scroll { up } => Ok((self.on_scroll(up), false)),
            TerminalEvent::Resize => Ok((true, false)),
            TerminalEvent::Ignore => Ok((false, false)),
        }
    }

    /// A bracketed paste: an image file's path attaches that file, other
    /// text lands in the input whole, and an empty paste asks the clipboard
    /// (Windows Terminal sends one for Ctrl+V when only a picture is there).
    fn on_paste(&mut self, text: &str) -> anyhow::Result<bool> {
        if self.modal_open() {
            return Ok(false);
        }
        if text.trim().is_empty() {
            self.paste_clipboard()?;
            return Ok(true);
        }
        let clean = text.replace("\r\n", "\n").replace('\r', "\n");
        if let Some(source) = crate::attachments::image_from_text(&clean) {
            self.attach_image_file(&source);
            return Ok(true);
        }
        self.tabs[self.active].chat.insert_paste(&clean);
        Ok(true)
    }

    /// Ctrl+V's own paste: the clipboard's image is attached, else its text
    /// lands in the input, else a line says there was nothing to paste.
    fn paste_clipboard(&mut self) -> anyhow::Result<()> {
        match crate::clipboard::image() {
            Ok(Some(bytes)) => {
                self.log_paste("image", Some(bytes.len()));
                self.attach_image_bytes(&bytes);
                return Ok(());
            }
            Ok(None) => {}
            Err(error) => self.say(&format!("cannot read a clipboard image: {error}")),
        }
        match crate::clipboard::text() {
            Ok(Some(text)) if !text.is_empty() => {
                self.log_paste("text", Some(text.len()));
                self.tabs[self.active].chat.insert_paste(&text);
            }
            Ok(_) => {
                self.log_paste("empty", None);
                self.say("nothing on the clipboard to paste");
            }
            Err(error) => {
                self.log_paste("error", None);
                self.say(&format!("cannot read the clipboard: {error}"));
            }
        }
        Ok(())
    }

    /// Records a paste in onerig's own debug log: which way the clipboard
    /// answered and how much came back.
    fn log_paste(&self, kind: &str, bytes: Option<usize>) {
        onerig_core::debuglog::record(
            &self.base.data_home,
            "chat",
            "paste",
            serde_json::json!({
                "session": self.tabs[self.active].session_id(),
                "kind": kind,
                "bytes": bytes,
            }),
        );
    }

    /// Where the active tab keeps the images its messages attach: in the
    /// repo's `.onerig/attachments/<session>` (never committed).
    fn attachments_dir(&self) -> (usize, std::path::PathBuf) {
        let tab = &self.tabs[self.active];
        let dir = crate::attachments::dir(&tab.main_repo, &tab.session_id());
        (self.active, dir)
    }

    fn attach_image_bytes(&mut self, bytes: &[u8]) {
        let (index, dir) = self.attachments_dir();
        match crate::attachments::save(&dir, bytes) {
            Ok(path) => self.attached(index, path),
            Err(error) => self.say(&format!("cannot attach the image: {error}")),
        }
    }

    fn attach_image_file(&mut self, source: &std::path::Path) {
        let (index, dir) = self.attachments_dir();
        match crate::attachments::save_file(&dir, source) {
            Ok(path) => self.attached(index, path),
            Err(error) => self.say(&format!("cannot attach {}: {error}", source.display())),
        }
    }

    /// Puts the `[image N]` token in the tab's input and says where the
    /// copy lives.
    fn attached(&mut self, index: usize, path: std::path::PathBuf) {
        let label = self.tabs[index].chat.attach_image(path.clone());
        self.say(&format!(
            "attached {label} ({}) — sent with the message",
            path.display()
        ));
    }

    /// A mouse press: row 0 is the tab bar's click; inside the conversation
    /// it starts a text selection, which a drag extends and the release
    /// copies to the clipboard. A modal takes neither.
    fn on_mouse_down(&mut self, column: u16, row: u16) -> (bool, bool) {
        if self.modal_open() {
            return (false, false);
        }
        if row == 0 {
            return self.on_click(column, row);
        }
        let area = self.conv_area;
        if area.width == 0 || area.height == 0 || !area.contains(Position::new(column, row)) {
            return (false, false);
        }
        let cell = self.content_pos(column, row);
        self.tabs[self.active].chat.text_selection = Some((cell, cell));
        self.drag_pointer = Some((column, row));
        (false, false)
    }

    /// A drag with the button down extends the selection to the content
    /// under the pointer; past the conversation's top or bottom edge it
    /// reaches the top or the end of the row on screen, and the tick
    /// scrolls the view from there.
    fn on_mouse_drag(&mut self, column: u16, row: u16) -> (bool, bool) {
        if self.modal_open() {
            return (false, false);
        }
        let area = self.conv_area;
        if area.width == 0 || area.height == 0 {
            return (false, false);
        }
        if self.tabs[self.active].chat.text_selection.is_none() {
            return (false, false);
        }
        self.drag_pointer = Some((column, row));
        let head = self.drag_head(column, row);
        if let Some((_, current)) = self.tabs[self.active].chat.text_selection.as_mut() {
            *current = head;
        }
        (true, false)
    }

    /// The content position under a screen cell inside the conversation:
    /// the column clamped to its width, the row to the rows on screen.
    fn content_pos(&self, column: u16, row: u16) -> (u16, usize) {
        let area = self.conv_area;
        let column = column
            .saturating_sub(area.left())
            .min(area.width.saturating_sub(1));
        let offset =
            usize::from(row.clamp(area.top(), area.bottom().saturating_sub(1)) - area.top());
        let last = self.conv_len.saturating_sub(1);
        (column, (self.conv_start + offset).min(last))
    }

    /// Where a drag at a screen cell reaches: inside the conversation its
    /// own cell; above it the start of the top visible row and below it
    /// the end of the bottom visible row, so a drag past an edge picks
    /// whole lines as the view scrolls.
    fn drag_head(&self, column: u16, row: u16) -> (u16, usize) {
        let area = self.conv_area;
        let last = self.conv_len.saturating_sub(1);
        if row < area.top() {
            return (0, self.conv_start.min(last));
        }
        if row >= area.bottom() {
            let bottom = self.conv_start + usize::from(area.height).saturating_sub(1);
            return (area.width.saturating_sub(1), bottom.min(last));
        }
        self.content_pos(column, row)
    }

    /// While the button is held above or below the conversation the view
    /// scrolls a row a tick and the selection grows with it; true means
    /// something moved and a frame should go out.
    fn tick_selection_scroll(&mut self) -> bool {
        let Some((column, row)) = self.drag_pointer else {
            return false;
        };
        let area = self.conv_area;
        if area.width == 0 || area.height == 0 {
            return false;
        }
        let up = if row < area.top() {
            true
        } else if row >= area.bottom() {
            false
        } else {
            return false;
        };
        let head = self.drag_head(column, row);
        let chat = &mut self.tabs[self.active].chat;
        let Some((_, current)) = chat.text_selection.as_mut() else {
            return false;
        };
        let moved = *current != head;
        *current = head;
        let before = chat.scroll_from_bottom;
        chat.scroll_by(1, up);
        chat.scroll_from_bottom != before || moved
    }

    /// The release copies a real selection (a press that never moved
    /// selects nothing to copy) and clears the highlight.
    fn on_mouse_up(&mut self) -> (bool, bool) {
        let Some(text) = self.finish_selection() else {
            return (false, false);
        };
        let chars = text.chars().count();
        let said = match crate::clipboard::copy(&text) {
            Ok(()) => format!("copied {chars} character(s) to the clipboard"),
            Err(error) => format!("cannot copy: {error}"),
        };
        self.say(&said);
        (true, false)
    }

    /// The selected text, rows rebuilt at the last frame's width so a
    /// scrolled-out end is still copied; the highlight is dropped and
    /// `None` means nothing was dragged.
    fn finish_selection(&mut self) -> Option<String> {
        // A pointer held past an edge selects to that edge with the last
        // frame's rows; inside the conversation the head is already the
        // content it was dragged to, and a scroll does not move it.
        let area = self.conv_area;
        let refreshed = self
            .drag_pointer
            .take()
            .filter(|&(_, row)| area.height > 0 && (row < area.top() || row >= area.bottom()))
            .map(|(column, row)| self.drag_head(column, row));
        let chat = &mut self.tabs[self.active].chat;
        if let (Some(head), Some((_, current))) = (refreshed, chat.text_selection.as_mut()) {
            *current = head;
        }
        let (start, head) = chat.text_selection.take()?;
        if start == head {
            return None;
        }
        let rows = render::conversation_text_rows(chat, usize::from(self.conv_area.width));
        let text = selection_text(&rows, start, head);
        (!text.trim().is_empty()).then_some(text)
    }

    /// A click acts only on row 0, only on a target of the last draw, and
    /// never while a modal is open. Returns (redraw, quit).
    fn on_click(&mut self, column: u16, row: u16) -> (bool, bool) {
        if self.modal_open() || row != 0 {
            return (false, false);
        }
        let Some(target) = self
            .targets
            .iter()
            .find(|(range, _)| range.contains(&column))
            .map(|(_, target)| *target)
        else {
            return (false, false);
        };
        match target {
            TabTarget::Switch(index) if index < self.tabs.len() => {
                self.active = index;
                (true, false)
            }
            TabTarget::New => {
                self.open_new_tab();
                (true, false)
            }
            TabTarget::Close(index) => self.click_close(index),
            TabTarget::Switch(_) => (false, false),
        }
    }

    fn click_close(&mut self, index: usize) -> (bool, bool) {
        if self
            .last_mouse_close
            .is_some_and(|last| last.elapsed() < DOUBLE_CLICK)
        {
            return (false, false);
        }
        match self.close_tab(index) {
            // The refusal line must show now.
            CloseOutcome::Refused => (true, false),
            CloseOutcome::Closed => {
                self.last_mouse_close = Some(Instant::now());
                (true, false)
            }
            CloseOutcome::Quit => {
                self.last_mouse_close = Some(Instant::now());
                (true, true)
            }
        }
    }

    /// The wheel scrolls the active conversation by three rows, unless a modal
    /// has the keys.
    fn on_scroll(&mut self, up: bool) -> bool {
        if self.modal_open() {
            return false;
        }
        self.tabs[self.active].chat.scroll_by(3, up);
        true
    }

    /// The session list, the `/model` picker and the lead's question
    /// chooser take all clicks and the wheel.
    fn modal_open(&self) -> bool {
        self.sessions.is_some()
            || self.palette.is_some()
            || self.tabs[self.active].chat.picker.is_some()
            || self.tabs[self.active].chat.question_modal_open()
            || self.tabs[self.active].chat.diff.is_some()
    }

    /// Keys reach the session list while it is open and the active tab
    /// otherwise; the screen answers the tab commands and the update check,
    /// and Ctrl+V (Alt+V where the terminal keeps Ctrl+V) pastes the
    /// clipboard itself since a terminal sends nothing for an image.
    fn on_key(&mut self, key: KeyEvent) -> anyhow::Result<bool> {
        if self.palette.is_some() {
            return self.on_palette_key(key);
        }
        if self.sessions.is_some() {
            return Ok(self.on_session_key(key));
        }
        if is_paste_key(key) && !self.modal_open() {
            self.paste_clipboard()?;
            return Ok(false);
        }
        let action = {
            // The tab's own configuration: `/model` updates it, not the base.
            let tab = &mut self.tabs[self.active];
            tab.chat.handle_key(key, &tab.config)
        };
        self.handle_action(action)
    }

    /// Ctrl-K's keys: type to search, Enter runs the highlighted command by
    /// putting it in the input line (a command with no argument runs at once),
    /// Esc closes. The palette takes no key the tab would otherwise use.
    fn on_palette_key(&mut self, key: KeyEvent) -> anyhow::Result<bool> {
        let step = self.palette.as_mut().map(|palette| palette.handle_key(key));
        match step {
            Some(PaletteAction::Run(command)) => {
                self.palette = None;
                let tab = &mut self.tabs[self.active];
                tab.chat.fill_command(command);
                if command.takes_arg {
                    return Ok(false);
                }
                let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                let action = tab.chat.handle_key(enter, &tab.config);
                self.handle_action(action)
            }
            Some(PaletteAction::Close) => {
                self.palette = None;
                Ok(false)
            }
            _ => Ok(false),
        }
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
                self.sessions_folder = None;
                false
            }
            SessionPick::Open(id) => {
                self.sessions = None;
                let folder = self
                    .sessions_folder
                    .take()
                    .unwrap_or_else(|| self.base.launch_folder());
                if let Err(err) = self.open_session_in(folder, &id) {
                    self.say(&err);
                }
                false
            }
        }
    }

    pub(super) fn handle_action(&mut self, action: CommandAction) -> anyhow::Result<bool> {
        self.handle_action_on(self.active, action)
    }

    /// Keyboard actions use the active tab; the phone names its target tab.
    pub(super) fn handle_action_on(
        &mut self,
        index: usize,
        action: CommandAction,
    ) -> anyhow::Result<bool> {
        if let Some(quit) = self.tab_command_on(index, &action) {
            return Ok(quit);
        }
        if self.refused_on(index, &action) {
            return Ok(false);
        }
        match action {
            CommandAction::OpenModelPicker => {
                self.open_model_picker_on(index);
                Ok(false)
            }
            CommandAction::Palette => {
                self.palette = Some(Palette::new());
                Ok(false)
            }
            CommandAction::Update => Ok(self.update_from_screen(index)),
            CommandAction::ToggleMouse => Ok(self.toggle_mouse()),
            CommandAction::Raw { lane, copass } => {
                self.request_raw(index, lane, copass);
                Ok(false)
            }
            other => self.config_action_on(index, other),
        }
    }

    /// The configuration actions of one tab, or the rest passed further down.
    fn config_action_on(&mut self, index: usize, action: CommandAction) -> anyhow::Result<bool> {
        match action {
            CommandAction::SaveConfig(config, summary) => {
                self.save_config_on(index, config, &summary);
                Ok(false)
            }
            CommandAction::SaveSessionConfig(config, summary) => {
                self.tabs[index].apply_session_config(config, &summary, &self.base);
                Ok(false)
            }
            CommandAction::ResetSessionConfig => {
                self.tabs[index].reset_session_config(&self.base.config);
                Ok(false)
            }
            CommandAction::ConfigHistory => {
                config_cmd::history(&mut self.tabs[index]);
                Ok(false)
            }
            CommandAction::ConfigUndo => {
                let outcome = config_cmd::undo(&mut self.tabs[index]);
                self.apply_config_outcome(index, outcome);
                Ok(false)
            }
            CommandAction::ConfigUndoYes => {
                let outcome = config_cmd::undo_yes(&mut self.tabs[index]);
                self.apply_config_outcome(index, outcome);
                Ok(false)
            }
            other => self.profile_action_on(index, other),
        }
    }

    /// The profile actions of one tab, or the rest passed further down.
    fn profile_action_on(&mut self, index: usize, action: CommandAction) -> anyhow::Result<bool> {
        match action {
            CommandAction::Profiles => {
                config_cmd::profiles(&mut self.tabs[index], &self.base.config);
                Ok(false)
            }
            CommandAction::ProfileApply(name) => {
                let outcome = config_cmd::apply(&mut self.tabs[index], &self.base.config, &name);
                self.apply_config_outcome(index, outcome);
                Ok(false)
            }
            CommandAction::ProfileSave(name) => {
                let outcome = config_cmd::save(&self.base.config, &name);
                self.apply_config_outcome(index, outcome);
                Ok(false)
            }
            CommandAction::Mode(wanted) => {
                let outcome = config_cmd::mode(&mut self.tabs[index], &self.base.config, wanted);
                self.apply_config_outcome(index, outcome);
                Ok(false)
            }
            CommandAction::Yolo(wanted) => {
                let outcome = config_cmd::yolo(&mut self.tabs[index], &self.base.config, wanted);
                self.apply_config_outcome(index, outcome);
                Ok(false)
            }
            CommandAction::Settings(key, value) => {
                let outcome = config_cmd::settings(
                    &mut self.tabs[index],
                    &self.base.config,
                    key.as_deref(),
                    value.as_deref(),
                );
                self.apply_config_outcome(index, outcome);
                Ok(false)
            }
            other => self.memory_action_on(index, other),
        }
    }

    /// The memory actions of one tab, or the rest handled by the tab itself.
    fn memory_action_on(&mut self, index: usize, action: CommandAction) -> anyhow::Result<bool> {
        match action {
            CommandAction::Memory => {
                super::memory_cmd::show(&mut self.tabs[index]);
                Ok(false)
            }
            CommandAction::MemoryAdd { kind, text } => {
                super::memory_cmd::add(&mut self.tabs[index], kind, &text);
                Ok(false)
            }
            CommandAction::MemoryEdit => {
                self.request_memory_edit(index);
                Ok(false)
            }
            CommandAction::Scroll { text, lines } => {
                self.scroll_pending = Some(PendingScroll { index, text, lines });
                Ok(false)
            }
            CommandAction::Rewind {
                task,
                confirm,
                force,
            } => {
                super::rewind_cmd::rewind(&mut self.tabs[index], task, confirm, force);
                Ok(false)
            }
            CommandAction::Diff(task) => {
                super::report_cmd::diff(&mut self.tabs[index], task);
                Ok(false)
            }
            CommandAction::Corrections(task) => {
                super::report_cmd::corrections(&mut self.tabs[index], task);
                Ok(false)
            }
            CommandAction::DebugLog(lines) => {
                super::report_cmd::debuglog(&mut self.tabs[index], lines);
                Ok(false)
            }
            CommandAction::Export(path) => {
                super::report_cmd::export(&mut self.tabs[index], path.as_deref());
                Ok(false)
            }
            CommandAction::Copy { text, lines } => {
                let said = match crate::clipboard::copy(&text) {
                    Ok(()) => format!("copied {lines} line(s) to the clipboard"),
                    Err(error) => format!("cannot copy: {error}"),
                };
                self.say_to(index, &said);
                Ok(false)
            }
            other => self.run_tab_action(index, other),
        }
    }

    fn run_tab_action(&mut self, index: usize, action: CommandAction) -> anyhow::Result<bool> {
        let can_auto_rename = matches!(
            action,
            CommandAction::SendPlanner(_) | CommandAction::DirectLane { .. }
        ) && self.tabs[index].auto_title_topic
            && self.tabs[index].custom_title.is_none()
            && self.tabs[index].owner_title().is_none();
        let quit = self.tabs[index].handle_action(action)?;
        if can_auto_rename {
            self.maybe_auto_rename_topic(index);
        }
        Ok(quit)
    }

    /// The screen's own `/update` makes the phone hear an updating message
    /// before the screen closes.
    fn update_from_screen(&mut self, index: usize) -> bool {
        let quitting = self.request_update(index, false);
        if quitting {
            self.tell_phone(&updating_line());
        }
        quitting
    }

    /// A configuration this tab wrote is adopted without a second save; every
    /// other tab takes it from the same value.
    fn apply_config_outcome(&mut self, index: usize, outcome: config_cmd::ConfigOutcome) {
        match outcome {
            config_cmd::ConfigOutcome::Handled => {}
            config_cmd::ConfigOutcome::Save(config, summary) => {
                self.save_config_on(index, config, &summary);
            }
            config_cmd::ConfigOutcome::Reload(config) => {
                self.tabs[index].adopt_config(config.clone());
                for (other, tab) in self.tabs.iter_mut().enumerate() {
                    if other != index {
                        tab.reload_config(&config);
                    }
                }
                self.base.config = config;
            }
        }
    }

    /// The screen's own commands, `Some(quit)` when the action was one of them.
    fn tab_command_on(&mut self, index: usize, action: &CommandAction) -> Option<bool> {
        match action {
            CommandAction::Quit => Some(true),
            CommandAction::CloseTab => Some(self.close_tab(index).quits()),
            CommandAction::Project(cmd) => {
                self.project_command_on(index, cmd.clone());
                Some(false)
            }
            CommandAction::Clean { confirm } => {
                self.request_clean(index, *confirm, false);
                Some(false)
            }
            CommandAction::NewTab(_)
            | CommandAction::NextTab
            | CommandAction::PrevTab
            | CommandAction::SwitchTab(_)
            | CommandAction::OpenSessions
            | CommandAction::Resume(_)
            | CommandAction::Title(_)
            | CommandAction::Remote(_) => {
                self.tab_move_on(index, action);
                Some(false)
            }
            _ => None,
        }
    }

    /// The tab commands that move between, open, or rename tabs.
    fn tab_move_on(&mut self, index: usize, action: &CommandAction) {
        match action {
            CommandAction::NewTab(title) => {
                let folder = self.tabs[index].folder();
                if let Err(err) = self.new_tab_in(folder, title.as_deref()) {
                    self.say_to(index, &err);
                }
            }
            CommandAction::Title(title) => self.handle_title_on(index, title.as_deref()),
            CommandAction::Remote(remote) => self.handle_remote_action_on(index, remote.clone()),
            other => self.tab_cycle_on(other),
        }
    }

    /// The tab commands that only move between tabs.
    fn tab_cycle_on(&mut self, action: &CommandAction) {
        match action {
            CommandAction::NextTab => self.cycle_tab(1),
            CommandAction::PrevTab => self.cycle_tab(-1),
            CommandAction::SwitchTab(number) => self.switch_tab(*number),
            CommandAction::OpenSessions => self.open_sessions(),
            CommandAction::Resume(None) => self.open_sessions(),
            CommandAction::Resume(Some(query)) => self.resume_session(query),
            _ => {}
        }
    }

    /// `/resume <query>`: reopen the session the query names — an id, a piece
    /// of one, its short code from the list, or its title — or say why it
    /// cannot: no match, or more than one (the list opens to choose).
    fn resume_session(&mut self, query: &str) {
        let folder = self.tabs[self.active].folder();
        let open = self.open_tabs_as_entries(&folder.repo);
        match resolve_session_target(&folder.repo, &open, query) {
            SessionResolve::Exact(id) => match self.open_session_in(folder, &id) {
                Ok(index) => self.active = index,
                Err(err) => self.say(&err),
            },
            SessionResolve::Ambiguous(matches) => {
                let names: Vec<String> = matches.iter().map(label).collect();
                self.say(&format!(
                    "{} sessions match \"{query}\": {}",
                    matches.len(),
                    names.join(" · ")
                ));
                self.open_sessions();
            }
            SessionResolve::NotFound => {
                self.say(&format!(
                    "no session matches \"{query}\"; /sessions lists them"
                ));
            }
        }
    }

    /// Actions another tab's work rules out, the refusal is already said.
    fn refused_on(&mut self, index: usize, action: &CommandAction) -> bool {
        match action {
            CommandAction::Update
            | CommandAction::SaveConfig(_, _)
            | CommandAction::ConfigHistory
            | CommandAction::ConfigUndo
            | CommandAction::ConfigUndoYes
            | CommandAction::Profiles
            | CommandAction::ProfileApply(_)
            | CommandAction::ProfileSave(_) => self.refuse_other_tab_work(index),
            CommandAction::Mode(Some(_)) => self.refuse_other_tab_work(index),
            CommandAction::Yolo(Some(_)) | CommandAction::Settings(_, Some(_)) => {
                self.refuse_other_tab_work(index)
            }
            CommandAction::Memory | CommandAction::MemoryAdd { .. } | CommandAction::MemoryEdit => {
                self.refuse_memory_work(index)
            }
            CommandAction::Go | CommandAction::DirectLane { .. } => self.folder_in_use(index),
            _ => false,
        }
    }

    /// Opens a tab and shows why when it cannot.
    fn open_new_tab(&mut self) {
        self.open_new_tab_with_title(None);
    }

    /// `/new`, Ctrl-T and the tab bar's `+ New`: the new session opens in the
    /// active tab's folder.
    fn open_new_tab_with_title(&mut self, raw_title: Option<&str>) {
        let folder = self.tabs[self.active].folder();
        if let Err(err) = self.new_tab_in(folder, raw_title) {
            self.say(&err);
        }
    }

    pub(super) fn new_tab_with_title(&mut self, raw_title: Option<&str>) -> Result<usize, String> {
        self.new_tab_in(self.base.launch_folder(), raw_title)
    }

    /// Opens a new session tab in `folder`; `/project <name>` and `/new` use it.
    pub(super) fn new_tab_in(
        &mut self,
        folder: Folder,
        raw_title: Option<&str>,
    ) -> Result<usize, String> {
        let cleaned = cleaned_title(raw_title)?;
        let mut tab = self.open_tab_in(folder)?;
        if let Some(title) = cleaned {
            tab.session
                .write_title(&title)
                .map_err(|err| format!("cannot save title: {err}"))?;
            tab.custom_title = Some(title);
        }
        self.push_tab(Ok(tab), "cannot open a new tab")
    }

    /// A new session in `folder`, without a title yet.
    fn open_tab_in(&self, folder: Folder) -> Result<Tab, String> {
        let session = create_session_in(&folder, || new_session_id(std::process::id()))?;
        Tab::open_in(&self.base, folder, session, false)
            .map_err(|err| format!("cannot open a new tab: {err}"))
    }

    fn handle_title_on(&mut self, index: usize, raw: Option<&str>) {
        let Some(raw) = raw else {
            let line = self.tabs[index].title_status_line();
            self.say_to(index, &line);
            return;
        };
        match self.tabs[index].set_custom_title(raw) {
            Ok(title) => {
                self.sync_tab_topic_title(index, &title);
                self.say_to(index, &format!("title: {title}"));
            }
            Err(err) => self.say_to(index, &err),
        }
    }

    pub(super) fn open_session(&mut self, id: &str) -> Result<usize, String> {
        self.open_session_in(self.base.launch_folder(), id)
    }

    /// Opens the session `id` of `folder`, or switches to its open tab.
    pub(super) fn open_session_in(&mut self, folder: Folder, id: &str) -> Result<usize, String> {
        if let Some(index) = self.tabs.iter().position(|tab| tab.is(&folder.repo, id)) {
            self.active = index;
            return Ok(index);
        }
        let session = match SessionDir::open(&folder.repo, id) {
            Ok(session) => session,
            Err(err) => return Err(format!("cannot open session {id}: {err}")),
        };
        // One lock attempt, by the tab itself: locking, unlocking and locking
        // again races with children other threads fork, which inherit the
        // lock file for a moment.
        match Tab::open_in(&self.base, folder, session, true) {
            Err(err) if matches!(err.downcast_ref(), Some(LockError::Held { .. })) => {
                Err(format!("session {id} is open in another onerig"))
            }
            tab => self.push_tab(tab, &format!("cannot open session {id}")),
        }
    }

    fn push_tab(&mut self, tab: anyhow::Result<Tab>, error: &str) -> Result<usize, String> {
        match tab {
            Ok(mut tab) => {
                tab.chat.update_note.clone_from(&self.update_note);
                for provider in FETCHED_PROVIDERS {
                    if let Some(models) = self.models.get(&provider).filter(|list| !list.is_empty())
                    {
                        tab.model_fetches.insert(provider);
                        tab.chat.set_models(
                            provider,
                            Fetched {
                                models: models.clone(),
                                efforts: self.efforts.clone(),
                            },
                        );
                    }
                }
                self.tabs.push(tab);
                self.active = self.tabs.len() - 1;
                self.clear_remote_offer();
                self.refresh_remote_taps();
                Ok(self.tabs.len() - 1)
            }
            Err(err) => Err(format!("{error}: {err}")),
        }
    }

    pub(super) fn close_tab(&mut self, index: usize) -> CloseOutcome {
        if index >= self.tabs.len() {
            return CloseOutcome::Refused;
        }
        let busy = {
            let chat = &self.tabs[index].chat;
            chat.main_busy
                .clone()
                .or_else(|| chat.side_busy.then(|| "btw".to_string()))
        };
        if let Some(action) = busy {
            if index == self.active {
                self.say(&format!("busy: {action} — /stop it first"));
            } else {
                self.say(&format!(
                    "busy: tab {} works — switch to it and /stop it",
                    index + 1
                ));
            }
            return CloseOutcome::Refused;
        }
        let was_target = index == self.remote_target;
        self.tabs[index].close();
        self.tabs.remove(index);
        self.clear_remote_offer();
        if self.tabs.is_empty() {
            return CloseOutcome::Quit;
        }
        if index < self.active {
            self.active -= 1;
        } else {
            self.active = self.active.min(self.tabs.len() - 1);
        }
        self.remote_after_close(index, was_target);
        self.refresh_remote_taps();
        CloseOutcome::Closed
    }

    /// `/mouse`: flips the running screen's reporting and says what changed.
    fn toggle_mouse(&mut self) -> bool {
        self.mouse = !self.mouse;
        let text = if self.mouse {
            "mouse on: clicks reach onerig; hold Shift to select text (Option in iTerm2, Fn in macOS Terminal)"
        } else {
            "mouse off: the terminal selects text again; /mouse turns clicks back on"
        };
        self.say(text);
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
        let folder = self.tabs[self.active].folder();
        let mut picker = SessionPicker::new(list_sessions(&folder.repo));
        if folder.repo != self.base.main_repo {
            picker = picker.with_project(&self.tabs[self.active].project_label());
        }
        self.sessions_folder = Some(folder);
        self.sessions = Some(picker);
    }

    fn provider_fetched(&self, provider: ProviderId) -> bool {
        self.models
            .get(&provider)
            .is_some_and(|list| !list.is_empty())
            || self
                .tabs
                .iter()
                .any(|tab| tab.model_fetches.contains(&provider))
    }

    fn mark_provider_fetched(&mut self, provider: ProviderId) {
        for tab in &mut self.tabs {
            tab.model_fetches.insert(provider);
        }
    }

    pub(super) fn fetch_provider_models(&mut self, index: usize, provider: ProviderId) {
        if self.provider_fetched(provider) {
            return;
        }
        self.tabs[index].fetch_models(provider);
        self.mark_provider_fetched(provider);
    }

    fn open_model_picker_on(&mut self, index: usize) {
        let can_edit_default = self.other_working_tab(index).is_none();
        let has_session_override = self.tabs[index].session_models.is_some();
        let installed = (!self.base.installed_harnesses.is_empty())
            .then(|| self.base.installed_harnesses.clone());
        let session_config = self.tabs[index].config.clone();
        self.tabs[index].chat.open_picker_with(
            &self.base.config,
            &session_config,
            has_session_override,
            can_edit_default,
            installed,
        );
        for provider in FETCHED_PROVIDERS {
            self.fetch_provider_models(index, provider);
        }
    }

    fn save_config_on(&mut self, index: usize, config: Config, summary: &str) {
        if !self.tabs[index].apply_new_config(config.clone(), summary) {
            return;
        }
        for (other, tab) in self.tabs.iter_mut().enumerate() {
            if other != index {
                tab.reload_config(&config);
            } else if let Some(models) = tab.session_models.clone() {
                let effective = onerig_core::config::apply_session_models(&config, &models);
                tab.adopt_config(effective);
            }
        }
        self.base.config = config;
    }

    /// True when another tab is working; the message names it.
    fn refuse_other_tab_work(&mut self, index: usize) -> bool {
        match self.other_working_tab(index) {
            Some(number) => {
                self.say_to(
                    index,
                    &format!("busy: tab {number} works — wait or /stop it"),
                );
                true
            }
            None => false,
        }
    }

    fn other_working_tab(&self, index: usize) -> Option<usize> {
        self.tabs
            .iter()
            .enumerate()
            .find(|(other, tab)| *other != index && tab.works())
            .map(|(other, _)| other + 1)
    }

    /// True when a plain folder's only run is in another tab of the same
    /// folder; the message names it and the action is dropped.
    fn folder_in_use(&mut self, index: usize) -> bool {
        if !self.tabs[index].plain_folder {
            return false;
        }
        match self.other_run_tab(index) {
            Some(number) => {
                self.say_to(
                    index,
                    &format!("the folder is in use by tab {number}'s run"),
                );
                true
            }
            None => false,
        }
    }

    fn other_run_tab(&self, index: usize) -> Option<usize> {
        let repo = &self.tabs[index].main_repo;
        self.tabs
            .iter()
            .enumerate()
            .find(|(other, tab)| {
                *other != index
                    && &tab.main_repo == repo
                    && matches!(tab.chat.main_busy.as_deref(), Some("run" | "resuming run"))
            })
            .map(|(other, _)| other + 1)
    }

    /// `/raw`: plans the session and leaves it for the event loop to run, or
    /// says why it cannot.
    fn request_raw(&mut self, index: usize, lane: Option<String>, copass: bool) {
        if let Some(line) = self.busy_line(index) {
            self.say_to(index, &line);
            return;
        }
        match self.tabs[index].prepare_raw(lane.as_deref(), copass) {
            Ok(run) => {
                let label = format!("raw {} in progress", run.plan.lane);
                self.tabs[index].chat.main_busy = Some(label);
                self.sync_web_status();
                self.raw_pending = Some(PendingRaw { index, run });
            }
            Err(error) => self.say_to(index, &error),
        }
    }

    /// Every tab's work refuses a raw session; the message names whose.
    pub(super) fn busy_line(&self, index: usize) -> Option<String> {
        if let Some(action) = self
            .tabs
            .get(index)
            .and_then(|tab| tab.chat.main_busy.clone())
        {
            return Some(format!("busy: {action} — wait or /stop it"));
        }
        if self.tabs.get(index).is_some_and(|tab| tab.chat.side_busy) {
            return Some("busy: btw — wait for its answer".to_string());
        }
        self.other_working_tab(index)
            .map(|number| format!("busy: tab {number} works — wait or /stop it"))
    }

    /// A memory command changes or shows project content, so any tab's work
    /// refuses it, the tab's own `/btw` included.
    fn refuse_memory_work(&mut self, index: usize) -> bool {
        match self.busy_line(index) {
            Some(line) => {
                self.say_to(index, &line);
                true
            }
            None => false,
        }
    }

    /// Leaves the screen, runs the harness attached to the terminal, then
    /// redraws and reports what happened; the run itself is not continued.
    /// `/scroll`: leaves the alternate screen, prints the conversation to the
    /// terminal's own buffer — where `Cmd+F`, tmux copy mode and every native
    /// tool can search and copy it — and comes back at once. Nothing waits for
    /// a key: the text is already in the scrollback behind the screen.
    pub(super) fn execute_scroll<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        control: &mut dyn ScreenControl,
        pending: PendingScroll,
    ) {
        let PendingScroll { index, text, lines } = pending;
        control.suspend();
        println!(
            "onerig · {lines} line(s) of the conversation, printed for your terminal's own scrollback"
        );
        print!("{text}");
        println!("onerig · back to the screen (the lines above stay in the terminal's buffer)");
        control.resume();
        let _ = terminal.clear();
        self.draw(terminal);
        self.say_to(
            index,
            &format!("{lines} line(s) printed to the terminal's own screen"),
        );
    }

    pub(super) fn execute_raw<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        control: &mut dyn ScreenControl,
        pending: PendingRaw,
    ) {
        let PendingRaw { index, run } = pending;
        let lane = run.plan.lane.clone();
        let harness = run.plan.harness;
        control.suspend();
        if let Some(note) = &run.plan.note {
            println!("{note}");
        }
        let outcome = raw::run_attached(&run.plan);
        let changed = run.changed_files();
        if outcome.is_ok() {
            run.clear_kept_session();
        }
        control.resume();
        let _ = terminal.clear();
        let code = match outcome {
            Ok(code) => code,
            Err(error) => {
                self.say_to(index, &format!("raw {lane}: {error}"));
                1
            }
        };
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.chat.main_busy = None;
        }
        self.decline_queued_remote();
        let (back, record) = match run.plan.handover {
            raw::Handover::Onerig => (
                format!("back from {lane} ({harness}), exit {code}"),
                format!("raw {lane} ({harness}), exit {code}"),
            ),
            raw::Handover::Copass => (
                format!("back from {lane} via copass, exit {code}"),
                format!("raw {lane} via copass, exit {code}"),
            ),
        };
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.append_record(TranscriptEntry::System { text: record });
            tab.chat.push_system(&back);
            tab.chat.push_lines(
                changed
                    .into_iter()
                    .filter(|line| !line.trim().is_empty())
                    .map(|line| format!("  {line}")),
            );
            tab.chat
                .refresh_quota(&tab.config, &tab.data_home, super::now_ms());
        }
        self.sync_web_status();
        self.draw(terminal);
    }

    /// `/memory edit`: opens the file in `$VISUAL`, else `$EDITOR`, and leaves
    /// the run to the event loop so the screen can suspend.
    fn request_memory_edit(&mut self, index: usize) {
        let parts = super::memory_cmd::editor_parts(
            std::env::var("VISUAL").ok().as_deref(),
            std::env::var("EDITOR").ok().as_deref(),
        );
        self.request_memory_edit_with(index, parts);
    }

    pub(super) fn request_memory_edit_with(&mut self, index: usize, parts: Option<Vec<String>>) {
        if let Some(line) = self.busy_line(index) {
            self.say_to(index, &line);
            return;
        }
        let repo = self.tabs[index].main_repo.clone();
        let path = onerig_core::memory::path(&repo);
        if let Err(error) = onerig_core::memory::ensure(&repo) {
            self.say_to(index, &format!("cannot create {}: {error}", path.display()));
            return;
        }
        let Some(parts) = parts else {
            self.say_to(
                index,
                &format!("set $VISUAL or $EDITOR to edit {}", path.display()),
            );
            return;
        };
        self.tabs[index].chat.main_busy = Some("memory edit".into());
        self.sync_web_status();
        self.memory_edit_pending = Some(PendingMemoryEdit { index, parts });
    }

    /// Leaves the screen while the editor runs, then redraws and says that the
    /// saved text applies from the next planner turn.
    pub(super) fn execute_memory_edit<B: Backend>(
        &mut self,
        terminal: &mut Terminal<B>,
        control: &mut dyn ScreenControl,
        pending: PendingMemoryEdit,
    ) {
        let PendingMemoryEdit { index, parts } = pending;
        let path = onerig_core::memory::path(&self.tabs[index].main_repo);
        control.suspend();
        let outcome = super::memory_cmd::run_editor(&parts, &path);
        control.resume();
        let _ = terminal.clear();
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.chat.main_busy = None;
        }
        self.decline_queued_remote();
        match outcome {
            Ok(0) => self.say_to(
                index,
                &format!(
                    "saved {}; the text applies from the next planner turn",
                    path.display()
                ),
            ),
            Ok(code) => self.say_to(
                index,
                &format!(
                    "saved {} (editor exit {code}); the text applies from the next planner turn",
                    path.display()
                ),
            ),
            Err(error) => self.say_to(index, &format!("cannot run the editor: {error}")),
        }
        self.sync_web_status();
        self.draw(terminal);
    }

    pub(super) fn say(&mut self, text: &str) {
        self.say_to(self.active, text);
    }

    /// A tab that ended something keeps a dot on its label until it is the
    /// active one (seen), and every finish rings the terminal bell once after
    /// the next frame, so work that ends while the owner looks elsewhere is
    /// not missed.
    fn settle_finished(&mut self) -> bool {
        let mut changed = false;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if std::mem::take(&mut tab.ring) {
                self.ring_pending = true;
                changed = true;
            }
            if index == self.active && std::mem::take(&mut tab.finished) {
                changed = true;
            }
        }
        changed
    }

    pub(super) fn drain_all(&mut self) -> bool {
        let mut changed = false;
        for tab in &mut self.tabs {
            changed |= tab.drain_bg();
        }
        changed |= self.settle_finished();
        self.flush_question_offers();
        self.drop_answered_question_offers();
        changed |= self.serve_project_asks();
        changed |= self.serve_project_delegations();
        self.sync_shared_models();
        changed | self.drain_updates() | self.drain_clean() | self.drain_remote()
    }

    /// Starts a background `/clean` scan or removal for the repository of `tabs[index]`.
    pub(super) fn request_clean(&mut self, index: usize, confirm: bool, from_remote: bool) {
        if self.tabs.is_empty() {
            return;
        }
        let plain = self.tabs[index].plain_folder;
        let repo = self.tabs[index].main_repo.clone();
        let session_id = self.tabs[index].session_id();
        let reply_thread = self.remote_reply;
        if plain {
            let msg = "no git repository in this folder; /clean removes git worktrees";
            self.clean_reply(index, reply_thread, from_remote, msg);
            return;
        }
        if self.clean_busy {
            self.clean_reply(
                index,
                reply_thread,
                from_remote,
                "/clean is already running",
            );
            return;
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| repo.clone());
        let target = CleanTarget {
            session_id,
            repo: repo.clone(),
            cwd,
            reply_thread,
            from_remote,
        };
        if confirm {
            self.start_clean_remove(index, repo, target);
        } else {
            self.clean_pending.remove(&repo);
            self.clean_busy = true;
            self.say_to(index, "checking worktrees...");
            clean_cmd::spawn_scan(self.clean_tx.clone(), target);
        }
    }

    fn start_clean_remove(&mut self, index: usize, repo: PathBuf, target: CleanTarget) {
        let Some(shown) = self.clean_pending.remove(&repo) else {
            let msg = "run /clean first to list what will be removed";
            self.clean_reply(index, target.reply_thread, target.from_remote, msg);
            return;
        };
        self.clean_busy = true;
        self.say_to(index, "removing worktrees...");
        clean_cmd::spawn_remove(self.clean_tx.clone(), target, shown);
    }

    fn drain_clean(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.clean_rx.try_recv() {
            changed = true;
            self.clean_busy = false;
            match done {
                CleanResult::Scanned {
                    session_id,
                    repo,
                    reply_thread,
                    from_remote,
                    result,
                } => self.finish_clean_scan(&session_id, repo, reply_thread, from_remote, result),
                CleanResult::Removed {
                    session_id,
                    reply_thread,
                    from_remote,
                    result,
                } => self.finish_clean_remove(&session_id, reply_thread, from_remote, result),
            }
        }
        changed
    }

    fn clean_tab_index(&self, session_id: &str) -> Option<usize> {
        if self.tabs.is_empty() {
            return None;
        }
        Some(
            self.tabs
                .iter()
                .position(|tab| tab.session_id() == session_id)
                .unwrap_or(self.active),
        )
    }

    fn finish_clean_scan(
        &mut self,
        session_id: &str,
        repo: PathBuf,
        reply_thread: Option<i64>,
        from_remote: bool,
        result: Result<Vec<onerig_core::cleanup::Leftover>, String>,
    ) {
        let Some(index) = self.clean_tab_index(session_id) else {
            return;
        };
        let leftovers = match result {
            Ok(leftovers) => leftovers,
            Err(error) => {
                let text = format!("cannot list worktrees: {error}");
                self.clean_reply(index, reply_thread, from_remote, &text);
                return;
            }
        };
        let (text, going) = clean_cmd::scan_report(&repo, &leftovers);
        if !going.is_empty() {
            self.clean_pending.insert(repo, going.clone());
        }
        if from_remote && !going.is_empty() {
            let noun = if going.len() == 1 { "" } else { "s" };
            let label = format!("Remove {} worktree{noun}", going.len());
            self.with_reply(reply_thread, |screen| {
                screen.send_remote_offer(index, &text, vec![(label, "/clean yes".to_string())]);
            });
        } else {
            self.clean_reply(index, reply_thread, from_remote, &text);
        }
    }

    fn finish_clean_remove(
        &mut self,
        session_id: &str,
        reply_thread: Option<i64>,
        from_remote: bool,
        result: Result<Vec<String>, String>,
    ) {
        let Some(index) = self.clean_tab_index(session_id) else {
            return;
        };
        let text = match result {
            Ok(lines) => lines.join("\n"),
            Err(error) => format!("cannot remove worktrees: {error}"),
        };
        self.clean_reply(index, reply_thread, from_remote, &text);
    }

    fn clean_reply(
        &mut self,
        index: usize,
        reply_thread: Option<i64>,
        from_remote: bool,
        text: &str,
    ) {
        self.say_to(index, text);
        if from_remote {
            self.with_reply(reply_thread, |screen| screen.tell_phone(text));
        }
    }

    /// Every `ask_project` a tab's lead is waiting on (cross-project design
    /// section 2): the ask is taken once and served here.
    fn serve_project_asks(&mut self) -> bool {
        let mut any = false;
        for index in 0..self.tabs.len() {
            let ask = self.tabs[index]
                .lead
                .as_ref()
                .and_then(|lead| lead.tools().take_project_ask());
            if let Some(ask) = ask {
                any = true;
                self.serve_project_ask(index, ask);
            }
        }
        any
    }

    /// Opens a tab in the asked project, sends the lead's message in as a
    /// planner turn, and leaves the reply to that tab's `finish_turn`. A
    /// project that is not registered, or a tab that cannot be opened, answers
    /// the waiting tool with the reason instead.
    fn serve_project_ask(&mut self, from: usize, ask: onerig_core::lead::ProjectAsk) {
        let Some(tools) = self.tabs[from].lead.as_ref().map(|lead| lead.tools()) else {
            return;
        };
        self.serve_project_ask_with(from, tools, ask);
    }

    /// Shows a system line on `index` and mirrors it quietly to the tab's
    /// remote channels (Telegram and web).
    fn say_and_tap_quiet(&mut self, index: usize, text: &str) {
        self.say_to(index, text);
        if let Some(tab) = self.tabs.get(index) {
            tab.tap_as(text, true);
        }
    }

    /// `serve_project_ask` with the asking lead's tools in hand, so a test can
    /// hand it a `LeadTools` of its own.
    pub(super) fn serve_project_ask_with(
        &mut self,
        from: usize,
        tools: std::sync::Arc<onerig_core::lead::LeadTools>,
        ask: onerig_core::lead::ProjectAsk,
    ) {
        let to = match self.resolve_project_tab(from, &ask.project, false) {
            Ok(to) => to,
            Err(reason) => {
                tools.answer_project(ask.id, Err(reason.clone()));
                self.say_and_tap_quiet(
                    from,
                    &format!("lead → ask_project {} refused: {reason}", ask.project),
                );
                return;
            }
        };
        self.tabs[to].reply_to = Some(super::ProjectReply {
            tools,
            id: ask.id,
            project: ask.project.clone(),
        });
        self.tabs[to].start_planner_turn(ask.message.clone(), false, None);
        self.say_and_tap_quiet(
            from,
            &format!(
                "lead → ask_project {} in tab {}: waiting for its answer",
                ask.project,
                to + 1
            ),
        );
    }

    fn serve_project_delegations(&mut self) -> bool {
        let mut any = false;
        for index in 0..self.tabs.len() {
            let req = self.tabs[index]
                .lead
                .as_ref()
                .and_then(|lead| lead.tools().take_project_delegation());
            if let Some(req) = req {
                any = true;
                if let Some(tools) = self.tabs[index].lead.as_ref().map(|lead| lead.tools()) {
                    self.serve_project_delegation_with(index, tools, req);
                }
            }
        }
        any
    }

    /// Starts a cross-project `delegate_in` run in an idle or newly opened tab
    /// for `req.project`, refusing the asking tab's own repository.
    pub(super) fn serve_project_delegation_with(
        &mut self,
        from: usize,
        tools: std::sync::Arc<onerig_core::lead::LeadTools>,
        req: onerig_core::lead::ProjectDelegation,
    ) {
        let project = req.project.clone();
        let to = match self.resolve_project_tab(from, &project, true) {
            Ok(to) => to,
            Err(reason) => {
                tools.answer_project_delegation(req.id, Err(reason.clone()));
                self.say_and_tap_quiet(
                    from,
                    &format!("lead → delegate_in {project} refused: {reason}"),
                );
                return;
            }
        };
        let id = req.id;
        let title = req.title.clone();
        if let Err(reason) = self.tabs[to].start_project_delegation(tools.clone(), req) {
            tools.answer_project_delegation(id, Err(reason.clone()));
            self.say_and_tap_quiet(
                from,
                &format!("lead → delegate_in {project} refused: {reason}"),
            );
            return;
        }
        self.say_and_tap_quiet(
            from,
            &format!(
                "lead → delegate_in {project} \"{title}\" in tab {}: running",
                to + 1
            ),
        );
    }

    pub(super) fn resolve_project_tab(
        &mut self,
        from: usize,
        project: &str,
        refuse_same_repo: bool,
    ) -> Result<usize, String> {
        let projects = onerig_core::projects::Projects::load(&self.base.projects_path)
            .map_err(|err| format!("cannot read the projects: {err}"))?;
        let folder = match self.project_folder(&projects, project) {
            Ok(folder) => folder,
            Err(err) => {
                let names: Vec<&str> = projects.iter().map(|(name, _)| name).collect();
                return Err(if names.is_empty() {
                    format!("{err}; no project is registered yet")
                } else {
                    format!("{err}; registered: {}", names.join(", "))
                });
            }
        };
        let repo = folder.repo.clone();
        if refuse_same_repo && repo == self.tabs[from].main_repo {
            return Err(format!(
                "project {project} is this tab's own repository; use delegate instead"
            ));
        }
        self.find_or_open_project_tab(from, project, folder, &repo)
    }

    fn find_or_open_project_tab(
        &mut self,
        from: usize,
        project: &str,
        folder: super::Folder,
        repo: &std::path::Path,
    ) -> Result<usize, String> {
        let open: Vec<usize> = (0..self.tabs.len())
            .filter(|&index| self.tabs[index].main_repo == repo)
            .collect();
        if open.is_empty() {
            let to = self
                .new_tab_in(folder, None)
                .map_err(|err| format!("cannot open a tab in {project}: {err}"))?;
            self.active = from;
            return Ok(to);
        }
        open.iter()
            .copied()
            .find(|&index| index == self.active && index != from && self.tabs[index].is_idle())
            .or_else(|| {
                open.iter()
                    .rev()
                    .copied()
                    .find(|&index| index != from && self.tabs[index].is_idle())
            })
            .ok_or_else(|| format!("project {project} is busy: its tab is working on something"))
    }

    fn sync_shared_models(&mut self) {
        for provider in FETCHED_PROVIDERS {
            let fetched = self
                .tabs
                .iter()
                .find(|tab| {
                    tab.chat.models.get(&provider).is_some_and(|list| {
                        !list.is_empty() && Some(list) != self.models.get(&provider)
                    })
                })
                .map(|tab| Fetched {
                    models: tab.chat.models.get(&provider).cloned().unwrap_or_default(),
                    efforts: tab.chat.efforts.clone(),
                });
            let Some(fetched) = fetched else {
                continue;
            };
            self.models.insert(provider, fetched.models.clone());
            self.efforts.extend(fetched.efforts);
            for tab in &mut self.tabs {
                tab.model_fetches.insert(provider);
                tab.chat.set_models(
                    provider,
                    Fetched {
                        models: fetched.models.clone(),
                        efforts: self.efforts.clone(),
                    },
                );
            }
        }
    }

    /// A newer release is a note on every tab, whatever it was doing. The
    /// daily check is started once at run and re-run every `UPDATE_RECHECK`
    /// once its thread finishes, so a screen left open past a release's
    /// cache lifetime still sees it.
    fn drain_updates(&mut self) -> bool {
        let mut changed = false;
        if self
            .update_thread
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            join_thread(&mut self.update_thread);
            self.update_next_check = Some(Instant::now() + UPDATE_RECHECK);
        }
        if self.update_thread.is_none()
            && self
                .update_next_check
                .is_some_and(|at| Instant::now() >= at)
        {
            self.update_next_check = None;
            self.start_update_check();
        }
        while let Ok(note) = self.update_rx.try_recv() {
            if self.update_note.as_deref() != Some(note.as_str()) {
                self.update_note = Some(note);
                changed = true;
            }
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
    /// quits. The restart reopens every tab with the target's session last, so
    /// after a restart the phone's target is the active tab.
    pub(super) fn request_update(&mut self, index: usize, from_remote: bool) -> bool {
        let tab = &mut self.tabs[index];
        if tab.chat.side_busy {
            tab.chat.push_system("busy: btw — wait for its answer");
            return false;
        }
        // The restart reopens the sessions, but a queue lives only in memory.
        if let Some(waiting) = self.tabs.iter().position(|tab| !tab.chat.later.is_empty()) {
            self.tabs[index].chat.push_system(&format!(
                "tab {} has queued messages an update would lose: let them run, or /queue clear there",
                waiting + 1
            ));
            return false;
        }
        if let Err(message) = update::origin(&self.base.exe) {
            self.tabs[index].chat.push_system(&message);
            return false;
        }
        let sessions = self.restart_sessions(index);
        self.exit = ChatExit::Update {
            sessions,
            from_remote,
        };
        true
    }

    /// The sessions the restart reopens, the target last, so after a restart
    /// the phone's target is the active tab. A launch-folder tab goes as its id
    /// alone; any other tab as `<id>@<main_repo>` (design projects 7).
    fn restart_sessions(&self, target: usize) -> Vec<String> {
        let mut sessions: Vec<String> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != target)
            .map(|(_, tab)| self.reopen_value(tab))
            .collect();
        sessions.push(self.reopen_value(&self.tabs[target]));
        sessions
    }

    /// How `/update` hands one tab to the restarted onerig: a launch-folder
    /// tab by id alone, a project tab as `<id>@<folder>`.
    fn reopen_value(&self, tab: &Tab) -> String {
        if tab.main_repo == self.base.main_repo {
            tab.session_id()
        } else {
            format!("{}@{}", tab.session_id(), tab.main_repo.display())
        }
    }

    /// Tells the reopened screen how its update went, and shows the phone and
    /// the web page where its messages land now.
    pub(super) fn report_update_result(&mut self) {
        let Some(result) = self.update_result.clone() else {
            return;
        };
        self.say(&result);
        if self.topics_in_use() {
            self.tell_phone(&result);
        } else {
            self.tell_phone(&format!(
                "{result}\nyour messages go to tab {}",
                self.active + 1
            ));
        }
    }

    /// Quits everything: the shared quit flag first, then every tab's threads,
    /// then the update check. Locks go with the tabs.
    pub(super) fn shutdown(&mut self) {
        self.base.stop.quit_flag().store(true, Ordering::Relaxed);
        self.stop_remote();
        if matches!(self.exit, ChatExit::Update { .. })
            && let Some(remote) = &mut self.remote
        {
            remote.wait_for_sender();
        }
        for tab in &mut self.tabs {
            tab.close();
        }
        join_thread(&mut self.update_thread);
        // The Telegram threads are not joined: a long poll may still be in
        // flight, and they see the quit flag before their next request.
    }

    /// A tab's bar label: launch-folder tabs show their title alone, a
    /// project tab shows `<project>·<title>` (design projects 4.5).
    fn tab_label(&self, tab: &Tab) -> String {
        if tab.main_repo == self.base.main_repo {
            tab.title()
        } else {
            format!("{}·{}", tab.project_label(), tab.title())
        }
    }

    fn view(&self, width: u16) -> (View<'_>, Vec<(Range<u16>, TabTarget)>) {
        let labels: Vec<TabLabel> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| TabLabel {
                title: self.tab_label(tab),
                working: tab.works(),
                spin: tab.chat.spin,
                finished: tab.finished && index != self.active,
                asking: tab.chat.question_modal_open() && index != self.active,
            })
            .collect();
        let bar = tab_bar(&labels, self.active, width);
        let modal = match &self.palette {
            Some(palette) => Some(palette.view()),
            None => self.sessions.as_ref().map(SessionPicker::view),
        };
        let view = View {
            chat: &self.tabs[self.active].chat,
            bar: bar.line,
            modal,
            remote: self.remote_badge(),
        };
        (view, bar.targets)
    }
}

/// The text between two cells of the conversation (both ends included,
/// low to high): the rows between them cut to the selected columns, with
/// trailing blanks dropped. `rows` is the frame's drawn conversation.
/// The text between two content positions (column, row) in the laid-out
/// conversation rows, both ends included and trailing blanks dropped.
fn selection_text(rows: &[String], start: (u16, usize), head: (u16, usize)) -> String {
    if rows.is_empty() {
        return String::new();
    }
    // Ordered by row first: the column only breaks a tie inside one row.
    let (a, b) = if (start.1, start.0) <= (head.1, head.0) {
        (start, head)
    } else {
        (head, start)
    };
    let first = a.1.min(rows.len() - 1);
    let last = b.1.min(rows.len() - 1);
    let mut lines = Vec::new();
    for (offset, row) in rows[first..=last].iter().enumerate() {
        let index = first + offset;
        let chars: Vec<char> = row.chars().collect();
        let from = if index == first { usize::from(a.0) } else { 0 };
        let to = if index == last {
            usize::from(b.0) + 1
        } else {
            chars.len()
        };
        let from = from.min(chars.len());
        let to = to.min(chars.len()).max(from);
        let line: String = chars[from..to].iter().collect();
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

/// Ctrl+V, or Alt+V / Cmd+V where the terminal hands the key to onerig
/// instead of pasting itself.
fn is_paste_key(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V'))
        && key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

/// One terminal bell (BEL): a terminal that ignores it loses nothing else.
fn ring_bell() {
    use std::io::Write as _;
    let _ = std::io::stdout().write_all(b"\x07");
    let _ = std::io::stdout().flush();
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
    use ratatui::crossterm::event::{
        KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use serde_json::json;
    use std::path::Path;
    use std::time::Duration;

    #[test]
    fn session_ids_asked_for_in_one_millisecond_stay_apart() {
        let ids: std::collections::BTreeSet<String> = (0..500)
            .map(|step| crate::chat::session_id_at(1_797_225_000_123, std::process::id(), step))
            .collect();

        assert_eq!(
            ids.len(),
            500,
            "every step in one millisecond is its own id"
        );
    }

    #[test]
    fn create_session_in_tries_the_next_id_when_one_is_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let _taken = SessionDir::create(&repo, "20261215-000000-aaaa").unwrap();
        let folder = super::super::Folder {
            repo,
            plain_folder: true,
            project: None,
        };
        let mut ids = ["20261215-000000-aaaa", "20261215-000000-bbbb"].into_iter();

        let session = create_session_in(&folder, || ids.next().unwrap().to_string()).unwrap();

        assert_eq!(
            session.path().file_name().and_then(|n| n.to_str()),
            Some("20261215-000000-bbbb"),
            "the taken id was passed over"
        );
    }

    fn open(case: &crate::chat::test_support::Fixture, ids: &[&str]) -> Vec<Tab> {
        open_from(&case.base, ids)
    }

    #[test]
    fn a_finished_tab_keeps_its_dot_until_visited_and_rings_the_bell_once() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        assert_eq!(screen.active, 1);
        screen.tabs[0].mark_finished();

        assert!(screen.drain_all(), "a finish is a change");
        assert!(screen.ring_pending, "the bell is due after the next frame");
        assert!(screen.tabs[0].finished, "the dot stays on a background tab");

        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        screen.draw(&mut terminal);
        assert!(!screen.ring_pending, "rung once");
        screen.drain_all();
        assert!(
            screen.tabs[0].finished,
            "still there until the tab is visited"
        );

        screen.active = 0;
        screen.drain_all();
        assert!(!screen.tabs[0].finished, "visiting the tab clears its dot");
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
            plan: Plan {
                branch: None,
                tasks: Vec::new(),
            },
        }
    }

    fn owner_record(text: &str) -> TranscriptRecord {
        TranscriptRecord {
            ts: 1,
            entry: TranscriptEntry::Owner {
                text: text.to_string(),
                btw: false,
                remote: false,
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
        let launch = base.launch_folder();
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
            sessions: sessions
                .into_iter()
                .map(|session| (launch.clone(), session))
                .collect(),
            start_notes: Vec::new(),
            resume,
            update_result: None,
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

        assert!(screen.request_update(0, false));

        assert_eq!(
            screen.exit,
            ChatExit::Update {
                sessions: vec!["s2".into(), "s1".into()],
                from_remote: false,
            }
        );
    }

    #[test]
    fn an_update_waits_for_the_queued_messages_it_would_lose() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.tabs[1].chat.later = vec!["later".into()];

        assert!(!screen.request_update(0, false));

        let last = screen.tabs[0].chat.lines.last().unwrap();
        assert!(last.contains("tab 2 has queued messages"), "{last}");
    }

    /// A fake `cargo install` root, so `request_update` passes its check.
    #[cfg(not(windows))]
    fn installed_exe(case: &mut crate::chat::test_support::Fixture) -> tempfile::TempDir {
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

    /// A project tab in a folder of its own, beside the launch-folder tabs.
    #[cfg(not(windows))]
    fn screen_with_a_project_tab(
        case: &crate::chat::test_support::Fixture,
    ) -> (Screen, tempfile::TempDir) {
        let elsewhere_tmp = tempfile::tempdir().unwrap();
        let elsewhere = onerig_core::worktree::canonical(elsewhere_tmp.path()).unwrap();
        let folder = Folder {
            repo: elsewhere.clone(),
            plain_folder: false,
            project: Some("other".into()),
        };
        let project_tab = Tab::open_in(
            &case.base,
            folder,
            SessionDir::create(&elsewhere, "project1").unwrap(),
            false,
        )
        .unwrap();
        let mut tabs = open(case, &["s1", "s2"]);
        tabs.push(project_tab);
        let mut screen = Screen::new(case.base.clone(), tabs);
        screen.active = 0;
        (screen, elsewhere_tmp)
    }

    #[cfg(not(windows))]
    #[test]
    fn update_writes_a_project_tab_as_id_at_folder() {
        let mut case = fixture(vec![]);
        let _root = installed_exe(&mut case);
        let (mut screen, elsewhere_tmp) = screen_with_a_project_tab(&case);
        let elsewhere = onerig_core::worktree::canonical(elsewhere_tmp.path()).unwrap();

        assert!(screen.request_update(0, false));

        assert_eq!(
            screen.exit,
            ChatExit::Update {
                sessions: vec![
                    "s2".into(),
                    format!("project1@{}", elsewhere.display()),
                    "s1".into(),
                ],
                from_remote: false,
            }
        );
        assert!(
            elsewhere.join(".onerig/sessions/project1").exists(),
            "the project tab's session stays in its folder"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn update_from_a_project_tab_puts_it_last() {
        let mut case = fixture(vec![]);
        let _root = installed_exe(&mut case);
        let (mut screen, elsewhere_tmp) = screen_with_a_project_tab(&case);
        let elsewhere = onerig_core::worktree::canonical(elsewhere_tmp.path()).unwrap();

        assert!(screen.request_update(2, false));

        assert_eq!(
            screen.exit,
            ChatExit::Update {
                sessions: vec![
                    "s1".into(),
                    "s2".into(),
                    format!("project1@{}", elsewhere.display()),
                ],
                from_remote: false,
            }
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn the_screens_own_update_tells_a_paired_phone_before_it_closes() {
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
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let out = screen.install_test_remote(
            crate::remote::RemoteConfig {
                telegram: Some(crate::remote::TelegramConfig {
                    chat_id: 700,
                    user_id: 800,
                    lanes: Vec::new(),
                }),
                web: None,
            },
            case.base.remote_path.clone(),
        );

        screen.handle_action(CommandAction::Update).unwrap();

        assert_eq!(
            screen.exit,
            ChatExit::Update {
                sessions: vec!["s1".into()],
                from_remote: false,
            }
        );
        let sent: Vec<String> = out
            .try_iter()
            .filter_map(|outbound| match outbound {
                crate::remote::Outbound::Text { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert!(
            sent.join("\n").contains(&format!(
                "updating onerig {}; back in about a minute",
                env!("CARGO_PKG_VERSION")
            )),
            "{sent:?}"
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
    fn a_finished_update_check_schedules_the_next_one() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.update_thread = Some(std::thread::spawn(|| {}));
        while !screen
            .update_thread
            .as_ref()
            .expect("the check thread is set")
            .is_finished()
        {
            std::thread::yield_now();
        }

        screen.drain_updates();

        assert!(
            screen.update_thread.is_none(),
            "the finished thread is joined"
        );
        assert!(
            screen
                .update_next_check
                .is_some_and(|at| at > std::time::Instant::now()),
            "the next check is scheduled ahead"
        );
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
    fn resume_takes_a_sessions_code_or_title_and_says_when_none_matches() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["20261215-101500-ab12"]));
        session_with(
            &case.base.main_repo,
            "20261215-110000-cd34",
            "Fix the login bug",
        );
        session_with(
            &case.base.main_repo,
            "20261215-120000-ef56",
            "Billing totals",
        );
        let mut terminal = Terminal::new(TestBackend::new(90, 26)).unwrap();
        let mut line = |screen: &mut Screen, text: &str| {
            for ch in text.chars() {
                screen
                    .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Char(ch)))))
                    .unwrap();
            }
            screen
                .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Enter))))
                .unwrap();
        };

        line(&mut screen, "/resume #cd34");
        assert_eq!(screen.tabs.len(), 2, "the session the code names opened");
        assert_eq!(screen.active, 1);
        assert_eq!(screen.tabs[1].session_id(), "20261215-110000-cd34");

        line(&mut screen, "/resume billing");
        assert_eq!(screen.tabs.len(), 3, "a title piece opens its session too");
        assert_eq!(screen.tabs[2].session_id(), "20261215-120000-ef56");

        line(&mut screen, "/resume nope");
        assert_eq!(
            screen.tabs.len(),
            3,
            "nothing opened for a name matching none"
        );
        let said = screen.tabs[2].chat.lines.last().unwrap();
        assert!(said.contains("no session matches \"nope\""), "{said}");

        line(&mut screen, "/resume #ab12");
        assert_eq!(screen.active, 0, "the session already open is switched to");
        assert_eq!(screen.tabs.len(), 3, "and no second tab is opened for it");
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

        // /model still opens in session scope while another tab works.
        screen
            .handle_action(CommandAction::OpenModelPicker)
            .unwrap();
        assert!(screen.tabs[0].chat.picker.is_some());
        assert_eq!(
            screen.tabs[0].chat.picker.as_ref().unwrap().view().title,
            " Models & Providers (this session) "
        );
        screen.tabs[0].chat.picker = None;

        screen.handle_action(CommandAction::ConfigHistory).unwrap();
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
        let tabs = open_from(&base, &["s1", "s2"]);
        let mut screen = Screen::new(base, tabs);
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
    fn a_plain_folder_only_blocks_plain_tabs_in_the_same_folder() {
        let case = fixture(vec![]);
        let mut base = case.base.clone();
        base.plain_folder = true;
        let launch_folder = base.launch_folder();
        let first = Tab::open_in(
            &base,
            launch_folder.clone(),
            SessionDir::create(&base.main_repo, "s1").unwrap(),
            false,
        )
        .unwrap();
        let elsewhere_tmp = tempfile::tempdir().unwrap();
        let elsewhere = onerig_core::worktree::canonical(elsewhere_tmp.path()).unwrap();
        let elsewhere_folder = Folder {
            repo: elsewhere.clone(),
            plain_folder: true,
            project: None,
        };
        let second = Tab::open_in(
            &base,
            elsewhere_folder,
            SessionDir::create(&elsewhere, "s2").unwrap(),
            false,
        )
        .unwrap();
        let third = Tab::open_in(
            &base,
            launch_folder,
            SessionDir::create(&base.main_repo, "s3").unwrap(),
            false,
        )
        .unwrap();
        let mut screen = Screen::new(base, vec![first, second, third]);
        screen.active = 0;
        screen.tabs[1].chat.main_busy = Some("run".into());

        assert!(
            !screen.folder_in_use(0),
            "a run in another folder must not block this one"
        );

        screen.tabs[1].chat.main_busy = None;
        screen.tabs[0].chat.waiting_plan = Some(proposal());
        screen.tabs[2].chat.main_busy = Some("run".into());

        screen.handle_action(CommandAction::Go).unwrap();

        assert!(screen.tabs[0].chat.waiting_plan.is_some());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("the folder is in use by tab 3's run")
        );
    }

    #[test]
    fn a_project_tab_label_names_its_project() {
        let case = fixture(vec![]);
        let elsewhere_tmp = tempfile::tempdir().unwrap();
        let elsewhere = onerig_core::worktree::canonical(elsewhere_tmp.path()).unwrap();
        let folder = Folder {
            repo: elsewhere.clone(),
            plain_folder: false,
            project: Some("other".into()),
        };
        let mut launch = open(&case, &["s1"]).remove(0);
        launch.custom_title = Some("work".into());
        let mut project = Tab::open_in(
            &case.base,
            folder,
            SessionDir::create(&elsewhere, "s2").unwrap(),
            false,
        )
        .unwrap();
        project.custom_title = Some("fix login".into());
        let screen = Screen::new(case.base.clone(), vec![launch, project]);

        assert_eq!(screen.tab_label(&screen.tabs[0]), "work");
        assert_eq!(screen.tab_label(&screen.tabs[1]), "other·fix login");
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
    fn scrolling_up_reaches_the_first_row_of_a_long_wrapped_chat() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        screen.tabs[0]
            .chat
            .push_lines((0..40).map(|i| format!("onerig  line {i} {}", "x".repeat(150))));
        screen.draw(&mut terminal);

        let chat = &screen.tabs[0].chat;
        assert!(
            chat.max_scroll > chat.lines.len(),
            "the wrapped rows outrun the line count: {} vs {}",
            chat.max_scroll,
            chat.lines.len()
        );

        for _ in 0..200 {
            screen
                .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::PageUp))))
                .unwrap();
        }

        let chat = &screen.tabs[0].chat;
        assert_eq!(chat.scroll_from_bottom, chat.max_scroll, "the top stops it");
        let rows = screen_rows(terminal.backend().buffer());
        assert!(
            rows.iter().any(|row| row.contains("onerig  v")),
            "the banner, the first row, is on screen: {rows:?}"
        );
    }

    #[test]
    fn ctrl_k_opens_the_palette_searches_and_runs_a_command() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        screen
            .apply_frame(&mut terminal, Some(Event::Key(ctrl('k'))))
            .unwrap();
        assert!(screen.palette.is_some(), "Ctrl-K opens the palette");
        let drawn = screen_rows(terminal.backend().buffer()).join("\n");
        assert!(drawn.contains("Commands"), "{drawn}");

        for ch in "lanes".chars() {
            screen
                .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Char(ch)))))
                .unwrap();
        }
        let drawn = screen_rows(terminal.backend().buffer()).join("\n");
        assert!(drawn.contains("/lanes"), "{drawn}");

        // A command with no argument runs as soon as it is chosen.
        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();
        assert!(screen.palette.is_none(), "the palette closes behind it");
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("lanes"), "{lines}");

        // Esc closes it without running anything.
        screen
            .apply_frame(&mut terminal, Some(Event::Key(ctrl('k'))))
            .unwrap();
        screen
            .apply_frame(&mut terminal, Some(Event::Key(key(KeyCode::Esc))))
            .unwrap();
        assert!(screen.palette.is_none());
    }

    #[test]
    fn a_scroll_prints_the_lines_and_comes_back_to_the_screen() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        screen
            .handle_action(CommandAction::Scroll {
                text: "onerig  line one\nonerig  line two\n".into(),
                lines: 2,
            })
            .unwrap();
        let pending = screen.scroll_pending.take().expect("the loop has work");
        screen.execute_scroll(&mut terminal, &mut NoScreenControl, pending);

        let said = screen.tabs[0].chat.lines.last().unwrap();
        assert!(
            said.contains("2 line(s) printed to the terminal's own screen"),
            "{said}"
        );
        // The screen came back: the tab bar is drawn again.
        assert!(
            screen_rows(terminal.backend().buffer())
                .first()
                .is_some_and(|row| row.contains("+ New"))
        );
    }

    #[test]
    fn a_timed_out_frame_turns_a_busy_spinner_and_an_idle_screen_stays_put() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();

        screen.tabs[0].chat.main_busy = Some("run".into());
        screen.last_anim = Instant::now() - ANIM_INTERVAL;
        assert!(screen.apply_frame(&mut terminal, None).unwrap());

        assert_eq!(screen.tabs[0].chat.spin, 1, "the spinner turned one frame");
        assert!(
            screen.tabs[0].chat.busy_since.is_some(),
            "the clock started"
        );
        let drawn = terminal.backend().buffer().clone();
        assert!(
            screen_rows(&drawn)
                .iter()
                .any(|row| row.contains("⠙ run is working")),
            "the turned spinner is on screen"
        );

        // Inside the interval nothing turns and no frame goes out.
        screen.last_anim = Instant::now();
        assert!(!screen.animate(&mut terminal));
        assert_eq!(screen.tabs[0].chat.spin, 1);

        // A finished action clears its clock, so the next one starts at zero.
        screen.tabs[0].chat.main_busy = None;
        screen.last_anim = Instant::now() - ANIM_INTERVAL;
        assert!(!screen.animate(&mut terminal));
        assert_eq!(screen.tabs[0].chat.spin, 0);
        assert!(screen.tabs[0].chat.busy_since.is_none());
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
            .draw(|frame| {
                let (view, _) = screen.view(60);
                render::render(&view, frame);
            })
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
            .run_loop(&mut terminal, |_| {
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
            .run_loop(&mut terminal, |_| {
                panic!("the loop polled after the quit flag")
            })
            .unwrap();

        assert!(row_text(terminal.backend().buffer(), 1).contains("onerig"));
    }

    #[test]
    fn tab_screen_commands_keep_the_screen_running() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;

        for action in [
            CommandAction::NewTab(None),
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

        assert!(!screen.handle_action(CommandAction::ConfigHistory).unwrap());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("busy: tab 2 works")
        );

        screen.tabs[1].chat.main_busy = None;
        let config = screen.base.config.clone();
        assert!(
            !screen
                .handle_action(CommandAction::SaveConfig(config, "unchanged".into()))
                .unwrap()
        );
    }

    #[test]
    fn session_model_overrides_save_persist_across_reopen_and_survive_global_saves() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[1].chat.main_busy = Some("run".into());

        // Saving session models on tab 1 works while tab 2 is busy, and does not touch tab 2 or config.toml.
        let mut override_cfg = screen.base.config.clone();
        override_cfg.lanes.insert(
            "custom".into(),
            onerig_core::config::Lane {
                harness: onerig_core::config::HarnessKind::Claude,
                bin: "claude".into(),
                provider: None,
                model: Some("haiku".into()),
                base_url: None,
                account: None,
                effort: Some(onerig_core::config::Effort::Low),
                ultracode: false,
                mode: onerig_core::config::Mode::Direct,
                quota_group: None,
                accept_vendor_terms_risk: false,
                script: None,
                command: Vec::new(),
                probe: None,
                quota_signs: Vec::new(),
                auth_signs: Vec::new(),
                idle_timeout: None,
                price: None,
                budget: None,
            },
        );
        override_cfg.roles.planner = vec!["custom".into()];

        screen
            .handle_action_on(
                0,
                CommandAction::SaveSessionConfig(override_cfg, "planner: claude haiku".into()),
            )
            .unwrap();

        assert_eq!(screen.tabs[0].config.roles.planner, ["custom"]);
        assert!(screen.tabs[0].chat.has_session_models);
        assert_eq!(screen.tabs[1].config.roles.planner, ["plan"]);
        assert_eq!(screen.base.config.roles.planner, ["plan"]);

        // Global SaveConfig updates tab 2 and base.config, while preserving tab 1's session override.
        screen.tabs[1].chat.main_busy = None;
        let mut global_cfg = screen.base.config.clone();
        global_cfg.run.max_attempts = 8;
        screen
            .handle_action_on(
                1,
                CommandAction::SaveConfig(global_cfg, "max_attempts=8".into()),
            )
            .unwrap();
        assert_eq!(screen.tabs[0].config.roles.planner, ["custom"]);
        assert_eq!(screen.tabs[0].config.run.max_attempts, 8);

        // Close and reopen s1 -> models.toml is restored (retry briefly if a parallel test child inherited the fd).
        let repo = screen.base.main_repo.clone();
        assert_eq!(screen.close_tab(0), CloseOutcome::Closed);
        let start = std::time::Instant::now();
        let reopened = loop {
            match screen.open_session("s1") {
                Ok(idx) => break idx,
                Err(err)
                    if err.contains("open in another onerig")
                        && start.elapsed() < Duration::from_secs(2) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("failed to reopen s1: {err}"),
            }
        };
        assert_eq!(screen.tabs[reopened].config.roles.planner, ["custom"]);
        assert!(screen.tabs[reopened].chat.has_session_models);

        // ResetSessionConfig clears models.toml and returns to base.config.
        screen
            .handle_action_on(reopened, CommandAction::ResetSessionConfig)
            .unwrap();
        assert_eq!(screen.tabs[reopened].config.roles.planner, ["plan"]);
        assert!(!screen.tabs[reopened].chat.has_session_models);
        assert_eq!(
            SessionDir::open(&repo, "s1")
                .unwrap()
                .read_models(true)
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_session_save_that_a_reopen_would_ignore_is_refused_and_writes_nothing() {
        let mut case = fixture(vec![]);
        crate::chat::test_support::command_chain_config(&mut case);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        let mut edited = screen.tabs[0].config.clone();
        edited.lanes.get_mut("wc").unwrap().model = Some("opus".into());
        screen
            .handle_action_on(
                0,
                CommandAction::SaveSessionConfig(edited, "worker: claude opus".into()),
            )
            .unwrap();

        assert_eq!(
            screen.tabs[0].config.lanes["wc"].model.as_deref(),
            Some("sonnet")
        );
        assert!(screen.tabs[0].session_models.is_none());
        assert!(!screen.tabs[0].chat.has_session_models);
        assert!(
            SessionDir::open(&case.base.main_repo, "s1")
                .unwrap()
                .read_models(true)
                .unwrap()
                .is_none()
        );
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("cannot save session models"), "{lines}");
        assert!(lines.contains("command lane"), "{lines}");
        assert!(!lines.contains("saved session models"), "{lines}");
    }

    #[test]
    fn a_failed_session_reset_keeps_the_override_and_records_nothing() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        let mut broken = screen.base.config.clone();
        for lane in broken
            .lanes
            .values_mut()
            .filter(|lane| lane.harness == onerig_core::config::HarnessKind::Fake)
        {
            lane.script = Some(std::path::PathBuf::from("/nonexistent/script.json"));
        }

        let mut broken_override = broken.clone();
        broken_override.roles.planner = vec!["w1".into()];
        assert!(!screen.tabs[0].apply_session_config(
            broken_override,
            "planner: w1",
            &screen.base.clone()
        ));
        assert_eq!(screen.tabs[0].config.roles.planner, ["plan"]);
        assert!(screen.tabs[0].session_models.is_none());
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("cannot rebuild lanes"), "{lines}");

        let mut override_cfg = screen.base.config.clone();
        override_cfg.roles.planner = vec!["w1".into()];
        assert!(screen.tabs[0].apply_session_config(
            override_cfg,
            "planner: w1",
            &screen.base.clone()
        ));
        assert_eq!(screen.tabs[0].config.roles.planner, ["w1"]);
        assert!(screen.tabs[0].session_models.is_some());

        assert!(!screen.tabs[0].reset_session_config(&broken));

        assert_eq!(screen.tabs[0].config.roles.planner, ["w1"]);
        assert!(screen.tabs[0].session_models.is_some());
        assert!(screen.tabs[0].chat.has_session_models);
        assert!(
            SessionDir::open(&case.base.main_repo, "s1")
                .unwrap()
                .read_models(true)
                .unwrap()
                .is_some()
        );
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("cannot reset session models"), "{lines}");
        assert!(!screen.tabs[0].transcript.iter().any(|record| matches!(
            &record.entry,
            TranscriptEntry::System { text } if text.contains("reset session models")
        )));

        // With lanes that build, the same reset goes through.
        let base = screen.base.config.clone();
        assert!(screen.tabs[0].reset_session_config(&base));
        assert_eq!(screen.tabs[0].config.roles.planner, ["plan"]);
        assert!(screen.tabs[0].session_models.is_none());
        assert!(screen.tabs[0].transcript.iter().any(|record| matches!(
            &record.entry,
            TranscriptEntry::System { text } if text.contains("reset session models")
        )));
    }

    #[test]
    fn a_session_save_or_reset_that_cannot_touch_models_toml_says_so() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        std::fs::create_dir(screen.tabs[0].session.path().join("models.toml")).unwrap();

        let mut override_cfg = screen.base.config.clone();
        override_cfg.roles.planner = vec!["w1".into()];
        assert!(!screen.tabs[0].apply_session_config(
            override_cfg,
            "planner: w1",
            &screen.base.clone()
        ));
        assert_eq!(screen.tabs[0].config.roles.planner, ["plan"]);
        assert!(screen.tabs[0].session_models.is_none());
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("cannot save session models"), "{lines}");
        assert!(!lines.contains("saved session models"), "{lines}");

        let base = screen.base.config.clone();
        assert!(!screen.tabs[0].reset_session_config(&base));
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("cannot clear session models"), "{lines}");
        assert!(!screen.tabs[0].transcript.iter().any(|record| matches!(
            &record.entry,
            TranscriptEntry::System { text } if text.contains("reset session models")
        )));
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
        assert!(!screen.request_update(0, false));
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
        assert!(!screen.request_update(0, false));
        assert_eq!(screen.exit, ChatExit::Quit);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("not installed with cargo install")
        );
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

        assert!(!screen.folder_in_use(screen.active));
    }

    #[test]
    fn a_new_tab_starts_with_an_empty_transcript() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        assert!(!screen.handle_action(CommandAction::NewTab(None)).unwrap());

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

    fn click(column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn wheel(up: bool) -> Event {
        Event::Mouse(MouseEvent {
            kind: if up {
                MouseEventKind::ScrollUp
            } else {
                MouseEventKind::ScrollDown
            },
            column: 0,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn target_column(screen: &Screen, target: TabTarget) -> u16 {
        screen
            .targets
            .iter()
            .find(|(_, found)| *found == target)
            .map(|(range, _)| range.start)
            .unwrap_or_else(|| panic!("{target:?} is not in the last draw's targets"))
    }

    #[test]
    fn a_click_switches_closes_and_opens_tabs_from_the_last_draw() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        screen.draw(&mut terminal);

        let column = target_column(&screen, TabTarget::Switch(0));
        screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();
        assert_eq!(screen.active, 0);

        screen.draw(&mut terminal);
        let column = target_column(&screen, TabTarget::New);
        screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();
        assert_eq!(screen.tabs.len(), 3);
        assert_eq!(screen.active, 2);

        screen.draw(&mut terminal);
        let column = target_column(&screen, TabTarget::Close(1));
        screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 1);
    }

    #[test]
    fn a_close_click_before_the_active_tab_keeps_the_same_session_active() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        screen.draw(&mut terminal);

        let column = target_column(&screen, TabTarget::Close(0));
        screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();

        assert_eq!(screen.tabs.len(), 1);
        assert_eq!(screen.active, 0);
        assert_eq!(screen.tabs[0].session_id(), "s2");
    }

    #[test]
    fn a_close_click_on_a_working_tab_says_to_switch_and_closes_nothing() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.tabs[0].chat.main_busy = Some("run".into());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        screen.draw(&mut terminal);
        let column = target_column(&screen, TabTarget::Close(0));

        let keep = screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();

        assert!(keep);
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.active, 1);
        let last = screen.tabs[1].chat.lines.last().unwrap();
        assert!(
            last.contains("busy: tab 1 works — switch to it and /stop it"),
            "line: {last}"
        );
        let screen_text = screen_rows(terminal.backend().buffer()).join("\n");
        assert!(
            screen_text.contains("busy: tab 1 works"),
            "screen: {screen_text}"
        );
    }

    #[test]
    fn a_click_says_whether_to_redraw_and_whether_to_quit() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        screen.draw(&mut terminal);
        assert_eq!(screen.on_click(0, 0), (false, false), "the leading gap");
        let column = target_column(&screen, TabTarget::Switch(0));
        assert_eq!(screen.on_click(column, 0), (true, false));

        screen.draw(&mut terminal);
        let column = target_column(&screen, TabTarget::New);
        assert_eq!(screen.on_click(column, 0), (true, false));

        screen.tabs[0].chat.main_busy = Some("run".into());
        screen.draw(&mut terminal);
        let tabs = screen.tabs.len();
        let column = target_column(&screen, TabTarget::Close(0));
        assert_eq!(screen.on_click(column, 0), (true, false));
        assert_eq!(screen.tabs.len(), tabs);

        screen.tabs[0].chat.main_busy = None;
        screen.last_mouse_close = None;
        screen.draw(&mut terminal);
        let last = screen.tabs.len() - 1;
        let column = target_column(&screen, TabTarget::Close(last));
        assert_eq!(screen.on_click(column, 0), (true, false));
        assert_eq!(screen.tabs.len(), tabs - 1);
    }

    #[test]
    fn a_second_close_click_right_after_a_close_is_ignored() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2", "s3"]));
        screen.active = 2;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        screen.draw(&mut terminal);

        let column = target_column(&screen, TabTarget::Close(1));
        screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();
        assert_eq!(screen.tabs.len(), 2);

        screen.draw(&mut terminal);
        let column = target_column(&screen, TabTarget::Close(0));
        screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();
        assert_eq!(screen.tabs.len(), 2, "a double click closed two tabs");

        screen.last_mouse_close = Some(Instant::now() - Duration::from_secs(1));
        let column = target_column(&screen, TabTarget::Close(0));
        screen
            .apply_frame(&mut terminal, Some(click(column, 0)))
            .unwrap();
        assert_eq!(screen.tabs.len(), 1);
    }

    #[test]
    fn a_click_off_the_bar_or_while_a_list_is_open_does_nothing_and_redraws_nothing() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        screen.draw(&mut terminal);
        let before = screen_rows(terminal.backend().buffer());

        let label = target_column(&screen, TabTarget::Switch(1));
        screen
            .apply_frame(&mut terminal, Some(click(label, 1)))
            .unwrap();
        assert_eq!(screen.active, 0, "a click on row 1 switched tabs");
        assert_eq!(screen_rows(terminal.backend().buffer()), before);

        screen
            .apply_frame(&mut terminal, Some(click(0, 0)))
            .unwrap();
        assert_eq!(screen.active, 0, "a click on the leading gap switched tabs");
        assert_eq!(screen_rows(terminal.backend().buffer()), before);

        screen.sessions = Some(SessionPicker::new(Vec::new()));
        screen
            .apply_frame(&mut terminal, Some(click(label, 0)))
            .unwrap();
        assert_eq!(screen.active, 0, "a click reached the bar under the list");
        assert_eq!(screen_rows(terminal.backend().buffer()), before);
    }

    #[test]
    fn the_wheel_scrolls_by_three_and_waits_while_a_modal_is_open() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs[0]
            .chat
            .push_lines((0..20).map(|i| format!("line {i}")));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        assert!(
            screen
                .apply_frame(&mut terminal, Some(wheel(true)))
                .unwrap()
        );
        assert_eq!(screen.tabs[0].chat.scroll_from_bottom, 3);

        screen.tabs[0].chat.open_picker(&screen.base.config);
        screen
            .apply_frame(&mut terminal, Some(wheel(true)))
            .unwrap();
        assert_eq!(screen.tabs[0].chat.scroll_from_bottom, 3);

        screen.tabs[0].chat.picker = None;
        screen.sessions = Some(SessionPicker::new(Vec::new()));
        screen
            .apply_frame(&mut terminal, Some(wheel(false)))
            .unwrap();
        assert_eq!(screen.tabs[0].chat.scroll_from_bottom, 3);
    }

    #[test]
    fn slash_mouse_while_a_tab_works_flips_the_screen_and_says_so() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs[0].chat.main_busy = Some("run".into());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        assert!(screen.mouse);
        type_mouse(&mut screen, &mut terminal);
        assert!(!screen.mouse);
        assert!(
            screen.tabs[0].chat.lines.last().unwrap().contains(
                "mouse off: the terminal selects text again; /mouse turns clicks back on"
            )
        );

        type_mouse(&mut screen, &mut terminal);
        assert!(screen.mouse);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("mouse on: clicks reach onerig; hold Shift to select text")
        );
    }

    fn type_mouse(screen: &mut Screen, terminal: &mut Terminal<TestBackend>) {
        for ch in "/mouse".chars() {
            screen
                .apply_frame(terminal, Some(Event::Key(key(KeyCode::Char(ch)))))
                .unwrap();
        }
        screen
            .apply_frame(terminal, Some(Event::Key(key(KeyCode::Enter))))
            .unwrap();
    }

    #[test]
    fn run_loop_passes_the_current_mouse_state_to_its_source() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut events: std::collections::VecDeque<Option<Event>> = "/mouse"
            .chars()
            .map(|ch| Some(Event::Key(key(KeyCode::Char(ch)))))
            .chain([
                Some(Event::Key(key(KeyCode::Enter))),
                Some(Event::Key(ctrl('d'))),
            ])
            .collect();
        let seen = std::cell::RefCell::new(Vec::new());

        screen
            .run_loop(&mut terminal, |wanted| {
                seen.borrow_mut().push(wanted);
                Ok(events.pop_front().flatten())
            })
            .unwrap();

        let seen = seen.into_inner();
        assert_eq!(
            seen.first(),
            Some(&true),
            "the first poll saw the mouse off"
        );
        assert_eq!(
            seen.last(),
            Some(&false),
            "the flip did not reach the source: {seen:?}"
        );
    }

    fn profile() -> onerig_core::config::Profile {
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

    #[test]
    fn a_profile_switch_reloads_every_tab_and_keeps_a_revision() {
        let mut case = fixture(vec![]);
        case.base.config.profiles.insert("cheap".into(), profile());
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        let path = screen.tabs[0].config_path.clone();
        let data = screen.tabs[0].data_home.clone();

        assert!(
            !screen
                .handle_action_on(0, CommandAction::ProfileApply("cheap".into()))
                .unwrap()
        );

        assert_eq!(screen.tabs[0].config.roles, profile().roles);
        assert_eq!(screen.tabs[1].config.roles, profile().roles);
        assert_eq!(screen.base.config.roles, profile().roles);
        let revisions = onerig_core::config_history::list(&data, &path).unwrap();
        assert_eq!(revisions[0].summary, "profile cheap");
    }

    #[test]
    fn saving_a_profile_from_the_screen_reaches_every_tab() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        let roles = screen.tabs[0].config.roles.clone();

        assert!(
            !screen
                .handle_action_on(0, CommandAction::ProfileSave("best".into()))
                .unwrap()
        );

        for tab in &screen.tabs {
            assert_eq!(tab.config.profiles["best"].roles, roles);
        }
        assert_eq!(screen.base.config.profiles["best"].roles, roles);
    }

    #[test]
    fn an_open_picker_in_another_tab_closes_on_a_reload() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen
            .handle_action_on(1, CommandAction::OpenModelPicker)
            .unwrap();
        assert!(screen.tabs[1].chat.picker.is_some());
        let mut updated = screen.base.config.clone();
        updated.run.max_attempts = 7;

        assert!(
            !screen
                .handle_action_on(
                    0,
                    CommandAction::SaveConfig(updated, "max_attempts=7".into())
                )
                .unwrap()
        );

        assert!(screen.tabs[1].chat.picker.is_none());
        assert!(
            screen.tabs[1].chat.lines.iter().any(|line| line
                .contains("the configuration changed in another tab")
                && line.contains("/model picker was closed")),
            "{:?}",
            screen.tabs[1].chat.lines
        );
    }

    #[test]
    fn a_mode_switch_saves_the_config_and_is_refused_while_a_tab_works() {
        let mut case = fixture(vec![]);
        case.base.config.run.mode = onerig_core::config::WorkMode::Lead;
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        let path = screen.tabs[0].config_path.clone();
        let data = screen.tabs[0].data_home.clone();

        assert!(
            !screen
                .handle_action_on(
                    0,
                    CommandAction::Mode(Some(onerig_core::config::WorkMode::Pipeline))
                )
                .unwrap()
        );

        assert_eq!(
            screen.base.config.run.mode,
            onerig_core::config::WorkMode::Pipeline
        );
        assert!(
            screen
                .tabs
                .iter()
                .all(|tab| tab.config.run.mode == onerig_core::config::WorkMode::Pipeline)
        );
        let revisions = onerig_core::config_history::list(&data, &path).unwrap();
        assert_eq!(revisions[0].summary, "mode pipeline");

        screen.tabs[1].chat.main_busy = Some("run".into());
        assert!(
            !screen
                .handle_action_on(
                    0,
                    CommandAction::Mode(Some(onerig_core::config::WorkMode::Lead))
                )
                .unwrap()
        );
        assert_eq!(
            screen.base.config.run.mode,
            onerig_core::config::WorkMode::Pipeline
        );
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("busy: tab 2 works"),
            "{:?}",
            screen.tabs[0].chat.lines
        );

        // A bare `/mode` only reports and is never refused.
        assert!(
            !screen
                .handle_action_on(0, CommandAction::Mode(None))
                .unwrap()
        );
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("switch with /mode lead or /mode pipeline"),
            "{:?}",
            screen.tabs[0].chat.lines
        );
    }

    #[test]
    fn a_yolo_switch_saves_the_config_and_is_refused_while_a_tab_works() {
        let mut case = fixture(vec![]);
        case.base.config.lead.yolo = true;
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        let path = screen.tabs[0].config_path.clone();
        let data = screen.tabs[0].data_home.clone();

        assert!(
            !screen
                .handle_action_on(0, CommandAction::Yolo(Some(false)))
                .unwrap()
        );

        assert!(!screen.base.config.lead.yolo);
        assert!(screen.tabs.iter().all(|tab| !tab.config.lead.yolo));
        let revisions = onerig_core::config_history::list(&data, &path).unwrap();
        assert_eq!(revisions[0].summary, "yolo off");

        screen.tabs[1].chat.main_busy = Some("run".into());
        assert!(
            !screen
                .handle_action_on(0, CommandAction::Yolo(Some(true)))
                .unwrap()
        );
        assert!(!screen.base.config.lead.yolo);
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("busy: tab 2 works"),
            "{:?}",
            screen.tabs[0].chat.lines
        );

        // A bare `/yolo` only reports and is never refused.
        assert!(
            !screen
                .handle_action_on(0, CommandAction::Yolo(None))
                .unwrap()
        );
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .join("\n")
                .contains("switch with /yolo on or /yolo off"),
            "{:?}",
            screen.tabs[0].chat.lines
        );
    }

    #[test]
    fn a_config_command_is_refused_while_another_tab_works() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        let before = std::fs::read(&screen.tabs[0].config_path).unwrap();
        screen.tabs[1].chat.main_busy = Some("run".into());

        assert!(
            !screen
                .handle_action_on(0, CommandAction::ConfigUndo)
                .unwrap()
        );

        assert_eq!(std::fs::read(&screen.tabs[0].config_path).unwrap(), before);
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
    fn raw_is_refused_while_a_tab_works_and_on_lanes_without_a_screen() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[1].chat.main_busy = Some("run".into());

        screen
            .handle_action(CommandAction::Raw {
                lane: None,
                copass: false,
            })
            .unwrap();

        assert!(screen.raw_pending.is_none());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("busy: tab 2 works")
        );

        screen.tabs[1].chat.main_busy = None;
        let quit = screen
            .handle_action(CommandAction::Raw {
                lane: None,
                copass: false,
            })
            .unwrap();

        assert!(!quit);
        assert!(screen.raw_pending.is_none());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("no interactive screen")
        );

        let lane = screen.tabs[0].config.lanes.get_mut("w1").unwrap();
        lane.harness = onerig_core::config::HarnessKind::Command;
        lane.command = vec!["/bin/true".into()];
        screen
            .handle_action(CommandAction::Raw {
                lane: None,
                copass: false,
            })
            .unwrap();
        assert!(screen.raw_pending.is_none());
    }

    #[test]
    fn memory_shows_the_file_and_add_appends_a_note() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen.handle_action(CommandAction::Memory).unwrap();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("not created yet"), "{lines}");

        screen
            .handle_action(CommandAction::MemoryAdd {
                kind: onerig_core::memory::EntryKind::Note,
                text: "remember this".into(),
            })
            .unwrap();
        let path = onerig_core::memory::path(&case.base.main_repo);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("remember this"), "{text}");

        screen.handle_action(CommandAction::Memory).unwrap();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains(&format!(
            "memory: {} ({} bytes)",
            path.display(),
            text.len()
        )));
        assert!(lines.contains("last entry:"));
        assert!(lines.contains("remember this"));
    }

    #[test]
    fn a_lesson_is_appended_and_counted_by_the_memory_command() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen
            .handle_action(CommandAction::MemoryAdd {
                kind: onerig_core::memory::EntryKind::Lesson,
                text: "run cargo fmt".into(),
            })
            .unwrap();
        let path = onerig_core::memory::path(&case.base.main_repo);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.lines()
                .any(|line| line.starts_with("## ") && line.trim_end().ends_with(" · lesson")),
            "{text}"
        );
        assert!(text.contains("run cargo fmt"), "{text}");

        screen.handle_action(CommandAction::Memory).unwrap();
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("1 lesson goes to workers ("), "{lines}");
    }

    #[test]
    fn memory_commands_are_refused_while_another_tab_works() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        screen.active = 0;
        screen.tabs[1].chat.main_busy = Some("run".into());
        let path = onerig_core::memory::path(&case.base.main_repo);

        screen.handle_action(CommandAction::Memory).unwrap();
        screen
            .handle_action(CommandAction::MemoryAdd {
                kind: onerig_core::memory::EntryKind::Lesson,
                text: "not now".into(),
            })
            .unwrap();
        screen.handle_action(CommandAction::MemoryEdit).unwrap();

        assert!(screen.memory_edit_pending.is_none());
        assert!(!path.exists());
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
    fn config_history_and_undo_answer_through_the_screen() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        assert!(!screen.handle_action(CommandAction::ConfigHistory).unwrap());
        let line = screen.tabs[0].chat.lines.last().unwrap();
        assert_eq!(line, "onerig  no configuration revisions");

        assert!(!screen.handle_action(CommandAction::ConfigUndo).unwrap());
        let line = screen.tabs[0].chat.lines.last().unwrap();
        assert_eq!(line, "onerig  nothing to undo");

        assert!(!screen.handle_action(CommandAction::ConfigUndoYes).unwrap());
        let line = screen.tabs[0].chat.lines.last().unwrap();
        assert_eq!(
            line,
            "onerig  no configuration revision is waiting for approval"
        );
    }

    #[test]
    fn memory_edit_without_an_editor_says_which_variables_to_set() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        screen.request_memory_edit_with(0, None);

        assert!(screen.memory_edit_pending.is_none());
        let line = screen.tabs[0].chat.lines.last().unwrap();
        assert!(line.contains("VISUAL"), "{line}");
        assert!(line.contains("EDITOR"), "{line}");
    }

    #[cfg(unix)]
    fn memory_editor_script(dir: &Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("memory-editor.sh");
        std::fs::write(
            &path,
            "#!/bin/sh\nprintf '## 2026-01-01 10:00 · note\\nedited by the script\\n' >> \"$1\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn memory_edit_suspends_runs_the_editor_and_says_the_text_applies_next() {
        let case = fixture(vec![]);
        let script = memory_editor_script(case._tmp.path());
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let mut control = TestControl::new();

        screen.request_memory_edit_with(0, Some(vec![script.display().to_string()]));
        let pending = screen.memory_edit_pending.take().expect("a pending edit");
        assert_eq!(
            screen.tabs[0].chat.main_busy.as_deref(),
            Some("memory edit")
        );

        screen.execute_memory_edit(&mut terminal, &mut control, pending);

        assert_eq!(control.events, ["suspend", "resume"]);
        let text =
            std::fs::read_to_string(onerig_core::memory::path(&case.base.main_repo)).unwrap();
        assert!(text.contains("edited by the script"), "{text}");
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(
            lines.contains("the text applies from the next planner turn"),
            "{lines}"
        );
        assert!(screen.tabs[0].chat.main_busy.is_none());
    }

    #[cfg(unix)]
    struct TestControl {
        events: Vec<&'static str>,
    }

    #[cfg(unix)]
    impl TestControl {
        fn new() -> TestControl {
            TestControl { events: Vec::new() }
        }
    }

    #[cfg(unix)]
    impl ScreenControl for TestControl {
        fn set_mouse(&mut self, _on: bool) {}

        fn suspend(&mut self) {
            self.events.push("suspend");
        }

        fn resume(&mut self) {
            self.events.push("resume");
        }
    }

    #[cfg(unix)]
    fn harness_script(dir: &Path, log: &Path, exit: i32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("raw-harness.sh");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit {exit}\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    fn claude_lane(base: &mut TabBase, script: &Path) {
        let lane = base.config.lanes.get_mut("w1").unwrap();
        lane.harness = onerig_core::config::HarnessKind::Claude;
        lane.bin = script.display().to_string();
        lane.model = Some("m".into());
        lane.mode = onerig_core::config::Mode::Direct;
    }

    #[cfg(unix)]
    #[test]
    fn raw_suspends_runs_the_lane_and_comes_back_with_a_transcript_line() {
        let case = fixture(vec![]);
        let args = case.base.data_home.join("args.txt");
        std::fs::create_dir_all(&case.base.data_home).unwrap();
        let script = harness_script(case._tmp.path(), &args, 7);
        let mut base = case.base.clone();
        claude_lane(&mut base, &script);
        let session = SessionDir::create(&base.main_repo, "raw1").unwrap();
        let mut screen = Screen::new(base.clone(), vec![Tab::new(&base, session, false).unwrap()]);
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let mut control = TestControl::new();

        screen
            .handle_action(CommandAction::Raw {
                lane: None,
                copass: false,
            })
            .unwrap();
        let pending = screen.raw_pending.take().expect("a raw plan");
        screen.execute_raw(&mut terminal, &mut control, pending);

        assert_eq!(control.events, ["suspend", "resume"]);
        let args = std::fs::read_to_string(&args).unwrap();
        assert!(args.contains("onerig session raw1"), "{args}");
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("back from w1 (claude), exit 7"), "{lines}");
        assert!(
            screen.tabs[0].transcript.iter().any(
                |record| matches!(&record.entry, TranscriptEntry::System { text }
                    if text == "raw w1 (claude), exit 7")
            ),
            "{:?}",
            screen.tabs[0].transcript
        );
        assert!(screen.tabs[0].chat.main_busy.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn raw_resumes_a_kept_session_and_clears_it_afterwards() {
        use onerig_core::store::{Phase, RunDir, TaskSession};

        let case = fixture(vec![]);
        let args = case.base.data_home.join("args.txt");
        std::fs::create_dir_all(&case.base.data_home).unwrap();
        let script = harness_script(case._tmp.path(), &args, 0);
        let mut base = case.base.clone();
        claude_lane(&mut base, &script);
        onerig_core::worktree::Git::new()
            .ensure_excluded(&base.main_repo)
            .unwrap();
        let run_id = "20261202-101010-abcd";
        let dir = RunDir::create(&base.main_repo, run_id).unwrap();
        let mut state = raw::state_for_tests(&base.main_repo);
        state.run_id = run_id.into();
        state.phase = Phase::Paused;
        state.lane = Some("w1".into());
        state.task_index = Some(1);
        state.task_base = None;
        state.attempt = Some(1);
        state.session = Some(TaskSession {
            lane: "w1".into(),
            id: "sess-1".into(),
            account: None,
            usage: Default::default(),
        });
        dir.write_state(&state).unwrap();
        dir.write_plan(&onerig_core::plan::Plan {
            branch: None,
            tasks: vec![onerig_core::plan::Task {
                id: "t1".into(),
                title: "Do it".into(),
                instructions: "Do it.".into(),
                acceptance: vec!["Done".into()],
                lane: None,
                from_owner: false,
            }],
        })
        .unwrap();
        let session = SessionDir::create(&base.main_repo, "raw2").unwrap();
        let mut tab = Tab::new(&base, session, false).unwrap();
        tab.append_record(TranscriptEntry::Run {
            run: run_id.into(),
            from_owner: false,
            lead: false,
        });
        let mut screen = Screen::new(base.clone(), vec![tab]);
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let mut control = TestControl::new();

        screen
            .handle_action(CommandAction::Raw {
                lane: None,
                copass: false,
            })
            .unwrap();
        assert_eq!(
            screen.tabs[0].chat.main_busy.as_deref(),
            Some("raw w1 in progress")
        );
        let pending = screen.raw_pending.take().unwrap_or_else(|| {
            panic!("no raw plan: {:?}", screen.tabs[0].chat.lines);
        });
        screen.execute_raw(&mut terminal, &mut control, pending);

        let passed = std::fs::read_to_string(&args).unwrap();
        assert!(passed.contains("--resume"), "{passed}");
        assert!(passed.contains("sess-1"), "{passed}");
        let after = dir.read_state().unwrap();
        assert!(after.session.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn raw_copass_runs_with_the_worker_session_and_leaves_the_kept_one_alone() {
        use crate::raw::{PATH_LOCK, PathGuard};
        use onerig_core::plan::{Plan, Task};
        use onerig_core::store::{Phase, RunDir, TaskSession, WorkerSession};
        use std::os::unix::fs::PermissionsExt;

        let _lock = PATH_LOCK.lock().unwrap();
        let case = fixture(vec![]);
        let bin = tempfile::tempdir().unwrap();
        let args = bin.path().join("copass-args.txt");
        let copass = bin.path().join("copass");
        std::fs::write(
            &copass,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 1\n",
                args.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&copass, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _path = PathGuard::prepend(&[bin.path()]);
        let marker = case.base.data_home.join("lane-ran.txt");
        std::fs::create_dir_all(&case.base.data_home).unwrap();
        let script = harness_script(case._tmp.path(), &marker, 0);
        let mut base = case.base.clone();
        claude_lane(&mut base, &script);
        onerig_core::worktree::Git::new()
            .ensure_excluded(&base.main_repo)
            .unwrap();
        let run_id = "20261202-101010-abcd";
        let dir = RunDir::create(&base.main_repo, run_id).unwrap();
        let mut state = raw::state_for_tests(&base.main_repo);
        state.run_id = run_id.into();
        state.phase = Phase::Paused;
        state.lane = Some("w1".into());
        state.task_index = Some(1);
        state.attempt = Some(1);
        state.session = Some(TaskSession {
            lane: "w1".into(),
            id: "kept-1".into(),
            account: None,
            usage: Default::default(),
        });
        state.last_worker_session = Some(WorkerSession {
            lane: "w1".into(),
            account: None,
            id: "ses-1".into(),
        });
        dir.write_state(&state).unwrap();
        dir.write_plan(&Plan {
            branch: None,
            tasks: vec![Task {
                id: "t1".into(),
                title: "Do it".into(),
                instructions: "Do it.".into(),
                acceptance: vec!["Done".into()],
                lane: None,
                from_owner: false,
            }],
        })
        .unwrap();
        let session = SessionDir::create(&base.main_repo, "raw-copass").unwrap();
        let mut tab = Tab::new(&base, session, false).unwrap();
        tab.append_record(TranscriptEntry::Run {
            run: run_id.into(),
            from_owner: false,
            lead: false,
        });
        let mut screen = Screen::new(base.clone(), vec![tab]);
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let mut control = TestControl::new();

        screen
            .handle_action(CommandAction::Raw {
                lane: None,
                copass: true,
            })
            .unwrap();
        let pending = screen.raw_pending.take().unwrap_or_else(|| {
            panic!("no raw plan: {:?}", screen.tabs[0].chat.lines);
        });
        assert!(
            pending
                .run
                .plan
                .note
                .as_deref()
                .unwrap()
                .contains("model m")
        );
        screen.execute_raw(&mut terminal, &mut control, pending);

        let passed = std::fs::read_to_string(&args).unwrap();
        if !passed.contains("--session") {
            panic!("the recorded copass arguments were: {passed}");
        }
        assert!(passed.contains("ses-1"), "{passed}");
        assert!(passed.contains("--to\nclaude-code"), "{passed}");
        let lines = screen.tabs[0].chat.lines.join("\n");
        assert!(lines.contains("back from w1 via copass, exit 1"), "{lines}");
        assert!(
            screen.tabs[0].transcript.iter().any(
                |record| matches!(&record.entry, TranscriptEntry::System { text }
                    if text == "raw w1 via copass, exit 1")
            ),
            "{:?}",
            screen.tabs[0].transcript
        );
        // copass revives the worker's own session, so the kept one stays.
        let after = dir.read_state().unwrap();
        assert_eq!(
            after.session.as_ref().map(|session| session.id.as_str()),
            Some("kept-1")
        );
        assert!(!marker.exists(), "the lane's own program did not run");
    }

    #[test]
    fn title_command_shows_persists_validates_and_works_while_busy() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs[0].chat.main_busy = Some("run".into());

        assert!(!screen.handle_action(CommandAction::Title(None)).unwrap());
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("untitled — /title <name> to set one")
        );

        assert!(
            !screen
                .handle_action(CommandAction::Title(Some("\x00\u{200B}".into())))
                .unwrap()
        );
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("title cannot be empty")
        );

        let too_long = "x".repeat(onerig_core::session::MAX_TITLE_CHARS + 1);
        assert!(
            !screen
                .handle_action(CommandAction::Title(Some(too_long)))
                .unwrap()
        );
        assert!(
            screen.tabs[0]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("title is too long")
        );

        assert!(
            !screen
                .handle_action(CommandAction::Title(Some("  auth   fixes ".into())))
                .unwrap()
        );
        assert_eq!(screen.tabs[0].title(), "auth fixes");
        assert_eq!(
            screen.tabs[0].chat.lines.last().unwrap(),
            "onerig  title: auth fixes"
        );

        assert!(!screen.handle_action(CommandAction::Title(None)).unwrap());
        assert_eq!(
            screen.tabs[0].chat.lines.last().unwrap(),
            "onerig  session s1: auth fixes"
        );

        assert_eq!(
            screen.tabs[0].session.read_title().unwrap(),
            Some("auth fixes".to_string())
        );

        let s2 = SessionDir::create(&case.base.main_repo, "s2").unwrap();
        s2.write_title("reopened title").unwrap();
        let reopened = Tab::new(&case.base, s2, true).unwrap();
        assert_eq!(reopened.title(), "reopened title");
    }

    #[test]
    fn new_tab_with_title_opens_titled_session_and_rejects_invalid_title_without_opening() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));

        assert!(
            !screen
                .handle_action(CommandAction::NewTab(Some("my feature".into())))
                .unwrap()
        );
        assert_eq!(screen.tabs.len(), 2);
        assert_eq!(screen.tabs[1].title(), "my feature");
        assert_eq!(
            screen.tabs[1].session.read_title().unwrap(),
            Some("my feature".to_string())
        );

        assert!(
            !screen
                .handle_action(CommandAction::NewTab(Some("\x00".into())))
                .unwrap()
        );
        assert_eq!(screen.tabs.len(), 2);
        assert!(
            screen.tabs[1]
                .chat
                .lines
                .last()
                .unwrap()
                .contains("title cannot be empty")
        );
    }

    #[test]
    fn a_codex_list_fetched_in_one_tab_reaches_every_tab() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        let models = vec![("gpt-5.5".to_string(), "GPT-5.5".to_string())];
        let efforts = ModelEfforts::from([(
            "gpt-5.5".to_string(),
            onerig_core::catalog::ModelEffort {
                levels: vec![onerig_core::config::Effort::Low],
                default: Some(onerig_core::config::Effort::Low),
            },
        )]);
        screen.tabs[0]
            .chat
            .models
            .insert(ProviderId::CodexOpenai, models.clone());
        screen.tabs[0].chat.efforts = efforts.clone();
        // An empty list is not shared and does not count as fetched.
        screen.tabs[0]
            .chat
            .models
            .insert(ProviderId::CodexDeepseek, Vec::new());

        screen.drain_all();

        assert_eq!(screen.models.get(&ProviderId::CodexOpenai), Some(&models));
        assert_eq!(screen.efforts, efforts);
        assert_eq!(
            screen.tabs[1].chat.models.get(&ProviderId::CodexOpenai),
            Some(&models)
        );
        assert_eq!(screen.tabs[1].chat.efforts, efforts);
        for tab in &screen.tabs {
            assert!(tab.model_fetches.contains(&ProviderId::CodexOpenai));
        }
        assert!(screen.provider_fetched(ProviderId::CodexOpenai));
        assert!(!screen.provider_fetched(ProviderId::CodexDeepseek));
    }

    #[test]
    fn a_screen_list_counts_as_fetched_only_when_not_empty() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        for provider in [ProviderId::CodexOpenai, ProviderId::CodexDeepseek] {
            for tab in &screen.tabs {
                assert!(!tab.model_fetches.contains(&provider), "{provider:?}");
            }
        }

        screen.models.insert(
            ProviderId::CodexOpenai,
            vec![("gpt-5.5".into(), "GPT-5.5".into())],
        );
        screen.models.insert(ProviderId::CodexDeepseek, Vec::new());

        assert!(screen.provider_fetched(ProviderId::CodexOpenai));
        assert!(!screen.provider_fetched(ProviderId::CodexDeepseek));

        screen.tabs[0]
            .model_fetches
            .insert(ProviderId::CodexDeepseek);
        assert!(screen.provider_fetched(ProviderId::CodexDeepseek));
    }

    #[test]
    fn a_new_tab_gets_the_lists_the_screen_already_has() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let models = vec![("gpt-5.5".to_string(), "GPT-5.5".to_string())];
        let efforts = ModelEfforts::from([(
            "gpt-5.5".to_string(),
            onerig_core::catalog::ModelEffort {
                levels: vec![onerig_core::config::Effort::Low],
                default: Some(onerig_core::config::Effort::Low),
            },
        )]);
        screen
            .models
            .insert(ProviderId::CodexOpenai, models.clone());
        screen.efforts.clone_from(&efforts);
        screen.models.insert(ProviderId::OpenCode, Vec::new());

        assert!(!screen.handle_action(CommandAction::NewTab(None)).unwrap());

        assert_eq!(screen.tabs.len(), 2);
        let tab = screen.tabs.last().unwrap();
        assert_eq!(tab.chat.models.get(&ProviderId::CodexOpenai), Some(&models));
        assert_eq!(tab.chat.efforts, efforts);
        assert!(tab.model_fetches.contains(&ProviderId::CodexOpenai));
        assert!(!tab.model_fetches.contains(&ProviderId::OpenCode));
    }

    #[test]
    fn a_mouse_drag_over_the_conversation_selects_its_text_bit_by_bit() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs[0]
            .chat
            .push_lines(["onerig  hello selection".to_string()]);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        screen.draw(&mut terminal);
        let area = screen.conv_area;
        let rows = render::conversation_text_rows(&screen.tabs[0].chat, usize::from(area.width));
        let (index, line) = rows
            .iter()
            .enumerate()
            .find_map(|(index, row)| {
                row.contains("hello selection")
                    .then(|| (index, row.clone()))
            })
            .expect("the line is laid out");
        let row = area.top() + u16::try_from(index - screen.conv_start).expect("on screen");
        let column_of = |needle: &str| {
            let byte = line.find(needle).unwrap();
            u16::try_from(line[..byte].chars().count()).unwrap() + area.left()
        };

        assert_eq!(
            screen.on_mouse_down(column_of("hello"), row),
            (false, false),
            "the press starts a selection and needs no redraw yet"
        );
        assert_eq!(
            screen.on_mouse_drag(column_of("selection") + 8, row),
            (true, false),
            "the drag extends and repaints the selection"
        );
        assert_eq!(
            screen.finish_selection().as_deref(),
            Some("hello selection"),
            "the release's text is exactly what was dragged over"
        );
        assert!(screen.tabs[0].chat.text_selection.is_none());
    }

    #[test]
    fn a_pasted_line_lands_whole_and_a_pasted_image_path_attaches_the_file() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        screen
            .apply_frame(&mut terminal, Some(Event::Paste("first\r\nsecond".into())))
            .unwrap();

        assert_eq!(screen.tabs[0].chat.input, "first\nsecond");

        let source = tempfile::tempdir().unwrap();
        let png = source.path().join("shot.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nfake").unwrap();
        screen
            .apply_frame(&mut terminal, Some(Event::Paste(png.display().to_string())))
            .unwrap();

        let tab = &screen.tabs[0];
        assert!(
            tab.chat.input.contains("[image 1]"),
            "input: {}",
            tab.chat.input
        );
        let (label, saved) = tab.chat.attachments.first().expect("the image is attached");
        assert_eq!(label, "[image 1]");
        assert!(
            saved.starts_with(tab.main_repo.join(".onerig").join("attachments")),
            "the copy lives under the repo's .onerig: {}",
            saved.display()
        );
        assert_eq!(std::fs::read(saved).unwrap(), b"\x89PNG\r\n\x1a\nfake");
        assert!(
            tab.chat
                .lines
                .iter()
                .any(|line| line.contains("attached [image 1]")),
            "{:?}",
            tab.chat.lines
        );
    }

    #[test]
    fn ctrl_v_alt_v_and_cmd_v_are_the_paste_key() {
        let key = |code, mods| KeyEvent::new(code, mods);
        assert!(is_paste_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL)));
        assert!(is_paste_key(key(KeyCode::Char('v'), KeyModifiers::ALT)));
        assert!(is_paste_key(key(KeyCode::Char('v'), KeyModifiers::SUPER)));
        assert!(!is_paste_key(key(KeyCode::Char('v'), KeyModifiers::NONE)));
        assert!(!is_paste_key(key(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )));
    }

    #[test]
    fn a_press_that_never_drags_copies_nothing_and_a_selection_spans_rows() {
        let rows = vec!["ab c".to_string(), "d e".to_string(), "fg".to_string()];

        // From row 0's `b` to row 1's `e`: the rest of the first row, then
        // row 1 up to `e`, trailing blanks dropped.
        assert_eq!(selection_text(&rows, (1, 0), (2, 1)), "b c\nd e");
        // Reversed (bottom-right to top-left) gives the same text.
        assert_eq!(selection_text(&rows, (2, 1), (1, 0)), "b c\nd e");
        // A full three-row drag keeps the middle row whole.
        assert_eq!(selection_text(&rows, (0, 0), (1, 2)), "ab c\nd e\nfg");

        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs[0]
            .chat
            .push_lines(["onerig  hello selection".to_string()]);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        screen.draw(&mut terminal);
        let area = screen.conv_area;
        screen.on_mouse_down(area.left() + 2, area.top());
        assert_eq!(
            screen.finish_selection(),
            None,
            "an unmoved press selects nothing"
        );
        assert!(screen.tabs[0].chat.text_selection.is_none());
    }

    /// Every cell drawn reversed on the screen, row by row.
    fn reversed_cells(buffer: &ratatui::buffer::Buffer) -> Vec<(u16, u16)> {
        let mut cells = Vec::new();
        for y in buffer.area.top()..buffer.area.bottom() {
            for x in buffer.area.left()..buffer.area.right() {
                if buffer[(x, y)]
                    .modifier
                    .contains(ratatui::style::Modifier::REVERSED)
                {
                    cells.push((x, y));
                }
            }
        }
        cells
    }

    #[test]
    fn scrolling_the_conversation_mid_drag_keeps_the_selection_on_its_text() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        let mut lines: Vec<String> = (0..40).map(|index| format!("filler {index:02}")).collect();
        lines.push("onerig  hello selection".to_string());
        lines.extend((0..8).map(|index| format!("after {index}")));
        screen.tabs[0].chat.push_lines(lines);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        screen.draw(&mut terminal);
        let area = screen.conv_area;
        let rows = render::conversation_text_rows(&screen.tabs[0].chat, usize::from(area.width));
        let (index, line) = rows
            .iter()
            .enumerate()
            .find_map(|(index, row)| {
                row.contains("hello selection")
                    .then(|| (index, row.clone()))
            })
            .expect("the line is laid out");
        let row = area.top() + u16::try_from(index - screen.conv_start).expect("on screen");
        let column_of = |needle: &str| {
            let byte = line.find(needle).unwrap();
            u16::try_from(line[..byte].chars().count()).unwrap() + area.left()
        };
        screen.on_mouse_down(column_of("hello"), row);
        screen.on_mouse_drag(column_of("selection") + 8, row);
        screen.draw(&mut terminal);
        let before = reversed_cells(terminal.backend().buffer());
        assert_eq!(before.len(), "hello selection".chars().count());

        screen.tabs[0].chat.scroll_from_bottom = 5;
        screen.draw(&mut terminal);
        let buffer = terminal.backend().buffer().clone();
        let after = reversed_cells(&buffer);
        assert_eq!(after.len(), before.len(), "the highlight did not change");
        for (_, y) in &after {
            let text: String = (buffer.area.left()..buffer.area.right())
                .map(|x| buffer[(x, *y)].symbol())
                .collect();
            assert!(
                text.contains("hello selection"),
                "row {y} still holds the selected words: {text:?}"
            );
        }
        assert_ne!(after, before, "the text moved on screen");
        assert_eq!(
            screen.finish_selection().as_deref(),
            Some("hello selection"),
            "scrolling does not change what is copied"
        );
    }

    #[test]
    fn a_drag_past_the_bottom_edge_scrolls_the_conversation_and_grows_the_selection() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1"]));
        screen.tabs[0]
            .chat
            .push_lines((0..80).map(|index| format!("line {index:02}")));
        screen.tabs[0].chat.scroll_from_bottom = 20;
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        screen.draw(&mut terminal);
        let area = screen.conv_area;
        let rows = render::conversation_text_rows(&screen.tabs[0].chat, usize::from(area.width));
        let anchor = screen.conv_start + 2;
        let anchor_row = area.top() + 2;
        assert!(rows[anchor].contains("line "), "{:?}", rows[anchor]);

        screen.on_mouse_down(area.left(), anchor_row);
        screen.on_mouse_drag(area.left() + 3, area.bottom() + 2);
        for _ in 0..5 {
            screen.apply_frame(&mut terminal, None).unwrap();
        }
        assert_eq!(
            screen.tabs[0].chat.scroll_from_bottom, 15,
            "five ticks scrolled the view down five rows"
        );
        let bottom = (screen.conv_start + usize::from(area.height) - 1).min(screen.conv_len - 1);
        let text = screen.finish_selection().expect("a selection");
        let picked: Vec<&str> = text.lines().collect();
        let expected: Vec<String> = (anchor..=bottom)
            .map(|row| rows[row].trim_end().to_string())
            .collect();
        assert_eq!(
            picked,
            expected.iter().map(String::as_str).collect::<Vec<&str>>()
        );
        assert!(
            picked.len() > usize::from(area.height),
            "more rows than one screenful: {}",
            picked.len()
        );
    }

    fn wait_clean(screen: &mut Screen) {
        let start = Instant::now();
        while screen.clean_busy && start.elapsed() < Duration::from_secs(5) {
            screen.drain_all();
            std::thread::sleep(Duration::from_millis(10));
        }
        screen.drain_all();
        assert!(!screen.clean_busy, "clean job never finished");
    }

    #[test]
    fn screen_clean_scans_confirms_and_enforces_guard_rails() {
        let case = fixture(vec![]);
        let mut screen = Screen::new(case.base.clone(), open(&case, &["s1", "s2"]));
        assert_eq!(screen.active, 1);
        let repo = screen.base.main_repo.clone();
        let data = screen.base.data_home.clone();
        let has_in = |screen: &Screen, index: usize, needle: &str| {
            screen.tabs[index].chat.lines.join("\n").contains(needle)
        };

        // /clean yes before scanning is refused.
        screen.tab_command_on(0, &CommandAction::Clean { confirm: true });
        assert!(has_in(&screen, 0, "run /clean first"));

        // Busy guard refuses concurrent /clean.
        screen.clean_busy = true;
        screen.tab_command_on(0, &CommandAction::Clean { confirm: false });
        assert!(has_in(&screen, 0, "already running"));
        screen.clean_busy = false;

        // Real scan + confirmed removal route back to tab 0, not active tab 1.
        let old = crate::chat::clean_cmd::tests::make_finished_worktree(
            &repo,
            &data,
            "20260101-000000-0001",
            "old run",
        );
        let _latest = crate::chat::clean_cmd::tests::make_finished_worktree(
            &repo,
            &data,
            "20260101-000000-0002",
            "latest run",
        );
        screen.tab_command_on(0, &CommandAction::Clean { confirm: false });
        assert!(screen.clean_busy);
        wait_clean(&mut screen);
        assert!(has_in(&screen, 0, "goes   20260101-000000-0001"));
        assert!(!has_in(&screen, 1, "goes   20260101-000000-0001"));
        assert!(old.worktree.exists());

        screen.tab_command_on(0, &CommandAction::Clean { confirm: true });
        assert!(screen.clean_busy);
        wait_clean(&mut screen);
        assert!(!old.worktree.exists());
        assert!(has_in(&screen, 0, "removed"));
        assert!(!has_in(&screen, 1, "removed"));

        // Plain folder refuses /clean immediately.
        screen.tabs[0].plain_folder = true;
        screen.tab_command_on(0, &CommandAction::Clean { confirm: false });
        assert!(has_in(&screen, 0, "no git repository"));

        // Error reporting paths and fallback to active tab (index 1).
        screen.finish_clean_scan("missing", repo.clone(), None, false, Err("boom".into()));
        assert!(has_in(&screen, 1, "cannot list worktrees: boom"));
        screen.finish_clean_remove("missing", None, false, Err("kaboom".into()));
        assert!(has_in(&screen, 1, "cannot remove worktrees: kaboom"));

        // drain_clean reports false when idle and true when a result lands.
        assert!(!screen.drain_clean());
        screen
            .clean_tx
            .send(CleanResult::Removed {
                session_id: "missing".to_string(),
                reply_thread: None,
                from_remote: false,
                result: Ok(vec!["drained".to_string()]),
            })
            .unwrap();
        assert!(screen.drain_clean());
        assert!(has_in(&screen, 1, "drained"));

        // Empty tabs safely ignore clean requests and results.
        screen.tabs.clear();
        screen.request_clean(0, false, false);
        screen.finish_clean_scan("s1", repo, None, false, Ok(Vec::new()));
        screen.finish_clean_remove("s1", None, false, Ok(Vec::new()));
    }
}
