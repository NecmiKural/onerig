# Freehand as a worker

Design draft, 2026-12-14. Step 59. Freehand is Microsoft's harness
(`github.com/microsoft/FreeHand`): one `bash` tool, a 202-word description of
the runtime, and a context the model edits itself. The inspiration note is
`docs/designs/inspirations/freehand.md`; this is the adapter.

## 1. The wire

Read from the installed **0.1.5** and checked against a real run
(`crates/onerig-core/tests/fixtures/freehand/note.jsonl`, captured in WSL2
against a local Ollama — see that folder's README for the command and for what
is still uncaptured):

| Line | Carries |
|------|---------|
| `session` | `schema` (1), `id`, `path`, `version`, `resumed` |
| `model_call` | `turn` |
| `tool_start` | `name` (`bash`), `args.command`, `args.description`, `args.timeout_s` |
| `tool_end` | `name`, `result` (`…\n[exit 0, 0.1s]`) |
| `text` | `delta` — one small group of characters per line |
| `result` | `status`, `summary`, `session` (the folder), `model`, `usage{model_calls, tool_calls, input_tokens, cached_tokens, cache_write_tokens, output_tokens, cost_usd}` |

`-p -` reads the task from **stdin**, which is how a hand-over of 30 KB reaches
the harness without an argument limit. `--resume <id>` continues a session with
`TASK` as its next message. Exit codes: 0 for a finished run, **2** when the
credentials are missing (a `result` with `status: "error"` and the problem as
its `summary`), **1** for `status` `error` or `stopped_usage_limit`, 130 when
interrupted.

## 2. The decisions

- **A worker only.** Freehand has no JSON-schema flag, and the planner and the
  reviewer must answer in a schema. `auto_role_lanes` refuses a Freehand lane in
  either role with the sentence the `pi` and `hermes` lanes already get, and
  `models.toml` may not name one either.
- **The prompt on stdin**, never `argv`: the hand-over grows and `-p -` is the
  interface Freehand documents for it.
- **Text is accumulated, not replaced.** One `text` line is a delta; the run's
  own transcript is built from many.
- **Usage from the `result` line**, as `HarnessEvent::Usage`, with `cost_usd`
  turned into `cost_micros` — so the meter row shows a real price and
  `reports_cost()` is true. No usage file, no second read after the process.
- **The allowance is a status, not a sign.** `stopped_usage_limit` becomes
  `FailureKind::Quota` by name; `error` goes through the sign tables
  (`usage limit`, `429`, `401`, `not signed in`, …) because that is all an
  error carries.
- **A schema job is refused in `outcome`** rather than answered in prose, which
  can only happen if a future caller bypasses `lanes.rs`.
- **A gateway is an OpenAI-compatible endpoint**: `base_url` becomes
  `--provider openai-chat --api-base <url> --api-key-env OPENAI_API_KEY`. That
  is how the capture ran (a local Ollama) and how a work proxy would be used.
  `account` (the `FREEHAND_HOME` variable) excludes `base_url`, as it does
  everywhere.
- **Config surface**: `bin`, `model`, `base_url`, `account`, `effort` and
  `price`. Not `provider` (Codex's), not `mode`, not the vendor-terms flag —
  Freehand is a real harness, not an unofficial proxy.

## 3. What it does not do

- No interactive `/raw`: Freehand's own screen takes no first message on its
  command line, so `interactive` is `None` and `/raw` says there is no screen.
- No `onerig login`: `freehand login` is the way in, with `FREEHAND_HOME` for an
  account folder. The refusal points at it.
- No quota probe; Freehand reports a spent allowance only when it stops.
- Not on the picker: like `pi` and `hermes`, it is a lane the configuration file
  names, not one the `/model` screen offers.

## 4. Tests

Sixteen, none needing the harness: the adapter's twelve (spawn with and without
a gateway, `--effort`, `--resume`, the captured stream's events over the real
fixture, the lines that say nothing, an unknown schema number, a done outcome,
a spent allowance, a missing key, a run that printed nothing, a schema job
refused, the probe) and the configuration's four (a lane parses with and
without a gateway; only its six keys apply; the two roles are refused;
`models.toml` refuses it).

## 5. Open

- A capture of `stopped_usage_limit` and of `--resume`, when a signed-in
  account is available.
- Whether Freehand's own `--effort max` and its `none` suit a lane; the enum
  here has the five that claude, codex and copilot share.
- `/raw`, if its screen ever takes a first message.
