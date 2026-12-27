//! `onerig clean`: the worktrees that finished runs left on the disk
//! (`docs/designs/cleanup/design_draft.md`). A run's branch always stays.

use std::path::{Path, PathBuf};

use crate::store::{self, Lock, Phase, RunDir, State, StoreError};
use crate::worktree::{Git, GitError, canonical};

/// A worktree made for one run that is still there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub run_id: String,
    pub goal: String,
    pub branch: String,
    pub folder: PathBuf,
    /// Why it has to stay; `None` when it can go.
    pub kept: Option<String>,
}

/// Every such worktree of the repository, the newest run's first. `cwd` is
/// where the owner stands.
pub fn leftovers(git: &Git, repo: &Path, cwd: &Path) -> Result<Vec<Leftover>, StoreError> {
    let runs = store::runs(repo)?;
    Ok(runs
        .iter()
        .enumerate()
        .filter(|(_, run)| has_own_worktree(run))
        .map(|(index, run)| Leftover {
            run_id: run.run_id.clone(),
            goal: run.goal.clone(),
            branch: run.branch.clone(),
            folder: run.worktree.clone(),
            kept: if index == 0 {
                Some("the latest run; /diff, /rewind and `onerig raw` work on it".to_string())
            } else {
                reason_to_keep(git, run, &runs, cwd)
            },
        })
        .collect())
}

/// Removes one worktree `leftovers` found. Git looks once more and refuses a
/// folder that holds uncommitted or untracked files.
pub fn remove(git: &Git, repo: &Path, leftover: &Leftover) -> Result<(), GitError> {
    git.remove_worktree(repo, &leftover.folder)
}

fn has_own_worktree(run: &State) -> bool {
    !run.in_place && !run.branch.is_empty() && run.worktree != run.repo && run.worktree.is_dir()
}

fn is_finished(run: &State) -> bool {
    matches!(run.phase, Phase::Done | Phase::Failed)
}

fn reason_to_keep(git: &Git, run: &State, runs: &[State], cwd: &Path) -> Option<String> {
    // One folder can be written in two ways, through a link for one.
    let real = |path: &Path| canonical(path).unwrap_or_else(|_| path.to_path_buf());
    let folder = real(&run.worktree);
    // A later run that named this run's branch was sent to this worktree.
    let user = runs
        .iter()
        .find(|other| !is_finished(other) && real(&other.worktree) == folder);
    if let Some(user) = user {
        return Some(if user.run_id == run.run_id {
            "the run is not finished".to_string()
        } else {
            format!("run {} works there and is not finished", user.run_id)
        });
    }
    if real(cwd).starts_with(&folder) {
        return Some("you are in it".to_string());
    }
    reason_in_folder(git, run).unwrap_or_else(|error| Some(error.to_string()))
}

/// What only the folder itself can tell.
fn reason_in_folder(git: &Git, run: &State) -> Result<Option<String>, GitError> {
    let is_free = |lock: Result<Lock, _>| lock.is_ok();
    let run_lock = RunDir::open(&run.repo, &run.run_id).map(|dir| Lock::acquire(&dir));
    let in_use = !run_lock.is_ok_and(is_free)
        || !is_free(Lock::acquire_file(git.checkout_lock(&run.worktree)?));
    Ok(if in_use {
        Some("another onerig is using it".to_string())
    } else if !git.changed_paths(&run.worktree)?.is_empty() {
        Some("uncommitted or untracked files".to_string())
    } else if git.current_branch(&run.worktree)?.is_none() {
        Some("it is on no branch, so commits there could be lost".to_string())
    } else {
        None
    })
}
