//! Argument readers for the lead tools. Each names the field it read, so a
//! refusal is a sentence the lead can act on.

use serde_json::Value;

use crate::plan::named_branch;

/// The `delegate` arguments, checked before any task state is touched.
pub(super) struct Delegation {
    pub title: String,
    pub instructions: String,
    pub acceptance: Vec<String>,
    pub lane: Option<String>,
    /// The branch to work on; `None` for the one that is checked out.
    pub branch: Option<String>,
}

pub(super) fn delegation(args: &Value) -> Result<Delegation, String> {
    Ok(Delegation {
        title: title_arg(args)?,
        instructions: instructions_arg(args)?,
        acceptance: acceptance_arg(args)?,
        lane: lane_arg(args)?,
        branch: branch_arg(args)?,
    })
}

/// The `ask_owner` question and its choices, already parsed.
pub(super) fn question_args(args: &Value) -> Result<(String, Vec<String>), String> {
    let text = string_arg(args, "question")?;
    if text.trim().is_empty() {
        return Err("ask_owner: give a question".to_string());
    }
    let choices = choices_arg(args)?;
    if choices.len() > 4 {
        return Err("ask_owner: give at most four choices".to_string());
    }
    Ok((text, choices))
}

/// Reads the non-empty `project` field shared by `ask_project` and `delegate_in`.
fn required_project_arg(args: &Value, tool: &str) -> Result<String, String> {
    let project =
        string_arg(args, "project").map_err(|_| format!("{tool}: name a registered project"))?;
    let project = project.trim().to_string();
    if project.is_empty() {
        return Err(format!("{tool}: name a registered project"));
    }
    Ok(project)
}

/// The `ask_project` arguments: a registered project's name and the message
/// for that project's session. The name is checked against the registry by the
/// screen, which owns the registry.
pub(super) fn project_args(args: &Value) -> Result<(String, String), String> {
    let project = required_project_arg(args, "ask_project")?;
    let message = string_arg(args, "message")
        .map_err(|_| "ask_project: give the other project a message".to_string())?;
    if message.trim().is_empty() {
        return Err("ask_project: give the other project a message".to_string());
    }
    Ok((project, message))
}

/// Validated `delegate_in` arguments.
pub(super) struct ProjectDelegationArgs {
    pub project: String,
    pub task: Delegation,
    pub seconds: Option<u64>,
}

/// Parses `delegate_in { project, title, instructions, acceptance, lane?, branch?, seconds? }`.
pub(super) fn project_delegation_args(args: &Value) -> Result<ProjectDelegationArgs, String> {
    let project = required_project_arg(args, "delegate_in")?;
    let task = delegation(args)?;
    let seconds = args.get("seconds").and_then(Value::as_u64);
    Ok(ProjectDelegationArgs {
        project,
        task,
        seconds,
    })
}

/// The perspective requested for a `second_opinion` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stance {
    Neutral,
    For,
    Against,
}

/// Validated `second_opinion` arguments.
pub(super) struct OpinionRequest {
    pub question: String,
    pub task_id: Option<String>,
    pub lane: Option<String>,
    pub stance: Stance,
}

/// Parses `second_opinion { question, task_id?, lane?, stance? }`.
pub(super) fn opinion_args(args: &Value) -> Result<OpinionRequest, String> {
    let question =
        string_arg(args, "question").map_err(|_| "second_opinion: give a question".to_string())?;
    if question.trim().is_empty() {
        return Err("second_opinion: give a question".to_string());
    }
    let task_id = optional_non_empty(args, "task_id", "second_opinion: task_id must be a task id")?;
    let lane = optional_non_empty(args, "lane", "second_opinion: lane must be a lane name")?;
    let stance = stance_arg(args)?;
    Ok(OpinionRequest {
        question: question.trim().to_string(),
        task_id,
        lane,
        stance,
    })
}

fn optional_non_empty(args: &Value, key: &str, err: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.trim().to_string())),
        Some(_) => Err(err.to_string()),
    }
}

