//! The `second_opinion` lead tool (step 46, slice 2, design section 8.4).

use std::path::Path;

use serde_json::{Value, json};

use crate::catalog;
use crate::config::{Config, HarnessKind, Lane};
use crate::mcp::{Clamp, attach_clamp};
use crate::runner::{HarnessEvent, Job, Outcome, Role, Usage};
use crate::worktree::Git;

use super::args::{OpinionRequest, Stance};
use super::host::cut;
use super::turn::{LeadSession, next_log_seq};
use super::{LeadRuntime, LeadTools, TaskRecord};

const DIFF_CONTEXT_LIMIT: usize = 32 * 1024;

/// Whether two lanes belong to the same vendor (provider), used so
/// `second_opinion` gets a genuinely independent perspective from the lead.
pub(super) fn same_vendor(name: &str, lane: &Lane, lead_name: &str, lead_lane: &Lane) -> bool {
    if lane.harness == HarnessKind::Fake || lead_lane.harness == HarnessKind::Fake {
        return name == lead_name;
    }
    match (catalog::provider_of(lane), catalog::provider_of(lead_lane)) {
        (Some(a), Some(b)) => a == b,
        _ => lane.harness == lead_lane.harness && lane.model == lead_lane.model,
    }
}

/// Determines which lane is currently acting as the lead.
pub(super) fn resolve_lead_lane(
    config: &Config,
    active_lead_lane: Option<&str>,
    session_dir: &Path,
) -> Option<String> {
    active_lead_lane
        .map(str::to_string)
        .or_else(|| LeadSession::read(session_dir).map(|saved| saved.lane))
        .or_else(|| config.roles.lead.first().cloned())
}

/// Picks the candidate reviewer lane(s) for `second_opinion`.
pub(super) fn select_lanes(
    config: &Config,
    lead_lane: Option<&str>,
    requested: Option<&str>,
) -> Result<Vec<String>, String> {
    let lead_info = lead_lane.and_then(|name| config.lanes.get(name).map(|lane| (name, lane)));
    match requested {
        Some(name) => requested_lane(config, lead_info, name),
        None => auto_lanes(config, lead_lane, lead_info),
    }
}

fn requested_lane(
    config: &Config,
    lead_info: Option<(&str, &Lane)>,
    name: &str,
) -> Result<Vec<String>, String> {
    let Some(lane) = config.lanes.get(name) else {
        return Err(format!("second_opinion: there is no lane named {name}"));
    };
    check_lane_usable(name, lane)?;
    if let Some((lead_name, lead_cfg)) = lead_info
        && same_vendor(name, lane, lead_name, lead_cfg)
    {
        return Err(format!(
            "second_opinion: lane {name} uses the same vendor as the lead ({lead_name}); pick another lane or omit lane"
        ));
    }
    Ok(vec![name.to_string()])
}

fn auto_lanes(
    config: &Config,
    lead_lane: Option<&str>,
    lead_info: Option<(&str, &Lane)>,
) -> Result<Vec<String>, String> {
    let candidates: Vec<String> = config
        .roles
        .reviewer
        .iter()
        .filter(|name| lane_fits_auto(config, name, lead_info))
        .cloned()
        .collect();
    if candidates.is_empty() {
        let err = match lead_lane {
            Some(lead_name) => {
                format!("second_opinion: no reviewer lane on another vendor than {lead_name}")
            }
            None => "second_opinion: no reviewer lane is available".to_string(),
        };
        return Err(err);
    }
    Ok(candidates)
}

fn lane_fits_auto(config: &Config, name: &str, lead_info: Option<(&str, &Lane)>) -> bool {
    let Some(lane) = config.lanes.get(name) else {
        return false;
    };
    if lane.is_off() || lane.is_manual() || lane.harness.is_worker_only() {
        return false;
    }
    !lead_info.is_some_and(|(lead_name, lead_cfg)| same_vendor(name, lane, lead_name, lead_cfg))
}

fn check_lane_usable(name: &str, lane: &Lane) -> Result<(), String> {
    if lane.is_off() {
        return Err(format!("second_opinion: lane {name} is off"));
    }
    if lane.is_manual() {
        return Err(format!("second_opinion: lane {name} is manual"));
    }
    if lane.harness.is_worker_only() {
        return Err(format!(
            "second_opinion: lane {name} is a {} lane and cannot review",
            lane.harness.name()
        ));
    }
    Ok(())
}

