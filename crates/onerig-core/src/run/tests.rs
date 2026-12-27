//! State machine tests with the scripted runner against real repositories:
//! one test per pause reason and per path through a task.

mod cleanup;
mod in_place;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::config::{self, Config, HarnessKind, Profile};
use crate::fake::FakeRunner;
use crate::halt::Halt;
use crate::store::WorktreeHook;

const NOW: u64 = 1_795_464_900_000;

struct Fixture {
    _tmp: tempfile::TempDir,
    main: PathBuf,
    data: PathBuf,
    script: PathBuf,
    config: Config,
    git: Git,
    stop: Halt,
}

fn quota_until(lane: &str, until: u64) -> Value {
    json!({ "lane": lane, "outcome": { "type": "failed", "kind": "quota",
            "message": "quota happened", "reset_at": until } })
}

fn make_claude_account(lane: &mut crate::config::Lane, account: &str) {
    lane.harness = HarnessKind::Claude;
    lane.model = Some("opus".into());
    lane.account = Some(account.into());
}

/// A repository with one commit, fake lanes plan, review, w1 and w2, a manual
/// agy lane gemini, and the given worker chain and script steps.
fn fixture(workers: &str, max_attempts: u32, steps: Vec<Value>) -> Fixture {
    fixture_with_check(workers, max_attempts, None, steps)
}

/// `fixture` with an optional `[run] check`.
fn fixture_with_check(
    workers: &str,
    max_attempts: u32,
    check: Option<&str>,
    steps: Vec<Value>,
) -> Fixture {
    fixture_with_settings(workers, max_attempts, None, check, steps)
}

/// `fixture` with an optional `[run] check` and `[run] job_timeout`.
fn fixture_with_timeout(
    workers: &str,
    max_attempts: u32,
    job_timeout: &str,
    check: Option<&str>,
    steps: Vec<Value>,
) -> Fixture {
    fixture_with_settings(workers, max_attempts, Some(job_timeout), check, steps)
}

fn fixture_with_settings(
    workers: &str,
    max_attempts: u32,
    job_timeout: Option<&str>,
    check: Option<&str>,
    steps: Vec<Value>,
) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = crate::worktree::canonical(tmp.path()).unwrap();
    let main = root.join("shop");
    std::fs::create_dir(&main).unwrap();
    let git = Git::isolated();
    git.must(&main, &["init", "-q", "-b", "main"]);
    git.must(&main, &["config", "user.name", "Test"]);
    git.must(&main, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(main.join("README"), "hello\n").unwrap();
    git.must(&main, &["add", "README"]);
    git.must(&main, &["commit", "-q", "-m", "first"]);
    let script = root.join("script.json");
    std::fs::write(&script, json!({ "steps": steps }).to_string()).unwrap();
    let fake = |name: &str| {
        format!(
            "[lanes.{name}]\nharness = \"fake\"\nscript = '{}'\n",
            script.display()
        )
    };
    let check = check
        .map(|command| format!("check = '{command}'\n"))
        .unwrap_or_default();
    let timeout = job_timeout
        .map(|value| format!("job_timeout = \"{value}\"\n"))
        .unwrap_or_default();
    let text = format!(
        "[run]\nmax_attempts = {max_attempts}\n{timeout}{check}\n[roles]\nplanner = [\"plan\"]\n\
         reviewer = [\"review\"]\nworker = {workers}\n\n{}{}{}{}[lanes.gemini]\nharness = \"agy\"\n\
         model = \"m\"\n",
        fake("plan"),
        fake("review"),
        fake("w1"),
        fake("w2"),
    );
    let mut config = config::parse(&text, true).unwrap();
    // `in_place.rs` covers runs in the checkout itself.
    config.run.worktree = true;
    // Two worker lanes with their own logins: a quota mark on one must not
    // spill onto the other unless a test asks for that.
    make_claude_account(config.lanes.get_mut("w1").unwrap(), "one");
    make_claude_account(config.lanes.get_mut("w2").unwrap(), "two");
    Fixture {
        config,
        data: root.join("data"),
        _tmp: tmp,
        main,
        script,
        git,
        stop: Halt::new(),
    }
}

type Ran = (Result<Finished, RunError>, Vec<LogRecord>);

enum Call<'c> {
    Start,
    Resume(Option<&'c str>),
    StartWith(NewRun<'c>),
    StartProfile(&'c str),
}

impl Fixture {
    fn go(&self, call: Call<'_>, cwd: &Path) -> Ran {
        let mut runner = FakeRunner::new(&self.script, self.stop.clone()).unwrap();
        let mut records = Vec::new();
        let clock = || NOW;
        let env = Env {
            git: &self.git,
            runner: &mut runner,
            clock: &clock,
            pid: 7,
            stop: &self.stop,
            sink: &mut |record| records.push(record.clone()),
            data_home: &self.data,
        };
        let result = self.call(call, cwd, env);
        (result, records)
    }

    /// Runs a call outside git, as a plain folder does.
    fn go_plain(&self, call: Call<'_>, cwd: &Path) -> Ran {
        let git = Git::new();
        let stop = Halt::new();
        let mut runner = FakeRunner::new(&self.script, stop.clone()).unwrap();
        let mut records = Vec::new();
        let clock = || NOW;
        let env = Env {
            git: &git,
            runner: &mut runner,
            clock: &clock,
            pid: 1,
            stop: &stop,
            sink: &mut |record| records.push(record.clone()),
            data_home: &self.data,
        };
        let result = self.call(call, cwd, env);
        (result, records)
    }

    fn call<'a>(&'a self, call: Call<'_>, cwd: &Path, env: Env<'a>) -> Result<Finished, RunError> {
        match call {
            Call::Start => start(&self.config, cwd, "the goal", env),
            Call::Resume(id) => resume(&self.config, cwd, id, env),
            Call::StartWith(new) => start_with(&self.config, cwd, new, env),
            Call::StartProfile(profile) => {
                start_with_profile(&self.config, cwd, new_run(None), Some(profile), env)
            }
        }
    }

    fn start_with(&self, new: NewRun<'_>) -> Finished {
        self.go(Call::StartWith(new), &self.main).0.unwrap()
    }

    fn start(&self) -> Finished {
        self.go(Call::Start, &self.main).0.unwrap()
    }

    fn start_profile(&self, profile: &str) -> Finished {
        self.go(Call::StartProfile(profile), &self.main).0.unwrap()
    }

    fn resume(&self) -> Finished {
        self.go(Call::Resume(None), &self.main).0.unwrap()
    }

    fn subjects(&self, branch: &str) -> Vec<String> {
        self.git
            .must(
                &self.main,
                &["log", "--format=%s", &format!("main..{branch}")],
            )
            .lines()
            .rev()
            .map(str::to_string)
            .collect()
    }

    fn handover(&self, finished: &Finished, task: usize, attempt: u32) -> String {
        let dir = RunDir::open(&self.main, &finished.run_id).unwrap();
        std::fs::read_to_string(dir.handover_path(task, attempt)).unwrap()
    }

    /// The jobs the fake runner received, in call order.
    fn jobs(&self) -> Vec<Value> {
        std::fs::read_to_string(crate::fake::jobs_file(&self.script))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn worker_jobs(&self) -> Vec<Value> {
        self.jobs()
            .into_iter()
            .filter(|job| job["role"] == "worker")
            .collect()
    }

    /// Stops the run once the hanging step has written `file` in the run's
    /// worktree, so the stop lands inside the worker job and not during planning.
    fn stop_once_written(&self, file: &str) -> thread::JoinHandle<()> {
        let path = self
            .data
            .join("onerig/worktrees/shop")
            .join(crate::store::run_id(NOW, 7))
            .join(file);
        let stop = self.stop.clone();
        thread::spawn(move || {
            while !path.exists() {
                thread::sleep(Duration::from_millis(10));
            }
            stop.stop();
        })
    }
}

fn new_run(branch: Option<&str>) -> NewRun<'_> {
    NewRun {
        goal: "the goal",
        plan: None,
        base: None,
        branch,
    }
}

fn plan(tasks: usize) -> Value {
    plan_on("plan", tasks)
}

fn plan_on(lane: &str, tasks: usize) -> Value {
    let tasks: Vec<Value> = (1..=tasks)
        .map(|i| {
            json!({ "id": format!("t{i}"), "title": format!("Task {i}"),
                    "instructions": "Do it.", "acceptance": ["It is done"] })
        })
        .collect();
    json!({ "lane": lane, "outcome": { "type": "done", "text": "", "structured": { "tasks": tasks } } })
}

fn work(lane: &str, file: &str) -> Value {
    json!({ "lane": lane, "writes": [[file, "content\n"]],
            "events": [{ "type": "text", "text": format!("{lane} wrote {file}") }],
            "outcome": { "type": "done", "text": "done", "structured": null } })
}

fn work_session(lane: &str, file: &str, session: &str) -> Value {
    json!({ "lane": lane, "session": session, "writes": [[file, "content\n"]],
            "events": [{ "type": "text", "text": format!("{lane} wrote {file}") }],
            "outcome": { "type": "done", "text": "done", "structured": null } })
}

fn fail(lane: &str, kind: &str) -> Value {
    json!({ "lane": lane, "outcome": { "type": "failed", "kind": kind,
            "message": format!("{kind} happened"), "reset_at": null } })
}

fn tool(name: &str, detail: &str) -> Value {
    json!({ "type": "tool", "name": name, "detail": detail })
}

fn events_then_fail(lane: &str, events: Vec<Value>, kind: &str) -> Value {
    json!({ "lane": lane, "events": events,
            "outcome": { "type": "failed", "kind": kind,
                         "message": format!("{kind} happened"), "reset_at": null } })
}

/// A failing job that also writes a file, so the next hand-over has a diff.
fn writes_then_fail(lane: &str, file: &str, events: Vec<Value>, kind: &str) -> Value {
    let mut job = events_then_fail(lane, events, kind);
    job["writes"] = json!([[file, "content\n"]]);
    job
}

fn approve() -> Value {
    approve_on("review")
}

fn approve_on(lane: &str) -> Value {
    json!({ "lane": lane, "outcome": { "type": "done", "text": "", "structured":
            { "verdict": "approve", "summary": "Good." } } })
}

fn revise(note: &str) -> Value {
    json!({ "lane": "review", "outcome": { "type": "done", "text": "", "structured":
            { "verdict": "revise", "summary": "No.", "issues": [{ "file": "a.txt", "note": note }] } } })
}

fn paused(finished: &Finished) -> &Paused {
    assert_eq!(finished.exit, Exit::Paused);
    finished.state.paused.as_ref().unwrap()
}

#[test]
fn a_worker_guard_log_becomes_blocked_records_and_is_removed() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [[".onerig/guard.log", "git push\nsudo ls\n"],
                               ["a.txt", "content\n"]],
                    "outcome": { "type": "done", "text": "done", "structured": null } }),
            approve(),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    let blocked: Vec<(Option<&str>, &str)> = records
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::Harness(HarnessEvent::Blocked { command }) => {
                Some((record.lane.as_deref(), command.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(blocked, [(Some("w1"), "git push"), (Some("w1"), "sudo ls")]);
    assert!(!finished.state.worktree.join(".onerig/guard.log").exists());
}

#[test]
fn a_plan_of_two_tasks_becomes_two_commits_on_the_run_branch() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(2),
            work("w1", "a.txt"),
            approve(),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(f.subjects(&finished.state.branch), ["Task 1", "Task 2"]);
    assert_eq!(
        f.git
            .must(&f.main, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim(),
        "main"
    );
    assert!(!f.git.is_dirty(&f.main).unwrap());
    assert!(!finished.state.worktree.join(".onerig/handover.md").exists());
}

#[test]
fn a_second_tasks_hand_over_lists_the_first_task_and_its_files() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(2),
            work("w1", "a.txt"),
            approve(),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(!finished.state.approved, "a finished run keeps no approval");
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    let first = jobs[0]["prompt"].as_str().unwrap();
    assert!(!first.contains("# Earlier tasks of this run"), "{first}");
    let second = jobs[1]["prompt"].as_str().unwrap();
    assert!(second.contains("# Earlier tasks of this run\n"), "{second}");
    assert!(second.contains("- 1 (t1) Task 1: a.txt"), "{second}");
}

#[test]
fn a_plain_folders_second_task_hand_over_lists_the_first_task() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(2),
            work("w1", "a.txt"),
            approve(),
            work("w1", "b.txt"),
            approve(),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (result, _) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    let second = jobs[1]["prompt"].as_str().unwrap();
    assert!(second.contains("# Earlier tasks of this run\n"), "{second}");
    assert!(second.contains("- 1 (t1) Task 1: a.txt"), "{second}");
}

#[test]
fn a_resumed_run_lists_the_earlier_task_from_its_log() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(2),
            work("w1", "a.txt"),
            approve(),
            fail("w1", "quota"),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let (first, _) = f.go(Call::Start, &f.main);
    let first = first.unwrap();
    assert_eq!(paused(&first).reason, PauseReason::NoLane);
    let (second, _) = f.go(Call::Resume(None), &f.main);
    let second = second.unwrap();

    assert_eq!(second.exit, Exit::Done);
    let handover = f.handover(&second, 2, 2);
    assert!(handover.contains("- 1 (t1) Task 1: a.txt"), "{handover}");
}

#[test]
fn a_revise_gives_the_next_attempt_the_issues_on_the_same_lane() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            work("w1", "a.txt"),
            revise("Use b."),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let second = f.handover(&finished, 1, 2);
    assert!(second.contains("(review asked for changes)"));
    assert!(second.contains("# Review issues to fix\n- a.txt: Use b."));
    assert!(second.contains("+content"));
}

#[test]
fn the_same_diff_reviewed_twice_pauses_as_stuck_without_a_third_review() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            work("w1", "a.txt"),
            revise("Use b."),
            // The second attempt changes nothing: same file, same bytes.
            work("w1", "a.txt"),
            revise("Use b."),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    let pause = paused(&finished);
    assert_eq!(pause.reason, PauseReason::Stuck);
    assert!(
        pause.message.contains("the same changes twice"),
        "{}",
        pause.message
    );
    assert!(pause.message.contains("a.txt: Use b."), "{}", pause.message);
    assert_eq!(pause.resume_phase, Phase::Executing);
    // One reviewer call for the unchanged diff, not two.
    let reviews = f
        .jobs()
        .iter()
        .filter(|job| job["role"] == "reviewer")
        .count();
    assert_eq!(reviews, 1, "{:?}", f.jobs());
    assert!(
        records.iter().any(|record| matches!(
            &record.entry,
            LogEntry::State(StateEvent::Paused {
                reason: PauseReason::Stuck,
                ..
            })
        )),
        "the pause is in the log"
    );
    // The pause message names the way by hand, as every executing pause does.
    assert!(pause.message.contains("onerig resume"), "{}", pause.message);
}

#[test]
fn a_revise_resumes_the_same_lane_with_the_short_prompt() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            work_session("w1", "b.txt", "ses_two"),
            approve(),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["resume"], Value::Null);
    assert_eq!(jobs[0]["persist"], true);
    assert_eq!(jobs[1]["resume"], "ses_one");
    assert_eq!(jobs[1]["persist"], true);

    let short = jobs[1]["prompt"].as_str().unwrap();
    assert!(short.starts_with("# onerig: changes requested\n"));
    assert!(short.contains("task 1 of 1, attempt 2"));
    assert!(short.contains("Task: Task 1. Goal: the goal."));
    assert!(short.contains("- a.txt: Use b."));
    assert!(short.ends_with("Make these changes in the same directory, then stop.\n"));

    // The path's spelling differs by platform (Windows mixes separators), so
    // the run and the file name are what is checked.
    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    let handover = dir.handover_path(1, 2);
    let file_name = handover.file_name().unwrap().to_string_lossy();
    let context = short
        .lines()
        .find(|line| line.starts_with("Full context"))
        .unwrap();
    assert!(context.contains(&finished.run_id), "{short}");
    assert!(context.ends_with(file_name.as_ref()), "{short}");
    assert_eq!(
        std::fs::read_to_string(dir.resumed_path(1, 2)).unwrap(),
        short
    );
    let full = f.handover(&finished, 1, 2);
    assert!(full.starts_with("# onerig task\n"));
    assert!(full.contains("(review asked for changes)"));
    assert!(full.contains("# Review issues to fix\n- a.txt: Use b."));
    assert!(records.iter().any(|record| matches!(
        &record.entry,
        LogEntry::Policy(PolicyEvent::Resumed { lane, session })
            if lane == "w1" && session == "ses_one"
    )));
    assert_eq!(finished.state.session, None);
}

