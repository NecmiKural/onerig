//! Building a hand-over from the run's state, and writing or clearing the
//! notes it leaves in the worktree (design sections 3.6 and 4).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::memory;
use crate::plan::{Issue, Plan, Task};
use crate::prompt::{self, Handover, Previous, WorkerPrompt};
use crate::store::{LogRecord, RunDir, State, StoreError, io_error};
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
    pub dir: &'a RunDir,
    pub state: &'a State,
    pub plan: &'a Plan,
    pub diff: Option<&'a TaskDiff>,
    pub earlier: &'a [String],
    pub memory: Option<prompt::MemoryPart<'a>>,
    pub attempt: u32,
    pub tell_user: bool,
    /// Show the previous agent's steps although its last end alone would not,
    /// as after a resumed job overflowed.
    pub show_steps: bool,
}

/// `None` when the run has no current task (state.task_index not set or not in the plan).
pub fn build(input: &Input<'_>) -> Option<Handover> {
    let state = input.state;
    let index = state.task_index?;
    let task = input.plan.tasks.get(index.checked_sub(1)?)?;
    let full_output = full_output_record(input.dir, state);
    let check_log = check_record(input.dir, &state.issues);
    let notes = read_notes(&state.worktree);
    let previous = state
        .last_end
        .zip(input.diff)
        .map(|(reason, diff)| Previous {
            reason,
            diff_stat: &diff.stat,
            diff: &diff.diff,
            last_output: &state.last_output_tail,
            full_output: full_output.as_deref(),
            steps: &state.last_steps,
            show_steps: input.show_steps,
        });
    let mut handover = prompt::worker_handover(&WorkerPrompt {
        run_id: &state.run_id,
        goal: &state.goal,
        task,
        task_number: index,
        task_total: input.plan.tasks.len(),
        attempt: input.attempt,
        worktree: &state.worktree,
        branch: &state.branch,
        in_place: state.in_place,
        previous,
        earlier: input.earlier,
        issues: &state.issues,
        check_log: check_log.as_deref(),
        notes: notes.as_deref(),
        memory: input.memory,
        tell_user_to_resume: input.tell_user,
    });
    // The kibitzer's block is added after the budget, so it can never push
    // the hand-over's own parts out; it is at most 600 bytes (kibitz::MAX_BYTES).
    if let Some(lines) = state.kibitz.as_deref() {
        handover.text = format!("{}\n\n{}", handover.text, kibitz_block(lines));
    }
    Some(handover)
}

/// The kibitzer's lines as the block a worker reads before it starts: hints
/// from a cheap check of the lessons, never orders (kibitzer design 4).
pub fn kibitz_block(lines: &str) -> String {
    format!(
        "# Watch out on this task\n\
         A cheap check read the project's lessons against this task before you \
         started. What it found, as hints and not orders:\n{lines}"
    )
}

/// One line for each task before `state.task_index`, built from the log's
/// commit records; an unknown task shows no files. The log is read only when
/// there is an earlier task.
pub fn earlier_tasks(
    git: &Git,
    state: &State,
    plan: &Plan,
    read_log: impl FnOnce() -> Vec<LogRecord>,
) -> Vec<String> {
    let index = match state.task_index {
        Some(index) if index > 1 => index,
        _ => return Vec::new(),
    };
    let files = memory::task_files(git, state, plan, &read_log());
    plan.tasks
        .iter()
        .take(index - 1)
        .enumerate()
        .map(|(position, task)| {
            let unknown: &[String] = &[];
            let task_files = files.get(position).map_or(unknown, Vec::as_slice);
            prompt::earlier_task_line(position + 1, task, task_files)
        })
        .collect()
}

/// The line for a task just committed; `committed` is its commit hash, or
/// `None` when the task made no commit.
pub fn committed_task_line(
    git: &Git,
    state: &State,
    number: usize,
    task: &Task,
    committed: Option<&str>,
) -> String {
    let files = committed
        .and_then(|hash| memory::changed_files(git, &state.repo, hash).ok())
        .unwrap_or_default();
    prompt::earlier_task_line(number, task, &files)
}

/// The whole previous output, only when the file ends with the stored tail and
/// is longer than it.
fn full_output_record(dir: &RunDir, state: &State) -> Option<String> {
    let content = std::fs::read_to_string(dir.last_output_path()).ok()?;
    ends_with_tail(&content, &state.last_output_tail).then_some(content)
}

