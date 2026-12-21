//! Conversation formatting for transcript entries and run log records
//! (design section 8).

use onerig_core::plan::{Plan, VerdictKind};
use onerig_core::runner::HarnessEvent;
use onerig_core::session::TranscriptEntry;
use onerig_core::store::{LogEntry, LogRecord, PauseReason, PolicyEvent, StateEvent};

/// What the phone hears about a failed turn: onerig's own timeout words
/// (`no output for …`, `still running after …`) travel with the message; the
/// rest stays generic because a harness's error can carry its own output.
pub(crate) fn turn_failure_line(who: &str, error: &str) -> String {
    if error.starts_with("no output for ") || error.starts_with("still running after ") {
        format!("{who} turn failed: {error}")
    } else {
        format!("{who} turn failed. See the terminal for details.")
    }
}

/// The meter one finished job adds to the conversation: what it cost in
/// context, tokens and time, as the harness reported it (the Freehand idea,
/// `docs/designs/inspirations/freehand.md` section 3.1). Compact enough for
/// one row, and quiet enough to print after every job.
fn meter_line(
    lane: &str,
    role: onerig_core::runner::Role,
    usage: &onerig_core::runner::Usage,
    cost_micros: Option<u64>,
    elapsed_ms: Option<u64>,
) -> String {
    let role = match role {
        onerig_core::runner::Role::Lead => "lead",
        onerig_core::runner::Role::Planner => "planner",
        onerig_core::runner::Role::Worker => "worker",
        onerig_core::runner::Role::Reviewer => "reviewer",
    };
    let context = usage
        .input
        .saturating_add(usage.cache_read)
        .saturating_add(usage.cache_write);
    format!(
        "onerig  ⏱ {role} {lane} · ctx {}{}",
        tokens(context),
        meter_tail(usage, cost_micros, elapsed_ms)
    )
}

/// A chat planner turn's meter row. One row per *turn*, not per request: a
/// lane that fails over or retries spends several jobs, so it says how many
/// and leaves the context size out, which is a per-request number.
pub fn turn_meter_line(
    role: &str,
    usage: &onerig_core::runner::Usage,
    cost_micros: Option<u64>,
    elapsed_ms: Option<u64>,
    jobs: usize,
) -> String {
    let jobs = match jobs {
        0 | 1 => String::new(),
        n => format!(" ({n} jobs)"),
    };
    format!(
        "⏱ {role}{jobs}{}",
        meter_tail(usage, cost_micros, elapsed_ms)
    )
}

/// ` · in 8.1k out 1.2k (cache 6.0k read) · $0.04 · 12.4s`.
fn meter_tail(
    usage: &onerig_core::runner::Usage,
    cost_micros: Option<u64>,
    elapsed_ms: Option<u64>,
) -> String {
    let mut text = format!(" · in {} out {}", tokens(usage.input), tokens(usage.output));
    if usage.cache_read > 0 {
        text.push_str(&format!(" (cache {} read)", tokens(usage.cache_read)));
    }
    text.push_str(&match cost_micros {
        Some(micros) => format!(" · {}", onerig_core::store::money(micros)),
        None => " · unpriced".to_string(),
    });
    if let Some(ms) = elapsed_ms {
        text.push_str(&format!(" · {}", seconds(ms)));
    }
    text
}

/// `950`, `12.4k`, `1.1M`: a token count as one row can carry it.
fn tokens(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..1_000_000 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.2}M", count as f64 / 1_000_000.0),
    }
}

/// `900ms`, `12.4s`, `2m 05s`.
fn seconds(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        format!("{}m {:02}s", ms / 60_000, (ms % 60_000) / 1_000)
    }
}

