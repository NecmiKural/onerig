//! Who is doing what in a tab, for the web village (docs/designs/village.md).

use super::state::{Chat, PanelLane, RunPanel};
use crate::remote::web::VillageAgent;
use onerig_core::turn::TaskMark;

/// The status of a lane the panel does not show (lead lanes are never in it).
const NO_STATUS: &str = "…";
const EXHAUSTED: &str = "exhausted";
const SPENT: &str = "0% left";
const FAILED: &str = "failed";
const OFF: &str = "off";

/// What a tab is doing, as the mapping reads it.
pub(super) struct Activity<'a> {
    pub lanes: &'a [PanelLane],
    pub run: Option<&'a RunPanel>,
    pub busy: Option<&'a str>,
    pub side: bool,
    pub question: bool,
    pub plan_waiting: bool,
}

impl<'a> Activity<'a> {
    pub(super) fn of(chat: &'a Chat) -> Self {
        Self {
            lanes: &chat.lanes,
            run: chat.active_run.as_ref(),
            busy: chat.main_busy.as_deref(),
            side: chat.side_busy,
            question: chat.pending_question.is_some(),
            plan_waiting: chat.waiting_plan.is_some(),
        }
    }
}

/// The role chains: `lead` is `Some` only in lead mode with a lane that can lead.
pub(super) struct Chains<'a> {
    pub lead: Option<&'a [String]>,
    pub planner: &'a [String],
    pub worker: &'a [String],
    pub reviewer: &'a [String],
}

/// One agent the tab has, before its state is known.
struct Slot<'a> {
    role: &'static str,
    lane: &'a str,
}

/// The agent a rule picked, the state it gives, and whether it takes the task.
struct Selection {
    index: usize,
    state: &'static str,
    task: bool,
}

pub(super) fn agents(
    activity: &Activity,
    chains: &Chains,
    harness: &dyn Fn(&str) -> &'static str,
) -> Vec<VillageAgent> {
    let slots = slots(activity, chains);
    let selection = active(activity, &slots);
    slots
        .iter()
        .enumerate()
        .map(|(index, slot)| agent(activity, slot, harness, selection.as_ref(), index))
        .collect()
}

/// The agents in order: lead, planner, every worker not off, reviewer.
fn slots<'a>(activity: &Activity, chains: &Chains<'a>) -> Vec<Slot<'a>> {
    let mut slots = Vec::new();
    if let Some(lead) = chains.lead.and_then(|chain| pick(chain, activity.lanes)) {
        slots.push(Slot {
            role: "lead",
            lane: lead,
        });
    }
    if let Some(planner) = pick(chains.planner, activity.lanes) {
        slots.push(Slot {
            role: "planner",
            lane: planner,
        });
    }
    for lane in chains.worker {
        if status_of(activity.lanes, lane) != OFF {
            slots.push(Slot {
                role: "worker",
                lane,
            });
        }
    }
    if let Some(reviewer) = pick(chains.reviewer, activity.lanes) {
        slots.push(Slot {
            role: "reviewer",
            lane: reviewer,
        });
    }
    slots
}

fn agent(
    activity: &Activity,
    slot: &Slot,
    harness: &dyn Fn(&str) -> &'static str,
    selection: Option<&Selection>,
    index: usize,
) -> VillageAgent {
    let row = row_of(activity.lanes, slot.lane);
    let status = row.map_or(NO_STATUS, |row| row.status.as_str());
    let active = selection.filter(|selection| selection.index == index);
    let task = if active.is_some_and(|selection| selection.task) {
        task_text(activity.run)
    } else {
        None
    };
    VillageAgent {
        role: slot.role,
        lane: slot.lane.to_string(),
        harness: harness(slot.lane),
        state: active.map_or_else(|| base_state(status), |selection| selection.state),
        task,
        quota: quota_line(row, status),
    }
}

/// The one agent doing something, by the first rule that names an existing
/// agent. A rule that names a missing agent stops the search, as the caller
/// reads `None` and every agent keeps its base state.
fn active(activity: &Activity, slots: &[Slot]) -> Option<Selection> {
    if activity.question {
        return selection(
            index_of(slots, "lead").or_else(|| index_of(slots, "planner")),
            "waiting_for_owner",
            false,
        );
    }
    if let Some(selected) = running(activity, slots) {
        return selected;
    }
    if let Some(selected) = busy(activity, slots) {
        return selected;
    }
    if activity.plan_waiting {
        return selection(index_of(slots, "planner"), "waiting_for_owner", false);
    }
    ended(activity, slots)
}

