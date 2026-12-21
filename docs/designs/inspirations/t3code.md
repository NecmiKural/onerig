# What onerig takes from T3 Code

Notes of 2026-12-05. [T3 Code](https://github.com/pingdotgg/t3code)
(TypeScript, MIT) was read at commit `fcad47a`: its README,
`docs/internals/01_architecture.md`, `docs/internals/03_providers.md`, the
`docs/user/` guides (`providers-acp.md`, `providers-opencode.md`,
`portable-handoffs.md`, `usage.md`, `t3-json.md`, `subagents.md`,
`source-control.md`, `workflows.md`), and the quota source files
`apps/server/src/provider/antigravityUsageLimits.ts`,
`packages/provider-opencode/src/server/usageLimits.ts`,
`packages/provider-opencode/src/server/v2/usageLimits.ts`, and
`apps/server/src/usage/UsageLimitSources.ts`. It was not installed or run.

## 1. What T3 Code is

An open-source control plane for coding agents. A local server
(`apps/server`) drives installed coding-agent CLIs (`claude`, `codex`,
`opencode`, `agy`, `pi`, Grok Build, Kiro, Muse Code, `fx`, plus any ACP
agent), while Electron desktop, web, and iOS/Android clients control it over
authenticated RPC (over LAN, Tailscale, or the T3 Connect relay).

Like [Happier](happier.md), it sits beside onerig rather than below it:
T3 Code is a human-driven multi-device control room with an embedded terminal,
browser, PR/issue views, and an Effect-TS workflow runner; onerig is a single
lightweight Rust binary that runs an autonomous loop (*plan → approval →
worktree → check → review → commit → quota fail-over / hand-over*).

## 2. Where the two overlap

| T3 Code | onerig today |
|---------|--------------|
| **Installed agent CLIs & subscriptions** (`claude`, `codex`, `opencode`, `agy`, `pi`, plus ACP) | Native adapters for `claude`, `codex`, `opencode`, `agy`, `pi`, plus generic `command` (step 21) |
| **Per-thread git worktrees** and `t3.json` worktree/script settings | Separate git worktree per run (or `Git::shadow` for plain folders, 17b) and `[run] check` (step 20) |
| **Portable handoffs** across providers or context limits (`16,000`-token default budget, stating what was omitted) | `.onerig/handover.md` across lane fail-overs with interrupted tool steps (step 29) and same-lane resume (step 18) |
| **Usage & subscription limits** (`agy usage`, OpenCode 2, HTTP quota sources) | `quota.json` from Claude `rate_limit_event` and `agy -p /usage` (step 14b), plus `onerig-gateway` status (31b) |
| **Desktop, web, and mobile clients** over LAN, Tailscale, or T3 Connect | Chat TUI with tabs (step 25/27), Telegram remote + topics (26, 26c, 26d), local/Tailscale web page (26b) |
| **Project configuration** (`t3.json` scripts with approval for custom layouts) | Project-local `.onerig/config.toml` gated by exact-content owner approval (step 19) |

## 3. Source-code check: Antigravity and OpenCode quota sources

[STATUS.md](../../STATUS.md) notes for step 14b that OpenCode and Codex quota
sources are still unknown, while Antigravity currently runs `agy -p /usage`.
Reading T3 Code's implementation shows what applies to onerig and what crosses
onerig's boundaries:

### Antigravity (`apps/server/src/provider/antigravityUsageLimits.ts`)

- **Identical payload schema:** T3 Code parses `status == "SUCCESS"` and
  `command.data.groups[].buckets[]` (`id`, `name`, `window` `"5h"` / `"weekly"`,
  `remaining_fraction`, `reset_time`, ignoring Unix epoch `0` on untouched
  buckets). `crates/onerig-core/src/adapter/agy.rs` already parses the exact
  same `command.data.groups[].buckets[]` shape.
- **Dedicated passive subcommand:** `onerig` currently invokes
  `agy -p /usage --output-format json --print-timeout 60s`. Antigravity
  `1.5.22+` (checked locally on `agy 1.5.24`: `agy usage --help`) exposes a
  dedicated `agy usage --json` subcommand (`--json` is shorthand for
  `--output-format json`). Using `agy usage --json` avoids a `-p` prompt turn.
- **Credential isolation not needed:** T3 Code copies
  `antigravity-oauth-token` into a per-profile `usage-home/.gemini/antigravity-cli/`
  directory because T3 Code manages multi-profile Antigravity installs. onerig
  does not read or copy Antigravity credential files and delegates sign-in to
  the user's `agy` environment.
- **Open live check before implementation:** Confirm `agy usage --json` output
  on the owner's machine matches the existing `crates/onerig-core/tests/fixtures/agy/`
  schema, and decide whether to raise `MIN_VERSION` from `1.5.10` to `1.5.22`
  or keep `-p /usage` as a fallback for older `agy` binaries.

### OpenCode (`packages/provider-opencode/src/server/usageLimits.ts` and `v2/usageLimits.ts`)

T3 Code has two separate OpenCode quota readers:

1. **Legacy credential reader (`usageLimits.ts`) — NOT applicable to onerig.**
   It reads API keys directly from `~/.local/share/opencode/auth.json`,
   `OPENCODE_API_KEY`, or OpenCode 2's SQLite `opencode.db` (`credential`
   table) and sends `GET https://opencode.ai/zen/go/v1/usage` (`usage.rolling`,
   `usage.weekly`, `usage.monthly`). This breaks two onerig rules: onerig never
   reads another harness's credential store, and `onerig-core` never calls
   vendor HTTP endpoints directly (see [magpie.md](magpie.md), section 6).
