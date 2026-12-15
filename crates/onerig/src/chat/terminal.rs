//! The terminal guard of design section 6.10: raw mode, the alternate screen,
//! mouse reporting and a panic hook that restores the terminal only on the
//! screen's own thread.

use std::io::stdout;
use std::thread::ThreadId;
use std::time::Duration;

use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};

pub(super) struct TerminalGuard {
    mouse: bool,
    suspended: bool,
}

impl TerminalGuard {
    /// Raw mode, the alternate screen, mouse reporting when `mouse`; the panic hook.
    pub(super) fn enter(mouse: bool) -> std::io::Result<TerminalGuard> {
        install_panic_hook();
        enable_raw_mode()
            .and_then(|()| execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste, Show))?;
        apply_keyboard_reporting();
        let mut guard = TerminalGuard {
            mouse: false,
            suspended: false,
        };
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

    /// Leaves the screen for a harness's own: mouse reports and pending input
    /// off, the alternate screen left, raw mode disabled. The mouse setting is
    /// kept so `resume` turns it back on.
    pub(super) fn suspend(&mut self) {
        self.begin_suspend();
        apply_mouse(false);
        drain_events();
        let _ = execute!(
            stdout(),
            PopKeyboardEnhancementFlags,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
        let _ = disable_raw_mode();
    }

    /// The reverse of `suspend`; the caller clears the terminal so everything
    /// is drawn again.
    pub(super) fn resume(&mut self) {
        let _ = enable_raw_mode();
        let _ = execute!(stdout(), EnterAlternateScreen, EnableBracketedPaste, Show);
        apply_keyboard_reporting();
        if self.finish_resume() {
            apply_mouse(true);
        }
    }

    fn begin_suspend(&mut self) {
        self.suspended = true;
    }

    /// Ends the suspension and says whether mouse reporting was on.
    fn finish_resume(&mut self) -> bool {
        self.suspended = false;
        self.mouse
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.release_mouse();
        let _ = execute!(
            stdout(),
            PopKeyboardEnhancementFlags,
            DisableBracketedPaste,
            LeaveAlternateScreen,
            Show
        );
        let _ = disable_raw_mode();
    }
}

/// Asks the terminal to report Shift+Enter (and Ctrl+Enter) apart from Enter
/// — the kitty keyboard protocol's flag for it. A terminal without the
/// protocol ignores the sequence, and the legacy Windows console API refuses
/// it, so the error is ignored: there Ctrl+J is the newline.
fn apply_keyboard_reporting() {
    let _ = execute!(
        stdout(),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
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
    let _ = execute!(
        stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        PopKeyboardEnhancementFlags,
        LeaveAlternateScreen,
        Show
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(mouse: bool) -> TerminalGuard {
        TerminalGuard {
            mouse,
            suspended: false,
        }
    }

    #[test]
    fn suspend_keeps_the_mouse_setting_and_resume_restores_it() {
        let mut guard = guard(true);

        guard.begin_suspend();
        assert!(guard.suspended);
        assert!(guard.mouse);

        assert!(guard.finish_resume());
        assert!(!guard.suspended);
        assert!(guard.mouse);
    }

    #[test]
    fn a_mouse_off_guard_resumes_without_turning_it_on() {
        let mut guard = guard(false);

        guard.begin_suspend();
        assert!(!guard.finish_resume());
        assert!(!guard.mouse);
    }
}
