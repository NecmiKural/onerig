//! Rewind: taking a run back to before an earlier task (the owner's ask,
//! 2026-12-14; `docs/designs/rewind/design_draft.md` draft 1, with their four
//! answers: a preview then `/rewind <n> yes`, a dirty worktree refused without
//! `--force`, the memory entry left alone, and the run left paused at the task
//! so `/go` continues).
//!
//! A run makes one commit for each approved task, so a rewind is a
//! `reset --hard` to the commit before that task plus the state that describes
//! it. Nothing is deleted: the dropped commits stay in the branch's reflog and
//! the run's log keeps its records. On a branch the run shares with the owner
//! a rewind that would drop anyone else's commit is refused.

use crate::store::{self, LogEntry, LogRecord, PauseReason, Paused, Phase, PolicyEvent, State};
use crate::worktree::{Git, GitError};

#[derive(Debug, thiserror::Error)]
pub enum RewindError {
    #[error(
        "this run is not working on a branch, so there is nothing to rewind; a plain folder is put back with `onerig undo`"
    )]
    PlainFolder,
    #[error("the run has no commits yet, so there is nothing to rewind to")]
    NoCommits,
    #[error("the plan has {tasks} task(s)")]
    PastPlan { tasks: usize },
    #[error(
        "the run does not record its starting commit (it began before rewind existed), so only task 2 and later can be rewound"
    )]
    NoBase,
    #[error("the worktree has changes that would be lost: {paths}")]
    Dirty { paths: String },
    #[error("the run is not paused (phase {phase:?}); stop it first")]
    Running { phase: Phase },
    #[error(
        "the run worked on branch {branch}, and the checkout is on {now} now; switch back first"
    )]
    OtherBranch { branch: String, now: String },
    #[error(
        "branch {branch} holds commits this run did not make, and a rewind would drop them: {commits}"
    )]
    OthersCommits { branch: String, commits: String },
    #[error(transparent)]
    Lock(#[from] store::LockError),
    #[error(transparent)]
    Store(#[from] store::StoreError),
    #[error(transparent)]
    Git(#[from] GitError),
}

/// What a rewind would do, for the preview the owner confirms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindPlan {
    /// The task the run goes back to, 1-based.
    pub task: usize,
    /// The commit the worktree and the branch would move to.
    pub target: String,
    /// The commits that would be left behind, newest first, `(hash, title)`.
    pub dropped: Vec<(String, String)>,
    /// Every path whose uncommitted change would be discarded.
    pub dirty: Vec<String>,
    /// True when a finished run already wrote a memory entry naming tasks that
    /// this rewind undoes; the entry is left alone, as the owner chose.
    pub memory_entry: bool,
}

/// The commits the run's log records, oldest first.
fn commits(run: &store::RunDir) -> Result<Vec<(String, String)>, RewindError> {
    Ok(run
        .read_log()?
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::State(store::StateEvent::Commit { hash, title }) => {
                Some((hash.clone(), title.clone()))
            }
            _ => None,
        })
        .collect())
}

/// What rewinding `task` (`None` for the run's current task) would do.
pub fn plan(
    git: &Git,
    repo: &std::path::Path,
    state: &State,
    task: Option<usize>,
) -> Result<RewindPlan, RewindError> {
    if state.branch.is_empty() {
        return Err(RewindError::PlainFolder);
    }
    let run = store::RunDir::open(repo, &state.run_id)?;
    let done = commits(&run)?;
    let current = state.task_index.unwrap_or(done.len().max(1));
    let task = task.unwrap_or(current).max(1);
    let plan_len = run.read_plan().map(|plan| plan.tasks.len()).unwrap_or(0);
    if plan_len > 0 && task > plan_len {
        return Err(RewindError::PastPlan { tasks: plan_len });
    }
    // The target is the commit of the task before this one, or the run's base.
    let target = match task.checked_sub(2) {
        Some(index) => match done.get(index) {
            Some((hash, _)) => hash.clone(),
            None => return Err(RewindError::NoCommits),
        },
        None => state.base_commit.clone().ok_or(RewindError::NoBase)?,
    };
    let dropped: Vec<(String, String)> = done
        .iter()
        .skip(task - 1)
        .map(|(hash, title)| (hash.clone(), title.clone()))
        .rev()
        .collect();
    if state.in_place {
        refuse_others_work(git, state, &target, &done)?;
    }
    let dirty = git.changed_paths(&state.worktree)?;
    let memory_entry = state.phase == Phase::Done
        && crate::memory::read(&state.repo)
            .is_some_and(|text| text.contains(&format!("· run {}", state.run_id)));
    Ok(RewindPlan {
        task,
        target,
        dropped,
        dirty,
        memory_entry,
    })
}

