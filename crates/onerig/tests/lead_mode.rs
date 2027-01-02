//! Lead mode end to end (step 46): the test is the scripted lead harness. It
//! starts the screen's host in this process with the fake runner, spawns the
//! real `onerig mcp` binary, and speaks MCP over its stdin/stdout.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use onerig_core::config::{self, Config};
use onerig_core::fake::FakeRunner;
use onerig_core::halt::Halt;
use onerig_core::lead::{Host, HostConfig};
use serde_json::{Value, json};

const READ_TIMEOUT: Duration = Duration::from_secs(60);

struct Harness {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: u64,
}

impl Harness {
    fn start(repo: &Path, session: &str) -> Harness {
        Harness::start_with(repo, session, &[])
    }

    fn start_with(repo: &Path, session: &str, extra: &[&str]) -> Harness {
        let mut child = Command::new(env!("CARGO_BIN_EXE_onerig"))
            .args(["mcp", "--session", session])
            .args(extra)
            .current_dir(repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn onerig mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let _ = tx.send(line);
            }
        });
        let mut harness = Harness {
            child,
            stdin,
            lines,
            next_id: 1,
        };
        let welcome = harness.call(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "lead-mode-test", "version": "1" } }),
        );
        assert_eq!(welcome["result"]["serverInfo"]["name"], "onerig");
        harness
            .stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .unwrap();
        harness.stdin.flush().unwrap();
        harness
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.stdin, "{request}").unwrap();
        self.stdin.flush().unwrap();
        let line = self
            .lines
            .recv_timeout(READ_TIMEOUT)
            .expect("onerig mcp answered before the deadline");
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["id"], id, "{value}");
        value
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let reply = self.call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
    }

    fn tool_error(&mut self, name: &str, arguments: Value) -> String {
        let reply = self.call(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Case {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    data: PathBuf,
    session_dir: PathBuf,
    config: Config,
    halt: Halt,
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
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

/// A repository with one commit, one fake script, and a lead-mode config.
fn case(steps: Vec<Value>, delegations: u32, max_attempts: u32) -> Case {
    // The lead link's socket goes under the data home, and a socket path must
    // fit in about 100 bytes: macOS's own temporary directory is too deep.
    #[cfg(unix)]
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(not(unix))]
    let tmp = tempfile::tempdir().unwrap();
    let root = onerig_core::worktree::canonical(tmp.path()).unwrap();
    let repo = root.join("repo");
    let data = root.join("data");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join("README"), "hello\n").unwrap();
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-q", "-m", "first"]);

    let script = root.join("script.json");
    std::fs::write(&script, json!({ "steps": steps }).to_string()).unwrap();
    let fake = |name: &str| {
        format!(
            "[lanes.{name}]\nharness = \"fake\"\nscript = '{}'\n\n",
            script.display()
        )
    };
    let text = format!(
        "[run]\nmode = \"lead\"\nmax_attempts = {max_attempts}\n\n\
         [lead]\ndelegations = {delegations}\n\n\
         [roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"w1\"]\n\n\
         {}{}{}",
        fake("plan"),
        fake("review"),
        fake("w1")
    );
    let config = config::parse(&text, true).unwrap();
    let session_dir = onerig_core::session::sessions_root(&repo).join("s1");
    std::fs::create_dir_all(&session_dir).unwrap();
    Case {
        _tmp: tmp,
        repo,
        data,
        session_dir,
        config,
        halt: Halt::new(),
    }
}

fn host(case: &Case) -> Host {
    let script = case.config.lanes["w1"].script.clone().unwrap();
    let halt = case.halt.clone();
    let make_runner = Box::new(move |_config: &Config| {
        FakeRunner::new(&script, halt.clone())
            .ok()
            .map(|runner| Box::new(runner) as Box<dyn onerig_core::runner::Runner + Send>)
    });
    Host::start(
        HostConfig {
            config: &case.config,
            session_dir: &case.session_dir,
            session_id: "s1",
            repo: &case.repo,
            data_home: &case.data,
            stop: &case.halt,
        },
        make_runner,
    )
    .unwrap()
}

fn approve() -> Value {
    json!({ "lane": "review", "outcome": { "type": "done", "text": "",
            "structured": { "verdict": "approve", "summary": "Good." } } })
}

fn work() -> Value {
    json!({ "lane": "w1", "writes": [["retry.txt", "retry\n"]],
            "outcome": { "type": "done", "text": "Added the retry.", "structured": null } })
}

#[test]
fn delegate_then_wait_commits_a_reviewed_task() {
    let case = case(vec![work(), approve()], 2, 5);
    let host = host(&case);
    let mut harness = Harness::start(&case.repo, "s1");

    let tools = harness.call("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "delegate",
            "wait",
            "ask_owner",
            "ask_project",
            "delegate_in",
            "list_projects",
            "status",
            "diff",
            "second_opinion",
            "search_history",
            "read_history"
        ]
    );

    let queued = harness.tool(
        "delegate",
        json!({ "title": "Add retry", "instructions": "Add a retry line.",
                "acceptance": ["retry.txt exists"] }),
    );
    assert_eq!(queued["task_id"], "t1");
    assert_eq!(queued["state"], "queued");

    let waited = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 30 }));
    assert_eq!(waited["timed_out"], false, "{waited}");
    let task = &waited["tasks"][0];
    assert_eq!(task["state"], "committed", "{task}");
    assert_eq!(task["review"]["verdict"], "approve");
    assert!(!task["summary"].as_str().unwrap().is_empty());

    let branch = task["branch"].as_str().unwrap().to_string();
    let commits = git(&case.repo, &["rev-list", "--count", &branch]);
    assert_eq!(commits, "2", "the task's commit is on its branch");
    let file = git(&case.repo, &["show", &format!("{branch}:retry.txt")]);
    assert_eq!(file, "retry");
    drop(host);
}

