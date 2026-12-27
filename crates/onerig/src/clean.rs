//! `onerig clean`: shows the worktrees finished runs left behind, says what
//! goes and why the others stay, and removes them once the owner agrees.

use std::path::Path;
use std::process::ExitCode;

use onerig_core::cleanup::{self, Leftover};
use onerig_core::worktree::Git;

/// `agreed` gets the question and answers for the owner; it is asked only when
/// there is something to remove.
pub fn command(cwd: &Path, agreed: impl FnOnce(&str) -> bool) -> anyhow::Result<ExitCode> {
    let git = Git::new();
    let (repo, _) = git.workspace(cwd)?;
    let shown = cleanup::leftovers(&git, &repo, cwd)?;
    if shown.is_empty() {
        println!("no worktrees of earlier runs in {}", repo.display());
        return Ok(ExitCode::SUCCESS);
    }
    shown
        .iter()
        .for_each(|leftover| println!("{}", line(leftover)));
    let going: Vec<&str> = shown
        .iter()
        .filter(|leftover| leftover.kept.is_none())
        .map(|leftover| leftover.run_id.as_str())
        .collect();
    if going.is_empty() || !agreed(&question(going.len())) {
        return Ok(ExitCode::SUCCESS);
    }
    let mut code = ExitCode::SUCCESS;
    // Another onerig may have gone to work in one while the question waited.
    for leftover in cleanup::leftovers(&git, &repo, cwd)? {
        if !going.contains(&leftover.run_id.as_str()) || leftover.kept.is_some() {
            continue;
        }
        let folder = leftover.folder.display();
        match cleanup::remove(&git, &repo, &leftover) {
            Ok(()) => println!("removed {folder}; branch {} stays", leftover.branch),
            Err(error) => {
                eprintln!("onerig: cannot remove {folder}: {error}");
                code = ExitCode::from(1);
            }
        }
    }
    Ok(code)
}

pub(crate) fn line(leftover: &Leftover) -> String {
    let (word, text) = match &leftover.kept {
        Some(reason) => ("stays", reason),
        None => ("goes", &leftover.goal),
    };
    format!(
        "{word:<6} {}  {}",
        leftover.run_id,
        crate::clip_goal(text, 100)
    )
}

pub(crate) fn question(count: usize) -> String {
    let what = if count == 1 {
        "this worktree? Its branch stays".to_string()
    } else {
        format!("these {count} worktrees? Their branches stay")
    };
    format!("Remove {what}; files git ignores there, such as node_modules or .env, go too.")
}
