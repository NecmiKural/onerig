//! The `diff` lead tool: read-only inspection of a committed task's patch.

use std::path::Path;

use serde_json::{Value, json};

use crate::mcp::{Clamp, attach_clamp};
use crate::worktree::Git;

use super::TaskRecord;
use super::host::cut;

/// The largest patch returned whole.
pub(super) const DIFF_LIMIT: usize = 32 * 1024;
const STAT_LIMIT: usize = 4 * 1024;

/// Reads one committed task's diffstat and patch, optionally for one file.
pub(super) fn read_diff(
    repo: &Path,
    task: &TaskRecord,
    path: Option<&str>,
) -> Result<Value, String> {
    let commit = task
        .commit
        .as_deref()
        .map(str::trim)
        .filter(|commit| !commit.is_empty())
        .ok_or_else(|| {
            format!(
                "diff: task {} has no commit yet (state: {})",
                task.id,
                task.state.name()
            )
        })?;
    let shown = Git::new()
        .show_commit_diff(repo, commit, path)
        .map_err(|err| format!("diff: cannot read commit {commit}: {err}"))?;
    if let Some(file) = path
        && shown.diff.trim().is_empty()
    {
        return Err(format!(
            "diff: task {} commit {commit} did not touch {file}",
            task.id
        ));
    }
    Ok(format_diff(
        task,
        commit,
        path,
        &shown.stat,
        &shown.diff,
        DIFF_LIMIT,
    ))
}

