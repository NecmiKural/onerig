# What onerig could take from OpenViking

Notes of 2026-12-05. [OpenViking](https://github.com/volcengine/OpenViking)
(Python/C++, AGPLv3) was read at commit `2b68740`: its README, the concept
pages `docs/en/concepts/02-context-types.md`, `03-context-layers.md` and
`08-session.md`, and the gateway pages `docs/en/guides/15-gateway.md` and
`docs/en/gateway/05-long-conversations.md`. It was not installed or run, its
source code was not read. The owner's decisions are in section 5.

## 1. What OpenViking is

An open-source context database for AI agents (ByteDance / Volcengine) that
replaces opaque vector-store RAG with a `viking://` virtual filesystem
holding resources, memories, skills and sessions (`ls`, `tree`, `read`,
`write`, `grep`, `find`).

It runs as a Python 3.10+ server (`openviking-server`) backed by a configured
VLM/LLM and embedding model. Semantically processed directories carry generated
L0 (`.abstract.md`, ~256 characters) and L1 (`.overview.md`, ~4,000 characters)
sidecars so agents can judge relevance before loading L2 full files.

Coding agents (Claude Code, Codex, OpenCode, Pi, Antigravity, Cursor and
others) connect either through per-agent plugins (hooks + MCP) or through
**OpenViking Gateway**, a model API proxy for Anthropic Messages, OpenAI Chat
Completions and OpenAI Responses that recalls memories, exposes memory tools,
saves finished turns and compacts long conversations.

It solves a different problem than onerig. OpenViking targets long-term
cross-session user memory and document retrieval with an active daemon and
background LLM calls. onerig stays a single lightweight Rust binary with no
daemon and no direct model API calls in core, focused on mid-task continuity
when a task switches across harness lanes.

## 2. Where the two overlap

| OpenViking | onerig today |
|------------|--------------|
| **Inspectable Markdown memory**: `viking://~/memories/...`, editable Markdown with `memory_diff.json` audit logs | Step 16: `.onerig/memory.md` in the main folder, append-only Markdown (preamble + newest 12 KiB to the planner), with no database or daemon |
| **Session archival and structured summaries**: `messages.jsonl` plus generated summary (`Intent \| Result \| Status`, key steps, key concepts, pending tasks) | `.onerig/sessions/<id>/transcript.jsonl` plus step 29 continuation hand-over (`last_steps`, `last_output_tail`, diff and check output in `crates/onerig-core/src/prompt.rs`) |
| **Context across different coding agents**: shared `viking://` store via plugins or gateway | `.onerig/handover.md`, step 18 same-lane session resume, step 15b `copass` hand-over, and step 28/31 gateway lanes |
| **Model API gateway**: Anthropic Messages, OpenAI Chat Completions and OpenAI Responses proxy with recall, compaction and plugin-coexistence opt-out | Step 31: `onerig-gateway`, a loopback pass-through proxy for the same three APIs focused on fail-over, conversation stickiness and quota state |

## 3. Ideas worth a closer look

1. **L0 / L1 / L2 layered hand-over and run context (no LLM, no DB).**
   Today `crates/onerig-core/src/prompt.rs` caps the inline diff at 60 KiB,
   `last_output_tail` at 4 KiB and `last_steps` at 40 lines, discarding what
   exceeds the cap as `[truncated]`; `.onerig/memory.md` similarly caps at
   12 KiB. Because every worker harness already reads files natively,
   `.onerig/runs/<id>/` can serve as a layered context tree: keep the inline
   worker prompt lean (L0/L1: task, failure/revise reason, `diff --stat`,
   check/review issues and file pointers) while storing uncut L2 artifacts on
   disk (full `diff.patch`, full previous attempt log/steps, full check output
   and summaries of earlier completed tasks in the same run). Small or cheaper
   workers are not flooded, and nothing is permanently lost to truncation.
2. **Structured attempt hand-over and optional worker scratchpad.**
   OpenViking summarizes sessions under fixed headings (Intent/Result/Status,
   Key steps, Key concepts, Pending tasks). Step 29 already captures up to 40
   raw tool steps (`prompt.rs`). Without extra LLM calls, onerig can group an
   interrupted attempt's steps deterministically (files read, files edited,
   commands run, blocked or failed commands) and optionally instruct workers on
   multi-step tasks to jot brief working notes and remaining items into a
   run-local scratchpad (such as `.onerig/runs/<id>/progress.md` or a
   worktree-local hand-over note) so the next lane inherits reasoning and
   remaining work rather than only a tool trace.
3. **Experience / pitfall memory beside run logs (evolving step 16).**
   OpenViking separates `events` (what happened) from `cases`/`experiences`
   (what failed and what worked). Today `.onerig/memory.md` records only `done`
   runs (files, attempts, revises, last check) and feeds only the planner
   (`docs/designs/memory/design_draft.md`). Repeated `revise` notes and
   recurring `check` failures are dropped once a run finishes. A
   plain-Markdown pitfalls/lessons section (populated deterministically from
   review issues or `/memory` commands) could feed a short bounded block to
   workers as well, preventing different lanes from repeating the same
   project-specific mistakes.
4. **`onerig-gateway` context-window awareness (for steps 31c / 31d).**
   OpenViking Gateway tracks per-upstream model context windows and steps aside
   when a client already manages its own context/memory so it does not
   double-inject. As `onerig-gateway` adds mixed-vendor fail-over (steps
   31c/31d), knowing each member's context window (to skip members too small
   for the incoming conversation, matching `docs/designs/inspirations/magpie.md`
   section 2) avoids futile fail-over calls that immediately fail with
   context-length errors.

## 4. Not taken

- **The Python server, vector index and embedding/VLM requirement:** breaks
  onerig's single Rust binary, zero-daemon and zero-core-API-call rules while
  adding latency and token cost.
- **Automatic per-turn LLM memory extraction and compaction in core:** spends
  quota and money in the background, working against onerig's core goal of
  preserving quota.
- **The `viking://` virtual filesystem protocol and Web Studio:** real files
  under `.onerig/` are already native to every coding agent and to standard
  editors and git.
- **Copying code or schemas from OpenViking:** AGPLv3 license; take
  architectural ideas only and write clean-room Rust designs.
- **Installing OpenViking or its agent plugins:** only if the owner explicitly
  chooses to run it alongside onerig.

## 5. Open questions for the owner

Which (if any) of these ideas should become a design draft or tracker step?

- (a) **L0/L1/L2 layered hand-over + grouped attempt steps** (highest impact
  for cross-lane continuity in `prompt.rs` / `run/execute.rs`);
- (b) **Worker scratchpad** for mid-task reasoning transfer across lane
  switches;
- (c) **Pitfall / review-lesson memory** extending `.onerig/memory.md` (and
  optionally feeding workers a bounded snippet);
- (d) **Context-window awareness** folded into `onerig-gateway` step 31c;
- (e) Leave as an inspiration note only for now.

Decisions (owner, 2026-12-05): adopt (a), (b), (c) and (d) where useful,
staged by value. Items (a), (b) and (c) become step 37
(`docs/designs/context/concepts_brief.md`, split into 37a, 37b and 37c,
extending step 36's budgeted hand-over); item (d) folds into
`onerig-gateway` step 31c.