2. **OpenCode 2 local server API (`v2/usageLimits.ts`) — viable via CLI.**
   OpenCode 2 exposes `GET /api/experimental/usage/limits` on its local server,
   returning `{ data: { workspace, go?: { rolling, weekly, monthly }, budgets: [...] } }`
   where each meter has `percent`, `limited`, and `resetsAt` (Unix ms) and each
   budget has `limit`, `spent`, `resetsAt`, and optional model/provider filters.
   Local `opencode v2.4.1` provides `opencode api [--standalone] GET /api/experimental/usage/limits`
   (`opencode api --help`), which lets `OpenCode::quota_spawn()` query OpenCode 2
   Go and Console limits through the CLI using the lane's `XDG_DATA_HOME`, with
   zero credential reads and zero vendor HTTP calls from `onerig-core`.
   - **Open live check before implementation:** Verify the response shape from
     `opencode api` on `opencode v2.4.1`, measure whether `--standalone` starts
     MCP servers/plugins or is fast enough for passive `doctor`/panel probes (vs
     talking to an already-running `opencode service`), and guard parsing against
     changes in OpenCode's `/api/experimental/...` route.

## 4. Adopted ideas for the plan (owner, 2026-12-05)

1. **Passive `agy usage --json` and OpenCode 2 CLI quota probe (step 33, extends 14b).**
   Switch `Agy::quota_spawn` to `agy usage --json` (with version check or
   fallback below `1.5.22`), and — once the live `opencode api` probe check
   passes — implement `OpenCode::quota_spawn` via `opencode api`
   (`GET /api/experimental/usage/limits`) for Go rolling/weekly/monthly windows
   and Console budgets without touching credential files. Note: `QuotaWindow`
   currently models `FiveHour`, `SevenDay`, and `Other` (monthly/budget windows
   map to `Other` unless a monthly variant is added).
2. **Worktree lifecycle hooks (step 34).**
   Add optional `[worktree]` `on_create` (setup, e.g. `pnpm install`, with
   sync/async option) and `on_finish` (cleanup, e.g. `cargo clean`) hooks in
   config, protected by Step 19's exact-content approval of `.onerig/config.toml`
   so cloned repositories cannot run unapproved scripts.
3. **Standard local HTTP quota source for external gateways (step 35, extends 14b / 28e).**
   Support an optional loopback `quota_url` on external gateway lanes
   (`magpie`, `LiteLLM`, `CLIProxyAPI`), reading a simple versioned JSON window
   format (modeled after `UsageLimitSources.ts`'s `version: 1` `accounts[]`
   contract). This gives external gateways the same `smart`/`pace` routing,
   panel display, and `doctor` visibility as `onerig-gateway` without `onerig`
   calling vendor APIs.
