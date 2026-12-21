//! Where a git run works. Normally that is the checkout it was started in, on
//! the branch that is checked out there or on the one the owner or an agent
//! named. A run that cannot have the checkout, or whose configuration says
//! `[run] worktree = true`, gets a worktree and a branch of its own.

use super::*;

/// A git run's working directory and the branch it commits to.
pub(super) struct Place {
    pub folder: PathBuf,
    pub branch: String,
    /// `folder` was not made for this run alone.
    pub in_place: bool,
    /// Held for the whole run, so no second run works in the same checkout.
    pub lock: Lock,
    /// Why the run was moved out of the checkout it should have had.
    pub moved: Option<String>,
}

/// What came of trying to work in a checkout.
enum Checkout {
    Free(Place),
    /// The run needs a worktree of its own, for this reason when it did not
    /// ask for one.
    Unusable(Option<String>),
}

/// The branch a run with the given id has when it names none.
fn own_branch(run_id: &str) -> String {
    format!("onerig/{run_id}")
}

/// The branch the run is known to want before it starts: the owner's or the
/// lead's, else the one an approved plan names.
pub(super) fn wanted_branch<'n>(
    git: &Git,
    always_own: bool,
    main: &Path,
    new: &'n NewRun<'_>,
) -> Result<Option<&'n str>, GitError> {
    if new.branch.is_some() {
        return Ok(new.branch);
    }
    let Some(planned) = new.plan.as_ref().and_then(|plan| plan.branch.as_deref()) else {
        return Ok(None);
    };
    if always_own && git.checkout_of(main, planned)?.as_deref() == Some(main) {
        return Ok(None);
    }
    Ok(Some(planned))
}

/// Picks the run's place and prepares it: the checkout is locked and put on
/// the wanted branch, or the worktree is created.
pub(super) fn choose(
    env: &Env<'_>,
    always_own: bool,
    (main, cwd): (&Path, &Path),
    run_id: &str,
    branch: Option<&str>,
    base: Option<&str>,
) -> Result<Place, RunError> {
    let moved = match checkout(env.git, always_own, (main, cwd), branch)? {
        Checkout::Free(place) => return Ok(place),
        Checkout::Unusable(reason) => reason,
    };
    let folder = worktree_path(env.data_home, main, run_id);
    let from = env.git.checkout(cwd)?;
    let base = own_base(env.git, always_own, &from, base);
    let branch = match branch {
        Some(named) => {
            env.git.restore_run_worktree(&from, &folder, named, base)?;
            named.to_string()
        }
        None => {
            let own = own_branch(run_id);
            env.git.create_run_worktree(&from, &folder, &own, base)?;
            own
        }
    };
    if let Err(refused) = env.git.refuse_tracked_handover_paths(&folder) {
        let _ = env.git.remove_worktree(main, &folder);
        drop_own_branch(env.git, main, run_id, &branch);
        return Err(refused.into());
    }
    // A later run that names this branch is sent to this worktree.
    let lock = lock_checkout(env.git, &folder)?;
    Ok(Place {
        folder,
        branch,
        in_place: false,
        lock,
        moved,
    })
}

/// Deletes the branch made for this run a moment ago, before any commit.
fn drop_own_branch(git: &Git, repo: &Path, run_id: &str, left: &str) {
    if left == own_branch(run_id) {
        let _ = git.delete_branch(repo, left);
    }
}

/// Puts a checkout on `branch` for a run. When that branch tracks files a run
/// writes and removes, the checkout goes back to where it was.
fn enter(git: &Git, folder: &Path, branch: &str) -> Result<(), GitError> {
    let before = git.current_branch(folder)?;
    git.switch_to(folder, branch)?;
    let fit = git.refuse_tracked_handover_paths(folder);
    if let (Err(_), Some(before)) = (&fit, before) {
        let _ = git.switch_to(folder, &before);
    }
    fit
}

