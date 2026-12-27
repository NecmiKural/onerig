//! The update check and `/update` (design section 6.8).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use onerig_core::adapter::Spawn;
use onerig_core::halt::Halt;
use onerig_core::process::{self, Ended, Limits};

mod download;

pub const NO_CHECK_ENV: &str = "ONERIG_NO_UPDATE_CHECK";
const CACHE_FILE: &str = "update-check.json";
const FRESH_SECS: u64 = 24 * 60 * 60;
const SEARCH_LIMIT: Duration = Duration::from_secs(10);
/// Set by `.github/scripts/package.sh`: the target a download was built for.
const DOWNLOAD_TARGET: Option<&str> = option_env!("ONERIG_DOWNLOAD");

/// The check is off only when the variable holds a non-empty value.
pub fn check_enabled(value: Option<&OsStr>) -> bool {
    value.is_none_or(OsStr::is_empty)
}

/// Exactly three dot-separated non-negative integers and nothing else.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

pub fn is_newer(current: &str, latest: &str) -> bool {
    match (parse_version(current), parse_version(latest)) {
        (Some(current), Some(latest)) => latest > current,
        _ => false,
    }
}

/// The version on the line cargo prints for `onerig` itself, not for
/// `onerig-core`.
pub fn latest_from_search(lines: &[String]) -> Option<String> {
    let rest = lines
        .iter()
        .find_map(|line| line.strip_prefix("onerig = \""))?;
    let version = rest.split('"').next()?;
    parse_version(version).map(|_| version.to_string())
}

pub fn cache_path(data: &Path) -> PathBuf {
    data.join("onerig").join(CACHE_FILE)
}

pub fn cached_latest(path: &Path, now: u64) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let checked_at = value.get("checked_at")?.as_u64()?;
    let latest = value.get("latest")?.as_str()?;
    (now.saturating_sub(checked_at) < FRESH_SECS).then(|| latest.to_string())
}

pub fn store_latest(path: &Path, now: u64, latest: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::json!({ "checked_at": now, "latest": latest });
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    std::fs::write(&tmp, body.to_string())?;
    std::fs::rename(&tmp, path)
}

/// A cached answer younger than a day, else one search whose success alone is
/// cached. `Some` only when the answer is newer than `current`.
pub fn available_update(
    cache: &Path,
    now: u64,
    current: &str,
    search: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let latest = match cached_latest(cache, now) {
        Some(latest) => latest,
        None => {
            let latest = search()?;
            let _ = store_latest(cache, now, &latest);
            latest
        }
    };
    is_newer(current, &latest).then_some(latest)
}

/// The `cargo` rustup puts beside onerig, else the one on `PATH`.
pub fn cargo_path(exe: &Path) -> PathBuf {
    let beside = exe.with_file_name(format!("cargo{}", std::env::consts::EXE_SUFFIX));
    if beside.exists() {
        beside
    } else {
        PathBuf::from("cargo")
    }
}

pub fn cargo_search(cargo: &Path, cwd: &Path, stop: &Halt) -> Option<String> {
    let spawn = Spawn {
        program: cargo.into(),
        args: ["search", "onerig", "--limit", "3"]
            .iter()
            .map(|arg| arg.to_string())
            .collect(),
        ..Spawn::default()
    };
    let limits = Limits {
        idle: SEARCH_LIMIT,
        total: SEARCH_LIMIT,
    };
    match process::run(&spawn, cwd, limits, stop, &mut |_| {}, &mut |_| {}) {
        Ended::Exited(output) if output.exit_code == Some(0) => latest_from_search(&output.stdout),
        _ => None,
    }
}

/// `<root>/bin/onerig` under a root whose `.crates2.json` lists `onerig`.
fn install_root(exe: &Path) -> Result<PathBuf, String> {
    let not_installed = || {
        format!(
            "this onerig was not installed with cargo install ({}); \
             update it the way you installed it",
            exe.display()
        )
    };
    let bin = exe.parent().ok_or_else(not_installed)?;
    if bin.file_name() != Some(OsStr::new("bin")) {
        return Err(not_installed());
    }
    let root = bin.parent().ok_or_else(not_installed)?;
    let crates =
        std::fs::read_to_string(root.join(".crates2.json")).map_err(|_| not_installed())?;
    if !crates.contains("\"onerig ") {
        return Err(not_installed());
    }
    Ok(onerig_core::worktree::strip_verbatim(root.to_path_buf()))
}

