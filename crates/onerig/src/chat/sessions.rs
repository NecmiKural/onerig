//! The `/sessions` list: earlier sessions of this folder, newest first, opened
//! as tabs (design section 6.9).

use std::path::Path;

use onerig_core::session::{SessionDir, TranscriptEntry, TranscriptRecord, sessions_root};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

use crate::chat::picker::{PickerLine, PickerView};

/// One session that has something to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: String,
    pub title: String,
}

/// What the owner chose in the session list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionPick {
    None,
    Open(String),
    Close,
}

/// Resolution of a `/resume <query>` target by run ID or title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionResolve {
    Exact(String),
    Ambiguous(Vec<SessionEntry>),
    NotFound,
}

/// The folders under the sessions root, newest first, with those that have no
/// transcript at all left out.
pub fn list_sessions(repo: &Path) -> Vec<SessionEntry> {
    session_ids(repo)
        .into_iter()
        .filter_map(|id| entry(repo, id))
        .collect()
}

/// The `limit` newest sessions of the folder that have something to show,
/// newest first. Folder names that are not session ids are skipped before any
/// transcript is read, and reading stops once `limit` entries are found.
pub fn list_recent_sessions(repo: &Path, limit: usize) -> Vec<SessionEntry> {
    session_ids(repo)
        .into_iter()
        .filter(|id| onerig_core::store::is_run_id(id))
        .filter_map(|id| entry(repo, id))
        .take(limit)
        .collect()
}

/// Resolves a `/resume <query>` argument: an exact session id, a piece of one
/// (a date, a date and time), the short code the list shows (`#ab12` or a
/// bare `ab12`), an exact case-insensitive title, or a case-insensitive title
/// substring — across open tabs and saved sessions.
pub fn resolve_session_target(repo: &Path, open: &[SessionEntry], query: &str) -> SessionResolve {
    let query = onerig_core::session::clean_title_text(query);
    if query.is_empty() {
        return SessionResolve::NotFound;
    }
    if onerig_core::store::is_run_id(&query) {
        return SessionResolve::Exact(query);
    }
    let entries = merged_sessions(repo, open);
    let needle = query.to_lowercase();
    if is_id_prefix(&needle)
        && let Some(found) =
            resolve_by_predicate(&entries, |entry| entry.id.starts_with(needle.as_str()))
    {
        return found;
    }
    if let Some(found) =
        resolve_by_predicate(&entries, |entry| entry.title.to_lowercase() == needle)
    {
        return found;
    }
    let code = needle.strip_prefix('#').unwrap_or(&needle);
    if code.len() == 4
        && code.bytes().all(|byte| byte.is_ascii_hexdigit())
        && let Some(found) = resolve_by_predicate(&entries, |entry| {
            code_of(&entry.id).is_some_and(|own| own.eq_ignore_ascii_case(code))
        })
    {
        return found;
    }
    resolve_by_predicate(&entries, |entry| {
        entry.title.to_lowercase().contains(&needle)
    })
    .unwrap_or(SessionResolve::NotFound)
}

/// A piece of a session id: the date alone or the date and time, e.g.
/// `20261201` or `20261201-1012`.
fn is_id_prefix(query: &str) -> bool {
    let (date, time) = match query.split_once('-') {
        Some((date, time)) => (date, Some(time)),
        None => (query, None),
    };
    let digits = |text: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    digits(date, 8..=8) && time.is_none_or(|time| digits(time, 1..=6))
}

