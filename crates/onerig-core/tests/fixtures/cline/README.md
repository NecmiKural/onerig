# Cline CLI: captured output

Captured on 2026-12-21 on Linux with the Cline CLI 3.0.77 (npm package
`cline`). No model was called: Cline was signed in with
`cline auth -p openai-compatible -b http://127.0.0.1:<port>/v1` to a scripted
OpenAI-compatible endpoint on the same machine, which answered each request
with a prepared tool call, text or HTTP error. So the model's words are
scripted, and every line, tool result, retry and exit code is Cline's own.
The toy repository is `calc.py` with `add`.

Each run used the adapter's own command line, with
`CLINE_TRUST_WORKSPACE=1` and the prompt on stdin:

```text
cline --json --yolo -P openai-compatible -m mock-model "Do the task that follows."
```

The toy folder's path became `/work`; nothing else was edited.

| File | The endpoint answered | Exit |
|------|-----------------------|------|
| `task.jsonl` | `read_files`, `editor`, `run_commands`, `submit_and_exit`; run with `--thinking high` | 0 |
| `auth.jsonl` | HTTP 401 | 1 |
| `credits.jsonl` | HTTP 402 | 1 |
| `rate-limit.jsonl` | HTTP 429, four times: Cline retries for about 14 s first | 1 |
| `overflow.jsonl` | HTTP 400 with OpenAI's context-length text, twice: Cline compacts once and asks again | 1 |
| `stopped.jsonl` | a 47 s command; the process group got SIGTERM while it ran | SIGTERM |
| `untrusted.err` | nothing: run without `CLINE_TRUST_WORKSPACE`, stdout is empty and this is stderr | 1 |

What the capture settled:

- `--json` needs a prompt argument even when stdin is piped; with both, the
  model gets the argument, a blank line and then stdin.
- A `--yolo` run ends only when the model calls `submit_and_exit`; an answer
  in prose is met with "This run is not complete until you call one of these
  terminal completion tools".
- `usage` lines count one model call each, `run_result.usage` the whole run.
  `inputTokens` holds the cache reads and writes too, and `totalCost` is 0
  when Cline has no price for the model.
- Without `--yolo` (plan mode included) a run starts a background hub that
  outlives it; a `--yolo` run leaves no process behind.
- `--plan` is not read-only: it refused `touch`, and then ran
  `python3 -c "open(…, 'w').write('x')"`, which made the file.
- `--id` opens the interactive screen, so `--json` refuses it.
- SIGTERM to the process group ends the command a job is running, though Cline
  gives each command a group of its own. npm's `node` wrapper is gone at once,
  Cline itself writes `run_result` and leaves within 2 s. SIGKILL alone leaves
  the command running.
- The same command line gave the same line shapes on 3.0.3 (2026-05-14).
