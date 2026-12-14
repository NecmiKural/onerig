# What onerig could take from PAL/Zen and OmO

Notes of 2026-12-14. Read at their current main/dev: the READMEs of
[`jray2123/zen-mcp-server`](https://github.com/jray2123/zen-mcp-server),
[`199-mcp/mcp-zen`](https://github.com/199-mcp/mcp-zen),
[`BeehiveInnovations/pal-mcp-server`](https://github.com/BeehiveInnovations/pal-mcp-server)
(Zen, renamed) and
[`code-yeongyu/oh-my-openagent`](https://github.com/code-yeongyu/oh-my-openagent)
with [`omo.dev/docs`](https://omo.dev/docs), plus PAL's
`docs/tools/clink.md` and `docs/context-revival.md` and OmO's
`docs/reference/features.md`. The mcpmarket listing is a directory entry for
Zen and adds nothing. Nothing was installed and no source code was read. The
owner's decision is in section 5.

## 1. Three different shapes

- **PAL MCP (formerly Zen)** is a Python MCP server (`uvx`) that gives one
  agent — Claude Code, Codex CLI or Gemini CLI — extra models as *tools*:
  `chat`, `thinkdeep`, `challenge`, `consensus`, `codereview`, `precommit`,
  `debug`, `analyze`, `refactor`, `testgen`, `secaudit`, `docgen`,
  `planner`, `listmodels`, `clink` (a CLI-to-CLI bridge) and `continuation`
  (a thread id that survives a context reset). `mcp-zen` is an npx wrapper
  around Zen; `jray2123/zen-mcp-server` is a fork of it.
- **OmO** is a whole harness, not a tool: a fork of `pi` (`senpi`) with one
  main agent that delegates through a `task` tool by *category*
  (`visual-engineering`, `architect`, `ultrabrain`, `deep-low`, `deep-high`,
  `artistry`, `quick`, …) to four curated read-only agents (`explore`,
  `librarian`, `plan-consultant`, `plan-reviewer`). Every role, category and
  agent carries its own model chain, a *model profile by intent*
  (`capable`, `deep work`) resolves the session model and prints which rungs
  it skipped, and a "Kibitzer" — a small, cheap model beside the main agent —
  reads a git repository of markdown memories and nudges the main agent
  before it repeats a mistake. Keyword triggers (`ultrawork`, `mass ulw`)
  inject the mode prompts.

## 2. Where the two overlap, and onerig already ships it

| PAL/Zen or OmO | onerig today |
|----------------|--------------|
| `codereview`, `precommit` | the reviewer chain and `[run] review_other_model`: every delegated diff is reviewed on another model, and a failed review stops the commit |
| `consensus` (models argue), OmO `plan-reviewer` | `second_opinion` in lead mode, and the planner chain's own reviewer turn |
| `clink` (spawn another CLI as a subagent) | `delegate`/`wait` over MCP: the lead gets workers in a separate worktree; `onerig raw` for a harness's own screen |
| `continuation`, `context-revival` | session resume (step 18), `handover.md` and the step 29 continuation hand-over across harnesses |
| OmO memory ("Kibitzer" store) | step 16 `.onerig/memory.md`, append-only, with the newest 12 KiB to the planner and the lessons to workers |
| OmO model chains, per-role picks | `roles.*` chains, `/model` per role, quota-aware failover with hand-over (step 14b) |
| OmO `omo setup` carrying keys and MCP servers over | `/profile` and the configuration history |

So the easy reading is wrong: onerig is not missing "multi-model". What it
lacks is where the two projects put their *judgement*: a cheap check before
the work, a stance in the second opinion, and a way to name an intent
instead of a model.

## 3. What is worth taking

1. **A Kibitzer (OmO).** onerig hands the worker its lessons but never
   checks them against the task in front of it. A cheap lane could read
   `.onerig/memory.md`, the plan's first task and the run's goal, and write
   three to five lines into the worker's prompt ("the last three runs that
   touched `session.rs` broke the CRLF fixture; do not rewrite it"). One
   cheap call per run, no new dependency, and the failure mode is a slightly
   longer prompt. Maps to step 16 (memory) and step 46 (lead mode, where the
   prompt is built in `lead::turn`).
2. **A stance in `second_opinion` (Zen `consensus`).** The tool returns one
   more opinion; Zen asks two or three models to argue *for* and *against*,
   then synthesizes. Two cheap lanes with an explicit stance, and the
   reviewer's own turn as the synthesis, would make the lead's decisions
   better for a few cents. Maps to step 46 slice 2 and 14b.
3. **Intent profiles (OmO `model_profile`).** A named resolution —
   `capable`, `deep`, `quick` — walked down the configured chains to the
   first model a lane can actually serve, with a notice naming the pick and
   the rungs it skipped. onerig's `/model` makes the owner edit a role's
   chain by hand; a profile is the same chain, resolved and explained.
   Maps to steps 16c and 47 (profiles) and the `/model` picker.
4. **Roles on a consult call (PAL `clink`).** `clink` names a CLI *and* a
   role (`planner`, `codereviewer`), passes files as references rather than
   contents, and returns only the answer. onerig's `delegate` returns diffs
   and `second_opinion` returns an opinion with no role prompt; a
   `consult(lane, role, files)` that opens those files in a read-only turn
   would cover OmO's `explore`/`librarian` too. Maps to step 46.
5. **Per-lane context-window awareness (Zen's "smart file handling", OmO's
   chains).** The lane that receives a long hand-over should be one whose
   window fits it. Step 31c already carries this as an open question; nothing
   read here changes that plan, it only confirms the direction is common.

## 4. What not to take

- A Python MCP server and a daemon in the middle: onerig's core never calls a
  model API and the OS process is the interface (design section 1). PAL's
  shape would put a second runtime between onerig and its lanes.
- `--yolo` flags on the sub-CLIs (`clink` ships `--dangerously-bypass-…`,
  `--permission-mode acceptEdits`): onerig's guard and permission rules are
  the reason it exists; the note in `clink.md` itself says the presets belong
  in trusted workspaces only.
- Keyword triggers (`ultrawork`, `mass ulw`): onerig's `/go` and lead mode
  already decide when to plan and when to work; a magic word hides that.
- Letting an external CLI edit inside the lead's session: onerig's rule is
  that the lead never edits and every delegated diff is reviewed on another
  model.

## 5. The owner's decision

Open: which of the three (Kibitzer, stance in `second_opinion`, intent
profiles) to build first. The cost of each is one cheap lane's call per run
or per session; none needs a daemon, a new dependency or a protocol change.