#[test]
fn a_failed_check_resumes_the_same_lane_with_the_check_note() {
    let f = fixture_with_check(
        r#"["w1"]"#,
        2,
        Some("exit 3"),
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            work_session("w1", "b.txt", "ses_two"),
        ],
    );

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1]["resume"], "ses_one");
    let short = jobs[1]["prompt"].as_str().unwrap();
    assert!(short.starts_with("# onerig: changes requested"));
    assert!(short.contains("- (check): exit 3"), "{short}");
    assert!(f.handover(&finished, 1, 2).contains("(check failed)"));
}

#[test]
fn a_quota_or_a_lane_change_starts_cold() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            fail("w1", "quota"),
            work("w2", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[1]["resume"], "ses_one");
    assert_eq!(jobs[2]["resume"], Value::Null);
    let cold = jobs[2]["prompt"].as_str().unwrap();
    assert!(cold.starts_with("# onerig task\n"));
    assert!(cold.contains("(quota exhausted)"));
}

#[test]
fn an_approved_task_clears_the_session_for_the_next_task() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(2),
            work_session("w1", "a.txt", "ses_one"),
            approve(),
            work_session("w1", "b.txt", "ses_two"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["resume"], Value::Null);
    assert_eq!(jobs[1]["resume"], Value::Null);
    assert_eq!(finished.state.session, None);
    // The last worker's own session is the pointer copass gets, so the next
    // task's worker replaces the one before.
    assert_eq!(
        finished
            .state
            .last_worker_session
            .as_ref()
            .map(|session| session.id.as_str()),
        Some("ses_two")
    );
}

#[test]
fn an_approved_task_forgets_the_previous_tasks_last_worker_session() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(2),
            work_session("w1", "a.txt", "ses_one"),
            approve(),
            fail("w1", "quota"),
        ],
    );

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    assert_eq!(finished.state.session, None);
    assert!(finished.state.last_worker_session.is_none());
}

#[test]
fn a_later_worker_job_replaces_the_session_id() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("First."),
            work_session("w1", "b.txt", "ses_two"),
            revise("Second."),
            work_session("w1", "c.txt", "ses_three"),
            approve(),
        ],
    );

    let _finished = f.start();

    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[1]["resume"], "ses_one");
    assert_eq!(jobs[2]["resume"], "ses_two");
}

#[test]
fn resume_sessions_off_keeps_the_full_prompt_and_unsaved_jobs() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            work_session("w1", "b.txt", "ses_two"),
            approve(),
        ],
    );
    f.config.run.resume_sessions = false;

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["persist"], false);
    assert_eq!(jobs[1]["persist"], false);
    assert_eq!(jobs[1]["resume"], Value::Null);
    let cold = jobs[1]["prompt"].as_str().unwrap();
    assert!(cold.starts_with("# onerig task\n"));
    assert!(cold.contains("# Review issues to fix"));
}

#[test]
fn a_pause_while_executing_clears_the_session_and_resume_starts_cold() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1", "session": "ses_one", "hang": true,
                    "writes": [["half.txt", "x\n"]] }),
            work_session("w1", "a.txt", "ses_two"),
            approve(),
        ],
    );
    let stopper = f.stop_once_written("half.txt");

    let first = f.start();
    stopper.join().unwrap();
    assert_eq!(paused(&first).reason, PauseReason::Interrupted);
    assert_eq!(first.state.session, None);
    // The pointer copass uses outlives the pause the resumable session does
    // not survive.
    assert_eq!(
        first
            .state
            .last_worker_session
            .as_ref()
            .map(|session| (session.lane.as_str(), session.id.as_str())),
        Some(("w1", "ses_one"))
    );
    f.stop.clear_stop();

    let second = f.resume();

    assert_eq!(second.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["resume"], Value::Null);
    assert_eq!(jobs[1]["resume"], Value::Null);
}

#[test]
fn a_plain_folder_run_never_resumes_and_never_persists_worker_sessions() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            work_session("w1", "b.txt", "ses_two"),
            approve(),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (result, _records) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    assert!(finished.state.branch.is_empty());
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["persist"], false);
    assert_eq!(jobs[1]["persist"], false);
    assert_eq!(jobs[1]["resume"], Value::Null);
    assert!(
        jobs[1]["prompt"]
            .as_str()
            .unwrap()
            .starts_with("# onerig task\n")
    );
}

#[test]
fn a_resumed_job_that_fails_before_any_output_is_retried_cold_without_another_attempt() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            fail("w1", "unknown"),
            work_session("w1", "b.txt", "ses_two"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.attempts_used, 2);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[1]["resume"], "ses_one");
    assert!(
        jobs[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("# onerig: changes requested")
    );
    assert_eq!(jobs[2]["resume"], Value::Null);
    let cold = jobs[2]["prompt"].as_str().unwrap();
    assert!(cold.starts_with("# onerig task\n"));
    assert!(cold.contains("(review asked for changes)"));
}

#[test]
fn a_resumed_job_is_retried_cold_only_once() {
    let f = fixture(
        r#"["w1"]"#,
        2,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            fail("w1", "unknown"),
            fail("w1", "unknown"),
        ],
    );

    let (result, _records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    assert_eq!(finished.state.attempts_used, 2);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[1]["resume"], "ses_one");
    assert_eq!(jobs[2]["resume"], Value::Null);
}

#[test]
fn a_resumed_job_that_overflows_falls_back_to_a_fresh_session_in_the_same_attempt() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            writes_then_fail(
                "w1",
                "c.txt",
                vec![
                    json!({ "type": "text", "text": "Halfway through." }),
                    tool("Edit", "c.txt"),
                ],
                "context_overflow",
            ),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    // The fallback runs inside the attempt it fell back from.
    assert_eq!(finished.state.attempts_used, 2);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[1]["resume"], "ses_one");
    assert_eq!(jobs[2]["resume"], Value::Null);
    let cold = jobs[2]["prompt"].as_str().unwrap();
    assert!(cold.starts_with("# onerig task\n"), "{cold}");
    assert!(cold.contains("+++ b/c.txt"), "{cold}");
    assert!(cold.contains("Edit c.txt"), "{cold}");
    assert!(cold.contains("Halfway through."), "{cold}");
    // A harness runs it, not a person: nothing tells anyone to resume.
    assert!(!cold.contains("onerig resume"), "{cold}");

    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    let cold_path = dir.cold_handover_path(1, 2);
    assert_eq!(std::fs::read_to_string(&cold_path).unwrap(), cold);
    assert!(dir.handover_path(1, 2).exists());

    let handovers: Vec<PathBuf> = records
        .iter()
        .filter(|record| record.attempt == Some(2))
        .filter_map(|record| match &record.entry {
            LogEntry::Policy(PolicyEvent::Handover { path }) => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(handovers.len(), 2);
    assert_eq!(handovers[1], cold_path);
}

#[test]
fn the_pause_hand_over_after_a_review_shows_no_steps_of_the_reviewed_attempt() {
    let f = fixture(
        r#"["w1"]"#,
        1,
        vec![
            plan(1),
            json!({ "lane": "w1", "writes": [["a.txt", "content\n"]],
                    "events": [tool("Edit", "a.txt")],
                    "outcome": { "type": "done", "text": "done", "structured": null } }),
            revise("Use b."),
        ],
    );

    let (result, _records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    let text = std::fs::read_to_string(dir.handover_path(1, 2)).unwrap();
    assert!(text.contains("+++ b/a.txt"), "{text}");
    assert!(!text.contains("# Steps the previous agent took"), "{text}");
}

#[test]
fn a_second_overflow_after_the_fallback_is_an_ordinary_failure() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            events_then_fail(
                "w1",
                vec![json!({ "type": "text", "text": "Halfway." })],
                "context_overflow",
            ),
            fail("w1", "context_overflow"),
            fail("w1", "context_overflow"),
            work("w2", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    let lanes: Vec<(&str, Value)> = jobs
        .iter()
        .map(|job| (job["lane"].as_str().unwrap(), job["resume"].clone()))
        .collect();
    assert_eq!(
        lanes,
        vec![
            ("w1", Value::Null),
            ("w1", json!("ses_one")),
            ("w1", Value::Null),
            ("w1", Value::Null),
            ("w2", Value::Null),
        ]
    );
}

#[test]
fn the_cold_job_after_an_overflow_is_not_retried_as_a_lost_session() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            events_then_fail(
                "w1",
                vec![json!({ "type": "text", "text": "Halfway." })],
                "context_overflow",
            ),
            fail("w1", "unknown"),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.attempts_used, 3);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 4);
    assert_eq!(jobs[1]["resume"], "ses_one");
    assert_eq!(jobs[2]["resume"], Value::Null);
    // The next job is attempt 3's ordinary retry, not a second fallback.
    assert_eq!(jobs[3]["resume"], Value::Null);
    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    assert!(dir.cold_handover_path(1, 2).exists());
    assert!(dir.handover_path(1, 3).exists());
}

#[test]
fn an_overflow_on_a_cold_first_attempt_does_not_fall_back() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            fail("w1", "context_overflow"),
            work("w1", "a.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["resume"], Value::Null);
    assert_eq!(jobs[1]["resume"], Value::Null);
    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    let cold: Vec<PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".cold.md"))
        .collect();
    assert!(cold.is_empty(), "{cold:?}");
}

/// A resumed job that failed after saying or doing something knew its
/// session: the failure uses the attempt and nothing is retried cold.
fn resumed_job_with_events_then_failing(events: Vec<Value>) -> Vec<Value> {
    let f = fixture(
        r#"["w1"]"#,
        2,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            events_then_fail("w1", events, "unknown"),
            // Only a wrong cold retry would reach these two.
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let (result, _records) = f.go(Call::Start, &f.main);

    assert_eq!(
        paused(&result.unwrap()).reason,
        PauseReason::AttemptsExhausted
    );
    f.worker_jobs()
}

#[test]
fn a_resumed_job_that_wrote_text_before_failing_is_not_retried_cold() {
    let jobs =
        resumed_job_with_events_then_failing(vec![json!({ "type": "text", "text": "Looking." })]);

    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1]["resume"], "ses_one");
}

#[test]
fn a_resumed_job_that_used_a_tool_before_failing_is_not_retried_cold() {
    let jobs = resumed_job_with_events_then_failing(vec![tool("Read", "a.txt")]);

    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1]["resume"], "ses_one");
}

#[test]
fn quota_on_the_first_worker_moves_the_task_to_the_next_lane() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w2", "a.txt"), approve()],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(f.handover(&finished, 1, 2).contains("(quota exhausted)"));
}

#[test]
fn exhausting_a_gateway_lane_marks_every_lane_on_the_same_gateway() {
    let mut f = fixture(r#"["w1", "w2"]"#, 5, vec![plan(1), fail("w1", "quota")]);
    let gateway = Some("http://127.0.0.1:3425".to_string());
    f.config.lanes.get_mut("w1").unwrap().base_url = gateway.clone();
    f.config.lanes.get_mut("w2").unwrap().base_url = gateway;

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(paused(&result.unwrap()).reason, PauseReason::NoLane);
    for lane in ["w1", "w2"] {
        assert!(
            records.iter().any(|record| matches!(&record.entry,
                LogEntry::Policy(PolicyEvent::LaneExhausted { lane: marked, .. }) if marked == lane)),
            "{lane} was not marked exhausted"
        );
    }
}

/// Makes w1 a lane on our gateway, whose group is named by its model `g`.
fn make_w1_a_lane_on_our_gateway(f: &mut Fixture) {
    crate::gateway::write_endpoint(&f.data, "127.0.0.1:4610").unwrap();
    let lane = f.config.lanes.get_mut("w1").unwrap();
    lane.base_url = Some("http://127.0.0.1:4610".into());
    lane.model = Some("g".into());
}

fn gateway_member(
    state: crate::gateway::MemberState,
    until: Option<u64>,
) -> crate::gateway::MemberStatus {
    crate::gateway::MemberStatus {
        name: "m".into(),
        vendor: "api.anthropic.com".into(),
        state,
        until,
        retry_at: None,
        reason: None,
    }
}

/// Writes our gateway's status file with group `g` and the given members.
fn write_gateway_status(f: &Fixture, members: Vec<crate::gateway::MemberStatus>, updated_at: u64) {
    let status = crate::gateway::Status {
        v: 1,
        pid: 7,
        listen: "127.0.0.1:4610".into(),
        updated_at,
        groups: std::collections::BTreeMap::from([(
            "g".to_string(),
            crate::gateway::GroupStatus {
                api: "messages".into(),
                members,
            },
        )]),
    };
    crate::gateway::write_status(&f.data, &status).unwrap();
}

#[test]
fn a_gateway_group_with_no_ready_member_passes_the_lane_over_until_its_soonest_member_is_ready() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w2", "a.txt"), approve()],
    );
    make_w1_a_lane_on_our_gateway(&mut f);
    write_gateway_status(
        &f,
        vec![
            gateway_member(crate::gateway::MemberState::Cooling, Some(NOW + 600_000)),
            gateway_member(crate::gateway::MemberState::Cooling, Some(NOW + 300_000)),
        ],
        NOW,
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(
        finished.state.lanes["w1"],
        LaneMark {
            exhausted: true,
            exhausted_until: Some(NOW + 300_000),
            marked_at: Some(NOW),
        }
    );
}

#[test]
fn a_ready_gateway_group_reported_after_a_quota_mark_lets_the_lane_run_again() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w1", "a.txt"), approve()],
    );
    make_w1_a_lane_on_our_gateway(&mut f);
    write_gateway_status(
        &f,
        vec![gateway_member(crate::gateway::MemberState::Ready, None)],
        NOW + 1,
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(f.worker_jobs()[1]["lane"], "w1");
}

#[test]
fn a_lane_on_our_gateway_gets_no_report_from_a_stale_status_nor_from_its_pool() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    make_w1_a_lane_on_our_gateway(&mut f);
    stored_report(&f, 0.0, Some(NOW + 3_600_000), NOW);
    write_gateway_status(
        &f,
        vec![gateway_member(
            crate::gateway::MemberState::Cooling,
            Some(NOW + 600_000),
        )],
        NOW - 30_000,
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(!finished.state.lanes.contains_key("w1"));
}

#[test]
fn a_lane_on_our_gateway_ignores_the_stored_report_of_its_pool() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    make_w1_a_lane_on_our_gateway(&mut f);
    stored_report(&f, 0.0, Some(NOW + 3_600_000), NOW);
    write_gateway_status(
        &f,
        vec![gateway_member(crate::gateway::MemberState::Ready, None)],
        NOW,
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(!finished.state.lanes.contains_key("w1"));
}

/// Adds a `quota` map to a fixture script, as the fake runner answers
/// `quota()` calls.
fn script_quota(f: &Fixture, quota: Value) {
    let text = std::fs::read_to_string(&f.script).unwrap();
    let mut value: Value = serde_json::from_str(&text).unwrap();
    value["quota"] = quota;
    std::fs::write(&f.script, value.to_string()).unwrap();
}

/// Writes one stored report under the fixture's data home for the fake lanes'
/// shared pool.
fn stored_report(f: &Fixture, remaining: f64, reset_at: Option<u64>, seen_at: u64) {
    let mut store = crate::quota::QuotaStore::default();
    let key = crate::quota::pool_key(&f.config.lanes["w1"]);
    store.record(
        &key,
        &[crate::runner::QuotaWindowReport {
            window: crate::runner::QuotaWindow::SevenDay,
            remaining_fraction: remaining,
            reset_at,
        }],
        false,
        seen_at,
    );
    store.save(&f.data).unwrap();
}

