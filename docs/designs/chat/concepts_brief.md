# onerig chat — concepts brief

Status: agreed with the owner on 2026-11-25. The design is in
`design_draft.md` next to this file.

## The problem

`onerig run "<goal>"` works end to end, but it is a one-shot command with a
dashboard. The owner wants onerig to feel like the coding agents it drives
(Claude Code, Codex, pi, opencode, Antigravity): open it in a repository, type
to it, read the answers, and watch the work happen in one place.

## What the owner asked for

1. **An interactive terminal app.** `onerig` with no arguments opens a chat
   screen in the current repository. Prompts are typed there.
2. **A record of who did what.** Every message, plan, tool call, review and
   commit is kept on disk and shown in the conversation, labelled with who
   sent it and to whom.
3. **Agents know where a prompt came from.** A prompt that onerig writes on
   an agent's behalf says so; a prompt typed by the owner says that it comes
   from a person. The screen marks agent-written prompts the same way.
4. **Microsoft 365 Copilot as a worker**, through
   [m365-copilot-proxy](https://github.com/cramt/m365-copilot-proxy).

## Decisions (owner, 2026-11-25)

| Question | Decision |
|----------|----------|
| Layout | The conversation on the left; the tasks and the lanes in a panel on the right; the input box along the bottom. |
| Where a message goes | To the planner (Claude Code `opus` by default) unless changed in config or via `/model`. `@<lane> <text>` sends it straight to that lane. Every agent is told whether the message came from the owner or from another agent. |
| When workers start | Only after the owner approves the plan. A correction typed while a plan waits goes back to the planner, which revises the plan. |
| M365 Copilot | A worker lane that drives `pi` pointed at the proxy, the path the proxy itself documents and verifies. Opt-in with an explicit risk flag, like `agy` direct mode, because it uses a work account through an unofficial client. |
| Talking while agents work | `/btw <text>`, like Claude Code's: a side question to the planner while a run goes on (added the same day). |
| Role, provider and model selection | Default planner is Claude (`opus`), reviewer is Claude (`sonnet`). Any automatic provider (`claude`, `codex` with `openai` or `deepseek`, `agy` direct) can serve any role (`pi` stays worker-only); `worker` supports ordered fail-over chain editing (including `agy` manual handover). Editable in `config.toml` and interactively via `/model` (added 2026-11-25). |
| Windows | onerig runs natively on Windows; the owner tests the M365 lane from a Windows computer (added the same day). |
| Worker guard (2026-11-30) | Harness deny rules plus a shared guard on `PATH` stop `sudo`, `git push`, `git reset --hard`, `git clean -f`, and `rm -r` of the job's root or of anything outside it, in worker jobs. A blocked command fails, the work goes on, and the block is shown. |
| Plain folders (2026-11-30) | A folder that is not a git repository gets a private snapshot history in onerig's data folder, out of the worker's reach, so the reviewer sees a real diff and `onerig undo` can put the folder back. |
| Project configuration (2026-11-30) | `<project>/.onerig/config.toml`, when present, replaces the global configuration for that project; onerig uses it only after the owner approves its exact content. |
| Screen look (2026-12-01) | A calm chat: the conversation has no frame and each message gets a bar in its speaker's colour; the panel and the input keep rounded frames. Colours come from the terminal's own 16-colour theme, never fixed RGB. |
| Tabs (2026-12-01) | Like opencode's tabs: each tab is its own onerig session with its own planner conversation and runs, and tabs work at the same time, each run in its own worktree; the tabs use the same lane accounts, so their quota is spent together. A plain folder (not a git repository) still allows one run at a time, because the folder is locked. onerig opens with one new tab; older sessions open as tabs from a list, and `--continue` reopens the latest as today. |
| Updates (2026-12-01) | At start, at most once a day, onerig asks crates.io in the background whether a newer version exists and shows a small `/update to install v<x>` note; `ONERIG_NO_UPDATE_CHECK=1` turns the check off, and nothing about the user is sent. `/update` saves the conversation, closes the screen, runs `cargo install onerig --locked` with its output visible, and starts the new version on the same session with `--continue`. |
| Keeping context when a lane changes (2026-12-02) | After reading magpie: a lane may sit behind a local model gateway (magpie, LiteLLM…), so model and account changes inside it keep the conversation; and a task moved to another lane mid attempt carries that attempt's steps and last answer in its hand-over. onerig does not become a gateway itself (docs/designs/inspirations/magpie.md). |
| An onerig gateway later (2026-12-02) | The owner's follow-up: later, an onerig gateway of our own as a separate, optional companion (its own crate and binary, "an onerig plugin") that works with onerig's lanes. onerig itself stays a single binary that calls no model API; the companion would be the one place that does (step 31). |
| Tab bar and mouse (2026-12-02) | The tabs sit on their own row at the top, always shown, with `×` on each and `+ New` at the end, as in opencode. The mouse is on by default (click a tab, its `×`, or `+ New`; the wheel scrolls), and `[ui] mouse = false` or `/mouse` turns it off, since mouse reporting makes text selection need Option or Shift. |

## Constraints carried over

- onerig drives harness CLIs; it never calls a model API itself. The proxy is
  reached only through `pi`.
- `onerig run`, `resume` and `doctor` keep working unchanged for scripts.
- Rust, a single binary, ratatui. No new runtime.
- Workers stay in their own git worktree; the owner's checkout is never
  touched.
- copass stays independent and keeps reading the run files it reads today.

## Out of scope for this step

- More than one run working at the same time in one session.
- Steering a worker while its process runs (pi's RPC mode could allow it
  later).
- Images and file attachments in the chat.