fn stance_arg(args: &Value) -> Result<Stance, String> {
    match args.get("stance") {
        None | Some(Value::Null) => Ok(Stance::Neutral),
        Some(Value::String(value)) => match value.trim() {
            "neutral" => Ok(Stance::Neutral),
            "for" => Ok(Stance::For),
            "against" => Ok(Stance::Against),
            _ => Err("second_opinion: stance must be for, against, or neutral".to_string()),
        },
        Some(_) => Err("second_opinion: stance must be for, against, or neutral".to_string()),
    }
}

pub(super) fn string_arg(args: &Value, key: &str) -> Result<String, String> {
    match args.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        _ => Err(format!("{key} must be a string")),
    }
}

pub(super) fn strings_arg(args: &Value, key: &str) -> Result<Vec<String>, String> {
    match args.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                _ => Err(format!("{key} must be a list of strings")),
            })
            .collect(),
        _ => Err(format!("{key} must be a list of strings")),
    }
}

fn title_arg(args: &Value) -> Result<String, String> {
    let title = string_arg(args, "title")?;
    if title.trim().is_empty() || title.chars().count() > 100 {
        return Err("delegate: give a title of 1 to 100 characters".to_string());
    }
    Ok(title)
}

fn instructions_arg(args: &Value) -> Result<String, String> {
    let instructions = string_arg(args, "instructions")?;
    if instructions.trim().is_empty() {
        return Err("delegate: give the worker instructions".to_string());
    }
    Ok(instructions)
}

fn acceptance_arg(args: &Value) -> Result<Vec<String>, String> {
    let acceptance = strings_arg(args, "acceptance")?;
    if acceptance.is_empty() || acceptance.iter().any(|a| a.trim().is_empty()) {
        return Err("delegate: give at least one acceptance criterion".to_string());
    }
    Ok(acceptance)
}

fn lane_arg(args: &Value) -> Result<Option<String>, String> {
    match args.get("lane") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(lane)) if !lane.trim().is_empty() => Ok(Some(lane.clone())),
        Some(_) => Err("delegate: lane must be a lane name".to_string()),
    }
}

/// Git checks the name itself when the task starts.
fn branch_arg(args: &Value) -> Result<Option<String>, String> {
    match args.get("branch") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(branch)) => Ok(named_branch(Some(branch.clone()))),
        Some(_) => Err("delegate: branch must be a branch name".to_string()),
    }
}

fn choices_arg(args: &Value) -> Result<Vec<String>, String> {
    match args.get("choices") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(_) => strings_arg(args, "choices"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_question_may_have_exactly_four_choices() {
        let args = json!({ "question": "Pick one", "choices": ["a", "b", "c", "d"] });

        let (_, choices) = question_args(&args).unwrap();

        assert_eq!(choices, ["a", "b", "c", "d"]);
        let too_many = json!({ "question": "Pick one", "choices": ["a", "b", "c", "d", "e"] });
        assert!(question_args(&too_many).is_err());
    }

    #[test]
    fn a_title_may_have_exactly_one_hundred_characters() {
        let title = "é".repeat(100);
        let args = json!({ "title": title, "instructions": "x", "acceptance": ["y"] });

        let delegation = delegation(&args).unwrap();

        assert_eq!(delegation.title.chars().count(), 100);
        let too_long =
            json!({ "title": "é".repeat(101), "instructions": "x", "acceptance": ["y"] });
        assert!(delegation_refused(&too_long));
    }

    #[test]
    fn a_task_names_a_branch_only_when_the_argument_holds_one() {
        let branch = |value: Value| {
            let args =
                json!({ "title": "t", "instructions": "x", "acceptance": ["y"], "branch": value });
            delegation(&args).map(|delegation| delegation.branch)
        };

        assert_eq!(
            branch(json!("fix/login")).unwrap().as_deref(),
            Some("fix/login")
        );
        assert_eq!(branch(json!(" ")).unwrap(), None);
        assert_eq!(branch(Value::Null).unwrap(), None);
        assert!(branch(json!(3)).unwrap_err().contains("branch name"));
    }

    fn delegation_refused(args: &Value) -> bool {
        delegation(args)
            .err()
            .is_some_and(|error| error.contains("1 to 100 characters"))
    }
}
