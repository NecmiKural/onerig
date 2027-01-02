<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/onerig-logo-dark.svg">
    <img alt="onerig" src="docs/assets/onerig-logo-light.svg" width="320">
  </picture>
</p>

# onerig

Talk to one coding agent in the screen you already know. Behind it, onerig gets
the work done: cheaper agents write the code, your own check runs, a reviewer
judges the change, and each approved task becomes a commit. When one agent runs
out of quota, the next one carries on.

onerig is a single Rust binary that drives the coding-agent CLIs you already use
as subprocesses: Claude Code, Codex, OpenCode, Antigravity, GitHub Copilot, pi,
Cline, goose, Freehand, or [any command line tool](#any-command-line-tool-as-a-lane). It
never calls a model API itself, so every model runs in the harness built for it,
on your own login or API key.

> **Status: early, and changing direction.** onerig began as a screen of its own
> in front of these agents. It is becoming the part behind them: each vendor
> already maintains a good screen, so onerig opens that one and does the
> delegating, checking, reviewing and committing. The chat screen stays; Telegram
> and the web page live there.

## Three ways to use it

| Command | What you get |
|---|---|
| `onerig lead` | The agent's own screen, with onerig's workers behind it |
| `onerig` | onerig's chat screen: several sessions in tabs, projects, and [your phone](#remote-control-from-your-phone-telegram) as a second screen |
| `onerig run "<goal>"` | One goal, planned and worked off task by task |

All three use the same workers, check, review, commits and quota fail-over.

## Install

```bash
cargo install onerig
cd my-project
onerig doctor        # is every agent installed and signed in? makes no model call
onerig lead
```

Without Rust, take the [newest release](https://github.com/NecmiKural/onerig/releases/latest):

| System | onerig | Desktop window |
|---|---|---|
| macOS, Apple Silicon | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-aarch64-apple-darwin.tar.gz) | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-desktop-aarch64-apple-darwin.tar.gz) |
| macOS, Intel | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-x86_64-apple-darwin.tar.gz) | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-desktop-x86_64-apple-darwin.tar.gz) |
| Windows, x64 | [zip](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-x86_64-pc-windows-msvc.zip) | [zip](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-desktop-x86_64-pc-windows-msvc.zip) |
| Linux, x64 (glibc 2.35 or newer) | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-x86_64-unknown-linux-gnu.tar.gz) | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-desktop-x86_64-unknown-linux-gnu.tar.gz) |
| Linux, ARM64 (glibc 2.35 or newer) | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-aarch64-unknown-linux-gnu.tar.gz) | [tar.gz](https://github.com/NecmiKural/onerig/releases/latest/download/onerig-desktop-aarch64-unknown-linux-gnu.tar.gz) |

Unpack it into a folder on your `PATH`. On macOS and Linux one command does both
(put your system's file name in it):

```bash
mkdir -p ~/.local/bin && curl -fL https://github.com/NecmiKural/onerig/releases/latest/download/onerig-aarch64-apple-darwin.tar.gz | tar xz -C ~/.local/bin onerig onerig-gateway
```

The programs are not signed yet. Windows may say "Windows protected your PC"
(**More info → Run anyway**), and macOS blocks a file that came through a browser
until `xattr -d com.apple.quarantine <file>`; the command above avoids that.
`SHA256SUMS` in the release holds the checksums. `/update` renews a downloaded
onerig, and the desktop window with it when both lie in the same folder. (0.2.62
cannot do that yet: download it again once.)

onerig needs git (optional for plain/office directories) and the harness CLIs
your lanes use, each already signed in. It reads
`$XDG_CONFIG_HOME/onerig/config.toml` (or `--config <file>`); when the default
config is missing at a terminal, onerig creates it from the example automatically
(`--config` offers `[Y/n]`, and non-terminals print the example). In the example
Claude Code leads, and Antigravity and Codex on DeepSeek work; name the agents
you have as described under [Lanes](#lanes).

## The lead in its own screen

`onerig lead` opens Claude Code, Codex, OpenCode or Antigravity exactly as you
know it. The one difference: the agent leads instead of editing, and hands
changes to onerig's workers with two tools, `delegate` and `wait`. onerig runs
the worker, moves to the next one when a quota runs out, runs your check, has the
change reviewed and commits it, as it does for the chat screen.

```bash
onerig lead          # the first claude, codex, opencode or agy lane of roles.lead,
                     # or of the planner chain when there is no roles.lead
onerig lead opus     # a lane by name
onerig lead gemini   # an agy lane, in handover mode too
```

- The harness asks you before it runs a command that is not allowed in advance,
  as it always does. With `[lead] yolo = false` it also asks before each
  `delegate`. OpenCode runs shell commands without asking unless your own
  OpenCode configuration says otherwise; with `yolo = false` it asks for those
  too.
- This screen is new. OpenCode's was tried from start to commit with a scripted
  model; Claude Code's and Codex's commands are tested, without a real session so
  far. Antigravity's follows Google's documentation and has never been run; if
  `agy` asks whether to trust the folder, onerig's tools load only after you say
  yes.
- `[lead] delegations` does not apply here: onerig does not see where one of
  your messages ends and the next begins.
- If you quit the harness while a task runs, onerig waits for the task and says
  so. `Ctrl-C` stops it, and `onerig resume` continues it later.
- When the lead's own quota runs out, the harness tells you; open another lane
  with `onerig lead <lane>`. onerig does not switch the lead for you here.
- Telegram, the web page, `ask_project` and the slash commands of the chat
  screen are not part of this screen. Run `onerig` for those.

## How a run works

```text
onerig run "add retries to the HTTP client"
```

1. **Plan.** The planner, Claude Code in the example configuration, reads the
   repository (read-only tools) and splits the goal into small tasks with
   acceptance criteria.
2. **Work.** Each task goes to the first available worker lane, which works
   directly in your checkout, on the branch you have checked out.
3. **Review.** The reviewer judges the task's diff against its acceptance
   criteria: approve, or revise with issues.
4. **Commit.** An approved task becomes one commit on that branch. onerig
   never merges, pushes or deletes anything; when the run is done it prints
   the branch name.

The computer does not go to sleep by itself while a run works, or while the
planner or the lead answers. The screen may turn off, and closing the lid still
puts a laptop to sleep. Where the system refuses this, `onerig doctor` says so.

### Which branch a run works on

No branch is made for a run or a task unless there is a reason for one:

- By default the work lands on the branch that is checked out where you started
  onerig, a linked worktree included.
- `onerig run --branch <name>` works on that branch instead. One that exists is
  continued, a new name is created, and the checkout stays on it.
- The planner or the lead may name a branch too, when you ask for one or when
  the work should stay off the current one. A plan that names a branch shows it
  before you approve.

Your uncommitted changes are left alone: the reviewer does not see them and the
task's commit holds only the files the task changed. A file that both you and
the task changed is committed whole.

One run works in a checkout at a time. When another run is already there, or
the checkout is on no branch, the new run says so and works on a branch of its
own, `onerig/<run id>`, in a separate worktree. To have that for every run, so
that your checkout is never touched:

```toml
[run]
worktree = true          # default false
```

Such a worktree stays on the disk after its run; `onerig clean` (or `/clean`
on the chat screen, Telegram, and the web page) removes the ones nobody needs
any more.

### Lead mode in the chat screen

In the chat screen, a message goes by default to one lead agent that decides
for itself: it answers, reads the repository, or hands a task to a worker
and waits for it, through onerig's own tools. Each handed-over task is still
done by a worker and reviewed before it is committed. The lead is the
first lane of `roles.lead` that can lead (today `claude`, `codex`,
`opencode` or `copilot`); without `roles.lead` it is the planner chain. With no such lane,
messages go to the planner as before.

```toml
[run]
mode = "pipeline"        # lead (default) | pipeline: planner, /go, workers

[roles]
lead = ["plan"]          # optional; the planner chain when absent

[lead]
yolo = false             # default true: the lead may run any command
turn_timeout = "2h"      # how long one lead turn may run (default 2h)
```

A lead turn delegates tasks and waits for them, so its wall clock is
`[lead] turn_timeout` (2 h by default), not the workers' `[run] job_timeout`
(30 m). The idle limit (`ask_seconds + 60` at the least) still stops a lead
that says nothing; a turn that reached its wall clock fails with "still
running after ...".

`/mode` shows the mode, and `/mode lead` or `/mode pipeline` switches it
(saved in `config.toml`; `/config undo` puts it back).

The lead may run any shell command by default (`yolo`), so when you ask it to
merge or push, it does. Code changes still go to the
workers and through review. `/yolo off` limits the lead to read-only git
(`log`, `diff`, `status`, `show`, `grep`) and `/yolo on` lifts that limit
again, on the screen and from Telegram. In pipeline mode the same switch
decides whether a proposed plan waits for `/go`: with `yolo` on it starts at
once (`plan <id> approved automatically (yolo is on)`), and a tab that is
answering another project's `ask_project` starts its plan at once whatever
the switch says (`delegated by <project>`). With `/yolo off` a plan in your
own tab keeps waiting for `/go`, and its line says so.

By default a run never pushes: worker jobs may not run `git push` (the
Claude worker rules, the OpenCode worker permissions and the PATH guard
each block it), so a criterion that ends in "pushed to <branch>" can only
be met by the lead (`/yolo`) or by you. `[run] worker_push = true` lifts
that block for worker jobs of every harness; `sudo`, `git reset --hard`,
`git clean -f` and destructive `rm` stay blocked.

When a worker's quota runs out, the task moves to the next worker lane with a
hand-over: the task, the diff so far, the previous agent's last output and any
review issues. When no lane is left, the run pauses and `onerig resume`
continues it later. Every hand-over is also written to
`<worktree>/.onerig/handover.md`, so you can give the task to any agent by
hand. `<worktree>` is your checkout unless the run has a worktree of its own.

`onerig resume` switches the checkout back to the run's branch when you left it
meanwhile. If a run's own worktree directory was deleted (a manual cleanup, a
moved data home), it is put back before anything runs: stale git worktree
records are pruned, the run's branch is checked out again when it still exists,
and otherwise the branch is created at the current task's base commit (the
run's base commit, or HEAD, when there was none).

## Lanes

A lane is one harness plus its model and options. Roles name lanes:

```toml
[roles]
planner  = ["plan"]
reviewer = ["review"]
worker   = ["gemini", "deepseek"]   # the order is the fail-over order

[lanes.plan]
harness = "claude"
model = "opus"

[lanes.review]
harness = "claude"
model = "sonnet"
effort = "low"

[lanes.deepseek]
harness = "codex"                   # Codex CLI pointed at DeepSeek's API
model = "deepseek-flash"

[lanes.gemini]
harness = "agy"
mode = "handover"                   # off | handover | direct
model = "gemini-4-hydrogen-medium"
quota_group = "Gemini Models"
```

The file lives at `$XDG_CONFIG_HOME/onerig/config.toml`
(`~/.config/onerig/config.toml` by default); `--config` points elsewhere.
Any automatic lane (`claude`, `codex` with `provider = "deepseek"` or
`"openai"`, or `agy` in `direct` mode) can fill any role (`planner`, `reviewer`,
`worker`), and `worker` also accepts `agy` in `handover` mode. Every role
supports an ordered fail-over chain (editable in `config.toml` or `/model`):
when a lane hits quota/rate limits, onerig moves to the next lane automatically.
When run outside a git repository (for example, in a document or office project
folder), onerig chats, plans, and works directly in that directory without
creating branches.

### A check before review

Set `[run] check` to your project's test command, for example
`check = "cargo test"`. It runs after each worker attempt and before the
reviewer; a failing check sends the task back to the worker with its output and
costs no review. Set it in the project's own `.onerig/config.toml`: a check in
the global configuration runs in every project.

### Preparing the worktree

A run that gets a worktree of its own (`[run] worktree = true`, or a second run
while the checkout is busy) starts with only the files git tracks: no
`node_modules`, no `.env`. `[worktree]` runs your own commands around it:

```toml
[worktree]
on_create = "pnpm install"             # once, before the first worker
on_finish = "rm -rf node_modules"      # when the run is done or has failed
```

A failing `on_create` pauses the run before any worker is paid for, and
`onerig resume` tries it again. `on_finish` never changes a run's result. Both
run in the worktree and stop at `[run] job_timeout`; `$ONERIG_REPO` is your
main checkout, for example `cp "$ONERIG_REPO/.env" .`. Files `on_create` makes
that git does not ignore are committed with the first task, so keep `.env` in
`.gitignore`. Neither ever runs in your own checkout or in a plain folder. Like
`check`, set them in the project's own `.onerig/config.toml`.

### Profiles and undo

Named sets of the three role chains can sit beside `[roles]`:

```toml
[profiles.cheap]
planner = ["sonnet"]
reviewer = ["sonnet"]
worker = ["deepseek", "opencode"]
```

`/profile` lists them, `/profile cheap` switches every tab to it, and
`/profile save <name>` stores the chains and the mode in use (a profile's
optional `mode` and `lead` work as in `[run]` and `[roles]`).
`onerig run --profile cheap "<goal>"` uses a profile for one run without
changing the file.
Before each save onerig keeps the file as it was: `/config history` lists
the last 20 versions and `/config undo` puts the newest back (run it twice
to redo).

### Onboarding a repository

Six tasks that give a repository the context an agent needs (an architecture
overview, a verified `AGENTS.md`, one deep dive per complex area, and a review by
a model that did not write any of it) as one run, with a cheap worker and
another model reviewing. `docs/onboard.md` has the profile, the goal to paste
and the acceptance criteria to check the plan against.

### Any command line tool as a lane

A tool that reads a prompt on stdin and writes its answer to stdout can be
a lane without an adapter:

```toml
[lanes.local]
harness = "command"
command = ["llm", "-m", "qwen-coder"]   # run as written, no shell
probe = ["llm", "--version"]            # optional
quota_signs = ["rate limit"]            # optional: these failures move on
idle_timeout = "10m"                    # optional, for tools that answer at the end
```

`idle_timeout` works on any lane, not only `command`: a worker lane whose
harness runs long silent test commands can be given more than the global
`[run] idle_timeout`, for example `lanes.deepseek` with
`idle_timeout = "15m"`.

As a planner or reviewer it must answer with the JSON it is asked for.

### A model gateway behind a lane

A gateway on this computer can stand behind a `claude`, `codex` or `opencode`
lane and change the model or the account while the conversation goes on. onerig
only accepts an address on this computer and sends the key `onerig`. It neither
installs nor starts a gateway of someone else's; `onerig doctor` says when
nothing answers at a lane's address.

**[magpie](https://github.com/yetone/magpie)** listens on port 3425:

1. Install it and add your providers, then make a group:
   `magpie group add "Opus anywhere" models=claude/claude-opus-5-6,copilot/claude-opus-5.6`
2. Keep it open, or run `magpie serve`.
3. Give a lane the group as its model:

```toml
[lanes.opus]
harness = "claude"
model = "group/opus-anywhere"
base_url = "http://127.0.0.1:3425"

[lanes.codex-pool]
harness = "codex"
provider = "gateway"
model = "group/opus-anywhere"
base_url = "http://127.0.0.1:3425/v1"      # codex and opencode need the /v1
```

**[LiteLLM](https://docs.litellm.ai/docs/simple_proxy)** listens on port 4000,
on every network interface unless you name one:

1. `uv tool install 'litellm[proxy]'`
2. Name your models in `litellm.yaml`:

   ```yaml
   model_list:
     - model_name: opus
       litellm_params:
         model: anthropic/claude-opus-5-6
         api_key: os.environ/ANTHROPIC_API_KEY
   ```

3. Start it with the environment variable `LITELLM_MASTER_KEY` set to `onerig`,
   the key onerig sends: `litellm --config litellm.yaml --host 127.0.0.1`.
   Any program on this computer can then use it with that key.
4. The lane: `model = "opus"` and `base_url = "http://127.0.0.1:4000"`.

onerig's own companion, `onerig-gateway`, does this for API keys: `onerig
gateway check` prints the lanes to paste, and `onerig gateway serve` starts it.

### The debug log

onerig keeps its own debug log while it is used: one JSON object per line in
`%LOCALAPPDATA%\onerig\debug.log` (`~/.local/share/onerig/debug.log` on Linux,
`~/Library/Application Support/onerig/debug.log` on macOS, in the same `onerig`
folder `quota.json` lives in). It is there to look back at how onerig behaved:
is it doing what was asked, did something go wrong, what is worth improving.

Each record has `ts`, `v` (1), `area` and `event` beside its own fields:

- `area: "app"`: `open` (version, folder, mode, sessions, resume) and `exit`
  (`quit` or `update`).
- `area: "chat"`: one record per transcript entry, with its `session` and
  `repo`. Events: `owner` (text clipped to 200 characters, btw, remote), `reply`
  (clipped, with the proposed plan's goal and task count and the automatic
  approval's reason when there was one), `run_start` (the run id) and `note`
  (every system line: meter rows with lane, tokens, cost and elapsed;
  failures; automatic approvals; task endings).
- `area: "run"`: the run's milestones, `run`, `verdict` (approve/revise with
  its summary), `paused` (reason and message), `done` (branch), `failed`.
- `area: "lead"`: `tool` (each lead tool line, clipped), `question` (what
  the lead asked and its choices).
- `area: "config"`: `saved` (the summary `/model`, `/mode`, `/yolo` and the
  rest print).
- `area: "remote"`: `paired`, `send_failed`, `thread_gone`, `topic_made`,
  `topic_failed`.

The file is rotated to `debug.log.1` once it passes 1 MB, and a log that
cannot be written never fails onerig. `/debuglog [<n>]` shows the newest lines
in the chat; `onerig run` keeps its own per-run log in the run directory
instead.

### Tokens, cost and a cost brake

The panel, the dashboard and `--plain` show each run's tokens and its
known cost, read from what each harness reports (Claude Code's cost is the
list price, so on a subscription it is what the work would cost, not what
is billed). For a lane whose harness reports tokens but no cost, give its
price per million tokens:

```toml
[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"
price = { input = 0.27, output = 1.10, cache_read = 0.07 }
```

With quota reports from Claude Code and Antigravity, `[policy] routing`
chooses worker lanes by quota instead of chain order: `"smart"` spends the
lane whose window resets soonest, `"pace"` the one with the most left per
hour until its reset. The default `"order"` keeps chain order.

`[run] max_cost_usd = 5.0` pauses a run before its next job once the known
cost reaches $5; `onerig resume` (or `/go`) allows another $5. Jobs whose
cost is unknown do not count toward the limit, and the pause says how many
there were.

A lane can have a budget of its own, in dollars or in tokens, for a `day`, a
`week` or a `month` (30 days):

```toml
[lanes.opus]
harness = "claude"
model = "opus"
budget = { usd = 5, per = "day" }        # or { tokens = 2000000, per = "week" }
```

or, from the screen or the phone, `/settings lanes.opus.budget usd=5 per=day`.

Once the jobs onerig ran on the lane reach the budget, the lane counts as out
of quota: the worker, planner, reviewer or lead chain goes on with its next
lane, and a run with no lane left pauses until the budget is back. Other lanes
on the same login go on. The period starts with the lane's first job after the
last period ended. The budget is checked before a job and a running job is
never cut short, so the job that reaches the limit can go over it. Tokens count
every kind, cache reads included, as `[lead] token_cap` does; dollars need a
harness that reports a cost or a `price`, and onerig warns when a lane has
neither. The panel, `/usage` and `onerig doctor` show what is spent and when it
starts again. What you do in `onerig raw` is not counted.

### Revisions continue the worker's own session

When the reviewer asks for changes, or the check fails, and the next attempt
runs on the same lane, the worker continues its own harness session
(`claude --resume`, `codex exec resume`, `opencode --session`,
`pi --session`) and gets only the requested changes, so it keeps what it
already read and the vendor's prompt cache. A move to another lane, a quota
or a pause starts cold with the full hand-over. For this, Claude Code, Codex
and pi now save worker sessions in their own stores (planner and reviewer
sessions stay unsaved); runs in a plain folder never do. Set
`[run] resume_sessions = false` to turn it off.

### What each harness can do

| Harness | Leads in its own screen | Leads in the chat screen | Plans and reviews | Works |
|---|---|---|---|---|
| Claude Code (`claude`) | yes | yes | yes | yes |
| Codex (`codex`) | yes | yes | yes | yes |
| OpenCode (`opencode`) | yes | yes | yes | yes |
| Antigravity (`agy`) | yes, not tried yet | no | in `direct` mode | yes |
| GitHub Copilot (`copilot`) | no | yes | yes | yes |
| Any tool (`command`) | no | no | yes | yes |
| pi, Cline, goose, Freehand | no | no | no | yes |
| Hermes Agent (`hermes`) | no | no | no | not yet |

- **Claude Code** plans (`opus` by default), reviews, or works through `claude -p` on your own login.
  Its jobs see what your own sessions see, with your hooks off: your and the
  project's `CLAUDE.md`, the project's `AGENTS.md` (which Claude Code does not
  read itself) and your skills and plugins. Workers and the lead also load
  your MCP servers and may call their tools; planner and reviewer do not.
- **DeepSeek / OpenAI (`codex`)** runs through `codex exec` with its own
  `CODEX_HOME`, so your `~/.codex` and its login are left alone (`provider = "deepseek"`
  reads `DEEPSEEK_API_KEY`; `provider = "openai"` uses your OpenAI Codex sign-in).
- **OpenCode (`opencode`)** drives OpenCode Go or configured providers via
  `opencode run --format json --archived --standalone -m <provider/model>`
  (for example `opencode-go/deepseek-v4.1-flash` or `opencode-go/deepseek-v4-pro`)
  with live `/model` discovery from `opencode models`.
- **Antigravity (`agy`)** is a manual lane by default: onerig writes the
  hand-over, pauses and tells you how to continue in `agy`, then reviews what
  you did after `/go` or `onerig resume`.
- **pi (`pi`)** drives the [pi](https://pi.dev/) coding agent against any
  OpenAI-compatible endpoint, such as
  [m365-copilot-proxy](https://github.com/cramt/m365-copilot-proxy) for
  Microsoft 365 Copilot. It is a worker only, with file tools and no shell:

  ```toml
  [lanes.m365]
  harness = "pi"
  model = "gpt-5.5-think-deeper"
  base_url = "http://127.0.0.1:4141/v1"
  accept_vendor_terms_risk = true
  ```

  onerig neither starts the proxy nor sees its sign-in. Routing work through a
  work account's Copilot with an unofficial proxy may be against your
  employer's policy or Microsoft's terms, hence the explicit flag.
- **GitHub Copilot (`copilot`)** drives the
  [GitHub Copilot CLI](https://docs.github.com/copilot/concepts/agents/about-copilot-cli)
  with `copilot --output-format json`, the prompt on stdin, and the CLI's
  own login. Planner and reviewer lanes are read-only (no shell, writes or
  URLs); a worker gets every tool; a non-yolo lead reads, runs the same five
  read-only git commands Claude Code gets, and uses onerig's MCP tools, and
  a `yolo` lead may run anything. `model = "auto"` lets Copilot pick, and
  `effort` becomes `--reasoning-effort`:

  ```toml
  [lanes.copilot]
  harness = "copilot"
  model = "auto"
  effort = "high"
  ```

  Each run's own tokens are read from `--usage-output-file`, so a resumed
  session is not billed twice; no USD cost is reported, so use `price` to
  price it. `/model` offers Copilot from a static list (`auto` first), not a
  live one; a plan with only Copilot Fusion runs `auto`, and an explicit
  model it lacks is refused by the CLI. Accounts, BYOK/gateway lanes and
  quota probes are not there yet (`docs/designs/copilot/design_draft.md`).
- **Freehand (`freehand`)** drives
  [Freehand](https://github.com/microsoft/FreeHand) with
  `freehand -p - --json`, the prompt on stdin, and `--resume` for a kept
  session. One `bash` tool and a context the model edits itself, so it is a
  **worker only**: it answers in prose, and the planner and the reviewer need a
  schema. Its `--json` stream gives onerig the text as deltas, every `bash` call
  as a tool line, and the run's own tokens and dollars, so the meter row shows
  a real price. A `base_url` means an OpenAI-compatible endpoint
  (`--provider openai-chat … --api-key-env OPENAI_API_KEY`):

  ```toml
  [lanes.freehand]
  harness = "freehand"
  model = "gpt-5-codex"
  effort = "high"
  ```

  Freehand is Python and runs on macOS, Linux and WSL; on Windows use WSL
  (`pip3 install --user freehand-ai`). No `/raw`, no `onerig login`, no quota
  probe, and not on the `/model` screen (`docs/designs/freehand/design_draft.md`).
- **Cline (`cline`)** drives the [Cline CLI](https://github.com/cline/cline)
  (3.0 or newer, `npm install -g cline`) with `cline --json --yolo` and the
  prompt on stdin. It is a **worker only**: it answers in prose, and its plan
  mode can still run commands that write files. `model` is Cline's provider, a
  slash and the model:

  ```toml
  [lanes.cline]
  harness = "cline"
  model = "openrouter/google/gemini-3-pro"
  effort = "high"          # low, medium, high or xhigh
  account = "work"         # optional: a login folder of its own
  ```

  Sign in with `cline auth`, or with `onerig login <lane>` for a lane with an
  `account`. Without an `account`, a job changes the provider and model your
  own `cline` starts with next, because Cline remembers the last ones it ran.
  Every job is a new conversation; there is no quota probe, no `base_url`, and
  it is not on the `/model` screen (`docs/designs/cline/design_draft.md`).
- **goose (`goose`)** drives the [goose CLI](https://github.com/aaif-goose/goose)
  (1.64 or newer; macOS, Linux and Windows) with
  `goose run -i - -q --output-format stream-json` and the prompt on stdin. It is
  a **worker only**: it answers in prose, and it has no read-only mode. `model`
  is goose's provider, a slash and the model:

  ```toml
  [lanes.goose]
  harness = "goose"
  model = "openrouter/google/gemini-3-pro"
  effort = "high"          # low, medium, high, xhigh or max
  account = "work"         # optional: a goose folder of its own
  ```

  Sign in with `goose configure`, or with `onerig login <lane>` for a lane with
  an `account`; that folder keeps its keys in a file, not in the system keyring.
  A retry continues the same goose session. A job runs in goose's `auto` mode
  with the extensions and skills of your own goose. On Windows goose's shell is
  `cmd.exe`, which takes no command with a line break; set
  `GOOSE_SHELL=powershell` to change it. There is no quota probe and no
  `base_url`, and it is not on the `/model` screen
  (`docs/designs/goose/design_draft.md`).
- **Hermes Agent (`hermes`)** drives
  [Hermes Agent](https://github.com/NousResearch/hermes-agent) with the
  provider and keys it already has, through
  `hermes chat --oneshot --query-file - --format stream-json --ignore-rules
  --source tool -t terminal,file -m <model>`. It is a worker only, with the
  terminal and file toolsets (no memory, delegation, web or messaging), and
  your `SOUL.md`, memory and skills are left out of its jobs. There is no
  `--yolo`: Hermes keeps asking before dangerous commands, and with no one
  to answer, such a command is expected to be refused or to stall until
  onerig's idle limit ends the job (onerig's command guard does not exist on
  Windows, and Hermes may run the turn outside onerig's process):

  ```toml
  [lanes.hermes]
  harness = "hermes"
  model = "deepseek-v4-flash"
  ```

  **onerig does not run Hermes lanes yet**: a lane like this one stops the
  run with a message. A Hermes chat may hand its turn to Hermes's gateway,
  which onerig cannot stop when it stops the CLI, so a timed-out job could
  keep editing the worktree. The refusal is lifted once a capture on a real
  Hermes shows that stopping the CLI stops the turn
  (`docs/designs/hermes/design_draft.md` section 3.10). The adapter is built
  from Hermes's documented stream and hand-written test data. No `/model`,
  accounts, gateway, quota or `/raw` for it yet.

### A warning about `agy` in `direct` mode

Google's Antigravity terms and FAQ treat driving `agy` from another agent or
orchestrator on a consumer (Google AI Pro) sign-in as a breach that can lead to
account suspension. `mode = "direct"` does exactly that, so it is off by
default and needs `accept_vendor_terms_risk = true` on the lane. Use it only if
you accept that risk for your own account.

## Commands

```text
onerig                     open the interactive chat screen
onerig --continue          reopen the latest chat session in this repository
onerig run "<goal>"        start a run in the current repository, on the branch
                           that is checked out (--branch <name> for another)
onerig resume [<run id>]   continue the latest (or the given) unfinished run
onerig resume --all        resume every paused or interrupted run of this folder in turn
onerig lead [<lane>]       open the lead in the own screen of Claude Code, Codex, OpenCode
                           or Antigravity (needs a terminal)
onerig runs [--all]        list paused or interrupted runs (or every run): id, status, task, age, goal
onerig search <query>      search sessions and runs literally (never regex); --read <session|run>
                           --id <id> reads a bounded record range; --json prints JSON
onerig clean [--yes]       remove the worktrees finished runs left behind; shows first what goes and
                           what stays, and why; every branch stays
onerig doctor              check every lane and whether its CLI is out of date; makes no model call
onerig login <lane>        sign one lane's own account in with its harness's login (needs a terminal)
onerig undo                in a folder that is not a git repository, put back
                           the files its latest run changed
```

Inside interactive chat:

- Type freely: in lead mode the lead answers or hands work to the workers; in
  pipeline mode you talk with the planner until it proposes a plan.
  `Shift+Enter` (or `Ctrl+Enter`, `Option/Alt+Enter`, and `Ctrl+J` on a
  terminal that cannot tell Shift+Enter from Enter) starts a new line in the
  message, and so does a line ending in a single `\`; `Enter` sends it. A
  terminal that speaks the kitty keyboard protocol (iTerm2 3.5+, Ghostty,
  WezTerm, kitty, VS Code) reports Shift+Enter apart from Enter once onerig
  asks; one that cannot sends Option+Enter as Esc+Enter, which onerig reads
  as a new line too.
  The input edits like a shell prompt: Ctrl/Alt (Option on macOS)/Cmd with
  Left/Right jump a word, Shift with the arrows or Home/End selects, typing
  or Backspace replaces the selection, Ctrl/Alt Backspace/Delete and Ctrl+W
  remove a word, Ctrl+U clears to the start of the line, Ctrl+A/E go to the
  line's ends. Text pastes whole, newlines included; long pastes (6+ lines or
  over 400 characters) collapse to a `[Pasted text #1 +N lines]` token that
  Backspace removes whole and Enter sends in full. On macOS the Option
  chords work whichever way the terminal sends them: iTerm2's natural
  editing and Terminal.app's Option-as-Esc+ deliver Option+Left/Right as
  `Esc b`/`Esc f` or as an Esc-prefixed arrow, and onerig reads both as a
  word jump instead of typing their letters; Option+Delete deletes the
  word before, `Esc d` the word after.
- A message sent while the tab is already working is never refused: it is
  shown and recorded at once, a running lead gets it with its next tool
  result (`owner_steer`) so it can change course mid-turn, and words the
  lead never saw (or messages sent while a run or a planner turn works)
  go as the next message the moment the tab is free. Slash commands that
  need an idle tab still wait for one, and `/btw` asks meanwhile without
  steering.
- `/queue <message>` lines up work for later without touching what runs now:
  each queued message gets a turn of its own, in order, when the tab is free.
  `/queue` lists them and `/queue clear` drops them, as `/stop` does. The queue
  waits while a plan waits for `/go`, and after a failure or a pause until the
  next work ends well. It is not kept when onerig closes, so `/update` waits for
  it.
- An image on the clipboard pastes as a reference: `Ctrl+V` (or `Alt+V`
  where the terminal keeps Ctrl+V for itself) attaches the picture; it
  shows as `[image 1]` in the input and the sent message names the saved
  file (under `<repo>/.onerig/attachments/<session>/`, never committed) so
  the agent can open it. Pasting an image file's path (a file dragged into
  the terminal) attaches that file too; PNG, JPEG, GIF and WebP up to 10 MB.
- `/mode [lead|pipeline]` shows or switches the mode.
- `/yolo [on|off]` shows or switches whether the lead may run any command
  (merge and push included) or only read-only git.
- `/settings` lists the plain settings with their values: attempts, time-outs,
  the check command, the cost limit, the lead's limits, memory, routing, the
  worktree commands and the mouse. `/settings <key>` shows one and
  `/settings <key> <value>` saves it; `default` as the value takes the key out
  of the file. A value the file could not hold is refused with the reason, and
  so is a change while another tab works; `/config undo` takes back a saved
  one. `/settings lanes.<lane>` lists what a lane has of its own: `budget`,
  `price`, `idle_timeout`, `account`, `base_url`, `quota_group`, `bin`, and a
  `command` lane's `command`, `probe` and signs, each where its harness takes
  it. A budget and a price are written as words, and a quote keeps a text with
  spaces together:

  ```text
  /settings lanes.deepseek.budget usd=5 per=day
  /settings lanes.deepseek.price input=0.3 output=1.2 cache_read=0.03
  /settings lanes.mine.quota_signs "rate limit" 429
  ```

  A lane's harness and model, the chains and the profiles keep their own
  commands. A session with models of its own takes a lane's new budget, idle
  limit and price, and keeps the program, address and account it was saved with.
- `/go` approves a waiting plan (or resumes a paused run). A plan needs no
  `/go` when `[lead] yolo` is on, or in a tab answering another project's
  `ask_project`: it starts by itself and the transcript says why.
- `@<lane> <task>` runs a single owner task directly on that worker lane.
- `/btw <question>` asks the planner a side question while a run is working.
- `/model` opens the harness-first modal picker (`Role -> Harness -> Model`)
  over planner, reviewer, worker and lead, lead taking only claude, codex,
  opencode or copilot. After the model, claude, copilot and OpenAI codex
  lanes get an effort step: claude `low`..`max` plus an `ultracode` row
  (`u` or Enter on that row toggles it),
  copilot `default` plus `low`..`max`, codex `default` plus the levels the
  model takes (`low`, `medium`, `high` when unknown). It also
  offers Codex (`openai` / `deepseek`), Antigravity (`handover` / `direct`),
  OpenCode groups, and ordered fail-over chains. Press `s` in Roles to switch
  between `default config` (`config.toml`) and `this session`
  (`.onerig/sessions/<id>/models.toml`), or `r` to reset session overrides.
  Claude's model step reads the catalog Claude Code caches and names what
  each alias picks (`opus  (Opus 5.5 · claude-opus-5-5)`), then lists the
  concrete ids. A lane named after its harness (`claude`, `claude-opus`,
  `codex-gpt`) is renamed to its new harness and model family when you
  point it elsewhere (`codex-gpt`, or `codex-gpt-2` when that name is
  taken), and its role chains follow; names you chose yourself (`plan`,
  `work1`) stay.
- Tabs: each tab is its own session, and tabs work at the same time.
  `/new` (or `Ctrl-T`) opens one, `Ctrl-N` / `Ctrl-P` or `/tab <n>` switch,
  `/close` closes the current one, and `/sessions` reopens an earlier session
  of the current tab's folder in a tab (see Projects below). The list shows
  each session as `2026-12-15 10:12  #ab12  title`, where `#ab12` is its short
  code. `/resume <id|code|title>` opens one directly: the id or a piece of it
  (`20261215-1012`), the short code with or without `#`, or the title (an
  exact one first, then a piece of it); when more than one matches, onerig
  says how many and opens the list, and a bare `/resume` is `/sessions`.
- `/copy [<n>|all]` puts the conversation on the clipboard (the last 30
  lines by default) through `clip` on Windows, `pbcopy` on macOS and the
  OSC 52 escape elsewhere, so a long transcript can leave the terminal
  without dragging the mouse over it.
- `/lanes` prints every lane whole: its name, harness, model and state, then
  the three role chains. The panel has no room for that and ends in `…`.
- `Ctrl+K` opens the command palette: every command with its usage and
  description, searched by either, arrows to choose, Enter to run the
  highlighted one (it lands in the input line, or runs at once when it takes
  no argument), and Esc to close. `Ctrl+P` stays the previous tab.
- `/scroll [<n>|all]` leaves the alternate screen just long enough to print the
  conversation into the terminal's own buffer, so its search (`Cmd+F`), tmux
  copy mode and any other native tool can reach it; onerig comes back at once
  and the printed lines stay in the scrollback behind the screen.
- Every finished job leaves one meter row (`⏱ worker w1 · ctx 14.6k · in 8.1k
  out 1.2k (cache 6.0k read) · $0.04 · 12.4s`), so the context a request
  carried, what it cost and how long it took are visible turn by turn.
- `/rewind [<task>] [yes] [--force]` takes the run back to before a task: it
  prints what that would drop (the commits, their titles, and any worktree
  change that would be lost) and does nothing until `/rewind <task> yes`.
  Afterwards the run is paused at that task and `/go` continues from there.
  A dirty worktree is refused unless `--force`, which discards it, but never
  an ignored file. It drops only the run's own commits: when you committed
  something on top, or the checkout is on another branch, it is refused.
- `/corrections [<task>]` shows what the reviewer said after each attempt of the
  latest run (the verdict, its summary, and every issue it named with its file),
  which is what you want before a second `/go` or a `/rewind`.
- `/diff [<task>]` shows what the run changed: the worktree's changes against
  the current task's base (stat, then the patch with new files, cut at 200
  lines), or one committed task's patch when you name it. It stages nothing.
- `/export [<path>]` writes this conversation as Markdown, by default to
  `<repo>/.onerig/exports/<session id>.md`, and names the file it wrote.
- `/debuglog [<n>]` prints the path of onerig's own debug log and its newest
  `n` lines (10 by default, at most 40).
- When a turn or a delegated task ends, onerig rings the terminal bell once
  and keeps a `●` on that tab's label until you visit it, so work that
  finishes while you are looking at another tab (or at the phone) is not
  missed.
- The tab bar at the top takes the mouse: click a tab to switch to it, its
  `×` to close it, or `+ New` to open one; the wheel scrolls the conversation.
  `/mouse` turns clicks off and on, and `[ui] mouse = false` in `config.toml`
  starts with them off. While clicks are on, drag over the conversation to
  select text: the selection is drawn reversed and copied to the clipboard
  when the button is released (hold Shift, or Option in iTerm2 and Fn in macOS
  Terminal, for the terminal's own selection instead). The highlight is
  kept on the conversation's own rows, so it stays on its text when the
  wheel or PgUp/PgDn scrolls the view, and a drag held past the top or
  bottom edge scrolls the conversation a row at a time and grows the
  selection with it, so a whole long answer can be picked in one drag.
- `/update` installs a newer onerig and reopens your tabs, with `cargo install`
  or, for a [downloaded](#install) one, from the newest GitHub Release; the
  banner says when one is out (set `ONERIG_NO_UPDATE_CHECK=1` to turn the daily
  check off).
- Typing `/` opens an interactive command menu (`Tab` fills, `Enter` runs).
- `/memory` shows the project memory (`.onerig/memory.md`): onerig adds a
  short entry after each finished run, `/memory add <text>` adds a note,
  `/memory edit` opens it in your editor, and the planner reads it.
- `/raw [<lane>]` opens that lane's own harness screen (Claude Code, Codex,
  OpenCode, Copilot, Cline, goose, pi, Antigravity) in the run's worktree with the hand-over as its
  first message; quit it to come back. `onerig raw` does the same from the
  shell.
  With [copass](https://github.com/NecmiKural/copass) installed, `/raw --copass`
  (or `[raw] handover = "copass"`) lets copass start the agent with its own
  hand-over, built from the last worker's session log.
- `/stop` (or `Ctrl-C`) stops the current action; `/quit` (or `Ctrl-D`) exits
  every tab.

### Projects

Register a repository once under a short name, then open sessions in it from
any onerig screen, whichever folder you started onerig in:

```text
/project                          list the projects; the current tab's is marked
/project add pms ~/work/pms       register a folder (a folder inside a repository
                                  registers the repository's top folder)
/project add pms                  register the current tab's folder
/project pms [<title>]            open a new tab working in pms's folder
/project rename pms pms_backend
/project remove pms_backend       forget the name; its sessions stay in its folder
```

A project tab's planner, lead and workers work in the project's folder, with
this screen's configuration. `/new` from a project tab opens
another tab in the same project, `/sessions` there lists that project's
sessions, the tab bar shows `<project>·<title>`, and `/update` reopens project
tabs in their folders. Names ignore case (`/project PMS` finds `pms`). The list
is `projects.toml` beside the global `config.toml`: the commands write it, and
you can edit it by hand:

```toml
[projects]
pms = "/Users/me/work/pms"
```

To open a new tab in the folder you started onerig in from a project tab,
register that folder too. The phone takes the same commands (see below).

In a terminal, `run` and `resume` show a live screen with the tasks, the lanes
and the activity; `q` stops the run so that `resume` can continue it later.
`--plain` prints one line per event instead. Exit codes: 0 done, 1 failed,
2 usage or configuration error, 3 paused.

## Remote control from your phone (Telegram)

While the chat screen runs, you can follow and steer it from Telegram:

1. Create a bot with BotFather (`/newbot`) and start onerig with its token in
   `ONERIG_TELEGRAM_TOKEN`. onerig reads the token once, removes it from its
   own environment so no harness or check can inherit it, and never writes it
   anywhere.

   Because it is read only at start, a running onerig must be restarted to
   pick it up. To keep the token out of your shell history, store it once in
   the macOS Keychain and start onerig through a small function in
   `~/.zshrc`:

   ```bash
   security add-generic-password -a "$USER" -s onerig-telegram -w
   onerig-remote() { ONERIG_TELEGRAM_TOKEN="$(security find-generic-password -s onerig-telegram -w)" onerig "$@"; }
   ```

   Then start it with `onerig-remote` instead of `onerig`. On Linux,
   `secret-tool store --label=onerig-telegram service onerig-telegram` stores
   it and `secret-tool lookup service onerig-telegram` reads it back.

   On Windows, store it once with PowerShell's SecretManagement module.
   `Set-Secret` asks for the token; the vault asks for a password of its own
   when you create it and again whenever it has locked itself (after 15
   minutes by default):

   ```powershell
   Install-Module Microsoft.PowerShell.SecretManagement, Microsoft.PowerShell.SecretStore -Scope CurrentUser
   Register-SecretVault -Name onerig -ModuleName Microsoft.PowerShell.SecretStore -DefaultVault
   Set-Secret -Name onerig-telegram
   ```

   Then add this function to your PowerShell profile (`notepad $PROFILE`).
   PowerShell keeps `$env:` values for the rest of the session, so the
   function removes the token again when onerig exits:

   ```powershell
   function onerig-remote {
       $env:ONERIG_TELEGRAM_TOKEN = Get-Secret -Name onerig-telegram -AsPlainText
       try { onerig @args } finally { Remove-Item Env:ONERIG_TELEGRAM_TOKEN -ErrorAction SilentlyContinue }
   }
   ```
2. Type `/remote pair` in a tab, then send `/pair <code>` to your bot from a
   private chat within five minutes. Your chat is saved in `remote.toml`
   beside the global configuration; a project's own configuration cannot set
   it.
3. From the phone: plain text goes to the lead (the planner in pipeline
   mode); `/go <id>` approves the
   plan whose id the phone was sent; `/stop`, `/btw <question>`, `/status`
   and `/tab <n>` work as on the screen. `/diff [<task>]` names the files the
   run changed with their line counts, and `/usage` gives the tokens, the cost
   and what is left on each lane. `/queue <message>` lines up work as on the
   screen, and `/mute [<n>m|<n>h|<n>d|off]` lets this tab's messages come
   without a sound for a while. `/help` lists the commands, `/new`
   `/resume <id>` open a tab, `/model` (`[default|session]`, `/model reset`) and
   `/profile` change role models or profiles, `/project` lists the registered
   projects with a button for each, `/project <name> [<title>]` opens a tab in
   one and `/project add|rename|remove` edit the list as on the screen (`/new`
   and `/resume` sent to a project tab stay in its project, and `/status`
   names each tab's project), `/mode` shows or switches lead
   and pipeline mode (`/config undo` on the screen reverts default saves),
   `/settings` lists and changes the other settings,
   and `/update` asks first, then installs and
   restarts. Choices come as buttons in the bot's chat: picking a role under
   `/model` opens its ordered fail-over chain, where each slot can be edited,
   moved up or down, or removed (as long as another active lane stays in the
   chain; screen-only lanes in a multi-lane chain still offer reorder and
   remove buttons), and `+ add fallback` appends a secondary provider and
   model. After saving, the updated chain is shown again. Typed forms accept
   `/model [default|session] <role> [<n>|add] <harness> ...` (omitting `<n>`
   edits slot 1) and `/model [default|session] <role> <n> up|down|remove`.
   `/model <role> [<n>|add] codex openai <model> <effort|default>` sets an
   OpenAI codex lane's effort, and `/model <role> [<n>|add] claude <model>`
   offers its five efforts plus an `ultracode` on/off button
   (`<model> <effort> [ultracode|no-ultracode]` saves it; a bare effort word
   keeps the targeted lane's current toggle, and adding a fallback starts with
   `ultracode` off).
   `@<lane> <task>` works only for the lanes you open with
   `/remote lanes <lane>…` in a tab, for Telegram and the web page alike;
   `/remote lanes none` closes them. The phone cannot change that list. In
   `remote.toml` it is `[telegram] lanes` and `[web] lanes`.

When the lead asks the owner a question (`ask_owner`) and names choices, the
phone gets the same prompt with one button per choice: a tap answers the
question with the choice's own words, exactly as typing them would, and the
buttons stop working once the question is answered (in the terminal too).
In the terminal the question opens as a chooser over the conversation:
Up/Down pick a row, a digit takes that choice, Enter answers the
highlighted choice (or the last `✎ Type your own answer…` row), typing any
other letter starts the owner's own answer in the input box, Esc from
typing walks back to the chooser and Esc there declines the question.

Only your private chat is answered; everything else is ignored and counted
(`/remote` shows it). The phone gets the planner's answers and the lead's,
whole proposals, a run's milestones and every delegated task's end
(`lead → task T4 committed … · review approve`, or `paused (no_lane)`), and a
turn that ends without a word still says it ended (`lead finished its turn
with no message`); a failed turn names its own timeout (`lead turn failed:
still running after 2h`, `planner turn failed: no output for 6 min`). A photo
or image file (PNG, JPEG, GIF or WebP, up to 10 MB, with or without a caption)
is saved with the session and attached to the message. Never
patches, tool steps or logs. onerig opens no
port: it polls Telegram outward. `/remote off` stops it until onerig
restarts; `/remote unpair` forgets the phone.

While a tab works (a lead or planner turn, a run), the chat also shows
Telegram's *typing…* indicator, renewed every four seconds until the tab
stops. It keeps one progress message that is edited in place: `⏳ Working`, then
which minute the work is in (`under a minute` first, then whole minutes such as
`24 min`, so the message changes at most once a minute), then the lead's latest
tool call when there is one (such as `ask_project PMS`), else the busy label
(`lead`, `planner`, `run`, `btw`). It is removed when the tab stops working. That
message and the steps on the way (a run's start, the reviewer's verdict, a
delegated task's commit) arrive without a sound; an answer, a question, a plan
to approve, a pause, a failure and a finished run ring. A reply longer than one
Telegram message is split at line boundaries and each part ends with its
number, such as `(1/3)`, `(2/3)` and `(3/3)`, so a long answer stays in order.

### One topic, one session

`/remote topics on` turns on topics in the bot's chat (Threaded Mode in
BotFather does the same). Each topic is then one session: start a topic, or
write a session message under "All Messages", which opens and maps a topic
("session N") and a tab on the screen on demand. Global/control commands in
an unmapped or implicit topic (`/help`, `/status`, `/pair`, `/tab`, bare
`/resume`, `/profile`, `/project` and its `add`, `rename` and `remove`, `/mode`,
`/update`, `/model`, `/model reset`) answer without opening an empty session
tab, while `/new`, `/project <name>` and `/resume <id>` claim the topic
directly. Inside a mapped topic, `/model` defaults to `this session`
(saved independently per topic in `models.toml` even while other tabs work);
outside mapped topics it defaults to `default config`. Writing in the topic of
a session that is closed opens it again with its overrides intact, in its own
folder when it is a registered project's session (a topic of a folder that is
neither onerig's nor registered answers that it belongs to another folder); `/tab` is
refused in a topic, since the topic is the tab. Each tab answers in its own
topic, so you can switch topics to talk to different tabs. When you delete a
topic, its tab's next message comes outside topics with a note, and
`/resume <id>` gives the session a new topic. `/new` opens a tab with a topic
of its own and answers with the topic's link; `/resume <id>` links the topic
the session already has, or makes one named after the session. Which topic
belongs to which session is kept in `remote-topics.json` beside
`remote.toml`; pairing again or `/remote unpair` forgets it.
`/remote topics off` goes back to one chat.

### Or a page on your own network (Tailscale)

Without Telegram, the chat screen can serve a small page that your phone
opens over Tailscale (or on the same computer). In a tab, name your computer's
Tailscale address (`tailscale ip -4` prints it) and a free port, and the name
you open it by, if any:

```text
/remote web 100.101.102.103:8765 mybox.tailnet.ts.net
```

The page is on at once and after every restart; `/remote web off` ends that.
It is kept in `remote.toml`:

```toml
[web]
listen = "100.101.102.103:8765"        # your computer's Tailscale address
host_names = ["mybox.tailnet.ts.net"]  # optional
lanes = []
```

Only loopback and Tailscale addresses are accepted. Type `/remote pair web`
in a tab, open `http://100.101.102.103:8765` on the phone and enter the code
within five minutes; the phone keeps a session for 30 days, and
`/remote unpair web` ends every session. The page takes the same commands as
the bot. Both can run at once.

The paired page opens **Village**. Each open chat tab has a house, signed
with its project (or its folder's name) and its title. Choose
**New session** to open another one. Use **List** to see every tab at once.
The map shows four houses per area, with gardens on unused plots. It is
always night there: a lit window means an agent is working inside.

![The web page: the village at night, the selected session, its feed and the prompt](docs/assets/village-1280.png)

The page is made for the keyboard, and each button shows its key: `1` to `9`
select a session, `m` goes to the message, `/` starts a command, `t` makes the
session the target, `d` opens the diff, `s` the settings, `n` a new session and
`v` switches map and list; `Esc` leaves a field or closes a dialog. **Approve
plan** and **Stop** have no key, so a stray one cannot start or end work.

- Select a house to inspect its mode, assigned roles, last selected lane,
  task progress and any question or plan. **Needs you** gathers questions,
  plans, paused runs and failures across the open tabs.
- Choose **Make remote target** to send commands to the selected tab. This
  also changes the destination for Telegram outside topics. Inspecting a
  house alone leaves the target unchanged.
- **Diff** shows what the selected session's run changed, as `/diff` does: the
  task in progress or one committed task, up to 5,000 lines. Under the
  progress bar are the tokens and cost of the run and of the session.
- **Image** beside the message (or a paste) attaches PNG, JPEG, GIF or WebP
  images up to 10 MB each. They are saved with the session, as an image pasted
  in the terminal is.
- **Settings** has the `/settings` list as a form, with each lane's own
  settings folded under its name. A change is saved at once,
  and what onerig answered is shown above the form.
- **Remote feed** is shared across target changes. It shows the server's
  recent remote output. A paired device can also read session titles,
  task summaries, questions, plans, role names, diffs and settings across all
  open tabs, and it can change the settings, among them the commands that run
  on your computer (`run.check`, `worktree.on_create`). Pair only devices you
  trust.

In lead mode the lead in each house coordinates that session's workers.
The village has no separate model, and closing the page leaves the terminal
and the work running.

To reach the page from another computer without a Tailscale account, bind
loopback (`listen = "127.0.0.1:8765"`) and tunnel the port with
[tailcat](https://github.com/tailscale/tailcat): run `tailcat serve 8765` on
the machine running onerig (use `tailcat genkey` and `--allow` for a saved,
restricted address) and `tailcat forward <address> 8765:8765` on the other
computer, then open `http://127.0.0.1:8765`. Keep the same local port on both
ends (`tailcat browse` picks a random port, which fails the `Host` check).
Because `tailcat` has no mobile VPN app, phones still need Tailscale or the
Telegram bot.

### Or a window on your desktop

`desktop/` holds a native window for the same sessions, drawn on the GPU with
[Rune](https://github.com/anomalyco/rune). It is new and has been tried on
Windows only. [Download it](#install), or build it from a checkout of this
repository (Rust 1.99.1 or later; the first build downloads about 350 MB) with
`cargo install --path desktop --locked`:

```text
onerig-desktop 127.0.0.1:8765
```

![The desktop window: sessions on the left, the feed and the prompt, the agents on the right](docs/assets/desktop-1240.png)

Give it the `listen` address of the `[web]` table above; without one it tries
`127.0.0.1:8765`. Type `/remote pair web` in onerig, then the code in the window.
The system's credential store keeps the session, and `/remote unpair web` ends
it. The keys are the page's, with `j` and `k` for the session after and before,
and `[` and `]` for the tasks of a diff. The village map, images and the settings
form are on the page only. Closing the window leaves the work running.

## Working with copass

[copass](https://github.com/NecmiKural/copass) hands a coding session from one
agent to another. The two tools are independent: onerig never calls copass,
and copass reads onerig's run files (`.onerig/runs/<run id>/state.json` and
`plan.json`, a versioned format) through its own adapter. From a run's
worktree, `copass --from onerig --to codex` continues the current task in
another agent.

## Development

```text
cargo test --workspace
```

The design, including what is still open, is in
[`docs/designs/design_draft.md`](docs/designs/design_draft.md). The work in
progress and the next step are tracked in [`docs/STATUS.md`](docs/STATUS.md).

### CI, auto-merge and releases

Five workflows in `.github/workflows/`:

- `test.yml` runs `cargo fmt --check`, `cargo clippy -- -D warnings` and
  `cargo test --workspace` on Linux, macOS and Windows for every push to `main`
  and every pull request.
- `desktop.yml` runs the same three checks in `desktop/`, on the same systems,
  when the window or the examples it shares with onerig change. Neither a merge
  nor a release waits for it.
- `automerge.yml` merges a pull request from this repository (squash, branch
  deleted) as soon as `test` finishes green on it, then dispatches the release:
  a merge made with the workflow token starts no workflows of its own. A pull
  request from a fork is left for a person.
- `release.yml` runs after `test` finishes green on `main`: it bumps the patch
  version in `Cargo.toml` and the two `onerig-core` dependency pins, commits
  `chore: release X.Y.Z`, pushes, and runs `cargo publish --workspace`. A
  release commit is skipped, so the bump does not release again; it can also be
  run by hand with **Actions → release → Run workflow**.
- `packages.yml` is called by `release` after that. It builds onerig and the
  desktop window for macOS, Windows and Linux and puts them in a GitHub Release
  with checksums and notes. The notes are the messages of the `feat` and `fix`
  commits, so write those for the people who read them. If it fails, run it by
  hand with the `chore: release` commit. A pull request that changes the
  packaging only builds the packages.

One repository secret is needed: **`CARGO_REGISTRY_TOKEN`**, a crates.io API
token with publish scope for this workspace (Settings → Secrets and variables →
Actions → New repository secret).

## License

MIT
