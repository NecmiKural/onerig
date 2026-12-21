//! Runs in the checkout they were started from: the default.

use super::*;

/// The fixture without a worktree per run, as a new configuration has it.
fn shared(steps: Vec<Value>) -> Fixture {
    let mut f = fixture(r#"["w1"]"#, 1, steps);
    f.config.run.worktree = false;
    f
}

/// A plan of one task that names `branch`.
fn plan_naming(branch: &str) -> Value {
    let mut step = plan(1);
    step["outcome"]["structured"]["branch"] = json!(branch);
    step
}

fn one_task(steps: Vec<Value>) -> Fixture {
    let mut all = vec![plan(1)];
    all.extend(steps);
    shared(all)
}

impl Fixture {
    fn branches(&self) -> Vec<String> {
        self.git
            .must(
                &self.main,
                &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
            )
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn log(&self, rev: &str) -> Vec<String> {
        self.git
            .must(&self.main, &["log", "--reverse", "--format=%s", rev])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn head_branch(&self) -> Option<String> {
        self.git.current_branch(&self.main).unwrap()
    }

    fn own_worktrees(&self) -> bool {
        self.data.join("onerig/worktrees").exists()
    }

    fn start_on(&self, branch: &str) -> Finished {
        self.start_with(new_run(Some(branch)))
    }

    /// A linked worktree of the owner's, on a new `branch`.
    fn link(&self, branch: &str) -> PathBuf {
        let linked = self.main.with_file_name("linked");
        let folder = linked.to_string_lossy().into_owned();
        self.git.must(
            &self.main,
            &["worktree", "add", "-q", "-b", branch, &folder],
        );
        linked
    }

    fn hold_checkout(&self) -> Lock {
        Lock::acquire_file(self.git.checkout_lock(&self.main).unwrap()).unwrap()
    }
}

fn moved_reason(records: &[LogRecord]) -> Option<String> {
    records.iter().find_map(|record| match &record.entry {
        LogEntry::Policy(PolicyEvent::OwnBranch { reason, .. }) => Some(reason.clone()),
        _ => None,
    })
}

#[test]
fn a_run_commits_on_the_checked_out_branch_and_makes_no_other() {
    let f = shared(vec![
        plan(2),
        work("w1", "a.txt"),
        approve(),
        work("w1", "b.txt"),
        approve(),
    ]);

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.branch, "main");
    assert_eq!(finished.state.worktree, f.main);
    assert_eq!(f.log("main"), ["first", "Task 1", "Task 2"]);
    assert_eq!(f.branches(), ["main"]);
    assert!(!f.own_worktrees());
    assert!(f.main.join("a.txt").exists() && f.main.join("b.txt").exists());
    assert!(!f.git.is_dirty(&f.main).unwrap());
}

#[test]
fn the_owners_uncommitted_work_is_neither_committed_nor_reviewed() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    std::fs::write(f.main.join("README"), "half an edit\n").unwrap();
    std::fs::write(f.main.join("notes.txt"), "mine\n").unwrap();
    f.git.must(&f.main, &["add", "notes.txt"]);

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let committed = f
        .git
        .must(&f.main, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed.trim(), "a.txt");
    assert_eq!(
        f.git.must(&f.main, &["status", "--porcelain"]),
        " M README\nA  notes.txt\n"
    );
    let review = f
        .jobs()
        .into_iter()
        .find(|job| job["role"] == "reviewer")
        .unwrap()
        .to_string();
    assert!(review.contains("a.txt"), "{review}");
    assert!(!review.contains("half an edit"), "{review}");
    assert!(!review.contains("notes.txt"), "{review}");
}

#[test]
fn the_worker_is_told_the_checkout_is_the_owners() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);

    let finished = f.start();

    assert!(f.handover(&finished, 1, 1).contains("owner's own checkout"));
}

