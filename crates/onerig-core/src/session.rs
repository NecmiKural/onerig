//! Chat session persistence on disk (design sections 5 and 8):
//! `<repo>/.onerig/sessions/<session id>/transcript.jsonl`, `lock`, and `raw-<n>.log`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{SessionModels, parse_session_models, session_models_to_toml};
use crate::store::{
    Lock, LockError, Phase, RunDir, StoreError, UsageTotals, append_jsonl, create_sub_dir,
    format_error, io_error, open_dir, read_jsonl, sorted_entries, write_text_atomically,
};
use crate::turn::{ChatMessage, Proposal};

/// `<repo>/.onerig/sessions`.
pub fn sessions_root(repo: &Path) -> PathBuf {
    repo.join(".onerig").join("sessions")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDir {
    path: PathBuf,
}

impl SessionDir {
    pub fn create(repo: &Path, session_id: &str) -> Result<SessionDir, StoreError> {
        let path = create_sub_dir(&sessions_root(repo), session_id)?;
        Ok(SessionDir { path })
    }

    pub fn open(repo: &Path, session_id: &str) -> Result<SessionDir, StoreError> {
        let path = open_dir(sessions_root(repo).join(session_id), session_id)?;
        Ok(SessionDir { path })
    }

    /// The newest session that has a transcript with at least one record; a
    /// session opened and never used is never "the latest".
    pub fn latest(repo: &Path) -> Result<Option<String>, StoreError> {
        let root = sessions_root(repo);
        Ok(sorted_entries(&root)?
            .into_iter()
            .find(|id| has_records(&root.join(id))))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn lock(&self) -> Result<Lock, LockError> {
        Lock::acquire_file(self.path.join("lock"))
    }

    pub fn raw_log_path(&self, seq: u64) -> PathBuf {
        self.path.join(format!("raw-{seq}.log"))
    }

    /// Scans `raw-*.log` files in the session directory and returns the next sequence number.
    pub fn next_raw_log_seq(&self) -> u64 {
        let max = std::fs::read_dir(&self.path)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|name| {
                name.strip_prefix("raw-")?
                    .strip_suffix(".log")?
                    .parse::<u64>()
                    .ok()
            })
            .max();
        max.map_or(1, |n| n + 1)
    }

    pub fn append(&self, record: &TranscriptRecord) -> Result<(), StoreError> {
        append_jsonl(&self.transcript_path(), record)
    }

    pub fn read_transcript(&self) -> Result<Vec<TranscriptRecord>, StoreError> {
        read_jsonl(&self.transcript_path())
    }

    /// The session's usage totals; absent or unreadable totals start empty.
    pub fn read_usage(&self) -> Result<UsageTotals, StoreError> {
        let path = self.usage_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| format_error(&path, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UsageTotals::default()),
            Err(e) => Err(io_error(&path, e)),
        }
    }

    pub fn write_usage(&self, totals: &UsageTotals) -> Result<(), StoreError> {
        let path = self.usage_path();
        let text = serde_json::to_string_pretty(totals).map_err(|e| format_error(&path, e))?;
        write_text_atomically(&path, &text).map_err(|e| io_error(&path, e))
    }

    pub fn read_models(&self, allow_fake: bool) -> Result<Option<SessionModels>, StoreError> {
        let path = self.models_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(&path, e)),
        };
        parse_session_models(&text, allow_fake)
            .map(Some)
            .map_err(|e| format_error(&path, e))
    }

    pub fn write_models(&self, models: &SessionModels) -> Result<(), StoreError> {
        let path = self.models_path();
        let text = session_models_to_toml(models);
        write_text_atomically(&path, &text).map_err(|e| io_error(&path, e))
    }

    pub fn clear_models(&self) -> Result<bool, StoreError> {
        let path = self.models_path();
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io_error(&path, e)),
        }
    }

    /// Reads the explicit custom session title from `title.txt`, if present and non-empty.
    pub fn read_title(&self) -> Result<Option<String>, StoreError> {
        let path = self.title_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error(&path, e)),
        };
        let cleaned = clean_title_text(&text);
        if cleaned.is_empty() {
            return Ok(None);
        }
        Ok(Some(cleaned.chars().take(MAX_TITLE_CHARS).collect()))
    }

    /// Writes the explicit custom session title atomically to `title.txt`.
    pub fn write_title(&self, title: &str) -> Result<(), StoreError> {
        let path = self.title_path();
        write_text_atomically(&path, title).map_err(|e| io_error(&path, e))
    }

    fn transcript_path(&self) -> PathBuf {
        self.path.join("transcript.jsonl")
    }

    fn usage_path(&self) -> PathBuf {
        self.path.join("usage.json")
    }

    fn models_path(&self) -> PathBuf {
        self.path.join("models.toml")
    }

    fn title_path(&self) -> PathBuf {
        self.path.join("title.txt")
    }
}

