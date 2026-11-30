//! A private history for a folder that is not a git repository, kept out of
//! the folder under the data home.

use std::path::{Path, PathBuf};

use crate::store::{Lock, LockError};
use crate::worktree::{Git, GitError};

/// The most files a snapshot may hold.
pub const MAX_FILES: usize = 10_000;
/// The most bytes a snapshot may hold.
pub const MAX_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ShadowError {
    #[error(
        "onerig will not run in {0}: use a project folder, not the home directory or a filesystem root"
    )]
    WrongPlace(PathBuf),
    #[error(
        "the folder holds {files} files ({bytes} bytes) to snapshot, over the limit of 10000 files or 200 MB; run 'git init' there or use a smaller folder"
    )]
    TooBig { files: usize, bytes: u64 },
    #[error(
        "the folder contains git repositories ({0}); their files cannot be snapshotted, so run onerig inside one of them"
    )]
    Nested(String),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error("cannot prepare the snapshot history: {0}")]
    Io(String),
}

/// 64-bit FNV-1a, stable across Rust versions and processes.
pub fn stable_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// `<data home>/onerig/shadow/<folder name, or root>-<8 hex digits>`; the hash
/// of the path keeps two folders with the same name apart.
pub fn history_dir(data_home: &Path, folder: &Path) -> PathBuf {
    let name = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".to_string());
    let hash = format!(
        "{:016x}",
        stable_hash(folder.as_os_str().as_encoded_bytes())
    );
    data_home
        .join("onerig")
        .join("shadow")
        .join(format!("{name}-{}", &hash[..8]))
}

/// The home directory and a filesystem root have no project to snapshot.
pub fn refuse_wrong_place(folder: &Path, home: Option<&Path>) -> Result<(), ShadowError> {
    if home == Some(folder) || folder.parent().is_none() {
        return Err(ShadowError::WrongPlace(folder.to_path_buf()));
    }
    Ok(())
}

/// Stages the whole folder as it is and writes it as a commit whose parent is
/// the current head, then points `reference` at the commit. `HEAD` and the
/// branch it names stay where they are; only `reference` moves. Returns the
/// commit id.
pub fn save_folder(
    git: &Git,
    folder: &Path,
    reference: &str,
    message: &str,
) -> Result<String, GitError> {
    git.run(folder, &["add", "-A"])?;
    let tree = git.run(folder, &["write-tree"])?;
    let parent = git.run(folder, &["rev-parse", "HEAD"])?;
    let commit = git.run(
        folder,
        &[
            "commit-tree",
            tree.trim(),
            "-p",
            parent.trim(),
            "-m",
            message,
        ],
    )?;
    let commit = commit.trim().to_string();
    git.run(folder, &["update-ref", reference, &commit])?;
    Ok(commit)
}

/// The history for one folder, driven through `git` with the folder as its
/// work tree.
#[derive(Debug, Clone)]
pub struct Shadow {
    pub folder: PathBuf,
    pub git_dir: PathBuf,
    pub git: Git,
}

impl Shadow {
    /// Opens the folder's history, creating it on first use.
    pub fn open(data_home: &Path, folder: &Path) -> Result<Shadow, ShadowError> {
        let git_dir = history_dir(data_home, folder);
        let empty_config = data_home
            .join("onerig")
            .join("shadow")
            .join("empty.gitconfig");
        create_empty_file(&empty_config)?;
        let git = Git::shadow(folder, &git_dir, &empty_config);
        let shadow = Shadow {
            folder: folder.to_path_buf(),
            git_dir,
            git,
        };
        shadow.initialize()?;
        Ok(shadow)
    }

    /// Takes the folder lock for one run, clearing a lock an earlier run left.
    pub fn lock(&self) -> Result<Lock, ShadowError> {
        let lock = Lock::acquire_file(self.git_dir.join("onerig.lock"))?;
        self.remove_index_lock()?;
        Ok(lock)
    }

