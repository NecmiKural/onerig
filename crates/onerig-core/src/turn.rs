//! Chat planner turn: answer schema, parser, prompt builder and retry loop
//! (design sections 6.1, 6.6 and 7).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::halt::Halt;
use crate::plan::{FormatError, MAX_TASKS, Plan, Task, check_tasks, planned_branch};
use crate::prompt::BRANCH_RULE;
use crate::quota;
use crate::runner::{FailureKind, HarnessEvent, Job, Outcome, QuotaEvent, Role, Runner, Usage};
use crate::store::format_time;

pub const MAX_CONTEXT_MESSAGES: usize = 40;
pub const MAX_CONTEXT_CHARS: usize = 24_000;

const ORIGIN_LINE: &str = "From onerig, not from a person. The conversation below is between \
     the owner (a person) and you; only lines marked owner: are the owner's words.";

/// JSON Schema handed to the planner harness for one chat turn.
pub const TURN_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "reply": { "type": "string", "description": "message shown to the owner" },
    "goal": { "type": "string", "description": "one-line summary when tasks is non-empty, else empty string" },
    "tasks": {
      "type": "array",
      "items": {
        "type": "object",
        "properties": {
          "id": { "type": "string", "description": "lowercase letters, digits, '-' and '_'; at most 32 characters; unique" },
          "title": { "type": "string", "description": "one line, at most 100 characters" },
          "instructions": { "type": "string" },
          "acceptance": { "type": "array", "items": { "type": "string" } }
        },
        "required": ["id", "title", "instructions", "acceptance"],
        "additionalProperties": false
      }
    },
    "branch": { "type": ["string", "null"], "description": "null to work on the checked-out branch, or the branch to work on" }
  },
  "required": ["reply", "goal", "tasks", "branch"],
  "additionalProperties": false
}"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub goal: String,
    #[serde(flatten)]
    pub plan: Plan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnAnswer {
    pub reply: String,
    pub proposal: Option<Proposal>,
    /// Usage this turn's jobs reported (filled by `run_turn`).
    pub usage: Usage,
    /// How many jobs it took to answer: a lane that fails over or retries
    /// spends more than one, and the meter row says so.
    pub jobs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub from_owner: bool,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskMark {
    Done,
    Current,
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRun {
    pub goal: String,
    pub tasks: Vec<(String, TaskMark)>,
}

/// Where the chat's last run left work that the owner's checkout does not
/// hold: the planner then reads that folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastWork {
    pub folder: PathBuf,
    pub branch: String,
    pub checkout: PathBuf,
}

#[derive(Debug, Clone)]
pub struct TurnPrompt<'a> {
    pub messages: &'a [ChatMessage],
    pub waiting: Option<&'a Proposal>,
    pub active_run: Option<&'a ActiveRun>,
    pub retry_error: Option<&'a str>,
    /// The project memory, already wrapped in its markers by `memory`.
    pub memory: Option<String>,
    pub last_work: Option<&'a LastWork>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnResult {
    Answered(TurnAnswer),
    Failed(String),
    Stopped,
}

#[derive(Deserialize)]
struct RawTurn {
    reply: String,
    #[serde(default)]
    goal: String,
    #[serde(default)]
    tasks: Vec<Task>,
    #[serde(default)]
    branch: Option<String>,
}

/// Validates a planner turn's structured JSON output.
pub fn parse_turn(value: &serde_json::Value) -> Result<TurnAnswer, FormatError> {
    let raw = RawTurn::deserialize(value).map_err(|e| FormatError::Shape(e.to_string()))?;
    if raw.reply.trim().is_empty() {
        return Err(FormatError::Shape("the reply is empty".into()));
    }
    if raw.tasks.is_empty() {
        return Ok(TurnAnswer {
            reply: raw.reply,
            proposal: None,
            usage: Usage::default(),
            jobs: 0,
        });
    }
    let goal = raw.goal.trim();
    if goal.is_empty() || goal.contains(['\n', '\r']) {
        return Err(FormatError::Shape(
            "a proposal needs a one-line goal".into(),
        ));
    }
    check_tasks(&raw.tasks)?;
    let branch = planned_branch(raw.branch)?;
    Ok(TurnAnswer {
        reply: raw.reply,
        proposal: Some(Proposal {
            goal: goal.to_string(),
            plan: Plan {
                tasks: raw.tasks,
                branch,
            },
        }),
        usage: Usage::default(),
        jobs: 0,
    })
}

