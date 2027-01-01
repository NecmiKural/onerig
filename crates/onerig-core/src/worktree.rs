//! Git operations of a run (design section 10): the checkout a run works in,
//! the run's branch and worktree, the task diff and the task commit. Git is
//! driven through its executable.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GitError {
    #[error("`{command}` failed: {stderr}")]
    Failed { command: String, stderr: String },
    #[error("cannot run git: {0}")]
    NotRunnable(String),
    #[error("{0}")]
    Preflight(String),
}

/// What a diff of everything in the worktree, new files included, against the
/// task base shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDiff {
    pub stat: String,
    pub diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Committed {
    /// The short hash of the task commit.
    Commit(String),
    /// The task changed nothing, so no commit was made.
    Nothing,
}

const VERBATIM_PREFIX: &str = r"\\?\";

/// Whether `rest` starts with a drive such as `C:` or `c:`.
fn starts_with_drive(rest: &str) -> bool {
    let mut chars = rest.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic()
    )
}

/// Windows canonical paths start with `\\?\` (`\\?\C:\Users\...`), which git
/// refuses. Drop the prefix from drive paths; UNC verbatim paths and paths
/// without the prefix are returned unchanged.
pub fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy().into_owned();
    match text.strip_prefix(VERBATIM_PREFIX) {
        Some(rest) if starts_with_drive(rest) => PathBuf::from(rest),
        _ => path,
    }
}

/// `Path::canonicalize` without the Windows verbatim prefix.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize().map(strip_verbatim)
}

/// `$XDG_DATA_HOME` when it is an absolute path, else `~/.local/share`.
/// The caller reads the environment.
pub fn data_home(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    match (xdg_data_home.map(Path::new), home) {
        (Some(xdg), _) if xdg.is_absolute() => Some(xdg.to_path_buf()),
        (_, Some(home)) if !home.is_empty() => Some(Path::new(home).join(".local/share")),
        _ => None,
    }
}

/// The data home onerig and onerig-gateway share: `XDG_DATA_HOME`, else
/// `~/.local/share`, else on Windows `%LOCALAPPDATA%`.
pub fn env_data_home() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok();
    let data = data_home(
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        home.as_deref(),
    );
    #[cfg(windows)]
    let data = data.or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from));
    data
}

/// `<data home>/onerig/worktrees/<repo directory name>/<run id>`.
pub fn worktree_path(data_home: &Path, repo: &Path, run_id: &str) -> PathBuf {
    let base = data_home.join("onerig").join("worktrees");
    match repo.file_name() {
        Some(name) => base.join(name).join(run_id),
        None => base.join(run_id),
    }
}

fn first_worktree(listing: &str) -> Option<PathBuf> {
    listing
        .lines()
        .find_map(|line| line.strip_prefix("worktree "))
        .map(PathBuf::from)
}

/// The folder in the platform's own form: `canonical` when it is still there,
/// and the path's own components otherwise (which writes `\` on Windows).
fn native(path: PathBuf) -> PathBuf {
    native_from(canonical(&path).ok(), path)
}

/// The canonical answer unless it failed or kept a verbatim prefix (a network
/// share), which git may not take back; then the path's own components.
fn native_from(canonical: Option<PathBuf>, path: PathBuf) -> PathBuf {
    match canonical {
        Some(found) if !found.to_string_lossy().starts_with(VERBATIM_PREFIX) => found,
        _ => path.components().collect(),
    }
}

fn command_line(dir: &Path, args: &[&str]) -> String {
    format!("git -C {} {}", dir.display(), args.join(" "))
}

/// The exclude file with `.onerig/` added, or `None` when it is already there.
fn with_exclude_line(current: &str) -> Option<String> {
    if current.lines().any(|line| line.trim() == ".onerig/") {
        return None;
    }
    let separator = if current.is_empty() || current.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    Some(format!("{current}{separator}.onerig/\n"))
}

fn read_if_present(path: &Path) -> std::io::Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    }
}

fn write_creating_dirs(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

fn file_error(path: &Path, error: std::io::Error) -> GitError {
    GitError::Failed {
        command: format!("update {}", path.display()),
        stderr: error.to_string(),
    }
}

/// The folder of the worktree whose checked-out branch is `branch`, in the
/// output of `git worktree list --porcelain`.
fn worktree_on(listing: &str, branch: &str) -> Option<PathBuf> {
    let wanted = format!("branch refs/heads/{branch}");
    listing
        .split("\n\n")
        .find(|block| block.lines().any(|line| line == wanted))
        .and_then(first_worktree)
}

/// Whether one of the full ref names in `refs` is `branch` itself, here or on
/// a remote. A pattern also matches the refs below it, so names are compared.
fn names_branch(refs: &str, branch: &str) -> bool {
    refs.lines().any(|name| {
        name.strip_prefix("refs/heads/") == Some(branch)
            || name
                .strip_prefix("refs/remotes/")
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(_, rest)| rest == branch)
    })
}

/// A file onerig keeps in a checkout's git directory for one git call or two;
/// removed when dropped. The name is unique, so two callers never share one.
struct ScratchFile {
    path: PathBuf,
}