#[test]
fn two_tasks_land_one_after_the_other_on_the_owners_branch() {
    let second_work = json!({ "lane": "w1", "writes": [["after.txt", "after
"]],
        "outcome": { "type": "done", "text": "Second done.", "structured": null } });
    let case = case(vec![work(), approve(), second_work, approve()], 2, 5);
    let host = host(&case);
    let mut harness = Harness::start(&case.repo, "s1");
    harness.tool(
        "delegate",
        json!({ "title": "One", "instructions": "Add retry.", "acceptance": ["retry.txt"] }),
    );
    let first = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 30 }));
    harness.tool(
        "delegate",
        json!({ "title": "Two", "instructions": "Add after.", "acceptance": ["after.txt"] }),
    );
    let second = harness.tool("wait", json!({ "task_ids": ["t2"], "seconds": 30 }));
    assert_eq!(first["tasks"][0]["branch"], "main", "{first}");
    assert_eq!(second["tasks"][0]["branch"], "main", "{second}");
    let log = git(&case.repo, &["log", "--reverse", "--format=%s", "main"]);
    assert_eq!(log.lines().skip(1).collect::<Vec<_>>(), ["One", "Two"]);
    let branches = git(&case.repo, &["branch", "--format=%(refname:short)"]);
    assert_eq!(branches, "main", "no task made a branch");
    drop(host);
}

#[test]
fn a_task_works_on_the_branch_the_lead_names() {
    let case = case(vec![work(), approve()], 2, 5);
    let host = host(&case);
    let mut harness = Harness::start(&case.repo, "s1");

    harness.tool(
        "delegate",
        json!({ "title": "One", "instructions": "Add retry.", "acceptance": ["retry.txt"],
                "branch": "feat/retry" }),
    );

    let waited = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 30 }));
    assert_eq!(waited["tasks"][0]["branch"], "feat/retry", "{waited}");
    let file = git(&case.repo, &["show", "feat/retry:retry.txt"]);
    assert_eq!(file, "retry");
    assert_eq!(git(&case.repo, &["rev-list", "--count", "main"]), "1");
    drop(host);
}

#[test]
fn a_rejected_review_never_commits() {
    let revise = json!({ "lane": "review", "outcome": { "type": "done", "text": "",
        "structured": { "verdict": "revise", "summary": "No.",
                        "issues": [{ "file": "retry.txt", "note": "wrong" }] } } });
    let case = case(vec![work(), revise], 2, 1);
    let host = host(&case);
    let mut harness = Harness::start(&case.repo, "s1");
    harness.tool(
        "delegate",
        json!({ "title": "Add retry", "instructions": "Add a retry line.",
                "acceptance": ["retry.txt exists"] }),
    );
    let waited = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 30 }));
    let task = &waited["tasks"][0];
    assert_eq!(task["state"], "paused", "{task}");
    assert_eq!(task["paused"]["reason"], "attempts_exhausted", "{task}");
    assert_eq!(task["commit"], Value::Null);
    let branch = task["branch"].as_str().unwrap();
    let commits = git(&case.repo, &["rev-list", "--count", branch]);
    assert_eq!(commits, "1");
    drop(host);
}