/// Writes one stored report per lane, each in the lane's own pool.
fn stored_reports(f: &Fixture, reports: &[(&str, f64, u64)]) {
    let mut store = crate::quota::QuotaStore::default();
    for &(lane, remaining, reset_at) in reports {
        let key = crate::quota::pool_key(&f.config.lanes[lane]);
        store.record(
            &key,
            &[crate::runner::QuotaWindowReport {
                window: crate::runner::QuotaWindow::SevenDay,
                remaining_fraction: remaining,
                reset_at: Some(reset_at),
            }],
            false,
            NOW,
        );
    }
    store.save(&f.data).unwrap();
}

#[test]
fn two_lanes_without_an_account_share_an_exhausted_mark() {
    let mut f = fixture(r#"["w1", "w2"]"#, 5, vec![plan(1), fail("w1", "quota")]);
    for lane in ["w1", "w2"] {
        let lane = f.config.lanes.get_mut(lane).unwrap();
        lane.harness = HarnessKind::Fake;
        lane.account = None;
        lane.model = None;
    }

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    for lane in ["w1", "w2"] {
        assert!(finished.state.lanes[lane].exhausted, "{lane}");
        assert!(
            records.iter().any(|record| matches!(&record.entry,
                LogEntry::Policy(PolicyEvent::LaneExhausted { lane: marked, .. }) if marked == lane)),
            "{lane} was not marked exhausted"
        );
    }
}

/// Gives the lane a budget and spends all of it, in the period that ends a day
/// after `NOW`.
fn use_up_budget(f: &mut Fixture, lane: &str) {
    let config_lane = f.config.lanes.get_mut(lane).unwrap();
    config_lane.budget = Some(config::Budget {
        usd: None,
        tokens: Some(100),
        per: config::Period::Day,
    });
    let job = Job {
        role: Role::Worker,
        prompt: String::new(),
        cwd: PathBuf::new(),
        run_dir: PathBuf::new(),
        raw_log: PathBuf::new(),
        schema: None,
        resume: None,
        persist: false,
        yolo: false,
    };
    let usage = Usage {
        input: 100,
        ..Usage::default()
    };
    crate::budget::record(&f.data, lane, config_lane, &job, None, usage, NOW).unwrap();
}

#[test]
fn a_worker_at_its_budget_is_passed_over_and_the_others_on_its_login_go_on() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w2", "a.txt"), approve()],
    );
    use_up_budget(&mut f, "w1");

    let (result, _) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.attempts_used, 1, "w1 was started");
    assert!(
        finished.state.lanes.values().all(|mark| !mark.exhausted),
        "a budget leaves no mark, so raising it counts at once"
    );
}

#[test]
fn a_run_whose_only_lane_is_at_its_budget_waits_for_the_next_period() {
    for (lane, steps, reason) in [
        ("w1", vec![plan(1)], PauseReason::NoLane),
        ("plan", vec![], PauseReason::Quota),
    ] {
        let mut f = fixture(r#"["w1"]"#, 5, steps);
        use_up_budget(&mut f, lane);

        let (result, _) = f.go(Call::Start, &f.main);

        let finished = result.unwrap();
        let paused = paused(&finished);
        assert_eq!(paused.reason, reason);
        assert_eq!(paused.until, Some(NOW + 86_400_000));
        let expected = format!("{lane}: budget used up, 100 of 100 tokens a day");
        assert!(paused.message.contains(&expected), "{}", paused.message);
    }
}

#[test]
fn a_reviewer_at_its_budget_hands_the_review_to_the_next_one() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve_on("w2")],
    );
    f.config.roles.reviewer = vec!["review".into(), "w2".into()];
    use_up_budget(&mut f, "review");

    let (result, _) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
}

#[test]
fn a_live_report_below_the_minimum_passes_the_lane_over_until_its_reset() {
    let reset = NOW + 3_600_000;
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w2", "a.txt"), approve()],
    );
    script_quota(
        &f,
        json!({ "w1": { "remaining_fraction": 0.01, "reset_at": reset } }),
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(
        finished.state.lanes["w1"],
        LaneMark {
            exhausted: true,
            exhausted_until: Some(reset),
            marked_at: Some(NOW),
        }
    );
}

#[test]
fn an_expired_stored_report_is_ignored_by_selection() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    stored_report(&f, 0.0, Some(NOW - 1), NOW - 10);

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(!finished.state.lanes.contains_key("w1"));
}

#[test]
fn a_live_report_wins_over_a_stored_one() {
    let reset = NOW + 3_600_000;
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w2", "a.txt"), approve()],
    );
    stored_report(&f, 0.9, Some(reset), NOW);
    script_quota(
        &f,
        json!({ "w1": { "remaining_fraction": 0.01, "reset_at": reset } }),
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.lanes["w1"].exhausted_until, Some(reset));
}

#[test]
fn overage_in_use_keeps_a_spent_lane_in_play() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    script_quota(
        &f,
        json!({ "w1": { "remaining_fraction": 0.0, "reset_at": NOW + 3_600_000,
                        "overage": true } }),
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(!finished.state.lanes.contains_key("w1"));
}

#[test]
fn a_jobs_quota_event_is_written_to_the_store() {
    let reset = NOW + 100_000;
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "quota": { "windows": [{ "window": "seven_day",
                                             "remaining_fraction": 0.14,
                                             "reset_at": reset }] },
                    "outcome": { "type": "done", "text": "done", "structured": null } }),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let store = crate::quota::QuotaStore::read(&f.data);
    let key = crate::quota::pool_key(&f.config.lanes["w1"]);
    let report = store.current(&key, NOW).unwrap();
    assert_eq!(report.remaining_fraction, 0.14);
    assert_eq!(report.reset_at, Some(reset));
    assert_eq!(report.window, Some(crate::runner::QuotaWindow::SevenDay));
}

// ---- step 14c: routing modes

const HOUR: u64 = 3_600_000;

#[test]
fn smart_routing_sends_the_first_attempt_to_the_lane_that_resets_soonest() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w2", "a.txt"), approve()],
    );
    f.config.policy.routing = crate::config::Routing::Smart;
    stored_reports(&f, &[("w1", 0.9, NOW + 7 * HOUR), ("w2", 0.8, NOW + HOUR)]);

    let (result, records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["lane"], "w2");
    assert!(records.iter().any(|record| matches!(
        &record.entry,
        LogEntry::Policy(PolicyEvent::LaneSelected { lane, routing, .. })
            if lane == "w2" && *routing == Some(crate::config::Routing::Smart)
    )));
}

#[test]
fn order_routing_is_the_default_and_leaves_the_mode_out_of_the_log() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    let modes: Vec<Option<crate::config::Routing>> = records
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::Policy(PolicyEvent::LaneSelected { routing, .. }) => Some(*routing),
            _ => None,
        })
        .collect();
    assert!(!modes.is_empty());
    assert!(modes.iter().all(Option::is_none));
}

#[test]
fn a_pinned_task_ignores_routing() {
    let mut f = fixture(r#"["w1", "w2"]"#, 5, vec![work("w1", "a.txt"), approve()]);
    f.config.policy.routing = crate::config::Routing::Smart;
    stored_reports(&f, &[("w1", 0.9, NOW + 7 * HOUR), ("w2", 0.8, NOW + HOUR)]);
    let new = NewRun {
        goal: "write a",
        plan: Some(crate::plan::owner_plan("w1", "write a").unwrap()),
        base: None,
        branch: None,
    };

    let finished = f.start_with(new);

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(f.worker_jobs()[0]["lane"], "w1");
}

#[test]
fn lanes_on_one_account_share_an_exhausted_mark() {
    let reset = NOW + 3_600_000;
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), quota_until("w1", reset)],
    );
    make_claude_account(f.config.lanes.get_mut("w1").unwrap(), "work");
    make_claude_account(f.config.lanes.get_mut("w2").unwrap(), "work");

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    for lane in ["w1", "w2"] {
        assert_eq!(
            finished.state.lanes[lane],
            LaneMark {
                exhausted: true,
                exhausted_until: Some(reset),
                marked_at: Some(NOW)
            },
            "{lane}"
        );
    }
    for lane in ["w1", "w2"] {
        assert!(
            records.iter().any(|record| matches!(&record.entry,
                LogEntry::Policy(PolicyEvent::LaneExhausted { lane: marked, until })
                    if marked == lane && *until == Some(reset))),
            "{lane} was not marked exhausted"
        );
    }
}

#[test]
fn two_claude_accounts_move_the_task_on_quota() {
    let reset = NOW + 3_600_000;
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            quota_until("w1", reset),
            work("w2", "a.txt"),
            approve(),
        ],
    );
    make_claude_account(f.config.lanes.get_mut("w1").unwrap(), "work");
    make_claude_account(f.config.lanes.get_mut("w2").unwrap(), "home");

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(
        finished.state.lanes["w1"],
        LaneMark {
            exhausted: true,
            exhausted_until: Some(reset),
            marked_at: Some(NOW)
        }
    );
    assert!(!finished.state.lanes.contains_key("w2"));
    assert!(!records.iter().any(|record| matches!(&record.entry,
        LogEntry::Policy(PolicyEvent::LaneExhausted { lane, .. }) if lane == "w2")));
}

/// A job a Claude limit ended: the event's windows, then the quota failure.
fn claude_limit(lane: &str, windows: Value, until: u64) -> Value {
    let mut step = quota_until(lane, until);
    step["quota"] = json!({ "windows": windows });
    step
}

/// Three lanes on one Claude login: two on Opus (alias and full id), one on
/// Sonnet.
fn one_claude_login(steps: Vec<Value>) -> Fixture {
    let mut f = fixture(r#"["w1", "w2"]"#, 5, steps);
    let spare = f.config.lanes["w2"].clone();
    f.config.lanes.insert("w3".into(), spare);
    f.config.roles.worker.push("w3".into());
    for (lane, model) in [("w1", "opus"), ("w2", "claude-opus-5-5"), ("w3", "sonnet")] {
        let lane = f.config.lanes.get_mut(lane).unwrap();
        make_claude_account(lane, "work");
        lane.model = Some(model.into());
    }
    f
}

#[test]
fn a_models_own_week_leaves_the_accounts_other_models_working() {
    let reset = NOW + 3_600_000;
    let f = one_claude_login(vec![
        plan(1),
        claude_limit(
            "w1",
            json!([
                { "window": "seven_day", "remaining_fraction": 0.4, "reset_at": reset },
                { "window": "seven_day_opus", "remaining_fraction": 0.0, "reset_at": reset },
            ]),
            reset,
        ),
        work("w3", "a.txt"),
        approve(),
    ]);

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(finished.state.lanes["w1"].exhausted);
    assert!(finished.state.lanes["w2"].exhausted);
    assert!(!finished.state.lanes.contains_key("w3"));
}

#[test]
fn the_accounts_own_week_takes_out_every_model() {
    let reset = NOW + 3_600_000;
    let f = one_claude_login(vec![
        plan(1),
        claude_limit(
            "w1",
            json!([
                { "window": "seven_day_opus", "remaining_fraction": 0.0, "reset_at": reset },
                { "window": "seven_day", "remaining_fraction": 0.0, "reset_at": reset },
            ]),
            reset,
        ),
    ]);

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    for lane in ["w1", "w2", "w3"] {
        assert!(finished.state.lanes[lane].exhausted, "{lane}");
    }
}

#[test]
fn a_session_on_another_account_starts_cold_after_a_resume() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            json!({ "lane": "review", "hang": true,
                    "writes": [["review-hang.txt", "x\n"]] }),
            revise("Use b."),
            work_session("w1", "b.txt", "ses_two"),
            approve(),
        ],
    );
    f.config.lanes.get_mut("w1").unwrap().account = Some("work".into());
    let stopper = f.stop_once_written("review-hang.txt");

    let first = f.start();
    stopper.join().unwrap();
    assert_eq!(paused(&first).reason, PauseReason::Interrupted);
    assert_eq!(
        first.state.session.as_ref().unwrap().account.as_deref(),
        Some("work")
    );
    f.stop.clear_stop();
    f.config.lanes.get_mut("w1").unwrap().account = Some("home".into());

    let second = f.resume();

    assert_eq!(second.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1]["resume"], Value::Null);
    assert!(
        jobs[1]["prompt"]
            .as_str()
            .unwrap()
            .starts_with("# onerig task\n")
    );
}

#[test]
fn a_lane_on_another_gateway_picks_up_after_the_first_one_is_exhausted() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w2", "a.txt"), approve()],
    );
    f.config.lanes.get_mut("w1").unwrap().base_url = Some("http://127.0.0.1:3425".into());
    f.config.lanes.get_mut("w2").unwrap().base_url = Some("http://127.0.0.1:4000".into());

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    assert!(!records.iter().any(|record| matches!(&record.entry,
        LogEntry::Policy(PolicyEvent::LaneExhausted { lane, .. }) if lane == "w2")));
}

#[test]
fn lanes_on_one_gateway_with_different_models_do_not_mark_each_other() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w2", "a.txt"), approve()],
    );
    let gateway = Some("http://127.0.0.1:3425/v1".to_string());
    for (lane, model) in [("w1", "group/gpt-a"), ("w2", "group/gpt-b")] {
        let lane = f.config.lanes.get_mut(lane).unwrap();
        lane.base_url = gateway.clone();
        lane.model = Some(model.into());
    }

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    assert!(records.iter().any(|record| matches!(&record.entry,
        LogEntry::Policy(PolicyEvent::LaneExhausted { lane, .. }) if lane == "w1")));
    assert!(!records.iter().any(|record| matches!(&record.entry,
        LogEntry::Policy(PolicyEvent::LaneExhausted { lane, .. }) if lane == "w2")));
}

#[test]
fn the_next_lane_sees_the_steps_of_an_attempt_cut_short_by_quota() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            events_then_fail(
                "w1",
                vec![tool("read", "src/http.rs"), tool("edit", "src/http.rs")],
                "quota",
            ),
            work("w2", "a.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let second = f.handover(&finished, 1, 2);
    assert!(
        second.contains("# Steps the previous agent took"),
        "{second}"
    );
    assert!(second.contains("- read src/http.rs"), "{second}");
    assert!(second.contains("- edit src/http.rs"), "{second}");
}

#[test]
fn a_lane_without_output_keeps_the_earlier_steps_and_text() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            events_then_fail(
                "w1",
                vec![
                    tool("read", "a.txt"),
                    json!({ "type": "text", "text": "half done" }),
                ],
                "quota",
            ),
            fail("w2", "quota"),
        ],
    );

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let third = f.handover(&finished, 1, 3);
    assert!(third.contains("- read a.txt"), "{third}");
    assert!(third.contains("half done"), "{third}");
}

#[test]
fn a_revise_shows_no_steps_and_keeps_out_the_reviewers_reads() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1", "writes": [["a.txt", "content\n"]],
                    "events": [tool("Edit", "a.txt")],
                    "outcome": { "type": "done", "text": "done", "structured": null } }),
            json!({ "lane": "review", "events": [tool("Grep", "retry")],
                    "outcome": { "type": "done", "text": "", "structured":
                                 { "verdict": "revise", "summary": "No.",
                                   "issues": [{ "file": "a.txt", "note": "Again." }] } } }),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let second = f.handover(&finished, 1, 2);
    assert!(
        !second.contains("# Steps the previous agent took"),
        "{second}"
    );
    assert_eq!(
        finished.state.last_steps,
        [Step {
            name: "Edit".into(),
            detail: "a.txt".into(),
        }]
    );
}

#[test]
fn a_blocked_command_is_listed_after_the_tool_steps() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [[".onerig/guard.log", "git push\n"]],
                    "events": [tool("read", "a.txt")],
                    "outcome": { "type": "failed", "kind": "quota",
                                 "message": "quota happened", "reset_at": null } }),
            work("w2", "a.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let second = f.handover(&finished, 1, 2);
    assert!(
        second.contains("- read a.txt\n- blocked git push\n"),
        "{second}"
    );
}

