//! Model Context Protocol (MCP) over stdio: newline-delimited JSON-RPC 2.0,
//! the lead's tools and a dispatcher that is a pure function of the
//! request so it can be tested without a process.
//!
//! The protocol surface is the one in `docs/designs/lead/design_draft.md`
//! sections 6.2 and 8. No MCP crate is used: the servers that exist bring
//! an async runtime, and this workspace has none.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

/// Protocol versions this server understands.
const KNOWN_PROTOCOL_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];

/// Version answered when the client names an unknown one.
const DEFAULT_PROTOCOL_VERSION: &str = "2025-06-18";

/// Longest line accepted on stdin. A longer line is a framing error.
const MAX_LINE_BYTES: usize = 256 * 1024;

/// JSON-RPC error codes used by this module.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

const DELEGATE_DESCRIPTION: &str = "Give one task to a worker in this repository. \
Returns a task id at once; the task is queued behind any running one. \
Every diff is reviewed by another model before onerig commits it.";

const WAIT_DESCRIPTION: &str = "Wait until every named task is committed, failed, paused or \
stopped, or the time is up. Returns each task's state, the worker's summary, git diff --stat, \
its branch, the check's result and the review's verdict and issues.";

const ASK_DESCRIPTION: &str = "Ask the owner a question; the turn waits for the answer. \
Use it for decisions that are the owner's and when a limit stops you.";

const ASK_PROJECT_DESCRIPTION: &str = "Ask another registered project's session a question and \
wait for its reply: onerig opens that project in a tab of its own, sends it your message as an \
owner message, and returns its planner's answer. Use it to check another project or to direct \
its agent. It talks to that project's session; it does not edit that project or start a run \
there.";

const LIST_PROJECTS_DESCRIPTION: &str = "List the registered projects: each name and its \
folder. Use it before ask_project when you do not know a project's name.";

const STATUS_DESCRIPTION: &str = "Return the session mode, lead chain, remaining delegations, \
all delegated tasks (without full summary or diffstat), and every configured lane with its \
roles, status, quota, and budget.";

const DIFF_DESCRIPTION: &str = "Read a committed delegated task's diffstat and patch (bounded to 32 KiB). Pass path to inspect a single repository-relative file. Read-only.";

const SEARCH_HISTORY_DESCRIPTION: &str = "Literal substring search (never regex) across past sessions and runs in .onerig/sessions/ and .onerig/runs/. Returns compact oneline hits with kind, id, seq, label, and snippet. Read-only.";

const READ_HISTORY_DESCRIPTION: &str = "Read a bounded 1-based record range from one session transcript or run log (max 100 records, 32 KiB text). Read-only.";

const SECOND_OPINION_DESCRIPTION: &str = "Ask a read-only reviewer lane on another vendor than \
the lead for a second opinion. Optionally attach a delegated task's diff and review context, \
name a specific lane, or request a stance (for, against, or neutral). Never edits files or \
changes task state.";

const DELEGATE_IN_DESCRIPTION: &str = "Run one reviewed worker task in another registered \
project's repository and wait for its outcome. Opens or reuses an idle tab for that project, \
reviews every diff on another model before committing, and counts against this message's \
delegation limit (refunded if the task could not start there).";

/// What answers a `tools/call`. The MCP process forwards to the link; the
/// tests use a plain struct.
pub trait ToolBackend {
    /// Run one tool. An `Err` is a refusal and becomes `isError: true` with
    /// the message as text.
    fn call(&self, name: &str, args: &serde_json::Value) -> Result<serde_json::Value, String>;
}

/// One tool as `tools/list` publishes it.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: serde_json::Value,
}

/// One input or output value that was clamped before or during a tool call.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Clamp {
    pub field: &'static str,
    pub requested: u64,
    pub applied: u64,
    pub unit: &'static str,
}

impl Clamp {
    pub fn seconds(requested: u64, applied: u64) -> Clamp {
        Clamp {
            field: "seconds",
            requested,
            applied,
            unit: "seconds",
        }
    }

