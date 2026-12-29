# What onerig could take from Alma

Notes of 2026-12-29. Read at <https://github.com/yetone/alma> commit `c13b11b`:
`README.md`, `AGENTS.md`, `CLAUDE.md`, `relay-server/README.md`, `docs/lead.md`,
`docs/board.md`, `docs/rearview-design.md`, `docs/swarm.md`, `docs/legion.md`,
`website/docs-src/features/herdr.md`, `website/docs-src/features/workspaces.md`,
`website/docs-src/guide/mobile.md`, `electron/repeatedToolCall.ts`,
`electron/runaway-tool-input.ts`, `electron/steerFold.ts`,
`electron/stream-inactivity.ts`, `desktop-native/internal/app/hds_attention.go`,
`server-go/internal/quotas/agents.go`, `server-go/internal/quotas/magpie.go`,
and `server-go/internal/herdr/sleep.go`. Nothing was built, installed, or run;
every claim below is read from source or docs, not observed.

## 1. What it is

An MIT-licensed AI agent harness and native GUI client for `herdr` on macOS,
Windows, Linux (`desktop-native/`, Go + vendored MyGo, also compiled to WASM
for browsers via `desktop-native/main_js.go`), iOS (SwiftUI), and Android
(Jetpack Compose). Backed by `alma-server` (Node.js in `electron/`, being
ported to Go in `server-go/`), paired to phones via an end-to-end encrypted
Cloudflare Workers/Docker relay (`yetone/alma-relay`). It also includes its own
lead mode (`docs/lead.md`), multi-agent formations (`docs/legion.md`), kanban
boards (`docs/board.md`), and a local closed-vocabulary footprint ledger
(`docs/rearview-design.md`).

## 2. Taking its code or using it as a harness: no

- **Code:** multi-language monorepo (Go, TypeScript, Swift, Kotlin) built
  around a native GUI, mobile apps, a SQLite/Drizzle server, and a cloud relay,
  outside onerig's single lightweight Rust binary.
- **Harness:** desktop/server application whose coding-agent surface wraps
  `herdr` rather than providing a standalone headless worker CLI.

## 3. What onerig already has

- Lead mode delegating to workers (`docs/designs/lead/design_draft.md`) and
  native lead screens (`onerig lead`).
- Multi-account lanes (step 13), OpenCode Go usage polling, and Magpie gateway
  awareness (steps 28e, 35).
- Worktrees, per-tab `/queue` and `/mute` (step 41), Telegram and local web
  page (steps 26-26d), and a separate Rune desktop window (`desktop/`, step 60).

## 4. Worth taking

In the order they look worth doing. The owner picks.

1. **Passive Codex quota from local session JSONL files**
   (`server-go/internal/quotas/agents.go`, `codexRecords`/`codexLimits`). Step
   14b still lists Codex's quota source as unknown. Alma reads the newest
   `$CODEX_HOME/sessions/YYYY/MM/DD/*.jsonl` files: it checks
   `"model_provider"` in the first 64 KiB so non-OpenAI/gateway records are
   skipped, scans the last 256 KiB backwards for `payload.rate_limits` with
   `limit_id` empty or `"codex"`, and reads `primary`/`secondary`
   `used_percent`, `window_minutes`, and `resets_at`. Pure local file read,
   zero API calls, and naturally per `account` (`CODEX_HOME`). Caveat: numbers
   go stale if a window reset before the next turn, so keep timestamp freshness
   and pin the schema against one real Codex session capture first.
2. **Stuck-worker guards: repeated identical tool calls and runaway arguments**
   (`electron/repeatedToolCall.ts`, `electron/runaway-tool-input.ts`). Alma
   stops a turn after `REPEATED_CALL_MAX = 20` consecutive identical tool calls
   with identical results (ignoring `*Ms`/`*At` timing keys), and detects
   periodic repeating strings in streamed tool input (16 KiB window, period up
   to 256). In onerig, watching `HarnessEvent::Tool` lines for a stuck worker
   loop would cut off wedged attempts early instead of burning the full
   `job_timeout` or budget.
3. **Keepalive-aware and wait-aware idle timeouts**
   (`electron/stream-inactivity.ts`). Transport keepalives (`: keepalive`,
   `ping`) never reset the main hung-stream timer, while once keepalives
   appear, total wire silence trips a shorter dead-socket timer; timers also
   pause during user waits (`user-wait.ts`). Directly applicable to
   `onerig-gateway` (step 31a) and onerig's `idle_timeout` during long commands
   or `ask_owner` waits.
4. **Explicit "Needs you" / "Working" / "Settled" grouping and keyed questions**
   (`desktop-native/internal/app/hds_attention.go`, `docs/lead.md` `Ask`).
   Separating blocked sessions from active and settled ones keeps waiting
   sessions from sinking in a flat list, and tagging each question with an `id`
   lets late answers to a superseded question be refused. Extends `herdr.md`
   idea 3 for `onerig-desktop`, the web page, and `/status` / `onerig runs`.
5. **Non-overloaded state-sync events for clients** (`CLAUDE.md`,
   `shared/lib/threadStateLedger.ts`, `postmortem/011`, `postmortem/012`).
   Tagging snapshot/sync refreshes separately from real turn transitions
   (`reason: 'reset'`) keeps reconnecting or switching tabs in `onerig-desktop`
   and the web page from misfiring completion or attention alerts.
6. **Ancestor `AGENTS.md` walk up to 32 KiB**
   (`website/docs-src/features/workspaces.md`). Collecting `AGENTS.md` from
   outer directories down to the workspace (nearest wins, 32 KiB cap) would be
   a small enhancement to `adapter/claude_context.rs` if the owner keeps shared
   rules in a parent folder.
7. **Closed-vocabulary local footprint ledger (`Rearview`)**
   (`docs/rearview-design.md`). If onerig ever wants local reliability stats
   without storing prompts, paths, or errors, Alma's closed-enum waypoint
   format (`✓`/`!`/`?`, downward-only status, minute-level timestamps, no
   upload path) is a clean privacy-preserving blueprint.

## 5. Not for onerig

- Native Go/MyGo GUI or WASM browser port, iOS/Android companion apps, and
  cloud E2E relay (`relay-server`).
- Remote Screen or mobile simulator streaming.
- Kanban boards (`board.md`) and military-themed squads (`legion.md`).
- Sleeping resident PTY tabs (onerig spawns one-shot jobs).
- Banning built-in tools in favor of CLI-only skills.