#[test]
fn a_timeout_skips_the_lane_for_the_task() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            fail("w1", "timeout"),
            work("w2", "a.txt"),
            approve(),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    assert!(records.iter().any(|r| matches!(&r.entry,
        LogEntry::Policy(PolicyEvent::LaneSkipped { lane }) if lane == "w1")));
}

#[test]
fn an_unknown_failure_is_retried_once_on_the_same_lane_then_skipped() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            fail("w1", "unknown"),
            fail("w1", "unknown"),
            work("w2", "a.txt"),
            approve(),
        ],
    );

    assert_eq!(f.start().exit, Exit::Done);
}

#[test]
fn a_worker_whose_probe_failed_is_not_used() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w2", "a.txt"), approve()],
    );
    let mut script: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.script).unwrap()).unwrap();
    script["preflight"] = json!({ "w1": { "error": { "type": "missing", "message": "gone" } } });
    std::fs::write(&f.script, script.to_string()).unwrap();

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    let probes: Vec<(String, bool, String)> = records
        .iter()
        .filter_map(|r| match &r.entry {
            LogEntry::Policy(PolicyEvent::Probe { lane, ok, message }) => {
                Some((lane.clone(), *ok, message.clone()))
            }
            _ => None,
        })
        .collect();
    assert!(probes.contains(&("plan".into(), true, "fake".into())));
    assert!(probes.contains(&("w1".into(), false, "gone".into())));
}

#[test]
fn no_available_worker_pauses_with_every_reason_and_a_hand_over() {
    let f = fixture(r#"["w1"]"#, 5, vec![plan(1), fail("w1", "quota")]);

    let finished = f.start();

    let paused = paused(&finished);
    assert_eq!(paused.reason, PauseReason::NoLane);
    assert_eq!(paused.resume_phase, Phase::Executing);
    assert!(paused.message.starts_with("w1: quota exhausted"));
    assert!(paused.message.contains("By hand: cd "));
    let note =
        std::fs::read_to_string(finished.state.worktree.join(".onerig/handover.md")).unwrap();
    assert!(note.contains("tell the user to run: onerig resume"));
}

#[test]
fn a_manual_lane_pauses_for_a_person_and_stays_after_a_revise() {
    let f = fixture(
        r#"["w1", "gemini"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), revise("Again."), approve()],
    );

    let first = f.start();
    assert_eq!(paused(&first).reason, PauseReason::Handover);
    assert_eq!(paused(&first).resume_phase, Phase::Reviewing);
    assert!(!first.state.usage.contains_key("gemini"));
    assert!(
        paused(&first)
            .message
            .contains("&& agy\nFirst message: Read .onerig/handover.md")
    );
    std::fs::write(first.state.worktree.join("by-hand.txt"), "x\n").unwrap();

    let second = f.resume();
    assert_eq!(paused(&second).reason, PauseReason::Handover);
    assert!(f.handover(&second, 1, 3).contains("- a.txt: Again."));

    let third = f.resume();
    assert_eq!(third.exit, Exit::Done);
    assert_eq!(f.subjects(&third.state.branch), ["Task 1"]);
}

#[test]
fn planner_quota_pauses_to_plan_again() {
    let f = fixture(r#"["w1"]"#, 5, vec![fail("plan", "quota")]);

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::Quota);
    assert_eq!(paused(&finished).resume_phase, Phase::Planning);
    let state = &finished.state;
    assert_eq!(
        (state.job_seq, state.attempts_used, state.unknown_streak),
        (1, 0, 0)
    );
    assert!(!state.approved);
}

#[test]
fn a_worker_that_is_not_logged_in_pauses_the_run() {
    let f = fixture(r#"["w1", "w2"]"#, 5, vec![plan(1), fail("w1", "auth")]);

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::Auth);
    assert_eq!(paused(&finished).resume_phase, Phase::Executing);
}

#[test]
fn the_attempt_budget_pauses_a_task_that_is_never_approved() {
    let f = fixture(
        r#"["w1"]"#,
        2,
        vec![
            plan(1),
            work("w1", "a.txt"),
            revise("1"),
            work("w1", "b.txt"),
            revise("2"),
        ],
    );

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    assert_eq!(finished.state.attempts_used, 2);
}

/// The check records in the order they were written.
fn checks(records: &[LogRecord]) -> Vec<(&str, bool, Option<i32>)> {
    records
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::State(StateEvent::Check {
                command,
                passed,
                exit_code,
                ..
            }) => Some((command.as_str(), *passed, *exit_code)),
            _ => None,
        })
        .collect()
}

/// The worktree hook records in the order they were written.
fn hooks(records: &[LogRecord]) -> Vec<(WorktreeHook, &str, bool, Option<i32>)> {
    records
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::State(StateEvent::Worktree {
                hook,
                command,
                passed,
                exit_code,
                ..
            }) => Some((*hook, command.as_str(), *passed, *exit_code)),
            _ => None,
        })
        .collect()
}

/// `fixture` with `[worktree]` commands.
fn fixture_with_hooks(
    on_create: Option<&str>,
    on_finish: Option<&str>,
    steps: Vec<Value>,
) -> Fixture {
    let mut f = fixture(r#"["w1"]"#, 2, steps);
    f.config.worktree.on_create = on_create.map(str::to_string);
    f.config.worktree.on_finish = on_finish.map(str::to_string);
    f
}

#[test]
fn on_create_runs_once_in_the_new_worktree_before_the_first_worker_job() {
    let command = "echo ready>> setup.txt";
    let f = fixture_with_hooks(
        Some(command),
        None,
        vec![
            plan(2),
            work("w1", "a.txt"),
            approve(),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(
        hooks(&records),
        [(WorktreeHook::OnCreate, command, true, Some(0))]
    );
    let made = std::fs::read_to_string(finished.state.worktree.join("setup.txt")).unwrap();
    assert_eq!(made.trim(), "ready");
    assert!(!f.main.join("setup.txt").exists());
    let position = |wanted: fn(&LogEntry) -> bool| {
        records
            .iter()
            .position(|record| wanted(&record.entry))
            .unwrap()
    };
    let hook = position(|entry| matches!(entry, LogEntry::State(StateEvent::Worktree { .. })));
    assert!(position(|entry| matches!(entry, LogEntry::State(StateEvent::Plan { .. }))) < hook);
    assert!(
        hook < position(|entry| matches!(
            entry,
            LogEntry::Policy(PolicyEvent::LaneSelected { .. })
        ))
    );
}

#[test]
fn a_failing_on_create_pauses_before_any_worker_and_a_resume_tries_it_again() {
    let mut f = fixture_with_hooks(
        Some("echo no registry&& exit 3"),
        Some("exit 0"),
        vec![plan(1), work("w1", "a.txt"), approve()],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    let first = result.unwrap();
    let pause = paused(&first);
    assert_eq!(pause.reason, PauseReason::JobFailed);
    assert_eq!(pause.resume_phase, Phase::Executing);
    assert!(
        pause.message.starts_with("[worktree] on_create failed: "),
        "{}",
        pause.message
    );
    assert!(pause.message.contains("exited 3: "), "{}", pause.message);
    assert!(pause.message.contains("no registry"), "{}", pause.message);
    assert!(f.worker_jobs().is_empty());
    // A paused run goes on later, so its worktree is not cleaned up.
    assert_eq!(
        hooks(&records),
        [(
            WorktreeHook::OnCreate,
            "echo no registry&& exit 3",
            false,
            Some(3)
        )]
    );

    f.config.worktree.on_create = Some("exit 0".to_string());
    let (result, records) = f.go(Call::Resume(None), &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    assert_eq!(
        hooks(&records),
        [
            (WorktreeHook::OnCreate, "exit 0", true, Some(0)),
            (WorktreeHook::OnFinish, "exit 0", true, Some(0)),
        ]
    );
}

#[test]
fn an_on_create_past_the_job_timeout_pauses_the_run() {
    let command = if cfg!(windows) {
        "ping -n 6 127.0.0.1 > NUL"
    } else {
        "sleep 5"
    };
    let mut f = fixture_with_hooks(Some(command), None, vec![plan(1)]);
    f.config.run.job_timeout = Duration::from_secs(1);

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    let message = &paused(&finished).message;
    assert!(message.contains("timed out after 1s"), "{message}");
    assert_eq!(
        hooks(&records),
        [(WorktreeHook::OnCreate, command, false, None)]
    );
}

#[test]
fn a_stop_during_on_create_interrupts_the_run_and_leaves_the_setup_to_do() {
    let command = if cfg!(windows) {
        "echo x> started.txt & ping -n 9 127.0.0.1 > NUL"
    } else {
        "echo x> started.txt; sleep 8"
    };
    let f = fixture_with_hooks(Some(command), None, vec![plan(1)]);
    let stopper = f.stop_once_written("started.txt");

    let (result, records) = f.go(Call::Start, &f.main);
    stopper.join().unwrap();

    let finished = result.unwrap();
    assert_eq!(paused(&finished).reason, PauseReason::Interrupted);
    assert_eq!(hooks(&records), []);
    assert!(!finished.state.worktree_ready);
    assert!(!records.iter().any(|record| matches!(
        &record.entry,
        LogEntry::Policy(PolicyEvent::LaneSelected { .. })
    )));
}

#[test]
fn a_restored_worktree_is_set_up_again_even_when_the_run_goes_on_with_a_review() {
    let command = "echo ready>> setup.txt";
    let f = fixture_with_hooks(
        Some(command),
        None,
        vec![
            plan(1),
            work("w1", "a.txt"),
            fail("review", "unknown"),
            fail("review", "unknown"),
            work("w1", "a.txt"),
            approve(),
        ],
    );
    let first = f.start();
    assert_eq!(paused(&first).resume_phase, Phase::Reviewing);
    std::fs::remove_dir_all(&first.state.worktree).unwrap();

    let (result, records) = f.go(Call::Resume(None), &f.main);

    result.unwrap();
    assert_eq!(
        hooks(&records),
        [(WorktreeHook::OnCreate, command, true, Some(0))]
    );
    assert!(first.state.worktree.join("setup.txt").exists());
}

#[test]
fn on_finish_runs_after_a_done_and_after_a_failed_run_and_never_changes_the_result() {
    let command = "echo x> cleaned.txt&& exit 4";
    for (steps, exit) in [
        (vec![plan(1), work("w1", "a.txt"), approve()], Exit::Done),
        (
            vec![fail("plan", "unknown"), fail("plan", "unknown")],
            Exit::Failed,
        ),
    ] {
        let f = fixture_with_hooks(Some("exit 0"), Some(command), steps);

        let (result, records) = f.go(Call::Start, &f.main);

        let finished = result.unwrap();
        assert_eq!(finished.exit, exit);
        assert_eq!(
            hooks(&records).last(),
            Some(&(WorktreeHook::OnFinish, command, false, Some(4)))
        );
        assert!(finished.state.worktree.join("cleaned.txt").exists());
        // Whatever the clean-up took away has to come back if the run goes on.
        assert!(!finished.state.worktree_ready);
        let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
        assert!(!dir.read_state().unwrap().worktree_ready);
    }
}

#[test]
fn a_plain_folder_run_never_runs_the_worktree_commands() {
    let f = fixture_with_hooks(
        Some("echo x> hook.txt"),
        Some("echo x> hook.txt"),
        vec![plan(1), work("w1", "doc.md"), approve()],
    );
    let folder = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&folder).unwrap();

    let (result, records) = f.go_plain(Call::Start, &folder);

    assert_eq!(result.unwrap().exit, Exit::Done);
    assert_eq!(hooks(&records), []);
    assert!(!folder.join("hook.txt").exists());
}

#[test]
fn a_worktree_command_finds_the_main_checkout_in_onerig_repo() {
    let command = if cfg!(windows) {
        "copy \"%ONERIG_REPO%\\.env\" .env"
    } else {
        "cp \"$ONERIG_REPO/.env\" .env"
    };
    let f = fixture_with_hooks(
        Some(command),
        None,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    std::fs::write(f.main.join(".env"), "KEY=1\n").unwrap();

    let finished = f.start();

    let copied = std::fs::read_to_string(finished.state.worktree.join(".env")).unwrap();
    assert_eq!(copied, "KEY=1\n");
}

/// A command no system can start: an argument cannot hold a NUL byte.
const CANNOT_START: &str = "a\0b";

#[test]
fn an_on_create_that_cannot_start_pauses_the_run_and_leaves_no_record() {
    let f = fixture_with_hooks(Some(CANNOT_START), None, vec![plan(1)]);

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    let pause = paused(&finished);
    assert_eq!(pause.reason, PauseReason::JobFailed);
    assert!(
        pause
            .message
            .starts_with("[worktree] on_create failed: cannot start "),
        "{}",
        pause.message
    );
    assert_eq!(hooks(&records), []);
    assert!(!finished.state.worktree_ready);
}

#[test]
fn a_check_that_cannot_start_pauses_the_run_before_the_review() {
    let mut f = fixture(r#"["w1"]"#, 2, vec![plan(1), work("w1", "a.txt")]);
    f.config.run.check = Some(CANNOT_START.to_string());

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    let pause = paused(&finished);
    assert_eq!(pause.reason, PauseReason::JobFailed);
    assert_eq!(pause.resume_phase, Phase::Reviewing);
    assert!(
        pause
            .message
            .starts_with("cannot run the check: cannot start "),
        "{}",
        pause.message
    );
    assert_eq!(checks(&records), []);
}

#[test]
fn a_passing_check_runs_before_review_and_the_task_is_approved() {
    let f = fixture_with_check(
        r#"["w1"]"#,
        5,
        Some("exit 0"),
        vec![plan(1), work("w1", "a.txt"), approve()],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(checks(&records), [("exit 0", true, Some(0))]);
    assert!(records.iter().any(|record| matches!(
        &record.entry,
        LogEntry::State(StateEvent::Verdict {
            verdict: VerdictKind::Approve,
            ..
        })
    )));
}

#[test]
fn a_failing_check_sends_the_task_back_without_a_review_and_exhausts_the_attempts() {
    let f = fixture_with_check(
        r#"["w1"]"#,
        2,
        Some("exit 3"),
        vec![plan(1), work("w1", "a.txt"), work("w1", "b.txt")],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    assert!(
        !records
            .iter()
            .any(|record| matches!(&record.entry, LogEntry::State(StateEvent::Verdict { .. })))
    );
    let handover = f.handover(&finished, 1, 2);
    assert!(handover.contains("(check)"));
    assert!(handover.contains("exit 3"));
    assert!(handover.contains("(check failed)"));
    assert_eq!(
        checks(&records),
        [("exit 3", false, Some(3)), ("exit 3", false, Some(3))]
    );
}

#[test]
fn a_failing_check_note_carries_the_command_output() {
    let f = fixture_with_check(
        r#"["w1"]"#,
        1,
        Some("echo boom && exit 3"),
        vec![plan(1), work("w1", "a.txt")],
    );

    let (result, _records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    let issue = &finished.state.issues[0];
    assert_eq!(issue.file, "(check)");
    assert!(issue.note.contains("boom"), "{}", issue.note);
}

#[test]
fn a_check_that_runs_past_the_job_timeout_is_recorded_as_timed_out() {
    let command = if cfg!(windows) {
        "echo before-timeout & ping -n 6 127.0.0.1 > NUL"
    } else {
        "echo before-timeout && sleep 5"
    };
    let f = fixture_with_timeout(
        r#"["w1"]"#,
        2,
        "1s",
        Some(command),
        vec![plan(1), work("w1", "a.txt"), work("w1", "b.txt")],
    );

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    assert_eq!(
        checks(&records),
        [(command, false, None), (command, false, None)]
    );
    let handover = f.handover(&finished, 1, 2);
    assert!(handover.contains("timed out after 1s"), "{handover}");
    assert!(handover.contains("before-timeout"), "{handover}");
}

#[cfg(unix)]
#[test]
fn a_long_failing_check_keeps_its_tail_and_its_whole_output() {
    let command = "i=0; while [ $i -lt 2000 ]; do echo line-$i-xxxx; i=$((i+1)); done; exit 1";
    let f = fixture_with_check(
        r#"["w1"]"#,
        2,
        Some(command),
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            work_session("w1", "b.txt", "ses_two"),
        ],
    );

    let (result, _) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::AttemptsExhausted);
    let handover = f.handover(&finished, 1, 2);
    assert!(handover.contains(CHECK_CUT), "{handover}");
    assert!(handover.contains("line-1999-xxxx"), "{handover}");
    let record = finished.state.worktree.join(".onerig/handover/check.txt");
    let whole = std::fs::read_to_string(&record).unwrap();
    assert!(whole.contains("line-0-xxxx"), "{whole}");
    assert!(whole.contains("line-1999-xxxx"), "{whole}");
    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    assert!(dir.last_check_path().exists());
    let jobs = f.worker_jobs();
    let short = jobs[1]["prompt"].as_str().unwrap();
    assert!(
        short.contains("The whole check output is in .onerig/handover/check.txt."),
        "{short}"
    );
}

#[cfg(unix)]
#[test]
fn a_passing_check_after_a_failed_one_leaves_no_last_check_record() {
    let command = "if [ -f b.txt ]; then exit 0; else i=0; \
                   while [ $i -lt 2000 ]; do echo line-$i-xxxx; i=$((i+1)); done; exit 1; fi";
    let f = fixture_with_check(
        r#"["w1"]"#,
        3,
        Some(command),
        vec![plan(1), work("w1", "a.txt"), work("w1", "b.txt"), approve()],
    );

    let (result, _) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    assert!(!dir.last_check_path().exists());
}

#[test]
fn a_reviewer_that_fails_twice_pauses_without_using_an_attempt() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work("w1", "a.txt"),
            fail("review", "unknown"),
            fail("review", "unknown"),
        ],
    );

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::JobFailed);
    assert_eq!(paused(&finished).resume_phase, Phase::Reviewing);
    assert_eq!(finished.state.attempts_used, 1);
}

#[cfg(unix)]
#[test]
fn a_failed_commit_keeps_the_approval_and_resume_only_commits() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    let hook = f.main.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\necho refused >&2\nexit 1\n").unwrap();
    std::process::Command::new("chmod")
        .args(["+x"])
        .arg(&hook)
        .status()
        .unwrap();

    let first = f.start();
    assert_eq!(paused(&first).reason, PauseReason::GitError);
    assert!(first.state.approved);
    std::fs::remove_file(&hook).unwrap();
    assert!(
        !first.state.worktree.join(".onerig/handover.md").exists(),
        "the hand-over is cleared before the commit"
    );

    let second = f.resume();
    assert_eq!(second.exit, Exit::Done);
    assert_eq!(f.subjects(&second.state.branch), ["Task 1"]);
}

#[test]
fn a_stop_during_a_worker_pauses_as_interrupted_and_resume_starts_a_new_attempt() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1", "hang": true, "writes": [["half.txt", "x\n"]] }),
            work("w1", "a.txt"),
            approve(),
        ],
    );
    let stopper = f.stop_once_written("half.txt");

    let first = f.start();
    stopper.join().unwrap();
    assert_eq!(paused(&first).reason, PauseReason::Interrupted);
    assert_eq!(first.state.last_end, Some(LastEnd::Interrupted));
    assert!(f.handover(&first, 1, 2).contains("(interrupted)"));
    f.stop.clear_stop();

    let second = f.resume();
    assert_eq!(second.exit, Exit::Done);
}

