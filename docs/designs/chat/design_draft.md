# onerig chat — design draft

Status: draft 3, 2026-11-25. Follows `concepts_brief.md`. Draft 3 incorporates `/btw`, native Windows, flexible role/provider/model selection, and `/model` after a five-reviewer EGM Goldfish pass. Statements about a harness are marked **[observed]** when they were checked on the owner's machine and **[unobserved]** when they come from documentation or `--help` output.

## 1. onerig today, in one paragraph

`onerig run "<goal>"` asks a **planner** (Claude Code `opus` by default, read-only) to split a
goal into tasks, gives each task to the first available **worker lane** in a
separate git worktree on branch `onerig/<run id>`, has a **reviewer** (Claude
Code `sonnet` by default) judge the task's diff, and commits each approved task. A lane is a
`[lanes.<name>]` entry: a harness (`claude`, `codex`, `agy`), a model and a
mode (`direct`: onerig starts the harness; `handover`: onerig writes a
hand-over file and a person runs the harness; `off`). When a worker lane runs
out of quota, the task moves to the next worker lane with a hand-over note. A
run's state, plan and log live in `<repo>/.onerig/runs/<run id>/`; it can
pause (quota, sign-in, Ctrl-C) and be continued with `onerig resume`. copass
reads `state.json` and `plan.json` to hand a run to another agent. The shipped
design is `docs/designs/design_draft.md` ("the base design" below).

## 2. Terms

| Term | Meaning |
|------|---------|
| Session | One sitting of `onerig` (chat) in one repository: its conversation and the runs it started. |
| Run | As in the base design: one plan executed task by task on one branch. |
| Job | As in the base design: one harness process for one prompt. |
| Action | What the chat does in the background for one input: a planner turn, or starting or resuming a run (which runs many jobs). One action at a time. |
| Origin | Whether a task's words were typed by the owner or written by the planner. |
| Owner | The person at the keyboard. |

## 3. Summary

`onerig` with no subcommand opens a chat screen. Text goes to the planner,
which answers, and proposes a plan when there is work to do. The proposal is
held in the session until the owner approves it with `/go`; only then is a
run created, and the base design's machinery does the work. `@<lane> <text>`
starts a one-task run on that lane with the owner's words. The conversation
is kept on disk; run records are shown from each run's own log. A new `pi`
harness brings Microsoft 365 Copilot in through m365-copilot-proxy.

## 4. Changes to the base design

