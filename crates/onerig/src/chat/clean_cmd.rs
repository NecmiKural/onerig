//! `/clean` on the chat screen and over remote control (`docs/designs/cleanup/design_draft.md`).

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;

use onerig_core::cleanup::{self, Leftover};
use onerig_core::worktree::Git;

pub(super) struct CleanTarget {
    pub(super) session_id: String,
    pub(super) repo: PathBuf,
    pub(super) cwd: PathBuf,
    pub(super) reply_thread: Option<i64>,
    pub(super) from_remote: bool,
}

pub(super) enum CleanResult {
    Scanned {
        session_id: String,
        repo: PathBuf,
        reply_thread: Option<i64>,
        from_remote: bool,
        result: Result<Vec<Leftover>, String>,
    },
    Removed {
        session_id: String,
        reply_thread: Option<i64>,
        from_remote: bool,
        result: Result<Vec<String>, String>,
    },
}

/// Parses `/clean [yes]` for both the chat screen and remote control.
pub(crate) fn parse_clean(rest: Option<&str>) -> Result<bool, &'static str> {
    match rest.map(str::trim) {
        None | Some("") => Ok(false),
        Some("yes") => Ok(true),
        _ => Err("usage: /clean [yes]"),
    }
}

/// Formats a scan result and returns the run ids eligible for removal.
pub(super) fn scan_report(repo: &Path, leftovers: &[Leftover]) -> (String, Vec<String>) {
    if leftovers.is_empty() {
        return (
            format!("no worktrees of earlier runs in {}", repo.display()),
            Vec::new(),
        );
    }
    let mut lines: Vec<String> = leftovers.iter().map(crate::clean::line).collect();
    let going: Vec<String> = leftovers
        .iter()
        .filter(|leftover| leftover.kept.is_none())
        .map(|leftover| leftover.run_id.clone())
        .collect();
    if !going.is_empty() {
        lines.push(format!(
            "{} Run /clean yes to remove.",
            crate::clean::question(going.len())
        ));
    }
    (lines.join("\n"), going)
}

/// Re-scans `repo` and removes only `shown` run ids that are still safe to delete.
pub(super) fn remove_shown(
    repo: &Path,
    cwd: &Path,
    shown: &[String],
) -> Result<Vec<String>, String> {
    let git = Git::new();
    let mut lines = Vec::new();
    for leftover in cleanup::leftovers(&git, repo, cwd).map_err(|error| error.to_string())? {
        if !shown.contains(&leftover.run_id) || leftover.kept.is_some() {
            continue;
        }
        lines.push(remove_one(&git, repo, &leftover));
    }
    if lines.is_empty() {
        lines.push("nothing removed: every listed worktree is now kept or gone".to_string());
    }
    Ok(lines)
}

fn remove_one(git: &Git, repo: &Path, leftover: &Leftover) -> String {
    let folder = leftover.folder.display();
    match cleanup::remove(git, repo, leftover) {
        Ok(()) => format!("removed {folder}; branch {} stays", leftover.branch),
        Err(error) => format!("cannot remove {folder}: {error}"),
    }
}

pub(super) fn spawn_scan(tx: Sender<CleanResult>, target: CleanTarget) {
    thread::spawn(move || {
        let git = Git::new();
        let result =
            cleanup::leftovers(&git, &target.repo, &target.cwd).map_err(|error| error.to_string());
        let _ = tx.send(CleanResult::Scanned {
            session_id: target.session_id,
            repo: target.repo,
            reply_thread: target.reply_thread,
            from_remote: target.from_remote,
            result,
        });
    });
}

