# Working across registered projects

Design draft, 2026-12-15. The owner's report (a lead session in one project):
"while I work in one project my agent cannot work in another. It should be able
to work among the registered projects whenever it wants, check them, or at least
open a new session there, talk to that project's agent, direct it and get
feedback back."

## 1. What happens today

- A tab is bound to one folder when it is opened. Its session, its transcript,
  its worktrees and its runs all live in that folder's repository.
- `projects.toml` is a registry of named folders; `/project <name>` opens a
  **new tab** in that folder (`project_cmd.rs`, `open_project`). The owner can
  do this at any time; the phone can too. The *agent* cannot: nothing in the
  lead's tools names a project.
- The lead (`lead/`) has three tools: `delegate` (a worker task in **this**
  repository's worktree), `wait` (for delegated tasks), and `ask_owner` (a
  question to the owner, answered through `pending_question`).
- So a lead in `PMS-Backend` can neither read nor change `PMS`, and it cannot
  even ask the `PMS` session to do something. That is the gap the owner hit: a
  worker that could write was unusable because the task belonged to another
  project's folder.

`delegate` cannot simply grow a `project` argument: a run is one repository.
`Git`, the worktree, the branch, `state.repo`, the reviewer's diff and the
commit are all that repository's, and a task run in another one would have no
branch here, no base commit for the next task, and a commit that this session's
`/diff` and `/rewind` do not know. Delegating into another repository is a
second run there, not a task here.

## 2. The chosen shape: ask the other project's session

A tab is already a session with its own planner, its own transcript and its own
runs. The smallest thing that gives the owner what they asked for is a fourth
lead tool that answers a question through **another tab**:

```
ask_project { project: "PMS", message: "add the admin login page …", seconds: 900 }
```

What the tool does:

1. The core host posts a `HostEvent::ProjectAsk { id, project, message }` and
   blocks on the same condition variable `ask_owner` already uses, with a
   timeout (`seconds`, default 900, capped like the owner's question).
2. The screen, on its own thread, resolves `project` in `projects.toml`
   (`project_folder`, the same call `/project` makes), opens a **new tab** in
   that folder and sends `message` into it as a planner turn — exactly as if
   the owner had opened the tab and typed it.
3. When that tab's turn ends, the screen hands the answer back:
   `TurnResult::Answered(answer).reply`, or the failure's sentence. The waiting
   tool returns it to the lead as its result.

So the target project's agent reads its own repository, answers, and the lead
gets the answer; the whole exchange sits in the target tab's transcript as a
normal owner message and planner reply, and the requesting tab shows one line:
`lead → ask_project PMS: "add the admin login page …" — waiting` then the
reply's first line. Nothing is silent: both sessions record what happened.

## 3. The rules that keep it safe

- **A named project must exist.** An unknown name is the tool's error sentence,
  with the registry's names listed, never an open tab somewhere unexpected.
- **A busy target refuses.** If the tab being asked is working (a run, a turn,
  a lead question), the tool fails at once with "project PMS is busy"; it never
  queues a message behind work the owner is watching.
- **Depth one.** A tab answering a project ask does not itself get the tool: a
  lead that was asked from elsewhere cannot ask onward, so two sessions cannot
  call each other in a ring. The owner's own tabs in other projects keep the
  tool.
- **No implied permission.** The target tab keeps its own configuration: a lead
  there with `yolo` off can still only read, and turning it on stays the
  owner's `/yolo`. Asking a project is asking its agent, not gaining its rights.
- **A timeout, not a hang.** Past `seconds` the tool returns "no answer from
  PMS in 900 s" and the lead decides what to do; the target turn is not
  killed.
- **A fresh tab per ask in slice 1.** Reusing an existing tab for the same
  project is slice 2: it needs a rule for what to do when that tab has history
  and is mid-conversation, and a fresh tab is the least surprising behaviour
  while the shape is new.

## 4. What this does not do

- It does not let a lead *edit* another project. To change code there, the
  owner opens that tab (slice 2 reuses it) and works there, or asks its lead,
  which works in its own repository with its own review and commits. That is
  the right seam: every commit is still reviewed in the repository it lands
  in.
- It does not merge runs or move worktrees between projects.

## 5. Slices

1. **The tool and the relay** — **built 2026-12-15**, with two changes from
   the sketch above: the screen polls `LeadTools::take_project_ask` in
   `Screen::drain_all` instead of taking a `HostEvent` (no new event channel),
   and the answer travels back through the target tab's own `finish_turn`
   (`Tab.reply_to`), not a screen-level table. `mcp.rs` publishes the schema,
   `lead/mod.rs` holds `ProjectAsk`, `take_project_ask` and `answer_project`,
   `prompt.rs` describes the call, and the harness allow-lists in
   `adapter/claude.rs` and `adapter/codex.rs` gained `ask_project` — without
   that the lead could not call it. The target tab is always a new one.
2. **Reuse and discovery** — **built 2026-12-15** except the tool: an idle
   tab already in the asked project answers (the owner's active tab there
   first, else the newest idle one), and when every tab in that project is
   busy the ask is refused with "project X is busy" instead of opening a second
   tab behind the owner's work. Discovery is a `list_projects` tool (name and
   folder of every registered project; the host hands the lead's tools the
   `projects.toml` path when the lead starts), and the refusal for an unknown
   name repeats the registry ("registered: PMS, PMS-Backend") so a lead that
   guessed wrongly learns the names without another call.
3. **Work, not just talk** — **built 2026-12-27**: `delegate_in { project,
   title, instructions, acceptance, lane?, branch?, seconds? }` reuses
   `resolve_project_tab` to open or reuse an idle tab in the target project
   (refusing the asking tab's own repository, busy tabs, or unknown projects),
   starts one reviewed run there with `review_other_model = true` via
   `Tab::start_project_delegation`, tracks its records with `lead::RunCapture`,
   and returns the finished `TaskOutcome`. It shares the message's delegation
   limit (refunded on start refusal), blocks a second concurrent cross-project
   delegation, records the target run's tokens, and leaves the target run going
   on timeout.

The owner asked for slice 1 in as many words ("at least open a new session
there, talk to that agent, direct it and get feedback back"); slices 2 and 3 are
what makes it pleasant and then powerful.
