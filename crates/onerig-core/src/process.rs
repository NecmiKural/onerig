//! The subprocess driver. It runs one described call to its end and knows
//! nothing about harnesses or runs: it starts the child in its own process
//! group, streams its output, and kills the whole group when a limit is hit,
//! the stop flag is set, or the child is done.

use std::ffi::OsStr;
#[cfg(not(windows))]
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::adapter::{Output, Spawn};
use crate::halt::Halt;

/// How long a child gets to leave after SIGTERM, and how long its pipes may
/// stay open after it has exited.
const GRACE: Duration = Duration::from_secs(2);
/// How often limits and the stop flag are checked.
const TICK: Duration = Duration::from_millis(20);
/// How long output is still collected after the process group is killed.
const DRAIN: Duration = Duration::from_millis(500);
const STDERR_TAIL: usize = 16 * 1024;

/// Reference-counted pause flag for wait-aware idle timeouts. While at least
/// one guard is held, the process driver pauses and resets the idle timer so
/// an active wait (such as a lead MCP call) never triggers `IdleTimeout`.
#[derive(Debug, Clone, Default)]
pub struct IdlePause {
    active: Arc<AtomicUsize>,
}

/// Decrements an [`IdlePause`] when dropped.
#[derive(Debug)]
pub struct PauseGuard {
    active: Arc<AtomicUsize>,
}

impl IdlePause {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enter(&self) -> PauseGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        PauseGuard {
            active: Arc::clone(&self.active),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.active.load(Ordering::Acquire) > 0
    }
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Longest time without a new stdout line.
    pub idle: Duration,
    /// Longest time the job may run.
    pub total: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    Exited(Output),
    IdleTimeout(Output),
    JobTimeout(Output),
    /// The stop flag was set.
    Stopped(Output),
    /// The caller's abort flag was set, for instance by a loop guard.
    Aborted(Output),
    SpawnFailed(String),
}

pub fn run(
    spawn: &Spawn,
    cwd: &Path,
    limits: Limits,
    stop: &Halt,
    on_spawn: &mut dyn FnMut(i32),
    on_line: &mut dyn FnMut(&str),
) -> Ended {
    let abort = AtomicBool::new(false);
    run_with_abort(spawn, cwd, limits, stop, &abort, on_spawn, on_line)
}

pub fn run_with_abort(
    spawn: &Spawn,
    cwd: &Path,
    limits: Limits,
    stop: &Halt,
    abort: &AtomicBool,
    on_spawn: &mut dyn FnMut(i32),
    on_line: &mut dyn FnMut(&str),
) -> Ended {
    let control = RunControl {
        stop,
        abort,
        idle_pause: None,
    };
    run_controlled(spawn, cwd, limits, control, on_spawn, on_line)
}

/// Cooperative stop, abort, and idle-pause signals for a running subprocess.
#[derive(Clone, Copy)]
pub struct RunControl<'a> {
    pub stop: &'a Halt,
    pub abort: &'a AtomicBool,
    pub idle_pause: Option<&'a IdlePause>,
}

pub fn run_controlled(
    spawn: &Spawn,
    cwd: &Path,
    limits: Limits,
    control: RunControl<'_>,
    on_spawn: &mut dyn FnMut(i32),
    on_line: &mut dyn FnMut(&str),
) -> Ended {
    if let Err(message) = prepare(spawn, cwd) {
        return Ended::SpawnFailed(message);
    }
    let mut job = match Job::start(spawn, cwd) {
        Ok(job) => job,
        Err(message) => return Ended::SpawnFailed(message),
    };
    on_spawn(job.pgid);
    let reason = job.wait_for_end(limits, control, on_line);
    finish(job, reason, on_line)
}

fn finish(mut job: Job, reason: Reason, on_line: &mut dyn FnMut(&str)) -> Ended {
    if reason == Reason::Exited {
        hard_stop(job.pgid);
    } else {
        job.terminate(on_line);
    }
    job.drain(on_line);
    let output = job.output();
    match reason {
        Reason::Exited => Ended::Exited(output),
        Reason::Idle => Ended::IdleTimeout(output),
        Reason::Total => Ended::JobTimeout(output),
        Reason::Stopped => Ended::Stopped(output),
        Reason::Aborted => Ended::Aborted(output),
    }
}

