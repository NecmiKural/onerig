//! The interface the run state machine uses to run jobs, and the data that
//! crosses it. The real runner combines an adapter with the process driver;
//! tests use a scripted one.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The chat session's deciding agent (step 46); it runs jobs with an MCP
    /// server and never changes files itself.
    Lead,
    Planner,
    Worker,
    Reviewer,
}

/// One subprocess call of a harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub role: Role,
    pub prompt: String,
    /// The run's worktree.
    pub cwd: PathBuf,
    /// Where files a harness call needs are written.
    pub run_dir: PathBuf,
    /// Where the raw output of a failed job is kept.
    pub raw_log: PathBuf,
    /// JSON Schema text, when a structured result is wanted.
    pub schema: Option<&'static str>,
    /// A harness session to continue, when the lane kept one.
    pub resume: Option<String>,
    /// Whether the harness may keep this job's session for a later job.
    pub persist: bool,
    /// A lead job run with the owner's `[lead] yolo`: any shell command,
    /// merge and push included. Adapters read it on `Role::Lead` only.
    pub yolo: bool,
}

/// The tokens a job reported and, when the harness says, what it cost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Millionths of a dollar; `None` when the harness reports no cost.
    pub cost_micros: Option<u64>,
}

impl Usage {
    /// Adds another usage of the same job; a cost stays known while either side knows one.
    pub fn add(&mut self, other: Usage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.cost_micros = match (self.cost_micros, other.cost_micros) {
            (Some(mine), Some(theirs)) => Some(mine.saturating_add(theirs)),
            (known, None) | (None, known) => known,
        };
    }

    /// Every kind of token added up.
    pub fn tokens(&self) -> u64 {
        [self.input, self.output, self.cache_read, self.cache_write]
            .into_iter()
            .fold(0, u64::saturating_add)
    }

    /// No tokens and no cost: the harness told onerig nothing it can count.
    pub fn is_all_zero(&self) -> bool {
        self.input == 0
            && self.output == 0
            && self.cache_read == 0
            && self.cache_write == 0
            && self.cost_micros.unwrap_or(0) == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWindow {
    FiveHour,
    SevenDay,
    ThirtyDay,
    /// Claude's week for one model family, beside the account's own week.
    SevenDayOpus,
    SevenDaySonnet,
    Other,
}

impl QuotaWindow {
    /// The model family the window counts alone; `None` for a window that
    /// counts all work on the account.
    pub fn model_family(self) -> Option<&'static str> {
        match self {
            QuotaWindow::SevenDayOpus => Some("opus"),
            QuotaWindow::SevenDaySonnet => Some("sonnet"),
            QuotaWindow::FiveHour
            | QuotaWindow::SevenDay
            | QuotaWindow::ThirtyDay
            | QuotaWindow::Other => None,
        }
    }
}

/// One usage window a harness reported while a job ran (step 14b).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindowReport {
    pub window: QuotaWindow,
    pub remaining_fraction: f64,
    /// Unix milliseconds.
    pub reset_at: Option<u64>,
}

/// Every window of one `rate_limit_event`, and whether paid overage is in use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaEvent {
    pub windows: Vec<QuotaWindowReport>,
    #[serde(default)]
    pub overage: bool,
}

/// What a harness reports while a job runs, reduced to what onerig shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessEvent {
    Started { model: Option<String> },
    Session { id: String },
    Text { text: String },
    Tool { name: String, detail: String },
    Blocked { command: String },
    Usage(Usage),
    Quota(QuotaEvent),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outcome {
    Done {
        text: String,
        structured: Option<serde_json::Value>,
    },
    Failed {
        kind: FailureKind,
        message: String,
        /// Unix milliseconds.
        reset_at: Option<u64>,
    },
}

