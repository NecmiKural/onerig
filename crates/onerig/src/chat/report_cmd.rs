//! The commands that show or write what a run did: `/diff` and `/export`
//! (owner's asks, 2026-12-14, from `docs/designs/inspirations/practical-ux.md`
//! sections 3.1 and 3.2).
//!
//! Both are read-only with respect to the run: `/diff` never stages anything
//! in the worktree, and `/export` writes one file where the owner asked for it
//! (by default under the repository's own `.onerig/exports`).

use std::path::Path;

use onerig_core::quota::now_ms;
use onerig_core::store::{self, LogEntry, StateEvent};
use onerig_core::worktree::Git;

use super::Tab;
use super::diff_view::{DiffLine, DiffView};
use super::remote_web::usage_text;
use super::state::Chat;

/// The most patch lines `/diff` shows before its card ends with a note
/// saying how much is left and where the whole patch is.
const DIFF_LINES: usize = 200;

/// `/diff [<task>]`: the current task's changes in the run's worktree, or the
/// patch of the task numbered `<task>` when it is already committed, as a
/// scrolling card.
pub(super) fn diff(tab: &mut Tab, task: Option<usize>) {
    let repo = tab.folder().repo;
    let run = tab.run_id();
    match run_diff(&repo, run.as_deref(), task, DIFF_LINES) {
        Ok(view) => tab.chat.open_diff(view),
        Err(message) => tab.chat.push_system(&message),
    }
}

/// The diff card of run `run`, or of the folder's latest run, with at most
/// `cap` patch lines; the error is a line to show. The web page asks for it
/// too, outside the chat screen's thread.
pub(crate) fn run_diff(
    repo: &Path,
    run: Option<&str>,
    task: Option<usize>,
    cap: usize,
) -> Result<DiffView, String> {
    let state = match run {
        Some(id) => store::RunDir::open(repo, id)
            .and_then(|dir| dir.read_state())
            .map_err(|error| format!("cannot read run {id}: {error}"))?,
        None => store::latest_run(repo)
            .map_err(|error| format!("cannot read the latest run: {error}"))?
            .ok_or("no run in this folder yet, so nothing to diff")?,
    };
    let git = Git::new();
    match task {
        Some(number) => committed(&git, repo, &state, number, cap),
        None => working(&git, &state, cap),
    }
}

/// `/diff [<task>]` from the phone: which files changed and by how much. The
/// patch itself stays on this computer and on the web page.
pub(super) fn diff_summary(tab: &Tab, task: Option<usize>) -> String {
    match run_diff(&tab.folder().repo, tab.run_id().as_deref(), task, 0) {
        Ok(view) => {
            let mut text = view.title.trim().to_string();
            for line in &view.lines {
                text.push('\n');
                text.push_str(&line.text);
            }
            text
        }
        Err(message) => message,
    }
}

/// `/usage` from the phone: the tokens, cost and quotas the panel shows.
pub(super) fn usage_summary(chat: &Chat) -> String {
    let mut lines = Vec::new();
    if let Some(run) = &chat.active_run
        && let Some(usage) = usage_text(&run.usage)
    {
        lines.push(format!("run: {usage}"));
    }
    let session = usage_text(&chat.session_usage);
    lines.push(format!(
        "session: {}",
        session.as_deref().unwrap_or("nothing used yet")
    ));
    lines.extend(
        chat.lanes
            .iter()
            .map(|lane| format!("{}  {}", lane.name, lane.state())),
    );
    lines.join("\n")
}

/// What the task the run is at changed so far, its new files included.
fn working(git: &Git, state: &store::State, cap: usize) -> Result<DiffView, String> {
    let (Some(base), Some(index)) = (state.task_base.as_deref(), state.task_index) else {
        return Err("the run has not started a task yet".to_string());
    };
    let title = format!(" Diff — run {} · task {index} ", state.run_id);
    let mut lines = vec![DiffLine::meta(format!(
        "branch {}",
        if state.branch.is_empty() {
            "(plain folder)"
        } else {
            &state.branch
        }
    ))];
    let changes = git
        .task_diff(&state.worktree, base)
        .map_err(|error| format!("cannot diff the worktree: {error}"))?;
    let stat = changes.stat.trim_end();
    if stat.is_empty() {
        lines.push(DiffLine::note(format!(
            "no changes against {}",
            &base[..base.len().min(12)]
        )));
        return Ok(DiffView::new(title, lines));
    }
    lines.extend(stat.lines().map(DiffLine::meta));
    append_patch(&mut lines, &changes.diff, cap);
    Ok(DiffView::new(title, lines))
}

