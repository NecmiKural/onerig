# Village and session leads

## What the web page does

Every open chat session is a hamlet, and every agent in it is its own
robot, labelled with its harness name. A hamlet has four buildings: the
hall for the lead, the study for the planner, the workshop for the worker
lanes and the tower for the reviewer. The hall sits above the others, as
the lead sits above its agents; in pipeline mode it stands empty. Opening
or resuming a tab adds a hamlet, closing one removes it, and a message to
an existing session keeps its hamlet.

A robot's pose says what its agent is doing:

- working: at its building with its tool moving, its antenna lamp green,
  the building's windows lit and, for a worker, smoke from the chimney;
- waiting for the owner: a "!" bubble over its head;
- idle: standing at its post;
- out of quota: sitting asleep with a drifting "zZ";
- failed: red X eyes and a red badge.

When work changes hands the receiving robot walks along the roads from the
previous agent's building to its own, carrying a parcel: planner to worker,
worker to reviewer, lead to worker, or a quota failover from a sleeping
lane to the next one in the workshop. The page finds handoffs by comparing
the working agent of each session in consecutive snapshots, so the server
sends no extra events. A handoff that starts and ends between two
snapshots is not shown.

It is always night in the village. `tileRect` paints the ground, and only the
ground, with a fifth to two fifths of each colour's light, so what is lit is
what is alive: a working agent's windows, the antenna lamps and the bubbles.
The roads are drawn as a circuit's traces, because the handoffs run on them.

The village has no page limit. Hamlets fill a grid of one to four columns,
by the map's width, and the map scrolls inside its frame. Spare cells of
the last row are vegetable gardens. A hamlet's place depends only on its
index and the column count, so a new session never moves the others.
With `prefers-reduced-motion` the robots keep static poses and do not
walk. The ground is painted once per layout into an offscreen canvas and
the robots on top of it at most every 90 ms, only while the page is
visible.

Transparent buttons over each hall, building and robot keep keyboard focus
and screen-reader labels out of the bitmap; a robot's button follows it
while it walks. The list view and the "Needs you" inbox list sessions as
before.

A working session's activity line carries the terminal's own indicator: the
spinner glyph of its elapsed second then the phase and the seconds so far
(`⠋ Executing · 12s`), in the map's hamlet label, the list view and the
panel's `Active:` line, and the dot beside it breathes in CSS so the phone
moves without another fetch. The server sends the seconds as `busy_secs`
(a whole number, absent when nothing runs), so one snapshot a second is
enough and an idle village sends none; `prefers-reduced-motion` stops the
breathing. Added 2026-12-14.

The paired client reads snapshots from the existing event stream. A change
to the session list, progress or a pending decision wakes the long poll.
The feed retains the existing remote output across target changes.

## The look

Owner's words, 2026-12-23: "tasarımlarımız çok cool, pratik, hacker vari
olsun". The page looks like the terminal it belongs to, and the desktop
window (`desktop/`, step 60) follows the same rules:

- One dark theme from the logo: ink `#0d1117`, text `#e6edf3`, sail `#3ccfc4`.
  The sail marks what can be used or is selected. States have the robots' lamp
  colours (green, amber, red, a dim blue) and always their word beside them.
- One monospace face from the system, one size with a smaller one for notes.
- Panes carry their title on the border, and the pane in use has a sail
  border, as in terminal tools. On a wide screen the panes scroll and the page
  does not, so the prompt is always in reach; on a phone it sticks to the
  bottom edge.
- Every frequent action has a one-letter key, named once in the markup's
  `aria-keyshortcuts`. The style sheet draws the key on the button from there
  and one listener presses it, so the two cannot disagree. Approve and Stop
  have none. A touch screen hides the keys and gets taller buttons.
- No glow, scan lines or animation beyond the lamp of a working agent.

## The side panel

The panel shows the selected session as a tree: the session, then the
lead, then its agents (without a lead, the agents sit directly under the
session). Selecting an agent, in the tree or on the map, shows its state,
its place in its role's chain (for example "2 of 3: codex → opencode →
pi"), its quota line, its current task and the last feed lines that name
its lane as a whole word. A line that starts with "tab N:" belongs to tab
N and is left out of every other tab's agents. Unnumbered lines come from
the remote target (or from a tab's own topic), so a lane used in two
sessions can still show an unnumbered line from the other one.

Under the progress bar the panel gives the run's and the session's tokens
and cost, in the terminal panel's own words. **Diff** opens the run's changes
in a dialog, with the task to show as a choice; the page asks for it when it
opens and does not follow later changes. **Settings** in the header is one form
for the whole configuration, not for a session, so it is not in the panel. It
reads its rows from the server and has no list of its own: a setting added to
`onerig-core/src/settings.rs` appears on the page, in `/settings` and on the
phone.

## Agents in the snapshot

Each tab also lists its agents, so the page can tell who is working now
rather than only which lanes could. `chat/village.rs` builds the list from
what the terminal panel already holds: the lane rows (status and quota),
the role chains and the active run. The order is the lead (lead mode with
a lane that can lead), the planner, every worker lane that is not off, and
the reviewer. The lead, planner and reviewer each show one lane: the first
of the chain that is not off, failed or out of quota, else the first that
is not off. Every worker lane is shown, so a quota failover is visible.

A lane's own status gives its resting state: `exhausted` or `0% left` is
`out_of_quota`, `failed` is `failed`, anything else `idle`. At most one
agent per tab is active, chosen by the first rule that matches:

1. A pending question: the lead (else the planner) is `waiting_for_owner`.
2. A run planning, executing or reviewing: the planner, the worker on the
   run's lane or the reviewer is `working`.
3. A lead turn: the lead is `working`. A planner turn or a side chat: the
   planner is `working`.
4. A proposed plan waiting for `/go`: the planner is `waiting_for_owner`.
5. A paused run: its worker is `waiting_for_owner`, or stays
   `out_of_quota`. A failed run: its worker is `failed`.

While a run's agents work the lead shows as idle: it is waiting on them.
Only an agent picked by rule 2 or 5 carries the run's current task. Lead
lanes are not in the panel, so a lead has no quota line.

Inspecting a hamlet or an agent is local to the browser. Changing the remote target uses
`/tab N`. The browser includes the expected session id on commands. The
screen checks it when draining the queue, after any intervening tab changes.
Commands still pass through the remote allowlist and plan approvals keep the
proposal id check.

## Inspiration and possible next step

Hamlet's [society](https://github.com/voxell-tech/hamlet/blob/main/docs/society.md)
puts the Hand above village leads. A lead can delegate and receive results.
Its [chat model](https://github.com/voxell-tech/hamlet/blob/main/docs/chat.md)
also allows direct conversations with agents. Its [islands](https://github.com/voxell-tech/hamlet/blob/main/docs/islands.md)
include houses for profiles. Onerig uses the session as its unit because
work, questions and the working directory already belong to a session.
The map borrows Hamlet's idea of showing each agent as a robot in a small
world with the lead above its agents; its art and code are onerig's own.

A future village coordinator could offer a single conversation across
session leads. For example, given “fix delivery and check the phone layout”,
it could propose reusing the delivery session and opening a second session
for the layout. Show the intended sessions, tasks and limits before work
starts. Each lead would receive its own assignment, report its outcome
and keep its own approval checks. The coordinator could then return one
summary with links to both hamlets and any unresolved questions.

This would require explicit cross-session routing, a record of assignments
and results, cancellation and bounded retries. Changing a shared remote
target mid-task is unsafe for delegation. Until that work exists the owner
chooses the target, and the lead in each session manages only its own work.
