//! What a lane with a `budget` has spent in its current period (step 50):
//! `budget.json` under `<data home>/onerig`.
//!
//! A period starts with the first job after the last one ended, as a harness's
//! own window does, so the file keeps one sum per lane and nothing has to be
//! trimmed. The budget is read before a job and written after it: a lane can go
//! over by the job that reaches the limit, and never starts another.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{self, Budget, Lane};
use crate::policy::Blocked;
use crate::quota::reset_text;
use crate::runner::{Job, Usage};
use crate::store::{money, tokens_text};

const USED_UP: &str = "budget used up, ";
/// How many sessions a lane keeps the last reported usage of.
const SESSIONS: usize = 20;

type Ledger = BTreeMap<String, Spent>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Spent {
    /// When the period started, unix milliseconds.
    since: u64,
    tokens: u64,
    /// Known cost in millionths of a dollar.
    cost_micros: u64,
    /// What each session last reported, newest last: a resumed job may report
    /// its session's running total, and only the difference is new.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sessions: Vec<(String, Usage)>,
}

impl Spent {
    fn is_over(&self, budget: &Budget, now: u64) -> bool {
        now >= self.resets_at(budget)
    }

    fn resets_at(&self, budget: &Budget) -> u64 {
        self.since.saturating_add(budget.per.ms())
    }

    fn reaches(&self, budget: &Budget) -> bool {
        let usd = budget.usd.and_then(config::usd_micros);
        usd.is_some_and(|limit| self.cost_micros >= limit)
            || budget.tokens.is_some_and(|limit| self.tokens >= limit)
    }

    /// `$3.20 of $5.00 a day`, or `budget used up, $5.02 of $5.00 a day`.
    fn text(&self, budget: &Budget) -> String {
        let used_up = if self.reaches(budget) { USED_UP } else { "" };
        let spent = match budget.usd {
            Some(_) => money(self.cost_micros),
            None => tokens_text(self.tokens),
        };
        format!("{used_up}{spent} of {}", budget.text())
    }

    /// The usage this job added, given what the session it continued reported
    /// before. Only a session a later job can continue is kept.
    fn counted(&mut self, job: &Job, session: Option<&str>, reported: Usage) -> Usage {
        let resumed = job.resume.as_deref();
        let before = self
            .sessions
            .iter()
            .position(|(known, _)| Some(known.as_str()) == resumed);
        let previous = before.map(|index| self.sessions.remove(index).1);
        if let Some(id) = session.or(resumed).filter(|_| job.persist) {
            self.sessions.push((id.to_string(), reported));
            let excess = self.sessions.len().saturating_sub(SESSIONS);
            self.sessions.drain(..excess);
        }
        previous.map_or(reported, |previous| {
            crate::run::session_difference(reported, previous)
        })
    }
}

/// `<data home>/onerig/budget.json`.
pub fn path(data_home: &Path) -> PathBuf {
    data_home.join("onerig").join("budget.json")
}

/// Why the lane may not start a job: its budget is used up until the period
/// ends, or what it spent cannot be read. `None` without a budget.
pub fn blocked(data_home: &Path, name: &str, lane: &Lane, now: u64) -> Option<Blocked> {
    let budget = lane.budget.as_ref()?;
    let spent = match spent(data_home, name, budget, now) {
        Ok(spent) => spent?,
        // The limit guards the owner's money, so an unreadable file stops the
        // lane instead of starting it again from zero.
        Err(reason) => {
            return Some(Blocked {
                reason,
                until: None,
            });
        }
    };
    spent.reaches(budget).then(|| Blocked {
        reason: spent.text(budget),
        until: Some(spent.resets_at(budget)),
    })
}

/// `$3.20 of $5.00 a day, resets Tue 13:00`, for the panel and doctor. `None`
/// without a budget.
pub fn panel_text(data_home: &Path, name: &str, lane: &Lane, now: u64) -> Option<String> {
    let budget = lane.budget.as_ref()?;
    Some(match spent(data_home, name, budget, now) {
        Ok(Some(spent)) => format!(
            "{}, {}",
            spent.text(budget),
            reset_text(spent.resets_at(budget))
        ),
        Ok(None) => Spent::default().text(budget),
        Err(reason) => reason,
    })
}

/// Whether a `panel_text` says the lane has to wait for its next period.
pub fn is_used_up(panel_text: &str) -> bool {
    panel_text.starts_with(USED_UP)
}

