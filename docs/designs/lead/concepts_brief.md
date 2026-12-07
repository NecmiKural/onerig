# Concepts brief: lead mode, one agent that decides and delegates (step 46)

The owner's idea, 2026-12-08: "We work as planner, reviewer and worker.
Instead of strict roles like these, maybe a more flexible structure: the
agent that starts, the chosen agent, makes the decisions. If a plan is
needed it plans, if thinking is needed it thinks, if research is needed it
researches, but when it comes to doing the work, it gives the legwork to a
model like cheap-worker. If another model's view is needed, it uses that,
for a check and so on." This brief records the owner's decisions and the
direction for the design draft (`design_draft.md`, not written yet).

## 1. Decisions already made (owner, 2026-12-08)

- **Lead mode sits beside the fixed pipeline, and is the default.** The
  pipeline (planner, `/go`, worker, reviewer) stays, one setting away.
- **onerig always checks.** Every diff a worker makes for the lead is
  reviewed by another model before it is committed, whether or not the lead
  asks. The lead may ask for more opinions.
- **The lead is read-only.** It reads, searches, runs read-only commands
  and researches; every change goes through a worker in a worktree, under
  the worker guard (step 17).
- **One resumed session.** The lead's harness session is resumed on each
  of the owner's messages (step 18's resume flags), so it keeps what it read
  and decided. When the lead's lane changes, a hand-over carries it over
  (steps 36 and 37).
- Designed and built in a cloud session with `cheap-worker`, under the
  usual rules of `docs/STATUS.md`, after steps 36 and 37 land, since the
  lead's hand-over leans on them.

Answers to open questions 1 to 4 (owner, 2026-12-08):

- **The lead delegates on its own, within the limits.** No approval before
  worker quota is spent; past a per-message limit the lead asks the owner
  through `ask_owner`. Every diff is still reviewed before it is committed.
- **Second opinions use the reviewer chain**, preferring a vendor other
  than the lead's. No `advisor` chain.
- **One task at a time at first:** one worktree per session; several tasks
  at once stays a later slice.
- **The lead's shell is read-only git only:** an allowlist such as
  `git log`, `git diff`, `git status`, `git show` and `git grep`. Tests run
  through a worker and onerig's check (step 20), not in the lead.

## 2. What exists today (checked at `0bd3532`)

- **The pipeline** (`docs/designs/chat/design_draft.md` sections 1 and 6):
  the owner's text is a planner turn, a fresh job on `roles.planner`
  (Claude `opus` by default) with `--tools Read Glob Grep`,
  `--disallowedTools AskUserQuestion Agent`, `--permission-mode dontAsk` and
  `--no-session-persistence`, answering `{reply, goal, tasks}`. `/go` turns
  a proposal into a run; each task goes to the first available worker lane
  in a worktree on `onerig/<run id>`; the reviewer (Claude `sonnet`) judges
  the diff; an approved task is committed. onerig never merges or pushes;
  it names the branch.
- **What the lead would reuse whole:** lanes and chains, quota fallback
  with a hand-over, worktrees, the worker guard, the check before review
  (step 20), same-lane resume (18), quota windows (14b), the run panel, the
  phone and the web page.
- Today's Claude jobs run with `--safe-mode`, and their `init` event lists
  no MCP server (base design section 9.1).
- The first concepts brief (`docs/designs/concepts_brief.md`, Direction 1)
  already named "exposing onerig to an interactive Claude Code session as
  an MCP server" as a later front-end over the same core. Lead mode is that
  idea grown: onerig starts the lead itself and gives it the tools.
- The owner already works this way by hand with Claude Code: a lead session
  plans and reviews, a `cheap-worker` subagent writes the code, the lead
  reads the diff.

## 3. Direction (to be drafted)

1. **Roles become uses.**
   - `lead`: a chain like the others; the agent that decides. Its default
     is the planner's chain.
   - `worker`: as today.
   - `reviewer`: as today, and also the default for the lead's second
     opinions (open question 2).
   - `planner`: kept for pipeline mode.
   - `mode = "lead"` (default) or `"pipeline"` in the configuration and in
     a profile (step 22).
2. **The lead's turn.** The owner's message resumes the lead's session (the
   first one starts it with the lead's role prompt). The prompt says: you
   decide; plan, think and research as the work needs; you cannot change
   files; get changes made with onerig's tools; every change comes back
   reviewed. Its own tools are read-only: Claude's `Read Glob Grep` and web
   search and fetch; Codex with `--sandbox read-only`; OpenCode with its
   write tools denied.
