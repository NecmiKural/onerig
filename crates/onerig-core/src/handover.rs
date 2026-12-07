//! Building a hand-over from the run's state, and writing or clearing the
//! notes it leaves in the worktree (design sections 3.6 and 4).

use std::path::{Path, PathBuf};

use crate::plan::Plan;
use crate::prompt::{self, Handover, Previous, WorkerPrompt};
use crate::store::{RunDir, State, StoreError, io_error};
use crate::worktree::{Git, GitError, TaskDiff};

/// The task diff for the next hand-over: `None` on a first attempt or when the
/// run tracks no branch (neither `state.branch` nor `state.shadow_branch`) or has no task base.
pub fn diff_for(git: &Git, state: &State) -> Result<Option<TaskDiff>, GitError> {
    let Some(base) = state.task_base.as_deref() else {
        return Ok(None);
    };
    if state.last_end.is_none() || !tracks_branch(state) {
        return Ok(None);
    }
    git.task_diff(&state.worktree, base).map(Some)
}

fn tracks_branch(state: &State) -> bool {
    !state.branch.is_empty() || !state.shadow_branch.is_empty()
}

/// What `build` needs from the run for one hand-over.
pub struct Input<'a> {
    pub state: &'a State,
    pub plan: &'a Plan,
    pub diff: Option<&'a TaskDiff>,
    pub attempt: u32,
    pub tell_user: bool,
}

/// `None` when the run has no current task (state.task_index not set or not in the plan).
pub fn build(input: &Input<'_>) -> Option<Handover> {
    let state = input.state;
    let index = state.task_index?;
    let task = input.plan.tasks.get(index.checked_sub(1)?)?;
    let previous = state
        .last_end
        .zip(input.diff)
        .map(|(reason, diff)| Previous {
            reason,
            diff_stat: &diff.stat,
            diff: &diff.diff,
            last_output: &state.last_output_tail,
            steps: &state.last_steps,
        });
    Some(prompt::worker_handover(&WorkerPrompt {
        run_id: &state.run_id,
        goal: &state.goal,
        task,
        task_number: index,
        task_total: input.plan.tasks.len(),
        attempt: input.attempt,
        worktree: &state.worktree,
        branch: &state.branch,
        previous,
        issues: &state.issues,
        tell_user_to_resume: input.tell_user,
    }))
}

/// Writes the archive `dir.handover_path(task index or 0, attempt)` (text only),
/// `<worktree>/.onerig/handover.md` and the `.onerig/handover/` folder; returns the archive path.
pub fn write(
    dir: &RunDir,
    state: &State,
    attempt: u32,
    handover: &Handover,
) -> Result<PathBuf, StoreError> {
    let folder = state.worktree.join(".onerig");
    prepare_dir(&folder)?;
    write_creating_parent(&folder.join("handover.md"), &handover.text)?;
    remove_tree_or_link(&folder.join("handover"))?;
    write_files(&folder, handover)?;
    let archive = dir.handover_path(state.task_index.unwrap_or(0), attempt);
    write_creating_parent(&archive, &handover.text)?;
    Ok(archive)
}

/// Removes `.onerig/handover.md`, `.onerig/handover/` and `.onerig/progress.md`.
pub fn clear(worktree: &Path) -> Result<(), StoreError> {
    let folder = worktree.join(".onerig");
    if existing_dir(&folder)? {
        remove_notes(&folder)?;
    }
    Ok(())
}

fn remove_notes(folder: &Path) -> Result<(), StoreError> {
    remove_file_if_present(&folder.join("handover.md"))?;
    remove_tree_or_link(&folder.join("handover"))?;
    remove_file_if_present(&folder.join("progress.md"))
}

fn prepare_dir(folder: &Path) -> Result<(), StoreError> {
    if existing_dir(folder)? {
        return Ok(());
    }
    std::fs::create_dir(folder).map_err(|e| io_error(folder, e))
}

