//! The key and member states of a gateway, and the answer for a group with
//! no ready member (design sections 4.4 and 4.5). Everything here is in
//! memory only: a restart forgets it.

use std::collections::{BTreeMap, HashMap};

use onerig_core::gateway::MemberState;

use crate::config::Upstream;
use crate::verdict::{SPENT_RETRY_MS, Verdict};

/// A key's id: its `key_env`, or `upstream:<name>` for an upstream without a
/// key. Two upstreams with one `key_env` share a key, so they share its
/// state.
pub fn key_id(upstream: &Upstream) -> String {
    match &upstream.key_env {
        Some(variable) => variable.clone(),
        None => format!("upstream:{}", upstream.name),
    }
}

/// One member of a group: its upstream and the model it asks for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MemberId {
    pub upstream: String,
    pub model: String,
}

/// A key that is not ready: spent until a time, or refused until restart.
#[derive(Debug)]
enum KeyState {
    Spent(u64),
    Refused,
}

/// The keys and members that are not ready, in memory only (a restart
/// forgets them).
#[derive(Debug, Default)]
pub struct States {
    keys: BTreeMap<String, KeyState>,
    members: HashMap<MemberId, u64>,
}

impl States {
    /// Ready: the key is neither spent (until a time still to come) nor
    /// refused, and the member is not cooling.
    pub fn is_ready(&self, key: &str, member: &MemberId, now_ms: u64) -> bool {
        self.key_ready(key, now_ms) && self.member_ready(member, now_ms)
    }

    fn key_ready(&self, key: &str, now_ms: u64) -> bool {
        match self.keys.get(key) {
            None => true,
            Some(KeyState::Refused) => false,
            Some(KeyState::Spent(until)) => now_ms >= *until,
        }
    }

    fn member_ready(&self, member: &MemberId, now_ms: u64) -> bool {
        match self.members.get(member) {
            None => true,
            Some(until) => now_ms >= *until,
        }
    }

    /// `Ready`, `PassOn`: no change. `KeySpent`: the key spent until now +
    /// `SPENT_RETRY_MS`. `KeyRefused`: refused. `RateLimited { until_ms }`:
    /// the member cooling until then. `Cool { Some(d) }`: cooling until now +
    /// d; `Cool { None }`: until restart. A member already cooling longer
    /// keeps the longer time. A refused key stays refused: a later spent
    /// answer does not change it.
    pub fn apply(&mut self, key: &str, member: &MemberId, verdict: &Verdict, now_ms: u64) {
        match verdict {
            Verdict::Ready | Verdict::PassOn => {}
            Verdict::KeySpent => {
                if !matches!(self.keys.get(key), Some(KeyState::Refused)) {
                    self.keys
                        .insert(key.to_string(), KeyState::Spent(now_ms + SPENT_RETRY_MS));
                }
            }
            Verdict::KeyRefused => {
                self.keys.insert(key.to_string(), KeyState::Refused);
            }
            Verdict::RateLimited { until_ms } => self.cool(member, *until_ms),
            Verdict::Cool {
                for_ms: Some(duration),
            } => self.cool(member, now_ms + duration),
            Verdict::Cool { for_ms: None } => self.cool(member, u64::MAX),
        }
    }

    fn cool(&mut self, member: &MemberId, until_ms: u64) {
        let kept = match self.members.get(member) {
            Some(existing) => (*existing).max(until_ms),
            None => until_ms,
        };
        self.members.insert(member.clone(), kept);
    }

    /// What one member reports in the status file (design section 6): the
    /// first of refused, spent, cooling and ready that applies, with the
    /// `until` of a cooling member and the `retry_at` of a spent key. A
    /// member cooling until a restart has no `until`; a time that has passed
    /// no longer counts.
    pub fn member_state(
        &self,
        key: &str,
        member: &MemberId,
        now_ms: u64,
    ) -> (MemberState, Option<u64>, Option<u64>) {
        match self.keys.get(key) {
            Some(KeyState::Refused) => return (MemberState::Refused, None, None),
            Some(KeyState::Spent(until)) if *until > now_ms => {
                return (MemberState::Spent, None, Some(*until));
            }
            _ => {}
        }
        match self.members.get(member) {
            Some(until) if *until > now_ms => {
                let until = (*until != u64::MAX).then_some(*until);
                (MemberState::Cooling, until, None)
            }
            _ => (MemberState::Ready, None, None),
        }
    }