/// The short code the session list shows beside a session: the four hex
/// characters after the last dash of `YYYYMMDD-HHMMSS-ab12`, which `/resume
/// #ab12` (or `/resume ab12`) takes.
pub fn code_of(id: &str) -> Option<&str> {
    let (_, suffix) = id.rsplit_once('-')?;
    (suffix.len() == 4 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(suffix)
}

fn merged_sessions(repo: &Path, open: &[SessionEntry]) -> Vec<SessionEntry> {
    let mut entries: Vec<SessionEntry> = open.to_vec();
    for disk in list_sessions(repo) {
        if !entries.iter().any(|existing| existing.id == disk.id) {
            entries.push(disk);
        }
    }
    entries
}

fn resolve_by_predicate(
    entries: &[SessionEntry],
    matches: impl Fn(&SessionEntry) -> bool,
) -> Option<SessionResolve> {
    let mut found: Vec<SessionEntry> = entries
        .iter()
        .filter(|entry| matches(entry))
        .cloned()
        .collect();
    match found.len() {
        0 => None,
        1 => Some(SessionResolve::Exact(found.remove(0).id)),
        _ => Some(SessionResolve::Ambiguous(found)),
    }
}

fn session_ids(repo: &Path) -> Vec<String> {
    let root = sessions_root(repo);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids
}

fn entry(repo: &Path, id: String) -> Option<SessionEntry> {
    let session = SessionDir::open(repo, &id).ok()?;
    let custom_title = session.read_title().ok().flatten();
    let records = session.read_transcript().ok()?;
    if records.is_empty() && custom_title.is_none() {
        return None;
    }
    let title = custom_title.unwrap_or_else(|| session_title(&records));
    Some(SessionEntry { id, title })
}

/// The first non-blank line of the first owner message that is not a `/btw`,
/// when there is one; a message with no non-blank line is skipped.
pub(crate) fn owner_title(records: &[TranscriptRecord]) -> Option<String> {
    records.iter().find_map(|record| match &record.entry {
        TranscriptEntry::Owner {
            text,
            btw: false,
            remote,
        } if !(*remote && (text.starts_with('/') || text.starts_with('@'))) => first_line(text),
        _ => None,
    })
}

/// The owner title, or `new session` when there is none.
pub(crate) fn session_title(records: &[TranscriptRecord]) -> String {
    owner_title(records).unwrap_or_else(|| "new session".to_string())
}

/// The first non-blank line of `text`, cleaned the way titles are stored.
fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(onerig_core::session::clean_title_text)
        .find(|line| !line.is_empty())
}

/// `YYYY-MM-DD HH:MM  #code  <title>` for a session id; any other id is shown
/// as it is.
pub fn label(entry: &SessionEntry) -> String {
    match id_stamp(&entry.id) {
        Some(stamp) => match code_of(&entry.id) {
            Some(code) => format!("{stamp}  #{code}  {}", entry.title),
            None => format!("{stamp}  {}", entry.title),
        },
        None => format!("{}  {}", entry.id, entry.title),
    }
}

