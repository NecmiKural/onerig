//! The `status` lead tool (step 46, slice 2, design section 8.5).

use serde_json::{Value, json};

use crate::config::{Config, Lane, WorkMode};
use crate::{budget, gateway, quota};

use super::{Inner, TaskRecord};

/// Builds the JSON payload returned by `status()`.
pub(super) fn build_status(inner: &Inner, now_ms: u64) -> Value {
    let (mode, lead_chain, lanes) = match &inner.runtime {
        Some(runtime) => (
            mode_name(runtime.config.run.mode),
            runtime.config.roles.lead.clone(),
            lanes_json(&runtime.config, &runtime.data_home, now_ms),
        ),
        None => ("lead", Vec::new(), Vec::new()),
    };
    let delegations_left = if inner.limits.delegations == usize::MAX {
        Value::Null
    } else {
        json!(
            inner
                .limits
                .delegations
                .saturating_sub(inner.used_delegations)
        )
    };
    let tasks: Vec<Value> = inner
        .tasks
        .values()
        .map(TaskRecord::status_result)
        .collect();
    json!({
        "mode": mode,
        "lead_chain": lead_chain,
        "delegations_left": delegations_left,
        "tasks": tasks,
        "lanes": lanes,
    })
}

fn mode_name(mode: WorkMode) -> &'static str {
    match mode {
        WorkMode::Lead => "lead",
        WorkMode::Pipeline => "pipeline",
    }
}

fn lanes_json(config: &Config, data_home: &std::path::Path, now_ms: u64) -> Vec<Value> {
    let store = quota::QuotaStore::read(data_home);
    let view = gateway::View::read(data_home, now_ms);
    config
        .lanes
        .iter()
        .map(|(name, lane)| lane_row(config, name, lane, data_home, &store, &view, now_ms))
        .collect()
}

fn lane_row(
    config: &Config,
    name: &str,
    lane: &Lane,
    data_home: &std::path::Path,
    store: &quota::QuotaStore,
    view: &gateway::View,
    now_ms: u64,
) -> Value {
    let roles = roles_for(config, name);
    let status = if lane.is_off() {
        "off"
    } else if lane.is_manual() {
        "manual"
    } else {
        "ready"
    };
    let quota_text = view.panel_text(lane, now_ms).or_else(|| {
        quota::current_for_lane(lane, store, view, now_ms)
            .map(|(report, _)| quota::panel_text(&report))
    });
    let budget_text = budget::panel_text(data_home, name, lane, now_ms);
    json!({
        "name": name,
        "harness": lane.harness.name(),
        "model": lane.model,
        "roles": roles,
        "status": status,
        "quota": quota_text,
        "budget": budget_text,
    })
}

fn roles_for(config: &Config, name: &str) -> Vec<&'static str> {
    let target = name.to_string();
    [
        ("lead", &config.roles.lead),
        ("planner", &config.roles.planner),
        ("reviewer", &config.roles.reviewer),
        ("worker", &config.roles.worker),
    ]
    .into_iter()
    .filter(|(_, chain)| chain.contains(&target))
    .map(|(role, _)| role)
    .collect()
}
