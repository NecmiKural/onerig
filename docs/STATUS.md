# Status: where the work stands

Last updated 2026-11-30 (for v0.2.4). Update this file in the same
commit as the work it describes, so any agent can pick up from here.

## Shipped

- onerig 0.2.4 is on crates.io (`onerig`, `onerig-core`), adding
  `harness = "opencode"` (OpenCode Go / CLI support + live `/model`
  discovery) and standalone subagent isolation for Claude Code jobs.
  Also includes 0.2.3 features: non-git directory support (works in plain folders as well as git
  worktrees), unified ordered failover chains for all roles (`planner`,
  `reviewer`, `worker`), OpenAI + DeepSeek providers in Codex, the chat screen
  with `/model` picker, Claude thinking levels (`low`..`max`) and `ultracode`,
  Antigravity `handover`/`direct` mode toggle, `/` command autocomplete,
  terminal resize redraw, and the Ouroboros startup banner.
- Build steps 0 to 5 of `docs/designs/design_draft.md`: plan with Claude
  Code, work with DeepSeek through Codex or with `agy` (manual hand-over by
  default, `direct` opt-in), review with Claude Code, commit; pause and
  resume; the dashboard screen; `onerig doctor`.
- copass has an `onerig` adapter (copass PR #6, merged to copass `main`).

## In progress: the chat screen

Design: `docs/designs/chat/design_draft.md` (draft 2, reviewed by five
independent reviewers). The owner's decisions: `docs/designs/chat/concepts_brief.md`.

| Step | What | State |
|------|------|-------|
| 6 | `Task.lane`, `Task.from_owner`, lane pinning, origin lines in every prompt, start a run from an approved plan on a base ref | done, `f0c3269` |
| 7 | `Halt` (quit and per-action stop), `Send` runners | done, `f43234b` |
| 7b | Flexible role assignment, `codex` `provider` (`deepseek`/`openai`), `opus` planner default, role-aware `claude`/`codex`/`agy` adapters, catalog, `config::to_toml` & `config::save` | done, `5585a67` |
| 8 | Planner turn: answer schema and parser, prompt with the conversation, session files, transcript, session lock | done, `b6be8c1` |
| 9 | Chat screen: input, conversation, panel, commands, `/btw`, `/model` picker, `--continue` | done |
| 10 | Native Windows support (design section 10a) | **next** |
| 11 | `pi` adapter and the M365 lane; the owner runs the live task on Windows | to do |
| 12 | copass reads `from_owner` (in the copass repository) | to do |
| 13 | Multi-account isolation per provider (`profile` / isolated home directories so multiple accounts of the same harness can sit in one failover chain without signing out) | to do |
| 14 | Proactive quota & reset-time telemetry in the right-hand panel (extend `QuotaReport` beyond `agy` to local Claude/Codex usage windows where observable, warning before 429s) | to do |
| 15 | One-command Chat ↔ Raw CLI handover (launch/attach a raw interactive harness CLI in the run workspace with the hand-over context or `copass` handoff instead of manual copy/paste) | to do |
| 16 | Plain-Markdown project memory (`.onerig/memory.md`, human-readable and editable across sessions without a database or daemon) | to do |
| 17 | Default-safe destructive command guard across harnesses (deny `git push`, `git reset --hard`, `git clean -f`, `rm -rf`, `sudo` inside worker runs, especially for non-git workspaces) | to do |
| 18 | Same-lane session resume on reviewer `revise` attempts (`--session` / `-c` continuation when revising on the same lane instead of starting cold) | to do |

Explicit non-goals kept out of scope: Electron GUI, embedded browser, mobile companion app, or cloud relay — `onerig` stays a single lightweight Rust binary.

## Next: step 10, concretely

1. **Native Windows support (`docs/designs/chat/design_draft.md` §10a)**:
   - Isolate POSIX/Windows platform specifics (`process.rs` process groups / Job objects, `store.rs` file locking, signal handling in `crates/onerig/src/main.rs`) under `#[cfg(unix)]` / `#[cfg(windows)]`.
   - Ensure `XDG_CONFIG_HOME` / `LOCALAPPDATA` / `APPDATA` resolution, binary invocation (`.cmd`/`.exe`), and path handling pass cleanly under Windows targets.

## Rules for whoever continues

- Test first; keep `cargo test --workspace` green at every commit.
- Gates before each commit (PATH needs rustup and cargo):
  ```text
  export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
  cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
  crapper --changed   # CRAP below 10 for non-test functions
  dryer --changed     # no duplicate candidates
  ```
  Mutation testing mutates files in place, so run it in a copy:
  ```text
  rsync -a --delete --exclude target --exclude .metrics ./ target/mut/
  cd target/mut && export PYTHONPATH="$HOME/.local/share/uv/tools/crapper/lib/python3.13/site-packages"
  crapper >/dev/null; mutator crates/onerig-core/src/<file>.rs
  ```
  Known equivalent mutant: `run/execute.rs` streak reset (`0 -> 1`) after a
  non-retry failure; the next attempt resets the streak anyway.
- Commit messages: conventional (`feat:`, `fix:`, `docs:` ...), with a body
  that says why. **No attribution lines**: no `Co-Authored-By`, no
  "Generated with". Push to `main` as work lands.
- Code, comments and docs in English. The owner reads replies in Turkish.
- Never run a live `agy` direct task or an M365 task without the owner's
  explicit go-ahead for that run. Never print, store or ask for secrets;
  `DEEPSEEK_API_KEY` comes from the owner's shell.
- Throwaway work (toy repositories, mutation copies) goes under `target/`,
  which git ignores.
- Publishing: bump `version` in the root `Cargo.toml` and the `onerig-core`
  dependency version in `crates/onerig/Cargo.toml`, commit, then
  `cargo publish --workspace` (the owner's crates.io login is on the
  machine). If a dry run compiles against a stale `onerig-core`, run
  `cargo clean -p onerig-core` and retry.
