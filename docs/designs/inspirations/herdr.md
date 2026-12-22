# What onerig could take from herdr

Notes of 2026-12-22. The owner pointed at <https://github.com/herdrdev/herdr>:
"it uses the provider harness's own TUI, so our extra development and
maintenance load goes down". Read at `fc0f99a` (version 0.9.5): the README, the
docs under `docs/next/website/src/content/docs/` (agents, add-herdr-support,
integrations, session-state, windows-beta), `skills/herdr/SKILL.md`,
`Cargo.toml`, `src/detect/` and the process selection in
`src/platform/windows.rs`. Nothing was built, installed or run; every claim is
read, not observed.

## 1. What it is

A terminal multiplexer for coding agents: one Rust binary, Apache-2.0. A
background server owns the terminals, so closing the window does not stop an
agent. It does not wrap or replace a harness and does not route, review or
commit anything. It draws the harness's own screen in a pane and says which pane
is working, blocked or idle.

It learns the state by finding the agent's process in the pane and matching the
bottom of its screen against per-agent rules (`src/detect/manifests/*.toml`, 22
agents). Harnesses change their screens, so it can fetch new rules without a
release. That is the price of its approach, and herdr pays it.

## 2. Taking the code: no

- About 305,000 lines of Rust in `src/` and `crates/`, tests included. onerig's
  whole binary crate, counted the same way, is 57,000.
- Its terminal emulator is a vendored Ghostty library built with Zig, and
  `portable-pty` is patched in place. onerig is published to crates.io and
  installed with `cargo install`; neither survives that.
- Hosting terminals ourselves would add the load the owner wants gone.

## 3. Taking the idea: `onerig lead`

A harness's own screen needs no terminal code when it simply gets the terminal,
as `/raw` has done since step 15. What was missing is onerig behind it. The lead
already reaches onerig through MCP and `lead::Host` already runs without a
screen, so the lead can sit in Claude Code's or Codex's own TUI while onerig runs
the workers, the check, the review and the commits:
`docs/designs/native-lead/design_draft.md`.

herdr then works around onerig, not inside it: `onerig lead` in a herdr pane
gives detaching, split panes and the state list with no code here.

## 4. Other ideas, not built

In the order they look worth doing. The owner picks.

1. **Report the chat screen's state to herdr.** Inside a pane (`HERDR_ENV=1`),
   `"$HERDR_BIN_PATH" pane report-agent "$HERDR_PANE_ID" --source onerig --agent
   onerig --state working|blocked|idle`, and a resume command
   (`onerig --session <id>`). Small, but only of use to someone who runs herdr.
2. **`/raw` and a worker's log in a pane beside the chat** (`herdr pane split`,
   `herdr pane run`), so opening one does not suspend the chat. Same condition.
3. **"Blocked" as a state of its own.** herdr rolls "needs you" up from pane to
   tab to workspace. onerig marks a background tab that asks with `?`; the
   session list and `onerig runs` do not say which one waits for the owner.
4. **Rules for a harness's text output as data.** onerig keeps quota and
   overflow phrases in code, so a changed sentence needs a release. herdr
   updates such rules on their own. Worth it only if those phrases start
   changing often.