impl ScratchFile {
    fn in_dir(git_dir: &Path, kind: &str) -> ScratchFile {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        ScratchFile {
            path: git_dir.join(format!("onerig-{kind}-{}-{number}", std::process::id())),
        }
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Copies an index with its modification time, which git compares with each
/// file's to tell whether the file may have changed since it was staged.
fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let modified = match std::fs::metadata(from) {
        Ok(metadata) => metadata.modified()?,
        // A repository with nothing staged yet has no index file.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    std::fs::copy(from, to)?;
    std::fs::OpenOptions::new()
        .write(true)
        .open(to)?
        .set_modified(modified)
}

/// Runs git with a fixed environment. Every call names its directory and can
/// never wait for a password.
#[derive(Debug, Clone, Default)]
pub struct Git {
    envs: Vec<(String, String)>,
}

impl Git {
    pub fn new() -> Git {
        Git::default()
    }

    /// Ignores the global and system git configuration, so a developer's
    /// signing or hooks cannot leak into tests.
    #[cfg(test)]
    pub(crate) fn isolated() -> Git {
        Git {
            envs: vec![
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ],
        }
    }

    /// Drives a private history for a plain folder; the owner's identity, signing, hooks and global ignore rules must not apply.
    pub fn shadow(folder: &Path, git_dir: &Path, empty_config: &Path) -> Git {
        let path = |value: &Path| value.to_string_lossy().into_owned();
        Git {
            envs: vec![
                ("GIT_DIR".into(), path(git_dir)),
                ("GIT_WORK_TREE".into(), path(folder)),
                ("GIT_CONFIG_GLOBAL".into(), path(empty_config)),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
                ("GIT_AUTHOR_NAME".into(), "onerig".into()),
                ("GIT_AUTHOR_EMAIL".into(), "onerig@localhost".into()),
                ("GIT_COMMITTER_NAME".into(), "onerig".into()),
                ("GIT_COMMITTER_EMAIL".into(), "onerig@localhost".into()),
            ],
        }
    }

    /// Runs `git` with the given arguments in `dir`; for test setup.
    #[cfg(test)]
    pub(crate) fn must(&self, dir: &Path, args: &[&str]) -> String {
        self.run(dir, args).unwrap_or_else(|e| panic!("{e}"))
    }

    fn command(&self, dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .envs(
                self.envs
                    .iter()
                    .map(|(k, v)| (OsStr::new(k), OsStr::new(v))),
            )
            .stdin(Stdio::null());
        command
    }

    /// Exit code and output of a git call; a git that cannot start is an error.
    fn output(&self, dir: &Path, args: &[&str]) -> Result<(Option<i32>, String, String), GitError> {
        let output = self
            .command(dir, args)
            .output()
            .map_err(|e| GitError::NotRunnable(e.to_string()))?;
        Ok((
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }

    pub(crate) fn run(&self, dir: &Path, args: &[&str]) -> Result<String, GitError> {
        match self.output(dir, args)? {
            (Some(0), stdout, _) => Ok(stdout),
            (_, _, stderr) => Err(GitError::Failed {
                command: command_line(dir, args),
                stderr,
            }),
        }
    }

    /// For commands whose exit code 1 is an answer, not a failure.
    pub(crate) fn check(&self, dir: &Path, args: &[&str]) -> Result<bool, GitError> {
        match self.output(dir, args)? {
            (Some(0), _, _) => Ok(true),
            (Some(1), _, _) => Ok(false),
            (_, _, stderr) => Err(GitError::Failed {
                command: command_line(dir, args),
                stderr,
            }),
        }
    }

    /// The repository's main checkout, from it or from any linked worktree.
    pub fn main_checkout(&self, cwd: &Path) -> Result<PathBuf, GitError> {
        let listing = self
            .run(cwd, &["worktree", "list", "--porcelain"])
            .map_err(|err| match &err {
                GitError::Failed { stderr, .. } if stderr.contains("not a git repository") => {
                    GitError::Preflight(
                        "not inside a git repository; `cd` into a project directory (or run `git init` and make a first commit) and try again".into(),
                    )
                }
                _ => err,
            })?;
        first_worktree(&listing)
            .map(native)
            .ok_or_else(|| GitError::Failed {
                command: command_line(cwd, &["worktree", "list", "--porcelain"]),
                stderr: "no worktree listed".into(),
            })
    }

    /// The root of the checkout `cwd` is in: the main one, or the linked
    /// worktree the owner started onerig from.
    pub fn checkout(&self, cwd: &Path) -> Result<PathBuf, GitError> {
        let root = self.run(cwd, &["rev-parse", "--show-toplevel"])?;
        Ok(native(PathBuf::from(root.trim_end_matches(['\n', '\r']))))
    }

    /// The checkout that has `branch` checked out, if one does and is still
    /// there.
    pub fn checkout_of(&self, main: &Path, branch: &str) -> Result<Option<PathBuf>, GitError> {
        let listing = self.run(main, &["worktree", "list", "--porcelain"])?;
        Ok(worktree_on(&listing, branch)
            .map(native)
            .filter(|folder| folder.is_dir()))
    }

    /// The git directory of this one checkout, which linked worktrees do not
    /// share.
    fn git_dir(&self, worktree: &Path) -> Result<PathBuf, GitError> {
        let dir = self.run(worktree, &["rev-parse", "--absolute-git-dir"])?;
        Ok(PathBuf::from(dir.trim_end_matches(['\n', '\r'])))
    }

    /// The lock file that keeps two runs out of one checkout.
    pub fn checkout_lock(&self, worktree: &Path) -> Result<PathBuf, GitError> {
        Ok(self.git_dir(worktree)?.join("onerig.lock"))
    }

    /// The checked-out branch; `None` on a detached `HEAD`.
    pub fn current_branch(&self, worktree: &Path) -> Result<Option<String>, GitError> {
        let args = ["symbolic-ref", "--quiet", "HEAD"];
        match self.output(worktree, &args)? {
            (Some(0), name, _) => Ok(name.trim().strip_prefix("refs/heads/").map(str::to_string)),
            (Some(1), _, _) => Ok(None),
            (_, _, stderr) => Err(GitError::Failed {
                command: command_line(worktree, &args),
                stderr,
            }),
        }
    }

    /// Whether `branch` exists here or on a remote.
    pub fn knows_branch(&self, dir: &Path, branch: &str) -> Result<bool, GitError> {
        let local = format!("refs/heads/{branch}");
        let remote = format!("refs/remotes/*/{branch}");
        let refs = self.run(
            dir,
            &["for-each-ref", "--format=%(refname)", &local, &remote],
        )?;
        Ok(names_branch(&refs, branch))
    }

    /// Refuses a name git would not take, or would read as an option.
    fn check_branch_name(&self, dir: &Path, branch: &str) -> Result<(), GitError> {
        let reference = format!("refs/heads/{branch}");
        if !branch.starts_with('-') && self.check(dir, &["check-ref-format", &reference])? {
            return Ok(());
        }
        Err(GitError::Preflight(format!(
            "{branch:?} is not a branch name git accepts"
        )))
    }

    /// Puts the checkout on `branch`: a branch that exists here or on a remote
    /// is switched to, and a new name starts at the current commit.
    /// Uncommitted changes come along; git refuses when it would have to
    /// overwrite them.
    pub fn switch_to(&self, worktree: &Path, branch: &str) -> Result<(), GitError> {
        if self.current_branch(worktree)?.as_deref() == Some(branch) {
            return Ok(());
        }
        self.check_branch_name(worktree, branch)?;
        if self.knows_branch(worktree, branch)? {
            self.run(worktree, &["switch", branch])?;
        } else {
            self.run(worktree, &["switch", "-c", branch])?;
        }
        Ok(())
    }

    /// Deletes a branch that holds nothing of its own.
    pub(crate) fn delete_branch(&self, main: &Path, branch: &str) -> Result<(), GitError> {
        self.run(main, &["branch", "-D", branch]).map(|_| ())
    }

    /// Removes a linked worktree that holds nothing uncommitted. Git looks for
    /// untracked files too, unless the owner turned that off for `git status`.
    pub(crate) fn remove_worktree(&self, main: &Path, worktree: &Path) -> Result<(), GitError> {
        let path = worktree.to_string_lossy();
        let look = "status.showUntrackedFiles=normal";
        self.run(main, &["-c", look, "worktree", "remove", &path])
            .map(|_| ())
    }

    /// The commits on the checked-out branch that `base` does not hold, newest
    /// first.
    pub(crate) fn commits_since(
        &self,
        worktree: &Path,
        base: &str,
    ) -> Result<Vec<String>, GitError> {
        let listed = self.run(worktree, &["rev-list", &format!("{base}..HEAD")])?;
        Ok(listed.lines().map(str::to_string).collect())
    }

    /// Whether `commit` is `descendant` or one of the commits before it.
    pub fn is_ancestor(
        &self,
        worktree: &Path,
        commit: &str,
        descendant: &str,
    ) -> Result<bool, GitError> {
        self.check(
            worktree,
            &["merge-base", "--is-ancestor", commit, descendant],
        )
    }

    /// Returns `(root, is_git)`. Outside a git repository, falls back to `cwd`
    /// (`is_git = false`) so plain project or document folders work without git.
    pub fn workspace(&self, cwd: &Path) -> Result<(PathBuf, bool), GitError> {
        match self.main_checkout(cwd) {
            Ok(main) => Ok((main, true)),
            Err(GitError::Preflight(_)) => {
                let root = canonical(cwd).unwrap_or_else(|_| cwd.to_path_buf());
                Ok((root, false))
            }
            Err(err) => Err(err),
        }
    }

    /// A run needs a first commit to branch from and an identity to commit with.
    pub fn preflight(&self, main: &Path) -> Result<(), GitError> {
        if !self.check(main, &["rev-parse", "--verify", "--quiet", "HEAD"])? {
            return Err(GitError::Preflight(
                "the repository has no commits yet; make a first commit and try again".into(),
            ));
        }
        for key in ["user.name", "user.email"] {
            if !self.check(main, &["config", key])? {
                return Err(GitError::Preflight(format!(
                    "git {key} is not set; set it with `git config {key} <value>` and try again"
                )));
            }
        }
        self.refuse_tracked_handover_paths(main)
    }

    /// A run writes and removes these files in the checkout it works in, so
    /// one that git tracks there would be lost.
    pub(crate) fn refuse_tracked_handover_paths(&self, checkout: &Path) -> Result<(), GitError> {
        let listed = self.run(
            checkout,
            &[
                "ls-files",
                "--",
                ".onerig/handover.md",
                ".onerig/handover",
                ".onerig/progress.md",
            ],
        )?;
        match listed.lines().find(|line| !line.is_empty()) {
            Some(path) => {
                let place = match self.current_branch(checkout)? {
                    Some(branch) => format!("branch {branch}"),
                    None => format!("the checkout {}", checkout.display()),
                };
                Err(GitError::Preflight(format!(
                    "{place} tracks {path}, which onerig writes and removes for its hand-over; stop tracking it and try again"
                )))
            }
            None => Ok(()),
        }
    }

    pub fn is_dirty(&self, main: &Path) -> Result<bool, GitError> {
        Ok(!self
            .run(main, &["status", "--porcelain"])?
            .trim()
            .is_empty())
    }

    /// Adds `.onerig/` to the exclude file all worktrees share, once.
    pub fn ensure_excluded(&self, main: &Path) -> Result<(), GitError> {
        let listed = self.run(main, &["rev-parse", "--git-path", "info/exclude"])?;
        let path = main.join(listed.trim());
        let current = read_if_present(&path).map_err(|e| file_error(&path, e))?;
        match with_exclude_line(&current) {
            Some(updated) => write_creating_dirs(&path, &updated).map_err(|e| file_error(&path, e)),
            None => Ok(()),
        }
    }

    /// `base` is the ref the new branch starts from, such as `HEAD` or an
    /// earlier run's branch.
    pub fn create_run_worktree(
        &self,
        main: &Path,
        worktree: &Path,
        branch: &str,
        base: &str,
    ) -> Result<(), GitError> {
        let path = worktree.to_string_lossy();
        self.run(main, &["worktree", "add", "-b", branch, &path, base])
            .map(|_| ())
    }

    /// Checks `branch` out in a worktree of its own: a run whose directory
    /// went missing gets it back, and a run asked for a branch gets that one.
    /// Stale worktree records are pruned, a branch that exists is checked out
    /// again, and otherwise it is created at `base` (the run's base commit or
    /// HEAD).
    pub fn restore_run_worktree(
        &self,
        main: &Path,
        worktree: &Path,
        branch: &str,
        base: &str,
    ) -> Result<(), GitError> {
        self.check_branch_name(main, branch)?;
        self.run(main, &["worktree", "prune"]).ok();
        if self.knows_branch(main, branch)? {
            let path = worktree.to_string_lossy();
            self.run(main, &["worktree", "add", &path, branch])
                .map(|_| ())
        } else {
            self.create_run_worktree(main, worktree, branch, base)
        }
    }

    pub fn head(&self, worktree: &Path) -> Result<String, GitError> {
        Ok(self
            .run(worktree, &["rev-parse", "HEAD"])?
            .trim()
            .to_string())
    }

    /// Moves `worktree`'s checked-out branch to `hash`, discarding every
    /// change under it: `/rewind`'s one write.
    pub fn reset_hard(&self, worktree: &Path, hash: &str) -> Result<(), GitError> {
        self.run(worktree, &["reset", "--hard", hash])?;
        Ok(())
    }

    /// Removes the worktree's untracked files, `.gitignore` respected (so a
    /// build cache and `<repo>/.onerig` stay): what a forced rewind discards.
    pub fn clean_untracked(&self, worktree: &Path) -> Result<(), GitError> {
        self.run(worktree, &["clean", "-fd"])?;
        Ok(())
    }

    /// Every path `git status` reports as changed, staged or not.
    pub fn changed_paths(&self, worktree: &Path) -> Result<Vec<String>, GitError> {
        let text = self.run(
            worktree,
            &["status", "--porcelain", "--untracked-files=all"],
        )?;
        Ok(text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect())
    }

    /// One commit's message and patch, as `/diff <n>` shows it.
    pub fn show_commit(&self, worktree: &Path, hash: &str) -> Result<TaskDiff, GitError> {
        Ok(TaskDiff {
            stat: self.run(worktree, &["show", "--stat", "--format=%s", hash])?,
            diff: self.run(worktree, &["show", "--format=%s", hash])?,
        })
    }

    /// One commit's diffstat and patch, optionally filtered to one path.
    pub fn show_commit_diff(
        &self,
        worktree: &Path,
        hash: &str,
        path: Option<&str>,
    ) -> Result<TaskDiff, GitError> {
        let mut stat_args = vec!["show", "--stat", "--format=", hash];
        let mut diff_args = vec!["show", "--format=", hash];
        if let Some(file) = path {
            stat_args.extend(["--", file]);
            diff_args.extend(["--", file]);
        }
        Ok(TaskDiff {
            stat: self.run(worktree, &stat_args)?,
            diff: self.run(worktree, &diff_args)?,
        })
    }

    /// This git, staging into `index` instead of the checkout's own index.
    fn with_index(&self, index: &Path) -> Git {
        let mut git = self.clone();
        git.envs.push((
            "GIT_INDEX_FILE".into(),
            index.to_string_lossy().into_owned(),
        ));
        git
    }

    /// The tree of everything in the worktree now, new files included and
    /// ignored ones left out. It is staged in a copy of the index, so what the
    /// owner staged stays as it is.
    fn tree_now(&self, worktree: &Path) -> Result<String, GitError> {
        let git_dir = self.git_dir(worktree)?;
        let scratch = ScratchFile::in_dir(&git_dir, "index");
        copy_index(&git_dir.join("index"), &scratch.path)
            .map_err(|e| file_error(&scratch.path, e))?;
        let git = self.with_index(&scratch.path);
        git.run(worktree, &["add", "-A"])?;
        Ok(git.run(worktree, &["write-tree"])?.trim().to_string())
    }

    /// What the worktree holds now, new files included, against `base`.
    /// Nothing is staged.
    pub fn task_diff(&self, worktree: &Path, base: &str) -> Result<TaskDiff, GitError> {
        let now = self.tree_now(worktree)?;
        Ok(TaskDiff {
            stat: self.run(worktree, &["diff", "--stat", base, &now])?,
            diff: self.run(worktree, &["diff", base, &now])?,
        })
    }

    /// A commit holding the worktree as it is, uncommitted changes included,
    /// that no branch points at: what a task in the owner's checkout is
    /// compared with. A clean worktree is its own `HEAD`.
    pub fn snapshot(&self, worktree: &Path, message: &str) -> Result<String, GitError> {
        let head = self.head(worktree)?;
        let tree = self.tree_now(worktree)?;
        let committed = self.run(worktree, &["rev-parse", "HEAD^{tree}"])?;
        if committed.trim() == tree {
            return Ok(head);
        }
        let commit = self.run(
            worktree,
            &["commit-tree", &tree, "-p", &head, "-m", message],
        )?;
        Ok(commit.trim().to_string())
    }

    /// The paths two trees or commits hold differently.
    fn paths_between(
        &self,
        worktree: &Path,
        from: &str,
        to: &str,
    ) -> Result<Vec<String>, GitError> {
        let listed = self.run(
            worktree,
            &["diff", "--name-only", "--no-renames", "-z", from, to],
        )?;
        Ok(nul_separated(&listed))
    }

    /// Commits what the task changed in a checkout it shares with the owner,
    /// on the branch that is checked out. `base` is the snapshot the task
    /// started from and `head` the commit that was checked out then.
    ///
    /// Only the files that differ from the snapshot are committed, so the
    /// owner's other uncommitted changes stay uncommitted and what they staged
    /// stays staged. Commits already on the branch are never rewritten: when a
    /// worker committed everything itself, its last commit is the task's. A
    /// merge the worker resolved is finished even when it changed no file.
    pub fn commit_in_place(
        &self,
        worktree: &Path,
        base: &str,
        head: &str,
        title: &str,
    ) -> Result<Committed, GitError> {
        let now = self.tree_now(worktree)?;
        let changed = self.paths_between(worktree, base, &now)?;
        let open: HashSet<String> = self
            .paths_between(worktree, "HEAD", &now)?
            .into_iter()
            .collect();
        let paths: Vec<String> = changed
            .iter()
            .filter(|path| open.contains(*path))
            .cloned()
            .collect();
        if self.is_merging(worktree)? {
            self.commit_merge(worktree, &paths, title)?;
        } else if !paths.is_empty() {
            self.commit_paths(worktree, &paths, title)?;
        } else if changed.is_empty() || self.head(worktree)? == head {
            return Ok(Committed::Nothing);
        }
        let hash = self.run(worktree, &["rev-parse", "--short", "HEAD"])?;
        Ok(Committed::Commit(hash.trim().to_string()))
    }

    /// Commits exactly `paths` as they are in the worktree, whatever else is
    /// staged.
    fn commit_paths(&self, worktree: &Path, paths: &[String], title: &str) -> Result<(), GitError> {
        self.stage(worktree, paths)?;
        let all: Vec<&String> = paths.iter().collect();
        self.with_paths(worktree, &all, &["commit", "--only", "-m", title])
    }

    /// Git makes no partial commit during a merge, so one the worker resolved
    /// is committed whole. What the merge staged or left unresolved is taken as
    /// it is in the worktree now; the owner had nothing staged, or git would
    /// not have merged.
    fn commit_merge(&self, worktree: &Path, paths: &[String], title: &str) -> Result<(), GitError> {
        let merged = self.run(
            worktree,
            &[
                "diff",
                "--cached",
                "--name-only",
                "--no-renames",
                "-z",
                "HEAD",
            ],
        )?;
        self.stage(worktree, &nul_separated(&merged))?;
        self.stage(worktree, paths)?;
        self.run(worktree, &["commit", "-m", title]).map(|_| ())
    }

    /// Stages `paths` as they are in the worktree, deleted ones too.
    fn stage(&self, worktree: &Path, paths: &[String]) -> Result<(), GitError> {
        let (present, gone): (Vec<&String>, Vec<&String>) = paths
            .iter()
            .partition(|path| worktree.join(path).symlink_metadata().is_ok());
        self.with_paths(worktree, &present, &["add"])?;
        self.with_paths(
            worktree,
            &gone,
            &["rm", "--cached", "--force", "--quiet", "--ignore-unmatch"],
        )
    }

    /// Runs a git command on `paths`, taken literally and read from a file so
    /// that no number of them is too many for a command line.
    fn with_paths(
        &self,
        worktree: &Path,
        paths: &[&String],
        command: &[&str],
    ) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        let list = ScratchFile::in_dir(&self.git_dir(worktree)?, "paths");
        let text: String = paths.iter().map(|path| format!("{path}\0")).collect();
        std::fs::write(&list.path, text).map_err(|e| file_error(&list.path, e))?;
        let from_file = format!("--pathspec-from-file={}", list.path.display());
        let mut args = vec!["--literal-pathspecs"];
        args.extend_from_slice(command);
        args.extend_from_slice(&[&from_file, "--pathspec-file-nul"]);
        self.run(worktree, &args).map(|_| ())
    }

    /// Whether a merge is waiting to be committed.
    pub(crate) fn is_merging(&self, worktree: &Path) -> Result<bool, GitError> {
        self.check(
            worktree,
            &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"],
        )
    }

    /// Makes the task one commit on the run branch, folding in any commit a
    /// worker made and putting `HEAD` back on the branch if it was moved.
    pub fn commit_task(
        &self,
        worktree: &Path,
        branch: &str,
        base: &str,
        title: &str,
    ) -> Result<Committed, GitError> {
        let reference = format!("refs/heads/{branch}");
        self.run(worktree, &["symbolic-ref", "HEAD", &reference])?;
        self.run(worktree, &["add", "-A"])?;
        // A worker that resolved a merge and stopped leaves MERGE_HEAD in
        // place: `reset --soft` refuses mid-merge, and squashing the merge
        // into one commit would drop its second parent. Commit the merge.
        if self.is_merging(worktree)? {
            self.run(worktree, &["commit", "-m", title])?;
        } else {
            self.run(worktree, &["reset", "--soft", base])?;
            if self.check(worktree, &["diff", "--cached", "--quiet", base])? {
                return Ok(Committed::Nothing);
            }
            self.run(worktree, &["commit", "-m", title])?;
        }
        let hash = self.run(worktree, &["rev-parse", "--short", "HEAD"])?;
        Ok(Committed::Commit(hash.trim().to_string()))
    }
}

/// The paths git lists with `-z`.
fn nul_separated(listed: &str) -> Vec<String> {
    listed
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_home_is_xdg_data_home_when_it_is_set() {
        let xdg = if cfg!(windows) {
            r"C:\xdg\data"
        } else {
            "/xdg/data"
        };
        let home = data_home(Some(xdg), Some("/home/u"));

        assert_eq!(home, Some(PathBuf::from(xdg)));
    }

    #[test]
    fn data_home_falls_back_to_local_share_under_home() {
        let unset = data_home(None, Some("/home/u"));
        let empty = data_home(Some(""), Some("/home/u"));
        let relative = data_home(Some("data"), Some("/home/u"));

        assert_eq!(unset, Some(PathBuf::from("/home/u/.local/share")));
        assert_eq!(empty, unset);
        assert_eq!(relative, unset);
    }

    #[test]
    fn data_home_is_unknown_without_a_usable_variable() {
        assert_eq!(data_home(None, None), None);
        assert_eq!(data_home(Some(""), Some("")), None);
    }

    #[test]
    fn worktree_path_is_under_the_data_home_by_repo_name_and_run_id() {
        let path = worktree_path(
            Path::new("/data"),
            Path::new("/home/u/code/shop"),
            "20261123-201500-a1f3",
        );

        assert_eq!(
            path,
            PathBuf::from("/data/onerig/worktrees/shop/20261123-201500-a1f3")
        );
    }

    #[test]
    fn worktree_path_of_a_repo_without_a_name_has_no_repo_folder() {
        let path = worktree_path(Path::new("/data"), Path::new("/"), "r1");

        assert_eq!(path, PathBuf::from("/data/onerig/worktrees/r1"));
    }

    #[test]
    fn the_first_worktree_entry_is_taken_from_a_porcelain_listing() {
        let listing = "worktree /home/u/my shop\nHEAD 3f2a\nbranch refs/heads/main\n\n\
                       worktree /data/onerig/worktrees/shop/r1\nHEAD 3f2a\n";

        assert_eq!(
            first_worktree(listing),
            Some(PathBuf::from("/home/u/my shop"))
        );
        assert_eq!(first_worktree(""), None);
    }

    #[test]
    fn every_git_call_names_its_directory_and_cannot_prompt() {
        let command = Git::new().command(Path::new("/repo"), &["status"]);

        let args: Vec<_> = command.get_args().collect();
        let envs: Vec<_> = command.get_envs().collect();
        assert_eq!(command.get_program(), "git");
        assert_eq!(args, ["-C", "/repo", "status"]);
        assert!(envs.contains(&(OsStr::new("GIT_TERMINAL_PROMPT"), Some(OsStr::new("0")))));
    }

    // A hook or an alias that starts onerig exports these, and they would send
    // every command to that repository instead of the directory named.
    #[test]
    fn inherited_variables_that_name_another_repository_are_removed() {
        let command = Git::new().command(Path::new("/repo"), &["status"]);

        let envs: Vec<_> = command.get_envs().collect();
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            assert!(envs.contains(&(OsStr::new(name), None)), "{name}");
        }
    }

    #[test]
    fn a_command_line_reads_like_what_a_user_would_type() {
        let line = command_line(Path::new("/repo"), &["commit", "-m", "Add parser"]);

        assert_eq!(line, "git -C /repo commit -m Add parser");
    }

    #[test]
    fn the_exclude_line_is_appended_on_its_own_line_once() {
        assert_eq!(with_exclude_line(""), Some(".onerig/\n".into()));
        assert_eq!(with_exclude_line("*.log"), Some("*.log\n.onerig/\n".into()));
        assert_eq!(
            with_exclude_line("*.log\n"),
            Some("*.log\n.onerig/\n".into())
        );
        assert_eq!(with_exclude_line("a\n.onerig/\nb\n"), None);
    }

    #[test]
    fn strip_verbatim_drops_the_prefix_from_drive_paths_only() {
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\C:\Users\x")),
            PathBuf::from(r"C:\Users\x")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\UNC\server\share")),
            PathBuf::from(r"\\?\UNC\server\share")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from("/tmp/x")),
            PathBuf::from("/tmp/x")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"C:\x")),
            PathBuf::from(r"C:\x")
        );
    }

    // Integration tests against real repositories.

    struct Repo {
        _dir: tempfile::TempDir,
        main: PathBuf,
        git: Git,
    }

    impl Repo {
        fn git(&self, dir: &Path, args: &[&str]) -> String {
            self.git.run(dir, args).unwrap()
        }

        fn worktree(&self, name: &str) -> PathBuf {
            let path = self.main.parent().unwrap().join(name);
            self.git
                .create_run_worktree(&self.main, &path, &format!("onerig/{name}"), "HEAD")
                .unwrap();
            path
        }
    }

    /// A repository with one commit and a local identity.
    fn repo() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let main = canonical(dir.path()).unwrap().join("shop");
        std::fs::create_dir(&main).unwrap();
        let repo = Repo {
            _dir: dir,
            main,
            git: Git::isolated(),
        };
        repo.git(&repo.main, &["init", "-q", "-b", "main"]);
        repo.git(&repo.main, &["config", "user.name", "Test"]);
        repo.git(
            &repo.main,
            &["config", "user.email", "test@example.invalid"],
        );
        std::fs::write(repo.main.join("README"), "hello\n").unwrap();
        repo.git(&repo.main, &["add", "README"]);
        repo.git(&repo.main, &["commit", "-q", "-m", "first"]);
        repo
    }

    #[test]
    fn the_main_checkout_is_found_from_inside_a_linked_worktree() {
        let repo = repo();
        let worktree = repo.worktree("r1");

        assert_eq!(repo.git.main_checkout(&worktree).unwrap(), repo.main);
        assert_eq!(repo.git.main_checkout(&repo.main).unwrap(), repo.main);
    }

    // Compared as text, not as paths: a `Path` comparison ignores the
    // separator on Windows, which is what hid git's forward slashes there.
    #[test]
    fn main_checkout_writes_the_folder_as_canonical_does() {
        let repo = repo();

        let main = repo.git.main_checkout(&repo.main).unwrap();

        assert_eq!(
            main.to_string_lossy(),
            canonical(&repo.main).unwrap().to_string_lossy()
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_writes_backslashes_for_a_missing_folder() {
        assert_eq!(
            native(PathBuf::from("C:/onerig-no-such/dir")).to_string_lossy(),
            r"C:\onerig-no-such\dir"
        );
    }

    #[test]
    fn native_keeps_canonical_unless_it_failed_or_is_verbatim() {
        assert_eq!(
            native_from(
                Some(PathBuf::from("/real/repo")),
                PathBuf::from("/link/repo")
            ),
            PathBuf::from("/real/repo")
        );
        assert_eq!(
            native_from(None, PathBuf::from("/gone//repo")),
            PathBuf::from("/gone/repo")
        );
        let share = native_from(
            Some(PathBuf::from(r"\\?\UNC\server\share\repo")),
            PathBuf::from("/server/share/repo"),
        );
        assert!(!share.to_string_lossy().starts_with(r"\\?\"), "{share:?}");
    }

    #[test]
    fn preflight_needs_a_commit_and_an_identity() {
        let empty = tempfile::tempdir().unwrap();
        let git = Git::isolated();
        git.run(empty.path(), &["init", "-q"]).unwrap();
        let repo = repo();

        let no_commit = git.preflight(empty.path());
        repo.git(&repo.main, &["config", "--unset", "user.email"]);
        let no_email = repo.git.preflight(&repo.main);

        assert!(matches!(no_commit, Err(GitError::Preflight(m)) if m.contains("no commits")));
        assert!(matches!(no_email, Err(GitError::Preflight(m)) if m.contains("user.email")));
    }

    #[test]
    fn a_ready_repository_passes_preflight() {
        let repo = repo();

        assert_eq!(repo.git.preflight(&repo.main), Ok(()));
    }

    #[test]
    fn preflight_refuses_a_repository_that_tracks_a_hand_over_path() {
        for path in [".onerig/progress.md", ".onerig/handover/x.txt"] {
            let repo = repo();
            let file = repo.main.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "tracked\n").unwrap();
            repo.git(&repo.main, &["add", path]);
            repo.git(&repo.main, &["commit", "-q", "-m", "track hand-over file"]);

            let result = repo.git.preflight(&repo.main);

            assert!(
                matches!(result, Err(GitError::Preflight(ref message)) if message.contains(path)),
                "{result:?}"
            );
        }
    }

    #[test]
    fn preflight_allows_other_tracked_files_under_onerig() {
        let repo = repo();
        let path = ".onerig/config.toml";
        let file = repo.main.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "setting = true\n").unwrap();
        repo.git(&repo.main, &["add", path]);
        repo.git(&repo.main, &["commit", "-q", "-m", "track config"]);

        assert_eq!(repo.git.preflight(&repo.main), Ok(()));
    }

    #[test]
    fn an_untracked_file_makes_the_checkout_dirty() {
        let repo = repo();

        assert!(!repo.git.is_dirty(&repo.main).unwrap());
        std::fs::write(repo.main.join("new"), "x").unwrap();
        assert!(repo.git.is_dirty(&repo.main).unwrap());
    }

    #[test]
    fn the_exclude_line_is_added_once_and_hides_run_files_in_every_worktree() {
        let repo = repo();
        repo.git.ensure_excluded(&repo.main).unwrap();
        repo.git.ensure_excluded(&repo.main).unwrap();
        let worktree = repo.worktree("r1");
        let base = repo.git.head(&worktree).unwrap();
        std::fs::create_dir(worktree.join(".onerig")).unwrap();
        std::fs::write(worktree.join(".onerig/handover.md"), "note").unwrap();

        let diff = repo.git.task_diff(&worktree, &base).unwrap();

        let exclude = std::fs::read_to_string(repo.main.join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.lines().filter(|l| *l == ".onerig/").count(), 1);
        assert!(diff.diff.is_empty(), "{}", diff.diff);
    }

    #[test]
    fn the_task_diff_includes_new_files() {
        let repo = repo();
        let worktree = repo.worktree("r1");
        let base = repo.git.head(&worktree).unwrap();
        std::fs::write(worktree.join("added.txt"), "new line\n").unwrap();

        let diff = repo.git.task_diff(&worktree, &base).unwrap();

        assert!(diff.stat.contains("added.txt"));
        assert!(diff.diff.contains("+new line"));
    }

    #[test]
    fn a_task_becomes_one_commit_and_the_main_checkout_is_untouched() {
        let repo = repo();
        let main_head = repo.git.head(&repo.main).unwrap();
        let worktree = repo.worktree("r1");
        let base = repo.git.head(&worktree).unwrap();
        std::fs::write(worktree.join("a.txt"), "a\n").unwrap();

        let committed = repo
            .git
            .commit_task(&worktree, "onerig/r1", &base, "Add a")
            .unwrap();

        assert!(matches!(committed, Committed::Commit(ref hash) if !hash.is_empty()));
        assert_eq!(
            repo.git(&worktree, &["log", "-1", "--format=%s"]).trim(),
            "Add a"
        );
        assert_eq!(
            repo.git(
                &worktree,
                &["rev-list", "--count", &format!("{base}..HEAD")]
            )
            .trim(),
            "1"
        );
        assert_eq!(repo.git.head(&repo.main).unwrap(), main_head);
        assert!(!repo.git.is_dirty(&repo.main).unwrap());
    }

    #[test]
    fn a_commit_the_worker_made_is_folded_into_the_task_commit() {
        let repo = repo();
        let worktree = repo.worktree("r1");
        let base = repo.git.head(&worktree).unwrap();
        std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
        repo.git(&worktree, &["add", "a.txt"]);
        repo.git(&worktree, &["commit", "-q", "-m", "worker"]);
        std::fs::write(worktree.join("b.txt"), "b\n").unwrap();

        repo.git
            .commit_task(&worktree, "onerig/r1", &base, "Task")
            .unwrap();

        assert_eq!(
            repo.git(
                &worktree,
                &["rev-list", "--count", &format!("{base}..HEAD")]
            )
            .trim(),
            "1"
        );
        let files = repo.git(&worktree, &["show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(files.lines().collect::<Vec<_>>(), ["a.txt", "b.txt"]);
    }

    #[test]
    fn a_merge_left_staged_is_committed_as_a_merge_commit() {
        let repo = repo();
        let worktree = repo.worktree("r1");
        let base = repo.git.head(&worktree).unwrap();
        repo.git(&worktree, &["checkout", "-q", "-b", "side"]);
        std::fs::write(worktree.join("side.txt"), "side\n").unwrap();
        repo.git(&worktree, &["add", "side.txt"]);
        repo.git(&worktree, &["commit", "-q", "-m", "side"]);
        repo.git(&worktree, &["checkout", "-q", "onerig/r1"]);
        repo.git(&worktree, &["merge", "--no-commit", "--no-ff", "side"]);

        let committed = repo
            .git
            .commit_task(&worktree, "onerig/r1", &base, "Merge side")
            .unwrap();

        assert!(matches!(committed, Committed::Commit(_)));
        let parents = repo.git(&worktree, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(parents.split_whitespace().count(), 3, "{parents}");
        assert_eq!(
            repo.git(&worktree, &["log", "-1", "--format=%s"]).trim(),
            "Merge side"
        );
        assert_eq!(
            repo.git(&worktree, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/onerig/r1"
        );
        assert_eq!(repo.git(&worktree, &["status", "--porcelain"]).trim(), "");
    }

    #[test]
    fn a_task_that_changed_nothing_makes_no_commit() {
        let repo = repo();
        let worktree = repo.worktree("r1");
        let base = repo.git.head(&worktree).unwrap();

        let committed = repo
            .git
            .commit_task(&worktree, "onerig/r1", &base, "Nothing")
            .unwrap();

        assert_eq!(committed, Committed::Nothing);
        assert_eq!(repo.git.head(&worktree).unwrap(), base);
    }

    #[test]
    fn head_is_put_back_on_the_run_branch_when_a_worker_moved_it() {
        let repo = repo();
        let worktree = repo.worktree("r1");
        let base = repo.git.head(&worktree).unwrap();
        repo.git(&worktree, &["checkout", "-q", "-b", "elsewhere"]);
        std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
        repo.git(&worktree, &["add", "a.txt"]);
        repo.git(&worktree, &["commit", "-q", "-m", "worker"]);

        repo.git
            .commit_task(&worktree, "onerig/r1", &base, "Task")
            .unwrap();

        assert_eq!(
            repo.git(&worktree, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/onerig/r1"
        );
        assert_eq!(
            repo.git(&worktree, &["log", "-1", "--format=%s", "onerig/r1"])
                .trim(),
            "Task"
        );
    }

    #[test]
    fn a_failed_git_call_names_the_command_and_gives_gits_message() {
        let repo = repo();

        let error = repo.git.head(&repo.main.join("missing")).unwrap_err();

        assert!(matches!(&error, GitError::Failed { command, stderr }
            if command.ends_with("rev-parse HEAD") && !stderr.is_empty()));
    }

    #[test]
    fn main_checkout_outside_a_git_repo_explains_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let err = Git::new().main_checkout(dir.path()).unwrap_err();
        assert!(
            matches!(err, GitError::Preflight(msg) if msg.contains("not inside a git repository"))
        );
    }

    // A run in the owner's own checkout.

    /// The commit's changed files, sorted by git.
    fn files_of(repo: &Repo, commit: &str) -> Vec<String> {
        repo.git(&repo.main, &["show", "--name-only", "--format=", commit])
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_clean_checkouts_snapshot_is_its_head() {
        let repo = repo();
        let head = repo.git.head(&repo.main).unwrap();

        assert_eq!(repo.git.snapshot(&repo.main, "before").unwrap(), head);
    }

    #[test]
    fn a_snapshot_holds_uncommitted_work_and_moves_neither_branch_nor_index() {
        let repo = repo();
        let head = repo.git.head(&repo.main).unwrap();
        std::fs::write(repo.main.join("README"), "edited\n").unwrap();
        std::fs::write(repo.main.join("new.txt"), "new\n").unwrap();
        std::fs::write(repo.main.join("staged.txt"), "staged\n").unwrap();
        repo.git(&repo.main, &["add", "staged.txt"]);
        let before = repo.git(&repo.main, &["status", "--porcelain"]);

        let snapshot = repo.git.snapshot(&repo.main, "before").unwrap();

        assert_ne!(snapshot, head);
        for (path, text) in [
            ("README", "edited\n"),
            ("new.txt", "new\n"),
            ("staged.txt", "staged\n"),
        ] {
            let held = repo.git(&repo.main, &["show", &format!("{snapshot}:{path}")]);
            assert_eq!(held, text, "{path}");
        }
        assert_eq!(repo.git.head(&repo.main).unwrap(), head);
        assert_eq!(repo.git(&repo.main, &["status", "--porcelain"]), before);
        let diff = repo.git.task_diff(&repo.main, &snapshot).unwrap();
        assert_eq!(diff.diff, "", "nothing changed since the snapshot");
    }

    #[test]
    fn a_task_diff_stages_nothing_and_leaves_no_file_behind() {
        let repo = repo();
        let base = repo.git.head(&repo.main).unwrap();
        std::fs::write(repo.main.join("new.txt"), "new\n").unwrap();

        repo.git.task_diff(&repo.main, &base).unwrap();

        let status = repo.git(&repo.main, &["status", "--porcelain"]);
        assert_eq!(status, "?? new.txt\n");
        let left: Vec<_> = std::fs::read_dir(repo.main.join(".git"))
            .unwrap()
            .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
            .filter(|name| name.starts_with("onerig-"))
            .collect();
        assert_eq!(left, Vec::<String>::new());
    }

    #[test]
    fn an_edit_of_the_same_size_right_after_a_commit_is_seen() {
        let repo = repo();
        for round in 0..20 {
            let text = format!("{round:05}\n");
            std::fs::write(repo.main.join("README"), &text).unwrap();
            repo.git(&repo.main, &["commit", "-q", "-am", "round"]);
            let base = repo.git.head(&repo.main).unwrap();
            std::fs::write(repo.main.join("README"), format!("{:05}\n", round + 50)).unwrap();

            let diff = repo.git.task_diff(&repo.main, &base).unwrap();

            assert!(diff.diff.contains(&format!("+{:05}", round + 50)));
        }
    }

    #[test]
    fn only_the_tasks_files_are_committed_and_the_owners_edits_stay() {
        let repo = repo();
        for (name, text) in [("gone.txt", "x\n"), ("mine.txt", "x\n")] {
            std::fs::write(repo.main.join(name), text).unwrap();
        }
        repo.git(&repo.main, &["add", "-A"]);
        repo.git(&repo.main, &["commit", "-q", "-m", "more"]);
        std::fs::write(repo.main.join("mine.txt"), "my edit\n").unwrap();
        std::fs::write(repo.main.join("draft.txt"), "my draft\n").unwrap();
        std::fs::write(repo.main.join("staged.txt"), "my staged\n").unwrap();
        repo.git(&repo.main, &["add", "staged.txt"]);
        let head = repo.git.head(&repo.main).unwrap();
        let base = repo.git.snapshot(&repo.main, "before").unwrap();
        // The task edits, adds and deletes; read as a pattern, one name would
        // take the owner's draft along.
        std::fs::write(repo.main.join("README"), "task\n").unwrap();
        std::fs::write(repo.main.join("[d]raft.txt"), "task\n").unwrap();
        std::fs::remove_file(repo.main.join("gone.txt")).unwrap();

        let committed = repo
            .git
            .commit_in_place(&repo.main, &base, &head, "Task")
            .unwrap();

        assert!(matches!(committed, Committed::Commit(ref hash) if !hash.is_empty()));
        assert_eq!(
            files_of(&repo, "HEAD"),
            ["README", "[d]raft.txt", "gone.txt"]
        );
        assert_eq!(
            repo.git(&repo.main, &["log", "-2", "--format=%s"]),
            "Task\nmore\n"
        );
        assert_eq!(
            repo.git(&repo.main, &["status", "--porcelain"]),
            " M mine.txt\nA  staged.txt\n?? draft.txt\n"
        );
    }

    #[test]
    fn a_file_the_worker_removed_from_the_index_is_committed_as_deleted() {
        let repo = repo();
        let head = repo.git.head(&repo.main).unwrap();
        repo.git(&repo.main, &["rm", "-q", "README"]);

        let committed = repo
            .git
            .commit_in_place(&repo.main, &head, &head, "Drop it")
            .unwrap();

        assert!(matches!(committed, Committed::Commit(_)));
        assert_eq!(files_of(&repo, "HEAD"), ["README"]);
        assert!(!repo.git.is_dirty(&repo.main).unwrap());
    }

    #[test]
    fn a_task_that_changed_nothing_commits_nothing_in_place() {
        let repo = repo();
        std::fs::write(repo.main.join("draft.txt"), "my draft\n").unwrap();
        let head = repo.git.head(&repo.main).unwrap();
        let base = repo.git.snapshot(&repo.main, "before").unwrap();

        let committed = repo
            .git
            .commit_in_place(&repo.main, &base, &head, "Task")
            .unwrap();

        assert_eq!(committed, Committed::Nothing);
        assert_eq!(repo.git.head(&repo.main).unwrap(), head);
    }

    // On the owner's branch nothing is folded: `reset --soft` could take in
    // commits the owner made while the task ran.
    #[test]
    fn commits_made_while_the_task_ran_are_kept_as_they_are() {
        let repo = repo();
        let head = repo.git.head(&repo.main).unwrap();
        std::fs::write(repo.main.join("a.txt"), "a\n").unwrap();
        repo.git(&repo.main, &["add", "a.txt"]);
        repo.git(&repo.main, &["commit", "-q", "-m", "worker"]);
        let worker = repo.git(&repo.main, &["rev-parse", "--short", "HEAD"]);

        let all_committed = repo
            .git
            .commit_in_place(&repo.main, &head, &head, "Task")
            .unwrap();
        std::fs::write(repo.main.join("b.txt"), "b\n").unwrap();
        repo.git
            .commit_in_place(&repo.main, &head, &head, "Task")
            .unwrap();

        assert_eq!(
            all_committed,
            Committed::Commit(worker.trim().to_string()),
            "the worker's own commit is the task's"
        );
        assert_eq!(
            repo.git(&repo.main, &["log", "--format=%s"]),
            "Task\nworker\nfirst\n"
        );
    }

    /// A repository whose main checkout stopped in a merge with a conflict in
    /// README, and the commit it was on.
    fn repo_in_a_conflict() -> (Repo, String) {
        let repo = repo();
        repo.git(&repo.main, &["switch", "-q", "-c", "side"]);
        std::fs::write(repo.main.join("README"), "side\n").unwrap();
        std::fs::write(repo.main.join("side.txt"), "side\n").unwrap();
        repo.git(&repo.main, &["add", "-A"]);
        repo.git(&repo.main, &["commit", "-q", "-m", "side"]);
        repo.git(&repo.main, &["switch", "-q", "main"]);
        std::fs::write(repo.main.join("README"), "main\n").unwrap();
        repo.git(&repo.main, &["commit", "-q", "-am", "main"]);
        let head = repo.git.head(&repo.main).unwrap();
        assert!(repo.git.run(&repo.main, &["merge", "side"]).is_err());
        (repo, head)
    }

    #[test]
    fn a_merge_resolved_to_the_branchs_own_files_is_still_committed() {
        for staged in [false, true] {
            let (repo, head) = repo_in_a_conflict();
            std::fs::write(repo.main.join("README"), "main\n").unwrap();
            std::fs::remove_file(repo.main.join("side.txt")).unwrap();
            if staged {
                repo.git(&repo.main, &["add", "-A"]);
            }

            let committed = repo
                .git
                .commit_in_place(&repo.main, &head, &head, "Merge side")
                .unwrap();

            assert!(matches!(committed, Committed::Commit(_)), "{staged}");
            let parents = repo.git(&repo.main, &["log", "-1", "--format=%P"]);
            assert_eq!(parents.split_whitespace().count(), 2, "{parents}");
            assert!(!repo.git.is_merging(&repo.main).unwrap());
            assert!(!repo.git.is_dirty(&repo.main).unwrap());
        }
    }

    #[test]
    fn a_merge_resolved_in_place_keeps_both_parents() {
        let (repo, head) = repo_in_a_conflict();
        std::fs::write(repo.main.join("README"), "both\n").unwrap();

        repo.git
            .commit_in_place(&repo.main, &head, &head, "Merge side")
            .unwrap();

        let parents = repo.git(&repo.main, &["log", "-1", "--format=%P"]);
        assert_eq!(parents.split_whitespace().count(), 2, "{parents}");
        assert!(!repo.git.is_dirty(&repo.main).unwrap());
    }

    #[test]
    fn switch_to_takes_an_existing_branch_or_starts_a_new_one_here() {
        let repo = repo();
        let first = repo.git.head(&repo.main).unwrap();
        repo.git(&repo.main, &["branch", "old"]);
        std::fs::write(repo.main.join("a.txt"), "a\n").unwrap();
        repo.git(&repo.main, &["add", "-A"]);
        repo.git(&repo.main, &["commit", "-q", "-m", "second"]);
        let second = repo.git.head(&repo.main).unwrap();
        std::fs::write(repo.main.join("draft.txt"), "mine\n").unwrap();

        repo.git.switch_to(&repo.main, "main").unwrap();
        assert_eq!(repo.git.head(&repo.main).unwrap(), second);
        // `feat/x` must not be taken for the branch `feat`.
        repo.git.switch_to(&repo.main, "feat/x").unwrap();
        assert_eq!(repo.git.head(&repo.main).unwrap(), second);
        repo.git.switch_to(&repo.main, "old").unwrap();

        assert_eq!(repo.git.head(&repo.main).unwrap(), first);
        assert_eq!(
            repo.git.current_branch(&repo.main).unwrap().as_deref(),
            Some("old")
        );
        assert!(repo.main.join("draft.txt").exists(), "changes come along");
    }

    #[test]
    fn switch_to_follows_a_branch_only_a_remote_has() {
        let repo = repo();
        let clone = repo.main.parent().unwrap().join("clone");
        repo.git(&repo.main, &["branch", "fix/remote"]);
        let parent = repo.main.parent().unwrap().to_path_buf();
        repo.git(&parent, &["clone", "-q", "shop", "clone"]);

        repo.git.switch_to(&clone, "fix/remote").unwrap();

        assert_eq!(
            repo.git(&clone, &["rev-parse", "--abbrev-ref", "@{upstream}"])
                .trim(),
            "origin/fix/remote"
        );
    }

    #[test]
    fn a_name_git_would_not_take_is_refused_before_it_is_used() {
        let repo = repo();

        for name in ["-f", "--orphan", "a b", "", "a..b", "@{-1}"] {
            let refused = repo.git.switch_to(&repo.main, name);
            assert!(
                matches!(refused, Err(GitError::Preflight(ref m)) if m.contains("branch name")),
                "{name}: {refused:?}"
            );
        }
        assert_eq!(
            repo.git.current_branch(&repo.main).unwrap().as_deref(),
            Some("main")
        );
    }

    #[test]
    fn names_branch_wants_the_whole_name() {
        assert!(names_branch("refs/heads/feat\n", "feat"));
        assert!(names_branch("refs/remotes/origin/feat/x\n", "feat/x"));
        assert!(!names_branch("refs/heads/feat/x\n", "feat"));
        assert!(!names_branch("refs/remotes/origin/feat/x\n", "x"));
        assert!(!names_branch("", "feat"));
    }

    #[test]
    fn a_detached_head_has_no_current_branch() {
        let repo = repo();
        repo.git(&repo.main, &["checkout", "-q", "--detach"]);

        assert_eq!(repo.git.current_branch(&repo.main).unwrap(), None);
        let error = repo.git.current_branch(&repo.main.join("no")).unwrap_err();
        assert!(matches!(error, GitError::Failed { .. }));
    }

    #[test]
    fn a_checkout_is_found_by_folder_and_by_branch() {
        let repo = repo();
        let worktree = repo.worktree("r1");
        std::fs::create_dir(worktree.join("sub")).unwrap();

        assert_eq!(
            repo.git.checkout(&worktree.join("sub")).unwrap(),
            canonical(&worktree).unwrap()
        );
        assert_eq!(repo.git.checkout(&repo.main).unwrap(), repo.main);
        assert_eq!(
            repo.git.checkout_of(&repo.main, "onerig/r1").unwrap(),
            Some(canonical(&worktree).unwrap())
        );
        assert_eq!(repo.git.checkout_of(&repo.main, "r1").unwrap(), None);
        assert_ne!(
            repo.git.checkout_lock(&repo.main).unwrap(),
            repo.git.checkout_lock(&worktree).unwrap(),
            "each checkout has a lock of its own"
        );
        std::fs::remove_dir_all(&worktree).unwrap();
        assert_eq!(
            repo.git.checkout_of(&repo.main, "onerig/r1").unwrap(),
            None,
            "a deleted folder is no checkout"
        );
    }

    /// A repo whose latest commit adds `a.txt` and `b.txt`.
    fn repo_with_two_files() -> (Repo, String) {
        let repo = repo();
        std::fs::write(repo.main.join("a.txt"), "a\n").unwrap();
        std::fs::write(repo.main.join("b.txt"), "b\n").unwrap();
        repo.git(&repo.main, &["add", "-A"]);
        repo.git(&repo.main, &["commit", "-q", "-m", "two files"]);
        let hash = repo.git.head(&repo.main).unwrap();
        (repo, hash)
    }

    #[test]
    fn show_commit_diff_reads_the_whole_commit() {
        let (repo, hash) = repo_with_two_files();

        let shown = repo.git.show_commit_diff(&repo.main, &hash, None).unwrap();

        assert!(shown.stat.contains("a.txt"), "{}", shown.stat);
        assert!(shown.stat.contains("b.txt"), "{}", shown.stat);
        assert!(shown.diff.contains("+a"), "{}", shown.diff);
        assert!(shown.diff.contains("+b"), "{}", shown.diff);
        assert!(!shown.stat.contains("two files"), "{}", shown.stat);
    }

    #[test]
    fn show_commit_diff_filters_to_one_touched_file() {
        let (repo, hash) = repo_with_two_files();

        let shown = repo
            .git
            .show_commit_diff(&repo.main, &hash, Some("a.txt"))
            .unwrap();

        assert!(shown.stat.contains("a.txt"), "{}", shown.stat);
        assert!(!shown.stat.contains("b.txt"), "{}", shown.stat);
        assert!(shown.diff.contains("+a"), "{}", shown.diff);
        assert!(!shown.diff.contains("+b"), "{}", shown.diff);
    }

    #[test]
    fn show_commit_diff_of_an_untouched_file_is_empty() {
        let (repo, hash) = repo_with_two_files();

        let shown = repo
            .git
            .show_commit_diff(&repo.main, &hash, Some("untouched.txt"))
            .unwrap();

        assert!(shown.stat.is_empty(), "{}", shown.stat);
        assert!(shown.diff.is_empty(), "{}", shown.diff);
    }
}