    /// Refuses a folder whose snapshot would be too large.
    pub fn check_size(&self, max_files: usize, max_bytes: u64) -> Result<(), ShadowError> {
        let listed = self.git.run(
            &self.folder,
            &[
                "ls-files",
                "--others",
                "--cached",
                "--exclude-standard",
                "-z",
            ],
        )?;
        let mut files = 0;
        let mut bytes = 0;
        for entry in listed.split('\0').filter(|entry| !entry.is_empty()) {
            files += 1;
            bytes += self.size_of(entry);
        }
        if files > max_files || bytes > max_bytes {
            return Err(ShadowError::TooBig { files, bytes });
        }
        Ok(())
    }

    /// Stages the whole folder and refuses nested repositories.
    pub fn stage(&self) -> Result<(), ShadowError> {
        self.git.run(&self.folder, &["add", "-A"])?;
        let nested = self.nested_repositories()?;
        if nested.is_empty() {
            return Ok(());
        }
        Err(ShadowError::Nested(nested.join(", ")))
    }

    /// Commits the staged folder as `message` on `branch` and returns the hash.
    pub fn commit_on(&self, branch: &str, message: &str) -> Result<String, ShadowError> {
        self.move_head_to(branch)?;
        self.git.run(
            &self.folder,
            &["commit", "--quiet", "--allow-empty", "-m", message],
        )?;
        let head = self.git.run(&self.folder, &["rev-parse", "HEAD"])?;
        Ok(head.trim().to_string())
    }

    /// Stages and commits the whole folder as `message` on `branch`.
    pub fn snapshot(&self, branch: &str, message: &str) -> Result<String, ShadowError> {
        self.stage()?;
        self.commit_on(branch, message)
    }

    fn initialize(&self) -> Result<(), ShadowError> {
        if !self.git_dir.join("HEAD").exists() {
            create_dir(&self.git_dir)?;
            self.git.run(&self.folder, &["init", "--quiet"])?;
        }
        let info = self.git_dir.join("info");
        create_dir(&info)?;
        write_file(&info.join("exclude"), ".onerig/\n")
    }

    fn remove_index_lock(&self) -> Result<(), ShadowError> {
        let path = self.git_dir.join("index.lock");
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ShadowError::Io(format!(
                "cannot remove {}: {e}",
                path.display()
            ))),
        }
    }

    fn size_of(&self, entry: &str) -> u64 {
        std::fs::symlink_metadata(self.folder.join(entry))
            .map(|metadata| metadata.len())
            .unwrap_or(0)
    }

    /// Paths of the staged gitlinks, which are nested repositories.
    fn nested_repositories(&self) -> Result<Vec<String>, ShadowError> {
        let listed = self.git.run(&self.folder, &["ls-files", "-s"])?;
        let mut nested: Vec<String> = listed
            .lines()
            .filter(|line| line.starts_with("160000 "))
            .filter_map(|line| line.split_once('\t').map(|(_, path)| path.to_string()))
            .collect();
        nested.sort();
        Ok(nested)
    }

    /// Starts `branch` at the current head and points the head at it.
    fn move_head_to(&self, branch: &str) -> Result<(), ShadowError> {
        let has_head = self
            .git
            .check(&self.folder, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
        if has_head {
            self.git.run(&self.folder, &["branch", branch])?;
        }
        let reference = format!("refs/heads/{branch}");
        self.git
            .run(&self.folder, &["symbolic-ref", "HEAD", &reference])?;
        Ok(())
    }
}

fn create_dir(path: &Path) -> Result<(), ShadowError> {
    std::fs::create_dir_all(path)
        .map_err(|e| ShadowError::Io(format!("cannot create {}: {e}", path.display())))
}

fn write_file(path: &Path, text: &str) -> Result<(), ShadowError> {
    std::fs::write(path, text)
        .map_err(|e| ShadowError::Io(format!("cannot write {}: {e}", path.display())))
}