/// Creates the process's own folders (private on Unix), then the files it needs.
fn prepare(spawn: &Spawn, cwd: &Path) -> Result<(), String> {
    for dir in &spawn.dirs {
        crate::config::create_private_dir(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    write_files(spawn, cwd)
}

/// Relative paths are taken from `cwd`.
fn write_files(spawn: &Spawn, cwd: &Path) -> Result<(), String> {
    for (path, text) in &spawn.files {
        let full = cwd.join(path);
        write_one(&full, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Leaves a file whose content is already exact untouched, so its timestamp
/// stays; otherwise replaces it through a temporary file in the same folder.
fn write_one(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::read(path).is_ok_and(|current| current == text.as_bytes()) {
        return Ok(());
    }
    let temporary = temporary_path(path);
    std::fs::write(&temporary, text)?;
    let renamed = std::fs::rename(&temporary, path);
    if renamed.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    renamed
}

/// A unique name in the target's own folder, so the rename stays on one
/// filesystem: `.<file name>.<pid>.<n>.tmp`.
fn temporary_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let temporary = format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    path.with_file_name(temporary)
}

/// A spawn failure's message. Windows runs a `.cmd` or `.bat` program through
/// `cmd.exe`, which refuses an argument it cannot quote; that becomes a
/// message naming the argument instead of a bare "incorrect parameter".
fn spawn_failure(program: &Path, args: &[String], error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::InvalidInput {
        let problem = args.iter().position(|arg| arg.contains('"')).map_or_else(
            || "an argument cannot be quoted".to_string(),
            |index| format!("argument {} contains a quote character", index + 1),
        );
        return format!(
            "cannot start {}: {problem}; Windows cannot pass it through cmd.exe for a .cmd or \
             .bat program: {error}",
            program.display()
        );
    }
    format!("cannot start {}: {error}", program.display())
}

/// An exact variable name, or a prefix followed by `*`.
fn is_removed(name: &OsStr, patterns: &[String]) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    patterns
        .iter()
        .any(|pattern| match pattern.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == pattern,
        })
}

/// The first program interrupted, the second killed outright. On Windows the
/// id is the child's process id (`taskkill` takes the tree with `/T`).
#[cfg(unix)]
fn soft_stop(pgid: i32) {
    signal_group(pgid, libc::SIGTERM);
}

#[cfg(unix)]
fn hard_stop(pgid: i32) {
    signal_group(pgid, libc::SIGKILL);
}

#[cfg(windows)]
fn soft_stop(pid: i32) {
    taskkill(&["/T", "/PID", &pid.to_string()]);
}

#[cfg(windows)]
fn hard_stop(pid: i32) {
    taskkill(&["/T", "/F", "/PID", &pid.to_string()]);
}

#[cfg(windows)]
fn taskkill(args: &[&str]) {
    let _ = Command::new("taskkill")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(unix)]
fn signal_group(pgid: i32, signal: i32) {
    // SAFETY: killpg only sends a signal; a group that is gone gives ESRCH,
    // which needs no handling.
    unsafe {
        libc::killpg(pgid, signal);
    }
}

/// npm installs `claude` and `codex` as `.cmd` files, which `Command::new`
/// does not find by name; Unix resolves them through the shell itself.
#[cfg(windows)]
fn resolve_program(spawn: &Spawn, _cwd: &Path) -> PathBuf {
    which(&spawn.program).unwrap_or_else(|| spawn.program.clone())
}

/// The program as the child will find it, made absolute. std hands a spawn to
/// `posix_spawn` only when the program is a path and the child's environment
/// sets no `PATH` of its own; otherwise it forks, and the forked child then
/// holds every open descriptor of this process (another tab's session lock,
/// for one) until it execs. A `/` in the program leaves it as written.
#[cfg(not(windows))]
fn resolve_program(spawn: &Spawn, cwd: &Path) -> PathBuf {
    if spawn.program.components().count() > 1 {
        return spawn.program.clone();
    }
    child_path(spawn).map_or_else(
        || spawn.program.clone(),
        |path| which_on(&spawn.program, &path, cwd).unwrap_or_else(|| spawn.program.clone()),
    )
}

/// The `PATH` the child will see: the last one the spawn sets (a later
/// `env_set` entry wins), or else this process's own.
#[cfg(not(windows))]
fn child_path(spawn: &Spawn) -> Option<OsString> {
    spawn
        .env_set
        .iter()
        .rev()
        .find(|(name, _)| name == "PATH")
        .map(|(_, value)| OsString::from(value.as_str()))
        .or_else(|| std::env::var_os("PATH"))
}

/// The first runnable file named `program` on `PATH`: a bare name is searched
/// with `PATHEXT` extensions on Windows and as it is elsewhere. An absolute or
/// multi-component path is taken as it is, and `None` means no file was found.
pub fn which(program: &Path) -> Option<PathBuf> {
    if program.components().count() > 1 {
        return program.is_file().then(|| program.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    which_on(program, &path, &std::env::current_dir().unwrap_or_default())
}

/// `path` made absolute against `base`, so a spawn never receives a relative
/// program (macOS falls back to fork for one).
#[cfg(not(windows))]
fn absolute(base: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// Whether `candidate` is a regular file with an execute bit, as `execvp`
/// needs; a directory or a plain file with the same name is not run.
#[cfg(not(windows))]
fn is_executable_file(candidate: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    candidate
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn which_on(program: &Path, path: &OsStr, _base: &Path) -> Option<PathBuf> {
    if program.extension().is_some() {
        return std::env::split_paths(path)
            .map(|dir| dir.join(program))
            .find(|candidate| candidate.is_file());
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    find_with_pathext_opt(program, Some(path), &pathext)
}

#[cfg(not(windows))]
fn which_on(program: &Path, path: &OsStr, base: &Path) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| absolute(base, dir.join(program)))
        .find(|candidate| is_executable_file(candidate))
}

/// The search behind `which` on Windows, free of the environment, with the
/// bare program as the fallback, so it can be tested on every platform.
#[cfg(test)]
fn find_with_pathext(program: &Path, path: Option<&OsStr>, pathext: &str) -> PathBuf {
    find_with_pathext_opt(program, path, pathext).unwrap_or_else(|| program.to_path_buf())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn find_with_pathext_opt(program: &Path, path: Option<&OsStr>, pathext: &str) -> Option<PathBuf> {
    if program.extension().is_some() || program.components().count() > 1 {
        return program.is_file().then(|| program.to_path_buf());
    }
    let path = path?;
    for dir in std::env::split_paths(path) {
        for extension in pathext.split(';').filter(|ext| !ext.is_empty()) {
            let mut name = program.as_os_str().to_os_string();
            name.push(extension);
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    Exited,
    Idle,
    Total,
    Stopped,
    Aborted,
}

enum Piece {
    Line(String),
    Stderr(Vec<u8>),
    Closed,
}

#[derive(Debug, Clone, Copy)]
struct IdleClock {
    elapsed: Duration,
    last_at: Instant,
}

impl IdleClock {
    fn new(now: Instant) -> Self {
        Self {
            elapsed: Duration::ZERO,
            last_at: now,
        }
    }

    fn reset(&mut self, now: Instant) {
        self.elapsed = Duration::ZERO;
        self.last_at = now;
    }

    fn tick(&mut self, now: Instant, paused: bool) {
        let delta = now.saturating_duration_since(self.last_at);
        self.last_at = now;
        if paused {
            self.elapsed = Duration::ZERO;
        } else {
            self.elapsed = self.elapsed.saturating_add(delta);
        }
    }

    fn expired(&self, limit: Duration, paused: bool) -> bool {
        !paused && self.elapsed >= limit
    }
}

struct Job {
    child: Child,
    pgid: i32,
    pieces: Receiver<Piece>,
    open_pipes: u8,
    stdout: Vec<String>,
    stderr: Vec<u8>,
    status: Option<ExitStatus>,
    started: Instant,
    idle: IdleClock,
    exited_at: Option<Instant>,
}

impl Job {
    fn start(spawn: &Spawn, cwd: &Path) -> Result<Job, String> {
        let mut command = Command::new(resolve_program(spawn, cwd));
        command
            .args(&spawn.args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x0000_0200);
        #[cfg(windows)]
        if let Some(tail) = &spawn.raw_tail {
            command.raw_arg(tail);
        }
        for (name, _) in std::env::vars_os() {
            if is_removed(&name, &spawn.env_remove) {
                command.env_remove(&name);
            }
        }
        command.envs(spawn.env_set.iter().map(|(k, v)| (k, v)));
        let mut child = when_not_busy(|| command.spawn())
            .map_err(|e| spawn_failure(&spawn.program, &spawn.args, &e))?;
        feed_stdin(&mut child, spawn.stdin.clone());
        let pieces = read_pipes(&mut child);
        let now = Instant::now();
        Ok(Job {
            pgid: child.id() as i32,
            child,
            pieces,
            open_pipes: 2,
            stdout: Vec::new(),
            stderr: Vec::new(),
            status: None,
            started: now,
            idle: IdleClock::new(now),
            exited_at: None,
        })
    }

    fn wait_for_end(
        &mut self,
        limits: Limits,
        control: RunControl<'_>,
        on_line: &mut dyn FnMut(&str),
    ) -> Reason {
        loop {
            self.step(on_line);
            let paused = control.idle_pause.is_some_and(IdlePause::is_paused);
            self.idle.tick(Instant::now(), paused);
            if let Some(reason) = self.reason(limits, control, paused) {
                return reason;
            }
        }
    }

    fn step(&mut self, on_line: &mut dyn FnMut(&str)) {
        match self.pieces.recv_timeout(TICK) {
            Ok(piece) => self.take(piece, on_line),
            Err(RecvTimeoutError::Disconnected) => thread::sleep(TICK),
            Err(RecvTimeoutError::Timeout) => {}
        }
        self.poll_exit();
    }

    fn take(&mut self, piece: Piece, on_line: &mut dyn FnMut(&str)) {
        match piece {
            Piece::Line(line) => {
                on_line(&line);
                self.stdout.push(line);
                self.idle.reset(Instant::now());
            }
            Piece::Stderr(bytes) => {
                self.stderr.extend(bytes);
                let excess = self.stderr.len().saturating_sub(STDERR_TAIL);
                self.stderr.drain(..excess);
            }
            Piece::Closed => self.open_pipes = self.open_pipes.saturating_sub(1),
        }
    }

    fn poll_exit(&mut self) {
        if self.status.is_none()
            && let Ok(Some(status)) = self.child.try_wait()
        {
            self.status = Some(status);
            self.exited_at = Some(Instant::now());
        }
    }

    fn reason(&self, limits: Limits, control: RunControl<'_>, paused: bool) -> Option<Reason> {
        let done = |at: Instant| self.open_pipes == 0 || at.elapsed() >= GRACE;
        if self.exited_at.is_some_and(done) {
            Some(Reason::Exited)
        } else if control.stop.is_set() {
            Some(Reason::Stopped)
        } else if control.abort.load(Ordering::Relaxed) {
            Some(Reason::Aborted)
        } else if self.idle.expired(limits.idle, paused) {
            Some(Reason::Idle)
        } else if self.started.elapsed() >= limits.total {
            Some(Reason::Total)
        } else {
            None
        }
    }

    /// A soft stop, then a hard one after the grace period; the process tree is
    /// killed in any case so no descendant outlives the job.
    fn terminate(&mut self, on_line: &mut dyn FnMut(&str)) {
        soft_stop(self.pgid);
        let deadline = Instant::now() + GRACE;
        while self.status.is_none() && Instant::now() < deadline {
            self.step(on_line);
        }
        hard_stop(self.pgid);
        if self.status.is_none() {
            self.status = self.child.wait().ok();
        }
    }

    fn drain(&mut self, on_line: &mut dyn FnMut(&str)) {
        let deadline = Instant::now() + DRAIN;
        while self.open_pipes > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.pieces.recv_timeout(left) {
                Ok(piece) => self.take(piece, on_line),
                Err(_) => break,
            }
        }
    }

    fn output(self) -> Output {
        Output {
            exit_code: self.status.and_then(|status| status.code()),
            stdout: self.stdout,
            stderr_tail: String::from_utf8_lossy(&self.stderr).into_owned(),
        }
    }
}

/// Linux refuses to start a file that is open for writing. A script or program
/// written a moment ago can still be: a child that another thread is starting
/// holds a copy of the handle until its own program runs. So that one error of
/// `start` (a `Command`'s `spawn` or `status`) is waited out for a second.
pub fn when_not_busy<T>(mut start: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let started = Instant::now();
    loop {
        match start() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && started.elapsed() < Duration::from_secs(1) =>
            {
                thread::sleep(TICK);
            }
            result => return result,
        }
    }
}

/// Writes stdin from its own thread, so a child that never reads it cannot
/// block the job, and closes it.
fn feed_stdin(child: &mut Child, text: Option<String>) {
    let Some(mut stdin) = child.stdin.take() else {
        return;
    };
    if let Some(text) = text {
        // A child that exits without reading makes this fail with a broken
        // pipe, which is not an error of the job.
        thread::spawn(move || stdin.write_all(text.as_bytes()));
    }
}

fn read_pipes(child: &mut Child) -> Receiver<Piece> {
    let (sender, receiver) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        let sender = sender.clone();
        thread::spawn(move || read_lines(stdout, &sender));
    }
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || read_chunks(stderr, &sender));
    }
    receiver
}

fn read_lines(pipe: impl Read, sender: &Sender<Piece>) {
    let mut reader = BufReader::new(pipe);
    let mut buffer = Vec::new();
    while matches!(reader.read_until(b'\n', &mut buffer), Ok(n) if n > 0) {
        let line = buffer.strip_suffix(b"\n").unwrap_or(&buffer);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let _ = sender.send(Piece::Line(String::from_utf8_lossy(line).into_owned()));
        buffer.clear();
    }
    let _ = sender.send(Piece::Closed);
}

fn read_chunks(mut pipe: impl Read, sender: &Sender<Piece>) {
    let mut chunk = [0u8; 4096];
    while let Ok(n @ 1..) = pipe.read(&mut chunk) {
        let _ = sender.send(Piece::Stderr(chunk[..n].to_vec()));
    }
    let _ = sender.send(Piece::Closed);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Instant, SystemTime};

    /// Limits no passing test comes near; a regression fails instead of hanging.
    const ROOMY: Limits = Limits {
        idle: Duration::from_secs(10),
        total: Duration::from_secs(10),
    };

    struct Seen {
        ended: Ended,
        pgids: Vec<i32>,
        lines: Vec<String>,
        took: Duration,
    }

    fn sh(script: &str) -> Spawn {
        Spawn {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            ..Spawn::default()
        }
    }

    fn drive_ending(spawn: &Spawn, cwd: &Path, limits: Limits, control: RunControl<'_>) -> Seen {
        let (mut pgids, mut lines) = (Vec::new(), Vec::new());
        let started = Instant::now();
        let ended = run_controlled(
            spawn,
            cwd,
            limits,
            control,
            &mut |pgid| pgids.push(pgid),
            &mut |line| lines.push(line.to_owned()),
        );
        Seen {
            ended,
            pgids,
            lines,
            took: started.elapsed(),
        }
    }

    fn drive(spawn: &Spawn, cwd: &Path, limits: Limits, stop: &Halt) -> Seen {
        let abort = AtomicBool::new(false);
        drive_ending(
            spawn,
            cwd,
            limits,
            RunControl {
                stop,
                abort: &abort,
                idle_pause: None,
            },
        )
    }

    fn drive_paused(spawn: &Spawn, limits: Limits, pause: &IdlePause) -> Seen {
        let stop = Halt::new();
        let abort = AtomicBool::new(false);
        drive_ending(
            spawn,
            Path::new("."),
            limits,
            RunControl {
                stop: &stop,
                abort: &abort,
                idle_pause: Some(pause),
            },
        )
    }

    fn drive_here(spawn: &Spawn, limits: Limits) -> Seen {
        drive(spawn, Path::new("."), limits, &Halt::new())
    }

    fn exited(ended: Ended) -> Output {
        match ended {
            Ended::Exited(output) => output,
            other => panic!("expected an exit, got {other:?}"),
        }
    }

    /// Whether a process disappears within a second. A zombie counts as gone:
    /// it has exited, and a killed orphan stays one where the first process
    /// does not reap orphans (some containers), while `kill -0` still finds it.
    fn is_gone(pid: &str) -> bool {
        (0..100).any(|_| {
            thread::sleep(Duration::from_millis(10));
            let ps = Command::new("ps")
                .args(["-o", "stat=", "-p", pid])
                .stderr(Stdio::null())
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&ps.stdout);
            state.trim().is_empty() || state.trim_start().starts_with('Z')
        })
    }

    #[test]
    fn a_child_that_exits_reports_its_lines_its_exit_code_and_its_stderr() {
        let spawn = sh("echo one; echo two; echo oops >&2; exit 3");

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(
            seen.ended,
            Ended::Exited(Output {
                exit_code: Some(3),
                stdout: vec!["one".into(), "two".into()],
                stderr_tail: "oops\n".into(),
            })
        );
        assert!(seen.took < DRAIN, "took {:?}", seen.took);
    }

    #[test]
    fn empty_lines_are_kept() {
        let spawn = sh("printf 'a\\n\\nb\\n'");

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(seen.lines, ["a", "", "b"]);
    }

    /// A file a shell can run, with its execute bits set.
    fn executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;

        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_another_thread_still_holds_open_is_started_once_it_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tool");
        executable(&program);
        let held = std::fs::OpenOptions::new()
            .append(true)
            .open(&program)
            .unwrap();
        let holder = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            drop(held);
        });
        let spawn = Spawn {
            program,
            ..Spawn::default()
        };

        let seen = drive_here(&spawn, ROOMY);

        holder.join().unwrap();
        assert_eq!(exited(seen.ended).exit_code, Some(0));
    }

    /// A `PATH` value made of `dirs`, in order.
    fn path_of(dirs: &[&Path]) -> String {
        std::env::join_paths(dirs)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn a_bare_program_resolves_to_the_first_executable_in_the_child_path_order() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        executable(&first.join("tool"));
        executable(&second.join("tool"));
        let spawn = Spawn {
            program: PathBuf::from("tool"),
            env_set: vec![("PATH".into(), path_of(&[&first, &second]))],
            ..Spawn::default()
        };

        assert_eq!(resolve_program(&spawn, dir.path()), first.join("tool"));
    }

    #[test]
    fn a_directory_and_a_file_without_execute_bits_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two, three) = (
            dir.path().join("one"),
            dir.path().join("two"),
            dir.path().join("three"),
        );
        for path in [&one, &two, &three] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::create_dir_all(one.join("tool")).unwrap();
        std::fs::write(two.join("tool"), "").unwrap();
        executable(&three.join("tool"));
        let spawn = Spawn {
            program: PathBuf::from("tool"),
            env_set: vec![("PATH".into(), path_of(&[&one, &two, &three]))],
            ..Spawn::default()
        };

        assert_eq!(resolve_program(&spawn, dir.path()), three.join("tool"));
    }

    #[test]
    fn a_missing_program_is_left_bare_for_the_same_spawn_error() {
        let dir = tempfile::tempdir().unwrap();
        let spawn = Spawn {
            program: PathBuf::from("onerig-no-such-tool"),
            env_set: vec![("PATH".into(), path_of(&[dir.path()]))],
            ..Spawn::default()
        };

        assert_eq!(
            resolve_program(&spawn, dir.path()),
            PathBuf::from("onerig-no-such-tool")
        );

        let seen = drive(&spawn, dir.path(), ROOMY, &Halt::new());

        let Ended::SpawnFailed(message) = seen.ended else {
            panic!("expected a spawn failure, got {:?}", seen.ended);
        };
        assert!(
            message.starts_with("cannot start onerig-no-such-tool: "),
            "{message}"
        );
    }

    /// The return value of `resolve_program` is exactly what `Command::new`
    /// receives; it must be absolute, or std forks.
    #[test]
    fn an_overridden_child_path_gives_std_an_absolute_program() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        executable(&bin.join("tool"));
        let spawn = Spawn {
            program: PathBuf::from("tool"),
            env_set: vec![("PATH".into(), path_of(&[&bin]))],
            ..Spawn::default()
        };

        let resolved = resolve_program(&spawn, dir.path());

        assert!(resolved.is_absolute(), "{resolved:?}");
        assert_eq!(resolved, bin.join("tool"));
    }

    #[test]
    fn a_relative_path_entry_is_resolved_against_the_childs_folder() {
        let dir = tempfile::tempdir().unwrap();
        executable(&dir.path().join("tool"));
        let spawn = Spawn {
            program: PathBuf::from("tool"),
            env_set: vec![("PATH".into(), ".".into())],
            ..Spawn::default()
        };

        let resolved = resolve_program(&spawn, dir.path());

        assert!(resolved.is_absolute(), "{resolved:?}");
        assert_eq!(resolved, dir.path().join("tool"));
    }

    #[test]
    fn a_program_with_a_separator_is_left_as_it_is() {
        let absolute = Spawn {
            program: PathBuf::from("/bin/sh"),
            ..Spawn::default()
        };
        let relative = Spawn {
            program: PathBuf::from("./tool"),
            ..Spawn::default()
        };

        assert_eq!(
            resolve_program(&absolute, Path::new(".")),
            PathBuf::from("/bin/sh")
        );
        assert_eq!(
            resolve_program(&relative, Path::new("/somewhere")),
            PathBuf::from("./tool")
        );
    }

    #[test]
    fn a_program_found_only_on_the_overridden_child_path_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("tool"), "#!/bin/sh\necho from-child-path\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;

            std::fs::set_permissions(bin.join("tool"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let spawn = Spawn {
            program: PathBuf::from("tool"),
            env_set: vec![("PATH".into(), path_of(&[&bin]))],
            ..Spawn::default()
        };

        let seen = drive(&spawn, dir.path(), ROOMY, &Halt::new());

        assert_eq!(exited(seen.ended).stdout, ["from-child-path"]);
    }

    #[test]
    fn a_variable_name_that_is_not_utf8_is_never_removed() {
        use std::os::unix::ffi::OsStrExt;

        let removed = is_removed(OsStr::from_bytes(b"\xffNAME"), &["*".to_owned()]);

        assert!(!removed);
    }

    #[test]
    fn every_stdout_line_reaches_on_line_without_its_newline() {
        let spawn = sh("echo first; printf 'no newline at the end'");

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(seen.lines, ["first", "no newline at the end"]);
    }

    #[test]
    fn stdin_is_delivered_to_the_child_and_closed() {
        let spawn = Spawn {
            stdin: Some("alpha\nbeta\n".into()),
            ..sh("cat; echo end")
        };

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(exited(seen.ended).stdout, ["alpha", "beta", "end"]);
    }

    #[test]
    fn without_stdin_the_child_reads_end_of_file() {
        let spawn = sh("cat; echo end");

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(exited(seen.ended).stdout, ["end"]);
    }

    #[test]
    fn stdin_the_child_never_reads_does_not_block_the_job() {
        let spawn = Spawn {
            stdin: Some("x".repeat(1 << 20)),
            ..sh("exit 0")
        };

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(exited(seen.ended).exit_code, Some(0));
    }

    #[test]
    fn env_remove_drops_a_prefix_from_the_inherited_environment_and_env_set_is_applied_last() {
        assert!(
            std::env::var_os("CARGO_PKG_NAME").is_some(),
            "this test needs the variables cargo sets for a test run"
        );
        let spawn = Spawn {
            env_remove: vec!["CARGO_PKG_*".into()],
            env_set: vec![("CARGO_PKG_VERSION".into(), "set".into())],
            ..sh(
                r#"echo "${CARGO_PKG_NAME-removed} ${CARGO_PKG_VERSION-removed} ${CARGO_MANIFEST_DIR:+kept}""#,
            )
        };

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(seen.lines, ["removed set kept"]);
    }

    #[test]
    fn env_remove_matches_an_exact_name_or_the_prefix_before_a_star() {
        let patterns = ["CLAUDE_*".to_owned(), "ANTHROPIC_API_KEY".to_owned()];

        let removed = |name: &str| is_removed(OsStr::new(name), &patterns);

        assert!(removed("CLAUDE_CODE_ENTRYPOINT"));
        assert!(removed("ANTHROPIC_API_KEY"));
        assert!(!removed("ANTHROPIC_API_KEY_FILE"));
        assert!(!removed("MY_CLAUDE_HOME"));
        assert!(!removed("PATH"));
    }

    #[test]
    fn files_are_written_with_their_parent_directories_before_the_child_starts() {
        let dir = tempfile::tempdir().unwrap();
        let spawn = Spawn {
            files: vec![
                (dir.path().join("a/b/absolute.txt"), "absolute".into()),
                ("c/relative.txt".into(), "relative".into()),
            ],
            ..sh("cat a/b/absolute.txt; echo; cat c/relative.txt")
        };

        let seen = drive(&spawn, dir.path(), ROOMY, &Halt::new());

        assert_eq!(seen.lines, ["absolute", "relative"]);
    }

    /// Sets an old modification time on a file so a rewrite would show.
    fn set_old_mtime(path: &Path) -> SystemTime {
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(old).unwrap();
        old
    }

    #[test]
    fn an_identical_file_is_left_untouched_and_a_different_one_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt.txt");
        std::fs::write(&path, "same").unwrap();
        let old = set_old_mtime(&path);
        let same = Spawn {
            files: vec![("prompt.txt".into(), "same".into())],
            ..sh("exit 0")
        };

        let seen = drive(&same, dir.path(), ROOMY, &Halt::new());

        assert!(matches!(seen.ended, Ended::Exited(_)), "{:?}", seen.ended);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), old);

        let different = Spawn {
            files: vec![("prompt.txt".into(), "new".into())],
            ..sh("cat prompt.txt")
        };

        let seen = drive(&different, dir.path(), ROOMY, &Halt::new());

        assert_eq!(seen.lines, ["new"]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    }

    #[test]
    fn writing_files_leaves_no_temporary_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let spawn = Spawn {
            files: vec![
                ("a.txt".into(), "one".into()),
                ("sub/b.txt".into(), "two".into()),
            ],
            ..sh("exit 0")
        };

        let seen = drive(&spawn, dir.path(), ROOMY, &Halt::new());

        assert!(matches!(seen.ended, Ended::Exited(_)), "{:?}", seen.ended);
        for folder in [dir.path().to_path_buf(), dir.path().join("sub")] {
            let names: Vec<String> = std::fs::read_dir(&folder)
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                !names.iter().any(|name| name.ends_with(".tmp")),
                "{names:?}"
            );
        }
    }

    #[test]
    fn temporary_names_are_unique_per_write_and_live_beside_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");

        let first = temporary_path(&path);
        let second = temporary_path(&path);

        assert_ne!(first, second);
        assert_eq!(first.parent(), Some(dir.path()));
        let name = first.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(".a.txt."), "{name}");
        assert!(name.ends_with(".tmp"), "{name}");
        assert!(name.contains(&std::process::id().to_string()), "{name}");
    }

    #[test]
    fn a_file_that_cannot_be_written_fails_the_spawn_before_anything_starts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("blocker"), "").unwrap();
        let spawn = Spawn {
            files: vec![("blocker/prompt.txt".into(), "x".into())],
            ..sh("exit 0")
        };

        let seen = drive(&spawn, dir.path(), ROOMY, &Halt::new());

        assert!(
            matches!(&seen.ended, Ended::SpawnFailed(message) if message.contains("blocker/prompt.txt")),
            "{:?}",
            seen.ended
        );
        assert!(seen.pgids.is_empty());
    }

    #[test]
    fn a_missing_program_is_a_spawn_failure_that_names_the_program() {
        let spawn = Spawn {
            program: "/nonexistent/onerig-harness".into(),
            ..Spawn::default()
        };

        let seen = drive_here(&spawn, ROOMY);

        assert!(
            matches!(&seen.ended, Ended::SpawnFailed(message) if message.contains("/nonexistent/onerig-harness")),
            "{:?}",
            seen.ended
        );
        assert!(seen.pgids.is_empty());
    }

    #[test]
    fn on_spawn_receives_the_process_group_the_child_leads() {
        let spawn = sh("ps -o pgid= -p $$");

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(seen.pgids.len(), 1);
        assert!(seen.pgids[0] > 0);
        assert_eq!(seen.lines[0].trim(), seen.pgids[0].to_string());
    }

    #[test]
    fn a_child_with_no_new_stdout_line_ends_as_an_idle_timeout() {
        let limits = Limits {
            idle: Duration::from_millis(300),
            ..ROOMY
        };
        let spawn = sh("echo one; while :; do echo noise >&2; sleep 0.05; done");

        let seen = drive_here(&spawn, limits);

        let Ended::IdleTimeout(output) = seen.ended else {
            panic!("expected an idle timeout, got {:?}", seen.ended);
        };
        assert_eq!(output.stdout, ["one"]);
        assert_eq!(output.exit_code, None);
        assert!(output.stderr_tail.contains("noise"));
        assert!(
            seen.took < GRACE,
            "SIGTERM alone should end it: {:?}",
            seen.took
        );
    }

    #[test]
    fn a_held_pause_guard_keeps_a_silent_child_alive_past_the_idle_limit() {
        let limits = Limits {
            idle: Duration::from_millis(250),
            total: Duration::from_secs(5),
        };
        let spawn = sh("sleep 0.6; echo done");
        let pause = IdlePause::new();
        let guard = pause.enter();

        let seen = thread::scope(|scope| {
            let running = scope.spawn(|| drive_paused(&spawn, limits, &pause));
            thread::sleep(Duration::from_millis(500));
            drop(guard);
            running.join().unwrap()
        });

        let output = exited(seen.ended);
        assert_eq!(output.stdout, ["done"]);
    }

    #[test]
    fn a_silent_child_hits_idle_after_its_pause_guard_drops() {
        let hold = Duration::from_millis(400);
        let limits = Limits {
            idle: Duration::from_millis(250),
            total: Duration::from_secs(5),
        };
        let spawn = sh("sleep 5");
        let pause = IdlePause::new();
        let guard = pause.enter();

        let seen = thread::scope(|scope| {
            let running = scope.spawn(|| drive_paused(&spawn, limits, &pause));
            thread::sleep(hold);
            drop(guard);
            running.join().unwrap()
        });

        assert!(
            matches!(seen.ended, Ended::IdleTimeout(_)),
            "{:?}",
            seen.ended
        );
        assert!(seen.took >= hold, "took {:?}", seen.took);
        assert!(
            seen.took < Duration::from_millis(2500),
            "took {:?}",
            seen.took
        );
    }

    #[test]
    fn a_held_pause_guard_still_hits_the_total_job_timeout() {
        let limits = Limits {
            idle: Duration::from_millis(200),
            total: Duration::from_millis(400),
        };
        let spawn = sh("sleep 5");
        let pause = IdlePause::new();
        let guard = pause.enter();

        let seen = thread::scope(|scope| {
            let running = scope.spawn(|| drive_paused(&spawn, limits, &pause));
            running.join().unwrap()
        });
        drop(guard);

        assert!(
            matches!(seen.ended, Ended::JobTimeout(_)),
            "{:?}",
            seen.ended
        );
        assert!(seen.took >= limits.total, "took {:?}", seen.took);
    }

    #[test]
    fn a_child_that_keeps_talking_past_the_total_limit_ends_as_a_job_timeout() {
        let limits = Limits {
            idle: Duration::from_millis(500),
            total: Duration::from_secs(1),
        };
        let spawn = sh("while :; do echo tick; sleep 0.05; done");

        let seen = drive_here(&spawn, limits);

        let Ended::JobTimeout(output) = seen.ended else {
            panic!("expected a job timeout, got {:?}", seen.ended);
        };
        assert!(output.stdout.len() > 1);
        assert!(output.stdout.iter().all(|line| line == "tick"));
        assert!(seen.took >= limits.total);
    }

    #[test]
    fn a_child_that_ignores_sigterm_is_killed_with_its_descendants_after_the_grace_period() {
        let limits = Limits {
            idle: Duration::from_millis(300),
            ..ROOMY
        };
        let spawn = sh("trap '' TERM; sleep 30 & echo $!; wait");

        let seen = drive_here(&spawn, limits);

        let Ended::IdleTimeout(output) = seen.ended else {
            panic!("expected an idle timeout, got {:?}", seen.ended);
        };
        assert_eq!(output.exit_code, None);
        assert!(seen.took >= GRACE, "took {:?}", seen.took);
        assert!(seen.took < 2 * GRACE, "took {:?}", seen.took);
        assert!(is_gone(&output.stdout[0]));
    }

    #[test]
    fn a_descendant_that_keeps_stdout_open_does_not_hang_the_job_and_is_killed() {
        let spawn = sh("sleep 30 & echo $!");

        let seen = drive_here(&spawn, ROOMY);

        let output = exited(seen.ended);
        assert_eq!(output.exit_code, Some(0));
        assert!(seen.took >= GRACE, "took {:?}", seen.took);
        assert!(seen.took < 2 * GRACE, "took {:?}", seen.took);
        assert!(is_gone(&output.stdout[0]));
    }

    #[test]
    fn the_stop_flag_set_from_another_thread_ends_the_job_as_stopped() {
        let stop = Halt::new();
        let spawn = sh("echo started; sleep 30");

        let seen = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(300));
                stop.stop();
            });
            drive(&spawn, Path::new("."), ROOMY, &stop)
        });

        assert!(
            matches!(&seen.ended, Ended::Stopped(output) if output.stdout == ["started"]),
            "{:?}",
            seen.ended
        );
        assert!(seen.took < GRACE, "took {:?}", seen.took);
    }

    #[test]
    fn an_abort_flag_set_by_on_line_stops_the_process_group_without_setting_halt() {
        let stop = Halt::new();
        let abort = AtomicBool::new(false);
        let spawn = sh("sleep 30 & echo $!; echo one; echo two; echo three; sleep 30");
        let mut groups = Vec::new();
        let started = Instant::now();
        let ended = run_with_abort(
            &spawn,
            Path::new("."),
            ROOMY,
            &stop,
            &abort,
            &mut |pgid| groups.push(pgid),
            &mut |line| {
                if line == "two" {
                    abort.store(true, Ordering::Relaxed);
                }
            },
        );
        let took = started.elapsed();

        let Ended::Aborted(output) = ended else {
            panic!("expected an abort, got {ended:?}");
        };
        assert!(output.stdout.contains(&"two".to_string()), "{output:?}");
        assert!(took < Duration::from_secs(2), "took {took:?}");
        assert!(!stop.is_set());
        let descendant = output.stdout.first().expect("the sleeper's pid");
        assert!(
            is_gone(descendant),
            "descendant {descendant} is still alive"
        );
        assert!(is_gone(&groups[0].to_string()), "child is still alive");
    }

    #[test]
    fn output_that_is_not_utf8_is_decoded_lossily() {
        let spawn = sh(r"printf '\377 out\n'; printf '\377 err' >&2");

        let seen = drive_here(&spawn, ROOMY);

        let output = exited(seen.ended);
        assert_eq!(output.stdout, ["\u{fffd} out"]);
        assert_eq!(output.stderr_tail, "\u{fffd} err");
    }

    #[test]
    fn only_the_last_16_kib_of_stderr_are_kept() {
        let spawn = sh("yes 0123456789 | head -n 3000 >&2; echo last >&2");

        let seen = drive_here(&spawn, ROOMY);

        let tail = exited(seen.ended).stderr_tail;
        assert_eq!(tail.len(), 16 * 1024);
        assert!(tail.ends_with("0123456789\nlast\n"));
    }

    #[test]
    fn a_child_killed_by_a_signal_has_no_exit_code() {
        let spawn = sh("kill -KILL $$");

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(exited(seen.ended).exit_code, None);
    }

    #[test]
    fn a_child_that_closes_its_pipes_and_runs_on_still_reports_its_exit_code() {
        let spawn = sh("exec >&- 2>&-; sleep 0.4; exit 7");

        let seen = drive_here(&spawn, ROOMY);

        assert_eq!(exited(seen.ended).exit_code, Some(7));
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn idle_pause_counts_nested_guards_and_shares_state_across_clones() {
        let pause = IdlePause::new();
        assert!(!pause.is_paused());
        let clone = pause.clone();
        let outer = pause.enter();
        let inner = clone.enter();
        assert!(pause.is_paused());
        assert!(clone.is_paused());

        drop(outer);
        assert!(pause.is_paused(), "the inner guard still holds the pause");
        drop(inner);
        assert!(!pause.is_paused());
        assert!(!clone.is_paused());
    }

    #[test]
    fn idle_pause_releases_its_guard_when_a_panic_unwinds() {
        let pause = IdlePause::new();
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let _guard = pause.enter();
            assert!(pause.is_paused());
            panic!("unwind through guard");
        }));

        assert!(caught.is_err());
        assert!(!pause.is_paused());
    }

    #[test]
    fn idle_clock_tracks_expiry_reset_and_pause() {
        let start = Instant::now();
        let limit = Duration::from_millis(100);
        let mut clock = IdleClock::new(start);

        clock.tick(start + Duration::from_millis(99), false);
        assert!(!clock.expired(limit, false));
        clock.tick(start + limit, false);
        assert!(clock.expired(limit, false));

        let reset_at = start + limit;
        clock.reset(reset_at);
        clock.tick(reset_at + Duration::from_millis(90), false);
        assert!(!clock.expired(limit, false));

        clock.tick(reset_at + Duration::from_millis(190), true);
        let resumed = reset_at + Duration::from_millis(290);
        clock.tick(resumed, true);
        clock.tick(resumed + Duration::from_millis(99), false);
        assert!(!clock.expired(limit, false));
        clock.tick(resumed + limit, false);
        assert!(clock.expired(limit, false));
        assert!(!clock.expired(Duration::ZERO, true));
    }
}