/// Formats one transcript record into display lines. `auto` is why a plan the
/// entry proposes runs without `/go` (yolo is on, or the tab is answering a
/// delegated ask); the line that would tell the owner to type `/go` says so
/// instead.
pub fn format_transcript_entry(entry: &TranscriptEntry, auto: Option<&str>) -> Vec<String> {
    match entry {
        TranscriptEntry::Owner { text, btw, remote } => {
            let head = if *remote {
                "you (remote)"
            } else if *btw {
                "owner → planner (btw)"
            } else {
                "owner → planner"
            };
            labelled_lines(head, text)
        }
        TranscriptEntry::Planner { text, plan, btw } => {
            let head = if *btw {
                "planner → owner (btw)"
            } else {
                "planner → owner"
            };
            let mut out = labelled_lines(head, text);
            if let Some(proposal) = plan {
                out.push(format!("  proposed plan: {}", proposal.goal));
                if let Some(branch) = &proposal.plan.branch {
                    out.push(format!("    on branch {branch}"));
                }
                for (i, task) in proposal.plan.tasks.iter().enumerate() {
                    out.push(format!("    t{}: {}", i + 1, task.title));
                }
                match auto {
                    Some(reason) => out.push(format!("  runs automatically ({reason})")),
                    None => out
                        .push("  type /go to approve and start, or keep chatting to revise".into()),
                }
            }
            out
        }
        TranscriptEntry::Run { .. } => Vec::new(),
        TranscriptEntry::System { text } => text.lines().map(|l| format!("onerig  {l}")).collect(),
    }
}

fn labelled_lines(head: &str, body: &str) -> Vec<String> {
    let mut lines = body.lines();
    let Some(first) = lines.next() else {
        return vec![format!("{head}:")];
    };
    let mut out = vec![format!("{head}: {first}")];
    out.extend(lines.map(|l| format!("  {l}")));
    out
}

#[derive(Debug, Default)]
pub struct LogFormatter {
    task_titles: Vec<String>,
    task_from_owner: Vec<bool>,
}

impl LogFormatter {
    pub fn load_plan(&mut self, plan: &Plan) {
        self.task_titles = plan.tasks.iter().map(|t| t.title.clone()).collect();
        self.task_from_owner = plan.tasks.iter().map(|t| t.from_owner).collect();
    }

    pub fn format(&mut self, record: &LogRecord) -> Vec<String> {
        match &record.entry {
            LogEntry::State(event) => self.format_state(event),
            LogEntry::Policy(event) => self.format_policy(record, event),
            LogEntry::Harness(HarnessEvent::Tool { name, detail }) => {
                let lane = record.lane.as_deref().unwrap_or("?");
                vec![format!("  {lane}  {name} {detail}")]
            }
            LogEntry::Harness(HarnessEvent::Blocked { command }) => {
                let lane = record.lane.as_deref().unwrap_or("?");
                vec![format!("onerig  blocked {lane}: {command}")]
            }
            LogEntry::Harness(_) | LogEntry::Outcome(_) => Vec::new(),
        }
    }

    fn format_state(&mut self, event: &StateEvent) -> Vec<String> {
        match event {
            StateEvent::Run { run_id, goal, .. } => vec![format!("onerig  run {run_id}: {goal}")],
            StateEvent::Plan { tasks, titles } => self.record_plan(*tasks, titles),
            StateEvent::Verdict {
                verdict, summary, ..
            } => vec![format_verdict(*verdict, summary)],
            StateEvent::Commit { hash, title } => vec![format!("onerig  commit {hash} {title}")],
            StateEvent::Check { .. } | StateEvent::Worktree { .. } => format_own_command(event),
            StateEvent::Paused { .. } | StateEvent::Failed { .. } | StateEvent::Done { .. } => {
                format_end(event)
            }
            StateEvent::Phase { .. } => Vec::new(),
            StateEvent::JobUsage {
                lane,
                role,
                usage,
                cost_micros,
                elapsed_ms,
            } => vec![meter_line(lane, *role, usage, *cost_micros, *elapsed_ms)],
        }
    }

