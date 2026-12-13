# GitHub Copilot CLI as a native harness: design draft

_2026-12-14. Owner's request: "Github copilot desteği de ekleyelim." Scope
agreed the same day: a full harness, the `/model` picker included. Every
shape below was recorded with GitHub Copilot CLI 1.0.105 on the owner's Mac
before the adapter was written; the fixtures live in
`crates/onerig-core/tests/fixtures/copilot/` and its README names the exact
commands._

## 1. What it is

`harness = "copilot"` is a lane the owner writes like any other:

```toml
[lanes.copilot]
harness = "copilot"
model = "auto"        # or an explicit model; `auto` lets Copilot pick
effort = "high"       # optional; --reasoning-effort
bin = "copilot"       # optional; the CLI's usual name
```

It can sit in `roles.planner`, `roles.reviewer`, `roles.worker` and
`roles.lead`, and the screen's and the phone's `/model` offer it. A lane
takes `bin`, `model`, `effort` and `price` only. `base_url`, `account`,
`provider`, `mode`, `quota_group`, `ultracode` and the command-lane keys are
refused with the usual "does not apply" message.

## 2. The contract we build on

Captured from CLI 1.0.105 (macOS, the owner's own login, the default Auto
model):

```text
copilot --output-format json --model <model> [--reasoning-effort <level>]
        [--usage-output-file <path>] [--no-ask-user] [--excluded-tools task]
        [--no-auto-update] [--no-color]
        [--allow-all-tools | --allow-tool … --deny-tool …]
        [--additional-mcp-config <json>] [--resume=<session-id>]
        < prompt
```

- No `-p`: a prompt on piped stdin is prompt mode too, and stdin avoids the
  argument-length limit a plan or verdict prompt would hit.
- stdout is JSONL, one object per line, `type` and `data` on each. The
  events the adapter reads:

| `type` | Fields | Meaning |
|---|---|---|
| `session.auto_mode_resolved` | `chosenModel`, `availableModels` | Auto chose a model |
| `session.tools_updated` | `model` | the session's model, before the first call |
| `assistant.message` | `content`, `toolRequests`, `phase`, `model` | a full message; `phase: "final_answer"` is the reply |
| `assistant.message_delta` | `deltaContent` | streamed text; ignored, the full message repeats it |
| `tool.execution_start` | `toolName`, `arguments` | a tool call starts; `arguments` is an object or, for `apply_patch`, one string |
| `tool.execution_complete` | `success`, `error` | a tool ends; `error.code: "denied"` is a permission refusal |
| `session.error` | `errorType`, `errorCode`, `statusCode`, `message` | a failed model call; `rate_limit` + 429 is quota |
| `session.usage_checkpoint` | cumulative tokens | ignored: it counts the whole session, not this run |
| `result` | `sessionId`, `exitCode`, `usage` | the last line; no answer text, no tokens |

- `--usage-output-file` writes the run's own token counts when the process
  ends: `tokenDetails.{input,cache_read,cache_write,output}.tokenCount`.
  That is the figure onerig keeps, so a resumed session is not billed for
  the attempts before it. No USD cost is reported; `totalNanoAiu` is AI
  credits, not dollars, so `reports_cost` stays false and a lane's `price`
  does the pricing.
- Exit 0 with a `result` is a finished turn; a nonzero `result.exitCode` is
  a failure even when an answer came first. Before startup (bad model, bad
  token, no login) there is no `result`: the reason is on stderr and the
  exit code is 1.
- `session.error` is not by itself fatal: `eligibleForAutoSwitch` means the
  CLI may retry on another model, and the capture of the weekly limit shows
  the structured shape. The adapter classifies only when the run did not
  finish.
- `--version` prints `GitHub Copilot CLI 1.0.105.`; `--help` must contain
  `--output-format`, which is the version gate the probe checks.
- The CLI saves every prompt-mode session under its home. There is no
  `--no-session-persistence`; planner and reviewer sessions are saved but
  never resumed, and only `persist` jobs (workers and the lead) pass the
  kept id back with `--resume=<id>`.

## 3. Roles and permissions

Non-interactive Copilot auto-denies an unapproved tool instead of asking.
That gives each role the same shape as the other harnesses:

- **Planner and reviewer: read-only.** No allow flags;
  `--deny-tool write --deny-tool shell --deny-tool url`. `view`, `glob`
  and `grep` need no approval, so the role works. A denied call becomes a
  `Blocked` event, with the rule the CLI names (`shell`).
- **Worker: `--allow-all-tools`.** Path verification still keeps writes to
  the worktree and the temporary directory; onerig's PATH guard stays on
  Unix. On a non-interactive denial the CLI prompts nobody.
- **Lead, `yolo` off: `--allow-tool url`, the five read-only git patterns
  Claude Code gets (`git log`, `diff`, `status`, `show`, `grep`),
  `--allow-tool onerig`, and `--deny-tool write`.** Everything else is
  auto-denied. The lead's changes still go through `delegate`.
- **Lead, `yolo` on: `--allow-all`** (tools, paths, URLs), plus the same
  onerig server, so it may merge and push when the owner asks.