impl Outcome {
    /// A failure with no known reset time.
    pub fn failed(kind: FailureKind, message: impl Into<String>) -> Outcome {
        Outcome::Failed {
            kind,
            message: message.into(),
            reset_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The account's allowance is used up, or the provider refuses for load or balance.
    Quota,
    /// The harness says the user is not logged in.
    Auth,
    /// The driver killed the job.
    Timeout,
    /// The harness said the conversation no longer fits the model's context
    /// window.
    ContextOverflow,
    /// Anything else, including a result the adapter does not recognise.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "type", content = "message", rename_all = "snake_case")]
pub enum ProbeError {
    #[error("{0}")]
    Missing(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    NotLoggedIn(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QuotaReport {
    pub remaining_fraction: f64,
    /// Unix milliseconds.
    pub reset_at: Option<u64>,
    /// The window the figure belongs to, when the harness names one.
    #[serde(default)]
    pub window: Option<QuotaWindow>,
    /// Paid overage keeps the account working after the window runs out.
    #[serde(default)]
    pub overage: bool,
}

pub trait Runner {
    /// Check that a lane can run. Makes no model call.
    fn preflight(&mut self, lane: &str) -> Result<Probe, ProbeError>;
    /// Remaining quota of a lane, when its harness can report it for free.
    fn quota(&mut self, lane: &str) -> Option<QuotaReport>;
    /// Run one job to its end. `on_spawn` receives the process group of a
    /// harness process when it starts; `on_event` each event as it arrives.
    fn run(
        &mut self,
        lane: &str,
        job: &Job,
        on_spawn: &mut dyn FnMut(i32),
        on_event: &mut dyn FnMut(HarnessEvent),
    ) -> Outcome;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // The run log and the test scripts both depend on these exact shapes.
    #[test]
    fn a_failed_outcome_is_written_the_way_the_log_documents_it() {
        let outcome = Outcome::Failed {
            kind: FailureKind::Quota,
            message: "balance is empty".into(),
            reset_at: None,
        };

        assert_eq!(
            serde_json::to_value(&outcome).unwrap(),
            json!({ "type": "failed", "kind": "quota", "message": "balance is empty", "reset_at": null })
        );
    }

    #[test]
    fn a_blocked_event_is_written_with_its_command() {
        let blocked = HarnessEvent::Blocked {
            command: "git push".into(),
        };

        assert_eq!(
            serde_json::to_value(&blocked).unwrap(),
            json!({ "type": "blocked", "command": "git push" })
        );
    }

    #[test]
    fn a_session_event_is_written_with_its_id() {
        let session = HarnessEvent::Session {
            id: "ses_abcd".into(),
        };

        assert_eq!(
            serde_json::to_value(&session).unwrap(),
            json!({ "type": "session", "id": "ses_abcd" })
        );
    }

    #[test]
    fn harness_events_are_tagged_with_a_snake_case_type() {
        let tool = HarnessEvent::Tool {
            name: "edit".into(),
            detail: "src/http.rs".into(),
        };
        let text: HarnessEvent =
            serde_json::from_value(json!({ "type": "text", "text": "hi" })).unwrap();

        assert_eq!(
            serde_json::to_value(&tool).unwrap(),
            json!({ "type": "tool", "name": "edit", "detail": "src/http.rs" })
        );
        assert_eq!(text, HarnessEvent::Text { text: "hi".into() });
    }

    #[test]
    fn a_usage_event_is_written_with_its_fields() {
        let usage = HarnessEvent::Usage(Usage {
            input: 6,
            output: 514,
            cache_read: 15_414,
            cache_write: 1_291,
            cost_micros: Some(11_857),
        });

        assert_eq!(
            serde_json::to_value(&usage).unwrap(),
            json!({
                "type": "usage",
                "input": 6,
                "output": 514,
                "cache_read": 15_414,
                "cache_write": 1_291,
                "cost_micros": 11_857,
            })
        );
        let read: HarnessEvent = serde_json::from_value(json!({
            "type": "usage",
            "input": 6,
            "output": 514,
            "cache_read": 15_414,
            "cache_write": 1_291,
            "cost_micros": 11_857,
        }))
        .unwrap();
        assert_eq!(read, usage);
    }

    #[test]
    fn a_quota_event_is_written_with_each_window_and_the_overage_flag() {
        let quota = HarnessEvent::Quota(QuotaEvent {
            windows: vec![
                QuotaWindowReport {
                    window: QuotaWindow::FiveHour,
                    remaining_fraction: 0.7,
                    reset_at: Some(1_795_473_000_000),
                },
                QuotaWindowReport {
                    window: QuotaWindow::SevenDay,
                    remaining_fraction: 0.32,
                    reset_at: None,
                },
            ],
            overage: true,
        });

        assert_eq!(
            serde_json::to_value(&quota).unwrap(),
            json!({
                "type": "quota",
                "windows": [
                    { "window": "five_hour", "remaining_fraction": 0.7,
                      "reset_at": 1_795_473_000_000u64 },
                    { "window": "seven_day", "remaining_fraction": 0.32, "reset_at": null },
                ],
                "overage": true,
            })
        );
    }

    #[test]
    fn usage_adds_tokens_and_keeps_a_cost_known_on_either_side() {
        let mut total = Usage {
            input: 2,
            output: 3,
            cache_read: 5,
            cache_write: 7,
            cost_micros: Some(11),
        };
        total.add(Usage {
            input: 13,
            output: 17,
            cache_read: 19,
            cache_write: 23,
            cost_micros: None,
        });
        total.add(Usage {
            cost_micros: Some(29),
            ..Usage::default()
        });

        assert_eq!(
            total,
            Usage {
                input: 15,
                output: 20,
                cache_read: 24,
                cache_write: 30,
                cost_micros: Some(40),
            }
        );
    }

    #[test]
    fn a_usage_with_no_tokens_and_no_cost_is_all_zero() {
        assert!(Usage::default().is_all_zero());
        assert!(
            Usage {
                cost_micros: Some(0),
                ..Usage::default()
            }
            .is_all_zero()
        );
        assert!(
            !Usage {
                input: 1,
                ..Usage::default()
            }
            .is_all_zero()
        );
        assert!(
            !Usage {
                cost_micros: Some(1),
                ..Usage::default()
            }
            .is_all_zero()
        );
    }
}
