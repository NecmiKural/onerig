//! One line of plain output per log record (design section 12).

use onerig_core::runner::{HarnessEvent, Outcome, Role, Usage};
use onerig_core::store::{
    LogEntry, LogRecord, PolicyEvent, StateEvent, UsageTotals, format_time, money,
};
use serde::Serialize;

const TEXT_WIDTH: usize = 100;

/// A line of plain output, with the run's running totals for job lines.
#[derive(Debug, Default)]
pub struct Printer {
    totals: UsageTotals,
}

impl Printer {
    /// The run's totals so far.
    pub fn totals(&self) -> &UsageTotals {
        &self.totals
    }

    /// The line a record prints, or `None` for records that print nothing.
    pub fn line(&mut self, record: &LogRecord) -> Option<String> {
        let body = match &record.entry {
            LogEntry::State(StateEvent::JobUsage {
                lane,
                role,
                usage,
                cost_micros,
                ..
            }) => {
                self.totals.add_job(usage, *cost_micros);
                format!(
                    "{} usage {}  | run {}",
                    job_who(record, lane, *role),
                    job_usage(usage, *cost_micros),
                    self.totals.summary()
                )
            }
            LogEntry::State(event) => state_line(record, event)?,
            LogEntry::Policy(event) => policy_line(record, event),
            LogEntry::Harness(HarnessEvent::Blocked { command }) => format!(
                "blocked   {}: {command}",
                record.lane.as_deref().unwrap_or("?")
            ),
            // A session id is state, not something a person reads in the stream.
            LogEntry::Harness(HarnessEvent::Session { .. }) => return None,
            // Usage is counted in the `JobUsage` line, not printed event by event.
            LogEntry::Harness(HarnessEvent::Usage(_)) => return None,
            // Quota is shown in the panel and in `doctor`, not in the stream.
            LogEntry::Harness(HarnessEvent::Quota(_)) => return None,
            LogEntry::Harness(event) => format!("{}  {}", who(record), harness_text(event)),
            LogEntry::Outcome(outcome) => format!("{}  {}", who(record), outcome_text(outcome)),
        };
        Some(format!("{} {body}", format_time(record.ts)))
    }
}

/// The line a record prints, or `None` for records that print nothing. A job
/// line's run total starts again here, so callers with a run use `Printer`.
#[cfg(test)]
pub fn line(record: &LogRecord) -> Option<String> {
    Printer::default().line(record)
}

fn job_who(record: &LogRecord, lane: &str, role: Role) -> String {
    let task = record.task.map(|n| format!("t{n} ")).unwrap_or_default();
    let attempt = record.attempt.map(|n| format!("a{n} ")).unwrap_or_default();
    let role = match role {
        Role::Planner => "planner",
        Role::Worker => "worker",
        Role::Reviewer => "reviewer",
        Role::Lead => "lead",
    };
    format!("{task}{attempt}{lane} {role}")
}

fn job_usage(usage: &Usage, cost_micros: Option<u64>) -> String {
    let cost = cost_micros.map_or_else(|| "cost unknown".to_string(), money);
    format!(
        "in {} out {} (cache {} read) {cost}",
        usage.input, usage.output, usage.cache_read
    )
}

fn state_line(record: &LogRecord, event: &StateEvent) -> Option<String> {
    match event {
        // `Printer::line` prints a job's usage, since it keeps the run totals.
        StateEvent::JobUsage { .. } | StateEvent::Phase { .. } => None,
        StateEvent::Run { run_id, goal, .. } => Some(format!("run       {run_id}: {goal}")),
        StateEvent::Plan { tasks, .. } => Some(plan_text(*tasks)),
        StateEvent::Paused { reason, message } => {
            Some(format!("paused    {}: {message}", word(reason)))
        }
        StateEvent::Done { branch } => Some(format_done("done", "done      branch", branch)),
        StateEvent::Failed { message } => Some(format!("failed    {message}")),
        StateEvent::Worktree {
            hook,
            command,
            passed,
            exit_code,
            ..
        } => Some(format!(
            "worktree  {} {}: {command}",
            word(hook),
            ending(*passed, *exit_code)
        )),
        StateEvent::Verdict { .. } | StateEvent::Check { .. } | StateEvent::Commit { .. } => {
            task_line(record, event)
        }
    }
}

/// The state events that name the task they belong to, `None` for any other.
fn task_line(record: &LogRecord, event: &StateEvent) -> Option<String> {
    let task = record.task.map(|n| format!("t{n}")).unwrap_or_default();
    match event {
        StateEvent::Verdict { verdict, .. } => {
            Some(format!("{task} review       {}", word(verdict)))
        }
        StateEvent::Check {
            command,
            passed,
            exit_code,
            ..
        } => Some(check_text(&task, command, *passed, *exit_code)),
        StateEvent::Commit { hash, title } => Some(format!("{task} commit       {hash} {title}")),
        _ => None,
    }
}

