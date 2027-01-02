//! `onerig mcp --session <id>`: MCP over stdio for the lead's harness, with
//! every tool call forwarded to the running chat screen over the local link
//! (design sections 6 and 7).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use onerig_core::lead::{Client, MAX_WAIT_SECONDS, Reply};
use onerig_core::mcp::{self, Clamp, Tool, ToolBackend};
use onerig_core::session::sessions_root;
use onerig_core::worktree::Git;
use serde_json::Value;

/// The session directory `--session` names: an absolute path, or an id inside
/// the current repository's session folder.
fn session_dir(session: &str) -> Result<PathBuf, String> {
    let path = Path::new(session);
    if path.is_absolute() {
        return absolute_session(path, session);
    }
    if !is_session_id(session) {
        return Err(format!("{session} is not a session id"));
    }
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    session_in(&cwd, session)
}

fn absolute_session(path: &Path, session: &str) -> Result<PathBuf, String> {
    if path.is_dir() {
        Ok(path.to_path_buf())
    } else {
        Err(format!("there is no session directory at {session}"))
    }
}

/// A session id is one path component, not an empty name and not a
/// navigation step.
fn is_session_id(session: &str) -> bool {
    !session.is_empty() && session != "." && session != ".." && !session.contains(['/', '\\'])
}

/// The session's folder below a repository's sessions root. A chat started in
/// a linked worktree keeps its sessions in the main checkout.
fn session_in(cwd: &Path, session: &str) -> Result<PathBuf, String> {
    let here = sessions_root(cwd).join(session);
    if here.is_dir() {
        return Ok(here);
    }
    Git::new()
        .main_checkout(cwd)
        .map(|main| sessions_root(&main).join(session))
        .ok()
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| format!("there is no session {session} in this repository"))
}

struct Link {
    client: Client,
    /// The wait maximum the harness allows this lead (design 8.2).
    wait_max: u64,
}

impl ToolBackend for Link {
    fn call(&self, name: &str, args: &Value) -> Result<Value, String> {
        let (args, clamp) = capped_args(name, args, self.wait_max);
        match self.client.call(name, &args, call_timeout(name, &args)) {
            Ok(Reply::Ok(mut value)) => {
                mcp::attach_clamp(&mut value, clamp);
                Ok(value)
            }
            Ok(Reply::Error(error)) => Err(error),
            Err(error) => Err(format!("the chat screen is gone: {error}")),
        }
    }
}

/// The link call timeout: `second_opinion` may run a reviewer CLI turn, so it
/// gets at least five minutes; `delegate_in` waits for a remote project's run
/// and defaults to 900 s (clamped to 1..=3600 s).
fn call_timeout(name: &str, args: &Value) -> Duration {
    let wait = match name {
        "second_opinion" => wait_seconds(args).max(300),
        "delegate_in" => args
            .get("seconds")
            .and_then(Value::as_u64)
            .unwrap_or(900)
            .clamp(1, 3600),
        _ => wait_seconds(args),
    };
    Duration::from_secs(wait + 20)
}

/// The arguments the screen sees: a `wait` asks for no more than the
/// harness's own maximum, with 30 s when it asked for no time; every other
/// tool gets its arguments unchanged. Also reports an explicit clamp.
fn capped_args(name: &str, args: &Value, wait_max: u64) -> (Value, Option<Clamp>) {
    if name != "wait" || !args.is_object() {
        return (args.clone(), None);
    }
    let mut capped = args.clone();
    let clamp = match args.get("seconds") {
        None | Some(Value::Null) => {
            capped["seconds"] = Value::from(30_u64.min(wait_max));
            None
        }
        Some(value) => {
            let Some(asked) = value.as_u64() else {
                return (args.clone(), None);
            };
            let applied = asked.clamp(1, wait_max);
            capped["seconds"] = Value::from(applied);
            (asked != applied).then(|| Clamp::seconds(asked, applied))
        }
    };
    (capped, clamp)
}

/// The wait a tool asked for, bounded by the link's own limit.
fn wait_seconds(args: &Value) -> u64 {
    args.get("seconds")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .min(900)
}

