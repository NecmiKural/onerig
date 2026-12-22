# goose CLI: captured output

Captured on 2026-12-23 on Windows 11 with goose 1.64.0
(`goose-x86_64-pc-windows-msvc.zip` from its GitHub release). No model was
called: goose's `openai` provider was pointed at a scripted endpoint on
127.0.0.1 (`OPENAI_HOST`), which answered each request with prepared text, a
tool call or an HTTP error. So the model's words are scripted, and every line,
tool result, retry and exit code is goose's own.

Each run used the adapter's own command line, the prompt on stdin, and
`GOOSE_MODE=auto`, `GOOSE_DISABLE_SESSION_NAMING=true`. `GOOSE_PATH_ROOT`
pointed at an empty folder, with `GOOSE_DISABLE_KEYRING=1`:

```text
goose run -i - -q --output-format stream-json --provider openai --model scripted --name <name>
```

Nothing in the files was edited.

| File | The endpoint answered | Exit |
|------|-----------------------|------|
| `task.jsonl` | `tree`, `shell`, `edit`, `write`, `shell`, then text | 0 |
| `credits.jsonl` | one `write`, then HTTP 402 | **0** |
| `auth.jsonl` | HTTP 401 | 1 |
| `rate-limit.jsonl` | HTTP 429 with `Retry-After: 2`, four times | 1 |
| `overflow.jsonl` | HTTP 400 with OpenAI's context-length text, every time | 1 |
| `compacted.jsonl` | one `write`, that 400 once, a summary, then text | 0 |
| `empty.jsonl` | an answer with no text and no tool call, four times | **0** |
| `no-key.txt` | nothing: `--provider anthropic` with no key; this is stdout, stderr is empty | 1 |

What the capture settled:

- Text comes as deltas: one `message` line for each piece, all with the same
  `message.id`. A tool call is whole, on a line of its own.
- **A 402 ends in `complete` and exit 0.** Only the `systemNotification` with
  `notificationType` `creditsExhausted` tells it from a finished task.
- A 429 has the error kind `other`; only its text says "Rate limit exceeded".
  goose asks four times in all, waits as long as `Retry-After` says (else about
  7 s in total), and prints nothing meanwhile.
  `GOOSE_PROVIDER_SKIP_BACKOFF=true` drops every wait, also the ones after a
  500.
- A full context is an `error` content with kind `contextLengthExceeded`, and
  goose then compacts by itself. The run can still finish (`compacted.jsonl`);
  when it cannot, the last error is about compacting and has the kind `other`.
- `complete` counts the whole session. A first run said 3,000 input tokens and
  the next one, with one more request of 1,000, said 4,000. `input_tokens`
  holds the cache reads too. There is no `cost_usd` without a known price.
- `--resume --name <name>` continues that session. An unknown name is
  `Error: No session found with name '<name>'` on stderr, exit 1. `--name` alone
  starts a new session even when the name is taken. The stream never names it.
- A stopped run leaves its session usable; the interrupted answer is gone.
- A failed command is `isError` in the `toolResponse`; the run goes on.
- A mode other than `auto` ends the run at the first tool call: "Tool approval
  required in non-interactive mode", exit 1.
- A stream the provider cut in the middle ends in `complete` and exit 0, with
  the text so far. Nothing in the output tells it from a finished answer.
- `GOOSE_THINKING_EFFORT` reached a reasoning model as `low`, `high` and
  `xhigh`; `max` also became `xhigh`. A model goose does not know as a
  reasoning one gets no effort.
- On Windows the `shell` tool is `cmd.exe` and refuses a command with a line
  break, with a note to the model. `GOOSE_SHELL=powershell` changes it.
- Without `--name`, a run asks the model once more to name the session, unless
  `GOOSE_DISABLE_SESSION_NAMING` is set.