pub(super) fn spawn_remove(tx: Sender<CleanResult>, target: CleanTarget, shown: Vec<String>) {
    thread::spawn(move || {
        let result = remove_shown(&target.repo, &target.cwd, &shown);
        let _ = tx.send(CleanResult::Removed {
            session_id: target.session_id,
            reply_thread: target.reply_thread,
            from_remote: target.from_remote,
            result,
        });
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use onerig_core::store::{Phase, RunDir, State};
    use onerig_core::worktree::worktree_path;
    use std::path::Path;

    pub(crate) fn make_finished_worktree(
        repo: &Path,
        data: &Path,
        run_id: &str,
        goal: &str,
    ) -> State {
        let git = Git::new();
        let folder = worktree_path(data, repo, run_id);
        let branch = format!("onerig/{run_id}");
        git.ensure_excluded(repo).unwrap();
        git.create_run_worktree(repo, &folder, &branch, "HEAD")
            .unwrap();
        let dir = RunDir::create(repo, run_id).unwrap();
        let mut state = crate::raw::state_for_tests(&folder);
        state.run_id = run_id.to_string();
        state.goal = goal.to_string();
        state.phase = Phase::Done;
        state.repo = repo.to_path_buf();
        state.worktree = folder;
        state.branch = branch;
        state.in_place = false;
        dir.write_state(&state).unwrap();
        state
    }

    fn leftover(run_id: &str, goal: &str, kept: Option<&str>) -> Leftover {
        Leftover {
            run_id: run_id.to_string(),
            goal: goal.to_string(),
            branch: format!("onerig/{run_id}"),
            folder: PathBuf::from(format!("/tmp/{run_id}")),
            kept: kept.map(str::to_string),
        }
    }

    #[test]
    fn parse_clean_accepts_blank_and_yes_and_rejects_other_words() {
        assert_eq!(parse_clean(None), Ok(false));
        assert_eq!(parse_clean(Some("")), Ok(false));
        assert_eq!(parse_clean(Some("   ")), Ok(false));
        assert_eq!(parse_clean(Some("yes")), Ok(true));
        assert_eq!(parse_clean(Some(" yes ")), Ok(true));
        assert_eq!(parse_clean(Some("force")), Err("usage: /clean [yes]"));
        assert_eq!(parse_clean(Some("yes extra")), Err("usage: /clean [yes]"));
    }

    #[test]
    fn scan_report_handles_empty_kept_only_and_going_lists() {
        let repo = Path::new("/repo");
        let (empty, going) = scan_report(repo, &[]);
        assert_eq!(empty, "no worktrees of earlier runs in /repo");
        assert!(going.is_empty());

        let (kept_only, going) = scan_report(repo, &[leftover("r1", "goal", Some("latest"))]);
        assert!(kept_only.contains("stays"));
        assert!(kept_only.contains("latest"));
        assert!(!kept_only.contains("/clean yes"));
        assert!(going.is_empty());

        let (mixed, going) = scan_report(
            repo,
            &[
                leftover("r2", "new goal", Some("latest")),
                leftover("r1", "old goal", None),
            ],
        );
        assert!(mixed.contains("stays  r2"));
        assert!(mixed.contains("goes   r1"));
        assert!(mixed.contains("Remove this worktree?"));
        assert!(mixed.contains("Run /clean yes to remove."));
        assert_eq!(going, vec!["r1".to_string()]);
    }

    #[test]
    fn remove_shown_deletes_only_listed_clean_worktrees_and_reports_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = crate::chat::test_support::git_repo(tmp.path(), "repo");
        let data = tempfile::tempdir().unwrap();
        let w_gone = make_finished_worktree(&repo, data.path(), "20260101-000000-0001", "gone");
        let w_dirty = make_finished_worktree(&repo, data.path(), "20260101-000000-0002", "dirty");
        let w_unshown =
            make_finished_worktree(&repo, data.path(), "20260101-000000-0003", "unshown");
        let _w_latest =
            make_finished_worktree(&repo, data.path(), "20260101-000000-0004", "latest");

        std::fs::write(w_dirty.worktree.join("notes.txt"), "keep").unwrap();
        let shown = vec![w_gone.run_id.clone(), w_dirty.run_id.clone()];
        let lines = remove_shown(&repo, &repo, &shown).unwrap();

        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("removed"));
        assert!(lines[0].contains(&w_gone.branch));
        assert!(!w_gone.worktree.exists());
        assert!(w_dirty.worktree.exists());
        assert!(w_unshown.worktree.exists());

        let again = remove_shown(&repo, &repo, &shown).unwrap();
        assert_eq!(
            again,
            vec!["nothing removed: every listed worktree is now kept or gone".to_string()]
        );
    }
}
