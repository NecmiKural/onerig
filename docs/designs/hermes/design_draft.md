# Hermes Agent as a harness: design draft

_Draft 2, 2026-12-06. Builds on `concepts_brief.md` (the owner's decisions
and the contract). Covers slice 1 in full and names what later slices own.
Draft 1 had one independent review; section 10 lists its findings and what
was done with each. The capture landed the same day (branch
`fixtures/hermes`); section 3.10 and section 8 record what it showed._

Legend: **to confirm from the capture** marks a choice that rests on
upstream source or documentation only and must be checked against the real
output recorded on the owner's Windows computer (`capture.md`, branch
`fixtures/hermes`). Section 8 says which of these the capture answered;
the adapter tests now run on its output.

## 1. Sources

- The brief's contract (section 2), read from upstream at `7aeb4e6`.
- Re-read for this draft, at the same commit: `hermes_cli/stream_json.py`
  (the emitter itself), `website/docs/reference/cli-commands.md` (global
  options, `hermes chat`, `--format stream-json`, `hermes usage`,
  `hermes auth`, `hermes pause`, the gateway) and `tools/toolsets.py`
  (toolset names). Read only; Hermes was not installed or run.
- The owner's Windows install may be older or newer than `7aeb4e6`; every
  flag below is to confirm from the capture's `help-chat.txt`.

What the upstream source adds to the brief:

- `system/init` is written when the emitter is built, **before**
  credentials and agent start-up, so its `session_id` (and `model`) may be
  empty. A failed start still yields `init` then `result`.
- `result.text` is the whole final reply, also when `replay_gap` is set
  (the `text` deltas stopped early then).
- `result.exit_code` is `0` for a completed turn, `1` for failed, partial,
  out of iterations or never started (credentials, agent init), `130` for
  interrupted; the process exit code matches it.
- `error` is present only when the turn failed. `tokens` is always
  present, every count defaulting to `0`. stderr always ends with
  `session_id: <id>` after a `result`.
- Lines are written with `ensure_ascii=False` through Python's text-mode
  stdout, which only catches `BrokenPipeError` and `OSError`. On Windows,
  Python reads and writes pipes in the ANSI code page, so a character
  outside it can garble the prompt or stop the stream with a
  `UnicodeEncodeError` (section 4.1 sets `PYTHONUTF8=1`).
- **Interactive CLI, TUI and Desktop turns are "gateway turns"**
  (`hermes pause`), and the emitter speaks of "the id the gateway assigned"
  and of re-attaching to "the gateway's stream". A one-shot chat may
  therefore run its turn in Hermes's shared, long-lived gateway process,
  outside the process tree onerig starts (section 3.10). The capture
  confirmed that it does.

## 2. Slice 1 in one paragraph

`harness = "hermes"` is a worker-only lane with a required `model` and an
optional `bin`, and nothing else. Its adapter runs
`hermes chat --oneshot --query-file - --format stream-json --ignore-rules
--source tool -t terminal,file -m <model> [--resume <id>]` in the worktree
with the prompt on stdin and `PYTHONUTF8=1`, turns `init`, `tool_use` and
`result` into events, ignores the `text` deltas, and judges the job by the
last `result` line. Every place a harness reaches either handles Hermes or
refuses it on purpose; every silent place and every refusal has a test.
Chat picker, `/model`, `doctor` updates, quota, accounts, gateway lanes and
`/raw` stay out until later slices. Slice 1 runs nothing live. The capture
answered section 3.10 with no: killing the CLI does not stop the turn, so
the live run (slice 4) is blocked upstream.

## 3. Answers to the open questions (brief section 5), and one more

1. **Roles: worker only.** Hermes has no schema flag, so a planner or
   reviewer would rely on prompt-only JSON. A `hermes` lane in
   `roles.planner` or `roles.reviewer` is refused with the pi wording:
   "lane X is a hermes lane; hermes lanes may only be in roles.worker". The
   adapter still prepends the role prompt and appends the schema
   instruction, so a job that reaches it by mistake fails cleanly through
   `structured_or_done` instead of returning prose as a plan.
