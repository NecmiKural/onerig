//! Argument readers for the lead tools. Each names the field it read, so a
//! refusal is a sentence the lead can act on.

use std::path::{Component, Path};

use serde_json::Value;

use crate::plan::named_branch;

const DELEGATE_FIELDS: &[&str] = &["acceptance", "branch", "instructions", "lane", "title"];
const WAIT_FIELDS: &[&str] = &["seconds", "task_ids"];
const ASK_OWNER_FIELDS: &[&str] = &["choices", "question", "seconds"];
const ASK_PROJECT_FIELDS: &[&str] = &["message", "project", "seconds"];
const DELEGATE_IN_FIELDS: &[&str] = &[
    "acceptance",
    "branch",
    "instructions",
    "lane",
    "project",
    "seconds",
    "title",
];
#[cfg(test)]
const LIST_PROJECTS_FIELDS: &[&str] = &[];
#[cfg(test)]
const STATUS_FIELDS: &[&str] = &[];
const DIFF_FIELDS: &[&str] = &["path", "task_id"];
const SECOND_OPINION_FIELDS: &[&str] = &["lane", "question", "stance", "task_id"];
const SEARCH_HISTORY_FIELDS: &[&str] = &["case_sensitive", "id", "limit", "query", "scope"];
const READ_HISTORY_FIELDS: &[&str] = &["end", "id", "kind", "max_bytes", "start"];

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
    crate::mcp::reject_unknown_fields("delegate", args, DELEGATE_FIELDS)?;
    delegation_fields(args)
}

fn delegation_fields(args: &Value) -> Result<Delegation, String> {
    Ok(Delegation {
        title: title_arg(args)?,
        instructions: instructions_arg(args)?,
        acceptance: acceptance_arg(args)?,
        lane: lane_arg(args)?,
        branch: branch_arg(args)?,
    })
}

pub(super) struct WaitRequest {
    pub task_ids: Vec<String>,
    pub seconds: Option<u64>,
}

/// Parses `wait { task_ids, seconds? }`.
pub(super) fn wait_args(args: &Value) -> Result<WaitRequest, String> {
    crate::mcp::reject_unknown_fields("wait", args, WAIT_FIELDS)?;
    let task_ids = strings_arg(args, "task_ids")?;
    if task_ids.is_empty() {
        return Err("wait: name at least one task id".to_string());
    }
    let seconds = optional_seconds(args, "wait")?;
    Ok(WaitRequest { task_ids, seconds })
}

pub(super) fn no_args(tool: &str, args: &Value) -> Result<(), String> {
    crate::mcp::reject_unknown_fields(tool, args, &[])
}

fn optional_seconds(args: &Value, tool: &str) -> Result<Option<u64>, String> {
    match args.get("seconds") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{tool}: seconds must be a non-negative integer")),
    }
}