/// Where an onerig that can update itself came from.
#[derive(Debug, PartialEq)]
pub enum Origin {
    /// `cargo install`, with its root.
    Cargo(PathBuf),
    /// A GitHub Release, with the target in the archive's name.
    Download(&'static str),
}

pub fn origin(exe: &Path) -> Result<Origin, String> {
    origin_of(DOWNLOAD_TARGET, exe)
}

fn origin_of(download: Option<&'static str>, exe: &Path) -> Result<Origin, String> {
    match download {
        Some(target) => Ok(Origin::Download(target)),
        None => install_root(exe).map(Origin::Cargo),
    }
}

pub fn install_command(cargo: &Path, root: &Path, cwd: &Path) -> Command {
    let mut command = Command::new(cargo);
    command
        .args(["install", "onerig", "--locked", "--root"])
        .arg(root)
        .current_dir(cwd)
        .stdin(Stdio::null());
    command
}

pub fn install_line(root: &Path) -> String {
    format!(
        "updating onerig: cargo install onerig --locked --root {}",
        root.display()
    )
}

pub fn restart_command(
    exe: &Path,
    sessions: &[String],
    config: Option<&Path>,
    token: Option<&str>,
    old_version: &str,
    failed: bool,
) -> Command {
    let mut command = Command::new(exe);
    for session in sessions {
        command.args(["--session", session]);
    }
    if let Some(path) = config {
        command.arg("--config").arg(path);
    }
    command.args(["--updated-from", old_version]);
    if failed {
        command.arg("--update-failed");
    }
    if let Some(token) = token {
        // The token was removed from this process environment at start, so
        // the restarted onerig would otherwise start without it.
        command.env(crate::remote::TOKEN_VARIABLE, token);
    }
    command
}

/// Windows keeps a running binary open, so cargo cannot replace it. Renaming
/// it aside is allowed; a copy under the old path is what cargo overwrites.
/// Returns the path it was renamed to.
#[cfg(any(windows, test))]
pub fn move_aside(exe: &Path, pid: u32) -> std::io::Result<PathBuf> {
    let name = exe.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the onerig path has no file name",
        )
    })?;
    let mut old_name = name.to_os_string();
    old_name.push(format!(".old-{pid}"));
    let old = exe.with_file_name(old_name);
    std::fs::rename(exe, &old)?;
    if let Err(error) = std::fs::copy(&old, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(error);
    }
    Ok(old)
}