    pub fn bytes(field: &'static str, requested: usize, applied: usize) -> Clamp {
        Clamp {
            field,
            requested: requested as u64,
            applied: applied as u64,
            unit: "bytes",
        }
    }

    pub fn count(
        field: &'static str,
        requested: usize,
        applied: usize,
        unit: &'static str,
    ) -> Clamp {
        Clamp {
            field,
            requested: requested as u64,
            applied: applied as u64,
            unit,
        }
    }
}

/// Adds a clamp to a tool result, appending to `clamped` or creating it.
pub fn attach_clamp(out: &mut Value, clamp: Option<Clamp>) {
    let Some(clamp) = clamp else {
        return;
    };
    let Some(object) = out.as_object_mut() else {
        return;
    };
    if let Some(Value::Array(entries)) = object.get_mut("clamped") {
        let already = entries
            .iter()
            .any(|entry| entry.get("field").and_then(Value::as_str) == Some(clamp.field));
        if already {
            return;
        }
        entries.push(json!(clamp));
        return;
    }
    object.insert("clamped".to_string(), json!([clamp]));
}

/// The tools of design section 8, as this slice implements them.
///
/// `wait_max` is the harness's per-call budget and `ask_max` the owner's
/// answer budget; both are published so a lead does not ask for more time
/// than its harness allows.
pub fn tools(wait_max: u64, ask_max: u64) -> Vec<Tool> {
    vec![
        Tool {
            name: "delegate",
            description: DELEGATE_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "One line, at most 100 characters."
                    },
                    "instructions": {
                        "type": "string",
                        "description": "What to change, the files or paths you found, and what to leave alone."
                    },
                    "acceptance": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": "How a reviewer can tell it is done."
                    },
                    "lane": {
                        "type": "string",
                        "description": "Optional worker lane from status(); omit to let onerig choose."
                    },
                    "branch": {
                        "type": "string",
                        "description": "Omit to work on the branch that is checked out, which is the normal case. A name switches the checkout to that branch, creating it when it is new."
                    }
                },
                "required": ["title", "instructions", "acceptance"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "wait",
            description: WAIT_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "task_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1
                    },
                    "seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": wait_max,
                        "default": 30_u64.min(wait_max)
                    }
                },
                "required": ["task_ids"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "ask_owner",
            description: ASK_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "One question, with the choice you would make and why."
                    },
                    "choices": {
                        "type": "array",
                        "items": { "type": "string" },
                        "maxItems": 4,
                        "description": "Optional short answers; the owner may still type anything."
                    },
                    "seconds": {
                        "type": "integer",
                        "minimum": 10,
                        "maximum": 900,
                        "default": ask_max
                    }
                },
                "required": ["question"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "ask_project",
            description: ASK_PROJECT_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "A registered project's name; /project lists them."
                    },
                    "message": {
                        "type": "string",
                        "description": "What to ask or tell that project's session, in full sentences."
                    },
                    "seconds": {
                        "type": "integer",
                        "minimum": 10,
                        "maximum": 900,
                        "default": ask_max
                    }
                },
                "required": ["project", "message"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "delegate_in",
            description: DELEGATE_IN_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "A registered project's name from list_projects()."
                    },
                    "title": {
                        "type": "string",
                        "description": "One line, at most 100 characters."
                    },
                    "instructions": {
                        "type": "string",
                        "description": "What to change in that project, and what to leave alone."
                    },
                    "acceptance": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": "How a reviewer can tell it is done."
                    },
                    "lane": {
                        "type": "string",
                        "description": "Optional worker lane in that project; omit to let onerig choose."
                    },
                    "branch": {
                        "type": "string",
                        "description": "Optional branch name in that project."
                    },
                    "seconds": {
                        "type": "integer",
                        "minimum": 10,
                        "maximum": 900,
                        "default": ask_max
                    }
                },
                "required": ["project", "title", "instructions", "acceptance"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "list_projects",
            description: LIST_PROJECTS_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        Tool {
            name: "status",
            description: STATUS_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
        Tool {
            name: "diff",
            description: DIFF_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "Delegated task id from delegate() or status()."
                    },
                    "path": {
                        "type": "string",
                        "description": "Optional repository-relative file path to filter the diff."
                    }
                },
                "required": ["task_id"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "second_opinion",
            description: SECOND_OPINION_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "What to ask the reviewer lane."
                    },
                    "task_id": {
                        "type": "string",
                        "description": "Optional delegated task id whose diff and review context to include."
                    },
                    "lane": {
                        "type": "string",
                        "description": "Optional reviewer lane from status(); must not share the lead's vendor."
                    },
                    "stance": {
                        "type": "string",
                        "enum": ["for", "against", "neutral"],
                        "default": "neutral",
                        "description": "Optional perspective to argue."
                    }
                },
                "required": ["question"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "search_history",
            description: SEARCH_HISTORY_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Literal substring to search for (not regex)."
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["all", "sessions", "runs"],
                        "default": "all",
                        "description": "Which history stores to search."
                    },
                    "id": {
                        "type": "string",
                        "description": "Optional session or run id to search within."
                    },
                    "case_sensitive": {
                        "type": "boolean",
                        "default": false,
                        "description": "Match case literally when true."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "default": 20,
                        "description": "Maximum hits to return (clamped to 1..=100)."
                    }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        Tool {
            name: "read_history",
            description: READ_HISTORY_DESCRIPTION,
            schema: json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["session", "run"],
                        "description": "Whether id names a session or a run."
                    },
                    "id": {
                        "type": "string",
                        "description": "Session or run id from search_history()."
                    },
                    "start": {
                        "type": "integer",
                        "minimum": 1,
                        "default": 1,
                        "description": "First 1-based record sequence number to read."
                    },
                    "end": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Last 1-based record sequence number to read (at most 100 records per call)."
                    },
                    "max_bytes": {
                        "type": "integer",
                        "minimum": 256,
                        "maximum": 32768,
                        "default": 32768,
                        "description": "Maximum total text bytes to return (clamped to 256..=32768)."
                    }
                },
                "required": ["kind", "id"],
                "additionalProperties": false
            }),
        },
    ]
}