| Change | Base section | Effect on contracts |
|--------|--------------|---------------------|
| `run::start` accepts an already approved plan and skips `planning`. | §5 | None; the run files look as if the planner had run. |
| A new run in a session starts from the session's latest **done** run's branch, not from the main checkout's HEAD. | §10 | `create_run_worktree` takes a base ref. |
| `Task` gains two optional fields: `lane` (pins the task to one lane, no fallback) and `from_owner` (the task's words are the owner's). | §7, §12 | `plan.json` v1 gains optional fields; old readers ignore them. copass should read `from_owner` (section 11). |
| Every prompt starts with an origin line (section 7). | §7 | Prompt text only. |
| The runner checks two flags: `quit` (signals, never cleared) and `stop` (one per action, cleared when an action starts). | §5, §8 | Runner construction. |
| Runners are `Send` (matching `Adapter: Send`), so an action can own the runner on a worker thread. | §8 | Trait bound. |
| Any automatic lane (`mode = "direct"`, covering `claude`, `codex`, and `direct`-mode `agy`; `pi` stays worker-only; `fake` works in any role under `ONERIG_TEST`) can serve `planner`, `reviewer`, or `worker`; manual (`handover`) and `off` lanes stay worker-only. | §9, §11 | Role validation and role-aware `Adapter::spawn` / `outcome`. |
| `lanes.<name>.provider` on `codex` lanes selects `"deepseek"` (default, isolated `CODEX_HOME`) or `"openai"` (user's `codex login` with `--ignore-user-config --ephemeral`). | §9.3, §11 | Optional `provider` config key; `Codex` probe and schema support. |
| Default planner example uses Claude `model = "opus"`; `/model` edits role/provider/model/worker-chain assignments and atomically saves `config.toml`. | §11, §14 | `config::to_toml`, `config::save`, `catalog`, and `/model` modal picker. |
| A `pi` harness; `base_url` lane key; `accept_vendor_terms_risk` applies to `pi` as well as `agy`. | §9, §11 | New config keys and values. |

Unchanged: no new pause reason, no new run phase, `onerig run`, `resume`,
`doctor`, `--plain`, the dashboard screen, the run log's format, and every
job stays fresh (`--no-session-persistence`).

## 5. Session

- Files: `<repo>/.onerig/sessions/<session id>/transcript.jsonl` (section 8)
  and `lock` (held while a process has the session open). Raw logs of
  planner turns go to the same directory as `raw-<n>.log`.
- `onerig` starts a new session. `onerig --continue` reopens the latest
  session: its conversation is shown again and is the planner's context
  from then on.
- A session lists the runs it started (transcript `run` records). A run
  that paused stays resumable with `/go` (the session's latest paused run)
  or with `onerig resume` as today. Approving a new plan while an older run
  is paused starts a separate run; the older one is untouched.
- Since 2026-12-21 a new run works on the branch that is checked out, so it
  builds on earlier work by itself (`docs/designs/in-place/design_draft.md`).
  The next bullet holds for a run with a worktree of its own.
- The base of a new run is the branch of the session's latest run that
  ended `done`, so a follow-up builds on the previous work even before it
  is merged. With no done run, the base is the main checkout's HEAD, as
  today. The planner reads the same tree: its working directory is that
  run's worktree, or the main checkout.

## 5a. Which configuration a run uses (build step 19)

Decided by the owner on 2026-11-30: a project may have its own onerig
configuration; if it has none, the global one applies, as with git's or
Claude Code's settings.

1. `--config <file>` wins, as today.
2. Otherwise, if `<project>/.onerig/config.toml` exists, it is used instead
   of the global file, whole: no merging. `<project>` is the git main
   checkout, or the folder itself when it is not a repository.
3. Otherwise the global `$XDG_CONFIG_HOME/onerig/config.toml`, created on
   first use at a terminal as today.

`.onerig/` is excluded from git by onerig, but a cloned repository can
still contain a committed `.onerig/config.toml`, and such a file can point
a lane's `bin` at a script of its own or loosen the guard. So a local file
is used only once the owner has approved its exact content:

- The approved content is kept in `<data home>/onerig/trusted/<16 hex
  digits of a hash of the project path>.toml`. A file is trusted when its
  bytes equal that copy; comparing the whole content, not a hash, means a
  crafted file cannot pass as an approved one.
- At a terminal, a new or changed local file is shown (its path, every
  lane's harness and `bin`, and any `accept_vendor_terms_risk`), and onerig
  asks `Use this project's onerig configuration? [y/N]`. Yes stores the copy
  and uses the file; no uses the global configuration and says so.
- Without a terminal, an untrusted local file stops onerig with exit code 2
  and a message to approve it at a terminal or to pass `--config`.
- When onerig itself saves the configuration (`/model`), it writes the file
  in use, and a saved local file is stored as approved at the same time.

## 6. What the owner types

### 6.1 Text: a planner turn

Each turn is one fresh job on `roles.planner` (Claude `opus` by default; read-only tools), in
the directory of section 5. Its prompt carries:

1. The planner role, which now says: you talk with the owner; you plan for
   other agents; a plan waits for the owner's approval; answer questions
   without a plan.
2. The conversation so far: the newest owner and planner messages, oldest
   first, up to 40 messages or 24,000 characters, each labelled `owner:` or
   `planner:`.
3. The waiting plan, if any, as JSON, marked "proposed, not approved".

The answer follows a new schema, checked by a new parser in onerig-core:

```json
{ "reply": "text for the owner", "goal": "", "tasks": [] }
```

- `tasks` empty: an answer only. `goal` is ignored.
- `tasks` non-empty: a proposal. `goal` is the planner's one-line summary of
  what the owner wants; the tasks follow today's plan rules (ids, titles of
  at most 100 characters, acceptance criteria). An invalid proposal is
  retried once with the validator's message, then shown as an error.
- **Waiting plan lifecycle:** A new proposal replaces the waiting one. An answer-only turn (`tasks: []`) leaves an existing waiting plan intact; `/go` or `@<lane>` clears it only when `/go` consumes it into a run (`@<lane>` runs a one-task run without erasing a waiting proposal).
- **Retry:** Non-JSON output, missing `structured_output`, or a validation error (`FormatError`) triggers one automatic retry with the error message appended to the prompt, written to the next `raw-<n>.log`. Quota or sign-in failure, or two invalid answers, end the turn with one system line; the owner's message stays in the transcript and can be sent again with Up and Enter. Nothing else changes.

### 6.2 `/go`

With a waiting plan: the plan becomes a run (`run::start` with the plan),
and the run works until it is done, fails or pauses. The waiting plan is
cleared. Without one: the session's latest paused run is resumed. With
neither: a system line says so.

**No `/go` for a plan that runs by itself (the owner, 2026-12-15):** "when
something is delegated, no need to say /go in the delegated chat; and when
in yolo mode, no /go either." So a plan a turn proposes starts at once, as
if `/go` had been typed, when

- the tab is answering another project's `ask_project` (the lead that asked
  delegated the work; why: `delegated by <project>`), or
- `[lead] yolo` is on (why: `yolo is on`),

and only a plan proposed by this turn counts — an answer-only turn never
approves a waiting plan. `Tab::auto_plan_reason` decides, `approve_plan_now`
takes the waiting plan, pushes and taps `plan <id> approved automatically
(<reason>)` and calls `start_run`. The transcript line that would say "type
/go to approve and start" and the phone's copy (`proposal_text`) say `runs
automatically (<reason>)` instead; `proposal_text` takes the reason as a
fourth argument (`None` on the web page's waiting-plan view). With yolo off
in an ordinary tab the plan still waits for `/go`, exactly as before.

### 6.3 `@<lane> <text>`

Starts a one-task run with `from_owner = true`, `lane = <lane>`, the
owner's text as the instructions, the first line of the text (cut at 100
characters) as the title, id `owner-1`, acceptance "What the owner asked
for is done.", and the owner's text as the run's goal.

- `<lane>` must be a non-`off` lane in `roles.worker`. Unknown, `off`, or non-worker lanes are refused with a one-line reason.
- Writes a `run` transcript record with `"from_owner": true`.
- The task is reviewed and committed like any task. If the lane runs out of
  quota, the run pauses with `no_lane` (the pin allows no fallback).
- Questions belong to the planner; a worker task that changes nothing fails
  review as today.

### 6.4 Commands and keys

| Input | Effect |
|-------|--------|
| `/go` | Section 6.2. |
| `/btw <text>` | A side question to the planner, answered while an action works (section 6.6). When nothing works, the same as plain text. |
| `/model` | Open the role, provider, model, and worker-chain picker (section 6.7). Refused while an action works. |
| `/copy [<n>\|all]` | Puts the last `n` conversation lines (30 by default) or all of them on the clipboard (2026-12-14). |
| `/lanes` | Every lane whole — name, harness, model, state — and the three role chains, printed into the conversation (2026-12-14). |
| `/resume [<id>]` | Reopens that session by id in its tab; a bare `/resume` is `/sessions` (2026-12-14). |
| Ctrl-K | The command palette: every command with its usage and description, searched by either, arrows to choose, Enter to run the highlighted one (it lands in the input line, or runs at once when it takes no argument), Esc to close (2026-12-14). Ctrl-P stays the previous tab. |
| `/scroll [<n>\|all]` | Prints the last `n` lines (30 by default) or all of them to the terminal's own screen, so `Cmd+F`, tmux copy mode and any native tool can search and copy them; onerig comes straight back (2026-12-14). |
| `/rewind [<task>] [yes] [--force]` | Takes the run back to before task `<task>` (the current one when bare): a preview naming the commits it would drop and the worktree changes it would lose, then the same line with `yes` performs it. The run is left paused at that task, so `/go` continues there (2026-12-14, rewind design). |
| `/corrections [<task>]` | What the reviewer said after each attempt of the latest run — `t1a1 revise: …` and every issue as `· <file> — <note>`, or `run r1 has no verdict yet` (2026-12-14, the corrections list of the Agentic Context Framework, read from the run's log rather than a second file). |
| `/diff [<task>]` | The run's changes in its worktree against the current task's base — stat, new paths, then the patch, cut at 200 lines — or, with a task number, that committed task's patch (2026-12-14). Nothing is staged. |
| `/export [<path>]` | Writes the conversation as Markdown, under `<repo>/.onerig/exports/<session id>.md` unless a path is given, and names the file (2026-12-14). |
| `/stop`, Ctrl-C | Sets the action's `stop` flag. A planner turn ends; a run pauses `interrupted`. |
| `/quit`, Ctrl-D | Stop the action, wait for its worker thread (the driver kills the harness's process group), restore the terminal, exit 0. |
| Up / Down | Previous / next own message into the input line. |
| PgUp / PgDn | Scroll the conversation one screen at a time (the body's own rows, 23 on a 30-row terminal, since 2026-12-14: eight rows made a long chat feel stuck); it follows new lines again at the bottom. |
| Ctrl-Home / Ctrl-End | Jump to the conversation's first row / back to the newest line (2026-12-14). Plain Home and End stay with the input's own line. |
| Wheel | Three rows per notch. |

### 6.5 While an action works

| Input | Result |
|-------|--------|
| `/stop`, `/quit`, keys | Act at once. |
| `/btw <text>` | Answered by a side planner turn, section 6.6. |
| Text, `/go`, `@lane`, `/model` | Refused with "busy: <action> — use /btw to ask meanwhile"; the text stays in the input line. |

### 6.6 `/btw`: talking while the work goes on

Added at the owner's request on 2026-11-25: the owner may want to say or ask
something while agents work. `/btw <text>` starts a side planner turn next
to the running action, so the run is not interrupted:

- The side turn is an ordinary planner turn (section 6.1) whose prompt also
  carries the current run's goal and task list with each task's state. Its
  answer is a reply only: any `tasks` in it are ignored, and the reply says
  that new work can be planned once the run stops.
- It runs on its own thread with its own runner, built from the
  configuration like the main one. At most one side turn at a time; a
  second `/btw` while one is answering is refused.
- Owner and planner lines are recorded as transcript kinds `owner` and
  `planner` with `"btw": true`, shown as `owner → planner (btw)` and
  `planner → owner (btw)`, and are part of the planner's context afterwards.
- `/stop` stops the main action only; a side turn ends by itself.
  `/quit` stops and joins both.
- A side turn cannot reach the worker that is running: harness processes
  take their prompt once. Telling a running worker something new
  ("steering") stays out of scope.

### 6.7 `/model` and flexible role providers

The owner can assign providers and models to `planner`, `reviewer`, and
`worker` either in `config.toml` or interactively via `/model`.

**A lane named after its model follows it** (owner's ask, 2026-12-14: a lane
still called `codex-gpt` after being pointed at Antigravity). If a lane's name
is the slug of its own harness and model — `<harness>-<model's first token>`,
so `claude-opus`, `codex-gpt`, `agy-gemini`, `opencode-deepseek` — and the
picker changes either, the lane is renamed to the new slug, and its mentions in
the role chains, the profiles and `[run] kibitzer` follow it. A name the owner
chose (`plan`, `work1`) never moves, and a slug already taken is left alone.
The picker's summary line names the move (`lane codex-gpt → agy-gemini`).

#### Role and provider rules (`config.toml`)

- **Default configuration:** `roles.planner` uses `claude` with `model = "opus"`
  (`effort = "medium"`); `roles.reviewer` uses `claude` with `model = "sonnet"`
  (`effort = "low"`). `RawRoles` keeps single-element TOML arrays (`planner = ["plan"]`,
  `reviewer = ["review"]`).
- **Role flexibility:** `roles.planner` and `roles.reviewer` accept any single
  existing automatic lane (`mode = "direct"` — i.e., `claude`, `codex`, or
  `agy` with `mode = "direct"`, plus `fake` under `ONERIG_TEST`; `pi` stays
  worker-only). Manual (`mode = "handover"`) and `off` lanes are rejected for
  `planner` and `reviewer`. `roles.worker` accepts any ordered list of distinct
  existing lanes (`claude`, `codex`, `agy`, `pi`, or `fake`), with at least one
  non-`off` lane.
- **`codex` providers:** `lanes.<name>.provider` is an optional key valid only
  on `codex` lanes:
  - `"deepseek"` (default when omitted, preserving existing configs): sets
    `CODEX_HOME=<data home>/onerig/codex/<lane>` (on Unix `$XDG_DATA_HOME/onerig`
    or `~/.local/share/onerig`) with generated `config.toml` pointing to
    `https://api.deepseek.com/` and `DEEPSEEK_API_KEY`; probes with
    `codex --version`, `codex exec --help`, and `[ -n "$DEEPSEEK_API_KEY" ]`
    via shell (replaced by a cross-platform env check in Step 10).
  - `"openai"`: leaves `CODEX_HOME` unset (using the user's `codex login` in
    `~/.codex`) and writes no `config.toml`; passes `--ignore-user-config` and
    `--ephemeral` **[observed flags via `codex exec --help`]**; probes with
    `codex --version`, `codex exec --help`, and `codex login status` **[observed: `Logged in using ChatGPT`]**.

#### Role-aware adapter behaviour

| Harness | `Worker` | `Planner` / `Reviewer` |
|---------|----------|------------------------|
| `claude` | `--safe-mode --permission-mode dontAsk --tools Read Edit Write Glob Grep Bash --allowedTools Read Edit Write Glob Grep Bash --disallowedTools AskUserQuestion` **[unobserved]** (no `--append-system-prompt`). | `--safe-mode --permission-mode dontAsk --tools Read Glob Grep --disallowedTools AskUserQuestion`, `--append-system-prompt <role>`, and `--json-schema <schema>` **[observed]**. |
| `codex` | `--sandbox workspace-write` **[observed]**. | `--sandbox read-only` **[unobserved]**; role sentence prepended to `stdin`. When `job.schema` is set: `openai` writes `<raw_log_stem>.schema.json` in `job.run_dir` (unique per job so `/btw` never races) and passes `--output-schema <file>` **[unobserved]**; `deepseek` appends a JSON-schema instruction to `stdin` **[unobserved]**; `outcome` extracts the JSON object from the final message text (or fails `Unknown` if none). |
| `agy` (`direct`) | `--dangerously-skip-permissions --sandbox` **[observed]**. | `--mode plan --sandbox` **[unobserved]** (without `--dangerously-skip-permissions`), role sentence prepended to prompt, and `--json-schema <schema>` **[unobserved]** (note: on Windows, prompts longer than 8191 chars still hit the `cmd.exe` argument limit until Step 10); `outcome` reads `structured_output` or extracts a JSON object from `result.response` (or fails `Unknown`). |

#### Interactive `/model` modal picker

Opening `/model` (while idle) shows a modal overlay over the chat screen
(`Esc` / `q` closes, `Enter` selects/confirms):

1. **Role list:** `planner`, `reviewer`, `worker` — each showing its current
   provider, model, effort/mode, or worker fail-over chain summary.
2. **Editing `planner` or `reviewer`:**
   - Choose a provider: `Anthropic (Claude Code)`, `OpenAI (Codex)`,
     `DeepSeek (Codex)`, or `Antigravity (direct)`.
   - Choose a model from the provider's curated catalog (or live `agy models`
     output fetched once off-thread when `/model` opens and `agy` is available)
     or type a custom model name. On Claude lanes, `Tab` cycles `effort` (`low` → `medium` → `high`).
   - Choosing `Antigravity (direct)` when no lane already has
     `accept_vendor_terms_risk = true` shows the vendor-terms risk confirmation
     before applying (`y` to accept, `Esc`/`n` to cancel). `quota_group` is
     derived automatically (`"Claude and GPT models"` for `claude-*`/`gpt-*`,
     else `"Gemini Models"`), preserving any existing custom `quota_group`.
