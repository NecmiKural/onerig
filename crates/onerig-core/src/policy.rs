//! Lane selection and failure policy: which lane takes the next worker
//! attempt, and what a failed worker job leads to. Every function is a pure
//! decision: the caller reads the clock and the quota, and stores the result.

use crate::config::Routing;
use crate::runner::{FailureKind, QuotaReport};
use crate::store::{LaneMark, LastEnd};

/// One lane of the worker chain, as selection sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaneView<'a> {
    pub name: &'a str,
    pub off: bool,
    pub manual: bool,
    /// Message of the lane's failed probe.
    pub probe_error: Option<&'a str>,
    pub mark: LaneMark,
    /// The harness's report for this selection; `None` when it gives none.
    pub quota: Option<QuotaReport>,
    /// When a stored report was seen; `None` for a live one.
    pub quota_seen_at: Option<u64>,
    /// Set while the lane's own budget is used up.
    pub budget: Option<&'a Blocked>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Lane {
        name: String,
        manual: bool,
    },
    NoLane {
        /// Every lane with the reason it cannot be used.
        message: String,
        /// Earliest known reset time, unix milliseconds.
        until: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub selection: Selection,
    /// Exhausted marks set by low quota reports, for the caller to store.
    pub new_marks: Vec<(String, LaneMark)>,
}

const EXHAUSTED: &str = "quota exhausted";
const SKIPPED: &str = "skipped for this task";
/// A quota failure keeps its lane out for at least this long, so a wrong reset
/// time cannot make the run spin.
const MIN_EXHAUSTION_MS: u64 = 60_000;

/// Chooses the lane for the next worker attempt. `lanes` is in chain order.
pub fn select(
    lanes: &[LaneView<'_>],
    current: Option<&str>,
    skipped: &[String],
    min_remaining: f64,
    now_ms: u64,
    routing: Routing,
) -> Selected {
    let judged: Vec<Judged<'_>> = lanes
        .iter()
        .map(|lane| judge(lane, skipped, min_remaining, now_ms))
        .collect();
    let new_marks = judged
        .iter()
        .filter_map(|j| j.new_mark.map(|mark| (j.lane.name.to_string(), mark)))
        .collect();
    let selection = pick(&judged, current, routing, now_ms).unwrap_or_else(|| no_lane(&judged));
    Selected {
        selection,
        new_marks,
    }
}

/// Why a lane cannot take the attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub reason: String,
    /// When it can again, unix milliseconds, if that is known.
    pub until: Option<u64>,
}

struct Judged<'a> {
    lane: &'a LaneView<'a>,
    blocked: Option<Blocked>,
    new_mark: Option<LaneMark>,
}

fn judge<'a>(
    lane: &'a LaneView<'a>,
    skipped: &[String],
    min_remaining: f64,
    now_ms: u64,
) -> Judged<'a> {
    let (blocked, new_mark) = blocked_by(lane, skipped, min_remaining, now_ms);
    Judged {
        lane,
        blocked,
        new_mark,
    }
}

fn blocked_by(
    lane: &LaneView<'_>,
    skipped: &[String],
    min_remaining: f64,
    now_ms: u64,
) -> (Option<Blocked>, Option<LaneMark>) {
    let block = |reason: &str, until| {
        Some(Blocked {
            reason: reason.to_string(),
            until,
        })
    };
    if lane.manual {
        return (None, None);
    }
    if lane.off {
        return (block("off", None), None);
    }
    if let Some(error) = lane.probe_error {
        return (block(error, None), None);
    }
    if let Some(spent) = lane.budget {
        return (Some(spent.clone()), None);
    }
    // A stored report seen after the mark, with room left, says the window
    // has renewed: the lane may run again.
    let mark = match (lane.mark.exhausted, lane.quota, lane.quota_seen_at) {
        (true, Some(report), Some(seen_at))
            if report.remaining_fraction >= min_remaining
                && seen_at > lane.mark.marked_at.unwrap_or(0) =>
        {
            LaneMark::default()
        }
        _ => lane.mark,
    };
    let cleared = (mark != lane.mark).then_some(mark);
    if is_exhausted(mark, now_ms) {
        return (block(EXHAUSTED, mark.exhausted_until), None);
    }
    if skipped.iter().any(|name| name == lane.name) {
        return (block(SKIPPED, None), None);
    }
    match lane.quota {
        Some(report) if report.overage => (None, cleared),
        Some(report) if report.remaining_fraction < min_remaining => {
            let mark = LaneMark {
                exhausted: true,
                exhausted_until: report.reset_at,
                marked_at: Some(now_ms),
            };
            (block(EXHAUSTED, report.reset_at), Some(mark))
        }
        _ => (None, cleared),
    }
}

