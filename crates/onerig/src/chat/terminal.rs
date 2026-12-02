//! The terminal guard of design section 6.10: raw mode, the alternate screen,
//! mouse reporting and a panic hook that restores the terminal only on the
//! screen's own thread.

use std::io::stdout;
use std::thread::ThreadId;
use std::time::Duration;

use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

pub(super) struct TerminalGuard {
    mouse: bool,
}

impl TerminalGuard {
    /// Raw mode, the alternate screen, mouse reporting when `mouse`; the panic hook.
    pub(super) fn enter(mouse: bool) -> std::io::Result<TerminalGuard> {
        install_panic_hook();
        enable_raw_mode().and_then(|()| execute!(stdout(), EnterAlternateScreen, Show))?;
        let mut guard = TerminalGuard { mouse: false };
        guard.set_mouse(mouse);
        Ok(guard)
    }

    /// Turns mouse reporting on or off when it differs; errors are ignored.
    pub(super) fn set_mouse(&mut self, on: bool) {
        if on != self.mouse {
            self.mouse = on;
            apply_mouse(on);
        }
    }

    /// Mouse reporting off, then reads off pending events (`poll(0)`).
    pub(super) fn release_mouse(&mut self) {
        self.set_mouse(false);
        drain_events();
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.release_mouse();
        let _ = execute!(stdout(), LeaveAlternateScreen, Show);
        let _ = disable_raw_mode();
    }
}

fn apply_mouse(on: bool) {
    let _ = if on {
        execute!(stdout(), EnableMouseCapture)
    } else {
        execute!(stdout(), DisableMouseCapture)
    };
}

fn drain_events() {
    while event::poll(Duration::ZERO).unwrap_or(false) {
        let _ = event::read();
    }
}

fn restore_terminal() {
    let _ = execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen, Show);
    let _ = disable_raw_mode();
}

fn install_panic_hook() {
    let mine = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| panic_restore(mine, &previous, info)));
}

/// A worker's panic is shown by its tab as a line; printing it here would draw
/// over the running screen, so only the screen's own thread restores the
/// terminal and reports the panic.
fn panic_restore(
    mine: ThreadId,
    previous: &(dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send),
    info: &std::panic::PanicHookInfo<'_>,
) {
    if std::thread::current().id() == mine {
        restore_terminal();
        previous(info);
    }
}