#[test]
fn a_stopped_attempt_keeps_its_text_and_steps_for_the_next_hand_over() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1", "hang": true,
                    "writes": [["half.txt", "x\n"]],
                    "events": [tool("read", "a.txt"),
                               json!({ "type": "text", "text": "partial work" })] }),
        ],
    );
    let stopper = f.stop_once_written("half.txt");

    let finished = f.start();
    stopper.join().unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::Interrupted);
    let handover = f.handover(&finished, 1, 2);
    assert!(handover.contains("partial work"), "{handover}");
    assert!(handover.contains("- read a.txt"), "{handover}");
}

#[test]
fn a_stopped_attempt_without_text_keeps_the_earlier_tail() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            events_then_fail(
                "w1",
                vec![json!({ "type": "text", "text": "earlier text" })],
                "quota",
            ),
            json!({ "lane": "w2", "hang": true, "writes": [["half.txt", "x\n"]] }),
        ],
    );
    let stopper = f.stop_once_written("half.txt");

    let finished = f.start();
    stopper.join().unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::Interrupted);
    let handover = f.handover(&finished, 1, 3);
    assert!(handover.contains("earlier text"), "{handover}");
}

#[test]
fn a_newer_text_replaces_the_older_one() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            events_then_fail(
                "w1",
                vec![json!({ "type": "text", "text": "first" })],
                "quota",
            ),
            events_then_fail(
                "w2",
                vec![json!({ "type": "text", "text": "second" })],
                "quota",
            ),
        ],
    );

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let third = f.handover(&finished, 1, 3);
    assert!(third.contains("second"), "{third}");
    assert!(!third.contains("first"), "{third}");
}

#[test]
fn a_planner_that_fails_twice_fails_the_run() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![fail("plan", "unknown"), fail("plan", "timeout")],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Failed);
}

#[test]
fn a_planner_probe_failure_stops_before_anything_is_created() {
    let f = fixture(r#"["w1"]"#, 5, vec![]);
    std::fs::write(
        &f.script,
        json!({ "preflight": { "plan": { "error":
        { "type": "not_logged_in", "message": "log in" } } }, "steps": [] })
        .to_string(),
    )
    .unwrap();

    let (result, _) = f.go(Call::Start, &f.main);

    assert!(matches!(result, Err(RunError::Probe { lane, .. }) if lane == "plan"));
    assert!(!f.main.join(".onerig").exists());
}

#[test]
fn resume_refuses_a_finished_run_and_a_repository_without_runs() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    let (nothing, _) = f.go(Call::Resume(None), &f.main);
    let done = f.start();

    let (again, _) = f.go(Call::Resume(Some(&done.run_id)), &f.main);

    assert!(matches!(nothing, Err(RunError::NothingToResume)));
    assert!(matches!(again, Err(RunError::AlreadyFinished(_))));
}

#[test]
fn resume_works_from_inside_the_runs_worktree() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w1", "a.txt"), approve()],
    );
    let first = f.start();

    let (second, _) = f.go(Call::Resume(None), &first.state.worktree);

    assert_eq!(second.unwrap().exit, Exit::Done);
}

#[test]
fn a_reviewer_that_overflows_moves_to_the_next_reviewer_lane_at_once() {
    let mut f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            work("w1", "a.txt"),
            fail("review", "context_overflow"),
            approve_on("w2"),
        ],
    );
    f.config.roles.reviewer.push("w2".into());

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let lanes: Vec<String> = f
        .jobs()
        .into_iter()
        .filter(|job| job["role"] == "reviewer")
        .map(|job| job["lane"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(lanes, ["review", "w2"]);
}

#[test]
fn a_planner_and_a_reviewer_that_fail_once_get_a_second_try() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            fail("plan", "unknown"),
            plan(1),
            work("w1", "a.txt"),
            fail("review", "timeout"),
            approve(),
        ],
    );

    assert_eq!(f.start().exit, Exit::Done);
}

#[test]
fn the_unknown_streak_starts_again_after_a_success_and_at_each_task() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(2),
            fail("w1", "unknown"),
            work("w1", "a.txt"),
            revise("More."),
            fail("w1", "unknown"),
            work("w1", "b.txt"),
            approve(),
            fail("w1", "unknown"),
            work("w1", "c.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(f.subjects(&finished.state.branch), ["Task 1", "Task 2"]);
}

#[test]
fn manual_and_off_lanes_are_never_probed() {
    let f = fixture(
        r#"["w1", "gemini"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );

    let (_, records) = f.go(Call::Start, &f.main);

    let probed: Vec<&str> = records
        .iter()
        .filter_map(|r| match &r.entry {
            LogEntry::Policy(PolicyEvent::Probe { lane, .. }) => Some(lane.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(probed, ["plan", "review", "w1"]);
}

#[test]
fn a_pause_before_the_first_attempt_writes_the_first_hand_over() {
    let f = fixture(r#"["w1"]"#, 5, vec![plan(1)]);
    let mut script: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.script).unwrap()).unwrap();
    script["preflight"] = json!({ "w1": { "error": { "type": "missing", "message": "gone" } } });
    std::fs::write(&f.script, script.to_string()).unwrap();

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    assert!(
        f.handover(&finished, 1, 1)
            .contains("tell the user to run: onerig resume")
    );
}

#[test]
fn a_git_failure_while_preparing_an_attempt_pauses_without_a_hand_over() {
    let f = fixture(r#"["w1"]"#, 5, vec![plan(1), fail("w1", "quota")]);
    let first = f.start();
    // The worktree is still a directory, but git no longer knows it: the
    // attempt's preparation fails.
    std::fs::remove_file(first.state.worktree.join(".git")).unwrap();

    let second = f.resume();

    assert_eq!(paused(&second).reason, PauseReason::GitError);
    assert!(!paused(&second).message.contains("By hand"));
}

#[test]
fn a_resume_puts_a_deleted_worktree_back_from_its_branch() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w1", "a.txt"), approve()],
    );
    let first = f.start();
    assert_eq!(paused(&first).reason, PauseReason::NoLane);
    std::fs::remove_dir_all(&first.state.worktree).unwrap();

    let second = f.resume();

    assert_eq!(second.exit, Exit::Done);
    assert!(
        second.state.worktree.join("a.txt").is_file(),
        "the worktree was restored and the task committed in it"
    );
    assert_eq!(
        f.subjects(&second.state.branch),
        vec!["Task 1"],
        "the run's own branch is checked out again"
    );
}

#[test]
fn a_resume_recreates_a_deleted_worktree_and_branch_at_the_task_base() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w1", "a.txt"), approve()],
    );
    let first = f.start();
    assert_eq!(paused(&first).reason, PauseReason::NoLane);
    std::fs::remove_dir_all(&first.state.worktree).unwrap();
    f.git.must(&f.main, &["worktree", "prune"]);
    f.git.must(&f.main, &["branch", "-D", &first.state.branch]);

    let second = f.resume();

    assert_eq!(second.exit, Exit::Done);
    assert_eq!(f.subjects(&second.state.branch), vec!["Task 1"]);
    let base = first.state.task_base.as_deref().expect("the task's base");
    let parent = f.git.must(&second.state.worktree, &["rev-parse", "HEAD^"]);
    assert_eq!(
        parent.trim(),
        base,
        "the recreated branch sits on the task's base"
    );
}

fn sample_state(phase: Phase) -> State {
    let mut state = new_state("r", "g", NOW, "/r".into(), "/w".into(), "onerig/r".into());
    state.phase = phase;
    state.unknown_streak = 1;
    state.attempts_used = 3;
    state.skipped = vec!["w1".into()];
    state.lanes.insert(
        "w1".into(),
        LaneMark {
            exhausted: true,
            exhausted_until: Some(NOW),
            marked_at: Some(NOW),
        },
    );
    state
}

#[test]
fn resume_treats_a_working_phase_as_interrupted_and_clears_the_counters() {
    let mut executing = sample_state(Phase::Executing);
    let mut reviewing = sample_state(Phase::Reviewing);
    let cfg = config::parse(config::EXAMPLE, false).unwrap();

    prepare_resume(&mut executing, &cfg);
    prepare_resume(&mut reviewing, &cfg);

    assert_eq!(
        (executing.phase, executing.last_end),
        (Phase::Executing, Some(LastEnd::Interrupted))
    );
    assert_eq!(
        (reviewing.phase, reviewing.last_end),
        (Phase::Reviewing, None)
    );
    for state in [&executing, &reviewing] {
        assert_eq!((state.unknown_streak, state.attempts_used), (0, 0));
        assert!(state.skipped.is_empty());
        assert_eq!(state.lanes["w1"], LaneMark::default());
    }
}

#[test]
fn resume_of_a_paused_run_returns_to_the_stored_phase() {
    let mut state = sample_state(Phase::Paused);
    state.paused = Some(Paused {
        reason: PauseReason::Handover,
        resume_phase: Phase::Reviewing,
        message: String::new(),
        until: None,
    });

    prepare_resume(&mut state, &config::parse(config::EXAMPLE, false).unwrap());

    assert_eq!(state.phase, Phase::Reviewing);
    assert_eq!(state.paused, None);
}

#[test]
fn a_lane_whose_quota_report_is_too_low_is_passed_over_and_the_report_is_logged() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![plan(1), work("w2", "a.txt"), approve()],
    );
    let mut script: Value =
        serde_json::from_str(&std::fs::read_to_string(&f.script).unwrap()).unwrap();
    script["quota"] = json!({ "w1": { "remaining_fraction": 0.01, "reset_at": NOW + 3_600_000 } });
    std::fs::write(&f.script, script.to_string()).unwrap();

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    assert!(records.iter().any(|r| matches!(&r.entry,
        LogEntry::Policy(PolicyEvent::Quota { lane, remaining_fraction, .. }) if lane == "w1" && *remaining_fraction < 0.05)));
    assert!(records.iter().any(|r| matches!(&r.entry,
        LogEntry::Policy(PolicyEvent::LaneExhausted { lane, until }) if lane == "w1" && *until == Some(NOW + 3_600_000))));
}

fn approved(tasks: usize) -> Plan {
    crate::plan::parse_plan(&plan(tasks)["outcome"]["structured"]).unwrap()
}

