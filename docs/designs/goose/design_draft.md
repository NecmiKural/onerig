# goose as a worker

Built 2026-12-23. Step 67, the owner's idea. Follows
`concepts_brief.md`, which was read from the source; everything here was run.
goose (<https://github.com/aaif-goose/goose>) is an agent in Rust with a native
CLI for macOS, Linux and Windows. onerig drives that CLI; the desktop app is not
involved.

## 1. The wire

Recorded with **1.64.0** on Windows against a scripted OpenAI-compatible
endpoint on the same machine, so no real model has answered yet
(`crates/onerig-core/tests/fixtures/goose/README.md` has the commands, what each
file shows and what the capture settled). A job is:

```text
goose run -i - -q --output-format stream-json --provider <p> --model <m> --name <name>
```

with the hand-over on stdin. A resumed job has `--resume` before `--name`; a job
whose session is not kept has `--no-session` in place of the name.

| Line | Carries |
|------|---------|
| `message` | `message.id`, `message.role` and `message.content[]`: `text` (a delta), `toolRequest` (`toolCall.value.name` and `.arguments`, whole), `toolResponse`, `error` (`kind`, `message`), `systemNotification` (`notificationType`, `msg`) |
| `error` | why the run failed; the exit code is then 1 |
| `complete` | the tokens of the whole session, and `cost_usd` when goose has a price |

A run that cannot start writes plain text: a missing key on stdout, an unknown
session on stderr.

## 2. The decisions

- **A worker only.** No mode is read-only (`chat` is an alias of `approve`), and
  a JSON schema needs a recipe file. `config.rs` refuses the planner, the
  reviewer and the lead, and `models.toml` may not name one.
- **`model = "<provider>/<model>"`**, split at the first slash as for Cline.
  goose's provider ids hold no slash. Without the two flags goose would use
  whatever its own configuration says.
- **Text is joined before it is shown.** goose writes one line per delta. The
  adapter keeps the pieces of one `message.id` and gives them on as one text
  when something else follows. Its state is cleared when a job starts.
- **onerig names the session**: `onerig-<run>-<job>`, from the run's folder and
  the job's raw log, so a name is never used twice. The stream does not say it,
  so the adapter reports the session after the process ends, through a new
  `Adapter::finish`, which also gives the text that was still being joined. A
  run that never started reports none.
- **A spent balance is read from `creditsExhausted`.** The run looks finished
  otherwise: `complete`, exit 0.
- **An empty answer is a failure.** After four empty answers goose says "The
  model returned an empty response" and exits 0; that is no finished task.
- **An overflow is one only when goose could not compact.** The kind
  `contextLengthExceeded` alone means nothing, because goose compacts and goes
  on. When the run then fails for no other known reason, it is
  `ContextOverflow`, and onerig rebuilds the hand-over.
- **goose keeps its own waits.** It asks four times after a 429 and honours
  `Retry-After`. `GOOSE_PROVIDER_SKIP_BACKOFF` would turn a per-minute limit
  into a spent lane, and a passing 500 into a failed job. The price: a
  `Retry-After` longer than the idle limit (5 minutes) ends as a timeout, not as
  a spent allowance.
- **Two variables on every job.** `GOOSE_MODE=auto`, because any other mode ends
  a run at its first tool call and the variable wins over the owner's file;
  `GOOSE_DISABLE_SESSION_NAMING=true`, which saves a model call when the session
  is not kept. `/raw` sets neither: there the owner's own mode counts.
- **Usage.** `input_tokens` holds the cache reads and writes, so they are taken
  out before pricing. The figures are the session's; `session_difference` in
  `run.rs` already turns those into the job's.
- **Config surface**: `bin`, `model`, `account`, `effort` (all five levels, as
  `GOOSE_THINKING_EFFORT`; goose treats `xhigh` as `max`), `idle_timeout` and
  `price`. Not `base_url`: an endpoint of your own is a goose provider, set up
  with `goose configure`.
- **`account`** is `GOOSE_PATH_ROOT`, which moves goose's configuration, data
  and state. The system keyring would still be shared, so an account lane and
  its login also set `GOOSE_DISABLE_KEYRING=1`, and goose keeps the keys in a
  file in that folder. `onerig login <lane>` runs `goose configure` in it.

## 3. What to know

- **On Windows goose's shell is `cmd.exe`**, which takes no command with a line
  break; goose tells the model so. `GOOSE_SHELL=powershell` in your environment
  changes it, and reaches onerig's jobs.
- **Your goose profile counts.** A job loads the extensions of your own
  configuration, and by default goose has some that a worker hardly needs
  (`delegate`, `apps`). goose also reads your skills, also Claude Code's.
- **A cut stream looks finished.** When the provider drops the connection in the
  middle of an answer, goose ends with `complete` and exit 0. The run's check
  and its review are what catch it.
- **Do not run a Claude or ChatGPT subscription through goose.** It starts
  Claude Code or Codex for those, and onerig drives both directly, with their
  quota.
- **copass finds goose's sessions by goose's own id**, and onerig only knows the
  name it gave. So `/raw --copass` after a goose worker says `--from goose`, and
  copass takes the latest goose session of that folder.
- `/model` shows a goose lane and leaves it alone, as it does for `pi`,
  `hermes`, `freehand` and `cline`.

## 4. Open

- The owner's first run with a real model: its prices, and the words real
  providers use for a spent allowance.
- `onerig doctor` knows no update command for goose unless Homebrew installed
  it. `goose update` exists.
- macOS and Linux: only Windows has been recorded. Versions before 1.64 were
  not tried, so the probe asks for 1.64.