/// Where a branch of the run's own starts. A run that was moved out of the
/// checkout goes on from the caller's earlier work only when that holds
/// everything the checkout has.
fn own_base<'b>(git: &Git, always_own: bool, from: &Path, base: Option<&'b str>) -> &'b str {
    // The caller's branch may be gone by now, which is no reason to stop.
    let holds_all_of_head = |base| git.is_ancestor(from, "HEAD", base).unwrap_or(false);
    match base {
        Some(base) if always_own || holds_all_of_head(base) => base,
        _ => "HEAD",
    }
}

fn checkout(
    git: &Git,
    always_own: bool,
    (main, cwd): (&Path, &Path),
    branch: Option<&str>,
) -> Result<Checkout, RunError> {
    // Git checks a branch out in one place only, so a branch that is already
    // out somewhere is worked on there.
    let holder = match branch {
        Some(branch) => git.checkout_of(main, branch)?,
        None => None,
    };
    let has_holder = holder.is_some();
    let folder = match holder {
        Some(holder) if !always_own || holder != main => holder,
        _ if always_own => return Ok(Checkout::Unusable(None)),
        _ => git.checkout(cwd)?,
    };
    let lock = match lock_checkout(git, &folder) {
        Err(RunError::Busy(_)) if !has_holder => {
            let reason = "another run is working in this checkout";
            return Ok(Checkout::Unusable(Some(reason.to_string())));
        }
        other => other?,
    };
    match branch {
        Some(branch) => enter(git, &folder, branch)?,
        None => git.refuse_tracked_handover_paths(&folder)?,
    }
    let Some(branch) = git.current_branch(&folder)? else {
        let reason = "this checkout is on no branch";
        return Ok(Checkout::Unusable(Some(reason.to_string())));
    };
    Ok(Checkout::Free(Place {
        folder,
        branch,
        in_place: true,
        lock,
        moved: None,
    }))
}

pub(super) fn lock_checkout(git: &Git, folder: &Path) -> Result<Lock, RunError> {
    match Lock::acquire_file(git.checkout_lock(folder)?) {
        Err(LockError::Held { .. }) => Err(RunError::Busy(folder.to_path_buf())),
        other => Ok(other?),
    }
}

/// Takes the checkout of a paused run again and puts it back on the run's
/// branch, which the owner may have left meanwhile. When that branch is gone
/// (merged and deleted, say) the run goes on where the checkout is now.
pub(super) fn reopen(git: &Git, state: &mut State) -> Result<Lock, RunError> {
    let lock = lock_checkout(git, &state.worktree)?;
    let now = git.current_branch(&state.worktree)?;
    if now.as_ref() == Some(&state.branch) || git.knows_branch(&state.worktree, &state.branch)? {
        enter(git, &state.worktree, &state.branch)?;
        return Ok(lock);
    }
    let Some(now) = now else {
        return Err(GitError::Preflight(format!(
            "branch {} is gone and the checkout is on no branch; switch to the branch the run should go on with and resume",
            state.branch
        ))
        .into());
    };
    git.refuse_tracked_handover_paths(&state.worktree)?;
    state.branch = now;
    Ok(lock)
}

