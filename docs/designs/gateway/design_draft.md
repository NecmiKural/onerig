# An onerig gateway of our own (build step 31)

Draft 2, 2026-12-02, after one independent review of draft 1 (section 15).
Step 31 in `docs/STATUS.md`. The idea and the reasons it lives outside
onerig are in `docs/designs/inspirations/magpie.md` (section 4). The
owner's decisions are in section 13.

## 1. Goal and limits

`onerig-gateway` is a separate, optional program: its own crate and binary
in this workspace, installed apart (`cargo install onerig-gateway`). It
listens on this computer only and speaks the model APIs that onerig's
gateway lanes already use:

| Lane (step) | API the harness speaks | Gateway endpoint |
|-------------|------------------------|------------------|
| `claude` with `base_url` (28) | Anthropic Messages | `POST /v1/messages` |
| `codex` with `provider = "gateway"` (28b) | OpenAI Responses | `POST /v1/responses` |
| `opencode` with `base_url` (28c) | OpenAI Chat Completions | `POST /v1/chat/completions` |

Behind each endpoint the owner lists **groups**; a group has **members**,
each an upstream API with its own key and model. A lane names a group as its
model. When a member runs out (429, an empty balance, an overloaded
service), the same request goes to the next member before the harness sees
any error, so the harness process keeps its whole context. When every member
of a group is out, the gateway answers with the API's own rate-limit error
and tells the harness not to retry; the harness fails, onerig classifies
that as `Quota` as it does today, and onerig's chain moves to the next lane
with a hand-over.

So the work is split in two layers, as in magpie.md section 1: the gateway
moves single requests between keys of one lane without losing anything;
onerig moves whole tasks between lanes.

What it adds over magpie or LiteLLM behind a gateway lane: it is set up for
onerig's lanes (it prints the lanes to add), its token is shared with onerig
without a setting, and its state shows in onerig's panel, `doctor` and
worker selection (31b).

**The core rule is kept.** The `onerig` binary and `onerig-core` still never
call a model API and never hold a vendor key. The companion is the one
place that does. onerig reads three small files the companion writes (the
endpoint record, the token and the status file, sections 5 and 6), nothing
else.

Limits of the first version (31a):

- **API keys and local models only.** Never a subscription, never an
  agent's sign-in files or the Keychain (magpie.md section 6).
- **No translation between APIs.** A group speaks one API, and only its own
  endpoint serves it. Claude Code on an OpenAI-only model is step 31d.
- **One vendor per group.** A conversation never moves between vendors, so
  reasoning that only one vendor can read (Anthropic's signed thinking) is
  never sent to another. Mixed groups are step 31c.
- **One member per `responses` group.** Codex replays OpenAI's encrypted
  reasoning, which is believed to be readable only by the organisation that
  made it, so even two OpenAI keys cannot share a conversation safely until
  31c removes that reasoning on a move. A `codex` lane still gets the token,
  the clean group-out answer and the status in 31a.
- **This computer only.** It listens on a loopback address and nothing else.
- Not a cache, not a secret mask, no prompt logging, no rate-limit
  bookkeeping beyond each member's state.

## 2. Build steps

| Step | What | Done when |
|------|------|-----------|
| 31a | The companion: `gateway.toml`, `check`, `serve` and `status`; the three endpoints passed through to members of one API; stickiness, fail-over before the first event and clean stream endings; member and key states from status codes and bodies; the token and the endpoint record; the status file and the log. In onerig: the three adapters send the token to the companion, and the data home is found by one function in `onerig-core`. | Tests with fake upstreams pass; the harness check and the owner's live run of section 12 |
| 31b | onerig reads the status file: one `quota::current_for_lane` gives each lane's report, so worker selection passes over a group with no ready member until its first renewal and a ready group clears an old mark; the panel and `doctor` show the group; `onerig gateway <args>` runs the companion. | Tests pass; the owner sees a group's state in the panel during a live run |
| 31c | Groups with members of several vendors or organisations: reasoning another vendor or organisation cannot read is removed from a request before it goes there (own section in a later draft). | Later |
| 31d | Translation between APIs, Messages and Chat Completions first (own design). | Later |

## 3. Configuration: `gateway.toml`

Beside onerig's global configuration (`$XDG_CONFIG_HOME/onerig/gateway.toml`,
else `~/.config/onerig/gateway.toml`, the same rule as `config.toml`), or
the file given with `--config`. It is never read from a project folder, and
onerig never writes it (like `remote.toml`, step 26).

```toml
listen = "127.0.0.1:4610"

[upstreams.anthropic-work]
api = "messages"
url = "https://api.anthropic.com"
key_env = "ANTHROPIC_KEY_WORK"

[upstreams.anthropic-home]
api = "messages"
url = "https://api.anthropic.com"
key_env = "ANTHROPIC_KEY_HOME"

[upstreams.deepseek-anthropic]
api = "messages"
url = "https://api.deepseek.com/anthropic"
key_env = "DEEPSEEK_API_KEY"
key_header = "bearer"

[upstreams.deepseek]
api = "chat"
url = "https://api.deepseek.com/v1"
key_env = "DEEPSEEK_API_KEY"

[upstreams.ollama]
api = "chat"
url = "http://127.0.0.1:11434/v1"
# no key_env: a local model

[groups.claude-api]
api = "messages"
members = [
  { upstream = "anthropic-work", model = "<an Anthropic model id>" },
  { upstream = "anthropic-home", model = "<an Anthropic model id>" },
]

[groups.deepseek-claude]
api = "messages"
members = [{ upstream = "deepseek-anthropic", model = "deepseek-chat" }]

[groups.deepseek-coder]
api = "chat"
members = [{ upstream = "deepseek", model = "deepseek-chat" }]
```