/// Builds the planner turn prompt with recent conversation and optional state.
pub fn turn_prompt(input: &TurnPrompt<'_>) -> String {
    let mut sections = vec![ORIGIN_LINE.to_string()];
    let history = recent_lines(input.messages);
    if !history.is_empty() {
        sections.push(format!("# Conversation\n{}", history.join("\n")));
    }
    if let Some(proposal) = input.waiting {
        let json = serde_json::to_string_pretty(proposal).unwrap_or_default();
        sections.push(format!("# Waiting plan (proposed, not approved)\n{json}"));
    }
    if let Some(active) = input.active_run {
        sections.push(active_run_section(active));
    }
    if let Some(memory) = &input.memory {
        sections.push(memory.clone());
    }
    if let Some(work) = input.last_work {
        sections.push(last_work_section(work));
    }
    if let Some(err) = input.retry_error {
        sections.push(format!(
            "Your previous answer failed validation ({err}). Fix the problem and answer again."
        ));
    }
    sections.push(closing_rules(input.active_run.is_some()));
    sections.join("\n\n") + "\n"
}

fn recent_lines(messages: &[ChatMessage]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut chars = 0usize;
    for msg in messages.iter().rev().take(MAX_CONTEXT_MESSAGES) {
        let line = format_message(msg);
        let len = line.chars().count();
        if chars + len > MAX_CONTEXT_CHARS {
            if kept.is_empty() {
                kept.push(tail_chars(&line, MAX_CONTEXT_CHARS));
            }
            break;
        }
        chars += len;
        kept.push(line);
    }
    kept.reverse();
    kept
}

fn format_message(msg: &ChatMessage) -> String {
    let label = if msg.from_owner { "owner" } else { "planner" };
    format!("{label}: {}", msg.text.trim())
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    text.chars().skip(total.saturating_sub(max_chars)).collect()
}

fn active_run_section(active: &ActiveRun) -> String {
    let items: Vec<String> = active
        .tasks
        .iter()
        .map(|(title, mark)| {
            let tag = match mark {
                TaskMark::Done => "done",
                TaskMark::Current => "current",
                TaskMark::Waiting => "waiting",
            };
            format!("- [{tag}] {title}")
        })
        .collect();
    format!(
        "# Active run (in progress)\nGoal: {}\n{}\n\n\
         A run is currently working. Answer the owner's question directly; keep tasks as [] and \
         note that new work can be planned once the run stops.",
        active.goal,
        items.join("\n")
    )
}

fn last_work_section(work: &LastWork) -> String {
    let LastWork {
        folder,
        branch,
        checkout,
    } = work;
    format!(
        "# Where you are\n\
         You are in {}, on branch {branch}, where this chat's last run worked. The owner's \
         checkout, {}, does not hold that work. A new plan is carried out in the owner's checkout \
         unless its \"branch\" is \"{branch}\": give that one when the plan goes on from that work.",
        folder.display(),
        checkout.display()
    )
}

fn closing_rules(is_side_turn: bool) -> String {
    if is_side_turn {
        return "Read the repository as needed without editing files. Answer in JSON with \
                \"reply\", \"goal\" (\"\"), \"tasks\" ([]) and \"branch\" (null)."
            .to_string();
    }
    format!(
        "Read the repository as needed without editing files. Answer in JSON with:\n\
         - \"reply\": message for the owner\n\
         - \"goal\": one-line goal summary when proposing tasks, else \"\"\n\
         - \"tasks\": [] to answer without proposing, or at most {MAX_TASKS} tasks to propose a plan\n\
         - \"branch\": {BRANCH_RULE}"
    )
}