/// Answer one message, or `None` when it is a notification.
pub fn dispatch(
    request: &serde_json::Value,
    backend: &dyn ToolBackend,
    tools: &[Tool],
) -> Option<serde_json::Value> {
    let Some(object) = request.as_object() else {
        return Some(invalid_request());
    };
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(invalid_request());
    };
    let id = match request_id(object) {
        Ok(id) => id?,
        Err(()) => return Some(invalid_request()),
    };
    method_result(method, &id, object.get("params"), backend, tools)
}

/// The request's id: an error for a non-scalar, `None` for a notification.
fn request_id(object: &serde_json::Map<String, Value>) -> Result<Option<Value>, ()> {
    match object.get("id") {
        None => Ok(None),
        Some(id) if id.is_string() || id.is_number() => Ok(Some(id.clone())),
        Some(_) => Err(()),
    }
}

fn invalid_request() -> Value {
    error_response(&Value::Null, INVALID_REQUEST, "invalid request")
}

/// Route one method. `None` means the request was a notification.
fn method_result(
    method: &str,
    id: &Value,
    params: Option<&Value>,
    backend: &dyn ToolBackend,
    tools: &[Tool],
) -> Option<Value> {
    match method {
        "initialize" => Some(ok_response(id, initialize_result(params))),
        "ping" => Some(ok_response(id, json!({}))),
        "tools/list" => Some(ok_response(id, tools_list_result(tools))),
        "tools/call" => Some(dispatch_call(id, params, backend, tools)),
        other if other.starts_with("notifications/") => None,
        other => Some(error_response(
            id,
            METHOD_NOT_FOUND,
            &format!("method not found: {other}"),
        )),
    }
}

