//! `onerig gateway <args>`: runs the companion `onerig-gateway` from `PATH`
//! attached to this terminal and passes its exit code back.

use std::path::Path;
use std::process::{Command, ExitCode};

use crate::raw::SignalHold;

/// The companion's program name on `PATH`.
const PROGRAM: &str = "onerig-gateway";

/// `onerig gateway <args>`: runs the companion and exits as it did.
pub fn command(args: &[String]) -> ExitCode {
    ExitCode::from(exit_byte(run(PROGRAM, args)))
}

/// An exit code as the byte onerig exits with. A code outside 0 to 255 (a
/// Windows status such as Ctrl-C's) is a failure, never a success.
fn exit_byte(code: i32) -> u8 {
    u8::try_from(code).unwrap_or(1)
}

/// Runs `program` with `args`, attached to this terminal, and returns its exit
/// code; 127 when it is not installed.
pub fn run(program: &str, args: &[String]) -> i32 {
    let program_path = Path::new(program);
    let Some(found) = onerig_core::process::which(program_path) else {
        not_installed(program);
        return 127;
    };
    let _signals = SignalHold::install();
    let mut command = Command::new(&found);
    command.args(args);
    match onerig_core::process::when_not_busy(|| command.status()) {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            not_installed(program);
            127
        }
        Err(error) => {
            eprintln!("onerig: cannot run {program}: {error}");
            1
        }
    }
}

/// Says how to install the missing companion.
fn not_installed(program: &str) {
    eprintln!("{program} is not installed; install it with `cargo install {program}`");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exit_code_outside_a_byte_is_a_failure() {
        assert_eq!(exit_byte(0), 0);
        assert_eq!(exit_byte(3), 3);
        assert_eq!(exit_byte(255), 255);
        assert_eq!(exit_byte(256), 1);
        assert_eq!(exit_byte(-1_073_741_510), 1);
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use crate::raw::SIGNALS;
    use std::os::unix::fs::PermissionsExt;

    /// A stand-in program that records its arguments, one per line, and exits 3.
    fn recording_script(dir: &Path, recorded: &Path) -> std::path::PathBuf {
        let program = dir.join("onerig-gateway.sh");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 3\n",
                recorded.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    #[test]
    fn the_arguments_reach_the_program_and_its_exit_code_comes_back() {
        let _signals = SIGNALS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let recorded = dir.path().join("args.txt");
        let program = recording_script(dir.path(), &recorded);
        let args = ["serve", "--config", "g.toml"].map(String::from);

        let code = run(program.to_str().unwrap(), &args);

        assert_eq!(code, 3);
        assert_eq!(
            std::fs::read_to_string(&recorded).unwrap(),
            "serve\n--config\ng.toml\n"
        );
    }

    #[test]
    fn a_missing_program_names_the_install_and_returns_127() {
        let _signals = SIGNALS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-onerig-gateway");

        let code = run(missing.to_str().unwrap(), &[]);

        assert_eq!(code, 127);
    }

    #[test]
    fn a_program_that_cannot_start_returns_1() {
        let _signals = SIGNALS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("not-executable");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();

        let code = run(program.to_str().unwrap(), &[]);

        assert_eq!(code, 1);
    }
}