/// Runs one chat planner turn across `config.roles.planner` in fail-over order
/// (retrying each lane once on invalid structured output or non-quota error).
/// Quota windows the jobs report are recorded under `data_home`.
#[allow(clippy::too_many_arguments)]
pub fn run_turn(
    config: &Config,
    runner: &mut dyn Runner,
    stop: &Halt,
    cwd: &Path,
    raw_dir: &Path,
    data_home: &Path,
    raw_seq: &mut u64,
    input: &TurnPrompt<'_>,
    on_event: &mut dyn FnMut(HarnessEvent),
) -> TurnResult {
    let mut last_err = "planner turn failed".to_string();
    let mut usage = Usage::default();
    let mut jobs = 0;
    for lane in &config.roles.planner {
        match run_turn_on_lane(
            config, lane, runner, stop, cwd, raw_dir, data_home, raw_seq, input, on_event,
            &mut usage, &mut jobs,
        ) {
            TurnResult::Answered(mut answer) => {
                answer.usage = usage;
                answer.jobs = jobs;
                return TurnResult::Answered(answer);
            }
            TurnResult::Stopped => return TurnResult::Stopped,
            TurnResult::Failed(msg) => last_err = msg,
        }
    }
    TurnResult::Failed(last_err)
}

#[allow(clippy::too_many_arguments)]
fn run_turn_on_lane(
    config: &Config,
    lane: &str,
    runner: &mut dyn Runner,
    stop: &Halt,
    cwd: &Path,
    raw_dir: &Path,
    data_home: &Path,
    raw_seq: &mut u64,
    input: &TurnPrompt<'_>,
    on_event: &mut dyn FnMut(HarnessEvent),
    usage: &mut Usage,
    jobs: &mut usize,
) -> TurnResult {
    let mut retry_error: Option<String> = None;
    for _ in 0..2 {
        if stop.is_set() {
            return TurnResult::Stopped;
        }
        let job = build_job(cwd, raw_dir, raw_seq, input, retry_error.as_deref());
        let mut quotas: Vec<QuotaEvent> = Vec::new();
        let mut collect = |event: HarnessEvent| {
            match &event {
                HarnessEvent::Usage(reported) => usage.add(*reported),
                HarnessEvent::Quota(reported) => quotas.push(reported.clone()),
                _ => {}
            }
            on_event(event);
        };
        let outcome = runner.run(lane, &job, &mut |_| {}, &mut collect);
        *jobs += 1;
        record_quota(config, data_home, lane, &quotas);
        if stop.is_set() {
            return TurnResult::Stopped;
        }
        match evaluate_outcome(outcome, input.active_run.is_some()) {
            Ok(answer) => return TurnResult::Answered(answer),
            Err(TurnRetry::Fatal(msg)) => return TurnResult::Failed(msg),
            Err(TurnRetry::Retry(msg)) => retry_error = Some(msg),
        }
    }
    TurnResult::Failed(retry_error.unwrap_or_else(|| "planner turn failed".to_string()))
}

/// Records the windows a planner job reported under its lane's pool, so the
/// panel and later selections see them even though a chat turn does not filter.
fn record_quota(config: &Config, data_home: &Path, lane: &str, events: &[QuotaEvent]) {
    let Some(config_lane) = config.lanes.get(lane) else {
        return;
    };
    let pool = quota::pool_key(config_lane);
    let _ = quota::record(data_home, &pool, events, quota::now_ms());
}