/// The patch of task `<number>`, found by its commit in the run's log.
fn committed(
    git: &Git,
    repo: &Path,
    state: &store::State,
    number: usize,
    cap: usize,
) -> Result<DiffView, String> {
    let run = store::RunDir::open(repo, &state.run_id)
        .map_err(|error| format!("cannot open run {}: {error}", state.run_id))?;
    let log = run
        .read_log()
        .map_err(|error| format!("cannot read the run's log: {error}"))?;
    let commits: Vec<(&String, &String)> = log
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::State(StateEvent::Commit { hash, title }) => Some((hash, title)),
            _ => None,
        })
        .collect();
    let Some((hash, title)) = number.checked_sub(1).and_then(|index| commits.get(index)) else {
        return Err(format!(
            "this run has {} committed task(s); /diff without a number shows the one in the worktree",
            commits.len()
        ));
    };
    let title = format!(" Diff — task {number}: {title} ");
    let mut lines = vec![DiffLine::meta(format!(
        "commit {}",
        &hash[..hash.len().min(12)]
    ))];
    let shown = git
        .show_commit(&state.worktree, hash)
        .map_err(|error| format!("cannot show {hash}: {error}"))?;
    lines.extend(shown.stat.trim_end().lines().map(DiffLine::meta));
    append_patch(&mut lines, &shown.diff, cap);
    Ok(DiffView::new(title, lines))
}

/// The patch rows, stopping after `cap` lines with one note that says how
/// many are left and where the whole patch is.
fn append_patch(lines: &mut Vec<DiffLine>, patch: &str, cap: usize) {
    let count = patch.lines().count();
    if count == 0 {
        return;
    }
    if count <= cap {
        lines.extend(DiffView::parse_patch(patch.trim_end()));
        return;
    }
    let kept: Vec<&str> = patch.lines().take(cap).collect();
    lines.extend(DiffView::parse_patch(&kept.join("\n")));
    lines.push(DiffLine::note(format!(
        "… {} more lines; the whole patch is in the run's worktree",
        count - cap
    )));
}

/// `/export [<path>]`: the conversation as Markdown, under `.onerig/exports`
/// unless the owner named a file.
pub(super) fn export(tab: &mut Tab, path: Option<&str>) {
    let session = tab.session_id();
    let folder = tab.folder().repo.clone();
    let target = match path {
        Some(path) if !path.trim().is_empty() => Path::new(path.trim()).to_path_buf(),
        _ => folder
            .join(".onerig")
            .join("exports")
            .join(format!("{session}.md")),
    };
    if let Some(parent) = target.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        tab.chat
            .push_system(&format!("cannot create {}: {error}", parent.display()));
        return;
    }
    let text = markdown(tab, &session);
    match store::write_text_atomically(&target, &text) {
        Ok(()) => tab.chat.push_system(&format!(
            "exported {} line(s) of Markdown to {}",
            tab.chat.lines.len(),
            target.display()
        )),
        Err(error) => tab
            .chat
            .push_system(&format!("cannot write {}: {error}", target.display())),
    }
}

/// The most lines `/debuglog` prints.
const DEBUGLOG_LINES: usize = 40;

/// `/debuglog [<n>]`: the path of onerig's own debug log and its newest `n`
/// lines (10 by default, at most `DEBUGLOG_LINES`), so the owner can read what
/// happened without leaving the chat.
pub(super) fn debuglog(tab: &mut Tab, lines: Option<usize>) {
    let path = onerig_core::debuglog::path(&tab.data_home);
    let count = lines.unwrap_or(10).clamp(1, DEBUGLOG_LINES);
    let tail = onerig_core::debuglog::tail(&tab.data_home, count);
    if tail.is_empty() {
        tab.chat
            .push_system(&format!("no debug log yet at {}", path.display()));
        return;
    }
    tab.chat.push_system(&format!(
        "debug log {} · last {} line(s):",
        path.display(),
        tail.len()
    ));
    for line in tail {
        tab.chat.push_system(&line);
    }
}