#[test]
fn a_new_name_makes_the_branch_and_the_checkout_stays_on_it() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);

    let finished = f.start_on("fix/login");

    assert_eq!(finished.state.branch, "fix/login");
    assert_eq!(f.head_branch().as_deref(), Some("fix/login"));
    assert_eq!(f.log("fix/login"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
    assert_eq!(f.branches(), ["fix/login", "main"]);
}

#[test]
fn a_named_branch_that_exists_is_continued() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    f.git.must(&f.main, &["switch", "-q", "-c", "topic"]);
    std::fs::write(f.main.join("t.txt"), "t\n").unwrap();
    f.git.must(&f.main, &["add", "t.txt"]);
    f.git.must(&f.main, &["commit", "-q", "-m", "earlier"]);
    f.git.must(&f.main, &["switch", "-q", "main"]);

    f.start_on("topic");

    assert_eq!(f.log("topic"), ["first", "earlier", "Task 1"]);
}

#[test]
fn a_branch_that_is_checked_out_elsewhere_is_worked_on_there() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    let linked = f.link("topic");

    let finished = f.start_on("topic");

    assert_eq!(finished.state.branch, "topic");
    assert!(finished.state.in_place);
    assert!(linked.join("a.txt").exists());
    assert!(!f.main.join("a.txt").exists());
    assert_eq!(f.head_branch().as_deref(), Some("main"));
}

