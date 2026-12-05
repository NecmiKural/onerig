# Harness-First `/model`, Per-Session Overrides, and Telegram Implicit Topics — Concepts Brief

Date: 2026-12-05

## Problem

1. **Provider-first vs harness-first model selection:**
   `/model` (both in the TUI and on Telegram) presents a flat list of `ProviderId` entries (`Anthropic (Claude Code)`, `OpenAI (Codex)`, `DeepSeek (Codex)`, `Antigravity`, `OpenCode`) and restricts Telegram to providers that already have a lane in `config.toml`. This conflates *harness* (the CLI tool driving the job: Claude Code, Codex, Antigravity, OpenCode) with *model provider* (DeepSeek can run through Codex *or* OpenCode; OpenAI models can run through Codex *or* OpenCode). It also prevents switching a role to an installed harness (like `opencode` or `antigravity`) that wasn't pre-configured as a lane, and omits Claude effort selection on Telegram.
2. **Global-only `/model` changes:**
   Every `/model` change writes `config.toml` for all tabs/sessions and fails whenever any other tab is busy. In Telegram topic mode, where each topic maps to an independent session, users expect `/model` in a topic to configure that session without mutating other active sessions or global defaults.
3. **Eager tab creation on Telegram implicit topics:**
   When Telegram's private-chat topic mode is enabled and the user types a message or command in "All Messages" (e.g., `/pair`, `/status`, `/model`, `/new`), Telegram emits `forum_topic_created` with `is_name_implicit: true` followed by the message. Currently onerig immediately creates a new session tab on `TopicCreated`, so even `/status`, `/model`, or `/new` creates an extra/unused session tab (e.g., jumping from session 1 to session 2, then 4).

## Confirmed Owner Decisions

1. **Unified Role -> Harness -> Sub-Group -> Model (+ Effort) Hierarchy:**
   - Both TUI `/model` and remote `/model` follow: `Role (planner | reviewer | worker)` -> `Harness (Claude Code | Codex | Antigravity | OpenCode)` -> `(Sub-provider/group when multi-provider)` -> `Model` -> `(Effort on Claude Code)`.
   - All harnesses installed on the machine (`which`) or present in `config.lanes` are offered in both TUI and remote `/model`.
   - When `any_agy_risk_accepted(&config)` is `true`, `Antigravity (direct)` is selectable across all roles (`planner`, `reviewer`, `worker`) from both TUI and remote; when `false`, remote `planner`/`reviewer` refuses with a clear instruction to accept terms once on the terminal screen, and remote `worker` uses `handover`.
2. **Sub-groups & Effort:**
   - `Codex` has a sub-provider step: `openai` | `deepseek`.
   - `OpenCode` has a dynamic prefix-group step extracted from available models before `'/'` (e.g. `opencode-go`, `opencode`, ...).
   - `Claude Code` offers `effort` (`low`, `medium`, `high`, `xhigh` [with `extra` alias], `max`) on remote, while TUI keeps `Tab` effort cycle and `u` ultracode toggle.
3. **Per-Session Overrides & Clean Implicit Topics:**
   - Each session may persist per-session role/lane overrides in `<session_dir>/models.toml` (`SessionModels`), loaded on reopen (`Tab::new`).
   - Telegram `/model` inside a mapped topic defaults to that session (`SessionModels`), while `/model default` edits `config.toml` and `/model reset` clears the session override.
   - Implicit topics (`is_name_implicit: true`) do not open a tab eagerly. Global/control commands (`/help`, `/status`, `/model` in default/auto scope, `/profile`, `/update`, `/pair`, `/tab`, bare `/resume`) answer in the thread without creating a tab. `/new` and `/resume <id>` claim the unmapped thread directly (1 tab, 1 topic). Session work (plain text, `@lane`, `/btw`, `/go`, `/stop`, `/model session`) opens and maps the thread on demand.