#[cfg(test)]
mod pathext_tests {
    use super::*;

    /// Two PATH directories, only the second holding `tool.cmd`.
    fn two_dirs() -> (tempfile::TempDir, std::ffi::OsString) {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        // Upper case as in PATHEXT: Linux file names are case-sensitive.
        std::fs::write(second.join("tool.CMD"), "@echo off\r\n").unwrap();
        let path = std::env::join_paths([first, second]).unwrap();
        (dir, path)
    }

    #[test]
    fn a_cmd_file_in_a_later_path_directory_is_found_through_pathext() {
        let (_dir, path) = two_dirs();

        let found = find_with_pathext(Path::new("tool"), Some(&path), ".EXE;.CMD");

        assert_eq!(found.parent().unwrap().file_name().unwrap(), "second");
        assert_eq!(
            found.file_name().unwrap().to_string_lossy().to_lowercase(),
            "tool.cmd"
        );
    }

    #[test]
    fn a_program_with_an_extension_or_no_match_is_returned_unchanged() {
        let (_dir, path) = two_dirs();
        let unchanged =
            |program: &str| find_with_pathext(Path::new(program), Some(&path), ".EXE;.CMD");

        assert_eq!(unchanged("tool.cmd"), PathBuf::from("tool.cmd"));
        assert_eq!(unchanged("missing"), PathBuf::from("missing"));
    }