- **`--excluded-tools task` for every role.** Copilot's subagents would run
  outside the role's tool rules (a reviewer's subagent could write) and
  would hide their token use; a lead delegates through onerig's MCP tools
  instead, as Claude's does.
- **`COPILOT_ALLOW_ALL` is removed from every spawn.** The CLI would trust
  the whole folder, hooks included, and grant every tool; onerig decides.
- **`--no-ask-user`** keeps a turn from waiting for input that prompt mode
  cannot provide.
- The owner's own Copilot customizations (instructions, skills, plugins,
  MCP servers) load as in their own sessions, as Claude's do since step 56.
  There is no hooks-off switch; the folder trust is the owner's own
  `~/.copilot` configuration.

## 4. The lead's MCP server

`lead::turn` writes `mcp-client.json`; the adapter reads it back
(`lead::turn::mcp_server`, as codex and opencode do) and passes a converted
document on the command line:

```json
{"mcpServers":{"onerig":{"type":"stdio","command":"…/onerig",
  "args":["mcp","--session","…","--wait-max","45"],"tools":["*"]}}}
```

`--wait-max 45` keeps `wait` under Copilot's tool-call cut, as Codex's
`--wait-max` does. Copilot has no per-server timeout setting in this
version, so a long `ask_owner` may still meet its default; the live lead
turn will show it.

## 5. Usage, quota and failures

`Adapter::job_usage` is the one new trait hook: after the process ends, the
runner asks the adapter for tokens the harness wrote to a file, and emits
one `Usage` event. The default returns `None`, so no other harness changes.
Copilot reads `--usage-output-file` there. All-zero or missing files report
nothing.

The outcome is taken from the last `session.error` and the final `result`:

| Case | Kind |
|---|---|
| `session.error.errorType: "rate_limit"`, status 429, or a quota phrase | `Quota` |
| status 401, an auth `errorType`, or "authenticate"/"not logged in"/"bad credentials" on stderr | `Auth` |
| anything else | `Unknown`, with the CLI's own message |

A structured job goes through `structured_or_done`: Copilot has no JSON
schema flag, so the schema is appended to the prompt, exactly as for
Hermes. The answer is the last `phase: "final_answer"` message, else the
last non-empty assistant message.

## 6. What stays out

- **Accounts.** `copilot login` stores its token in the OS credential
  store, which `COPILOT_HOME` does not separate; two onerig accounts on one
  machine would share one login. A lane with `account` is refused, and
  `onerig login` says Copilot has no login command onerig can run safely.
- **BYOK and the gateway.** The CLI takes `COPILOT_PROVIDER_*`, but onerig
  has not checked the wire shape against `onerig-gateway`; `base_url` stays
  out of a copilot lane.
- **A live model list.** There is no `copilot models` command. The picker
  shows the catalog defaults (`auto` first), and `--model auto` works on
  every plan; on the owner's student plan the CLI offers only Copilot
  Fusion (`auto`), and an explicit model the plan lacks answers `Model
  "…" from --model flag is not available`. The other catalog entries are
  a fallback for plans that offer them; a live list needs the CLI's own
  catalog route and is a later slice.
- **Quota probes and reset times.** The CLI reports the weekly limit only
  when a call is refused; the message names the reset in prose and no
  structured reset field was recorded.

## 7. Fixtures and the live run

`crates/onerig-core/tests/fixtures/copilot/` holds the real streams:
`pong`, `task`, `resume`, `deny`, `mcp` (a stand-in stdio server passed
with `--additional-mcp-config`), `bad-model` and `bad-token` with their
stderr, `usage.json` from `--usage-output-file`, and `rate-limit.jsonl`
whose `session.error` line is real while its `result` line is hand-written
(no live call was rate-limited). The capture folder was redacted to
`/work` and `/capture`.

Live end-to-end on 2026-12-14: a scratch repository with three `copilot`
lanes (`auto`, read-only planner and reviewer) planned three tasks, the
worker edited `calc.py` and `test_calc.py`, the check passed, the reviewer
approved, and the run committed on its branch. The log showed `started
(mai-code-2-flash)` / `(gpt-6-luna)` from Auto, per-attempt usage (`in 6
out 56` on a resumed worker, not the session total), and `blocked
creview: shell` for the reviewer's attempts to run the tests. The check's
own `__pycache__` files were committed with the task: that is onerig's
existing commit-everything behaviour, not a Copilot adapter path.

## 8. Open

1. A live lead turn on Copilot: does the `delegate`/`wait`/`ask_owner`
   server load under `--additional-mcp-config`, and does `ask_owner` fit
   Copilot's tool-call timeout? (`--wait-max 45` covers `wait` only.)
2. A live yolo lead turn that merges and pushes.
3. A live `/raw` screen (`copilot -i`) and copass hand-over
   (`copilot-cli`).
4. Whether an owner's user MCP servers should load for worker and lead
   jobs; they do now, and their tool schemas cost input tokens (44k for a
   one-word reply in the capture).
5. A live model list, and whether `/model` should fetch it.
6. Accounts and BYOK, if the CLI grows a way to separate them.
