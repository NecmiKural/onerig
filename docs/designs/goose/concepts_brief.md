# goose as a worker: concepts brief

Status: followed by `design_draft.md`, which holds what the capture of
2026-12-23 showed. Trap 2 is decided the other way there: goose keeps its waits.

2026-12-23. The owner's idea: "Şunu da destekleyebiliriz harness olarak:
<https://github.com/aaif-goose/goose>". goose is an Apache-2.0 agent in Rust
with a CLI for macOS, Linux and Windows. Read at `2c15ebd` (version 1.64.0),
mainly `crates/goose-cli/src/cli.rs`, `crates/goose-cli/src/session/`,
`crates/oi-kit-provider-types/src/` and the environment variable guide.
**Nothing was run**: every line below is read from the source and has to be
confirmed by a capture before an adapter is written.

## 1. Verdict

It fits, as a worker, in the shape of the Cline adapter
(`docs/designs/cline/design_draft.md`). Over Cline it brings a resumable
session and a native Windows binary. What it adds to onerig is providers
(OpenRouter, Bedrock, Vertex, Azure, Databricks, Ollama and more); OpenCode, pi
and Cline already cover many of them, so it is worth building if the owner
wants goose itself or a provider the others lack.

Do not run Claude or ChatGPT subscriptions through it. goose starts Claude Code
or Codex for those, and onerig already drives both directly, with their quota.

## 2. The command

```text
goose run -i - -q --output-format stream-json --provider <p> --model <m> --name <name>
```

- The prompt goes on stdin (`-i -`), so it has no argument limit.
- `-q` matters: without it goose prints a banner on stdout before the JSON.
- A retry continues the session with `--resume --name <name>`. The stream never
  names the session, so onerig has to choose the name.
- `GOOSE_MODE=auto` on every job. With `approve` or `smart_approve` in the
  owner's own configuration a headless run ends with an error at the first tool
  that needs approval. The variable wins over the file.
- `GOOSE_THINKING_EFFORT`: `low`, `medium`, `high`, `max`; `xhigh` is read as
  `max`.
- `GOOSE_DISABLE_SESSION_NAMING=true` saves a background model call.
- `account` can be `GOOSE_PATH_ROOT` (an absolute path; configuration, data and
  state move there). The keyring is shared by all of them, so an account also
  needs `GOOSE_DISABLE_KEYRING=1`, which puts the secrets in a file in that
  folder. `onerig login <lane>` would run `goose configure`.

## 3. The output

One JSON object per line, told apart by `type`:

| `type` | Carries |
|---|---|
| `message` | `message.content[]`: `text`, `toolRequest` (`toolCall.value.name` and `.arguments`), `toolResponse`, `thinking`, `error` (`kind`, `message`), `systemNotification` |
| `notification` | a tool's log line or progress |
| `error` | the run failed; the exit code is not 0 |
| `complete` | the whole session's tokens, cache reads and writes, and `cost_usd` |

## 4. Traps for the adapter

1. **A spent balance looks like success.** For HTTP 402 goose writes a
   `systemNotification` of type `creditsExhausted`, not an `error`, and the
   check that fails a headless run looks only for `error`. By the source the run
   then ends with `complete` and exit code 0. The adapter must read that
   notification as `Quota`, or an empty task goes to review.
2. **A rate limit can wait in silence.** goose retries a 429 three times and
   waits as long as the server's `Retry-After` says, up to an hour each, with
   nothing on stdout. onerig's idle limit (5 minutes) would call it a timeout,
   not a quota failure. `GOOSE_PROVIDER_SKIP_BACKOFF=true` removes the wait.
3. **`resourceExhausted` is not a quota.** It means goose's own turn limit. A
   429 arrives as kind `other` with "Rate limit exceeded" in its text.
4. **Usage is per session**, so a resumed job needs the difference, as for the
   other resumable harnesses.
5. **On Windows the shell is `cmd`**, and goose refuses a command with a line
   break in it. `GOOSE_SHELL` changes it.

## 5. Worker only, at first

No mode is read-only: `chat` is now an alias of `approve`. A JSON schema is
possible, but only through a recipe file (`response.json_schema`), not a flag.
Planning and reviewing would need both solved.

## 6. Next step

A capture like Cline's: the real CLI against a scripted endpoint on the same
machine, no model called. It should cover a task, 401, 402, 429 with
`Retry-After`, context overflow, a resume and a stopped run, and settle traps 1
and 2 first. It needs the goose CLI installed, which is the owner's call:
`goose-x86_64-pc-windows-msvc.zip`, 54 MB, from the v1.64.0 release.