4. **Budgeted continuation hand-over and context-overflow recovery (step 36, extends 18 / 29).**
   Bound `.onerig/handover.md` with an explicit size/token cap that preserves the
   task goal, recent tool steps, and check/command outputs while stating what
   was omitted (reasoning traces, raw tool payloads, attachments). When a
   resumed worker session (step 18) hits a context-window overflow, fall back
   automatically to a fresh session seeded with the budgeted hand-over instead
   of failing the attempt.
5. **Cross-cutting adapter discipline (applies across adapters, no separate step).**
   Adopt three rules from `docs/internals/03_providers.md` as ongoing adapter
   invariants:
   - Keep `doctor` and `quota_spawn` probes strictly passive (never open a
     session that starts MCP servers, hooks, or login flows).
   - Never emulate unsupported permission or sandbox modes on top of a CLI;
     expose only modes the harness enforces natively.
   - Report state transitions only from real CLI protocol signals, never from
     timers or guesses.
6. **Deferred / keep watching.**
   - Strict-spec generic `acp` harness (also noted in [happier.md](happier.md))
     as a step above `command` (step 21).
   - Hidden Git ref checkpoints for failed worktree attempts (similar to `Git::shadow`
     in 17b for plain folders).

## 5. Not taken

- **Electron desktop app, iOS/Android mobile apps, embedded browser, and T3 Connect relay:**
  explicitly out of scope ([STATUS.md](../../STATUS.md)); onerig stays a single
  lightweight Rust binary.
- **Issue tracker (Linear/Jira/GitHub), PR babysitting, and PR review guide UI:**
  outside onerig's focus.
- **Effect-TS durable workflow engine (`~/.t3/workflows/`):** onerig already
  has its own plan/task/review loop.
- **Reading harness credential stores (`auth.json`, `opencode.db`, Keychain) or
  calling vendor cloud quota APIs from `onerig-core`:** violates onerig's
  credential and gateway boundaries.

## 6. Second reading, 2026-12-21

The `docs/user/` guides were read again at commit `5bb6e25`, with
`apps/server/src/background/KeepAwake.ts`. Nothing was installed or run.

**Built from this note:** the worktree commands of section 4, item 2 (step 34;
[design draft](../worktree/design_draft.md)). There is no async option: a
worker's check would run before the setup ended.

**Confirmed for planned steps:**

- Step 33: T3 Code's guides now say that `agy usage` needs Antigravity 1.5.22
  or newer (`usage.md`, `providers-antigravity.md`), the version section 3
  assumes. The live check of its output is still open.

**New ideas** (rows 63 to 65 of [STATUS.md](../../STATUS.md); none decided):

1. **Keep the computer awake while a run works.** onerig is made to work while
   the owner is away, and a laptop that goes to sleep stops the run without a
   word. T3 Code starts one helper per system that holds the lock and ends by
   itself when the server dies: `caffeinate -i -w <pid>` on macOS,
   `systemd-inhibit --what=sleep` around a small loop on Linux, and
   `SetThreadExecutionState` through PowerShell on Windows, which it also uses
   from WSL. It holds the lock 60 seconds past the last job, so a gap between
   two jobs does not let go of it.
2. **Clean up old worktrees.** A run works in the owner's checkout by default
   since 0.2.56, but one that got a worktree of its own leaves it on the disk,
   with whatever `on_create` installed in it, and those of earlier versions are
   all still there. T3 Code's
   cleanup is off by default and has rules worth copying: never a worktree in
   use, never one with uncommitted or untracked files, a list of what was
   removed and what was kept and why, and unknown folders only listed. In
   onerig a paused run counts as in use, and the run's branch stays, so its
   commits do too.
3. **Take invisible characters out of a goal.** T3 Code removes zero-width and
   hidden tag characters from a prompt that came from a link and says that it
   did. A goal pasted on the screen or sent from the phone can carry
   instructions the owner cannot see. `session.rs` already does this for
   titles.

**Looked at and left:**

- `t3 usage limits|tokens|cost` as JSON: onerig shows its numbers in the panel
  and in `onerig doctor`, and nobody has asked for them in a script.
- "Hide successful" and "Zen" views of the activity log: the chat already
  prints one line per step, not each tool's output.
- Guest links, moving a thread to another machine, scheduled tasks and
  webhooks: these belong to a control room for many people and machines.