2. **Permissions: no `--yolo`; the toolsets cut to `terminal,file`.**
   Hermes asks before "dangerous" commands; `--yolo` skips that. onerig's
   own command guard (step 17a: `sudo`, `git push`, `git reset --hard`,
   `git clean -f`, `rm` outside the worktree) is a set of PATH scripts that
   `guard::install` writes **only on Unix** (`guard.rs`: on other systems
   it returns `Unsupported`, and workers run without it). The owner's
   Hermes is on Windows, and the turn may not even run in the process that
   carries onerig's `PATH` (section 3.10). So in slice 1 Hermes's own
   approval stays on: the worker gets no `--yolo`. With stdin closed after
   the prompt, a dangerous command is expected to be refused (`EOF` on the
   approval question) or, at worst, to stall until onerig's idle limit
   kills the job; both are safe failures. Which one happens is to confirm
   from the capture's `no-yolo` run. Turning `--yolo` on later is the
   owner's decision, and only together with a command guard that works
   where Hermes runs its tools.
   `-t terminal,file` (upstream names: `terminal` = `terminal`,
   `process_manage`; `file` = `read_file`, `write_file`, `patch`,
   `search_files`) leaves out the toolsets a worker must not have: `memory`
   (writes the owner's persistent memory), `delegation` (subagents),
   `clarify` (asks the user), `cronjob`, `web`, `browser`, `skills`,
   `kanban` and messaging. `--ignore-rules` keeps the owner's `SOUL.md`,
   persistent memory and preloaded skills out of the prompt, as pi's
   `--no-context-files --no-skills` do; it also skips the worktree's
   `AGENTS.md`, which pi skips too. `--source tool` is upstream's tag for
   third-party integrations, so these sessions stay out of the owner's
   session lists. `--max-turns` is not passed: onerig's `job_timeout`
   bounds the job. What still comes from the owner's `config.yaml` (MCP
   servers, plugins, shell hooks, the terminal backend, background review)
   is listed in section 8; `--safe-mode` would turn it off but also drops
   the owner's provider configuration, so it waits for the capture's
   `safe` run. All flag names are to confirm from the capture.
3. **`base_url`: refused in slice 1.** `base_url` is not in a Hermes lane's
   field-allow list, so `lanes.X.base_url` gets "does not apply to a hermes
   lane". Hermes reaches its providers itself; a gateway lane would need
   `--provider custom --base-url` and a key on the command line, which is a
   later slice. `gateway.rs` `sends_token` is a positive list, stays false
   for Hermes, and a test pins it.
4. **Accounts: refused in slice 1.** Upstream honours `HERMES_HOME` (and
   `-p <profile>`), which is the right variable for a later account slice.
   A fresh home has no provider set up; `hermes auth add <provider>
   --api-key` is scriptable but needs a key onerig must never handle, and
   OAuth sign-ins are interactive. So `account` is not in the field-allow
   list, `account_variable` is `None`, `account_removals` is empty, and
   `onerig login` refuses a Hermes lane like a pi lane. Jobs use the
   owner's default Hermes home.
