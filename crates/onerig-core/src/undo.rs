//! Puts a plain folder back as it was before its latest onerig run.

use std::path::{Path, PathBuf};

use crate::shadow::{self, Shadow, ShadowError};
use crate::store::{self, State, StoreError};
use crate::worktree::{Git, GitError};

#[derive(Debug, thiserror::Error)]
pub enum UndoError {
    #[error(
        "onerig undo is for folders that are not git repositories; a run in a repository left its work in commits, so use /rewind in the chat or git revert instead"
    )]
    GitRun,
    #[error("no onerig run with a snapshot was found in this folder")]
    NoRun,
    #[error(transparent)]
    Shadow(#[from] ShadowError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Git(#[from] GitError),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct UndoReport {
    pub run_id: String,
    pub restored: Vec<String>,
    pub removed: Vec<String>,
    pub left: Vec<String>,
}

impl UndoReport {
    /// True when the folder itself changed back: a file was restored or removed.
    pub fn undid_anything(&self) -> bool {
        !self.restored.is_empty() || !self.removed.is_empty()
    }
}

pub fn undo_latest(data_home: &Path, cwd: &Path, git: &Git) -> Result<UndoReport, UndoError> {
    let (folder, state) = find_plain_run(git, cwd)?;
    let shadow = Shadow::open(data_home, &folder)?;
    let _lock = shadow.lock()?;
    undo_run(&shadow, &folder, &state)
}

fn find_plain_run(git: &Git, cwd: &Path) -> Result<(PathBuf, State), UndoError> {
    let (folder, is_git) = git.workspace(cwd)?;
    if is_git {
        return Err(UndoError::GitRun);
    }
    let Some(state) = store::latest_plain_run(&folder)? else {
        return Err(UndoError::NoRun);
    };
    Ok((folder, state))
}

fn undo_run(shadow: &Shadow, folder: &Path, state: &State) -> Result<UndoReport, UndoError> {
    let commit = shadow::save_folder(
        &shadow.git,
        folder,
        &format!("refs/onerig/undo-{}", state.run_id),
        &format!("before undo of {}", state.run_id),
    )?;
    let left = left_at(shadow, folder, state)?;
    let mut report = UndoReport {
        run_id: state.run_id.clone(),
        ..UndoReport::default()
    };
    for path in changed_paths(shadow, folder, &state.shadow_start, &left)? {
        undo_path(shadow, folder, state, &left, &commit, &path, &mut report)?;
    }
    Ok(report)
}

/// The commit holding what the run last left in the folder: the record of its
/// final attempt when there is one, otherwise the tip of its shadow branch.
fn left_at(shadow: &Shadow, folder: &Path, state: &State) -> Result<String, UndoError> {
    let left = format!("refs/onerig/left-{}", state.run_id);
    if shadow
        .git
        .check(folder, &["rev-parse", "--verify", "--quiet", &left])?
    {
        return Ok(left);
    }
    Ok(format!("refs/heads/{}", state.shadow_branch))
}

fn changed_paths(
    shadow: &Shadow,
    folder: &Path,
    start: &str,
    tip: &str,
) -> Result<Vec<String>, UndoError> {
    let listed = shadow.git.run(
        folder,
        &["diff", "--name-only", "--no-renames", "-z", start, tip],
    )?;
    Ok(listed
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect())
}

/// The object id `commit` holds for `path`, or `None` when it holds no such path.
fn blob_at(
    shadow: &Shadow,
    folder: &Path,
    commit: &str,
    path: &str,
) -> Result<Option<String>, UndoError> {
    let listed = shadow
        .git
        .run(folder, &["ls-tree", "-z", commit, "--", path])?;
    Ok(listed
        .split('\0')
        .find(|entry| !entry.is_empty())
        .and_then(|entry| entry.split('\t').next())
        .and_then(|meta| meta.split_whitespace().nth(2))
        .map(str::to_string))
}