- `listen` is `<address>:<port>` with the address `127.0.0.1` or `[::1]`;
  anything else is refused. The default is `127.0.0.1:4610`, not magpie's
  `3425`, so the two can run side by side. `serve` says plainly when the
  port is taken.
- An upstream has `api` (`messages`, `responses` or `chat`), `url`, and
  optionally `key_env`, `key_header`, `vendor` and `proxy`.
- `url` is written the way each API's own clients take it, so the owner can
  paste what the vendor documents: for `messages` without `/v1` (as
  `ANTHROPIC_BASE_URL`; the gateway appends the request's whole path,
  `/v1/messages`); for `responses` and `chat` with `/v1` (as
  `OPENAI_BASE_URL`; the gateway appends what follows `/v1`). A trailing
  slash is dropped.
- `url` must be `https://`, except to a loopback host (`127.0.0.1`,
  `localhost`, `[::1]`), where `http://` is allowed for local models. A
  `user@` part is refused.
- `key_env` names an environment variable of the gateway's own process; the
  key is read once at start and kept in memory only. It is never written to
  any file, the status file, the log or the screen. Without `key_env` no
  key is sent. A member whose variable is unset or empty is disabled with a
  message at start; the other members still serve.
- `key_header` is `x-api-key` or `bearer`; the default is `x-api-key` for
  `messages` and `bearer` for the others.
- `vendor` defaults to the URL's host. Two hosts of one vendor (a regional
  endpoint) may share it by naming it.
- `proxy`: by default no proxy is used, whatever `HTTPS_PROXY`, `HTTP_PROXY`
  or `ALL_PROXY` say (ureq would read them otherwise). `proxy = "env"` uses
  those variables, `proxy = "<url>"` names one. A loopback upstream never
  uses a proxy, so a local model's traffic never leaves the computer.
  Redirects are never followed.
- A group has `api` and `members`, in order. Each member names an upstream
  of the same `api` and the `model` sent upstream. 31a refuses a group whose
  members have different vendors, a `responses` group with more than one
  member, a group with no members, the same upstream twice in one group,
  and an unknown upstream.
- Group names are the models onerig's lanes name: 1 to 64 characters of
  `a-z`, `0-9`, `.`, `_`, `-` and `/`.
- Unknown keys are refused, so a typo does not silently change behaviour.
- The file is read at start; a change takes effect when `serve` is
  restarted.

## 4. Requests

### 4.1 Endpoints

- `POST /v1/messages` and `POST /v1/messages/count_tokens` for `messages`
  groups; `POST /v1/responses` and any `POST /v1/responses/<more>` (Codex
  may call `/v1/responses/compact`) for `responses` groups;
  `POST /v1/chat/completions` for `chat` groups. The query string (Claude
  Code sends `?beta=true`) is passed on.
- The group is the request body's `model`. An unknown group, or a group of
  another API than the endpoint, gets a 404 or 400 in the endpoint's error
  shape naming the groups that endpoint serves.
- Anything else is a 404. No harness was found calling `GET /v1/models`, so
  it is not served in 31a.

### 4.2 Choosing a member

- A request belongs to a **conversation**: for `messages`, the body's
  `metadata.user_id` (Claude Code 2.1 sends
  `user_<device>_account_<uuid>_session_<id>`); for `responses`, the body's
  `prompt_cache_key`, else the `session_id` header; otherwise, and for
  `chat`, a SHA-256 of the system text and the first user message (the
  text of their text blocks, so a moving `cache_control` mark does not
  change it).
- A new conversation takes the first **ready** member of the group, in the
  listed order. It then stays on that member while the member answers, so
  the vendor's prompt cache keeps paying off (magpie's reason): its member
  is tried first when it is ready. When its member fails or is not ready,
  the request goes to the other ready members in the listed order (4.4),
  and the member whose answer goes to the harness becomes the
  conversation's member and stays so. It becomes so when that answer
  starts: for a stream, when its relay starts, so a request of the same
  conversation made while the stream runs follows it. A request that
  ends with the group out, or with the last answer passed on because
  every member failed starred, leaves the conversation's member as it
  was.
- The map from conversation to member lives in memory, per group (Claude
  Code sends one session to two groups, its main and its small model): at
  most 10,000 entries, an entry unused for 24 hours is dropped, and when
  it is full the entry unused the longest goes. A restart forgets it,
  which only costs one cache miss per conversation.
- `count_tokens` goes to the conversation's member (or the first ready
  one), and its answer never changes any state or the map.

### 4.3 Passing a request on

- Checks come in this order, each refusing with the endpoint's error shape
  before anything more is read: `Host`, `Origin`, the token (section 5),
  `Content-Length` (at most 32 MiB, else 413; a body without a length is
  refused with 411), a free slot (at most 32 requests at a time, else 503),
  then the body.