/// Maximum number of characters allowed in a session title (matches Telegram's topic limit).
pub const MAX_TITLE_CHARS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleError {
    Empty,
    TooLong { len: usize, max: usize },
}

impl std::fmt::Display for TitleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TitleError::Empty => f.write_str("title cannot be empty"),
            TitleError::TooLong { len, max } => {
                write!(f, "title is too long ({len} chars, max {max})")
            }
        }
    }
}

impl std::error::Error for TitleError {}

/// A character that no screen shows and no language or emoji needs: a control
/// code, a zero width space, a direction mark or override, an invisible
/// operator, a tag or a rare variation selector. The last two can spell a whole
/// text that a model reads and the owner does not see.
fn is_hidden(ch: char) -> bool {
    (ch.is_control() && !ch.is_whitespace())
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200B}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FE00}'..='\u{FE0D}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// `text` without its hidden characters, and how many there were. The joiners
/// of emoji and of Persian or Hindi words stay.
pub fn without_hidden(text: &str) -> (String, usize) {
    let shown: String = text.chars().filter(|&ch| !is_hidden(ch)).collect();
    let count = text.chars().count() - shown.chars().count();
    (shown, count)
}

/// What the owner is told when `count` hidden characters were taken out.
pub fn hidden_note(count: usize) -> Option<String> {
    let noun = match count {
        0 => return None,
        1 => "character",
        _ => "characters",
    };
    Some(format!(
        "took {count} hidden {noun} out of your message: they show nothing on the screen, but an \
         agent reads them"
    ))
}

