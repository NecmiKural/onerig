# What the terminal agents do for practical work

Notes of 2026-12-14, the owner's ask ("belki bunun gibi pratik işler için
şunlardan ilham alabiliriz"): what a set of proven terminal agents offer for
copying text out, finding things, reviewing a diff and coming back to a
session — and where onerig stands beside them.

Read at their current docs: `code.claude.com/docs/en/interactive-mode` and the
`claude-code` repository page, `opencode.ai/docs/keybinds` and `pi.dev/docs`,
`github.com/openai/codex` (its `docs/slash_commands.md` now only points at
`developers.openai.com/codex/cli/slash-commands`, which was not read),
`docs.github.com`'s Copilot CLI pages, `antigravity.google/docs/overview?tab=cli`
and its repository page, and `cline/cline`'s README and `apps/cli/README.md`.
Nothing was installed and no source was read; a key bound in a `keybinds`
document is a claim about that document, not a tested behaviour.

## 1. What each one offers

| Agent | The practical things |
|-------|----------------------|
| **Claude Code** | `[` writes the whole conversation into the terminal's **native scrollback**, so `Cmd+F`, tmux copy mode and any other native tool can search it; `/diff` shows the working tree's changes without leaving; `/export`-style copying of a page in the docs; `Esc Esc` rewinds a conversation; `Ctrl+O` toggles a fuller transcript (tool detail, timestamps, the model); `Ctrl+R` reverse-searches prompt history; `Ctrl+G` opens the draft in `$EDITOR`; `Ctrl+S` stashes the draft; `Ctrl+L` redraws a garbled screen; a vim mode with `yy` to yank a line. |
| **OpenCode** | A `keybinds` file with a name for every action: `messages_copy` (`<leader>y`), `session_copy`, `session_export` (`<leader>x`), `command_list` on `Ctrl+P` (one palette for commands, sessions and models), `messages_first` / `messages_last` on `Ctrl+G` / `Ctrl+Alt+G` and `Home` / `End`, half-page `Ctrl+Alt+U` / `Ctrl+Alt+D`, `session_fork`, `session_rename`, `session_compact`, `stash`, `messages_undo` / `redo`, and a `status_view` on `<leader>s`. |
| **pi** | Sessions are **trees**: `/tree` jumps to any earlier point and continues from there, every branch in one file, entries bookmarkable; `/export` writes HTML; `/share` uploads a gist and returns a link; `Ctrl+L` switches model, `Ctrl+P` cycles favourites; extensions, skills and prompt templates that the agent can write for itself. |
| **Codex CLI** | A `/`-command set documented on its developers' site (not read here); your own docs are the authority, not this note. |
| **Copilot CLI** | **Rewind** a session: undo changes in the conversation history and, optionally, restore the files; `/chronicle` reads the session history back; resume earlier sessions. |
| **Antigravity CLI** | Inline `/btw` side question over a running stream, `@` file mentions, `/` actions, permission presets per conversation, a `/browser` verifier, and in the desktop shape a Review pane that shows the exact diff beside the plan. |
| **Cline CLI** | Plan/Act toggle, `/undo` checkpoints that rewind the workspace, markdown with syntax-highlighted diffs and a scrollable chat in a streaming TUI, mouse support, `cline mcp install` for MCP servers, and a headless one-shot mode for CI. |

## 2. Where onerig stands

Already there, before this note: `/copy` (last 30 lines, `n`, or all) to
`clip`/`pbcopy`/OSC 52; Shift+drag selection while the mouse is captured, or
`/mouse` to give the terminal its selection back; PgUp/PgDn by a screen and
Ctrl-Home/Ctrl-End; `/lanes` for the whole lane table the panel cannot hold;
`/sessions` and `/resume <id>`; `/raw` to drop into a harness's own screen;
`/btw` for a side question; `onerig undo` for a plain folder's latest run;
per-tab sessions with a transcript on disk.

Missing, by the same list: a way to hand the conversation to the terminal's
own search, a diff view inside the chat, an export, a rewind, and a command
palette.

## 3. What is worth taking, cheapest first

1. **`/diff [<task>]`** (Claude Code, Antigravity's Review). onerig already
   writes `diff.patch` and its stat for every attempt; printing the stat and
   the first screen of the patch into the conversation makes the run's own
   work visible without `git diff` in another window. Low cost, no new state.
2. **`/export [<path>]`** (pi, OpenCode `session_export`). The transcript is
   already `transcript.jsonl` and `chat.lines`; writing Markdown (and letting
   the owner pipe it) costs a page of code and makes a session shareable.
   Low cost.
3. **A scrollback handoff** (Claude Code's `[`). The TUI owns the alternate
   screen, so nothing lands in the terminal's buffer. A `/scroll` that leaves
   the alternate screen, prints the chosen lines, waits for Enter and comes
   back gives `Cmd+F`, tmux copy mode and every native search the same
   conversation. Medium cost: it rides on the screen's existing suspend and
   resume (`/raw` already does this dance).
4. **`Ctrl+P` command palette** (OpenCode). The `/` popup lists 23 commands;
   a palette that also lists sessions, projects and the lanes would make all
   of onerig reachable from one key. Medium cost: one more picker over data
   the screen already holds.
5. **Rewind** (Copilot CLI, Cline `/undo`, Claude Code `Esc Esc`). A
   `/rewind [<task>]` that moves the worktree back to that task's commit and
   drops the transcript after it. The largest of the five, and the one with
   the most to get wrong (a run in progress, uncommitted owner edits, the
   memory file); `onerig undo` and the task commits are the pieces it needs.

Two more that are cheap and worth a look later: `/clear` with the previous
session kept (Claude Code), and a `status_view` naming what the panel holds
in full (OpenCode).

## 4. What not to take

- **A key per action, configurable** (OpenCode's `keybinds`): onerig's keys
  are few and documented; a keybinding file is a second configuration
  language to keep right, for an audience of one.
- **Session trees** (pi). Branching a session is a real idea, but onerig's
  unit is the tab and the run's worktree and branch; a tree over those two is
  a design of its own, not a feature to bolt on.
- **`/share` to a gist**: a session carries the owner's prompts, paths and
  sometimes diffs of private code; an upload button is a leak waiting for a
  tired evening.
- **`/chronicle`-style history mining**: the transcripts are already searched
  by `/sessions`; nothing read here says what question it would answer.

## 5. The owner's decision

Open: which of section 3 to build, in which order. The first two are an
afternoon each and need no new state; the third is a screen-mode change; the
fourth and fifth are their own small designs.