/// Deletes the copies `move_aside` left beside the binary, of onerig, its
/// gateway and its window. A file still in use stays; every error is ignored.
pub fn remove_old_copies(exe: &Path) {
    let Some(parent) = exe.parent() else {
        return;
    };
    let Some(name) = exe.file_name() else {
        return;
    };
    let suffix = std::env::consts::EXE_SUFFIX;
    let prefixes = [
        format!("{}.old-", name.to_string_lossy()),
        format!("onerig-gateway{suffix}.old-"),
        format!("onerig-desktop{suffix}.old-"),
    ];
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if prefixes.iter().any(|prefix| name.starts_with(prefix)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Replaces this process with a fresh onerig, after the update had the terminal.
pub fn install_and_restart(
    exe: &Path,
    data: &Path,
    sessions: &[String],
    config: Option<&Path>,
    from_remote: bool,
) -> anyhow::Result<ExitCode> {
    let failed = install(exe, data, from_remote, &mut std::io::stdin().lock())?;
    restart(exe, sessions, config, failed)
}

/// Runs the install and says whether it failed; a failure waits for Enter
/// unless a remote asked for the update.
fn install(
    exe: &Path,
    data: &Path,
    from_remote: bool,
    input: &mut dyn std::io::BufRead,
) -> anyhow::Result<bool> {
    let failure = match origin(exe).map_err(anyhow::Error::msg)? {
        Origin::Cargo(root) => cargo_failure(exe, &root, &data.join("onerig"))?,
        Origin::Download(target) => download_failure(exe, target),
    };
    if let Some(message) = &failure {
        report_install_failure(message, from_remote, input);
    }
    Ok(failure.is_some())
}

fn cargo_failure(exe: &Path, root: &Path, cwd: &Path) -> std::io::Result<Option<String>> {
    std::fs::create_dir_all(cwd)?;
    println!("{}", install_line(root));
    Ok(move_aside_failure(exe).or_else(|| run_install(exe, root, cwd)))
}

fn download_failure(exe: &Path, target: &str) -> Option<String> {
    download::renew(download::RELEASES, target, exe, env!("CARGO_PKG_VERSION"))
        .err()
        .map(|why| format!("{why}; onerig was not updated"))
}

#[cfg(windows)]
fn move_aside_failure(exe: &Path) -> Option<String> {
    move_aside(exe, std::process::id()).err().map(|error| {
        format!("cannot move the running onerig aside: {error}; onerig was not updated")
    })
}

#[cfg(not(windows))]
fn move_aside_failure(_exe: &Path) -> Option<String> {
    None
}

/// Runs cargo and hands back the line a failure prints, without waiting.
fn run_install(exe: &Path, root: &Path, cwd: &Path) -> Option<String> {
    let mut cargo = install_command(&cargo_path(exe), root, cwd);
    failed_install(process::spawn_patiently(&mut cargo).and_then(|mut child| child.wait()))
}

/// The line a failed cargo install prints, or `None` when it succeeded.
fn failed_install(status: std::io::Result<ExitStatus>) -> Option<String> {
    match status {
        Ok(status) if status.success() => None,
        Ok(status) => Some(format!("cargo failed ({status}); onerig was not updated")),
        Err(error) => Some(format!("cannot run cargo: {error}")),
    }
}

/// Prints a failed install's line; at a terminal, keeps it readable until the
/// owner presses Enter. A remote update reads nothing.
fn report_install_failure(message: &str, from_remote: bool, input: &mut dyn std::io::BufRead) {
    println!("{message}");
    if !from_remote {
        println!("press Enter to reopen onerig");
        let mut line = String::new();
        let _ = input.read_line(&mut line);
    }
}

#[cfg(unix)]
fn restart(
    exe: &Path,
    sessions: &[String],
    config: Option<&Path>,
    failed: bool,
) -> anyhow::Result<ExitCode> {
    use std::os::unix::process::CommandExt;
    let error = restart_command(
        exe,
        sessions,
        config,
        crate::remote::telegram_token().as_deref(),
        env!("CARGO_PKG_VERSION"),
        failed,
    )
    .exec();
    Err(anyhow::anyhow!("cannot restart onerig: {error}"))
}

#[cfg(not(unix))]
fn restart(
    exe: &Path,
    sessions: &[String],
    config: Option<&Path>,
    failed: bool,
) -> anyhow::Result<ExitCode> {
    let status = restart_command(
        exe,
        sessions,
        config,
        crate::remote::telegram_token().as_deref(),
        env!("CARGO_PKG_VERSION"),
        failed,
    )
    .status()?;
    let code = status.code().unwrap_or(1).clamp(0, 255) as u8;
    Ok(ExitCode::from(code))
}

/// The line the reopened screen shows about the update it came back from.
pub fn result_line(old: &str, current: &str, failed: bool) -> String {
    if failed {
        "onerig was not updated; run /update on the screen to read the error".to_string()
    } else if old == current {
        format!("onerig {current} is already the newest")
    } else {
        format!("updated onerig from {old} to {current}")
    }
}

/// The background check; `on_newer` runs only for a newer release.
pub fn spawn_check(
    exe: PathBuf,
    data: PathBuf,
    stop: Halt,
    on_newer: impl FnOnce(String) + Send + 'static,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let cwd = data.join("onerig");
        let _ = std::fs::create_dir_all(&cwd);
        let cache = cache_path(&data);
        let latest = available_update(&cache, now_secs(), env!("CARGO_PKG_VERSION"), || {
            newest(&exe, &cwd, &stop)
        });
        if let Some(latest) = latest {
            on_newer(latest);
        }
    })
}