#[test]
fn a_delegated_task_is_reviewed_on_another_model() {
    let mut f = fixture(r#"["w1"]"#, 5, vec![work("w1", "a.txt"), approve()]);
    f.config.roles.reviewer = vec!["w1".into(), "review".into()];
    f.config.run.review_other_model = true;
    let new = NewRun {
        goal: "the goal",
        plan: Some(approved(1)),
        base: None,
        branch: None,
    };

    let finished = f.start_with(new);

    assert_eq!(finished.exit, Exit::Done);
    // The worker's own lane was skipped for review; the other lane approved.
    let reviewer_lanes: Vec<String> = f
        .jobs()
        .iter()
        .filter(|job| job["role"] == "reviewer")
        .map(|job| job["lane"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(reviewer_lanes, ["review"]);
}

#[test]
fn a_delegated_task_with_no_other_reviewer_model_pauses() {
    let mut f = fixture(r#"["w1"]"#, 5, vec![work("w1", "a.txt"), approve()]);
    f.config.roles.reviewer = vec!["w1".into()];
    f.config.run.review_other_model = true;
    let new = NewRun {
        goal: "the goal",
        plan: Some(approved(1)),
        base: None,
        branch: None,
    };

    let (result, _) = f.go(Call::StartWith(new), &f.main);
    let finished = result.unwrap();

    let paused = paused(&finished);
    assert_eq!(paused.reason, PauseReason::NoLane);
    assert!(
        paused
            .message
            .contains("no reviewer lane on a model other than w1"),
        "{}",
        paused.message
    );
}

fn claude_lane(model: &str) -> crate::config::Lane {
    let text = format!(
        "[roles]\nplanner = [\"p\"]\nreviewer = [\"p\"]\nworker = [\"p\"]\n\n\
         [lanes.p]\nharness = \"claude\"\nmodel = \"{model}\"\n"
    );
    config::parse(&text, true).unwrap().lanes["p"].clone()
}

#[test]
fn same_model_compares_a_real_lanes_harness_and_model() {
    let opus = claude_lane("opus");

    assert!(super::review::same_model("review", &opus, "w1", &opus));
    assert!(!super::review::same_model(
        "review",
        &claude_lane("sonnet"),
        "w1",
        &opus
    ));
    let mut codex = claude_lane("opus");
    codex.harness = HarnessKind::Codex;
    assert!(!super::review::same_model("review", &codex, "w1", &opus));

    let mut fake = claude_lane("opus");
    fake.harness = HarnessKind::Fake;
    fake.model = None;
    assert!(super::review::same_model("w1", &fake, "w1", &fake));
    assert!(!super::review::same_model("review", &fake, "w1", &fake));
}

#[test]
fn a_reviewer_on_the_workers_claude_model_is_skipped_and_the_task_pauses() {
    let mut f = fixture(r#"["w1"]"#, 5, vec![work("w1", "a.txt")]);
    f.config.roles.reviewer = vec!["review".into()];
    f.config.run.review_other_model = true;
    let review = f.config.lanes.get_mut("review").unwrap();
    review.harness = HarnessKind::Claude;
    review.model = Some("opus".into());
    let new = NewRun {
        goal: "the goal",
        plan: Some(approved(1)),
        base: None,
        branch: None,
    };

    let finished = f.start_with(new);

    // The worker's lane w1 runs claude/opus too, so the only reviewer is the
    // worker's own model and the task must not be reviewed or committed.
    let paused = paused(&finished);
    assert_eq!(paused.reason, PauseReason::NoLane);
    assert!(
        paused
            .message
            .contains("no reviewer lane on a model other than w1"),
        "{}",
        paused.message
    );
}

#[test]
fn a_reviewer_on_another_model_or_harness_is_kept() {
    for (harness, model) in [
        (HarnessKind::Claude, "sonnet"),
        (HarnessKind::Codex, "opus"),
    ] {
        let mut f = fixture(r#"["w1"]"#, 5, vec![work("w1", "a.txt"), approve()]);
        f.config.roles.reviewer = vec!["review".into()];
        f.config.run.review_other_model = true;
        let review = f.config.lanes.get_mut("review").unwrap();
        review.harness = harness;
        review.model = Some(model.into());
        let new = NewRun {
            goal: "the goal",
            plan: Some(approved(1)),
            base: None,
            branch: None,
        };

        let finished = f.start_with(new);

        assert_eq!(finished.exit, Exit::Done, "{model}");
        let reviewer_lanes: Vec<String> = f
            .jobs()
            .iter()
            .filter(|job| job["role"] == "reviewer")
            .map(|job| job["lane"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(reviewer_lanes, ["review"], "{model}");
    }
}

#[test]
fn an_approved_plan_skips_planning_and_is_written_like_a_planned_one() {
    let f = fixture(r#"["w1"]"#, 5, vec![work("w1", "a.txt"), approve()]);
    let new = NewRun {
        goal: "the goal",
        plan: Some(approved(1)),
        base: None,
        branch: None,
    };

    let finished = f.start_with(new);

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(f.subjects(&finished.state.branch), ["Task 1"]);
    let dir = RunDir::open(&f.main, &finished.run_id).unwrap();
    assert_eq!(dir.read_plan().unwrap(), approved(1));
}

#[test]
fn a_run_on_a_base_branch_builds_on_that_branch() {
    let f = fixture(r#"["w1"]"#, 5, vec![work("w1", "a.txt"), approve()]);
    f.git.must(&f.main, &["switch", "-q", "-c", "earlier"]);
    std::fs::write(f.main.join("earlier.txt"), "x\n").unwrap();
    f.git.must(&f.main, &["add", "earlier.txt"]);
    f.git.must(&f.main, &["commit", "-q", "-m", "Earlier work"]);
    f.git.must(&f.main, &["switch", "-q", "main"]);
    let new = NewRun {
        goal: "the goal",
        plan: Some(approved(1)),
        base: Some("earlier"),
        branch: None,
    };

    let finished = f.start_with(new);

    assert_eq!(
        f.subjects(&finished.state.branch),
        ["Earlier work", "Task 1"]
    );
}

#[test]
fn an_owner_task_runs_only_on_its_pinned_lane() {
    let f = fixture(r#"["w1", "w2"]"#, 5, vec![work("w2", "b.txt"), approve()]);
    let new = NewRun {
        goal: "write b",
        plan: Some(crate::plan::owner_plan("w2", "write b").unwrap()),
        base: None,
        branch: None,
    };

    let finished = f.start_with(new);

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(f.subjects(&finished.state.branch), ["write b"]);
}

#[test]
fn a_pinned_lane_out_of_quota_pauses_instead_of_falling_back() {
    let f = fixture(r#"["w1", "w2"]"#, 5, vec![fail("w1", "quota")]);
    let new = NewRun {
        goal: "write a",
        plan: Some(crate::plan::owner_plan("w1", "write a").unwrap()),
        base: None,
        branch: None,
    };

    let finished = f.start_with(new);

    let paused = paused(&finished);
    assert_eq!(paused.reason, PauseReason::NoLane);
    assert!(paused.message.starts_with("w1: quota exhausted"));
    // A word, not a substring: temporary paths in the message are random.
    assert!(
        !paused
            .message
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word == "w2")
    );
}

#[test]
fn after_a_quit_every_action_pauses_even_when_its_stop_is_cleared() {
    let f = fixture(r#"["w1"]"#, 5, vec![]);
    f.stop.quit_flag().store(true, Ordering::Relaxed);

    let first = f.start();
    f.stop.clear_stop();
    let second = f.resume();

    assert_eq!(paused(&first).reason, PauseReason::Interrupted);
    assert_eq!(paused(&second).reason, PauseReason::Interrupted);
}

#[test]
fn plain_directory_without_git_executes_and_reviews_in_place() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "doc.md"), approve()],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (result, records) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();
    let plain = crate::worktree::canonical(&plain_dir).unwrap();
    let branch = format!("onerig/{}", finished.run_id);

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(
        std::fs::read_to_string(plain_dir.join("doc.md")).unwrap(),
        "content\n"
    );
    assert_eq!(finished.state.shadow_branch, branch);
    assert!(!finished.state.shadow_start.is_empty());
    assert!(finished.state.branch.is_empty());
    let shadow = Shadow::open(&f.data, &plain).unwrap();
    let subjects: Vec<String> = shadow
        .git
        .must(&plain, &["log", "--format=%s", &branch])
        .lines()
        .rev()
        .map(str::to_string)
        .collect();
    assert_eq!(
        subjects,
        [
            format!("before run {}", finished.run_id),
            "Task 1".to_string()
        ]
    );
    assert!(
        !records
            .iter()
            .any(|r| matches!(&r.entry, LogEntry::State(StateEvent::Commit { .. })))
    );
    assert!(records.iter().any(|r| matches!(
        &r.entry,
        LogEntry::State(StateEvent::Done { branch }) if branch.is_empty()
    )));
}

#[test]
fn a_plain_folder_with_a_nested_repository_is_refused_before_the_run_directory_exists() {
    let f = fixture(r#"["w1"]"#, 5, vec![plan(1)]);
    let plain_dir = f._tmp.path().join("plain-docs");
    let nested = plain_dir.join("sub");
    std::fs::create_dir_all(&nested).unwrap();
    f.git.must(&nested, &["init", "-q"]);
    f.git.must(&nested, &["config", "user.name", "Test"]);
    f.git
        .must(&nested, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(nested.join("inner.txt"), "inner\n").unwrap();
    f.git.must(&nested, &["add", "inner.txt"]);
    f.git.must(&nested, &["commit", "-q", "-m", "inner"]);

    let (result, _) = f.go_plain(Call::Start, &plain_dir);

    assert!(
        matches!(
            result,
            Err(RunError::Shadow(crate::shadow::ShadowError::Nested(ref paths))) if paths == "sub"
        ),
        "{result:?}"
    );
    assert!(!plain_dir.join(".onerig/runs").exists());
}

#[test]
fn a_plain_run_pauses_then_resumes_with_the_task_commit_in_its_shadow_branch() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            fail("w1", "quota"),
            work("w1", "doc.md"),
            approve(),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (first, _) = f.go_plain(Call::Start, &plain_dir);
    let first = first.unwrap();
    let (second, _) = f.go_plain(Call::Resume(None), &plain_dir);
    let second = second.unwrap();
    let plain = crate::worktree::canonical(&plain_dir).unwrap();

    assert_eq!(first.exit, Exit::Paused);
    assert_eq!(paused(&first).reason, PauseReason::NoLane);
    assert_eq!(second.exit, Exit::Done);
    let shadow = Shadow::open(&f.data, &plain).unwrap();
    let log = shadow
        .git
        .must(&plain, &["log", "--format=%s", &second.state.shadow_branch]);
    assert!(log.lines().any(|subject| subject == "Task 1"), "{log}");
}

#[test]
fn a_plain_run_that_pauses_records_what_the_failed_attempt_left() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [["half.txt", "x\n"]],
                    "outcome": { "type": "failed", "kind": "quota",
                                 "message": "quota happened", "reset_at": null } }),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (result, _) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();
    let plain = crate::worktree::canonical(&plain_dir).unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let shadow = Shadow::open(&f.data, &plain).unwrap();
    let reference = format!("refs/onerig/left-{}", finished.run_id);
    assert!(
        shadow
            .git
            .check(&plain, &["rev-parse", "--verify", "--quiet", &reference])
            .unwrap(),
        "the failed attempt left edits in the folder"
    );
    let listed = shadow
        .git
        .must(&plain, &["ls-tree", "--name-only", &reference]);
    assert!(listed.lines().any(|path| path == "half.txt"), "{listed}");
}

#[test]
fn a_plain_run_from_before_the_history_resumes_in_place_without_snapshots() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            fail("w1", "quota"),
            work("w1", "doc.md"),
            approve(),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (first, _) = f.go_plain(Call::Start, &plain_dir);
    let first = first.unwrap();
    assert_eq!(first.exit, Exit::Paused);
    assert_eq!(paused(&first).reason, PauseReason::NoLane);

    let dir = RunDir::open(&plain_dir, &first.run_id).unwrap();
    let mut state = dir.read_state().unwrap();
    state.shadow_branch = String::new();
    state.shadow_start = String::new();
    dir.write_state(&state).unwrap();

    let (second, records) = f.go_plain(Call::Resume(None), &plain_dir);
    let second = second.unwrap();

    assert_eq!(second.exit, Exit::Done);
    assert_eq!(
        std::fs::read_to_string(plain_dir.join("doc.md")).unwrap(),
        "content\n"
    );
    assert!(
        !records
            .iter()
            .any(|r| matches!(&r.entry, LogEntry::State(StateEvent::Commit { .. })))
    );
}

#[test]
fn planner_and_reviewer_fail_over_when_the_first_lane_hits_quota() {
    let mut backup_plan = plan(1);
    backup_plan["lane"] = json!("w2");
    let mut backup_approve = approve();
    backup_approve["lane"] = json!("w2");
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            fail("plan", "quota"),
            backup_plan,
            work("w1", "a.txt"),
            fail("review", "quota"),
            backup_approve,
        ],
    );
    let mut cfg = f.config.clone();
    cfg.roles.planner.push("w2".into());
    cfg.roles.reviewer.push("w2".into());
    // The planner and the reviewer sit on different logins here, so one
    // running out does not mark the other.
    make_claude_account(cfg.lanes.get_mut("review").unwrap(), "review");
    let git = Git::new();
    let stop = Halt::new();
    let mut runner = FakeRunner::new(&f.script, stop.clone()).unwrap();
    let mut sink = |_: &LogRecord| {};
    let env = Env {
        git: &git,
        runner: &mut runner,
        clock: &|| 1_795_464_900_000,
        pid: 1,
        stop: &stop,
        sink: &mut sink,
        data_home: &f.data,
    };

    let finished = start(&cfg, &f.main, "failover", env).unwrap();

    assert_eq!(finished.exit, Exit::Done);
}

// ---- step 14a part 2: usage totals and the cost brake

fn usage_of(
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    cost_micros: Option<u64>,
) -> Value {
    json!({
        "input": input,
        "output": output,
        "cache_read": cache_read,
        "cache_write": cache_write,
        "cost_micros": cost_micros,
    })
}

fn with_usage(mut step: Value, usage: Value) -> Value {
    step["usage"] = usage;
    step
}

fn plan_usage(tasks: usize, usage: Value) -> Value {
    with_usage(plan(tasks), usage)
}

fn work_usage(lane: &str, file: &str, usage: Value) -> Value {
    with_usage(work(lane, file), usage)
}

fn work_session_usage(lane: &str, file: &str, session: &str, usage: Value) -> Value {
    with_usage(work_session(lane, file, session), usage)
}

fn approvals_with_usage(usage: Value) -> Value {
    with_usage(approve(), usage)
}

/// A kibitzer call's step: the lessons checked against the task come back as
/// this many bullet lines.
fn kibitzed(lines: usize) -> Value {
    let text: String = (1..=lines)
        .map(|i| format!("trap {i}: check the test runner before trusting a pass\n"))
        .collect();
    json!({ "lane": "kb", "events": [], "outcome": { "type": "done", "text": text, "structured": null } })
}

/// A fixture with a `kb` lane outside every chain, as `[run] kibitzer` names
/// one, and one lesson in the project's memory.
fn with_kibitzer(mut f: Fixture) -> Fixture {
    let mut kb = f.config.lanes["w1"].clone();
    kb.harness = HarnessKind::Fake;
    kb.account = None;
    f.config.lanes.insert("kb".into(), kb);
    f.config.run.kibitzer = Some("kb".into());
    std::fs::create_dir_all(f.main.join(".onerig")).unwrap();
    std::fs::write(
        f.main.join(".onerig/memory.md"),
        "# Project memory\n\n## 2026-12-14 09:00 · lesson\nTests run with `py -m pytest`.\n",
    )
    .unwrap();
    f
}

#[test]
fn a_kibitzer_lane_outside_the_chains_runs_and_its_lines_reach_the_task() {
    let f = with_kibitzer(fixture(
        r#"["w1"]"#,
        1,
        vec![plan(1), kibitzed(2), work("w1", "a.txt"), approve()],
    ));

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    let kibitz = records
        .iter()
        .find_map(|record| match &record.entry {
            LogEntry::Policy(PolicyEvent::Kibitz {
                lane,
                lines,
                skipped,
            }) => Some((lane.clone(), *lines, skipped.clone())),
            _ => None,
        })
        .expect("a kibitz record");
    assert_eq!(kibitz.0, "kb");
    assert_eq!(kibitz.1, Some(2), "two lines reach the task: {kibitz:?}");
    assert!(kibitz.2.is_none(), "nothing was skipped: {kibitz:?}");
    assert!(
        finished.state.kibitz.is_some(),
        "the lines live in the run's state, so a resume does not pay again"
    );
}

#[test]
fn a_kibitzer_whose_call_fails_says_which_lane_and_what_the_harness_said() {
    let f = with_kibitzer(fixture(
        r#"["w1"]"#,
        1,
        vec![plan(1), fail("kb", "quota"), work("w1", "a.txt"), approve()],
    ));

    let (result, records) = f.go(Call::Start, &f.main);

    assert_eq!(result.unwrap().exit, Exit::Done);
    let skipped = records
        .iter()
        .find_map(|record| match &record.entry {
            LogEntry::Policy(PolicyEvent::Kibitz { skipped, .. }) => skipped.clone(),
            _ => None,
        })
        .expect("a skip record");
    assert!(
        skipped.contains("the kibitzer's call failed"),
        "the reason names the failure: {skipped}"
    );
}

#[test]
fn each_job_records_how_long_it_took() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan_usage(1, usage_of(10, 20, 5, 1, Some(1_000))),
            work_usage("w1", "a.txt", usage_of(30, 40, 6, 2, Some(2_000))),
            approvals_with_usage(usage_of(1, 2, 0, 0, None)),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);
    assert_eq!(result.unwrap().exit, Exit::Done);

    let elapsed: Vec<Option<u64>> = records
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::State(StateEvent::JobUsage { elapsed_ms, .. }) => Some(*elapsed_ms),
            _ => None,
        })
        .collect();
    assert_eq!(elapsed.len(), 3, "one per job");
    assert!(
        elapsed.iter().all(Option::is_some),
        "every job says how long it took: {elapsed:?}"
    );
}

