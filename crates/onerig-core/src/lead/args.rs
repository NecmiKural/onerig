//! Argument readers for the lead tools. Each names the field it read, so a
//! refusal is a sentence the lead can act on.

use std::path::{Component, Path};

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

/// The `diff` arguments: which task and an optional repository-relative file.
#[derive(Debug)]
pub(super) struct DiffRequest {
    pub task_id: String,
    pub path: Option<String>,
}

const DIFF_PATH_ERROR: &str = "diff: path must be a relative file path";

/// Parses `diff { task_id, path? }`.
pub(super) fn diff_args(args: &Value) -> Result<DiffRequest, String> {
    let task_id = string_arg(args, "task_id")
        .ok()
        .map(|task_id| task_id.trim().to_string())
        .filter(|task_id| !task_id.is_empty())
        .ok_or_else(|| "diff: give a task_id".to_string())?;
    Ok(DiffRequest {
        task_id,
        path: diff_path_arg(args)?,
    })
}

fn diff_path_arg(args: &Value) -> Result<Option<String>, String> {
    match args.get("path") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => safe_rel_path(raw)
            .map(Some)
            .ok_or_else(|| DIFF_PATH_ERROR.to_string()),
        Some(_) => Err(DIFF_PATH_ERROR.to_string()),
    }
}

fn valid_rel_components(path: &Path) -> bool {
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => return false,
        }
    }
    has_normal
}

fn bad_path_characters(path: &str) -> bool {
    path.starts_with(['-', ':']) || path.contains('\\') || path.contains('\0')
}

fn safe_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || bad_path_characters(trimmed)
        || !valid_rel_components(Path::new(trimmed))
    {
        return None;
    }
    Some(trimmed.to_string())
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

    #[test]
    fn diff_args_trims_task_id_and_accepts_a_relative_path() {
        let parsed = diff_args(&json!({
            "task_id": "  t1  ",
            "path": "  src/lib.rs  "
        }))
        .unwrap();

        assert_eq!(parsed.task_id, "t1");
        assert_eq!(parsed.path.as_deref(), Some("src/lib.rs"));

        let dotted = diff_args(&json!({ "task_id": "t1", "path": "./src/lib.rs" })).unwrap();
        assert_eq!(dotted.path.as_deref(), Some("./src/lib.rs"));
    }

    #[test]
    fn diff_args_treats_a_missing_or_null_path_as_unset() {
        let missing = diff_args(&json!({ "task_id": "t1" })).unwrap();
        let null = diff_args(&json!({ "task_id": "t1", "path": null })).unwrap();

        assert_eq!(missing.path, None);
        assert_eq!(null.path, None);
    }

    #[test]
    fn diff_args_refuses_a_missing_blank_or_non_string_task_id() {
        for args in [
            json!({}),
            json!({ "task_id": "   " }),
            json!({ "task_id": 7 }),
        ] {
            let error = diff_args(&args).unwrap_err();
            assert_eq!(error, "diff: give a task_id", "{args}");
        }
    }

    #[test]
    fn diff_args_refuses_unsafe_or_invalid_paths() {
        for path in [
            json!(""),
            json!("   "),
            json!(7),
            json!("--stat"),
            json!(":(top)a.rs"),
            json!("a\\b.rs"),
            json!("a\0b"),
            json!("/etc/passwd"),
            json!("../a.rs"),
            json!("a/../b.rs"),
            json!("."),
        ] {
            let error = diff_args(&json!({ "task_id": "t1", "path": path })).unwrap_err();
            assert_eq!(error, "diff: path must be a relative file path", "{path}");
        }
    }
}