/// The `ask_owner` question and its choices, already parsed.
pub(super) fn question_args(args: &Value) -> Result<(String, Vec<String>, Option<u64>), String> {
    crate::mcp::reject_unknown_fields("ask_owner", args, ASK_OWNER_FIELDS)?;
    let text = string_arg(args, "question")?;
    if text.trim().is_empty() {
        return Err("ask_owner: give a question".to_string());
    }
    let choices = choices_arg(args)?;
    if choices.len() > 4 {
        return Err("ask_owner: give at most four choices".to_string());
    }
    let seconds = optional_seconds(args, "ask_owner")?;
    Ok((text, choices, seconds))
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
pub(super) fn project_args(args: &Value) -> Result<(String, String, Option<u64>), String> {
    crate::mcp::reject_unknown_fields("ask_project", args, ASK_PROJECT_FIELDS)?;
    let project = required_project_arg(args, "ask_project")?;
    let message = string_arg(args, "message")
        .map_err(|_| "ask_project: give the other project a message".to_string())?;
    if message.trim().is_empty() {
        return Err("ask_project: give the other project a message".to_string());
    }
    let seconds = optional_seconds(args, "ask_project")?;
    Ok((project, message, seconds))
}

/// Validated `delegate_in` arguments.
pub(super) struct ProjectDelegationArgs {
    pub project: String,
    pub task: Delegation,
    pub seconds: Option<u64>,
}

/// Parses `delegate_in { project, title, instructions, acceptance, lane?, branch?, seconds? }`.
pub(super) fn project_delegation_args(args: &Value) -> Result<ProjectDelegationArgs, String> {
    crate::mcp::reject_unknown_fields("delegate_in", args, DELEGATE_IN_FIELDS)?;
    let project = required_project_arg(args, "delegate_in")?;
    let task = delegation_fields(args)?;
    let seconds = optional_seconds(args, "delegate_in")?;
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
    crate::mcp::reject_unknown_fields("second_opinion", args, SECOND_OPINION_FIELDS)?;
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
    crate::mcp::reject_unknown_fields("diff", args, DIFF_FIELDS)?;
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

/// Parses `search_history { query, scope?, id?, case_sensitive?, limit? }`.
pub(super) fn search_history_args(args: &Value) -> Result<crate::history::SearchRequest, String> {
    crate::mcp::reject_unknown_fields("search_history", args, SEARCH_HISTORY_FIELDS)?;
    Ok(crate::history::SearchRequest {
        query: search_query_arg(args)?,
        scope: parse_scope(args)?,
        id: optional_safe_id(args, "id", "search_history: id must be a session or run id")?,
        case_sensitive: optional_bool(args, "case_sensitive", "search_history")?,
        limit: optional_usize(args, "limit", "search_history")?,
    })
}

/// Parses `read_history { kind, id, start?, end?, max_bytes? }`.
pub(super) fn read_history_args(args: &Value) -> Result<crate::history::ReadRequest, String> {
    crate::mcp::reject_unknown_fields("read_history", args, READ_HISTORY_FIELDS)?;
    Ok(crate::history::ReadRequest {
        kind: parse_kind(args)?,
        id: required_safe_id(args, "id", "read_history: id must be a session or run id")?,
        start: optional_usize(args, "start", "read_history")?,
        end: optional_usize(args, "end", "read_history")?,
        max_bytes: optional_usize(args, "max_bytes", "read_history")?,
    })
}

fn search_query_arg(args: &Value) -> Result<String, String> {
    let query = string_arg(args, "query")
        .map_err(|_| "search_history: give a non-empty query".to_string())?;
    if query.trim().is_empty() {
        return Err("search_history: give a non-empty query".to_string());
    }
    Ok(query)
}

fn parse_scope(args: &Value) -> Result<crate::history::SearchScope, String> {
    match args.get("scope") {
        None | Some(Value::Null) => Ok(crate::history::SearchScope::All),
        Some(Value::String(raw)) => crate::history::SearchScope::parse(raw.trim())
            .ok_or_else(|| "search_history: scope must be all, sessions, or runs".to_string()),
        Some(_) => Err("search_history: scope must be all, sessions, or runs".to_string()),
    }
}

fn parse_kind(args: &Value) -> Result<crate::history::HistoryKind, String> {
    match args.get("kind") {
        Some(Value::String(raw)) => crate::history::HistoryKind::parse(raw.trim())
            .ok_or_else(|| "read_history: kind must be session or run".to_string()),
        _ => Err("read_history: kind must be session or run".to_string()),
    }
}

fn optional_bool(args: &Value, key: &str, tool: &str) -> Result<bool, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(format!("{tool}: {key} must be a boolean")),
    }
}

fn optional_usize(args: &Value, key: &str, tool: &str) -> Result<Option<usize>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| format!("{tool}: {key} must be a non-negative integer")),
    }
}

fn required_safe_id(args: &Value, key: &str, err: &str) -> Result<String, String> {
    match args.get(key) {
        Some(Value::String(raw)) => {
            let id = raw.trim().to_string();
            if crate::history::is_safe_id(&id) {
                Ok(id)
            } else {
                Err(err.to_string())
            }
        }
        _ => Err(err.to_string()),
    }
}