pub(crate) fn format_done(empty: &str, prefix: &str, branch: &str) -> String {
    if branch.is_empty() {
        empty.into()
    } else {
        format!("{prefix} {branch}")
    }
}

fn plan_text(tasks: usize) -> String {
    let noun = if tasks == 1 { "task" } else { "tasks" };
    format!("plan      {tasks} {noun}")
}

fn check_text(task: &str, command: &str, passed: bool, exit_code: Option<i32>) -> String {
    let head = if task.is_empty() {
        String::new()
    } else {
        format!("{task} ")
    };
    let status = ending(passed, exit_code);
    format!("{head}check        {status}: {command}")
}

/// How one of the owner's own commands ended.
pub(crate) fn ending(passed: bool, exit_code: Option<i32>) -> String {
    match exit_code {
        _ if passed => "passed".to_string(),
        Some(code) => format!("failed (exit {code})"),
        None => "failed (timed out)".to_string(),
    }
}

fn policy_line(record: &LogRecord, event: &PolicyEvent) -> String {
    match event {
        PolicyEvent::Probe {
            lane,
            ok: true,
            message,
        } => format!("probe {lane}  ok {message}"),
        PolicyEvent::Probe { lane, message, .. } => format!("probe {lane}  failed: {message}"),
        PolicyEvent::LaneSelected { manual, .. } => {
            let how = if *manual {
                "selected (manual)"
            } else {
                "selected"
            };
            format!("{}  {how}", who(record))
        }
        PolicyEvent::LaneExhausted { lane, until } => {
            let until = until.map_or_else(|| "resume".to_string(), format_time);
            format!("{lane}  exhausted until {until}")
        }
        PolicyEvent::LaneSkipped { lane } => format!("{lane}  skipped for this task"),
        PolicyEvent::Quota {
            lane,
            remaining_fraction,
            ..
        } => format!("{lane}  quota {}", percent_left(*remaining_fraction)),
        PolicyEvent::Handover { path } => {
            format!("{}  hand-over {}", who(record), path.display())
        }
        PolicyEvent::Resumed { lane, session } => {
            format!("{lane}  resumed session {session}")
        }
        PolicyEvent::Memory { message } => format!("memory    {message}"),
        PolicyEvent::Kibitz {
            lane,
            lines: Some(count),
            ..
        } => format!("kibitzer  {lane}: {count} line(s)"),
        PolicyEvent::Kibitz {
            lane,
            skipped: Some(reason),
            ..
        } => format!("kibitzer  {lane} skipped: {reason}"),
        PolicyEvent::Kibitz { .. } => String::new(),
        PolicyEvent::OwnBranch { branch, reason } => {
            format!("branch    {branch} in a worktree of its own: {reason}")
        }
        PolicyEvent::Rewound { to_task, dropped } => format!(
            "rewound   back to task {to_task} ({} commit(s) dropped)",
            dropped.len()
        ),
    }
}

fn harness_text(event: &HarnessEvent) -> String {
    match event {
        HarnessEvent::Started { model } => {
            format!("started ({})", model.as_deref().unwrap_or("default model"))
        }
        HarnessEvent::Text { text } => text
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(TEXT_WIDTH)
            .collect(),
        HarnessEvent::Tool { name, detail } => format!("tool {name} {detail}"),
        HarnessEvent::Blocked { command } => format!("blocked   {command}"),
        // Printed by no caller: `line` stops at a session or usage event above.
        HarnessEvent::Session { .. } | HarnessEvent::Usage(_) | HarnessEvent::Quota(_) => {
            String::new()
        }
    }
}

fn outcome_text(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Done { .. } => "done".to_string(),
        Outcome::Failed { kind, message, .. } => format!("failed {}: {message}", word(kind)),
    }
}

pub fn percent_left(fraction: f64) -> String {
    format!("{:.0}% left", fraction * 100.0)
}

/// `t<task> a<attempt> <lane>`, leaving out what the record does not have.
fn who(record: &LogRecord) -> String {
    let parts = [
        record.task.map(|n| format!("t{n}")),
        record.attempt.map(|n| format!("a{n}")),
        record.lane.clone(),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" ")
}

