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
        let mut child = Command::new(env!("CARGO_BIN_EXE_onerig"))
            .args(["mcp", "--session", session])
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
            "list_projects"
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