    /// When the first of these (key id, member) pairs is ready again:
    /// `now_ms` if one is ready now; `None` when none ever is (each one
    /// refused or cooling until restart).
    pub fn renews_at(&self, members: &[(String, MemberId)], now_ms: u64) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        for (key, member) in members {
            let Some(time) = self.pair_ready_at(key, member, now_ms) else {
                continue;
            };
            earliest = Some(earliest.map_or(time, |best| best.min(time)));
        }
        earliest
    }

    fn pair_ready_at(&self, key: &str, member: &MemberId, now_ms: u64) -> Option<u64> {
        let key_time = match self.keys.get(key) {
            None => now_ms,
            Some(KeyState::Refused) => return None,
            Some(KeyState::Spent(until)) => (*until).max(now_ms),
        };
        let member_time = self.members.get(member).copied().unwrap_or(now_ms);
        if member_time == u64::MAX {
            return None;
        }
        Some(key_time.max(member_time))
    }

    /// Whether every one of these keys is refused (and there is at least
    /// one).
    pub fn all_refused(&self, keys: &[String]) -> bool {
        !keys.is_empty()
            && keys
                .iter()
                .all(|key| matches!(self.keys.get(key), Some(KeyState::Refused)))
    }
}

/// The answer for a group with no ready member (design 4.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupOut {
    pub status: u16,
    pub message: String,
    pub retry_after: Option<u64>,
    pub no_retry: bool,
}

pub fn group_out(
    group: &str,
    renews_at: Option<u64>,
    refused: Option<&[String]>,
    now_ms: u64,
) -> GroupOut {
    if let Some(upstreams) = refused {
        return GroupOut {
            status: 401,
            message: format!(
                "onerig-gateway: every member of group {group} was refused (key refused for {})",
                upstreams.join(", ")
            ),
            retry_after: None,
            no_retry: true,
        };
    }
    let Some(renew_at) = renews_at else {
        return GroupOut {
            status: 429,
            message: format!("onerig-gateway: group {group} has no member with quota"),
            retry_after: None,
            no_retry: true,
        };
    };
    let message = format!(
        "onerig-gateway: group {group} has no member with quota; the first renews at {} UTC",
        clock(renew_at / 1000)
    );
    let wait_ms = renew_at.saturating_sub(now_ms);
    if wait_ms <= 60_000 {
        GroupOut {
            status: 429,
            message,
            retry_after: Some(wait_ms.div_ceil(1000).max(1)),
            no_retry: false,
        }
    } else {
        GroupOut {
            status: 429,
            message,
            retry_after: None,
            no_retry: true,
        }
    }
}