/// The snake_case name serde gives an enum value.
pub(crate) fn word(value: &impl Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::plan::VerdictKind;
    use onerig_core::runner::FailureKind;
    use onerig_core::store::{PauseReason, Phase, WorktreeHook};

    const TS: u64 = 1_795_464_901_000;

    fn record(
        task: Option<usize>,
        attempt: Option<u32>,
        lane: Option<&str>,
        entry: LogEntry,
    ) -> LogRecord {
        LogRecord {
            ts: TS,
            task,
            attempt,
            lane: lane.map(str::to_string),
            entry,
        }
    }

    #[test]
    fn a_session_event_prints_nothing() {
        let session = record(
            Some(1),
            Some(2),
            Some("claude"),
            LogEntry::Harness(HarnessEvent::Session {
                id: "ses_123".into(),
            }),
        );

        assert_eq!(line(&session), None);
    }

    #[test]
    fn a_job_usage_line_carries_its_tokens_cost_and_the_run_total() {
        let mut printer = Printer::default();
        let job = record(
            Some(1),
            Some(1),
            Some("w1"),
            LogEntry::State(StateEvent::JobUsage {
                lane: "w1".into(),
                role: Role::Worker,
                usage: Usage {
                    input: 10,
                    output: 20,
                    cache_read: 5,
                    cache_write: 0,
                    cost_micros: Some(12_300),
                },
                cost_micros: Some(12_300),
                elapsed_ms: None,
            }),
        );
        let unpriced = record(
            Some(1),
            Some(1),
            Some("review"),
            LogEntry::State(StateEvent::JobUsage {
                lane: "review".into(),
                role: Role::Reviewer,
                usage: Usage {
                    input: 1,
                    output: 2,
                    cache_read: 0,
                    cache_write: 0,
                    cost_micros: None,
                },
                cost_micros: None,
                elapsed_ms: None,
            }),
        );

        let first = printer.line(&job).unwrap();
        assert!(
            first.contains("t1 a1 w1 worker usage in 10 out 20 (cache 5 read) $0.01"),
            "{first}"
        );
        assert!(
            first.contains("| run in 10 out 20 (cache 5 read) $0.01"),
            "{first}"
        );

        let second = printer.line(&unpriced).unwrap();
        assert!(second.contains("cost unknown"), "{second}");
        assert!(second.contains("+ 1 job unpriced"), "{second}");
        assert_eq!(printer.totals().unpriced, 1);
    }

    #[test]
    fn a_usage_harness_event_prints_nothing() {
        let usage = record(
            Some(1),
            Some(1),
            Some("w1"),
            LogEntry::Harness(HarnessEvent::Usage(Usage::default())),
        );

        assert_eq!(line(&usage), None);
    }

    #[test]
    fn worker_records_name_the_task_attempt_and_lane() {
        let tool = record(
            Some(1),
            Some(2),
            Some("deepseek"),
            LogEntry::Harness(HarnessEvent::Tool {
                name: "edit".into(),
                detail: "src/http.rs".into(),
            }),
        );
        let failed = record(
            Some(1),
            Some(2),
            Some("deepseek"),
            LogEntry::Outcome(Outcome::Failed {
                kind: FailureKind::Quota,
                message: "balance is empty".into(),
                reset_at: None,
            }),
        );

        assert_eq!(
            line(&tool).unwrap(),
            "20:15:01 t1 a2 deepseek  tool edit src/http.rs"
        );
        assert_eq!(
            line(&failed).unwrap(),
            "20:15:01 t1 a2 deepseek  failed quota: balance is empty"
        );
    }

    #[test]
    fn run_milestones_have_their_own_lines() {
        let plan = record(
            None,
            None,
            None,
            LogEntry::State(StateEvent::Plan {
                tasks: 3,
                titles: vec![],
            }),
        );
        let verdict = record(
            Some(1),
            Some(1),
            None,
            LogEntry::State(StateEvent::Verdict {
                verdict: VerdictKind::Approve,
                summary: String::new(),
                issues: vec![],
            }),
        );
        let paused = record(
            None,
            None,
            None,
            LogEntry::State(StateEvent::Paused {
                reason: PauseReason::NoLane,
                message: "deepseek: quota exhausted".into(),
            }),
        );
        let done = record(
            None,
            None,
            None,
            LogEntry::State(StateEvent::Done {
                branch: "onerig/x".into(),
            }),
        );

        assert_eq!(line(&plan).unwrap(), "20:15:01 plan      3 tasks");
        let one = record(
            None,
            None,
            None,
            LogEntry::State(StateEvent::Plan {
                tasks: 1,
                titles: vec![],
            }),
        );
        assert_eq!(line(&one).unwrap(), "20:15:01 plan      1 task");
        assert_eq!(line(&verdict).unwrap(), "20:15:01 t1 review       approve");
        assert_eq!(
            line(&paused).unwrap(),
            "20:15:01 paused    no_lane: deepseek: quota exhausted"
        );
        assert_eq!(line(&done).unwrap(), "20:15:01 done      branch onerig/x");
        let run = record(
            None,
            None,
            None,
            LogEntry::State(StateEvent::Run {
                run_id: "r1".into(),
                goal: "Add retries".into(),
                branch: "onerig/r1".into(),
            }),
        );
        assert_eq!(line(&run).unwrap(), "20:15:01 run       r1: Add retries");
        let commit = record(
            Some(2),
            None,
            None,
            LogEntry::State(StateEvent::Commit {
                hash: "4c1d2aa".into(),
                title: "Add retries".into(),
            }),
        );
        let failed = record(
            None,
            None,
            None,
            LogEntry::State(StateEvent::Failed {
                message: "the planner failed twice".into(),
            }),
        );
        assert_eq!(
            line(&commit).unwrap(),
            "20:15:01 t2 commit       4c1d2aa Add retries"
        );
        assert_eq!(
            line(&failed).unwrap(),
            "20:15:01 failed    the planner failed twice"
        );
    }

    #[test]
    fn a_check_line_says_passed_failed_or_timed_out() {
        assert_eq!(
            check_text("t1", "cargo test", true, Some(0)),
            "t1 check        passed: cargo test"
        );
        assert_eq!(
            check_text("t1", "cargo test", false, Some(3)),
            "t1 check        failed (exit 3): cargo test"
        );
        assert_eq!(
            check_text("t1", "cargo test", false, None),
            "t1 check        failed (timed out): cargo test"
        );
    }

    #[test]
    fn a_check_record_reaches_the_line_with_its_task() {
        let check = record(
            Some(2),
            None,
            None,
            LogEntry::State(StateEvent::Check {
                command: "make".into(),
                passed: false,
                exit_code: None,
                tail: String::new(),
            }),
        );

        assert_eq!(
            line(&check).unwrap(),
            "20:15:01 t2 check        failed (timed out): make"
        );
    }

    #[test]
    fn a_worktree_command_says_which_one_it_was_and_how_it_ended() {
        let ended = |hook, passed, exit_code| {
            line(&record(
                None,
                None,
                None,
                LogEntry::State(StateEvent::Worktree {
                    hook,
                    command: "make".into(),
                    passed,
                    exit_code,
                    tail: String::new(),
                }),
            ))
            .unwrap()
        };

        assert_eq!(
            ended(WorktreeHook::OnCreate, true, Some(0)),
            "20:15:01 worktree  on_create passed: make"
        );
        assert_eq!(
            ended(WorktreeHook::OnFinish, false, Some(2)),
            "20:15:01 worktree  on_finish failed (exit 2): make"
        );
    }

    #[test]
    fn a_phase_change_prints_nothing() {
        let phase = record(
            None,
            None,
            None,
            LogEntry::State(StateEvent::Phase {
                phase: Phase::Executing,
            }),
        );

        assert_eq!(line(&phase), None);
    }

    #[test]
    fn text_shows_only_its_first_line_cut_to_a_fixed_width() {
        let text = format!("{}\nsecond line", "x".repeat(150));
        let event = record(
            Some(1),
            Some(1),
            Some("w"),
            LogEntry::Harness(HarnessEvent::Text { text }),
        );

        let printed = line(&event).unwrap();

        assert_eq!(
            printed,
            format!("20:15:01 t1 a1 w  {}", "x".repeat(TEXT_WIDTH))
        );
    }

    #[test]
    fn a_blocked_record_names_the_lane_and_the_command() {
        let blocked = record(
            Some(1),
            Some(1),
            Some("w1"),
            LogEntry::Harness(HarnessEvent::Blocked {
                command: "git push".into(),
            }),
        );

        assert_eq!(line(&blocked).unwrap(), "20:15:01 blocked   w1: git push");
    }

    #[test]
    fn lane_decisions_say_what_happened() {
        let exhausted = record(
            Some(1),
            None,
            None,
            LogEntry::Policy(PolicyEvent::LaneExhausted {
                lane: "deepseek".into(),
                until: None,
            }),
        );
        let probe = record(
            None,
            None,
            None,
            LogEntry::Policy(PolicyEvent::Probe {
                lane: "plan".into(),
                ok: false,
                message: "not logged in".into(),
            }),
        );

        assert_eq!(
            line(&exhausted).unwrap(),
            "20:15:01 deepseek  exhausted until resume"
        );
        let quota = record(
            None,
            None,
            None,
            LogEntry::Policy(PolicyEvent::Quota {
                lane: "gemini".into(),
                remaining_fraction: 0.077,
                reset_at: None,
            }),
        );
        assert_eq!(line(&quota).unwrap(), "20:15:01 gemini  quota 8% left");
        assert_eq!(
            line(&probe).unwrap(),
            "20:15:01 probe plan  failed: not logged in"
        );
    }
}
