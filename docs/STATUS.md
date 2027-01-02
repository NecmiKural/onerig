# Status: where the work stands

Last updated 2026-12-27 (v0.2.68). Update this file in the same
commit as the work it describes, so any agent can pick up from here.

## Unreleased

- Keepalive-aware and wait-aware idle timeouts (row 76, 2027-01-02):
  `onerig-gateway` now separates stream progress from SSE keepalives
  (`event: ping`, `: keepalive` comment lines, and blank-only events) via
  `sse::Feed` and `StreamWatch` on a bounded `ThreadedReader`: keepalives
  never reset the hung-stream `idle` timer during `hold_first` or
  `copy_rest`, and once a keepalive has been seen on a stream total wire
  silence trips a shorter `Limits::dead_socket` (default 60 s, capped at
  `idle`). In `onerig-core`, `process::IdlePause` / `IdleClock` and
  `HarnessRunner::with_idle_pause` suspend and reset the idle timer (while
  leaving `total` job timeout unconditional) across blocking `LeadTools`
  calls (`wait`, `ask_owner`, `ask_project`, `delegate_in`, `second_opinion`),
  removing the `ask_seconds + 60` inflation from `lead::turn::idle_limit` and
  wiring `tools.idle_pause()` into `Lanes::with_idle_pause` in
  `chat/lead_mode.rs`.

- Cross-platform TCP listener fixture isolation (2027-01-02 NZDT):
  [run 53223419094](https://github.com/NecmiKural/onerig/actions/runs/53223419094)
  failed on Ubuntu in `lead::link::tests::a_tcp_link_is_listening_only_while_its_listener_answers`
  at the post-drop `!endpoint.listening()` assertion (1508/1509 core tests
  passed). The earlier macOS failure in run 53192875681 was a different
  test, `a_dead_socket_file_is_replaced`, which passed on Ubuntu and macOS
  in the new run. Both failures are consistent with listener lifetime
  races, not an OS-specific protocol failure. The previous raw-fork test
  was removed, but subprocess creation can still transiently carry
  close-on-exec descriptors before exec; a TCP listener inherited by a
  child remains reachable after the parent's close (reproduced with a
  controlled loopback fork/exit experiment, not a trace of the CI race).
  The TCP test now re-execs itself alone, drains the actual connect probe,
  and holds an established connection across listener shutdown so the
  port is not simply abandoned. It still checks live and dead endpoints.
  It and the gateway diagnostic test use the local port of an established
  client connection as a reserved non-listening endpoint rather than a
  guessed/free port. No production code, new dependencies, sleeps,
  test ignores, workflow or version changes. Local Rust 1.101.0: both
  focused tests passed 100 times each (8 concurrent processes); fmt,
  workspace Clippy and four release-note tests passed. Core parallel suite
  passed both TCP tests, 1494 passed / 15 failed from the known cloud
  Unix-socket and process-group limitations; full supported-platform CI
  remains authoritative. Registry index independently verified all three
  crates already published at 0.2.75 and 0.2.76 (both unyanked); releases
  `0367ce7` and `8e7efc3` are ancestors of d12afd0. The existing automatic
  release workflow targets 0.2.77 after the new push's test succeeds.

- Pull-on-demand literal history search and bounded range reads across
  `.onerig/sessions/` and `.onerig/runs/` (row 73, fully built; slices 1-3):
  `onerig-core::history` (literal substring search, never regex or embeddings,
  no new dependencies, `nofollow` file safety, Unicode-safe case-insensitive
  matching, bounded range reads), `search_history` and `read_history` lead MCP
  tools (strict schemas and unknown-field refusal, explicit clamp reporting,
  Claude and Codex lead allowlists), and the `onerig search` CLI subcommand
  (text or `--json`, explicit clamp footers).
- Strict unknown-field refusal and explicit clamp reporting on lead MCP tool
  calls (row 75, fully built): lead tool schemas with `additionalProperties:
  false` reject unknown fields before the backend runs, lead parsers refuse
  unknown fields and non-integer `seconds`, `wait`'s schema default is bounded
  by `wait_max`, `mcp_cmd` passes invalid `seconds` through so the screen can
  refuse it, and tool results explicitly report `clamped` values for `seconds`,
  `diffstat`, `diff`, and `task_diff`.
- Stuck-worker loop guard (row 72): stops wedged worker jobs early after 20
  consecutive identical tool calls (using normalized JSON tool inputs when
  present, ignoring volatile timing keys, and skipping leads, planners,
  reviewers and alternating edit-test loops) or 16 KiB of periodic repeating
  output or tool arguments (period 1-256 bytes), killing the process group
  cleanly without setting the owner's `Halt` so normal retry/fallback and raw
  logging take over.
- Release 0.2.75 recovery (2027-01-02 NZDT): the failed macOS CI
  [run 53192875681](https://github.com/NecmiKural/onerig/actions/runs/53192875681)
  had one failed test, `lead::link::tests::a_dead_socket_file_is_replaced`:
  `Listener::bind` returned `InUse` after the test dropped its listener.
  The parallel record-lock test used a raw fork, inheriting all open socket
  descriptors until a close loop finished (a race already noted in step
  46). The record-lock holder now re-execs the exact test in a separate
  process and signals only after acquiring the lock; the stale-socket test
  now creates its fixture in a real exited process and proves the socket
  is stale, rebinds at the same path, generates a fresh token and removes
  both files on close. Live-link refusal remains unchanged. No production
  code, test exclusions, CI gate or version change. The registry index
  confirmed core and CLI 0.2.75 already present, gateway at 0.2.74 before
  this fix. Local Rust 1.101.0: fmt, workspace clippy, release-note tests
  and the focused record-lock test passed;
  the core suite compiled, 1454 passed and 15 failed in the cloud sandbox
  (socket and process-group permissions), including stale bind failing with
  EPERM rather than InUse. Real macOS/Unix socket validation must come from
  the unchanged three-platform CI; release workflow will recover the
  partial publication after a green push.
- `diff(task_id, path?)` lead MCP tool (step 46, slice 2): read-only
  inspection of a committed delegated task's diffstat and patch (bounded to
  32 KiB, optional safe relative `path` filter, `hint` on full-diff
  truncation, no mutation of task state).
- Lead lane-switch and cold-restart hand-over (step 46, slice 3): a cold
  lead start (first turn, lane or account switch, cleared session, or a same
  lane cold retry) gets a bounded hand-over from `lead::handover` with grouped
  activity, earlier task details and partial output; prompts are built per lane
  attempt, `lead.json` saves the newest 40 tool steps, a resumed lane that hits
  `ContextOverflow` retries the same lane once cold, and cold lead starts also
  receive the project memory.
- `huggingface/funes` evaluated as an inspiration (2026-12-31;
  `docs/designs/inspirations/funes.md`, read at `5cdc424`, nothing built or
  run): its Lance/Arrow/embedding stack stays out of onerig while already
  working externally via MCP, and the note records pull-on-demand literal
  history search (row 73), an `onerig` -> `.funes.jsonl` exporter (row 74),
  strict MCP unknown-field refusal and clamp reporting (row 75), `oneline`
  index hits before drill-down, fail-closed secret scanning with re-scan after
  redaction, and release build profile notes.
- Lead tool lines and question resolutions mirror quietly to Telegram and the
  web page (step 46, slice 2): `HostEvent::ToolLine` (skipping the waiting
  `lead → ask_owner "…"` line that `HostEvent::Question` immediately follows
  with the full prompt and buttons), `answer_question`, `decline_question`, and
  cross-project `ask_project` / `delegate_in` lines are sent silently to the
  tab's Telegram chat/topic and pushed to `WebState` for the web page and
  desktop window.
- `yetone/alma` evaluated as an inspiration (2026-12-29;
  `docs/designs/inspirations/alma.md`, read at `c13b11b`, nothing built or
  run): neither its multi-language monorepo nor its `herdr`-wrapping desktop
  app fits onerig, but the note captures passive Codex quota reading from local
  session logs (row 71), stuck-worker repeated-tool-call and runaway-argument
  guards (row 72), keepalive/wait-aware idle timeouts, "Needs you" grouping and
  keyed questions, non-overloaded sync events, ancestor `AGENTS.md` lookup, and
  a closed-vocabulary local footprint ledger.
- Long pastes collapse in the chat screen input (step 44): pasting 6 or more
  lines or more than 400 characters inserts a `[Pasted text #N +M lines]` (or
  `chars`) token in the input while keeping the full text to expand on Enter
  before `without_hidden` runs. Plain Backspace deletes the whole token,
  `replace_range` prunes removed paste tokens without touching image
  attachments, `submit_text` leaves TUI pastes alone, and clearing or history
  navigation drops them.
- `delegate_in` cross-project lead MCP tool (cross-project design slice 3):
  `delegate_in(project, title, instructions, acceptance, lane?, branch?,
  seconds?)` opens or reuses an idle tab in another registered project,
  runs one reviewed worker task there with `review_other_model = true`, and
  returns the finished `TaskOutcome`. Counts against the message's delegation
  limit (refunded if the task could not start), refuses the asking tab's own
  repository, busy tabs, or unknown projects, and leaves the target run running
  on timeout.
- `status` and `second_opinion` lead MCP tools (step 46, slice 2): `status()`
  reports the session mode, lead chain, remaining delegations, tasks (without
  `summary`/`diffstat`), and every lane's roles, status, quota, and budget;
  `second_opinion(question, task_id?, lane?, stance?)` asks a read-only
  reviewer lane on a different vendor than the lead (with optional `for`,
  `against`, or `neutral` stance and optional committed task diff context)
  without editing files or changing task state.
- `/clean [yes]` on the chat screen, Telegram, and the web page (step 64):
  scans and removes worktrees of finished runs on a background thread using
  `cleanup::leftovers` and `cleanup::remove`, re-scanning after `/clean yes`
  so only previously listed worktrees that are still safe to delete are removed.
  Telegram offers a confirmation button when worktrees can go.
- Multi-line message input on the web page (step 44): the prompt box is now an
  auto-growing `<textarea>` (capped at 168 px) where plain Enter submits (unless
  composing) and Shift+Enter adds a new line, drafts keep their height across tab
  switches, global keyboard shortcuts ignore typing in `<textarea>`, and mobile
  keeps it at 16 px so iOS does not zoom.
- Photos and image files sent to the Telegram bot are saved and attached (step
  44): `message.photo` (largest size) and `message.document` (`image/png`,
  `image/jpeg`, `image/gif` or `image/webp`) are fetched via `getFile` with a
  safe-path check and a 10 MB cap, checked by signature through
  `attachments::save`, kept in `.onerig/attachments/<session>/`, and dispatched
  with their caption (or a default reference line) in plain chat and topic mode.
  Raw-session declines and misrouted topics refuse before downloading.
- A lane's own keys are settings too (step 52): `/settings lanes.<lane>` on the
  screen and the phone lists `budget`, `price`, `idle_timeout`, `account`,
  `base_url`, `quota_group`, `bin` and a `command` lane's keys, where its harness
  takes them (`config::key_applies`), and the web page folds them under the
  lane's name. A budget is written `usd=5 per=day`. A session with models of its
  own (`models.toml`) now takes the lane's budget, idle limit and, for the same
  model, price from `config.toml`; before, a budget set there did not reach it.
- `remote.toml` from the screen (step 52; `chat/remote_web.rs`): `/remote web
  <address> [<host name>…]` serves the page at once and after every restart,
  `/remote web off` ends that, and `/remote lanes <lane>…|none` says which lanes
  `@<lane>` may start from the phone. The phone has none of the three, since the
  list is its limit. `/remote` shows the open lanes.
- `onerig doctor` names a gateway on this computer that takes no connection
  (step 28e; `gateway::silent_gateways`): the address, the lanes that use it and
  how to start magpie or LiteLLM, by the port. It opens a connection and sends
  nothing. The README has a section on lanes behind magpie, LiteLLM and
  `onerig-gateway`. Its magpie and LiteLLM commands come from the two projects'
  own documents and source of 2026-12-27; neither was run here.
- A lane can have a budget (step 50; `budget.rs`, design
  `docs/designs/usage/design_draft.md` section 8): `budget = { usd = 5, per =
  "day" }` or `{ tokens = 2000000, per = "week" }`. `Lanes` counts every job's
  usage in `budget.json` under the data home and refuses the next one once the
  budget is reached, as a quota failure, so all four chains go on with their next
  lane. A spent budget stops that lane only, not the others on its login, and
  leaves no mark in the run, so raising it counts at once. A damaged
  `budget.json` stops the lanes that have a budget. Shown in the panel, `/usage`,
  the web page and `onerig doctor`. Tested with fake lanes, not with a real one.
- `/queue <message>` lines up work behind what a tab is doing and `/mute
  [<time>|off]` lets a tab's messages reach the phone without a sound (step 41;
  `chat/queue_cmd.rs`), on the screen, from Telegram and from the web page. Words
  sent to a busy tab still steer it; a queued message never does and gets a turn
  of its own. The queue waits while a plan waits for `/go` and after a failure or
  a pause, `/stop` drops it, and `/update` refuses while one is not empty, since
  it lives in memory. A command cannot be queued.
- `/diff [<task>]` and `/usage` from the phone (step 40): the files the run
  changed with their line counts, never the patch, and the tokens, cost and
  quotas the terminal's panel shows. In a topic they answer for its session; in
  one without a session they open none. The web page had both since 2026-12-23.
- Telegram stays silent for the steps on the way (step 39): the progress line,
  "Working on it.", a run's start, the reviewer's verdict, a plan approved by
  itself and a delegated task's commit are sent with `disable_notification`. An
  answer, a question, a proposal, a command's reply, a pause, a failure and a
  finished run still ring, and a message that joins both kinds rings. The
  progress line edited in place and the typing indicator were already there. No
  setting brings the sound back. Tested against a fake Telegram, not a phone.
- On Linux a program that was just written is started even when another thread
  still holds it open ("Text file busy"): `process::when_not_busy` waits that
  one error out for a second, for jobs, `/update`'s cargo, `onerig raw`, `onerig
  login` and `onerig gateway`. It made a test fail in CI and stopped a release;
  the update tests failed in 2 of 208 rounds before and in none of 227 after.
- `onerig doctor` adds "newer than the <version> onerig was checked with" to a
  harness's line (step 69). A note only: the lane stays ready. The versions are
  in `harness_update::CHECKED_WITH`, each from a try this file or a design
  records: a real job for claude 2.1.346 and pi 1.5.0, recorded output for cline,
  copilot, freehand and goose, a scripted model for opencode 2.6.6, and commands
  without a model call for codex 0.179.0 and agy 1.5.24.
- Hidden characters are taken out of what the owner sends, and onerig says how
  many (step 65): control codes, zero width spaces, direction marks and
  overrides, tags and rare variation selectors, which can spell an instruction
  that an agent reads and the owner does not see. It covers the screen, the
  phone, the web page and `onerig run`; the joiners of emoji and of Persian or
  Hindi words stay. `session::without_hidden` is the one list, and titles use
  it too.
- `onerig clean` removes the worktrees finished runs left behind (step 64;
  `docs/designs/cleanup/design_draft.md`). It lists what goes and what stays with
  the reason, then asks; the latest run, an unfinished or used one, uncommitted
  or untracked files and commits on no branch stay, and so does every branch. A
  test found that git deletes untracked files when `status.showUntrackedFiles` is
  `no`; onerig's removals now set it back for the call. Tried on Windows with
  two scripted runs. Not tried: a big repository.
- The computer stays awake while a run works or a planner or lead answers (step
  63; `docs/designs/awake/design_draft.md`): `SetThreadExecutionState` on Windows,
  `caffeinate` on macOS, `systemd-inhibit` on Linux, ended with the work and with
  a killed onerig. `onerig doctor` says when the system refuses. Tests: Windows
  is asked what the thread requested, on macOS `pmset` lists the helper, and end
  to end a stand-in helper starts once and dies with onerig; all passed in CI.
  Not tried: a computer left alone past its sleep time, and a Linux desktop (WSL
  refuses the request; there the doctor's line is what was seen).
- `/update` renews the desktop window too, and there are packages for Linux on
  ARM (step 61; `docs/designs/packages/design_draft.md`). A downloaded onerig
  fetches `onerig-desktop-<target>` when the window lies beside it; a release
  without the window renews onerig alone. Tried on 2026-12-23 with builds that
  called themselves 0.2.61 against the real 0.2.63: on Windows with the window
  open, and on Ubuntu 22.04; both windows were then the released file. 0.2.64
  was the first release with it: all ten packages built, onerig started on the ARM
  runner, and the published 0.2.63 on Windows found 0.2.64 and updated itself. Not
  tried: the window on ARM. An onerig of 0.2.63 renews itself alone once more,
  since the older code does the first update.
- `/update` for a downloaded onerig (step 61; `docs/designs/packages/design_draft.md`,
  section 3). `package.sh` builds with `ONERIG_DOWNLOAD=<target>`, so a download
  knows what it is; it looks for a newer version where `releases/latest` leads,
  and `/update` downloads that archive, checks its sum, starts the new program
  once and only then renames it over the old one, the gateway beside it too. No
  cargo and no new dependency: the system's `tar` unpacks. Tried on 2026-12-23
  with builds that called themselves 0.2.61: on Windows and Ubuntu 22.04, without
  cargo on the `PATH`, each found 0.2.62, replaced itself with the real release
  and reopened its session; in a folder it may not write to it said so, downloaded
  nothing and reopened. Not tried: macOS, and an update asked for by the phone.
  0.2.62 itself has no mark and is refused as before.
- Downloads and version notes with every release (step 61;
  `docs/designs/packages/design_draft.md`). After the crates are out, `release`
  calls the new `.github/workflows/packages.yml`: onerig with its gateway, and the
  desktop window, for macOS (Apple Silicon and Intel), Windows x64 and Linux x64,
  in a GitHub Release with `SHA256SUMS` and notes made from the commits since the
  release before. File names carry no version, so the README's links stay.
  `package.sh` and `release_notes.py` in `.github/scripts/` do the work; `test`
  runs the tests of the second one. Tried here: both packages on Windows (neither
  needs a Microsoft runtime) and on Ubuntu 22.04 (glibc 2.35), where the window
  also opened, under WSL. 0.2.62 was the first release with it (2026-12-23): all
  eight packages built, every README link gave the file its checksum names, and
  the downloaded Windows and Linux programs started. onerig started on the Apple
  Silicon runner. Not tried: the window on a Mac, anything on an Intel Mac, and a
  failed release made up for by hand. Nothing is signed.
- A desktop window on Rune (step 60; `docs/designs/desktop/design_draft.md`):
  `onerig-desktop`, a package of its own in `desktop/`, outside the workspace,
  so `onerig` stays free of a GUI and the workspace's build does not grow. It is
  a second client of the web page's routes with the page's pairing, so no crate
  changed; a change to `/events`, `/diff`, `/send` or `/pair` now has two
  readers. Sessions, feed or diff, prompt, agents, cost, approve and stop; keys
  and look as on the page. The session is kept in the system's credential store.
  Tried on Windows against a real `onerig` with scripted lanes: code, message,
  plan approved with the button, file written, diff, and the window opened again
  without a code. Tests: 27 in `desktop/`, with real key presses and clicks and
  no screen; the two network threads run against a small socket server.
  `.github/workflows/desktop.yml` checks it on three systems, apart from `test`,
  so it holds up no release. A route that changes on one side only breaks a test:
  `the_desktop_window_is_answered_as_its_fixtures_say` here and
  `the_window_asks_and_reads_what_onerig_is_tested_with` in `desktop/` read the
  same examples (`crates/onerig/tests/fixtures/window/`). Its steps
  pass on Windows and Ubuntu here; macOS is first tried by the workflow itself.
  Not tried: a visible window on macOS, a real harness.
- The web page looks and works like a terminal (owner, 2026-12-23: "çok cool,
  pratik, hacker vari"; `docs/designs/village.md`, "The look"). Dark, monospace
  panes with their title on the border; one-letter keys shown on the buttons;
  the village at night, where only a working agent's windows are lit; and on a
  wide screen no page scroll, so the prompt never leaves the screen. The tab's
  title counts the sessions that wait. Selecting a session brings its whole
  hamlet into the map, not only its hall. Looked at in a browser with made-up
  sessions at 1440, 1280, 1024 and 375 px. Tests:
  `the ground is dark, so only a working agent's window shines`, and
  `the_page_avoids_markup_sinks_and_inline_handlers` now also refuses a key on
  Approve and Stop. Not tried: Safari and Firefox, a real phone.
  `docs/assets/village-375*.png` still show the old look; nothing links them.
- The web page grows (steps 40, 44 and 52, web side; owner's choice,
  2026-12-23, before the Rune desktop): the run's diff, the run's and the
  session's tokens and cost, images with a message, and a settings form.
  `docs/designs/remote/design_draft.md` section 3.4 has the routes.
  `/settings [<key> [<value>|default]]` is new on the screen and the phone too.
  Its table is `onerig-core/src/settings.rs`: `all` lists 25 plain settings, and
  `change` edits the file's own TOML and parses it again, so a value is refused
  in the parser's words. `/diff` and the page share `report_cmd::run_diff`, and
  a tab's own run now goes before the folder's latest. A paired device can
  therefore set commands that run on the computer (`run.check`,
  `worktree.on_create`); the README says so. Looked at in a browser over the
  real chat screen with the fake harness, at desktop and phone width. Not
  tried: a real phone over Tailscale, and a real harness reading an image sent
  from the page. Gates: fmt, clippy, the page's own tests, and the workspace
  tests, where three tests that give a scripted session 10 to 30 seconds ran out
  of time in a full run on this loaded Windows machine and passed on their own;
  no new dryer pair; no new function at CRAP 10 or more (`route` and
  `dispatch_with_args`, over it before, are longer).
- goose as a worker harness (step 67; `docs/designs/goose/design_draft.md`):
  `harness = "goose"` drives `goose run -i - -q --output-format stream-json
  --provider <p> --model <m>` with the prompt on stdin, parsed from output
  recorded with 1.64.0 against a scripted local endpoint
  (`crates/onerig-core/tests/fixtures/goose/`; no real model was called).
  `model` is `<provider>/<model>`; `bin`, `account` (`GOOSE_PATH_ROOT`, with
  `GOOSE_DISABLE_KEYRING=1`; `onerig login` runs `goose configure`), `effort`,
  `idle_timeout` and `price` apply. Worker only. onerig names the session, so a
  retry resumes it, and since the stream never says the name, the adapter
  reports it through the new `Adapter::finish`, which the runner asks once the
  process has ended. A spent balance (`creditsExhausted`) is a quota failure
  though goose exits 0. `/raw` opens goose's own screen; with copass, onerig
  names the agent instead of the session, which copass knows by another id.
  Checked end to end with the real CLI on the scripted endpoint, on Windows: a
  scripted plan, the goose worker, a scripted "revise", the resumed session, an
  approval and the commit; spent credits pause the run; and a job stopped by its
  idle limit during a command leaves no goose or command process behind. Tests:
  16 in `adapter/goose.rs`, `what_the_adapter_gives_at_the_end_comes_after_the_stream_however_it_ended`,
  the four `cline_and_goose_*` in `config.rs`, and goose rows in the login,
  `/raw`, copass, picker and gateway tests. Gates: fmt, clippy, the workspace
  tests, no dryer pair, no function of `goose.rs` above CRAP 6, and 16 mutants
  by hand in a copy, all killed. `adapter_for` and `HarnessKind::name`, over 10
  before, are one arm longer. Not tried: a real model, goose's screen in a real
  terminal, and goose itself on macOS or Linux.
- A model's own weekly limit takes out only the lanes on that model (step 68).
  A rejected `seven_day_opus` marked every Claude lane of the account, so a
  Sonnet lane waited for the Opus week too. `seven_day_opus` and
  `seven_day_sonnet` are now windows of their own in `quota.json`, a lane reads
  only the windows that limit it (`quota::limits`), and `mark_exhausted` asks
  the store which window is the tight one before it marks the login's other
  lanes. A lane with no `model` counts every window, as before, because onerig
  does not know the account's default. A refusal without a `utilization` is
  stored as spent now; without that, the next job on the other model would have
  cleared the mark. Seen only in tests: no real run has hit such a limit, and
  whether Claude Code lists the two among `unifiedWindows` is not known. Claude
  Code 2.1.354 also has an internal list of limits "that some models have to
  themselves", by `usage_scope`; onerig does not read it.
