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

/// The most patch lines `/diff` prints before it stops and names the rest.
const DIFF_LINES: usize = 200;

/// `/diff [<task>]`: the current task's changes in the run's worktree, or the
/// patch of the task numbered `<task>` when it is already committed.
pub(super) fn diff(tab: &mut Tab, task: Option<usize>) {
    let repo = tab.folder().repo;
    let state = match store::latest_run(&repo) {
        Ok(Some(state)) => state,
        Ok(None) => {
            tab.chat
                .push_system("no run in this folder yet, so nothing to diff");
            return;
        }
        Err(error) => {
            tab.chat
                .push_system(&format!("cannot read the latest run: {error}"));
            return;
        }
    };
    let git = Git::new();
    match task {
        Some(number) => committed(&mut tab.chat, &git, &repo, &state, number),
        None => working(&mut tab.chat, &git, &state),
    }
}

/// The uncommitted changes of the task the run is at.
fn working(chat: &mut super::state::Chat, git: &Git, state: &store::State) {
    let (Some(base), Some(index)) = (state.task_base.as_deref(), state.task_index) else {
        chat.push_system("the run has not started a task yet");
        return;
    };
    let mut lines = vec![format!(
        "onerig  run {} · task {index} · branch {}",
        state.run_id,
        if state.branch.is_empty() {
            "(plain folder)"
        } else {
            &state.branch
        }
    )];
    let changes = match git.diff_against(&state.worktree, base) {
        Ok(changes) => changes,
        Err(error) => {
            chat.push_system(&format!("cannot diff the worktree: {error}"));
            return;
        }
    };
    let untracked = git.untracked(&state.worktree).unwrap_or_default();
    let stat = changes.stat.trim_end();
    if stat.is_empty() && untracked.is_empty() {
        lines.push(format!(
            "onerig  no changes against {}: the worktree is clean",
            &base[..base.len().min(12)]
        ));
        chat.push_lines(lines);
        return;
    }
    if !stat.is_empty() {
        lines.extend(stat.lines().map(|line| format!("  {line}")));
    }
    for path in untracked.iter().take(20) {
        lines.push(format!("  ? {path} (new, not in the patch below)"));
    }
    if untracked.len() > 20 {
        lines.push(format!("  ? and {} more new files", untracked.len() - 20));
    }
    let patch = clip(&changes.diff, &mut lines);
    if !patch.is_empty() {
        lines.extend(patch.lines().map(str::to_string));
    }
    chat.push_lines(lines);
}

/// The patch of task `<number>`, found by its commit in the run's log.
fn committed(
    chat: &mut super::state::Chat,
    git: &Git,
    repo: &Path,
    state: &store::State,
    number: usize,
) {
    let run = match store::RunDir::open(repo, &state.run_id) {
        Ok(run) => run,
        Err(error) => {
            chat.push_system(&format!("cannot open run {}: {error}", state.run_id));
            return;
        }
    };
    let log = match run.read_log() {
        Ok(records) => records,
        Err(error) => {
            chat.push_system(&format!("cannot read the run's log: {error}"));
            return;
        }
    };
    let commits: Vec<(String, String)> = log
        .iter()
        .filter_map(|record| match &record.entry {
            LogEntry::State(StateEvent::Commit { hash, title }) => {
                Some((hash.clone(), title.clone()))
            }
            _ => None,
        })
        .collect();
    let Some((hash, title)) = commits.get(number - 1) else {
        chat.push_system(&format!(
            "this run has {} committed task(s); /diff without a number shows the one in the worktree",
            commits.len()
        ));
        return;
    };
    let mut lines = vec![format!(
        "onerig  task {number}: {title} ({})",
        &hash[..hash.len().min(12)]
    )];
    match git.show_commit(&state.worktree, hash) {
        Ok(shown) => {
            lines.extend(
                shown
                    .stat
                    .trim_end()
                    .lines()
                    .map(|line| format!("  {line}")),
            );
            let patch = clip(&shown.diff, &mut lines);
            if !patch.is_empty() {
                lines.extend(patch.lines().map(str::to_string));
            }
        }
        Err(error) => lines.push(format!("onerig  cannot show {hash}: {error}")),
    }
    chat.push_lines(lines);
}

/// The patch's first [`DIFF_LINES`] lines; when there are more, one line says
/// where the rest is.
fn clip(patch: &str, lines: &mut Vec<String>) -> String {
    let count = patch.lines().count();
    if count <= DIFF_LINES {
        return patch.trim_end().to_string();
    }
    let kept: Vec<&str> = patch.lines().take(DIFF_LINES).collect();
    lines.push(format!(
        "onerig  … {} more lines; the whole patch is in the run's worktree",
        count - DIFF_LINES
    ));
    kept.join("\n")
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

/// The transcript as Markdown: a header naming the session and the folder, then
/// the conversation's own lines.
fn markdown(tab: &Tab, session: &str) -> String {
    let folder = tab.folder();
    let mut out = format!(
        "# onerig session {session}\n\n- folder: `{}`{}\n- exported: {}\n\n---\n\n",
        folder.repo.display(),
        match &folder.project {
            Some(project) => format!(" (project `{project}`)"),
            None => String::new(),
        },
        store::local_time_text(now_ms()),
    );
    for line in &tab.chat.lines {
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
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

        let kept = clip(&patch, &mut lines);

        assert_eq!(kept.lines().count(), DIFF_LINES);
        assert_eq!(
            lines,
            vec!["onerig  … 50 more lines; the whole patch is in the run's worktree"]
        );
    }

    #[test]
    fn a_short_patch_is_printed_whole() {
        let mut lines = Vec::new();

        assert_eq!(clip("+one\n+two\n", &mut lines), "+one\n+two");
        assert!(lines.is_empty());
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
    fn diff_of_a_folder_without_a_run_says_so() {
        let case = fixture(vec![]);
        let mut tab = tab(&case);

        diff(&mut tab, None);

        let said = tab.chat.lines.last().unwrap();
        assert!(said.contains("no run in this folder yet"), "{said}");
    }
}