/// The run's phase when it is one of the working phases; the outer `Some`
/// means the rule matched even if no agent fills its slot.
fn running(activity: &Activity, slots: &[Slot]) -> Option<Option<Selection>> {
    let run = activity.run?;
    let phase = run.phase.as_deref()?;
    let selected = match phase {
        "planning" => selection(index_of(slots, "planner"), "working", true),
        "executing" => selection(worker_index(slots, run.lane.as_deref()), "working", true),
        "reviewing" => selection(index_of(slots, "reviewer"), "working", true),
        _ => return None,
    };
    Some(selected)
}

/// The busy label or the side turn when it names an agent; the outer `Some`
/// means the rule matched, so a missing lead does not fall through.
fn busy(activity: &Activity, slots: &[Slot]) -> Option<Option<Selection>> {
    match activity.busy {
        Some("lead") => Some(selection(index_of(slots, "lead"), "working", false)),
        Some("planner") => Some(selection(index_of(slots, "planner"), "working", false)),
        _ if activity.side => Some(selection(index_of(slots, "planner"), "working", false)),
        _ => None,
    }
}

/// A paused or failed run keeps its worker; `None` for any other phase.
fn ended(activity: &Activity, slots: &[Slot]) -> Option<Selection> {
    let run = activity.run?;
    let phase = run.phase.as_deref()?;
    let index = worker_index(slots, run.lane.as_deref())?;
    let state = ended_state(phase, status_of(activity.lanes, slots[index].lane))?;
    Some(Selection {
        index,
        state,
        task: true,
    })
}

fn ended_state(phase: &str, status: &str) -> Option<&'static str> {
    match phase {
        "paused" if base_state(status) == "out_of_quota" => Some("out_of_quota"),
        "paused" => Some("waiting_for_owner"),
        "failed" => Some("failed"),
        _ => None,
    }
}

fn selection(index: Option<usize>, state: &'static str, task: bool) -> Option<Selection> {
    index.map(|index| Selection { index, state, task })
}

fn index_of(slots: &[Slot], role: &str) -> Option<usize> {
    slots.iter().position(|slot| slot.role == role)
}

fn worker_index(slots: &[Slot], lane: Option<&str>) -> Option<usize> {
    let lane = lane?;
    slots
        .iter()
        .position(|slot| slot.role == "worker" && slot.lane == lane)
}

fn row_of<'a>(lanes: &'a [PanelLane], name: &str) -> Option<&'a PanelLane> {
    lanes.iter().find(|row| row.name == name)
}

fn status_of<'a>(lanes: &'a [PanelLane], name: &str) -> &'a str {
    row_of(lanes, name).map_or(NO_STATUS, |row| row.status.as_str())
}

/// The first usable lane, else the first that is not off.
fn pick<'a>(chain: &'a [String], lanes: &[PanelLane]) -> Option<&'a str> {
    chain
        .iter()
        .map(String::as_str)
        .find(|name| usable(status_of(lanes, name)))
        .or_else(|| {
            chain
                .iter()
                .map(String::as_str)
                .find(|name| status_of(lanes, name) != OFF)
        })
}

fn spent(status: &str) -> bool {
    status == EXHAUSTED || status == SPENT
}

fn usable(status: &str) -> bool {
    status != OFF && status != FAILED && !spent(status)
}

fn base_state(status: &str) -> &'static str {
    if spent(status) {
        "out_of_quota"
    } else if status == FAILED {
        "failed"
    } else {
        "idle"
    }
}

/// The run's current task title, else its goal, cut to 160 characters.
fn task_text(run: Option<&RunPanel>) -> Option<String> {
    let run = run?;
    let current = run
        .tasks
        .iter()
        .find(|(_, mark)| *mark == TaskMark::Current)
        .map(|(title, _)| title.as_str());
    Some(
        current
            .unwrap_or(run.goal.as_str())
            .chars()
            .take(160)
            .collect(),
    )
}