fn initialize_result(params: Option<&Value>) -> Value {
    let asked = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str);
    let version = match asked {
        Some(version) if KNOWN_PROTOCOL_VERSIONS.contains(&version) => version,
        _ => DEFAULT_PROTOCOL_VERSION,
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "onerig", "version": env!("CARGO_PKG_VERSION") }
    })
}

fn tools_list_result(tools: &[Tool]) -> Value {
    let listed: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.schema,
            })
        })
        .collect();
    json!({ "tools": listed })
}

fn dispatch_call(
    id: &Value,
    params: Option<&Value>,
    backend: &dyn ToolBackend,
    tools: &[Tool],
) -> Value {
    let Some(params) = params.and_then(Value::as_object) else {
        return error_response(id, INVALID_PARAMS, "invalid params: expected an object");
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return error_response(id, INVALID_PARAMS, "invalid params: missing tool name");
    };
    let Some(tool) = tools.iter().find(|tool| tool.name == name) else {
        return error_response(id, INVALID_PARAMS, &format!("unknown tool: {name}"));
    };
    let arguments = match params.get("arguments") {
        None => json!({}),
        Some(arguments) if arguments.is_object() => arguments.clone(),
        Some(_) => {
            return error_response(
                id,
                INVALID_PARAMS,
                "invalid params: arguments must be an object",
            );
        }
    };
    if let Err(message) = check_schema_fields(tool, &arguments) {
        return ok_response(id, call_result(&message, true));
    }

    match backend.call(name, &arguments) {
        Ok(value) => ok_response(id, call_result(&value.to_string(), false)),
        Err(message) => ok_response(id, call_result(&message, true)),
    }
}

pub(crate) fn reject_unknown_fields(
    tool: &str,
    args: &Value,
    allowed: &[&str],
) -> Result<(), String> {
    let Some(object) = args.as_object() else {
        return Err(format!("{tool}: arguments must be a JSON object"));
    };
    let mut unknown: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|key| !allowed.contains(key))
        .collect();
    unknown.sort_unstable();
    if unknown.is_empty() {
        return Ok(());
    }
    if allowed.is_empty() {
        return Err(format!(
            "{tool}: unknown field(s): {} (takes no arguments)",
            unknown.join(", ")
        ));
    }
    let mut sorted_allowed: Vec<&str> = allowed.to_vec();
    sorted_allowed.sort_unstable();
    Err(format!(
        "{tool}: unknown field(s): {} (allowed: {})",
        unknown.join(", "),
        sorted_allowed.join(", ")
    ))
}

fn check_schema_fields(tool: &Tool, arguments: &Value) -> Result<(), String> {
    if tool.schema.get("additionalProperties") != Some(&Value::Bool(false)) {
        return Ok(());
    }
    let allowed: Vec<&str> = tool
        .schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().map(String::as_str).collect())
        .unwrap_or_default();
    reject_unknown_fields(tool.name, arguments, &allowed)
}

fn call_result(text: &str, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

fn ok_response(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

/// Serve MCP over stdio until the reader ends.
///
/// One JSON-RPC message per line; a blank line is skipped. A line over
/// [`MAX_LINE_BYTES`] gets `-32700` and ends the loop. Nothing but
/// responses is written, and each one is flushed.
pub fn serve_stdio(
    mut reader: impl BufRead,
    mut writer: impl Write,
    backend: &dyn ToolBackend,
    tools: &[Tool],
) -> std::io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if handle_line(&line, &mut writer, backend, tools)? {
            return Ok(());
        }
    }
}

/// Answers one input line; `true` means the stream is done, which an overlong
/// line makes so.
fn handle_line(
    line: &[u8],
    writer: &mut impl Write,
    backend: &dyn ToolBackend,
    tools: &[Tool],
) -> std::io::Result<bool> {
    let Some(text) = line_text(line) else {
        write_message(writer, &parse_error("parse error"))?;
        return Ok(false);
    };
    if text.trim().is_empty() {
        return Ok(false);
    }
    if text.len() > MAX_LINE_BYTES {
        write_message(writer, &parse_error("parse error: line too long"))?;
        return Ok(true);
    }
    if let Some(response) = answer(text, backend, tools) {
        write_message(writer, &response)?;
    }
    Ok(false)
}