/// The `--wait-max` a harness may ask for: at least a second, at most the
/// screen's own limit.
fn wait_limit(asked: u64) -> u64 {
    asked.clamp(1, MAX_WAIT_SECONDS)
}

/// The tools one harness is told about. In its own screen (`onerig lead`) the
/// owner is there to be asked, and no chat screen shows a question.
fn listed(wait_max: u64, native: bool) -> Vec<Tool> {
    let mut tools = mcp::tools(wait_max, 900);
    if native {
        tools.retain(|tool| matches!(tool.name, "delegate" | "wait"));
    }
    tools
}

/// Runs the stdio server. Nothing but JSON-RPC goes to stdout.
pub fn command(session: &str, wait_max: u64, native: bool) -> ExitCode {
    let wait_max = wait_limit(wait_max);
    match connect(session) {
        Ok(client) => {
            let tools = listed(wait_max, native);
            serve(
                &client,
                &tools,
                wait_max,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            )
        }
        Err(message) => {
            eprintln!("onerig mcp: {message}");
            ExitCode::from(2)
        }
    }
}

/// The session directory and the link's client, or the sentence to print.
fn connect(session: &str) -> Result<Client, String> {
    let dir = session_dir(session)?;
    Client::connect(&dir)
        .map_err(|error| format!("the chat screen for session {session} is not running ({error})"))
}