fn newest(exe: &Path, cwd: &Path, stop: &Halt) -> Option<String> {
    if DOWNLOAD_TARGET.is_some() {
        unless_stopped(stop, || download::latest(download::RELEASES)).flatten()
    } else {
        cargo_search(&cargo_path(exe), cwd, stop)
    }
}

/// Quitting joins the check's thread, so a request nobody answers is left behind.
fn unless_stopped<T: Send + 'static>(
    stop: &Halt,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || tx.send(work()));
    while !stop.is_set() {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(answer) => return Some(answer),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn versions_compare_as_three_numbers() {
        assert_eq!(parse_version("0.2.4"), Some((0, 2, 4)));
        assert_eq!(parse_version("0.2"), None);
        assert_eq!(parse_version("0.3.0-rc.1"), None);
        assert_eq!(parse_version("a.b.c"), None);

        assert!(is_newer("0.2.4", "0.2.5"));
        assert!(is_newer("0.2.4", "0.10.0"));
        assert!(!is_newer("0.2.4", "0.2.4"));
        assert!(!is_newer("0.3.0", "0.2.9"));
        assert!(!is_newer("0.2.4", "x"));
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn the_search_line_of_onerig_itself_gives_the_latest_version() {
        let found = lines(
            "onerig-core = \"0.2.6\"    # core\n\
             onerig = \"0.2.5\"    # One rig\n\
             ... and 3 crates more",
        );
        assert_eq!(latest_from_search(&found), Some("0.2.5".into()));

        let core_only = lines("onerig-core = \"0.2.6\"    # core");
        assert_eq!(latest_from_search(&core_only), None);

        let pre_release = lines("onerig = \"0.3.0-rc.1\"    # x");
        assert_eq!(latest_from_search(&pre_release), None);
    }

    #[test]
    fn the_cache_is_fresh_for_a_day_and_written_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);

        store_latest(&path, 1000, "0.2.5").unwrap();

        assert_eq!(cached_latest(&path, 1000 + 86_399), Some("0.2.5".into()));
        assert_eq!(cached_latest(&path, 1000 + 86_400), None);
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, [CACHE_FILE]);
        assert_eq!(cached_latest(&dir.path().join("missing.json"), 1000), None);
        fs::write(dir.path().join("garbage.json"), "not json").unwrap();
        assert_eq!(cached_latest(&dir.path().join("garbage.json"), 1000), None);
    }

    #[test]
    fn a_fresh_cache_answers_without_searching() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        store_latest(&path, 5000, "0.2.5").unwrap();

        let found = available_update(&path, 5001, "0.2.4", || panic!("must not search"));
        assert_eq!(found, Some("0.2.5".into()));

        assert_eq!(
            available_update(&path, 5001, "0.2.5", || panic!("must not search")),
            None
        );
    }

    #[test]
    fn a_stale_cache_searches_and_only_a_success_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        store_latest(&path, 1000, "0.2.5").unwrap();
        let stale = 1000 + 86_400;

        let found = available_update(&path, stale, "0.2.4", || Some("0.2.6".into()));
        assert_eq!(found, Some("0.2.6".into()));
        assert_eq!(cached_latest(&path, stale), Some("0.2.6".into()));

        store_latest(&path, 1000, "0.2.5").unwrap();
        assert_eq!(available_update(&path, stale, "0.2.4", || None), None);
        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["latest"], serde_json::json!("0.2.5"));
    }

    #[test]
    fn the_check_is_off_when_the_variable_is_set() {
        assert!(check_enabled(None));
        assert!(check_enabled(Some(OsStr::new(""))));
        assert!(!check_enabled(Some(OsStr::new("1"))));
    }

    fn install_fixture(root: &Path, crates: &str) -> PathBuf {
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("onerig");
        fs::write(&exe, "").unwrap();
        fs::write(root.join(".crates2.json"), crates).unwrap();
        exe
    }

    #[test]
    fn only_a_cargo_install_of_onerig_can_update_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cargo");
        let exe = install_fixture(
            &root,
            r#"{"installs":{"onerig 0.2.4 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        );
        assert_eq!(install_root(&exe).unwrap(), root);

        let elsewhere = dir.path().join("elsewhere/onerig");
        fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        fs::write(&elsewhere, "").unwrap();
        let message = install_root(&elsewhere).unwrap_err();
        assert!(message.contains(&elsewhere.display().to_string()));

        let no_crates = dir.path().join("noc");
        fs::create_dir_all(no_crates.join("bin")).unwrap();
        let no_crates_exe = no_crates.join("bin/onerig");
        fs::write(&no_crates_exe, "").unwrap();
        assert!(install_root(&no_crates_exe).is_err());

        let core_only = dir.path().join("core");
        let core_exe = install_fixture(
            &core_only,
            r#"{"installs":{"onerig-core 0.2.4 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        );
        assert!(install_root(&core_exe).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn the_install_root_drops_the_windows_verbatim_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cargo");
        let exe = install_fixture(
            &root,
            r#"{"installs":{"onerig 0.2.4 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        );
        let verbatim = PathBuf::from(format!(r"\\?\{}", exe.display()));

        assert_eq!(install_root(&verbatim).unwrap(), root);
    }

    fn exe_in(dir: &Path) -> PathBuf {
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        bin.join(format!("onerig{}", std::env::consts::EXE_SUFFIX))
    }

    #[test]
    fn moving_the_binary_aside_keeps_a_copy_under_an_old_name() {
        let dir = tempfile::tempdir().unwrap();
        let exe = exe_in(dir.path());
        fs::write(&exe, "the binary").unwrap();

        let old = move_aside(&exe, 42).unwrap();

        assert_eq!(
            old,
            exe.with_file_name(format!("onerig{}.old-42", std::env::consts::EXE_SUFFIX))
        );
        assert_eq!(old.parent(), exe.parent());
        assert_eq!(fs::read(&exe).unwrap(), b"the binary");
        assert_eq!(fs::read(&old).unwrap(), b"the binary");
    }

    #[test]
    fn moving_a_binary_that_is_not_there_aside_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let exe = exe_in(dir.path());

        let error = move_aside(&exe, 7).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(!exe.exists());
    }

    #[test]
    fn old_copies_beside_the_binary_are_removed_and_nothing_else_is() {
        let dir = tempfile::tempdir().unwrap();
        let exe = exe_in(dir.path());
        let suffix = std::env::consts::EXE_SUFFIX;
        let old_one = exe.with_file_name(format!("onerig{suffix}.old-1"));
        let old_two = exe.with_file_name(format!("onerig{suffix}.old-99"));
        let unrelated = exe.with_file_name(format!("onerig{suffix}-backup"));
        fs::write(&exe, "the binary").unwrap();
        fs::write(&old_one, "old").unwrap();
        fs::write(&old_two, "old").unwrap();
        fs::write(&unrelated, "unrelated").unwrap();

        remove_old_copies(&exe);

        assert_eq!(fs::read(&exe).unwrap(), b"the binary");
        assert!(unrelated.exists());
        assert!(!old_one.exists());
        assert!(!old_two.exists());
    }

    #[test]
    fn an_old_gateway_or_window_beside_the_binary_is_removed_too() {
        let dir = tempfile::tempdir().unwrap();
        let exe = exe_in(dir.path());
        let suffix = std::env::consts::EXE_SUFFIX;
        for name in ["onerig-gateway", "onerig-desktop"] {
            let program = exe.with_file_name(format!("{name}{suffix}"));
            let old = exe.with_file_name(format!("{name}{suffix}.old-7"));
            fs::write(&program, "the program").unwrap();
            fs::write(&old, "old").unwrap();

            remove_old_copies(&exe);

            assert!(program.exists());
            assert!(!old.exists(), "{name}");
        }
    }

    #[test]
    fn a_download_updates_itself_wherever_it_lies() {
        let exe = Path::new("/home/u/.local/bin/onerig");

        assert_eq!(
            origin_of(Some("x86_64-unknown-linux-gnu"), exe),
            Ok(Origin::Download("x86_64-unknown-linux-gnu"))
        );
        assert!(origin_of(None, exe).is_err());

        // A download put over a cargo install is still a download.
        let dir = tempfile::tempdir().unwrap();
        let installed = install_fixture(dir.path(), r#"{"installs":{"onerig 0.2.4 (r)":{}}}"#);
        assert_eq!(origin_of(Some("t"), &installed), Ok(Origin::Download("t")));
        assert_eq!(
            origin_of(None, &installed),
            Ok(Origin::Cargo(dir.path().to_path_buf()))
        );
    }

    #[test]
    fn quitting_does_not_wait_for_an_answer() {
        let stop = Halt::new();
        assert_eq!(unless_stopped(&stop, || 7), Some(7));

        stop.stop();
        let (_never, wait) = std::sync::mpsc::channel::<()>();
        assert_eq!(unless_stopped(&stop, move || wait.recv().is_ok()), None);
    }

    #[test]
    fn removing_old_copies_without_a_binary_or_folder_is_quiet() {
        let dir = tempfile::tempdir().unwrap();
        remove_old_copies(&dir.path().join("missing/onerig"));
        remove_old_copies(Path::new("onerig"));
    }

    #[test]
    fn cargo_beside_the_binary_wins() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("onerig");
        fs::write(&exe, "").unwrap();

        assert_eq!(cargo_path(&exe), PathBuf::from("cargo"));

        let cargo = bin.join(format!("cargo{}", std::env::consts::EXE_SUFFIX));
        fs::write(&cargo, "").unwrap();
        assert_eq!(cargo_path(&exe), cargo);
    }

    fn args(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_install_and_restart_commands_are_exact() {
        let root = Path::new("/home/u/.cargo");
        let cwd = Path::new("/home/u/.local/share/onerig");
        let command = install_command(Path::new("cargo"), root, cwd);
        assert_eq!(command.get_program(), OsStr::new("cargo"));
        assert_eq!(
            args(&command),
            vec!["install", "onerig", "--locked", "--root", "/home/u/.cargo"]
        );
        assert_eq!(command.get_current_dir(), Some(cwd));

        let exe = Path::new("/home/u/.cargo/bin/onerig");
        let restart = restart_command(
            exe,
            &["a".into(), "b".into()],
            Some(Path::new("/c.toml")),
            None,
            "0.2.8",
            false,
        );
        assert_eq!(restart.get_program(), exe.as_os_str());
        assert_eq!(
            args(&restart),
            vec![
                "--session",
                "a",
                "--session",
                "b",
                "--config",
                "/c.toml",
                "--updated-from",
                "0.2.8"
            ]
        );
        assert!(!args(&restart).contains(&"--update-failed".to_string()));

        let failed = restart_command(exe, &["a".into()], None, None, "0.2.8", true);
        assert_eq!(
            args(&failed),
            vec![
                "--session",
                "a",
                "--updated-from",
                "0.2.8",
                "--update-failed"
            ]
        );

        let plain = restart_command(exe, &["a".into()], None, None, "0.2.9", false);
        assert!(!args(&plain).contains(&"--config".to_string()));
        assert_eq!(plain.get_envs().count(), 0);

        assert_eq!(
            install_line(root),
            "updating onerig: cargo install onerig --locked --root /home/u/.cargo"
        );
    }

    #[test]
    fn the_restart_hands_the_telegram_token_to_the_new_onerig() {
        let exe = Path::new("/home/u/.cargo/bin/onerig");
        let restart = restart_command(exe, &["a".into()], None, Some("t0k3n"), "0.2.8", false);

        assert_eq!(
            restart.get_envs().collect::<Vec<_>>(),
            vec![(
                OsStr::new("ONERIG_TELEGRAM_TOKEN"),
                Some(OsStr::new("t0k3n"))
            )]
        );
        assert_eq!(
            args(&restart),
            vec!["--session", "a", "--updated-from", "0.2.8"]
        );
    }

    #[test]
    fn the_result_line_names_what_the_update_did() {
        assert_eq!(
            result_line("0.2.8", "0.2.9", false),
            "updated onerig from 0.2.8 to 0.2.9"
        );
        assert_eq!(
            result_line("0.2.8", "0.2.8", false),
            "onerig 0.2.8 is already the newest"
        );
        assert_eq!(
            result_line("0.2.8", "0.2.9", true),
            "onerig was not updated; run /update on the screen to read the error"
        );
        assert_eq!(
            result_line("0.2.8", "0.2.8", true),
            "onerig was not updated; run /update on the screen to read the error"
        );
    }

    #[test]
    fn a_failed_install_is_reported_and_a_good_one_is_silent() {
        assert_eq!(
            failed_install(Err(std::io::Error::other("no cargo"))).as_deref(),
            Some("cannot run cargo: no cargo")
        );
        #[cfg(unix)]
        {
            let sh = |code: &str| {
                std::process::Command::new("sh")
                    .args(["-c", code])
                    .status()
                    .unwrap()
            };
            assert_eq!(failed_install(Ok(sh("exit 0"))), None);
            assert!(
                failed_install(Ok(sh("exit 1")))
                    .unwrap()
                    .contains("cargo failed")
            );
        }
    }

    #[test]
    fn install_and_restart_refuses_a_binary_that_cargo_did_not_install() {
        let dir = tempfile::tempdir().unwrap();

        let error = install_and_restart(&dir.path().join("onerig"), dir.path(), &[], None, true)
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("not installed with cargo install")
        );
    }

    #[cfg(unix)]
    fn fake_cargo(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("cargo");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(unix)]
    fn update_fixture(dir: &Path, cargo_exit: &str) -> PathBuf {
        let root = dir.join("cargo");
        let exe = install_fixture(
            &root,
            r#"{"installs":{"onerig 0.2.4 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#,
        );
        let _ = fake_cargo(&root.join("bin"), cargo_exit);
        exe
    }

    #[cfg(unix)]
    #[test]
    fn install_waits_only_when_the_screen_asked() {
        let dir = tempfile::tempdir().unwrap();
        let exe = update_fixture(dir.path(), "exit 1");

        let mut remote_input = std::io::Cursor::new(b"x\n");
        assert!(install(&exe, dir.path(), true, &mut remote_input).unwrap());
        assert_eq!(remote_input.position(), 0);

        let mut screen_input = std::io::Cursor::new(b"x\n");
        assert!(install(&exe, dir.path(), false, &mut screen_input).unwrap());
        assert_eq!(screen_input.position(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_good_install_returns_false_and_reads_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let exe = update_fixture(dir.path(), "exit 0");
        let mut input = std::io::Cursor::new(b"x\n");

        assert!(!install(&exe, dir.path(), false, &mut input).unwrap());
        assert_eq!(input.position(), 0);
    }

    #[test]
    fn install_refuses_a_binary_that_cargo_did_not_install() {
        let dir = tempfile::tempdir().unwrap();
        let mut input = std::io::Cursor::new(b"x\n");

        let error = install(&dir.path().join("onerig"), dir.path(), true, &mut input).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("not installed with cargo install")
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_install_returns_the_failure_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let exe = dir.path().join("onerig");
        fs::write(&exe, "").unwrap();

        let _ = fake_cargo(dir.path(), "exit 0");
        assert_eq!(run_install(&exe, &root, dir.path()), None);

        let _ = fake_cargo(dir.path(), "exit 1");
        let failure = run_install(&exe, &root, dir.path()).unwrap();
        assert!(failure.contains("cargo failed"), "{failure}");
    }

    #[cfg(unix)]
    #[test]
    fn cargo_search_reads_a_fake_cargo() {
        let dir = tempfile::tempdir().unwrap();
        let found = fake_cargo(
            dir.path(),
            "echo 'onerig-core = \"0.2.6\"    # core'\n\
             echo 'onerig = \"0.2.5\"    # One rig'\n\
             echo '... and 3 crates more'\n\
             exit 0",
        );
        assert_eq!(
            cargo_search(&found, dir.path(), &Halt::new()),
            Some("0.2.5".into())
        );

        let failed = fake_cargo(dir.path(), "exit 1");
        assert_eq!(cargo_search(&failed, dir.path(), &Halt::new()), None);
    }
}
