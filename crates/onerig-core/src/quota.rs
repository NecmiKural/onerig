//! Per-pool quota reports kept between jobs (step 14b): `quota.json` under
//! `<data home>/onerig`, the pool key that ties a lane to its login, and the
//! text the chat panel and `onerig doctor` show.
//!
//! A job that reports a `rate_limit_event` records every window it names;
//! lane selection and the displays read the tightest window that has not
//! reset yet. A model's own week counts for the lanes on that model only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{HarnessKind, Lane};
use crate::runner::{QuotaEvent, QuotaReport, QuotaWindow, QuotaWindowReport};

const MS_PER_DAY: u64 = 86_400_000;
#[cfg(test)]
const MS_PER_HOUR: u64 = 3_600_000;

/// The quota pool a lane draws on: one login, one gateway model, or one `agy`
/// quota group. Lanes on the same key share what one of them reports.
pub fn pool_key(lane: &Lane) -> String {
    if let Some(url) = &lane.base_url {
        return format!(
            "gateway:{url}|{}",
            lane.model.as_deref().unwrap_or_default()
        );
    }
    let account = lane.account.as_deref().unwrap_or("default");
    match lane.harness {
        HarnessKind::Agy => format!(
            "{}:{account}|{}",
            lane.harness.name(),
            lane.quota_group.as_deref().unwrap_or_default()
        ),
        _ => format!("{}:{account}", lane.harness.name()),
    }
}

/// One window as `quota.json` keeps it, with the time onerig saw it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct StoredWindow {
    pub window: QuotaWindow,
    pub remaining_fraction: f64,
    /// Unix milliseconds.
    pub reset_at: Option<u64>,
    /// Unix milliseconds.
    pub seen_at: u64,
    pub overage: bool,
}

/// The whole file: pool key to the windows last seen for it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct QuotaStore {
    pub pools: BTreeMap<String, Vec<StoredWindow>>,
}

