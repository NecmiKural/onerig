//! End-to-end tests of the `onerig` binary with scripted lanes in a
//! temporary repository (design build step 1).

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Child, Stdio};
use std::process::{Command, Output};
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
}

/// A repository with one commit, a fake configuration and the given script.
fn world(steps: Vec<Value>) -> World {
    let tmp = tempfile::tempdir().unwrap();
    let root = onerig_core::worktree::canonical(tmp.path()).unwrap();
    let repo = root.join("shop");
    std::fs::create_dir_all(&repo).unwrap();
    let world = World {
        _tmp: tmp,
        root,
        repo,
    };
    world.git(&["init", "-q", "-b", "main"]);
    world.git(&["config", "user.name", "Test"]);
    world.git(&["config", "user.email", "test@example.invalid"]);
    std::fs::write(world.repo.join("README"), "hello\n").unwrap();
    world.git(&["add", "README"]);
    world.git(&["commit", "-q", "-m", "first"]);
    let script = world.root.join("script.json");
    std::fs::write(&script, json!({ "steps": steps }).to_string()).unwrap();
    let lane = |name: &str| {
        format!(
            "[lanes.{name}]\nharness = \"fake\"\nscript = '{}'\n",
            script.display()
        )
    };
    let config = format!(
        "[roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"w1\"]\n\n{}{}{}",
        lane("plan"),
        lane("review"),
        lane("w1")
    );
    std::fs::write(world.root.join("config.toml"), config).unwrap();
    world
}

