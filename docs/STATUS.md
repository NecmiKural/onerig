# Status: where the work stands

Last updated 2026-12-03 (v0.2.8). Update this file in the same
commit as the work it describes, so any agent can pick up from here.

## Shipped

- onerig 0.2.8 is on crates.io (`onerig`, `onerig-core`), adding lanes
  behind a model gateway on this computer for `claude`, `codex` and
  `opencode` (steps 28 to 28d), remote control from a phone through a
  Telegram bot or a local web page (26, 26b), several accounts of one
  harness (13), token and cost totals with a cost brake, each lane's quota
  and reset time, and `smart`/`pace` routing (14a to 14c), `/raw` and
  `/raw --copass` (15, 15b), a plain-Markdown project memory (16), same-lane
  session resume after a review (18), a generic `command` harness (21),
  configuration revisions and profiles (22), `/update` on Windows (24b) and
  `doctor` naming out-of-date harness CLIs (30).
- onerig 0.2.7 added the tab
  bar and the mouse (step 27: click a tab, its `×` or `+ New`; the wheel
  scrolls; `/mouse` or `[ui] mouse = false` gives text selection back) and
  the continuation hand-over (step 29: after an attempt cut short, the next
  hand-over lists the steps it took).
- onerig 0.2.6 added tabs
  (step 25: several sessions in one screen, working at the same time, with
  `/new`, `/tab`, `/close`, `/sessions` and Ctrl-T/N/P) and the rig logo in the
  README and the chat banner (step 23b). It is the first version `/update`
  can install from an earlier one.
- onerig 0.2.5 added the chat
  screen's calm look (step 23), `/update` with a daily update check on Unix
  (step 24), the M365 lane through `pi` (step 11, run live on Windows),
  native Windows (step 10), the worker guard and plain-folder snapshots
  with `onerig undo` (step 17), project-local configuration (step 19) and a
  check before review (step 20).
