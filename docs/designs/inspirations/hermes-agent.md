# What onerig takes from Hermes Agent

Notes of 2026-12-06. [Hermes Agent](https://github.com/NousResearch/hermes-agent)
(Python, MIT) was read at commit `081854f`: `README.md`, `gateway/AGENTS.md`,
`gateway/slash_commands.py`, `gateway/slash_commands_session.py`,
`gateway/slash_commands_status.py`, `gateway/run_topics.py`,
`gateway/run_busy.py`, `hermes_cli/commands.py`,
`hermes_cli/cli_loops_mixin.py`, `persistence/conversation/sessions.py`,
`agent/title_generator.py`,
`plugins/platforms/discord/adapter_thread_titles.py`, and
`website/docs/user-guide/messaging/{index,telegram,discord}.md`. It was not
installed or run.

## 1. What Hermes Agent is

An autonomous AI agent with a CLI TUI, a desktop app, and a Python messaging
gateway that connects one agent runtime to 25+ chat surfaces (Telegram,
Discord, Slack, WhatsApp, Signal, SMS, Email, Matrix, Teams, and others), a
cron scheduler, a skills hub, FTS5 cross-session search, and a self-improving
memory/learning loop.

Like [T3 Code](t3code.md) and [Happier](happier.md), it sits beside onerig
rather than below it: Hermes is a general personal-assistant daemon with its
own LLM loop, toolsets, and plugin ecosystem, whereas onerig is a single
lightweight Rust binary running a deterministic coding workflow (*plan →
approval → worktree → check → review → commit → quota fail-over /
hand-over*).

## 2. Where the two overlap

| Hermes Agent | onerig today |
|--------------|--------------|
| **Multi-channel gateway** (Telegram, Discord, Slack, API server, etc. sharing one runner) | Telegram bot (steps 26, 26c, 26d) + local/Tailscale web page (26b) sharing `RemoteCommand`, offers, and outbound taps; Discord planned (26e) |
| **Telegram DM topics** (one topic per session, `/topic`, topic rename on `/title` and auto-titling) | Step 26d: one private-chat topic per session (`remote-topics.json`), `createForumTopic`, `editForumTopic`, deferred tab creation on implicit `forum_topic_created` |
| **Discord threads & channels** (`adapter_command_sync.py` diff-based sync, `adapter_thread_titles.py`) | Step 26e brief (`docs/designs/discord/concepts_brief.md`): private `"onerig"` category with one channel per session and DM fallback |
| **Central slash-command registry** (`CommandDef` driving CLI, Telegram `/`, Discord `/`, and `/help`) | `SLASH_COMMANDS` in the TUI and `PHONE_COMMANDS` in `remote` driving Telegram `setMyCommands` and `/help` |
| **Session titles & resume** (`/title`, `/new [name]`, `/resume <name\|id>`, `derived < llm < user` precedence) | Before step 38: titles derived only from the first non-`/btw` owner line; `/resume <id>` by run ID only |
| **Busy-session handling** (`queue` / `steer` / `interrupt`, `/mute`, quiet progress notifications) | `/btw` side question while busy; other inputs refused with `"busy: <action>"` |

## 3. Adopted ideas for onerig (owner's decisions, 2026-12-06)

1. **Session titles, topic rename, and title-based resume (step 38, built now).**
   - Explicit per-session `title.txt` under `.onerig/sessions/<id>/`, validated
     and sanitized (control/invisible characters stripped, whitespace collapsed,
     capped at 128 characters to match Telegram's topic name limit).
   - `/title [<name>]` and `/new [<title>]` in both the TUI (working even
     while a tab is busy) and remote channels (Telegram + web).
   - Setting `/title` renames the tab's Telegram topic (`editForumTopic`);
     `/new <title>` creates the topic already named; an untitled topic opened
     by `/new` (or implicitly) auto-renames once on the first owner planner
     message and never overwrites a user-chosen `/title` or manually named topic.
   - `/resume <id|title>` resolves exact run IDs, case-insensitive exact titles,
     or unique substrings across open tabs and saved sessions, offering inline
     buttons when multiple sessions match.
2. **Discord multi-channel refinements (enriches step 26e).**
   - Diff-based ("safe") startup slash-command sync so unchanged commands are
     not rewritten on every start.
   - Sync `/title` renames and first-message auto-titles to the mapped Discord
     channel name as well as Telegram topics.
3. **Quiet Telegram notifications and in-place status bubble (step 39, planned).**
   - Default `important` notification mode: final planner answers, `/go`
     proposals, pauses/errors, and command replies ping normally; intermediate
     tool/progress lines go out with `disable_notification = true` (opt-out to
     `all` via configuration).
   - Edit a single per-turn status message in place (`editMessageText`, falling
     back to a fresh send if deleted) instead of appending a new message for
     every step, plus an optional `sendChatAction` typing indicator.
4. **Remote `/diff` and `/usage` commands (step 40, planned).**
   - `/diff`: concise `git diff --stat` summary of the active run's worktree
     (or plain folder) from the phone or web page.
   - `/usage`: session and active-run token totals, cost, and lane quota
     windows without opening the terminal panel.
5. **Busy-tab `/queue` and `/mute` (step 41, planned).**
   - `/queue <prompt>` (and queue inspection/clear) so an owner can line up
     follow-up work on a busy tab instead of hitting a busy refusal; runs as a
     FIFO queue once the current action becomes idle.
   - `/mute [<duration>]` to silence outbound remote notifications for a tab or
     chat until unmuted or expired.

## 4. Not taken

- **25+ chat platform integrations (WhatsApp, Signal, SMS, Email, Feishu,
  WeCom, QQ, etc.):** onerig keeps remote control to Telegram, the local/Tailscale
  web page, and planned Discord (step 26e) behind one shared command core.
- **Voice / TTS / audio transcription:** out of scope for onerig's text-driven
  planning and review workflow.
- **Cron scheduler, background daemon, Honcho user modeling, pet mascot, and
  learning graphs:** out of scope; onerig already has `.onerig/memory.md` (step
  16) and stays an interactive TUI + optional loopback gateway.
- **SQLite state store, Electron desktop app, and hosted relay:** explicitly
  out of scope ([STATUS.md](../../STATUS.md)); onerig stays a single lightweight
  Rust binary with plain JSON/TOML/JSONL files under `.onerig/`.
- **Auto-titling via direct LLM API calls (`title_generator.py`):** `onerig-core`
  never calls vendor model APIs directly; auto-titling uses the deterministic
  first-message derivation without extra model turns.
