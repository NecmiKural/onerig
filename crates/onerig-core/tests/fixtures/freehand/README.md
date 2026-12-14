# Freehand: captured output

Captured on 2026-12-14 inside WSL2 Ubuntu (`necmikural`) on the owner's Windows
computer, after `pip3 install --user freehand-ai` — Freehand **0.1.5**, at
`~/.local/bin/freehand`, with no account: the run is pointed at the local
Ollama on the Windows host through its OpenAI-compatible endpoint, which is why
no credential appears anywhere in these files.

```
cd /tmp/fh-smoke2 && export FH_KEY=dummy
freehand -p "Create a file note.txt containing the word hi, then reply with one
short sentence saying what you did." \
  --json --provider openai-chat --api-base http://localhost:11434/v1 \
  --api-key-env FH_KEY --model llama3.1:8b > /tmp/fh-all.jsonl 2>/tmp/fh-err2.log
```

Ollama saw the run at `localhost:11434` from WSL (mirrored networking), model
`llama3.1:8b`, and wrote `note.txt` in the folder it was started in. 46 lines,
exit code 0, about 20 seconds of model time.

`note.jsonl` is that stdout, unedited. The prose in it is poor — an 8B local
model, asked in Turkish-flavoured English, rambled and its final `summary` is
nonsense. The **stream shape is the point**, not the content:

- `{"type":"session","schema":1,"id":"...","path":"...","version":"0.1.5","resumed":false}`
- `{"type":"model_call","turn":N}`
- `{"type":"tool_start","name":"bash","args":{"command":"...","description":"...","timeout_s":10}}`
- `{"type":"tool_end","name":"bash","result":"...\n[exit 0, 0.1s]"}`
- `{"type":"text","delta":"..."}` — one small delta per token group, so the
  stream must be accumulated, never treated as one message per line
- `{"type":"result","status":"done","summary":"...","session":"<path>","model":"llama3.1:8b","usage":{"model_calls":5,"tool_calls":4,"input_tokens":5813,"cached_tokens":0,"cache_write_tokens":0,"output_tokens":225,"cost_usd":0.0}}`

Read from the installed 0.1.5 (`freehand/ui.py`, `run_headless`) rather than
observed, so marked as such: the event schema is `JSON_SCHEMA = 1` and
`session.schema` carries it; `status` comes from the agent's own meta and is
one of `done`, `error`, `interrupted`, `stopped_usage_limit`; exit code is 0
for a finished run, **2** when the credentials are missing or wrong (a `result`
with `status: "error"` and the problem as its `summary`), and **1** when the
status is `error` or `stopped_usage_limit`; `session` in the `result` is the
session **folder**, while the `session` event carries both the id and the
folder.

Not captured, and to be captured before a lane is trusted:

- a **usage-limit** run (`status: "stopped_usage_limit"`), the sign onerig
  needs for `FailureKind::Quota`;
- a run whose `--resume <id>` continues a session (`"resumed": true`);
- a planner/reviewer-shaped answer — Freehand has no JSON-schema flag at all,
  so this harness is a worker lane by construction and those roles must refuse
  it in `lanes.rs`, as they already do for `hermes`.
- `freehand -p -` reading the task from **stdin**, which is how a hand-over of
  30 KB should be passed (`argv` has limits, stdin does not). Read from
  `freehand --help`, not run.