/// `raw` without hidden characters, joiners or placeholders and with
/// whitespace runs collapsed to one space, the way titles are stored.
pub fn clean_title_text(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .filter(|&ch| !is_hidden(ch) && !matches!(ch, '\u{200C}' | '\u{200D}' | '\u{FFFC}'))
        .collect();
    filtered.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Validates and normalizes a user-supplied session title.
pub fn sanitize_title(raw: &str) -> Result<String, TitleError> {
    let cleaned = clean_title_text(raw);
    if cleaned.is_empty() {
        return Err(TitleError::Empty);
    }
    let len = cleaned.chars().count();
    if len > MAX_TITLE_CHARS {
        return Err(TitleError::TooLong {
            len,
            max: MAX_TITLE_CHARS,
        });
    }
    Ok(cleaned)
}

/// Whether the session folder holds a transcript with at least one record.
fn has_records(session_dir: &Path) -> bool {
    std::fs::metadata(session_dir.join("transcript.jsonl")).is_ok_and(|meta| meta.len() > 0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptRecord {
    pub ts: u64,
    #[serde(flatten)]
    pub entry: TranscriptEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptEntry {
    Owner {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        btw: bool,
        /// The line came from the phone, not the owner's keyboard.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remote: bool,
    },
    Planner {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan: Option<Proposal>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        btw: bool,
    },
    Run {
        run: String,
        #[serde(default)]
        from_owner: bool,
        /// The run was a task the lead delegated (step 46): it counts for the
        /// session's base branch and the planner's tree, never for `/go`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lead: bool,
    },
    System {
        text: String,
    },
}

/// Extracts owner and planner messages from transcript records in chronological order.
pub fn messages(records: &[TranscriptRecord]) -> Vec<ChatMessage> {
    records
        .iter()
        .filter_map(|record| match &record.entry {
            TranscriptEntry::Owner { text, remote, .. } => {
                if *remote && (text.starts_with('/') || text.starts_with('@')) {
                    let text = text.strip_prefix("/btw ").unwrap_or(text);
                    if text.is_empty() || text.starts_with('/') || text.starts_with('@') {
                        return None;
                    }
                    return Some(ChatMessage {
                        from_owner: true,
                        text: text.to_string(),
                    });
                }
                Some(ChatMessage {
                    from_owner: true,
                    text: text.clone(),
                })
            }
            TranscriptEntry::Planner { text, .. } => Some(ChatMessage {
                from_owner: false,
                text: text.clone(),
            }),
            TranscriptEntry::Run { .. } | TranscriptEntry::System { .. } => None,
        })
        .collect()
}

/// Reconstructs the current unapproved waiting plan from transcript records.
pub fn waiting_plan(records: &[TranscriptRecord]) -> Option<Proposal> {
    let mut waiting = None;
    for record in records {
        match &record.entry {
            TranscriptEntry::Planner {
                plan: Some(proposal),
                btw: false,
                ..
            } => waiting = Some(proposal.clone()),
            TranscriptEntry::Run {
                from_owner: false, ..
            } => waiting = None,
            _ => {}
        }
    }
    waiting
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRuns {
    pub latest_done_branch: Option<String>,
    pub planner_cwd: PathBuf,
    pub latest_resumable: Option<String>,
}

/// Inspects the runs listed in `records` to find the latest done base and resumable run.
pub fn session_runs(repo: &Path, records: &[TranscriptRecord]) -> SessionRuns {
    let mut result = SessionRuns {
        latest_done_branch: None,
        planner_cwd: repo.to_path_buf(),
        latest_resumable: None,
    };
    for record in records {
        let TranscriptEntry::Run { run, lead, .. } = &record.entry else {
            continue;
        };
        let Ok(state) = RunDir::open(repo, run).and_then(|d| d.read_state()) else {
            continue;
        };
        if state.phase == Phase::Done {
            result.latest_done_branch = Some(state.branch);
            result.planner_cwd = if state.worktree.is_dir() {
                state.worktree
            } else {
                repo.to_path_buf()
            };
        } else if state.phase != Phase::Failed && !lead {
            // A delegated task is the lead's to resume, not `/go`'s.
            result.latest_resumable = Some(run.clone());
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Plan, Task};
    use crate::store::{LaneMark, STATE_VERSION, State};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn proposal(goal: &str) -> Proposal {
        Proposal {
            goal: goal.into(),
            plan: Plan {
                branch: None,
                tasks: vec![Task {
                    id: "t1".into(),
                    title: "Task 1".into(),
                    instructions: "Do it.".into(),
                    acceptance: vec!["Done".into()],
                    lane: None,
                    from_owner: false,
                }],
            },
        }
    }

    #[test]
    fn transcript_records_match_documented_json_and_round_trip() {
        let records = [
            TranscriptRecord {
                ts: 1,
                entry: TranscriptEntry::Owner {
                    text: "add retries".into(),
                    btw: false,
                    remote: false,
                },
            },
            TranscriptRecord {
                ts: 2,
                entry: TranscriptEntry::Planner {
                    text: "Two tasks".into(),
                    plan: Some(proposal("Add retries")),
                    btw: false,
                },
            },
            TranscriptRecord {
                ts: 3,
                entry: TranscriptEntry::Run {
                    run: "r1".into(),
                    from_owner: false,
                    lead: false,
                },
            },
            TranscriptRecord {
                ts: 4,
                entry: TranscriptEntry::System {
                    text: "paused".into(),
                },
            },
        ];

        assert_eq!(
            serde_json::to_value(&records[0]).unwrap(),
            json!({"ts": 1, "kind": "owner", "text": "add retries"})
        );
        assert_eq!(
            serde_json::to_value(&records[2]).unwrap(),
            json!({"ts": 3, "kind": "run", "run": "r1", "from_owner": false})
        );

        let repo = tempfile::tempdir().unwrap();
        let dir = SessionDir::create(repo.path(), "s1").unwrap();
        for rec in &records {
            dir.append(rec).unwrap();
        }
        assert_eq!(dir.read_transcript().unwrap(), records);
    }

    fn owner_record(ts: u64) -> TranscriptRecord {
        TranscriptRecord {
            ts,
            entry: TranscriptEntry::Owner {
                text: "hello".into(),
                btw: false,
                remote: false,
            },
        }
    }

    #[test]
    fn latest_skips_sessions_without_a_transcript_or_with_an_empty_one() {
        let repo = tempfile::tempdir().unwrap();
        let s1 = SessionDir::create(repo.path(), "s1").unwrap();
        SessionDir::create(repo.path(), "s2").unwrap();
        let s3 = SessionDir::create(repo.path(), "s3").unwrap();
        std::fs::write(s3.path().join("transcript.jsonl"), "").unwrap();
        s1.append(&owner_record(1)).unwrap();

        assert_eq!(
            SessionDir::latest(repo.path()).unwrap().as_deref(),
            Some("s1")
        );
    }

    #[test]
    fn latest_is_none_when_no_session_has_records() {
        let repo = tempfile::tempdir().unwrap();
        SessionDir::create(repo.path(), "s1").unwrap();
        let s2 = SessionDir::create(repo.path(), "s2").unwrap();
        std::fs::write(s2.path().join("transcript.jsonl"), "").unwrap();

        assert_eq!(SessionDir::latest(repo.path()).unwrap(), None);
    }

    #[test]
    fn session_dir_handles_latest_lock_and_raw_log_sequence() {
        let repo = tempfile::tempdir().unwrap();
        assert_eq!(SessionDir::latest(repo.path()).unwrap(), None);

        let s1 = SessionDir::create(repo.path(), "20261125-090000-0001").unwrap();
        let s2 = SessionDir::create(repo.path(), "20261125-100000-0002").unwrap();
        s1.append(&owner_record(1)).unwrap();
        s2.append(&owner_record(2)).unwrap();
        assert_eq!(
            SessionDir::latest(repo.path()).unwrap().as_deref(),
            Some("20261125-100000-0002")
        );
        assert_eq!(
            SessionDir::open(repo.path(), "20261125-090000-0001").unwrap(),
            s1
        );

        let _lock = s2.lock().unwrap();
        assert!(matches!(s2.lock(), Err(LockError::Held { .. })));

        assert_eq!(s2.next_raw_log_seq(), 1);
        std::fs::write(s2.raw_log_path(1), "a").unwrap();
        std::fs::write(s2.raw_log_path(4), "b").unwrap();
        assert_eq!(s2.next_raw_log_seq(), 5);
    }

    #[test]
    fn usage_totals_survive_a_reopen_and_start_empty() {
        let repo = tempfile::tempdir().unwrap();
        let dir = SessionDir::create(repo.path(), "s1").unwrap();
        assert_eq!(dir.read_usage().unwrap(), UsageTotals::default());

        let totals = UsageTotals {
            input: 10,
            output: 20,
            cache_read: 5,
            cache_write: 1,
            cost_micros: 420,
            unpriced: 2,
        };
        dir.write_usage(&totals).unwrap();

        assert_eq!(
            SessionDir::open(repo.path(), "s1")
                .unwrap()
                .read_usage()
                .unwrap(),
            totals
        );
    }

    #[test]
    fn messages_waiting_plan_and_session_runs_derive_state_from_transcript() {
        let repo = tempfile::tempdir().unwrap();
        let wt = repo.path().join("wt-done");
        std::fs::create_dir(&wt).unwrap();
        let make_state = |id: &str, phase: Phase, worktree: PathBuf| State {
            v: STATE_VERSION,
            run_id: id.into(),
            goal: "g".into(),
            updated_at: 1,
            repo: repo.path().to_path_buf(),
            worktree,
            branch: format!("onerig/{id}"),
            in_place: false,
            branch_given: false,
            shadow_branch: String::new(),
            shadow_start: String::new(),
            phase,
            paused: None,
            task_index: None,
            task_base: None,
            task_head: None,
            attempt: None,
            attempts_used: 0,
            lane: None,
            unknown_streak: 0,
            skipped: vec![],
            last_end: None,
            approved: false,
            issues: vec![],
            revised_diff: None,
            last_output_tail: String::new(),
            last_steps: Vec::new(),
            session: None,
            last_worker_session: None,
            job_seq: 0,
            lanes: BTreeMap::<String, LaneMark>::new(),
            usage: BTreeMap::new(),
            cost_allowance_micros: None,
            run_roles: None,
            run_profile: None,
            kibitz: None,
            base_commit: None,
            worktree_ready: false,
        };
        RunDir::create(repo.path(), "r1")
            .unwrap()
            .write_state(&make_state("r1", Phase::Done, wt.clone()))
            .unwrap();
        RunDir::create(repo.path(), "r2")
            .unwrap()
            .write_state(&make_state(
                "r2",
                Phase::Paused,
                repo.path().join("missing"),
            ))
            .unwrap();

        let recs = [
            TranscriptRecord {
                ts: 1,
                entry: TranscriptEntry::Owner {
                    text: "q".into(),
                    btw: false,
                    remote: false,
                },
            },
            TranscriptRecord {
                ts: 2,
                entry: TranscriptEntry::Planner {
                    text: "p1".into(),
                    plan: Some(proposal("G1")),
                    btw: false,
                },
            },
            TranscriptRecord {
                ts: 3,
                entry: TranscriptEntry::Run {
                    run: "r1".into(),
                    from_owner: true,
                    lead: false,
                },
            },
            TranscriptRecord {
                ts: 4,
                entry: TranscriptEntry::Planner {
                    text: "answer only".into(),
                    plan: None,
                    btw: false,
                },
            },
        ];

        assert_eq!(
            messages(&recs),
            [
                ChatMessage {
                    from_owner: true,
                    text: "q".into()
                },
                ChatMessage {
                    from_owner: false,
                    text: "p1".into()
                },
                ChatMessage {
                    from_owner: false,
                    text: "answer only".into()
                },
            ]
        );
        assert_eq!(waiting_plan(&recs), Some(proposal("G1")));

        let started = [
            recs[1].clone(),
            TranscriptRecord {
                ts: 5,
                entry: TranscriptEntry::Run {
                    run: "r2".into(),
                    from_owner: false,
                    lead: false,
                },
            },
        ];
        assert_eq!(waiting_plan(&started), None);

        let all_runs = [
            TranscriptRecord {
                ts: 3,
                entry: TranscriptEntry::Run {
                    run: "r1".into(),
                    from_owner: false,
                    lead: false,
                },
            },
            TranscriptRecord {
                ts: 5,
                entry: TranscriptEntry::Run {
                    run: "r2".into(),
                    from_owner: false,
                    lead: false,
                },
            },
        ];
        let runs = session_runs(repo.path(), &all_runs);
        assert_eq!(runs.latest_done_branch.as_deref(), Some("onerig/r1"));
        assert_eq!(runs.planner_cwd, wt);
        assert_eq!(runs.latest_resumable.as_deref(), Some("r2"));

        // A delegated task is the lead's to resume, never `/go`'s (step 46).
        let lead_runs = [
            all_runs[0].clone(),
            TranscriptRecord {
                ts: 5,
                entry: TranscriptEntry::Run {
                    run: "r2".into(),
                    from_owner: false,
                    lead: true,
                },
            },
        ];
        let leads = session_runs(repo.path(), &lead_runs);
        assert_eq!(leads.latest_resumable, None);
        assert_eq!(leads.latest_done_branch.as_deref(), Some("onerig/r1"));
    }
    #[test]
    fn remote_commands_stay_out_of_the_planner_conversation_but_remote_questions_do_not() {
        let records = [
            TranscriptRecord {
                ts: 1,
                entry: TranscriptEntry::Owner {
                    text: "/status".into(),
                    btw: false,
                    remote: true,
                },
            },
            TranscriptRecord {
                ts: 2,
                entry: TranscriptEntry::Owner {
                    text: "@deepseek fix the typo".into(),
                    btw: false,
                    remote: true,
                },
            },
            TranscriptRecord {
                ts: 3,
                entry: TranscriptEntry::Owner {
                    text: "/btw which file?".into(),
                    btw: false,
                    remote: true,
                },
            },
            TranscriptRecord {
                ts: 4,
                entry: TranscriptEntry::Owner {
                    text: "add retries".into(),
                    btw: false,
                    remote: true,
                },
            },
        ];

        let messages = messages(&records);

        assert_eq!(
            messages,
            [
                ChatMessage {
                    from_owner: true,
                    text: "which file?".into(),
                },
                ChatMessage {
                    from_owner: true,
                    text: "add retries".into(),
                },
            ]
        );
    }

    #[test]
    fn session_models_persist_and_clear_in_session_dir() {
        let repo = tempfile::tempdir().unwrap();
        let dir = SessionDir::create(repo.path(), "s1").unwrap();
        assert_eq!(dir.read_models(false).unwrap(), None);
        assert!(!dir.clear_models().unwrap());

        let base = crate::config::parse(crate::config::EXAMPLE, false).unwrap();
        let models = crate::config::session_models_from_config(&base);
        dir.write_models(&models).unwrap();

        let reopened = SessionDir::open(repo.path(), "s1").unwrap();
        assert_eq!(reopened.read_models(false).unwrap(), Some(models));
        assert!(reopened.clear_models().unwrap());
        assert_eq!(reopened.read_models(false).unwrap(), None);
    }

    #[test]
    fn hidden_characters_are_taken_out_and_counted() {
        let tags: String = "rm -rf"
            .bytes()
            .map(|byte| char::from_u32(0xE0000 + u32::from(byte)).unwrap())
            .collect();
        let bytes = "\u{FE00}\u{E0100}\u{E01EF}";
        assert_eq!(
            without_hidden(&format!(
                "add{tags} \u{200B}\u{202E}a\x1b login{bytes}\n\tpage"
            )),
            ("add a login\n\tpage".to_string(), 12)
        );
        // A heart, a family, a Persian word with its joiner, Turkish letters.
        let seen = "❤️ 👨‍👩‍👧 می\u{200C}خواهم ığüşöç\r\n";
        assert_eq!(without_hidden(seen), (seen.to_string(), 0));
    }

    #[test]
    fn sanitize_title_normalizes_strips_invisible_and_checks_length() {
        assert_eq!(
            sanitize_title("  fix \n\t auth\x00\u{200B}\u{202E}  bug  "),
            Ok("fix auth bug".to_string())
        );
        assert_eq!(sanitize_title(""), Err(TitleError::Empty));
        assert_eq!(TitleError::Empty.to_string(), "title cannot be empty");
        assert_eq!(sanitize_title("   \n\t "), Err(TitleError::Empty));
        assert_eq!(
            sanitize_title("\x00\x1b\u{200B}\u{FEFF}"),
            Err(TitleError::Empty)
        );

        let exact = "ü".repeat(MAX_TITLE_CHARS);
        assert_eq!(sanitize_title(&exact), Ok(exact.clone()));

        let over = format!("{exact}a");
        let too_long = TitleError::TooLong {
            len: MAX_TITLE_CHARS + 1,
            max: MAX_TITLE_CHARS,
        };
        assert_eq!(sanitize_title(&over), Err(too_long.clone()));
        assert_eq!(
            too_long.to_string(),
            format!("title is too long (129 chars, max {MAX_TITLE_CHARS})")
        );
    }

    #[test]
    fn session_title_persists_and_truncates_oversize_files() {
        let repo = tempfile::tempdir().unwrap();
        let dir = SessionDir::create(repo.path(), "s1").unwrap();
        assert_eq!(dir.read_title().unwrap(), None);

        dir.write_title("refactor parser").unwrap();
        let reopened = SessionDir::open(repo.path(), "s1").unwrap();
        assert_eq!(
            reopened.read_title().unwrap(),
            Some("refactor parser".to_string())
        );

        let long = "ş".repeat(MAX_TITLE_CHARS + 20);
        dir.write_title(&long).unwrap();
        assert_eq!(
            reopened.read_title().unwrap(),
            Some("ş".repeat(MAX_TITLE_CHARS))
        );

        dir.write_title("   \u{200B} ").unwrap();
        assert_eq!(reopened.read_title().unwrap(), None);
    }
}
