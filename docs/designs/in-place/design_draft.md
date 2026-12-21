# Runs in the owner's checkout

Draft 1, 2026-12-21. Replaces the "one branch and one worktree per run" rule
of the base design (`docs/designs/design_draft.md`, section 10) as the
default.

The owner's ask: a task must not open a branch of its own. It opens one only
when one is needed, and the agent decides that. onerig works directly in the
repository it is given, on the branch that is checked out or the one that is
named. Every task having its own branch left 25 of them behind.

## 1. Where a run works

| Asked for | Where the run works |
|---|---|
| nothing | the checkout it was started in, on the branch checked out there |
| a branch | the same checkout, switched to that branch. One that exists here or on a remote is continued, a new name starts at `HEAD`. The checkout stays on it afterwards |
| a branch that another worktree has checked out | that worktree, because git checks a branch out in one place only |
| `[run] worktree = true` | a worktree of its own, on `onerig/<run id>` or the named branch: the old behaviour |

"The checkout it was started in" is the one the current directory belongs to,
so a run or a chat started in a linked worktree works there. Run and session
files stay in the main checkout, as before.

Who names a branch, first one wins:

1. the owner, with `onerig run --branch <name>`;
2. the lead, with `delegate`'s `branch`;
3. the planner, with the plan's `branch` (nullable, one per plan). A plan is
   made after a CLI run has its place, so the run moves there just before its
   first task, to another checkout when one has the branch. An owner's branch
   is kept in the state (`branch_given`), so it still wins when the run was
   paused before it had a plan.

A run that keeps out of the owner's checkout ignores a planner that names the
branch checked out there: it is the one branch the run cannot have.

A run writes and removes `.onerig/progress.md`, `.onerig/handover.md` and
`.onerig/handover/` where it works. A checkout or branch that tracks one of
them is refused before anything is written there, at the start and at a
resume, and a checkout that was switched for it goes back to the branch it had.

Both agents are told that no branch is the normal case and what the exceptions
are (`prompt::BRANCH_RULE`, `lead::LEAD_ROLE`). A proposed plan that names a
branch shows it before `/go`.

A chat's run may have worked elsewhere: another worktree had its branch, or the
checkout was busy. Until the checkout holds that work, the chat's planner reads
the folder it is in and is told the branch (`turn::LastWork`). The next run
still works in the checkout unless the plan names that branch, which is the
planner's to decide.

## 2. One run per checkout

A run holds a lock, `<git dir>/onerig.lock`, on the checkout it works in. That
includes a worktree of its own, because a later run that names its branch is
sent there. When the owner's checkout cannot be had, the run gets a worktree
and a branch of its own instead of waiting, and the log says why
(`PolicyEvent::OwnBranch`):

- another run is working in the checkout;
- the checkout is on no branch (a detached `HEAD`) and none was named.

A named branch keeps its name in that worktree. A run whose named branch is
checked out in a busy checkout, and a resumed run whose checkout is busy, have
nowhere else to go: `RunError::Busy`.

The lock also names the process group of the worker or check that is running.
When onerig is killed and that group lives on, a run or a rewind in the same
checkout is refused until it is stopped.

## 3. The owner's uncommitted work

The checkout may be dirty when a task starts. Nothing in it is stashed or
committed for the owner.

- **Task base.** A commit no branch points at, holding the worktree as it is
  (`Git::snapshot`). It is written through a copy of the index, so what is
  staged stays staged. The task diff is taken against it, so the reviewer sees
  the task's changes and not the owner's.
- **Commit.** Only the files that differ from the snapshot are committed
  (`Git::commit_in_place`). A file that both the owner and the task changed is
  committed whole: two edits of one file cannot be told apart reliably.
- **No rewriting.** The commits on the branch may be the owner's, so there is
  no `reset --soft`. When a worker committed by itself, its commits stay.
- **Merges.** Git commits a merge whole. One the worker resolved is finished
  with the task, also when it changed no file. One the owner left unfinished
  pauses the run before the task starts.

Known limits: what the owner changes while a task runs or is paused counts as
the task's, and changes a paused or failed task left behind count as
uncommitted work for the next one, which does not commit files it does not
touch.

## 4. When the branch changes under a run

- **During a task.** A checkout that is on another branch which continues from
  the task's start is followed: the task told its worker to make a branch. It
  is recorded when the worker's job ends, so a pause before the review does
  not lose it. Any other move pauses the run with `git_error`, and nothing is
  committed.
- **At resume.** The checkout is switched back to the run's branch. When that
  branch is gone, the run goes on where the checkout is.

## 5. Rewind

`/rewind` is a `reset --hard`, which is harmless on a run's own branch and not
on a shared one. For a run in place it is refused when the checkout is on
another branch, and when the branch holds a commit after the target that the
run did not log. Any rewind is refused while a run holds the checkout.

## 6. The guard

The worker's root can now be the owner's checkout, so a recursive `rm` of
`<root>/.git` or `<root>/.onerig` is blocked like one outside the root.
