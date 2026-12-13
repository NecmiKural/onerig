# Claude jobs see the owner's CLAUDE.md, skills and MCP servers (step 56)

Draft 1, 2026-12-13. Owner's decision the same day, after an A/B of Claude
quota use (an Opus session that delegates to OpenCode against an onerig
run of the same task): onerig's Claude jobs must see what the owner's own
Claude Code sessions see, CLAUDE.md, skills and MCP servers, when they
exist. Until now planner, reviewer and worker jobs ran with `--safe-mode`
and lead jobs with `--restricted`, so none of them loaded. This replaces the
`--safe-mode` line of `docs/designs/concepts_brief.md` ("so the user's
plugins and hooks do not load into every call") and the `--restricted` rows
of `docs/designs/lead/design_draft.md` section 5.1.

## 1. Measured

claude 2.1.346, `claude -p --model haiku --permission-mode dontAsk`, the
first turn's input (input + cache read + cache write), in a folder whose
`CLAUDE.md` and `AGENTS.md` each held a canary word. The owner's MCP list
was trimmed later the same day; these numbers are from before.

| Flags | Tokens | Loads |
|-------|--------|-------|
| `--safe-mode` | 10 149 | nothing |
| `--restricted` | 10 135 | nothing; not even `CLAUDE.md` |
| none | 174 632 | `CLAUDE.md`, about 340 skills, about 250 MCP tools, hooks |
| `--settings '{"disableAllHooks":true}'` | 150 291 | the same without hooks |
| the same, `--strict-mcp-config` | 38 040 | `CLAUDE.md` and skills |
| hooks off, `--tools Read Glob Grep Skill` | 112 931 | MCP tools loaded in full |
| the same plus `ToolSearch` in `--tools` | 41 699 | MCP tools deferred |

- Claude Code never reads `AGENTS.md` (its canary never showed).
- A `--tools` list without `ToolSearch` loads every MCP tool's schema up
  front; with it they are deferred and loaded on demand.
- Under `dontAsk` an MCP tool is denied unless an allow rule names its
  server: `mcp__plugin_mempalace_mempalace` lets its tools run, `mcp__*`
  does not. A deferred tool runs under the same rule.
- The `Skill` tool runs without an allow rule.

## 2. Decisions

1. **Hooks stay off.** `--settings '{"disableAllHooks":true}'` replaces
   `--safe-mode` and `--restricted` for every role. Settings files,
   plugins, `CLAUDE.md` (user and project) and skills load.
2. **Skills for every role.** `Skill` joins each role's `--tools`.
3. **MCP for workers and the lead only** (owner's choice). Planner and
   reviewer get `--strict-mcp-config` and no MCP server: they stay
   read-only and cheaper. A worker and a lead load every server Claude Code
   is configured with, get `ToolSearch` in `--tools` so the tools are
   deferred, and get one `mcp__<server>` allow rule per server onerig finds
   (section 3). The lead keeps `--mcp-config <run>/mcp-client.json` and
   drops `--strict-mcp-config`, so onerig's server loads beside the
   owner's.
4. **`AGENTS.md`.** When the job's folder holds `AGENTS.md` and neither
   `CLAUDE.md` nor `.claude/CLAUDE.md` there contains `@AGENTS.md`, its
   text is appended to the system prompt under a heading saying where it
   came from, up to 32 KiB; a larger file gets one line asking the model to
   read it instead.
5. **The standalone note stays.** The owner's `CLAUDE.md` tells a session
   to delegate coding to a worker CLI; the note still forbids it, and the
   owner's `CLAUDE.md` now says a standalone job skips that rule.

## 3. Finding the MCP servers

Read when a job spawns; a missing or unreadable file is skipped, never an
error. The configuration folder is the account lane's `CLAUDE_CONFIG_DIR`
when it has one, else onerig's own `CLAUDE_CONFIG_DIR`, else `~/.claude`.
`.claude.json` is inside that folder when it comes from `CLAUDE_CONFIG_DIR`,
else `~/.claude.json`.

| Source | Servers |
|--------|---------|
| `.claude.json` | keys of `mcpServers`; keys of `projects["<job folder>"].mcpServers` |
| `<config>/settings.json` | keys of `mcpServers` |
| `<job folder>/.mcp.json` | keys of `mcpServers` |
| enabled plugins | see below |

A plugin is enabled when `enabledPlugins["<name>@<marketplace>"]` is `true`
in `<config>/settings.json`, `<job folder>/.claude/settings.json` or
`<job folder>/.claude/settings.local.json` (a later file wins for its
keys). Its folder is `plugins["<name>@<marketplace>"][0].installPath` in
`<config>/plugins/installed_plugins.json`. Its servers are the keys of
`mcpServers` in `<folder>/.mcp.json` (or that file's own keys when it has
no `mcpServers`), and the keys of `mcpServers` in
`<folder>/.claude-plugin/plugin.json` when that is an object. The rule for
a plugin's server is `mcp__plugin_<name>_<server>`.

A name in a rule keeps ASCII letters, digits, `_` and `-`; any other
character becomes `_`, as Claude Code writes tool names.

Not found, so their tools stay denied: claude.ai connectors that come with
the account, managed settings, and a plugin's server declared in a file
other than those two.

## 4. What it costs and what it opens

- Every Claude job pays for `CLAUDE.md` and the skill list (about 28 000
  tokens at the owner's sizes, cached after the first call of a session),
  and a worker or lead also pays for the deferred tool names. The A/B task
  cost $0.11 for the planner under `--safe-mode`.
- The owner's permission allow rules now apply. A worker already had all of
  `Bash`; planner and reviewer have no `Bash`; the lead's `Bash` may now run
  what the owner's rules allow besides its five `git` patterns.
- An MCP server's tools run with the worker's or the lead's rights: a
  server that writes can write.
- The claude.ai connectors (servers named `claude_ai_<Name>`) come from the
  owner's account, not from a file onerig reads, so they load but get no
  allow rule and `dontAsk` denies every call to them. That is kept on
  purpose: they act outside the machine. A live run on 2026-12-13 showed
  their names in a worker's deferred tool list beside the owner's other
  servers, with the `AGENTS.md` text in the system prompt and the skill
  listing attached.
- Without `--restricted` the lead's file tools are no longer confined to its
  working folder: it reads wherever the owner can, as planner and reviewer
  always could under `--safe-mode`.
- `AGENTS.md` comes from the repository, so it is trusted as the
  repository's `CLAUDE.md` is, which Claude Code loads anyway; onerig puts it
  in the appended system prompt rather than a user message.
- The settings files' `env` now reaches the CLI. onerig still removes
  `ANTHROPIC_*` from the process environment; an `env` block that sets one
  would apply.

## 5. Also in this change: OpenAI strict schemas

An OpenAI reviewer lane failed with HTTP 400 ("'additionalProperties' is
required to be supplied and to be false"), seen 2026-12-13: Codex sends
`--output-schema` to OpenAI in strict mode, which needs
`"additionalProperties": false` on every object and every property listed
in `required`. `PLAN_SCHEMA` and `VERDICT_SCHEMA` now meet both;
`issues` becomes required (an empty array on approval). `parse_verdict`
is unchanged.

## 6. Tests

- Spawn: each role's argv (hooks off, no `--safe-mode`, no `--restricted`,
  `Skill`, `ToolSearch` for worker and lead, `--strict-mcp-config` for
  planner and reviewer, the lead's `--mcp-config` without
  `--strict-mcp-config`, the allow rules after the role's own).
- Server discovery on a temporary configuration folder for each source,
  the plugin rule, the name normalization, a broken file skipped, a
  disabled plugin left out, the account folder used over `~/.claude`.
- `AGENTS.md`: appended; skipped when `CLAUDE.md` imports it; the 32 KiB
  pointer.
- Both schemas walked: every object has `additionalProperties: false` and
  requires all its properties.
- Live (owner's machine): one onerig run on a toy repository with a Claude
  planner and reviewer; the planner's `init` lists skills and no MCP
  server.