fn undo_path(
    shadow: &Shadow,
    folder: &Path,
    state: &State,
    left: &str,
    commit: &str,
    path: &str,
    report: &mut UndoReport,
) -> Result<(), UndoError> {
    if blob_at(shadow, folder, left, path)? != blob_at(shadow, folder, commit, path)? {
        report.left.push(path.to_string());
        return Ok(());
    }
    match blob_at(shadow, folder, &state.shadow_start, path)? {
        Some(_) => {
            shadow
                .git
                .run(folder, &["checkout", &state.shadow_start, "--", path])?;
            report.restored.push(path.to_string());
        }
        None => {
            remove_if_present(&folder.join(path))?;
            report.removed.push(path.to_string());
        }
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), UndoError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(store::io_error(path, e).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::shadow::Shadow;
    use crate::store::{LaneMark, Phase, RunDir, STATE_VERSION, State};

    struct Case {
        _home_dir: tempfile::TempDir,
        home: PathBuf,
        _folder_dir: tempfile::TempDir,
        folder: PathBuf,
        shadow: Shadow,
    }

    fn case() -> Case {
        let home_dir = tempfile::tempdir().unwrap();
        let folder_dir = tempfile::tempdir().unwrap();
        let home = crate::worktree::canonical(home_dir.path()).unwrap();
        let folder = crate::worktree::canonical(folder_dir.path()).unwrap();
        let shadow = Shadow::open(&home, &folder).unwrap();
        Case {
            _home_dir: home_dir,
            home,
            _folder_dir: folder_dir,
            folder,
            shadow,
        }
    }

    fn read(case: &Case, name: &str) -> String {
        std::fs::read_to_string(case.folder.join(name)).unwrap()
    }

    fn state(folder: &Path, start: &str) -> State {
        State {
            v: STATE_VERSION,
            run_id: "r1".into(),
            goal: "g".into(),
            updated_at: 1,
            repo: folder.to_path_buf(),
            worktree: folder.to_path_buf(),
            branch: String::new(),
            in_place: false,
            branch_given: false,
            shadow_branch: "onerig/r1".into(),
            shadow_start: start.into(),
            phase: Phase::Done,
            paused: None,
            task_index: None,
            task_base: None,
            task_head: None,
            attempt: None,
            attempts_used: 0,
            lane: None,
            unknown_streak: 0,
            skipped: vec![],
            last_end: None,
            approved: false,
            issues: vec![],
            revised_diff: None,
            last_output_tail: String::new(),
            last_steps: Vec::new(),
            session: None,
            last_worker_session: None,
            job_seq: 0,
            lanes: BTreeMap::<String, LaneMark>::new(),
            usage: BTreeMap::new(),
            cost_allowance_micros: None,
            run_roles: None,
            run_profile: None,
            kibitz: None,
            base_commit: None,
            worktree_ready: false,
        }
    }

    /// Builds the folder exactly as a plain-folder run leaves it: a start
    /// snapshot, a task commit that changes a.txt, adds c.txt and deletes
    /// b.txt, and the run's state.
    fn run_r1(case: &Case) {
        std::fs::write(case.folder.join("a.txt"), "one").unwrap();
        std::fs::write(case.folder.join("b.txt"), "keep").unwrap();
        let start = case.shadow.snapshot("onerig/r1", "before run r1").unwrap();
        std::fs::write(case.folder.join("a.txt"), "two").unwrap();
        std::fs::write(case.folder.join("c.txt"), "new").unwrap();
        std::fs::remove_file(case.folder.join("b.txt")).unwrap();
        case.shadow.git.must(&case.folder, &["add", "-A"]);
        case.shadow
            .git
            .must(&case.folder, &["commit", "-q", "-m", "Task 1"]);
        RunDir::create(&case.folder, "r1")
            .unwrap()
            .write_state(&state(&case.folder, &start))
            .unwrap();
    }

    /// The same run, but the edits of its last attempt were never committed to
    /// the branch: they live only in the ref a later undo reads.
    fn run_r1_left_only(case: &Case) {
        std::fs::write(case.folder.join("a.txt"), "one").unwrap();
        std::fs::write(case.folder.join("b.txt"), "keep").unwrap();
        let start = case.shadow.snapshot("onerig/r1", "before run r1").unwrap();
        std::fs::write(case.folder.join("a.txt"), "two").unwrap();
        std::fs::write(case.folder.join("c.txt"), "new").unwrap();
        std::fs::remove_file(case.folder.join("b.txt")).unwrap();
        crate::shadow::save_folder(
            &case.shadow.git,
            &case.folder,
            "refs/onerig/left-r1",
            "after attempt of run r1",
        )
        .unwrap();
        let left = case.shadow.git.must(
            &case.folder,
            &["ls-tree", "--name-only", "refs/onerig/left-r1"],
        );
        assert!(left.lines().any(|path| path == "c.txt"), "{left}");
        RunDir::create(&case.folder, "r1")
            .unwrap()
            .write_state(&state(&case.folder, &start))
            .unwrap();
    }

    #[test]
    fn undo_restores_edits_the_last_attempt_never_committed() {
        let case = case();
        run_r1_left_only(&case);

        let report = undo_latest(&case.home, &case.folder, &Git::isolated()).unwrap();

        assert_eq!(report.run_id, "r1");
        let mut restored = report.restored.clone();
        restored.sort();
        assert_eq!(restored, ["a.txt", "b.txt"]);
        assert_eq!(report.removed, ["c.txt"]);
        assert!(report.left.is_empty());
        assert_eq!(read(&case, "a.txt"), "one");
        assert_eq!(read(&case, "b.txt"), "keep");
        assert!(!case.folder.join("c.txt").exists());
    }

    #[test]
    fn undo_restores_the_folder_to_before_the_run() {
        let case = case();
        run_r1(&case);

        let report = undo_latest(&case.home, &case.folder, &Git::isolated()).unwrap();

        assert_eq!(report.run_id, "r1");
        let mut restored = report.restored.clone();
        restored.sort();
        assert_eq!(restored, ["a.txt", "b.txt"]);
        assert_eq!(report.removed, ["c.txt"]);
        assert!(report.left.is_empty());
        assert_eq!(read(&case, "a.txt"), "one");
        assert_eq!(read(&case, "b.txt"), "keep");
        assert!(!case.folder.join("c.txt").exists());
        assert!(
            case.shadow
                .git
                .check(
                    &case.folder,
                    &["rev-parse", "--verify", "--quiet", "refs/onerig/undo-r1"]
                )
                .unwrap()
        );
    }

    #[test]
    fn a_path_the_owner_changed_after_the_run_is_left_alone() {
        let case = case();
        run_r1(&case);
        std::fs::write(case.folder.join("a.txt"), "mine").unwrap();

        let report = undo_latest(&case.home, &case.folder, &Git::isolated()).unwrap();

        assert_eq!(report.left, ["a.txt"]);
        assert_eq!(read(&case, "a.txt"), "mine");
        assert_eq!(read(&case, "b.txt"), "keep");
        assert!(!case.folder.join("c.txt").exists());
    }

    #[test]
    fn a_second_undo_right_after_the_first_undoes_nothing() {
        let case = case();
        run_r1(&case);
        undo_latest(&case.home, &case.folder, &Git::isolated()).unwrap();

        let report = undo_latest(&case.home, &case.folder, &Git::isolated()).unwrap();

        assert!(!report.undid_anything());
    }

    #[test]
    fn a_git_repository_and_a_folder_without_runs_are_refused() {
        let git = Git::isolated();
        let _home_dir = tempfile::tempdir().unwrap();
        let home = crate::worktree::canonical(_home_dir.path()).unwrap();
        let _repo_dir = tempfile::tempdir().unwrap();
        let repo = crate::worktree::canonical(_repo_dir.path()).unwrap();
        git.run(&repo, &["init", "-q"]).unwrap();
        let _plain_dir = tempfile::tempdir().unwrap();
        let plain = crate::worktree::canonical(_plain_dir.path()).unwrap();

        let in_repo = undo_latest(&home, &repo, &git).unwrap_err();
        let no_runs = undo_latest(&home, &plain, &git).unwrap_err();

        assert!(matches!(in_repo, UndoError::GitRun));
        assert!(matches!(no_runs, UndoError::NoRun));
    }
}
