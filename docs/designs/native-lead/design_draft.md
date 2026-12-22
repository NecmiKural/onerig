# The lead in its harness's own screen (`onerig lead`)

2026-12-22, owner's request: herdr (`docs/designs/inspirations/herdr.md`) shows
each provider's own TUI instead of drawing one, "so our extra development and
maintenance load goes down". This step does the same for lead mode
(`docs/designs/lead/design_draft.md`).

## 1. The command

`onerig lead [<lane>]` opens the lead's harness in its own interactive screen,
in the checkout onerig was started in, with onerig's `delegate` and `wait`
tools. The owner talks to Claude Code or Codex directly; onerig draws nothing.
Behind it the same `lead::Host` the chat screen uses runs the delegated tasks:
worker lanes, quota fail-over, the check, the review on another model, the
commit.

- Without a lane: the first lane of `roles.lead` whose harness has a lead screen
  (section 3).
- A named lane must exist and have a lead screen. `mode` is a key of agy lanes
  only, so a claude or codex lane is never off or manual.
- `onerig` without a subcommand still opens the chat screen. Telegram and the
  web page live there, so the default does not change in this step.

## 2. Around the harness

1. Make a chat session (`SessionDir`) and hold its lock.
2. Start `Host` with the lanes runner, and write `mcp-client.json` with
   `onerig mcp --session <id> --native`.
3. Run the harness attached to the terminal with `raw::run_attached`.
4. When it ends and tasks are still queued or running, print their ids and that
   Ctrl-C stops them, then wait. A stopped run is paused; `onerig resume`
   continues it.
5. Write the runs to the session's transcript and their usage to the session's
   usage file, and print one line per finished task. The exit code is the
   harness's.

Host events wait in their channel until step 5: nothing may print over the
harness's screen.

What differs from the chat's lead:

| | Chat screen | Own screen |
|---|---|---|
| Tools | `delegate`, `wait`, `ask_owner`, `ask_project`, `list_projects` | `delegate`, `wait` (`--native`). The last three need the chat screen; the owner is here to be asked. |
| Delegations | `[lead] delegations` per owner message | No limit: onerig does not see where a message starts, and the owner can press Esc. `token_cap` counts the session's tasks; onerig does not see the lead's own tokens. |
| Shell and edits | `[lead] yolo`, no prompts possible | The harness asks the owner as it normally does. Read-only tools and five git commands are allowed in advance. |
| `yolo = false` | The lead proposes a delegation in words | The harness asks before each `delegate` |
| Fail-over of the lead | Next lane of `roles.lead` | None: the owner sees the harness's own message and runs `onerig lead <lane>` |

## 3. Per harness

`Claude::lead_screen` and `Codex::lead_screen` build the command from the
session's folder, which holds `mcp-client.json`, the checkout and `yolo`.

- **claude**: `--model`, `--effort`, `--append-system-prompt-file` with the role
  and the folder's `AGENTS.md`, as its lead jobs get (a file, because npm's
  `claude.cmd` cannot take a text of several lines), the lead's `--tools` plus
  `AskUserQuestion`, the read-only `--allowedTools` with `mcp__onerig__wait` and,
  with yolo, `mcp__onerig__delegate`, `--disallowedTools Agent Task`, and
  `--mcp-config`. No `-p`, no permission mode and no hooks setting: the owner's
  own apply.
- **codex**: `-c developer_instructions="<role>"` as one line of TOML, the MCP
  overrides with `enabled_tools = ["delegate","wait"]` and
  `default_tools_approval_mode` `approve` with yolo, `prompt` without,
  `--sandbox read-only`, `--model`, and the lane's effort. Checked with codex-cli
  0.179.0 and no model call: `codex debug prompt-input` shows the role, `codex
  mcp list` takes the values.
- **opencode, copilot**: not in this step. OpenCode's top level takes no
  `--agent`, and whether its own screen reads a role from the inline
  configuration was not checked; Copilot is not on this machine. Both answer
  with a sentence that names the harnesses that work.

The role is `LEAD_ROLE` followed by `NATIVE_NOTE`, which says that the owner is
reading this screen and is asked directly, and which tools are not there.

## 4. Inside herdr

Nothing to add. herdr names an agent from the processes in a pane, so a lead
opened with `onerig lead` shows up as Claude or Codex. Read in its source at
`fc0f99a`, not run: on Unix, workers lead their own process groups and do not
disturb that; on Windows herdr looks at every descendant of the pane's shell and
gives up when two agents are not in one chain, so the pane loses its label
while a worker runs.

## 5. Tests

- The arguments per harness, with and without yolo.
- `--native` lists `delegate` and `wait` only; without it all five.
- The lane choice: first usable, named, unknown, no lead screen.
- No delegation limit, and no `delegations_left` in the answer.
- End to end: the real `onerig lead` starts a stand-in harness; the test delegates
  one task over the real `onerig mcp --native` and lets the harness end while the
  task's check runs. onerig waits, the commit is there, the transcript names the run, and
  the exit code is the harness's.

No test starts a real harness or reaches a network.
