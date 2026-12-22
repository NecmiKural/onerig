# What onerig could take from openharness

Notes of 2026-12-23. The owner pointed at
<https://github.com/autonomous-ai/openharness> ("belki ilham alacağımız bir
şeyler vardır"). Read at `44042b9`: `README.md`, `AGENTS.md`,
`docs/product.md`, `docs/engines.md`, `docs/worktree-pull-requests.md`, the
harness skill (`plugins/harness/skills/harness/SKILL.md`), the account-switch
and version-gate designs in `docs/plans/`, and in `cli/src/` parts of
`accounts/` and `engines/migrate/`. Nothing was built, installed or run;
every claim about openharness is read, not observed.

## 1. What it is

A command centre for coding agents, MIT, mostly TypeScript with a Flutter app.
One daemon per computer runs the vendors' own CLIs in tmux panes (Claude Code,
Codex, OpenCode, pi and ten more), follows them through their hooks and
transcripts, and shows them on desktop, phone and a desk device through an
encrypted relay. It is herdr's idea (`herdr.md`) with machines, accounts and
hardware added.

It does not plan, route a task, run a check, review or commit. The person, or
an agent with its skill, decides all of that. So it stands beside onerig, not
in its place, and it cannot be a harness: it has no agent of its own.

Taking its code: no. The clone has about 28,000 files, and the parts near
onerig's work live in a TypeScript daemon.

## 2. What onerig already has

- Several accounts per harness and moving on at a limit (step 13).
- Choosing the account whose quota resets soonest: `routing = "smart"`
  (step 14c). They settled on the same rule on 2026-12-22, for the same
  reason: what is left is lost at the reset.
- Worktrees, the phone, `/raw`, the agent's own screen (`onerig lead`).

## 3. Worth taking

In the order they look worth doing. The owner picks.

1. **A model's own weekly limit is not the account's.** openharness keeps
   `seven_day_opus` and `seven_day_sonnet` apart: such a limit blocks the
   account only for agents on that model (`accounts/stops.ts`, `rules.ts`).
   onerig does not. `adapter/claude.rs` turns any rejected window into
   `FailureKind::Quota`, and `mark_exhausted` (`run/execute.rs`) marks every
   lane with the same `pool_key`, which for Claude is the account alone. So a
   spent Opus week also takes a Sonnet lane on that account out until the
   reset. `quota.json` has the same mix: both windows are stored as `Other`,
   one over the other. Found by reading; no such limit was seen in a run. The
   installed Claude Code (2.1.354) contains both names. Fixed on 2026-12-23
   (`docs/STATUS.md`, row 68).
2. **Say when a harness is newer than what onerig was checked with.**
   openharness raises `NEWEST_VERIFIED_CLAUDE` and `NEWEST_VERIFIED_CODEX`
   only after a check. onerig knows a minimum version for some harnesses and
   no newest one, and changes do arrive quietly: OpenCode 2.6.6 hid MCP tools
   behind Code Mode and refused `-m` on its own screen (`docs/STATUS.md`,
   Unreleased). One constant per adapter and one `onerig doctor` line,
   "2.1.360 is newer than the 2.1.354 onerig was checked with", would point at
   the cause. A note, never a refusal.
3. **The same conversation on the next account.** At a limit openharness
   resumes the same Claude Code session under the next account. onerig writes a
   hand-over and starts cold, also between two accounts of one harness. Their
   check: a session copied to the other account's folder went on under the same
   id, with `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1`. For Codex they do not know
   whether the server accepts it. Their skill also warns that a vendor may see
   moving at a limit as avoiding it and lock the account. A resumed session
   sends its whole history to an account with no cache of it, so the gain over
   a hand-over has to be measured first.

## 4. Smaller ideas

- **`Next:` on every command.** Each `harness` command ends with the command to
  run next, and `wait` has its own exit code for "needs the person". Useful if
  agents outside onerig start calling `onerig run`.
- **Converting a session between Claude Code and Codex**
  (`engines/migrate/`, ported from the Apache-2.0 `txcript`). onerig's
  hand-over is smaller on purpose; `txcript` is the place to look if a full
  conversation is ever wanted.

## 5. Not for onerig

The relay, the device, the Store, voice and the desktop app: `docs/STATUS.md`
already lists a GUI, a mobile app and a cloud relay as non-goals.