/// Serves the MCP protocol on one reader and writer, so a test can drive it
/// without the process's own stdin and stdout.
fn serve(
    client: &Client,
    tools: &[Tool],
    wait_max: u64,
    reader: impl BufRead,
    writer: impl Write,
) -> ExitCode {
    let link = Link {
        client: client.clone(),
        wait_max,
    };
    match mcp::serve_stdio(reader, writer, &link, tools) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("onerig mcp: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::lead::Listener;
    use serde_json::json;
    use std::io::Cursor;
    use std::thread;

    /// The link's socket goes under the data home, and a socket path must fit
    /// in about 100 bytes: macOS's own temporary directory is too deep.
    fn short_tempdir() -> tempfile::TempDir {
        if cfg!(unix) {
            tempfile::tempdir_in("/tmp")
        } else {
            tempfile::tempdir()
        }
        .unwrap()
    }

    fn bound(dir: &Path) -> Listener {
        let data_home = dir.join("data-home");
        Listener::bind(dir, &data_home, "s1", std::process::id()).unwrap()
    }

    /// Binds a link, connects a client, and answers one call with `reply`.
    fn call_once(dir: &Path, reply: Result<Value, String>, args: Value) -> Result<Value, String> {
        call_tool(dir, "status", MAX_WAIT_SECONDS, reply, args)
    }

    fn call_tool(
        dir: &Path,
        name: &str,
        wait_max: u64,
        reply: Result<Value, String>,
        args: Value,
    ) -> Result<Value, String> {
        let listener = bound(dir);
        let token = listener.endpoint().token.clone();
        let client = Client::connect(dir).unwrap();
        let handle = thread::spawn(move || {
            let mut conn = listener.accept().unwrap();
            let request = conn.read_request().unwrap();
            assert_eq!(request.token, token);
            match &reply {
                Ok(value) => conn.reply(value).unwrap(),
                Err(error) => conn.reply_error(error).unwrap(),
            }
            listener.close();
        });
        let result = Link { client, wait_max }.call(name, &args);
        handle.join().unwrap();
        result
    }

    #[test]
    fn session_ids_and_absolute_paths_resolve_or_explain() {
        let dir = short_tempdir();
        let absolute = dir.path().to_str().unwrap();
        assert_eq!(session_dir(absolute).unwrap(), dir.path());

        let missing = dir.path().join("missing");
        let error = session_dir(missing.to_str().unwrap()).unwrap_err();
        assert!(error.contains("there is no session directory"), "{error}");

        for bad in ["", ".", "..", "a/b", "a\\b"] {
            let error = session_dir(bad).unwrap_err();
            assert!(error.contains("is not a session id"), "{bad}: {error}");
        }

        assert!(is_session_id("20261208-0000-1234"));
    }

    #[test]
    fn a_session_lives_below_the_repositorys_sessions_root() {
        let dir = short_tempdir();
        let session = sessions_root(dir.path()).join("s1");
        std::fs::create_dir_all(&session).unwrap();

        assert_eq!(session_in(dir.path(), "s1").unwrap(), session);

        let error = session_in(dir.path(), "s2").unwrap_err();
        assert!(error.contains("there is no session s2"), "{error}");
    }

    #[test]
    fn a_session_is_found_from_a_linked_worktree() {
        let dir = short_tempdir();
        let root = onerig_core::worktree::canonical(dir.path()).unwrap();
        let main = root.join("shop");
        std::fs::create_dir(&main).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&main)
                .args(["-c", "user.name=Test", "-c", "user.email=t@example.invalid"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&["worktree", "add", "-q", "-b", "topic", "../linked"]);
        let session = sessions_root(&main).join("s1");
        std::fs::create_dir_all(&session).unwrap();

        assert_eq!(session_in(&root.join("linked"), "s1").unwrap(), session);
    }

    #[test]
    fn command_reports_a_bad_session_and_a_missing_link() {
        assert_eq!(command("", MAX_WAIT_SECONDS, false), ExitCode::from(2));

        let dir = short_tempdir();
        let absolute = dir.path().to_str().unwrap();
        // The folder exists, but no screen has written an endpoint into it.
        assert_eq!(
            command(absolute, MAX_WAIT_SECONDS, false),
            ExitCode::from(2)
        );
    }

    #[test]
    fn serve_runs_the_stdio_loop_and_reports_a_write_error() {
        let dir = short_tempdir();
        let listener = bound(dir.path());
        let client = Client::connect(dir.path()).unwrap();
        assert!(connect(dir.path().to_str().unwrap()).is_ok());
        listener.close();
        let tools = mcp::tools(MAX_WAIT_SECONDS, 900);

        let mut output = Vec::new();
        let code = serve(
            &client,
            &tools,
            MAX_WAIT_SECONDS,
            Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"),
            &mut output,
        );
        assert_eq!(code, ExitCode::SUCCESS);
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("\"id\":1"), "{text}");

        struct Failing;
        impl Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("no output"))
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("no output"))
            }
        }
        let code = serve(
            &client,
            &tools,
            MAX_WAIT_SECONDS,
            Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"),
            Failing,
        );
        assert_eq!(code, ExitCode::from(2));
    }

    #[test]
    fn a_native_lead_is_told_of_delegate_and_wait_only() {
        let names = |native| -> Vec<&str> {
            let tools = listed(MAX_WAIT_SECONDS, native);
            tools.iter().map(|tool| tool.name).collect()
        };

        assert_eq!(names(true), ["delegate", "wait"]);
        assert_eq!(names(false).len(), 11);
        assert_eq!(
            call_timeout("second_opinion", &json!({"question": "hi"})),
            Duration::from_secs(320)
        );
        assert_eq!(
            call_timeout("delegate_in", &json!({"project": "p"})),
            Duration::from_secs(920)
        );
        assert_eq!(
            call_timeout("delegate_in", &json!({"project": "p", "seconds": 0})),
            Duration::from_secs(21)
        );
        assert_eq!(call_timeout("status", &json!({})), Duration::from_secs(50));
        assert_eq!(
            call_timeout("diff", &json!({"task_id": "t1"})),
            Duration::from_secs(50)
        );
    }

    #[test]
    fn the_wait_limit_stays_between_one_second_and_the_screens_limit() {
        assert_eq!(wait_limit(0), 1);
        assert_eq!(wait_limit(45), 45);
        assert_eq!(wait_limit(MAX_WAIT_SECONDS + 1), MAX_WAIT_SECONDS);
    }

    #[test]
    fn capped_args_bounds_only_the_wait_seconds() {
        assert_eq!(
            capped_args("wait", &json!({"task_ids": ["t1"], "seconds": 300}), 45),
            (
                json!({"task_ids": ["t1"], "seconds": 45}),
                Some(Clamp::seconds(300, 45))
            )
        );
        assert_eq!(
            capped_args("wait", &json!({"task_ids": ["t1"], "seconds": 10}), 45),
            (json!({"task_ids": ["t1"], "seconds": 10}), None)
        );
        assert_eq!(
            capped_args("wait", &json!({"task_ids": ["t1"]}), 45),
            (json!({"task_ids": ["t1"], "seconds": 30}), None)
        );
        assert_eq!(
            capped_args("wait", &json!({"task_ids": ["t1"]}), 10),
            (json!({"task_ids": ["t1"], "seconds": 10}), None)
        );
        let ask = json!({"question": "Which one?", "seconds": 300});
        assert_eq!(capped_args("ask_owner", &ask, 45), (ask.clone(), None));
    }

    #[test]
    fn capped_args_passes_invalid_seconds_through_untouched() {
        for bad in [json!("30"), json!(-1), json!(1.5), json!(true)] {
            let args = json!({"task_ids": ["t1"], "seconds": bad});
            assert_eq!(
                capped_args("wait", &args, 45),
                (args.clone(), None),
                "{bad}"
            );
        }
    }

    #[test]
    fn capped_args_clamps_zero_to_one_and_defaults_missing_or_null() {
        assert_eq!(
            capped_args("wait", &json!({"task_ids": ["t1"], "seconds": 0}), 45),
            (
                json!({"task_ids": ["t1"], "seconds": 1}),
                Some(Clamp::seconds(0, 1))
            )
        );
        assert_eq!(
            capped_args("wait", &json!({"task_ids": ["t1"], "seconds": null}), 45),
            (json!({"task_ids": ["t1"], "seconds": 30}), None)
        );
        assert_eq!(
            capped_args("wait", &json!({"task_ids": ["t1"], "seconds": null}), 10),
            (json!({"task_ids": ["t1"], "seconds": 10}), None)
        );
    }

    #[test]
    fn a_link_call_returns_the_reply_or_the_error_word() {
        let dir = short_tempdir();
        assert_eq!(
            call_once(dir.path(), Ok(json!({"tasks": []})), json!({"seconds": 1})),
            Ok(json!({"tasks": []}))
        );
        assert_eq!(
            call_once(dir.path(), Err("refused".into()), json!({})),
            Err("refused".into())
        );
    }

    #[test]
    fn a_link_call_reports_the_wait_seconds_it_clamped() {
        let dir = short_tempdir();
        let reply = json!({"tasks": []});
        let clamped = call_tool(
            dir.path(),
            "wait",
            45,
            Ok(reply.clone()),
            json!({"task_ids": ["t1"], "seconds": 300}),
        )
        .unwrap();
        assert_eq!(
            clamped["clamped"],
            json!([{
                "field": "seconds",
                "requested": 300,
                "applied": 45,
                "unit": "seconds"
            }]),
            "{clamped}"
        );

        let normal = call_tool(
            dir.path(),
            "wait",
            45,
            Ok(reply),
            json!({"task_ids": ["t1"], "seconds": 30}),
        )
        .unwrap();
        assert!(normal.get("clamped").is_none(), "{normal}");
    }

    #[test]
    fn a_link_call_on_a_dead_endpoint_says_the_screen_is_gone() {
        let dir = short_tempdir();
        let listener = bound(dir.path());
        let client = Client::connect(dir.path()).unwrap();
        // Dropping the listener leaves the endpoint file behind, so the client
        // still parses it and fails only when it connects.
        drop(listener);

        let error = link_call(&client, json!({"seconds": 1})).unwrap_err();
        assert!(error.contains("the chat screen is gone"), "{error}");
    }

    fn link_call(client: &Client, args: Value) -> Result<Value, String> {
        Link {
            client: client.clone(),
            wait_max: MAX_WAIT_SECONDS,
        }
        .call("status", &args)
    }
}