fn job_usages(records: &[LogRecord]) -> Vec<(String, crate::runner::Role, Option<u64>)> {
    records
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::State(StateEvent::JobUsage {
                lane,
                role,
                cost_micros,
                ..
            }) => Some((lane.clone(), *role, *cost_micros)),
            _ => None,
        })
        .collect()
}

#[test]
fn each_job_writes_one_usage_entry_and_totals_go_to_its_lane_and_role() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan_usage(1, usage_of(10, 20, 5, 1, Some(1_000))),
            work_usage("w1", "a.txt", usage_of(30, 40, 6, 2, Some(2_000))),
            approvals_with_usage(usage_of(1, 2, 0, 0, None)),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(
        job_usages(&records),
        [
            (
                "plan".to_string(),
                crate::runner::Role::Planner,
                Some(1_000)
            ),
            ("w1".to_string(), crate::runner::Role::Worker, Some(2_000)),
            ("review".to_string(), crate::runner::Role::Reviewer, None),
        ]
    );
    assert!(
        !records
            .iter()
            .any(|record| matches!(record.entry, LogEntry::Harness(HarnessEvent::Usage(_))))
    );

    let plan = finished.state.usage["plan"];
    assert_eq!(
        (plan.input, plan.output, plan.cache_read, plan.cost_micros),
        (10, 20, 5, 1_000)
    );
    let worker = finished.state.usage["w1"];
    assert_eq!(
        (worker.input, worker.cache_write, worker.cost_micros),
        (30, 2, 2_000)
    );
    let review = finished.state.usage["review"];
    assert_eq!(
        (review.input, review.cost_micros, review.unpriced),
        (1, 0, 1)
    );
    assert_eq!(
        finished
            .state
            .usage
            .values()
            .map(|usage| usage.cost_micros)
            .sum::<u64>(),
        3_000
    );
}

#[test]
fn a_lane_price_wins_over_a_reported_cost_and_a_missing_price_counts_unpriced() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_usage("w1", "a.txt", usage_of(1_000, 2_000, 0, 0, Some(999_999))),
            approve(),
        ],
    );
    f.config.lanes.get_mut("w1").unwrap().price = Some(config::Price {
        input: Some(1.0),
        output: Some(1.0),
        cache_read: None,
        cache_write: None,
    });

    let finished = f.start();

    let worker = finished.state.usage["w1"];
    assert_eq!((worker.cost_micros, worker.unpriced), (3_000, 0));
    // The planner and reviewer never reported usage here.
    assert_eq!(finished.state.usage["plan"].unpriced, 1);
    assert_eq!(finished.state.usage["review"].unpriced, 1);
}

#[test]
fn a_job_without_usage_or_with_all_zero_usage_is_unpriced() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_usage("w1", "a.txt", usage_of(0, 0, 0, 0, Some(0))),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.state.usage["plan"].unpriced, 1);
    assert_eq!(finished.state.usage["w1"].unpriced, 1);
    assert_eq!(finished.state.usage["w1"].cost_micros, 0);
    assert_eq!(finished.state.usage["review"].unpriced, 1);
}

#[test]
fn a_stopped_job_still_adds_its_usage_to_the_totals() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1", "hang": true, "writes": [["half.txt", "x\n"]],
                    "usage": usage_of(7, 8, 9, 10, Some(500)) }),
            work("w1", "a.txt"),
            approve(),
        ],
    );
    let stopper = f.stop_once_written("half.txt");

    let (result, records) = f.go(Call::Start, &f.main);
    stopper.join().unwrap();

    let finished = result.unwrap();
    assert_eq!(paused(&finished).reason, PauseReason::Interrupted);
    let worker = finished.state.usage["w1"];
    assert_eq!(
        (worker.input, worker.output, worker.cost_micros),
        (7, 8, 500)
    );
    assert!(job_usages(&records).iter().any(|(lane, role, cost)| {
        lane == "w1" && *role == crate::runner::Role::Worker && *cost == Some(500)
    }));
}

#[test]
fn a_resumed_job_with_larger_figures_counts_only_the_difference() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session_usage(
                "w1",
                "a.txt",
                "ses_one",
                usage_of(100, 10, 0, 0, Some(1_000)),
            ),
            revise("Use b."),
            work_session_usage(
                "w1",
                "b.txt",
                "ses_one",
                usage_of(150, 20, 0, 0, Some(1_500)),
            ),
            approve(),
        ],
    );

    let (result, records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    let worker = finished.state.usage["w1"];
    assert_eq!(
        (worker.input, worker.output, worker.cost_micros),
        (150, 20, 1_500)
    );
    let worker_usages: Vec<Option<u64>> = job_usages(&records)
        .into_iter()
        .filter(|(lane, role, _)| lane == "w1" && *role == crate::runner::Role::Worker)
        .map(|(_, _, cost)| cost)
        .collect();
    assert_eq!(worker_usages, [Some(1_000), Some(500)]);
}

#[test]
fn a_resumed_job_with_smaller_figures_counts_as_it_is() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session_usage(
                "w1",
                "a.txt",
                "ses_one",
                usage_of(100, 0, 0, 0, Some(1_000)),
            ),
            revise("Use b."),
            work_session_usage("w1", "b.txt", "ses_one", usage_of(60, 0, 0, 0, Some(600))),
            approve(),
        ],
    );

    let finished = f.start();

    let worker = finished.state.usage["w1"];
    assert_eq!((worker.input, worker.cost_micros), (160, 1_600));
}

#[test]
fn the_brake_pauses_before_the_next_job_without_spending_an_attempt() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan_usage(1, usage_of(0, 0, 0, 0, Some(1_500_000))),
            work("w1", "a.txt"),
            approve(),
        ],
    );
    f.config.run.max_cost_usd = Some(1.0);

    let finished = f.start();

    let pause = paused(&finished);
    assert_eq!(pause.reason, PauseReason::CostLimit);
    assert_eq!(pause.resume_phase, Phase::Executing);
    assert_eq!(finished.state.attempts_used, 0);
    assert_eq!(finished.state.attempt, None);
    assert!(
        pause.message.contains("known cost $1.50"),
        "{}",
        pause.message
    );
    assert!(
        pause.message.contains("allowance of $1.00"),
        "{}",
        pause.message
    );
    assert!(pause.message.contains("onerig resume"), "{}", pause.message);
}

#[test]
fn the_brake_is_checked_before_planning_and_before_review() {
    let mut before_plan = fixture(
        r#"["w1"]"#,
        5,
        vec![
            with_usage(
                json!({ "lane": "plan", "outcome": { "type": "failed", "kind": "quota",
                        "message": "quota happened", "reset_at": null } }),
                usage_of(0, 0, 0, 0, Some(1_500_000)),
            ),
            plan(1),
            work("w1", "a.txt"),
            approve(),
        ],
    );
    before_plan.config.run.max_cost_usd = Some(1.0);
    let first = before_plan.start();
    assert_eq!(paused(&first).reason, PauseReason::Quota);
    before_plan.stop.clear_stop();
    let second = before_plan.resume();
    let pause = paused(&second);
    assert_eq!(pause.reason, PauseReason::CostLimit);
    assert_eq!(pause.resume_phase, Phase::Planning);

    let mut before_review = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_usage("w1", "a.txt", usage_of(0, 0, 0, 0, Some(1_500_000))),
            approve(),
        ],
    );
    before_review.config.run.max_cost_usd = Some(1.0);
    let finished = before_review.start();
    let pause = paused(&finished);
    assert_eq!(pause.reason, PauseReason::CostLimit);
    assert_eq!(pause.resume_phase, Phase::Reviewing);
}

#[test]
fn resuming_a_cost_limit_pause_allows_one_more_budget() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan_usage(1, usage_of(0, 0, 0, 0, Some(1_500_000))),
            work("w1", "a.txt"),
            approve(),
        ],
    );
    f.config.run.max_cost_usd = Some(1.0);
    let first = f.start();
    assert_eq!(paused(&first).reason, PauseReason::CostLimit);

    let second = f.resume();

    assert_eq!(second.exit, Exit::Done);
    assert_eq!(second.state.cost_allowance_micros, Some(2_000_000));
    assert_eq!(second.state.usage["w1"].unpriced, 1);
}

#[test]
fn without_max_cost_usd_the_brake_never_pauses() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan_usage(1, usage_of(0, 0, 0, 0, Some(10_000_000))),
            work("w1", "a.txt"),
            approvals_with_usage(usage_of(0, 0, 0, 0, Some(10_000_000))),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.cost_allowance_micros, None);
}

#[test]
fn the_brake_is_not_checked_between_a_lost_session_and_its_cold_retry() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan_usage(1, usage_of(0, 0, 0, 0, Some(200_000))),
            work_session_usage(
                "w1",
                "a.txt",
                "ses_one",
                usage_of(0, 0, 0, 0, Some(400_000)),
            ),
            revise("Use b."),
            with_usage(
                json!({ "lane": "w1", "outcome": { "type": "failed", "kind": "unknown",
                        "message": "no session", "reset_at": null } }),
                usage_of(0, 0, 0, 0, Some(900_000)),
            ),
            work_session_usage("w1", "b.txt", "ses_two", usage_of(0, 0, 0, 0, None)),
            approve(),
        ],
    );
    f.config.run.max_cost_usd = Some(1.0);

    let (result, _records) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    // The resumed job's running total pushed the run over its allowance, and
    // the cold retry still ran before the next brake check.
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[2]["resume"], Value::Null);
    assert_eq!(paused(&finished).reason, PauseReason::CostLimit);
}

// ---- step 22: runs with a profile

fn chains(planner: &str, reviewer: &str, worker: &str) -> Profile {
    Profile {
        roles: Roles {
            planner: vec![planner.into()],
            reviewer: vec![reviewer.into()],
            worker: vec![worker.into()],
            lead: vec![planner.into()],
        },
        mode: None,
    }
}

#[test]
fn a_profile_run_uses_its_chains_and_leaves_the_configuration_file_alone() {
    let mut f = fixture(
        r#"["w2"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    f.config
        .profiles
        .insert("cheap".into(), chains("plan", "review", "w1"));
    let path = f._tmp.path().join("config.toml");
    std::fs::write(&path, config::to_toml(&f.config)).unwrap();
    let before = std::fs::read(&path).unwrap();

    let finished = f.start_profile("cheap");

    assert_eq!(finished.exit, Exit::Done);
    assert_eq!(finished.state.run_profile.as_deref(), Some("cheap"));
    assert_eq!(
        finished.state.run_roles.as_ref(),
        Some(&f.config.profiles["cheap"].roles)
    );
    assert_eq!(f.worker_jobs()[0]["lane"], "w1");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn resume_keeps_a_profiles_chains_after_the_profile_was_deleted() {
    let mut f = fixture(
        r#"["w2"]"#,
        5,
        vec![plan_on("w1", 1), work("w1", "a.txt"), approve_on("w1")],
    );
    f.config
        .profiles
        .insert("cheap".into(), chains("w1", "w1", "w1"));
    f.stop.stop();
    let first = f.go(Call::StartProfile("cheap"), &f.main).0.unwrap();
    assert_eq!(paused(&first).reason, PauseReason::Interrupted);
    f.config.profiles.remove("cheap");
    f.stop.clear_stop();

    let second = f.resume();

    assert_eq!(second.exit, Exit::Done);
    assert_eq!(second.state.run_profile.as_deref(), Some("cheap"));
    let lanes: Vec<String> = f
        .jobs()
        .iter()
        .map(|job| job["lane"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(lanes, ["w1", "w1", "w1"]);
}

#[test]
fn resume_refuses_when_a_stored_profile_lane_is_gone() {
    let mut f = fixture(r#"["w1"]"#, 5, vec![]);
    f.config
        .profiles
        .insert("cheap".into(), chains("plan", "review", "w2"));
    f.stop.stop();
    let first = f.go(Call::StartProfile("cheap"), &f.main).0.unwrap();
    assert_eq!(paused(&first).reason, PauseReason::Interrupted);
    f.stop.clear_stop();
    f.config.lanes.remove("w2");

    let error = f.go(Call::Resume(None), &f.main).0.unwrap_err();

    assert!(
        matches!(&error, RunError::MissingRunLane { lane } if lane == "w2"),
        "{error}"
    );
    assert!(error.to_string().contains("w2"), "{error}");
}

#[test]
fn a_missing_profile_is_refused_before_the_run_starts() {
    let f = fixture(r#"["w1"]"#, 5, vec![]);

    let error = f.go(Call::StartProfile("nope"), &f.main).0.unwrap_err();

    assert!(
        matches!(&error, RunError::MissingProfile(name) if name == "nope"),
        "{error}"
    );
}

// ---- build step 16: the project memory

fn write_memory(main: &Path, text: &str) -> PathBuf {
    let path = memory::path(main);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

fn prompts_of(f: &Fixture, role: &str) -> Vec<String> {
    f.jobs()
        .iter()
        .filter(|job| job["role"] == role)
        .map(|job| job["prompt"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_planner_and_workers_read_the_memory_and_reviewers_do_not() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    write_memory(&f.main, "# Project memory\n\nMARKER-PREAMBLE\n");

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let planners = prompts_of(&f, "planner");
    assert_eq!(planners.len(), 1);
    assert!(planners[0].contains("MARKER-PREAMBLE"), "{}", planners[0]);
    assert!(planners[0].contains("<<<onerig-memory"));
    for prompt in prompts_of(&f, "worker") {
        assert!(prompt.contains("# Project lessons"), "{prompt}");
        assert!(
            prompt.contains("The owner has written no lessons for workers."),
            "{prompt}"
        );
        assert!(!prompt.contains("MARKER-PREAMBLE"), "{prompt}");
    }
    for role in ["reviewer"] {
        for prompt in prompts_of(&f, role) {
            assert!(!prompt.contains("MARKER-PREAMBLE"), "{role}: {prompt}");
            assert!(!prompt.contains("# Project lessons"), "{role}: {prompt}");
        }
    }
}

#[test]
fn memory_read_false_gives_the_planner_and_the_workers_no_memory() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    f.config.memory.read = false;
    f.config.memory.worker_read = false;
    write_memory(&f.main, "# Project memory\n\nMARKER-PREAMBLE\n");

    assert_eq!(f.start().exit, Exit::Done);

    let planners = prompts_of(&f, "planner");
    assert!(!planners[0].contains("MARKER-PREAMBLE"), "{}", planners[0]);
    for prompt in prompts_of(&f, "worker") {
        assert!(!prompt.contains("# Project lessons"), "{prompt}");
    }
}

#[test]
fn a_done_run_appends_one_entry_with_files_attempts_revises_and_checks() {
    let f = fixture_with_check(
        r#"["w1"]"#,
        5,
        Some("exit 0"),
        vec![
            plan(1),
            work("w1", "a.txt"),
            revise("Use b."),
            work("w1", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let text = std::fs::read_to_string(memory::path(&f.main)).unwrap();
    assert!(
        text.contains("## ") && text.contains(&format!("· run {}", finished.run_id)),
        "{text}"
    );
    assert!(text.contains("\nGoal: the goal\n"), "{text}");
    assert!(
        text.contains("- Task 1: a.txt, b.txt; 2 attempts, 1 revise"),
        "{text}"
    );
    assert!(text.contains("- check: exit 0 passed"), "{text}");
    assert_eq!(
        text.matches(&format!("· run {}", finished.run_id)).count(),
        1,
        "{text}"
    );
}

#[test]
fn a_task_line_lists_five_files_then_the_count_left() {
    let writes: Vec<(String, String)> = (1..=7)
        .map(|index| (format!("f{index}.txt"), "x\n".to_string()))
        .collect();
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1", "writes": writes,
                    "outcome": { "type": "done", "text": "ok", "structured": null } }),
            approve(),
        ],
    );

    assert_eq!(f.start().exit, Exit::Done);

    let text = std::fs::read_to_string(memory::path(&f.main)).unwrap();
    assert!(
        text.contains("- Task 1: f1.txt, f2.txt, f3.txt, f4.txt, f5.txt +2; 1 attempt"),
        "{text}"
    );
}

#[test]
fn a_failed_memory_append_does_not_fail_the_run() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    std::fs::create_dir_all(memory::path(&f.main)).unwrap();

    let (result, records) = f.go(Call::Start, &f.main);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert!(
        records.iter().any(|record| matches!(
            &record.entry,
            LogEntry::Policy(PolicyEvent::Memory { message })
                if message.contains("cannot append")
        )),
        "{records:?}"
    );
}

#[test]
fn a_done_run_reached_after_a_resume_appends_one_entry() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), fail("w1", "quota"), work("w1", "a.txt"), approve()],
    );
    let first = f.start();
    assert_eq!(paused(&first).reason, PauseReason::NoLane);

    let second = f.resume();

    assert_eq!(second.exit, Exit::Done);
    let text = std::fs::read_to_string(memory::path(&f.main)).unwrap();
    assert_eq!(
        text.matches(&format!("· run {}", second.run_id)).count(),
        1,
        "{text}"
    );
}

#[test]
fn a_plain_folder_run_appends_an_entry_from_its_shadow_commits() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "doc.md"), approve()],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (result, _records) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();

    assert_eq!(finished.exit, Exit::Done);
    let text = std::fs::read_to_string(memory::path(&finished.state.repo)).unwrap();
    assert!(text.contains("Goal: the goal"), "{text}");
    assert!(text.contains("- Task 1: doc.md; 1 attempt"), "{text}");
}

