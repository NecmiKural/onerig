//! The owner's commands around a worktree made for one run (step 34):
//! `[worktree] on_create` prepares it, `on_finish` cleans up after the run. A
//! checkout or a plain folder is the owner's own and never gets either.

use super::shell::Shell;
use super::*;
use crate::store::WorktreeHook;

impl Machine<'_> {
    /// Runs `on_create` in a worktree it has not run in yet. `false` means the
    /// run paused or was stopped, and the setup is still to do.
    pub(super) fn prepare_worktree(&mut self) -> Result<bool, RunError> {
        if self.state.worktree_ready {
            return Ok(true);
        }
        let on_create = self.config.worktree.on_create.clone();
        let problem = match self.run_hook(WorktreeHook::OnCreate, on_create) {
            Hooked::Failed(problem) => problem,
            Hooked::Stopped => return Ok(false),
            Hooked::NotSet => return Ok(true),
            Hooked::Passed => {
                self.state.worktree_ready = true;
                self.save()?;
                return Ok(true);
            }
        };
        let message = format!("[worktree] on_create failed: {problem}");
        self.pause(PauseReason::JobFailed, self.state.phase, message, None)?;
        Ok(false)
    }

    /// Runs `on_finish` after a run that is done or has failed. Its result is
    /// only logged; what it removed is set up again if the run ever goes on.
    pub(super) fn clean_worktree(&mut self) -> Result<(), RunError> {
        let on_finish = self.config.worktree.on_finish.clone();
        if let Hooked::NotSet = self.run_hook(WorktreeHook::OnFinish, on_finish) {
            return Ok(());
        }
        self.state.worktree_ready = false;
        self.save()
    }

    fn has_own_worktree(&self) -> bool {
        !self.state.in_place && !self.state.branch.is_empty()
    }

    fn run_hook(&mut self, hook: WorktreeHook, command: Option<String>) -> Hooked {
        let Some(command) = command.filter(|_| self.has_own_worktree()) else {
            return Hooked::NotSet;
        };
        let end = match self.shell(&command) {
            Shell::Ended(end) => end,
            Shell::Stopped => return Hooked::Stopped,
            Shell::CannotStart(message) => return Hooked::Failed(message),
        };
        self.note(LogEntry::State(StateEvent::Worktree {
            hook,
            command,
            passed: end.passed,
            exit_code: end.exit_code,
            tail: end.tail,
        }));
        if end.passed {
            Hooked::Passed
        } else {
            Hooked::Failed(end.note)
        }
    }
}

/// What came of a `[worktree]` command.
enum Hooked {
    /// Not configured, or the run has no worktree of its own.
    NotSet,
    Passed,
    Failed(String),
    Stopped,
}