3. **Editing `worker`:**
   - Displays the ordered `roles.worker` fail-over chain (preserving any `pi` or `fake` lanes).
   - `Enter` edits the selected entry's provider (including `Antigravity (manual handover)`) and model;
     `a` appends a new provider/model lane; `x` / `Delete` removes the selected
     entry (refused if it is the sole active worker); `[` / `]` (and
     `Shift+Up` / `Shift+Down`) moves the selected entry earlier or later in the
     fail-over chain.
4. **Persistence:** Confirming a change updates the active `Config` (using
   dedicated lane names per role or forking a name if shared so other roles
   are never mutated unexpectedly), atomically writes the active `config.toml`
   (omitting harness-inapplicable fields such as `effort` on non-`claude` lanes
   so `config::parse` round-trips cleanly), rebuilds the `Lanes` runner,
   refreshes the right-hand panel, and records a concise system line in the
   conversation.

### 6.8 `/update` (build steps 24 and 24b)

Added at the owner's request on 2026-12-01, after opencode's
"/update to install v…" note. onerig is installed with
`cargo install onerig`, so cargo both checks and installs; no HTTP library
is added. Revised the same day after a three-reviewer pass (section 14).

An onerig that came as a download checks and updates itself without cargo; what
differs is in `../packages/design_draft.md`, section 3.

**The binary's path.** `main` reads `std::env::current_exe()` once, at
start, and canonicalises it. That path goes to `Lanes::build` (the worker
guard's scripts) and to the restart below, so a binary replaced while
onerig runs (on Linux `current_exe()` then ends in ` (deleted)`) never
breaks either.

**Cargo.** Every cargo call uses the `cargo` beside the binary when there is
one (rustup puts both in `~/.cargo/bin`), else `cargo` from `PATH`; runs
with the data home as its working directory, so a project's
`rust-toolchain.toml` or `.cargo/config.toml` plays no part; and gets a
null stdin.

**The check.** `chat::run` (not `App::new`, so tests never touch the
network) starts a background check unless `ONERIG_NO_UPDATE_CHECK` is set
to anything non-empty:

- The last answer is kept in `<data home>/onerig/update-check.json` as
  `{"checked_at": <unix seconds>, "latest": "<version>"}`, written to a
  temporary file and renamed into place. An answer younger than 24 hours is
  used without a network call.
- Otherwise it runs `cargo search onerig --limit 3` through `process::run`
  with a 10-second limit and the screen's stop flag (so `/quit` ends it and
  joins its thread), stderr captured, and takes the line that starts with
  `onerig = "` (the exact name; `onerig-core` may be listed too). Cargo
  sends only its own user agent; nothing about the owner, the project or the
  configuration leaves the machine.
- Versions compare as numbers `major.minor.patch`. Anything else (a
  pre-release, no such line, a failure, no cargo) means "no note", and a
  failure is not cached.
- A newer version adds one banner line, `/update to install v<latest>`,
  with `/update` in cyan and the rest in dark grey. Nothing else changes.

**The command.** `/update` (slash popup: "install the newest onerig and
reopen this session"):

1. Refused while any tab works (section 6.9). With one tab: while its main
   action works, with section 6.5's busy message; while only its `/btw`
   turn works, with `busy: btw — wait for its answer`.
2. The install root is the binary's folder's parent (`~/.cargo` for
   `~/.cargo/bin/onerig`). When that folder is not named `bin` or the root
   has no `.crates2.json` listing `onerig`, it says this copy was not
   installed with `cargo install` (giving its path) and does nothing.
3. Otherwise the screen quits as with `/quit` (threads joined, locks
   released, terminal restored) and `chat::run` returns
   `Exit::Update { sessions }` to `main`, which prints
   `updating onerig: cargo install onerig --locked --root <root>` and runs
   that with the terminal as its output. Passing `--root` makes cargo
   replace this binary even when `CARGO_INSTALL_ROOT` or `install.root`
   point elsewhere. Cargo itself does nothing, quickly, when the version is
   already current, so there is no separate "already newest" refusal.
4. If cargo failed or could not start, `main` prints that and waits for
   Enter, so the error stays readable.
5. Then `main` starts the binary at the same path with
   `--session <id>` for every tab that was open, the active one last
   (plus `--config <path>` when one was given on the command line). `--session` is a hidden, repeatable flag
   that opens exactly those sessions as tabs (until step 25, the last one
   given); like `--continue` it stands alone, without a subcommand. On Unix
   the restart is `exec`;
   `main` builds it as a `Command`, so tests never replace the test process.

**Windows (step 24b).** Windows keeps a running `.exe` open, so cargo cannot
replace it. Until step 24b, `/update` on Windows says: quit and run
`cargo install onerig --locked`. Step 24b: before cargo runs, onerig renames
its binary to `onerig.exe.old-<pid>` (allowed for a running program) and
copies that file back to `onerig.exe`; cargo can overwrite the copy, and if
cargo fails nothing needs undoing. The restart is a child process whose exit
code becomes onerig's. At start, onerig deletes `onerig.exe.old-*` files
beside its binary, best effort, skipping any still in use.

**Tests.** Version comparison; reading `cargo search` output with and
without `onerig-core` lines; cache age and the atomic write; the refusals
(busy, not a cargo install); the cargo command line with `--root` and the
working directory; the restart command line with several `--session` ids
and `--config`; the wait after a failed cargo; `--session` opening the
given sessions. Step 24b: the rename and copy with a fake binary in a
temporary directory, and the clean-up at start.

### 6.9 Tabs (build step 25)

Added at the owner's request on 2026-12-01, after opencode's tabs; revised
the same day after the three-reviewer pass. Each tab is one session
(section 5) with its own planner conversation, runs, `/btw` turn and panel;
tabs work at the same time.

**Structure.** Files: `chat/tabs.rs` (the screen and the tab strip),
`chat/sessions.rs` (the `/sessions` list).

- `Tab` is today's `App` plus the session lock, which moves out of
  `main.rs`: session, lock, transcript, `Chat`, formatter, runner,
  main and side threads, their halts, and the background channel.
  `Tab::close` stops and joins only its own threads and releases its lock;
  it never sets the quit flag.
- `Screen` owns the tabs, the active index, the configuration and its path,
  the binary's path, the update note and the event loop. Each frame drains
  the background events of every tab. All tabs' halts share one quit flag
  (`Halt::with_shared_quit`), so a signal stops everything; quitting sets it
  and then closes every tab.
- `render` takes a `View`: the active tab's `Chat`, the tab labels, the
  active index and the update note.
- A tab **works** while its main action or its `/btw` turn runs
  (`main_busy || side_busy`). "Any tab works" is checked by the screen.

**Opening and closing.**

- onerig opens with one new tab; `--continue` opens the latest session in
  it, as today; `--session <id>` (section 6.8) opens the given ones.
- `SessionDir::latest` skips sessions whose transcript is empty, so tabs
  opened and left unused never become "the latest".
- `/new` or Ctrl-T opens a new tab with a new session and switches to it.
- `/sessions` opens a list in the `/model` modal's style (`PickerView`),
  newest first, of the sessions with at least one transcript record: the
  date and time from the session id (UTC, as ids are made), then the first
  owner message that is not `/btw` (cut to fit, or "new session"). Up and
  Down move, Enter opens, Esc closes. Enter on a session already in a tab
  switches to it; otherwise the new tab takes its lock, in one attempt, and
  replays it as `--continue` does; if another onerig holds the lock, the
  active tab says `session <id> is open in another onerig` and nothing
  opens. (Locking to check and then locking again raced with children that
  other threads fork, which inherit the lock file for a moment.)
- `/close` closes the active tab; refused while it works
  ("busy: <action> — /stop it first"). Closing the last tab quits.
- `/quit` and Ctrl-D quit everything: every tab's action is stopped (a run
  pauses `interrupted`, resumable later from its session), every thread is
  joined, every lock released.

**Switching.** Ctrl-N and Ctrl-P move to the next and previous tab (both
wrap), and `/tab <n>` jumps to tab n. These keys reach the program in raw
mode in macOS Terminal, iTerm2 and Windows Terminal; Ctrl-arrows (taken by
macOS Spaces) and Option-digits (they type characters on macOS) are not
used. The screen handles Ctrl-T, Ctrl-N and Ctrl-P before the tab's
`Chat::handle_key`. Each tab keeps its input line, history and scroll.

