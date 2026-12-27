# Removing the worktrees of finished runs

Design draft, 2026-12-27. Step 64, from
`docs/designs/inspirations/t3code.md` section 6. A run works in the owner's
checkout unless it gets a worktree of its own (`[run] worktree = true`, a busy
checkout, lead mode's parallel tasks). Nothing ever removed those, with
whatever `on_create` had installed in them.

## 1. The command

```text
$ onerig clean
stays  20261227-070016-70a9  the latest run; /diff, /rewind and `onerig raw` work on it
goes   20261227-070009-ccda  add retries to the HTTP client
stays  20261226-181204-1f0e  uncommitted or untracked files
Remove this worktree? Its branch stays; files git ignores there, such as node_modules or .env, go too. [y/N]
```

It covers the repository it is called in. Without a terminal it only lists;
`--yes` removes without asking.

## 2. What stays, always

| Reason | Why |
|---|---|
| the folder's latest run | `/diff`, `/rewind` and `onerig raw` open it there |
| a run that is not finished | a paused run goes on in it |
| another unfinished run works there | it named the first run's branch, which sends it to that folder |
| another onerig is using it | the run's lock or the checkout's lock is held |
| uncommitted or untracked files | they are nowhere else |
| it is on no branch | commits there would be lost |
| you are in it | the folder cannot go from under a shell |

The branch always stays, so every commit does.

## 3. The decisions

- **Git removes it, never onerig itself**: `git worktree remove` without
  `--force`, which looks again at the moment it deletes. A `git status` that is
  configured to hide untracked files (`status.showUntrackedFiles = no`) hides
  them from that look too, and git then deletes them; onerig sets the option
  back for the call.
- **After the owner's yes the list is made anew**, and only what was shown as
  going and still may go is removed.
- **Never by itself.** T3 Code can clean up on a timer; here the owner asks.
- **Only runs onerig knows.** A folder under `<data home>/onerig/worktrees`
  whose run has no record in this repository is not touched and not listed.

## 4. Open

- Done (2026-12-27): `/clean [yes]` on the chat screen, Telegram, and the web
  page runs scan and removal on a background thread and re-scans after the
  owner confirms (with a button offer on Telegram).