fn build_job(
    cwd: &Path,
    raw_dir: &Path,
    raw_seq: &mut u64,
    input: &TurnPrompt<'_>,
    retry_error: Option<&str>,
) -> Job {
    let seq = *raw_seq;
    *raw_seq += 1;
    let prompt_input = TurnPrompt {
        retry_error,
        ..input.clone()
    };
    Job {
        role: Role::Planner,
        prompt: turn_prompt(&prompt_input),
        cwd: cwd.to_path_buf(),
        run_dir: raw_dir.to_path_buf(),
        raw_log: raw_dir.join(format!("raw-{seq}.log")),
        schema: Some(TURN_SCHEMA),
        resume: None,
        persist: false,
        yolo: false,
    }
}

enum TurnRetry {
    Fatal(String),
    Retry(String),
}

fn evaluate_outcome(outcome: Outcome, strip_proposal: bool) -> Result<TurnAnswer, TurnRetry> {
    match outcome {
        Outcome::Failed {
            kind: FailureKind::Quota,
            message,
            reset_at,
        } => Err(TurnRetry::Fatal(format_quota(&message, reset_at))),
        // The same prompt would overflow again, so an overflow ends the turn.
        Outcome::Failed {
            kind: FailureKind::Auth | FailureKind::ContextOverflow,
            message,
            ..
        } => Err(TurnRetry::Fatal(message)),
        Outcome::Failed { message, .. } => Err(TurnRetry::Retry(message)),
        Outcome::Done {
            structured: Some(value),
            ..
        } => parse_turn(&value)
            .map(|mut ans| {
                if strip_proposal {
                    ans.proposal = None;
                }
                ans
            })
            .map_err(|e| TurnRetry::Retry(e.to_string())),
        Outcome::Done {
            structured: None, ..
        } => Err(TurnRetry::Retry(
            "the answer had no structured result".to_string(),
        )),
    }
}

