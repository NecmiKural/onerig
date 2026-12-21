//! The project's own check before review (design section 11b): a command run
//! after each worker attempt, before the reviewer, through the process driver.

use crate::adapter::{Output, Spawn};
use crate::config::format_duration;
use crate::handover;
use crate::process::{self, Ended, Limits};
use crate::prompt;

use super::*;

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
        let spawn = check_spawn(command);
        let limits = Limits {
            idle: self.config.run.job_timeout,
            total: self.config.run.job_timeout,
        };
        let (lock, folder_lock) = (&mut self.lock, &mut self.folder_lock);
        let ended = process::run(
            &spawn,
            &self.state.worktree,
            limits,
            self.stop,
            &mut |pgid| {
                record_group(lock, folder_lock, Some(pgid));
            },
            &mut |_| {},
        );
        record_group(&mut self.lock, &mut self.folder_lock, None);
        self.finish_check(command, ended)
    }

    fn finish_check(&mut self, command: &str, ended: Ended) -> Result<Option<CheckEnd>, RunError> {
        match ended {
            Ended::Exited(output) => self.record_exit(command, output),
            Ended::IdleTimeout(output) | Ended::JobTimeout(output) => {
                self.record_timeout(command, output)
            }
            Ended::Stopped(_) => Ok(None),
            Ended::SpawnFailed(message) => self.cannot_start(&message),
        }
    }

    fn cannot_start(&mut self, message: &str) -> Result<Option<CheckEnd>, RunError> {
        let message = format!("cannot run the check: {message}");
        self.pause(PauseReason::JobFailed, Phase::Reviewing, message, None)?;
        Ok(None)
    }

    fn record_exit(&mut self, command: &str, output: Output) -> Result<Option<CheckEnd>, RunError> {
        let text = check_text(&output);
        let tail = prompt::output_tail(&text).to_string();
        let passed = output.exit_code == Some(0);
        let note = exit_note(command, output.exit_code, &tail);
        self.save_check(command, passed, output.exit_code, tail, &text)?;
        Ok(Some(CheckEnd { passed, note }))
    }

    fn record_timeout(
        &mut self,
        command: &str,
        output: Output,
    ) -> Result<Option<CheckEnd>, RunError> {
        let text = check_text(&output);
        let tail = prompt::output_tail(&text).to_string();
        let note = format!(
            "{command} timed out after {}: {tail}",
            format_duration(self.config.run.job_timeout)
        );
        self.save_check(command, false, None, tail, &text)?;
        Ok(Some(CheckEnd {
            passed: false,
            note,
        }))
    }

    fn save_check(
        &mut self,
        command: &str,
        passed: bool,
        exit_code: Option<i32>,
        tail: String,
        text: &str,
    ) -> Result<(), RunError> {
        self.note(LogEntry::State(StateEvent::Check {
            command: command.to_string(),
            passed,
            exit_code,
            tail,
        }));
        handover::keep_record(&self.log.dir.last_check_path(), text, !passed)?;
        self.save()
    }
}

/// The stdout lines and the stderr tail, as one text.
fn check_text(output: &Output) -> String {
    format!("{}\n{}", output.stdout.join("\n"), output.stderr_tail)
}

fn exit_note(command: &str, exit_code: Option<i32>, tail: &str) -> String {
    match exit_code {
        Some(code) => format!("{command} exited {code}: {tail}"),
        None => format!("{command} exited without a code: {tail}"),
    }
}

fn check_spawn(command: &str) -> Spawn {
    let (program, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    Spawn {
        program: program.into(),
        args: vec![flag.into(), command.to_string()],
        ..Spawn::default()
    }
}
