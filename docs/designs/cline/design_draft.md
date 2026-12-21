# Cline as a worker

Design draft, 2026-12-21. Step 62, the owner's request. Cline
(`github.com/cline/cline`) is the VS Code agent that also ships a CLI (npm
`cline`). onerig drives that CLI; the extension is not involved.

## 1. The wire

Recorded with the CLI **3.0.77** on Linux against a scripted
OpenAI-compatible endpoint on the same machine, so no real model has answered
yet (`crates/onerig-core/tests/fixtures/cline/README.md` has the commands and
what each file shows). A job is:

```text
cline --json --yolo -P <provider> -m <model> [--thinking <effort>] "Do the task that follows."
```

with the hand-over on stdin. `--json` refuses to run without a prompt argument
even when stdin is piped; the model gets the argument, a blank line and then
stdin, so the hand-over has no argument limit.

| Line | Carries |
|------|---------|
| `agent_event` `iteration_start` | `iteration`; the first one means the model was asked |
| `agent_event` `content_start` | a tool with its whole `input`, or a piece of text |
| `agent_event` `content_end` | the finished text, or a tool's `output` |
| `agent_event` `usage` | the tokens of one model call |
| `agent_event` `error` | `error.message` and `errorClass` (`auth`, `context_window_exceeded`, `unknown`) |
| `run_result` | `finishReason`, `text` and the whole run's `usage` |

A run that cannot start writes one JSON `error` line to stderr and nothing to
stdout.

## 2. The decisions

- **A worker only.** Cline has no JSON-schema flag, and its plan mode is not
  read-only: it refused `touch` and then ran
  `python3 -c "open(..., 'w')"`, which made the file. `config.rs` refuses the
  planner, the reviewer and the lead, and `models.toml` may not name one.
- **`--yolo`.** A worker has nobody to ask, and like every other worker it
  runs in the run's checkout or worktree. It is also the only mode that leaves no background
  process: the others start a `--cline-hub-daemon` that outlives the run.
- **`model = "<provider>/<model>"`.** Cline names the two apart (`-P`, `-m`)
  and without `-P` uses whichever provider it ran last, so the configuration
  requires both. The split is at the first slash; a model id may hold more.
- **The answer is `submit_and_exit`'s `summary`.** A yolo run ends only
  through that tool. Its text is shown as the worker's closing words, not as a
  tool line.
- **Usage from `run_result`.** Cline counts cache reads and writes inside
  `inputTokens`, so they are taken out before pricing. `totalCost` 0 beside
  real tokens means that Cline has no price for the model; it becomes "cost
  unknown", and the lane's own `price` can fill it in.
- **A spent allowance is read from the message.** `errorClass` is `unknown`
  for a 402 and a 429, and `auth` also covers a provider's 403 for a used-up
  plan, so the quota texts are tried first. Cline retries a 429 for about 14 s
  by itself before it gives up.
- **Two variables on every job.** `CLINE_TRUST_WORKSPACE=1`, because Cline
  refuses a folder nobody trusted at its screen and a run may get a new
  worktree; `CLINE_NO_AUTO_UPDATE=1`, so that it does not replace itself while
  a job runs.
- **No resume.** `--id` opens the interactive screen and `--json` refuses it.
  A retry is a new conversation that starts from the hand-over.
- **Config surface**: `bin`, `model`, `account`, `effort` (`low` to `xhigh`;
  Cline has no `max`), `idle_timeout` and `price`. Not `base_url`: a run has
  no flag for one. An endpoint of your own is set up once with
  `cline auth -p openai-compatible -b <url>`.
- **`account`** is `CLINE_DATA_DIR`, and `onerig login <lane>` runs
  `cline auth` in it.

## 3. What to know

- **Cline remembers the last provider and model it ran.** A job without an
  `account` therefore changes what your own `cline` starts with next time. An
  `account` keeps the two apart.
- **Stopping.** Cline runs each command in a process group of its own. On
  SIGTERM it ends that command first; a job stopped through onerig left
  nothing behind in 7 of 7 tries, with npm's wrapper in front. A SIGKILL alone
  does not reach the command, so a Cline that hangs and ignores SIGTERM could
  leave one running.
- **`/raw`** opens Cline's own screen with the first message
  (`-i "<message>"`), and `/raw --copass` names it `cline`, as copass does.
  That screen leaves the hub process behind when it closes.
- `/model` shows a Cline lane and leaves it alone, as it does for `pi`,
  `hermes` and `freehand`.

## 4. Open

- The owner's first run with a real model: its prices, and the words real
  providers use for a spent allowance.
- A place on the `/model` screen. Cline has no command that lists models.
- Windows and macOS: only Linux has been recorded.