    fn record_plan(&mut self, tasks: usize, titles: &[String]) -> Vec<String> {
        self.task_titles = titles.to_vec();
        if self.task_from_owner.len() != tasks {
            self.task_from_owner = vec![false; tasks];
        }
        vec![format!("onerig  plan: {tasks} tasks")]
    }

    fn format_policy(&self, record: &LogRecord, event: &PolicyEvent) -> Vec<String> {
        match event {
            PolicyEvent::LaneSelected { lane, .. } => {
                let num = record.task.unwrap_or(1);
                let idx = num.saturating_sub(1);
                let title = self
                    .task_titles
                    .get(idx)
                    .map(String::as_str)
                    .unwrap_or("task");
                let from_owner = self.task_from_owner.get(idx).copied().unwrap_or(false);
                let (who, tag) = if from_owner {
                    ("owner", "owner")
                } else {
                    ("planner", "agent")
                };
                vec![format!("{who} → {lane} [{tag}] t{num} {title}")]
            }
            PolicyEvent::LaneExhausted { lane, .. } => {
                vec![format!("onerig  {lane} out of quota")]
            }
            PolicyEvent::Handover { path } => {
                let lane = record.lane.as_deref().unwrap_or("?");
                vec![format!("onerig  {lane} hand-over → {}", path.display())]
            }
            PolicyEvent::Memory { message } => vec![format!("onerig  {message}")],
            PolicyEvent::OwnBranch { branch, reason } => vec![format!(
                "onerig  {reason}, so this run works on branch {branch} in a worktree of its own"
            )],
            PolicyEvent::Kibitz {
                lane,
                lines: Some(count),
                ..
            } => vec![format!(
                "onerig  kibitzer {lane}: {count} line(s) for this task"
            )],
            PolicyEvent::Kibitz {
                lane,
                skipped: Some(reason),
                ..
            } => vec![format!("onerig  kibitzer {lane} skipped: {reason}")],
            PolicyEvent::Kibitz { .. } => Vec::new(),
            PolicyEvent::Rewound { to_task, dropped } => vec![format!(
                "onerig  rewound to task {to_task} ({} commit(s) dropped)",
                dropped.len()
            )],
            PolicyEvent::Quota { .. }
            | PolicyEvent::Probe { .. }
            | PolicyEvent::LaneSkipped { .. }
            | PolicyEvent::Resumed { .. } => Vec::new(),
        }
    }
}

/// The lines a run's end leaves: paused, failed or done.
fn format_end(event: &StateEvent) -> Vec<String> {
    match event {
        StateEvent::Paused { reason, message } => first_and_rest(
            &format!("onerig  paused ({})", pause_reason_word(*reason)),
            message,
        ),
        StateEvent::Failed { message } => first_and_rest("onerig  failed", message),
        StateEvent::Done { branch } => vec![crate::plain::format_done(
            "onerig  done",
            "onerig  done: branch",
            branch,
        )],
        _ => Vec::new(),
    }
}

fn format_verdict(verdict: VerdictKind, summary: &str) -> String {
    let word = match verdict {
        VerdictKind::Approve => "approve",
        VerdictKind::Revise => "revise",
    };
    format!("reviewer → owner  {word}: {summary}")
}

/// The line for one of the owner's own commands: a check or a `[worktree]` one.
fn format_own_command(event: &StateEvent) -> Vec<String> {
    match event {
        StateEvent::Check {
            command,
            passed,
            exit_code,
            ..
        } => vec![format_command("check", command, *passed, *exit_code)],
        StateEvent::Worktree {
            hook,
            command,
            passed,
            exit_code,
            ..
        } => {
            let name = format!("worktree {}", crate::plain::word(hook));
            vec![format_command(&name, command, *passed, *exit_code)]
        }
        _ => Vec::new(),
    }
}