/// What the reviewer said after each attempt of the latest run, task by task:
/// the Agentic Context Framework's corrections table, read from the run's own
/// log instead of a second file
/// (`docs/designs/inspirations/agentic-context-framework.md` section 3.5).
pub(super) fn corrections(tab: &mut Tab, task: Option<usize>) {
    let repo = tab.folder().repo;
    let state = match store::latest_run(&repo) {
        Ok(Some(state)) => state,
        Ok(None) => {
            tab.chat
                .push_system("no run in this folder yet, so nothing to correct");
            return;
        }
        Err(error) => {
            tab.chat
                .push_system(&format!("cannot read the latest run: {error}"));
            return;
        }
    };
    let records = match store::RunDir::open(&repo, &state.run_id).and_then(|dir| dir.read_log()) {
        Ok(records) => records,
        Err(error) => {
            tab.chat
                .push_system(&format!("cannot read the run's log: {error}"));
            return;
        }
    };
    let verdicts: Vec<&store::LogRecord> = records
        .iter()
        .filter(|record| {
            matches!(
                record.entry,
                store::LogEntry::State(store::StateEvent::Verdict { .. })
            ) && task.is_none_or(|number| record.task == Some(number))
        })
        .collect();
    if verdicts.is_empty() {
        tab.chat.push_system(&format!(
            "run {} has no verdict{} yet",
            state.run_id,
            match task {
                Some(number) => format!(" for task {number}"),
                None => String::new(),
            }
        ));
        return;
    }
    tab.chat.push_system(&format!(
        "corrects run {} · {} verdict(s):",
        state.run_id,
        verdicts.len()
    ));
    for record in verdicts {
        let store::LogEntry::State(store::StateEvent::Verdict {
            verdict,
            summary,
            issues,
        }) = &record.entry
        else {
            continue;
        };
        let task = record.task.map(|n| format!("t{n}")).unwrap_or_default();
        let attempt = record.attempt.map(|n| format!("a{n}")).unwrap_or_default();
        let word = match verdict {
            onerig_core::plan::VerdictKind::Approve => "approve",
            onerig_core::plan::VerdictKind::Revise => "revise",
        };
        tab.chat
            .push_system(&format!("  {task}{attempt} {word}: {summary}"));
        for issue in issues {
            tab.chat
                .push_system(&format!("    · {} — {}", issue.file, issue.note));
        }
    }
}