- The body is passed on **byte for byte** except the top-level `model`
  value: serde_json's `raw_value` feature reads only the top level as
  borrowed raw values, the byte span of `model` is found, and the member's
  model is spliced in. Nested values (tool schemas, whose key order matters
  for structured output) are never parsed or reordered, and no copy of the
  parsed body is kept. A body that is not a JSON object, or has `model`
  twice, gets a 400.
- Request headers passed on: `content-type`, `accept`, `user-agent`,
  `anthropic-version`, `anthropic-beta` and `openai-beta`. Every other
  header is dropped, including the inbound `authorization` and `x-api-key`.
  The member's key is added in its `key_header`.
- Limits on the upstream (ureq 3): 10 s to connect, 90 s to the response
  headers, and an idle limit of 300 s between reads (`timeout_per_read`,
  which restarts on each read). No total limit on a body, so a long answer
  is never cut. Once 3 minutes have passed since the request came in
  without a first event reaching the harness, no further member is tried,
  so a request the harness has given up on does not keep trying member
  after member. It then ends on the members tried so far: their last
  answer is passed on when every one of them failed with a starred row
  (4.4), else the group gets the answer of 4.5.
  A member already being tried is not cut at 3 minutes: its own limits
  (90 s to the headers, the idle limit) end it (section 13, decision 5).
- **Holding back until the first event.** For a streamed answer (a 2xx with
  `content-type: text/event-stream`), the gateway keeps the bytes until the
  first complete event that is not a ping (at most 64 KiB). Anthropic and
  OpenAI can answer 200 and then send an error as that first event
  (`event: error` with `overloaded_error`, `response.failed`, a `data:`
  object with `error`); the gateway then treats it like the matching status
  in 4.4 and tries the next member. Otherwise it sends the status, the
  `content-type` and `request-id`/`x-request-id` headers and the held
  bytes, and copies the rest as it arrives, flushing after each read, so
  events reach the harness one by one.
- A non-streamed answer (`count_tokens`, a structured planner answer) is
  read whole (at most 32 MiB) and sent with its length.
- Responses are written through `tiny_http`'s `into_writer` with chunked
  encoding, because its usual `respond` copies into a buffering encoder
  (checked in `tiny_http` 0.12). The writer shares the connection with
  `tiny_http`, which keeps it open for the next request: dropping the
  writer does not close it. So the gateway **always ends a stream it has
  started** with the chunked terminator, and never leaves a body open.
- **When an upstream stream ends badly** (a read error, the idle limit, or
  the end of the body without the API's final event: `message_stop`,
  `response.completed`/`response.incomplete`/`response.failed`, or
  `data: [DONE]`), the gateway first writes one error event in the API's
  own shape, then the terminator:
  - Messages: `event: error` with
    `{"type":"error","error":{"type":"overloaded_error","message":"onerig-gateway: the stream from <member> ended early"}}`.
    Claude Code 2.1.336 retries the request at once without streaming
    (harness check, section 12), and the gateway sends that retry to the
    next ready member.
  - Responses: `event: response.failed` with a `response` whose `status`
    is `failed` and whose `error` says the same.
  - Chat: `data: {"error":{"message":"…","type":"server_error"}}`.

  The member is then cooling (4.4), so the harness's own retry, which
  comes back on the same conversation, goes to the next ready member.
- When a write to the harness fails (it went away), the upstream reader is
  dropped at once, which closes that connection so the vendor stops
  generating.
- An error event later inside a stream that is going well is passed on as
  it is, and also cools the member, for the same reason.

### 4.4 When a member fails

