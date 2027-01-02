//! The text the lead's harness sees: one transcript line per tool call and the
//! per-turn prompt built from the session's tasks and limits.

use serde_json::Value;

use super::LeadLimits;

/// The `shell:` line of the message's prompt with `[lead] yolo` on.
const SHELL_YOLO: &str =
    "shell: any command (yolo is on); merge or push only when the owner asks\n";

/// The `shell:` line with `[lead] yolo` off.
const SHELL_READ_ONLY: &str = "shell: read-only git only (git log, git diff, git status, git show, git grep); you cannot merge or push; the owner can allow it with /yolo on\n";

/// The `tools:` line of the message's prompt with `[lead] yolo` on: the lead
/// picks up its tools on its own judgement.
const TOOLS_YOLO: &str = "tools: yolo is on — delegate, list_projects, ask_project and delegate_in are yours to call on your own judgement, without asking the owner first\n";

/// The `tools:` line with `[lead] yolo` off: the call is proposed first.
const TOOLS_ASK_FIRST: &str = "tools: yolo is off — before you delegate, ask or delegate in another project, say which tool you would use and why, and wait for the owner's answer\n";

/// The most characters of an `ask_project` message its tool line shows.
const ASK_PROJECT_LINE_CHARS: usize = 60;

/// The first line of a message, cut to `max` characters with an ellipsis.
fn clip(text: &str, max: usize) -> String {
    let first = text.lines().next().unwrap_or_default().trim();
    if first.chars().count() <= max {
        return first.to_string();
    }
    let cut: String = first.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

/// The one transcript line a tool call shows before its answer exists.
pub fn describe_call(tool: &str, args: &Value) -> String {
    match tool {
        "delegate" => {
            let title = args["title"].as_str().unwrap_or_default();
            format!("lead → delegate  \"{title}\" · queued")
        }
        "wait" => {
            let ids: Vec<&str> = args["task_ids"]
                .as_array()
                .map(|items| items.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            format!("lead → wait      {}", ids.join(", "))
        }
        "ask_owner" => {
            let question = args["question"].as_str().unwrap_or_default();
            format!("lead → ask_owner \"{question}\" — waiting")
        }
        "second_opinion" => {
            let question = args["question"].as_str().unwrap_or_default();
            format!(
                "lead → second_opinion \"{}\" — asking",
                clip(question, ASK_PROJECT_LINE_CHARS)
            )
        }
        other => describe_other_call(other, args),
    }
}

fn arg_text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn describe_diff(args: &Value) -> String {
    let task = args["task_id"].as_str().unwrap_or_default();
    match arg_text(args, "path") {
        Some(file) => format!("lead → diff      {task} ({file})"),
        None => format!("lead → diff      {task}"),
    }
}

fn describe_search_history(args: &Value) -> String {
    let query = clip(
        args["query"].as_str().unwrap_or_default(),
        ASK_PROJECT_LINE_CHARS,
    );
    let id = arg_text(args, "id");
    let scope = arg_text(args, "scope").filter(|scope| *scope != "all");
    let detail = match (id, scope) {
        (Some(id), Some(scope)) => Some(format!("id: {id}, {scope}")),
        (Some(id), None) => Some(format!("id: {id}")),
        (None, Some(scope)) => Some(scope.to_string()),
        (None, None) => None,
    };
    match detail {
        Some(detail) => format!("lead → search_history \"{query}\" ({detail})"),
        None => format!("lead → search_history \"{query}\""),
    }
}

fn describe_read_history(args: &Value) -> String {
    let kind = args["kind"].as_str().unwrap_or_default();
    let id = args["id"].as_str().unwrap_or_default();
    let start = args["start"].as_u64();
    let end = args["end"].as_u64();
    let range = match (start, end) {
        (None, None) => String::new(),
        (start, end) => {
            let first = start.map_or_else(|| "1".to_string(), |value| value.to_string());
            let last = end.map(|value| format!("-{value}")).unwrap_or_default();
            format!("#{first}{last}")
        }
    };
    format!("lead → read_history {kind} {id} {range}")
        .trim_end()
        .to_string()
}

fn describe_other_call(tool: &str, args: &Value) -> String {
    match tool {
        "status" => "lead → status".to_string(),
        "diff" => describe_diff(args),
        "search_history" => describe_search_history(args),
        "read_history" => describe_read_history(args),
        "ask_project" => {
            let project = args["project"].as_str().unwrap_or_default();
            let message = args["message"].as_str().unwrap_or_default();
            format!(
                "lead → ask_project {project} \"{}\" — waiting",
                clip(message, ASK_PROJECT_LINE_CHARS)
            )
        }
        "delegate_in" => {
            let project = args["project"].as_str().unwrap_or_default();
            let title = args["title"].as_str().unwrap_or_default();
            format!(
                "lead → delegate_in {project} \"{}\" · running",
                clip(title, ASK_PROJECT_LINE_CHARS)
            )
        }
        other => format!("lead → {other}"),
    }
}

/// The lead turn's prompt: the owner's message, the task table, and the
/// message's limits. `conversation` is the tail of an older session's
/// transcript, used on the first lead turn only.
pub fn turn_prompt(
    owner: &str,
    tasks: &[String],
    limits: LeadLimits,
    tokens_used: u64,
    conversation: Option<&str>,
) -> String {
    turn_prompt_with_context(owner, tasks, limits, tokens_used, conversation, None, None)
}

/// The lead turn's prompt with the optional cold-start context: the older
/// conversation, a lane-switch hand-over and the project memory.
pub fn turn_prompt_with_context(
    owner: &str,
    tasks: &[String],
    limits: LeadLimits,
    tokens_used: u64,
    conversation: Option<&str>,
    handover: Option<&str>,
    memory: Option<&str>,
) -> String {
    let mut out = String::new();
    for (heading, text) in [
        (Some("# Conversation so far\n"), conversation),
        (None, handover),
        (None, memory),
    ] {
        if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
            if let Some(heading) = heading {
                out.push_str(heading);
            }
            out.push_str(text);
            out.push_str("\n\n");
        }
    }
    out.push_str("# Owner message\n");
    out.push_str(owner.trim_end());
    out.push_str("\n\n# This session's tasks\n");
    if tasks.is_empty() {
        out.push_str("(none yet)\n");
    } else {
        for line in tasks {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("\n# This message\n");
    out.push_str(&format!("delegations allowed: {}\n", limits.delegations));
    out.push_str(if limits.yolo {
        SHELL_YOLO
    } else {
        SHELL_READ_ONLY
    });
    out.push_str(if limits.yolo {
        TOOLS_YOLO
    } else {
        TOOLS_ASK_FIRST
    });
    if let Some(cap) = limits.token_cap {
        out.push_str(&format!("token cap: {cap}, used {tokens_used}\n"));
    }
    out
}