fn create_empty_file(path: &Path) -> Result<(), ShadowError> {
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    if !path.exists() {
        write_file(path, "")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::LockError;
    use std::path::{Path, PathBuf};

    struct Case {
        _home_dir: tempfile::TempDir,
        home: PathBuf,
        _folder_dir: tempfile::TempDir,
        folder: PathBuf,
    }

    fn case() -> Case {
        let home_dir = tempfile::tempdir().unwrap();
        let folder_dir = tempfile::tempdir().unwrap();
        Case {
            home: crate::worktree::canonical(home_dir.path()).unwrap(),
            folder: crate::worktree::canonical(folder_dir.path()).unwrap(),
            _home_dir: home_dir,
            _folder_dir: folder_dir,
        }
    }

    /// Git in the nested repository, with an identity of its own.
    fn plain_git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn stable_hash_is_64_bit_fnv1a() {
        assert_eq!(stable_hash(b""), 0xcbf29ce484222325);
        assert_eq!(stable_hash(b"a"), 0xaf63dc4c8601ec8c);
    }

    #[test]
    fn history_dir_is_under_the_data_home_by_folder_name_and_path_hash() {
        let dir = history_dir(Path::new("/data"), Path::new("/home/u/notes"));

        assert_eq!(dir.parent(), Some(Path::new("/data/onerig/shadow")));
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("notes-"), "{name}");
        let hash = name.trim_start_matches("notes-");
        assert_eq!(hash.len(), 8);
        assert!(
            hash.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_uppercase())
        );
        assert_ne!(
            dir,
            history_dir(Path::new("/data"), Path::new("/home/u/other"))
        );
    }

    #[test]
    fn open_creates_the_history_with_the_exclude_line() {
        let case = case();

        let shadow = Shadow::open(&case.home, &case.folder).unwrap();

        assert_eq!(shadow.git_dir, history_dir(&case.home, &case.folder));
        assert_eq!(shadow.folder, case.folder);
        assert!(shadow.git_dir.join("HEAD").exists());
        assert!(case.home.join("onerig/shadow/empty.gitconfig").exists());
        assert_eq!(
            std::fs::read_to_string(shadow.git_dir.join("info/exclude")).unwrap(),
            ".onerig/\n"
        );
    }

    #[test]
    fn snapshot_commits_a_file_and_returns_the_head_hash() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        std::fs::write(case.folder.join("note.txt"), "hello\n").unwrap();

        let hash = shadow.snapshot("onerig/r1", "before run r1").unwrap();

        let head = shadow.git.must(&case.folder, &["rev-parse", "HEAD"]);
        assert_eq!(head.trim(), hash);
        let listed = shadow.git.must(&case.folder, &["ls-files"]);
        assert_eq!(listed.lines().collect::<Vec<_>>(), ["note.txt"]);
    }

    #[test]
    fn files_under_onerig_are_not_snapshotted() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        std::fs::write(case.folder.join("note.txt"), "hello\n").unwrap();
        std::fs::create_dir(case.folder.join(".onerig")).unwrap();
        std::fs::write(case.folder.join(".onerig/handover.md"), "note\n").unwrap();

        shadow.snapshot("onerig/r1", "before run r1").unwrap();

        let listed = shadow.git.must(&case.folder, &["ls-files"]);
        assert_eq!(listed.lines().collect::<Vec<_>>(), ["note.txt"]);
    }

    #[test]
    fn a_second_snapshot_on_another_branch_keeps_the_first_branch() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        std::fs::write(case.folder.join("a.txt"), "a\n").unwrap();
        shadow.snapshot("onerig/r1", "before run r1").unwrap();
        std::fs::write(case.folder.join("b.txt"), "b\n").unwrap();

        shadow.snapshot("onerig/r2", "before run r2").unwrap();

        let first = shadow
            .git
            .must(&case.folder, &["ls-tree", "--name-only", "onerig/r1"]);
        let second = shadow
            .git
            .must(&case.folder, &["ls-tree", "--name-only", "onerig/r2"]);
        assert_eq!(first.lines().collect::<Vec<_>>(), ["a.txt"]);
        assert_eq!(second.lines().collect::<Vec<_>>(), ["a.txt", "b.txt"]);
        assert_eq!(
            shadow
                .git
                .must(&case.folder, &["log", "-1", "--format=%s", "onerig/r1"])
                .trim(),
            "before run r1"
        );
    }

    #[test]
    fn the_task_diff_against_a_snapshot_shows_the_change() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        std::fs::write(case.folder.join("note.txt"), "hello\n").unwrap();
        let start = shadow.snapshot("onerig/r1", "before run r1").unwrap();
        std::fs::write(case.folder.join("note.txt"), "hello again\n").unwrap();

        let diff = shadow.git.task_diff(&case.folder, &start).unwrap();

        assert!(diff.stat.contains("note.txt"), "{}", diff.stat);
        assert!(diff.diff.contains("+hello again"), "{}", diff.diff);
    }

    #[test]
    fn the_commit_author_and_committer_are_onerig() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        std::fs::write(case.folder.join("note.txt"), "hello\n").unwrap();

        shadow.snapshot("onerig/r1", "before run r1").unwrap();

        let log = shadow
            .git
            .must(&case.folder, &["log", "-1", "--format=%an %ae %cn %ce"]);
        assert_eq!(
            log.trim(),
            "onerig onerig@localhost onerig onerig@localhost"
        );
    }

    #[test]
    fn check_size_refuses_too_many_files() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        std::fs::write(case.folder.join("a.txt"), "a\n").unwrap();
        std::fs::write(case.folder.join("b.txt"), "b\n").unwrap();

        let error = shadow.check_size(1, MAX_BYTES).unwrap_err();

        assert!(
            matches!(error, ShadowError::TooBig { files: 2, .. }),
            "{error:?}"
        );
        assert!(shadow.check_size(MAX_FILES, MAX_BYTES).is_ok());
    }

    #[test]
    fn refuse_wrong_place_names_the_home_and_a_root() {
        let case = case();

        assert!(matches!(
            refuse_wrong_place(&case.home, Some(&case.home)),
            Err(ShadowError::WrongPlace(_))
        ));
        assert!(matches!(
            refuse_wrong_place(Path::new("/"), Some(&case.home)),
            Err(ShadowError::WrongPlace(_))
        ));
        assert!(refuse_wrong_place(&case.folder, Some(&case.home)).is_ok());
    }

    #[test]
    fn a_nested_repository_is_refused_and_named() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        let nested = case.folder.join("sub");
        std::fs::create_dir(&nested).unwrap();
        plain_git(&nested, &["init", "--quiet"]);
        std::fs::write(nested.join("inner.txt"), "inner\n").unwrap();
        plain_git(&nested, &["add", "inner.txt"]);
        plain_git(&nested, &["commit", "--quiet", "-m", "inner"]);

        let error = shadow.snapshot("onerig/r1", "before run r1").unwrap_err();

        assert!(
            matches!(error, ShadowError::Nested(ref paths) if paths == "sub"),
            "{error:?}"
        );
        assert!(
            !shadow
                .git
                .check(&case.folder, &["rev-parse", "--verify", "--quiet", "HEAD"])
                .unwrap(),
            "a refused snapshot must not commit"
        );
    }

    #[test]
    fn a_second_lock_is_held() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        let first = shadow.lock().unwrap();

        let second = shadow.lock();

        assert!(matches!(
            second,
            Err(ShadowError::Lock(LockError::Held { .. }))
        ));
        drop(first);
        // Other tests fork children in parallel; a child between fork and exec
        // briefly holds a copy of the descriptor, and with it the lock.
        let reacquired = (0..200).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            shadow.lock().is_ok()
        });
        assert!(reacquired);
    }

    #[test]
    fn a_leftover_index_lock_is_removed_by_lock() {
        let case = case();
        let shadow = Shadow::open(&case.home, &case.folder).unwrap();
        let index_lock = shadow.git_dir.join("index.lock");
        std::fs::write(&index_lock, "").unwrap();

        let _lock = shadow.lock().unwrap();

        assert!(!index_lock.exists());
    }
}