fn format_command(name: &str, command: &str, passed: bool, exit_code: Option<i32>) -> String {
    let status = crate::plain::ending(passed, exit_code);
    format!("onerig  {name} {status}: {command}")
}

fn first_and_rest(prefix: &str, message: &str) -> Vec<String> {
    let mut lines = message.lines();
    let first = lines.next().unwrap_or_default();
    let mut out = vec![format!("{prefix}: {first}")];
    out.extend(lines.map(|l| format!("  {l}")));
    out
}

pub(crate) fn pause_reason_word(reason: PauseReason) -> &'static str {
    match reason {
        PauseReason::NoLane => "no_lane",
        PauseReason::Handover => "handover",
        PauseReason::Quota => "quota",
        PauseReason::Auth => "auth",
        PauseReason::AttemptsExhausted => "attempts_exhausted",
        PauseReason::JobFailed => "job_failed",
        PauseReason::GitError => "git_error",
        PauseReason::Interrupted => "interrupted",
        PauseReason::CostLimit => "cost_limit",
        PauseReason::Rewound => "rewound",
        PauseReason::Stuck => "stuck",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::plan::Task;
    use onerig_core::turn::Proposal;

    #[test]
    fn a_finished_job_writes_one_meter_line_with_its_context_cost_and_time() {
        let record = LogRecord {
            ts: 0,
            task: Some(2),
            attempt: Some(1),
            lane: Some("w1".into()),
            entry: LogEntry::State(StateEvent::JobUsage {
                lane: "w1".into(),
                role: onerig_core::runner::Role::Worker,
                usage: onerig_core::runner::Usage {
                    input: 8_100,
                    output: 1_240,
                    cache_read: 6_000,
                    cache_write: 500,
                    cost_micros: Some(41_000),
                },
                cost_micros: Some(41_000),
                elapsed_ms: Some(12_400),
            }),
        };

        let lines = LogFormatter::default().format(&record);

        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(
            lines[0],
            "onerig  ⏱ worker w1 · ctx 14.6k · in 8.1k out 1.2k (cache 6.0k read) · $0.04 · 12.4s"
        );
    }

    #[test]
    fn a_meter_line_without_a_cost_or_a_time_still_reads() {
        let record = LogRecord {
            ts: 0,
            task: None,
            attempt: None,
            lane: Some("plan".into()),
            entry: LogEntry::State(StateEvent::JobUsage {
                lane: "plan".into(),
                role: onerig_core::runner::Role::Planner,
                usage: onerig_core::runner::Usage {
                    input: 950,
                    output: 0,
                    cache_read: 0,
                    cache_write: 0,
                    cost_micros: None,
                },
                cost_micros: None,
                elapsed_ms: None,
            }),
        };

        assert_eq!(
            LogFormatter::default().format(&record)[0],
            "onerig  ⏱ planner plan · ctx 950 · in 950 out 0 · unpriced"
        );
    }

    #[test]
    fn a_chat_turn_row_names_its_jobs_instead_of_a_context() {
        let usage = onerig_core::runner::Usage {
            input: 26_824,
            output: 1_032,
            cache_read: 69_248,
            cache_write: 0,
            cost_micros: Some(0),
        };

        assert_eq!(
            turn_meter_line("planner", &usage, Some(0), Some(31_500), 1),
            "⏱ planner · in 26.8k out 1.0k (cache 69.2k read) · $0.00 · 31.5s"
        );
        assert_eq!(
            turn_meter_line("planner", &usage, Some(0), Some(31_500), 3),
            "⏱ planner (3 jobs) · in 26.8k out 1.0k (cache 69.2k read) · $0.00 · 31.5s"
        );
    }

    #[test]
    fn big_token_counts_are_shortened_for_one_row() {
        assert_eq!(tokens(0), "0");
        assert_eq!(tokens(999), "999");
        assert_eq!(tokens(1_000), "1.0k");
        assert_eq!(tokens(1_111_111), "1.11M");
        assert_eq!(seconds(900), "900ms");
        assert_eq!(seconds(12_400), "12.4s");
        assert_eq!(seconds(125_000), "2m 05s");
    }

    #[test]
    fn transcript_formatting_marks_btw_and_proposals() {
        let owner_btw = TranscriptEntry::Owner {
            text: "status?".into(),
            btw: true,
            remote: false,
        };
        let proposal = TranscriptEntry::Planner {
            text: "Ready.".into(),
            plan: Some(Proposal {
                goal: "Add sub".into(),
                plan: Plan {
                    branch: None,
                    tasks: vec![Task {
                        id: "t1".into(),
                        title: "Add subtract".into(),
                        instructions: "do".into(),
                        acceptance: vec!["ok".into()],
                        lane: None,
                        from_owner: false,
                    }],
                },
            }),
            btw: false,
        };

        assert_eq!(
            format_transcript_entry(&owner_btw, None),
            ["owner → planner (btw): status?"]
        );
        let lines = format_transcript_entry(&proposal, None);
        assert!(lines[0] == "planner → owner: Ready.");
        assert!(lines.iter().any(|l| l.contains("t1: Add subtract")));
        assert!(lines.iter().any(|l| l.contains("/go")));

        // A plan that runs on its own does not tell the owner to type /go.
        let auto = format_transcript_entry(&proposal, Some("yolo is on"));
        assert!(
            auto.iter()
                .any(|l| l == "  runs automatically (yolo is on)")
        );
        assert!(!auto.iter().any(|l| l.contains("/go")), "{auto:?}");
    }

    #[test]
    fn a_proposal_that_names_a_branch_says_so() {
        let mut plan = onerig_core::plan::owner_plan("w1", "write a").unwrap();
        plan.branch = Some("feat/api".into());
        let entry = TranscriptEntry::Planner {
            text: "Ready.".into(),
            plan: Some(Proposal {
                goal: "Add sub".into(),
                plan,
            }),
            btw: false,
        };

        let lines = format_transcript_entry(&entry, None);

        assert_eq!(lines[2], "    on branch feat/api", "{lines:?}");
    }

    #[test]
    fn log_formatter_labels_owner_and_planner_tasks_commits_and_done() {
        let mut fmt = LogFormatter::default();
        fmt.load_plan(&Plan {
            branch: None,
            tasks: vec![Task {
                id: "owner-1".into(),
                title: "Fix README".into(),
                instructions: "Fix".into(),
                acceptance: vec!["ok".into()],
                lane: Some("w1".into()),
                from_owner: true,
            }],
        });
        let rec = |task, lane: Option<&str>, entry| LogRecord {
            ts: 1,
            task,
            attempt: Some(1),
            lane: lane.map(str::to_string),
            entry,
        };

        assert_eq!(
            fmt.format(&rec(
                Some(1),
                Some("w1"),
                LogEntry::Policy(PolicyEvent::LaneSelected {
                    lane: "w1".into(),
                    manual: false,
                    routing: None
                })
            )),
            ["owner → w1 [owner] t1 Fix README"]
        );
        assert_eq!(
            fmt.format(&rec(
                Some(1),
                Some("w1"),
                LogEntry::Harness(HarnessEvent::Tool {
                    name: "edit".into(),
                    detail: "README.md".into()
                })
            )),
            ["  w1  edit README.md"]
        );
        assert_eq!(
            fmt.format(&rec(
                None,
                None,
                LogEntry::State(StateEvent::Done {
                    branch: "onerig/r1".into()
                })
            )),
            ["onerig  done: branch onerig/r1"]
        );
    }

    #[test]
    fn a_blocked_event_names_the_lane_and_the_command() {
        let mut fmt = LogFormatter::default();
        let record = LogRecord {
            ts: 1,
            task: Some(1),
            attempt: Some(1),
            lane: Some("w1".into()),
            entry: LogEntry::Harness(HarnessEvent::Blocked {
                command: "git push".into(),
            }),
        };

        assert_eq!(fmt.format(&record), ["onerig  blocked w1: git push"]);
    }

    #[test]
    fn format_covers_verdicts_pauses_failures_and_handover() {
        let mut fmt = LogFormatter::default();
        let rec = |lane: Option<&str>, entry| LogRecord {
            ts: 1,
            task: Some(1),
            attempt: Some(1),
            lane: lane.map(str::to_string),
            entry,
        };
        assert_eq!(
            fmt.format(&rec(
                Some("review"),
                LogEntry::State(StateEvent::Verdict {
                    verdict: VerdictKind::Revise,
                    summary: "missing test".into(),
                    issues: vec![],
                })
            )),
            ["reviewer → owner  revise: missing test"]
        );
        assert_eq!(
            fmt.format(&rec(
                None,
                LogEntry::State(StateEvent::Failed {
                    message: "line1\nline2".into(),
                })
            )),
            ["onerig  failed: line1", "  line2"]
        );
        for (reason, expected) in [
            (PauseReason::NoLane, "no_lane"),
            (PauseReason::Handover, "handover"),
            (PauseReason::Quota, "quota"),
            (PauseReason::Auth, "auth"),
            (PauseReason::AttemptsExhausted, "attempts_exhausted"),
            (PauseReason::JobFailed, "job_failed"),
            (PauseReason::GitError, "git_error"),
            (PauseReason::Interrupted, "interrupted"),
        ] {
            let lines = fmt.format(&rec(
                None,
                LogEntry::State(StateEvent::Paused {
                    reason,
                    message: "stop".into(),
                }),
            ));
            assert!(lines[0].contains(expected));
        }
        assert_eq!(
            fmt.format(&rec(
                Some("w1"),
                LogEntry::Policy(PolicyEvent::LaneExhausted {
                    lane: "w1".into(),
                    until: None,
                })
            )),
            ["onerig  w1 out of quota"]
        );
        assert_eq!(
            fmt.format(&rec(
                Some("gemini"),
                LogEntry::Policy(PolicyEvent::Handover {
                    path: std::path::PathBuf::from("/tmp/h.md"),
                })
            )),
            ["onerig  gemini hand-over → /tmp/h.md"]
        );
    }

    #[test]
    fn a_check_line_says_passed_failed_or_timed_out() {
        assert_eq!(
            format_command("check", "cargo test", true, Some(0)),
            "onerig  check passed: cargo test"
        );
        assert_eq!(
            format_command("check", "cargo test", false, Some(3)),
            "onerig  check failed (exit 3): cargo test"
        );
        assert_eq!(
            format_command("check", "cargo test", false, None),
            "onerig  check failed (timed out): cargo test"
        );
    }

    #[test]
    fn a_check_record_is_formatted_through_its_state_arm() {
        let mut fmt = LogFormatter::default();
        let record = LogRecord {
            ts: 1,
            task: Some(1),
            attempt: Some(1),
            lane: None,
            entry: LogEntry::State(StateEvent::Check {
                command: "make".into(),
                passed: false,
                exit_code: Some(2),
                tail: String::new(),
            }),
        };

        assert_eq!(fmt.format(&record), ["onerig  check failed (exit 2): make"]);
    }

    #[test]
    fn a_worktree_command_is_formatted_with_its_own_name() {
        let record = LogRecord {
            ts: 0,
            task: Some(1),
            attempt: None,
            lane: None,
            entry: LogEntry::State(StateEvent::Worktree {
                hook: onerig_core::store::WorktreeHook::OnCreate,
                command: "pnpm install".into(),
                passed: true,
                exit_code: Some(0),
                tail: String::new(),
            }),
        };

        assert_eq!(
            LogFormatter::default().format(&record),
            ["onerig  worktree on_create passed: pnpm install"]
        );
    }
}
