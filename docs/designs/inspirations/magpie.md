# What onerig takes from magpie

Notes of 2026-12-02. [magpie](https://github.com/yetone/magpie) (Go, MIT) was
read at commit `f6c8864`: its README, `docs/reference.md` and parts of
`internal/gateway`. The owner's decisions are at the end.

## 1. What magpie is

A local model gateway at `127.0.0.1:3425` that speaks the OpenAI Chat, OpenAI
Responses, Anthropic Messages and Gemini APIs and translates between them.
Agents (Claude Code, Codex, pi, OpenCode and about ninety more) are pointed at
it by their base URL. Behind it sit the owner's API keys, subscriptions and
local models, pooled. When one account or model runs out, the next one
answers, and the agent never sees the error.

It works one layer below onerig. magpie routes single model requests;
onerig runs a workflow over whole agent processes (plan, approval, work in a
worktree, check, review, commit, hand-over). The two overlap only in "when
one runs out, the next takes over".

## 2. How one conversation survives a change of model

- **The conversation lives in the agent, not the model.** Model APIs keep no
  state: the agent sends the whole history with every request. magpie can
  therefore send each request to a different account or model, and the next
  one reads the same history. Nothing has to be carried over. The agent
  process itself never stops.
- **It stays on one account while that is worth it.** It identifies a
  conversation by a session header, or else by a hash of its first message
  (`conversationID` in `internal/gateway/gateway.go`). The account that
  answered keeps the conversation while the vendor's prompt cache pays off:
  within a turn, and across turns while the last request read and wrote
  1,024 or more cached tokens and came in the last five minutes
  (`stays=auto`; also `session`, `turn`, `off`, `strict`). Moving would
  lose the cache, which costs money and time, but not the context.
- **Vendor-specific state is carried by hand.** Reasoning that only its own
  vendor can read (Anthropic's signed thinking blocks, Gemini's thought
  signatures, OpenAI's encrypted reasoning) is kept by magpie and its key is
  hidden in the tool call's id, so it goes back to the vendor that made it on
  the next request (`reasoning_carry.go`, `gemini_sigstore.go`). Other
  vendors get the turn without it.
- **The next model must fit the conversation.** Routing can prefer the member
  with the smallest context window that still holds the conversation.
- **Tool calls, streaming and reasoning are translated** between the four
  APIs.

## 3. Where onerig stands

- **The planner chat already works this way.** Each planner turn sends the
  whole conversation in its prompt (`session::messages`), so when the planner
  role falls over from one lane to the next, the chat keeps its context.
- **A worker job does not.** The harness process holds the work in progress:
  what it read, what it tried, why. When its lane runs out mid-task, onerig
  starts the next lane with a hand-over (`.onerig/handover.md`): the task,
  the diff so far and the check's output. The reasoning and exploration of
  the interrupted attempt are lost, so the next lane partly starts over.
- **A Claude lane cannot be pointed at a gateway today.** The Claude adapter
  removes `ANTHROPIC_*` from the job's environment on purpose (no stray keys,
  the subscription sign-in only); `base_url` is accepted for `pi` lanes only.

## 4. Decisions (owner, 2026-12-02)

**Adopted: gateway lanes plus a richer hand-over.**

- **Gateway lanes (step 28).** A `claude`, `codex`, `opencode` or `pi` lane may
  name a local gateway (`base_url`, loopback only unless the owner says
  otherwise). Inside that lane, model and account changes then happen
  request by request, with no loss of context, as in magpie. onerig's own
  fail-over between lanes stays for when the whole lane is done.
  magpie, LiteLLM or any compatible gateway can serve. onerig still calls no
  model API itself and reads no credentials: the gateway does both, set up
  by the owner.
- **Continuation hand-over (step 29).** When a task moves to another lane mid
  attempt, the hand-over also carries what the interrupted attempt did: its
  tool steps (from its raw log) and its last assistant text, so the next
  lane continues where it stopped.

**Not inside onerig; later as a companion (step 31).** A gateway built into
onerig would break "onerig drives harness CLIs and never calls a model API
itself", need credentials onerig must not hold, and mean translating four
APIs with streaming, tool calls and signed reasoning, which is magpie's whole
product. A gateway lane gives the result now. The owner's follow-up of the
same day: later, an onerig gateway of our own as a separate, optional
companion (its own crate and binary, "an onerig plugin") that works with
onerig's lanes; the core keeps the rule, and the companion is the one place
that speaks model APIs.

## 5. Other ideas taken, by step

| Idea from magpie | Where in onerig |
|------------------|-----------------|
| Routing modes for a chain: `smart` (of the lanes with quota, the one that renews soonest), `pace` (most of its week left per hour) beside today's `order` | Step 14, once lanes report reset times |
| One view of what every plan has left (`magpie quota`) | Step 14: `onerig doctor` and the panel show each lane's remaining quota and reset |
| Keep a conversation on the account that answered while its prompt cache pays off | Step 18: revise attempts resume the same lane's session |
| Profiles: named sets of every role's setup, switched in one move | Step 22, with configuration revisions |
| Agents kept current: each CLI's version, and how to update it the way it was installed | Step 30: `doctor` says when a harness has a newer version |

## 6. Not taken

- **Reading the agents' sign-ins** (Claude Code's and Codex's files, the
  Keychain) to find subscriptions: onerig never reads credential stores.
- **Offering a Claude subscription as an API to other agents**: the same
  vendor-terms risk as the `agy` direct and M365 lanes, without an owner's
  need. (The owner asked for it on 2026-12-07, through the
  official CLIs rather than their sign-ins: step 45,
  `docs/designs/provider/concepts_brief.md`.)
- **Daily usage reports** to the project: onerig sends nothing about its user.
- **Masking secrets in prompts**: it needs to sit between agent and vendor; a
  gateway lane through magpie with masking on gives it.