States belong to two things. A **key** (a `key_env` at one vendor, or an
upstream without a key) is `spent` or `refused`; one key used by two
upstreams (the example's `DEEPSEEK_API_KEY`) shares that state. A
**member** (a key and a model) is `cooling`. A member is ready when its key
is neither spent nor refused and it is not cooling.

| Upstream answer | Becomes | The request |
|-----------------|---------|-------------|
| 2xx and a first event that is not an error | ready | streamed to the harness |
| 429 whose body says the balance or quota is spent (`insufficient_quota`), or 402, or a 400, 403 or 422 whose body says so (`credit balance`, `insufficient balance`, `usage limit`, `billing`, `budget`, `quota`) | key spent; tried again after 30 min | next member |
| any other 429, or a first event of type `rate_limit_error` | member cooling until `retry-after`, else the reset header of the spent limit (Anthropic `anthropic-ratelimit-*-reset`, OpenAI `x-ratelimit-reset-*`), else 60 s | next member |
| 401 | key refused until restart | next member |
| 529, 500, 502, 503, 504, a first event of type `overloaded_error`, `api_error` or `server_error` (OpenAI's type for a server failure, which the gateway's own Chat ending uses too), `response.failed`, a connect error, or the time limits of 4.3 | member cooling 30 s (*) | next member |
| any other 403 | member cooling 5 min (*) | next member |
| 404 whose body names the model | member cooling until restart (*) | next member |
| any other 4xx | ready | the answer goes to the harness unchanged (the request is at fault, and another member would refuse it too) |

(*) **One bad request must not cool a whole group.** These rows are
uncertain: the request itself may cause them (a beta header a key may not
use, a body a vendor chokes on). The states they give are applied only
after the request ends. If every member tried failed it with a starred
row, none of those states is applied, and the last answer is passed on to
the harness. The unstarred rows (spent balance, rate limit, refused key)
are facts about the key or member and are applied at once.

Errors passed on to the harness keep their `retry-after` and
`x-should-retry` headers.

### 4.5 When the whole group is out

The gateway answers in the endpoint's own error shape, so the harness
prints it and onerig's adapters classify it as they already do (step 28d
taught them LiteLLM's shapes):

| Group state | Status | Body |
|-------------|--------|------|
| no ready member, at least one key spent or member cooling | 429 | Messages: `{"type":"error","error":{"type":"rate_limit_error","message":"onerig-gateway: group <g> has no member with quota; the first renews at <time>"}}`; OpenAI: `{"error":{"message":"…","type":"rate_limit_error","code":"rate_limit_exceeded"}}` |
| every key refused | 401 | `authentication_error` with "onerig-gateway: every member of group <g> was refused (<reasons>)" |

Claude Code 2.1 retries 401, 408, 409, 429 and 5xx up to 10 times, honours
`x-should-retry`, and reads `retry-after` as whole seconds with no upper
limit. So:

- When the first member renews within 60 s, the 429 carries `retry-after`
  with those seconds and no `x-should-retry`: a short wait inside the
  harness is cheaper than a hand-over.
- Otherwise the 429 carries `x-should-retry: false` and no `retry-after`,
  so the harness fails at once and onerig moves on, instead of spending
  about three minutes on retries.
- The 401 always carries `x-should-retry: false`.

The harness check of section 12 confirmed this for Claude Code 2.1.336 and
OpenCode 2.4.1, so the answers stay as they are. With `x-should-retry:
false` both fail at once and onerig records `Quota`. With a `retry-after`
within 60 s both wait that long, retry ten times and then fail with
`Quota` (Claude Code after 275 s, OpenCode after 205 s). Both print a line
before each wait, so onerig's idle limit does not fire: OpenCode does not
retry without limit. Codex is still to be checked on the owner's computer.

## 5. The token and the endpoint record

- At first `serve`, the gateway makes `<data home>/onerig/gateway/` with
  mode 0700, then `token` in it, created with `create_new` and mode 0600 in
  one step (not changed afterwards): 32 random bytes as hex (`getrandom`).
  On Windows both inherit the user profile's rights. The token is kept
  across restarts; deleting it makes a new one at the next start.
- At every start it writes `endpoint.json`,
  `{"v":1,"listen":"127.0.0.1:4610"}`, and never deletes it. This lasting
  record, not the status file's freshness, is how onerig knows the
  gateway's address, so a job spawned while the gateway restarts or the
  laptop wakes still sends the right token.
- Every request must carry the token as `Authorization: Bearer <token>` or
  `x-api-key: <token>`, compared in constant time (`subtle`). Without it:
  401 with `x-should-retry: false`.
- The `Host` header must be the listen address (or `localhost` with its
  port when the address is `127.0.0.1`), and a request with an `Origin`
  header is refused: a web page cannot get a browser to call the gateway
  (the same checks as the web page of step 26b).
- In onerig (31a), a gateway lane is **ours** when its `base_url` has the
  `http` scheme, a host of the same address family as the recorded listen
  (`127.0.0.1` or `localhost` for `127.0.0.1`, `[::1]` for `[::1]`), the
  same port, and an empty path or `/v1`. For such a lane the `claude`,
  `codex` and `opencode` adapters send the token instead of the fixed
  `onerig`. For any other gateway they send `onerig` as today (magpie,
  LiteLLM). When the token cannot be read they send `onerig`, and the
  gateway's 401 shows the problem.
- The key is found once, when the binary's `adapter_for`
  (`crates/onerig/src/lanes.rs`) builds the adapter
  (`gateway::key_for(base_url, data_home)`), and given to the adapter as a
  value, so `spawn()` stays pure and its tests keep comparing `env_set`
  exactly. The token lasts across restarts, so a key found at build time
  stays right.
- `/raw` (step 15) on a gateway lane gets the lane's environment from the
  same adapter code, so it carries the token too.
- What the token stops: other users of the computer and web pages. What it
  does not stop: code running as the owner, including what a worker runs,
  since the token sits in `ANTHROPIC_AUTH_TOKEN`, `ONERIG_GATEWAY_KEY` or
  `OPENCODE_CONFIG_CONTENT` of the job and in a file the owner can read.
  That code can already use the lane's access through the harness, so
  nothing new is opened.

## 6. The status file and the log

`<data home>/onerig/gateway/status.json`, written through a uniquely named
temporary and a rename (`gateway::write_status` in `onerig-core`, on top of
the crate's own atomic write) when a state changes, and every 10 s while
`serve` runs; deleted when `serve` stops cleanly. On Windows a rename fails
while a reader has the file open; the write is then tried three times
50 ms apart, the temporary is removed if it still fails, and the next
write comes within 10 s anyway.

```json
{"v":1,"pid":4242,"listen":"127.0.0.1:4610","updated_at":1764000000000,
 "groups":{"claude-api":{"api":"messages","members":[
   {"name":"anthropic-work","vendor":"api.anthropic.com","state":"ready"},
   {"name":"anthropic-home","vendor":"api.anthropic.com","state":"cooling",
    "until":1764001200000,"reason":"429"}]}}}
```

- A member's `state` is `ready`, `cooling` (with `until`), `spent` (its
  key's, with `retry_at`, the time it is tried again, which is not a
  renewal) or `refused`. Times are Unix milliseconds. No URL, key or key
  variable name is in the file.
- A member's state is the first of these that applies: `refused` when its
  key is refused, or when its `key_env` variable was unset when `serve`
  started (then with `reason` `"no key"`); `spent` while its key is spent;
  `cooling` while the member cools (`until` is left out when it cools until
  a restart); else `ready`. `reason` is otherwise left out for now.
- `serve` writes the file when it starts, after a request changed a key or
  member state, and every 10 s, all from one thread, so two writes never
  overlap. A failed write is printed on stderr; the next one comes within
  10 s. `serve` stops cleanly on Ctrl-C or SIGTERM (and SIGHUP on Unix):
  it stops taking requests, deletes the file and exits 0; requests still
  running are cut. A start that fails after the first write (a thread
  that cannot be made) stops what it started and deletes the file too, so
  `status` never shows a gateway that did not start.
- The format lives in `onerig-core` (`gateway.rs`), so the companion writes
  and onerig reads one type; fields are only added within `"v": 1`.
- A file not updated for 30 s means the gateway is not running.
- A group's report for onerig (31b), from a fresh file:
  - some member ready: remaining 1.0, no reset, `seen_at` the file's
    `updated_at`. Selection treats a report without a reset as unreported
    (its chain order is kept, as in step 14c), and a report newer than an
    old `Quota` mark, with room, clears that mark (step 14b), so a lane a
    harness failure marked runs again once the group is ready;
  - no member ready but some cooling: remaining 0 and the soonest `until`
    as the reset, so selection passes over the lane until then;
  - only spent or refused keys: remaining 0 and no reset; the lane stays
    blocked until a newer report has room (a restart after the owner fixes
    the keys gives one).

  A member the file still shows as cooling, whose `until` has passed, counts
  as ready: the gateway tries it again then, and the next write says so
  within 10 s. A spent key's `retry_at` is never a reset. onerig reads the
  endpoint record and the status file once per decision
  (`gateway::View`), and `quota::current_for_lane` gives a lane on our
  gateway its group's report, never its pool's report from `quota.json`.
  A lane is on our gateway when its harness sends our token (`claude`,
  `codex`, `opencode`) and its `base_url` is the gateway; a `pi` lane at the
  same address sends none, is refused by the gateway, and keeps its pool's
  report.

  Rate-limit headers (requests and tokens per minute) are not quota and
  are not reported; `smart` and `pace` would otherwise always prefer a
  gateway lane.
- A stale or missing file gives no report.

`<data home>/onerig/gateway/log.jsonl` gets one line per upstream attempt,
written when the attempt's outcome is known: for an attempt that fails
over, when the next member is tried or the request ends; for a relayed
stream, when the stream ends:

```json
{"at":1764000000000,"group":"claude-api","member":"anthropic-work",
 "conversation":"3f9a01c2","status":429,"ms":212,"outcome":"next member"}
```

- `at` is when the request went to the member, in Unix milliseconds;
  `conversation` is the first 8 hex digits of the SHA-256 of the
  conversation (4.2), so no `metadata.user_id`, `prompt_cache_key` or
  `session_id` is in the file; `status` is the member's status and `ms`
  the milliseconds to its headers, both `null` when it could not be
  reached.
- `outcome` is what became of the attempt:
  - `next member`: another member was tried after it;
  - `passed on`: its answer went to the harness as it came, including the
    last answer when every member failed with a starred row (4.4) and a
    `count_tokens` answer;
  - `replaced`: the harness got the gateway's own error instead and no
    other member was tried (the member could not be reached, or its
    answer was too large or could not be read);
  - `group out`: it was the last member tried and the harness got the
    group-out answer of 4.5;
  - `streamed`, `ended early` or `harness gone`: a relayed stream.
- Never a body, a header, a key, a key variable's name or a URL.
- Lines are written under one lock, so they never interleave. When the
  file has reached 10 MiB, the next line first renames it to
  `log.1.jsonl`, replacing the older one; when the rename fails (on
  Windows, while a reader holds a file open) the line goes to the current
  file. A failed write or rename is printed on stderr and the request
  goes on.

## 7. Commands

- `onerig-gateway serve [--config <path>]`: runs in the foreground until
  Ctrl-C. Prints the listen address and the groups, then one line per
  request (time, group, the last member tried, status, what happened,
  milliseconds). onerig never starts it; the owner runs it in a terminal
  or as a service.
- `onerig-gateway check [--config <path>]`: reads and checks the file, says
  which `key_env` variables are unset, and prints, for each group, the lane
  to paste into onerig's configuration:

  ```toml
  [lanes.gw-deepseek-claude]     # group "deepseek-claude" (messages)
  harness = "claude"
  model = "deepseek-claude"
  base_url = "http://127.0.0.1:4610"
  ```

  (`responses` groups get a `codex` lane with `provider = "gateway"`,
  `chat` groups an `opencode` lane.) It makes no network call.
- `onerig-gateway status`: prints the status file in a table (groups,
  members, state, until), from another terminal. Times are UTC clock times,
  as `serve` prints them; `until` is when a cooling member is tried again,
  a spent key's `retry_at`, or `restart` for a refused key or a member
  cooling until a restart. A missing file, one it cannot read, or one not
  updated for 30 s prints that the gateway is not running and exits 1.
- In onerig (31b), `onerig gateway <args>` runs `onerig-gateway <args>`
  from `PATH`, attached, and passes its exit code back; when it is missing
  it says `cargo install onerig-gateway`.

  As built: onerig answers `gateway` before its own argument parsing, so
  `onerig gateway serve --config g.toml` and `onerig gateway --help` reach
  the companion unchanged (onerig's own `--config` would otherwise take
  them), but only after the Telegram bot token has left the environment,
  so the companion never inherits it. Ctrl-C reaches the companion while
  onerig waits; a missing companion exits 127, and an exit code outside 0
  to 255 (a Windows status) exits 1.

## 8. onerig's side

31a, in `onerig-core`:

- `gateway.rs`: the types of the endpoint record and the status file,
  their paths and the token's, `write_status` for the companion, readers
  that treat a missing or damaged file as none, `is_ours(base_url,
  endpoint)` (section 5) and `key_for(base_url, data_home)`.
- The data home: the Windows fallback to `LOCALAPPDATA`, today in the
  binary's `data_dir` (`main.rs`), moves into `onerig-core` beside
  `worktree::data_home`, so onerig and the companion always pick the same
  folder.
- The `claude`, `codex` and `opencode` adapters (`adapter/claude.rs`,
  `adapter/codex.rs`, `adapter/opencode.rs`) take the gateway key as a
  value and put it where they put `onerig` today.

31a, in the `onerig` binary: `adapter_for` (`crates/onerig/src/lanes.rs`)
finds the key with `gateway::key_for` and gives it to those adapters.

31b:

- `quota::current_for_lane(lane, store, gateway, now)`: a lane that is ours
  takes its group's report (section 6), any other lane its pool's report
  from `quota.json` as today. Its three callers (`run/execute.rs`, the chat
  panel's state and `doctor`) use it, so selection, `smart` and `pace`
  routing, the panel and `doctor` work unchanged.
- The panel shows a gateway lane as `<lane> · gateway <ready>/<members>`;
  `doctor` adds one line per group a lane uses: its members and states, or
  "onerig-gateway is not running" for a stale or missing file. A spent key
  shows "tried again at <time>", never "renews".

  As built: the panel says `gateway not running` for a stale or missing
  file and `gateway has no group <model>` when the file has no such group;
  the dot is green only while a member is ready. `doctor` leaves the quota
  part off a gateway lane's own line and, after the lane lines, prints
  `gateway <group> (<api>): <member> ready, <member> cooling until Tue
  13:05, <member> spent, tried again at Tue 14:00, <member> refused (no
  key)`, a member cooling until a restart as `cooling until restart`. These
  lines never change whether `doctor` reports the lanes ready.
- `onerig gateway <args>` (section 7).
- Usage and cost stay as step 14a has them: the harness reports usage from
  the answers, and a lane `price` gives the cost, since a group name has no
  price of its own.
- Shared marks: exhausting one gateway lane marks every lane with the same
  `base_url` and model (step 28b). Lanes naming one group are one pool, so
  that is right for ours as well.

## 9. Safety

- The companion holds the owner's API keys in memory; they come only from
  its own environment, chosen by the owner, and leave only to the member's
  `https` URL (or a loopback local model), never through a proxy the owner
  did not name.
- Loopback only, a token on every request, the `Host` and `Origin` checks
  and their order (4.3), a body cap and a cap on requests at a time.
- Known limit: `tiny_http` reads request headers with no size limit and no
  read timeout, and serves each connection on its own thread, before the
  gateway sees the request. Another user of the computer can therefore
  tie up memory or threads (a denial of service), but cannot spend a key
  without the token.
- Code and prompts leave the computer exactly as they would with the
  harness pointed at the vendor directly: to the upstreams the owner
  listed. The status file and the log carry no content, and the folder is
  readable by the owner only (0700).
- A project cannot change the gateway: `gateway.toml` is never read from a
  project, and a project's `.onerig/config.toml` can at most point a lane at
  it, which needs the owner's approval as today (step 19).
- No subscription, sign-in file, Keychain entry or credential store is ever
  read.

## 10. Code

- `crates/onerig-gateway`: a library (configuration, keys and members,
  choosing, forwarding, the first-event hold, stream endings, error shapes)
  and the binary (`main.rs` with `serve`, `check`, `status`). It depends on
  `onerig-core` for the data home, the atomic write and the shared types.
- No new crate: `tiny_http` (server), `ureq` 3 with `rustls` and
  `platform-verifier` (client: `http_status_as_error(false)` so error
  bodies are read, `proxy(None)` unless the configuration names one,
  `max_redirects(0)`), `serde`, `serde_json`, `toml`, `sha2`, `getrandom`,
  `subtle`, `clap`, `anyhow` and `signal-hook` (the clean stop of section 6)
  are all in `Cargo.lock` already. The workspace's `serde_json` gains its
  `raw_value` feature.
- One thread per request, under the cap of 4.3; states behind one `Mutex`,
  never held across a network call.
- The workspace gains the member; `cargo publish --workspace` publishes it
  with the others, at the workspace version.

## 11. Tests

No test reaches a network: fake upstreams are `tiny_http` servers on
`127.0.0.1:0` in the test, and the gateway under test listens on another.
Each fake is scripted per request (status, headers, events, pauses, a cut).

- Configuration: the example of section 3 loads; a non-loopback `listen`,
  an `http://` URL to a remote host, a `user@` URL, an unknown key, an
  unknown upstream, an API mismatch, an empty group, a repeated upstream, a
  mixed-vendor group, a `responses` group of two and a bad group name are
  refused; an unset `key_env` disables only its member; `url`
  normalisation per API.
- `check` prints the lanes for each API and makes no network call.
- Forwarding: the forwarded body is byte-identical to the inbound one
  except the `model` value, with nested keys in their original order; a
  body with `model` twice gets 400; only the listed headers pass; the
  member's key goes in its header; the query string is kept; a proxy
  variable in the environment is ignored, and a loopback member never uses
  a proxy; a redirect is not followed.
- Streaming: a 2xx streams events one by one (the fake sends one event, the
  test reads it, then the fake sends the next); a 200 whose first event is
  an error fails over to the next member; a stream cut mid-way ends with
  the API's error event and the terminator, in all three shapes; the same
  connection then serves a second request (keep-alive); a harness that
  goes away mid-stream makes the gateway close the upstream connection; an
  upstream silent for longer than the idle limit ends the same way (the
  limit is shortened in the test).
- Fail-over: each row of the table in 4.4, including a 400 with "credit
  balance is too low", Anthropic's "usage limits" 400, OpenAI's 429
  `insufficient_quota`, DeepSeek's 402 and LiteLLM's 422; the next member
  answers the same request; two upstreams with one `key_env` share a spent
  key; a request every member fails with a starred row cools no member and
  passes the last answer on; `count_tokens` changes no state; the time
  before the first event is capped across members; a Chat first event of
  type `server_error` moves the request on.
- Stickiness: two requests of one conversation (by `metadata.user_id`, by
  `prompt_cache_key`, by the hash) reach the same member; after it fails,
  the conversation stays on the new member.
- Whole group out: the 429 and 401 bodies of 4.5 in both shapes;
  `retry-after` only within 60 s, `x-should-retry: false` otherwise and on
  the 401; errors passed on keep their `retry-after` and `x-should-retry`.
- Token and checks: a body without the token is refused before it is read;
  a wrong token, a wrong `Host` and an `Origin` are refused; a missing
  length gets 411; the token file is made once, 0600 from creation, in a
  0700 folder, and kept; `endpoint.json` is written and not deleted.
- Limits: a 33 MiB `Content-Length` gets 413 without reading the body; the
  33rd request at once gets 503.
- Status file: written on a state change, its content (no key, no URL, a
  spent key's `retry_at`), deleted on a clean stop; the Windows rename
  retry removes its temporary. Log: one line per attempt with its outcome
  (`next member`, `passed on` also for the last starred answer,
  `replaced`, `group out`, `streamed`, `ended early`), `null` status for
  a member that could not be reached, the conversation as 8 hex digits,
  no body, header, key or URL, and the rename to `log.1.jsonl`.
- onerig: `is_ours` for the scheme, the address family, the port and the
  path; `key_for` gives the token for our lane and `onerig` otherwise,
  including after the gateway stopped (endpoint record kept, status file
  gone) and with an unreadable token; each of the three adapters' spawns
  carries the given key; the data home is the same function in both
  binaries (31a). `current_for_lane` for each case of section 6, a ready
  group clearing an old mark, selection passing over a group with no ready
  member until its reset, the panel label, the `doctor` lines and
  `onerig gateway` without the companion installed (31b).
- Windows: the token file and the paths, in CI.

## 12. Done when

- 31a:
  - The tests pass.
  - **The harness check**, with no key: each harness that is installed
    (`claude`; `codex` and `opencode` on the owner's computer) runs one
    prompt through the gateway to a scripted fake upstream (kept under
    `crates/onerig-gateway/examples/`), three times: every member out
    (429), a stream cut mid-way, and a 200 whose first event is an error.
    It records what each harness prints, how long it retries and how
    onerig classifies the failure, and adds those as fixtures. Claude Code
    can be checked in the cloud; the others need the owner's computer.

    **Done for Claude Code and OpenCode** (2026-12-04, in the cloud, where
    OpenCode is installed too); Codex is left for the owner's computer:
    `cargo run -p onerig-gateway --example harness_check -- --harness codex
    --case <case>`, for each case. The example starts the fake upstream
    (two members) and the gateway, runs one worker job through onerig's own
    adapter, and writes the harness output, the upstream requests and a
    summary under `target/harness-check/<harness>-<case>/`. A fourth case,
    `out-soon`, checks the short wait of 4.5. The fixtures are under
    `crates/onerig-core/tests/fixtures/` (`gateway-*.jsonl`, with their
    README), and onerig-core's tests pin how each is classified:

    | Case | Claude Code 2.1.336 | OpenCode 2.4.1 |
    |------|---------------------|----------------|
    | every member out (`x-should-retry: false`) | fails at once, `Quota` | fails at once, `Quota` |
    | out, renewing within 60 s (`retry-after`) | 10 retries, `Quota` after 275 s | 10 retries, `Quota` after 205 s |
    | stream cut after its first events | retried at once without streaming, answered by the other member: `Done` | stream retried; the cut members cool and the group-out 429 follows: `Quota` after 116 s |
    | 200 whose first event is an error | streamed twice, then non-streamed with 7 retries of the 529: `Unknown` after 79 s | 10 retries: `Unknown` after 91 s |

    Found and fixed: a Chat first event of OpenAI's type `server_error` was
    relayed instead of failing over (4.4). An overloaded group ends as
    `Unknown`, as the codex adapter already decides for a 503: onerig
    retries the lane once, then moves on.
  - **The owner's live run**, with the go-ahead for that run: one task on a
    `claude` lane on the `deepseek-claude` group (DeepSeek's
    Anthropic-compatible endpoint) and one on an `opencode` lane on the
    `deepseek-coder` group, with the `DEEPSEEK_API_KEY` the owner already
    uses. It also checks that DeepSeek accepts Claude Code's
    `anthropic-beta` headers and the `bearer` key header.
- 31b: the tests pass, and the owner sees a group's state in the panel and
  in `doctor` during a live run.

## 13. Decisions (owner)

On 2026-12-02 the owner took the four recommendations of draft 1 (1 to 4);
decision 5 came later:

1. **The token** is the automatic token file of section 5. magpie's way
   (any key accepted on loopback) would let every program and every user
   of the computer spend the keys. Step 28d's `key_env` for other gateways
   stays a separate, open question.
2. **One vendor per group first**; groups with members of several vendors
   come in 31c.
3. **The live run uses DeepSeek**, whose key is already in the owner's
   shell: a `claude` lane on DeepSeek's Anthropic-compatible endpoint and an
   `opencode` lane on its Chat Completions endpoint. A `codex` lane would
   need an OpenAI key, as DeepSeek has no Responses API.
4. **The name** is `onerig-gateway` for the crate and the binary, and
   `onerig gateway` the way in from onerig.
5. **The first-event cap** (2026-12-03, after review of the fail-over
   code): the 3 minutes of 4.3 stop further members from being tried
   and do not cut the member being tried. Cutting a silent stream would
   need a reader thread that outlives the request and keeps the upstream
   connection open until the idle limit, and the cap's purpose, not
   trying member after member for a request the harness has given up
   on, is met without it.

## 14. Later

- `smart` and `pace` inside a group, using the members' renewals.
- Member prices, so the gateway can say what a request cost.
- `onerig-gateway env <harness>`, printing the settings to point a harness
  run by hand at the gateway.
- Service files (launchd, systemd, a Windows service).
- `pi` lanes, the Gemini API, and `GET /v1/models` if a harness turns out
  to need it.

## 15. Changes from draft 1

One independent reviewer read draft 1 against the code, `tiny_http` 0.12,
`ureq` 3.5 and the installed Claude Code 2.1.42; Codex and OpenCode were
not available to check.

- **A stream that ends badly** (blocker): `tiny_http` keeps the connection
  open after the writer is dropped, so a cut could not reach the harness.
  The gateway now always ends a stream with the API's error event and the
  terminator, and keep-alive is tested (4.3).
- **Errors after a 200**: the first event is held back and an error there
  fails over (4.3, 4.4); an error later in a stream cools the member.
- **Timeouts**: ureq's `timeout_per_read` is the idle limit; no total body
  limit; 90 s to headers per member and 3 minutes before the first event
  over all members (4.3).
- **Proxies and redirects**: ureq reads proxy variables by default; no
  proxy unless named, never for loopback, no redirects (3, 10).
- **The body**: serde_json without `preserve_order` would reorder keys; the
  `model` value is now spliced into the original bytes (4.3).
- **Harness retries**: `x-should-retry: false` and `retry-after` only within
  60 s, from Claude Code's retry rules; Codex and OpenCode go to the
  harness check (4.5, 12).
- **The state table**: spent and refused belong to a key, cooling to a
  member; OpenAI's `insufficient_quota`, Anthropic's usage-limit 400 and
  LiteLLM's 422 count as spent; a 403 cools instead of disabling; one bad
  request no longer cools a whole group; `count_tokens` changes no state
  (4.4).
- **The token**: "ours" comes from a lasting endpoint record, with the
  scheme, address family and path checked; the default port is no longer
  magpie's; the token file is 0600 from creation in a 0700 folder; what the
  token does not stop is said (5, 9).
- **31b quota**: rate-limit headers are no longer reported (they would win
  `smart` and `pace`); a ready group reports room so an old mark clears; a
  spent key is not shown as renewing; one `current_for_lane` for the three
  callers (6, 8).
- **`responses` groups**: one member until 31c, since Codex replays
  encrypted reasoning (1, 3).
- **Fit**: the Windows data-home fallback moves into `onerig-core`; the
  key is given to the adapters at build time so `spawn()` stays pure; the
  Windows rename retry (6, 8).
- **Cut**: rate-limit fractions and `GET /v1/models`. **Added**: the
  `count_tokens` rule, `user-agent` passed on, `key_header = "bearer"` for
  DeepSeek's Anthropic endpoint, the check order, the `tiny_http` limits as
  a known denial of service, the harness check, and the missing tests.
