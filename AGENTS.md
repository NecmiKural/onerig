# Notes for coding agents

onerig is a Rust workspace (`crates/onerig-core` library, `crates/onerig`
binary) that drives coding-agent CLIs as subprocesses: Claude Code plans and
reviews, cheaper harnesses do the work in the owner's checkout (or, when asked,
in a git worktree of their own), and when one runs out of quota the next one
continues.

Start here:

1. `docs/STATUS.md`: what is done, what is next, and the rules for
   continuing (tests first, quality gates, commit style without attribution
   lines, live runs only with the owner's go-ahead).
2. `docs/designs/chat/design_draft.md`: the design being built now.
3. `docs/designs/design_draft.md`: the shipped design.

Where a change lives:

- `crates/onerig-core/src/adapter/`: one file per harness — its command line
  and its output parsing. A new harness also touches `config.rs`
  (`HarnessKind` and the keys each lane may set), `catalog.rs`, `lanes.rs`,
  `raw.rs` and `chat/picker.rs`.
- `crates/onerig-core/src/run.rs` with `run/`: the machine that walks a plan —
  `place.rs` (the checkout and branch a run works on), `execute.rs` (one
  attempt), `review.rs` (a verdict), `check.rs` (the gate command),
  `worktree.rs` (the owner's `[worktree]` commands), `shell.rs` (how both of
  those run a command).
- `crates/onerig-core/src/`: `prompt.rs` (the text a job receives),
  `store.rs` (the run's log and state), `plan.rs` (the plan format),
  `worktree.rs` (git in the worktree), `config.rs` (the whole configuration),
  `policy.rs` (quota and lane choice), `budget.rs` (a lane's own budget),
  `memory.rs`, `rewind.rs`, `awake.rs` (no sleep while a run works),
  `cleanup.rs` (`onerig clean`), `lead/`.
- `crates/onerig/src/chat/`: the screen — `state.rs` (commands and keys),
  `render.rs` (drawing), `format.rs` (log lines), `tabs.rs` (dispatch).
- `crates/onerig/src/update.rs` with `update/download.rs`: `/update`, through
  cargo or from a GitHub Release.
- `crates/onerig/src/`: `plain.rs`, `tui.rs`, `raw.rs`, `lead_screen.rs`
  (`onerig lead`), `lanes.rs`, `doctor.rs`, `remote/` (the phone and the web page).
- `desktop/`: the desktop window on Rune, a workspace of its own, checked by
  `.github/workflows/desktop.yml`. It reads the web page's routes. What both
  sides are tested with is in `crates/onerig/tests/fixtures/window/`; a change
  there also touches `desktop/src/link.rs` and `state.rs`. The commands are in
  `docs/designs/desktop/design_draft.md`.
- `.github/scripts/`: what a release's downloads and notes are made with
  (`docs/designs/packages/design_draft.md`).
- `docs/designs/<area>/design_draft.md`: the design a step was built from;
  `docs/designs/inspirations/`: what other projects do.

Update `docs/STATUS.md` in the same commit as the work it describes.

A test that asserts another program's command line proves the belief, not the
program: start the real program once (`--help`, a debug subcommand or its
screen, no model call) and name its version beside the test. Check what the
model was actually sent, with a scripted endpoint, not only whether the run
ended well. Fakes return nothing for a key they were not given.