#[test]
fn the_message_budget_sends_the_lead_to_ask_owner() {
    let case = case(vec![work(), approve()], 1, 5);
    let host = host(&case);
    let mut harness = Harness::start(&case.repo, "s1");
    harness.tool(
        "delegate",
        json!({ "title": "One", "instructions": "Do one.", "acceptance": ["done"] }),
    );
    let refused = harness.tool_error(
        "delegate",
        json!({ "title": "Two", "instructions": "Do two.", "acceptance": ["done"] }),
    );
    assert!(refused.contains("delegation limit reached"), "{refused}");
    assert!(refused.contains("ask_owner"), "{refused}");
    drop(host);
}

#[test]
fn a_wrong_token_is_refused() {
    let case = case(vec![work(), approve()], 2, 5);
    let host = host(&case);
    // Tamper with the token before the MCP server reads it.
    let path = case.session_dir.join("mcp.json");
    let mut endpoint: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    endpoint["token"] = json!("00".repeat(32));
    std::fs::write(&path, endpoint.to_string()).unwrap();

    let mut harness = Harness::start(&case.repo, "s1");
    let refused = harness.tool_error(
        "delegate",
        json!({ "title": "One", "instructions": "Do one.", "acceptance": ["done"] }),
    );
    assert!(refused.contains("unauthorized"), "{refused}");
    assert!(host.tools.tasks().is_empty(), "no task was started");
    drop(host);
}