fn optional_safe_id(args: &Value, key: &str, err: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => required_safe_id(args, key, err).map(Some),
        Some(_) => Err(err.to_string()),
    }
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

        let (_, choices, _) = question_args(&args).unwrap();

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

    #[test]
    fn schema_properties_match_allowed_field_constants() {
        let expected: [(&str, &[&str]); 11] = [
            ("delegate", DELEGATE_FIELDS),
            ("wait", WAIT_FIELDS),
            ("ask_owner", ASK_OWNER_FIELDS),
            ("ask_project", ASK_PROJECT_FIELDS),
            ("delegate_in", DELEGATE_IN_FIELDS),
            ("list_projects", LIST_PROJECTS_FIELDS),
            ("status", STATUS_FIELDS),
            ("diff", DIFF_FIELDS),
            ("second_opinion", SECOND_OPINION_FIELDS),
            ("search_history", SEARCH_HISTORY_FIELDS),
            ("read_history", READ_HISTORY_FIELDS),
        ];
        let tools = crate::mcp::tools(120, 300);
        assert_eq!(tools.len(), expected.len());
        for (name, fields) in expected {
            let tool = tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("missing tool {name}"));
            let mut actual: Vec<&str> = tool
                .schema
                .get("properties")
                .and_then(Value::as_object)
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            actual.sort_unstable();
            let mut sorted: Vec<&str> = fields.to_vec();
            sorted.sort_unstable();
            assert_eq!(actual, sorted, "{name}");
        }
    }

    #[test]
    fn unknown_fields_are_refused_with_sorted_lists() {
        let error = delegation(&json!({
            "title": "t",
            "instructions": "x",
            "acceptance": ["y"],
            "zeta": 1,
            "alpha": 2,
        }))
        .err()
        .unwrap();
        assert_eq!(
            error,
            "delegate: unknown field(s): alpha, zeta (allowed: acceptance, branch, \
             instructions, lane, title)"
        );

        let error = wait_args(&json!({ "task_ids": ["t1"], "zeta": 1, "alpha": 2 }))
            .err()
            .unwrap();
        assert_eq!(
            error,
            "wait: unknown field(s): alpha, zeta (allowed: seconds, task_ids)"
        );

        let error = question_args(&json!({ "question": "Q", "zeta": 1, "alpha": 2 })).unwrap_err();
        assert_eq!(
            error,
            "ask_owner: unknown field(s): alpha, zeta (allowed: choices, question, seconds)"
        );

        let error = project_args(&json!({
            "project": "p",
            "message": "m",
            "zeta": 1,
            "alpha": 2,
        }))
        .unwrap_err();
        assert_eq!(
            error,
            "ask_project: unknown field(s): alpha, zeta (allowed: message, project, seconds)"
        );

        let error = project_delegation_args(&json!({
            "project": "p",
            "title": "t",
            "instructions": "x",
            "acceptance": ["y"],
            "zeta": 1,
            "alpha": 2,
        }))
        .err()
        .unwrap();
        assert_eq!(
            error,
            "delegate_in: unknown field(s): alpha, zeta (allowed: acceptance, branch, \
             instructions, lane, project, seconds, title)"
        );

        let error = no_args("status", &json!({ "zeta": 1, "alpha": 2 })).unwrap_err();
        assert_eq!(
            error,
            "status: unknown field(s): alpha, zeta (takes no arguments)"
        );

        let error = diff_args(&json!({ "task_id": "t1", "zeta": 1, "alpha": 2 })).unwrap_err();
        assert_eq!(
            error,
            "diff: unknown field(s): alpha, zeta (allowed: path, task_id)"
        );

        let error = opinion_args(&json!({ "question": "q", "zeta": 1, "alpha": 2 }))
            .err()
            .unwrap();
        assert_eq!(
            error,
            "second_opinion: unknown field(s): alpha, zeta (allowed: lane, question, stance, \
             task_id)"
        );

        let error = search_history_args(&json!({
            "query": "q",
            "zeta": 1,
            "alpha": 2,
        }))
        .unwrap_err();
        assert_eq!(
            error,
            "search_history: unknown field(s): alpha, zeta (allowed: case_sensitive, id, limit, \
             query, scope)"
        );

        let error = read_history_args(&json!({
            "kind": "session",
            "id": "s1",
            "zeta": 1,
            "alpha": 2,
        }))
        .unwrap_err();
        assert_eq!(
            error,
            "read_history: unknown field(s): alpha, zeta (allowed: end, id, kind, max_bytes, \
             start)"
        );
    }

    #[test]
    fn every_parser_refuses_non_object_arguments() {
        for bad in [json!([]), json!("text"), Value::Null] {
            assert_eq!(
                delegation(&bad).err().unwrap(),
                "delegate: arguments must be a JSON object"
            );
            assert_eq!(
                wait_args(&bad).err().unwrap(),
                "wait: arguments must be a JSON object"
            );
            assert_eq!(
                question_args(&bad).unwrap_err(),
                "ask_owner: arguments must be a JSON object"
            );
            assert_eq!(
                project_args(&bad).unwrap_err(),
                "ask_project: arguments must be a JSON object"
            );
            assert_eq!(
                project_delegation_args(&bad).err().unwrap(),
                "delegate_in: arguments must be a JSON object"
            );
            assert_eq!(
                no_args("status", &bad).unwrap_err(),
                "status: arguments must be a JSON object"
            );
            assert_eq!(
                no_args("list_projects", &bad).unwrap_err(),
                "list_projects: arguments must be a JSON object"
            );
            assert_eq!(
                diff_args(&bad).unwrap_err(),
                "diff: arguments must be a JSON object"
            );
            assert_eq!(
                opinion_args(&bad).err().unwrap(),
                "second_opinion: arguments must be a JSON object"
            );
            assert_eq!(
                search_history_args(&bad).unwrap_err(),
                "search_history: arguments must be a JSON object"
            );
            assert_eq!(
                read_history_args(&bad).unwrap_err(),
                "read_history: arguments must be a JSON object"
            );
        }
    }

    #[test]
    fn search_history_args_parses_defaults_and_explicit_values() {
        let default = search_history_args(&json!({ "query": "  needle  " })).unwrap();
        assert_eq!(default.query, "  needle  ");
        assert_eq!(default.scope, crate::history::SearchScope::All);
        assert_eq!(default.id, None);
        assert!(!default.case_sensitive);
        assert_eq!(default.limit, None);

        let nulls = search_history_args(&json!({
            "query": "needle",
            "scope": null,
            "id": null,
            "case_sensitive": null,
            "limit": null,
        }))
        .unwrap();
        assert_eq!(nulls.scope, crate::history::SearchScope::All);
        assert_eq!(nulls.id, None);
        assert!(!nulls.case_sensitive);
        assert_eq!(nulls.limit, None);

        let explicit = search_history_args(&json!({
            "query": "needle",
            "scope": " sessions ",
            "id": " s1 ",
            "case_sensitive": true,
            "limit": 50,
        }))
        .unwrap();
        assert_eq!(explicit.scope, crate::history::SearchScope::Sessions);
        assert_eq!(explicit.id.as_deref(), Some("s1"));
        assert!(explicit.case_sensitive);
        assert_eq!(explicit.limit, Some(50));

        let runs = search_history_args(&json!({ "query": "x", "scope": "runs" })).unwrap();
        assert_eq!(runs.scope, crate::history::SearchScope::Runs);
    }

    #[test]
    fn search_history_args_refuses_bad_queries_scopes_ids_and_types() {
        for args in [json!({}), json!({ "query": "   " }), json!({ "query": 7 })] {
            assert_eq!(
                search_history_args(&args).unwrap_err(),
                "search_history: give a non-empty query",
                "{args}"
            );
        }
        for scope in [json!("other"), json!(7), json!(true)] {
            assert_eq!(
                search_history_args(&json!({ "query": "x", "scope": scope })).unwrap_err(),
                "search_history: scope must be all, sessions, or runs",
                "{scope}"
            );
        }
        for id in [
            json!(""),
            json!("   "),
            json!("../s1"),
            json!("a/b"),
            json!("a\\b"),
            json!("a\0b"),
            json!("."),
            json!(".."),
            json!(7),
        ] {
            assert_eq!(
                search_history_args(&json!({ "query": "x", "id": id })).unwrap_err(),
                "search_history: id must be a session or run id",
                "{id}"
            );
        }
        for value in [json!("true"), json!(1), json!([])] {
            assert_eq!(
                search_history_args(&json!({ "query": "x", "case_sensitive": value })).unwrap_err(),
                "search_history: case_sensitive must be a boolean",
                "{value}"
            );
        }
        for value in [json!(-1), json!(1.5), json!("20"), json!(true)] {
            assert_eq!(
                search_history_args(&json!({ "query": "x", "limit": value })).unwrap_err(),
                "search_history: limit must be a non-negative integer",
                "{value}"
            );
        }
    }

    #[test]
    fn read_history_args_parses_defaults_and_explicit_values() {
        let default = read_history_args(&json!({ "kind": " session ", "id": " s1 " })).unwrap();
        assert_eq!(default.kind, crate::history::HistoryKind::Session);
        assert_eq!(default.id, "s1");
        assert_eq!(default.start, None);
        assert_eq!(default.end, None);
        assert_eq!(default.max_bytes, None);

        let nulls = read_history_args(&json!({
            "kind": "run",
            "id": "r1",
            "start": null,
            "end": null,
            "max_bytes": null,
        }))
        .unwrap();
        assert_eq!(nulls.kind, crate::history::HistoryKind::Run);
        assert_eq!(nulls.start, None);
        assert_eq!(nulls.end, None);
        assert_eq!(nulls.max_bytes, None);

        let explicit = read_history_args(&json!({
            "kind": "run",
            "id": " r1 ",
            "start": 5,
            "end": 10,
            "max_bytes": 1024,
        }))
        .unwrap();
        assert_eq!(explicit.kind, crate::history::HistoryKind::Run);
        assert_eq!(explicit.id, "r1");
        assert_eq!(explicit.start, Some(5));
        assert_eq!(explicit.end, Some(10));
        assert_eq!(explicit.max_bytes, Some(1024));
    }

    #[test]
    fn read_history_args_refuses_bad_kinds_ids_and_types() {
        for kind in [json!("other"), json!(7), json!(null), json!("")] {
            assert_eq!(
                read_history_args(&json!({ "kind": kind, "id": "s1" })).unwrap_err(),
                "read_history: kind must be session or run",
                "{kind}"
            );
        }
        assert_eq!(
            read_history_args(&json!({ "id": "s1" })).unwrap_err(),
            "read_history: kind must be session or run"
        );
        for id in [
            json!(""),
            json!("   "),
            json!("../s1"),
            json!("a/b"),
            json!("a\\b"),
            json!(7),
        ] {
            assert_eq!(
                read_history_args(&json!({ "kind": "session", "id": id })).unwrap_err(),
                "read_history: id must be a session or run id",
                "{id}"
            );
        }
        for (key, value) in [
            ("start", json!(-1)),
            ("start", json!(1.5)),
            ("start", json!("5")),
            ("start", json!(true)),
            ("end", json!(-2)),
            ("end", json!(2.5)),
            ("end", json!("10")),
            ("max_bytes", json!(-1)),
            ("max_bytes", json!(0.5)),
            ("max_bytes", json!("1024")),
            ("max_bytes", json!(false)),
        ] {
            let mut args = json!({ "kind": "session", "id": "s1" });
            args[key] = value.clone();
            assert_eq!(
                read_history_args(&args).unwrap_err(),
                format!("read_history: {key} must be a non-negative integer"),
                "{key} {value}"
            );
        }
    }

    #[test]
    fn optional_seconds_accepts_only_missing_null_or_non_negative_integers() {
        type ParseSeconds = fn(&Value) -> Result<Option<u64>, String>;
        let cases: [(&str, ParseSeconds, Value); 4] = [
            (
                "wait",
                |args| wait_args(args).map(|req| req.seconds),
                json!({ "task_ids": ["t1"] }),
            ),
            (
                "ask_owner",
                |args| question_args(args).map(|(_, _, seconds)| seconds),
                json!({ "question": "Q" }),
            ),
            (
                "ask_project",
                |args| project_args(args).map(|(_, _, seconds)| seconds),
                json!({ "project": "p", "message": "m" }),
            ),
            (
                "delegate_in",
                |args| project_delegation_args(args).map(|req| req.seconds),
                json!({
                    "project": "p",
                    "title": "t",
                    "instructions": "x",
                    "acceptance": ["y"],
                }),
            ),
        ];
        for (tool, parse, mut base) in cases {
            assert_eq!(parse(&base).unwrap(), None, "{tool}");
            base["seconds"] = Value::Null;
            assert_eq!(parse(&base).unwrap(), None, "{tool}");
            base["seconds"] = json!(0);
            assert_eq!(parse(&base).unwrap(), Some(0), "{tool}");
            base["seconds"] = json!(15);
            assert_eq!(parse(&base).unwrap(), Some(15), "{tool}");
            for bad in [json!(-1), json!(1.5), json!("30"), json!(true)] {
                base["seconds"] = bad.clone();
                assert_eq!(
                    parse(&base).unwrap_err(),
                    format!("{tool}: seconds must be a non-negative integer"),
                    "{tool} {bad}"
                );
            }
        }
    }
}