#[test]
fn a_run_started_in_a_linked_worktree_works_there() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    let linked = f.link("topic");

    let finished = f.go(Call::Start, &linked).0.unwrap();

    assert_eq!(finished.state.branch, "topic");
    assert_eq!(f.log("topic"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
}

#[test]
fn a_planner_may_name_the_branch() {
    let f = shared(vec![
        plan_naming("feat/api"),
        work("w1", "a.txt"),
        approve(),
    ]);

    let finished = f.start();

    assert_eq!(finished.state.branch, "feat/api");
    assert_eq!(f.log("feat/api"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
}

#[test]
fn an_approved_plan_starts_on_the_branch_it_names() {
    let f = shared(vec![work("w1", "a.txt"), approve()]);
    let mut plan = approved(1);
    plan.branch = Some("feat/api".to_string());

    let finished = f.start_with(NewRun {
        plan: Some(plan),
        ..new_run(None)
    });

    assert_eq!(finished.state.branch, "feat/api");
    assert_eq!(f.branches(), ["feat/api", "main"]);
}

#[test]
fn the_owners_branch_wins_over_the_planners() {
    let f = shared(vec![
        plan_naming("feat/api"),
        work("w1", "a.txt"),
        approve(),
    ]);

    let finished = f.start_on("mine");

    assert_eq!(finished.state.branch, "mine");
    assert_eq!(f.branches(), ["main", "mine"]);
}

#[test]
fn the_owners_branch_still_wins_after_a_pause_during_planning() {
    let f = shared(vec![
        fail("plan", "auth"),
        plan_naming("feat/api"),
        work("w1", "a.txt"),
        approve(),
    ]);
    let first = f.start_on("mine");
    assert_eq!(paused(&first).resume_phase, Phase::Planning);

    let finished = f.resume();

    assert_eq!(finished.state.branch, "mine");
    assert_eq!(f.branches(), ["main", "mine"]);
}

#[test]
fn a_planned_branch_that_is_checked_out_elsewhere_is_worked_on_there() {
    let f = shared(vec![plan_naming("topic"), work("w1", "a.txt"), approve()]);
    let linked = f.link("topic");

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.worktree, linked);
    assert_eq!(f.log("topic"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
    assert!(!f.main.join("a.txt").exists());
    assert_eq!(f.head_branch().as_deref(), Some("main"));
}

#[test]
fn a_planned_branch_in_a_busy_checkout_pauses_the_run_until_it_is_free() {
    let f = shared(vec![plan_naming("topic"), work("w1", "a.txt"), approve()]);
    let linked = f.link("topic");
    let held = Lock::acquire_file(f.git.checkout_lock(&linked).unwrap()).unwrap();

    let first = f.start();

    let message = &paused(&first).message;
    assert!(message.contains("another onerig run"), "{message}");
    drop(held);
    assert_eq!(f.resume().exit, Exit::Done);
    assert_eq!(f.log("topic"), ["first", "Task 1"]);
}

#[test]
fn a_run_in_its_own_worktree_moves_to_the_planned_branchs_checkout() {
    let mut f = shared(vec![plan_naming("topic"), work("w1", "a.txt"), approve()]);
    f.config.run.worktree = true;
    let linked = f.link("topic");

    let finished = f.start();

    assert_eq!(finished.state.worktree, linked);
    assert_eq!(f.log("topic"), ["first", "Task 1"]);
    assert_eq!(
        f.branches(),
        ["main", "topic"],
        "its own empty branch is gone"
    );
}

#[test]
fn a_run_with_its_own_worktree_stays_there_when_the_planner_names_the_owners_branch() {
    for approved_first in [false, true] {
        let steps = vec![work("w1", "a.txt"), approve()];
        let mut f = if approved_first {
            shared(steps)
        } else {
            shared([vec![plan_naming("main")], steps].concat())
        };
        f.config.run.worktree = true;
        let mut plan = approved(1);
        plan.branch = Some("main".to_string());

        let finished = f.start_with(NewRun {
            plan: approved_first.then_some(plan),
            ..new_run(None)
        });

        assert_eq!(finished.exit, Exit::Done);
        assert!(finished.state.branch.starts_with("onerig/"));
        assert_eq!(f.log("main"), ["first"]);
    }
}

#[test]
fn a_planned_branch_replaces_the_runs_own_when_every_run_has_a_worktree() {
    let mut f = shared(vec![
        plan_naming("feat/api"),
        work("w1", "a.txt"),
        approve(),
    ]);
    f.config.run.worktree = true;

    let finished = f.start();

    assert_eq!(finished.state.branch, "feat/api");
    assert_eq!(f.branches(), ["feat/api", "main"]);
    assert_eq!(f.head_branch().as_deref(), Some("main"));
}

#[test]
fn a_branch_name_git_refuses_stops_the_run_before_it_starts() {
    let f = one_task(vec![]);

    let (result, _) = f.go(Call::StartWith(new_run(Some("two words"))), &f.main);

    let error = result.unwrap_err().to_string();
    assert!(error.contains("two words"), "{error}");
    assert_eq!(f.branches(), ["main"]);
}

#[test]
fn a_busy_checkout_gives_the_second_run_a_branch_of_its_own() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    let _held = f.hold_checkout();

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert!(finished.state.branch.starts_with("onerig/"));
    assert!(!f.main.join("a.txt").exists());
    let reason = moved_reason(&records).unwrap();
    assert!(reason.contains("another run"), "{reason}");
}

#[test]
fn a_busy_checkout_leaves_a_named_branch_its_name() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    let _held = f.hold_checkout();

    let finished = f.start_on("topic");

    assert_eq!(finished.state.branch, "topic");
    assert!(!finished.state.in_place);
    assert_eq!(f.branches(), ["main", "topic"]);
    assert_eq!(f.head_branch().as_deref(), Some("main"));
}

#[test]
fn a_busy_checkout_that_holds_the_named_branch_is_an_error() {
    let f = one_task(vec![]);
    let _held = f.hold_checkout();

    let (result, _) = f.go(Call::StartWith(new_run(Some("main"))), &f.main);

    assert!(matches!(result.unwrap_err(), RunError::Busy(folder) if folder == f.main));
}

/// Waits for the worker's `half.txt` in the run's own worktree, reports
/// whether another run could take that checkout then, and stops the run.
fn try_own_worktree(f: &Fixture) -> thread::JoinHandle<bool> {
    let folder = f
        .data
        .join("onerig/worktrees/shop")
        .join(crate::store::run_id(NOW, 7));
    let (git, stop) = (f.git.clone(), f.stop.clone());
    thread::spawn(move || {
        while !folder.join("half.txt").exists() {
            thread::sleep(Duration::from_millis(10));
        }
        let taken = Lock::acquire_file(git.checkout_lock(&folder).unwrap()).is_ok();
        std::fs::remove_file(folder.join("half.txt")).unwrap();
        stop.stop();
        taken
    })
}

#[test]
fn a_run_holds_its_own_worktree_too_and_takes_it_again_at_resume() {
    let hang = json!({ "lane": "w1", "hang": true, "writes": [["half.txt", "x\n"]] });
    let mut f = one_task(vec![hang.clone(), hang]);
    f.config.run.worktree = true;

    let watcher = try_own_worktree(&f);
    f.start();
    assert!(!watcher.join().unwrap(), "the new run holds it");

    f.stop.clear_stop();
    let watcher = try_own_worktree(&f);
    f.resume();
    assert!(!watcher.join().unwrap(), "the resumed run holds it");
}

#[test]
fn a_run_that_was_moved_goes_on_from_earlier_work_that_holds_the_checkouts() {
    let f = shared(vec![work("w1", "a.txt"), approve()]);
    f.git.must(&f.main, &["branch", "older"]);
    f.git.must(&f.main, &["switch", "-q", "-c", "ahead"]);
    f.git
        .must(&f.main, &["commit", "-q", "--allow-empty", "-m", "more"]);
    let _held = f.hold_checkout();
    let on = |base| NewRun {
        plan: Some(approved(1)),
        base: Some(base),
        ..new_run(None)
    };

    let behind = f.start_with(on("older"));

    assert_eq!(f.log(&behind.state.branch), ["first", "more", "Task 1"]);
}

/// `[worktree]` commands that would show in the folder they ran in.
fn set_hooks(f: &mut Fixture) {
    f.config.worktree.on_create = Some("echo x> made.txt".to_string());
    f.config.worktree.on_finish = Some("echo x> cleaned.txt".to_string());
}

#[test]
fn the_worktree_commands_never_run_in_the_owners_checkout() {
    let mut f = one_task(vec![work("w1", "a.txt"), approve()]);
    set_hooks(&mut f);

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    assert_eq!(hooks(&records), []);
    assert!(!f.main.join("made.txt").exists());
    assert!(!f.main.join("cleaned.txt").exists());
}

#[test]
fn a_run_that_was_moved_out_of_a_busy_checkout_gets_the_worktree_commands() {
    let mut f = one_task(vec![work("w1", "a.txt"), approve()]);
    set_hooks(&mut f);
    let _held = f.hold_checkout();

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(hooks(&records).len(), 2);
    assert!(finished.state.worktree.join("cleaned.txt").exists());
    assert!(!f.main.join("made.txt").exists());
}

#[test]
fn a_run_that_moves_to_the_planned_branchs_checkout_runs_no_worktree_commands() {
    let mut f = fixture(
        r#"["w1"]"#,
        1,
        vec![plan_naming("feature"), work("w1", "a.txt"), approve()],
    );
    set_hooks(&mut f);
    let linked = f.link("feature");

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.worktree, linked);
    assert_eq!(hooks(&records), []);
    assert!(!linked.join("made.txt").exists());
}

#[test]
fn on_create_finds_the_planned_branch_in_the_runs_own_worktree() {
    let mut f = fixture(
        r#"["w1"]"#,
        1,
        vec![plan_naming("feature"), work("w1", "a.txt"), approve()],
    );
    f.config.worktree.on_create = Some("git rev-parse --abbrev-ref HEAD".to_string());

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().state.branch, "feature");
    let tail = records.iter().find_map(|record| match &record.entry {
        LogEntry::State(StateEvent::Worktree { tail, .. }) => Some(tail.trim()),
        _ => None,
    });
    assert_eq!(tail, Some("feature"));
}