fn id_stamp(id: &str) -> Option<String> {
    let mut parts = id.split('-');
    let date = parts.next()?;
    let time = parts.next()?;
    if parts.next()?.is_empty() {
        return None;
    }
    let digits = |text: &str, len: usize| {
        text.len() == len && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    if !digits(date, 8) || !digits(time, 6) {
        return None;
    }
    Some(format!(
        "{}-{}-{} {}:{}",
        &date[0..4],
        &date[4..6],
        &date[6..8],
        &time[0..2],
        &time[2..4]
    ))
}

/// The modal list of sessions.
#[derive(Debug, Clone)]
pub struct SessionPicker {
    entries: Vec<SessionEntry>,
    selected: usize,
    /// The project the listed folder belongs to, when it is not the launch
    /// folder.
    project: Option<String>,
}

impl SessionPicker {
    pub fn new(entries: Vec<SessionEntry>) -> SessionPicker {
        SessionPicker {
            entries,
            selected: 0,
            project: None,
        }
    }

    /// Names the project the listed folder is registered as.
    pub fn with_project(mut self, label: &str) -> SessionPicker {
        self.project = Some(label.to_string());
        self
    }

    pub fn view(&self) -> PickerView {
        let lines = if self.entries.is_empty() {
            vec![PickerLine {
                text: "no earlier sessions".to_string(),
                selected: false,
            }]
        } else {
            self.entries
                .iter()
                .enumerate()
                .map(|(index, entry)| PickerLine {
                    text: label(entry),
                    selected: index == self.selected,
                })
                .collect()
        };
        let title = match &self.project {
            Some(label) => format!(" Sessions · {label} "),
            None => " Sessions ".to_string(),
        };
        PickerView {
            title,
            lines,
            footer: "Enter open · Esc close".to_string(),
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> SessionPick {
        match key.code {
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                SessionPick::None
            }
            KeyCode::Down => {
                if let Some(last) = self.entries.len().checked_sub(1) {
                    self.selected = (self.selected + 1).min(last);
                }
                SessionPick::None
            }
            KeyCode::Enter => self
                .entries
                .get(self.selected)
                .map_or(SessionPick::None, |entry| {
                    SessionPick::Open(entry.id.clone())
                }),
            KeyCode::Esc => SessionPick::Close,
            _ => SessionPick::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;
    use std::path::Path;

    fn owner(text: &str, btw: bool) -> TranscriptRecord {
        TranscriptRecord {
            ts: 1,
            entry: TranscriptEntry::Owner {
                text: text.to_string(),
                btw,
                remote: false,
            },
        }
    }

    fn planner(text: &str) -> TranscriptRecord {
        TranscriptRecord {
            ts: 2,
            entry: TranscriptEntry::Planner {
                text: text.to_string(),
                plan: None,
                btw: false,
            },
        }
    }

    fn system(text: &str) -> TranscriptRecord {
        TranscriptRecord {
            ts: 3,
            entry: TranscriptEntry::System {
                text: text.to_string(),
            },
        }
    }

    fn session(repo: &Path, id: &str, records: &[TranscriptRecord]) {
        let session = SessionDir::create(repo, id).unwrap();
        for record in records {
            session.append(record).unwrap();
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn list_is_newest_first_skips_empty_and_titles_from_the_first_non_btw_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        session(
            repo,
            "20261201-014227-0a14",
            &[
                owner("btw question", true),
                owner("older work\nsecond line", false),
            ],
        );
        session(repo, "20261201-014228-0a15", &[owner("newer work", false)]);
        session(repo, "20261201-014229-0a16", &[]);
        session(
            repo,
            "20261201-014230-0a17",
            &[planner("an answer"), system("a note")],
        );

        let list = list_sessions(repo);
        let ids: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();

        assert_eq!(
            ids,
            [
                "20261201-014230-0a17",
                "20261201-014228-0a15",
                "20261201-014227-0a14"
            ]
        );
        assert_eq!(list[0].title, "new session");
        assert_eq!(list[1].title, "newer work");
        assert_eq!(list[2].title, "older work");
    }

    #[test]
    fn label_reads_the_time_from_a_session_id_and_leaves_other_ids_alone() {
        let entry = SessionEntry {
            id: "20261201-014227-0a14".to_string(),
            title: "Add retries".to_string(),
        };
        assert_eq!(label(&entry), "2026-12-01 01:42  #0a14  Add retries");

        let odd = SessionEntry {
            id: "odd-id".to_string(),
            title: "x".to_string(),
        };
        assert_eq!(label(&odd), "odd-id  x");
    }

    #[test]
    fn an_id_with_a_non_digit_date_or_time_is_shown_as_it_is() {
        for id in ["2026x101-014227-0a14", "20260101-01422x-0a14"] {
            let entry = SessionEntry {
                id: id.to_string(),
                title: "Add retries".to_string(),
            };
            assert_eq!(label(&entry), format!("{id}  Add retries"));
        }
    }

    #[test]
    fn recent_sessions_skip_other_ids_and_stop_after_the_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        session(repo, "s1", &[owner("not a session id", false)]);
        session(repo, "20261201-101500-ab12", &[owner("the oldest", false)]);
        session(repo, "20261201-101600-ab13", &[owner("the middle", false)]);
        session(repo, "20261201-101700-ab14", &[]);
        session(repo, "20261201-101800-ab15", &[owner("the newest", false)]);

        let list = list_recent_sessions(repo, 2);

        let ids: Vec<&str> = list.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["20261201-101800-ab15", "20261201-101600-ab13"]);
        assert_eq!(list[0].title, "the newest");
        assert_eq!(list[1].title, "the middle");
        assert!(list.iter().all(|entry| entry.id != "s1"));
    }

    #[test]
    fn up_from_the_second_entry_selects_the_first() {
        let entries = vec![
            SessionEntry {
                id: "a".to_string(),
                title: "one".to_string(),
            },
            SessionEntry {
                id: "b".to_string(),
                title: "two".to_string(),
            },
        ];
        let mut picker = SessionPicker::new(entries);

        assert_eq!(picker.handle_key(key(KeyCode::Down)), SessionPick::None);
        assert!(picker.view().lines[1].selected);

        assert_eq!(picker.handle_key(key(KeyCode::Up)), SessionPick::None);
        assert!(picker.view().lines[0].selected);
    }

    #[test]
    fn the_picker_clamps_navigation_and_returns_the_choice() {
        let entries = vec![
            SessionEntry {
                id: "a".to_string(),
                title: "one".to_string(),
            },
            SessionEntry {
                id: "b".to_string(),
                title: "two".to_string(),
            },
        ];
        let mut picker = SessionPicker::new(entries);

        assert_eq!(picker.handle_key(key(KeyCode::Up)), SessionPick::None);
        assert!(picker.view().lines[0].selected);

        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        assert!(picker.view().lines[1].selected);

        assert_eq!(
            picker.handle_key(key(KeyCode::Enter)),
            SessionPick::Open("b".to_string())
        );
        assert_eq!(picker.handle_key(key(KeyCode::Esc)), SessionPick::Close);

        let view = picker.view();
        assert_eq!(view.title, " Sessions ");
        assert_eq!(view.footer, "Enter open · Esc close");
        assert_eq!(view.lines[0].text, "a  one");
        assert_eq!(view.lines[1].text, "b  two");

        let mut empty = SessionPicker::new(Vec::new());
        assert_eq!(empty.handle_key(key(KeyCode::Enter)), SessionPick::None);
        let view = empty.view();
        assert_eq!(view.lines.len(), 1);
        assert_eq!(view.lines[0].text, "no earlier sessions");
        assert!(!view.lines[0].selected);
    }
    #[test]
    fn a_remote_command_does_not_become_the_session_title() {
        let remote = |text: &str| TranscriptRecord {
            ts: 1,
            entry: TranscriptEntry::Owner {
                text: text.to_string(),
                btw: false,
                remote: true,
            },
        };

        assert_eq!(
            session_title(&[remote("/status"), remote("fix login")]),
            "fix login"
        );
        assert_eq!(session_title(&[remote("@w1 run it")]), "new session");

        let owner = |text: &str| TranscriptRecord {
            ts: 1,
            entry: TranscriptEntry::Owner {
                text: text.to_string(),
                btw: false,
                remote: false,
            },
        };
        assert_eq!(owner_title(&[]), None);
        assert_eq!(owner_title(&[remote("/status")]), None);
        assert_eq!(
            owner_title(&[owner("fix the parser\nmore")]),
            Some("fix the parser".to_string())
        );
    }

    #[test]
    fn custom_titles_override_owner_titles_and_include_empty_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();

        let s1 = SessionDir::create(repo, "20261201-080000-aaaa").unwrap();
        s1.append(&owner("first message", false)).unwrap();
        s1.write_title("custom auth work").unwrap();

        let s2 = SessionDir::create(repo, "20261202-080000-bbbb").unwrap();
        s2.write_title("titled empty").unwrap();

        let _s3 = SessionDir::create(repo, "20261203-080000-cccc").unwrap();

        let listed = list_sessions(repo);
        assert_eq!(
            listed,
            vec![
                SessionEntry {
                    id: "20261202-080000-bbbb".to_string(),
                    title: "titled empty".to_string(),
                },
                SessionEntry {
                    id: "20261201-080000-aaaa".to_string(),
                    title: "custom auth work".to_string(),
                },
            ]
        );
        assert_eq!(list_recent_sessions(repo, 1), vec![listed[0].clone()]);
    }

    #[test]
    fn the_owner_title_is_the_first_non_blank_line_cleaned() {
        assert_eq!(
            owner_title(&[owner("\n\u{200B}  \n  fix   the\tparser  \nmore", false)]),
            Some("fix the parser".to_string())
        );
        assert_eq!(
            owner_title(&[owner(" \n\u{200B}", false), owner("real title", false)]),
            Some("real title".to_string())
        );
        assert_eq!(owner_title(&[owner("  ", false)]), None);
    }

    #[test]
    fn resolve_session_target_takes_a_short_code_and_an_id_prefix_too() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let s1 = SessionDir::create(repo, "20261201-080000-aaaa").unwrap();
        s1.write_title("Auth Bug").unwrap();
        let s2 = SessionDir::create(repo, "20261202-080000-bbbb").unwrap();
        s2.write_title("Auth").unwrap();
        let s3 = SessionDir::create(repo, "20261202-090000-aaaa").unwrap();
        s3.write_title("Billing").unwrap();

        assert_eq!(
            resolve_session_target(repo, &[], "#bbbb"),
            SessionResolve::Exact("20261202-080000-bbbb".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &[], "BBBB"),
            SessionResolve::Exact("20261202-080000-bbbb".to_string()),
            "the code is taken in either case"
        );
        assert_eq!(
            resolve_session_target(repo, &[], "#aaaa"),
            SessionResolve::Ambiguous(vec![
                SessionEntry {
                    id: "20261202-090000-aaaa".to_string(),
                    title: "Billing".to_string(),
                },
                SessionEntry {
                    id: "20261201-080000-aaaa".to_string(),
                    title: "Auth Bug".to_string(),
                },
            ]),
            "two sessions can share a code: both are offered, not guessed"
        );
        assert_eq!(
            resolve_session_target(repo, &[], "20261202-090000"),
            SessionResolve::Exact("20261202-090000-aaaa".to_string()),
            "a date and time narrows it to one"
        );
        assert!(matches!(
            resolve_session_target(repo, &[], "20261202"),
            SessionResolve::Ambiguous(matches) if matches.len() == 2
        ));
        assert_eq!(
            resolve_session_target(repo, &[], "auth"),
            SessionResolve::Exact("20261202-080000-bbbb".to_string()),
            "an exact title still wins"
        );
        assert_eq!(code_of("20261201-080000-aaaa"), Some("aaaa"));
        assert_eq!(code_of("odd-id"), None);
    }

    #[test]
    fn resolve_session_target_handles_ids_titles_ambiguity_and_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();

        let s1 = SessionDir::create(repo, "20261201-080000-aaaa").unwrap();
        s1.write_title("Auth Bug").unwrap();
        let s2 = SessionDir::create(repo, "20261202-080000-bbbb").unwrap();
        s2.write_title("Auth").unwrap();
        let s3 = SessionDir::create(repo, "20261203-080000-cccc").unwrap();
        s3.append(&owner("Billing fix", false)).unwrap();

        let open = vec![SessionEntry {
            id: "20261204-080000-dddd".to_string(),
            title: "Open Tab".to_string(),
        }];

        assert_eq!(
            resolve_session_target(repo, &open, "20261201-080000-aaaa"),
            SessionResolve::Exact("20261201-080000-aaaa".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &open, "auth"),
            SessionResolve::Exact("20261202-080000-bbbb".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &open, "billing fix"),
            SessionResolve::Exact("20261203-080000-cccc".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &open, "  billing    FIX "),
            SessionResolve::Exact("20261203-080000-cccc".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &open, "auth\u{200B}  bug"),
            SessionResolve::Exact("20261201-080000-aaaa".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &open, "bill"),
            SessionResolve::Exact("20261203-080000-cccc".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &open, "open tab"),
            SessionResolve::Exact("20261204-080000-dddd".to_string())
        );
        assert_eq!(
            resolve_session_target(repo, &open, "au"),
            SessionResolve::Ambiguous(vec![
                SessionEntry {
                    id: "20261202-080000-bbbb".to_string(),
                    title: "Auth".to_string(),
                },
                SessionEntry {
                    id: "20261201-080000-aaaa".to_string(),
                    title: "Auth Bug".to_string(),
                },
            ])
        );
        assert_eq!(
            resolve_session_target(repo, &open, "../etc/passwd"),
            SessionResolve::NotFound
        );
        assert_eq!(
            resolve_session_target(repo, &open, "   "),
            SessionResolve::NotFound
        );
    }
}