#[test]
fn record_runs_false_writes_no_entry() {
    let mut f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    f.config.memory.record_runs = false;

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    assert!(!memory::path(&finished.state.repo).exists());
}

#[test]
fn a_plain_folder_worker_that_edits_the_memory_is_reported() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [[".onerig/memory.md",
                                "# Project memory\n\nworker wrote this\n"]],
                    "outcome": { "type": "done", "text": "ok", "structured": null } }),
            approve(),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (result, records) = f.go_plain(Call::Start, &plain_dir);

    let finished = result.unwrap();
    assert_eq!(finished.exit, Exit::Done);
    assert!(
        records.iter().any(|record| matches!(
            &record.entry,
            LogEntry::Policy(PolicyEvent::Memory { message })
                if message == "the worker changed .onerig/memory.md"
        )),
        "{records:?}"
    );
    let text = std::fs::read_to_string(memory::path(&finished.state.repo)).unwrap();
    assert!(text.contains("worker wrote this"), "{text}");
}

#[test]
fn a_worker_gets_the_lessons_and_the_copy_but_not_the_run_entries() {
    let f = fixture(r#"["w1"]"#, 5, vec![plan(1), fail("w1", "quota")]);
    let memory_text = "# Project memory\n\nPREAMBLE\n\n\
                       ## 2026-12-07 10:05 · lesson\nRun cargo fmt.\n\n\
                       ## 2026-12-07 11:40 · run r0\nGoal: old work\n";
    write_memory(&f.main, memory_text);

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let jobs = f.worker_jobs();
    let prompt = jobs[0]["prompt"].as_str().unwrap();
    assert!(prompt.contains("# Project lessons"), "{prompt}");
    assert!(prompt.contains("Run cargo fmt."), "{prompt}");
    assert!(!prompt.contains("Goal: old work"), "{prompt}");
    let copy = finished.state.worktree.join(".onerig/handover/memory.md");
    assert_eq!(std::fs::read_to_string(copy).unwrap(), memory_text);
    assert!(
        f.handover(&finished, 1, 2).contains("Run cargo fmt."),
        "the next hand-over keeps the lessons"
    );
}

#[test]
fn worker_read_false_gives_the_workers_neither_the_part_nor_the_copy() {
    let mut f = fixture(r#"["w1"]"#, 5, vec![plan(1), fail("w1", "quota")]);
    f.config.memory.worker_read = false;
    write_memory(
        &f.main,
        "# Project memory\n\n## 2026-12-07 10:05 · lesson\nRun cargo fmt.\n",
    );

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let prompt = f.worker_jobs()[0]["prompt"].as_str().unwrap().to_string();
    assert!(!prompt.contains("# Project lessons"), "{prompt}");
    assert!(
        !finished
            .state
            .worktree
            .join(".onerig/handover/memory.md")
            .exists()
    );
}

#[test]
fn no_memory_file_gives_the_workers_neither_the_part_nor_the_copy() {
    let f = fixture(r#"["w1"]"#, 5, vec![plan(1), fail("w1", "quota")]);

    let finished = f.start();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let prompt = f.worker_jobs()[0]["prompt"].as_str().unwrap().to_string();
    assert!(!prompt.contains("# Project lessons"), "{prompt}");
    assert!(
        !finished
            .state
            .worktree
            .join(".onerig/handover/memory.md")
            .exists()
    );
}

#[test]
fn a_cold_retry_after_a_lost_session_keeps_the_lessons() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            work_session("w1", "a.txt", "ses_one"),
            revise("Use b."),
            fail("w1", "unknown"),
            work_session("w1", "b.txt", "ses_two"),
            approve(),
        ],
    );
    write_memory(
        &f.main,
        "# Project memory\n\n## 2026-12-07 10:05 · lesson\nRun cargo fmt.\n",
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 3);
    let cold = jobs[2]["prompt"].as_str().unwrap();
    assert!(cold.contains("# Project lessons"), "{cold}");
    assert!(cold.contains("Run cargo fmt."), "{cold}");
}

#[test]
fn after_approval_the_memory_copy_is_gone_and_never_committed() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![plan(1), work("w1", "a.txt"), approve()],
    );
    write_memory(
        &f.main,
        "# Project memory\n\n## 2026-12-07 10:05 · lesson\nRun cargo fmt.\n",
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let worktree = &finished.state.worktree;
    assert!(!worktree.join(".onerig/handover/memory.md").exists());
    assert!(!worktree.join(".onerig/handover").exists());
    let shown = f.git.must(
        &f.main,
        &["show", "--name-only", "--format=", &finished.state.branch],
    );
    let names: Vec<&str> = shown.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(names, ["a.txt"]);
}

#[test]
fn a_plain_folder_worker_that_writes_a_lesson_is_reported_and_later_hand_overs_keep_the_old_copy() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(2),
            json!({ "lane": "w1",
                    "writes": [["a.txt", "content\n"],
                               [".onerig/memory.md",
                                "# Project memory\n\n## 2026-12-07 10:05 · lesson\nPLANTED LESSON\n"]],
                    "outcome": { "type": "done", "text": "done", "structured": null } }),
            approve(),
            fail("w1", "quota"),
            work("w1", "b.txt"),
            approve(),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(plain_dir.join(".onerig")).unwrap();
    let memory_text = "# Project memory\n\n## 2026-12-07 09:00 · lesson\nORIGINAL LESSON\n";
    std::fs::write(plain_dir.join(".onerig/memory.md"), memory_text).unwrap();

    let (result, records) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    assert!(
        records.iter().any(|record| matches!(
            &record.entry,
            LogEntry::Policy(PolicyEvent::Memory { message })
                if message == memory::WORKER_CHANGED
        )),
        "{records:?}"
    );
    let dir = RunDir::open(&finished.state.repo, &finished.run_id).unwrap();
    let task2 = std::fs::read_to_string(dir.handover_path(2, 1)).unwrap();
    assert!(!task2.contains("PLANTED LESSON"), "{task2}");
    assert!(task2.contains("ORIGINAL LESSON"), "{task2}");
    assert_eq!(
        std::fs::read_to_string(plain_dir.join(".onerig/handover/memory.md")).unwrap(),
        memory_text
    );

    let (result, _) = f.go_plain(Call::Resume(None), &plain_dir);
    let second = result.unwrap();

    let dir = RunDir::open(&second.state.repo, &second.run_id).unwrap();
    let withheld = std::fs::read_to_string(dir.handover_path(2, 2)).unwrap();
    assert!(
        withheld.contains(
            "Left out: a worker of this run changed .onerig/memory.md; the owner has been told."
        ),
        "{withheld}"
    );
    assert!(!withheld.contains("PLANTED LESSON"), "{withheld}");
}

#[test]
fn a_git_run_worker_that_changes_the_main_memory_is_reported() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1", "hang": true,
                    "writes": [["half.txt", "x\n"]] }),
        ],
    );
    write_memory(
        &f.main,
        "# Project memory\n\n## 2026-12-07 10:05 · lesson\nRun cargo fmt.\n",
    );
    let main = f.main.clone();
    let trigger = f
        .data
        .join("onerig/worktrees/shop")
        .join(crate::store::run_id(NOW, 7))
        .join("half.txt");
    let stop = f.stop.clone();
    let watcher = thread::spawn(move || {
        while !trigger.exists() {
            thread::sleep(Duration::from_millis(10));
        }
        write_memory(&main, "# Project memory\n\nworker wrote this\n");
        stop.stop();
    });

    let (result, records) = f.go(Call::Start, &f.main);
    watcher.join().unwrap();

    assert_eq!(paused(&result.unwrap()).reason, PauseReason::Interrupted);
    assert!(
        records.iter().any(|record| matches!(
            &record.entry,
            LogEntry::Policy(PolicyEvent::Memory { message })
                if message == memory::WORKER_CHANGED
        )),
        "{records:?}"
    );
}

const INLINE_CUT: &str = "[cut at 16 KiB: the whole diff is in .onerig/handover/diff.patch]";
const OUTPUT_CUT: &str = "[cut at 4 KiB: the whole output is in .onerig/handover/output.txt]";
#[cfg(unix)]
const CHECK_CUT: &str = "[cut at 4 KiB: the whole check output is in .onerig/handover/check.txt]";

#[test]
fn a_cut_diff_is_kept_whole_in_the_handover_folder() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [["big.txt", "line\n".repeat(4000)]],
                    "outcome": { "type": "failed", "kind": "quota",
                                 "message": "quota happened", "reset_at": null } }),
        ],
    );

    let (result, _) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    assert!(f.handover(&finished, 1, 2).contains(INLINE_CUT));
    let patch = finished.state.worktree.join(".onerig/handover/diff.patch");
    assert!(patch.exists(), "{}", patch.display());
    let text = std::fs::read_to_string(&patch).unwrap();
    let added = text.lines().filter(|line| *line == "+line").count();
    assert_eq!(added, 4000);
}

#[test]
fn a_long_worker_text_is_kept_whole_in_the_handover_folder() {
    let text = "word ".repeat(2048);
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            events_then_fail(
                "w1",
                vec![json!({ "type": "text", "text": text.clone() })],
                "quota",
            ),
        ],
    );

    let (result, _) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let handover = f.handover(&finished, 1, 2);
    assert!(handover.contains(OUTPUT_CUT), "{handover}");
    let output = finished.state.worktree.join(".onerig/handover/output.txt");
    assert_eq!(std::fs::read_to_string(&output).unwrap(), text);
}

#[test]
fn a_harness_blocked_event_appears_under_blocked_commands() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            events_then_fail(
                "w1",
                vec![json!({ "type": "blocked", "command": "git push" })],
                "quota",
            ),
        ],
    );

    let (result, _) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    let handover = f.handover(&finished, 1, 2);
    assert!(
        handover.contains("Blocked commands:\n- git push"),
        "{handover}"
    );
}

#[test]
fn a_later_handover_removes_a_record_the_earlier_one_wrote() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [["big.txt", "line\n".repeat(4000)]],
                    "outcome": { "type": "failed", "kind": "unknown",
                                 "message": "unknown happened", "reset_at": null } }),
            json!({ "lane": "w1",
                    "writes": [["big.txt", "small\n"]],
                    "outcome": { "type": "failed", "kind": "quota",
                                 "message": "quota happened", "reset_at": null } }),
        ],
    );

    let (result, _) = f.go(Call::Start, &f.main);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    assert!(f.handover(&finished, 1, 2).contains(INLINE_CUT));
    assert!(!f.handover(&finished, 1, 3).contains(INLINE_CUT));
    let folder = finished.state.worktree.join(".onerig/handover");
    assert!(!folder.join("diff.patch").exists());
    assert!(!folder.exists());
}

#[test]
fn a_notes_file_from_a_quota_stop_reaches_the_next_workers_hand_over() {
    let f = fixture(
        r#"["w1", "w2"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [["a.txt", "content\n"],
                               [".onerig/progress.md", "done: a.txt\nnext: b.txt\n"]],
                    "outcome": { "type": "failed", "kind": "quota",
                                 "message": "quota happened", "reset_at": null } }),
            work("w2", "b.txt"),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let jobs = f.worker_jobs();
    assert_eq!(jobs.len(), 2);
    let second = jobs[1]["prompt"].as_str().unwrap();
    assert!(
        second.contains("# Notes the previous agent left"),
        "{second}"
    );
    assert!(second.contains("done: a.txt\nnext: b.txt"), "{second}");
    assert!(
        !finished.state.worktree.join(".onerig/progress.md").exists(),
        "the notes are cleared on approval"
    );
    let shown = f.git.must(
        &f.main,
        &["show", "--name-only", "--format=", &finished.state.branch],
    );
    let names: Vec<&str> = shown.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(names, ["a.txt", "b.txt"]);
}

#[test]
fn handover_records_and_progress_notes_never_reach_the_commit_or_the_review() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [["a.txt", "content\n"],
                               [".onerig/progress.md", "notes\n"],
                               [".onerig/handover/x.txt", "x\n"]],
                    "outcome": { "type": "done", "text": "done", "structured": null } }),
            approve(),
        ],
    );

    let finished = f.start();

    assert_eq!(finished.exit, Exit::Done);
    let shown = f.git.must(
        &f.main,
        &["show", "--name-only", "--format=", &finished.state.branch],
    );
    let names: Vec<&str> = shown.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(names, ["a.txt"]);
    let review = f
        .jobs()
        .into_iter()
        .find(|job| job["role"] == "reviewer")
        .unwrap();
    assert!(!review["prompt"].as_str().unwrap().contains(".onerig"));
    let worktree = &finished.state.worktree;
    assert!(!worktree.join(".onerig/progress.md").exists());
    assert!(!worktree.join(".onerig/handover").exists());
    assert!(!worktree.join(".onerig/handover.md").exists());
}

#[test]
fn a_plain_run_keeps_handover_records_out_of_its_shadow_commit() {
    let f = fixture(
        r#"["w1"]"#,
        5,
        vec![
            plan(1),
            json!({ "lane": "w1",
                    "writes": [["a.txt", "content\n"],
                               [".onerig/progress.md", "notes\n"],
                               [".onerig/handover/x.txt", "x\n"]],
                    "outcome": { "type": "done", "text": "done", "structured": null } }),
            approve(),
        ],
    );
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let (result, _) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();
    let plain = crate::worktree::canonical(&plain_dir).unwrap();
    let shadow = Shadow::open(&f.data, &plain).unwrap();

    assert_eq!(finished.exit, Exit::Done);
    let shown = shadow.git.must(
        &plain,
        &[
            "show",
            "--name-only",
            "--format=",
            &finished.state.shadow_branch,
        ],
    );
    let names: Vec<&str> = shown.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(names, ["a.txt"]);
    assert!(!plain.join(".onerig/progress.md").exists());
    assert!(!plain.join(".onerig/handover").exists());
}

#[test]
fn a_new_task_starts_without_notes_left_in_a_plain_folder() {
    let f = fixture(r#"["w1"]"#, 5, vec![plan(1), fail("w1", "quota")]);
    let plain_dir = f._tmp.path().join("plain-docs");
    std::fs::create_dir_all(plain_dir.join(".onerig")).unwrap();
    std::fs::write(plain_dir.join(".onerig/progress.md"), "stale\n").unwrap();

    let (result, _) = f.go_plain(Call::Start, &plain_dir);
    let finished = result.unwrap();

    assert_eq!(paused(&finished).reason, PauseReason::NoLane);
    assert!(!plain_dir.join(".onerig/progress.md").exists());
}