#[test]
fn a_checkout_on_no_branch_gives_the_run_one_of_its_own() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    f.git.must(&f.main, &["checkout", "-q", "--detach"]);

    let (result, records) = f.go(Call::Start, &f.main);

    assert!(result.unwrap().state.branch.starts_with("onerig/"));
    assert!(moved_reason(&records).unwrap().contains("no branch"));
}

#[test]
fn a_paused_run_gives_the_checkout_back_and_resumes_in_it() {
    let f = one_task(vec![fail("w1", "timeout"), work("w1", "a.txt"), approve()]);
    assert_eq!(f.start().exit, Exit::Paused);
    drop(f.hold_checkout());

    let finished = f.resume();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(f.log("main"), ["first", "Task 1"]);
}

#[test]
fn a_resumed_run_returns_to_its_branch() {
    let f = one_task(vec![fail("w1", "timeout"), work("w1", "a.txt"), approve()]);
    assert_eq!(f.start_on("topic").exit, Exit::Paused);
    f.git.must(&f.main, &["switch", "-q", "main"]);

    let finished = f.resume();

    assert_eq!(finished.state.branch, "topic");
    assert_eq!(f.log("topic"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
}

#[test]
fn a_resumed_run_whose_branch_is_gone_goes_on_where_the_checkout_is() {
    let f = one_task(vec![fail("w1", "timeout"), work("w1", "a.txt"), approve()]);
    assert_eq!(f.start_on("topic").exit, Exit::Paused);
    f.git.must(&f.main, &["switch", "-q", "main"]);
    f.git.must(&f.main, &["branch", "-D", "topic"]);

    let finished = f.resume();

    assert_eq!(finished.state.branch, "main");
    assert_eq!(f.log("main"), ["first", "Task 1"]);
}

#[test]
fn a_resume_in_a_busy_checkout_is_an_error() {
    let f = one_task(vec![fail("w1", "timeout")]);
    assert_eq!(f.start().exit, Exit::Paused);
    let _held = f.hold_checkout();

    let (result, _) = f.go(Call::Resume(None), &f.main);

    assert!(matches!(result.unwrap_err(), RunError::Busy(_)));
}

#[test]
fn a_finished_run_is_rewound_until_the_owner_commits_on_top() {
    let f = shared(vec![
        plan(2),
        work("w1", "a.txt"),
        approve(),
        work("w1", "b.txt"),
        approve(),
    ]);
    let state = f.start().state;
    f.git
        .must(&f.main, &["commit", "-q", "--allow-empty", "-m", "mine"]);

    let refused = crate::rewind::plan(&f.git, &f.main, &state, Some(2)).unwrap_err();

    assert!(refused.to_string().contains("did not make"), "{refused}");
    f.git.must(&f.main, &["reset", "-q", "--hard", "HEAD~1"]);
    let plan = crate::rewind::plan(&f.git, &f.main, &state, Some(2)).unwrap();
    crate::rewind::apply(&f.git, &f.main, &state, &plan, false, NOW).unwrap();
    assert_eq!(f.log("main"), ["first", "Task 1"]);
}

const PROGRESS: &str = ".onerig/progress.md";

impl Fixture {
    /// Commits a file at `PROGRESS`, where a run writes and removes its own, on
    /// the branch checked out in `folder`.
    fn track_progress(&self, folder: &Path) {
        std::fs::create_dir_all(folder.join(".onerig")).unwrap();
        std::fs::write(folder.join(PROGRESS), "tracked\n").unwrap();
        self.git.must(folder, &["add", "-f", PROGRESS]);
        self.git.must(folder, &["commit", "-q", "-m", "track"]);
    }

    fn topic_tracking_progress(&self) {
        self.git.must(&self.main, &["switch", "-q", "-c", "topic"]);
        self.track_progress(&self.main);
        self.git.must(&self.main, &["switch", "-q", "main"]);
    }
}

#[test]
fn a_named_branch_that_tracks_the_runs_own_files_is_refused_and_left_again() {
    for own_worktree in [false, true] {
        let mut f = one_task(vec![]);
        f.config.run.worktree = own_worktree;
        f.topic_tracking_progress();

        let (result, _) = f.go(Call::StartWith(new_run(Some("topic"))), &f.main);

        let error = result.unwrap_err().to_string();
        assert!(error.contains("branch topic tracks"), "{error}");
        assert_eq!(f.head_branch().as_deref(), Some("main"));
        assert_eq!(f.git.checkout_of(&f.main, "topic").unwrap(), None);
    }
}

#[test]
fn a_linked_checkout_that_tracks_the_runs_own_files_keeps_the_owners_edits() {
    for named in [Some("topic"), None] {
        let f = one_task(vec![]);
        let linked = f.link("topic");
        f.track_progress(&linked);
        std::fs::write(linked.join(PROGRESS), "half an edit\n").unwrap();
        let cwd = if named.is_some() { &f.main } else { &linked };

        let (result, _) = f.go(Call::StartWith(new_run(named)), cwd);

        let error = result.unwrap_err().to_string();
        assert!(error.contains(PROGRESS), "{error}");
        let kept = std::fs::read_to_string(linked.join(PROGRESS)).unwrap();
        assert_eq!(kept, "half an edit\n");
    }
}

#[test]
fn a_planned_branch_that_tracks_the_runs_own_files_pauses_the_run() {
    let f = shared(vec![plan_naming("topic")]);
    f.topic_tracking_progress();

    let finished = f.start();

    let message = &paused(&finished).message;
    assert!(message.contains("branch topic tracks"), "{message}");
    assert_eq!(finished.state.branch, "main");
    assert_eq!(f.head_branch().as_deref(), Some("main"));
}

#[test]
fn a_planned_branch_in_a_checkout_that_tracks_the_runs_own_files_is_left_alone() {
    let f = shared(vec![plan_naming("topic")]);
    let linked = f.link("topic");
    f.track_progress(&linked);
    std::fs::write(linked.join(PROGRESS), "half an edit\n").unwrap();

    let finished = f.start();

    let message = &paused(&finished).message;
    assert!(message.contains("branch topic tracks"), "{message}");
    assert_eq!(finished.state.worktree, f.main);
    let kept = std::fs::read_to_string(linked.join(PROGRESS)).unwrap();
    assert_eq!(kept, "half an edit\n");
}

#[test]
fn a_resume_does_not_move_to_a_branch_that_tracks_the_runs_own_files() {
    let f = one_task(vec![fail("w1", "timeout")]);
    assert_eq!(f.start_on("topic").exit, Exit::Paused);
    f.git.must(&f.main, &["switch", "-q", "main"]);
    f.git.must(&f.main, &["branch", "-D", "topic"]);
    f.track_progress(&f.main);

    let (result, _) = f.go(Call::Resume(None), &f.main);

    let error = result.unwrap_err().to_string();
    assert!(error.contains("branch main tracks"), "{error}");
    assert!(f.main.join(PROGRESS).exists());
}

#[test]
fn a_resume_is_refused_when_the_runs_branch_tracks_its_own_files_by_now() {
    for moved_away in [false, true] {
        let f = one_task(vec![fail("w1", "timeout")]);
        assert_eq!(f.start_on("topic").exit, Exit::Paused);
        f.track_progress(&f.main);
        if moved_away {
            f.git.must(&f.main, &["switch", "-q", "main"]);
        } else {
            std::fs::write(f.main.join(PROGRESS), "half an edit\n").unwrap();
        }
        let before = f.head_branch();

        let (result, _) = f.go(Call::Resume(None), &f.main);

        let error = result.unwrap_err().to_string();
        assert!(error.contains("branch topic tracks"), "{error}");
        assert_eq!(f.head_branch(), before);
        if !moved_away {
            let kept = std::fs::read_to_string(f.main.join(PROGRESS)).unwrap();
            assert_eq!(kept, "half an edit\n");
        }
    }
}

#[test]
fn a_resume_in_the_runs_own_worktree_leaves_tracked_files_alone() {
    let mut f = one_task(vec![fail("w1", "timeout")]);
    f.config.run.worktree = true;
    let own = f.start().state.worktree;
    f.track_progress(&own);

    let (result, _) = f.go(Call::Resume(None), &f.main);

    let error = result.unwrap_err().to_string();
    assert!(error.contains(PROGRESS), "{error}");
    assert!(own.join(PROGRESS).exists());
}

#[test]
fn the_owners_unfinished_merge_is_not_committed_for_them() {
    let f = one_task(vec![work("w1", "a.txt"), approve()]);
    f.git.must(&f.main, &["switch", "-q", "-c", "side"]);
    f.git
        .must(&f.main, &["commit", "-q", "--allow-empty", "-m", "side"]);
    f.git.must(&f.main, &["switch", "-q", "main"]);
    f.git
        .must(&f.main, &["merge", "-q", "--no-commit", "--no-ff", "side"]);

    let first = f.start();

    assert_eq!(paused(&first).reason, PauseReason::GitError);
    let message = &paused(&first).message;
    assert!(message.contains("unfinished merge"), "{message}");
    assert_eq!(f.log("main"), ["first"]);
    f.git.must(&f.main, &["merge", "--abort"]);
    assert_eq!(f.resume().exit, Exit::Done);
    assert_eq!(f.log("main"), ["first", "Task 1"]);
}

/// Reports a process group for its first worker job and dies, as onerig does
/// when it is killed while a worker runs.
#[cfg(unix)]
struct Killed(FakeRunner);

#[cfg(unix)]
impl crate::runner::Runner for Killed {
    fn preflight(&mut self, lane: &str) -> Result<crate::runner::Probe, ProbeError> {
        self.0.preflight(lane)
    }

    fn quota(&mut self, lane: &str) -> Option<crate::runner::QuotaReport> {
        self.0.quota(lane)
    }

    fn run(
        &mut self,
        lane: &str,
        job: &Job,
        on_spawn: &mut dyn FnMut(i32),
        on_event: &mut dyn FnMut(HarnessEvent),
    ) -> Outcome {
        if job.role == Role::Worker {
            // SAFETY: getpgrp has no preconditions.
            on_spawn(unsafe { libc::getpgrp() });
            panic!("killed");
        }
        self.0.run(lane, job, on_spawn, on_event)
    }
}

#[cfg(unix)]
#[test]
fn a_worker_that_outlives_onerig_keeps_other_runs_out_of_its_checkout() {
    let f = one_task(vec![]);
    let mut runner = Killed(FakeRunner::new(&f.script, f.stop.clone()).unwrap());
    let env = Env {
        git: &f.git,
        runner: &mut runner,
        clock: &|| NOW,
        pid: 7,
        stop: &f.stop,
        sink: &mut |_| {},
        data_home: &f.data,
    };
    let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        start_with(&f.config, &f.main, new_run(None), env)
    }));
    assert!(killed.is_err());

    let held = Lock::acquire_file(f.git.checkout_lock(&f.main).unwrap());

    assert!(
        matches!(held, Err(LockError::OrphanGroup { .. })),
        "{:?}",
        held.err()
    );
}