/// Waits until `find` answers; the process under test works on its own time.
fn until<T>(what: &str, mut find: impl FnMut() -> Option<T>) -> T {
    let end = std::time::Instant::now() + READ_TIMEOUT;
    loop {
        if let Some(found) = find() {
            return found;
        }
        assert!(std::time::Instant::now() < end, "{what} never came");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A program that writes its arguments to `<name>.ran`, waits for the file
/// `<name>.go`, and exits with `code`. Without the file it gives up after about
/// a minute, so a failed test leaves nothing running.
fn stand_in(root: &Path, name: &str, code: u8) -> PathBuf {
    let ran = root.join(format!("{name}.ran"));
    let go = root.join(format!("{name}.go"));
    let (ran, go) = (ran.display(), go.display());
    #[cfg(windows)]
    let (file, text) = (
        format!("{name}.cmd"),
        format!(
            "@echo off\r\necho %* > \"{ran}\"\r\nset n=0\r\n:wait\r\n\
             if exist \"{go}\" exit /b {code}\r\nset /a n+=1\r\n\
             if %n% geq 2000 exit /b 9\r\nping -n 1 127.0.0.1 > nul\r\ngoto wait\r\n"
        ),
    );
    #[cfg(not(windows))]
    let (file, text) = (
        format!("{name}.sh"),
        format!(
            "#!/bin/sh\necho \"$@\" > '{ran}'\ni=0\nwhile [ $i -lt 1200 ]; do\n\
             [ -e '{go}' ] && exit {code}\nsleep 0.05\ni=$((i+1))\ndone\nexit 9\n"
        ),
    );
    let path = root.join(file);
    std::fs::write(&path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

#[test]
fn onerig_lead_waits_for_the_tasks_its_harness_left_and_keeps_their_record() {
    let mut worked = work();
    worked["usage"] = json!({ "input": 7, "output": 8, "cache_read": 0, "cache_write": 0 });
    let case = case(vec![worked, approve()], 1, 5);
    let root = case.repo.parent().unwrap().to_path_buf();
    let config_path = root.join("config.toml");
    let script = case.config.lanes["w1"].script.clone().unwrap();
    let fake = |name: &str| {
        format!(
            "[lanes.{name}]\nharness = \"fake\"\nscript = '{}'\n\n",
            script.display()
        )
    };
    std::fs::write(
        &config_path,
        format!(
            "[run]\ncheck = '\"{}\"'\n\n\
             [roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"w1\"]\n\
             lead = [\"lead\"]\n\n{}{}{}\
             [lanes.lead]\nharness = \"claude\"\nmodel = \"m\"\nbin = '{}'\n",
            // The task cannot end before the test says so.
            stand_in(&root, "check", 0).display(),
            fake("plan"),
            fake("review"),
            fake("w1"),
            stand_in(&root, "lead", 3).display()
        ),
    )
    .unwrap();
    // `case` made an empty session folder for the tests that start the host.
    std::fs::remove_dir(&case.session_dir).unwrap();
    let mut onerig = Command::new(env!("CARGO_BIN_EXE_onerig"))
        .arg("--config")
        .arg(&config_path)
        .arg("lead")
        .current_dir(&case.repo)
        .env("ONERIG_TEST", "1")
        .env("HOME", &root)
        .env("XDG_DATA_HOME", &case.data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let passed = until("the harness", || {
        std::fs::read_to_string(root.join("lead.ran"))
            .ok()
            .filter(|text| text.contains("--mcp-config"))
    });
    assert!(passed.contains("--model m"), "{passed}");
    let sessions = case.session_dir.parent().unwrap();
    let session = std::fs::read_dir(sessions)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .next()
        .unwrap();
    let id = session.file_name().unwrap().to_str().unwrap().to_string();
    let mut harness = Harness::start_with(&case.repo, &id, &["--native"]);
    let tools = harness.call("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, ["delegate", "wait"]);
    let queued = harness.tool(
        "delegate",
        json!({ "title": "Add retry", "instructions": "Add a retry line.",
                "acceptance": ["retry.txt exists"] }),
    );
    assert_eq!(queued["state"], "queued");

    std::fs::write(root.join("lead.go"), "").unwrap();
    let mut lines = BufReader::new(onerig.stdout.take().unwrap()).lines();
    let waiting = lines.next().unwrap().unwrap();
    assert!(waiting.starts_with("waiting for t1;"), "{waiting}");
    std::fs::write(root.join("check.go"), "").unwrap();
    let ended = lines.next().unwrap().unwrap();
    let status = onerig.wait().unwrap();

    assert_eq!(status.code(), Some(3));
    assert!(ended.contains("task T1 committed"), "{ended}");
    let log = git(&case.repo, &["log", "--reverse", "--format=%s", "main"]);
    assert_eq!(log.lines().skip(1).collect::<Vec<_>>(), ["Add retry"]);
    let transcript = std::fs::read_to_string(session.join("transcript.jsonl")).unwrap();
    let run = "\"from_owner\":false,\"lead\":true";
    assert!(transcript.contains(run), "{transcript}");
    assert!(transcript.contains("task T1 committed"), "{transcript}");
    let usage = std::fs::read_to_string(session.join("usage.json")).unwrap();
    assert!(usage.contains("\"output\": 8"), "{usage}");
}

#[test]
fn without_a_screen_onerig_mcp_says_so_and_exits() {
    let case = case(vec![work(), approve()], 2, 5);
    let out = Command::new(env!("CARGO_BIN_EXE_onerig"))
        .args(["mcp", "--session", "s1"])
        .current_dir(&case.repo)
        .stdin(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("not running"), "{err}");
}

#[test]
fn status_and_second_opinion_run_over_mcp() {
    let opinion_reply = json!({
        "lane": "review",
        "outcome": { "type": "done", "text": "Use a smaller helper.", "structured": null }
    });
    let case = case(vec![work(), approve(), opinion_reply], 2, 5);
    let host = host(&case);
    host.tools.set_active_lead_lane(Some("plan".into()));
    let mut harness = Harness::start(&case.repo, "s1");

    harness.tool(
        "delegate",
        json!({ "title": "Add retry", "instructions": "Add a retry line.",
                "acceptance": ["retry.txt exists"] }),
    );
    let waited = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 30 }));
    assert_eq!(waited["tasks"][0]["state"], "committed");

    let status = harness.tool("status", json!({}));
    assert_eq!(status["mode"], "lead", "{status}");
    assert_eq!(status["delegations_left"], 1, "{status}");
    let task = &status["tasks"][0];
    assert_eq!(task["id"], "t1", "{task}");
    assert!(task.get("summary").is_none(), "{task}");
    assert!(task.get("diffstat").is_none(), "{task}");
    assert!(
        status["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|lane| lane["name"] == "review" && lane["status"] == "ready"),
        "{status}"
    );

    let refused = harness.tool_error(
        "second_opinion",
        json!({ "question": "Any flaw?", "lane": "plan" }),
    );
    assert!(refused.contains("same vendor"), "{refused}");

    let opinion = harness.tool(
        "second_opinion",
        json!({
            "question": "Is the retry clean?",
            "task_id": "t1",
            "stance": "against"
        }),
    );
    assert_eq!(opinion["lane"], "review", "{opinion}");
    assert_eq!(opinion["answer"], "Use a smaller helper.", "{opinion}");
    drop(host);
}

#[test]
fn diff_reads_committed_task_over_mcp() {
    let revise = json!({ "lane": "review", "outcome": { "type": "done", "text": "",
        "structured": { "verdict": "revise", "summary": "No.",
                        "issues": [{ "file": "other.txt", "note": "wrong" }] } } });
    let second_work = json!({ "lane": "w1", "writes": [["other.txt", "other\n"]],
        "outcome": { "type": "done", "text": "Added other.", "structured": null } });
    let case = case(vec![work(), approve(), second_work, revise], 2, 1);
    let host = host(&case);
    let mut harness = Harness::start(&case.repo, "s1");

    harness.tool(
        "delegate",
        json!({ "title": "Add retry", "instructions": "Add a retry line.",
                "acceptance": ["retry.txt exists"] }),
    );
    let waited = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 30 }));
    assert_eq!(waited["tasks"][0]["state"], "committed", "{waited}");

    let full = harness.tool("diff", json!({ "task_id": "t1" }));
    assert_eq!(full["task_id"], "t1", "{full}");
    assert_eq!(full["state"], "committed", "{full}");
    assert!(
        full["commit"].as_str().is_some_and(|c| !c.is_empty()),
        "{full}"
    );
    assert!(
        full["diffstat"].as_str().unwrap().contains("retry.txt"),
        "{full}"
    );
    assert!(full["diff"].as_str().unwrap().contains("+retry"), "{full}");
    assert_eq!(full["truncated"], false, "{full}");
    assert!(full.get("path").is_none(), "{full}");
    assert!(full.get("hint").is_none(), "{full}");

    let one = harness.tool("diff", json!({ "task_id": "t1", "path": "retry.txt" }));
    assert_eq!(one["path"], "retry.txt", "{one}");
    assert!(one["diff"].as_str().unwrap().contains("+retry"), "{one}");
    assert!(one.get("hint").is_none(), "{one}");

    let untouched = harness.tool_error("diff", json!({ "task_id": "t1", "path": "README" }));
    assert!(untouched.contains("did not touch README"), "{untouched}");

    harness.tool(
        "delegate",
        json!({ "title": "Add other", "instructions": "Add another file.",
                "acceptance": ["other.txt exists"] }),
    );
    let waited = harness.tool("wait", json!({ "task_ids": ["t2"], "seconds": 30 }));
    assert_eq!(waited["tasks"][0]["state"], "paused", "{waited}");
    let paused = harness.tool_error("diff", json!({ "task_id": "t2" }));
    assert!(
        paused.contains("has no commit yet") && paused.contains("paused"),
        "{paused}"
    );
    drop(host);
}

#[test]
fn lead_tools_refuse_bad_input_and_report_clamped_seconds_over_mcp() {
    let case = case(vec![work(), approve()], 2, 5);
    let host = host(&case);
    let mut harness = Harness::start_with(&case.repo, "s1", &["--wait-max", "45"]);

    let status_error = harness.tool_error("status", json!({ "bogus": 1 }));
    assert!(status_error.contains("unknown field"), "{status_error}");
    assert!(status_error.contains("bogus"), "{status_error}");

    let diff_error = harness.tool_error("diff", json!({ "task_id": "t1", "bogus": 1 }));
    assert!(diff_error.contains("unknown field"), "{diff_error}");
    assert!(diff_error.contains("bogus"), "{diff_error}");

    let seconds_error = harness.tool_error("wait", json!({ "task_ids": ["t1"], "seconds": "30" }));
    assert!(
        seconds_error.contains("non-negative integer"),
        "{seconds_error}"
    );

    harness.tool(
        "delegate",
        json!({ "title": "Add retry", "instructions": "Add a retry line.",
                "acceptance": ["retry.txt exists"] }),
    );
    let waited = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 30 }));
    assert_eq!(waited["tasks"][0]["state"], "committed", "{waited}");
    assert!(waited.get("clamped").is_none(), "{waited}");

    let clamped = harness.tool("wait", json!({ "task_ids": ["t1"], "seconds": 300 }));
    assert_eq!(
        clamped["clamped"],
        json!([{ "field": "seconds", "requested": 300, "applied": 45, "unit": "seconds" }]),
        "{clamped}"
    );
    drop(host);
}

