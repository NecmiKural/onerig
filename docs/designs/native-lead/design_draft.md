# The lead in its harness's own screen (`onerig lead`)

2026-12-22, owner's request: herdr (`docs/designs/inspirations/herdr.md`) shows
each provider's own TUI instead of drawing one, "so our extra development and
maintenance load goes down". This step does the same for lead mode
(`docs/designs/lead/design_draft.md`).

## 1. The command

`onerig lead [<lane>]` opens the lead's harness in its own interactive screen,
in the checkout onerig was started in, with onerig's `delegate` and `wait`
tools. The owner talks to Claude Code, Codex, OpenCode or Antigravity directly;
onerig draws nothing.
Behind it the same `lead::Host` the chat screen uses runs the delegated tasks:
worker lanes, quota fail-over, the check, the review on another model, the
commit.

- Without a lane: the first lane of `roles.lead` whose harness has a lead screen
  (section 3).
- A named lane must exist, have a lead screen and not be `off`. An agy lane in
  `handover` mode, its default, opens: a person drives the screen. `roles.lead`
  refuses such a lane, so it opens by its name.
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
| Shell and edits | `[lead] yolo`, no prompts possible | The harness asks the owner as it normally does; OpenCode normally runs shell without asking, so there `yolo = false` makes it ask. Section 3 names what is allowed in advance. |
| `yolo = false` | The lead proposes a delegation in words | The harness asks before each `delegate` |
| Fail-over of the lead | Next lane of `roles.lead` | None: the owner sees the harness's own message and runs `onerig lead <lane>` |

## 3. Per harness

Each adapter's `lead_screen` builds the command from the session's folder, which
holds `mcp-client.json`, and `yolo`; Claude's also takes the checkout.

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
- **opencode**: `--standalone` and `OPENCODE_CONFIG_CONTENT`, because its screen
  takes no `--agent` and only a private server reads the variable. The role is
  the prompt of an agent `onerig`, named as `default_agent`, with the lane's
  model. `edit` and `task` are denied, `onerig_wait` is allowed, and
  `onerig_delegate` is allowed with yolo and asked without. OpenCode reads these
  rules after the owner's and the last match wins. So with yolo there is no rule
  for shell, which would override the owner's own denials. Without yolo every
  command is asked, one the owner denies included, except five read-only git
  commands. The server entry says `codemode: false`: 2.6.6 otherwise tells the
  model only that a namespace `onerig` exists, and its tools have to be searched
  for and called from a script. The chat screen's OpenCode lead gets the same
  key.
- **agy**: written from Google's documentation
  (<https://antigravity.google/docs/cli/reference>, `/docs/subagents`,
  `/docs/mcp`, `/docs/permissions`, `/docs/customization-discovery`), read on
  2026-12-22, and **not tried**: agy is not on this machine. `--add-dir <session
  folder>` makes the session's folder part of the workspace, and agy reads two
  files from its `.agents`: `agents/onerig.md`, a custom agent with the role,
  which `--agent onerig` selects, and `mcp_config.json` with onerig's server
  (960 s per call, both tools shown to the model at once). Nothing is written to
  the owner's `~/.gemini` or to a tracked file. `--settings <file>` adds the
  permission rules: `write_file(*)` denied, `mcp(onerig/wait)` allowed,
  `mcp(onerig/delegate)` allowed with yolo and asked without. The documentation
  says the flag overrides a key and not whether lists are joined, so the file
  carries the owner's own rules too; when their settings cannot be read there is
  no `--settings` and agy asks. Open until someone runs it: whether agy takes a
  folder inside the workspace as a workspace folder of its own, and whether its
  trust question covers that folder. onerig does not answer that question for
  the owner.
- **copilot**: not in this step; it is not on this machine. It answers with a
  sentence that names the harnesses that work, as every other harness does.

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

No test starts a real harness or reaches a network. By hand, on Windows with
OpenCode 2.6.6: the real `onerig lead` in a pseudo-terminal, a scripted model on
127.0.0.1 behind a gateway lane, and fake worker and reviewer lanes. The screen
starts on the agent `onerig`; the model gets `onerig_delegate` and `onerig_wait`
and no tool that edits; the task is committed and `wait` returns the commit and
the verdict. Without yolo OpenCode asks before `delegate` and before `git push`,
and not before `git status`.