    #[test]
    fn without_a_path_the_program_is_returned_unchanged() {
        let found = find_with_pathext(Path::new("tool"), None, ".EXE;.CMD");

        assert_eq!(found, PathBuf::from("tool"));
    }

    #[test]
    fn which_takes_an_existing_multi_component_path_as_it_is_and_missing_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tool");
        std::fs::write(&file, "").unwrap();

        assert_eq!(which(&file), Some(file.clone()));
        assert_eq!(which(&dir.path().join("missing")), None);
    }
}

#[cfg(test)]
mod spawn_failure_tests {
    use super::*;

    #[test]
    fn an_invalid_input_names_the_argument_windows_cannot_quote() {
        let error = std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad parameter");
        let args = ["plain".to_string(), "\"quoted\"".to_string()];

        let message = spawn_failure(Path::new("worker.cmd"), &args, &error);

        assert!(message.contains("worker.cmd"), "{message}");
        assert!(message.contains("argument 2"), "{message}");
        assert!(message.contains("cmd.exe"), "{message}");
        assert!(message.contains("bad parameter"), "{message}");
    }

    #[test]
    fn another_spawn_error_keeps_the_program_and_the_system_message() {
        let error = std::io::Error::from(std::io::ErrorKind::NotFound);

        let message = spawn_failure(Path::new("/missing/tool"), &[], &error);

        assert!(message.contains("/missing/tool"), "{message}");
        assert!(!message.contains("cmd.exe"), "{message}");
    }
}