impl QuotaStore {
    /// Reads the store; a missing, unreadable or damaged file is empty.
    pub fn read(data_home: &Path) -> QuotaStore {
        std::fs::read_to_string(path(data_home))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Merges one job's windows: a newer window replaces the one stored for
    /// the same kind, an older one is ignored.
    pub fn record(
        &mut self,
        pool: &str,
        windows: &[QuotaWindowReport],
        overage: bool,
        seen_at: u64,
    ) {
        let stored = self.pools.entry(pool.to_string()).or_default();
        for window in windows {
            let fresh = StoredWindow {
                window: window.window,
                remaining_fraction: window.remaining_fraction,
                reset_at: window.reset_at,
                seen_at,
                overage,
            };
            match stored.iter_mut().find(|old| old.window == fresh.window) {
                Some(old) if old.seen_at >= fresh.seen_at => {}
                Some(old) => *old = fresh,
                None => stored.push(fresh),
            }
        }
    }

    /// Merges another store into this one, newest `seen_at` per window.
    pub fn merge(&mut self, other: QuotaStore) {
        for (pool, windows) in other.pools {
            let stored = self.pools.entry(pool).or_default();
            for fresh in windows {
                match stored.iter_mut().find(|old| old.window == fresh.window) {
                    Some(old) if old.seen_at >= fresh.seen_at => {}
                    Some(old) => *old = fresh,
                    None => stored.push(fresh),
                }
            }
        }
    }

    /// The pool's tightest window that has not reset; windows past their
    /// reset are left out.
    pub fn current(&self, pool: &str, now_ms: u64) -> Option<QuotaReport> {
        self.tightest(pool, now_ms, |_| true)
            .map(|(report, _)| report)
    }

    /// The tightest live window that limits this lane, with its `seen_at`.
    pub fn current_seen(&self, lane: &Lane, now_ms: u64) -> Option<(QuotaReport, u64)> {
        self.tightest(&pool_key(lane), now_ms, |window| limits(window, lane))
    }

    /// Between two equally tight windows the account's own one is reported:
    /// it stops more lanes than a model's.
    fn tightest(
        &self,
        pool: &str,
        now_ms: u64,
        counts: impl Fn(QuotaWindow) -> bool,
    ) -> Option<(QuotaReport, u64)> {
        let tightest = self
            .pools
            .get(pool)?
            .iter()
            .filter(|window| counts(window.window) && !is_expired(window, now_ms))
            .min_by(|a, b| {
                let model = |window: &StoredWindow| window.window.model_family().is_some();
                a.remaining_fraction
                    .total_cmp(&b.remaining_fraction)
                    .then(model(a).cmp(&model(b)))
            })?;
        Some((
            QuotaReport {
                remaining_fraction: tightest.remaining_fraction,
                reset_at: tightest.reset_at,
                window: Some(tightest.window),
                overage: tightest.overage,
            },
            tightest.seen_at,
        ))
    }

    /// Replaces the file through a uniquely named temporary, then a rename.
    pub fn save(&self, data_home: &Path) -> std::io::Result<()> {
        let path = path(data_home);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        crate::store::write_text_atomically_unique(&path, &text)
    }
}

/// Whether a window limits what runs on this lane. A lane with no model runs
/// the account's default, which onerig does not know, so all of them do.
pub fn limits(window: QuotaWindow, lane: &Lane) -> bool {
    match (window.model_family(), lane.model.as_deref()) {
        (Some(family), Some(model)) => model.to_ascii_lowercase().contains(family),
        _ => true,
    }
}

fn is_expired(window: &StoredWindow, now_ms: u64) -> bool {
    window.reset_at.is_some_and(|reset| reset <= now_ms)
}

/// A lane report for selection, the panel and doctor (step 31b): a lane on our
/// gateway takes its group report while the gateway runs and none otherwise,
/// with the status file `updated_at` as when it was seen; any other lane its
/// pool's stored report.
pub fn current_for_lane(
    lane: &Lane,
    store: &QuotaStore,
    gateway: &crate::gateway::View,
    now_ms: u64,
) -> Option<(QuotaReport, u64)> {
    if gateway.is_ours(lane) {
        let status = gateway.status.as_ref()?;
        let group = gateway.group(lane)?;
        return Some((
            crate::gateway::group_report(group, now_ms),
            status.updated_at,
        ));
    }
    store.current_seen(lane, now_ms)
}

/// `<data home>/onerig/quota.json`.
pub fn path(data_home: &Path) -> PathBuf {
    data_home.join("onerig").join("quota.json")
}

/// Reads the store, records a job's reports for one pool and writes it back.
/// A file that cannot be written only loses the report; the next job writes
/// it again.
pub fn record(
    data_home: &Path,
    pool: &str,
    events: &[QuotaEvent],
    seen_at: u64,
) -> std::io::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let mut store = QuotaStore::read(data_home);
    for event in events {
        store.record(pool, &event.windows, event.overage, seen_at);
    }
    store.save(data_home)
}

/// The tightest window of one event that has not reset, as a report.
pub fn tightest(windows: &[QuotaWindowReport], overage: bool, now_ms: u64) -> Option<QuotaReport> {
    windows
        .iter()
        .filter(|window| !window.reset_at.is_some_and(|reset| reset <= now_ms))
        .min_by(|a, b| a.remaining_fraction.total_cmp(&b.remaining_fraction))
        .map(|window| QuotaReport {
            remaining_fraction: window.remaining_fraction,
            reset_at: window.reset_at,
            window: Some(window.window),
            overage,
        })
}

/// `14% of 7-day left`, or `42% quota left` when the harness names no window.
pub fn describe(report: &QuotaReport) -> String {
    let percent = percent(report.remaining_fraction);
    match report.window {
        Some(window) => format!("{percent}% of {} left", window_label(window)),
        None => format!("{percent}% quota left"),
    }
}

pub fn window_label(window: QuotaWindow) -> &'static str {
    match window {
        QuotaWindow::FiveHour => "5-hour",
        QuotaWindow::SevenDay => "7-day",
        QuotaWindow::ThirtyDay => "30-day",
        QuotaWindow::SevenDayOpus => "Opus 7-day",
        QuotaWindow::SevenDaySonnet => "Sonnet 7-day",
        QuotaWindow::Other => "quota",
    }
}