pub(crate) fn is_exhausted(mark: LaneMark, now_ms: u64) -> bool {
    mark.exhausted && mark.exhausted_until.is_none_or(|until| until > now_ms)
}

/// The three groups of section 1: a usable report ranks by the mode, lanes
/// without one keep chain order, and lanes on paid overage come last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Reported,
    Unreported,
    Overage,
}

fn group(lane: &LaneView<'_>) -> Group {
    match lane.quota {
        Some(report) if report.overage => Group::Overage,
        Some(report) if report.reset_at.is_some() => Group::Reported,
        _ => Group::Unreported,
    }
}

/// Orders `candidates`, all usable and in chain order, and returns indices
/// into it. Ties keep chain order, so lanes on one pool do not oscillate.
pub fn route(mode: Routing, candidates: &[&LaneView<'_>], now_ms: u64) -> Vec<usize> {
    let in_group = |wanted: Group| {
        (0..candidates.len()).filter(move |&index| group(candidates[index]) == wanted)
    };
    if mode == Routing::Order {
        // `order` is the owner's chain order: a lane without a quota report is
        // not promoted behind one that reports, only paid overage moves last.
        return (0..candidates.len())
            .filter(|&index| group(candidates[index]) != Group::Overage)
            .chain(in_group(Group::Overage))
            .collect();
    }
    let mut reported: Vec<usize> = in_group(Group::Reported).collect();
    match mode {
        Routing::Order => {}
        Routing::Smart => reported.sort_by_key(|&index| reset_of(candidates[index])),
        Routing::Pace => reported.sort_by(|&a, &b| {
            pace_of(candidates[b], now_ms).total_cmp(&pace_of(candidates[a], now_ms))
        }),
    }
    reported
        .into_iter()
        .chain(in_group(Group::Unreported))
        .chain(in_group(Group::Overage))
        .collect()
}

/// The reset of a report the `Reported` group guarantees; `u64::MAX` if not.
fn reset_of(lane: &LaneView<'_>) -> u64 {
    lane.quota
        .and_then(|report| report.reset_at)
        .unwrap_or(u64::MAX)
}

/// Quota left per hour until the reset, with a one-minute floor for a reset
/// that is already past. Remaining is clamped to what can actually be spent.
fn pace_of(lane: &LaneView<'_>, now_ms: u64) -> f64 {
    let Some(report) = lane.quota else {
        return 0.0;
    };
    let ms_to_reset = report
        .reset_at
        .unwrap_or(now_ms)
        .saturating_sub(now_ms)
        .max(60_000);
    report.remaining_fraction.clamp(0.0, 1.0) / (ms_to_reset as f64 / 3_600_000.0)
}

/// The current lane if it is usable, else the first usable automatic lane in
/// route order, else the first manual lane.
fn pick(
    judged: &[Judged<'_>],
    current: Option<&str>,
    routing: Routing,
    now_ms: u64,
) -> Option<Selection> {
    let usable = |j: &&Judged<'_>| j.blocked.is_none();
    if let Some(kept) = judged
        .iter()
        .filter(usable)
        .find(|j| Some(j.lane.name) == current)
    {
        return Some(lane_of(kept));
    }
    let automatic: Vec<&Judged<'_>> = judged
        .iter()
        .filter(usable)
        .filter(|j| !j.lane.manual)
        .collect();
    let views: Vec<&LaneView<'_>> = automatic.iter().map(|j| j.lane).collect();
    route(routing, &views, now_ms)
        .first()
        .map(|&index| lane_of(automatic[index]))
        .or_else(|| judged.iter().find(|j| j.lane.manual).map(lane_of))
}

fn lane_of(judged: &Judged<'_>) -> Selection {
    Selection::Lane {
        name: judged.lane.name.to_string(),
        manual: judged.lane.manual,
    }
}

fn no_lane(judged: &[Judged<'_>]) -> Selection {
    let blocked: Vec<(&str, &Blocked)> = judged
        .iter()
        .filter_map(|j| j.blocked.as_ref().map(|b| (j.lane.name, b)))
        .collect();
    let message = blocked
        .iter()
        .map(|(name, b)| format!("{name}: {}", b.reason))
        .collect::<Vec<_>>()
        .join("; ");
    let until = blocked.iter().filter_map(|(_, b)| b.until).min();
    Selection::NoLane { message, until }
}

/// What the run does after a failed worker job, before it selects again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterFailure {
    /// `None` keeps the mark until the next resume.
    MarkExhausted {
        until: Option<u64>,
    },
    PauseAuth,
    SkipLane,
    RetrySameLane,
}

/// `unknown_streak` counts the `Unknown` failures in a row before this one.
pub fn after_failure(
    kind: FailureKind,
    reset_at: Option<u64>,
    unknown_streak: u32,
    now_ms: u64,
) -> AfterFailure {
    match kind {
        FailureKind::Quota => AfterFailure::MarkExhausted {
            until: reset_at.map(|at| at.max(now_ms + MIN_EXHAUSTION_MS)),
        },
        FailureKind::Auth => AfterFailure::PauseAuth,
        // A timed-out lane (a long test that printed nothing for the idle
        // limit) gets one continuation with the hand-over's timeout note;
        // only a second silent attempt in a row drops it. Losing the only
        // worker lane here paused the run with `no_lane` every time.
        FailureKind::Timeout if unknown_streak == 0 => AfterFailure::RetrySameLane,
        FailureKind::Timeout => AfterFailure::SkipLane,
        FailureKind::Unknown | FailureKind::ContextOverflow if unknown_streak == 0 => {
            AfterFailure::RetrySameLane
        }
        FailureKind::Unknown | FailureKind::ContextOverflow => AfterFailure::SkipLane,
    }
}

pub fn budget_exhausted(attempts_used: u32, max_attempts: u32) -> bool {
    attempts_used >= max_attempts
}

/// How a failed attempt is described in the next hand-over.
pub fn last_end(kind: FailureKind) -> LastEnd {
    match kind {
        FailureKind::Quota => LastEnd::Quota,
        FailureKind::Timeout => LastEnd::Timeout,
        FailureKind::Auth | FailureKind::Unknown | FailureKind::ContextOverflow => LastEnd::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;
    const MIN: f64 = 0.05;
    const HOUR: u64 = 3_600_000;
    const EXHAUSTED: &str = "quota exhausted";

    fn auto(name: &str) -> LaneView<'_> {
        LaneView {
            name,
            off: false,
            manual: false,
            probe_error: None,
            mark: LaneMark::default(),
            quota: None,
            quota_seen_at: None,
            budget: None,
        }
    }

    fn manual(name: &str) -> LaneView<'_> {
        LaneView {
            manual: true,
            ..auto(name)
        }
    }

    fn off(name: &str) -> LaneView<'_> {
        LaneView {
            off: true,
            ..auto(name)
        }
    }

    fn marked(name: &str, until: Option<u64>) -> LaneView<'_> {
        LaneView {
            mark: exhausted(until),
            ..auto(name)
        }
    }

    fn reporting(name: &str, remaining_fraction: f64, reset_at: Option<u64>) -> LaneView<'_> {
        LaneView {
            quota: Some(QuotaReport {
                remaining_fraction,
                reset_at,
                window: None,
                overage: false,
            }),
            ..auto(name)
        }
    }

    fn reporting_stored(
        name: &str,
        remaining_fraction: f64,
        reset_at: Option<u64>,
        seen_at: u64,
    ) -> LaneView<'_> {
        LaneView {
            quota_seen_at: Some(seen_at),
            ..reporting(name, remaining_fraction, reset_at)
        }
    }

    fn overage(name: &str, remaining_fraction: f64, reset_at: Option<u64>) -> LaneView<'_> {
        LaneView {
            quota: Some(QuotaReport {
                remaining_fraction,
                reset_at,
                window: None,
                overage: true,
            }),
            ..auto(name)
        }
    }

    /// The names route orders the lanes into, in the order they would be tried.
    fn routed<'a>(mode: Routing, lanes: &'a [LaneView<'a>]) -> Vec<&'a str> {
        let candidates: Vec<&LaneView<'_>> = lanes.iter().collect();
        route(mode, &candidates, NOW)
            .into_iter()
            .map(|index| lanes[index].name)
            .collect()
    }

    fn exhausted(until: Option<u64>) -> LaneMark {
        LaneMark {
            exhausted: true,
            exhausted_until: until,
            marked_at: Some(NOW),
        }
    }

    fn pick(lanes: &[LaneView<'_>], current: Option<&str>) -> Selected {
        select(lanes, current, &[], MIN, NOW, Routing::Order)
    }

    fn pick_with(lanes: &[LaneView<'_>], current: Option<&str>, routing: Routing) -> Selected {
        select(lanes, current, &[], MIN, NOW, routing)
    }

    fn chosen(name: &str, manual: bool) -> Selected {
        Selected {
            selection: Selection::Lane {
                name: name.into(),
                manual,
            },
            new_marks: vec![],
        }
    }

    fn no_lane(message: &str, until: Option<u64>) -> Selected {
        Selected {
            selection: Selection::NoLane {
                message: message.into(),
                until,
            },
            new_marks: vec![],
        }
    }

    #[test]
    fn an_off_lane_is_unavailable() {
        let lanes = [off("gemini")];

        let selected = pick(&lanes, None);

        assert_eq!(selected, no_lane("gemini: off", None));
    }

    #[test]
    fn a_lane_whose_probe_failed_is_unavailable_and_gives_the_probe_message() {
        let lanes = [LaneView {
            probe_error: Some("codex was not found on PATH"),
            ..auto("deepseek")
        }];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            no_lane("deepseek: codex was not found on PATH", None)
        );
    }

    #[test]
    fn a_lane_with_an_exhausted_mark_is_unavailable_before_its_reset_time() {
        let lanes = [marked("deepseek", Some(NOW + 1))];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            no_lane("deepseek: quota exhausted", Some(NOW + 1))
        );
    }

    #[test]
    fn an_exhausted_mark_without_a_reset_time_stays() {
        let lanes = [marked("deepseek", None)];

        let selected = pick(&lanes, None);

        assert_eq!(selected, no_lane("deepseek: quota exhausted", None));
    }

    #[test]
    fn a_mark_whose_reset_time_has_passed_is_available() {
        let lanes = [marked("deepseek", Some(NOW))];

        let selected = pick(&lanes, None);

        assert_eq!(selected, chosen("deepseek", false));
    }

    #[test]
    fn a_lane_skipped_for_the_task_is_unavailable() {
        let lanes = [auto("deepseek")];
        let skipped = ["deepseek".to_string()];

        let selected = select(&lanes, None, &skipped, MIN, NOW, Routing::Order);

        assert_eq!(selected, no_lane("deepseek: skipped for this task", None));
    }

    #[test]
    fn a_quota_report_below_the_minimum_marks_the_lane_with_the_reports_reset_time() {
        let lanes = [reporting("gemini", 0.04, Some(NOW + 5_000))];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            Selected {
                new_marks: vec![("gemini".into(), exhausted(Some(NOW + 5_000)))],
                ..no_lane("gemini: quota exhausted", Some(NOW + 5_000))
            }
        );
    }

    #[test]
    fn a_quota_report_at_the_minimum_is_available() {
        let lanes = [reporting("gemini", MIN, Some(NOW + 5_000))];

        let selected = pick(&lanes, None);

        assert_eq!(selected, chosen("gemini", false));
    }

    #[test]
    fn a_lane_without_a_quota_report_is_available() {
        let lanes = [auto("deepseek")];

        let selected = pick(&lanes, None);

        assert_eq!(selected, chosen("deepseek", false));
    }

    #[test]
    fn overage_in_use_keeps_a_spent_lane_in_play() {
        let lanes = [LaneView {
            quota: Some(QuotaReport {
                remaining_fraction: 0.0,
                reset_at: Some(NOW + 5_000),
                window: None,
                overage: true,
            }),
            ..auto("gemini")
        }];

        let selected = pick(&lanes, None);

        assert_eq!(selected, chosen("gemini", false));
    }

    #[test]
    fn a_stored_report_newer_than_the_mark_clears_it() {
        let lanes = [LaneView {
            mark: exhausted(Some(NOW + 5_000)),
            ..reporting_stored("gemini", 0.4, Some(NOW + 9_000), NOW + 1)
        }];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            Selected {
                new_marks: vec![("gemini".into(), LaneMark::default())],
                ..chosen("gemini", false)
            }
        );
    }

    #[test]
    fn an_older_report_does_not_clear_the_mark() {
        let lanes = [LaneView {
            mark: exhausted(Some(NOW + 5_000)),
            ..reporting_stored("gemini", 0.4, Some(NOW + 9_000), NOW - 1)
        }];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            no_lane("gemini: quota exhausted", Some(NOW + 5_000))
        );
    }

    #[test]
    fn a_stored_report_below_the_minimum_does_not_clear_the_mark() {
        let lanes = [LaneView {
            mark: exhausted(Some(NOW + 5_000)),
            ..reporting_stored("gemini", 0.01, Some(NOW + 9_000), NOW + 1)
        }];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            no_lane("gemini: quota exhausted", Some(NOW + 5_000))
        );
    }

    #[test]
    fn a_low_report_marks_only_a_lane_that_was_available_without_it() {
        let lanes = [reporting("gemini", 0.0, None)];
        let skipped = ["gemini".to_string()];

        let selected = select(&lanes, None, &skipped, MIN, NOW, Routing::Order);

        assert_eq!(selected, no_lane("gemini: skipped for this task", None));
    }

    #[test]
    fn a_manual_lane_is_always_available() {
        let lanes = [LaneView {
            manual: true,
            probe_error: Some("never probed"),
            mark: exhausted(None),
            quota: Some(QuotaReport {
                remaining_fraction: 0.0,
                reset_at: None,
                window: None,
                overage: false,
            }),
            ..auto("gemini")
        }];
        let skipped = ["gemini".to_string()];

        let selected = select(&lanes, None, &skipped, MIN, NOW, Routing::Order);

        assert_eq!(selected, chosen("gemini", true));
    }

    #[test]
    fn the_current_lane_is_kept_when_available() {
        let lanes = [auto("deepseek"), auto("kimi")];

        let selected = pick(&lanes, Some("kimi"));

        assert_eq!(selected, chosen("kimi", false));
    }

    #[test]
    fn a_current_manual_lane_is_kept_while_an_automatic_lane_is_available() {
        let lanes = [auto("deepseek"), manual("gemini")];

        let selected = pick(&lanes, Some("gemini"));

        assert_eq!(selected, chosen("gemini", true));
    }

    #[test]
    fn the_first_available_automatic_lane_replaces_an_unavailable_current_lane() {
        let lanes = [
            off("glm"),
            marked("deepseek", None),
            auto("kimi"),
            auto("qwen"),
        ];

        let selected = pick(&lanes, Some("deepseek"));

        assert_eq!(selected, chosen("kimi", false));
    }

    #[test]
    fn a_manual_lane_ahead_in_the_chain_waits_while_an_automatic_lane_is_available() {
        let lanes = [manual("gemini"), off("glm"), auto("deepseek")];

        let selected = pick(&lanes, None);

        assert_eq!(selected, chosen("deepseek", false));
    }

    #[test]
    fn the_first_manual_lane_is_taken_when_no_automatic_lane_is_available() {
        let lanes = [
            marked("deepseek", None),
            manual("gemini"),
            manual("gemini-pro"),
            off("glm"),
        ];

        let selected = pick(&lanes, Some("deepseek"));

        assert_eq!(selected, chosen("gemini", true));
    }

    #[test]
    fn order_routing_keeps_the_chain_order_of_lanes_with_reports() {
        let lanes = [
            reporting("later", 0.1, Some(NOW + 9 * HOUR)),
            reporting("sooner", 0.9, Some(NOW + HOUR)),
        ];

        assert_eq!(routed(Routing::Order, &lanes), ["later", "sooner"]);
    }

    #[test]
    fn order_routing_keeps_an_unreported_lane_ahead_of_a_later_reported_one() {
        let lanes = [
            auto("opencode_deepseek"),
            reporting("gemini", 0.8, Some(NOW + 5 * HOUR)),
        ];

        assert_eq!(
            routed(Routing::Order, &lanes),
            ["opencode_deepseek", "gemini"]
        );
        assert_eq!(
            pick_with(&lanes, None, Routing::Order),
            chosen("opencode_deepseek", false)
        );
    }

    #[test]
    fn order_routing_still_puts_paid_overage_lanes_last() {
        let lanes = [
            overage("paid", 0.8, Some(NOW + 5 * HOUR)),
            auto("free"),
            reporting("reported", 0.8, Some(NOW + 5 * HOUR)),
        ];

        assert_eq!(routed(Routing::Order, &lanes), ["free", "reported", "paid"]);
    }

    #[test]
    fn smart_routing_takes_the_soonest_reset_first() {
        let lanes = [
            reporting("later", 0.9, Some(NOW + 9 * HOUR)),
            reporting("sooner", 0.1, Some(NOW + HOUR)),
            reporting("middle", 0.5, Some(NOW + 3 * HOUR)),
        ];

        assert_eq!(
            routed(Routing::Smart, &lanes),
            ["sooner", "middle", "later"]
        );
    }

    #[test]
    fn pace_routing_takes_the_most_quota_left_per_hour() {
        let lanes = [
            reporting("slow", 0.9, Some(NOW + 9 * HOUR)),
            reporting("fast", 0.5, Some(NOW + 2 * HOUR)),
            reporting("middling", 0.2, Some(NOW + HOUR)),
        ];

        assert_eq!(routed(Routing::Pace, &lanes), ["fast", "middling", "slow"]);
    }

    #[test]
    fn pace_routing_counts_a_reset_already_passed_as_one_minute_away() {
        let lanes = [
            reporting("gone", 0.5, Some(NOW - 5_000)),
            reporting("soon", 0.5, Some(NOW + HOUR)),
        ];

        assert_eq!(routed(Routing::Pace, &lanes), ["gone", "soon"]);
        assert_eq!(routed(Routing::Smart, &lanes), ["gone", "soon"]);
    }

    #[test]
    fn unreported_lanes_come_after_reported_ones_and_overage_lanes_last() {
        let lanes = [
            auto("unreported_one"),
            overage("over_one", 0.5, Some(NOW + 2 * HOUR)),
            reporting("reported_later", 0.5, Some(NOW + 5 * HOUR)),
            auto("unreported_two"),
            overage("over_two", 0.9, Some(NOW + HOUR)),
            reporting("reported_sooner", 0.5, Some(NOW + HOUR)),
        ];

        assert_eq!(
            routed(Routing::Smart, &lanes),
            [
                "reported_sooner",
                "reported_later",
                "unreported_one",
                "unreported_two",
                "over_one",
                "over_two",
            ]
        );
    }

    #[test]
    fn a_report_without_a_reset_time_counts_as_no_report() {
        let lanes = [
            reporting("no_reset", 0.99, None),
            reporting("with_reset", 0.1, Some(NOW + HOUR)),
        ];

        assert_eq!(routed(Routing::Smart, &lanes), ["with_reset", "no_reset"]);
        assert_eq!(routed(Routing::Pace, &lanes), ["with_reset", "no_reset"]);
    }

    #[test]
    fn pace_routing_clamps_remaining_to_one() {
        let lanes = [
            reporting("over_full", 2.0, Some(NOW + HOUR)),
            reporting("full", 1.0, Some(NOW + HOUR)),
            reporting("negative", -1.0, Some(NOW + HOUR)),
        ];

        assert_eq!(
            routed(Routing::Pace, &lanes),
            ["over_full", "full", "negative"]
        );
    }

    #[test]
    fn ties_and_lanes_on_one_pool_keep_chain_order() {
        let lanes = [
            reporting("first", 0.4, Some(NOW + 2 * HOUR)),
            reporting("second", 0.4, Some(NOW + 2 * HOUR)),
        ];

        assert_eq!(routed(Routing::Smart, &lanes), ["first", "second"]);
        assert_eq!(routed(Routing::Pace, &lanes), ["first", "second"]);
    }

    #[test]
    fn route_reads_a_live_report_and_a_stored_one_alike() {
        let lanes = [
            reporting_stored("stored", 0.5, Some(NOW + 5 * HOUR), NOW - 10),
            reporting("live", 0.5, Some(NOW + HOUR)),
        ];

        assert_eq!(routed(Routing::Smart, &lanes), ["live", "stored"]);
        assert_eq!(routed(Routing::Pace, &lanes), ["live", "stored"]);
    }

    #[test]
    fn the_current_lane_is_kept_in_every_mode_even_when_another_ranks_higher() {
        let lanes = [
            reporting("current", 0.5, Some(NOW + 10 * HOUR)),
            reporting("better", 0.5, Some(NOW + HOUR)),
        ];

        for routing in [Routing::Order, Routing::Smart, Routing::Pace] {
            assert_eq!(
                pick_with(&lanes, Some("current"), routing),
                chosen("current", false),
                "{routing:?}"
            );
        }
    }

    #[test]
    fn smart_routing_never_chooses_a_blocked_lane() {
        let lanes = [
            off("off"),
            marked("marked", Some(NOW + HOUR)),
            reporting("reported", 0.5, Some(NOW + 9 * HOUR)),
            reporting("low", 0.01, Some(NOW + HOUR)),
        ];

        let selected = pick_with(&lanes, None, Routing::Smart);

        assert_eq!(
            selected,
            Selected {
                new_marks: vec![("low".into(), exhausted(Some(NOW + HOUR)))],
                ..chosen("reported", false)
            }
        );
    }

    #[test]
    fn a_stored_report_that_cleared_a_mark_takes_part_under_smart() {
        let lanes = [
            LaneView {
                mark: exhausted(Some(NOW + HOUR)),
                ..reporting_stored("cleared", 0.4, Some(NOW + HOUR), NOW + 1)
            },
            reporting("other", 0.4, Some(NOW + 5 * HOUR)),
        ];

        let selected = pick_with(&lanes, None, Routing::Smart);

        assert_eq!(
            selected,
            Selected {
                new_marks: vec![("cleared".into(), LaneMark::default())],
                ..chosen("cleared", false)
            }
        );
    }

    #[test]
    fn manual_lanes_come_last_under_every_routing_mode() {
        let lanes = [marked("deepseek", None), manual("gemini")];

        for routing in [Routing::Order, Routing::Smart, Routing::Pace] {
            assert_eq!(
                pick_with(&lanes, None, routing),
                chosen("gemini", true),
                "{routing:?}"
            );
        }
    }

    #[test]
    fn the_only_lane_is_taken_whatever_the_routing_mode() {
        let lanes = [reporting("only", 0.4, Some(NOW + HOUR))];

        for routing in [Routing::Order, Routing::Smart, Routing::Pace] {
            assert_eq!(
                pick_with(&lanes, None, routing),
                chosen("only", false),
                "{routing:?}"
            );
        }
    }

    #[test]
    fn no_lane_lists_every_lane_with_its_reason() {
        let lanes = [marked("deepseek", None), off("gemini")];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            no_lane("deepseek: quota exhausted; gemini: off", None)
        );
    }

    #[test]
    fn no_lane_gives_the_earliest_known_reset_time_among_exhausted_lanes() {
        let lanes = [
            marked("deepseek", None),
            marked("kimi", Some(NOW + 9_000)),
            reporting("gemini", 0.01, Some(NOW + 3_000)),
            marked("qwen", Some(NOW + 6_000)),
        ];

        let selected = pick(&lanes, None);

        assert_eq!(
            selected,
            Selected {
                new_marks: vec![("gemini".into(), exhausted(Some(NOW + 3_000)))],
                ..no_lane(
                    &["deepseek", "kimi", "gemini", "qwen"]
                        .map(|name| format!("{name}: {EXHAUSTED}"))
                        .join("; "),
                    Some(NOW + 3_000)
                )
            }
        );
    }

    #[test]
    fn a_quota_failure_marks_the_lane_exhausted_until_the_reset_time() {
        let reset_at = Some(NOW + 120_000);

        let action = after_failure(FailureKind::Quota, reset_at, 0, NOW);

        assert_eq!(action, AfterFailure::MarkExhausted { until: reset_at });
    }

    #[test]
    fn a_quota_mark_lasts_at_least_sixty_seconds() {
        let reset_at = Some(NOW + 59_999);

        let action = after_failure(FailureKind::Quota, reset_at, 0, NOW);

        assert_eq!(
            action,
            AfterFailure::MarkExhausted {
                until: Some(NOW + 60_000)
            }
        );
    }

    #[test]
    fn a_quota_failure_without_a_reset_time_marks_the_lane_until_resume() {
        let action = after_failure(FailureKind::Quota, None, 0, NOW);

        assert_eq!(action, AfterFailure::MarkExhausted { until: None });
    }

    #[test]
    fn an_auth_failure_pauses() {
        let action = after_failure(FailureKind::Auth, None, 0, NOW);

        assert_eq!(action, AfterFailure::PauseAuth);
    }

    #[test]
    fn a_timeout_retries_the_lane_once_then_skips_it() {
        let first = after_failure(FailureKind::Timeout, None, 0, NOW);
        let second = after_failure(FailureKind::Timeout, None, 1, NOW);

        assert_eq!(first, AfterFailure::RetrySameLane);
        assert_eq!(second, AfterFailure::SkipLane);
    }

    #[test]
    fn a_first_unknown_failure_retries_the_same_lane() {
        let action = after_failure(FailureKind::Unknown, None, 0, NOW);

        assert_eq!(action, AfterFailure::RetrySameLane);
    }

    #[test]
    fn a_second_unknown_failure_in_a_row_skips_the_lane() {
        let action = after_failure(FailureKind::Unknown, None, 1, NOW);

        assert_eq!(action, AfterFailure::SkipLane);
    }

    #[test]
    fn a_context_overflow_retries_the_lane_once_then_skips_it() {
        let first = after_failure(FailureKind::ContextOverflow, None, 0, NOW);
        let second = after_failure(FailureKind::ContextOverflow, None, 1, NOW);

        assert_eq!(first, AfterFailure::RetrySameLane);
        assert_eq!(second, AfterFailure::SkipLane);
    }

    #[test]
    fn a_context_overflow_ends_the_hand_over_as_failed() {
        assert_eq!(last_end(FailureKind::ContextOverflow), LastEnd::Failed);
    }

    #[test]
    fn the_budget_holds_while_attempts_remain() {
        let exhausted = budget_exhausted(4, 5);

        assert!(!exhausted);
    }

    #[test]
    fn the_budget_is_exhausted_once_the_maximum_is_used() {
        let at_the_maximum = budget_exhausted(5, 5);
        let past_the_maximum = budget_exhausted(6, 5);

        assert!(at_the_maximum);
        assert!(past_the_maximum);
    }

    #[test]
    fn the_hand_over_reason_follows_the_failure_kind() {
        let ends = [
            FailureKind::Quota,
            FailureKind::Timeout,
            FailureKind::Auth,
            FailureKind::Unknown,
        ]
        .map(last_end);

        assert_eq!(
            ends,
            [
                LastEnd::Quota,
                LastEnd::Timeout,
                LastEnd::Failed,
                LastEnd::Failed
            ]
        );
    }
}
