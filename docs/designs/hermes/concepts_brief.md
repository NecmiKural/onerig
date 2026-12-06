# Hermes Agent as a harness: concepts brief

_2026-12-06. Owner's decisions in section 1; everything else is the
agreed direction for the design draft (`design_draft.md`, not written yet)._

## 1. Decisions already made

- Hermes Agent (NousResearch/hermes-agent, MIT, Python) becomes a native
  harness, `harness = "hermes"`, beside `claude`, `codex`, `agy`, `opencode`
  and `pi`. Not a `command` lane, not ACP.
- Hermes is not installed on the owner's Mac. It is installed on the owner's
  Windows computer; real output is captured there by an agent following
  `capture.md`, and lands as fixtures on the branch `fixtures/hermes`.
- The work is built in a cloud session, slice by slice, with the usual
  rules of `docs/STATUS.md` (tests first, quality gates, no attribution lines,
  nothing run live without the owner's go-ahead).
- `docs/designs/inspirations/hermes-agent.md` stays what it is: notes on the
  Hermes remote and gateway ideas (steps 38 to 41). This brief is only about
  driving Hermes as a worker.

## 2. The Hermes contract we build on

Read from upstream at 7aeb4e6: `hermes_cli/stream_json.py`,
`website/docs/reference/cli-commands.md`,
`website/docs/developer-guide/programmatic-integration.md`. Everything here is
unverified until the Windows capture confirms it.

One scripted run:

```text
hermes chat --oneshot --query-file - --format stream-json
            [-m <model>] [--provider <p>] [--resume <session_id>]
            [--yolo] [--max-turns N] [-t <toolsets>]
```

- The prompt goes on stdin (`--query-file -`), as for Claude Code.
- `--format stream-json` implies quiet mode and needs `-q` or `--query-file`;
  a forbidden combination (no query, `--tui`) exits with code 2.
- stdout carries one JSON object per line, each with a `timestamp`:

| `type` | Fields | Meaning |
|---|---|---|
| `system` (`subtype: "init"`) | `model`, `session_id` | first line |
| `text` | `text` | a delta; deltas join byte for byte into the answer |
| `tool_use` | `name`, `tool_call_id`?, `input`? | a tool call starts |
| `tool_result` | `name`, `tool_call_id`?, `output` (cut at 5000 chars + `...`), `duration_ms`, `is_error` | a tool call ends |
| `result` | `session_id`, `exit_code`, `text`, `tokens{input,output,total,cache_read,cache_write}`, `duration_ms`, `error`?, `replay_gap`? | last line |

- stderr carries diagnostics and a `session_id: <id>` line.
- `hermes usage --json` prints rate-limit windows; `hermes --version` the
  version.
- Providers include `openrouter`, `nous`, `anthropic`, `openai-codex`,
  `deepseek` and more; `--provider` picks one, `-m` the model.

## 3. Mapping onto the `Adapter` trait

`crates/onerig-core/src/adapter/mod.rs`. A new `adapter/hermes.rs`, shaped
like `claude.rs` (the closest stream-json adapter).

| Trait item | Hermes |
|---|---|
| `spawn(&Job)` | the command above; `-m` from the lane's model; `--resume` from the job's session; the role prompt prepended with `prepend_role`; the schema instruction with `append_schema_instruction` (Hermes has no `--json-schema`) |
| `parse(&str)` | `json_lines`; `system/init` gives `Started` and `Session`; `text` gives `Text` (deltas, joined by the runner as they are for other harnesses); `tool_use` gives `Tool`; `result` gives `Usage` from `tokens` and `Session` again |
| `outcome(&Job, &Output)` | `result.error` or a non-zero `exit_code`, else the process exit, through `classify_error_text(QUOTA_SIGNS, AUTH_SIGNS, …)`; success through `structured_or_done` on the joined text (or `result.text` when no deltas came) |
| `probe_spawns` / `probe_result` | `hermes --version`; a version that does not parse is "not installed" |
| `quota_spawn` / `quota_result` | `hermes usage --json`, if the capture shows windows we can read; otherwise none in slice 1 |
| `reports_cost` | false (tokens only) |
| `interactive` | `hermes` without arguments for `/raw`, if the capture shows it starts the TUI |
| `idle_timeout` | default |

The quota and auth texts (`QUOTA_SIGNS`, `AUTH_SIGNS` for Hermes) come from
the captured bad-model and failure runs, not from guesses.

## 4. Where a new harness must reach

From a map of `d186cf5`. "Silent" places compile without Hermes and behave
wrong, so the draft names each one and the tests pin each one.

Silent first:

- `config.rs` `needs_model()` (151–160), the field-allow table (826–860),
  `base_url_of` (765–775), `out_lane` serialisation (1560–1590).
- `chat/mod.rs` `detect_installed_harnesses` (133–144), a hard-coded list.
- `chat/remote_model.rs` editability (20–30) is a negative list, so Hermes
  would be editable from the phone by default.
- `harness_update.rs` `install_method` (90–127): Hermes is a Python install
  (pip, uv or its own installer), so it falls to `Unknown` and gets no
  update line; `update_command`, `latest_spawn`, `fallback_package` next to it.
- `gateway.rs` `sends_token` (about 255–262).

Exhaustive matches (the compiler finds them):

- `config.rs`: the enum (120–132), `name()` (138–147, also the default `bin`),
  `harness_kind()` parsing and its error text (804–812), `check_gateway_lane`
  (941–1008), `check_session_harness` (1222–1240, and its message), the
  pi-only-in-worker check (1315–1335), `account_home` (1606), the `EXAMPLE`
  text (278–296).
- `lanes.rs`: `adapter_for` (154–162), `login_command` (178–190),
  `vendor_terms_warning` (217–235).
- `adapter/mod.rs`: the module list, `account_variable` (179–190),
  `account_removals` (193–203).
- `raw.rs`: `interactive_spawn` (557–570), `copass_agent` (436–446) and its
  test.
- `catalog.rs`: `HarnessChoice`, `ALL_HARNESSES` and `HARNESS_META`
  (fixed-size arrays), `harness_choice_of`, `ProviderId`, `default_models`,
  `provider_of`, `harness_tuple`, `lane_from_spec`, `keep_gateway`,
  `keep_account` and `takes_account`.
- `chat/picker.rs`: the config-file-only lanes (283–292), `lane_summary`
  (1267–1297); `chat/remote_model.rs` `remote_harnesses` (55–62).

Not checked yet: `runner.rs`, `run.rs`, `session.rs`, `guard.rs` (the PATH
guard and deny rules are Claude- and OpenCode-specific, STATUS 17a),
`project_config.rs`, `chat/style.rs`.

Docs: README (harness list, lane examples, install lines), STATUS, and
`crates/onerig-core/tests/fixtures/README.md` with a `hermes/` folder.

## 5. Open questions for the draft

1. Roles: worker only first, like `pi`, or every role? A planner needs
   reliable JSON; Hermes has no schema flag, so worker-only first is the
   smaller start.
2. Permissions: `--yolo` in the worktree, or does Hermes have a narrower
   approval mode? What happens without `--yolo` in a scripted run (does it
   block, refuse, or ask on stdin)? The capture answers this. How does it sit
   with the guard of step 17a?
3. `base_url` and our gateway: Hermes speaks to many providers itself; does a
   lane ever need `base_url`, or is that a later slice?
4. Accounts: is a separate `HERMES_HOME` (or an equivalent) the way to keep
   accounts apart, as `CODEX_HOME` is for Codex?
5. `/model`: a static list of providers and models, or a live listing if
   Hermes has a non-interactive one?
6. Hand-over: the name Hermes uses in `copass` and in hand-over text.
7. `doctor` and updates: how to tell a pip, uv or installer install from the
   binary's path, and what the update command is for each.
8. Windows: is the executable `hermes.exe`, a `.cmd` shim or a Python
   launcher? Does spawning it from Rust need the extension?
9. Text deltas: the runner shows text as it comes; check that many small
   deltas do not make one line per delta in the panel or the transcript.

## 6. Slices (to refine in the draft)

1. Config, adapter and tests on fixtures: `harness = "hermes"` parses and
   validates (worker only, if question 1 says so), the adapter spawns, parses
   and classifies, every silent place above handled or refused on purpose.
2. Chat and remote: picker, `/model`, installed-harness detection.
3. `doctor`: probe, version, install method and update line.
4. The owner's live run on Windows.
