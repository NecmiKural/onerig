# What onerig could take from Happier

Notes of 2026-12-04. [Happier](https://github.com/happier-dev/happier)
(TypeScript, MIT) was read at commit `3b7c2af`: its README, the docs pages
`sessions/continue-with-another-agent.mdx` and `docs/acp-provider-feature-matrix.md`,
and a few files under `apps/cli/src`. It was not installed or run. The owner
has made no decisions on it yet (section 5).

## 1. What Happier is

A control room for coding agents across devices. A daemon on each machine
starts and manages the agent processes (Claude Code, Codex, OpenCode, Pi and
about thirty more). A relay, hosted or self-hosted, syncs the sessions
end-to-end encrypted to a phone app, a desktop app and the web. The agents
talk to their own model providers directly; there is no gateway in between.

A person drives it: start a session, steer it, approve, review the diff, commit
and open a pull request, from whichever device is at hand. One agent can hand
work to another (Claude asks Codex for a review), but nothing runs the loop on
its own.

It sits beside onerig, not below it. onerig runs a workflow by itself from one
terminal (plan, approval, work in a worktree, check, review, commit,
hand-over); Happier is the screen a person uses to run agents. The two overlap
in phone control, in changing agent mid-session and in what happens when an
account runs out.

## 2. Where the two overlap

| Happier | onerig today |
|---------|--------------|
| **Continue with another agent**: the same session, the current agent stopped, a bounded summary of the recent conversation handed to the next agent as text (images and files are not), only while the session is idle | The hand-over (`.onerig/handover.md`) when a lane runs out: the task, the diff so far and the check's output, automatically and mid attempt; step 29 adds the attempt's tool steps and last assistant text |
| **Account pools**: several accounts for one service; a session moves to another when one hits its limit or its sign-in expires; with nowhere to go, a Claude session resumes by itself after the reset | Fail-over along a role's chain of lanes; lanes that share a login share a quota pool (`pool_key`) |
| **Usage view**: Claude's 5-hour and weekly limits with their reset times | Step 14b: `quota.json` from Claude's `rate_limit_event` windows, shown in the panel and `doctor` |
| **Phone app** with an inbox of permission requests, agent questions and unread sessions; a push opens the session that asked | Step 26: the Telegram remote; 26d one topic per session; 26e Discord |
| Sessions in their own git worktree, from any device | Workers always work in their own worktree |
| **ACP**: any agent that speaks the Agent Client Protocol is added from the settings | One adapter per CLI: `agy`, `claude`, `codex`, `opencode`, `pi` |

## 3. Ideas worth a closer look

1. **Codex limits read ahead of a failure.** Happier asks the Codex app server
   with the JSON-RPC method `account/rateLimits/read`
   (`apps/cli/src/backends/codex/appServer/readCodexRateLimitsSnapshot.ts`,
   mapped in `connectedServices/mapCodexRateLimitSnapshot.ts`). This only
   matters for a Codex lane signed in with a ChatGPT plan; onerig's Codex
   lanes today use DeepSeek or a gateway.
2. **Claude's limit shapes, as a checklist.**
   `apps/cli/src/backends/claude/connectedServices/mapClaudeRateLimitEventToUsageDetails.ts`
   reads `rate_limit_info` inside an API error, `resetsAt` or `resets_at`,
   and `rateLimitType`, and tells a usage limit from a rate limit and from
   provider capacity (429 against 529), with a recoverability of `wait`,
   `switch_account` or `manual`. onerig's own reading of `rate_limit_event`
   can be checked against that list for shapes it misses. They also keep a
   fixture of Claude's terminal usage-limit text
   (`backends/claude/unifiedTerminal/tuiControls/__fixtures__/`).
3. **Resume after the reset.** When no other account is left, Happier
   continues the same session once the limit resets, with an optional resume
   prompt, and drops the plan if the session's account changed in the
   meantime (`apps/cli/src/daemon/connectedServices/continuation/continueSessionAfterUsageLimitReset.ts`).
   onerig already records reset times in `quota.json`; worth checking what a
   run with no lane left does today, and whether it could wake itself at the
   earliest reset instead of waiting for the owner.
4. **One place for what needs the owner.** Happier gathers permission
   requests, agent questions and unread sessions from every session into one
   inbox, and a notification opens the exact one that asked. The same idea
   fits 26d and 26e: one "needs you" message or topic across all sessions.
5. **ACP as one more harness kind.** Happier runs thirty-odd agents through
   one ACP backend (`apps/cli/src/agent/acp/`, `packages/agents/src/acp.ts`):
   JSON-RPC over stdio, with the capabilities negotiated at the start. An
   `acp` lane kind could cover agents onerig has no adapter for. Their own
   map warns that a declared capability is not proof the installed agent
   negotiates it, and that each provider stays unverified until a live run.
   onerig's native adapters read quota events from each CLI's own output,
   which ACP may not carry, so they would stay where quota matters.
6. **Say what the hand-over leaves out.** Happier tells the person before the
   switch that the conversation carries over as text and that images and
   files do not. onerig's hand-over file could state its limits the same way.

## 4. Not taken

- **Pools that hold several sign-ins.** Happier keeps the connected accounts
  to switch between them. onerig never reads or holds credentials (see
  `magpie.md`, section 6); lanes with their own `account` already give
  separate pools without onerig holding a secret.
- **A relay.** onerig works on the owner's machine and sends nothing about
  its user; Happier's relay sees session ids, timestamps, turn status and
  usage metadata, though not the content.
- **Voice, session sharing, the Grok bot, the embedded editor and
  terminal**: no owner need.
- **Installing it** (`curl | bash`, or the desktop app) on the owner's
  machine: only on the owner's word.

## 5. Open question for the owner

Happier already does phone control (approve, steer, review, commit) for Claude
Code, Codex, OpenCode and Pi sessions. It sees only the agent processes it
starts itself, so it knows nothing of onerig's plans, lanes, approvals or
panel. Three ways on:

- (a) keep building onerig's own remote (26d, 26e);
- (b) use Happier for phone work on plain agent sessions and keep onerig's
  remote to onerig's own controls;
- (c) leave it as an inspiration only.

Decisions: none yet.
