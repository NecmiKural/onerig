# Rewind: taking a run back to an earlier task

Draft 1, 2026-12-14. The owner's ask, from
`docs/designs/inspirations/practical-ux.md` section 3.5: Claude Code's
`Esc Esc` rewind, Cline's `/undo` checkpoints and Copilot CLI's session
rewind all do the same thing in different places, and onerig already has
every piece it needs — task commits, a run log, a worktree of its own.

## 1. What "rewind" means here

A run moves through its plan one task at a time, and each approved task is a
commit on the run's own branch. So "rewind to task `N`" means:

- the worktree and the branch go back to the commit of task `N-1` (for `N=1`,
  to the commit the run started from);
- the run's state forgets task `N` and everything after it — attempts, issues,
  the kept worker session, the last output;
- the run is left **paused**, so `onerig resume` (or `/go`) picks it up at
  task `N` with a cold worker and a fresh hand-over.

Nothing is deleted: the dropped commits stay reachable in the branch's
reflog and the run's log keeps its records. That is what makes this different
from a "cancel": the owner can always `git reflog` their way back.

## 2. Why it needs care

Rewinding moves a branch and throws away uncommitted work in a worktree. Each
of these has to be answered before the first line of code:

| Situation | Question |
|-----------|----------|
| The run is working right now | Refuse: a task in flight would race the reset. |
| The worktree is dirty (the current task's changes) | Refuse and say so, or discard them? |
| The run is `Done` | Allowed — the owner may want to redo the last task with another model. |
| A plain folder (the shadow branch) | Slice 1 refuses; `onerig undo` already puts the whole folder back. |
| A task that made no commit | The commit of the *last* earlier task that did is the target; the log is the authority. |
| The run started before this feature existed | No `base_commit` in the state, so `N=1` refuses with a message naming `onerig undo`. |
| The project memory | A finished run already wrote its entry; the draft keeps it and says so (see 5). |
| The phone | Slice 1 keeps `/rewind` on the screen only; a phone command needs its own refusal rules. |

## 3. The pieces

- **Where the commits are.** `state.commit` records in the run's log give each
  approved task its hash in order. A task that made no commit has no record,
  so "task `N`" is counted among *commits*: rewinding to `N` resets to the
  last commit before the one of task `N`.
- **The starting point.** `State` gains `base_commit` (a `#[serde(default)]`
  field, so the format stays version 1), written when the run starts and
  filled in by the next run on that branch.
- **What is reset.** `git reset --hard <target>` in `state.worktree`, which
  also moves the branch, since the worktree has it checked out.
- **On the owner's branch** (2026-12-21). A run in the owner's checkout is
  rewound only when nothing but its own commits would go
  (`docs/designs/in-place/design_draft.md`, section 5).
- **What is forgotten.** `task_index` back to `N-1`, `attempt = None`,
  `attempts_used = 0`, `task_base = None`, `issues = []`, `session = None`,
  `last_worker_session = None`, `last_end = None`, `last_steps = []`,
  `last_output_tail` cleared, `approved = false`, `skipped = []`,
  `unknown_streak = 0`, `phase = Paused` with a new `PauseReason::Rewound`
  carrying the task it is at.
- **What is written.** One `LogEntry::Policy(PolicyEvent::Rewound { to_task,
  from_commit, to_commit })` line, the state, and one system line in the
  chat: `rewound to task 2 (3 commits dropped)`.

## 4. The command

`/rewind [<task>]` on the chat screen, which knows the active tab's folder:

- `/rewind` with no argument: the run's current task (the last one it is at),
  so a mistyped number never drops more than the owner was looking at.
- `/rewind <n>`: to before task `n`; `1` is the run's start.
- A **preview first**, then `/rewind <n> yes`: the preview names the task, the
  commits that would go, the files they touched and whether the worktree is
  dirty. This follows `/config undo`, which already asks before restoring a
  revision, and it is the one place in onerig where a single keystroke can
  throw work away.
- Refusals, each with its reason: a run in progress in this tab, a plain
  folder, a run with no commits yet, a number past the plan, an unknown run,
  a dirty worktree without `--force`.

`onerig rewind [<n>] [--yes] [--force]` on the command line comes in the same
slice only if the chat version lands cleanly; it is the same function.

## 5. What it deliberately does not do

- **Does not touch the project memory.** A run that finished already appended
  its own entry, which names the commits that no longer exist. Left in place
  and named in the preview, because the memory is the owner's file and
  onerig's own rule is that nothing rewrites it silently; `/memory edit` is
  one keystroke away.
- **Does not rewrite the transcript.** The chat's lines are the session's own
  record; a rewind adds a line saying what happened, and the run's log keeps
  the rest.
- **Does not delete the run directory.** The archives of dropped attempts stay
  on disk under `.onerig/runs/<id>`, so the diff a reviewer saw is still
  there.
- **Does not touch the phone.** The screen only, for now.
- **Does not work on plain folders.** `onerig undo` covers the whole folder;
  a rewind inside one needs the shadow branch reset and a re-materialise,
  which is its own slice.

## 6. Tests

- `rewind` (core): the target commit for a number, a task that made no commit,
  a number past the plan, a run whose state has no `base_commit`, and the
  refusal for a plain folder.
- The state after a rewind: the fields of section 3, and the log line.
- A git run end to end: two tasks committed, rewind to 2, the worktree's
  files are the first task's, `onerig resume` runs task 2 again and commits it.
- The screen: the preview names the task and the commits, `/rewind 2 yes`
  performs it, a dirty worktree refuses without `--force`, and a run in
  progress refuses.

## 7. The owner's answers (2026-12-14)

1. **Confirm.** A preview first, then `/rewind <n> yes`. One keystroke must not
   throw work away.
2. **A dirty worktree.** Refused, naming the paths; `--force` discards them
   (with `git clean -fd`, so an ignored file — a build cache, and the run's own
   `.onerig` — survives).
3. **The memory entry.** Left in place and named in the preview: the memory is
   the owner's file, and `/memory edit` is one keystroke away.
4. **After a rewind.** The run stays `Paused` with `reason = rewound`, so `/go`
   continues at task `n` with a cold worker.