impl World {
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("ONERIG_TEST", "1");
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.command("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn onerig(&self, args: &[&str]) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_onerig"));
        let config = self.root.join("config.toml");
        command
            .args(args)
            .arg("--plain")
            .arg("--config")
            .arg(config);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.onerig(args).output().unwrap()
    }

    #[cfg(unix)]
    fn spawn(&self, args: &[&str]) -> Child {
        self.onerig(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    /// The subjects of `branch`'s commits after the repository's first one,
    /// oldest first.
    fn commits_on(&self, branch: &str) -> Vec<String> {
        let log = self.git(&["log", "--reverse", "--format=%s", branch]);
        log.lines().skip(1).map(str::to_string).collect()
    }

    fn branches(&self) -> Vec<String> {
        let listed = self.git(&["branch", "--format=%(refname:short)"]);
        listed.lines().map(str::to_string).collect()
    }

    /// Gives every run a worktree and a branch of its own.
    fn use_own_worktrees(&self) {
        let path = self.root.join("config.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("[run]\nworktree = true\n\n{config}")).unwrap();
    }

    /// Replaces the fake worker lane with a real `command` lane; the planner
    /// and reviewer keep the scripted runner.
    fn use_command_worker(&self, program: &Path) {
        let script = self.root.join("script.json");
        let config = format!(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"w1\"]\n\n\
             [lanes.plan]\nharness = \"fake\"\nscript = '{}'\n\
             [lanes.review]\nharness = \"fake\"\nscript = '{}'\n\
             [lanes.w1]\nharness = \"command\"\ncommand = ['{}']\n",
            script.display(),
            script.display(),
            program.display()
        );
        std::fs::write(self.root.join("config.toml"), config).unwrap();
    }

    /// Waits until a worker has written a file in the checkout.
    #[cfg(unix)]
    fn wait_for_file(&self, name: &str) {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            if self.repo.join(name).exists() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("{name} never appeared in the checkout");
    }
}

fn plan(tasks: usize) -> Value {
    let tasks: Vec<Value> = (1..=tasks)
        .map(|i| {
            json!({ "id": format!("t{i}"), "title": format!("Task {i}"),
                         "instructions": "Do it.", "acceptance": ["Done"] })
        })
        .collect();
    json!({ "lane": "plan", "outcome": { "type": "done", "text": "", "structured": { "tasks": tasks } } })
}

fn work(file: &str) -> Value {
    json!({ "lane": "w1", "writes": [[file, "x\n"]],
            "outcome": { "type": "done", "text": "ok", "structured": null } })
}

#[cfg(unix)]
fn hang() -> Value {
    json!({ "lane": "w1", "hang": true, "writes": [["half.txt", "x\n"]] })
}

fn approve() -> Value {
    json!({ "lane": "review", "outcome": { "type": "done", "text": "",
            "structured": { "verdict": "approve", "summary": "ok" } } })
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn last_line(text: &str) -> &str {
    text.lines().last().unwrap_or("")
}

#[cfg(unix)]
fn signal(child: &Child, name: &str) {
    let status = Command::new("kill")
        .arg(format!("-{name}"))
        .arg(child.id().to_string())
        .status();
    assert!(status.unwrap().success());
}

fn is_clean(world: &World, path: &Path) -> bool {
    let output = world
        .command("git")
        .arg("-C")
        .arg(path)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    output.stdout.is_empty()
}

#[test]
fn a_run_commits_one_task_after_another_on_the_branch_it_started_on() {
    let world = world(vec![
        plan(2),
        work("a.txt"),
        approve(),
        work("b.txt"),
        approve(),
    ]);

    let output = world.run(&["run", "add two files"]);

    let text = stdout(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        last_line(&text).ends_with(" done      branch main"),
        "{text}"
    );
    assert!(text.contains(" plan      2 tasks"));
    assert_eq!(world.commits_on("main"), ["Task 1", "Task 2"]);
    assert_eq!(world.branches(), ["main"]);
    assert!(is_clean(&world, &world.repo));
}

/// The reviewer's first answer is no verdict and uses up its budget, so asking
/// it again is refused. The refusal is that lane's alone: the worker's lane is on
/// the same login and takes the review over, and a second run passes the reviewer
/// over without a job.
#[test]
fn a_lane_that_uses_up_its_budget_hands_over_to_the_next_one() {
    let approve_on_w1 = || {
        let mut step = approve();
        step["lane"] = json!("w1");
        step
    };
    let no_verdict = json!({ "lane": "review", "usage": { "input": 150 },
        "outcome": { "type": "done", "text": "hm", "structured": null } });
    let world = world(vec![
        plan(1),
        work("a.txt"),
        no_verdict,
        approve_on_w1(),
        plan(1),
        work("b.txt"),
        approve_on_w1(),
    ]);
    let path = world.root.join("config.toml");
    let config = std::fs::read_to_string(&path)
        .unwrap()
        .replace("reviewer = [\"review\"]", "reviewer = [\"review\", \"w1\"]")
        .replace(
            "[lanes.review]\n",
            "[lanes.review]\nbudget = { tokens = 100, per = \"week\" }\n",
        );
    std::fs::write(&path, config).unwrap();

    for file in ["a.txt", "b.txt"] {
        let output = world.run(&["run", "Add a file"]);
        let text = stdout(&output);
        assert_eq!(output.status.code(), Some(0), "{file}: {text}");
        assert!(world.repo.join(file).exists(), "{text}");
    }

    let doctor = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .args(["doctor", "--config"])
        .arg(&path)
        .output()
        .unwrap();
    let text = stdout(&doctor);
    assert!(
        text.contains("budget used up, 150 of 100 tokens a week, resets "),
        "{text}"
    );
}

#[test]
fn a_goals_hidden_characters_are_reported_and_reach_no_agent() {
    let world = world(vec![plan(1), work("a.txt"), approve()]);

    let output = world.run(&["run", "add\u{E0041} a file"]);

    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{error}");
    assert!(error.contains("took 1 hidden character out"), "{error}");
    let jobs = std::fs::read_to_string(world.root.join("script.json.jobs")).unwrap();
    assert!(jobs.contains("add a file"), "{jobs}");
    assert!(!jobs.contains('\u{E0041}'), "{jobs}");
}

#[test]
fn a_named_branch_gets_the_commits() {
    let world = world(vec![plan(1), work("a.txt"), approve()]);

    let output = world.run(&["run", "--branch", "topic", "add a file"]);

    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(
        last_line(&text).ends_with(" done      branch topic"),
        "{text}"
    );
    assert_eq!(world.commits_on("topic"), ["Task 1"]);
    assert!(world.commits_on("main").is_empty());
    assert_eq!(world.branches(), ["main", "topic"]);
}

#[test]
fn uncommitted_work_stays_and_the_run_says_so() {
    let world = world(vec![plan(1), work("a.txt"), approve()]);
    std::fs::write(world.repo.join("README"), "half an edit\n").unwrap();

    let output = world.run(&["run", "add a file"]);

    let warned = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(warned.contains("stay uncommitted"), "{warned}");
    assert_eq!(world.commits_on("main"), ["Task 1"]);
    assert_eq!(world.git(&["status", "--porcelain"]), " M README\n");
}

#[test]
fn a_run_with_its_own_worktree_leaves_the_checkout_alone() {
    let world = world(vec![plan(1), work("a.txt"), approve()]);
    world.use_own_worktrees();

    let output = world.run(&["run", "add a file"]);

    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    let (_, branch) = last_line(&text).rsplit_once(' ').unwrap();
    assert!(branch.starts_with("onerig/"), "{text}");
    assert_eq!(world.commits_on(branch), ["Task 1"]);
    assert!(world.commits_on("main").is_empty());
    assert!(!world.repo.join("a.txt").exists());
    assert!(is_clean(&world, &world.repo));
}

#[test]
fn clean_shows_what_goes_and_removes_it_only_when_told_to() {
    let steps = [plan(1), work("a.txt"), approve()];
    let world = world([steps.clone(), steps].concat());
    world.use_own_worktrees();
    let old = world.run(&["run", "the older goal"]);
    let old = last_line(&stdout(&old))
        .rsplit_once(' ')
        .unwrap()
        .1
        .to_string();
    let run_id = old.strip_prefix("onerig/").unwrap();
    // Two runs of one second could get their ids in the other order.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    world.run(&["run", "the newer goal"]);
    let folder = world.root.join("data/onerig/worktrees/shop").join(run_id);
    let clean = |args: &[&str]| {
        let mut command = world.command(env!("CARGO_BIN_EXE_onerig"));
        let output = command.arg("clean").args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        stdout(&output)
    };

    let text = clean(&[]);
    assert!(
        text.contains(&format!("goes   {run_id}  the older goal\n")),
        "{text}"
    );
    assert!(text.starts_with("stays  "), "{text}");
    assert!(text.ends_with("`onerig clean --yes` removes what goes\n"));
    assert!(folder.is_dir());

    let text = clean(&["--yes"]);
    assert!(text.ends_with(&format!("; branch {old} stays\n")), "{text}");
    assert!(!folder.exists());
    assert_eq!(world.commits_on(&old), ["Task 1"]);
    assert!(!clean(&["--yes"]).contains("goes"));
}

#[cfg(unix)]
#[test]
fn a_command_lane_works_a_task_and_the_run_ends_done() {
    use std::os::unix::fs::PermissionsExt;

    let world = world(vec![plan(1), approve()]);
    let script = world.root.join("worker.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf 'x\\n' > command.txt\nprintf 'done\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    world.use_command_worker(&script);

    let output = world.run(&["run", "write it with a command lane"]);

    let text = stdout(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        last_line(&text).ends_with(" done      branch main"),
        "{text}"
    );
    assert_eq!(world.commits_on("main"), ["Task 1"]);
}

#[cfg(windows)]
#[test]
fn a_command_lane_works_a_task_and_the_run_ends_done() {
    let world = world(vec![plan(1), approve()]);
    let script = world.root.join("worker.cmd");
    std::fs::write(&script, "@echo off\r\necho x> command.txt\r\necho done\r\n").unwrap();
    world.use_command_worker(&script);

    let output = world.run(&["run", "write it with a command lane"]);

    let text = stdout(&output);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        last_line(&text).ends_with(" done      branch main"),
        "{text}"
    );
    assert_eq!(world.commits_on("main"), ["Task 1"]);
}

#[cfg(unix)]
#[test]
fn a_run_killed_during_a_worker_is_finished_by_resume() {
    let world = world(vec![plan(1), hang(), work("a.txt"), approve()]);
    let mut child = world.spawn(&["run", "goal"]);
    world.wait_for_file("half.txt");

    signal(&child, "KILL");
    child.wait().unwrap();
    let resumed = world.run(&["resume"]);

    let text = stdout(&resumed);
    assert_eq!(
        resumed.status.code(),
        Some(0),
        "{text}\n{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(world.commits_on("main"), ["Task 1"]);
}

/// A `PATH` that finds `script` first, as the program that keeps the computer
/// awake.
#[cfg(unix)]
fn path_with_awake_helper(world: &World, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;

    let bin = world.root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["caffeinate", "systemd-inhibit"] {
        let program = bin.join(name);
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
}

#[cfg(unix)]
#[test]
fn a_run_keeps_the_computer_awake_and_the_helper_ends_with_a_killed_onerig() {
    let world = world(vec![plan(1), hang()]);
    let pids = world.root.join("pids");
    let path = path_with_awake_helper(
        &world,
        &format!("echo $$ >> '{}'\nexec cat", pids.display()),
    );
    let mut child = world
        .onerig(&["run", "goal"])
        .env("PATH", path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    world.wait_for_file("half.txt");
    let started = std::fs::read_to_string(&pids).unwrap();
    let is_running = || {
        let mut ps = Command::new("ps");
        ps.args(["-p", started.trim()]);
        ps.output().unwrap().status.success()
    };
    assert_eq!(started.lines().count(), 1, "{started}");
    assert!(is_running());

    signal(&child, "KILL");
    child.wait().unwrap();

    let end = Instant::now() + Duration::from_secs(20);
    while is_running() {
        assert!(Instant::now() < end, "the helper outlived onerig");
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_says_when_the_computer_can_go_to_sleep() {
    let world = world(vec![]);
    let path = path_with_awake_helper(&world, "echo 'Access denied' >&2\nexit 1");
    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .args(["doctor", "--config"])
        .arg(world.root.join("config.toml"))
        .env("PATH", path)
        .output()
        .unwrap();

    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(
        text.ends_with(
            "\n\nthis computer can go to sleep while onerig works: systemd-inhibit: Access denied\n"
        ),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn sigterm_during_a_worker_pauses_the_run_as_interrupted() {
    let world = world(vec![plan(1), hang(), work("a.txt"), approve()]);
    let child = world.spawn(&["run", "goal"]);
    world.wait_for_file("half.txt");

    signal(&child, "TERM");
    let output = child.wait_with_output().unwrap();

    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(3), "{text}");
    assert!(
        text.contains(" paused    interrupted: stopped by the user or a signal"),
        "{text}"
    );
    assert!(text.contains("Afterwards: onerig resume "), "{text}");
}

#[test]
fn a_missing_configuration_prints_an_example_and_exits_2() {
    let world = world(vec![]);
    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .args(["run", "goal", "--config"])
        .arg(world.root.join("nowhere.toml"))
        .output()
        .unwrap();

    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2));
    assert!(error.contains("no configuration file at"), "{error}");
    assert!(error.contains("[lanes.plan]"), "{error}");
}

#[test]
fn resume_without_a_run_explains_and_exits_2() {
    let world = world(vec![]);

    let output = world.run(&["resume"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no run to resume"));
}

#[test]
fn doctor_reports_every_lane_without_running_anything() {
    let world = world(vec![]);
    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .args(["doctor", "--config"])
        .arg(world.root.join("config.toml"))
        .output()
        .unwrap();

    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    // A computer that cannot be kept awake gets a line of its own after these.
    assert_eq!(
        text.lines().take(3).collect::<Vec<_>>(),
        [
            "plan       fake   ok fake",
            "review     fake   ok fake",
            "w1         fake   ok fake"
        ]
    );
}

#[test]
fn continue_without_a_session_explains_and_exits_2() {
    let world = world(vec![]);
    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .args(["--continue", "--config"])
        .arg(world.root.join("config.toml"))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no session to continue"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn interactive_chat_without_a_terminal_exits_2() {
    let world = world(vec![]);
    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .args(["--config"])
        .arg(world.root.join("config.toml"))
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("requires a terminal"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_run_works_in_a_plain_directory_without_git() {
    let plan = json!({
        "lane": "plan",
        "outcome": {
            "type": "done",
            "text": "",
            "structured": {
                "tasks": [{
                    "id": "t1",
                    "title": "Write note",
                    "instructions": "Create note.txt",
                    "acceptance": ["note.txt exists"]
                }]
            }
        }
    });
    let work = json!({
        "lane": "w1",
        "writes": [["note.txt", "hello\n"]],
        "outcome": { "type": "done", "text": "ok", "structured": null }
    });
    let approve = json!({
        "lane": "review",
        "outcome": {
            "type": "done",
            "text": "",
            "structured": { "verdict": "approve", "summary": "Good." }
        }
    });
    let world = world(vec![plan, work, approve]);
    let plain_dir = world.root.join("plain-project");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let mut cmd = world.command(env!("CARGO_BIN_EXE_onerig"));
    cmd.current_dir(&plain_dir)
        .args(["run", "write note", "--plain", "--config"])
        .arg(world.root.join("config.toml"));
    let output = cmd.output().unwrap();

    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(plain_dir.join("note.txt")).unwrap(),
        "hello\n"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("done"));
}

#[test]
fn an_unapproved_project_configuration_stops_with_exit_2() {
    let world = world(vec![]);
    let local = world.repo.join(".onerig/config.toml");
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    let config = r#"
[roles]
planner = ["plan"]
reviewer = ["review"]
worker = ["deepseek"]

[lanes.plan]
harness = "claude"
model = "sonnet"

[lanes.review]
harness = "claude"
model = "sonnet"

[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"
"#;
    std::fs::write(&local, config).unwrap();

    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .arg("doctor")
        .output()
        .unwrap();

    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{error}");
    assert!(error.contains("has not been approved"), "{error}");
}

#[test]
fn undo_without_a_run_explains_and_exits_1() {
    let world = world(vec![]);
    let plain_dir = world.root.join("plain-project");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .current_dir(&plain_dir)
        .arg("undo")
        .output()
        .unwrap();

    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{error}");
    assert!(error.contains("no onerig run with a snapshot"), "{error}");
}

/// `onerig gateway <args>` hands its arguments to `onerig-gateway` on `PATH`
/// unchanged, even onerig's own `--config`, passes its exit code back, and
/// never hands it the Telegram token.
#[cfg(unix)]
#[test]
fn onerig_gateway_runs_the_companion_with_its_arguments_and_without_the_bot_token() {
    use std::os::unix::fs::PermissionsExt;

    let world = world(vec![]);
    let bin = world.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let seen = world.root.join("seen.txt");
    let program = bin.join("onerig-gateway");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" \"token=${{ONERIG_TELEGRAM_TOKEN-unset}}\" >> '{}'\nexit 4\n",
            seen.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    // The second order is the one onerig's own parser would get wrong.
    for args in [
        ["serve", "--config", "g.toml"],
        ["--config", "g.toml", "check"],
    ] {
        let output = world
            .command(env!("CARGO_BIN_EXE_onerig"))
            .arg("gateway")
            .args(args)
            .env("PATH", &path)
            .env("ONERIG_TELEGRAM_TOKEN", "123:secret")
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(4), "{args:?}");
    }
    assert_eq!(
        std::fs::read_to_string(&seen).unwrap(),
        "serve\n--config\ng.toml\ntoken=unset\n--config\ng.toml\ncheck\ntoken=unset\n"
    );
}

#[test]
fn onerig_gateway_without_the_companion_says_how_to_install_it() {
    let world = world(vec![]);
    let empty = world.root.join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();

    let output = world
        .command(env!("CARGO_BIN_EXE_onerig"))
        .args(["gateway", "status"])
        .env("PATH", &empty)
        .output()
        .unwrap();

    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(127));
    assert!(error.contains("cargo install onerig-gateway"), "{error}");
}