fn format_quota(message: &str, reset_at: Option<u64>) -> String {
    match reset_at {
        Some(ms) => format!("{message} (resets {})", format_time(ms)),
        None => message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::claude::Claude;
    use crate::adapter::{Adapter, Output};
    use crate::config::{self, Effort, HarnessKind, Lane, Mode};
    use crate::runner::{Probe, ProbeError, QuotaReport};
    use serde_json::json;
    use std::collections::VecDeque;

    const CHAT_ANSWER: &str = include_str!("../tests/fixtures/claude/chat-answer.jsonl");
    const CHAT_PROPOSAL: &str = include_str!("../tests/fixtures/claude/chat-proposal.jsonl");

    fn task_json(id: &str) -> serde_json::Value {
        json!({
            "id": id,
            "title": "Add subtract",
            "instructions": "Implement subtract(a, b).",
            "acceptance": ["Unit test passes"]
        })
    }

    #[test]
    fn parse_turn_accepts_answer_only_and_ignores_goal() {
        let answer = parse_turn(&json!({
            "reply": "It defines add(a, b).",
            "goal": "ignored",
            "tasks": []
        }))
        .unwrap();

        assert_eq!(answer.reply, "It defines add(a, b).");
        assert_eq!(answer.proposal, None);
    }

    #[test]
    fn a_proposal_may_name_a_branch() {
        let turn = |branch: serde_json::Value| {
            parse_turn(
                &json!({ "reply": "Ok", "goal": "Add it", "branch": branch, "tasks": [
                { "id": "t1", "title": "T", "instructions": "Do.", "acceptance": ["Done"] }
            ] }),
            )
        };
        let branch_of = |answer: TurnAnswer| answer.proposal.unwrap().plan.branch;

        assert_eq!(
            branch_of(turn(json!("feat/api")).unwrap()).as_deref(),
            Some("feat/api")
        );
        assert_eq!(branch_of(turn(json!(null)).unwrap()), None);
        assert!(turn(json!("two words")).is_err());
    }

    #[test]
    fn parse_turn_validates_proposals_with_plan_rules() {
        let ok = parse_turn(&json!({
            "reply": "Here is a plan.",
            "goal": "  Add subtract  ",
            "tasks": [task_json("sub-1")]
        }))
        .unwrap();
        assert_eq!(ok.proposal.as_ref().unwrap().goal, "Add subtract");
        assert_eq!(ok.proposal.as_ref().unwrap().plan.tasks[0].id, "sub-1");

        let empty_reply = parse_turn(&json!({ "reply": " ", "goal": "", "tasks": [] }));
        let empty_goal =
            parse_turn(&json!({ "reply": "ok", "goal": "", "tasks": [task_json("a")] }));
        let pinned = parse_turn(&json!({
            "reply": "ok",
            "goal": "g",
            "tasks": [{ "id": "a", "title": "t", "instructions": "i", "acceptance": ["c"], "lane": "w1" }]
        }));

        assert!(empty_reply.is_err());
        assert!(empty_goal.is_err());
        assert!(matches!(pinned, Err(FormatError::BadTask(_, _))));
    }

    #[test]
    fn turn_prompt_enforces_origin_window_waiting_plan_and_btw_context() {
        let mut msgs = Vec::new();
        for i in 0..45 {
            msgs.push(ChatMessage {
                from_owner: i % 2 == 0,
                text: format!("msg-{i}"),
            });
        }
        let proposal = Proposal {
            goal: "Add retries".into(),
            plan: Plan {
                branch: None,
                tasks: vec![Task {
                    id: "t1".into(),
                    title: "Retry".into(),
                    instructions: "Add retry".into(),
                    acceptance: vec!["passes".into()],
                    lane: None,
                    from_owner: false,
                }],
            },
        };
        let active = ActiveRun {
            goal: "Active".into(),
            tasks: vec![
                ("Step 1".into(), TaskMark::Done),
                ("Step 2".into(), TaskMark::Current),
            ],
        };

        let prompt = turn_prompt(&TurnPrompt {
            messages: &msgs,
            waiting: Some(&proposal),
            active_run: Some(&active),
            memory: None,
            last_work: None,
            retry_error: Some("missing goal"),
        });

        assert!(prompt.starts_with(ORIGIN_LINE));
        assert!(!prompt.contains("msg-4\n"));
        assert!(prompt.contains("planner: msg-5"));
        assert!(prompt.contains("owner: msg-44"));
        assert!(prompt.contains("Waiting plan (proposed, not approved)"));
        assert!(prompt.contains("Active run (in progress)"));
        assert!(prompt.contains("- [done] Step 1"));
        assert!(prompt.contains("- [current] Step 2"));
        assert!(prompt.contains("failed validation (missing goal)"));
    }

    #[test]
    fn the_turn_prompt_carries_the_memory_as_its_own_section() {
        let memory = "# Project memory\n<<<onerig-memory\nnote\nonerig-memory>>>";

        let prompt = turn_prompt(&TurnPrompt {
            messages: &[],
            waiting: None,
            active_run: None,
            memory: Some(memory.to_string()),
            last_work: None,
            retry_error: None,
        });

        assert!(
            prompt.contains(&format!("\n\n{memory}\n\nRead the repository")),
            "{prompt}"
        );
    }

    #[test]
    fn the_turn_prompt_says_where_the_last_run_left_its_work() {
        let work = LastWork {
            folder: "/wt/r1".into(),
            branch: "onerig/r1".into(),
            checkout: "/repo".into(),
        };

        let prompt = turn_prompt(&TurnPrompt {
            messages: &[],
            waiting: None,
            active_run: None,
            memory: None,
            last_work: Some(&work),
            retry_error: None,
        });

        for part in ["/wt/r1", "\"onerig/r1\"", "/repo"] {
            assert!(prompt.contains(part), "{part}: {prompt}");
        }
    }

    #[test]
    fn oversized_single_message_keeps_its_tail_within_budget() {
        let msgs = [ChatMessage {
            from_owner: true,
            text: "x".repeat(MAX_CONTEXT_CHARS + 500),
        }];

        let prompt = turn_prompt(&TurnPrompt {
            messages: &msgs,
            waiting: None,
            active_run: None,
            memory: None,
            last_work: None,
            retry_error: None,
        });

        assert!(prompt.contains(&"x".repeat(MAX_CONTEXT_CHARS - 7)));
    }

    struct Scripted {
        outcomes: VecDeque<Outcome>,
        prompts: Vec<String>,
        raw_logs: Vec<std::path::PathBuf>,
    }

    impl Runner for Scripted {
        fn preflight(&mut self, _: &str) -> Result<Probe, ProbeError> {
            unreachable!()
        }
        fn quota(&mut self, _: &str) -> Option<QuotaReport> {
            None
        }
        fn run(
            &mut self,
            _: &str,
            job: &Job,
            _: &mut dyn FnMut(i32),
            _: &mut dyn FnMut(HarnessEvent),
        ) -> Outcome {
            self.prompts.push(job.prompt.clone());
            self.raw_logs.push(job.raw_log.clone());
            self.outcomes.pop_front().unwrap()
        }
    }

    fn cfg() -> Config {
        config::parse(config::EXAMPLE, false).unwrap()
    }

    #[test]
    fn run_turn_retries_invalid_proposal_once_and_strips_btw_proposals() {
        let dir = tempfile::tempdir().unwrap();
        let mut runner = Scripted {
            outcomes: VecDeque::from([
                Outcome::Done {
                    text: String::new(),
                    structured: Some(
                        json!({ "reply": "ok", "goal": "", "tasks": [task_json("t1")] }),
                    ),
                },
                Outcome::Done {
                    text: String::new(),
                    structured: Some(
                        json!({ "reply": "Fixed.", "goal": "Goal", "tasks": [task_json("t1")] }),
                    ),
                },
                Outcome::Done {
                    text: String::new(),
                    structured: Some(
                        json!({ "reply": "Side reply.", "goal": "Goal", "tasks": [task_json("t1")] }),
                    ),
                },
            ]),
            prompts: Vec::new(),
            raw_logs: Vec::new(),
        };
        let stop = Halt::new();
        let mut seq = 1;
        let msgs = [ChatMessage {
            from_owner: true,
            text: "add sub".into(),
        }];

        let res = run_turn(
            &cfg(),
            &mut runner,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &TurnPrompt {
                messages: &msgs,
                waiting: None,
                active_run: None,
                memory: None,
                last_work: None,
                retry_error: None,
            },
            &mut |_| {},
        );
        assert!(matches!(
            res,
            TurnResult::Answered(TurnAnswer {
                proposal: Some(_),
                ..
            })
        ));
        assert_eq!(seq, 3);
        assert!(runner.prompts[1].contains("failed validation"));
        assert!(runner.raw_logs[0].ends_with("raw-1.log"));
        assert!(runner.raw_logs[1].ends_with("raw-2.log"));

        let side = run_turn(
            &cfg(),
            &mut runner,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &TurnPrompt {
                messages: &msgs,
                waiting: None,
                active_run: Some(&ActiveRun {
                    goal: "g".into(),
                    tasks: vec![],
                }),
                memory: None,
                last_work: None,
                retry_error: None,
            },
            &mut |_| {},
        );
        assert_eq!(
            side,
            TurnResult::Answered(TurnAnswer {
                reply: "Side reply.".into(),
                proposal: None,
                usage: Usage::default(),
                jobs: 1,
            })
        );
    }

    #[test]
    fn run_turn_maps_quota_auth_and_stop_without_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut runner = Scripted {
            outcomes: VecDeque::from([
                Outcome::Failed {
                    kind: FailureKind::Quota,
                    message: "quota hit".into(),
                    reset_at: Some(1_795_464_901_000),
                },
                Outcome::Failed {
                    kind: FailureKind::Auth,
                    message: "not logged in".into(),
                    reset_at: None,
                },
            ]),
            prompts: Vec::new(),
            raw_logs: Vec::new(),
        };
        let stop = Halt::new();
        let mut seq = 1;
        let prompt = TurnPrompt {
            messages: &[],
            waiting: None,
            active_run: None,
            memory: None,
            last_work: None,
            retry_error: None,
        };

        let quota = run_turn(
            &cfg(),
            &mut runner,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &prompt,
            &mut |_| {},
        );
        let auth = run_turn(
            &cfg(),
            &mut runner,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &prompt,
            &mut |_| {},
        );
        stop.stop();
        let stopped = run_turn(
            &cfg(),
            &mut runner,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &prompt,
            &mut |_| {},
        );

        assert_eq!(
            quota,
            TurnResult::Failed("quota hit (resets 20:15:01)".into())
        );
        assert_eq!(auth, TurnResult::Failed("not logged in".into()));
        assert_eq!(stopped, TurnResult::Stopped);
        assert_eq!(seq, 3);
    }

    #[test]
    fn an_overflowing_turn_ends_with_its_message_and_no_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut runner = Scripted {
            outcomes: VecDeque::from([Outcome::Failed {
                kind: FailureKind::ContextOverflow,
                message: "prompt is too long".into(),
                reset_at: None,
            }]),
            prompts: Vec::new(),
            raw_logs: Vec::new(),
        };
        let stop = Halt::new();
        let mut seq = 1;

        let res = run_turn(
            &cfg(),
            &mut runner,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &TurnPrompt {
                messages: &[],
                waiting: None,
                active_run: None,
                memory: None,
                last_work: None,
                retry_error: None,
            },
            &mut |_| {},
        );

        assert_eq!(res, TurnResult::Failed("prompt is too long".into()));
        assert_eq!(runner.raw_logs.len(), 1);
        assert_eq!(seq, 2);
    }

    #[test]
    fn turn_schema_is_valid_json_object_and_claude_parses_captured_turn_fixtures() {
        let value: serde_json::Value = serde_json::from_str(TURN_SCHEMA).unwrap();
        assert_eq!(value["type"], "object");
        let adapter = Claude::new(
            &Lane {
                harness: HarnessKind::Claude,
                bin: "claude".into(),
                provider: None,
                model: Some("sonnet".into()),
                base_url: None,
                account: None,
                effort: Some(Effort::Low),
                ultracode: false,
                mode: Mode::Direct,
                quota_group: None,
                accept_vendor_terms_risk: false,
                script: None,
                command: Vec::new(),
                probe: None,
                quota_signs: Vec::new(),
                auth_signs: Vec::new(),
                idle_timeout: None,
                price: None,
                budget: None,
            },
            std::path::Path::new("/data"),
        );
        let job = Job {
            role: Role::Planner,
            prompt: String::new(),
            cwd: "/work/toy".into(),
            run_dir: "/r".into(),
            raw_log: "/r/raw-1.log".into(),
            schema: Some(TURN_SCHEMA),
            resume: None,
            persist: false,
            yolo: false,
        };
        let to_out = |s: &str| Output {
            exit_code: Some(0),
            stdout: s.lines().map(str::to_string).collect(),
            stderr_tail: String::new(),
        };

        let Outcome::Done {
            structured: Some(ans_val),
            ..
        } = adapter.outcome(&job, &to_out(CHAT_ANSWER))
        else {
            panic!("expected Done with structured_output");
        };
        let ans = parse_turn(&ans_val).unwrap();
        assert!(ans.reply.contains("add(a, b)"));
        assert_eq!(ans.proposal, None);

        let Outcome::Done {
            structured: Some(prop_val),
            ..
        } = adapter.outcome(&job, &to_out(CHAT_PROPOSAL))
        else {
            panic!("expected Done with structured_output");
        };
        let prop = parse_turn(&prop_val).unwrap();
        let proposal = prop.proposal.expect("proposal should be present");
        assert!(proposal.goal.contains("subtract"));
        assert_eq!(proposal.plan.tasks.len(), 1);
    }

    struct UsageRunner {
        outcomes: VecDeque<Outcome>,
        usages: VecDeque<Usage>,
    }

    impl Runner for UsageRunner {
        fn preflight(&mut self, _: &str) -> Result<Probe, ProbeError> {
            unreachable!()
        }
        fn quota(&mut self, _: &str) -> Option<QuotaReport> {
            None
        }
        fn run(
            &mut self,
            _: &str,
            _job: &Job,
            _: &mut dyn FnMut(i32),
            on_event: &mut dyn FnMut(HarnessEvent),
        ) -> Outcome {
            if let Some(usage) = self.usages.pop_front() {
                on_event(HarnessEvent::Usage(usage));
            }
            self.outcomes.pop_front().unwrap()
        }
    }

    fn used(input: u64, cost: Option<u64>) -> Usage {
        Usage {
            input,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cost_micros: cost,
        }
    }

    fn valid_turn(reply: &str) -> Outcome {
        Outcome::Done {
            text: String::new(),
            structured: Some(json!({ "reply": reply, "goal": "", "tasks": [] })),
        }
    }

    #[test]
    fn run_turn_adds_usage_across_its_retry_and_lane_fail_over() {
        let dir = tempfile::tempdir().unwrap();
        let stop = Halt::new();
        let mut seq = 1;
        let prompt = TurnPrompt {
            messages: &[],
            waiting: None,
            active_run: None,
            memory: None,
            last_work: None,
            retry_error: None,
        };
        let mut retried = UsageRunner {
            outcomes: VecDeque::from([valid_turn(""), valid_turn("Fixed.")]),
            usages: VecDeque::from([used(100, Some(1_000)), used(50, Some(500))]),
        };
        let retried = run_turn(
            &cfg(),
            &mut retried,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &prompt,
            &mut |_| {},
        );
        let TurnResult::Answered(answer) = retried else {
            panic!("{retried:?}")
        };
        assert_eq!(answer.reply, "Fixed.");
        assert_eq!(answer.usage, used_with_cost(150, 1_500));

        let mut config = cfg();
        config.roles.planner.push("deepseek".into());
        let mut failed_over = UsageRunner {
            outcomes: VecDeque::from([
                Outcome::Failed {
                    kind: FailureKind::Quota,
                    message: "quota hit".into(),
                    reset_at: None,
                },
                valid_turn("From the backup."),
            ]),
            usages: VecDeque::from([used(200, Some(2_000)), used(300, Some(3_000))]),
        };
        let failed_over = run_turn(
            &config,
            &mut failed_over,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &prompt,
            &mut |_| {},
        );
        let TurnResult::Answered(answer) = failed_over else {
            panic!("{failed_over:?}")
        };
        assert_eq!(answer.usage, used_with_cost(500, 5_000));
    }

    fn used_with_cost(input: u64, cost_micros: u64) -> Usage {
        Usage {
            input,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cost_micros: Some(cost_micros),
        }
    }

    #[test]
    fn run_turn_fails_over_to_next_planner_lane_on_quota() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = cfg();
        config.roles.planner.push("deepseek".into());
        let mut runner = Scripted {
            outcomes: VecDeque::from([
                Outcome::Failed {
                    kind: FailureKind::Quota,
                    message: "quota hit".into(),
                    reset_at: None,
                },
                Outcome::Done {
                    text: String::new(),
                    structured: Some(
                        json!({ "reply": "From backup planner.", "goal": "", "tasks": [] }),
                    ),
                },
            ]),
            prompts: Vec::new(),
            raw_logs: Vec::new(),
        };
        let stop = Halt::new();
        let mut seq = 1;
        let res = run_turn(
            &config,
            &mut runner,
            &stop,
            dir.path(),
            dir.path(),
            dir.path(),
            &mut seq,
            &TurnPrompt {
                messages: &[],
                waiting: None,
                active_run: None,
                memory: None,
                last_work: None,
                retry_error: None,
            },
            &mut |_| {},
        );
        assert_eq!(
            res,
            TurnResult::Answered(TurnAnswer {
                reply: "From backup planner.".into(),
                proposal: None,
                usage: Usage::default(),
                jobs: 2,
            })
        );
    }
}
