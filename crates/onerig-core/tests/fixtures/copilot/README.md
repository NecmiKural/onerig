# GitHub Copilot CLI: captured output

Captured on 2026-12-14 on the owner's Mac with GitHub Copilot CLI 1.0.105
(npm package `@github/copilot`, the `copilot` on PATH), signed in with the
owner's own account and the default Auto model. The toy repository is
`calc.py` with `add`, `notes.txt` with a secret word; the task run added
`subtract`. The owner approved the live calls for this capture.

Each run used:

```text
copilot --output-format json --no-ask-user --no-auto-update --no-color
        --disable-client-telemetry <role flags>
```

with the prompt on stdin, except `bad-model` and `bad-token`, which used
`-p`; all ran in the toy folder. `--no-auto-update` kept 1.0.105 from
updating itself between runs. The fixtures were trimmed to the events the
adapter reads and the large encrypted payloads, repeated MCP startup lines
and cumulative usage checkpoints were dropped; the JSON objects themselves
are byte-for-byte from the stream (paths redacted, see below). Line
endings are LF.

Redactions: `/private/tmp/copilot-capture/toy` became `/work`, the rest of
the capture folder `/capture`, and `/Users/necmikural` `/home/user`, in
every JSON line. The stand-in MCP server's path is `/capture/mcp_test.py`.

| File | Command | Exit |
|------|---------|------|
| `pong.jsonl` | "Reply with the single word pong.", `--allow-all-tools` | 0 |
| `task.jsonl` | read `calc.py` and `notes.txt`, add `subtract`, run the tests, `--allow-all-tools` | 0 |
| `resume.jsonl` | `--resume=<id>` from the task run, "What number did I ask you to add?" (`subtract`) | 0 |
| `deny.jsonl` | `--allow-all-tools --deny-tool write --deny-tool shell --deny-tool url`, asked to create and touch files; the `bash` call ends `error.code: "denied"` | 0 |
| `mcp.jsonl` | `--additional-mcp-config '{"mcpServers":{"onerig":{"type":"stdio",…}}}' --allow-tool onerig`, a stand-in server with one `echo` tool | 0 |
| `bad-model.jsonl` and `.err` | `--model onerig-no-such-model`, no `result` line, stderr `Model "…" from --model flag is not available.` | 1 |
| `bad-token.jsonl` and `.err` | `GH_TOKEN` set to an invalid fine-grained PAT, no stdout, stderr 401 `Bad credentials` | 1 |
| `usage.json` | `--usage-output-file` from the pong run: `tokenDetails` (input 580, cache read 43,520, output 18) and `totalNanoAiu` | 0 |
| `rate-limit.jsonl` | `session.error` is a real line from the owner's CLI session state (identifiers blanked); the `result` line is hand-written because no live call was rate-limited | — |

`pong.err` and `task.err` are empty files kept so each capture has its pair;
the tests do not read them. `bad-model.jsonl` and `bad-token.jsonl` are empty
because those runs wrote no JSON.

The `result` line carries no answer and no tokens; the answer is the last
`assistant.message` with `phase: "final_answer"`. `session.usage_checkpoint`
is cumulative over the session, so the adapter ignores it and reads
`usage.json`'s per-run `--usage-output-file` after the process ends.