/// Adds what one job of the lane reported. `session` is the harness session it
/// opened or continued.
pub fn record(
    data_home: &Path,
    name: &str,
    lane: &Lane,
    job: &Job,
    session: Option<&str>,
    reported: Usage,
    now: u64,
) -> std::io::Result<()> {
    let Some(budget) = &lane.budget else {
        return Ok(());
    };
    if reported.is_all_zero() {
        return Ok(());
    }
    let path = path(data_home);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Two tabs or two onerigs may end a job at once, and a lost sum would let
    // the lane spend more than its budget.
    let lock = std::fs::File::create(path.with_extension("lock"))?;
    lock.lock()?;
    let mut ledger = read(&path).map_err(std::io::Error::other)?;
    let spent = ledger.entry(name.to_string()).or_default();
    if spent.is_over(budget, now) {
        *spent = Spent {
            since: now,
            sessions: std::mem::take(&mut spent.sessions),
            ..Spent::default()
        };
    }
    let counted = spent.counted(job, session, reported);
    let cost = config::job_cost(Some(&counted), lane.price.as_ref()).unwrap_or(0);
    spent.tokens = spent.tokens.saturating_add(counted.tokens());
    spent.cost_micros = spent.cost_micros.saturating_add(cost);
    let text = serde_json::to_string_pretty(&ledger).map_err(std::io::Error::other)?;
    crate::store::write_text_atomically_unique(&path, &text)
}

/// What the lane spent in the period that is running, if one is.
fn spent(data_home: &Path, name: &str, budget: &Budget, now: u64) -> Result<Option<Spent>, String> {
    let mut ledger = read(&path(data_home))?;
    Ok(ledger
        .remove(name)
        .filter(|spent| !spent.is_over(budget, now)))
}