/// Formats task metadata and commit diff (truncated at 32 KiB) for the reviewer prompt.
pub(super) fn task_context(repo: &Path, task: &TaskRecord) -> (String, Option<Clamp>) {
    let mut out = format!(
        "Task: {} ({}) — {}\nState: {}\n",
        task.id,
        task.title,
        if task.branch.is_empty() {
            "no branch"
        } else {
            &task.branch
        },
        task.state.name()
    );
    if let Some(review) = &task.review {
        out.push_str(&format!(
            "Last review: {} — {}\n",
            review.verdict, review.summary
        ));
    }
    if !task.diffstat.is_empty() {
        out.push_str(&format!("Diffstat:\n{}\n", task.diffstat));
    }
    let mut clamp = None;
    if let Some(commit) = task.commit.as_deref().filter(|hash| !hash.is_empty())
        && let Ok(diff) = Git::new().show_commit(repo, commit)
    {
        if diff.diff.len() > DIFF_CONTEXT_LIMIT {
            clamp = Some(Clamp::bytes(
                "task_diff",
                diff.diff.len(),
                DIFF_CONTEXT_LIMIT,
            ));
        }
        out.push_str(&format!(
            "Commit {commit} diff:\n{}\n",
            cut(&diff.diff, DIFF_CONTEXT_LIMIT)
        ));
    }
    (out, clamp)
}

/// Builds the read-only reviewer prompt with optional stance and task context.
pub(super) fn build_prompt(question: &str, stance: Stance, task_ctx: Option<&str>) -> String {
    let stance_line = match stance {
        Stance::Neutral => "Give a balanced, candid second opinion.",
        Stance::For => {
            "Argue the strongest case FOR the proposed approach, noting key risks briefly."
        }
        Stance::Against => {
            "Argue the strongest case AGAINST the proposed approach, highlighting concrete flaws and alternatives."
        }
    };
    let mut out = format!(
        "From onerig, not from a person. This is a read-only second opinion request; answer in plain text and do not edit files.\n\n\
         Stance: {stance_line}\n\n\
         # Question\n{}\n",
        question.trim()
    );
    if let Some(ctx) = task_ctx.filter(|text| !text.trim().is_empty()) {
        out.push_str("\n# Task context\n");
        out.push_str(ctx);
    }
    out
}

fn optional_task_context(
    repo: &Path,
    task: Option<&TaskRecord>,
) -> (Option<String>, Option<Clamp>) {
    match task {
        Some(record) => {
            let (text, clamp) = task_context(repo, record);
            (Some(text), clamp)
        }
        None => (None, None),
    }
}

/// Runs a read-only reviewer job without holding `LeadTools`'s lock.
pub(super) fn run_opinion(
    runtime: &LeadRuntime,
    stop_tools: &LeadTools,
    lead_lane: Option<&str>,
    req: OpinionRequest,
    task: Option<TaskRecord>,
) -> Result<Value, String> {
    check_not_stopping(runtime, stop_tools)?;
    let lanes = select_lanes(&runtime.config, lead_lane, req.lane.as_deref())?;
    let (ctx, clamp) = optional_task_context(&runtime.repo, task.as_ref());
    let prompt = build_prompt(&req.question, req.stance, ctx.as_deref());
    let mut runner = make_opinion_runner(runtime)?;
    let mut last = "no reviewer lane answered".to_string();
    for lane in lanes {
        check_not_stopping(runtime, stop_tools)?;
        match run_one_opinion(runtime, stop_tools, &mut *runner, &lane, &prompt) {
            Outcome::Done { text, .. } => {
                let mut out = json!({ "lane": lane, "answer": text });
                attach_clamp(&mut out, clamp);
                return Ok(out);
            }
            Outcome::Failed { message, .. } => last = message,
        }
    }
    Err(format!("second_opinion: {last}"))
}

fn check_not_stopping(runtime: &LeadRuntime, stop_tools: &LeadTools) -> Result<(), String> {
    if runtime.stop.is_set() || stop_tools.stopping() {
        return Err("second_opinion: stopping".to_string());
    }
    Ok(())
}

fn make_opinion_runner(
    runtime: &LeadRuntime,
) -> Result<Box<dyn crate::runner::Runner + Send>, String> {
    let factory = runtime
        .make_runner
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    factory(&runtime.config)
        .ok_or_else(|| "second_opinion: cannot build reviewer lanes".to_string())
}

fn run_one_opinion(
    runtime: &LeadRuntime,
    stop_tools: &LeadTools,
    runner: &mut dyn crate::runner::Runner,
    lane: &str,
    prompt: &str,
) -> Outcome {
    let seq = next_log_seq(&runtime.session_dir, "raw-opinion-");
    let job = Job {
        role: Role::Reviewer,
        prompt: prompt.to_string(),
        cwd: runtime.repo.clone(),
        run_dir: runtime.session_dir.clone(),
        raw_log: runtime.session_dir.join(format!("raw-opinion-{seq}.log")),
        schema: None,
        resume: None,
        persist: false,
        yolo: false,
    };
    let mut usage = Usage::default();
    let mut collect = |event: HarnessEvent| {
        if let HarnessEvent::Usage(reported) = event {
            usage.add(reported);
        }
    };
    let outcome = runner.run(lane, &job, &mut |_| {}, &mut collect);
    if usage.tokens() > 0 {
        stop_tools.record_lead_tokens(usage.tokens());
    }
    outcome
}
