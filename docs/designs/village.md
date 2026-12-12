# Village and session leads

## What the web page does

A house is one open chat session. The robot shows that session's activity.
Opening or resuming a tab adds a house. Closing a tab removes it from the
map. A message to an existing session keeps the same house. The map groups
tabs in sets of four and the list shows the whole village.

The paired client reads snapshots from the existing event stream. A change
to the session list, progress or a pending decision wakes the long poll.
The snapshot carries the last selected lane and the configured role chains.
A chain gives the order of candidates. It cannot say which model is running
right now. The feed retains the existing remote output across target changes.

Inspecting a house is local to the browser. Changing the remote target uses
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

A future village coordinator could offer a single conversation across
session leads. For example, given “fix delivery and check the phone layout”,
it could propose reusing the delivery session and opening a second session
for the layout. Show the intended sessions, tasks and limits before work
starts. Each lead would receive its own assignment, report its outcome
and keep its own approval checks. The coordinator could then return one
summary with links to both houses and any unresolved questions.

This would require explicit cross-session routing, a record of assignments
and results, cancellation and bounded retries. Changing a shared remote
target mid-task is unsafe for delegation. Until that work exists the owner
chooses the target, and the lead in each session manages only its own work.