- onerig 0.2.4 added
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
- copass has an `onerig` adapter (copass PR #6, merged to copass `main`),
  which labels a task the owner typed in onerig as theirs (copass PR #8).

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
| 10 | Native Windows support (design section 10a) | done: PR NecmiKural/onerig#1 merged, CI green on Linux, macOS and Windows |
| 11 | `pi` adapter and the M365 lane; the owner runs the live task on Windows | done: on 2026-12-01 a whole run through the M365 lane on Windows ended `done` (six pi tool calls, approved, committed); its capture is `tests/fixtures/pi/task.jsonl`. The run fixed two adapter faults (tool lines from `tool_execution_start`; one start per job from `agent_start`). Open: the doctor checks versions only, so an expired Claude sign-in shows only when the planner fails; in a plain folder the worker can read that folder's `.onerig/` (run logs and sessions), since it works in the folder itself |
| 12 | copass reads `from_owner` (in the copass repository) | done: copass PR NecmiKural/copass#8; a current task with `from_owner: true` (an `@lane` task) is labelled "typed by the user in onerig, not written by its planner" and stays a reply, since its text is also the run's goal and so already the prompt; only the boolean `true` counts |
| 13 | Several accounts of one harness (design docs/designs/accounts/design_draft.md draft 2, reviewed): `account = "<name>"` on `claude`, OpenAI `codex` and `opencode` lanes, the login in `<data home>/onerig/accounts/<harness>/<name>` (0700) through `CLAUDE_CONFIG_DIR`, `CODEX_HOME` or `XDG_DATA_HOME`, credentials in onerig's environment removed on account lanes, `onerig login <lane>` running the harness's own login, refused with `base_url`, quota marks shared by account, step 18 resumes checking the account | built; open: the owner's live run with two accounts, and on macOS whether Claude Code keeps one Keychain entry per account folder (if not, refuse `claude` accounts on macOS) |
| 14 | Proactive quota & reset-time telemetry in the right-hand panel (extend `QuotaReport` beyond `agy` to local Claude/Codex usage windows where observable, warning before 429s), plus a cost brake: per-run token and cost totals in the panel and `[run] max_cost_usd`; from magpie (docs/designs/inspirations/magpie.md): routing modes for a chain beside `order` (`smart`: of the lanes with quota, the one that renews soonest; `pace`), and one view of every lane's remaining quota and reset in `doctor` | split into 14a, 14b and 14c below |
| 14a | Token and cost totals and a cost brake (design docs/designs/usage/design_draft.md draft 2, reviewed): usage read from one line per harness (no double count), cost in micro-dollars, a lane `price` per million tokens winning over a reported cost, all-zero usage unknown, per-lane totals in the run state, one `JobUsage` log entry per job, a resumed session counted as a difference, totals in the panel, dashboard and plain output, chat session totals, `[run] max_cost_usd` pausing between jobs with `CostLimit` and each resume granting one more budget | built; open: the owner's live run, which also checks OpenCode's usage field names and captures one resumed job per harness |
| 14b | Each lane's remaining quota and reset time (design docs/designs/usage/quota_draft.md draft 2, reviewed): Claude's `rate_limit_event` windows (five-hour, seven-day) read from every job with no extra call, `rejected` windows as 0, overage in use keeping a lane in play; one `pool_key` (gateway, harness + account + agy quota group) for reports and exhausted marks, so no-account lanes of one harness now share a mark; every window kept in `<data home>/onerig/quota.json` (merged, unique temporary names); worker selection passes over a nearly spent lane before it fails, and a newer report with room clears its mark; the panel and `doctor` show the tightest window and its reset; planner and reviewer chains only record | built; open: the owner sees a Claude lane's window after a real job; Codex, OpenCode and pi quota sources still unknown |
| 14c | Routing modes for the worker chain (design docs/designs/usage/routing_draft.md draft 2, reviewed): `[policy] routing = "order" | "smart" | "pace"`; `smart` takes the usable lane whose tightest window resets soonest, `pace` the one with most left per hour to its reset; lanes without a usable report, then lanes on paid overage, follow in chain order; the current lane and pinned tasks are kept; the mode is logged | built; open: the owner sees `smart` choose by reset in a real run; planner and reviewer chains still keep their order |
| 15 | `/raw [<lane>]` and `onerig raw` (design docs/designs/raw/design_draft.md draft 2, reviewed): the chat screen suspends, the lane's harness runs attached in the run's worktree (or the repository or plain folder) with the next attempt's hand-over as its first message (by file path when long or, on Windows `.cmd`, quoted), with the lane's account, gateway and home environment and no guard, resuming a kept step 18 session on the same account; Ctrl-C reaches the harness, not onerig; the run is locked meanwhile and not continued afterwards; changed files and an exit line shown on return; the kept session cleared after use; phone commands queued meanwhile answered, not run | built; open: the owner opens `/raw` on a paused run, works in Claude Code and continues with `/go`; whether `opencode --prompt` sends or only fills the message |
| 15b | `/raw` through copass (design docs/designs/raw/copass_draft.md draft 2, reviewed against copass's source): `/raw --copass`, `onerig raw --copass` or `[raw] handover = "copass"` run `copass --dir <folder> --to <agent> --no-copy --exclude onerig` with `--session <last worker session>` on the same account or `--from <its harness>`, and a goal with no planner text, attached with the lane's environment; `last_worker_session` kept across pauses; a clear message when copass is missing; the tab names what copass does not use (model, program path) | built; open: the owner runs `/raw --copass` on a paused run with copass installed; copass may fail to start `.cmd` agents on Windows |
| 16 | Plain-Markdown project memory (design docs/designs/memory/design_draft.md draft 2, reviewed): `.onerig/memory.md` in the main folder, appended only (one write per entry) once per done run from the run's own records (files from each task's commit, attempts, revises, the last check) and by `/memory add` as entries of their own; the planner (runs, chat turns, `/btw`) gets the preamble and the newest entries within 12 KiB between markers, read from the main folder; workers and reviewers do not; `/memory`, `/memory edit` through `$VISUAL`/`$EDITOR`; a plain-folder worker's edit of the file is reported; `[memory] read`, `record_runs` | built; open: the owner sees an entry after a real run and the planner use a note |
| 17a | Worker guard: Claude/OpenCode deny rules, `PATH` guard (`onerig __guard`, `guard::decide`), `HarnessEvent::Blocked` shown in chat, dashboard and plain output (design 11a.1–11a.3) | done |
| 17b | Plain-folder snapshots in a private history under the data home, folder lock, `onerig undo` (design 11a.4) | done |
| 18 | Same-lane session resume after a review or a failed check (design docs/designs/continuity/design_draft.md section 3e, reviewed): adapters report the harness session id, resume flags are added to the full worker command (claude `--resume`, codex `exec resume` with the sandbox through `-c`, opencode `--session`, pi `--session`), worker sessions are saved in git-worktree runs only, the resumed prompt is short but names the task, goal and hand-over file, a `Resumed` log entry and the archived short prompt, a lost session retried cold once without spending an attempt, a pause clears the session, `[run] resume_sessions` | built; open: the owner's live run of one revise resuming on a real lane, which also captures each harness's "unknown session" output as a fixture |
| 19 | Project-local `.onerig/config.toml` replacing the global configuration, used only after the owner approves its exact content (design 5a) | done |
| 20 | A check before review: `[run] check` runs the project's tests after each worker attempt, before the reviewer (design 11b) | done |
| 21 | A generic `command` harness (design docs/designs/command/design_draft.md draft 2, reviewed): `harness = "command"` with an argv `command` run with no shell, prompt on stdin, stdout lines as text and the answer (last 256 KiB), optional `probe`, `quota_signs`, `auth_signs` and its own `idle_timeout`; `command[0]` resolved before the guard; usable as worker, planner or reviewer; no out-of-date check; a clear Windows message for an argument `cmd.exe` cannot take | built; open: the owner runs one task on a `command` lane with a tool of their choice |
| 22 | Configuration revisions and profiles (design docs/designs/profiles/design_draft.md draft 2, reviewed): a revision of the file kept before every save (`<time>-<pid>` files with sidecar summaries, newest 20 per file, no shared index); `/config history`; `/config undo` writing the revision's bytes back (comments kept) and asking `/config undo yes` when a project revision differs from the approved copy; `[profiles.<name>]` of the three chains, checked before every save; `/profile`, `/profile <name>`, `/profile save <name>`; `onerig run --profile <name>` keeping its chains in the run state for every resume path; open pickers in other tabs closed on reload; refused from the phone | built; open: the owner switches profiles and undoes a `/model` change in the chat screen |
| 23 | The chat screen's look: calm conversation with coloured speaker bars, rounded panel and input, terminal-theme colours (design 8a) | done; the owner's look in a real terminal is still to come |
| 23b | The rig logo (owner's choice, 2026-12-01): a mast and a sail on one pixel grid. `docs/assets/` holds the light and dark logo with a pixel wordmark and the square mark on its own tile; the README shows the logo through `<picture>`; the chat banner draws the same rig in half blocks, the mast in the text colour and the sail in cyan, with `▌▙` below 54 columns. Open: the status bar still shows `◈ onerig`, and design 8a still names `◈` | done |
| 24 | `/update` on Unix (design 6.8): a daily background check through `cargo search` with a `/update to install v<x>` banner line, and `/update` installing with `cargo install onerig --locked --root <root>` and reopening the same session through the hidden `--session` flag; the binary's path is read once at start; on Windows `/update` says to update by hand until step 24b | done; the owner's first real update waits for a published version newer than the one installed |
| 24b | `/update` on Windows: rename-and-copy of the running `.exe` (design 6.8): before cargo runs, onerig renames its binary to `onerig.exe.old-<pid>` and copies it back, so cargo overwrites the copy; if the move fails cargo does not run; at start onerig deletes `onerig.exe.old-*` beside it, best effort; the restart is a child process | built; open: the owner's first real `/update` on Windows, from a published version older than the newest |
| 25 | Tabs: several sessions in one screen, working at the same time, like opencode's tabs (design 6.9): `Tab` and `Screen`, `/new` and Ctrl-T, Ctrl-N/Ctrl-P and `/tab <n>`, `/close`, `/sessions`, the tab strip in the status bar, busy rules across tabs, one run at a time in a plain folder | done; the owner checks Ctrl-T, Ctrl-N and Ctrl-P in macOS Terminal and Windows Terminal |
| 26 | Remote control from a phone through a Telegram bot (owner's choice, 2026-12-02; design docs/designs/remote/design_draft.md draft 2 after a security and a readiness review): the running chat screen polls the Bot API outward (no port), `ONERIG_TELEGRAM_TOKEN` read once at start and removed from the environment, pairing with a six-digit code into `remote.toml` beside the global configuration (never written by a save, never read from a project), strict message checks, an allowlist of commands, `/go <id>` for a proposal sent in full, `@lane` only for listed lanes, a target tab, `/remote`, `/remote pair`, `/remote unpair`, `/remote off`, the status bar badge | built; the owner paired a real bot on 2026-12-03 from macOS and from Windows, and a missing token now says to quit and restart onerig with it (README: Keychain, `secret-tool` and SecretManagement recipes); `/update` hands the token to the onerig it restarts, so remote control stays on after an update. Open: the rest of the owner's live test (design 2.9). Step 26b follows |
| 26b | A local web page for remote control (design docs/designs/remote/design_draft.md section 3, reviewed): `[web] listen` limited to loopback and Tailscale addresses, served with `tiny_http` by the running chat screen, Host and Origin checks, security headers, a 16 KiB body cap, parked long polls, pairing with `/remote pair web` into a 30-day `HttpOnly` `SameSite=Strict` cookie of which only a SHA-256 is kept, the same commands and outbound as the bot, both channels at once; codes and ids from `getrandom` | built; open: the owner's live test from the phone over Tailscale (design 3.8) |
| 26c | Phone commands with a menu (owner's ask, 2026-12-03, after hermes-agent; design docs/designs/remote-commands/design_draft.md draft 3 after an architecture and security review and an implementation-readiness review): the bot's commands in Telegram's "/" menu (`setMyCommands`, scoped to the paired chat), `/help`, `/new`, `/resume`, `/model` (show, and change a role's first lane and model), `/profile`, `/update` (asks first, `/update now` installs, the reopened screen reports the result), bare menu commands answering with usage or choices, choices as inline buttons backed by typed forms and single-use offers; `/update` keeps the Telegram token across the restart | done in the slices of design section 12: 1 (the token across a restart), 2 (the command table, the menu scoped to the paired chat and set at start and on pairing, `/help`, a bare `/btw` answering with its usage; the table gains a row with each command's slice), 3 (the `Outbound` and `Accepted` enums and every user, `reply_markup`, `answer_callback_query`, `allowed_updates`, offers and their clearing, the tap path, `remote_offer`; a bare `/go` or `/tab` answers with buttons), 4 (`/new` opens a tab, `/resume` offers the ten newest sessions or opens one by id; both move the phone's target and leave the screen's tab alone), 5a (`/profile` lists the profiles as buttons and switches with the screen's undoable save, refused while anything works or the model picker is open) and 5b (`/model` shows each role's chain, offers the providers the configuration already uses and their models as buttons, and saves a role's first lane with the screen's undoable save; screen-only lanes, busy tabs and an open model picker refuse it), 6a (the restart after an update passes the old version and whether cargo failed, the reopened screen reports the result on the screen, the phone and the web page, and an update from the phone will not wait for Enter) and 6b (`/update` asks with a button, `/update now` installs and restarts after the same refusals as `/model`, and the phone hears "updating…" before the screen closes, the screen giving the sender at most 60 looks 50 ms apart; mutation gate passed on every changed line) done; next: the owner's live check (design section 10) |
| 26d | One Telegram topic, one session (owner's choice, 2026-12-03: topics in the private chat with the bot, not a group; Bot API 9.3, 9.4 and 10.5): `/remote topics on`, a topic the owner creates opens a tab and session, each tab answers in its own topic, `/new` and `/resume` give a session its topic, a deleted topic falls back to the chat (design section 11, draft 3 after an implementation-readiness review: bot results on a `BotEvent` channel, answers into the incoming thread, offers one per thread, a checked map file, a failed threaded send retried outside topics) | designed, after 26c; first probe with the real bot that the chat outside topics stays usable and what a send into a deleted topic returns (design 11.9 step 0), then build in three parts (12) |
| 26e | Remote control from Discord (owner's idea, 2026-12-03; docs/designs/discord/concepts_brief.md): a private "onerig" category on the owner's server where each channel is a session, made by the owner or the bot; a DM works like the Telegram chat without topics; Telegram and Discord at the same time; a channel deleted or moved out of the category ends its mapping; the Gateway WebSocket opened outward, so still no port | brief only; draft after 26c and 26d |
| 27 | The tab bar and the mouse (design 6.10): the tabs on their own top row, always shown, with a `×` on every tab and `+ New` at the end; a click switches, closes or opens a tab, the wheel scrolls the conversation, and `/mouse` or `[ui] mouse = false` turns mouse reporting off so the terminal selects text again | done; the owner checks clicks and text selection in macOS Terminal and Windows Terminal |
| 28 | Gateway lanes, first the `claude` harness: a lane may sit behind a model gateway on this computer (magpie, LiteLLM…) by `base_url`, so model and account changes inside it keep the conversation (design docs/designs/continuity/design_draft.md section 3) | built: `base_url` on a `claude` lane (a gateway on this computer only: `127.0.0.1`, `localhost` or `[::1]`; a trailing `/v1` dropped), the job sets `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN=onerig` and `ANTHROPIC_DEFAULT_HAIKU_MODEL`, the probe skips `auth status`, save, the `/model` picker and the project summary keep or show `base_url`, and exhausting one gateway lane marks every lane on the same `base_url`. Open: the owner's live run through magpie (design 3.5), which also gives the failure fixture |
| 28b | `codex` behind a gateway (design section 3b): `provider = "gateway"` with a loopback `base_url` kept ending in `/v1`, its own `CODEX_HOME` config naming the gateway with the fixed key in `ONERIG_GATEWAY_KEY`, the schema in the prompt, a probe without a key check, picker edits that keep the gateway; shared pools now key on `base_url` and model | built; open: the owner's live run through magpie (design 3b.5) |
| 28c | `opencode` behind a gateway (design section 3c): a loopback `base_url` on an `opencode` lane kept ending in `/v1`, an `onerig-gateway` provider through `@ai-sdk/openai-compatible` in `OPENCODE_CONFIG_CONTENT` for every role, with `enabled_providers` and `small_model` so a project's own `opencode.json` cannot send work elsewhere, `-m onerig-gateway/<model>`, a probe of `--version` alone, a `#` variant refused, and the picker opening on the typed model name | built; open: the owner's live run through magpie (design 3c.5), which also shows whether OpenCode fetches `@ai-sdk/openai-compatible` from npm |
| 28d | LiteLLM behind gateway lanes (owner's ask, 2026-12-02). Checked against a real LiteLLM proxy with mock responses: the Messages, Responses and Chat Completions endpoints all answer; a budget overrun is HTTP 422 `budget_exceeded` ("Budget has been exceeded!"), a rate limit 429 `rate_limit_error`, a wrong key 401 "Invalid proxy server token"; current LiteLLM refuses to start without a master key | budget overruns, LiteLLM rate limits and its auth errors are now classified by all four adapters; open: a key for the gateway (`key_env`), which waits for the owner's decision, and the README examples |
| 28e | Help for gateways onerig does not run (owner's choice, 2026-12-03: onerig never installs or starts magpie or LiteLLM): `doctor` checks that something answers at each gateway lane's loopback address (a connection only, no model call) and, when nothing does, says how to start magpie or LiteLLM; the README gains step-by-step magpie and LiteLLM examples with their onerig lanes | to do, after 31a |
| 29 | Continuation hand-over: after an attempt cut short (quota, time-out, failure, interruption), the next hand-over lists the steps that attempt took; an attempt without output no longer erases the earlier one's steps and text (design docs/designs/continuity/design_draft.md section 2) | done |
| 30 | `doctor` says when a harness CLI has a newer version and how to update it the way it was installed (from magpie; design docs/designs/doctor-updates/design_draft.md): the method and npm package are read from the binary's canonical path and from a small shim's content (npm, pnpm, bun, Homebrew formula with its tap from the receipt, cask, Claude Code's and OpenCode's installers), the latest version from `npm view` or `brew info` run from the home directory on threads with a 10 s limit, `claude` and `opencode` said to update themselves, `agy` never asked; off with `ONERIG_NO_UPDATE_CHECK`; the exit code is unchanged | built; open: the owner runs `onerig doctor` on their computer to see a correct line for each installed harness |
| 31 | An onerig gateway of our own: a separate, optional companion (its own crate and binary, "an onerig plugin") that speaks the model APIs and works with onerig's lanes, so the core still never calls a model API (owner's idea, 2026-12-02; docs/designs/inspirations/magpie.md) | designed: docs/designs/gateway/design_draft.md draft 2, after one independent review (31a `onerig-gateway`: loopback only, a token file and a lasting endpoint record, the three APIs passed through byte for byte except `model`, fail-over before the first event, clean stream endings, key and member states, `x-should-retry` for a group that is out, status file and log; 31b onerig reads the status for selection, panel and `doctor`, and `onerig gateway`; 31c mixed vendors; 31d translation). The owner's decisions are in section 13: token file, one vendor per group first, DeepSeek for the live run, the name `onerig-gateway`. 31a in progress: onerig's side is built (`onerig_core::gateway`: the shared data home, the endpoint record, the status file, `is_ours` and the token for our lanes; the `claude`, `codex` and `opencode` adapters send it, `/raw` too, and any other gateway still gets `onerig`). The `onerig-gateway` crate exists: `gateway.toml` is read and checked (section 3), `onerig-gateway check` prints the lanes to paste, and the token is made 0600 in a 0700 folder. `onerig-gateway serve` answers on loopback: it checks Host, Origin, the token, Content-Length (411, 413 at 32 MiB) and the in-flight cap (503 above 32) before it reads a body, routes the three APIs by path, finds the group by `model`, sends the body on byte for byte with only `model` changed to the first member that has its key, passes on a short list of headers each way, follows no redirect, and copies event streams through chunk by chunk as they arrive. A stream is held back until its first event that is not a ping (or 64 KiB): a stream that ends before one is a 502 in the endpoint's shape, a first event that is an error is recognised (passed on until fail-over comes), a stream cut before the API's last event, or idle past the read limit, gets that API's error event and a clean chunked end, and a harness that leaves closes the upstream connection. The parts of fail-over are written but not yet wired in: what each upstream answer means for its key and member (section 4.4's table, with `retry-after` and the Anthropic and OpenAI reset headers), the key and member states, and the answers for a group that is out (4.5). Next: wiring the fail-over loop into `serve`, then conversation stickiness |

Explicit non-goals kept out of scope: Electron GUI, embedded browser, mobile companion app, or cloud relay — `onerig` stays a single lightweight Rust binary.

## Next: step 17b, then 19, 10 and 11

Order agreed with the owner on 2026-11-30: everything that can be done
before the Windows session, then a prompt for an agent on the owner's
Windows computer (clone, build, run the M365 lane through pi and the proxy
on port 4141, then delete the clone).

1. ~~17b~~ done: `Git::shadow`, a private history in
   `<data home>/onerig/shadow/<folder>-<hash>/` with an isolated git
   identity and configuration, a folder lock, the home/size/nested-repository
   refusals, `shadow_branch` and `shadow_start` in the state (format 1),
   `Machine` owning its `Git`, and `onerig undo`.
2. ~~19~~ done: project-local `.onerig/config.toml`, approved by the
   owner at a terminal; exact content kept under the data home.
3. ~~10~~ built (PR #1): Windows code behind `cfg`, checked by a
   `windows-latest` CI job; `.cmd` guard scripts calling `onerig __guard`.
4. ~~11~~ done: the `pi` adapter and the M365 lane; the live task ran on
   Windows on 2026-12-01 and ended `done`.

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
