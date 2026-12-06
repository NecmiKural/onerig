# Captured harness output

Real output captured on 2026-11-24 with the commands below, run on a toy
Python repository (`calc.py` with `add`, goal: add `subtract` with a test).
Personal paths are replaced with `/home/user` and `/work`, and the `init`
event's lists of the capturer's plugins, skills and commands are removed.
Every job wrote nothing to stderr and exited with code 0, except the
deliberate authentication failure.

| File | Command |
|------|---------|
| `claude/plan.jsonl` | `claude -p --safe-mode --model sonnet --effort medium --output-format stream-json --verbose --json-schema <PLAN_SCHEMA> --permission-mode dontAsk --no-session-persistence --append-system-prompt <role> --tools Read Glob Grep --disallowedTools AskUserQuestion` (Claude Code 2.1.330, prompt on stdin) |
| `claude/review.jsonl` | the same with `--effort low` and `<VERDICT_SCHEMA>` |
| `claude/chat-answer.jsonl` | the same with `--effort low` and `<TURN_SCHEMA>`, plain question (`tasks: []`) |
| `claude/chat-proposal.jsonl` | the same with `--effort low` and `<TURN_SCHEMA>`, feature request (`tasks` non-empty) |
| `agy/usage.json` | `agy -p /usage --output-format json --print-timeout 60s` (agy 1.5.14, `AGY_CLI_DISABLE_AUTO_UPDATE=true`); zero tokens, no conversation |
| `agy/task.jsonl` | `agy -p <prompt> --dangerously-skip-permissions --sandbox --output-format stream-json --model gemini-4-hydrogen-medium --print-timeout 30m` (agy 1.5.14, same environment); conversation id replaced |
| `pi/task.jsonl` | a real `onerig run --plain` with the M365 lane: `harness = "pi"`, `model = "gpt-5.5-think-deeper"`, `base_url = "http://127.0.0.1:4141/v1"` (m365-copilot-proxy), planner and reviewer on Claude Code, goal "add a `subtract(a, b)` function and a unittest" (pi 1.5.0 on Windows, 2026-12-01); only the pi job's JSON lines: the system `content` is empty and its `sections` keep only `tools` and `cwd`, the user message and the thinking text are placeholders, `/work` for the worktree and `/home/user` for the profile; six tool calls (`ls`, `read` ×3, `edit` ×2), `stopReason: "toolUse"` on each tool turn and `"stop"` on the last, zero usage from the proxy |
| `codex/deepseek-auth-failure.jsonl` | the same, with `DEEPSEEK_API_KEY` set to an invalid test key; exit code 1 |
| `codex/deepseek-task.jsonl` | `codex exec --json --skip-git-repo-check --sandbox workspace-write --model deepseek-flash -` (Codex 0.171.0, `CODEX_HOME` with a DeepSeek provider: `base_url = "https://api.deepseek.com/"`, `wire_api = "responses"`, `env_key = "DEEPSEEK_API_KEY"`, no model catalog) |

Notes for the adapters:

- Claude emits a `rate_limit_event` on a successful call too, with
  `utilization` and `resetsAt` (unix seconds) for the five-hour and
  seven-day windows.
- Claude's final `result` line has `stop_reason: "tool_use"` because the
  structured answer arrives through the `StructuredOutput` tool;
  `subtype: "success"` and `is_error: false` decide.
- Codex reports a missing model catalog as an `item.completed` event of type
  `error` and carries on; it is not a failure of the job.
- Codex retries an HTTP error five times, each reported as a top-level
  `error` event starting with `Reconnecting...`; only `turn.failed` is final.
- `agy`'s usage report gives each quota group's buckets with
  `remaining_fraction` and an ISO `reset_time`; an unused bucket reports
  `1970-01-01T00:00:00Z`, which means no reset time.
- `agy`'s task stream names each line by `event`: `init`, `step_update`,
  `result`. A tool step arrives as `ACTIVE`, then `DONE` with the same
  `step_index`; file tools name their target in `parameters.Path`, the
  terminal tool in `parameters.CommandLine`. Answer text streams as
  `agent_response` deltas, and the final `result.response` repeats it whole.
- `pi`'s stream is flat: `session`, `agent_start`, `turn_start`,
  `message_start`/`message_end` for the system, user, assistant and
  `toolResult` messages, `message_update` deltas, `tool_execution_start`
  and `tool_execution_end`, `turn_end` (with `toolResults`), `agent_end`
  (the whole conversation again, with the tool schemas in `toolsAdded`) and
  `agent_settled`. Every assistant turn opens with its own `message_start`
  (seven in this six-tool capture), so the adapter reports the start once,
  from `agent_start`, which pi sends once per job. `tool_execution_end` carries
  `toolCallId`, `toolName`, `result`, `isError` and `durationMs` but **no
  `args`** — pi 1.5.0 puts the arguments in `tool_execution_start` (and in
  `message_end`'s `toolCall` blocks), so the adapter builds its tool line
  from `tool_execution_start` and ignores `tool_execution_end`.
  `message_update` streams
  thinking, text and tool calls (`toolcall_start`, `toolcall_delta`,
  `toolcall_end`). A tool turn ends with `stopReason: "toolUse"` and
  `rawStopReason: "tool_calls"`, the last turn with `"stop"`/`"stop"`, and
  every `message_end` carries `thinkingLevel` (`"off"`) and zero usage,
  because the lane's `compat` sets `supportsUsageInStreaming` false.

## Through the gateway (the harness check)

Captured on 2026-12-04 with the gateway's harness check (design
`docs/designs/gateway/design_draft.md` section 12), which runs one worker job
the way onerig runs it, through `onerig-gateway`, to a scripted fake
upstream with two members and no real key:

