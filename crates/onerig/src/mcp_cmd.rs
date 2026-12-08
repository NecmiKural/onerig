//! `onerig mcp --session <id>`: MCP over stdio for the lead's harness, with
//! every tool call forwarded to the running chat screen over the local link
//! (design sections 6 and 7).

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use onerig_core::lead::{Client, MAX_WAIT_SECONDS, Reply};
use onerig_core::mcp::{self, ToolBackend};
use onerig_core::session::sessions_root;
use serde_json::Value;

/// The session directory `--session` names: an absolute path, or an id inside
/// the current repository's session folder.
fn session_dir(session: &str) -> Result<PathBuf, String> {
    let path = Path::new(session);
    if path.is_absolute() {
        return if path.is_dir() {
            Ok(path.to_path_buf())
        } else {
            Err(format!("there is no session directory at {session}"))
        };
    }
    if session.is_empty() || session.contains(['/', '\\']) || session == ".." || session == "." {
        return Err(format!("{session} is not a session id"));
    }
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    let dir = sessions_root(&cwd).join(session);
    if !dir.is_dir() {
        return Err(format!("there is no session {session} in this repository"));
    }
    Ok(dir)
}

struct Link {
    client: Client,
}

impl ToolBackend for Link {
    fn call(&self, name: &str, args: &Value) -> Result<Value, String> {
        let seconds = args
            .get("seconds")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .min(900);
        match self
            .client
            .call(name, args, Duration::from_secs(seconds + 20))
        {
            Ok(Reply::Ok(value)) => Ok(value),
            Ok(Reply::Error(error)) => Err(error),
            Err(error) => Err(format!("the chat screen is gone: {error}")),
        }
    }
}

/// Runs the stdio server. Nothing but JSON-RPC goes to stdout.
pub fn command(session: &str) -> ExitCode {
    let dir = match session_dir(session) {
        Ok(dir) => dir,
        Err(message) => {
            eprintln!("onerig mcp: {message}");
            return ExitCode::from(2);
        }
    };
    let client = match Client::connect(&dir) {
        Ok(client) => client,
        Err(error) => {
            eprintln!("onerig mcp: the chat screen for session {session} is not running ({error})");
            return ExitCode::from(2);
        }
    };
    let tools = mcp::tools(MAX_WAIT_SECONDS, 900);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    match mcp::serve_stdio(stdin.lock(), stdout.lock(), &Link { client }, &tools) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("onerig mcp: {error}");
            ExitCode::from(2)
        }
    }
}