fn read(path: &Path) -> Result<Ledger, String> {
    let problem = |error: String| {
        format!(
            "cannot read what the lane spent: {}: {error}; delete the file to start again from zero",
            path.display()
        )
    };
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|error| problem(error.to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::new()),
        Err(error) => Err(problem(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Period, Price};
    use crate::runner::Role;

    const NOW: u64 = 1_795_464_900_000;
    const DAY: u64 = 86_400_000;

    fn lane(budget: &str) -> Lane {
        let text = format!(
            "[roles]\nplanner = [\"w\"]\nreviewer = [\"w\"]\nworker = [\"w\"]\n\n\
             [lanes.w]\nharness = \"codex\"\nmodel = \"m\"\nbudget = {budget}\n"
        );
        config::parse(&text, false).unwrap().lanes["w"].clone()
    }

    fn job(resume: Option<&str>) -> Job {
        Job {
            role: Role::Worker,
            prompt: String::new(),
            cwd: PathBuf::new(),
            run_dir: PathBuf::new(),
            raw_log: PathBuf::new(),
            schema: None,
            resume: resume.map(str::to_string),
            persist: true,
            yolo: false,
        }
    }

    fn used(input: u64, cost_micros: Option<u64>) -> Usage {
        Usage {
            input,
            cost_micros,
            ..Usage::default()
        }
    }

    #[test]
    fn a_lane_is_blocked_from_the_job_that_reaches_its_budget_until_the_period_ends() {
        let data = tempfile::tempdir().unwrap();
        let lane = lane("{ usd = 5, per = \"day\" }");
        let spend = |micros, now| {
            record(
                data.path(),
                "w",
                &lane,
                &job(None),
                None,
                used(10, Some(micros)),
                now,
            )
            .unwrap();
        };
        assert_eq!(blocked(data.path(), "w", &lane, NOW), None);

        spend(4_990_000, NOW);
        assert_eq!(blocked(data.path(), "w", &lane, NOW + 1), None);
        spend(30_000, NOW + 1_000);

        assert_eq!(
            blocked(data.path(), "w", &lane, NOW + DAY - 1),
            Some(Blocked {
                reason: "budget used up, $5.02 of $5.00 a day".into(),
                until: Some(NOW + DAY),
            })
        );
        assert_eq!(blocked(data.path(), "other", &lane, NOW + 1), None);
        assert_eq!(blocked(data.path(), "w", &lane, NOW + DAY), None);

        // The next period starts with its first job, not when the last one ended.
        spend(6_000_000, NOW + 2 * DAY);
        assert_eq!(
            blocked(data.path(), "w", &lane, NOW + 2 * DAY)
                .unwrap()
                .until,
            Some(NOW + 3 * DAY)
        );
    }

    #[test]
    fn a_token_budget_counts_every_kind_and_a_dollar_budget_uses_the_lanes_price() {
        let data = tempfile::tempdir().unwrap();
        let tokens = lane("{ tokens = 100, per = \"week\" }");
        let mut priced = lane("{ usd = 1.5, per = \"month\" }");
        priced.price = Some(Price {
            input: Some(2.0),
            ..Price::default()
        });
        let all = Usage {
            input: 25,
            output: 25,
            cache_read: 25,
            cache_write: 25,
            cost_micros: None,
        };

        record(data.path(), "t", &tokens, &job(None), None, all, NOW).unwrap();
        let million = used(1_000_000, None);
        record(data.path(), "p", &priced, &job(None), None, million, NOW).unwrap();

        let reason = |name, lane| blocked(data.path(), name, lane, NOW).unwrap().reason;
        assert_eq!(
            reason("t", &tokens),
            "budget used up, 100 of 100 tokens a week"
        );
        assert_eq!(
            reason("p", &priced),
            "budget used up, $2.00 of $1.50 a month"
        );
    }

    #[test]
    fn a_resumed_session_that_reports_its_running_total_counts_only_what_is_new() {
        let data = tempfile::tempdir().unwrap();
        let lane = lane("{ tokens = 1000, per = \"day\" }");
        let text = |now| panel_text(data.path(), "w", &lane, now).unwrap();

        record(
            data.path(),
            "w",
            &lane,
            &job(None),
            Some("s"),
            used(300, None),
            NOW,
        )
        .unwrap();
        // The harness names the session again, or leaves it out on a resume.
        record(
            data.path(),
            "w",
            &lane,
            &job(Some("s")),
            Some("s"),
            used(500, None),
            NOW,
        )
        .unwrap();
        record(
            data.path(),
            "w",
            &lane,
            &job(Some("s")),
            None,
            used(600, None),
            NOW,
        )
        .unwrap();
        assert!(
            text(NOW).starts_with("600 of 1.0k tokens a day, resets "),
            "{}",
            text(NOW)
        );

        // The total goes on over the end of the period, and is not counted again.
        let next = NOW + DAY;
        assert_eq!(text(next), "0 of 1.0k tokens a day");
        record(
            data.path(),
            "w",
            &lane,
            &job(Some("s")),
            None,
            used(650, None),
            next,
        )
        .unwrap();
        assert!(text(next).starts_with("50 of"), "{}", text(next));
    }

    #[test]
    fn jobs_that_end_at_once_are_all_counted() {
        let data = tempfile::tempdir().unwrap();
        let lane = lane("{ tokens = 1000000, per = \"day\" }");

        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..5 {
                        record(
                            data.path(),
                            "w",
                            &lane,
                            &job(None),
                            None,
                            used(1, None),
                            NOW,
                        )
                        .unwrap();
                    }
                });
            }
        });

        let budget = lane.budget.unwrap();
        let spent = spent(data.path(), "w", &budget, NOW).unwrap().unwrap();
        assert_eq!(spent.tokens, 40);
    }

    #[test]
    fn a_damaged_file_stops_the_lanes_that_have_a_budget_and_no_other() {
        let data = tempfile::tempdir().unwrap();
        let mut lane = lane("{ usd = 5, per = \"day\" }");
        std::fs::create_dir_all(data.path().join("onerig")).unwrap();
        std::fs::write(path(data.path()), "{").unwrap();

        let stopped = blocked(data.path(), "w", &lane, NOW).unwrap();
        assert!(stopped.reason.contains("budget.json"), "{}", stopped.reason);
        assert_eq!(stopped.until, None);
        assert!(
            record(
                data.path(),
                "w",
                &lane,
                &job(None),
                None,
                used(1, None),
                NOW
            )
            .is_err()
        );

        lane.budget = None;
        assert_eq!(blocked(data.path(), "w", &lane, NOW), None);
        assert_eq!(panel_text(data.path(), "w", &lane, NOW), None);
    }

    #[test]
    fn a_job_that_reported_nothing_starts_no_period() {
        let data = tempfile::tempdir().unwrap();
        let lane = lane("{ usd = 5, per = \"day\" }");
        assert_eq!(lane.budget.unwrap().per, Period::Day);

        record(
            data.path(),
            "w",
            &lane,
            &job(None),
            None,
            Usage::default(),
            NOW,
        )
        .unwrap();

        assert!(!path(data.path()).exists());
    }
}
