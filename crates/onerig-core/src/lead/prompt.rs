//! The text the lead's harness sees: one transcript line per tool call and the
//! per-turn prompt built from the session's tasks and limits.

use serde_json::Value;

use super::LeadLimits;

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
    let mut out = String::new();
    if let Some(conversation) = conversation.filter(|text| !text.trim().is_empty()) {
        out.push_str("# Conversation so far\n");
        out.push_str(conversation);
        out.push_str("\n\n");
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
    if let Some(cap) = limits.token_cap {
        out.push_str(&format!("token cap: {cap}, used {tokens_used}\n"));
    }
    out
}