/// The `HH:MM:SS` of a time, in UTC (the day part is dropped).
pub(crate) fn clock(seconds_since_epoch: u64) -> String {
    let day = seconds_since_epoch % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3_600, (day / 60) % 60, day % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Api, KeyHeader, Proxy};

    fn upstream(name: &str, key_env: Option<&str>) -> Upstream {
        Upstream {
            name: name.to_string(),
            api: Api::Messages,
            url: "https://example.com".to_string(),
            key_env: key_env.map(str::to_string),
            key_header: KeyHeader::XApiKey,
            vendor: "example.com".to_string(),
            proxy: Proxy::None,
        }
    }

    fn member(upstream: &str, model: &str) -> MemberId {
        MemberId {
            upstream: upstream.to_string(),
            model: model.to_string(),
        }
    }

    #[test]
    fn a_key_id_is_its_env_or_the_upstream_without_a_key() {
        assert_eq!(key_id(&upstream("a", Some("A_KEY"))), "A_KEY");
        assert_eq!(key_id(&upstream("local", None)), "upstream:local");
    }

    #[test]
    fn a_new_state_is_ready() {
        let states = States::default();

        assert!(states.is_ready("A_KEY", &member("a", "m"), 0));
    }

    #[test]
    fn a_spent_key_is_ready_again_after_thirty_minutes() {
        let mut states = States::default();
        let m = member("a", "m");

        states.apply("A_KEY", &m, &Verdict::KeySpent, 1_000);

        assert!(!states.is_ready("A_KEY", &m, 1_000));
        assert!(!states.is_ready("A_KEY", &m, 1_000 + SPENT_RETRY_MS - 1));
        assert!(states.is_ready("A_KEY", &m, 1_000 + SPENT_RETRY_MS));
    }

    #[test]
    fn a_refused_key_is_shared_by_two_upstreams_with_one_key_env() {
        let mut states = States::default();
        let a = upstream("a", Some("SHARED"));
        let b = upstream("b", Some("SHARED"));
        let first = member("a", "m");
        let second = member("b", "m");

        states.apply(&key_id(&a), &first, &Verdict::KeyRefused, 0);

        assert!(!states.is_ready(&key_id(&a), &first, 0));
        assert!(!states.is_ready(&key_id(&b), &second, 0));
        assert_eq!(states.renews_at(&[(key_id(&b), second)], 0), None);
    }

    #[test]
    fn a_refused_key_stays_refused_when_a_spent_answer_comes_later() {
        let mut states = States::default();
        let m = member("a", "m");

        states.apply("A_KEY", &m, &Verdict::KeyRefused, 0);
        states.apply("A_KEY", &m, &Verdict::KeySpent, 0);

        assert!(!states.is_ready("A_KEY", &m, SPENT_RETRY_MS + 1));
        assert!(states.all_refused(&["A_KEY".to_string()]));
    }

    #[test]
    fn a_rate_limited_member_cools_until_its_time() {
        let mut states = States::default();
        let m = member("a", "m");

        states.apply(
            "A_KEY",
            &m,
            &Verdict::RateLimited { until_ms: 5_000 },
            1_000,
        );

        assert!(!states.is_ready("A_KEY", &m, 4_999));
        assert!(states.is_ready("A_KEY", &m, 5_000));
    }

    #[test]
    fn a_member_cools_for_its_duration_or_until_restart() {
        let mut states = States::default();
        let short = member("a", "short");
        let forever = member("a", "forever");

        states.apply(
            "A_KEY",
            &short,
            &Verdict::Cool {
                for_ms: Some(30_000),
            },
            0,
        );
        states.apply("A_KEY", &forever, &Verdict::Cool { for_ms: None }, 0);

        assert!(!states.is_ready("A_KEY", &short, 29_999));
        assert!(states.is_ready("A_KEY", &short, 30_000));
        assert!(!states.is_ready("A_KEY", &forever, u64::MAX - 1));
        assert_eq!(states.renews_at(&[("A_KEY".to_string(), forever)], 0), None);
    }

    #[test]
    fn a_member_already_cooling_longer_keeps_the_longer_time() {
        let mut states = States::default();
        let m = member("a", "m");

        states.apply(
            "A_KEY",
            &m,
            &Verdict::Cool {
                for_ms: Some(60_000),
            },
            0,
        );
        states.apply(
            "A_KEY",
            &m,
            &Verdict::Cool {
                for_ms: Some(30_000),
            },
            0,
        );

        assert!(!states.is_ready("A_KEY", &m, 59_999));
        assert!(states.is_ready("A_KEY", &m, 60_000));
    }

    #[test]
    fn renews_at_is_now_for_a_ready_member() {
        let states = States::default();
        let m = member("a", "m");

        assert_eq!(states.renews_at(&[("A_KEY".to_string(), m)], 42), Some(42));
    }

    #[test]
    fn renews_at_takes_the_earliest_of_several() {
        let mut states = States::default();
        let slow = member("a", "slow");
        let soon = member("b", "soon");

        states.apply(
            "A_KEY",
            &slow,
            &Verdict::Cool {
                for_ms: Some(50_000),
            },
            0,
        );
        states.apply(
            "B_KEY",
            &soon,
            &Verdict::Cool {
                for_ms: Some(10_000),
            },
            0,
        );

        let pairs = [("A_KEY".to_string(), slow), ("B_KEY".to_string(), soon)];

        assert_eq!(states.renews_at(&pairs, 0), Some(10_000));
    }

    #[test]
    fn renews_at_is_none_when_every_member_is_out_until_restart() {
        let mut states = States::default();
        let m = member("a", "m");

        states.apply("A_KEY", &m, &Verdict::Cool { for_ms: None }, 0);

        assert_eq!(states.renews_at(&[("A_KEY".to_string(), m)], 0), None);
    }

    #[test]
    fn all_refused_needs_at_least_one_and_every_one_refused() {
        let mut states = States::default();
        let m = member("a", "m");

        assert!(!states.all_refused(&[]));
        assert!(!states.all_refused(&["A_KEY".to_string()]));

        states.apply("A_KEY", &m, &Verdict::KeyRefused, 0);

        assert!(states.all_refused(&["A_KEY".to_string()]));
        assert!(!states.all_refused(&["A_KEY".to_string(), "B_KEY".to_string()]));
    }

    #[test]
    fn a_group_out_401_names_the_refused_upstreams() {
        let out = group_out("g", None, Some(&["a".to_string(), "b".to_string()]), 0);

        assert_eq!(out.status, 401);
        assert_eq!(
            out.message,
            "onerig-gateway: every member of group g was refused (key refused for a, b)"
        );
        assert_eq!(out.retry_after, None);
        assert!(out.no_retry);
    }

    #[test]
    fn a_group_out_within_a_minute_carries_a_retry_after() {
        let now = 0;
        let out = group_out("g", Some(now + 30_000), None, now);

        assert_eq!(out.status, 429);
        assert_eq!(
            out.message,
            "onerig-gateway: group g has no member with quota; the first renews at 00:00:30 UTC"
        );
        assert_eq!(out.retry_after, Some(30));
        assert!(!out.no_retry);
    }

    #[test]
    fn a_group_out_at_exactly_sixty_seconds_still_carries_a_retry_after() {
        let now = 1_000;
        let out = group_out("g", Some(now + 60_000), None, now);

        assert_eq!(out.retry_after, Some(60));
        assert!(!out.no_retry);
    }

    #[test]
    fn a_group_out_at_sixty_one_seconds_does_not() {
        let now = 1_000;
        let out = group_out("g", Some(now + 61_000), None, now);

        assert_eq!(out.retry_after, None);
        assert!(out.no_retry);
    }

    #[test]
    fn a_group_out_rounds_seconds_up_and_never_below_one() {
        let out = group_out("g", Some(1), None, 0);
        assert_eq!(out.retry_after, Some(1));

        let out = group_out("g", Some(1_500), None, 1_000);
        assert_eq!(out.retry_after, Some(1));
    }

    #[test]
    fn a_group_out_renewing_now_still_waits_one_second() {
        let now = 5_000;
        let out = group_out("g", Some(now), None, now);

        assert_eq!(out.retry_after, Some(1));
        assert!(!out.no_retry);
    }

    #[test]
    fn a_group_out_with_no_renewal_has_no_retry_after() {
        let out = group_out("g", None, None, 0);

        assert_eq!(out.status, 429);
        assert_eq!(
            out.message,
            "onerig-gateway: group g has no member with quota"
        );
        assert_eq!(out.retry_after, None);
        assert!(out.no_retry);
    }

    #[test]
    fn the_clock_is_the_utc_time_of_day() {
        assert_eq!(clock(0), "00:00:00");
        assert_eq!(clock(86_400 + 3_661), "01:01:01");
    }

    #[test]
    fn a_ready_member_reports_ready_with_no_times() {
        let states = States::default();

        assert_eq!(
            states.member_state("A_KEY", &member("a", "m"), 0),
            (MemberState::Ready, None, None)
        );
    }

    #[test]
    fn a_refused_key_reports_refused() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply("A_KEY", &m, &Verdict::KeyRefused, 0);

        assert_eq!(
            states.member_state("A_KEY", &m, 0),
            (MemberState::Refused, None, None)
        );
    }

    #[test]
    fn a_spent_key_reports_spent_with_its_retry_time() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply("A_KEY", &m, &Verdict::KeySpent, 1_000);

        assert_eq!(
            states.member_state("A_KEY", &m, 1_000),
            (MemberState::Spent, None, Some(1_000 + SPENT_RETRY_MS))
        );
    }

    #[test]
    fn a_spent_key_whose_time_has_passed_reports_ready() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply("A_KEY", &m, &Verdict::KeySpent, 1_000);

        assert_eq!(
            states.member_state("A_KEY", &m, 1_000 + SPENT_RETRY_MS),
            (MemberState::Ready, None, None)
        );
    }

    #[test]
    fn a_cooling_member_reports_cooling_with_its_until() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply(
            "A_KEY",
            &m,
            &Verdict::RateLimited { until_ms: 5_000 },
            1_000,
        );

        assert_eq!(
            states.member_state("A_KEY", &m, 1_000),
            (MemberState::Cooling, Some(5_000), None)
        );
    }

    #[test]
    fn a_member_cooling_until_restart_reports_cooling_without_an_until() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply("A_KEY", &m, &Verdict::Cool { for_ms: None }, 0);

        assert_eq!(
            states.member_state("A_KEY", &m, 0),
            (MemberState::Cooling, None, None)
        );
    }

    #[test]
    fn a_cooling_member_whose_time_has_passed_reports_ready() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply(
            "A_KEY",
            &m,
            &Verdict::RateLimited { until_ms: 5_000 },
            1_000,
        );

        assert_eq!(
            states.member_state("A_KEY", &m, 5_000),
            (MemberState::Ready, None, None)
        );
    }

    #[test]
    fn a_refused_key_comes_before_a_cooling_member() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply("A_KEY", &m, &Verdict::KeyRefused, 0);
        states.apply("A_KEY", &m, &Verdict::RateLimited { until_ms: 5_000 }, 0);

        assert_eq!(
            states.member_state("A_KEY", &m, 0),
            (MemberState::Refused, None, None)
        );
    }

    #[test]
    fn a_spent_key_comes_before_a_cooling_member() {
        let mut states = States::default();
        let m = member("a", "m");
        states.apply("A_KEY", &m, &Verdict::KeySpent, 0);
        states.apply("A_KEY", &m, &Verdict::RateLimited { until_ms: 5_000 }, 0);

        assert_eq!(
            states.member_state("A_KEY", &m, 0),
            (MemberState::Spent, None, Some(SPENT_RETRY_MS))
        );
    }
}