/// The panel's quota line, or a bare percent-left status.
fn quota_line(row: Option<&PanelLane>, status: &str) -> Option<String> {
    row.and_then(PanelLane::quota_text)
        .or_else(|| status.ends_with("% left").then(|| status.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn lane(name: &str, status: &str, quota: Option<&str>) -> PanelLane {
        PanelLane {
            name: name.to_string(),
            harness: "codex",
            status: status.to_string(),
            quota: quota.map(str::to_string),
            budget: None,
        }
    }

    fn run(
        goal: &str,
        tasks: &[(&str, TaskMark)],
        lane: Option<&str>,
        phase: Option<&str>,
    ) -> RunPanel {
        RunPanel {
            run_id: None,
            goal: goal.to_string(),
            tasks: tasks
                .iter()
                .map(|(title, mark)| (title.to_string(), *mark))
                .collect(),
            lane: lane.map(str::to_string),
            attempt: None,
            phase: phase.map(str::to_string),
            usage: Default::default(),
        }
    }

    fn harness(lane: &str) -> &'static str {
        if lane.starts_with('c') {
            "claude"
        } else {
            "codex"
        }
    }

    fn by_role<'a>(agents: &'a [VillageAgent], role: &str) -> &'a VillageAgent {
        agents.iter().find(|agent| agent.role == role).unwrap()
    }

    fn by_lane<'a>(agents: &'a [VillageAgent], lane: &str) -> &'a VillageAgent {
        agents.iter().find(|agent| agent.lane == lane).unwrap()
    }

    fn quiet(lanes: &[PanelLane]) -> Activity<'_> {
        Activity {
            lanes,
            run: None,
            busy: None,
            side: false,
            question: false,
            plan_waiting: false,
        }
    }

    fn pipeline<'a>(
        planner: &'a [String],
        worker: &'a [String],
        reviewer: &'a [String],
    ) -> Chains<'a> {
        Chains {
            lead: None,
            planner,
            worker,
            reviewer,
        }
    }

    #[test]
    fn an_active_worker_carries_the_current_task() {
        let lanes = [
            lane("p", "…", None),
            lane("w1", "…", None),
            lane("w2", "…", None),
            lane("r", "…", None),
        ];
        let planner = chain(&["p"]);
        let worker = chain(&["w1", "w2"]);
        let reviewer = chain(&["r"]);
        let chains = pipeline(&planner, &worker, &reviewer);
        let run = run(
            "goal",
            &[("write", TaskMark::Done), ("test", TaskMark::Current)],
            Some("w2"),
            Some("executing"),
        );
        let activity = Activity {
            run: Some(&run),
            ..quiet(&lanes)
        };

        let out = agents(&activity, &chains, &harness);

        let order: Vec<(&str, &str)> = out
            .iter()
            .map(|agent| (agent.role, agent.lane.as_str()))
            .collect();
        assert_eq!(
            order,
            [
                ("planner", "p"),
                ("worker", "w1"),
                ("worker", "w2"),
                ("reviewer", "r"),
            ]
        );
        for agent in &out {
            if agent.lane == "w2" {
                assert_eq!(agent.state, "working");
                assert_eq!(agent.task.as_deref(), Some("test"));
            } else {
                assert_eq!(agent.state, "idle");
                assert!(agent.task.is_none());
            }
        }
    }

    #[test]
    fn an_exhausted_lane_sleeps_while_the_next_one_works() {
        let lanes = [
            lane("p", "…", None),
            lane("w1", "exhausted", Some("5h 0% · resets 14:00")),
            lane("w2", "72% left", None),
        ];
        let planner = chain(&["p"]);
        let worker = chain(&["w1", "w2"]);
        let reviewer = chain(&["r"]);
        let chains = pipeline(&planner, &worker, &reviewer);
        let run = run(
            "goal",
            &[("write", TaskMark::Current)],
            Some("w2"),
            Some("executing"),
        );
        let activity = Activity {
            run: Some(&run),
            ..quiet(&lanes)
        };

        let out = agents(&activity, &chains, &harness);

        let sleeping = by_lane(&out, "w1");
        assert_eq!(sleeping.state, "out_of_quota");
        assert_eq!(sleeping.quota.as_deref(), Some("5h 0% · resets 14:00"));
        let working = by_lane(&out, "w2");
        assert_eq!(working.state, "working");
        assert_eq!(working.quota.as_deref(), Some("72% left"));
    }

    #[test]
    fn a_lead_waiting_on_a_question_needs_the_owner() {
        let lanes = [lane("p", "…", None)];
        let lead = chain(&["claude-lead"]);
        let planner = chain(&["p"]);
        let worker = chain(&[]);
        let reviewer = chain(&[]);
        let chains = Chains {
            lead: Some(&lead),
            ..pipeline(&planner, &worker, &reviewer)
        };
        let activity = Activity {
            busy: Some("lead"),
            question: true,
            ..quiet(&lanes)
        };

        let out = agents(&activity, &chains, &harness);

        let first = &out[0];
        assert_eq!(first.role, "lead");
        assert_eq!(first.lane, "claude-lead");
        assert_eq!(first.harness, "claude");
        assert_eq!(first.state, "waiting_for_owner");
        assert!(first.task.is_none());
        assert_eq!(by_role(&out, "planner").state, "idle");
    }

    #[test]
    fn the_run_phase_picks_planner_and_reviewer() {
        let lanes = [
            lane("p", "…", None),
            lane("w1", "…", None),
            lane("r", "…", None),
        ];
        let planner = chain(&["p"]);
        let worker = chain(&["w1"]);
        let reviewer = chain(&["r"]);
        let chains = pipeline(&planner, &worker, &reviewer);

        let planning = run(
            "goal",
            &[("one", TaskMark::Current)],
            None,
            Some("planning"),
        );
        let activity = Activity {
            run: Some(&planning),
            ..quiet(&lanes)
        };
        let out = agents(&activity, &chains, &harness);
        assert_eq!(by_role(&out, "planner").state, "working");

        let reviewing = run(
            "goal",
            &[("test", TaskMark::Current)],
            Some("w1"),
            Some("reviewing"),
        );
        let activity = Activity {
            run: Some(&reviewing),
            ..quiet(&lanes)
        };
        let out = agents(&activity, &chains, &harness);
        let reviewer = by_role(&out, "reviewer");
        assert_eq!(reviewer.state, "working");
        assert_eq!(reviewer.task.as_deref(), Some("test"));
    }

    #[test]
    fn owner_decisions_and_ended_runs() {
        let lanes = [
            lane("p", "…", None),
            lane("w1", "…", None),
            lane("w2", "…", None),
            lane("r", "…", None),
        ];
        let planner = chain(&["p"]);
        let worker = chain(&["w1", "w2"]);
        let reviewer = chain(&["r"]);
        let chains = pipeline(&planner, &worker, &reviewer);

        let waiting = Activity {
            plan_waiting: true,
            ..quiet(&lanes)
        };
        let out = agents(&waiting, &chains, &harness);
        assert_eq!(by_role(&out, "planner").state, "waiting_for_owner");

        let paused = run(
            "goal",
            &[("write", TaskMark::Current)],
            Some("w1"),
            Some("paused"),
        );
        let activity = Activity {
            run: Some(&paused),
            ..quiet(&lanes)
        };
        let out = agents(&activity, &chains, &harness);
        assert_eq!(by_lane(&out, "w1").state, "waiting_for_owner");

        let exhausted = [
            lane("p", "…", None),
            lane("w1", "exhausted", None),
            lane("w2", "…", None),
            lane("r", "…", None),
        ];
        let activity = Activity {
            run: Some(&paused),
            ..quiet(&exhausted)
        };
        let out = agents(&activity, &chains, &harness);
        assert_eq!(by_lane(&out, "w1").state, "out_of_quota");

        let failed = run(
            "goal",
            &[("test", TaskMark::Current)],
            Some("w2"),
            Some("failed"),
        );
        let activity = Activity {
            run: Some(&failed),
            ..quiet(&lanes)
        };
        let out = agents(&activity, &chains, &harness);
        let w2 = by_lane(&out, "w2");
        assert_eq!(w2.state, "failed");
        assert_eq!(w2.task.as_deref(), Some("test"));

        let done = run(
            "goal",
            &[("test", TaskMark::Done)],
            Some("w1"),
            Some("done"),
        );
        let activity = Activity {
            run: Some(&done),
            ..quiet(&lanes)
        };
        let out = agents(&activity, &chains, &harness);
        assert!(out.iter().all(|agent| agent.state == "idle"));
    }

    #[test]
    fn pick_skips_spent_lanes_and_off_workers() {
        let lanes = [
            lane("p1", "failed", None),
            lane("p2", "…", None),
            lane("r1", "exhausted", None),
            lane("w1", "off", None),
            lane("w2", "…", None),
        ];
        let planner = chain(&["p1", "p2"]);
        let worker = chain(&["w1", "w2"]);
        let reviewer = chain(&["r1"]);
        let chains = pipeline(&planner, &worker, &reviewer);
        let activity = quiet(&lanes);

        let out = agents(&activity, &chains, &harness);

        assert_eq!(by_role(&out, "planner").lane, "p2");
        assert!(out.iter().all(|agent| agent.lane != "w1"));
        assert!(
            out.iter()
                .any(|agent| agent.role == "worker" && agent.lane == "w2")
        );
        let reviewer = by_role(&out, "reviewer");
        assert_eq!(reviewer.lane, "r1");
        assert_eq!(reviewer.state, "out_of_quota");

        let empty = chain(&[]);
        let chains = pipeline(&empty, &empty, &empty);
        assert!(agents(&activity, &chains, &harness).is_empty());
    }

    #[test]
    fn busy_labels_and_the_side_chat() {
        let lanes = [
            lane("p", "…", None),
            lane("w1", "…", None),
            lane("r", "…", None),
        ];
        let planner = chain(&["p"]);
        let worker = chain(&["w1"]);
        let reviewer = chain(&["r"]);
        let chains = pipeline(&planner, &worker, &reviewer);

        for (busy, side) in [(Some("planner"), false), (None, true)] {
            let activity = Activity {
                busy,
                side,
                ..quiet(&lanes)
            };
            let out = agents(&activity, &chains, &harness);
            assert_eq!(by_role(&out, "planner").state, "working", "{busy:?}");
        }

        for busy in [Some("lead"), Some("run")] {
            let activity = Activity {
                busy,
                ..quiet(&lanes)
            };
            let out = agents(&activity, &chains, &harness);
            assert!(out.iter().all(|agent| agent.state == "idle"), "{busy:?}");
        }
    }

    #[test]
    fn spent_statuses_off_fallback_and_long_tasks() {
        let worker = chain(&["w1"]);
        let empty = chain(&[]);

        // A panel status of "0% left" is a spent lane.
        let lanes = [lane("w1", "0% left", None)];
        let chains = pipeline(&empty, &worker, &empty);
        let activity = quiet(&lanes);
        let out = agents(&activity, &chains, &harness);
        assert_eq!(by_lane(&out, "w1").state, "out_of_quota");

        // The fallback still skips a lane that is off.
        let lanes = [lane("p1", "off", None), lane("p2", "exhausted", None)];
        let planner = chain(&["p1", "p2"]);
        let chains = pipeline(&planner, &worker, &empty);
        let activity = quiet(&lanes);
        let out = agents(&activity, &chains, &harness);
        let planners = out.iter().filter(|agent| agent.role == "planner").count();
        assert_eq!(planners, 1);
        let picked = by_role(&out, "planner");
        assert_eq!(picked.lane, "p2");
        assert_eq!(picked.state, "out_of_quota");

        // A long current task is cut to 160 characters.
        let lanes = [lane("w1", "…", None)];
        let chains = pipeline(&empty, &worker, &empty);
        let long = "x".repeat(200);
        let executing = run(
            "goal",
            &[(long.as_str(), TaskMark::Current)],
            Some("w1"),
            Some("executing"),
        );
        let activity = Activity {
            run: Some(&executing),
            ..quiet(&lanes)
        };
        let out = agents(&activity, &chains, &harness);
        let working = by_lane(&out, "w1");
        assert_eq!(working.state, "working");
        let task = working.task.as_deref().unwrap();
        assert_eq!(task.chars().count(), 160);
    }
}