#[cfg(unix)]
#[test]
fn the_checkouts_lock_names_a_running_check_and_forgets_it_afterwards() {
    let mut f = one_task(vec![work("w1", "a.txt"), approve()]);
    let wait = "until grep -q '\"pgid\":[0-9]' .git/onerig.lock; do sleep 0.01; done";
    f.config.run.check = Some(wait.to_string());
    f.config.run.job_timeout = Duration::from_secs(5);

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let lock = std::fs::read_to_string(f.git.checkout_lock(&f.main).unwrap()).unwrap();
    assert!(lock.contains("\"pgid\":null"), "{lock}");
}

/// A worker step that leaves the checkout on `branch`, which exists already.
fn work_and_switch(branch: &str, mut step: Value) -> Value {
    let head = format!("ref: refs/heads/{branch}\n");
    let writes = step["writes"].as_array_mut().unwrap();
    writes.push(json!([".git/HEAD", head]));
    step
}

#[test]
fn the_branch_a_worker_made_survives_a_pause_before_the_review() {
    let f = one_task(vec![
        work_and_switch("made", work("w1", "a.txt")),
        fail("review", "auth"),
        approve(),
    ]);
    f.git.must(&f.main, &["branch", "made"]);
    let first = f.start();
    assert_eq!(paused(&first).resume_phase, Phase::Reviewing);
    assert_eq!(first.state.branch, "made");

    let finished = f.resume();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.branch, "made");
    assert_eq!(f.log("made"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
}

#[test]
fn the_branch_a_failed_worker_made_is_the_next_attempts_too() {
    let failed = writes_then_fail("w1", "a.txt", vec![], "auth");
    let f = one_task(vec![
        work_and_switch("made", failed),
        work("w1", "b.txt"),
        approve(),
    ]);
    f.git.must(&f.main, &["branch", "made"]);
    assert_eq!(f.start().exit, Exit::Paused);

    f.resume();

    assert_eq!(f.log("made"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
}

/// Runs one task whose worker leaves the checkout as `script` does.
#[cfg(unix)]
fn run_with_worker_moving(script: &str) -> (Fixture, Finished) {
    let mut f = one_task(vec![work("w1", "a.txt"), approve()]);
    // The check runs after the worker and before the commit, in the checkout.
    f.config.run.check = Some(script.to_string());
    let finished = f.start();
    (f, finished)
}

#[cfg(unix)]
#[test]
fn a_task_that_makes_a_branch_is_committed_on_it() {
    let (f, finished) = run_with_worker_moving("git switch -q -c made");

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.branch, "made");
    assert_eq!(f.log("made"), ["first", "Task 1"]);
    assert_eq!(f.log("main"), ["first"]);
}

#[cfg(unix)]
#[test]
fn a_checkout_that_moved_to_other_history_pauses_the_run() {
    let (f, finished) =
        run_with_worker_moving("git checkout -q --orphan else && git commit -q -m other README");

    let paused = paused(&finished);
    assert_eq!(paused.reason, PauseReason::GitError);
    assert!(
        paused.message.contains("left branch main"),
        "{}",
        paused.message
    );
    assert_eq!(f.log("main"), ["first"]);
}
