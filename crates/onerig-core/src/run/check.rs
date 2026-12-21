//! The project's own check before review (design section 11b): a command run
//! after each worker attempt, before the reviewer.

use super::shell::{Shell, ShellEnd};
use super::*;
use crate::handover;

/// What a check that ran left behind.
pub(super) struct CheckEnd {
    pub passed: bool,
    /// The text the next hand-over shows when the check failed.
    pub note: String,
}

impl Machine<'_> {
    /// Runs `command` in the task's working directory. `None` means the run
    /// paused or was stopped instead.
    pub(super) fn run_check(&mut self, command: &str) -> Result<Option<CheckEnd>, RunError> {
        match self.shell(command) {
            Shell::Ended(end) => self.save_check(command, end).map(Some),
            Shell::Stopped => Ok(None),
            Shell::CannotStart(message) => {
                let message = format!("cannot run the check: {message}");
                self.pause(PauseReason::JobFailed, Phase::Reviewing, message, None)?;
                Ok(None)
            }
        }
    }

    fn save_check(&mut self, command: &str, end: ShellEnd) -> Result<CheckEnd, RunError> {
        self.note(LogEntry::State(StateEvent::Check {
            command: command.to_string(),
            passed: end.passed,
            exit_code: end.exit_code,
            tail: end.tail,
        }));
        handover::keep_record(&self.log.dir.last_check_path(), &end.text, !end.passed)?;
        self.save()?;
        Ok(CheckEnd {
            passed: end.passed,
            note: end.note,
        })
    }
}