/// One line as text without its line ending; `None` is not UTF-8.
fn line_text(line: &[u8]) -> Option<&str> {
    std::str::from_utf8(line)
        .ok()
        .map(|text| text.trim_end_matches(['\r', '\n']))
}

/// The response to one line, or `None` for a notification.
fn answer(text: &str, backend: &dyn ToolBackend, tools: &[Tool]) -> Option<Value> {
    match serde_json::from_str::<Value>(text) {
        Ok(request) => dispatch(&request, backend, tools),
        Err(_) => Some(parse_error("parse error")),
    }
}

fn parse_error(message: &str) -> Value {
    error_response(&Value::Null, PARSE_ERROR, message)
}

fn write_message(writer: &mut impl Write, message: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string(message).unwrap_or_else(|_| {
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string()
    });
    writer.write_all(text.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    struct TestBackend;

    impl ToolBackend for TestBackend {
        fn call(&self, name: &str, args: &Value) -> Result<Value, String> {
            match name {
                "delegate" => Ok(json!({ "task_id": "t1", "state": "queued", "args": args })),
                "wait" => Err("task t9 is unknown".to_string()),
                other => Err(format!("unexpected tool: {other}")),
            }
        }
    }

    fn catalog() -> Vec<Tool> {
        tools(120, 300)
    }

    fn request(method: &str) -> Value {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method })
    }

    fn serve(input: &str) -> Vec<Value> {
        let mut output = Vec::new();
        serve_stdio(Cursor::new(input), &mut output, &TestBackend, &catalog()).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn initialize_echoes_each_known_version() {
        for version in KNOWN_PROTOCOL_VERSIONS {
            let request = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": version },
            });
            let response = dispatch(&request, &TestBackend, &catalog()).unwrap();
            let result = &response["result"];
            assert_eq!(result["protocolVersion"], json!(version));
            assert_eq!(result["capabilities"], json!({ "tools": {} }));
            assert_eq!(result["serverInfo"]["name"], json!("onerig"));
            assert_eq!(
                result["serverInfo"]["version"],
                json!(env!("CARGO_PKG_VERSION"))
            );
        }
    }

    #[test]
    fn initialize_falls_back_on_unknown_version() {
        let cases = [
            json!({ "protocolVersion": "1999-01-01" }),
            json!({}),
            json!({ "protocolVersion": 7 }),
        ];
        for params in cases {
            let request = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": params,
            });
            let response = dispatch(&request, &TestBackend, &catalog()).unwrap();
            assert_eq!(
                response["result"]["protocolVersion"],
                json!(DEFAULT_PROTOCOL_VERSION)
            );
        }
    }

    #[test]
    fn notifications_get_no_answer() {
        for method in ["notifications/initialized", "notifications/cancelled"] {
            let request = json!({ "jsonrpc": "2.0", "method": method });
            assert!(dispatch(&request, &TestBackend, &catalog()).is_none());
        }
    }

    #[test]
    fn tools_list_publishes_the_four_tools() {
        let tools = catalog();
        let response = dispatch(&request("tools/list"), &TestBackend, &tools).unwrap();
        let listed = response["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = listed
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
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
        for tool in listed {
            assert_eq!(tool["inputSchema"]["type"], json!("object"));
            assert!(tool["description"].as_str().is_some_and(|t| !t.is_empty()));
        }
    }

    #[test]
    fn wait_maximum_follows_the_argument() {
        for maximum in [45_u64, 120, 600] {
            let tools = tools(maximum, 300);
            let seconds = &tools[1].schema["properties"]["seconds"];
            assert_eq!(seconds["maximum"], json!(maximum));
            assert_eq!(seconds["default"], json!(30));
            assert_eq!(seconds["minimum"], json!(1));
        }
        let tools = tools(120, 900);
        let ask = &tools[2].schema["properties"]["seconds"];
        assert_eq!(ask["default"], json!(900));
        assert_eq!(ask["minimum"], json!(10));
        assert_eq!(ask["maximum"], json!(900));
        assert_eq!(
            tools[2].schema["properties"]["choices"]["maxItems"],
            json!(4)
        );
    }

    #[test]
    fn tools_call_returns_text_on_success() {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "delegate", "arguments": { "title": "Add retry" } },
        });
        let response = dispatch(&request, &TestBackend, &catalog()).unwrap();
        assert_eq!(response["id"], json!(7));
        let result = &response["result"];
        assert_eq!(result["isError"], json!(false));
        assert_eq!(result["content"][0]["type"], json!("text"));
        let text = result["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["task_id"], json!("t1"));
        assert_eq!(payload["args"]["title"], json!("Add retry"));
    }

    #[test]
    fn tools_call_defaults_arguments_to_an_empty_object() {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": { "name": "delegate" },
        });
        let response = dispatch(&request, &TestBackend, &catalog()).unwrap();
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["args"], json!({}));
    }

    #[test]
    fn tools_call_turns_a_refusal_into_an_error_result() {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "wait", "arguments": { "task_ids": ["t9"] } },
        });
        let response = dispatch(&request, &TestBackend, &catalog()).unwrap();
        let result = &response["result"];
        assert_eq!(result["isError"], json!(true));
        assert_eq!(result["content"][0]["text"], json!("task t9 is unknown"));
        assert!(result.get("structuredContent").is_none());
    }

    #[test]
    fn unknown_tool_is_invalid_params() {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "nonexistent_tool" },
        });
        let response = dispatch(&request, &TestBackend, &catalog()).unwrap();
        assert_eq!(response["error"]["code"], json!(INVALID_PARAMS));
        assert_eq!(response["id"], json!(3));
    }

    #[test]
    fn unknown_method_is_method_not_found() {
        let response = dispatch(&request("resources/list"), &TestBackend, &catalog()).unwrap();
        assert_eq!(response["error"]["code"], json!(METHOD_NOT_FOUND));
        assert_eq!(response["id"], json!(1));
    }

    #[test]
    fn malformed_requests_are_invalid_request() {
        let cases = [
            json!([1, 2, 3]),
            json!("ping"),
            json!({ "jsonrpc": "2.0", "id": 1 }),
            json!({ "jsonrpc": "2.0", "id": true, "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": null, "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": 1, "method": 5 }),
        ];
        for case in cases {
            let response = dispatch(&case, &TestBackend, &catalog()).unwrap();
            assert_eq!(response["error"]["code"], json!(INVALID_REQUEST), "{case}");
            assert_eq!(response["id"], Value::Null, "{case}");
        }
    }

    #[test]
    fn ping_answers_an_empty_object() {
        let response = dispatch(&request("ping"), &TestBackend, &catalog()).unwrap();
        assert_eq!(response["result"], json!({}));
    }

    #[test]
    fn serve_stdio_writes_one_line_per_request() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"two\",\"method\":\"tools/list\"}\n",
        );
        let responses = serve(input);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], json!(1));
        assert_eq!(responses[0]["result"], json!({}));
        assert_eq!(responses[1]["id"], json!("two"));
        assert_eq!(
            responses[1]["result"]["tools"].as_array().map(Vec::len),
            Some(11)
        );
    }

    #[test]
    fn serve_stdio_answers_a_bad_line_with_a_parse_error() {
        let input = "{\"jsonrpc\":\"2.0\",\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        let responses = serve(input);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["error"]["code"], json!(PARSE_ERROR));
        assert_eq!(responses[0]["id"], Value::Null);
        assert_eq!(responses[1]["result"], json!({}));
    }

    #[test]
    fn serve_stdio_stops_on_an_overlong_line() {
        let input = format!(
            "{}\n{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}}\n",
            "x".repeat(MAX_LINE_BYTES + 1)
        );
        let responses = serve(&input);
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0]["error"]["code"], json!(PARSE_ERROR));
    }

    #[test]
    fn serve_stdio_returns_at_end_of_input() {
        let mut output = Vec::new();
        serve_stdio(Cursor::new(""), &mut output, &TestBackend, &catalog()).unwrap();
        assert!(output.is_empty());
    }

    #[test]
    fn serve_stdio_answers_an_invalid_utf8_line_with_a_parse_error() {
        let mut output = Vec::new();
        serve_stdio(
            Cursor::new(vec![0xff, b'\n']),
            &mut output,
            &TestBackend,
            &catalog(),
        )
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        let response: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(response["error"]["code"], json!(PARSE_ERROR));
        assert_eq!(response["id"], Value::Null);
    }

    #[test]
    fn an_invalid_utf8_line_does_not_end_the_stream() {
        let mut input = vec![0xff, b'\n'];
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");
        let mut output = Vec::new();

        serve_stdio(Cursor::new(input), &mut output, &TestBackend, &catalog()).unwrap();

        let text = String::from_utf8(output).unwrap();
        let responses: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(responses.len(), 2, "{responses:?}");
        assert_eq!(responses[0]["error"]["code"], json!(PARSE_ERROR));
        assert_eq!(responses[1]["result"], json!({}));
    }

    #[test]
    fn a_line_of_exactly_the_limit_is_answered() {
        let head = r#"{"jsonrpc":"2.0","id":1,"method":"ping","pad":""#;
        let tail = r#""}"#;
        let padding = MAX_LINE_BYTES - head.len() - tail.len();
        let line = format!("{head}{}{tail}", "x".repeat(padding));
        assert_eq!(line.len(), MAX_LINE_BYTES);
        let input = format!("{line}\n");

        let responses = serve(&input);

        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0]["result"], json!({}));
    }

    #[test]
    fn the_tool_schemas_stay_strict_at_the_fields_that_matter() {
        let tools = catalog();

        assert_eq!(
            tools[0].schema["properties"]["acceptance"]["minItems"],
            json!(1)
        );
        for tool in &tools {
            assert_eq!(
                tool.schema["additionalProperties"],
                json!(false),
                "{} must refuse unknown arguments",
                tool.name
            );
        }
    }

    struct PanicBackend;

    impl ToolBackend for PanicBackend {
        fn call(&self, name: &str, _args: &Value) -> Result<Value, String> {
            panic!("backend should not be called for {name}");
        }
    }

    struct EchoBackend;

    impl ToolBackend for EchoBackend {
        fn call(&self, _name: &str, args: &Value) -> Result<Value, String> {
            Ok(args.clone())
        }
    }

    #[test]
    fn unknown_fields_are_refused_before_the_backend_runs() {
        let cases = [
            (
                "delegate",
                json!({
                    "title": "T",
                    "instructions": "x",
                    "acceptance": ["y"],
                    "zeta": 1,
                    "alpha": 2,
                }),
                "delegate: unknown field(s): alpha, zeta (allowed: acceptance, branch, \
                 instructions, lane, title)",
            ),
            (
                "diff",
                json!({ "task_id": "t1", "zeta": 1, "alpha": 2 }),
                "diff: unknown field(s): alpha, zeta (allowed: path, task_id)",
            ),
        ];
        for (name, arguments, expected) in cases {
            let request = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments },
            });
            let response = dispatch(&request, &PanicBackend, &catalog()).unwrap();
            let result = &response["result"];
            assert_eq!(result["isError"], json!(true));
            assert_eq!(result["content"][0]["text"], json!(expected));
        }
    }

    #[test]
    fn zero_argument_tools_refuse_any_field() {
        for name in ["status", "list_projects"] {
            let request = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": name, "arguments": { "bogus": 1 } },
            });
            let response = dispatch(&request, &PanicBackend, &catalog()).unwrap();
            let result = &response["result"];
            assert_eq!(result["isError"], json!(true));
            assert_eq!(
                result["content"][0]["text"],
                json!(format!(
                    "{name}: unknown field(s): bogus (takes no arguments)"
                ))
            );
        }
    }

    #[test]
    fn a_tool_without_strict_schema_still_accepts_extra_fields() {
        let tools = [Tool {
            name: "custom",
            description: "custom",
            schema: json!({
                "type": "object",
                "properties": { "known": { "type": "string" } }
            }),
        }];
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "custom", "arguments": { "known": "a", "extra": 1 } },
        });
        let response = dispatch(&request, &EchoBackend, &tools).unwrap();
        let result = &response["result"];
        assert_eq!(result["isError"], json!(false));
        let payload: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["extra"], json!(1));
    }

    #[test]
    fn reject_unknown_fields_refuses_non_objects() {
        for value in [json!([]), json!("text"), json!(null)] {
            assert_eq!(
                reject_unknown_fields("status", &value, &[]).unwrap_err(),
                "status: arguments must be a JSON object",
                "{value}"
            );
        }
        assert_eq!(
            reject_unknown_fields("delegate", &json!({}), &["title"]),
            Ok(())
        );
    }

    #[test]
    fn wait_default_never_exceeds_its_maximum() {
        let catalog = tools(10, 300);
        let seconds = &catalog[1].schema["properties"]["seconds"];
        assert_eq!(seconds["maximum"], json!(10));
        assert_eq!(seconds["default"], json!(10));

        for wait_max in [30_u64, 120, 600] {
            let catalog = tools(wait_max, 300);
            assert_eq!(
                catalog[1].schema["properties"]["seconds"]["default"],
                json!(30)
            );
        }
    }

    #[test]
    fn attach_clamp_does_nothing_without_a_clamp() {
        let mut out = json!({ "ok": true });
        attach_clamp(&mut out, None);
        assert_eq!(out, json!({ "ok": true }));
        assert!(out.get("clamped").is_none());
    }

    #[test]
    fn attach_clamp_adds_a_clamped_array() {
        let mut out = json!({ "ok": true });
        attach_clamp(&mut out, Some(Clamp::seconds(300, 45)));
        assert_eq!(
            out["clamped"],
            json!([{
                "field": "seconds",
                "requested": 300,
                "applied": 45,
                "unit": "seconds"
            }])
        );
    }

    #[test]
    fn attach_clamp_appends_distinct_fields_in_order() {
        let mut out = json!({});
        attach_clamp(&mut out, Some(Clamp::bytes("diffstat", 5000, 4096)));
        attach_clamp(&mut out, Some(Clamp::bytes("diff", 40000, 32768)));
        assert_eq!(
            out["clamped"],
            json!([
                { "field": "diffstat", "requested": 5000, "applied": 4096, "unit": "bytes" },
                { "field": "diff", "requested": 40000, "applied": 32768, "unit": "bytes" }
            ])
        );
    }

    #[test]
    fn attach_clamp_skips_a_duplicate_field_and_keeps_the_first() {
        let mut out = json!({});
        attach_clamp(&mut out, Some(Clamp::seconds(300, 45)));
        attach_clamp(&mut out, Some(Clamp::seconds(900, 45)));
        assert_eq!(
            out["clamped"],
            json!([{
                "field": "seconds",
                "requested": 300,
                "applied": 45,
                "unit": "seconds"
            }])
        );
    }

    #[test]
    fn attach_clamp_ignores_non_object_values() {
        for mut out in [json!([]), json!("text"), json!(null), json!(7)] {
            let before = out.clone();
            attach_clamp(&mut out, Some(Clamp::seconds(5, 1)));
            assert_eq!(out, before);
        }
    }

    #[test]
    fn clamp_count_carries_its_field_requested_applied_and_unit() {
        let clamp = Clamp::count("limit", 500, 100, "hits");
        assert_eq!(
            clamp,
            Clamp {
                field: "limit",
                requested: 500,
                applied: 100,
                unit: "hits",
            }
        );
    }
}