```bash
cargo run -p onerig-gateway --example harness_check -- --harness <claude|opencode> --case <case>
```

Each run had a clean environment (only `PATH`, a fresh `HOME`, and
`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`). Only the harness's stdout is
kept; the worktree is `/work` and Claude's `init` lists of commands, skills,
agents and plugins are emptied.

| File | Case | What happened | onerig |
|------|------|---------------|--------|
| `claude/gateway-group-out.jsonl` | `out`: every member answers 429 with `retry-after: 3600`, so the gateway answers the group-out 429 with `x-should-retry: false` | Claude Code 2.1.336 fails at once (0.5 s), exit 1 | `Quota` |
| `claude/gateway-out-soon.jsonl` | `out-soon`: the same with `retry-after: 20`, so the group-out 429 carries `retry-after` | ten `api_retry` lines, 22 to 37 s apart, then failure after 275 s, exit 1 | `Quota` |
| `claude/gateway-cut.jsonl` | `cut`: a streamed answer ends after its first events; a non-streamed one is answered whole | the gateway ends the stream with `overloaded_error`; Claude Code retries at once without streaming, the gateway sends that to the other member, and the job ends with "ok", exit 0 | `Done` |
| `claude/gateway-first-error.jsonl` | `first-error`: a streamed answer starts with `overloaded_error`; a non-streamed one gets 529 | two streamed retries, then one non-streamed request and seven retries of it with growing waits (`api_retry`), failure after 79 s, exit 1 | `Unknown` |
| `opencode/gateway-group-out.jsonl` | `out` | OpenCode 2.4.1 fails at once (2.6 s), exit 1 | `Quota` |
| `opencode/gateway-out-soon.jsonl` | `out-soon` | ten `retry` events 20 s apart, then failure after 205 s, exit 1 | `Quota` |
| `opencode/gateway-cut.jsonl` | `cut` | OpenCode retries the stream; each cut cools a member for 30 s, so the next retry often meets the group-out 429; ten `retry` events, failure after 116 s, exit 1 | `Quota` |
| `opencode/gateway-first-error.jsonl` | `first-error` (a Chat `data:` error of type `server_error`) | the gateway tries both members and passes the last answer on; ten `retry` events with growing waits, failure after 91 s, exit 1 | `Unknown` |

Notes for the adapters:

- Both harnesses print a line before every wait (`system`/`api_retry` from
  Claude Code, `retry` from OpenCode), so a wait of up to 60 s never trips
  onerig's idle limit.
- OpenCode sends a second request in parallel (most likely its session
  title, which goes to the small model), so its runs show two
  conversations in the gateway's log.
- An overloaded upstream ends as `Unknown` on purpose: the gateway treats
  it as a starred row (the request may be at fault), and onerig retries the
  lane once before it moves on.

## Hermes Agent: hand-written, unverified

**These files are hand-written, not captured.** Hermes Agent is not
installed where slice 1 was built, and the real capture on the owner's
Windows computer (`docs/designs/hermes/capture.md`, branch
`fixtures/hermes`) had not landed yet. They follow the contract in
`docs/designs/hermes/concepts_brief.md` section 2 and upstream's emitter,
`hermes_cli/stream_json.py` at `7aeb4e6` (JSON written with `", "` and
`": "` separators and a `timestamp` on every line, `init` with an empty
`session_id`, the final reply repeated whole in `result.text`). The model
name, session ids, tool outputs and the error text are invented. Tests
built on them pin the adapter to the documented contract only; they verify
nothing about a real Hermes run. Replace the folder with the capture when
it lands.

| File | What it stands for |
|------|--------------------|
| `hermes/pong.jsonl` | `hermes chat --oneshot --query-file - --format stream-json`, "Reply with exactly the word pong.": `init`, two `text` deltas, `result` with `exit_code: 0` |
| `hermes/task.jsonl` | the toy subtract task of `capture.md` run 4: `read_file`, `patch`, `write_file` and `terminal` tool calls, each `tool_use` followed by its `tool_result`, a first-turn text delta that is not part of the final reply, a non-ASCII character in the reply |
| `hermes/error.jsonl` | a provider refusal: `init` with empty `model` and `session_id`, then `result` with `exit_code: 1` and an `error` naming HTTP 429 |

LF line ends. A real Windows capture may have CRLF; the adapter test
`deltas_tool_results_unknown_lines_and_garbage_yield_nothing_and_crlf_still_parses`
covers a line ending in `\r`.