**Commands while busy.** Section 6.5 still holds inside a tab, except that
`/new`, `/tab`, `/sessions` and the tab keys always work, so the owner can
leave a busy tab. `/close` checks the active tab ("busy: <action> — /stop
it first"). `/model` and `/update` keep their own checks for the active tab
and are refused while another tab works ("busy: tab <n> works — wait or
/stop it").

**The tab strip.** With one tab the status bar is exactly section 8a's.
With two or more, the labels sit between the logo and the active tab's
state, separated by ` │ `: `<n> <title>`, plus a ⠋-style spinner in yellow when that
tab works (a still ` ●` before 2026-12-14, and now the tab's own frame, so
tabs working together do not turn in step). Tabs are numbered by position, so numbers shift after a close; there
is no limit of nine. The title is the first non-`/btw` owner message, cut
to 18 characters with `…`, or "new session". The active label is bold with
its number in cyan; the others are dark grey. When the labels do not fit,
every title is cut to 8 characters; if they still do not fit, only the
active label shows, between `‹<hidden before>` and `<hidden after>›`.
At 80 columns with three tabs, the second active and working:

```text
 ◣ onerig  1 add retries to th… │ 2 fix login ● │ 3 new session    ● run
```

**Work at the same time.**

- One run works in a checkout at a time; a run of another tab gets a worktree
  and a branch of its own meanwhile, so they do not touch each other's files
  (`docs/designs/in-place/design_draft.md`).
- A plain folder (section 11a.4) is locked by the run using it. All tabs
  share one folder, so `/go` in a tab is refused while another tab's run
  works in a plain folder: "the folder is in use by tab <n>'s run". The
  waiting plan stays.
- Harness configuration under the data home (`codex/<lane>/config.toml`,
  `pi/<lane>/models.json`) is shared by tabs that use the same lane.
  `process::write_files` skips a file whose content is already the same and
  otherwise writes a temporary file and renames it, so one spawn never reads
  a half-written file of another.
- The tabs use the same lane accounts, so their quota is spent together.
  Which lanes are exhausted is kept per run (`state.json`); sharing that
  between runs, in a quota file under the data home, is for step 14.
- `/model` saves the configuration of every tab, so it is refused while
  any tab works; after a save every tab rebuilds its runner.

**Tests.** With `TestBackend` and the fake runner: two tabs run at the same
time and each shows only its own lines. All tabs share one fake script, so
the test orders them with `hang` steps. Also: `/close` on a working tab is
refused and on an idle tab releases its lock without stopping other tabs;
`/tab`, `/new` and Ctrl-N/P work while the active tab is busy; `/model`
and `/update` are refused while another tab works; `/go` is refused in a
plain folder while another tab runs, and the plan stays; `/sessions` lists
titles, switches to an open one, opens a closed one by replay, and reports
one locked elsewhere; `latest` skips empty sessions; the strip at 80 and
120 columns with one, three and many tabs; `write_files` leaves an
identical file untouched; `/quit` stops and joins every tab.

### 6.10 The tab bar and the mouse (build step 27)

Added at the owner's request on 2026-12-02, after using the tabs of step 25:
tabs should be seen, opened, switched and closed with the mouse, as in
opencode. The owner chose: the tab bar on its own row at the top, always
shown; the mouse on by default and possible to turn off. Revised the same
day after a two-reviewer pass (design, implementation readiness).

**The tab bar** is the screen's first row, shown with any number of tabs.
At 80 columns, three tabs, the second active and working:

```text
 1 add retries to th… × │ 2 fix login ⠋ × │ 3 new session ×   + New
 ◣ onerig v0.2.6                                              ⠋ run · 4s
```

- One label per tab: `<n> <title>`, a spinner glyph in yellow when it works,
  then ` ×` in dark grey. The active label's number is cyan and bold and its title
  bold; the others are dark grey. Labels are separated by ` │ `.
- The row starts with one space and ends with three spaces and `+ New`
  (`+` cyan, `New` dark grey), which is always shown. The labels get the
  room left: width − 1 − 8.
- Fitting is section 6.9's: titles of 18 characters, then 8, then only the
  active label between `‹<k> ` and ` <m>›`, its title cut to whatever room
  is left (at least one character). Nothing is drawn past the width.
- The status bar (second row) is section 8a's again with any number of
  tabs: the sail, `onerig`, the version, the active tab's state. Section
  6.9's strip inside the status bar goes away. The conversation and the
  panel lose one row; the slash popup stays below the two bars.

**What a click hits.** One pure function, `tab_bar(labels, active, width)`,
returns the row's spans and its targets, each a column range and one of
`Switch(i)`, `Close(i)` or `New`:

- `Switch(i)` covers `<n> <title>` and the spinner; `Close(i)` covers ` ×` (two
  columns); `New` covers `+ New`; `‹<k> ` is `Switch(active − 1)` and
  ` <m>›` is `Switch(active + 1)`. The leading space, the separators and the
  gap before `+ New` hit nothing.
- Columns are display widths (`Span::width()`), so a wide character in a
  title does not shift the targets.
- The screen computes the bar inside each draw, from that frame's width,
  and keeps its targets. A click is matched against the targets of the
  last draw, which is what the owner saw, never against a layout recomputed
  after a tab changed.

**The mouse.**

- `classify_event` turns a left-button press into a click at (column, row)
  and the wheel into a scroll; every other mouse event (release, drag,
  move, other buttons, sideways scroll) is ignored without a redraw, since
  mouse reporting also reports every pointer move.
- A click on row 0 acts on its target: `Switch(i)` makes tab i active;
  `New` opens a tab as `/new` does; `Close(i)` closes tab i. Clicks
  elsewhere do nothing.
- `Close(i)` and `/close` share `close_tab(index)`: refused while that tab
  works, with `busy: <action> — /stop it first` for the active tab and
  `busy: tab <n> works — switch to it and /stop it` for another; closing a
  tab before the active one keeps the same tab active (the index drops by
  one); closing the last tab quits. A `×` click within half a second of a
  close by the mouse is ignored, so a double click does not close two tabs.
- The wheel, anywhere on the screen, scrolls the active conversation by
  three rows, within the same bounds as PgUp and PgDn (which keep eight).
  The bound is the conversation as it is drawn, not its line count: a
  wrapped line takes several rows, so the scroll stops at the first row the
  draw can show (its rows less the rows on screen, the "more below" note's
  row counted in), and a new line never pulls a scrolled transcript down.
  Until 2026-12-14 the bound was the line count, which cut the owner off
  partway up a long chat.
- While the `/model` picker or the session list is open, clicks and the
  wheel do nothing.

**The terminal.** The screen sets the terminal up itself instead of
`ratatui::init`: raw mode, the alternate screen, and mouse reporting
(crossterm's `EnableMouseCapture`) when the mouse is on. A guard undoes it
in its `Drop`, so errors and early returns restore it too. When the screen
quits, mouse reporting is turned off first, before the tabs are stopped and
joined (which can take seconds), and pending events are read off
(`poll(0)`), so no mouse report reaches the shell or the onerig that
`/update` starts. The screen's panic hook restores the terminal only for a
panic on the screen's own thread; a worker's panic, which a tab already
catches and shows as a line, no longer restores the terminal under the
running screen. (Before step 27, `ratatui::init`'s hook did that for every
thread.)

**Turning it off.**

- `[ui] mouse = false` in the configuration starts without mouse reporting;
  the default is `true`. `to_toml` writes `[ui]` only when `mouse = false`,
  so a file saved by `/model` stays readable by onerig 0.2.6, whose
  configuration rejects unknown sections. A project configuration (section
  5a) replaces the global one whole, `[ui]` included.
- `/mouse` turns mouse reporting on or off for the running screen. It works
  while tabs work (it joins section 6.9's commands that always work), and
  with an argument it says `usage: /mouse`. It says
  `mouse on: clicks reach onerig; hold Shift to select text (Option in iTerm2, Fn in macOS Terminal)`
  or `mouse off: the terminal selects text again; /mouse turns clicks back on`.
  It changes neither the file nor the configuration `/model` saves; a
  restart (and `/update`'s) reads the file again.
- The event loop's event source receives the wanted mouse state with each
  call; the real source turns reporting on or off when it differs from what
  it last applied. Tests record those states instead of touching a
  terminal.

**Tests.** `tab_bar`'s spans and targets at 80, 120 and 40 columns with one,
three and twelve tabs (`+ New` always there, nothing past the width, a wide
character in a title); clicks on a label, a `×` (idle and working tabs, a
tab before the active one, the last tab, a second click within half a
second), `‹`/`›`, `+ New` and the gaps; the wheel and its bounds; clicks and
the wheel ignored while a modal is open; ignored mouse events causing no
redraw; `/mouse` while a tab works, its messages and its usage line; the
states the event loop passes to its source; `[ui] mouse` parsed, defaulted,
and written only when false. Tests that look at row 0 or count rows move
down one row.

## 7. Origin lines

Every prompt onerig builds starts with exactly one of these lines:

| Prompt | Lines |
|--------|-------|
| Planner, `onerig run` | `From onerig, not from a person. The Goal line is the owner's own words.` |
| Planner turn in the chat | `From onerig, not from a person. The conversation below is between the owner (a person) and you; only lines marked owner: are the owner's words.` (step 8) |
| Worker, planned task | Header line 2 starts `From onerig, on behalf of the planner agent; not from a person, and nobody can answer questions.`; line 4 is `The Goal line states what the owner asked for; the task below was written from it by the planner agent.` |
| Worker, owner task | Header line 2 starts `From the owner (a person), typed in onerig and passed on unchanged; the owner is not watching this job and cannot answer questions.`; line 4 is `The Goal line and the task below are the owner's own words.` |
| Reviewer | `From onerig, not from a person.` |

In the worker prompt these replace the first sentence of the old header and
the old sentence "Only the Goal line is the user's own words…"; the rest of
the header stays. Retries and hand-overs keep the task's origin because it
is stored in `plan.json`. A planner's answer that sets `lane` or
`from_owner` is rejected, so only the owner's `@lane` text can carry the
owner's origin.

## 8. Conversation and transcript

`transcript.jsonl` holds only what is not in a run log:

```json
{"ts":1764000000000,"kind":"owner","text":"add retries to the HTTP client"}
{"ts":1764000005000,"kind":"planner","text":"Two tasks…","plan":{"goal":"…","tasks":[…]}}
{"ts":1764000009000,"kind":"run","run":"20261125-091200-4c1e","from_owner":false}
{"ts":1764000400000,"kind":"system","text":"planner turn failed: quota (resets 14:00)"}
```

Optional `"btw": true` appears on `owner` and `planner` records from `/btw`.
Transcript records render as `owner → planner` (or `owner → planner (btw)`),
`planner → owner` (plus proposed tasks when `plan` is present), and `system`
notices. After each `run` record, the pane shows that run's log records (live
through the run's sink, and on `--continue` by reading `log.jsonl` together
with `plan.json` for task titles and `from_owner`):

| Log record | Shown as |
|------------|----------|
| `state.run` | `onerig  run <id>: <goal>` |
| `state.plan` | `onerig  plan: <n> tasks` |
| `policy.lane_selected` | `planner → <lane> [agent] t<n> <title>` or `owner → <lane> [owner] t<n> <title>` |
| `harness.tool` | `  <lane>  <tool> <detail>` |
| `harness.started`, `harness.text`, `policy.quota`, `policy.probe` | not shown (the panel shows lanes) |
| `state.verdict` | `reviewer → owner  <verdict>: <summary>` |
| `state.commit` | `onerig  commit <hash> <title>` |
| `state.job_usage` | `onerig  ⏱ <role> <lane> · ctx <n> · in <n> out <n> (cache <n> read) · <cost> · <elapsed>` — one row per finished job, the numbers compacted to `12.4k` / `1.11M` and the seconds to `900ms` / `12.4s` / `2m 05s`; `ctx` is the prompt the request carried (input plus cache read and write), and a job with no price says `unpriced` (2026-12-14, from Freehand: `docs/designs/inspirations/freehand.md` section 3.1) |
| `state.paused`, `state.failed` | `onerig  <phase>: <message>` |
| `state.done` | `onerig  done: branch <branch>` |
| `policy.lane_exhausted` | `onerig  <lane> out of quota` |
| `policy.handover` | `onerig  <lane> hand-over → <path>` |

The panel shows the current run's tasks (✓ done, ▸ current, · waiting, or
"proposed" for a waiting plan) and the lanes with probe and quota state, as
today's dashboard does. Below 80 columns the panel is hidden.

## 8a. How the screen looks (build step 23)

The owner chose a calm chat look on 2026-12-01: the conversation flows
without a frame, each message is marked by a coloured bar, and only the panel
and the input keep a (rounded) frame. Colours come from the terminal's own
16-colour theme, never RGB, so light and dark themes, macOS Terminal and
Windows Terminal all stay readable. The words of every line stay as section 8
gives them; only their styling changes, and `--plain` output and the logs are
untouched.

Colours:

| Who or what | Colour |
|-------------|--------|
| `owner` | green |
| `planner` | magenta |
| `reviewer` | yellow |
| a lane | by its row in the panel: cyan, blue, light cyan, light blue, then again |
| frames, hints, tool steps, onerig's plain notices | dark grey |
| accent: the logo, the input prompt `›`, the current task | cyan |

Rows, top to bottom:

- **Status bar** (one row): ` ◣ onerig` (the rig logo's sail `◣` in cyan,
  `onerig` in bold; until 2026-12-01 a cyan `◈`) and the version in dark
  grey on the left. On the right, one state: `⠋ <action>` in yellow while
  something works (`⠋ run + btw` with a side question), `◇ plan waiting · /go`
  in magenta while a proposal waits, `○ ready` in dark grey otherwise; during
  a run `t<current>/<total>` follows. The braille spinner turns every 90 ms
  and `<elapsed>` in dark grey follows it (`⠋ run · 12s`), as it has since
  2026-12-14; before that the state began with a still `●`.
- **Conversation**, one column in from the left, no frame. The banner stays
  at the top until it scrolls away.
  - A line `<from> → <to>…` starts a message: a blank row above it (not at
    the very top), then `┃ ` in the colour of `<from>`, `<from>` in bold in
    that colour, ` → ` in dark grey, `<to>` in its own colour, the rest
    plain.
  - A line starting with two spaces continues the message above and gets the
    same bar.
  - A tool line `  <lane>  <tool> <detail>` gets the bar in the lane's
    colour, then an icon and `<tool> <detail>` in dark grey: `✎` when the
    tool name contains `edit`, `write` or `patch`; `$` when it contains
    `run`, `bash`, `command`, `shell` or `exec`; `·` otherwise.
  - A line `onerig  <text>` has no bar: two spaces, an icon and `<text>`.
    `✓` in green for `check passed…` and `done…`; `✗` in red for
    `check failed…`, `check timed out…`, `failed…` and `blocked…`; `◆` in
    cyan for `commit…`; `!` in yellow for `paused…` and for text containing
    `out of quota` or `hand-over`; `·` with dark grey text for the rest. The
    missing bar is what says onerig spoke; the logs keep the `onerig` label.
  - Long lines wrap at spaces; a word longer than the row breaks. Wrapped
    rows keep the bar and the indent of their line.
  - When an action runs, a blank row then `⠋ <action> is working · <elapsed>
    · /stop to cancel` closes the conversation (the spinner in the accent and
    bold, the rest dark grey, `/stop to cancel` only for the main action), so
    the turn is seen the moment Enter is pressed. Added 2026-12-14.
  - When scrolled up, the last row says `↓ more below · PgDn` in dark grey.
- **Panel** (36 columns from 80 columns up, 50 from 110 since 2026-12-14,
  since a 36-column role line ended inside the harness and model the owner
  reads; a lane's name gets 12 columns instead of 10 in the wide one), two
  rounded frames in dark
  grey with bold titles:
  - ` Tasks `, with `<done>/<total>` on the right of the top edge during a
    run and `proposed` while a plan waits. Rows: `✓` green with the title in
    dark grey, `▸` cyan with the title in bold, `·` dark grey for waiting.
  - ` Lanes `: the three role lines in dark grey, a blank row, then one row
    per lane: a dot, the name in its colour padded to 10, the harness in dark
    grey padded to 6, the state. The dot is green for `ok` and quota
    figures, red for `failed` and `exhausted`, dark grey for the rest. A
    quota figure `<n>% left` shows as five cells, `▰` for each fifth left
    (rounded) and `▱` for the rest, then `<n>%`; the cells are green above
    50, yellow above 20, red otherwise. Other states are dark grey text.
  - Text too long for its row ends in `…` instead of being cut.
- **Input**: a rounded frame in dark grey with no title, the prompt `› ` in
  cyan. Since 2026-12-14 the box wraps its text and grows with it: a line
  longer than the row continues under the prompt with a two-column indent, the
  box takes one row per wrapped row up to eight and then scrolls its rows to
  keep the caret in view, so a long message is never cut off.
- **Footer** (one row): the same hints as now, each command in the default
  colour and its description in dark grey.
- The `/model` picker and the command popup get rounded frames; nothing else
  changes there.

Tests render with `TestBackend` at 80 and 120 columns and check the text and
the colours of the cells that carry meaning (bars, names, icons, dots).

## 9. Threads

- The UI thread owns the terminal and draws on every key and every record.
- Each action runs on a worker thread that owns the `Lanes` runner and
  sends records and its result over a channel; the runner comes back with
  the result. If the worker panics, the runner is rebuilt from the
  configuration and the panic message is shown as a system line.
- A `/btw` side turn runs on a second worker thread with a second runner
  (section 6.6) whose `Halt` shares `quit` with the main `Halt` via
  `Halt::with_shared_quit` so `/stop` cancels only the main action while
  `/quit` and signals stop both; its records go over the same channel, tagged
  as side.
- `/quit` sets both `quit` and `stop`; signals set `quit` (checked by
  `is_set()`), join any running workers, then restore the terminal. A run
  stopped this way pauses `interrupted` and resumes later.

## 10. The `pi` harness and the M365 lane

### 10.1 Configuration

```toml
[lanes.m365]
harness = "pi"
model = "gpt-5.5-think-deeper"
base_url = "http://127.0.0.1:4143/v1"
accept_vendor_terms_risk = true

[roles]
worker = ["gemini", "m365", "deepseek"]
```

`pi` lanes are workers only. `model`, `base_url` and
`accept_vendor_terms_risk = true` are required. The owner installs `pi`,
runs m365-copilot-proxy and signs in to it; onerig starts neither and never
sees the account's credentials.

### 10.2 Call **[observed on Windows: 2026-11-30 without tools, 2026-12-01 with six tool calls in a whole onerig run: `tests/fixtures/pi/task.jsonl`]**

onerig writes `<data home>/onerig/pi/<lane>/models.json` with one provider
named `onerig`: `baseUrl`, `"api": "openai-completions"`, `"apiKey":
"not-needed"`, `compat` with `supportsDeveloperRole`,
`supportsReasoningEffort` and `supportsUsageInStreaming` false, and the
lane's model. Then:

```text
PI_CODING_AGENT_DIR=<data home>/onerig/pi/<lane>
pi --mode json --no-session --no-skills --no-extensions --no-mcp
   --no-prompt-templates --no-context-files --no-approve
   --provider onerig --model <model> --tools read,grep,find,ls,edit,write
   "Follow the onerig task above."        # the prompt itself on stdin
```

- The prompt goes on stdin, which pi prepends to the first message; the
  command line stays short on Windows without a prompt file.
- The `--no-*` flags keep the worker to onerig's prompt. The first live run
  showed pi loading the owner's global skills and `AGENTS.md`/`CLAUDE.md`
  despite `PI_CODING_AGENT_DIR`, which both leaked the owner's setup into the
  request and pulled the model toward unrelated instructions; `--no-approve`
  also ignores a cloned project's trust-gated pi files. pi 1.5.0 accepts
  them, and with them the owner's `AGENTS.md` and skills stayed out
  (2026-12-01).
- Observed stream: `session`, `agent_start` (once per job), then per turn
  `turn_start`, `message_start`/`message_end` for the assistant (and for the
  system and user messages in the first turn), `message_update` deltas
  (thinking, text, and tool calls as `toolcall_start`, `toolcall_delta`,
  `toolcall_end`), per tool call `tool_execution_start` (with `toolName` and
  `args`), `tool_execution_end` (with `toolCallId`, `toolName`, `result`,
  `isError`, `durationMs`, but no `args`) and a `toolResult` message, and
  `turn_end` (with `toolResults`); at the end `agent_end` (the whole
  conversation again, with `toolsAdded`) and `agent_settled`
  (`{"aborted": false}`). The assistant's `message_end` has `stopReason`,
  `rawStopReason`, `durationMs`, `responseId`, `thinkingLevel` (`"off"`) and
  `usage`, which is zero on every call: the lane's `compat` turns usage in
  streaming off, so the pi lane reports no token figures (step 14's cost
  brake gets none from it).
- When the upstream model's quota is spent, the proxy may answer in plain
  text with `stopReason: "stop"` and zero usage instead of failing; the job
  then ends `Done` with no change, and the reviewer sends it back.

- Tools: the lean file set the proxy recommends, without `bash`. The live
  task of 2026-12-01 settled it: `ls`, `read` ×3 and `edit` ×2 did the work,
  and the model said, correctly, that it could not run the tests; the check
  before review (section 11b) runs them instead. `bash` is not added.
- `parse`: `tool_execution_start` → a tool line (name; `path` or `command`
  from its args); `tool_execution_end` is ignored, since it has no args and
  would name every call twice. `agent_start` → started, once per job: every
  assistant turn opens with its own `message_start`, which would report a
  six-tool job as started seven times.
- `outcome`: `Done` when the exit code is 0 and the last assistant
  `message_end` has `stopReason: "stop"`. A tool turn ends with
  `stopReason: "toolUse"` (`rawStopReason: "tool_calls"`); only the last
  assistant message counts. `error` or `aborted`: classified by
  `errorMessage` — `PerUserThrottled` and the usual quota signs are `Quota`
  (reset one hour later unless the text names a time), sign-in failures
  are `Auth`, the rest `Unknown`. `length`: `Unknown`.
- Probe: `pi --version`, then `pi --list-models onerig` with the lane's
  agent directory; neither reaches the proxy. A proxy that is down fails
  the first job of a planned task, which then moves to the next worker
  lane; an owner task (pinned) pauses instead.
- Quota report: none.

## 10a. Windows

The owner tests the M365 lane from a Windows computer, natively (decided
2026-11-25, over WSL). Three parts of onerig are Unix-only today; each gets a
Windows counterpart behind `cfg`, with the Unix code unchanged:

| Today (Unix) | Where | Windows |
|--------------|-------|---------|
| Each job leads its own process group (`process_group(0)`); stop is SIGTERM to the group, then SIGKILL after the grace period. | `process.rs` | Each job is assigned to a Job Object (`windows-sys`), started with `CREATE_NEW_PROCESS_GROUP`; stop sends `CTRL_BREAK_EVENT`, then `TerminateJobObject` after the grace period. Closing the job handle kills what is left. |
| The run lock is `flock`; an orphan check sends signal 0 to the recorded group. | `store.rs` | The lock is `File::try_lock` from the standard library on both platforms (replaces `libc::flock`). The lock file records the job's process id; the orphan check opens that process and asks whether it has exited. |
| SIGINT, SIGTERM and SIGHUP set the stop flag. | `main.rs` | Ctrl-C and Ctrl-Break set it (console control handler). |

Also needed on Windows:

- **Finding a harness.** npm-installed CLIs are `.cmd` files (`claude.cmd`,
  `pi.cmd`). onerig resolves a lane's `bin` through `PATH` and `PATHEXT`
  before spawning.
- **Long prompts.** A command line through `cmd.exe` is limited to 8191
  characters, and a prompt with a diff is longer. Prompts that today go as
  an argument move to stdin (Claude, Codex already) or to a file: `pi` reads
  `@<file>`; `agy`'s prompt stays an argument and is checked against the
  limit **[unobserved on Windows]**.
- **Paths.** Without `XDG_DATA_HOME` and `HOME`, the data home is
  `%LOCALAPPDATA%` and the configuration is
  `%APPDATA%\onerig\config.toml`.
- **CI.** A `windows-latest` job runs fmt, clippy and the tests; tests that
  need a Unix shell script are marked Unix-only, each with a Windows twin
  where the behaviour matters (process stop, lock, orphan check).

## 11. Safety

- **pi has no sandbox.** Its file tools accept absolute paths, so a pi lane
  can read and write outside the worktree. Without `bash` it cannot run
  commands. The review sees only the worktree's diff. This is why the lane
  needs `accept_vendor_terms_risk`.
- **Data leaves the machine.** A pi lane sends the task and the files it
  reads to Microsoft through the owner's work account. The warning printed
  for the lane says: "lane m365 sends code to Microsoft 365 Copilot through
  an unofficial proxy on your work account; your employer's policy or
  Microsoft's terms may forbid this."
- **The transcript** stores the owner's messages and the planner's answers
  under `.onerig/`, which onerig already excludes from git.
- copass's onerig adapter reads `from_owner` and labels those tasks as
  typed by the user, not written by the planner (build step 12, copass
  PR #8). Only the boolean `true` counts.

## 11a. Worker guard and plain-folder snapshots (build step 17)

Decided by the owner on 2026-11-30: harness rules plus a shared guard; a
blocked command fails and the work goes on; a folder that is not a git
repository gets a private snapshot history. The threat is an agent's
accident (a model deleting or pushing by mistake), not an agent trying to
escape: every layer can be bypassed on purpose, and together they stop the
common mistakes. Draft 2 of this section resolves three reviews (section
11a.7).

### 11a.1 What is blocked, in worker jobs only

| Command | Blocked when |
|---------|--------------|
| `sudo` | always |
| `git push` | always, in any form |
| `git reset` | with `--hard` |
| `git clean` | with a force flag (`-f`, `--force`, or a short cluster containing `f`) |
| `rm` | recursive (`-r`, `-R`, `--recursive`, or a cluster containing `r`/`R`) and any target that is the job's root itself, outside the job's root and outside the temporary directory, or given with `--no-preserve-root` |

`rm -rf build` inside the job's root stays allowed, because build and test
scripts do it all the time and the job's root is either a throwaway
worktree or a snapshotted plain folder. Targets are made absolute against
the command's working directory and normalised lexically (no symlink
resolution). `git`'s global options before the subcommand are skipped
(`-C <dir>`, `-c <key=value>`, `--git-dir=…`, `--work-tree=…`,
`--namespace=…`, `--no-pager`, `-p`, `--bare`); aliases are not resolved.
Planner and reviewer jobs have read-only tools and get none of this.

### 11a.2 Layers

1. **Harness rules**, added by each worker adapter:
   - Claude: the existing `--disallowedTools` list gains `Bash(sudo:*)`,
     `Bash(git push:*)`, `Bash(git reset --hard:*)` and `Bash(git clean -f:*)`
     **[unobserved: rule syntax]**. `rm` is left to layer 2, whose rule
     depends on the targets.
   - OpenCode: `OPENCODE_CONFIG_CONTENT` (present in OpenCode 2.4.1
     **[observed]**) set to
     `{"permission":{"bash":{"*":"allow","sudo *":"deny","git push*":"deny","git reset --hard*":"deny","git clean -f*":"deny"}}}`;
     `--auto` approves only what is not denied **[observed in
     `opencode run --help`]**; how this merges with the owner's own config
     is **[unobserved]**.
   - Codex: already in the `workspace-write` sandbox, which has no network.
     agy: already `--sandbox`. pi (step 11): none of its own.
2. **Shared guard on `PATH`.** The decision lives in onerig itself:
   `onerig-core::guard::decide(program, args, cwd, root, temp)` is a pure
   function with unit tests. Three tiny POSIX scripts `rm`, `git` and
   `sudo` each run `exec "<onerig executable>" __guard <name> "$@"`. The
   hidden `__guard` subcommand calls `decide`; on a block it prints
   `onerig blocked "<command>": destructive commands are not allowed in worker runs; leave this step to the owner.`
   to stderr, appends the command line (newlines replaced by spaces) to
   `<job cwd>/.onerig/guard.log`, and exits 1 even if the append fails;
   otherwise it executes the real program: the first match on `PATH`
   without the guard directory. The scripts live in
   `<data home>/onerig/guard/<16 hex digits of a hash of their content>/`,
   written to a temporary name and renamed, so a directory's content never
   changes once it exists and concurrent runs cannot truncate each other's
   scripts. A program called by absolute path (`/bin/rm`) bypasses this
   layer.

`HarnessRunner::run` adds layer 2 to every worker job's spawn in one place:
`PATH` with the guard directory first, plus `ONERIG_GUARD_ROOT=<job cwd>`.
The runner gets the guard directory from `Lanes::build`, which installs it;
if installing fails, onerig prints one warning line and runs without
layer 2. Layer 2 is Unix-only until build step 10 adds `.cmd` scripts that
call the same `__guard` subcommand.

Dropped from draft 1: a push block through `GIT_CONFIG_*` variables. Codex
filters variables whose names contain `KEY` out of its shell, which would
leave `GIT_CONFIG_COUNT` without its key and break every git call in a Codex
worker; it would also replace an owner's own `GIT_CONFIG_COUNT`, and a
longer `pushInsteadOf` of the owner's wins over an empty one.

### 11a.3 Seeing a block

After each worker job the run machine reads and then removes
`<worktree>/.onerig/guard.log`, and records one
`policy.blocked { lane, command }` per line. The Claude adapter also turns
each entry of its result line's `permission_denials` into the same
`harness`-reported block **[unobserved: entry shape]**; OpenCode's denials
are not visible to onerig **[unobserved]**. The conversation shows
`onerig  blocked <lane>: <command>`; the plain output prints
`blocked   <lane>: <command>`. The attempt itself goes on; the worker got
the message.

### 11a.4 A folder that is not a git repository

The owner's folder is not turned into a repository, and nothing new is
written inside it except `.onerig/` (as today). onerig keeps a private
history in `<data home>/onerig/shadow/<folder name>-<8 hex digits of a hash
of its path>/`, out of the worker's reach and out of cloud-synced folders,
and drives it with a `Git` built by `Git::shadow(folder, git_dir)`:

- `GIT_DIR` and `GIT_WORK_TREE` point at the history and the folder;
- `GIT_CONFIG_GLOBAL` points at an empty file in the data home and
  `GIT_CONFIG_NOSYSTEM=1`, so the owner's identity, signing, hooks and
  global ignore rules do not apply;
- `GIT_AUTHOR_NAME`/`GIT_COMMITTER_NAME` `onerig`, and
  `GIT_AUTHOR_EMAIL`/`GIT_COMMITTER_EMAIL` `onerig@localhost`;
- the history's `info/exclude` lists `.onerig/`. The folder's own
  `.gitignore` files apply: ignored files are neither shown nor restored.

`Machine` owns its `Git` (today it borrows the one in `Env`). The run's
state keeps `branch` empty, as plain runs have today, so prompts, the done
line and the next run's base do not change; two new fields, defaulting to
empty and keeping state format 1, hold `shadow_branch` (`onerig/<run id>`
in the history) and `shadow_start` (the start snapshot's hash). Wherever
the code tests `branch.is_empty()` today it uses `shadow_branch` when that
is set; a plain run started before step 17b has neither and keeps today's
behaviour on resume.

Start of a plain-folder run, before `RunDir::create`:

1. Refuse the home directory and a filesystem root.
2. Take the folder lock `<history>/onerig.lock` (`Lock::acquire_file`) for
   the whole run; a second run or an undo in the same folder is refused.
   With the lock held, a leftover `index.lock` is removed.
3. Create the history if missing (`git init`), list what a snapshot would
   hold (`git ls-files --others --cached --exclude-standard -z`), and
   refuse above 10,000 files or 200 MB.
4. Commit everything as "before run <id>" on a new branch
   `onerig/<run id>` (the history may already hold earlier runs). If the
   commit contains a nested repository (a gitlink), refuse and name it:
   its files would not be snapshotted.
5. Write the run's state with `shadow_branch` and `shadow_start`.

During the run, `task_base`, the reviewer's diff (`task_diff`) and the
commit of an approved task (`commit_task`) work on the history exactly as
in a git run. The worker still edits the folder itself.

**`onerig undo`** undoes the latest plain-folder run in this folder (no run
id: undoing an older run would also undo the later ones):

1. Take the folder lock; refuse if a run holds it.
2. Commit the folder's current state as "before undo of <id>" on
   `refs/onerig/undo-<id>`, so the undo can itself be undone by hand.
3. For each path the run changed between `shadow_start` and the tip of
   `shadow_branch`: when the file's current content still equals the
   tip's (or the file is still absent), put back the start version, or
   remove the file if the run added it. Otherwise leave it and list it as
   changed since the run.
4. Print what was restored and what was left; exit 0, or 1 if nothing
   could be undone. A git run is not undoable this way (its work is on its
   own branch), which onerig says.

### 11a.5 Limits

- Windows: layer 2 waits for `.cmd` scripts (step 10); PowerShell's
  `Remove-Item` is not covered by layer 2 on any platform.
- A harness that rebuilds `PATH` from the owner's shell start-up files may
  put another `rm` or `git` before the guard directory **[unobserved for
  Claude Code's Bash tool]**; layer 1 still applies.
- Ignored files of a plain folder (its own `.gitignore`) are not in the
  snapshot.

### 11a.6 Tests

- `guard::decide` table tests for every row of 11a.1, including
  `git -C x push`, `rm -rf build` (allowed), `rm -rf ..`, `rm -rf /tmp/x`
  (allowed), `rm -r -f ~/x`.
- The installed scripts are checked by running one with `sh` against a stub
  `onerig` (Unix only).
- A fake worker step writes `.onerig/guard.log` with its existing `writes`
  field; the run log then holds `policy.blocked`.
- Claude and OpenCode worker spawns carry their rules; planner and
  reviewer spawns do not.
- Plain-folder runs: real diff in the review prompt, shadow commits,
  refusal of home, of over 10,000 files and of a nested repository, the
  folder lock, and `undo` restoring changed files while leaving a file the
  owner edited afterwards.

### 11a.7 Changes from draft 1 of this section

- The `GIT_CONFIG_*` push block is dropped (Codex filters `KEY` variables;
  owner config collisions; longer `pushInsteadOf` wins) — design review.
- The rule decision moved from shell scripts into Rust (`guard::decide`),
  tested as a table; scripts are content-addressed (no rewrite races) —
  all three reviews.
- `rm` is blocked by target, not by flags alone, so build and test scripts
  keep working inside the job's root — design review.
- The block log lives in the worktree (sandboxes cannot write the run
  directory); Claude's own denials are recorded too — readiness and
  zoom-out reviews.
- The shadow history moved out of the folder into the data home, with an
  isolated git identity and configuration, a folder lock, size and nested-
  repository checks — all three reviews.
- `branch` stays empty for plain runs; `shadow_branch` and `shadow_start`
  are new fields — design and readiness reviews.
- `undo` takes no run id and restores only files nobody changed since the
  run — zoom-out and design reviews.

## 11b. A check before review (build step 20)

Decided by the owner on 2026-11-30, from a look at paperclip's review gates:
a project's own test command runs after each worker attempt and before the
reviewer, so a red check costs no review tokens.

- **Configuration.** `[run] check = "<command>"`, optional; absent means no
  check, as today. An empty string is a configuration error. A project's
  own `.onerig/config.toml` may set it, so the approval summary of section
  5a shows it as `  check: <command>`.
- **When.** At the start of the reviewing phase, before the reviewer's
  prompt is built, for every attempt (also after a manual lane's `/go`, and
  again on resume, since running a check twice is harmless). A run whose
  task is already approved (its commit failed) skips it.
- **How.** The command runs in the task's working directory (the worktree,
  or the plain folder) through `sh -c` on Unix and `cmd /C` on Windows,
  with the run's idle and job timeouts and its stop flags, through the
  process driver, so it is stopped like a job. It runs without the worker
  guard: it is the owner's command, not an agent's.
- **Passed** (exit code 0): the reviewer runs as before.
- **Failed** (another exit code, or a timeout): no reviewer job. The task
  goes back to executing exactly as after a `revise` verdict, with one
  issue `{ file: "(check)", note: "<command> exited <code>: <last 4 KB of
  its output>" }`, so the next attempt's hand-over shows what failed.
- **Stopped**: the run pauses `interrupted`, as for a job. **Cannot start**
  (no shell): the run pauses `job_failed` with the reason.
- **Record.** A new `state.check { command, passed, exit_code, tail }`
  record; the chat, the dashboard and the plain output show
  `onerig  check passed: <command>` or
  `onerig  check failed (exit <code>): <command>`.

Decisions after a readiness review (2026-11-30):

- The machine runs the check itself through `process::run` (no `Runner`
  change), with `idle = total = run.job_timeout` (a check may compile for a
  long time while writing only to stderr), the run's stop flags, and the
  run lock's process-group record, as `job()` does. Tests use commands that
  mean the same in `sh` and `cmd`: `exit 0`, `exit 3`, `echo boom`.
- `state.check { command, passed, exit_code: Option<i32>, tail }`; a
  timeout is a failure with `exit_code: null` and the note "<command> timed
  out after <job_timeout>". A stopped check or one that cannot start writes
  no record. The tail is the last 4 KB of stdout and the stderr tail
  together (`prompt::output_tail`).
- A failed check sets the new `LastEnd::Check`, whose hand-over reason is
  "check failed"; the issue list keeps its heading.
- `config::to_toml` keeps `check`; the approval summary lists it after the
  lanes as `  check: <command>`.
- Plain output: `t1 check        passed: <command>` or
  `t1 check        failed (exit 3): <command>` / `failed (timed out): ...`,
  which the dashboard shows as it shows every plain line; the chat shows
  `onerig  check passed: <command>` and the failed forms.
- A `check` in the global configuration runs in every project, so the
  README recommends setting it in a project's own `.onerig/config.toml`.
- For capturing fixtures, `ONERIG_KEEP_RAW_LOGS=1` makes every harness job
  keep its raw output in the run directory, not only failed ones.

## 12. Testing

- The fake runner's script gains planner-turn answers (`reply`, `goal`,
  `tasks`) so sessions are tested without a model.
- A `Chat` state type (waiting plan, current action, input, history) is
  driven by key events in unit tests; rendering is checked with ratatui's
  `TestBackend`, as today's dashboard is.
- One manual check in a real pseudo-terminal per screen change, as in build
  step 5.
- Every step keeps `cargo test` green, so `onerig run`, `resume` and
  `doctor` keep their behaviour.

## 13. Build steps

| Step | Content | Done when | Live harness |
|------|---------|-----------|--------------|
| 6 | `Task.lane` and `Task.from_owner`; lane pinning in selection; origin lines in all prompts; run from a given plan; base ref for a run's worktree. | Done 2026-11-25: unit and state-machine tests pass with the fake runner. | no |
| 7 | Two stop flags; `Send` runners. | Done 2026-11-25: `Halt` holds a quit flag (signals, never cleared) and a stop flag (cleared per action); tests show a cleared stop lets the next action run and a quit keeps pausing; runners are `Send`. | no |
| 7b | Flexible role assignment, `codex` `provider` (`deepseek`/`openai`), `opus` planner default, role-aware `claude`/`codex`/`agy` adapters, provider/model catalog, `config::to_toml` & `config::save`. | Unit and adapter tests pass; config round-trips cleanly; quality gates green. | no |
| 8 | Planner turn: schema, parser, prompt, raw logs in the session; transcript files and the session lock. | Fixture of two real turns (one answer, one proposal) captured; tests pass. | yes, two small calls |
| 9 | Chat screen: input, conversation, panel, commands, `/btw` side turns, `/model` role/provider/model/worker-chain picker, `--continue`. | A scripted session, with a `/btw` answered while a run works and `/model` config persistence, renders with `TestBackend`; manual check in a terminal. | no |
| 10 | Windows (section 10a). | Built 2026-11-30 (PR #1): Windows code behind cfg, CI on windows-latest; the PATH guard stays Unix-only and Windows workers keep their harness rules. CI is green on Windows; on the owner's Windows computer `onerig doctor` probes the lanes and one fake-lane run ends done. | no (owner's machine) |
| 11 | `pi` adapter and the M365 lane. | Built 2026-11-30 from pi's documented JSON events (prompt on stdin, per-lane models.json); the live task is still to do. One real task through the proxy, run by the owner on Windows, captured as a fixture. Needs the owner's pi, proxy and sign-in, and an explicit go-ahead. | yes |
| 12 | copass reads `from_owner` (copass repository). | Done 2026-12-02 (copass PR #8): copass's test with an owner task passes; the task is labelled as typed by the user and stays a reply. | no |
| 13 | Multi-account isolation per provider (`profile` / isolated home directories per lane). | Two accounts of the same harness sit in one failover chain without signing out; tests verify isolated env/home resolution and failover. | no |
| 14 | Proactive quota & reset-time telemetry in the right-hand panel (extend `QuotaReport` to local Claude/Codex usage windows where observable). Also a cost brake (from paperclip): token and cost figures the harnesses report are summed per run and shown in the panel, and `[run] max_cost_usd` pauses a run that reaches it. | Fixtures for local Claude/Codex usage windows parse into `QuotaReport` and render remaining % / reset time in the panel before hitting 429s. | no |
| 15 | One-command Chat ↔ Raw CLI handover (launch/attach a raw interactive harness CLI in the run workspace with hand-over context or `copass` handoff). | Single command/shortcut launches the harness in the task worktree with hand-over context attached without copy/paste; terminal restore test passes. | no |
| 16 | Plain-Markdown project memory (`.onerig/memory.md`). | Memory file is read into planner context and editable directly by the owner without a database or daemon; round-trip tests pass. | no |
| 17a | Worker guard (section 11a.1 to 11a.3): harness rules, `PATH` scripts, push block, `policy.blocked`. | Done 2026-11-30: The guard scripts block and pass the commands of 11a.1 in tests; a fake worker job's blocked call shows as `policy.blocked`; Claude and OpenCode spawns carry their deny rules. | no |
| 17b | Plain-folder snapshots and `onerig undo` (section 11a.4). | Done 2026-11-30: A plain-folder run gives the reviewer a real diff, commits approved tasks to the shadow history, refuses home and oversized folders, and `undo` restores the start state, all in tests. After each worker attempt the folder is also saved to `refs/onerig/left-<run id>`, so `undo` puts back an unapproved attempt's edits too. | no |
| 18 | Same-lane session resume on reviewer `revise` attempts (`--session` / `-c`). | Revising on the same lane continues its harness session instead of starting cold; cross-lane fail-over still writes a fresh hand-over. | no |
| 19 | Project-local configuration with owner approval (section 5a). | Done 2026-11-30: A trusted local file is used, a changed one is asked about at a terminal and refused without one, and `/model` saves to the file in use, all in tests. | no |
| 20 | A check before review (section 11b). | Done 2026-11-30: A failing check sends the task back without a reviewer job and its output reaches the next attempt; a passing one goes to review; all with the fake runner. | no |
| 21 | A generic `command` harness: any CLI that takes the prompt on stdin and prints its answer becomes a lane by configuration (from paperclip's "if it can receive a heartbeat"). | A scripted CLI drives a whole task in tests. | no |
| 22 | Configuration revisions: `/model` keeps the previous `config.toml` and can go back one step. | Save, revert and the approval of section 5a work together in tests. | no |
| 23 | The chat screen's look (section 8a). | `TestBackend` tests check the text and colours of 8a at 80 and 120 columns; the owner looks at it in a real terminal. | no |
| 24 | `/update` on Unix (section 6.8), with `--session` and the binary's path read once. | The check, the cache, the refusals, and the cargo and restart command lines pass in tests; the owner updates once from a published version on macOS. | no |
| 24b | `/update` on Windows (section 6.8). | The rename-and-copy and the clean-up pass in tests; the owner updates once on Windows. | no (owner's machine) |
| 25 | Tabs (section 6.9). | The tests listed in 6.9 pass; the owner checks Ctrl-T, Ctrl-N and Ctrl-P in macOS Terminal and Windows Terminal. | no |
| 27 | The tab bar and the mouse (section 6.10). | The tests listed in 6.10 pass; the owner clicks tabs, `×` and `+ New` in macOS Terminal and Windows Terminal and selects text with Option/Shift. | no |
| 26 | Remote control and chat apps (Telegram and the like), owner's idea of 2026-12-01. | A design note first: no cloud relay of our own, only the owner may drive it, the M365 proxy never exposed. | later |

Steps 13–16 each get a short design note before implementation. Explicit non-goals remain unchanged: no Electron GUI, embedded browser, mobile companion app, or cloud relay — `onerig` stays a single lightweight Rust binary.

## 14. Changes across drafts

Draft 4 (2026-12-01) added the screen's look (§8a), `/update` (§6.8) and
tabs (§6.9). A three-reviewer pass (scope, design, implementation
readiness) changed §6.8 and §6.9 before any code: the restart reopens the
open sessions by id (`--session`) instead of `--continue`, which opens the
newest session; the binary's path is read once at start; cargo installs
with `--root` and runs outside the project; the "already newest" refusal
and the second update note were cut; Windows self-update moved to step
24b with a rename-and-copy instead of a rename-and-undo; tab keys avoid
those macOS keeps (Ctrl-arrows, Option-digits) and Ctrl-W; the strip lost
its extra marks; "works" covers `/btw` turns; closing a tab never sets the
shared quit flag; shared harness files under the data home are written
atomically; `/go` in a plain folder is refused while another tab runs.

Draft 3 (2026-11-25) added `/btw` side turns (§6.6), native Windows (§10a),
flexible role/provider/model selection and `/model` persistence (§6.7, step 7b),
and resolved the five-reviewer Goldfish pass (dedicated `Halt::with_shared_quit`
for `/btw`, per-job schema file paths, derived `agy` `quota_group`, `to_toml`
key filtering, and explicit transcript/log rendering rules).

Draft 2 changes from draft 1:

- A proposed plan no longer creates a run. It waits in the session; `/go`
  creates the run. This removes the `plan_approval` pause, the leftover
  worktrees of rejected plans, and the risk of `onerig resume` running an
  unapproved plan (zoom-out 1, design 1, readiness 1).
- Planner turns are fresh jobs carrying the recent conversation; no Claude
  session is resumed, so `--no-session-persistence` stays and nothing
  appears in the owner's Claude history (zoom-out 3, design 4, readiness 3).
- `@lane` always starts its own one-task run; nothing is appended to an
  existing run (zoom-out 4, design 2, readiness 2).
- Origin lives on the task in `plan.json`, not on `Job` (zoom-out 5,
  readiness 5), with exact prompt lines (comprehension 5).
- The transcript keeps only what is not in a run log; run records are read
  from each run's log and labelled by a fixed table (zoom-out 2, design 6,
  readiness 6, comprehension 6).
- Separate `quit` and `stop` flags; `/quit` joins the worker (design 3 and 7,
  readiness 7).
- New runs build on the session's latest done run (design 5).
- Dropped: `/drop`, `/lanes`, the message queue, mouse scrolling, the
  Ctrl-C double press, `session.json`, the configurable `tools` key
  (zoom-out 6 to 8).
- Added: terms, changes to the base design, failures, safety, testing,
  copass's `from_owner` (structure 1 to 8, comprehension 1 to 8).