- `onerig lead [<lane>]` (step 66; `docs/designs/native-lead/design_draft.md`,
  after herdr: `docs/designs/inspirations/herdr.md`) opens the lead in the own
  screen of Claude Code, Codex, OpenCode or Antigravity. `lead_screen.rs` makes a
  session, starts the chat screen's `LeadMode` host and runs the harness with
  `raw::run_attached`; each adapter's `lead_screen` builds the command, and
  `onerig mcp --native` serves `delegate` and `wait` only. Tasks the harness
  leaves are waited for, then the runs and their usage go to the session. End to
  end: `onerig_lead_waits_for_the_tasks_its_harness_left_and_keeps_their_record`
  drives the real binary with a stand-in harness. The codex command was also run
  through an npm-style `codex.cmd`, and the role arrived whole. Gates:
  fmt, clippy, the workspace tests, no new function at CRAP 10 or more (`run_cli`,
  over it before, is at 13.1), no new dryer pair, and the 8 mutants of
  `lead_screen.rs` tried by hand in a copy, because `mutator` stops with an error
  on Windows when a mutant times out. One survived (a crashed harness's exit
  code); `a_crashed_harness_is_no_success` now covers it. The OpenCode and agy
  part: 14 more by hand, all killed.
  OpenCode was tried for real with 2.6.6 in a pseudo-terminal, against a scripted
  model on 127.0.0.1 and fake worker lanes: the role, the tools, the permission
  questions, the commit and the exit all work (design section 5).
  Not run: `agy`, whose command is written from Google's documentation (it is not
  on this machine; design section 3 lists what is open), a real Claude Code or
  Codex session (needs the owner's go-ahead). CI is green on Linux, macOS and
  Windows.

- The README starts from where onerig is going (owner's request, 2026-12-22): the
  agent's own screen with onerig behind it, then the three ways to use it, the
  installation, and a table of what each harness can do. The reference sections
  are unchanged.

- The chat screen's OpenCode lead sees `delegate` and `wait` as tools again.
  OpenCode 2.6.6 puts MCP tools behind its Code Mode by default and tells the
  model only the server's name; `lead_config` now sets `codemode: false`.
  Checked with `opencode run` and a stand-in server, with and without the key.

- `/raw` opens OpenCode again on a lane with a model. OpenCode's own screen
  takes no `-m` (only `opencode run` does), so 2.6.6 printed its usage and
  exited. The model now goes in `OPENCODE_CONFIG_CONTENT`. Checked with 2.6.6 and
  no model call: `debug config --standalone` lists the inline model last,
  `#variant` included, and the screen starts without the flag. Test:
  `interactive_names_the_model_in_its_configuration_not_on_the_command_line`.

- `[run] check` and the `[worktree]` commands may hold double quotes on
  Windows. std wrote `\"` for each one, which `cmd.exe` does not read, so
  `copy "%ONERIG_REPO%\.env" .env` looked for a file with a backslash and a
  quote in its name. `Spawn::raw_tail` passes the command on as written, with
  `cmd /S /C`. Test: `a_quoted_path_reaches_the_shell_as_it_was_written`,
  which failed under Wine before the change.

- Worktree commands (step 34; `docs/designs/worktree/design_draft.md`):
  `[worktree] on_create` prepares a worktree made for a run once, after
  planning and before the first worker, and `on_finish` cleans up when the run
  is done or has failed. Neither runs in the owner's checkout, the default
  place since `docs/designs/in-place/design_draft.md`, or in a plain folder. A
  failing `on_create` pauses the run as `job_failed` and a resume tries it
  again; a failing `on_finish` is only logged. `state.json` keeps
  `worktree_ready`, false again after a restored worktree, a rewind and
  `on_finish`. The project approval lists both commands. The commands and
  `[run] check` share `run/shell.rs` and find the main checkout in
  `$ONERIG_REPO`. Tests: ten in `run/tests.rs` (from
  `on_create_runs_once_in_the_new_worktree_before_the_first_worker_job` to
  `a_check_that_cannot_start_pauses_the_run_before_the_review`), four in
  `run/tests/in_place.rs` (from
  `the_worktree_commands_never_run_in_the_owners_checkout` to
  `on_create_finds_the_planned_branch_in_the_runs_own_worktree`),
  `worktree_commands_are_read_and_written_only_when_set`,
  `an_empty_or_unknown_worktree_command_is_a_configuration_error`,
  `the_summary_shows_every_command_the_file_would_run`, and one line test each
  in `plain.rs` and `chat/format.rs`.

- Cline as a worker harness (step 62, owner's request, 2026-12-21;
  `docs/designs/cline/design_draft.md`): `harness = "cline"` drives
  `cline --json --yolo -P <provider> -m <model>` with the prompt on stdin,
  parsed from output recorded with the CLI 3.0.77 against a scripted local
  endpoint (`crates/onerig-core/tests/fixtures/cline/`; no real model was
  called). `model` is `<provider>/<model>`; `bin`, `account`
  (`CLINE_DATA_DIR`, `onerig login` runs `cline auth`), `effort` (no `max`),
  `idle_timeout` and `price` apply. Worker only, because plan mode still ran a
  command that wrote a file. No resume (`--id` refuses `--json`), no quota
  probe, no `base_url`, not on the `/model` screen; `/raw` opens Cline's own
  screen, with copass or without. Checked end to end with the real CLI on the scripted endpoint: a
  scripted plan, the Cline worker, a scripted review and the commit; and
  stopping a run while Cline runs a command leaves no process behind (7 of 7).
  `patch_target` moved from `copilot.rs` to `adapter/mod.rs`. Enter on a
  Freehand lane in the `/model` screen now also says to edit it in the
  configuration file. Tests: 19 in `adapter/cline.rs`, `a_cline_effort_*` and
  the four `cline_and_goose_*` in `config.rs`,
  `a_cline_attempts_steps_are_grouped_like_the_others`,
  `freehand_cline_and_goose_lanes_are_labelled_and_the_picker_leaves_them_alone`,
  and Cline rows in the login, `/raw`, updater and gateway tests.

- A save from `/model` (`config::save`) no longer loses keys of a Freehand or
  Pi lane. `out_lane` left out a Freehand lane's `effort` and `base_url`, so
  its next job ran with the default effort and against the default endpoint,
  and a Pi lane's `accept_vendor_terms_risk`, without which the saved file did
  not load again. Test: `a_save_keeps_every_key_a_lane_may_set` saves and
  reloads one lane per harness with every key it accepts.

- `a_harness_that_leaves_stops_the_upstream` (`serve_stream.rs`) no longer
  depends on timing: its tick thread started before the harness connected, so
  on a loaded machine several ticks reached the gateway together and the first
  read got them as one chunk. The fake now sends one event, and the ticks start
  once the test has read it; the wait for the upstream to end is unchanged.
  The other `read_event` tests, in that file and in `serve_failover.rs`,
  `serve_log.rs` and `serve_sticky.rs`, never have a second event on its way
  when they read one. Under load the old test failed 15 of 157 runs, the new
  one 0 of 166. Not run: `crapper`, `dryer` (not installed in that session).

- A run works in the owner's checkout and makes no branch of its own (owner,
  2026-12-21: 25 leftover branches; "it should work directly in the repository
  and branch I give it, and open a branch only when one is needed, which the
  agent decides"). Design: `docs/designs/in-place/design_draft.md`.
  - `run/place.rs` picks the place: the checkout onerig was started in, on its
    current branch or the named one. `[run] worktree = true` keeps the old
    worktree on `onerig/<run id>`; a busy checkout (lock `<git dir>/onerig.lock`)
    or a detached `HEAD` falls back to that and logs `PolicyEvent::OwnBranch`.
  - A branch is named with `onerig run --branch`, `delegate`'s `branch`, or the
    plan's nullable `branch` (`BRANCH_RULE` in the planner's prompts,
    `LEAD_ROLE` for the lead). `NewRun` gains `branch`.
  - The owner's uncommitted work stays theirs: the task base is a snapshot no
    branch points at, and `Git::commit_in_place` commits only the files the
    task changed and never rewrites a commit. `State` gains `in_place`,
    `branch_given` and `task_head`.
  - Every git run holds its checkout's lock from start or resume to its end, a
    worktree of its own included (a later run that names its branch is sent
    there), and `/rewind` takes it too. It names the running worker's or
    check's process group, so a worker that outlives onerig keeps others out.
  - The chat's planner reads the folder the last run worked in while the
    checkout does not hold that work, and is told its branch
    (`turn::LastWork`).
  - A branch or checkout that tracks the hand-over files is refused before the
    run writes there, at the start and at a resume, not only the main checkout
    as before.
  - A merge the worker resolved is committed even when it changed no file; the
    owner's own unfinished merge pauses the run before a task starts.
  - Resume takes the checkout back and returns to the run's branch, which is
    the one the worker made when it made one;
    `/rewind` refuses to drop a commit the run did not log; the guard blocks
    `rm -r` of the checkout's `.git` and `.onerig`; a chat started in a linked
    worktree works there (`TabBase.checkout`).
  - Tests: `run/tests/in_place.rs` (the older `run/tests.rs` fixture sets
    `worktree = true`), `rewind.rs`, `guard.rs`, `mcp_cmd.rs`, `e2e.rs`,
    `lead_mode.rs`. Not run: `crapper`, `dryer` (not installed in that
    session) and any live harness.
  - Open: a file that both the owner and the task changed is committed whole,
    and what the owner edits while a task runs counts as the task's.

- `/diff` shows new files inside the patch and no diff stages anything any
  more: `Git::task_diff` stages into a copy of the index. `Git::diff_against`
  and `Git::untracked`, which `/diff` used to avoid the staging, are gone.

- Telegram (and the shared remote command path) `/model` now manages each
  role's ordered fail-over chain (`planner`, `reviewer`, `worker`, `lead`) to
  match the TUI picker: picking a role opens its numbered chain (`1. ...`,
  `2. ...`, `+ add fallback`, `← roles`) in either `default` or `session`
  scope, editing any slot updates only that slot, `+ add fallback` appends a
  new provider/model via `add_chain_lane` (even after a screen-only lane, and
  without inheriting slot 1's `ultracode` flag), and slots in a multi-lane
  chain offer `↑ move up`, `↓ move down` and `remove` (screen-only lanes offer
  reorder/remove without harness edits; removing the last active lane is
  refused). Every successful save sends the confirmation and refreshes the
  chain offer via `send_remote_offer` without appending a duplicate remote
  command line. Grammar (`crates/onerig/src/remote/mod.rs`):
  `RemoteModelTarget::{Slot, Add}`, `ChainAction::{Up, Down, Remove}`,
  `RemoteModelCmd::{Chain, ChainEdit}` and `scope()` (reused by
  `handle_unmapped_model` in `crates/onerig/src/chat/remote.rs`); typed forms
  keep `/model [default|session] <role> <harness> ...` as shorthand for slot 1
  and add `<role> <n|add> <harness> ...` and `<role> <n> up|down|remove`.
  Refactored `remote_model.rs` helpers (`ModelCtx`, `scope_meta`,
  `dispatch_model_harness`, `parse_direct_effort`, `direct_model_desc`,
  `can_remove_slot`, `slot_action_buttons`, `slot_offer_prompt`,
  `apply_chain_action`, `commit_remote_model_change`). Tests:
  `model_parses_every_form_and_refuses_unknown_values`,
  `remote_model_cmd_reports_its_scope`,
  `slot_editable_skips_fakes_commands_pis_gateways_and_missing_slots`,
  `chain_offer_content_lists_lanes_add_and_back_for_each_scope`,
  `adding_a_claude_fallback_does_not_inherit_slot_one_ultracode`,
  `can_remove_slot_requires_another_active_lane`,
  `slot_action_buttons_and_prompts_match_position`,
  `apply_chain_action_reorders_removes_and_refuses_edges`,
  `a_bare_model_role_shows_its_fail_over_chain`,
  `adding_a_fallback_by_tapping_saves_slot_two_and_three_and_refreshes_chain`,
  `adding_a_fallback_in_a_topic_stays_in_session_scope`,
  `editing_slot_two_leaves_slot_one_and_adding_works_after_a_fake_lane`,
  `out_of_range_model_slot_is_refused_without_changing_config`,
  `unmapped_topic_opens_tab_only_for_session_scoped_chain_commands`,
  `reordering_and_removing_chain_lanes_by_tapping_saves_and_refreshes_chain`,
  `reordering_and_removing_in_a_topic_stays_in_session_scope`,
  `chain_edit_refuses_invalid_moves_out_of_range_and_busy_screen`,
  `screen_only_lane_in_a_multi_lane_chain_can_be_reordered_and_removed`, and
  `unmapped_topic_opens_tab_only_for_session_chain_edit`.

- Added `.agents/environment.json` and `.agents/install.sh` for remote
  agent environments: ensures `clippy`, `rustfmt`, and `llvm-tools`
  rustup components and `cargo-llvm-cov` are installed, installs
  `crapper`, `dryer`, and `mutator` (`unclebob/{crapper,dryer,mutator}`)
  in one shared `uv` tool environment with `tree-sitter-language-pack<2`
  (so `mutator` imports `crapper` directly and avoids the 2.0 API break),
  pre-fetches the Rust tree-sitter grammar, fetches locked crates
  (`cargo fetch --locked`), and pre-builds the workspace and test targets
  (`cargo build --workspace && cargo test --workspace --no-run`).

- README has no em or en dashes again (owner's rule: none anywhere; the
  profile repo's CI lints every linked README at HEAD and failed on the 15
  that 0.2.51 and 0.2.52 added). Colons, commas and parentheses replace them;
  the Telegram progress message is now described by its parts in order,
  because the message itself still joins them with em dashes (the format
  string in `crates/onerig/src/chat/state.rs`).

- A session or picker list with long lines keeps its selected row in view
  (owner, 2026-12-17, `/resume` on darphane: 5 sessions, only 2 shown and
  moving down selected rows that were clipped below the popup): `picker_popup`
  sized the box by `view.lines.len()` and `list_window` counted items, while
  `Paragraph` wrapped a long session title into 3-4 drawn rows inside it, so
  items past the border were invisible and the window never scrolled.
  `picker_rows` now turns each item into its wrapped display rows for the
  popup's inner measure (`wrap_picker_text` keeps leading/inner spaces and
  splits a word longer than a row); continuation rows share the item's
  selection style with the arrow only on the first, and both the popup height
  and `render_picker_view`'s `list_window` count those rows. The lead
  question chooser shares the same path. Tests:
  `a_wrapped_picker_list_keeps_the_selected_row_in_view`,
  `a_long_picker_line_wraps_without_trimming_its_leading_spaces`.

- The newer-release note is visible again and a screen left open keeps
  checking (owner, 2026-12-17: "update geldiyse TUI'da update yazisi
  cikiyordu. artik cikmiyor goremiyorum"): the note only lived in the
  welcome banner, which scrolls out of view on any session with a
  transcript, and `start_update_check` ran once at `run` with the answer
  cached a day (the owner's screen had been open since the release that
  wrote 0.2.39 into its cache). `render_footer` now prints `/update to
  install vX` at the left of the footer whenever `chat.update_note` is
  set, and `Screen::drain_updates` joins a finished check thread, schedules
  the next in `UPDATE_RECHECK` (30 min), and starts a fresh one, keeping
  the note only when it changes. Tests:
  `the_update_note_stays_in_the_footer_after_the_banner_scrolls_away`,
  `a_finished_update_check_schedules_the_next_one`.

- A working onerig tab shows "typing..." in its Telegram chat/topic
  (owner, 2026-12-17: "eger onerig'de o session calisiyorsa telegramda
  typing gozuksun"): `Outbound::Typing { chat_id, thread }` goes to
  `sendChatAction` `typing` (`BotApi::send_chat_action`,
  `chat_action_payload` with `message_thread_id` only for a topic), and
  `tick_progress` sends it on the first working tick and again every
  `TYPING_REFRESH_MS` (4 s, before Telegram's ~5 s indicator lapses) while
  `main_busy` or `side_busy`; an idle tab resets `typing_sent` and sends
  nothing. Typing is not a message, so it bypasses the one-a-second send
  pace. README mentions it. Tests: `typing_is_sent_as_a_chat_action_with_its_topic`,
  `a_working_tab_shows_typing_on_the_phone_every_four_seconds`.

- The lead's question chooser no longer pushes its choices out of sight
  when the question is long (owner, 2026-12-17: "TUI'da bazen secenekler
  soruyor ama goremiyorum. bazen gorebiliyorum"): `question_view` kept
  each source line as one `PickerLine`, while `picker_popup` sized the
  box by `lines.len()` and the Paragraph wrapped the prose inside it, so
  a question longer than one popup row overflowed the height and the
  numbered choices and typing row were clipped below the border (short
  questions filled the box and stayed visible). `question_view(chat,
  screen_width)` now word-wraps the question text (long words included)
  to the popup's inner measure (`question_text_width`: 116 class capped
  inside the screen, minus borders and the ` ▸ ` prefix) as real
  `PickerLine` rows, so the height accounts for every wrapped row and
  list_window scrolls normally when even that is too tall. A question
  asked on a background tab also stayed invisible until that tab was
  switched to; the tab bar now marks it with a yellow `?` (`TabLabel.asking`,
  from `question_modal_open()`, inactive tabs only, like the finished
  dot). Tests: `a_long_question_wraps_so_its_choices_still_show` at
  100x30 and 60x24 (fails before the fix: the choices are clipped) and
  `a_background_tab_waiting_on_a_question_is_marked_in_the_bar`.

- Shift+Enter starts a new line again on terminals that report it as a
  modified Enter other than SHIFT (owner, 2026-12-17: "shift enter yapinca
  mesaj gondermemesi, satir atlamasi gerekiyor TUI'da ... ara tekrar
  bozulmus"): `Chat::handle_key` only turned Enter with SHIFT or CONTROL
  into `\n`, so Enter with ALT - which is what a terminal that cannot tell
  Shift+Enter apart sends when it encodes it as Esc+Enter - fell through to
  `submit` and sent the message; the slash popup activated the command and
  the lead's question chooser answered its highlighted row on it too. Now
  any modified Enter inserts a newline in the input (and the popup and
  chooser ignore it), plus a line ending in a single `\` continues on the
  next line (an odd run of trailing backslashes; `\\` stays literal), the
  fallback design 6.1 named. README updated. Tests:
  `alt_enter_and_a_trailing_backslash_start_a_new_line_too`,
  `shift_enter_inside_the_slash_menu_starts_a_line_not_a_command` (also
  Option+Enter) and the existing Shift/Ctrl+Enter, Ctrl+J tests.

- An `opencode-go/` lane now reports its Go plan quota (owner, 2026-12-17:
  "opencode go limitini neden goremiyoruz? OnesoftQwQ/opencode-go-copilot
  ... belki buna bakarak bir cozum bulabiliriz"): that extension's
  `src/goUsage.ts` showed the official control-plane endpoint
  `GET https://opencode.ai/zen/go/v1/usage` (Bearer API key, the same key
  as inference), which returns used percent and reset time for the rolling
  5-hour, weekly and monthly windows plus `useBalance`. `OpenCode::quota`
  reads the key from OpenCode's data dir `opencode/auth.json` (`opencode-go`
  then `opencode`; an account lane's own `XDG_DATA_HOME`, else
  `$XDG_DATA_HOME` / `~/.local/share` / macOS Application Support /
  `%LOCALAPPDATA%`) and fetches the endpoint with ureq (8 s timeout; any
  failure is "no report"). Remaining is `100 - percent`; the tightest
  unexpired window wins via `quota::tightest`, `useBalance` is overage, and
  the monthly window gets a new `QuotaWindow::ThirtyDay` ("30-day").
  `Adapter` gains `fn quota(&self)` (default `None`, tried before
  `quota_spawn`), so `onerig doctor`, lane selection and the chat row's
  `Policy::Quota` line see it. Tests:
  `go_usage_parses_the_tightest_window_with_its_reset`,
  `go_usage_reads_balance_overage_lenient_fields_and_flat_bodies`,
  `the_go_usage_key_prefers_opencode_go_then_opencode`,
  `only_an_opencode_go_lane_without_a_gateway_asks_the_usage_endpoint`.

- Command tool rows in the chat screen use `▶` instead of `$` (owner,
  2026-12-17: the dollar sign reads like money next to the cost lines):
  `chat/style.rs` `tool_icon` returns `▶` for run/bash/command/shell/exec
  words and `tool_line` treats it as an active tinted row like `✎`; tests
  `a_tool_line_uses_the_lanes_colour_and_an_icon` and
  `each_tool_word_picks_its_icon` pin the glyph.

- A worker that left a resolved merge staged no longer pauses the run with
  `git_error` (owner's PMS-Backend session `20261216-211457-2294`, task
  `chore(release): merge PR 313 ...`): `worktree::commit_task` ran
  `git reset --soft <base>` which refuses mid-merge ("Cannot do a soft
  reset in the middle of a merge") and would drop the second parent anyway.
  When `MERGE_HEAD` exists the staged merge is now committed as a real merge
  commit with the task title; the plain path still folds worker commits into
  one commit. Test: `a_merge_left_staged_is_committed_as_a_merge_commit`.

- `order` routing keeps the worker chain order even when a later lane
  reports quota and a reset time (owner, 2026-12-17: on macOS OpenCode
  DeepSeek sat first in the worker chain but Antigravity Gemini, the only
  lane reporting quota, was chosen as worker #1 in every Algotrade run):
  `policy::route` used to rank lanes with a usable report ahead of
  unreported ones in every mode, so the default `order` mode did not mean
  chain order. Now `Routing::Order` returns the candidates in chain order
  and only moves lanes on paid overage last, as `smart`/`pace` still rank
  reported lanes by their mode. Tests:
  `order_routing_keeps_an_unreported_lane_ahead_of_a_later_reported_one`,
  `order_routing_still_puts_paid_overage_lanes_last`.

- Tracker rows 60 and 61 record two owner asks (2026-12-16): a future
  desktop UI built on Rune (<https://github.com/anomalyco/rune>; note
  `docs/designs/inspirations/rune.md`; a separate package beside the GUI-free
  core) and CI release packages for macOS, Windows and Linux with generated
  version notes beside today's crates.io-only release workflow. Neither is
  designed or built yet.

- `/diff` now opens a scrollable patch card (owner, 2026-12-16: "önerdiğin
  şekilde yapabiliriz"): the current task's diff is a modal titled
  `Diff — run … · task …` with the branch and `--stat` as meta rows,
  untracked files as notes, then the patch parsed into file/meta/hunk/
  added/removed/context rows with a line-number gutter, hunk bars and tinted
  add/remove rows that fill the card's inner width; `/diff <task>` shows the
  committed patch under `Diff — task N: title`. Arrows or `j`/`k` scroll a
  row, PgUp/PgDn or Space a screen, Home/End jump, Esc/Enter/q close, and the
  bottom border carries `rows a–b of N · ↑↓ PgUp/PgDn · Esc close`; the
  200-line cap is now a card note saying how many lines are left. Tests:
  `a_patch_is_split_into_file_meta_hunk_added_removed_and_context_rows`,
  `scrolling_stops_at_the_first_and_last_rows`,
  `a_long_patch_stops_at_the_line_cap_and_says_how_much_is_left`,
  `a_short_patch_is_kept_whole_with_its_numbered_rows`,
  `a_diff_card_draws_gutter_numbers_tints_added_and_removed_and_closes`,
  `a_long_diff_card_shows_the_visible_window_and_its_scroll_position`,
  `the_diff_card_scrolls_and_closes_with_esc`.

- The model list and dialogs get the searchable, sized treatment from the
  inspiration note (owner, 2026-12-16: "önerdiğin şekilde yapabiliriz"): the
  `/model` model step filters as the owner types (case-insensitive match on
  the model id or its label; Backspace edits the filter, Esc clears it before
  leaving the list, Enter with no match opens the custom-name field prefilled
  with what was typed, the title carries `filter: …`, and a live list update
  reselects inside the filtered rows). Picker modals take 60/88/116-column
  width classes by content, capped two columns inside the screen, with a
  tight layout (no blank row above the footer) under 18 rows; the selected
  row is reversed across the popup's full inner width, and dialog footers
  split into accent-keyed secondary hints on the left and primary
  `Enter`/`y` actions right-aligned. Tests:
  `typing_filters_the_model_list_and_enter_picks_the_match`,
  `esc_clears_the_filter_before_leaving_the_model_list_and_backspace_edits_it`,
  `a_filter_with_no_matches_offers_the_typed_name_as_the_custom_model`,
  `dialogs_size_by_content_and_go_tight_on_short_screens`,
  `a_dialog_footer_puts_secondary_hints_left_and_the_primary_action_right`,
  `a_selected_modal_row_is_reversed_across_the_popup_width`.

- The TUI's look pass after the OpenTUI/OpenCode/pi note (owner, 2026-12-16:
  "önerdiğin şekilde yapabiliriz"): `chat/style.rs` gains semantic role
  tokens (`OWNER`/`PLANNER`/`REVIEWER`, `SUCCESS`/`WARNING`/`ERROR`) and
  tinted surface tokens, the owner's prompt now sits on a full-width tinted
  block and edit/command tool strips on a tinted strip while the gutter bar
  keeps its lane colour and reads stay quiet; the working spinner and its
  elapsed time move into the input box's top border, right-aligned beside
  the context chip (the status row keeps the compact spinner), so the box
  itself reports the running action. Tests:
  `owner_messages_and_active_tools_pad_their_surface_to_the_width`,
  `working_state_sits_in_the_input_top_border_beside_the_chip`.

- OpenTUI, OpenCode's TUI and pi's TUI read for the TUI's look (owner,
  2026-12-16: "TUI tasarımını güzel yapalım falan demiştik ya ... opentui.com
  ... opencode bunu kullanıyor ... sadelik açısından bu da çok iyi: pi";
  `docs/designs/inspirations/opentui-opencode-pi.md`): read opentui.com's
  Getting started / Components / Rust binding install pages and README at
  `514532a`, OpenCode's `packages/tui` theme, dialog, diff, spinner, sidebar
  and session-frame sources at `35db9eb`, and pi's pi-tui README, theme docs
  and footer/editor/tool/selector components at `72a60fa`; nothing installed
  or run, no screenshots viewed, and OpenTUI's widgets page failed 503 (not
  retried). The note records that OpenTUI now has a Rust binding but the
  crates link a downloaded native library (platform archive, `OPENTUI_LIB_DIR`,
  Yoga/FFmpeg notices, Windows DLL) so switching the ratatui screen is a
  rewrite and distribution change, not a dependency swap; it maps pi's
  two-line quiet footer/editor-border working state/tinted tool boxes/contrast
  system theme and OpenCode's semantic surfaces/sized searchable dialogs/diff
  gutters/wide sidebar onto onerig and recommends borrowing ideas 1-4 (semantic
  colour tokens and tints, working state in the input border, searchable
  described pickers and sized dialogs, a diff card for `/diff`) while refusing
  a theme pack, fixed-RGB palettes, animation/media, an OpenTUI migration and
  a vertical tab rail for now. The owner picks what to build.

- Claude's ultracode is now a visible choice in both effort choosers (owner,
  2026-12-16: "efor seçerken Claude Code için hem efor seviyesini seçmece hem
  de ultracode açıp kapamaca seçeneği olsun ... hem telegram hem de TUI"):
  the screen's effort step appends an `ultracode: off|on` row after
  `low`..`max` (Enter on it or `u` anywhere toggles it without saving; Enter
  on a level still saves the effort and the toggle), and Telegram's Claude
  offer adds an `ultracode → on|off` button with the grammar `/model <role>
  claude <model> [<effort>] [ultracode|no-ultracode]` (`<model> <flag>`
  re-offers the efforts with the toggle flipped, `<model> <effort> <flag>`
  saves it, a bare effort keeps the lane's current toggle; the flag goes into
  a button's command only when it differs from the lane's own, and a third
  word that is not the flag answers `unknown ultracode option ...`). The saved
  summary names it: `claude sonnet (max, ultracode)`. Tests:
  `down_reaches_the_ultracode_row_and_up_returns_to_the_last_effort`,
  `the_ultracode_row_is_claude_only`,
  `claude_effort_buttons_carry_the_toggle_flag_only_when_it_moved`,
  `claude_ultracode_toggles_and_saves_explicitly_from_the_phone`, plus the
  updated `claude_still_offers_its_five_efforts_and_saves_one` and
  `model_claude_offers_models_then_efforts_and_saves_effort`.

- `/update` passed cargo a `\\?\` verbatim `--root` path (owner,
  2026-12-16: cargo warned "be sure to add `\\?\C:\Users\...\.cargo\bin`
  to your PATH"): `main` now canonicalizes its own binary through
  `worktree::canonical`, and `install_root` strips the Windows verbatim
  prefix before handing the root to cargo, so cargo recognizes the install
  root already on `PATH`. Test:
  `the_install_root_drops_the_windows_verbatim_prefix`.

- Orca (stablyai/orca) read for inspiration (owner, 2026-12-15: "orca.dev";
  `docs/designs/inspirations/orca.md`): its landing page, README and
  orchestration docs were read, and the SQLite orchestration schema (v58:
  `runs`, `messages`, `deliveries`, `tasks` with `deps`, `dispatch_contexts`
  with `depth` and `circuit_broken`, `decision_gates`, `mutation_receipts`) was
  read from the source at `main` — nothing installed, nothing run. The note
  maps that onto onerig's `store::State`, linear `task_index` + `attempt`,
  `log.jsonl` and the lead's `pending_question` chooser, then lists nine ideas
  in the order they are worth doing, each with its cost: attempt as a
  first-class dispatch record, a typed message inbox beside `log.jsonl` with
  FIFO delivery and a run generation, a decision gate bound to a task,
  heartbeat and a progress note, `stop_reason` (exited / lost / unverifiable),
  outcome `succeeded` != tests pass, `--json` and idempotent mutations, resume when the worktree directory is
  gone, and later DAG deps / parent-child / depth. Nothing is
  implemented from it; the owner picks the order.

- `onerig resume` puts a deleted worktree back (owner, 2026-12-16: seven
  PMS-Backend runs sat paused as `git_error` because their worktree folders
  and `onerig/<run>` branches were gone): `Git::restore_run_worktree` prunes
  stale worktree records, checks `refs/heads/<branch>` out again when it
  still exists and creates it at the base otherwise; `run::restore_worktree`
  runs in `resume` before anything touches the worktree, using
  `task_base` → `base_commit` → `HEAD` and skipping plain-folder runs
  (`shadow_branch`). Tests: `a_resume_puts_a_deleted_worktree_back_from_its_
  branch`, `a_resume_recreates_a_deleted_worktree_and_branch_at_the_task_
  base`; `a_git_failure_while_preparing_an_attempt_pauses_without_a_hand_
  over` now breaks the worktree's `.git` file to keep its git failure.

- The mouse selection is kept in the conversation's content rows, not
  screen cells, and a drag held past the top or bottom edge scrolls the
  view (owner, 2026-12-15: "kaydırırken beraber seçili alan da kaydığı
  için ... büyümüyor"): `Chat::text_selection` is now
  `Option<((u16, usize), (u16, usize))>` — column from the conversation's
  left, row from the top of the whole conversation; `ScrollBounds`
  carries `start`/`total` and `render::conversation_text_rows` rebuilds
  every laid-out row at the frame's width, so `finish_selection` copies
  rows that have been scrolled out and the highlight travels with its
  text on a wheel or PgUp/PgDn scroll mid-drag. `Screen::content_pos` /
  `drag_head` map a screen cell to a content cell (a pointer past an
  edge selects to the start or end of the edge row), `apply_frame`'s
  idle tick calls `tick_selection_scroll` (one row a tick while the
  pointer stays outside), and `selection_text` / `paint_selection` order
  positions row-first so a reversed drag paints and copies every row.
  Tests: `a_selection_stays_on_its_rows_when_the_conversation_scrolls`,
  `scrolling_the_conversation_mid_drag_keeps_the_selection_on_its_text`,
  `a_drag_past_the_bottom_edge_scrolls_the_conversation_and_grows_the_selection`.
- macOS Option keys (owner, 2026-12-15: "option sağ veya sol ... o
  kelimeyi atlar ... option del ... o kelimeyi siler ... garip garip
  işaretler"): the terminals send Esc b / Esc f / Esc d (iTerm2 natural
  editing, readline) or an Esc-prefixed arrow — Terminal.app's Option as
  Esc+ delivers Option+Left as Esc Esc [ D, which crossterm parses as
  Alt+`[` then `D` — and those letters were typed into the input.
  `Chat::meta_escape` swallows the rest of such an arrow (parameters
  included) and reads D/C/A/B as word-left/word-right/line start/end;
  Alt+b/f jump, Alt+d deletes the word after, Alt+Backspace and a raw
  DEL with Option delete the word before. Test:
  `mac_option_b_f_d_and_escaped_arrows_jump_words_and_delete_them`.

- Words typed while the tab works are steered, not refused (owner's ask,
  2026-12-15: "eğer hali hazırda çalışıyorsa ... mesajı steer etsin veya
  query'ye eklesin"): `Chat::submit_line` returns the new
  `CommandAction::Steer(text)` for plain busy text (a `/` command still
  says `busy: ...` and keeps the input); `Tab::steer_text` records the
  owner line at once (`owner_recorded` keeps it from being recorded
  again), pushes it into `LeadTools::steer` when a lead turn runs and
  always keeps it in `Tab::queue`. A running lead gets the words with
  its next tool result (`owner_steer`), `wait` wakes early on a steer
  and does not call that a timeout; `on_lead_turn_done` /
  `on_lead_turn_panicked` call `trim_delivered_steers`, so consumed
  words start no second turn and unseen ones do. `drain_bg` runs
  `drain_queue` every tick: when the tab is idle it sends the queued
  words (joined) through `submit_text`, so `@lane` still works; `/stop`
  clears the queue and `LeadTools::clear_steer`; `LEAD_ROLE` tells the
  lead what `owner_steer` means. Remote sends take the same path
  (`new_turn` includes Steer). Tests: core `a_steered_message_rides_
  along_with_the_next_tool_result_once`,
  `a_steer_wakes_a_waiting_wait_without_calling_it_a_timeout`,
  `a_new_message_and_a_stop_drop_unsent_steered_words`; app
  `busy_plain_text_is_taken_as_a_steer_and_slash_commands_wait_for_idle`,
  `words_typed_while_busy_are_queued_and_sent_as_the_next_turn`,
  `a_stop_drops_the_queued_words_instead_of_sending_them`,
  `words_while_the_lead_runs_are_steered_to_its_next_tool_result`,
  `a_steer_the_lead_never_saw_stays_queued_for_the_next_turn`.

- `onerig runs [--all]` and `onerig resume --all` (the owner had nine
  paused runs under `~/projects` with no way to see or resume them
  together): `store::resumable_runs` lists every unfinished run id newest
  first (`latest_resumable` now reads it) and `store::runs` reads every
  state; `runs` prints `id  paused (reason)  task n  age  goal` plus
  the pause message's first line; `resume --all` walks them in turn
  (Ctrl-C stops after the current one) and refuses a run id beside
  `--all`. Tests: `resumable_runs_lists_every_unfinished_run_newest_first`.

- Any lane may set its own `idle_timeout` (owner's runs kept dying on
  `pnpm exec playwright test` printing nothing for the 5 min global
  limit): `config.rs` `lane_idle_timeout(name, raw)` no longer refuses
  non-`command` harnesses, the key rule lists every kind, and
  `out_lane` writes it for any lane. Every harness adapter (claude,
  codex, opencode, agy, pi, copilot, freehand) keeps `lane.idle_timeout`
  and reports it through `Adapter::idle_timeout()`, which
  `HarnessRunner::run` already prefers over `[run] idle_timeout`.
  Tests: `any_harness_lane_can_set_its_own_idle_timeout`,
  `an_opencode_lane_reports_its_own_idle_timeout_to_the_runner`.

- The same diff is not reviewed twice (owner's log, 2026-12-15: five
  identical "not pushed" revise verdicts in run fe68, ~$3.59). `State` gains
  `revised_diff`, the fingerprint (sha of stat + diff through
  `shadow::stable_hash`) the last `revise` verdict judged; `review()` asks
  the reviewer only once per diff and, shown the same fingerprint again,
  pauses `PauseReason::Stuck` (resume phase Executing, so the worker gets
  another go) with a message naming the issues. It clears on approve, on a
  new task and on any pause (a person may edit the worktree before the next
  review). `pause_reason_word` and `chat/format.rs` map it to `stuck`. Test:
  `the_same_diff_reviewed_twice_pauses_as_stuck_without_a_third_review`.

- `[run] worker_push = true` lets a worker job run `git push` (owner's
  ask, 2026-12-15: "OpenCode izinlerinde git push'a izin verelim"). Off
  by default; when on it lifts the push block in the OpenCode worker
  permissions (`worker_permissions(push_allowed)`), the Claude worker
  `--disallowedTools` list (`WORKER_PUSH_ALLOWED`) and the PATH guard
  (`guard::decide` takes `push_allowed`; the shim reads
  `ONERIG_GUARD_PUSH=1`, set by `with_guard` from `HarnessRunner`'s
  `worker_push`). `lanes.rs` builds the adapters and the runner with
  `config.run.worker_push`; `to_toml` writes it only when on. Tests:
  `worker_push_is_off_unless_the_file_turns_it_on`,
  `worker_push_lifts_the_git_push_deny_and_keeps_the_rest`,
  `worker_push_lifts_the_git_push_rule_for_a_worker`,
  `worker_push_allows_the_push_but_keeps_the_other_blocks`,
  `worker_push_hands_the_guard_the_push_setting`.

- A lead task bases the next task on its commit, not its branch: three
  jobs in the owner's log failed instantly with `worktree add ... fatal:
  invalid reference: onerig/...` because the branch the message was
  chained on had been merged and deleted (and re-created seconds later).
  `lead/mod.rs` `finish` now hands `inner.base` the committed task's
  commit hash; a task with no recorded commit keeps its branch, and a
  task that did not commit changes no base. Tests:
  `a_committed_task_bases_the_next_one_on_its_commit_not_its_branch`,
  `a_committed_task_with_no_recorded_commit_keeps_its_branch_as_base`.

- A silent command no longer costs the only worker lane its run: the
  owner's log of 2026-12-15 showed `pnpm exec playwright test` printing
  nothing for 5 min, the lane skipped for the task and the run paused
  `no_lane` (twice in one afternoon, and 8 paused tasks in one session).
  `policy::after_failure` now retries a `Timeout` on the same lane once
  (a second consecutive timeout still skips it), and `prompt::timeout_hint`
  tells the continuation that its last attempt was killed for silence and
  to run long commands with progress output, split them, or start them in
  the background. Tests: `a_timeout_retries_the_lane_once_then_skips_it`,
  `a_timeout_hand_over_tells_the_next_attempt_to_keep_long_commands_talking`.

- Agent messages render markdown in the chat instead of showing the
  markers (owner's screenshot, 2026-12-15: `**Engel:**` literally on
  screen): `chat/style.rs` `body_spans` / `inline_markdown` turn bold,
  italic, inline code (yellow) and `[label](url)` (accent, underlined)
  into styled spans, drop the hashes of a `#` heading (accent bold), draw
  dash/star bullets as `•` and trade a code fence for a muted `┄ rust`
  marker, keeping the fenced text as typed (yellow). Markers that never
  close or hug a space stay literal, and the owner's own prompt text is
  never parsed. Tests: `stars_backticks_and_links_render_as_styles_not_markers`,
  `an_unclosed_or_spaced_star_stays_literal`,
  `a_bullet_becomes_a_dot_a_heading_loses_its_hashes_and_a_fence_marks_code`.

- The input frame says whose turn it is: amber while an agent works,
  magenta for a plan waiting on `/go`, the accent when the input belongs to
  the owner (`render_input`); test
  `the_input_frame_turns_amber_while_working_and_magenta_for_a_waiting_plan`
  in `chat/render.rs`.

- The modal overlays match the new chat look (owner's ask, 2026-12-15:
  the picker and the lead's question as cool cards, model lists that
  never overflow): `render_picker_view` now draws an accent rounded
  frame with an accent bold title, the selected row reversed and bold,
  the `✎` typing row muted italic, and the footer muted. Claude's live
  list is 17 rows and agy's is 8, so a list longer than the popup
  scrolls: `list_window(total, selected, room)` keeps the selected row
  in view and gives the cut sides an `↑ N more` / `↓ N more` row each
  (a side with nothing hidden hands its row to one more item; both
  sides cut gives 8 items in a 10-row list). The slash popup's frame
  and title take the accent too and its selected row is bold. Tests in
  `chat/render.rs`: `list_window` at the top, middle and bottom of a
  long list, and a 30-row modal at 100x24 drawing the `↑ N more` hint,
  keeping row 25 on screen, hiding row 00, and styling its title.

- A cooler chat screen (owner's ask, 2026-12-15: "terminalin eğlenceli ve
  cool olması lazım ... kullanıcı akışı hissetmeli", with Claude Code's and
  the reference CLIs' looks in mind): the owner's own lines now read as a
  shell-style prompt (`❯ the message`, bold accent chevron, wrapped rows
  under two spaces) while agent lines keep their role-coloured `┃` gutter;
  edit and command tool icons are amber and reads stay muted; the active tab
  is a solid accent pill (black on cyan, bold) and `+ New` is accent bold;
  the status bar's `○ ready` is green; the Tasks/Lanes titles are accent
  bold; the input box has an accent rounded frame carrying a mode/model chip
  in its top border (` lead · claude · opus · medium ` from
  `Chat.context_chip`, set by `refresh_config` with `context_chip(config)`),
  a bold `›` prompt and a ghost hint while empty (`Message onerig…  ·  /
  commands  ·  @lane task  ·  Ctrl+V pastes an image`); the footer hints
  colour keys in the accent and part the groups with `  ·  `.
  Tests updated and added: `chat/style.rs` (owner prompt vs
  agent bar, amber edit/command icon), `chat/state.rs` (the chip for lead,
  pipeline and a provider-prefixed model), `chat/render.rs` (the pill's
  black-on-accent cells, the chip and ghost hint, the accent+bold prompt,
  the footer key colours, the owner prompt's accent chevron, the margin
  column from `❯`).

- The model picker says which model an alias picks (owner's ask, 2026-12-15:
  "model seçerken de mesela opus seçtim ama opus ne yani 5.5 mi başka bir şey
  mi onu da görmek lazım"): Claude Code caches the model catalog it fetches at
  `~/.claude/cache/model-catalog/*-cc.json` (org and token files, newest
  wins) with each model's id/name and the `provider_alias_targets` table that
  resolves `opus` to `claude-opus-5-5`. onerig now reads that cache as
  Claude's live list (`chat/models.rs` `fetch_claude_models`, added to
  `FETCHED_PROVIDERS`, `Claude => Some((HarnessKind::Claude, ...))` in
  `model_fetcher`; nothing leaves the machine): the model step shows
  `opus  (Opus 5.5 · claude-opus-5-5)`, `sonnet  (Sonnet 5.5 ·
  claude-sonnet-5-5)` and so on, then each concrete id with its display
  name, and the effort step's title repeats the resolved name
  (`planner lane · opus (Opus 5.5 · claude-opus-5-5): effort`). A machine
  with no cache keeps the catalog's bare alias list. Tests in
  `chat/models.rs` (`claude_rows` ordering and labels, a catalog without an
  alias table, the newest `-cc.json` winning, other cache files ignored) and
  `chat/picker.rs` (the model rows and the effort title). The real cache on
  this machine read 4 aliases and 13 model ids, `opus` -> `Opus 5.5 ·
  claude-opus-5-5`.

- A lane named after its harness follows the harness it now runs (owner's ask,
  2026-12-15: "bir provider model seçtiğimizde lane adı da otomatik update
  olsun uyumlu olması için ... claude'dan codex'e geçtim ama hala claude-opus
  diyor"): `follow_model_rename` renamed only a lane whose name equalled
  `lane_slug(before)`, and `lane_slug` took the model id's first token, which
  for `claude-opus-5-5` was `claude` (`claude-claude`) and for
  `opencode-go/deepseek-v4.1-flash` was `opencode` (`opencode-opencode`), so
  the owner's `claude`, `claude-opus` and `claude-3` lanes never moved. Now
  `lane_slug` drops the provider prefix and skips a first token that is the
  harness's own name (`claude-opus-5-5` names `claude-opus`,
  `opencode-go/deepseek-...` names `opencode-deepseek`), any lane named
  `<harness>` or `<harness>-...` follows its new harness and model
  (`auto_named`), and a wanted name another lane already holds takes `-2`,
  `-3` ... (`free_lane_name`) instead of being skipped. Names the owner chose
  for their own sake (`plan`, `work1`, `deepseek` on opencode) still never
  move. Tests in `config.rs`: the owner's claude-opus to codex case, a bare
  harness name following a model switch, a desired name already in use taking
  a suffix, and `lane_slug` across harnesses.

- A live pty run of the paste path caught `Screen::on_key`'s bool being the
  quit flag, not `changed`: `on_event` returns `(true, on_key(..)?)` for a
  key, so `paste_clipboard` answering `Ok(true)` quit the screen on the
  first Ctrl+V. `paste_clipboard` now returns `()` and `on_key` answers
  `Ok(false)`; `on_paste` keeps its `changed` bool for the `Paste` arm. The
  same run (debug build, a scratch repo under the temp dir) read a 12-byte
  text and a 137-byte PNG from the Windows clipboard through Ctrl+V, saved
  the copy under `.onerig/attachments/<session>/img-…png`, drew
  `attached [image 1]` and `[image 1]` in the input, and stayed alive; the
  `chat` `paste` debug record (kind, bytes) stays as the trace.

- An image on the clipboard pastes into the TUI message as a reference
  (owner's ask, 2026-12-15: "resim kopyalandıysa panomda yapıştırabilmem
  lazım referans olarak"): bracketed paste is on (`terminal.rs` enables
  it with `EnterAlternateScreen` and disables it on suspend, drop and
  the panic restore), and `TerminalEvent::Paste(String)` lands in the
  input whole, newlines included (`Chat::insert_paste` normalises
  `\r\n` and replaces a selection, so multi-line text no longer
  submits at its first line). A terminal sends nothing for an
  image-only clipboard, so `Screen` answers Ctrl+V (Alt+V or Cmd+V
  where the terminal hands the key over) and an empty paste itself:
  `clipboard::image()` asks PowerShell's `GetImage` on Windows,
  `osascript`'s PNGf on macOS and `wl-paste`/`xclip` on Linux, and
  `clipboard::text()` falls back to the clipboard's text; exit code 3
  means "nothing there". The bytes are checked by signature
  (`attachments::extension`: PNG, JPEG, GIF, WebP) and saved by
  `attachments::save` into the active tab's
  `<main_repo>/.onerig/attachments/<session>/` under a fresh
  `img-<millis>-<n>.<ext>` name up to 10 MB — `.onerig/` is already the
  ignored set, so nothing is committed. `attachments::image_from_text`
  makes a pasted or dragged image path attach that file's copy too.
  `Chat` gains `attachments` (`[image N]` token, file path):
  `attach_image` puts the token at the caret, `expanded_message` takes
  the tokens out at send time and names each file after the message
  (`Attached image(s) for reference (open them with your file reader):
  - [image 1]: <path>`; an image-only message says `See the attached
  image(s) for reference.`), and `clear_input` drops the attachments.
  The message itself is unchanged, so the lead, the planner and every
  harness's file reader see the image; native per-harness image input
  (`-i`/`-f`/image blocks), Telegram photos, the web page and the
  worktree copy stay the rest of step 44. Tests: `clipboard.rs`
  (unchanged), `attachments.rs` (signature, fresh names, non-image
  refusal, pasted path), `chat/state.rs` (token and sent path, an
  image-only message and clear, paste replacing a selection),
  `chat/mod.rs` (paste classifies), `chat/tabs.rs` (a pasted line
  lands whole, a pasted image path attaches, the paste keys). The
  Windows clipboard image and text paths were run for real on this
  machine (a PNG and a UTF-8 text read back byte-for-byte). README's
  input and paste bullets say so.

- Text selected with the mouse in the conversation can be copied (owner's
  ask, 2026-12-15: "terminalden kopyalama da olsun, yazı seçip
  kopyalamaca"): `TerminalEvent` gains `Drag { column, row }` and
  `MouseUp` (`classify_event` reads `MouseEventKind::Drag(Left)` and
  `Up(Left)`), a press inside the conversation's text area starts
  `Chat.text_selection` (`on_mouse_down`, row 0 is still the tab bar's
  click, a modal takes neither), a drag extends it clamped to the area
  and repaints it (`on_mouse_drag`; `render.rs`'s `paint_selection`
  reverses the cells between the ends), and the release copies the
  selected text through `clipboard::copy` (`on_mouse_up` /
  `finish_selection`: a press that never dragged copies nothing) and
  says `copied <n> character(s) to the clipboard`. The text comes from
  what the last frame actually drew: `Screen::draw` keeps
  `drawn_rows` (one cell symbol per column in `conv_area`, onerig's
  own glyphs included) and `selection_text` cuts the rows between the
  two cells, trailing blanks dropped. `ScrollBounds` gains `area` (the
  drawn text area) so the screen knows where to convert. Tests in
  `chat/tabs.rs` (a drag selects exactly its text, an unmoved press
  copies nothing, `selection_text` over several rows and reversed),
  `chat/render.rs` (the reversed cells) and `chat/mod.rs` (the drag and
  release classes). README's mouse bullet says drag selects and copies.

- The lead's question is a chooser in the TUI too (owner's ask, 2026-12-15:
  "lead kullanıcıya soru sorduğunda normal yazı gibi görünüyor; seçenek gibi
  sorsun, kullanıcı seçebilsin veya yazabilsin"): `Chat` gains
  `question_selected` / `question_typing` and `open_question` /
  `close_question`, and `render.rs`'s `question_view` draws the open question
  as a modal picker (title ` Lead asks `, the question's own lines, `1. …`
  choices and a last `✎ Type your own answer…` row) in place of the slash
  popup, with its own footer hints and no caret behind it. Up/Down move, a
  digit answers that choice at once, Enter takes the highlighted choice
  (Enter on the last row, or typing any other letter, hands the input box
  back and hides the modal), Esc from the modal declines while Esc from
  typing walks back to the chooser, and the screen's `modal_open` stops
  clicks and the wheel leaking through it. `HostEvent::Question` calls
  `open_question`; every closed path (`answer_question`, `decline_question`,
  a done or panicked lead turn, a submitted answer) clears the chooser
  through `close_question`. Tests in `chat/state.rs` (arrows and Enter, a
  digit, typing a letter, the typing row and Esc, a question with no
  choices) and `chat/render.rs` (the chooser, its reversal and the typing
  state's caret).

- The chat input takes the editing keys the owner expects (owner's ask,
  2026-12-15: control/option/command ile sağa sola atlama, Shift ile seçme):
  Ctrl/Alt (Option on macOS)/Cmd+Left and Right jump a word (`word_left` and
  `word_right` in `chat/state.rs` skip the whitespace then one run of word
  characters or punctuation), Shift+Left/Right/Home/End extend a selection
  across the wrapped rows (`Chat.selection_anchor`, drawn reversed by
  `selected_spans` in `chat/render.rs`), typing or Backspace/Delete replaces
  it, Ctrl/Alt Backspace/Delete and Ctrl+W remove a word, Ctrl+U clears to
  the start of the caret's line, Ctrl+A/E are the line's start and end, and
  a Ctrl chord with no binding is swallowed instead of typed as its letter
  (Ctrl+B used to insert a `b`). `edit_input` became `edit_key(KeyEvent)`;
  Alt+Char still types the character Option produced. Tests in
  `chat/state.rs` (word jumps, Ctrl chords, word deletes, Ctrl+U on a second
  line, selection replace, selection deletes, Alt+Char) and `chat/render.rs`
  (the reversed selection on its row and over a wrapped row).

- A lead turn runs in the project folder, not in the last finished run's
  worktree (PMS-Backend session, 2026-12-15 03:39: the lead's MCP link came
  up as `Connection closed`, so it could not delegate t3):
  `Tab::start_lead_turn` took its cwd from `session_runs(...).planner_cwd`,
  which prefers the latest Done run's worktree so a planner plans from the
  newest delivered code. The lead's harness starts `onerig mcp --session
  <id>` from its cwd and that bridge resolves the id under the repo's
  `.onerig/sessions`; a worker worktree has none, so the bridge exited and
  Claude marked the server failed (`CONNECTION_CLOSED`), `delegate`/`wait`
  were unavailable and the lead's own shell saw a worktree. The lead turn's
  cwd is now `main_repo`; the planner's stays `planner_cwd`. Test
  `a_lead_turn_runs_in_the_project_not_a_finished_runs_worktree` in
  `chat/lead_mode/tests.rs`; the fake runner now records each job's `cwd`.

- The owner is told when something ends or breaks, even when the model says
  nothing (owner's ask, 2026-12-15: "when there is a problem or the work is
  done, let it tell me; if the model can tell me let it, and if it cannot,
  onerig should still say something — sometimes something happens and I just
  sit there waiting with no news"): the phone now hears a delegated task's
  end (`on_lead_task_done` taps its line: `lead → task T4 committed … · review
  approve`, `paused (no_lane)`, `failed: …`); a turn that ends with no words
  taps `lead finished its turn with no message` (and the planner likewise,
  `planner finished its turn with no message`, not for `/btw`); the planner's
  failed turn now names its timeout too (`format::turn_failure_line(who,
  error)`, shared with the lead's `lead turn failed: …`); `OutboundTap::send`
  drops whitespace-only text so a blank reply is never sent. In the terminal,
  a finished turn or task rings the bell once (`Tab::mark_finished` →
  `ring` → `Screen::settle_finished` → `ring_pending` → one BEL after the
  frame) and keeps a green `●` on that tab's label (`Tab.finished`,
  `TabLabel.finished`) until the tab is visited (the active tab's flag clears
  in `drain_all`). Tests: `a_finished_task_is_told_to_its_topic`,
  `a_lead_turn_with_no_message_still_says_it_ended`,
  `a_planner_timeout_names_itself_on_the_phone` (remote.rs),
  `a_finished_tab_keeps_its_dot_until_visited_and_rings_the_bell_once`
  (tabs.rs), `a_finished_tab_keeps_a_dot_until_it_is_the_active_one`
  (render.rs).

- The phone names a lead turn's timeout instead of only pointing at the
  terminal: `lead_failure_line(&error)` sends `lead turn failed: <error>` for
  onerig's own timeout words (`no output for ...`, `still running after
  ...`) and keeps the generic `lead turn failed. See the terminal for
  details.` for anything else, which can carry the harness's own words. Test
  in `remote.rs`: a turn that hits `still running after 2h` says so on its
  topic.

- A lead turn is no longer killed by the workers' 30-minute job timeout
  (owner's screenshot, 2026-12-15: Telegram got `lead turn failed. See the
  terminal for details.`, 03:21; the transcript said `lead turn failed: still
  running after 30 min`): the PMS-Backend session's lead turn (02:51–03:21)
  was healthy the whole time — it had delegated T2/T3/T4 and was polling
  `wait t4` every 30 s (`raw-lead-2.log`: `tool_progress mcp__onerig__wait
  30/60/90/120`) when `[run] job_timeout` (30 m) killed the job; T4 then
  committed and passed review with no lead to tell, and the failure path
  `clear_lead_session` wiped `lead.json`'s session id, so the owner's next
  message started a cold lead session. `LeadSettings` gains `turn_timeout`
  (`[lead] turn_timeout`, default `2h`, `duration_setting`-checked) and
  `lead::turn::turn_limit(&config)` feeds it into `lead_config.run.job_timeout`
  in `Tab::start_lead_turn`; `idle_limit` (`ask_seconds + 60` at the least)
  still stops a silent lead, and `[run] job_timeout` still bounds workers.
  Test `a_lead_turn_gets_its_own_wall_clock_not_the_workers_job_timeout` in
  `lead/turn.rs`; README lead-mode block documents the key.

- onerig keeps its own debug log (owner's ask, 2026-12-15: "let onerig debug-log
  itself as it is used, so we can look at situations from there — is it working
  as intended, did something go wrong, can we make new improvements"):
  `onerig_core::debuglog` appends one JSON object per line to
  `<data home>/onerig/debug.log` (`record(data_home, area, event, fields)`
  adds `ts`, `v: 1`, `area`, `event`; `tail` reads the newest lines; `clip`
  keeps a field on one line; past 1 MB the file rotates to `debug.log.1`; a
  write failure is swallowed). What is logged: `app` open/exit; `chat` — one
  record per transcript entry with its session and repo (`owner`, `reply`
  with the proposed plan and automatic-approval reason, `run_start`, `note`
  for every system line, meter rows included); `run` milestones (`run`,
  `verdict`, `paused`, `done`, `failed`); `lead` `tool` lines and `question`
  with its choices; `config` `saved`; `remote` `paired`, `send_failed`,
  `thread_gone`, `topic_made`, `topic_failed`. `/debuglog [<n>]` (`report_cmd::
  debuglog`) prints the path and the newest `n` lines (10 by default, at most
  40). Tests in `debuglog.rs` (a record's fields, append + tail order,
  rotation, a missing log and a non-object are harmless, clip) and
  `report_cmd.rs` (nothing yet, then the newest three lines).

- The lead's question choices are buttons on the phone (owner's ask,
  2026-12-15: "when it asks a question like this, let Telegram have tappable
  choices like Hermes does" — the lead's `ask_owner` arrived as plain text
  with the choices spelled out): `HostEvent::Question` with choices leaves
  `question_offer` on the tab, `Screen::flush_question_offers` (from
  `drain_all`) sends `Outbound::Choices` with the same prompt and one button
  per choice, the offer built with `Offer::answer` (an `answers` offer);
  tapping types the choice's own words, so the open `pending_question` turns
  it into the answer. `Screen::drop_answered_question_offers` removes an
  `answers` offer once the tab has no pending question, so a late tap cannot
  send the choice as a new message (the terminal answer path clears it too).
  Tests in `remote.rs`: the question reaches its own topic as `Choices` with
  its labels, a tap on the second button runs `dev`, and an answered question
  drops its buttons.

- A proposed plan runs without `/go` when it was delegated or when yolo is on
  (owner's ask, 2026-12-15: "when something is delegated, no need to say /go
  in the delegated chat; and when in yolo mode, no /go either" — the PMS
  session's planner proposed a plan to the asking lead and the owner had to
  type `/go nerw` in its tab): `Tab::finish_turn` asks `auto_plan_reason` —
  `delegated by <project>` for a tab answering another project's
  `ask_project`, else `yolo is on` while `[lead] yolo` is on — only when this
  turn itself proposed a plan; `approve_plan_now` takes the waiting plan,
  pushes and taps `plan <id> approved automatically (<reason>)` and starts the
  run. The transcript line (`format_transcript_entry`, now taking the reason)
  and the phone's copy (`proposal_text`, same, `None` on the web page's
  waiting-plan view) say `runs automatically (<reason>)` instead of telling
  the owner to type /go. Tests: yolo on runs the plan with no /go and no "type
  /go" line; yolo off in an ordinary tab still waits with "type /go"; yolo off
  in a project tab answering an ask_project starts the run with `delegated by
  other`; the scripted session test sets yolo off to keep testing the manual
  /go flow.

- A finished harness result is no longer thrown away when the process lingers
  past it (the lead turn that ended "lead turn failed: no output for 6 min"
  after 13 minutes in the PMS-Backend session, 2026-12-15): Claude Code
  printed its `result` line with the whole answer (`subtype: success`,
  `is_error: false`, `terminal_reason: completed`) and then stayed alive
  because a background bash task of its own was still running; six minutes
  later the idle limit killed the process and `judge` turned
  `Ended::IdleTimeout` into a timeout failure, dropping the answer.
  `harness.rs`'s `judge` now hands a timed-out job to `timed_out`, which asks
  the adapter's `outcome` first and takes an `Outcome::Done` as the outcome; a
  timeout with no finished result fails as before. Tests (cross-platform
  `timeout_tests`): a printed result survives a timeout, a timeout without one
  still fails.

- The phone shows one live progress line while a tab works (owner's ask,
  2026-12-15; Hermes's `Working — 24 min — terminal`): `Chat::progress_text`
  builds `⏳ Working — 24 min — ask_project PMS` from `busy_for` (`under a
  minute` first, then whole minutes, so the line changes at most once a
  minute) and the lead's latest `lead → …` tool line, else the busy label
  (`lead`, `planner`, `run`, `btw`), clipped to 48 characters on one line.
  `Screen::drain_remote` ticks it per tab: a changed line sends
  `Outbound::Progress`, an idle tab sends `Progress { text: None }`. The
  Telegram sender keeps one message id per (chat, topic): the first line is
  `sendMessage` (`BotApi::send_message` now returns the id), the next ones
  `editMessageText` in place, `None` `deleteMessage`; an edit failing with
  400, ThreadGone or NotModified forgets the id so the next line starts a new
  message. The web page keeps its own working state. Tests: the text, its
  fallbacks and its clipping; a progress line sent once, edited, deleted; a
  lost message starting a new one; and a screen tick sending once, again on
  a new minute, and removing it when idle.

- Telegram replies that take several messages say which one each is (owner's
  ask, 2026-12-15): `send_parts` appends `(1/3)`, `(2/3)` … after a blank line
  at the bottom of every part when `split_outbound` gives more than one; a
  reply that fits one message is unchanged. Tests: two parts end `(1/2)` and
  `(2/2)`, a short text carries no number.

- The lead's tools are the lead's own when yolo is on (owner's ask,
  2026-12-15): `LEAD_ROLE` says the tools are there to reach for — delegate
  a change the message needs instead of asking whether to, look a project's
  name up with `list_projects` and `ask_project` it when the answer or the
  change lives in that project instead of guessing or asking the owner — and
  `# This message` gains a `tools:` line beside the `shell:` one: yolo on
  says delegate, list_projects and ask_project are the lead's to call on its
  own judgement without asking the owner first; yolo off says to name the
  tool it would use and wait for the owner's answer. Same split, same reason:
  Claude Code replays `LEAD_ROLE` on resume, so the per-message rule lives in
  the prompt. Tests pin both lines and every tool name in `LEAD_ROLE`.

- Shift+Enter starts a new line in the chat input (owner's ask, 2026-12-15):
  `handle_key` turns Enter with SHIFT (or CONTROL) into a `\n` at the caret,
  and Ctrl+J does the same for terminals that cannot tell Shift+Enter from
  Enter; the `/` popup no longer completes a command on a modified Enter.
  `input_wrapped` splits at `\n` and hard-wraps each line, and `input_caret`
  gives the caret's row and column in those rows (the old `cursor / width`
  put it on the wrong row after a break). `TerminalGuard` pushes the kitty
  keyboard protocol's `DISAMBIGUATE_ESCAPE_CODES` flag on enter and resume and
  pops it on suspend, drop and the panic hook, so a terminal that speaks it
  sends CSI-u for Shift+Enter; the legacy Windows console API refuses the
  sequence and the error is ignored. Tests: Shift+Enter then Enter sends one
  message with the newline in it, Ctrl+J and Ctrl+Enter are newlines too, a
  modified Enter inside the `/` popup starts a line instead of running a
  command, and the wrapped rows and caret after a newline (also before a full
  row).

- `/resume` in the TUI takes a session's name or its short code (owner's ask,
  2026-12-15). The session list now labels a session `2026-12-15 10:12  #ab12
  title` (`sessions::code_of`: the four hex characters after the id's last
  dash), and `resolve_session_target` — the resolver the phone already used —
  also takes the code with or without `#`, in either case, and a piece of the
  id (a date, or a date and time: `20261201`, `20261201-1012`), after an exact
  id and before a title piece; two sessions sharing a code come back ambiguous
  rather than guessed. The TUI's `resume_session` resolves instead of handing
  the raw argument to `open_session`: one match opens it in the active tab's
  folder, several say how many with their labels and open the list, none says
  `no session matches "…"; /sessions lists them`. The slash command and the
  phone's usage now read `/resume [<id|code|title>]`. Tests: the resolver on a
  code, a code in either case, a shared code as ambiguous, a date and time,
  a date; and a screen test where `/resume #cd34` opens the coded session,
  `/resume billing` opens by title piece, `/resume nope` says so, and
  `/resume #ab12` switches to the tab already open instead of opening a second.

## In 0.2.21 (released 2026-12-15)

- The release workflow released 0.2.21 on its own again (run 49404425953 on
  17c308a, the automerge fix): `test` green -> bump 0.2.20 -> 0.2.21 -> publish
  -> push `chore: release 0.2.21`.

## In 0.2.20 (released 2026-12-15)

- Auto-merge ran for real on PR #43 (branch `docs/status-0.2.20`): `test`
  green on the pull request -> squash merge -> branch deleted -> main commit
  `a0923cd`. But that merge was made with the workflow token, and **a push
  made with the workflow token starts no workflows**, so no `test` ran on main
  and no `release` followed. `automerge.yml` now asks for the release itself
  (`gh workflow run release.yml --ref main`, `actions: write`) — the pull
  request's test run was the green check `release` would have waited for.

- The release workflow released on its own for the first time (run
  49400466039, on 0db5cdf): `test` green on `main` -> bump 0.2.19 -> 0.2.20 ->
  `cargo check --workspace` -> `chore: release 0.2.20` -> `cargo publish
  --workspace` -> push of the release commit with `github.token` in the URL.
  crates.io now holds 0.2.20 of `onerig-core`, `onerig` and `onerig-gateway`,
  and `origin/main` is the workflow's own `chore: release 0.2.20` commit.

## In 0.2.19 (released 2026-12-15)

- `LeadMode::start` takes one `LeadStart` struct (config, session, halt,
  repo, data_home, projects_path) instead of seven arguments: adding
  `projects_path` as an eighth tripped CI's clippy `too_many_arguments`, which
  also retired the unused `tx` parameter and its import. The `test` run on
  b52a614 was red on all three systems for that one lint; the local clippy
  runs had not passed `-D warnings`.

- `list_projects` (slice 2b, 2026-12-15): the lead's fifth MCP tool answers
  the registry — `{"projects": [{"name": "PMS", "folder": "…"}]}` — read from
  the path `LeadMode::start` hands `LeadTools::set_projects_path` (the
  screen's config dir); without a path the tool refuses with "this session has
  no projects registry". `LEAD_ROLE` names it, and the Claude and Codex
  allow-lists carry it (`mcp__onerig__list_projects`, `"list_projects"` in
  `enabled_tools`). Tests: the tool refuses without a registry and answers a
  saved one; the MCP tool list and the lead_mode integration test now name
  five tools.

- The release workflow ran for real (2026-12-15, owner's manual run on
  0521184): it bumped 0.2.18 -> 0.2.19, refreshed the lockfile, committed,
  and `cargo publish --workspace` **succeeded** — 0.2.19 of `onerig-core`,
  `onerig` and `onerig-gateway` are on crates.io — but the push of the
  release commit failed: the checkout keeps no credentials
  (`persist-credentials: false`), so `git push` had no token ("could not read
  Username"). The push step now carries `GH_TOKEN: ${{ github.token }}` in
  the URL. Because crates.io already holds 0.2.19 while main's Cargo.toml says
  0.2.18, the version files are bumped to 0.2.19 by hand in a `chore: release
  0.2.19` commit so the next workflow run bumps to 0.2.20 and does not try to
  publish a version that exists.

- Slice 2 of `ask_project` (2026-12-15): an idle tab already in the asked
  project answers the ask — the owner's own active tab there first, else the
  newest idle one — so an ongoing conversation in that project continues
  instead of a fresh tab each time; when every tab in that project is busy the
  ask is refused with "project X is busy: its tab is working on something"
  rather than queued or doubled. An unknown project's refusal now carries the
  registry (`registered: PMS, PMS-Backend`), so a lead that guessed wrongly
  learns the names; a `list_projects` tool stays open (slice 2b). Tests: the
  idle tab is reused with no third tab opened and keeps the exchange, a busy
  tab refuses and nothing is opened behind it, and a wrong name is answered
  with the registered list.

- Session ids no longer repeat within a millisecond (found by CI: the Linux run
  of 2026-12-14 failed `chat::remote::tests::new_in_a_project_tabs_topic_opens_
  there_and_maps_its_made_topic` because `/new` in a topic, right after
  `/project`, asked for a second tab in the same folder in the same
  millisecond — `run_id` mixes only the millisecond and the pid, so both got
  the same id and `SessionDir::create` refused the second. `new_session_id`
  now mixes a per-process counter into the pid's place, and `open_tab_in`
  retries the next id when a session folder is taken anyway (another onerig, a
  reused id). Tests: 500 ids for one millisecond (a fixed clock, `session_id_at`)
  are all distinct — a first version of this test asked for 500 ids with the
  real clock and failed on Windows CI with 498: the id's suffix is only 16
  bits, so ids collide by birthday across milliseconds, which is exactly why
  `create_session_in` retries — and `create_session_in` passes a taken id over
  for the next one.

- CI, auto-merge and releases (owner's ask, 2026-12-15; README's "CI,
  auto-merge and releases"): `.github/workflows/automerge.yml` merges a pull
  request from this repository (squash, branch deleted) when `test` finishes
  green on it, leaving forks for a person; `release.yml` runs after `test`
  finishes green on `main` — skipping a `chore: release` head commit — bumps
  the patch version in `Cargo.toml` and the two `onerig-core` pins, refreshes
  `Cargo.lock`, commits, publishes `cargo publish --workspace` **before**
  pushing so a failed upload leaves main at the old version, and can be run by
  hand with workflow_dispatch. Needs one repository secret,
  `CARGO_REGISTRY_TOKEN` (crates.io token with publish scope), which the owner
  adds; until then the release job fails at its publish step and pushes
  nothing. The bump script was tried locally on copies (0.2.18 -> 0.2.19 in
  all three files) and both workflows parse as YAML.

- `ask_project` (slice 1 of the cross-project design, `docs/designs/cross-project/
  design_draft.md`): a lead in one project can now ask another registered
  project's session and get its answer. The fourth lead tool
  `ask_project { project, message, seconds }` is published in `mcp.rs` and
  listed in `LEAD_ROLE`; `LeadTools` holds the one open ask
  (`take_project_ask` once, `answer_project` by id) and blocks on its condition
  variable exactly as `ask_owner` does. On the screen, `Screen::drain_all`
  takes the ask, resolves `project` through the same `project_folder` `/project`
  uses, opens a new tab there, sends the message as a planner turn with the
  owner's tab left in front, and the target tab's `finish_turn` answers the
  waiting tool with the planner's reply (or the reason it failed or was
  stopped); an unknown project or a tab that cannot open answers the tool with
  the refusal at once. The harness allow-lists in `adapter/claude.rs` and
  `adapter/codex.rs` name `ask_project` too — without that the lead could not
  call it. Tests: the tool's wait, one ask at a time, a refused id, a refusal
  posted back, stopping, the schema list (four tools), the screen opening the
  project's tab and returning its planner's reply with both transcripts
  keeping the exchange, and an unknown project answering with the refusal and
  opening no tab. Slices 2 (reuse the project's idle tab, `list_projects`) and
  3 (`delegate_in`) are not built.

- Working across registered projects (owner's report, 2026-12-15: a lead in one
  project cannot work in or even talk to another registered project, and a
  worker that could write was unusable because the task belonged to another
  folder). Design, `docs/designs/cross-project/design_draft.md`: a tab is
  bound to one folder, so a run in another repository is a second run there and
  `delegate` cannot grow a `project` argument; the chosen shape is a fourth lead
  tool, `ask_project { project, message, seconds }`, which makes the screen open
  a tab in that registered folder, send the message into it as a planner turn
  and return that turn's answer to the waiting lead. Rules: an unknown project
  is an error listing the registry's names, a busy target refuses instead of
  queueing, depth one (a tab answering a project ask cannot ask onward), no
  implied permission (`/yolo` stays the owner's, in the target tab), a timeout
  rather than a hang, and a fresh tab per ask in slice 1. Slices: 1 the tool and
  the relay, 2 reuse the project's existing idle tab and a `list_projects` tool,
  3 `delegate_in` so the lead can hand work to another repository with that
  repository's own review and commits. Slice 1 is next; nothing is built.

## In 0.2.18 (released 2026-12-14)

Seven commands for everyday work (`/copy`, `/lanes`, `/resume`, `/scroll`,
`/diff`, `/export`, `/rewind`), a Ctrl-K palette over all of them, a meter row
after every job of every harness, the Freehand worker harness, the planner and
reviewer asked to point at names rather than line numbers, `/corrections`, an
export that says which lanes and which version wrote it, the onboarding recipe,
and a chat that can be scrolled to the top and typed into past one row:

- CI was red on every OS from the release commit on: the newer stable clippy
  (1.100) rejects `filter(..).next_back()` on a double-ended iterator, and
  the Freehand adapter's `result_of` used it to find the last `result` line.
  It now calls `rfind`, which returns the same line; no behaviour changes,
  and the existing Freehand tests cover it.
- The kibitzer could never run (found by the 2026-12-14 live check of step 58:
  the transcript said `kibitzer kb skipped: the kibitzer's call failed` with a
  3 ms, zero-token job). Its lane is named by `[run] kibitzer` and sits in no
  role chain, and `sort_lanes` built adapters only for the chains' lanes, so the
  job had no adapter to run on and failed before it started. `sort_lanes` now
  adds the kibitzer lane beside them, and the skip reason carries the harness's
  own sentence (`the kibitzer's call failed: <message>`) instead of a bare
  guess. Tests: the adapter is built for a kibitzer lane no chain names (this
  one fails without the fix), and a run whose kibitzer lane answers puts two
  lines into the task and into `State.kibitz`, and whose kibitzer call fails
  names the failure in the record. Live 2026-12-14, the same run as before on
  the rebuilt binary: `⏱ reviewer kb · ctx 15.3k · in 4.2k out 206 (cache 11.0k
  read) · $0.00 · 6.9s` and `kibitzer kb: 3 line(s) for this task`, its lines in
  the worker's hand-over; the run went on to a worker and a `revise` verdict
  (the model staged `__pycache__` artifacts) and paused at one attempt.


- Read PAL/Zen and OmO for ideas (owner's ask, 2026-12-14) and left the
  notes in `docs/designs/inspirations/pal-zen-and-omo.md`: what the three
  shapes are, a table of what onerig already ships (reviewer chain,
  `second_opinion`, `delegate`, resume and hand-over, memory, role chains,
  profiles), five ideas that are not already here — a Kibitzer that checks
  the lessons against the task before a worker starts, a stance for
  `second_opinion` (Zen's `consensus`), intent model profiles resolved down
  a chain with the skipped rungs named, a role-carrying read-only `consult`
  like PAL's `clink`, and per-lane context-window awareness (step 31c) —
  and four shapes to refuse (a Python MCP server in the middle, `--yolo`
  sub-CLI presets, keyword triggers, an external CLI editing inside the
  lead's session). The Kibitzer became step 58 and the rest stayed ideas; the
  order is the owner's.

- Scrolling reaches the top of a long chat (owner's ask, 2026-12-14: the
  conversation "only goes so far"). The scroll was capped at the transcript's
  line count, not at what it draws, so every message that wrapped into two or
  three rows put part of the history out of reach; `Chat::scroll_by` now caps
  at `Chat::max_scroll`, which each draw sets to the conversation's rows less
  the rows on screen (the `↓ more below` note's own row counted in, else the
  first row could never come into view), and `Screen::draw` trims a scroll the
  last draw left too long. A new line no longer snaps a scrolled transcript
  back to the line count — the distance from the bottom is the owner's — and a
  scroll past the top shows the top page instead of an empty conversation.
  `render` and `render_conversation` return that bound, which the screen keeps.
  Tests: a wrapped 40-line chat whose scroll reaches its banner, PgUp 200 times
  through the screen's own draw and key path, a push while scrolled that keeps
  its place, and an over-scroll that shows the top page.

- The input box wraps and grows with the owner's text (owner's ask,
  2026-12-14: text pasted or typed past one row could not be seen). A line
  longer than the row wraps under the prompt instead of being cut by the
  frame, the box takes one row per wrapped row up to eight, and it scrolls
  its rows to keep the caret in view. The text is hard wrapped at the row's
  width, so the caret's row is its character index divided by that width;
  rows are counted in characters, as `fit` does.

- A working tab shows a turning spinner and how long it has been working
  (owner's ask, 2026-12-14: an action should be seen the moment Enter is
  pressed, as in Claude Code, pi, Copilot CLI and OpenCode). The status chip
  is `⠋ run · 12s`, and a line under the conversation reads `⠋ run is
  working · 12s · /stop to cancel` (a `/btw` side turn alone says `⠋ btw is
  working`). The screen's loop turns every working tab's spinner every 90 ms
  and draws only while one runs, so an idle screen redraws nothing;
  `Chat::sync_busy_clock` starts the clock with the action and clears it when
  it ends, so the seconds are the action's own and a timed-out frame with
  nothing running changes no state. Tests: the wrapped rows and their indent,
  the box's height and its cap, the scrolled box that keeps the caret, the
  caret on a wrapped row, both spinner surfaces, the minute roll-over, and a
  timed-out frame that turns a busy spinner and leaves an idle screen alone.
  The tab bar's working marker turns too: it is the tab's own frame, so two
  tabs working together do not turn in step (a yellow `●` before).
  `cargo test --workspace` is green but one `onerig-core` test, and `clippy`
  reports 27 `unnecessary_to_owned` errors in test code, both from this
  computer's newer nightly (`adapter::copilot`'s usage path prints `\r\` where
  the test expects `/`) and neither touched here.

- Freehand as a worker harness (step 59, owner's request, 2026-12-14;
  `docs/designs/freehand/design_draft.md`): `harness = "freehand"` drives
  `freehand -p - --json` with the prompt on stdin, `--resume <id>` for a kept
  session, `--effort`, and a `base_url` as `--provider openai-chat --api-base
  <url> --api-key-env OPENAI_API_KEY`; text arrives as deltas and is
  accumulated, each `tool_start` becomes a tool line from its `args.command`,
  and the closing `result` line supplies both the outcome (`done`, `error`,
  `interrupted`, `stopped_usage_limit` → `FailureKind::Quota` by name) and the
  usage, with `cost_usd` turned into `cost_micros`, so the meter row carries a
  real price and `reports_cost()` is true. Worker only: Freehand has no
  JSON-schema flag, so `auto_role_lanes` refuses it for the planner and the
  reviewer with the sentence pi and hermes get, and `models.toml` refuses it
  too; config takes `bin`, `model`, `base_url`, `account` (`FREEHAND_HOME`),
  `effort` and `price`, and no `provider`, `mode` or vendor-terms flag. No
  `/raw` (its screen takes no first message), no `onerig login` (its own
  `login` is the way in), no quota probe and not on the `/model` picker. Built
  from a real capture: Freehand 0.1.5 on WSL2 Ubuntu, pointed at a local Ollama
  (`crates/onerig-core/tests/fixtures/freehand/`), which is why no credential
  sits in the fixture; open: a `stopped_usage_limit` capture, a `--resume`
  capture, and the owner's first live lane. Sixteen tests, none needing the
  harness.

- `/corrections [<task>]` and an export that says who wrote it (the fourth and
  fifth ideas taken from the Agentic Context Framework, 2026-12-14):
  `/corrections` reads the latest run's own log and prints every verdict with
  its attempt, its summary and each issue as `· <file> — <note>`, so what a
  reviewer caught is visible after a pause or a resume instead of only in the
  moment; a bare `/corrections` names the run, `[<task>]` narrows it, a run with
  no verdict says so. `/export`'s Markdown now opens with the provenance a
  generated document needs: the run and its phase when one is open, then each
  role's chain with harness and model (`worker: w1 [opencode · …] → …`), and the
  onerig version beside the timestamp — on the artefact onerig writes itself,
  because a worker's own notes cannot be trusted to say who wrote them.
  Tests: the command's own row (twelve counts and its usage), the parse, three
  verdicts over a hand-built run (a revise with an issue, an approve, and a
  second task), the task filter, an empty run, and the export header. Live
  2026-12-14 on the earlier `opencode` run: `/corrections` printed
  `t1a1 revise: …` with its two issues (the unmet pytest criterion, the
  `__pycache__` byproduct) and `t1a2 approve: …`, and the export's header read
  `- lanes: planner: oc [opencode · opencode/deepseek-v4.1-flash-free]; worker:
  …; reviewer: …` with `- exported: … with onerig 0.2.17`.

- The planner and the reviewer point at names, not at line numbers (the second
  idea taken from the Agentic Context Framework, 2026-12-14): `PLANNER_ROLE` now
  asks for the files a task touches and the functions or types it changes,
  forbids line numbers because they go stale after the first edit, and requires
  a count to carry its list; `REVIEWER_ROLE` says which file and which function
  it looked at, and that a claim it cannot point at, or a count without its
  list, is not evidence. Both are appended sentences, so the adapters' tests
  that read only the prefix still hold, and a new test keeps the three
  sentences from being edited away.

- The onboarding recipe (the first idea taken from the Agentic Context
  Framework, 2026-12-14; `docs/onboard.md`, pointed at from the README): six
  tasks that give a repository the context an agent needs — an architecture
  overview, its verification against the source, `AGENTS.md`, one deep dive per
  complex area, an audit, and a review by a model that wrote none of it — with a
  `[profiles.onboard]` (cheap worker, another model reviewing), the one-line
  goal to paste, an acceptance criterion per task to check the plan against, and
  the three claim rules a document needs (only what you can point at; a count
  needs its list; never a line number). No code: the run, the worktree, the
  reviewer and the resume already exist. With it, the third idea: a locator in
  `AGENTS.md` saying which crate or folder holds what a change touches, so an
  agent reads three paths instead of searching for them.

- What onerig could take from the Agentic Context Framework (owner's ask,
  2026-12-14; `docs/designs/inspirations/agentic-context-framework.md`): all 27
  files of `ichbinsoftware/agentic-context-framework` read at `main`, the 60 KB
  agent specification only in parts (hard rules, state management, retrieval
  discipline, stage list, ADC policy); nothing installed or run. It is a method
  plus prompts rather than software: three context pillars (`AGENTS.md`,
  `docs/ARCHITECTURE-OVERVIEW.md` + deep dives, `docs/adc/` decision records),
  and a seven-stage onboarding pipeline run as separate model sessions —
  generation on a cheap model, verification and review on a stronger one in
  fresh sessions so a reviewer cannot confirm what the generator wrote, a
  `docs/.acf-state.md` checklist that resumes an interrupted run, and a
  provenance footer (created/updated by model id, stage, `Review status`).
  Mapped: its stage list is a plan, its checkpoints are `state.json`, its model
  switching is the role chains, and its reviewer independence is what
  `review_other_model` already enforces. Genuinely missing here: an onboarding
  *plan/profile* written down, provenance on the files a run writes, the three
  claim rules (only what you can point at; a count needs a list; name functions
  not line numbers), a locator in `AGENTS.md`, and a per-run corrections list.
  Refused: the five copies of the 60 KB stage specification, "no delegation",
  docs-as-deliverable, and manually scheduled maintenance. Nothing built; the
  note says any order is safe.

- The meter row (the first idea taken from Freehand, 2026-12-14): every
  finished job now leaves one muted row in the conversation —
  `onerig  ⏱ worker w1 · ctx 14.6k · in 8.1k out 1.2k (cache 6.0k read) ·
  $0.04 · 12.4s` — where `ctx` is the prompt the request carried (input plus
  cache read and write), which onerig never showed, and the seconds are new:
  `StateEvent::JobUsage` gained `elapsed_ms` (serde-default, so the log format
  stays v1), measured around `Machine::job` and recorded with the usage. The
  numbers are compacted to `12.4k` / `1.11M` and `900ms` / `12.4s` / `2m 05s`
  in `chat/format.rs`; `--plain` keeps its own long line. Tests: the row's
  exact text, a row with neither price nor time, the compaction helpers, and
  a run whose three jobs all report an elapsed time. Live: read from one
  planner turn of a real run on an `opencode` lane before this row existed.

- What onerig could take from Freehand (owner's ask, 2026-12-14;
  `docs/designs/inspirations/freehand.md`): Microsoft's harness read at its
  README, docs and source (`prompt.md`, `cli.py`, `ui.py`'s `JsonEvents`,
  `runtime/agent.py`, `meter.py`, `session.py`, `acp.py`), nothing installed.
  As a harness it fits a **worker** lane exactly — `-p TASK` unattended,
  `-p --json` with a versioned event stream, `result.usage` carrying onerig's
  five usage fields, `--resume`, `--model`/`--effort`, `--api-base`, and
  `FREEHAND_HOME` per account — and nothing else: no schema for a planner or
  reviewer, no Windows (WSL2 only), and no permission model, so a Freehand
  worker is guarded less than a Claude or Codex one. As an idea it offers the
  per-turn meter line (context size, tokens with the cached share, cost,
  elapsed), per-turn snapshots (onerig's `/rewind` reaches only a task),
  a context the model may edit, and ACP, which `freehand acp` and `agy acp`
  both speak. Recommended order: the `freehand` worker lane (step 59, since built), then the meter line for every harness, then
  per-attempt snapshots. Nothing is built from it; the owner picks.

- `/rewind [<task>] [yes] [--force]` (the last of the five candidates, and the
  one with its own design: `docs/designs/rewind/design_draft.md`, built with
  the owner's four answers of 2026-12-14: preview then `yes`, a dirty worktree
  refused without `--force`, the memory entry left alone, the run left paused
  at the task). `rewind::plan` reads the run's `state.commit` records, names
  the target — the commit before that task, or `State.base_commit` for task 1,
  which the first task's start now records — the commits it would drop and
  every path `git status` reports. `rewind::apply` refuses a run that is not
  paused or done, resets the branch and worktree (`Git::reset_hard`, plus
  `Git::clean_untracked` under `--force`, which never touches an ignored file),
  forgets the task's attempt, issues, session, last end and output, and leaves
  `phase = paused` with the new `PauseReason::Rewound`, one `policy.rewound`
  log line, and the state written. The screen's `/rewind` previews first and
  performs on `yes`, and drops the stale run panel. Tests: 8 in `rewind` on
  real git (the target and the dropped commits, task 1 to the base, a missing
  base, a plain folder, a task past the plan, a dirty worktree refused then
  forced, the state and log after a rewind, a working run refused, and task 1
  leaving no task behind), the screen's parse and its three refusals, and the
  preview's own formatting. Open: `onerig rewind` on the command line, the
  phone, and plain folders (a shadow-branch reset, its own slice).

- Ctrl-K's command palette (the fourth candidate of the same note,
  2026-12-14). One overlay over the whole command table
  (`palette::Palette`): the query is matched against each usage *and* its
  description, the arrows choose, Enter runs the highlighted command, Esc
  closes, and typing or backspace widens the search again. Enter puts the
  command in the input line as the `/` popup's Tab does, but a command that
  takes no argument runs at once through the chat's own key path, so the
  palette adds no second parser. `Ctrl+K` was free; `Ctrl+P` stays the
  previous tab. While it is open it is the screen's only modal, so no key
  reaches the tab. Tests: the whole table listed and narrowed by a
  description, a query that matches nothing, Enter running the highlighted
  row, the arrows stopping at both ends, Esc, and a screen test through
  Ctrl-K → "lanes" → Enter running `/lanes`.

- `/scroll [<n>|all]` (the third candidate of the same note, 2026-12-14: the
  terminal's own search cannot see an alternate screen). The command takes the
  lines `/copy` takes — the same `last_lines` selection, 30 by default — and
  prints them on the *normal* screen: the loop suspends the guard, writes a
  header, the text and a closing line, resumes and repaints, so `Cmd+F`, tmux
  copy mode and any native tool find the conversation in the scrollback behind
  the screen. Nothing waits for a key, so a test drives it with the no-op
  control. Tests: the selection and its usage line, and the screen saying what
  it printed and coming back to the tab bar.

- `/diff` and `/export` (owner's picks from
  `docs/designs/inspirations/practical-ux.md` section 3, 2026-12-14).
  `/diff [<task>]` shows the run's work: the worktree against the current
  task's base (`Git::diff_against`, which stages nothing, unlike the runner's
  `task_diff`), the stat, any paths no revision has yet (`Git::untracked`),
  and the patch cut at 200 lines with the rest named; a task number prints
  that task's commit (`Git::show_commit`, found through the run log's
  `state.commit`) instead. `/export [<path>]` writes the conversation as
  Markdown — a header with the folder, the project and the time, then the
  screen's own lines — to `<repo>/.onerig/exports/<session id>.md` unless a
  path is given, and names the file. Tests: the patch's line cap and its
  "more lines" note, a short patch printed whole, the default export path and
  its header, an owner's path, and a folder with no run at all.

- What seven terminal agents do for practical work (owner's ask,
  2026-12-14; `docs/designs/inspirations/practical-ux.md`): Claude Code,
  OpenCode, pi, Codex CLI, Copilot CLI, Antigravity CLI and Cline, read at
  their docs and READMEs only. The note records what each offers for copying,
  searching, reviewing and coming back (Claude Code's `[` into the terminal's
  scrollback, `/diff`, `Esc Esc` rewind; OpenCode's key-per-action table with
  `messages_copy`, `session_export` and a `Ctrl+P` palette; pi's session
  trees, `/export` and `/share`; Copilot CLI's rewind and `/chronicle`; Cline's
  `/undo` checkpoints), where onerig stands after the `/copy`, `/lanes`,
  `/resume` and page-scroll work above, and five candidates cheapest first:
  `/diff [<task>]`, `/export`, a `/scroll` handoff to the native scrollback, a
  `Ctrl+P` command palette, and a `/rewind` to a task's commit. Nothing is
  built from it; the owner picks the order.

- A lane named after its model follows it (owner's ask, 2026-12-14: a lane
  still called `codex-gpt` after being pointed at Antigravity). When `/model`
  changes a lane's harness or model and the lane's name is the slug of the old
  pair (`<harness>-<model's first token>`: `claude-opus`, `codex-gpt`,
  `agy-gemini`), `config::follow_model_rename` renames it and moves its
  mentions in the three role chains, every profile and `[run] kibitzer`; the
  picker's summary names the move. A name the owner chose never moves, a slug
  already taken is left alone, and a lane with no model is untouched. Open: a
  session's own `models.toml` in another tab keeps the old name until it is
  reopened. Tests: the rename and its references, a chosen name that stays
  put, and a taken target that is refused.

- Three screen commands and a wider panel (owner's asks, 2026-12-14: the
  panel's lines ended in `…`, the conversation could not be copied, and no
  command reopened a session by id). `/copy [<n>|all]` puts the last 30 lines
  (or `n`, or all of them) on the clipboard through `clip` on Windows,
  `pbcopy` on macOS and OSC 52 (base64, 100 KB cap) elsewhere, and says how
  many lines went. `/lanes` prints every lane whole — name, harness, model
  and the panel's state — then the three role chains, since the panel cannot
  hold them. `/resume <id>` opens that session in its tab (a bare `/resume`
  is `/sessions`; a wrong id is refused with the reason). The panel is 50
  columns from 110 columns of terminal (36 below that) and a lane's name gets
  12 columns in the wide one, so a role line no longer ends inside the
  model. Tests: `copy` (default, a number, all, a usage error, an empty
  chat), `lanes` (every lane, harness and model, and the chains), `resume`
  (an id, bare, and `/sessions`), the clipboard's base64 padding and the
  OSC 52 size cap, and the wide panel's role row carrying the model whole
  while the narrow one is cut.

- The kibitzer (owner's choice, 2026-12-14, step 58; design
  `docs/designs/kibitzer/design_draft.md`, the idea is OmO's): one cheap call
  per run on the lane named by `[run] kibitzer`, run with `Role::Reviewer` so
  it is read-only on every harness, reads the project's lessons against the
  task and writes at most five trap lines into the state (`kibitz`) and into
  the block that closes every worker hand-over of the run
  (`handover::kibitz_block`, added after the 32 KiB budget so it can push
  nothing out). Nothing can stop a run: no lane, no lessons, a refused call,
  `NONE` or an unreadable answer only logs `kibitzer <lane> skipped: <why>`
  and leaves the worker exactly as before; a missing or off lane is refused
  when the configuration is read (`run.kibitzer`), `to_toml` writes the key
  only when set, and a resumed run reuses the stored lines. Open: lead mode,
  where the task is the lead's own choice; per-task lines; a timeout knob;
  a live run on the owner's lane; and a scripted end-to-end run, since the
  fake harness scripts one answer list for every lane. Tests: 9 in `kibitz`,
  2 in `config` (the lane name or off, and a missing or off lane refused), 1
  in `handover` (the block closes the hand-over and adds no file).

- The conversation scrolls a screen at a time (owner's report, 2026-12-14:
  "the chat only goes so far"). The keys moved eight rows per press, so a
  long transcript needed dozens of presses and read as a scroll that stops.
  `render` now returns the draw's `ScrollBounds` (the top and one page) and
  the screen keeps both on the active tab: PgUp/PgDn move a page, which is
  the body's own rows (23 on a 30-row terminal), and Ctrl-Home/Ctrl-End jump
  to the first row and back to the newest line while plain Home/End keep
  their job in the input line. The wheel is unchanged at three rows.
  Tests: a 400-line chat reaches its banner in 17 pages, the jump keys land
  on the first row and on the last line, and Home/End still move the caret.

- The web page's phone view shows the same working signal (owner's ask,
  2026-12-14, right after the terminal's). A working tab's activity line is
  `⠋ Executing · 12s` — the terminal's spinner frames, the phase, and the
  seconds the action has run — in the map's hamlet label, the list view and
  the panel's `Active:` line, and its dot breathes in CSS so the phone moves
  between snapshots. The server carries `busy_secs` in each village tab (from
  `Chat::busy_for`), so a snapshot a second keeps the count and an idle
  village wakes nothing; `prefers-reduced-motion` stops the breathing. The
  Telegram bot's own messages are untouched: an in-place status bubble is
  step 39. Tests: `village_shows_every_tab_and_rejects_stale_commands` pins
  `busy_secs` on the busy tab and its absence on the idle one, and
  `node --check` plus `tests/village.test.cjs` stay green.

- Not built, deferred by the owner (2026-12-14): `agy` as a lead (owner's
  request, 2026-12-13). What `agy` 1.5.24 on the Mac offers, checked
  without a model call: stream-json `init` carries `conversation_id` and
  `--conversation <id>` resumes it; `--settings` refuses `mcpServers`
  ("unknown setting"), and MCP servers live in the global
  `~/.gemini/config/mcp_config.json` (`agy mcp add`); a plugin in a
  customization root (`.agents/plugins/<name>/plugin.json` and
  `mcp_config.json`) is enabled by default per the embedded docs, but a
  scratch workspace plugin did not show in `agy mcp list` or
  `agy plugin list` (with the folder as cwd or through `--add-dir`);
  `agy acp` exists, and ACP takes MCP servers per session. Routes, lightest
  first: (a) a per-session plugin folder passed with `--add-dir`, which
  needs one live agy turn to see whether it loads; (b) `agy mcp add onerig`
  with the session passed in the environment, which changes the owner's
  global agy configuration; (c) drive `agy acp`, the largest build.
  `HarnessKind::can_lead` still names claude, codex and opencode only.

## In 0.2.17 (released 2026-12-14)

- GitHub Copilot CLI is a native harness (step 57, details in its row):
  `harness = "copilot"` drives `copilot --output-format json` with the
  prompt on stdin for planner, reviewer, worker and lead jobs, with the
  shapes taken from CLI 1.0.105's captured output. A live scratch run with
  three copilot lanes planned, worked, reviewed, retried and committed. The
  new `Adapter::job_usage` reads `--usage-output-file`, so a resumed
  session's usage is not counted twice. `/model` and the phone list Copilot
  with `auto` first and an effort step; on the owner's student plan the
  CLI offers only Copilot Fusion (`auto`), so the catalog's other Copilot
  models are a fallback for plans that offer them; accounts, BYOK and a
  live model list stay out (design section 6).

- OpenCode 2.4.6 still honours `OPENCODE_CONFIG_CONTENT`, but only in a
  server started with the client's environment. Every `opencode` command
  talks to the background service (`opencode serve --service`) unless given
  `--standalone`, and that service never sees the caller's environment;
  probes without the flag showed no inline config, which looked like 2.x
  ignoring it (2026-12-13). With `--standalone`, 2.4.6 migrates onerig's
  1.x keys on load: `permission.bash` becomes `permissions` rules with
  action `shell`, `task` becomes `subagent`, `mcp.<name>` becomes
  `mcp.servers.<name>` (the millisecond `timeout` fills `startup`,
  `catalog` and `execution`), and `provider`, `enabled_providers` and
  `small_model` become `providers`, `provider.use` policies and
  `agents.title.model`. Checked without a model call: `debug config`
  prints the normalized document, `debug agents` shows onerig's rules
  appended after the owner's file, `models` lists `onerig-gateway/<model>`,
  and a foreground `opencode serve` started a stand-in stdio server from a
  1.x `mcp.onerig` entry and reported it `connected`. (`opencode mcp list`
  is no probe: a cold location answers before its MCP plugin loads, so it
  printed "No MCP servers configured" even for a 2.x project file.) Jobs
  already passed `--standalone`; `OpenCode::interactive` (`onerig raw` and
  `/raw` on the screen) did not, so its worker denials, a gateway lane's
  provider and an account lane's `XDG_DATA_HOME` never reached a server.
  It now passes `--standalone` first, and the startup probe's `models`
  call does too: `doctor` checks an account lane with that lane's
  `XDG_DATA_HOME`, not the background service's login (a private server
  costs about 1.6 s on the owner's Mac). Key names stay 1.x while 2.x
  migrates them. Rules are last-match-wins, so a worker's `bash` `*` allow
  also re-allows the owner's own `rm -rf *` deny (onerig leaves `rm` to its
  guard). Live checks (2026-12-14, owner's go-ahead, in a toy
  repository under `target/live-opencode`): `onerig doctor` with an
  OpenCode lane answered `oc ok opencode v2.4.6` with no model call, so
  the probe's private server works. An `onerig run` (command planner and
  reviewer, OpenCode worker on `opencode/deepseek-v4.1-flash-free`,
  $0.00) attempted `git push origin HEAD`; OpenCode refused it by a
  permission rule, `result.txt` read `push: blocked` and the bare remote
  stayed empty. A second turn ran `rm -rf scratch.txt` and it executed
  (`result2.txt` `rm: ran`): the owner's own file denies `rm -rf *`, so
  only onerig's later `*` allow could have let it through — the inline
  config reaches the private server, and the owner's `rm -rf` deny is
  overridden as described above. A direct lead-shaped turn (`run
  --format json --archived --standalone --agent plan`, the lead's
  permissions, a stand-in stdio server in `mcp.onerig`) started the
  server, listed `status` and called it; the model answered
  `live-lead-ok`. The owner has no MCP servers of their own in
  `~/.config/opencode/opencode.json`, so none could load beside onerig's.
  Open: a lead turn through onerig's chat (the stand-in was not `onerig
  mcp`); the last-match-wins decision stays the owner's.
  Gates: fmt, clippy, `cargo test --workspace` green, crapper with
  `--threshold 10` exits 0 (`interactive` 4, `spawn` 7, `probe_spawns` 1),
  no dryer duplicate. Mutator has no operator for the new lines (0 mutants
  on either); the adapter tests that pin `--standalone` failed before each
  change (three for `interactive`, one for the probe).

## In 0.2.16 (released 2026-12-14)

- Claude jobs see the owner's customizations (step 56, details in its row
  of the table below): planner, reviewer, worker and lead jobs load the
  owner's and the project's `CLAUDE.md`, skills and plugins, with hooks off
  (`--settings '{"disableAllHooks":true}'` replaces `--safe-mode` and the
  lead's `--restricted`); a project's `AGENTS.md` is appended to the
  system prompt unless `CLAUDE.md` imports it; workers and the lead also
  see the owner's MCP servers, deferred through `ToolSearch`. `PLAN_SCHEMA`
  and `VERDICT_SCHEMA` now meet OpenAI's strict mode, so an OpenAI
  reviewer no longer fails with HTTP 400.

- The lead may merge and push when the owner asks (`[lead] yolo`, owner's
  decision 2026-12-13, design `docs/designs/lead/design_draft.md` 3.3a). The
  owner asked a lead over Telegram to bring its tasks' branches into the
  session branch and push, and it refused: its only shell was five
  read-only git commands. `yolo` is on by default; `/yolo`, `/yolo on` and
  `/yolo off` show and switch it on the screen and from Telegram (buttons),
  saved in `config.toml` (`yolo = false` is the only key ever written).
  With it on, a claude lead runs with `--permission-mode bypassPermissions`
  instead of `dontAsk` (on top of step 56's hooks-off settings), a codex
  lead with `--sandbox danger-full-access`, and an
  opencode lead with `bash` allowed; code changes still go through
  `delegate` and review. The shell rule moved from `LEAD_ROLE` into the
  per-turn prompt's `shell:` line, because Claude Code replays a
  conversation's first system prompt on every resume. `runner::Job` and
  `LeadLimits` gain `yolo`.
  Gates: fmt, clippy, 2261 workspace tests, every changed function under
  CRAP 10 (`Chat::dispatch_idle` went from 19 to 8 by moving the commands
  that take arguments into `dispatch_with_args`), only the two known
  dryer pairs; mutation on the changed production lines kills 17 of 18,
  the survivor equivalent (`OpenCode::interactive` passes `yolo = false`
  for a worker, and only a lead reads it), and a `--test-command true`
  control survives. Open: a live lead turn that merges and pushes on
  claude, codex and opencode (the owner's own OpenCode configuration
  denies `git push*` for every agent on the Mac, but OpenCode 2.4.6 applies
  the last matching rule and onerig's inline rules come after that file, so
  a yolo lead's `bash` `*` allow wins; see the next entry).

- Telegram shows `**bold**` and `` `code` `` as bold and monospace. Messages
  went out with no `parse_mode`, so a lead's Markdown arrived with its
  asterisks and backticks (owner's report, 2026-12-13). `remote::markup`
  now strips one-line `**x**` and `` `x` `` pairs and sends them as
  `entities` (offsets in UTF-16 units), which Telegram cannot fail to parse;
  an unmatched marker (`src/**/*.rs`) and fenced blocks stay as written.
  Live 2026-12-14, two runs on a scratch repo with the planner and the reviewer on an
`opencode` lane and the worker on a `freehand` lane reached through WSL (a
`wsl.exe` shim as the lane's `bin`, the Ollama endpoint as its `base_url`): the
first, on `llama3.1:8b`, started the job, printed its two `bash` calls as tool
lines, showed `⏱ worker fh · ctx 2.7k · in 2.7k out 219 · $0.00 · 4.5s`, ended
`done` with the model's summary, and the reviewer revised it because the model
had only read the files — an 8B local model does not edit, so the run paused;
the second, on a 14B model Ollama says does not support tools, showed the error
path: Freehand's `result` with `status: "error"` and `localhost answered HTTP
400: … does not support tools`, kept in `raw-1.log`, failed the job with that
sentence and left the meter row at `ctx 0 · in 0 out 0 · unpriced`. Gates: fmt,
clippy, the workspace tests (16 new: 12 in the adapter, 4 in the config). open: a
`stopped_usage_limit` capture, a `--resume` capture, a tool-capable local model
to finish a task, and the owner's first live lane | done |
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
| 26c | Phone commands with a menu (owner's ask, 2026-12-03, after hermes-agent; design docs/designs/remote-commands/design_draft.md draft 3 after an architecture and security review and an implementation-readiness review): the bot's commands in Telegram's "/" menu (`setMyCommands`, scoped to the paired chat), `/help`, `/new`, `/resume`, `/model` (show, and change a role's first lane and model), `/profile`, `/update` (asks first, `/update now` installs, the reopened screen reports the result), bare menu commands answering with usage or choices, choices as inline buttons backed by typed forms and single-use offers; `/update` keeps the Telegram token across the restart | done in the slices of design section 12: 1 (the token across a restart), 2 (the command table, the menu scoped to the paired chat and set at start and on pairing, `/help`, a bare `/btw` answering with its usage; the table gains a row with each command's slice), 3 (the `Outbound` and `Accepted` enums and every user, `reply_markup`, `answer_callback_query`, `allowed_updates`, offers and their clearing, the tap path, `remote_offer`; a bare `/go` or `/tab` answers with buttons), 4 (`/new` opens a tab, `/resume` offers the ten newest sessions or opens one by id; both move the phone's target and leave the screen's tab alone), 5a (`/profile` lists the profiles as buttons and switches with the screen's undoable save, refused while anything works or the model picker is open) and 5b (`/model` shows each role's chain, offers the providers the configuration already uses and their models as buttons, and saves a role's first lane with the screen's undoable save; screen-only lanes, busy tabs and an open model picker refuse it), 6a (the restart after an update passes the old version and whether cargo failed, the reopened screen reports the result on the screen, the phone and the web page, and an update from the phone will not wait for Enter) and 6b (`/update` asks with a button, `/update now` installs and restarts after the same refusals as `/model`, and the phone hears "updating…" before the screen closes, the screen giving the sender at most 60 looks 50 ms apart; mutation gate passed on every changed line) done; the owner's live check (design section 10) passed on 2026-12-04, all but tapping `update now`, which waits for the first release with 26c (a local build is the same 0.2.8 as crates.io, so the update would install the old one) |
| 26d | One Telegram topic, one session (owner's choice, 2026-12-03: topics in the private chat with the bot, not a group; Bot API 9.3, 9.4 and 10.5): `/remote topics on`, a topic the owner creates opens a tab and session, each tab answers in its own topic, `/new` and `/resume` give a session its topic, a deleted topic falls back to the chat (design section 11, draft 3 after an implementation-readiness review: bot results on a `BotEvent` channel, answers into the incoming thread, offers one per thread, a checked map file, a failed threaded send retried outside topics) | designed; probed with the real bot on 2026-12-04 (design 11.9 step 0): A1 is false (in Telegram Web and on the phone a message written outside topics opens a new topic named after it, and a send without a thread shows only under All Messages), A2 holds (a send into a deleted topic returns HTTP 400 "Bad Request: message thread not found"). Built in the three parts of design section 12: 7a done (the checked topic map `remote-topics.json` beside `remote.toml`, cleared on pairing and unpairing and left alone when it does not parse; getMe and setMySettings results on a `BotEvent` channel drained before updates, getMe retried until it answers; `/remote topics on|off`; `/remote` shows the mode; inbound routing by topic: a mapped topic reaches its tab or opens its session, a new topic opens a tab and session, one opened by a message outside topics is renamed "session N", another folder's topic and a session held elsewhere are answered, `/tab` is refused in a topic, and outside topics only commands reach a target that has a topic); 7b done (an answer goes into the topic its message came from; offers kept one per topic, a tap honoured only in its own topic, a tab opening or closing clears only the offer outside topics; every tab with a topic sends its planner answers and milestones into that topic, the target keeps the web page; texts for different topics are never joined; a send into a topic that fails is sent again outside topics, and "message thread not found" alone unmaps the topic with the note "the topic of tab N was deleted; /resume <id> gives it a new one"; the `/update` result leaves out the target tab while topics are in use); 7c done (`/new` opens a tab and asks the bot for its topic, named "session N", and answers with the topic's link once it is made, or that the tab stays without a topic; `/resume` links the topic a session already has or makes one named after the session's title, cut to 128 characters; in topic mode neither moves the screen nor the phone's target tab); done; next: the owner's live check (design 11.9 steps 1-5) |
| 26e | Remote control from Discord (owner's idea, 2026-12-03; `docs/designs/discord/concepts_brief.md`, enriched from `docs/designs/inspirations/hermes-agent.md`): a private "onerig" category on the owner's server where each channel is a session, made by the owner or the bot; a DM works like the Telegram chat without topics; Telegram and Discord at the same time; diff-based ("safe") startup slash-command sync and `/title` channel renaming; a channel deleted or moved out of the category ends its mapping; the Gateway WebSocket opened outward, so still no port; a voice channel beside each session's channel, the owner's speech handled like a typed message and short replies spoken, with onerig's web page (26b) as the screen since bots cannot share one (owner's idea, 2026-12-07; brief items 10 to 12, `docs/designs/inspirations/voice.md`) | brief only; draft after 26c and 26d |
| 27 | The tab bar and the mouse (design 6.10): the tabs on their own top row, always shown, with a `×` on every tab and `+ New` at the end; a click switches, closes or opens a tab, the wheel scrolls the conversation, and `/mouse` or `[ui] mouse = false` turns mouse reporting off so the terminal selects text again | done; the owner checks clicks and text selection in macOS Terminal and Windows Terminal |
| 28 | Gateway lanes, first the `claude` harness: a lane may sit behind a model gateway on this computer (magpie, LiteLLM…) by `base_url`, so model and account changes inside it keep the conversation (design docs/designs/continuity/design_draft.md section 3) | built: `base_url` on a `claude` lane (a gateway on this computer only: `127.0.0.1`, `localhost` or `[::1]`; a trailing `/v1` dropped), the job sets `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN=onerig` and `ANTHROPIC_DEFAULT_HAIKU_MODEL`, the probe skips `auth status`, save, the `/model` picker and the project summary keep or show `base_url`, and exhausting one gateway lane marks every lane on the same `base_url`. Open: the owner's live run through magpie (design 3.5), which also gives the failure fixture |
| 28b | `codex` behind a gateway (design section 3b): `provider = "gateway"` with a loopback `base_url` kept ending in `/v1`, its own `CODEX_HOME` config naming the gateway with the fixed key in `ONERIG_GATEWAY_KEY`, the schema in the prompt, a probe without a key check, picker edits that keep the gateway; shared pools now key on `base_url` and model | built; open: the owner's live run through magpie (design 3b.5) |
| 28c | `opencode` behind a gateway (design section 3c): a loopback `base_url` on an `opencode` lane kept ending in `/v1`, an `onerig-gateway` provider through `@ai-sdk/openai-compatible` in `OPENCODE_CONFIG_CONTENT` for every role, with `enabled_providers` and `small_model` so a project's own `opencode.json` cannot send work elsewhere, `-m onerig-gateway/<model>`, a probe of `--version` alone, a `#` variant refused, and the picker opening on the typed model name | built; open: the owner's live run through magpie (design 3c.5), which also shows whether OpenCode fetches `@ai-sdk/openai-compatible` from npm |
| 28d | LiteLLM behind gateway lanes (owner's ask, 2026-12-02). Checked against a real LiteLLM proxy with mock responses: the Messages, Responses and Chat Completions endpoints all answer; a budget overrun is HTTP 422 `budget_exceeded` ("Budget has been exceeded!"), a rate limit 429 `rate_limit_error`, a wrong key 401 "Invalid proxy server token"; current LiteLLM refuses to start without a master key | budget overruns, LiteLLM rate limits and its auth errors are now classified by all four adapters; open: a key for the gateway (`key_env`), which waits for the owner's decision, and the README examples |
| 28e | Help for gateways onerig does not run (owner's choice, 2026-12-03: onerig never installs or starts magpie or LiteLLM): `doctor` checks that something answers at each gateway lane's loopback address (a connection only, no model call) and, when nothing does, says how to start magpie or LiteLLM; the README gains step-by-step magpie and LiteLLM examples with their onerig lanes | done (2026-12-27); see Unreleased. open: the README's steps with a real magpie and a real LiteLLM |
| 29 | Continuation hand-over: after an attempt cut short (quota, time-out, failure, interruption), the next hand-over lists the steps that attempt took; an attempt without output no longer erases the earlier one's steps and text (design docs/designs/continuity/design_draft.md section 2) | done |
| 30 | `doctor` says when a harness CLI has a newer version and how to update it the way it was installed (from magpie; design docs/designs/doctor-updates/design_draft.md): the method and npm package are read from the binary's canonical path and from a small shim's content (npm, pnpm, bun, Homebrew formula with its tap from the receipt, cask, Claude Code's and OpenCode's installers), the latest version from `npm view` or `brew info` run from the home directory on threads with a 10 s limit, `claude` and `opencode` said to update themselves, `agy` never asked; off with `ONERIG_NO_UPDATE_CHECK`; the exit code is unchanged | built; open: the owner runs `onerig doctor` on their computer to see a correct line for each installed harness |
| 31 | An onerig gateway of our own: a separate, optional companion (its own crate and binary, "an onerig plugin") that speaks the model APIs and works with onerig's lanes, so the core still never calls a model API (owner's idea, 2026-12-02; docs/designs/inspirations/magpie.md) | designed: docs/designs/gateway/design_draft.md draft 2, after one independent review (31a `onerig-gateway`: loopback only, a token file and a lasting endpoint record, the three APIs passed through byte for byte except `model`, fail-over before the first event, clean stream endings, key and member states, `x-should-retry` for a group that is out, status file and log; 31b onerig reads the status for selection, panel and `doctor`, and `onerig gateway`; 31c mixed vendors (including member context-window awareness from docs/designs/inspirations/openviking.md); 31d translation). The owner's decisions are in section 13: token file, one vendor per group first, DeepSeek for the live run, the name `onerig-gateway`. 31a in progress: onerig's side is built (`onerig_core::gateway`: the shared data home, the endpoint record, the status file, `is_ours` and the token for our lanes; the `claude`, `codex` and `opencode` adapters send it, `/raw` too, and any other gateway still gets `onerig`). The `onerig-gateway` crate exists: `gateway.toml` is read and checked (section 3), `onerig-gateway check` prints the lanes to paste, and the token is made 0600 in a 0700 folder. `onerig-gateway serve` answers on loopback: it checks Host, Origin, the token, Content-Length (411, 413 at 32 MiB) and the in-flight cap (503 above 32) before it reads a body, routes the three APIs by path, finds the group by `model`, sends the body on byte for byte with only `model` changed to the first member that has its key, passes on a short list of headers each way, follows no redirect, and copies event streams through chunk by chunk as they arrive. A stream is held back until its first event that is not a ping (or 64 KiB): a stream that ends before one is a 502 in the endpoint's shape, a first event that is an error is recognised (passed on until fail-over comes), a stream cut before the API's last event, or idle past the read limit, gets that API's error event and a clean chunked end, and a harness that leaves closes the upstream connection. Fail-over is wired into `serve`: a group's ready members are tried in order; what each answer means for its key and member (section 4.4's table, with `retry-after` and the Anthropic and OpenAI reset headers) is applied to the key and member states, the starred rows only once another member answers or the group ends out (every member failing starred passes the last answer on unchanged); a group with no ready member gets section 4.5's answer without an upstream call; `count_tokens` goes to the conversation's member or the first ready one, is read whole and changes no state; the time before the first event is capped at 3 minutes over every member, checked before each further member is tried; a non-streamed answer whose read fails after its headers cools its member and moves on; a refused key stays refused when a spent answer from another request comes later; and a stream that ends early, or an error event later in a stream, cools its member even when the harness has already left. A member already being tried is not cut at 3 minutes; its own limits (90 s to the headers, the idle limit) end it (owner's choice, 2026-12-03, design section 13, decision 5). Conversations stay on their member (section 4.2): a request's conversation is `metadata.user_id` (Messages), `prompt_cache_key` or the `session_id` header (Responses), or else a SHA-256 of the text of the system and the first user message, read without parsing the whole body; the member whose answer goes to the harness (a stream's member from the moment its relay starts) is tried first while it is ready, so a conversation stays on it after an earlier member comes back and moves only when its member fails; the map is per group, holds 10,000 entries and drops one unused for 24 hours, and `count_tokens` follows it without changing it. The status file (section 6) is written when `serve` starts, right after a request changes a key or member state, and every 10 s, all from one thread; a member shows the first of `refused` (also for a `key_env` that was unset at start, with reason `no key`), `spent` with `retry_at`, `cooling` with `until` (none when only a restart ends it) and `ready`; Ctrl-C, SIGTERM and SIGHUP stop `serve` cleanly and delete the file, and a start that fails after writing it deletes it too. `onerig-gateway status` prints the file as a table with UTC clock times, or says the gateway is not running and exits 1 when the file is missing, unreadable or older than 30 s. The attempt log (section 6) gets one JSON line per upstream attempt in `log.jsonl`: when it went out, group, member, the conversation as the first 8 hex digits of a SHA-256, the member's status and milliseconds to its headers (`null` for a member that could not be reached) and the outcome (`next member` only when another member was tried after it, `passed on`, `replaced` when the gateway's own error went to the harness instead, `group out`, `streamed`, `ended early`, `harness gone`); a failed attempt's line waits until the next member is tried or the request ends, and a stream's line until it ends; no body, header, key or URL; lines are written under one lock and the file is renamed to `log.1.jsonl` at 10 MiB, a failed write or rename only printed on stderr. The harness check of section 12 is done for Claude Code 2.1.336 and OpenCode 2.4.1 in the cloud: `crates/onerig-gateway/examples/harness_check.rs` (tested like other code) runs one worker job through onerig's own adapter and the gateway to a scripted fake upstream with two members and no key, in four cases (every member out, out but renewing within 60 s, a stream cut after its first events, a 200 whose first event is an error); both harnesses fail at once on the group-out 429 with `x-should-retry: false` (`Quota`), wait out a short `retry-after` ten times while printing a line before each wait (`Quota`), and end an overloaded group as `Unknown`; Claude Code recovers from a cut stream by retrying without streaming, which the gateway sends to the other member; the eight outputs are fixtures in `crates/onerig-core/tests/fixtures/` with tests that pin their classification. Found and fixed: a Chat first event of OpenAI's type `server_error` was relayed instead of failing over. Next for 31a: the owner runs the check for `codex` (`cargo run -p onerig-gateway --example harness_check -- --harness codex --case <case>`), then the owner's live run. 31b in progress: worker selection reads the gateway's status file. `gateway::View` reads the endpoint record and the status file once per decision, a file older than 30 s counting as none (`gateway::FRESH_MS`, which `onerig-gateway status` now uses too); `quota::current_for_lane` gives a lane on our gateway (a `claude`, `codex` or `opencode` lane, whose harness sends our token, at the gateway's address; a `pi` lane there sends none) its group's report (some member ready: all left and no reset; none ready: none left until the soonest cooling member's `until`, or with no reset when only spent or refused keys or members cooling until a restart are left; a member cooling past its `until` counts as ready) and never its pool's report from `quota.json`, and any other lane its pool's report as before; so selection passes over a gateway lane until its group's first member is ready again, and a ready group reported after a `Quota` mark lets the lane run again. The chat panel shows a gateway lane as `gateway <ready>/<members>` (green only while a member is ready), `gateway not running` or `gateway has no group <model>`; `onerig doctor` leaves the quota part off a gateway lane's line and adds one line per group its lanes use, each member with its state (`ready`, `cooling until <time>` or `until restart`, `spent, tried again at <time>`, `refused`), or `gateway: onerig-gateway is not running`; these lines never change whether doctor reports the lanes ready. `onerig gateway <args>` runs `onerig-gateway <args>` from `PATH` attached (Ctrl-C reaches the companion while onerig waits) and exits with its code, a code outside 0 to 255 counting as 1; it is answered before clap, so even `--config` and `--help` reach the companion unchanged, and after the Telegram token is taken out of the environment, so the companion never inherits it; without `onerig-gateway` it says `cargo install onerig-gateway` and exits 127. 31b is built; done when the owner sees a group's state in the panel and in `doctor` during a live run (design section 12) |
| 32 | Harness-first `/model`, per-session model overrides, and clean implicit Telegram topic routing (design `docs/designs/harness-models/design_draft.md`): replaced provider-first `/model` with `Role -> Harness (claude | codex | antigravity | opencode) -> [Group] -> Model -> [Effort]`, offering installed harnesses alongside configured ones and unlocking Antigravity direct across all roles once vendor terms are accepted; added trust-checked per-session overrides persisted in `.onerig/sessions/<id>/models.toml` (`default` vs `session` scope in TUI picker with `s`/`r` and in phone/web `/model`, `Lanes · session` header, editable independently across tabs, `/profile` reading `base.config`, surviving reopen); deferred tab creation on implicit Telegram `forum_topic_created`, answering global/control commands (`/help`, `/status`, `/pair`, `/tab`, bare `/resume`, `/profile`, `/update`, `/model`, `/model reset`) without opening empty tabs and letting `/new` and `/resume <id>` claim the topic directly; fixes after the review of 0c8fb04..d186cf5 (branch `model-override-fixes`): a session save runs the load path's checks first (`config::check_session_models` re-reads the models as `models.toml` would hold them), so a chain the reopen would ignore (a pi or command lane anywhere in any role chain, or an untrusted lane) is refused with a message instead of being reported as saved, from the picker and from the phone alike; `/model reset` builds the default lanes before it clears `models.toml`, so a failed rebuild keeps the override, returns false and records no reset. Known limit for the owner: `models.toml` keeps every lane of every role chain, so while any chain holds a pi or command lane no session override can be saved; referencing `config.toml` lanes by name would lift that | done (unit-tested and mutation-checked; next: live Telegram topic + `/model` smoke check by the owner) |
| 33 | Passive `agy usage --json` and OpenCode 2 CLI quota probe (from `docs/designs/inspirations/t3code.md`, extends 14b): switch `Agy::quota_spawn` from `agy -p /usage` to `agy usage --json` (1.5.22+ with fallback or version bump), and add `OpenCode::quota_spawn` via `opencode api GET /api/experimental/usage/limits` for OpenCode 2 Go/Console windows without touching credential stores | planned; prerequisite: live verification of `agy usage --json` output and `opencode api` behavior/latency (`--standalone` vs running service) |
| 34 | Worktree lifecycle hooks (from `docs/designs/inspirations/t3code.md`): optional `[worktree]` `on_create` (setup) and `on_finish` (cleanup) commands, gated by Step 19's exact-content approval of `.onerig/config.toml` | built (`docs/designs/worktree/design_draft.md`). open: the owner's first project with it, a line while `on_create` runs, setting it from the screen and the phone (step 52) |
| 35 | Standard local HTTP quota source for external gateways (from `docs/designs/inspirations/t3code.md`, extends 14b / 28e): optional loopback `quota_url` (`version: 1` JSON windows) on external gateway lanes (`magpie`, `LiteLLM`, `CLIProxyAPI`) for `smart`/`pace` routing, panel, and `doctor` | looked at 2026-12-27, not built: no gateway answers in such a format. magpie has `GET /v1/magpie/quotas/cards` in a shape of its own (its `docs/reference.md`), LiteLLM has none. Waits for whether the owner uses magpie, and then for one captured answer to parse |
| 36 | Budgeted continuation hand-over and context-overflow recovery (from `docs/designs/inspirations/t3code.md`, extends 18 / 29): bounded `.onerig/handover.md` preserving goal, recent steps, and check output while stating omissions; automatic fallback from a context-overflowed resumed session to a fresh session with the budgeted hand-over | designed with 37a and 37b in `docs/designs/context/design_draft.md` draft 2 after its independent review (19 findings, table in its section 10; owner's answers of 2026-12-07 in `concepts_brief.md`): one module (`handover.rs`) builds and writes every worker hand-over for the run and `/raw`; a 32 KiB byte budget with caps per part, a fixed trimming order and a `# Left out of this hand-over` part; `FailureKind::ContextOverflow` from cited upstream texts only (Claude Code 2.1.337, OpenCode 2.4.1's full list, pi-ai 0.73.1; none for Codex until a capture); a resumed session that overflows falls back once to a fresh session with the rebuilt hand-over. Slice 1 built: `handover.rs` builds and writes every worker hand-over for the run and `/raw`; the inline diff is cut at 16 KiB and the stat at 2 KiB (keeping git's summary line), with the whole diff (at most 1 MiB) in `<worktree>/.onerig/handover/diff.patch`, a `# Left out of this hand-over` part and a header line naming the files; the folder is rewritten with every hand-over and cleared, with `.onerig/progress.md`, on approval and at task start; a linked or non-directory `.onerig` is refused, and preflight refuses a repository that tracks the hand-over paths. Slice 2 built: the steps part groups files edited, files read, commands run and blocked commands (a harness `Blocked` event is a step too), lists the newest 10 steps and keeps every step in `steps.txt` when one is left out or cut; the previous attempt's whole output and a failed check's whole output live in the run directory's `last-output.txt` and `last-check.txt` and are copied to `output.txt` and `check.txt` only when they end with the tail the state holds, with a marker line in the hand-over; a timed-out check's note carries its output tail, a passing check removes `last-check.txt`, a new task removes both run records, and the resumed short prompt names `check.txt`. Slice 3 built: every hand-over from the second task on lists the run's earlier tasks with the files their commits touched, kept in the run's state machine and built from the log on resume and in `/raw`. Slice 4 (37b) is built: every full hand-over invites short notes in `.onerig/progress.md` and shows the last 4 KiB of a non-empty regular notes file inside markers, naming the file when cut; the resumed short prompt does neither. Slice 5 is built: every worker hand-over is measured against a 32 KiB budget and trimmed in the fixed order of design section 3.4, every cut or dropped part written uncut to `.onerig/handover/` and listed in `# Left out of this hand-over`, and a hand-over whose never-cut parts are larger says it is over budget; a run with more than 20 earlier tasks shows the last 20 and keeps all in `earlier.md`. Slice 6a is built: `FailureKind::ContextOverflow` comes from the cited signs of Claude Code 2.1.337, OpenCode 2.4.1 and pi-ai 0.73.1 (none for Codex); the run treats it as unknown, a planner or reviewer job that overflows moves to its next lane at once, and a chat turn ends with the message. Slice 6b is built: a resumed worker session that ends with `ContextOverflow` falls back once, in the same attempt, to a fresh session whose hand-over is rebuilt with the resumed job's steps and output and kept as `handover-<task>-<attempt>.cold.md`; a git error while rebuilding pauses the run; the cold job's failure is an ordinary failure. Steps 36, 37a, 37b and 37c are built (`docs/designs/context/design_draft.md` slices 1 to 6, `docs/designs/context/memory_draft.md` slices 1 to 3); nothing of them has run live yet |
| 37 | Cross-lane context continuity (owner's decision, 2026-12-05, after OpenViking; `docs/designs/context/concepts_brief.md`, extends 16 / 29 / 36): 37a L0/L1/L2 layered hand-over under `<worktree>/.onerig/handover/` (preserving uncut L2 files whenever step 36's budgeted hand-over trims content) with grouped attempt steps and earlier-task summaries; 37b optional worker scratchpad (`.onerig/progress.md`); 37c project lessons/pitfalls in `.onerig/memory.md` with bounded worker read | owner's answers recorded (2026-12-07); 37a and 37b designed with 36 in `docs/designs/context/design_draft.md` draft 2 (the hand-over folder rewritten with every hand-over and cleared on approval and task start, a 16 KiB inline diff with `diff.patch`, grouped steps, earlier tasks, `.onerig/progress.md` notes after an interrupted end); 37c designed in `docs/designs/context/memory_draft.md` draft 2 after its independent review (17 findings, table in its section 9): `/memory lesson`, capped review notes in run entries, `[memory] worker_read` defaulting to `read`, lessons inline within 4 KiB from the memory read once per run process, a copy in `.onerig/handover/memory.md`, the memory withheld after a worker changed it, the hash check in every run. 37a and 37b are built (slices 1 to 6 of `docs/designs/context/design_draft.md`). 37c slice 1 is built (`docs/designs/context/memory_draft.md` section 7): `/memory lesson`, the lesson count in `/memory`, review notes and failed checks in run entries (at most 3 per task and 10 per entry), the planner part's left-out line only when an older entry was dropped, and marker lines inside the memory quoted; 37c slice 2 is built: `[memory] worker_read` (default: the value of `read`), every full worker hand-over from the run and `/raw` has a `# Project lessons` part with the newest lessons within 4 KiB and a copy of the memory in `.onerig/handover/memory.md`, read once per run process, withheld after a worker of the run changed the file, and the memory's hash checked in every run; 37c slice 3 is built: when a hand-over is over its budget, the lessons block is dropped after the previous agent's last output and before the step groups, the part's first lines stay and `# Left out` names `.onerig/handover/memory.md`. Steps 36, 37a, 37b and 37c are built; nothing of them has run live yet |
| 38 | Session titles and title-based resume (owner's decision, 2026-12-06, from `docs/designs/inspirations/hermes-agent.md`): explicit per-session `title.txt` (sanitized, 128-char limit, overriding first-message titles while keeping empty-transcript titled sessions listed), `/title [<name>]` and `/new [<title>]` in TUI and remote channels (working while a tab is busy), immediate `editForumTopic` rename on `/title`, named `createForumTopic` on `/new <title>`, one-shot auto-rename on the first owner planner message for untitled onerig-created topics without overwriting custom or manual topic names, and `/resume <id\|title>` resolving IDs, exact titles, or unique substrings with button offers on ambiguity; review fixes (branch `model-override-fixes`): a title set while a new topic is still being made (`/title`, or the first owner message) renames the topic once `TopicMade` arrives, unless the topic was made with that name; the automatic title is the first non-blank line, cleaned like a stored title, and a blank message leaves the one-shot auto-rename for the next one; `/resume` collapses whitespace and drops invisible characters in its query like stored titles; a failed `editForumTopic` is reported on the topic's tab (a deleted topic is unmapped as for a failed send, and `TOPIC_NOT_MODIFIED` counts as success) | done (unit-tested and mutation-checked) |
| 39 | Quiet Telegram notifications and in-place status bubble (from `docs/designs/inspirations/hermes-agent.md`, extends 26 / 26d): `important` notification mode (`disable_notification = true` for intermediate tool/progress messages, normal ping for final replies, proposals, pauses, and command answers), single in-place `editMessageText` status bubble per turn, and optional `sendChatAction` typing indicator | done 2026-12-27; the bubble and the typing indicator came earlier |
| 40 | Remote `/diff` and `/usage` commands (from `docs/designs/inspirations/hermes-agent.md`, extends 14a / 14b / 26c): inspect worktree `git diff --stat` and session/run token, cost, and quota totals from Telegram or the web page | done 2026-12-27; the web page came first, on 2026-12-23 (diff on request, run and session totals in the panel) |
| 41 | Busy-tab `/queue` and `/mute` (from `docs/designs/inspirations/hermes-agent.md`, extends 25 / 26c): FIFO `/queue <prompt>` to line up follow-up work while a tab is busy, and `/mute [<duration>]` to temporarily silence remote notifications per tab or chat | done 2026-12-27, per tab |
| 42 | Hermes Agent as a native harness (owner's decision, 2026-12-06; `docs/designs/hermes/concepts_brief.md`): `harness = "hermes"` driving `hermes chat --oneshot --query-file - --format stream-json`, parsed like Claude Code's stream; real output captured on the owner's Windows computer by following `docs/designs/hermes/capture.md` into `crates/onerig-core/tests/fixtures/hermes/` on the branch `fixtures/hermes`; Hermes is not installed on the Mac | design draft 2 written and reviewed (`docs/designs/hermes/design_draft.md`: worker only, no `--yolo`, toolsets `terminal,file`, live run gated on where the turn runs); capture checks added to `capture.md` section 3b; slice 1 on `main`: `HarnessKind::Hermes` (worker only; `bin` and `model` only; no accounts, gateway, `/model`, quota or `/raw`), `adapter/hermes.rs` (spawn with `PYTHONUTF8=1` and no `HERMES_KANBAN_*`, parse, outcome, `--version` probe), refused at run time by `lanes.rs` `adapter_for` (design 3.10), every place of brief section 4 handled or refused on purpose, each with a test. The Windows capture landed on `fixtures/hermes` (2026-12-06, Hermes Agent v0.22.5, CRLF output; `crates/onerig-core/tests/fixtures/hermes/README.md`): the adapter tests now run on the real `pong` and `task` streams, and new tests pin a wrong model (HTTP 400 in `result.error`, `Unknown` with the text kept), the run without `--yolo` (its tool results come back blocked, the turn is done), a broken home (stdout empty, traceback, `Unknown`), a missing query (exit 2, the refused-flags message), a killed run (the stream ends after a `tool_use` with no `result`: `Unknown`, no session), the slice 1 command line (one `read_file`, reply `heron`), UTF-8 with and without `PYTHONUTF8`, and the `--safe-mode` model on `Started`; `error.jsonl` stays hand-written (no capture stands for an HTTP 429). Found and fixed: Hermes's `tokens.input` is the whole prompt, cache reads and writes included (the capture shows the reads; upstream's `session_prompt_tokens` shows the writes), so `Usage.input` now leaves both out; before, a lane price billed cached tokens twice. **Capture section 3b: killing the CLI does not stop the turn.** The terminal tool's commands run under the Hermes gateway process; after the kill, `ticks.txt` grew from 30 to 74 to 114 bytes, and when the ticker was stopped by hand the gateway restarted the command within 3 s and the turn wrote more files. A variable set on the CLI does not reach the terminal tool (`env.jsonl`). Upstream does this by design (hermes-agent `a15aacf`): `hermes_cli/gateway_chat.py` `run_gateway_chat` always runs `connect_gateway()`, which (`hermes_cli/gateway_client.py`) starts a gateway with `ensure_gateway_runtime(home, idle_exit=True)` if none is running and has "no local fallback"; on `KeyboardInterrupt` the one-shot prints "Detached; accepted work continues at the gateway"; only the gateway RPC `session.interrupt` stops a turn, and no CLI command exposes it; `hermes pause` only blocks new turns; the legacy `hermes-agent --query` runner (`agent/legacy_cli.py`) runs in-process but has no stream-json and no resume. The other 3b checks passed: `terminal.backend` is `local`; UTF-8 is intact with and without `PYTHONUTF8`; the slice 1 command line works and starts no MCP server or plugin; `--safe-mode` works with `-m` alone. So the `adapter_for` refusal stays, reworded (a one-shot Hermes turn runs in the Hermes gateway, which onerig cannot stop), and slice 4, the live run, is blocked upstream (design 3.10, section 8 items 10 to 15, section 10 row 14); next: the owner decides between an upstream feature (interrupt-on-disconnect for one-shot turns, or a `hermes sessions interrupt <id>` command) and onerig speaking the gateway's websocket protocol; both are later decisions |
| 43 | Voice messages over Telegram (owner's idea, 2026-12-07; `docs/designs/inspirations/voice.md` section 3): a voice message is fetched, turned into text, shown as a transcript and handled like a typed message in its chat or topic; an optional short spoken reply by `sendVoice`, with plans, diffs and code kept as text; real-time calls are out, since a Telegram bot cannot join a call or voice chat | idea; the owner's answers to `voice.md` section 5 come first |
| 44 | Images in prompts and multi-line input (owner's request, 2026-12-07; `docs/designs/attachments/concepts_brief.md`): an image pasted in the chat screen (Cmd+V or Ctrl+V; onerig reads the clipboard itself when the terminal sends an empty paste, plus a fallback key, a dragged file's path and `/image <path>`), a photo sent to the Telegram bot, or one pasted or uploaded on the web page (26b); kept with the session and copied into the worktree for a job, never committed; the planner, reviewer and worker all see it, each through its CLI's own image input (`codex -i`, `opencode -f`, image blocks or a path for `claude`); a lane that cannot see images is skipped for the next one that can; bracketed paste also fixes multi-line text paste; the input becomes multi-line, with Shift+Enter (and Alt+Enter, Ctrl+J or a trailing `\`) for a new line and long pastes collapsed as `[Pasted text #1 +42 lines]` and sent whole, built first as its own slice | done in the terminal (collapsed long pastes 2026-12-28), on the web page (2026-12-23; multi-line input 2026-12-27), and from Telegram (2026-12-27); still to come: a CLI's own image input instead of a file path |
| 45 | onerig as a model provider for other apps on this computer (owner's idea, 2026-12-07; `docs/designs/provider/concepts_brief.md`): an app that speaks the OpenAI or Anthropic API (Cursor, Open WebUI, a script) points its base URL and key at `onerig-gateway`, as it would at Ollama; behind it API keys and local models (31a), the owner's subscriptions through their own CLIs (an onerig lane as a group member, plain chat with tools off, in an empty folder) and a whole onerig run as a model; loopback only; translation between Chat Completions and Messages (31d brought forward); `GET /v1/models` and `onerig-gateway env <app>` | brief only; the subscription part waits for a check of the vendors' terms; draft after the live runs of 31a and 31b |
| 46 | Lead mode, one agent that decides and delegates (owner's idea, 2026-12-08; `docs/designs/lead/concepts_brief.md`): the chosen agent (a `lead` chain) plans, thinks and researches as the work needs, read-only, in one resumed session, and gets changes made through onerig's tools over MCP (`onerig mcp`: `delegate` and `wait` for worker tasks in the session's worktree, `second_opinion`, `ask_owner`, `status`); onerig reviews every delegated diff on another model before it is committed, whatever the lead asks; the fixed pipeline stays beside it as `mode = "pipeline"`, lead mode the default | brief, with the owner's answers to its questions 1 to 4 (2026-12-08); design draft 2 written after a five-lens review (`docs/designs/lead/design_draft.md`); slice 1 on `main` (PR 35, merged 2026-12-09): `[run] mode` (lead the default) and `roles.lead` (defaults to the planner chain), `[lead] delegations/token_cap/ask_seconds`, profiles with a `mode` and a lead chain, `Role::Lead` with the claude argv (`--restricted`, `--mcp-config`, `--strict-mcp-config`, no `--safe-mode`, the three MCP tool names and the five read-only git patterns, session resume), `[run] review_other_model` (a delegated diff is reviewed on a model other than the worker's; `no_lane` when none is left), `onerig mcp --session <id>` over stdio (hand-written JSON-RPC, no new dependency), the local link (0600 Unix socket or loopback TCP, 32-byte token, `wake` on close), `lead::Host` (listener, handler threads, one-task executor, `delegate`/`wait`/`ask_owner`, `tasks.json`), Esc and the answer input, the fallback notice, and one transcript line per tool call. Tests: six end-to-end runs in `crates/onerig/tests/lead_mode.rs` with the test as the scripted lead harness over the real `onerig mcp`, plus the lead argv, config/profile, fallback, pipeline, review-model and two-task chaining tests. Review before merge (2026-12-08): the Unix build again (the branch had only been compiled on Windows), the session directory made 0700 before the link binds (session directories are created 0755), the tab's lead code moved from `chat/mod.rs` to `chat/lead_mode.rs` with tests for every host event, turn end and task line, `onerig mcp` tested in-process, and the lead tools, `serve_stdio`, the link's bind and `run_turn` split, so every changed function scores under CRAP 10 against workspace-wide coverage (the host is tested from `crates/onerig`, so per-crate coverage shows it at 0); the forked lock holder in the store tests now closes the descriptors it inherited, which had kept another test's dead socket alive. Mutation on the changed lines kills every mutant but the equivalent ones (a cut at exactly 8000 characters, port 1 for port 0 where port 0 never connects, the fake-lane check where a reviewer named like the worker is the same lane, the start of `token_eq`'s loop) and the ones only latency, Windows or an unreachable branch could show (`wait` wake-ups, the TCP `wake`, `from_owner` on a delegated task, the review chain's empty fallback). Live trial (2026-12-09, the owner's go-ahead): a real claude lead (opus, `--restricted`, the MCP config) delegated a task over the link to an opencode worker, waited for it, and the diff was reviewed on claude and committed. The first try failed: the socket at `<session>/mcp.sock` passed the 103-byte limit of a socket address on macOS for a repo only a little deeper than usual, and the owner's message was then dropped. Fixed: the socket now lives in `<data home>/onerig/sockets` (made 0700, a symlink, a non-directory or another user's directory refused), named by a hash of the session directory, not in the temporary directory, which the system may clean while a session is open; and a link that cannot open sends the message to the planner instead of dropping it. Open: the owner's real claude lead turn (`init` under `--restricted`, `--mcp-config` as a string, `CLAUDE.md`); the git allowlist is a guard, not a boundary (`git grep --open-files-in-pager` runs a program and `--output` on `log`, `diff` and `show` writes a file, so a prompt injected into a file the lead reads could reach them); the phone/web tool lines (slice 2); and `Host::stop` waits for good if the session folder is gone, because `wake` reads the endpoint from `mcp.json` (the tests drop the tab before the folder) Slice 4 built (owner's request, 2026-12-12: the lead may be codex or opencode too, not only claude): `HarnessKind::can_lead` accepts `claude`, `codex` and `opencode`, and `HarnessKind::lead_names` names them in the messages that said only claude can lead (the `/mode` line, the fallback notice, the phone's `/model lead <other>`); the screen's and the phone's `/model` lead role offer the three through `harness_fits_role`. `lead::turn::mcp_server` reads the server back from `mcp-client.json`, so the turn stays the one place that names it. A codex lead (read-only sandbox, `exec resume <id>` when resuming, the role prompt on stdin) gets `-c mcp_servers.onerig.command`, `.args` (`mcp --session <id> --wait-max 45`), `.tool_timeout_sec=960` (Codex's default of 60 s would cut `ask_owner`), `.default_tools_approval_mode="approve"` (`codex exec` cannot ask) and `.enabled_tools` with the three tools; the key names were checked against Codex's `codex-rs/config/src/mcp_types.rs` on 2026-12-12 (npm 0.177.3). An opencode lead (agent `plan`, `--session <id>`) gets `mcp.onerig = {type: "local", command: [...], enabled: true, timeout: 960000}` in `OPENCODE_CONFIG_CONTENT` (OpenCode 2.4.1 defaults an MCP request to 5 s) merged with the gateway configuration on a gateway lane, and `permission` with `edit`, `task` and `todowrite` denied and `bash` denied but for the five read-only git patterns. `onerig mcp` takes a hidden `--wait-max <s>` (default 120): `tools/list` publishes it as `wait`'s maximum and a longer `wait` is cut to it before it reaches the screen, so the schema follows the lead lane. Antigravity (`agy`) stays out: it has no checked MCP server or session resume; adding it needs `agy --help` and any MCP or resume subcommand's help from the owner's machine. Gates: fmt, clippy, the workspace tests, every changed function under CRAP 10 (`Codex::spawn` split into small helpers), no duplicate; mutation on the changed production lines kills all 16 mutants (`mcp_cmd::wait_limit`'s clamp needed a test at 0), and a control run with `--test-command true` survives. Slice 2 built (2026-12-27): `status()` reports mode, lead chain, remaining delegations, tasks (without `summary`/`diffstat`), and every lane's roles, status, quota, and budget; `second_opinion(question, task_id?, lane?, stance?)` runs a read-only `Role::Reviewer` job on a different vendor than the lead (skipping same-vendor reviewers via `catalog::provider_of`, refusing worker-only/off/manual/same-vendor explicit lanes, with optional `for`/`against`/`neutral` stance and committed task diff context capped at 32 KiB) without editing files or touching task state. Phone/web tool lines and question resolutions built (2026-12-29): sent quietly to the tab's Telegram chat/topic and web page (skipping the waiting `ask_owner` line before `HostEvent::Question`). Slice 3 built (2026-12-31): lead lane-switch and cold-restart hand-over (`lead::handover`, 12 KiB budget with grouped activity, earlier task details and partial output), per-lane prompts, saved lead tool steps in `lead.json` (newest 40), same-lane cold retry on `ContextOverflow`, and project memory on cold lead starts. `diff(task_id, path?)` built (2027-01-01): read-only inspection of a committed delegated task's diffstat and patch (bounded to 32 KiB, optional safe relative `path` filter, `hint` on full-diff truncation, no mutation of task state). Open: live codex and opencode lead turns on the owner's machine. |
| 47 | The agent's browser on onerig's web page (from `docs/designs/inspirations/openagents.md` section 4, extends 26b): a Chromium per session with its own profile and CDP on loopback, given to the worker's browser tool; the web page shows it by CDP screencast, and the owner takes control to sign in (claim, renew, release, with an expiry) and hands it back | idea; the owner's answers to `openagents.md` section 6 come first |
| 48 | Worktree file safety, after the review of 36 and 37 (Codex's two findings on PR 34 and an independent review): the paths a worker can reach go through a new `nofollow` module (on Unix `O_NOFOLLOW` and `O_NONBLOCK`, a regular-file check after the open, `read_regular` with a byte limit, `remove_any` for a directory or a link, `replace_file`), so a link, directory, FIFO or huge file a worker leaves there is never followed, never waited on and never stops a run: the hand-over note, folder and archive, the progress notes, and `.onerig/memory.md` (read, append, the run's hash and `/memory`; read at most 4 MiB); a commit clears the hand-over before committing, so a failing clear stops the run before anything is committed; `/raw` refuses to start when its hand-over cannot be written; pi and OpenCode keep daily-token and spend-limit messages `Quota` (`quota`, `billing`, `insufficient`, `credit`, `budget` are never an overflow) | built |
| 49 | Harness spawns and the run lock, after a session-lock race made `chat::tests::scripted_session_runs_proposal_concurrent_btw_and_continues_cleanly` panic in 1 to 4 of 8 full suite runs (another test's spawn briefly held the session's lock): before every harness spawn the program is resolved to an absolute executable searched on the `PATH` the child will get (the last `PATH` in `env_set`, else onerig's; the first runnable regular file in order, a directory or non-executable file skipped; a program with a `/` left as written; a missing one keeps the same `cannot start` error), so std uses `posix_spawn` instead of `fork`+`exec`; and on Unix the run and session locks are POSIX record locks (`fcntl`) instead of `flock`, because a forked or spawned child inherits the open file description and so kept a just-dropped `flock` alive until it exec'd, while a record lock belongs to the process and is not inherited. A process-wide set keeps one holder per path inside onerig (record locks do not conflict with themselves) and the descriptor closes before the path leaves the set; Windows keeps `File::try_lock`. Tests: the resolver's PATH order, execute bit, directory, missing program and absolute result; a child's copy of the lock file does not keep a dropped lock; another process's lock is reported as held, which also covers the refusal path. The full `onerig` suite passed 600/600 in 10 runs out of 10 | built |
| 50 | Usage budgets per lane (owner's idea, 2026-12-09): `budget = { usd = 5, per = "day" }` or tokens on a worker's, planner's, reviewer's or the lead's lane; at the budget the lane counts as out of quota until its period ends and its chain goes on with the next lane (design docs/designs/usage/design_draft.md section 8) | done (2026-12-27) |
| 51 | `/mode` and the lead in `/model` (owner's request, 2026-12-09, after asking from Telegram where lead mode was): `/mode` on the screen shows the mode and the lead chain, `/mode lead|pipeline` saves `[run] mode` through the undoable save (refused while another tab works; an exact `/mode` no longer picks `/model` in the slash menu); on the phone `/mode` is in the menu after `/profile`, a bare `/mode` offers both modes as buttons with the current one marked, and `/mode <m>` runs the screen's command after the same refusals as `/profile`; `/profile save` records the mode, `/profile` lists it, and a profile is active only when its chains and mode match; the lead is a fourth role in `/model` on the screen and the phone (`RoleSlot::Lead`, only harnesses that can lead, today claude; `/model lead <other>` answers "only claude can lead"), and a lane the planner and the lead share is split when either is edited; the phone's `/model` reply starts with the mode; README gains a lead mode section. Gates: fmt, clippy (and Windows for the core), the workspace tests, every changed function under CRAP 10, no new duplicate; mutation on the changed production lines kills every mutant but two equivalent ones on the slash menu's clamp (`slash_selected` is reset on every edit and kept in range by the arrows) | built; open: the owner's first `/mode` and lead edit from Telegram |
| 52 | Every setting from the screen and the phone (owner's rule, 2026-12-09): the owner never has to open `config.toml`; each setting gets a screen command and a phone command that write the file through the undoable save, and hand editing stays possible. Config-only today: `[run] check`, `max_attempts`, `idle_timeout`, `job_timeout`, `resume_sessions`, `max_cost_usd`, `review_other_model`; `[lead] delegations`, `token_cap`, `ask_seconds`; `[policy] min_remaining`, `routing`; `[memory] read`, `record_runs`, `worker_read`; `[raw] handover` (per call through `/raw --copass`); `[ui] mouse` (`/mouse` toggles it; whether it saves is unchecked); a lane's `bin`, `base_url`, `account`, `quota_group`, `idle_timeout`, `price` and the command-lane fields; `remote.toml`'s `[telegram] lanes` and `[web]` | done (2026-12-27). The plain settings (2026-12-23): `/settings` on the screen and the phone, and a form on the web page. The lane keys are done the same way (2026-12-27), a `command` lane's included, and `remote.toml` has `/remote web` and `/remote lanes`, on the screen only. Left in the file on purpose: `[web] allow_any_address`, which opens the page to a network onerig cannot judge |
| 53 | Live model lists for every provider in `/model` (owner's request, 2026-12-11): the screen picker and the phone's `/model` list each provider's models as the provider reports them, not from static code. Agy and OpenCode from their CLIs (`agy models`, `opencode models`), OpenAI from Codex's own catalog (`codex debug models`, the entries it lists, by priority), DeepSeek from `GET https://api.deepseek.com/models` with `DEEPSEEK_API_KEY`; a provider whose fetch fails or returns nothing falls back to the refreshed catalog defaults. `chat/models.rs` holds one `ModelLists` map keyed by provider (Agy handover shares Agy's list) and `model_fetcher`; the picker, `Chat`, each tab and the screen keep that one map instead of an Agy and an OpenCode copy, a tab marks each provider in `model_fetches` once, and the screen shares a list fetched in one tab with every tab. Tests never start a fetch (`cfg!(test)`). A list that arrives while the picker is open keeps the highlight on the same model id or OpenCode group, and `[Custom model...]` stays the custom row; a model the new list drops moves the highlight to the top (Codex review on #36) | built; open: the owner runs `/model` on their computer, signed in to Codex and with `DEEPSEEK_API_KEY` set, to see the OpenAI and DeepSeek lists come from the providers |
| 54 | Registered projects (owner's request, 2026-12-13; `docs/designs/projects/concepts_brief.md`): register a repository once as a name and a folder in `projects.toml` beside the global configuration, then open several sessions in it from the screen and the phone with `/project <name>`; a project tab runs its planner, lead and workers in the project's folder with the screen's configuration; `/project add|rename|remove` on both, the phone's folder checked (absolute, an existing directory, not the home folder or a root); `/new` stays in the active tab's project; topics, `/status`, the tab bar and the web village name the project; `/update` reopens project tabs | built (5 slices): `onerig_core::projects` (`projects.toml` beside the global configuration; load, atomic save, case-insensitive find, add, rename, remove, the folder checks) and `/project`, `/project add|rename|remove` on the screen (`chat/project_cmd.rs`, allowed while tabs work); `/project <name> [<title>]` opens a tab whose planner, lead and workers run in the project's folder (`chat::Folder`, `Tab::open_in`), `/new`, Ctrl-T and `+ New` open in the active tab's folder, `/sessions` lists and opens that folder's sessions, the tab bar shows `<project>·<title>` for a tab outside the launch folder, the project-configuration approval stays keyed on the launch folder (`Tab::launch_repo`), a plain folder's run blocks only tabs of the same folder, and rename/remove relabel open tabs; `/update` reopens project tabs in their folders (a project tab goes to the restart as `--session <id>@<folder>`; a value that cannot be reopened is skipped with a line on the screen, and when none can a new session opens in the launch folder; an older onerig's plain ids still work). Gates for slice 2: fmt, clippy, the workspace tests, every changed function under CRAP 10; mutation on the changed production lines kills every mutant but one equivalent one (`open_tab_in` resuming a session created a moment ago replays an empty transcript); dryer flags one pair, the accessors `TabBase::launch_folder` and `Tab::folder`, each a single call to the shared `Folder::new`, kept. Design: `docs/designs/projects/design_draft.md` draft 2 (25 review findings in its section 12). Gates for slice 3: fmt, clippy, the workspace tests, every new function under CRAP 5 (`run_chat` moves from 13 to 11.8 at the same complexity), mutation kills every mutant on the changed production lines of `main.rs` and `tabs.rs` (the one equivalent above aside), and the same dryer pair. README: a Projects section. Slice 4a, the phone: `/project` answers the list with a button per project, `/project <name> [<title>]` opens a tab in it (also as the session of a topic nobody mapped), `add`, `rename` and `remove` run the screen's command on the tab and are allowed while tabs work, a usage error answers the usage; `/new` and `/resume` sent to a project tab stay in its folder (`/resume` matches only that folder's open tabs and names the project on its first line), and `/status` writes `  2. pms·<id>`. Topics are mapped with the tab's own folder. `split_first` in project_cmd.rs gave way to `remote::split_head`. Gates for slice 4a: fmt, clippy, the workspace tests, no new function at CRAP 10 or more (`dispatch_remote_command` 8, `handle_unmapped_topic` 9), mutation kills every mutant on the changed production lines of chat/remote.rs (8) and project_cmd.rs (1), the same dryer pair. Slice 4b, topics per folder: a topic entry's folder decides its tab (`Tab::is`), a pending topic remembers its tab's folder, a topic of a closed session reopens it in the launch folder or in a registered project's folder, a topic of any other folder (or of a project removed while its session is closed) answers "another folder", and with the mode unset topics count as in use when one belongs to the launch folder or an open tab. A registered folder whose git check fails also answers "another folder" rather than the git error. Gates for slice 4b: fmt, clippy, the workspace tests, no new CRAP row, mutation 5/5 on the changed production lines of chat/remote.rs, no duplicate. Slice 5, the web village: `VillageTab.project` (the tab's project, or its folder's name) and the page names each house, sign, inspector header, list entry and agent label `<project> · <title>`; the `git_repo` and `type_line` test helpers live once in `chat::test_support`. `chat` now uses `remote::web::now_ms` instead of a copy of it. Gates for slice 5: fmt, clippy, the workspace tests, `node --check` on app.js and the village tests, no CRAP row in the changed code (`route` 14 and `split_host_port` 10 in remote/web.rs are untouched), the changed Rust lines hold no mutation site (a field and its value), the control mutant survives, and only the documented dryer pair remains. Windows (CI on windows-latest, after slice 5): `Git::main_checkout` returned git's `C:/...` text, so a repository's folder read differently from every `canonical` folder; it now returns the folder as `canonical` writes it (`C:\...`), falling back to the path's own components when the folder is gone or canonicalises to a verbatim `\\?\UNC\...` share; the `/project remove` answer builds its sessions folder as a path; two test helpers used only by non-Windows tests are compiled only there. open: the owner registers a project and opens a session in it from the screen and from Telegram, topics on and off |
| 55 | A VS Code extension (owner's idea, 2026-12-13): onerig used from inside VS Code. The binary stays free of a GUI (the non-goals line below), so this would be a separate package beside it, as `onerig-gateway` is | idea; no brief yet |
| 56 | Claude jobs see the owner's customizations (owner's decision, 2026-12-13, after an A/B of Claude quota use; `docs/designs/customizations/design_draft.md`): planner, reviewer, worker and lead jobs load the owner's and the project's `CLAUDE.md`, skills and plugins, with hooks off (`--settings '{"disableAllHooks":true}'` replaces `--safe-mode` and the lead's `--restricted`); the project's `AGENTS.md`, which Claude Code never reads, is appended to the system prompt unless `CLAUDE.md` imports it (32 KiB, then a pointer); `Skill` joins every role's tools. Workers and the lead also load the owner's MCP servers, deferred through `ToolSearch` (measured: 112.9k first-turn tokens without it, 41.7k with it), with one `mcp__<server>` allow rule per server found in `.claude.json`, `settings.json`, `.mcp.json` and the enabled plugins (`adapter/claude_context.rs`); planner and reviewer get `--strict-mcp-config`; the lead keeps onerig's `--mcp-config` beside the owner's servers. Also: `PLAN_SCHEMA` and `VERDICT_SCHEMA` meet OpenAI's strict mode (`additionalProperties: false`, every property required), after an OpenAI reviewer failed with HTTP 400 on 2026-12-13 | built; gates: fmt, clippy, 2246 workspace tests, `crapper --changed` (highest 8.0), `dryer --changed` clean, mutator 10 of 10 killed in `claude_context.rs` (a control mutant survived); live run with Claude Haiku in every role on a toy repository: the worker's transcript holds the `AGENTS.md` text in the system prompt, the skill listing and the owner's MCP servers as deferred tools; the claude.ai connectors load without an allow rule, so `dontAsk` denies them. open: the owner's next real run shows what the larger first turn costs (the planner's job read 58.5k cached tokens on Haiku, against about 10k under `--safe-mode`) |
| 57 | GitHub Copilot CLI as a native harness (owner's request, 2026-12-14; `docs/designs/copilot/design_draft.md`): `harness = "copilot"` drives `copilot --output-format json` with the prompt on stdin and `--resume=<id>` for a kept session, parsed from output captured with CLI 1.0.105 on the owner's Mac (`crates/onerig-core/tests/fixtures/copilot/`, `usage.json` and a real `rate_limit` line included); planner and reviewer are read-only (`--deny-tool write/shell/url`), a worker gets `--allow-all-tools`, a non-yolo lead reads, runs the five read-only git commands and uses onerig's MCP server through `--additional-mcp-config`, a yolo lead gets `--allow-all`, and every role excludes `task` subagents and removes `COPILOT_ALLOW_ALL`; the probe checks `--version` and `--help`'s `--output-format` (doctor reads `GitHub Copilot CLI 1.0.105.` after `installed_version` stopped treating the sentence-ending dot as a fourth part); `session.error` gives quota/auth (its own message is kept when there is no `result`), `result.exitCode` the outcome; the new `Adapter::job_usage` reads `--usage-output-file` after the process ends so a resumed session is not billed twice; config takes `bin`, `model`, `effort` and `price` only, `models.toml` may name a copilot lane, and the screen's and the phone's `/model` offer it with `auto` first and an effort step; accounts (the CLI's credential store is shared), BYOK/gateway, quota probes and a live model list stay out. Live 2026-12-14: a scratch repo with three copilot lanes planned, worked, reviewed, retried and committed; a resumed worker's usage showed `in 6 out 56`, not the session total. Gates: fmt, clippy, the workspace tests, `crapper --threshold 10` on the adapter (highest 7.1), no dryer duplicate, and mutation 32 of 32 on the adapter. | done |
| 58 | The kibitzer (owner's choice, 2026-12-14, from `docs/designs/inspirations/pal-zen-and-omo.md` idea 1; design `docs/designs/kibitzer/design_draft.md` draft 1): one cheap call per run on `[run] kibitzer`'s lane with `Role::Reviewer` (read-only on every harness) reads the lessons against the current task and writes at most five trap lines into `state.json`'s `kibitz` and into the block that closes every worker hand-over after the 32 KiB budget; `NONE`, no lessons, a refused call or a stop only logs `kibitzer <lane> skipped: <why>` and never stops a run, a resumed run reuses the lines, and a missing or off lane is refused as `run.kibitzer` | built: `kibitz` (request and answer, 9 tests), config key with `to_toml` (2), the hand-over block (1); open: lead mode, per-task lines, a timeout knob, a scripted end-to-end run and the owner's live run |
| 59 | Freehand as a worker harness (owner's request, 2026-12-14; `docs/designs/freehand/design_draft.md`, inspiration note `docs/designs/inspirations/freehand.md`): `harness = "freehand"` drives `freehand -p - --json` with the prompt on stdin (no argument limit), `--resume <id>` for a kept session, `--effort`, and a `base_url` as `--provider openai-chat --api-base <url> --api-key-env OPENAI_API_KEY`; each `text` line is a delta and is accumulated, each `tool_start` becomes a tool line from its `args.command`, and the closing `result` supplies the outcome (`done`, `error`, `interrupted`, and `stopped_usage_limit` → `FailureKind::Quota` by name; an `error` still goes through the sign tables) and the usage, with `cost_usd` turned into `cost_micros`, so the meter row shows a real price and `reports_cost()` is true; worker only, because there is no JSON-schema flag, so `auto_role_lanes` and `models.toml` refuse a Freehand planner or reviewer; config takes `bin`, `model`, `base_url`, `account` (`FREEHAND_HOME`), `effort` and `price` only; no `/raw` (its screen takes no first message), no `onerig login` (its own `login` is the way in), no quota probe, not on the `/model` picker. Built from a real capture — Freehand 0.1.5 in WSL2 Ubuntu, pointed at a local Ollama through an OpenAI-compatible endpoint, so no credential sits in `crates/onerig-core/tests/fixtures/freehand/` — with the wire contract read from the installed `ui.py` for the parts a run did not show (schema number, the four statuses, exit codes 0/2/1, `-p -`). Gates: fmt, clippy, the workspace tests (16 new: 12 in the adapter, 4 in the config). open: a `stopped_usage_limit` capture, a `--resume` capture, and the owner's first live lane | done |
| 60 | A desktop UI on Rune (owner's idea, 2026-12-16: "ileride arayüz, UI geliştirebiliriz şunu kullanarak: https://github.com/anomalyco/rune"; note `docs/designs/inspirations/rune.md`): Rune is Anomaly's pre-release native GPU-rendered Rust UI framework for macOS, Windows, Linux, iOS, Android and the web, with its own renderer, text, layout and springs and headless PNG/element-tree rendering plus scripted input for agent checks; consumers pin a `dev` git rev and repeat its four `[patch.crates-io]` entries (`winit`, `parley_engine`, `wgpu-hal`, `naga`) at the same rev, and `rune-cli` provides `new`, `dev`, `check`, `doctor` and signed `bundle` packaging. Any UI would be a separate package/binary beside the core binary (which stays GUI-free, see the non-goals line), not a change inside `onerig`; pre-release pinning, per-OS toolchains and signing are the open costs | first window built 2026-12-23, `desktop/`; design and what is left (an app bundle and signing, notifications, images, a settings form): `docs/designs/desktop/design_draft.md`; the patch entries were not needed |
| 61 | Release packages and version notes from CI (owner's request, 2026-12-16: "release'lerde Mac, windows, linux için paket çıkartıp versiyon notlarını falan çıkartmak gerekir CI ile"): until then `.github/workflows/release.yml` bumped the patch version, committed `chore: release X.Y.Z` and published the three crates only; add a matrix building archives for macOS, Windows and Linux with checksums, a GitHub Release at the version tag with notes generated from the commits/tracker since the previous tag, and keep the crates.io publish as it is. Decide the targets (for example macOS arm64/x86_64, Windows x86_64-msvc, Linux x86_64-gnu) and whether the packages come from the same workflow | built 2026-12-23, `docs/designs/packages/design_draft.md`: `packages.yml`, called by `release`; first used for 0.2.62; `/update` for a downloaded onerig built the same day; see Unreleased. open: signing |
| 62 | Cline as a worker harness (owner's request, 2026-12-21; `docs/designs/cline/design_draft.md`): `harness = "cline"` drives the Cline CLI (`cline --json --yolo`), worker only, `model = "<provider>/<model>"`, accounts through `CLINE_DATA_DIR` | built, on output recorded from the real CLI 3.0.77 against a scripted endpoint. open: the owner's first run with a real model (prices, the words of a real spent allowance), a place on the `/model` screen, macOS and Windows |
| 63 | Keep the computer awake while a run works (idea of 2026-12-21, from `docs/designs/inspirations/t3code.md` section 6): one helper per system holds the sleep lock while a job runs and ends with onerig (`caffeinate`, `systemd-inhibit`, `SetThreadExecutionState`) | built 2026-12-27, `docs/designs/awake/design_draft.md`; see Unreleased. open: a computer that only waits for the phone still goes to sleep |
| 64 | Clean up old run worktrees (idea of 2026-12-21, from `docs/designs/inspirations/t3code.md` section 6; a finished run's own worktree stays on the disk today): only finished runs, never one with uncommitted or untracked files, the branch stays, and the owner sees what goes and what stays with the reason before anything is deleted | done 2026-12-27 (`onerig clean`, and `/clean [yes]` on the screen, Telegram, and the web page); `docs/designs/cleanup/design_draft.md`, see Unreleased |
| 65 | Take invisible characters (zero width, direction and tag characters) out of a goal from the screen or the phone and say so (idea of 2026-12-21, from `docs/designs/inspirations/t3code.md` section 6; `session.rs` does it for titles) | built 2026-12-27; see Unreleased |
| 66 | The lead in its harness's own screen (owner's request, 2026-12-22, after herdr shows each provider's own TUI: "Kendi TUI'ımızı geliştirme yükümüz inanılmaz hafifler"; `docs/designs/native-lead/design_draft.md`): `onerig lead [<lane>]` opens Claude Code, Codex, OpenCode or Antigravity in the terminal with onerig's `delegate` and `wait`, the chat screen's host behind it | built for claude, codex, opencode and agy. open: the first real `agy` session, since that command was never run; the owner's first real session; Copilot; whether bare `onerig` should open it one day, which needs an answer for Telegram and the web page first |
| 67 | goose as a worker harness (owner's idea, 2026-12-23; `docs/designs/goose/concepts_brief.md`): `goose run -i - -q --output-format stream-json`, worker only, resumable by session name | captured with 1.64.0 on Windows against a scripted endpoint (`crates/onerig-core/tests/fixtures/goose/`), designed in `docs/designs/goose/design_draft.md`, built 2026-12-23; see Unreleased. open: the first run with a real model, which shows how real providers word a spent allowance |
| 68 | A model's own weekly limit takes out only the lanes on that model (found 2026-12-23, `docs/designs/inspirations/openharness.md` section 3): a rejected `seven_day_opus` or `seven_day_sonnet` marks every Claude lane of the account today, because `pool_key` is the account alone | built 2026-12-23; see Unreleased. open: the first real one, which shows how Claude Code words the event |
| 69 | `onerig doctor` says when a harness is newer than the version onerig was checked with (idea of 2026-12-23, from `docs/designs/inspirations/openharness.md` section 3): a note, never a refusal | built 2026-12-27; see Unreleased |
| 70 | Resume the same Claude Code session on the next account at a limit instead of a cold hand-over (idea of 2026-12-23, from `docs/designs/inspirations/openharness.md` section 3) | idea; not decided. measure the tokens against a hand-over first |
| 71 | Passive Codex quota reading from `$CODEX_HOME/sessions/YYYY/MM/DD/*.jsonl` (`payload.rate_limits`, idea of 2026-12-29 from `docs/designs/inspirations/alma.md` section 4) | idea; not decided. pin against one real Codex session capture first |
| 72 | Stuck-worker loop guard stopping repeated identical tool calls before `job_timeout` (idea of 2026-12-29 from `docs/designs/inspirations/alma.md` section 4) | built (2027-01-01): worker-only guard aborts after 20 identical consecutive tool calls (canonicalized JSON input hash, volatile timing keys ignored, alternating edit-test loops allowed) or 16 KiB of periodic repeating output/tool input (period 1-256 bytes), killing the process group without setting `Halt` and preserving the raw log for normal retry/fallback |
| 73 | Pull-on-demand literal history search and bounded range read across `.onerig/sessions/` and `.onerig/runs/` for the lead, with no embeddings (idea of 2026-12-31 from `docs/designs/inspirations/funes.md` section 4) | built (2027-01-02): literal history search and bounded range reads across .onerig/sessions/ and .onerig/runs/ via history.rs, lead MCP tools (search_history, read_history), and onerig search CLI (no embeddings, nofollow safety, strict schemas, explicit clamp reporting) |
| 74 | Export onerig sessions and run summaries to `.funes.jsonl` so `funes` can index cross-harness history without adding Lance/embeddings to onerig (idea of 2026-12-31 from `docs/designs/inspirations/funes.md` section 4) | idea; not decided |
| 75 | Strict unknown-field refusal and explicit clamp reporting on lead MCP tool calls (idea of 2026-12-31 from `docs/designs/inspirations/funes.md` section 4) | built (2027-01-02): strict unknown-field refusal, non-integer `seconds` rejection, and explicit `clamped` reporting for `seconds`, `diffstat`, `diff`, and `task_diff` |
| 76 | Keepalive-aware and wait-aware idle timeouts (idea of 2026-12-29 from `docs/designs/inspirations/alma.md` section 4) | built (2027-01-02): `onerig-gateway` keeps SSE keepalives from resetting `idle` and adds `dead_socket` (default 60 s, capped at `idle`) after keepalives appear; `onerig-core` adds `IdlePause`/`IdleClock` and pauses idle timers (keeping `total` unconditional) during blocking lead MCP calls (`wait`, `ask_owner`, `ask_project`, `delegate_in`, `second_opinion`), wired via `Lanes::with_idle_pause` |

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
  non-retry failure; the next attempt resets the streak anyway. Also
  `chat/remote.rs` `name_made_topic` `index + 1` (`+ -> -`, `1 -> 0`): the
  number only names an untitled topic, and the title there is never blank.
  Also `chat/mod.rs` `spawn_model_fetch` `!fetched.insert` (`delete !`):
  under `cfg!(test)` both branches return before a fetch starts.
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
  dependency version in `crates/onerig/Cargo.toml` and
  `crates/onerig-gateway/Cargo.toml`, commit, then
  `cargo publish --workspace` (the owner's crates.io login is on the
  machine). If a dry run compiles against a stale `onerig-core`, run
  `cargo clean -p onerig-core` and retry.