/// `0` to `100`, a fraction of what is left.
pub fn percent(remaining_fraction: f64) -> u32 {
    (remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as u32
}

/// The panel's line: `14% of 7-day left, resets Tue 13:00, using overage`.
pub fn panel_text(report: &QuotaReport) -> String {
    let mut text = describe(report);
    if let Some(reset_at) = report.reset_at {
        text.push_str(&format!(", {}", reset_text(reset_at)));
    }
    if report.overage {
        text.push_str(", using overage");
    }
    text
}

/// `resets Tue 13:00` in the machine's local time.
pub fn reset_text(reset_at: u64) -> String {
    format!("resets {}", clock_text(reset_at))
}

/// `resets Tue 13:00`, with the offset given in seconds east of UTC.
pub fn reset_text_with_offset(reset_at: u64, offset_seconds: i64) -> String {
    format!(
        "resets {}",
        clock_text_with_offset(reset_at, offset_seconds)
    )
}

/// `Tue 13:00` in the machine's local time.
pub fn clock_text(at: u64) -> String {
    clock_text_with_offset(at, local_offset_seconds(at))
}

/// `Tue 13:00`, with the offset given in seconds east of UTC.
pub fn clock_text_with_offset(at: u64, offset_seconds: i64) -> String {
    let shifted = at as i64 + offset_seconds.saturating_mul(1000);
    let shifted = shifted.max(0) as u64;
    let days = shifted / MS_PER_DAY;
    let weekday = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][((days + 4) % 7) as usize];
    let seconds = (shifted % MS_PER_DAY) / 1000;
    format!("{weekday} {:02}:{:02}", seconds / 3600, seconds / 60 % 60)
}

/// `2 h ago`, `just now`, `45 min ago` or `3 d ago`.
pub fn seen_ago_text(seen_at: u64, now_ms: u64) -> String {
    let minutes = now_ms.saturating_sub(seen_at) / 60_000;
    if minutes < 1 {
        "just now".to_string()
    } else if minutes < 60 {
        format!("{minutes} min ago")
    } else if minutes < 48 * 60 {
        format!("{} h ago", minutes / 60)
    } else {
        format!("{} d ago", minutes / 1440)
    }
}

/// Unix milliseconds now; reports are stamped with it.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn local_offset_seconds(at_ms: u64) -> i64 {
    // SAFETY: localtime_r writes into a zeroed tm and reads a valid time_t.
    unsafe {
        let seconds = (at_ms / 1000) as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut tm).is_null() {
            0
        } else {
            tm.tm_gmtoff
        }
    }
}

