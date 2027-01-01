//! The owner's own shell commands (`[run] check` and `[worktree]`), run in the
//! run's working directory through the process driver.

use crate::adapter::{Output, Spawn};
use crate::config::format_duration;
use crate::process::{self, Ended, Limits};
use crate::prompt;

use super::*;

/// How a shell command ended.
pub(super) enum Shell {
    Ended(ShellEnd),
    CannotStart(String),
    Stopped,
}

/// What a command that ran left behind.
pub(super) struct ShellEnd {
    pub passed: bool,
    pub exit_code: Option<i32>,
    /// Its stdout and the end of its stderr.
    pub text: String,
    /// The end of `text`.
    pub tail: String,
    /// The command, how it ended and `tail`, in one text.
    pub note: String,
}

impl Machine<'_> {
    /// Runs `command` in the run's working directory for at most
    /// `job_timeout`. `$ONERIG_REPO` names the main checkout, which a command
    /// cannot tell from the worktree's own path.
    pub(super) fn shell(&mut self, command: &str) -> Shell {
        let spawn = shell_spawn(command, &self.state.repo);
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
        match ended {
            Ended::Exited(output) => Shell::Ended(exited(command, &output)),
            Ended::IdleTimeout(output) | Ended::JobTimeout(output) => {
                let how = format!("timed out after {}", format_duration(limits.total));
                Shell::Ended(shell_end(command, &how, None, &output))
            }
            Ended::Stopped(_) | Ended::Aborted(_) => Shell::Stopped,
            Ended::SpawnFailed(message) => Shell::CannotStart(message),
        }
    }
}

fn exited(command: &str, output: &Output) -> ShellEnd {
    let how = match output.exit_code {
        Some(code) => format!("exited {code}"),
        None => "exited without a code".to_string(),
    };
    shell_end(command, &how, output.exit_code, output)
}

fn shell_end(command: &str, how: &str, exit_code: Option<i32>, output: &Output) -> ShellEnd {
    let text = format!("{}\n{}", output.stdout.join("\n"), output.stderr_tail);
    let tail = prompt::output_tail(&text).to_string();
    ShellEnd {
        passed: exit_code == Some(0),
        exit_code,
        note: format!("{command} {how}: {tail}"),
        text,
        tail,
    }
}

fn shell_spawn(command: &str, repo: &Path) -> Spawn {
    let shell = if cfg!(windows) {
        // With `/S`, cmd takes off the outer quotes and keeps the rest as it is.
        Spawn {
            program: "cmd".into(),
            args: vec!["/S".into(), "/C".into()],
            raw_tail: Some(format!("\"{command}\"")),
            ..Spawn::default()
        }
    } else {
        Spawn {
            program: "sh".into(),
            args: vec!["-c".into(), command.to_string()],
            ..Spawn::default()
        }
    };
    Spawn {
        env_set: vec![("ONERIG_REPO".to_string(), repo.display().to_string())],
        ..shell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cmd.exe` does not read the `\"` that std writes for a quote.
    #[test]
    fn a_quoted_path_reaches_the_shell_as_it_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("my repo");
        let folder = dir.path().join("worktree");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(repo.join(".env"), "KEY=1\n").unwrap();
        let command = if cfg!(windows) {
            "copy \"%ONERIG_REPO%\\.env\" .env && echo \"two  words\""
        } else {
            "cp \"$ONERIG_REPO/.env\" .env && echo \"two  words\""
        };
        let limit = std::time::Duration::from_secs(20);

        let ended = process::run(
            &shell_spawn(command, &repo),
            &folder,
            Limits {
                idle: limit,
                total: limit,
            },
            &Default::default(),
            &mut |_| {},
            &mut |_| {},
        );

        let Ended::Exited(output) = ended else {
            panic!("{ended:?}");
        };
        assert_eq!(output.exit_code, Some(0), "{output:?}");
        assert!(folder.join(".env").exists());
        assert!(
            output.stdout.iter().any(|line| line.contains("two  words")),
            "{output:?}"
        );
    }
}