5. **`/model`: neither in slice 1.** Hermes is not a `HarnessChoice`; the
   chat picker shows a Hermes lane as "edit it in the configuration file"
   (as for pi and command lanes), the phone cannot edit it, and
   `models.toml` may not define one. Slice 2 decides between a static list
   and a live listing; `cli-commands.md` has no non-interactive model
   listing at `7aeb4e6` (to confirm from the capture's `help-model.txt`).
6. **Hand-over: none in slice 1.** copass has no Hermes agent, so
   `copass_agent` is `None` and `/raw` on a Hermes lane says the lane has
   no interactive screen. The adapter's `interactive` is the trait default
   (`None`). The name for later is `hermes`, matching the harness name.
7. **`doctor` and updates: probe only.** `doctor` probes with
   `hermes --version` and, like every non-command lane, sends the probed
   program to the update check (`doctor.rs`). There,
   `harness_update::install_method` returns `Unknown { package: None }` for
   `hermes` before any path rule runs, so a pip install inside a Homebrew
   Python (a path with `/Cellar/python@…/`) is not misread as a Homebrew
   formula; with no package to ask, the line says the check could not run,
   and no update command is shown. Telling pip, uv, pipx and Hermes's own
   installer apart (upstream has `hermes update`) is slice 3.
8. **Windows: no extension in `bin`.** The default `bin` is `hermes`.
   `process::which` already searches `PATHEXT` on Windows, so an
   `hermes.exe` launcher (what pip and uv write for a console script) or a
   `.cmd` shim is found. No argument contains a quote, so even a `.cmd`
   shim passes `cmd.exe`'s quoting; `terminal,file` is quoted by Rust's
   batch-file rules. `PYTHONUTF8=1` covers the code page (section 1). To
   confirm from the capture's section 1.
9. **Text deltas: not turned into events.** The runner logs every `Text`
   event as its own log line and joins a job's text events with `\n`
   (`run.rs`), so one event per delta would print one line per token and
   corrupt the joined answer. The `text` lines yield nothing; the `result`
   line yields one `Text` with the whole reply. (`agy`, the other
   delta-streaming harness, yields no `Text` at all and relies on the
   outcome's text, which `after_worker` falls back to; Hermes's one event
   also fills the answer tail kept when the owner stops a job.) A failed
   `result` with partial text counts as output, so `session_was_lost` does
   not retry it cold: right, since Hermes knew the session. Tool lines
   still stream live.
10. **Added by the review: where the turn runs.** If a one-shot chat hands
    its turn to the shared gateway (section 1), then onerig's kill of the
    process tree on a timeout or a stop would end the client but not the
    turn, which could keep editing the worktree after onerig moved on; the
    variables onerig sets (`PATH` with the guard, `PYTHONUTF8`) would not
    reach the tools; and `hermes pause` would hold the job until the idle
    limit. Slice 1 could not answer this, so it refuses to run Hermes at
    all: `lanes.rs` `adapter_for` turns a Hermes lane down with a message
    that names the gateway and this section, and every way onerig starts a
    job goes through it (a review finding on the slice 1 pull request: a
    gate on paper alone left the adapter runnable). The live run (slice 4)
    was to wait until the capture showed that killing the CLI in the middle
    of a tool call stops that tool, and that a variable set on the CLI
    reaches the terminal tool (section 8).

    **The capture answered both with no (section 3b, 2026-12-06).**

    - **Killing the CLI does not stop the turn.** The terminal tool's
      commands run under the Hermes gateway process (the PID that
      `hermes gateway status` reported before and after the runs), not
      under the CLI. After the CLI's process tree was killed 20 s into a
      tool call, `ticks.txt` grew from 30 to 74 to 114 bytes at 10-second
      intervals, with no CLI process alive. When the ticker was stopped by
      hand, the gateway started the same command again within 3 s, and the
      turn went on to write two more files in the toy repository
      (`kill.sizes.txt`).
    - **A variable set on the CLI does not reach the terminal tool**
      (`env.jsonl`), so neither would onerig's `PATH` or `PYTHONUTF8`.
    - **Upstream does this by design** (hermes-agent `a15aacf`):
      `hermes_cli/gateway_chat.py` `run_gateway_chat` always calls
      `connect_gateway()`, which (`hermes_cli/gateway_client.py`) starts a
      gateway with `ensure_gateway_runtime(home, idle_exit=True)` when none
      is running and has "no local fallback". On `KeyboardInterrupt` the
      one-shot prints "Detached; accepted work continues at the gateway".
      Only the gateway RPC `session.interrupt` stops a turn, and no CLI
      command exposes it; `hermes pause` only blocks new turns. The legacy
      `hermes-agent --query` runner (`agent/legacy_cli.py`) runs
      in-process, but has no stream-json and no resume.

    So the `adapter_for` refusal stays, now worded as "a one-shot Hermes
    turn runs in the Hermes gateway, which onerig cannot stop", and the
    live run (slice 4) is blocked upstream. The ways forward are an
    upstream feature (interrupt-on-disconnect for one-shot turns, or a
    `hermes sessions interrupt <id>` command onerig could call when it
    stops a job) or onerig speaking the gateway's websocket protocol
    itself. Both are later decisions for the owner.

## 4. The adapter, `adapter/hermes.rs`

`Hermes::new(lane: &Lane)` keeps `bin` and `model`. No data home is needed
in slice 1 (no account, no generated files).

### 4.1 `spawn(&Job)`

```text
<bin> chat --oneshot --query-file - --format stream-json
      --ignore-rules --source tool -t terminal,file -m <model> [--resume <id>]
```

- stdin: `prepend_role(job.role, &job.prompt)`, then
  `append_schema_instruction` when `job.schema` is set. A worker job's
  stdin is its prompt unchanged.
- Environment: `PYTHONUTF8=1` set; `HERMES_KANBAN_*` removed (an inherited
  `HERMES_KANBAN_TASK` would add the kanban toolset and turn a provider
  failure into exit code 75). The probe uses the same environment. No
  files.
- The same call for every role (pi does the same); only workers reach it.
- `job.persist` changes nothing: Hermes records every session in its own
  store; there is no flag to skip that (to confirm from the capture).
- No `--in <dir>`: a resumed job runs in the same worktree the session was
  recorded in, so Hermes's restore of the recorded folder lands in the same
  place, and one flag fewer can fail on an older Hermes.

### 4.2 `parse(line)`

| Line | Events |
|---|---|
| `system`/`init` | `Started { model }` (the line's model, or the lane's when empty); `Session { id }` when `session_id` is not empty |
| `text` | none (section 3, question 9) |
| `tool_use` | `Tool { name, detail }`, detail from `input.command`, `input.pattern`, `input.path`, in that order (a `search_files` call has a pattern and a folder; the pattern says more), else empty |
| `tool_result` | none (the start line already printed the tool) |
| `result` | `Text { text }` when `text` is not empty; `Session { id }` when `session_id` is not empty; `Usage` from `tokens` (`input` less `cache_read` and `cache_write`, `output`, `cache_read`, `cache_write`; `cost_micros: None`) when `tokens` is an object |
| anything else, or not JSON | none |

The process driver strips a trailing `\r` before the adapter sees a line;
a test still pins that a CRLF line parses, as a second guard.

`tokens.input` is the whole prompt, cache reads and cache writes
included (section 8, item 6), so `Usage.input` is `tokens.input` minus
`tokens.cache_read` and `tokens.cache_write`, never below zero, as codex's
adapter does for its cache reads. Taken as given, `cost_micros` would
price the cached tokens twice, once at the input rate. Slice 1 first
added the four counts as given; the capture showed that was wrong.

### 4.3 `outcome(&Job, &Output)`

1. Take the last `result` line. None: a failure whose message is the exit
   code and stderr tail (`exit_message`), classified by the signs below.
   Exit code `2` with no stream is argparse refusing a flag, which the
   `--version` probe cannot see; its message says an older Hermes may
   lack one of the flags onerig passes, and names them.
2. `result.error` non-empty: a failure with that message, classified by
   the signs.
3. `result.exit_code` not `0` (a missing `exit_code` falls back to the
   process's): an `Unknown` failure, "Hermes stopped (exit code N)" plus
   the stderr tail. The tail is shown, never classified: it ends with the
   `session_id:` line and may hold a traceback.
4. Otherwise success: the answer is `result.text`, or the `text` deltas
   joined byte for byte when `result.text` is empty, through
   `structured_or_done("Hermes", job, text)`.

Failure signs (lower-case substrings), provisional until the capture's
`bad-model`, `no-home` and failure runs give the real texts:

- quota: `http 429`, `rate limit`, `rate_limit`, `quota`,
  `insufficient credits`
- auth: `http 401`, `unauthorized`, `invalid api key`, `no credential`

No bare status numbers: a traceback's `line 401` must not read as a
sign-in failure. What a wrong match costs:

- A quota failure carries no reset time and Hermes has no quota report in
  slice 1, so the lane rests **for the rest of the run**, and every Hermes
  lane with it, since they share the `hermes:default` quota pool.
- An auth failure **pauses the whole run**, not just the lane.

So the lists stay short on purpose and are replaced, not extended, once
the capture is in.

The capture gave two failure texts, and both are rightly `Unknown`: a
wrong model is the provider's HTTP 400 in `result.error` (`bad-model`),
and a broken home is a Python traceback on stderr with no stream
(`no-home`). It had no quota or sign-in failure, so the lists above stay
as they are, and the hand-written `error.jsonl` (HTTP 429) still pins
the quota path.

### 4.4 Probe, quota and the rest

- `probe_spawns`: one spawn, `<bin> --version`. `probe_result`: exit code
  `0` and a first non-empty line with at least one ASCII digit gives
  `Probe { version: <that line> }`; anything else is
  `ProbeError::Unsupported`. No sign-in check: upstream's
  `hermes auth status` needs a provider name and its output is not in the
  capture plan. A missing credential shows up as the job's `result.error`.
- `quota_spawn` / `quota_result`: `None`. Upstream's `hermes usage --json`
  has `windows[].used_percent` and ISO `resets_at`, but only for
  `openai-codex`, `anthropic` and `openrouter`; slice 3 reads it once the
  capture's `usage.json` shows the owner's provider.
- `reports_cost`: false. `idle_timeout`: the default. `interactive`: the
  trait default, `None`.

## 5. Configuration

- `HarnessKind::Hermes`, named `hermes`; `harness = "hermes"` parses; the
  unknown-harness message lists it: "use claude, agy, codex, opencode, pi,
  hermes or command".
- `needs_model()` is true: a lane without `model` is refused (the chat
  summary would otherwise show `fake` as its model).
- Field-allow table: `bin` and `model` only (plus `price`, which every
  lane takes). `provider`, `base_url`, `account`, `effort`, `ultracode`,
  `mode`, `quota_group`, `accept_vendor_terms_risk`, `script`, `command`,
  `probe`, `quota_signs`, `auth_signs` and `idle_timeout` are refused with
  "does not apply to a hermes lane".
- Roles: worker only (question 1).
- `models.toml` (`check_session_harness`): refused, with the pi wording.
- `to_toml` (`out_lane`): `harness`, `model`, `bin` when not the default,
  `price`; nothing else can be set, so nothing else is written. A test
  round-trips a Hermes lane.
- A project's `.onerig/config.toml` may hold a Hermes lane like any other;
  the owner approves it at a terminal (step 19), and its summary line
  names the harness generically.
- No vendor-terms warning in slice 1: Hermes is MIT-licensed and drives
  the provider the owner configured in it. If that provider is a
  subscription sign-in (`anthropic` or `openai-codex` OAuth), driving it
  from another program may touch the vendor's terms the way `agy` and pi
  do; whether onerig should warn, as it does for those, is the **owner's
  decision** (open).

## 6. Every place a harness reaches

"Silent" means it compiles without Hermes and would behave wrong.
"Refused" means on purpose, with a message or a `None`. Every silent place
and every refusal has a test; places that are generic over `name()` need
none.

| Place | Kind | Slice 1 | Test |
|---|---|---|---|
| `config.rs` enum, `name()`, `harness_kind()` and its message | exhaustive / string | handled | parse; unknown-harness message |
| `config.rs` `needs_model()` | silent (`matches!`) | model required | lane without model refused |
| `config.rs` field-allow table | silent (lists) | `bin`, `model` | every other field refused |
| `config.rs` `base_url_of` | silent (`_ => None`) | unreachable: `base_url` refused first | the field test |
| `config.rs` `out_lane` | silent (negative rule for `model`) | `model` written, nothing else | round trip |
| `config.rs` `check_gateway_lane` | silent (`_ => Ok`) | no rule: `base_url` refused first | the field test |
| `config.rs` `check_session_harness` | exhaustive | refused | `models.toml` with a Hermes lane |
| `config.rs` worker-only check (`auto_role_lanes`) | silent (`==` on pi) | refused in planner and reviewer | both roles |
| `config.rs` `account_home`, `EXAMPLE` | generic | `EXAMPLE` unchanged | none needed |
| `lanes.rs` `adapter_for` | exhaustive | refused until the capture (section 3.10) | a Hermes lane in a role stops the run with a message naming the gateway and section 3.10 |
| `lanes.rs` `login_command` | exhaustive | refused | message says no login command |
| `lanes.rs` `vendor_terms_warning` | silent (`_ => {}`) | no warning (section 5) | a Hermes-only config warns nothing |
| `adapter/mod.rs` module list, `account_variable`, `account_removals` | exhaustive | `None`, empty | both, and `add_account_env` adds nothing |
| `raw.rs` `interactive_spawn` | exhaustive | `None` (adapter default) | `/raw` refused |
| `raw.rs` `copass_agent` | exhaustive | `None` | the table test |
| `catalog.rs` `harness_choice_of`, `provider_of`, `keep_account` | exhaustive | `None`, `None`, false | each |
| `catalog.rs` `HarnessChoice`, `ALL_HARNESSES`, `HARNESS_META`, `available_harnesses` | catalog | unchanged (slice 2) | `from_token("hermes")` is `None`; an installed Hermes adds no choice |
| `chat/mod.rs` `detect_installed_harnesses` | silent (hard-coded list) | derived from `ALL_HARNESSES`, so slice 2 cannot forget it | the list is the catalog's four |
| `chat/mod.rs` `fetch_models`, `chat/state.rs` `set_harness_models`, `chat/tabs.rs` `harness_fetched` | silent (`_` arms) | harmless: no model fetch for Hermes | none needed |
| `chat/picker.rs` config-file-only lanes | silent (`matches!`) | Hermes joins pi and command | Enter on a Hermes lane shows the notice |
| `chat/picker.rs` `lane_summary` | exhaustive | `hermes · <model>` | summary text |
| `chat/remote_model.rs` editability | silent (negative list) | a positive rule: only a lane with a `HarnessChoice` is phone-editable | Hermes lane not editable |
| `chat/remote_model.rs` `remote_harnesses` | catalog | unchanged | none needed |
| `doctor.rs` update check (`!= Command`) | silent | Hermes goes in; `install_method` answers `Unknown` | the `install_method` test |
| `harness_update.rs` `install_method` | silent (path rules) | `Unknown { package: None }` for `hermes`, before the path rules | Cellar, uv, installer and npm-looking paths |
| `harness_update.rs` `fallback_package`, `update_command`, `latest_spawn` | silent | none (follows from `Unknown`) | `update_command` and `latest_spawn` are `None` |
| `gateway.rs` `sends_token` | silent (positive list) | false | Hermes in the "not ours" list |
| `quota.rs` pool key, `project_config.rs`, `chat/style.rs`, `doctor.rs` columns | generic | `hermes` fits the six-column fields | none needed |
| `runner.rs`, `run.rs`, `session.rs`, `harness.rs` | generic | the delta rule (question 9) keeps `run.rs`'s text join correct | adapter tests |
| `guard.rs` | generic, Unix only | applies to Hermes's shell commands only if they run under onerig's `PATH` (section 3.10) | live run (slice 4) |
| README harness list and lane examples | docs | Hermes added, marked unverified | none |

## 7. Fixtures

If `fixtures/hermes` exists when slice 1 is built, its
`crates/onerig-core/tests/fixtures/hermes/` is brought in and the adapter
tests run against it. If not, slice 1 writes small fixtures by hand from
the contract and the emitter source:

- `hermes/pong.jsonl`: `init` with an empty `session_id`, two `text`
  deltas, `result` with `exit_code: 0` and `text: "pong"`.
- `hermes/task.jsonl`: `init`, `tool_use`/`tool_result` pairs for
  `read_file`, `patch`, `write_file` and `terminal`, text deltas, `result`.
- `hermes/error.jsonl`: `init`, `result` with `exit_code: 1` and an
  `error` naming HTTP 429.

They are marked "hand-written, unverified" in
`tests/fixtures/README.md` and in `docs/STATUS.md`, and the tests built on
them say so in a comment. When the capture lands, the hand-written files
are replaced, the tests rerun, and the signs in section 4.3 rewritten from
the real failure texts.

The capture has landed: `pong.jsonl` and `task.jsonl` are the real output,
and the folder holds every capture file (its `README.md` lists them, CRLF
kept). The adapter tests also run on `bad-model`, `no-yolo`, `no-home`,
`no-query`, `kill`, `slice1`, `utf8-off`, `utf8-on` and `safe`.
`error.jsonl` stays hand-written, since no capture stands for an HTTP 429.

## 8. To confirm from the capture (checklist)

From `capture.md` as it stood:

1. Every flag in section 4.1 exists in the installed version
   (`help-chat.txt`): `--oneshot`, `--query-file -`, `--format
   stream-json`, `--ignore-rules`, `--source`, `-t`, `-m`, `--resume`.
2. The line types and fields of section 4.2, and the empty `session_id`
   on `init`.
3. CRLF or LF, and whether non-ASCII text arrives as UTF-8.
4. What the `no-yolo` run does (question 2).
5. The real failure texts for the signs (section 4.3), from `bad-model`,
   `no-home` and any provider error.
6. Whether `tokens.input` includes cache reads. **Yes**: `utf8-off` and
   `utf8-on`, the same prompt, both report input 13 852, with 384 and
   13 824 cache reads, and `tokens.total` is input plus output. Upstream
   says why (hermes-agent `a15aacf`): `gateway/run_turn_runner.py` sends
   `session_prompt_tokens` as `input_tokens`, and
   `agent/usage_pricing.py` defines the prompt as input plus cache reads
   plus cache writes. The capture has no cache writes (0 throughout), so
   that half rests on the source. The adapter moves both out of `input`
   (section 4.2).
7. The executable's form on Windows (question 8).
8. `hermes --version`'s first line has a digit.
9. `usage.json` and `help-model.txt`, for slices 2 and 3.

Added by this draft to `capture.md` (section 3b there):

10. Where the turn runs: is a gateway running before and after the runs,
    and does killing the CLI in the middle of a tool call stop that tool?
    **In the gateway, and no.** The same gateway process (PID 2976) ran
    before and after the 3b runs (`gateway-before.txt`,
    `gateway-after.txt`). Killing the CLI's process tree left the tool
    running under the gateway, and the gateway started it again when it
    was stopped by hand (`kill.jsonl`, `kill.sizes.txt`; section 3.10).
    A killed run's stdout stops after a `tool_use` line, with no
    `tool_result` and no `result`; the session id is only on stderr. The
    adapter reports it as "Hermes ended without a result", with no
    session, and a test pins that.
11. Does a variable set on the CLI reach the terminal tool? **No**:
    `ONERIG_PROBE=reached` was set on the CLI, and two `terminal` calls
    found it unset (`env.jsonl`).
12. The terminal backend (`terminal.backend`): a non-local one would run
    commands outside the worktree. **`local`** (`terminal-backend.txt`).
13. A non-ASCII reply with and without `PYTHONUTF8=1`. **Intact both
    ways**: `utf8-off` and `utf8-on` carry the same raw UTF-8 bytes for
    "héron ✓ 鷺", with no `\u` escapes, also without `PYTHONIOENCODING`.
    The adapter still sets `PYTHONUTF8=1`; it changed nothing here.
14. The exact slice 1 command line (`--ignore-rules --source tool
    -t terminal,file`), and whether an MCP server or plugin starts.
    **It works and starts neither**: `slice1.jsonl` makes one `read_file`
    call and replies `heron`, and `slice1.err` holds only the session
    lines.
15. A `--safe-mode` run, to weigh it against the owner's provider set-up.
    **It works with `-m` alone** (no `--provider`), its `init` line names
    the model, and the prompt took 5 798 input tokens instead of about
    13 850 (`safe.jsonl`). Whether to pass it waits until a live run is
    possible at all.

## 9. Later slices

2. Chat and remote: `HarnessChoice::Hermes`, picker and `/model`, installed
   detection (then automatic, section 6), `models.toml`.
3. `doctor`: install method and update line, `hermes usage --json` quota,
   maybe a sign-in check.
4. The owner's live run on Windows. **Blocked upstream**: section 8
   items 10 and 11 were answered with no (section 3.10), so the
   `adapter_for` refusal stays until Hermes offers a way to stop a
   one-shot turn or onerig speaks the gateway's protocol, both the
   owner's decisions. Workers would run without the PATH guard there.

Later still, each its own decision: `--yolo` with a guard that works on
Windows, accounts through `HERMES_HOME`, gateway lanes through
`--provider custom`, planner and reviewer roles, a vendor-terms warning.

## 10. Review of draft 1 and what changed

One independent reviewer read draft 1 against the code and the upstream
files. Findings, by its severity:

| # | Finding | Done |
|---|---|---|
| 1 | Blocker: there is no PATH guard on Windows (`guard.rs`), yet `--yolo` leaned on it | `--yolo` dropped; Hermes's own approval stays on (3.2) |
| 2 | Blocker: the turn may run in Hermes's shared gateway, outside onerig's process tree | new 3.10; capture checks 10 and 11; live run gated on them |
| 3 | Failure signs: bare `429`/`401` match tracebacks in stderr; the cost of a wrong match was understated | signs classify `result.error` only (stderr only with no `result`), no bare numbers, costs stated (4.3) |
| 4 | Windows code page can garble the prompt or crash the stream | `PYTHONUTF8=1` (4.1); capture check 13 |
| 5 | Owner set-up less isolated than pi's (MCP, plugins, hooks, terminal backend) | `--source tool` added; capture checks 12, 14, 15; `--safe-mode` weighed after the capture |
| 6 | Question 9 misdescribed `agy`; `had_output` effect not noted | corrected (3.9) |
| 7 | Silent places mislabelled or missing; `HERMES_KANBAN_TASK` | table relabelled, `doctor.rs` and the `_` arms added, README row; `HERMES_KANBAN_*` removed from the environment |
| 8 | An older Hermes fails every job while the probe passes | exit 2 with no stream gets a message naming the flags (4.3) |
| 9 | The driver already strips `\r` | reason corrected (4.2) |
| 10 | `hermes auth add --api-key` is scriptable | noted; accounts stay refused (3.4) |
| 11 | Pass `--in <cwd>` on resume | not taken: same worktree, one flag fewer (4.1) |
| 12 | Subscription providers and the vendor-terms precedent | left to the owner (5) |
| 13 | "Every place has a test" overstated; `search_files` target | wording fixed (2, 6); detail order now command, pattern, path (4.2) |
| 14 | From the capture, not the reviewer (section 3b, 2026-12-06): finding 2 holds. Killing the CLI does not stop the turn, which runs in the gateway by upstream design, and a variable set on the CLI does not reach the terminal tool | refusal kept and reworded; slice 4 blocked upstream; the other 3b checks passed: backend `local`, UTF-8 intact, slice 1 command line clean, `--safe-mode` works with `-m` (3.10; section 8, items 10 to 15) |

The reviewer also found that `docs/STATUS.md` (step 10) says Windows has
`.cmd` guard scripts, which the code does not have; that is outside this
slice and left for the owner.
