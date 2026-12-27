//! Keeps the computer from going to sleep by itself while onerig works
//! (`docs/designs/awake/design_draft.md`). The owner can still put it to
//! sleep, and closing the lid still does.

use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(test, windows))]
pub use system::asked;
pub use system::{Hold, problem};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Lets `hold` work in this process. Only `main` calls it, so a test that
/// drives a run starts no helper.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// Keeps the computer awake until the result is dropped. It does nothing
/// before `enable`.
pub fn hold() -> Option<Hold> {
    ENABLED.load(Ordering::Relaxed).then(Hold::take)
}

#[cfg(windows)]
mod system {
    use std::marker::PhantomData;

    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, EXECUTION_STATE, SetThreadExecutionState,
    };

    /// Windows keeps the request per thread, and it ends with the thread; the
    /// marker keeps a `Hold` on the thread that took it.
    pub struct Hold {
        previous: EXECUTION_STATE,
        _on_this_thread: PhantomData<*const ()>,
    }

    impl Hold {
        pub fn take() -> Hold {
            Hold {
                previous: set(ES_CONTINUOUS | ES_SYSTEM_REQUIRED),
                _on_this_thread: PhantomData,
            }
        }
    }

    impl Drop for Hold {
        /// Puts back what the thread had, so an inner hold does not end an
        /// outer one.
        fn drop(&mut self) {
            set(ES_CONTINUOUS | self.previous);
        }
    }

    fn set(state: EXECUTION_STATE) -> EXECUTION_STATE {
        // SAFETY: the call takes flags and returns the thread's earlier ones.
        unsafe { SetThreadExecutionState(state) }
    }

    pub fn problem() -> Option<String> {
        None
    }

    /// What this thread asks of the computer, read by setting it anew.
    #[cfg(test)]
    pub fn asked() -> bool {
        let state = set(ES_CONTINUOUS);
        set(state);
        state & ES_SYSTEM_REQUIRED != 0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_computer_is_asked_to_stay_awake_until_the_outer_hold_ends() {
            assert!(!asked());
            let outer = Hold::take();
            let inner = Hold::take();
            assert!(asked());
            drop(inner);
            assert!(asked());
            drop(outer);
            assert!(!asked());
        }
    }
}

#[cfg(unix)]
mod system {
    use std::marker::PhantomData;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use crate::process::which;

    #[cfg(target_os = "macos")]
    const PROGRAM: &str = "caffeinate";
    #[cfg(not(target_os = "macos"))]
    const PROGRAM: &str = "systemd-inhibit";

    /// The one helper every hold of this process shares.
    static HELPER: Mutex<Helper> = Mutex::new(Helper {
        holds: 0,
        child: None,
    });

    struct Helper {
        holds: usize,
        child: Option<Child>,
    }

    impl Helper {
        fn take(&mut self, start: impl FnOnce() -> Option<Child>) {
            if self.holds == 0 {
                self.child = start();
            }
            self.holds += 1;
        }

        fn release(&mut self) {
            self.holds -= 1;
            if self.holds == 0
                && let Some(mut child) = self.child.take()
            {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn helper() -> MutexGuard<'static, Helper> {
        HELPER.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Bound to its thread as on Windows, so code that works here works there.
    pub struct Hold {
        _on_this_thread: PhantomData<*const ()>,
    }

    impl Hold {
        pub fn take() -> Hold {
            helper().take(|| command()?.stdin(Stdio::piped()).spawn().ok());
            Hold {
                _on_this_thread: PhantomData,
            }
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            helper().release();
        }
    }

    /// The system's own helper; `None` where it is not installed. It ends with
    /// onerig however onerig ends: `caffeinate` watches the process, and `cat`
    /// reads a pipe that closes with it. A group of its own keeps Ctrl-C, which
    /// only pauses a run, from ending it.
    fn command() -> Option<Command> {
        let mut command = Command::new(which(Path::new(PROGRAM))?);
        if cfg!(target_os = "macos") {
            command.args(["-i", "-w", &std::process::id().to_string()]);
        } else {
            command.args([
                "--what=sleep",
                "--who=onerig",
                "--why=an agent is working",
                "--mode=block",
                "cat",
            ]);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        Some(command)
    }

    /// Why this computer can go to sleep while onerig works, if it can.
    pub fn problem() -> Option<String> {
        let Some(mut command) = command() else {
            return Some(format!("{PROGRAM} not found"));
        };
        // `caffeinate` asks nobody for permission, and would not end here.
        if cfg!(target_os = "macos") {
            return None;
        }
        match command.stderr(Stdio::piped()).output() {
            Ok(output) if output.status.success() => None,
            Ok(output) => {
                let said = String::from_utf8_lossy(&output.stderr);
                Some(format!("{PROGRAM}: {}", said.trim()))
            }
            Err(error) => Some(format!("{PROGRAM}: {error}")),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn cat() -> Option<Child> {
            Command::new("cat").stdin(Stdio::piped()).spawn().ok()
        }

        fn pid(helper: &Helper) -> i32 {
            helper.child.as_ref().unwrap().id() as i32
        }

        fn is_running(pid: i32) -> bool {
            // SAFETY: signal 0 only asks whether the process exists.
            unsafe { libc::kill(pid, 0) == 0 }
        }

        #[test]
        fn holds_share_one_helper_that_ends_with_the_last_of_them() {
            let mut helper = Helper {
                holds: 0,
                child: None,
            };
            helper.take(cat);
            let first = pid(&helper);
            helper.take(|| panic!("a second helper"));
            helper.release();
            assert!(is_running(first));
            helper.release();
            assert!(!is_running(first));

            helper.take(cat);
            assert_ne!(pid(&helper), first);
            helper.release();
        }

        #[test]
        fn a_missing_helper_changes_nothing() {
            let mut helper = Helper {
                holds: 0,
                child: None,
            };
            helper.take(|| None);
            helper.release();
            assert_eq!(helper.holds, 0);
        }

        /// The system itself says who keeps it awake.
        #[cfg(target_os = "macos")]
        #[test]
        fn macos_lists_the_hold_while_it_lasts() {
            let hold = Hold::take();
            let line = format!("pid {}(caffeinate)", pid(&helper()));
            let wait_until_listed = |wanted: bool| {
                let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
                loop {
                    let output = Command::new("pmset")
                        .args(["-g", "assertions"])
                        .output()
                        .unwrap();
                    let text = String::from_utf8_lossy(&output.stdout).into_owned();
                    if text.contains(&line) == wanted {
                        return;
                    }
                    assert!(std::time::Instant::now() < end, "{line}: {text}");
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            };
            wait_until_listed(true);
            drop(hold);
            wait_until_listed(false);
        }
    }
}