/// `true` for a real directory, `false` when missing, an error for anything
/// else so a symbolic link is never followed.
fn existing_dir(path: &Path) -> Result<bool, StoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(not_directory(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

fn not_directory(path: &Path) -> StoreError {
    StoreError::Io {
        path: path.to_path_buf(),
        message: "not a directory".into(),
    }
}

fn write_files(folder: &Path, handover: &Handover) -> Result<(), StoreError> {
    if handover.files.is_empty() {
        return Ok(());
    }
    let records = folder.join("handover");
    std::fs::create_dir_all(&records).map_err(|e| io_error(&records, e))?;
    for (name, content) in &handover.files {
        let path = records.join(name);
        std::fs::write(&path, content).map_err(|e| io_error(&path, e))?;
    }
    Ok(())
}

fn write_creating_parent(path: &Path, text: &str) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
    }
    std::fs::write(path, text).map_err(|e| io_error(path, e))
}

fn remove_file_if_present(path: &Path) -> Result<(), StoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(path, e)),
    }
}

/// Removes a directory, a file or a symbolic link without following a link.
fn remove_tree_or_link(path: &Path) -> Result<(), StoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            std::fs::remove_dir_all(path).map_err(|e| io_error(path, e))
        }
        Ok(_) => std::fs::remove_file(path).map_err(|e| io_error(path, e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error(path, e)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::plan::Plan;
    use crate::prompt::Handover;
    use crate::store::{LastEnd, RunDir, STATE_VERSION, State, StoreError};
    use crate::worktree::Git;

    struct Case {
        _tmp: tempfile::TempDir,
        dir: RunDir,
        state: State,
        worktree: PathBuf,
    }

    fn state(worktree: &Path) -> State {
        State {
            v: STATE_VERSION,
            run_id: "r1".into(),
            goal: "goal".into(),
            updated_at: 1,
            repo: worktree.to_path_buf(),
            worktree: worktree.to_path_buf(),
            branch: "onerig/r1".into(),
            shadow_branch: String::new(),
            shadow_start: String::new(),
            phase: crate::store::Phase::Paused,
            paused: None,
            task_index: Some(1),
            task_base: None,
            attempt: Some(1),
            attempts_used: 1,
            lane: None,
            unknown_streak: 0,
            skipped: Vec::new(),
            last_end: None,
            approved: false,
            issues: Vec::new(),
            last_output_tail: String::new(),
            last_steps: Vec::new(),
            session: None,
            last_worker_session: None,
            job_seq: 0,
            lanes: BTreeMap::new(),
            usage: BTreeMap::new(),
            cost_allowance_micros: None,
            run_roles: None,
            run_profile: None,
        }
    }

    fn case() -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir(&worktree).unwrap();
        let dir = RunDir::create(tmp.path(), "r1").unwrap();
        Case {
            _tmp: tmp,
            dir,
            state: state(&worktree),
            worktree,
        }
    }

    fn handover(text: &str, files: Vec<(&'static str, String)>) -> Handover {
        Handover {
            text: text.to_string(),
            files,
        }
    }

    #[test]
    fn write_writes_the_text_and_its_files() {
        let case = case();

        let archive = write(
            &case.dir,
            &case.state,
            2,
            &handover("the text\n", vec![("diff.patch", "+line\n".into())]),
        )
        .unwrap();

        assert_eq!(archive, case.dir.handover_path(1, 2));
        assert_eq!(std::fs::read_to_string(&archive).unwrap(), "the text\n");
        assert_eq!(
            std::fs::read_to_string(case.worktree.join(".onerig/handover.md")).unwrap(),
            "the text\n"
        );
        assert_eq!(
            std::fs::read_to_string(case.worktree.join(".onerig/handover/diff.patch")).unwrap(),
            "+line\n"
        );
    }

    #[test]
    fn a_later_handover_without_files_removes_the_folder() {
        let case = case();
        write(
            &case.dir,
            &case.state,
            1,
            &handover("first\n", vec![("diff.patch", "+line\n".into())]),
        )
        .unwrap();

        write(&case.dir, &case.state, 2, &handover("second\n", Vec::new())).unwrap();

        assert!(!case.worktree.join(".onerig/handover").exists());
        assert_eq!(
            std::fs::read_to_string(case.worktree.join(".onerig/handover.md")).unwrap(),
            "second\n"
        );
    }

    #[test]
    fn a_plain_file_at_the_handover_folder_is_replaced_by_the_folder() {
        let case = case();
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        std::fs::write(case.worktree.join(".onerig/handover"), "old\n").unwrap();

        write(
            &case.dir,
            &case.state,
            1,
            &handover("text\n", vec![("diff.patch", "x\n".into())]),
        )
        .unwrap();

        assert!(case.worktree.join(".onerig/handover").is_dir());
        assert_eq!(
            std::fs::read_to_string(case.worktree.join(".onerig/handover/diff.patch")).unwrap(),
            "x\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_at_the_handover_folder_is_removed_without_following_it() {
        use std::os::unix::fs::symlink;

        let case = case();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep.txt"), "keep\n").unwrap();
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        symlink(outside.path(), case.worktree.join(".onerig/handover")).unwrap();

        write(
            &case.dir,
            &case.state,
            1,
            &handover("text\n", vec![("diff.patch", "x\n".into())]),
        )
        .unwrap();

        let metadata = std::fs::symlink_metadata(case.worktree.join(".onerig/handover")).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        assert!(!outside.path().join("diff.patch").exists());
        assert_eq!(
            std::fs::read_to_string(outside.path().join("keep.txt")).unwrap(),
            "keep\n"
        );
    }

    #[test]
    fn clear_removes_the_note_the_folder_and_the_progress_file() {
        let case = case();
        std::fs::create_dir_all(case.worktree.join(".onerig/handover")).unwrap();
        std::fs::write(case.worktree.join(".onerig/handover.md"), "text\n").unwrap();
        std::fs::write(case.worktree.join(".onerig/handover/x.txt"), "x\n").unwrap();
        std::fs::write(case.worktree.join(".onerig/progress.md"), "notes\n").unwrap();

        clear(&case.worktree).unwrap();
        clear(&case.worktree).unwrap();

        assert!(!case.worktree.join(".onerig/handover.md").exists());
        assert!(!case.worktree.join(".onerig/handover").exists());
        assert!(!case.worktree.join(".onerig/progress.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_onerig_folder_is_refused_and_left_untouched() {
        use std::os::unix::fs::symlink;

        let case = case();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep.txt"), "keep\n").unwrap();
        symlink(outside.path(), case.worktree.join(".onerig")).unwrap();
        let handover = handover("text\n", vec![("diff.patch", "x\n".into())]);

        let write_error = write(&case.dir, &case.state, 1, &handover).unwrap_err();
        let clear_error = clear(&case.worktree).unwrap_err();

        for error in [write_error, clear_error] {
            assert!(
                matches!(error, StoreError::Io { ref message, .. } if message.contains("not a directory")),
                "{error:?}"
            );
        }
        let names: Vec<String> = std::fs::read_dir(outside.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["keep.txt"]);
    }

    #[test]
    fn a_plain_file_at_the_onerig_folder_makes_write_fail() {
        let case = case();
        std::fs::write(case.worktree.join(".onerig"), "not a directory\n").unwrap();

        let error = write(&case.dir, &case.state, 1, &handover("text\n", Vec::new())).unwrap_err();

        assert!(
            matches!(error, StoreError::Io { ref message, .. } if message.contains("not a directory")),
            "{error:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.worktree.join(".onerig")).unwrap(),
            "not a directory\n"
        );
    }

    #[test]
    fn diff_for_is_none_before_the_first_attempt_or_without_a_tracked_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path();
        let git = Git::isolated();
        let mut state = state(worktree);
        state.task_base = Some("HEAD".into());
        assert_eq!(diff_for(&git, &state).unwrap(), None);

        state.last_end = Some(LastEnd::Quota);
        state.branch.clear();
        state.shadow_branch.clear();
        assert_eq!(diff_for(&git, &state).unwrap(), None);
    }

    #[test]
    fn build_returns_none_without_a_current_task() {
        let state = state(Path::new("/w"));
        let plan = Plan { tasks: Vec::new() };

        let built = build(&Input {
            state: &state,
            plan: &plan,
            diff: None,
            attempt: 1,
            tell_user: false,
        });

        assert!(built.is_none());
    }
}