/// Windows has no libc equivalent here; reset times print in UTC.
#[cfg(not(unix))]
fn local_offset_seconds(_at_ms: u64) -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;

    fn lane(harness: HarnessKind) -> Lane {
        Lane {
            harness,
            bin: harness.name().into(),
            provider: None,
            model: Some("m".into()),
            base_url: None,
            account: None,
            effort: None,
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
        }
    }

    fn window(kind: QuotaWindow, remaining: f64, reset_at: Option<u64>) -> QuotaWindowReport {
        QuotaWindowReport {
            window: kind,
            remaining_fraction: remaining,
            reset_at,
        }
    }

    #[test]
    fn pool_keys_follow_gateways_accounts_and_agy_quota_groups() {
        let plain = lane(HarnessKind::Claude);
        let mut work = plain.clone();
        work.account = Some("work".into());
        let mut gateway = plain.clone();
        gateway.base_url = Some("http://127.0.0.1:3425".into());
        let mut gateway_other_model = gateway.clone();
        gateway_other_model.model = Some("other".into());
        let mut agy = lane(HarnessKind::Agy);
        agy.quota_group = Some("Gemini Models".into());
        let mut agy_other = agy.clone();
        agy_other.quota_group = Some("Claude and GPT models".into());

        assert_eq!(pool_key(&plain), pool_key(&lane(HarnessKind::Claude)));
        assert_ne!(pool_key(&plain), pool_key(&work));
        assert_eq!(pool_key(&gateway), "gateway:http://127.0.0.1:3425|m");
        assert_ne!(pool_key(&gateway), pool_key(&gateway_other_model));
        assert_ne!(pool_key(&agy), pool_key(&agy_other));
        assert_eq!(pool_key(&agy), "agy:default|Gemini Models");
    }

    #[test]
    fn a_recorded_window_reads_back_with_its_time_and_overage() {
        let dir = tempfile::tempdir().unwrap();
        let event = QuotaEvent {
            windows: vec![
                window(QuotaWindow::FiveHour, 0.7, Some(1_000)),
                window(QuotaWindow::SevenDay, 0.32, Some(2_000)),
            ],
            overage: true,
        };

        record(dir.path(), "claude:default", &[event], 5_000).unwrap();

        let store = QuotaStore::read(dir.path());
        assert_eq!(
            store.pools["claude:default"],
            [
                StoredWindow {
                    window: QuotaWindow::FiveHour,
                    remaining_fraction: 0.7,
                    reset_at: Some(1_000),
                    seen_at: 5_000,
                    overage: true,
                },
                StoredWindow {
                    window: QuotaWindow::SevenDay,
                    remaining_fraction: 0.32,
                    reset_at: Some(2_000),
                    seen_at: 5_000,
                    overage: true,
                },
            ]
        );
    }

    #[test]
    fn a_merge_keeps_the_newest_seen_time_per_window() {
        let mut store = QuotaStore::default();
        store.record(
            "p",
            &[window(QuotaWindow::SevenDay, 0.9, Some(9_000))],
            false,
            1_000,
        );
        let mut newer = QuotaStore::default();
        newer.record(
            "p",
            &[
                window(QuotaWindow::SevenDay, 0.1, Some(9_000)),
                window(QuotaWindow::FiveHour, 0.4, Some(8_000)),
            ],
            true,
            2_000,
        );
        let mut older = QuotaStore::default();
        older.record(
            "p",
            &[window(QuotaWindow::SevenDay, 0.0, Some(9_000))],
            false,
            500,
        );

        store.merge(newer);
        store.merge(older);

        let windows = &store.pools["p"];
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window, QuotaWindow::SevenDay);
        assert_eq!(windows[0].remaining_fraction, 0.1);
        assert_eq!(windows[0].seen_at, 2_000);
        assert!(windows[0].overage);
        assert_eq!(windows[1].window, QuotaWindow::FiveHour);
    }

    #[test]
    fn one_expired_window_leaves_the_other_as_the_report() {
        let lane = lane(HarnessKind::Claude);
        let pool = &pool_key(&lane);
        let mut store = QuotaStore::default();
        store.record(
            pool,
            &[
                window(QuotaWindow::FiveHour, 0.1, Some(1_000)),
                window(QuotaWindow::SevenDay, 0.5, Some(9_000)),
            ],
            false,
            1,
        );

        let report = store.current_seen(&lane, 2_000).unwrap();

        assert_eq!(report.0.window, Some(QuotaWindow::SevenDay));
        assert_eq!(report.0.remaining_fraction, 0.5);
        assert_eq!(report.1, 1);
        assert_eq!(store.current(pool, 9_000), None);
    }

    #[test]
    fn the_tightest_current_window_is_the_pool_report() {
        let mut store = QuotaStore::default();
        store.record(
            "p",
            &[
                window(QuotaWindow::FiveHour, 0.8, Some(9_000)),
                window(QuotaWindow::SevenDay, 0.14, Some(9_000)),
            ],
            false,
            1,
        );

        let report = store.current("p", 2_000).unwrap();

        assert_eq!(report.remaining_fraction, 0.14);
        assert_eq!(report.window, Some(QuotaWindow::SevenDay));
    }

    #[test]
    fn two_writers_merge_through_the_file_by_newest_seen_time() {
        let dir = tempfile::tempdir().unwrap();
        let pool = "claude:default";
        record(
            dir.path(),
            pool,
            &[QuotaEvent {
                windows: vec![window(QuotaWindow::SevenDay, 0.9, Some(9_000))],
                overage: false,
            }],
            1_000,
        )
        .unwrap();
        record(
            dir.path(),
            pool,
            &[QuotaEvent {
                windows: vec![
                    window(QuotaWindow::SevenDay, 0.1, Some(9_000)),
                    window(QuotaWindow::FiveHour, 0.4, Some(8_000)),
                ],
                overage: false,
            }],
            2_000,
        )
        .unwrap();
        record(
            dir.path(),
            pool,
            &[QuotaEvent {
                windows: vec![window(QuotaWindow::SevenDay, 0.0, Some(9_000))],
                overage: false,
            }],
            500,
        )
        .unwrap();

        let windows = QuotaStore::read(dir.path()).pools[pool].clone();
        assert_eq!(windows.len(), 2);
        let seven_day = windows
            .iter()
            .find(|window| window.window == QuotaWindow::SevenDay)
            .unwrap();
        assert_eq!(seven_day.remaining_fraction, 0.1);
        assert_eq!(seven_day.seen_at, 2_000);
    }

    #[test]
    fn a_window_without_a_reset_time_stays_current() {
        let mut store = QuotaStore::default();
        store.record("p", &[window(QuotaWindow::Other, 0.4, None)], false, 1);

        assert_eq!(
            store.current("p", u64::MAX).unwrap().remaining_fraction,
            0.4
        );
    }

    #[test]
    fn text_names_the_window_its_percent_and_its_reset() {
        let report = QuotaReport {
            remaining_fraction: 0.14,
            reset_at: Some(1_795_899_600_000),
            window: Some(QuotaWindow::SevenDay),
            overage: false,
        };
        let over = QuotaReport {
            overage: true,
            ..report
        };

        assert_eq!(describe(&report), "14% of 7-day left");
        assert_eq!(report_text(&report), "14% of 7-day left, resets Sat 21:00");
        // The panel shows the machine's local time, so the reset part follows it.
        assert_eq!(
            panel_text(&over),
            format!(
                "14% of 7-day left, {}, using overage",
                reset_text(1_795_899_600_000)
            )
        );
        assert_eq!(
            describe(&QuotaReport {
                window: None,
                ..report
            }),
            "14% quota left"
        );
        assert_eq!(
            reset_text_with_offset(1_795_899_600_000, 0),
            "resets Sat 21:00"
        );
        assert_eq!(
            reset_text_with_offset(1_795_899_600_000, 3_600),
            "resets Sat 22:00"
        );
    }

    #[test]
    fn the_clock_text_is_the_reset_text_without_its_prefix() {
        let at = 1_795_899_600_000;

        assert_eq!(
            clock_text_with_offset(at, 3_600),
            reset_text_with_offset(at, 3_600).trim_start_matches("resets ")
        );
        assert_eq!(clock_text_with_offset(at, 0), "Sat 21:00");
        assert_eq!(clock_text_with_offset(at, 3_600), "Sat 22:00");
        assert_eq!(clock_text(at), reset_text(at).trim_start_matches("resets "));
    }

    fn report_text(report: &QuotaReport) -> String {
        format!(
            "{}, {}",
            describe(report),
            reset_text_with_offset(report.reset_at.unwrap(), 0)
        )
    }

    #[test]
    fn seen_times_read_in_the_largest_useful_unit() {
        let now = 10 * MS_PER_DAY;
        assert_eq!(seen_ago_text(now, now), "just now");
        assert_eq!(seen_ago_text(now - 45 * 60_000, now), "45 min ago");
        assert_eq!(seen_ago_text(now - 2 * MS_PER_HOUR, now), "2 h ago");
        assert_eq!(seen_ago_text(now - 3 * MS_PER_DAY, now), "3 d ago");
    }

    #[test]
    fn saving_leaves_no_temporary_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let event = QuotaEvent {
            windows: vec![window(QuotaWindow::SevenDay, 0.5, None)],
            overage: false,
        };

        record(dir.path(), "p", &[event], 1).unwrap();

        let entries: Vec<String> = std::fs::read_dir(dir.path().join("onerig"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(entries, ["quota.json"]);
    }

    fn gateway_lane(base_url: &str, model: &str) -> Lane {
        let mut lane = lane(HarnessKind::Claude);
        lane.base_url = Some(base_url.into());
        lane.model = Some(model.into());
        lane
    }

    fn gateway_status(updated_at: u64) -> crate::gateway::Status {
        crate::gateway::Status {
            v: 1,
            pid: 4242,
            listen: "127.0.0.1:4610".into(),
            updated_at,
            groups: std::collections::BTreeMap::from([(
                "g".to_string(),
                crate::gateway::GroupStatus {
                    api: "messages".into(),
                    members: vec![crate::gateway::MemberStatus {
                        name: "m".into(),
                        vendor: "api.anthropic.com".into(),
                        state: crate::gateway::MemberState::Ready,
                        until: None,
                        retry_at: None,
                        reason: None,
                    }],
                },
            )]),
        }
    }

    fn gateway_view(data_home: &Path, now_ms: u64) -> crate::gateway::View {
        crate::gateway::View::read(data_home, now_ms)
    }

    #[test]
    fn an_ours_lane_takes_the_group_report_with_the_status_time_over_the_store() {
        let dir = tempfile::tempdir().unwrap();
        crate::gateway::write_endpoint(dir.path(), "127.0.0.1:4610").unwrap();
        crate::gateway::write_status(dir.path(), &gateway_status(5_000)).unwrap();
        let lane = gateway_lane("http://127.0.0.1:4610", "g");
        let mut store = QuotaStore::default();
        store.record(
            &pool_key(&lane),
            &[window(QuotaWindow::SevenDay, 0.1, Some(9_000))],
            false,
            1,
        );

        let report = current_for_lane(&lane, &store, &gateway_view(dir.path(), 5_000), 5_000);

        assert_eq!(
            report,
            Some((
                QuotaReport {
                    remaining_fraction: 1.0,
                    reset_at: None,
                    window: None,
                    overage: false,
                },
                5_000,
            ))
        );
    }

    #[test]
    fn an_ours_lane_with_a_stale_or_missing_status_file_gives_no_report() {
        let dir = tempfile::tempdir().unwrap();
        crate::gateway::write_endpoint(dir.path(), "127.0.0.1:4610").unwrap();
        crate::gateway::write_status(dir.path(), &gateway_status(5_000)).unwrap();
        let lane = gateway_lane("http://127.0.0.1:4610", "g");
        let mut store = QuotaStore::default();
        store.record(
            &pool_key(&lane),
            &[window(QuotaWindow::SevenDay, 0.1, Some(9_000))],
            false,
            1,
        );

        let stale = gateway_view(dir.path(), 5_000 + crate::gateway::FRESH_MS);
        assert_eq!(current_for_lane(&lane, &store, &stale, 5_000), None);

        let empty = tempfile::tempdir().unwrap();
        crate::gateway::write_endpoint(empty.path(), "127.0.0.1:4610").unwrap();
        let missing = gateway_view(empty.path(), 5_000);
        assert_eq!(current_for_lane(&lane, &store, &missing, 5_000), None);
    }

    #[test]
    fn every_window_has_its_own_label() {
        for (window, label) in [
            (QuotaWindow::FiveHour, "5-hour"),
            (QuotaWindow::SevenDay, "7-day"),
            (QuotaWindow::ThirtyDay, "30-day"),
            (QuotaWindow::SevenDayOpus, "Opus 7-day"),
            (QuotaWindow::SevenDaySonnet, "Sonnet 7-day"),
            (QuotaWindow::Other, "quota"),
        ] {
            assert_eq!(window_label(window), label);
        }
    }

    #[test]
    fn a_models_own_week_counts_only_for_lanes_on_that_model() {
        let mut opus = lane(HarnessKind::Claude);
        opus.model = Some("claude-Opus-5-5".into());
        let mut sonnet = opus.clone();
        sonnet.model = Some("sonnet".into());
        let mut unnamed = opus.clone();
        unnamed.model = None;
        let mut store = QuotaStore::default();
        store.record(
            &pool_key(&opus),
            &[
                window(QuotaWindow::SevenDayOpus, 0.0, Some(9_000)),
                window(QuotaWindow::SevenDaySonnet, 0.2, Some(9_000)),
                window(QuotaWindow::SevenDay, 0.4, Some(9_000)),
            ],
            false,
            1_000,
        );
        let left = |lane: &Lane| {
            let gateway = crate::gateway::View::default();
            let (report, _) = current_for_lane(lane, &store, &gateway, 2_000).unwrap();
            report.remaining_fraction
        };

        assert_eq!(left(&opus), 0.0);
        assert_eq!(left(&sonnet), 0.2);
        // Its model is the account's default, which onerig does not know.
        assert_eq!(left(&unnamed), 0.0);
    }

    #[test]
    fn a_lane_on_another_gateway_gives_the_store_report() {
        let dir = tempfile::tempdir().unwrap();
        crate::gateway::write_endpoint(dir.path(), "127.0.0.1:4610").unwrap();
        crate::gateway::write_status(dir.path(), &gateway_status(5_000)).unwrap();
        let lane = gateway_lane("http://127.0.0.1:3425", "g");
        let mut store = QuotaStore::default();
        store.record(
            &pool_key(&lane),
            &[window(QuotaWindow::SevenDay, 0.4, Some(9_000))],
            false,
            2_000,
        );

        let report = current_for_lane(&lane, &store, &gateway_view(dir.path(), 5_000), 5_000);

        assert_eq!(
            report,
            Some((
                QuotaReport {
                    remaining_fraction: 0.4,
                    reset_at: Some(9_000),
                    window: Some(QuotaWindow::SevenDay),
                    overage: false,
                },
                2_000,
            ))
        );
    }
}