/// The whole check output, only when a stored issue note ends with its tail.
fn check_record(dir: &RunDir, issues: &[Issue]) -> Option<String> {
    let content = std::fs::read_to_string(dir.last_check_path()).ok()?;
    let tail = prompt::output_tail(&content);
    if tail.len() >= content.len() {
        return None;
    }
    issues
        .iter()
        .any(|issue| issue.note.ends_with(tail))
        .then_some(content)
}

fn ends_with_tail(content: &str, tail: &str) -> bool {
    let kept = prompt::output_tail(content);
    kept == tail && kept.len() < content.len()
}

/// The most bytes of `.onerig/progress.md` a hand-over reads.
const NOTES_READ_LIMIT: u64 = 8192;

/// The worktree's `.onerig/progress.md` when it is a regular file, at most its
/// last 8 KiB; `None` for a missing, empty, unreadable or special file, and
/// when `.onerig` itself is not a real directory.
fn read_notes(worktree: &Path) -> Option<String> {
    let folder = worktree.join(".onerig");
    if !is_real_directory(&folder) {
        return None;
    }
    let path = folder.join("progress.md");
    if !is_regular_file(&path) {
        return None;
    }
    let bytes = read_last(&path, NOTES_READ_LIMIT)?;
    if bytes.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn is_real_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn read_last(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    let mut file = crate::nofollow::open_regular(path, &mut options).ok()?;
    let len = file.metadata().ok()?.len();
    if len > limit {
        file.seek(SeekFrom::Start(len - limit)).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Writes the archive `dir.handover_path(task index or 0, attempt)` (text only),
/// `<worktree>/.onerig/handover.md` and the `.onerig/handover/` folder; returns the archive path.
pub fn write(
    dir: &RunDir,
    state: &State,
    attempt: u32,
    handover: &Handover,
) -> Result<PathBuf, StoreError> {
    write_at(
        state,
        dir.handover_path(task_number(state), attempt),
        handover,
    )
}

/// As `write`, for the hand-over a fresh session gets after the resumed one
/// overflowed: archived as `handover-<task>-<attempt>.cold.md`, so the
/// attempt's own archive is kept.
pub fn write_cold(
    dir: &RunDir,
    state: &State,
    attempt: u32,
    handover: &Handover,
) -> Result<PathBuf, StoreError> {
    write_at(
        state,
        dir.cold_handover_path(task_number(state), attempt),
        handover,
    )
}

/// The task the archive is named after; 0 before the first task.
fn task_number(state: &State) -> usize {
    state.task_index.unwrap_or(0)
}

fn write_at(state: &State, archive: PathBuf, handover: &Handover) -> Result<PathBuf, StoreError> {
    let folder = state.worktree.join(".onerig");
    refuse_non_directory(&folder)?;
    std::fs::create_dir_all(&folder).map_err(|e| io_error(&folder, e))?;
    let note = folder.join("handover.md");
    crate::nofollow::replace_file(&note, handover.text.as_bytes())
        .map_err(|e| io_error(&note, e))?;
    let records = folder.join("handover");
    crate::nofollow::remove_any(&records).map_err(|e| io_error(&records, e))?;
    write_files(&folder, handover)?;
    // A plain-folder run's worker can reach the run directory too.
    if let Some(parent) = archive.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
    }
    crate::nofollow::replace_file(&archive, handover.text.as_bytes())
        .map_err(|e| io_error(&archive, e))?;
    Ok(archive)
}

/// Removes `.onerig/handover.md`, `.onerig/handover/` and `.onerig/progress.md`,
/// including a directory or a link left at any of them.
pub fn clear(worktree: &Path) -> Result<(), StoreError> {
    let folder = worktree.join(".onerig");
    refuse_non_directory(&folder)?;
    for name in ["handover.md", "handover", "progress.md"] {
        let path = folder.join(name);
        crate::nofollow::remove_any(&path).map_err(|e| io_error(&path, e))?;
    }
    Ok(())
}

/// An error for anything at `path` other than a real directory, so a
/// symbolic link is never followed; a missing path is fine.
fn refuse_non_directory(path: &Path) -> Result<(), StoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(not_directory(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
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
        crate::nofollow::replace_file(&path, content.as_bytes()).map_err(|e| io_error(&path, e))?;
    }
    Ok(())
}

/// Keeps a record in the run directory while `keep` is set and `text` is
/// longer than its 4096-byte tail; otherwise removes the record if present.
pub(crate) fn keep_record(path: &Path, text: &str, keep: bool) -> Result<(), StoreError> {
    if keep && prompt::output_tail(text).len() < text.len() {
        std::fs::write(path, prompt::record_tail(text)).map_err(|e| io_error(path, e))
    } else {
        remove_file_if_present(path)
    }
}

pub(crate) fn remove_file_if_present(path: &Path) -> Result<(), StoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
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
            in_place: false,
            branch_given: false,
            shadow_branch: String::new(),
            shadow_start: String::new(),
            phase: crate::store::Phase::Paused,
            paused: None,
            task_index: Some(1),
            task_base: None,
            task_head: None,
            attempt: Some(1),
            attempts_used: 1,
            lane: None,
            unknown_streak: 0,
            skipped: Vec::new(),
            last_end: None,
            approved: false,
            issues: Vec::new(),
            revised_diff: None,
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
            kibitz: None,
            base_commit: None,
            worktree_ready: false,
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
    fn write_cold_keeps_the_attempts_archive_and_writes_the_worktree_files() {
        let case = case();
        write(
            &case.dir,
            &case.state,
            2,
            &handover("the resumed one\n", vec![]),
        )
        .unwrap();

        let archive = write_cold(
            &case.dir,
            &case.state,
            2,
            &handover("the text\n", vec![("diff.patch", "+line\n".into())]),
        )
        .unwrap();

        let index = case.state.task_index.unwrap();
        assert_eq!(archive, case.dir.cold_handover_path(index, 2));
        assert_eq!(std::fs::read_to_string(&archive).unwrap(), "the text\n");
        assert_eq!(
            std::fs::read_to_string(case.dir.handover_path(index, 2)).unwrap(),
            "the resumed one\n"
        );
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
    fn write_without_a_task_archives_under_task_zero() {
        let case = case();
        let mut state = case.state.clone();
        state.task_index = None;

        let archive = write(&case.dir, &state, 3, &handover("text\n", Vec::new())).unwrap();

        assert_eq!(archive, case.dir.handover_path(0, 3));
        assert!(archive.exists());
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

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_at_the_handover_note_is_replaced_without_following_it() {
        use std::os::unix::fs::symlink;

        let case = case();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("keep.md");
        std::fs::write(&target, "keep\n").unwrap();
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        symlink(&target, case.worktree.join(".onerig/handover.md")).unwrap();

        write(&case.dir, &case.state, 1, &handover("text\n", Vec::new())).unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        let metadata =
            std::fs::symlink_metadata(case.worktree.join(".onerig/handover.md")).unwrap();
        assert!(metadata.is_file() && !metadata.file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(case.worktree.join(".onerig/handover.md")).unwrap(),
            "text\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_at_the_archive_is_replaced_without_following_it() {
        use std::os::unix::fs::symlink;

        let case = case();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("keep.md");
        std::fs::write(&target, "keep\n").unwrap();
        let archive = case.dir.handover_path(1, 1);
        std::fs::create_dir_all(archive.parent().unwrap()).unwrap();
        symlink(&target, &archive).unwrap();

        let written = write(&case.dir, &case.state, 1, &handover("text\n", Vec::new())).unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        let metadata = std::fs::symlink_metadata(&archive).unwrap();
        assert!(metadata.is_file() && !metadata.file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&archive).unwrap(), "text\n");
        assert_eq!(written, archive);
    }

    #[test]
    fn a_directory_at_the_handover_note_is_replaced_with_the_note() {
        let case = case();
        std::fs::create_dir_all(case.worktree.join(".onerig/handover.md")).unwrap();
        std::fs::write(case.worktree.join(".onerig/handover.md/old.txt"), "old\n").unwrap();

        write(&case.dir, &case.state, 1, &handover("text\n", Vec::new())).unwrap();

        let note = case.worktree.join(".onerig/handover.md");
        assert!(std::fs::symlink_metadata(&note).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "text\n");
    }

    #[test]
    fn clear_removes_a_directory_at_the_note_or_the_progress_file() {
        let case = case();
        std::fs::create_dir_all(case.worktree.join(".onerig/handover.md")).unwrap();
        std::fs::write(case.worktree.join(".onerig/handover.md/x.txt"), "x\n").unwrap();
        std::fs::create_dir_all(case.worktree.join(".onerig/progress.md")).unwrap();
        std::fs::write(case.worktree.join(".onerig/progress.md/y.txt"), "y\n").unwrap();

        clear(&case.worktree).unwrap();

        assert!(!case.worktree.join(".onerig/handover.md").exists());
        assert!(!case.worktree.join(".onerig/progress.md").exists());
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
    fn read_notes_gives_the_text_of_a_small_file() {
        let case = case();
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        std::fs::write(
            case.worktree.join(".onerig/progress.md"),
            "done: a\nnext: b\n",
        )
        .unwrap();

        assert_eq!(
            read_notes(&case.worktree).as_deref(),
            Some("done: a\nnext: b\n")
        );
    }

    #[test]
    fn read_notes_is_none_for_a_missing_or_empty_file() {
        let case = case();
        assert_eq!(read_notes(&case.worktree), None);
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        std::fs::write(case.worktree.join(".onerig/progress.md"), "").unwrap();

        assert_eq!(read_notes(&case.worktree), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_at_progress_md_is_neither_read_nor_waited_for() {
        let case = case();
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        let fifo = case.worktree.join(".onerig/progress.md");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());

        assert_eq!(read_notes(&case.worktree), None);
        assert_eq!(read_last(&fifo, NOTES_READ_LIMIT), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_opened_even_without_the_earlier_check() {
        use std::os::unix::fs::symlink;

        let case = case();
        let target = case.worktree.join("notes.md");
        std::fs::write(&target, "elsewhere\n").unwrap();
        let link = case.worktree.join("link.md");
        symlink(&target, &link).unwrap();

        assert!(read_last(&target, NOTES_READ_LIMIT).is_some());
        assert!(read_last(&link, NOTES_READ_LIMIT).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_at_progress_md_is_not_read() {
        use std::os::unix::fs::symlink;

        let case = case();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("notes.md"), "elsewhere\n").unwrap();
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        symlink(
            outside.path().join("notes.md"),
            case.worktree.join(".onerig/progress.md"),
        )
        .unwrap();

        assert_eq!(read_notes(&case.worktree), None);
    }

    #[test]
    fn a_notes_file_over_8_kib_gives_its_last_8_kib() {
        let case = case();
        let text: String = (0..2050).map(|i| format!("line {i:04}\n")).collect();
        std::fs::create_dir_all(case.worktree.join(".onerig")).unwrap();
        std::fs::write(case.worktree.join(".onerig/progress.md"), &text).unwrap();

        let notes = read_notes(&case.worktree).unwrap();

        assert_eq!(notes.len(), 8192);
        assert!(text.ends_with(&notes), "{notes:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_onerig_folder_gives_no_notes() {
        use std::os::unix::fs::symlink;

        let case = case();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("progress.md"), "elsewhere\n").unwrap();
        symlink(outside.path(), case.worktree.join(".onerig")).unwrap();

        assert_eq!(read_notes(&case.worktree), None);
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
        let case = case();
        let plan = Plan {
            branch: None,
            tasks: Vec::new(),
        };

        let built = build(&Input {
            dir: &case.dir,
            state: &case.state,
            plan: &plan,
            diff: None,
            earlier: &[],
            memory: None,
            attempt: 1,
            tell_user: false,
            show_steps: false,
        });

        assert!(built.is_none());
    }

    #[test]
    fn the_kibitzers_lines_close_the_hand_over_and_are_left_out_without_them() {
        let mut case = case();
        let plan = one_task_plan();
        let plain = build(&Input {
            dir: &case.dir,
            state: &case.state,
            plan: &plan,
            diff: None,
            earlier: &[],
            memory: None,
            attempt: 1,
            tell_user: false,
            show_steps: false,
        })
        .unwrap();
        assert!(!plain.text.contains("Watch out"), "{}", plain.text);

        case.state.kibitz = Some("- the CRLF fixture broke three times".into());
        let watched = build(&Input {
            dir: &case.dir,
            state: &case.state,
            plan: &plan,
            diff: None,
            earlier: &[],
            memory: None,
            attempt: 1,
            tell_user: false,
            show_steps: false,
        })
        .unwrap();

        assert!(
            watched.text.ends_with(
                "# Watch out on this task\n\
                 A cheap check read the project's lessons against this task before you started. \
                 What it found, as hints and not orders:\n- the CRLF fixture broke three times"
            ),
            "{}",
            watched.text
        );
        assert_eq!(watched.files, plain.files, "no new file: it is a few lines");
    }

    fn one_task_plan() -> Plan {
        Plan {
            branch: None,
            tasks: vec![crate::plan::Task {
                id: "t1".into(),
                title: "Task 1".into(),
                instructions: "Do it.".into(),
                acceptance: vec!["Done".into()],
                lane: None,
                from_owner: false,
            }],
        }
    }

    #[test]
    fn build_ignores_a_last_output_that_does_not_end_with_the_stored_tail() {
        let case = case();
        let mut state = case.state.clone();
        state.last_end = Some(LastEnd::Quota);
        state.last_output_tail = "the stored tail".into();
        std::fs::write(case.dir.last_output_path(), "a different end\n").unwrap();
        let diff = crate::worktree::TaskDiff {
            stat: String::new(),
            diff: String::new(),
        };

        let built = build(&Input {
            dir: &case.dir,
            state: &state,
            plan: &one_task_plan(),
            diff: Some(&diff),
            earlier: &[],
            memory: None,
            attempt: 2,
            tell_user: false,
            show_steps: false,
        })
        .unwrap();

        assert!(!built.text.contains("the whole output"), "{}", built.text);
        assert!(built.files.is_empty(), "{:?}", built.files);
    }

    fn build_after_quota(case: &Case, state: &State) -> Handover {
        let diff = crate::worktree::TaskDiff {
            stat: String::new(),
            diff: String::new(),
        };
        build(&Input {
            dir: &case.dir,
            state,
            plan: &one_task_plan(),
            diff: Some(&diff),
            earlier: &[],
            memory: None,
            attempt: 2,
            tell_user: false,
            show_steps: false,
        })
        .unwrap()
    }

    #[test]
    fn build_ignores_a_last_output_no_longer_than_its_tail() {
        let case = case();
        let mut state = case.state.clone();
        state.last_end = Some(LastEnd::Quota);
        state.last_output_tail = "the whole short output\n".into();
        std::fs::write(case.dir.last_output_path(), "the whole short output\n").unwrap();

        let built = build_after_quota(&case, &state);

        assert!(!built.text.contains("the whole output"), "{}", built.text);
        assert!(built.files.is_empty(), "{:?}", built.files);
    }

    #[test]
    fn build_ignores_a_last_check_no_longer_than_its_tail() {
        let case = case();
        let mut state = case.state.clone();
        state.issues = vec![Issue {
            file: "(check)".into(),
            note: "make test exited 1: short output\n".into(),
        }];
        std::fs::write(case.dir.last_check_path(), "short output\n").unwrap();

        let built = build_after_quota(&case, &state);

        assert!(!built.text.contains("check.txt"), "{}", built.text);
        assert!(built.files.is_empty(), "{:?}", built.files);
    }

    #[test]
    fn earlier_tasks_list_only_the_tasks_before_the_current_one() {
        let case = case();
        let task = |n: usize| crate::plan::Task {
            id: format!("t{n}"),
            title: format!("Task {n}"),
            ..one_task_plan().tasks[0].clone()
        };
        let plan = Plan {
            branch: None,
            tasks: vec![task(1), task(2), task(3)],
        };
        let mut state = case.state.clone();
        state.task_index = Some(2);

        let lines = earlier_tasks(&Git::new(), &state, &plan, Vec::new);

        assert_eq!(lines, ["- 1 (t1) Task 1"]);
    }

    #[test]
    fn earlier_tasks_read_no_log_before_the_second_task() {
        let case = case();
        let plan = one_task_plan();
        let mut state = case.state.clone();
        for index in [None, Some(1)] {
            state.task_index = index;

            let lines = earlier_tasks(&Git::new(), &state, &plan, || panic!("log read"));

            assert!(lines.is_empty());
        }
    }

    #[test]
    fn keep_record_writes_only_a_kept_text_longer_than_its_tail() {
        let case = case();
        let path = case.dir.last_output_path();
        let long = "x".repeat(4097);

        keep_record(&path, &long, true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), long);

        keep_record(&path, &"y".repeat(4096), true).unwrap();
        assert!(!path.exists());

        keep_record(&path, &long, true).unwrap();
        keep_record(&path, &long, false).unwrap();
        assert!(!path.exists());
    }
}