/// The transcript as Markdown: a header naming the session, the folder, who
/// worked in it and when it was exported, then the conversation's own lines.
fn markdown(tab: &Tab, session: &str) -> String {
    let folder = tab.folder();
    let mut out = format!(
        "# onerig session {session}\n\n- folder: `{}`{}\n{}",
        folder.repo.display(),
        match &folder.project {
            Some(project) => format!(" (project `{project}`)"),
            None => String::new(),
        },
        provenance(tab),
    );
    out.push_str(&format!(
        "- exported: {} with onerig {}\n\n---\n\n",
        store::local_time_text(now_ms()),
        env!("CARGO_PKG_VERSION")
    ));
    for line in &tab.chat.lines {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Who worked in this session, for whoever reads the export later: the run and
/// its phase, then each role's chain with the harness and the model behind it.
/// The provenance a generated document needs is the Agentic Context Framework's
/// idea (`docs/designs/inspirations/agentic-context-framework.md` section 3.2),
/// put where onerig can be certain of it — on what onerig itself writes.
fn provenance(tab: &Tab) -> String {
    let mut out = String::new();
    if let Some(run) = &tab.chat.active_run {
        let id = run.run_id.as_deref().unwrap_or("?");
        out.push_str(&format!("- run: {id} · {}\n", run.goal));
        if !run.tasks.is_empty() {
            let phase = run.phase.as_deref().unwrap_or("?");
            out.push_str(&format!("- tasks: {} · phase {phase}\n", run.tasks.len()));
        }
    }
    let roles = [
        ("planner", &tab.config.roles.planner),
        ("worker", &tab.config.roles.worker),
        ("reviewer", &tab.config.roles.reviewer),
    ];
    let chains: Vec<String> = roles
        .iter()
        .filter(|(_, chain)| !chain.is_empty())
        .map(|(role, chain)| {
            let lanes: Vec<String> = chain
                .iter()
                .map(|name| lane_provenance(tab, name))
                .collect();
            format!("{role}: {}", lanes.join(" → "))
        })
        .collect();
    if !chains.is_empty() {
        out.push_str(&format!("- lanes: {}\n", chains.join("; ")));
    }
    out
}

/// `w1 [opencode · a-model]`, or the lane's name alone when the configuration
/// no longer holds it.
fn lane_provenance(tab: &Tab, name: &str) -> String {
    match tab.config.lanes.get(name) {
        Some(lane) => {
            let model = lane
                .model
                .as_deref()
                .map(|model| format!(" · {model}"))
                .unwrap_or_default();
            format!(
                "{name} [{}]",
                format!("{}{model}", lane.harness.name()).trim()
            )
        }
        None => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::diff_view::DiffLineKind;
    use crate::chat::test_support::fixture;
    use onerig_core::session::SessionDir;

    /// One tab in the fixture's repository, as `/diff` and `/export` take it.
    fn tab(case: &crate::chat::test_support::Fixture) -> Tab {
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        Tab::new(&case.base, session, false).unwrap()
    }

    #[test]
    fn a_long_patch_stops_at_the_line_cap_and_says_how_much_is_left() {
        let patch: String = (0..250).map(|i| format!("+line {i}\n")).collect();
        let mut lines = Vec::new();

        append_patch(&mut lines, &patch, DIFF_LINES);

        assert_eq!(lines.len(), DIFF_LINES + 1);
        assert_eq!(lines[DIFF_LINES].kind, DiffLineKind::Note);
        assert_eq!(
            lines[DIFF_LINES].text,
            "… 50 more lines; the whole patch is in the run's worktree"
        );
    }

    #[test]
    fn a_short_patch_is_kept_whole_with_its_numbered_rows() {
        let mut lines = Vec::new();

        append_patch(&mut lines, "@@ -1,0 +1,2 @@\n+one\n+two\n", DIFF_LINES);

        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["@@ -1,0 +1,2 @@", "+one", "+two"]
        );
        assert_eq!(lines[1].kind, DiffLineKind::Added);
        assert_eq!(lines[1].number, Some(1));
        assert_eq!(lines[2].number, Some(2));
    }

    /// A run directory holding the records corrections reads, without a
    /// machine to produce them.
    fn run_with_verdicts(repo: &std::path::Path) {
        let dir = store::RunDir::create(repo, "r1").unwrap();
        let state = store::State {
            v: store::STATE_VERSION,
            run_id: "r1".into(),
            goal: "goal".into(),
            updated_at: 1,
            repo: repo.to_path_buf(),
            worktree: repo.to_path_buf(),
            branch: "onerig/r1".into(),
            in_place: false,
            branch_given: false,
            shadow_branch: String::new(),
            shadow_start: String::new(),
            phase: store::Phase::Paused,
            paused: None,
            task_index: Some(2),
            task_base: None,
            task_head: None,
            attempt: None,
            attempts_used: 1,
            lane: None,
            unknown_streak: 0,
            skipped: vec![],
            last_end: None,
            approved: false,
            issues: vec![],
            revised_diff: None,
            last_output_tail: String::new(),
            last_steps: vec![],
            session: None,
            last_worker_session: None,
            job_seq: 0,
            lanes: Default::default(),
            usage: Default::default(),
            cost_allowance_micros: None,
            run_roles: None,
            run_profile: None,
            kibitz: None,
            base_commit: None,
            worktree_ready: false,
        };
        dir.write_state(&state).unwrap();
        let record =
            |task: usize, attempt: u32, verdict, issues: Vec<(&str, &str)>| store::LogRecord {
                ts: 0,
                task: Some(task),
                attempt: Some(attempt),
                lane: Some("rev".into()),
                entry: store::LogEntry::State(store::StateEvent::Verdict {
                    verdict,
                    summary: format!("{verdict:?} summary"),
                    issues: issues
                        .into_iter()
                        .map(|(file, note)| onerig_core::plan::Issue {
                            file: file.into(),
                            note: note.into(),
                        })
                        .collect(),
                }),
            };
        dir.append_log(&record(
            1,
            1,
            onerig_core::plan::VerdictKind::Revise,
            vec![("src/a.rs", "the retry ignores the timeout")],
        ))
        .unwrap();
        dir.append_log(&record(
            1,
            2,
            onerig_core::plan::VerdictKind::Approve,
            Vec::new(),
        ))
        .unwrap();
        dir.append_log(&record(
            2,
            1,
            onerig_core::plan::VerdictKind::Revise,
            vec![("src/b.rs", "no test covers 429")],
        ))
        .unwrap();
    }

    #[test]
    fn corrections_lists_every_verdict_with_the_issues_the_reviewer_named() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);
        run_with_verdicts(&tab.folder().repo);

        corrections(&mut tab, None);

        let text = tab.chat.lines.join("\n");
        assert!(text.contains("corrects run r1 · 3 verdict(s):"), "{text}");
        assert!(
            text.contains("t1a1 revise: Revise summary"),
            "the first attempt and its verdict: {text}"
        );
        assert!(
            text.contains("· src/a.rs — the retry ignores the timeout"),
            "the issue it named: {text}"
        );
        assert!(text.contains("t1a2 approve"), "{text}");
        assert!(text.contains("t2a1 revise"), "{text}");
    }

    #[test]
    fn corrections_takes_a_task_number_and_says_when_there_is_nothing_to_show() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);

        corrections(&mut tab, None);
        assert!(
            tab.chat.lines.join("\n").contains("nothing to correct"),
            "{:?}",
            tab.chat.lines
        );

        run_with_verdicts(&tab.folder().repo);
        corrections(&mut tab, Some(2));
        let text = tab.chat.lines.join("\n");
        assert!(text.contains("t2a1 revise"), "{text}");
        assert!(!text.contains("t1a1"), "task 1 stays out of task 2: {text}");
    }

    #[test]
    fn an_export_names_the_roles_their_lanes_and_the_version_that_wrote_it() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);
        tab.chat.push_system("first line");

        export(&mut tab, None);

        let path = tab
            .folder()
            .repo
            .join(".onerig/exports")
            .join(format!("{}.md", tab.session_id()));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains(
                "- lanes: planner: plan [fake]; worker: w1 [fake]; reviewer: review [fake]"
            ),
            "{text}"
        );
        assert!(
            text.contains(&format!("with onerig {}", env!("CARGO_PKG_VERSION"))),
            "{text}"
        );
        assert!(text.contains("first line"), "{text}");
    }

    #[test]
    fn export_writes_the_conversation_under_the_repository_by_default() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);
        tab.chat.push_system("first line");
        tab.chat.push_system("second line");

        export(&mut tab, None);

        let id = tab.session_id();
        let path = tab
            .folder()
            .repo
            .join(".onerig/exports")
            .join(format!("{id}.md"));
        let text = std::fs::read_to_string(&path).expect("the export is written");
        assert!(
            text.starts_with(&format!("# onerig session {id}")),
            "{text}"
        );
        assert!(text.contains("onerig  first line"), "{text}");
        assert!(text.contains("onerig  second line"), "{text}");
        assert!(
            tab.chat.lines.iter().any(|line| line.contains("exported")),
            "{:?}",
            tab.chat.lines.last()
        );
    }

    #[test]
    fn export_writes_where_the_owner_asked_and_reports_a_bad_path() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);
        let target = case._tmp.path().join("notes/run.md");

        export(&mut tab, Some(&target.display().to_string()));

        assert!(target.exists(), "the named file is written");
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(text.contains("# onerig session"), "{text}");
    }

    #[test]
    fn debuglog_prints_the_newest_lines_and_says_when_there_are_none() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);

        debuglog(&mut tab, None);
        assert!(
            tab.chat.lines.last().unwrap().contains("no debug log yet"),
            "{:?}",
            tab.chat.lines.last()
        );

        for n in 0..5 {
            onerig_core::debuglog::record(
                &tab.data_home,
                "test",
                "line",
                serde_json::json!({ "n": n }),
            );
        }
        debuglog(&mut tab, Some(3));
        let printed: Vec<&String> = tab
            .chat
            .lines
            .iter()
            .filter(|line| line.contains("\"area\":\"test\""))
            .collect();
        assert_eq!(printed.len(), 3, "{printed:?}");
        assert!(printed[0].contains("\"n\":2"), "{}", printed[0]);
        assert!(printed[2].contains("\"n\":4"), "{}", printed[2]);
    }

    /// The fixture's run `id`, at a task that added `file` to the checkout.
    fn run_at_a_new_file(repo: &std::path::Path, id: &str, file: &str) {
        if store::RunDir::open(repo, "r1").is_err() {
            run_with_verdicts(repo);
        }
        let mut state = store::RunDir::open(repo, "r1")
            .unwrap()
            .read_state()
            .unwrap();
        state.run_id = id.into();
        state.worktree = repo.to_path_buf();
        state.task_base = Some(Git::new().head(repo).unwrap());
        let dir = store::RunDir::open(repo, id)
            .or_else(|_| store::RunDir::create(repo, id))
            .unwrap();
        dir.write_state(&state).unwrap();
        std::fs::write(repo.join(file), "one\ntwo\n").unwrap();
    }

    #[test]
    fn a_diff_shows_the_named_run_and_otherwise_the_folders_latest() {
        let case = fixture(vec![]);
        let repo = &case.base.main_repo;
        run_at_a_new_file(repo, "r1", "new.txt");
        run_at_a_new_file(repo, "r2", "new.txt");

        let latest = run_diff(repo, None, None, 100).unwrap();
        assert!(latest.title.contains("run r2"), "{}", latest.title);
        let named = run_diff(repo, Some("r1"), None, 100).unwrap();
        assert!(named.title.contains("run r1"), "{}", named.title);
        assert!(
            named
                .lines
                .iter()
                .any(|line| line.kind == DiffLineKind::Added && line.text == "+one"),
            "{:?}",
            named.lines
        );
        let gone = run_diff(repo, Some("r9"), None, 100).unwrap_err();
        assert!(gone.contains("cannot read run r9"), "{gone}");
    }

    #[test]
    fn the_phones_diff_names_the_files_and_leaves_the_patch_out() {
        let case = fixture(vec![]);
        let repo = &case.base.main_repo;
        std::fs::write(repo.join(".git/info/exclude"), ".onerig/\n").unwrap();
        run_at_a_new_file(repo, "r1", "new.txt");
        let tab = tab(&case);

        let text = diff_summary(&tab, None);

        assert!(text.starts_with("Diff — run r1"), "{text}");
        assert!(text.contains("new.txt | 2 ++"), "{text}");
        assert!(!text.contains("+one"), "{text}");
        assert!(
            text.ends_with("more lines; the whole patch is in the run's worktree"),
            "{text}"
        );
        assert!(diff_summary(&tab, Some(3)).contains("0 committed task(s)"));
    }

    #[test]
    fn the_phones_usage_gives_totals_and_each_lanes_quota() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);
        let chat = &mut tab.chat;
        chat.lanes.truncate(2);
        chat.lanes[0].status = "ready".into();
        chat.lanes[0].quota = Some("5h 40%".into());
        chat.lanes[1].status = "…".into();
        let (first, second) = (chat.lanes[0].name.clone(), chat.lanes[1].name.clone());

        assert_eq!(
            usage_summary(chat),
            format!("session: nothing used yet\n{first}  ready · 5h 40%\n{second}  not probed")
        );

        chat.session_usage.input = 1_200;
        chat.session_usage.cost_micros = 420_000;
        let text = usage_summary(chat);
        assert!(
            text.starts_with("session: in 1200 out 0 (cache 0 read) $0.42\n"),
            "{text}"
        );
    }

    #[test]
    fn a_diff_of_a_task_that_is_not_committed_says_how_many_are() {
        let case = fixture(vec![]);
        let repo = &case.base.main_repo;
        run_at_a_new_file(repo, "r1", "new.txt");
        for number in [0, 1] {
            let error = run_diff(repo, None, Some(number), 100).unwrap_err();
            assert!(error.contains("0 committed task(s)"), "{error}");
        }
        let hash = Git::new().head(repo).unwrap();
        store::RunDir::open(repo, "r1")
            .unwrap()
            .append_log(&store::LogRecord {
                ts: 0,
                task: Some(1),
                attempt: Some(1),
                lane: None,
                entry: LogEntry::State(StateEvent::Commit {
                    hash,
                    title: "say hi".into(),
                }),
            })
            .unwrap();
        let view = run_diff(repo, None, Some(1), 100).unwrap();
        assert_eq!(view.title.trim(), "Diff — task 1: say hi");
        assert!(view.lines.iter().any(|line| line.text == "+hi"));
        assert!(run_diff(repo, None, Some(2), 100).is_err());
    }

    #[test]
    fn diff_of_a_folder_without_a_run_says_so() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);

        diff(&mut tab, None);

        let said = tab.chat.lines.last().unwrap();
        assert!(said.contains("no run in this folder yet"), "{said}");
    }
}
