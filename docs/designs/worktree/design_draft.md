# Commands around a worktree made for a run

Design draft, 2026-12-21. Step 34, from
`docs/designs/inspirations/t3code.md` section 4 (the owner's decision of
2026-12-05). A run works in the owner's checkout unless `[run] worktree = true`
or a busy checkout gives it a worktree of its own
(`docs/designs/in-place/design_draft.md`). That worktree holds only what git
tracks: no `node_modules`, no virtual environment, no `.env`. The project's
check then fails for a reason no worker caused, and each worker finds that out
again and pays for it.

## 1. The setting

```toml
[worktree]
on_create = "pnpm install"
on_finish = "rm -rf node_modules"
```

Both are optional shell commands (`sh -c`, `cmd /C` on Windows), run in the
worktree for at most `[run] job_timeout`, like `[run] check`. `$ONERIG_REPO`
is the main checkout, so `cp "$ONERIG_REPO/.env" .` works; `check` gets it
too.

## 2. The decisions

- **Only in a worktree made for the run** (`State::in_place` is false and there
  is a branch). In the owner's checkout or a plain folder `on_finish` would
  delete the owner's own `node_modules`, and what `on_create` makes is there
  already.
- **`on_create` runs after planning and before the first worker.** The planner
  only reads, so a plan the owner turns down costs no install. By then the run
  is also on the branch the plan names, whose lock file may be another one, or
  has moved to the checkout that has that branch and runs neither. The run waits
  for the command. T3 Code can also start its agent beside it (`async`); a
  worker whose check runs before the install ends would fail for nothing.
- **Once per worktree, not per task.** `state.json` keeps `worktree_ready`. It
  is false again when a deleted worktree is made anew, after a rewind (the
  lock file may be an older one) and after `on_finish`.
- **A failed `on_create` pauses the run** (`job_failed`, with the command, its
  exit code and the end of its output) before any worker is paid for.
  `onerig resume` runs it again.
- **`on_finish` runs when the run is done or has failed**, never when it only
  paused. Its result is logged and changes nothing.
- **The approval of step 19 covers it.** A project's `.onerig/config.toml` is
  only used after the owner approved that exact text, and the approval lists
  both commands.

## 3. What to know

- What `on_create` changes in tracked files, or makes without git ignoring it,
  is part of the first task's diff and its commit. An `.env` copied in has to
  be in `.gitignore`.
- In the global configuration the commands run for every project, as `check`
  does.
- With `[run] worktree = true`, lead mode gives each delegated task its own run
  and worktree, so `on_create` runs for each of them.

## 4. Open

- A run whose branch is checked out in another run's worktree works there as it
  finds it, also after that run's `on_finish`.
- A line on the screen while a long `on_create` runs; today only its end is
  shown, as with `check`.
- A command to set both from the screen and the phone (step 52).