/// A run in the owner's checkout shares its branch, so a rewind there may drop
/// this run's commits and nothing else.
fn refuse_others_work(
    git: &Git,
    state: &State,
    target: &str,
    done: &[(String, String)],
) -> Result<(), RewindError> {
    let now = git.current_branch(&state.worktree)?;
    if now.as_ref() != Some(&state.branch) {
        return Err(RewindError::OtherBranch {
            branch: state.branch.clone(),
            now: now.unwrap_or_else(|| "no branch".to_string()),
        });
    }
    let others: Vec<String> = git
        .commits_since(&state.worktree, target)?
        .into_iter()
        // The log keeps git's short hashes.
        .filter(|commit| !done.iter().any(|(hash, _)| commit.starts_with(hash)))
        .map(|commit| commit.chars().take(7).collect())
        .collect();
    if others.is_empty() {
        return Ok(());
    }
    Err(RewindError::OthersCommits {
        branch: state.branch.clone(),
        commits: others.join(", "),
    })
}

/// Performs the plan: the branch and worktree move, the state forgets the
/// tasks after it, the run is left paused at `plan.task`, and the log says so.
/// A dirty worktree is refused unless `force`.
pub fn apply(
    git: &Git,
    repo: &std::path::Path,
    state: &State,
    plan: &RewindPlan,
    force: bool,
    now: u64,
) -> Result<State, RewindError> {
    if state.phase != Phase::Paused && state.phase != Phase::Done {
        return Err(RewindError::Running { phase: state.phase });
    }
    if !plan.dirty.is_empty() && !force {
        return Err(RewindError::Dirty {
            paths: plan.dirty.join(", "),
        });
    }
    let _lock = store::Lock::acquire_file(git.checkout_lock(&state.worktree)?)?;
    git.reset_hard(&state.worktree, &plan.target)?;
    if !plan.dirty.is_empty() {
        // `reset --hard` leaves untracked files alone; a forced rewind means
        // discarding them too, but never an ignored one (a build cache, and
        // the run's own `.onerig`).
        git.clean_untracked(&state.worktree)?;
    }
    let mut next = state.clone();
    next.updated_at = now;
    next.task_index = (plan.task > 1).then_some(plan.task - 1);
    next.task_base = None;
    next.task_head = None;
    next.attempt = None;
    next.attempts_used = 0;
    next.issues.clear();
    next.session = None;
    next.last_worker_session = None;
    // The files `on_create` worked from may be older ones now.
    next.worktree_ready = false;
    next.last_end = None;
    next.last_steps.clear();
    next.last_output_tail.clear();
    next.approved = false;
    next.skipped.clear();
    next.unknown_streak = 0;
    next.phase = Phase::Paused;
    next.paused = Some(Paused {
        reason: PauseReason::Rewound,
        resume_phase: Phase::Executing,
        message: format!("rewound to task {}", plan.task),
        until: None,
    });
    let run = store::RunDir::open(repo, &state.run_id)?;
    run.write_state(&next)?;
    run.append_log(&LogRecord {
        ts: now,
        task: Some(plan.task),
        attempt: None,
        lane: None,
        entry: LogEntry::Policy(PolicyEvent::Rewound {
            to_task: plan.task,
            dropped: plan.dropped.iter().map(|(hash, _)| hash.clone()).collect(),
        }),
    })?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Plan, Task};
    use crate::store::{RunDir, STATE_VERSION};
    use std::path::{Path, PathBuf};

    struct Case {
        _tmp: tempfile::TempDir,
        repo: PathBuf,
        git: Git,
        state: State,
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repository with `tasks` commits on the run's branch, each adding one
    /// file, and a state that has walked them.
    fn case(tasks: usize) -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let repo = crate::worktree::canonical(tmp.path()).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "t@example.invalid"]);
        std::fs::write(repo.join("README"), "hi\n").unwrap();
        git(&repo, &["add", "README"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        // A real run excludes its own folder; without that the run's state
        // would look like the owner's dirty work.
        Git::new().ensure_excluded(&repo).unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "-b", "onerig/r1"]);
        let run = RunDir::create(&repo, "r1").unwrap();
        run.write_plan(&Plan {
            branch: None,
            tasks: (1..=tasks.max(1))
                .map(|n| Task {
                    id: format!("t{n}"),
                    title: format!("task {n}"),
                    instructions: "do it".into(),
                    acceptance: vec![],
                    lane: None,
                    from_owner: false,
                })
                .collect(),
        })
        .unwrap();
        for n in 1..=tasks {
            std::fs::write(repo.join(format!("f{n}.txt")), format!("{n}\n")).unwrap();
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-q", "-m", &format!("task {n}")]);
            let hash = git(&repo, &["rev-parse", "HEAD"]);
            run.append_log(&LogRecord {
                ts: n as u64,
                task: Some(n),
                attempt: None,
                lane: None,
                entry: LogEntry::State(store::StateEvent::Commit {
                    hash,
                    title: format!("task {n}"),
                }),
            })
            .unwrap();
        }
        let state = State {
            v: STATE_VERSION,
            run_id: "r1".into(),
            goal: "goal".into(),
            updated_at: 1,
            repo: repo.clone(),
            worktree: repo.clone(),
            branch: "onerig/r1".into(),
            in_place: false,
            branch_given: false,
            shadow_branch: String::new(),
            shadow_start: String::new(),
            phase: Phase::Paused,
            paused: Some(Paused {
                reason: PauseReason::Interrupted,
                resume_phase: Phase::Executing,
                message: "interrupted".into(),
                until: None,
            }),
            task_index: Some(tasks),
            task_base: None,
            task_head: None,
            attempt: Some(1),
            attempts_used: 2,
            lane: Some("w1".into()),
            unknown_streak: 1,
            skipped: vec!["w1".into()],
            last_end: Some(store::LastEnd::Failed),
            approved: true,
            issues: vec![],
            revised_diff: None,
            last_output_tail: "tail".into(),
            last_steps: vec![],
            session: None,
            last_worker_session: None,
            worktree_ready: true,
            job_seq: 3,
            lanes: Default::default(),
            usage: Default::default(),
            cost_allowance_micros: None,
            run_roles: None,
            run_profile: None,
            kibitz: None,
            base_commit: Some(base),
        };
        run.write_state(&state).unwrap();
        Case {
            _tmp: tmp,
            repo,
            git: Git::new(),
            state,
        }
    }

    #[test]
    fn a_rewind_in_the_owners_checkout_drops_the_runs_own_commits() {
        let mut case = case(2);
        case.state.in_place = true;

        let plan = plan(&case.git, &case.repo, &case.state, Some(2)).unwrap();
        apply(&case.git, &case.repo, &case.state, &plan, false, 9).unwrap();

        assert!(case.repo.join("f1.txt").exists());
        assert!(!case.repo.join("f2.txt").exists());
    }

    #[test]
    fn a_rewind_that_would_drop_someone_elses_commit_is_refused() {
        let mut case = case(2);
        case.state.in_place = true;
        std::fs::write(case.repo.join("mine.txt"), "mine\n").unwrap();
        git(&case.repo, &["add", "-A"]);
        git(&case.repo, &["commit", "-q", "-m", "the owner's own"]);
        let mine = git(&case.repo, &["rev-parse", "HEAD"]);

        let error = plan(&case.git, &case.repo, &case.state, Some(2)).unwrap_err();

        assert!(
            matches!(&error, RewindError::OthersCommits { .. }),
            "{error}"
        );
        assert!(error.to_string().contains(&mine[..7]), "{error}");
    }

    #[test]
    fn a_rewind_in_a_checkout_that_left_the_branch_is_refused() {
        let mut case = case(2);
        case.state.in_place = true;
        git(&case.repo, &["checkout", "-q", "main"]);

        let error = plan(&case.git, &case.repo, &case.state, Some(2)).unwrap_err();

        assert!(
            matches!(&error, RewindError::OtherBranch { now, .. } if now == "main"),
            "{error}"
        );
    }

    #[test]
    fn a_rewind_waits_for_the_run_that_holds_the_checkout() {
        let case = case(2);
        let plan = plan(&case.git, &case.repo, &case.state, Some(2)).unwrap();
        let _held = store::Lock::acquire_file(case.git.checkout_lock(&case.repo).unwrap()).unwrap();

        let error = apply(&case.git, &case.repo, &case.state, &plan, false, 9).unwrap_err();

        assert!(matches!(error, RewindError::Lock(_)), "{error}");
        assert!(case.repo.join("f2.txt").exists());
    }

    #[test]
    fn a_plan_names_the_target_and_the_commits_it_drops() {
        let case = case(3);

        let plan = plan(&case.git, &case.repo, &case.state, Some(2)).unwrap();

        assert_eq!(plan.task, 2);
        assert_eq!(plan.dropped.len(), 2, "tasks 2 and 3 go");
        assert_eq!(plan.dropped[0].1, "task 3", "newest first");
        assert_eq!(plan.dropped[1].1, "task 2");
        assert!(plan.dirty.is_empty());
        assert!(!plan.memory_entry);
        let target = git(&case.repo, &["rev-parse", "onerig/r1~2"]);
        assert_eq!(plan.target, target, "the commit of task 1");
    }

    #[test]
    fn rewinding_to_the_first_task_goes_back_to_the_runs_base() {
        let case = case(2);

        let plan = plan(&case.git, &case.repo, &case.state, Some(1)).unwrap();

        assert_eq!(plan.target, case.state.base_commit.clone().unwrap());
        assert_eq!(plan.dropped.len(), 2);
    }

    #[test]
    fn a_run_without_a_recorded_base_refuses_the_first_task() {
        let mut case = case(2);
        case.state.base_commit = None;

        let error = plan(&case.git, &case.repo, &case.state, Some(1)).unwrap_err();

        assert!(matches!(error, RewindError::NoBase), "{error}");
    }

    #[test]
    fn a_task_past_the_plan_or_a_plain_folder_is_refused() {
        let case = case(2);
        let mut plain = case.state.clone();
        plain.branch.clear();

        assert!(matches!(
            plan(&case.git, &case.repo, &plain, None).unwrap_err(),
            RewindError::PlainFolder
        ));
        assert!(matches!(
            plan(&case.git, &case.repo, &case.state, Some(9)).unwrap_err(),
            RewindError::PastPlan { tasks: 2 }
        ));
    }

    #[test]
    fn a_dirty_worktree_is_refused_until_forced() {
        let case = case(2);
        std::fs::write(case.repo.join("scratch.txt"), "work in progress\n").unwrap();
        let plan = plan(&case.git, &case.repo, &case.state, Some(2)).unwrap();
        assert_eq!(plan.dirty.len(), 1, "{:?}", plan.dirty);

        let error = apply(&case.git, &case.repo, &case.state, &plan, false, 9).unwrap_err();
        assert!(matches!(error, RewindError::Dirty { .. }), "{error}");
        assert!(case.repo.join("scratch.txt").exists(), "nothing was reset");

        apply(&case.git, &case.repo, &case.state, &plan, true, 9).unwrap();
        assert!(
            !case.repo.join("scratch.txt").exists(),
            "--force discards it"
        );
    }

    #[test]
    fn applying_moves_the_branch_forgets_the_task_and_pauses_the_run() {
        let case = case(3);

        let plan = plan(&case.git, &case.repo, &case.state, Some(3)).unwrap();
        let next = apply(&case.git, &case.repo, &case.state, &plan, false, 99).unwrap();

        // The worktree is the second task's.
        assert!(case.repo.join("f2.txt").exists());
        assert!(!case.repo.join("f3.txt").exists(), "task 3 is gone");
        assert_eq!(git(&case.repo, &["rev-parse", "HEAD"]), plan.target);
        // The state forgets what the run was doing at task 3.
        assert_eq!(next.task_index, Some(2));
        assert_eq!(next.attempts_used, 0);
        assert!(!next.worktree_ready);
        assert_eq!(next.attempt, None);
        assert!(next.issues.is_empty());
        assert!(next.skipped.is_empty());
        assert_eq!(next.unknown_streak, 0);
        assert!(next.last_end.is_none());
        assert!(next.last_output_tail.is_empty());
        assert!(!next.approved);
        assert_eq!(next.phase, Phase::Paused);
        let paused = next.paused.as_ref().unwrap();
        assert_eq!(paused.reason, PauseReason::Rewound);
        assert_eq!(paused.message, "rewound to task 3");
        assert_eq!(next.updated_at, 99);
        // And the run round-trips through its state file.
        let run = RunDir::open(&case.repo, "r1").unwrap();
        assert_eq!(run.read_state().unwrap().task_index, Some(2));
        assert!(run.read_log().unwrap().iter().any(|record| matches!(
            &record.entry,
            LogEntry::Policy(PolicyEvent::Rewound { to_task: 3, dropped }) if dropped.len() == 1
        )));
    }

    #[test]
    fn a_run_that_is_still_working_is_refused() {
        let case = case(2);
        let mut running = case.state.clone();
        running.phase = Phase::Executing;
        let plan = plan(&case.git, &case.repo, &running, Some(2)).unwrap();

        let error = apply(&case.git, &case.repo, &running, &plan, true, 9).unwrap_err();

        assert!(matches!(error, RewindError::Running { .. }), "{error}");
    }

    #[test]
    fn rewinding_to_one_leaves_no_task_behind() {
        let case = case(2);

        let plan = plan(&case.git, &case.repo, &case.state, Some(1)).unwrap();
        let next = apply(&case.git, &case.repo, &case.state, &plan, false, 9).unwrap();

        assert_eq!(next.task_index, None, "the run starts again at task 1");
        assert!(!case.repo.join("f1.txt").exists());
    }
}