impl Machine<'_> {
    /// Records what the current task starts from. The first task's start is
    /// also the run's own base: what `/rewind 1` goes back to.
    pub(super) fn mark_task_start(&mut self) -> Result<(), RunError> {
        if self.tracked_branch().is_none() {
            self.state.task_base = Some(String::new());
            return Ok(());
        }
        self.move_to_planned_branch()?;
        let head = self.git.head(&self.state.worktree)?;
        let base = if self.state.in_place {
            // The task's commit would finish the owner's merge along with it.
            if self.git.is_merging(&self.state.worktree)? {
                return Err(GitError::Preflight(
                    "the checkout has an unfinished merge; commit or abort it and resume".into(),
                )
                .into());
            }
            self.state.task_head = Some(head.clone());
            let message = format!(
                "before task {} of run {}",
                self.state.task_index.unwrap_or(0),
                self.state.run_id
            );
            self.git.snapshot(&self.state.worktree, &message)?
        } else {
            head.clone()
        };
        self.state.base_commit.get_or_insert(head);
        self.state.task_base = Some(base);
        Ok(())
    }

    /// A planner that ran inside the run names the branch only once the run
    /// has a place, so the run moves there before its first task.
    fn move_to_planned_branch(&mut self) -> Result<(), RunError> {
        if self.state.branch.is_empty() || self.state.task_index != Some(1) {
            return Ok(());
        }
        let planned = self.plan.as_ref().and_then(|plan| plan.branch.clone());
        let Some(branch) = planned.filter(|branch| *branch != self.state.branch) else {
            return Ok(());
        };
        match self.git.checkout_of(&self.state.repo, &branch)? {
            // The run keeps out of the owner's checkout, so the branch there
            // is the one thing the planner cannot give it.
            Some(holder) if !self.state.in_place && holder == self.state.repo => return Ok(()),
            Some(holder) if holder != self.state.worktree => {
                self.move_to_checkout(holder, branch)?;
            }
            _ => {
                enter(&self.git, &self.state.worktree, &branch)?;
                let left = std::mem::replace(&mut self.state.branch, branch);
                self.drop_own_branch(&left);
            }
        }
        Ok(())
    }

    /// Moves the run to the checkout that has `branch` already, since git
    /// checks a branch out in one place only.
    fn move_to_checkout(&mut self, holder: PathBuf, branch: String) -> Result<(), RunError> {
        let lock = lock_checkout(&self.git, &holder)?;
        self.git.refuse_tracked_handover_paths(&holder)?;
        self.folder_lock = Some(lock);
        handover::clear(&holder)?;
        let left_folder = std::mem::replace(&mut self.state.worktree, holder);
        let left_branch = std::mem::replace(&mut self.state.branch, branch);
        if !std::mem::replace(&mut self.state.in_place, true) {
            // Git keeps the folder when it holds anything uncommitted.
            let _ = self.git.remove_worktree(&self.state.repo, &left_folder);
            self.drop_own_branch(&left_branch);
        }
        Ok(())
    }

    fn drop_own_branch(&self, left: &str) {
        drop_own_branch(&self.git, &self.state.repo, &self.state.run_id, left);
    }

    /// Records the branch a worker made as soon as its job is over, so a
    /// resume returns to that one. A move the run cannot follow is reported
    /// when the task is committed.
    pub(super) fn note_worker_branch(&mut self) {
        if let (true, Some(head)) = (self.state.in_place, self.state.task_head.clone()) {
            let _ = self.follow_branch(&head);
        }
    }

    /// Commits the task in the checkout the run shares with the owner.
    pub(super) fn commit_in_place(
        &mut self,
        base: &str,
        title: &str,
    ) -> Result<Committed, GitError> {
        let head = self
            .state
            .task_head
            .clone()
            .unwrap_or_else(|| base.to_string());
        self.follow_branch(&head)?;
        self.git
            .commit_in_place(&self.state.worktree, base, &head, title)
    }

    /// A task may tell its worker to make a branch; the run then goes on
    /// there. A checkout that moved to unrelated history is left alone, since
    /// the task's changes do not belong on it.
    fn follow_branch(&mut self, head: &str) -> Result<(), GitError> {
        let now = self.git.current_branch(&self.state.worktree)?;
        if now.as_ref() == Some(&self.state.branch) {
            return Ok(());
        }
        let place = now.clone().unwrap_or_else(|| "no branch".to_string());
        match now {
            Some(branch) if self.git.is_ancestor(&self.state.worktree, head, "HEAD")? => {
                self.state.branch = branch;
                Ok(())
            }
            _ => Err(GitError::Preflight(format!(
                "the checkout left branch {} while the task ran and is on {place} now; switch back and resume",
                self.state.branch
            ))),
        }
    }
}