#[test]
fn history_tools_search_and_read_over_mcp() {
    let case = case(vec![work(), approve()], 2, 5);
    let host = host(&case);

    let session = onerig_core::session::sessions_root(&case.repo).join("hist1");
    std::fs::create_dir_all(&session).unwrap();
    let transcript = [
        json!({ "ts": 1, "kind": "owner", "text": "the needle is here" }),
        json!({ "ts": 2, "kind": "planner", "text": "found it" }),
        json!({ "ts": 3, "kind": "system", "text": "another record" }),
    ];
    let body: String = transcript.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(session.join("transcript.jsonl"), body).unwrap();
    std::fs::write(session.join("title.txt"), "Needle session\n").unwrap();

    let run = onerig_core::store::runs_root(&case.repo).join("run1");
    std::fs::create_dir_all(&run).unwrap();
    let log = [
        json!({ "ts": 4, "kind": "state", "data": {
            "type": "run", "run_id": "run1", "goal": "Run title", "branch": "main"
        } }),
        json!({ "ts": 5, "kind": "state", "data": {
            "type": "failed", "message": "needle in run"
        } }),
    ];
    let body: String = log.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(run.join("log.jsonl"), body).unwrap();

    let mut harness = Harness::start(&case.repo, "s1");

    let search = harness.tool("search_history", json!({ "query": "needle" }));
    assert_eq!(search["total_matches"], 2, "{search}");
    assert_eq!(
        search["hint"], "use read_history(kind, id, start, end) to inspect records around a hit",
        "{search}"
    );
    assert!(search.get("clamped").is_none(), "{search}");
    let hits = search["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2, "{search}");
    let session_hit = hits.iter().find(|hit| hit["kind"] == "session").unwrap();
    assert_eq!(session_hit["id"], "hist1", "{search}");
    assert_eq!(session_hit["seq"], 1, "{search}");
    assert_eq!(
        session_hit["oneline"], "session hist1#1 [owner] the needle is here",
        "{search}"
    );
    let run_hit = hits.iter().find(|hit| hit["kind"] == "run").unwrap();
    assert_eq!(run_hit["id"], "run1", "{search}");

    let read = harness.tool(
        "read_history",
        json!({ "kind": "session", "id": "hist1", "start": 1, "end": 2 }),
    );
    assert_eq!(read["title"], "Needle session", "{read}");
    assert_eq!(read["start"], 1, "{read}");
    assert_eq!(read["end"], 2, "{read}");
    assert_eq!(read["total_records"], 3, "{read}");
    assert_eq!(read["records"].as_array().unwrap().len(), 2, "{read}");
    assert_eq!(read["records"][0]["text"], "the needle is here", "{read}");
    assert_eq!(read["records"][0]["label"], "owner", "{read}");
    assert_eq!(read["has_more"], true, "{read}");
    assert!(read.get("clamped").is_none(), "{read}");

    let run_read = harness.tool("read_history", json!({ "kind": "run", "id": "run1" }));
    assert_eq!(run_read["title"], "Run title", "{run_read}");
    assert_eq!(
        run_read["records"][1]["text"], "failed: needle in run",
        "{run_read}"
    );

    let search_error =
        harness.tool_error("search_history", json!({ "query": "needle", "bogus": 1 }));
    assert!(search_error.contains("unknown field"), "{search_error}");
    assert!(search_error.contains("bogus"), "{search_error}");
    let read_error = harness.tool_error(
        "read_history",
        json!({ "kind": "session", "id": "hist1", "bogus": 1 }),
    );
    assert!(read_error.contains("unknown field"), "{read_error}");
    assert!(read_error.contains("bogus"), "{read_error}");

    let clamped_search = harness.tool("search_history", json!({ "query": "needle", "limit": 500 }));
    assert_eq!(
        clamped_search["clamped"],
        json!([{ "field": "limit", "requested": 500, "applied": 100, "unit": "hits" }]),
        "{clamped_search}"
    );

    let clamped_read = harness.tool(
        "read_history",
        json!({
            "kind": "session",
            "id": "hist1",
            "start": 0,
            "end": 500,
            "max_bytes": 10,
        }),
    );
    assert_eq!(
        clamped_read["clamped"],
        json!([
            { "field": "start", "requested": 0, "applied": 1, "unit": "records" },
            { "field": "end", "requested": 500, "applied": 100, "unit": "records" },
            { "field": "max_bytes", "requested": 10, "applied": 256, "unit": "bytes" },
        ]),
        "{clamped_read}"
    );
    drop(host);
}