/// Builds the `diff` result, bounded to `limit` bytes of patch.
pub(super) fn format_diff(
    task: &TaskRecord,
    commit: &str,
    path: Option<&str>,
    stat: &str,
    diff: &str,
    limit: usize,
) -> Value {
    let stat_trimmed = stat.trim();
    let total_bytes = diff.len();
    let truncated = total_bytes > limit;
    let mut out = json!({
        "task_id": task.id,
        "title": task.title,
        "state": task.state.name(),
        "branch": task.branch,
        "commit": commit,
        "diffstat": cut(stat_trimmed, STAT_LIMIT),
        "diff": cut(diff, limit),
        "truncated": truncated,
        "total_bytes": total_bytes,
    });
    if let Some(file) = path {
        out["path"] = json!(file);
    }
    if truncated && path.is_none() {
        out["hint"] = json!("diff was truncated; pass path to inspect one file");
    }
    if stat_trimmed.len() > STAT_LIMIT {
        attach_clamp(
            &mut out,
            Some(Clamp::bytes("diffstat", stat_trimmed.len(), STAT_LIMIT)),
        );
    }
    if truncated {
        attach_clamp(&mut out, Some(Clamp::bytes("diff", total_bytes, limit)));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::lead::TaskState;
    use crate::worktree::Git;

    fn committed_task(commit: &str) -> TaskRecord {
        let mut task = TaskRecord::new("t1".into(), "Add files".into());
        task.state = TaskState::Committed;
        task.branch = "main".into();
        task.commit = Some(commit.to_string());
        task
    }

    fn repo_with_files() -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_path_buf();
        let git = Git::isolated();
        git.must(&repo, &["init", "-q", "-b", "main"]);
        git.must(&repo, &["config", "user.name", "Test"]);
        git.must(&repo, &["config", "user.email", "test@example.invalid"]);
        std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
        std::fs::write(repo.join("b.txt"), "beta\n").unwrap();
        git.must(&repo, &["add", "-A"]);
        git.must(&repo, &["commit", "-q", "-m", "Add files"]);
        let hash = git.run(&repo, &["rev-parse", "HEAD"]).unwrap();
        (dir, repo, hash.trim().to_string())
    }

    #[test]
    fn format_diff_marks_truncation_at_the_exact_boundary() {
        let task = committed_task("abc123");

        let exact = format_diff(&task, "abc123", None, " a | 1 +\n\n", "12345", 5);
        assert_eq!(exact["diff"], "12345", "{exact}");
        assert_eq!(exact["truncated"], false, "{exact}");
        assert_eq!(exact["total_bytes"], 5, "{exact}");
        assert!(exact.get("hint").is_none(), "{exact}");
        assert!(exact.get("path").is_none(), "{exact}");
        assert_eq!(exact["diffstat"], "a | 1 +", "{exact}");
        assert_eq!(exact["task_id"], "t1", "{exact}");
        assert_eq!(exact["title"], "Add files", "{exact}");
        assert_eq!(exact["state"], "committed", "{exact}");
        assert_eq!(exact["branch"], "main", "{exact}");
        assert_eq!(exact["commit"], "abc123", "{exact}");
        assert!(exact.get("clamped").is_none(), "{exact}");

        let over = format_diff(&task, "abc123", None, "", "123456", 5);
        assert_eq!(over["diff"], "12345…", "{over}");
        assert_eq!(over["truncated"], true, "{over}");
        assert_eq!(over["total_bytes"], 6, "{over}");
        assert_eq!(
            over["hint"], "diff was truncated; pass path to inspect one file",
            "{over}"
        );
        assert_eq!(
            over["clamped"],
            json!([{ "field": "diff", "requested": 6, "applied": 5, "unit": "bytes" }]),
            "{over}"
        );

        let with_path = format_diff(&task, "abc123", Some("a.txt"), "", "123456", 5);
        assert_eq!(with_path["truncated"], true, "{with_path}");
        assert_eq!(with_path["path"], "a.txt", "{with_path}");
        assert!(with_path.get("hint").is_none(), "{with_path}");
    }

    #[test]
    fn format_diff_reports_an_oversized_diffstat_and_both_clamps_in_order() {
        let task = committed_task("abc123");
        let stat = "s".repeat(STAT_LIMIT + 10);

        let one = format_diff(&task, "abc123", None, &stat, "12345", 5);
        assert_eq!(
            one["clamped"],
            json!([{
                "field": "diffstat",
                "requested": STAT_LIMIT + 10,
                "applied": STAT_LIMIT,
                "unit": "bytes"
            }]),
            "{one}"
        );

        let both = format_diff(&task, "abc123", None, &stat, "123456", 5);
        assert_eq!(
            both["clamped"],
            json!([
                {
                    "field": "diffstat",
                    "requested": STAT_LIMIT + 10,
                    "applied": STAT_LIMIT,
                    "unit": "bytes"
                },
                { "field": "diff", "requested": 6, "applied": 5, "unit": "bytes" }
            ]),
            "{both}"
        );
    }

    #[test]
    fn read_diff_reads_the_whole_commit_and_one_file() {
        let (_dir, repo, hash) = repo_with_files();
        let task = committed_task(&hash);

        let all = read_diff(&repo, &task, None).unwrap();

        assert_eq!(all["task_id"], "t1", "{all}");
        assert_eq!(all["commit"], hash, "{all}");
        assert!(all["diffstat"].as_str().unwrap().contains("a.txt"), "{all}");
        assert!(all["diffstat"].as_str().unwrap().contains("b.txt"), "{all}");
        assert!(all["diff"].as_str().unwrap().contains("+alpha"), "{all}");
        assert!(all["diff"].as_str().unwrap().contains("+beta"), "{all}");
        assert_eq!(all["truncated"], false, "{all}");
        assert!(all.get("path").is_none(), "{all}");

        let one = read_diff(&repo, &task, Some("a.txt")).unwrap();
        assert_eq!(one["path"], "a.txt", "{one}");
        assert!(one["diffstat"].as_str().unwrap().contains("a.txt"), "{one}");
        assert!(
            !one["diffstat"].as_str().unwrap().contains("b.txt"),
            "{one}"
        );
        assert!(one["diff"].as_str().unwrap().contains("+alpha"), "{one}");
        assert!(!one["diff"].as_str().unwrap().contains("+beta"), "{one}");
    }

    #[test]
    fn read_diff_refuses_an_untouched_file() {
        let (_dir, repo, hash) = repo_with_files();
        let task = committed_task(&hash);

        let error = read_diff(&repo, &task, Some("untouched.txt")).unwrap_err();

        assert!(error.contains("did not touch untouched.txt"), "{error}");
    }

    #[test]
    fn read_diff_refuses_a_task_without_a_commit() {
        let (_dir, repo, _) = repo_with_files();
        for (state, commit) in [
            (TaskState::Queued, None),
            (TaskState::Paused, None),
            (TaskState::Committed, Some(String::from("   "))),
        ] {
            let mut task = TaskRecord::new("t1".into(), "No commit".into());
            task.state = state;
            task.commit = commit;

            let error = read_diff(&repo, &task, None).unwrap_err();

            assert!(
                error.contains("has no commit yet") && error.contains(state.name()),
                "{error}"
            );
        }
    }

    #[test]
    fn read_diff_refuses_a_missing_commit() {
        let (_dir, repo, _) = repo_with_files();
        let task = committed_task("0123456789abcdef0123456789abcdef01234567");

        let error = read_diff(&repo, &task, None).unwrap_err();

        assert!(error.contains("cannot read commit"), "{error}");
    }

    #[test]
    fn read_diff_truncates_a_large_patch_and_hints() {
        let (_dir, repo, hash) = repo_with_files();
        let git = Git::isolated();
        let large: String = (0..8000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(repo.join("large.txt"), large).unwrap();
        git.must(&repo, &["add", "large.txt"]);
        git.must(&repo, &["commit", "-q", "-m", "Add large"]);
        let large_hash = git.run(&repo, &["rev-parse", "HEAD"]).unwrap();
        let large_hash = large_hash.trim();
        let full = git.show_commit_diff(&repo, large_hash, None).unwrap();
        let task = committed_task(large_hash);

        let out = read_diff(&repo, &task, None).unwrap();

        assert_eq!(out["truncated"], true, "{out}");
        assert_eq!(
            out["total_bytes"].as_u64(),
            Some(full.diff.len() as u64),
            "{out}"
        );
        assert!(full.diff.len() > DIFF_LIMIT, "the fixture is over the cap");
        assert!(out["diff"].as_str().unwrap().ends_with('…'), "{out}");
        assert_eq!(
            out["hint"], "diff was truncated; pass path to inspect one file",
            "{out}"
        );
        assert_eq!(
            read_diff(&repo, &committed_task(&hash), None).unwrap()["truncated"],
            false
        );
    }
}