3. **onerig's tools, through MCP.** onerig gives the lead's harness an MCP
   server, `onerig mcp --session <id>`, which the harness starts over stdio
   and which talks to the running chat screen through a local socket only
   the owner's user can open.
   - `delegate(title, instructions, acceptance, lane?)`: a task for the
     worker chain in the session's worktree, run exactly like a pipeline
     task (guard, check, quota fallback, hand-over). It returns a task id
     at once.
   - `wait(task_ids, seconds)`: returns when a task ends or the time is up,
     with its status, the worker's summary, `git diff --stat`, the check's
     result and the review's verdict and issues. Delegating and waiting are
     separate calls because harnesses cut off long tool calls (Codex's MCP
     tool time limit is believed to default to 60 s, `tool_timeout_sec`; to
     confirm).
   - `second_opinion(question, task_id?, lane?)`: one read-only job on the
     reviewer chain or a named lane, preferring a vendor other than the
     lead's, with the task's diff when a task is named; returns its answer.
   - `ask_owner(question, choices?)`: shown on the chat screen, the phone
     and the web page (with buttons where the phone has them, step 26c); the
     answer goes back to the lead.
   - `status()`: lanes, their quota, and the session's tasks.
4. **The check onerig keeps.** A delegated diff is committed to the
   session's branch only after the reviewer chain approves it, on a model
   other than the worker's, with today's fix rounds. The lead gets the
   verdict and decides what comes next (delegate a fix, ask for another
   view, move on). Nothing is merged or pushed, as today.
5. **Limits.** Per owner message: at most a set number of delegations, one
   task at a time at first (one worktree), and a token or cost cap; the
   panel shows them. Esc stops the lead and pauses its tasks.
6. **The lead's own quota.** When the lead's lane runs out, onerig moves the
   lead to the next lane of the `lead` chain with a hand-over (36, 37);
   running tasks go on, and the new lead finds them through `status()`.
7. **Which harnesses can lead.** Those that take an MCP server and resume a
   session: `claude` (`--mcp-config`, `--resume`), `codex` (`-c
   mcp_servers.<name>...`, `exec resume`) and `opencode` (`mcp` in its
   configuration, `--session`). `agy`, `pi`, `hermes` and `command` cannot
   lead until that is checked; they still work as workers.
8. **What the owner sees.** The transcript shows the lead's replies and one
   line per tool call ("delegated T3 to deepseek", "review: approved",
   "asked gpt-5 for a second opinion"); the panel shows tasks as today; the
   phone and the web page get the same lines.
9. **Pipeline mode is unchanged:** `mode = "pipeline"` gives today's
   planner, `/go`, worker and reviewer, and `@<lane>` still works in both.

## 4. Risks

- **Cost.** The lead is usually the most expensive model and its session
  grows; resuming keeps its cache warm, and step 36's budgets apply.
- **Less predictable.** A lead may delegate too much or go round in
  circles; the limits of item 5 and the tool lines in the log are the
  guard.
- **The MCP server's lifetime.** The harness starts it, so it must find the
  chat screen's socket and fail cleanly when the screen is gone.
- **Who may use the socket.** Whatever reaches it can start workers: a
  socket only the owner's user can open, with a per-session token.
- **Testing.** A scripted fake harness that calls the MCP tools, as
  `crates/onerig-gateway/examples/harness_check.rs` does for the gateway,
  with fixtures from the owner's live run.

## 5. Open questions for the draft

Questions 1 to 4 are answered in section 1: the lead delegates on its own
within the limits, second opinions use the reviewer chain, one task at a
time at first, and the lead's shell is read-only git only.

5. The default limits: delegations per message, tokens or cost.
6. Does the lead get the worker's whole diff, or the stat, the summary and
   the review (cheaper), reading files itself when it needs more?
7. A `/mode` command in the chat, or the configuration and profiles only?

## 6. Slices (to refine in the draft)

1. `onerig mcp` with `delegate` and `wait`, one task at a time, the review
   onerig enforces, a `claude` lead, and `mode` with lead as the default.
2. `second_opinion`, `ask_owner` and `status`; the tool lines on the phone
   and the web page.
3. The lead's own quota fallback with a hand-over (needs 36 and 37).
4. `codex` and `opencode` leads.
5. Several tasks at once.
