# An onerig gateway of our own (build step 31)

Draft 1, 2026-12-02. Step 31 in `docs/STATUS.md`. The idea and the reasons
it lives outside onerig are in `docs/designs/inspirations/magpie.md`
(section 4). This draft has not been reviewed yet.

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
of a group is out, the gateway answers with the API's own rate-limit error;
the harness fails, onerig classifies that as `Quota` as it does today, and
onerig's chain moves to the next lane with a hand-over.

So the work is split in two layers, as in magpie.md section 1: the gateway
moves single requests between keys of one lane without losing anything;
onerig moves whole tasks between lanes.

What it adds over magpie or LiteLLM behind a gateway lane: it is set up for
onerig's lanes (it prints the lanes to add), its token is shared with onerig
without a setting, and its quota state shows in onerig's panel, `doctor` and
worker selection (31b).

**The core rule is kept.** The `onerig` binary and `onerig-core` still never
call a model API and never hold a vendor key. The companion is the one
place that does. onerig reads two small files the companion writes (the
status file and the token, sections 5 and 6), nothing else.

Limits of the first version (31a):

- **API keys and local models only.** Never a subscription, never an
  agent's sign-in files or the Keychain (magpie.md section 6).
- **No translation between APIs.** A group speaks one API, and only its own
  endpoint serves it. Claude Code on an OpenAI-only model is step 31d.
- **One vendor per group.** A conversation never moves between vendors, so
  reasoning that only one vendor can read (Anthropic's signed thinking,
  OpenAI's encrypted reasoning) is never sent to another. Mixed groups are
  step 31c.
- **This computer only.** It listens on a loopback address and nothing else.
- Not a cache, not a secret mask, no prompt logging.

## 2. Build steps

| Step | What | Done when |
|------|------|-----------|
| 31a | The companion: `gateway.toml`, `check`, `serve` and `status`; the three endpoints passed through to members of one API; stickiness and fail-over before the first byte; member states from status codes and rate-limit headers; the token; the status file and the log. In onerig: the three adapters send the token to the companion. | Tests with fake upstreams pass; the owner's live run (section 12) |
| 31b | onerig reads the status file: the panel and `doctor` show each gateway lane's group, worker selection passes over a group with no ready member until its first renewal (step 14b), and `onerig gateway <args>` runs the companion. | Tests pass; the owner sees a group's state in the panel during a live run |
| 31c | Groups with members of several vendors: foreign reasoning removed from a request before it goes to another vendor (own section in draft 2 or later). | Later |
| 31d | Translation between APIs, Messages and Chat Completions first (own design). | Later |

## 3. Configuration: `gateway.toml`

Beside onerig's global configuration (`$XDG_CONFIG_HOME/onerig/gateway.toml`,
else `~/.config/onerig/gateway.toml`, the same rule as `config.toml`), or
the file given with `--config`. It is never read from a project folder, and
onerig never writes it (like `remote.toml`, step 26).

```toml
listen = "127.0.0.1:3425"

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

[groups.deepseek-coder]
api = "chat"
members = [{ upstream = "deepseek", model = "deepseek-chat" }]
```

- `listen` is `<address>:<port>` with the address `127.0.0.1` or `[::1]`;
  anything else is refused. Default `127.0.0.1:3425`.
- An upstream has `api` (`messages`, `responses` or `chat`), `url`, and
  optionally `key_env`, `key_header` and `vendor`.
- `url` is written the way each API's own clients take it, so the owner can
  paste what the vendor documents: for `messages` without `/v1` (as
  `ANTHROPIC_BASE_URL`; the gateway appends the request's whole path,
  `/v1/messages`); for `responses` and `chat` with `/v1` (as
  `OPENAI_BASE_URL`; the gateway appends what follows `/v1`). A trailing
  slash is dropped.
- `url` must be `https://`, except to a loopback host (`127.0.0.1`,
  `localhost`, `[::1]`), where `http://` is allowed for local models. Keys
  are never sent in clear over a network. A `user@` part is refused.
- `key_env` names an environment variable of the gateway's own process; the
  key is read once at start and kept in memory only. It is never written to
  any file, the status file, the log or the screen. Without `key_env` no
  key is sent. A member whose variable is unset or empty is disabled with a
  message at start; the other members still serve.
- `key_header` is `x-api-key` or `bearer`; the default is `x-api-key` for
  `messages` and `bearer` for the others.
- `vendor` defaults to the URL's host. Two hosts of one vendor (a regional
  endpoint) may share it by naming it.
- A group has `api` and `members`, in order. Each member names an upstream
  of the same `api` and the `model` sent upstream. 31a refuses a group whose
  members have different vendors, a group with no members, the same
  upstream twice in one group, and an unknown upstream.
- Group names are the models onerig's lanes name: 1 to 64 characters of
  `a-z`, `0-9`, `.`, `_`, `-` and `/`.
- Unknown keys are refused, so a typo does not silently change behaviour.
- The file is read at start; a change takes effect when `serve` is
  restarted.

## 4. Requests

### 4.1 Endpoints

- `POST /v1/messages` and `POST /v1/messages/count_tokens` for `messages`
  groups; `POST /v1/responses` for `responses` groups;
  `POST /v1/chat/completions` for `chat` groups. The query string (Claude
  Code sends `?beta=true`) is passed on.
- `GET /v1/models` lists the group names: in Anthropic's shape when the
  request has an `anthropic-version` header, else in OpenAI's.
- The group is the request body's `model`. An unknown group, or a group of
  another API than the endpoint, gets a 404 or 400 in the endpoint's error
  shape naming the groups that endpoint serves.
- Anything else is a 404.

### 4.2 Choosing a member

- A request belongs to a **conversation**: for `messages`, the body's
  `metadata.user_id` (Claude Code puts its session there); for `responses`,
  the body's `prompt_cache_key`, else the `session_id` header; otherwise,
  and for `chat`, a SHA-256 of the system text and the first user message.
- A new conversation takes the first **ready** member of the group, in the
  listed order. It then stays on that member while the member answers, so
  the vendor's prompt cache keeps paying off (magpie's reason; within one
  vendor nothing else is lost by moving). When its member fails, the
  conversation moves to the next ready member and stays there.
- The map from conversation to member lives in memory: at most 10,000
  entries, an entry unused for 24 hours is dropped. A restart forgets it,
  which only costs one cache miss per conversation.

### 4.3 Passing a request on

- The body is read whole (at most 32 MiB, else 413), its `model` replaced
  with the member's model, and it is sent to the member's URL. Nothing else
  in the body is changed.
- Request headers passed on: `content-type`, `accept`, `anthropic-version`,
  `anthropic-beta` and `openai-beta`. Every other header is dropped,
  including the inbound `authorization` and `x-api-key`. The member's key
  is added in its `key_header`.
- The upstream's status and headers are read before anything goes back to
  the harness. Only a 2xx answer starts the response to the harness: its
  status, `content-type` and `request-id`/`x-request-id` headers, then the
  body copied as it arrives, flushed after each read, so server-sent events
  reach the harness one by one. The response is written through
  `tiny_http`'s `into_writer` with chunked encoding, because its usual
  `respond` copies into a buffering encoder (checked in `tiny_http` 0.12).
- Fail-over happens only before the first byte. An error inside a stream
  that has started (Anthropic's `overloaded_error` event, a cut connection)
  reaches the harness as it is, and the harness's own retry applies.
- Each request tries each ready member at most once, starting with its
  conversation's member.
- Limits: 10 s to connect, 5 min to the upstream's headers, 30 min for a
  whole body (ureq's `timeout_recv_body` is a total budget, not an idle
  limit; onerig's own idle timeout ends a stalled harness, and the next
  write to it ends the request). At most 32 requests at a time; more get a
  503 in the endpoint's shape.

### 4.4 When a member fails

| Upstream answer | Member becomes | The request |
|-----------------|----------------|-------------|
| 2xx | ready; its rate-limit headers are recorded | streamed to the harness |
| 429 | cooling until `retry-after`, else the reset header of the spent limit, else 60 s | next member |
| 529, 502, 503, 504, 500, a connect error or a timeout before the headers | cooling 30 s | next member |
| 402, or a 400 or 403 whose body says the balance or credit is spent (`credit balance`, `insufficient balance`, `billing`, `quota`) | spent; tried again after 30 min | next member |
| 401, or another 403 | disabled until restart: "key refused" | next member |
| 404 whose body names the model | disabled until restart: "model unknown" | next member |
| any other 4xx | ready | the answer goes to the harness unchanged (the request is at fault, and another member would refuse it too) |

Rate-limit headers read: Anthropic's
`anthropic-ratelimit-{requests,tokens,input-tokens,output-tokens}-{limit,remaining,reset}`
(reset as an RFC 3339 time) and OpenAI's
`x-ratelimit-{limit,remaining,reset}-{requests,tokens}` (reset as a
duration such as `6m0s`). A member's remaining fraction is the smallest
`remaining / limit` among the pairs present, with that pair's reset. A
vendor that sends none (DeepSeek) has no fraction, only its state.

### 4.5 When the whole group is out

The gateway answers in the endpoint's own error shape, so the harness
prints it and onerig's adapters classify it as they already do (step 28d
taught them LiteLLM's shapes):

| Group state | Status | Body |
|-------------|--------|------|
| no ready member, at least one cooling or spent | 429 | Messages: `{"type":"error","error":{"type":"rate_limit_error","message":"onerig-gateway: group <g> has no member with quota; the first renews at <time>"}}`; OpenAI: `{"error":{"message":"…","type":"rate_limit_error","code":"rate_limit_exceeded"}}` |
| every member disabled | 401 | `authentication_error` with "onerig-gateway: every member of group <g> was refused (<reasons>)" |

`retry-after` is sent only when the first renewal is within 60 s, so a
harness does not sit waiting for hours on its own retries; the time is in
the message either way. The owner's live run checks that each harness
reports these as `Quota` and `Auth` and adds fixtures.

## 5. The token

- At first `serve`, the gateway makes `<data home>/onerig/gateway/token`:
  32 random bytes as hex (`getrandom`), mode 0600 on Unix (on Windows the
  file inherits the user profile's rights). It is kept across restarts;
  deleting it makes a new one at the next start.
- Every request must carry it as `Authorization: Bearer <token>` or
  `x-api-key: <token>`, compared in constant time (`subtle`). Without it:
  401 in the endpoint's shape. Other users of the computer can reach a
  loopback port; without the token they could spend the owner's keys.
- The `Host` header must be the listen address (or `localhost` with its
  port), and a request with an `Origin` header is refused: a web page
  cannot get a browser to call the gateway (the same checks as the web page
  of step 26b).
- In onerig (31a), the `claude`, `codex` and `opencode` adapters send this
  token instead of the fixed `onerig` when the lane is **ours**: its
  `base_url` is a loopback URL whose port equals the `listen` port in the
  status file (section 6). Otherwise they send `onerig` as today, for
  magpie, LiteLLM and other gateways. If the token cannot be read, they
  send `onerig`, and the gateway's 401 shows the problem. A stale status
  file and another gateway on the same port would get our token; it opens
  only our gateway, so nothing is lost.
- `/raw` (step 15) on a gateway lane already gets the lane's environment
  from the same adapter code, so it carries the token too.

## 6. The status file and the log

`<data home>/onerig/gateway/status.json`, written through a uniquely named
temporary and a rename (`gateway::write_status` in `onerig-core`, on top of
the crate's own `store::write_text_atomically_unique`) when a member's
state changes, and every 10 s while `serve` runs; deleted when
`serve` stops cleanly.

```json
{"v":1,"pid":4242,"listen":"127.0.0.1:3425","updated_at":1764000000000,
 "groups":{"claude-api":{"api":"messages","members":[
   {"name":"anthropic-work","vendor":"api.anthropic.com","state":"ready",
    "remaining_fraction":0.62,"reset_at":1764000600000},
   {"name":"anthropic-home","vendor":"api.anthropic.com","state":"cooling",
    "until":1764001200000,"reason":"429"}]}}}
```

- `state` is `ready`, `cooling` (with `until`), `spent` (with `until`) or
  `disabled` (with `reason`). Times are Unix milliseconds. No URL, key or
  key variable name is in the file.
- The format lives in `onerig-core` (`gateway.rs`), so the companion writes
  and onerig reads one type; fields are only added within `"v": 1`.
- A file not updated for 30 s means the gateway is not running.
- A group's report for onerig (31b): with no ready member, remaining 0 and
  the soonest `until` as the reset (none if every member is disabled); with
  ready members whose fractions are known, the largest fraction and its
  reset; otherwise no report, as for a lane that never reported.

`<data home>/onerig/gateway/log.jsonl` gets one line per upstream attempt:
time, group, member, the first 8 hex digits of the conversation's hash,
status, milliseconds to the headers, and what happened (`streamed`,
`next member`, `passed on`). Never a body, never a header. At 10 MiB it is
renamed to `log.1.jsonl`, replacing the older one.

## 7. Commands

- `onerig-gateway serve [--config <path>]`: runs in the foreground until
  Ctrl-C. Prints the listen address and the groups, then one line per
  request (time, group, member, status, milliseconds). onerig never starts
  it; the owner runs it in a terminal or as a service.
- `onerig-gateway check [--config <path>]`: reads and checks the file, says
  which `key_env` variables are unset, and prints, for each group, the lane
  to paste into onerig's configuration:

  ```toml
  [lanes.gw-claude-api]          # group "claude-api" (messages)
  harness = "claude"
  model = "claude-api"
  base_url = "http://127.0.0.1:3425"
  ```

  (`responses` groups get a `codex` lane with `provider = "gateway"`,
  `chat` groups an `opencode` lane.) It makes no network call.
- `onerig-gateway status`: prints the status file in a table (groups,
  members, state, remaining, renewal), from another terminal.
- In onerig (31b), `onerig gateway <args>` runs `onerig-gateway <args>`
  from `PATH`, attached, and passes its exit code back; when it is missing
  it says `cargo install onerig-gateway`.

## 8. onerig's side

31a, in `onerig-core`:

- `gateway.rs`: the status file's type, its path and the token's path,
  `write_status` for the companion, a reader that treats a missing, damaged
  or stale file as none, and `is_ours(base_url, status)` (loopback host and
  the same port).
- `adapter/claude.rs`, `adapter/codex.rs`, `adapter/opencode.rs`: the key
  for a gateway lane comes from `gateway::key_for(base_url, data_home)`,
  which is the token for our gateway and `onerig` otherwise. It is read
  when the job is spawned, not when the adapter is built, so a gateway
  started after onerig is found. The adapters already receive the data
  home.

31b:

- Where a lane's quota report is looked up (`QuotaStore::current` with
  `quota::pool_key`), a lane that is ours takes its group's report from the
  status file instead (section 6). Worker selection, `smart` and `pace`
  routing (step 14c), the panel and `doctor` then work unchanged.
- The panel shows a gateway lane as `<lane> · gateway <ready>/<members>`;
  `doctor` adds one line per group a lane uses: its members and states, or
  "onerig-gateway is not running" for a stale or missing file.
- `onerig gateway <args>` (section 7).
- Usage and cost stay as step 14a has them: the harness reports usage from
  the answers, and a lane `price` gives the cost, since a group name has no
  price of its own.

## 9. Safety

- The companion holds the owner's API keys in memory; they come only from
  its own environment, chosen by the owner, and leave only to the member's
  `https` URL (or a loopback local model).
- Loopback only, a token on every request, the `Host` and `Origin` checks
  (section 5), a body cap and a concurrency cap.
- Code and prompts leave the computer exactly as they would with the
  harness pointed at the vendor directly: to the upstreams the owner
  listed. The status file and the log carry no content.
- A project cannot change the gateway: `gateway.toml` is never read from a
  project, and a project's `.onerig/config.toml` can at most point a lane at
  it, which needs the owner's approval as today (step 19).
- No subscription, sign-in file, Keychain entry or credential store is ever
  read.

## 10. Code

- `crates/onerig-gateway`: a library (configuration, member states,
  choosing, forwarding, header parsing, error shapes) and the binary
  (`main.rs` with `serve`, `check`, `status`). It depends on `onerig-core`
  for the data home, the atomic write and the status type.
- No new dependency: `tiny_http` (server), `ureq` 3 with `rustls` and
  `platform-verifier` (client, `http_status_as_error(false)` so error
  bodies are read), `serde`, `serde_json`, `toml`, `sha2`, `getrandom`,
  `subtle`, `clap` and `anyhow` are all in `Cargo.lock` already.
- One thread per request, under the cap of 4.3; member states behind one
  `Mutex`, never held across a network call.
- The workspace gains the member; `cargo publish --workspace` publishes it
  with the others, at the workspace version.

## 11. Tests

No test reaches a network: fake upstreams are `tiny_http` servers on
`127.0.0.1:0` in the test, and the gateway under test listens on another.

- Configuration: the example of section 3 loads; a non-loopback `listen`,
  an `http://` URL to a remote host, a `user@` URL, an unknown key, an
  unknown upstream, an API mismatch, an empty group, a repeated upstream, a
  mixed-vendor group and a bad group name are refused; an unset `key_env`
  disables only its member; `url` normalisation per API.
- `check` prints the lanes for each API and makes no network call.
- Forwarding: the `model` is replaced and the rest of the body is
  unchanged; only the listed headers pass; the member's key goes in its
  header; the query string is kept; a 2xx streams events one by one (the
  fake upstream sends one event, the test reads it, then the upstream sends
  the next); `count_tokens` and `/v1/models` work.
- Fail-over: each row of the table in 4.4, including a 400 with "credit
  balance is too low" and DeepSeek's 402; the next member answers the same
  request; an error after the first byte is passed on and no other member
  is tried.
- Stickiness: two requests of one conversation (by `metadata.user_id`, by
  `prompt_cache_key`, by the hash) reach the same member; after it fails,
  the conversation stays on the new member.
- Whole group out: the 429 and 401 bodies of 4.5 in both shapes, and
  `retry-after` only within 60 s.
- Headers: Anthropic and OpenAI rate-limit headers give the fraction and
  the reset; `retry-after` in seconds and as a date.
- Token and checks: no token, a wrong token, a wrong `Host` and an `Origin`
  are refused; the token file is made once with mode 0600 and kept.
- Limits: a 33 MiB body gets 413; the 33rd request at once gets 503.
- Status file: written on a state change, its content (no key, no URL),
  deleted on a clean stop; the log has no body or header and rotates.
- onerig: `key_for` gives the token for our port and `onerig` for another
  port, a non-loopback URL, a stale file or an unreadable token; each of
  the three adapters' spawns carries the token for our lane (31a). The
  group report rules of section 6, selection passing over an empty group,
  the panel label, the `doctor` lines and `onerig gateway` without the
  companion installed (31b).
- Windows: the token file and the paths, in CI.

## 12. Done when

- 31a: the tests pass, and the owner runs one task through the gateway with
  the go-ahead for that live run: a `claude` lane on a `messages` group of
  DeepSeek's Anthropic-compatible endpoint and an `opencode` lane on a
  `chat` group of DeepSeek, with the `DEEPSEEK_API_KEY` the owner already
  uses. The run also captures what each harness prints for the gateway's
  429 and 401, and checks that DeepSeek accepts Claude Code's
  `anthropic-beta` headers.
- 31b: the tests pass, and the owner sees a group's state in the panel and
  in `doctor` during a live run.

## 13. Questions for the owner

1. **The token.** Recommended: the automatic token file of section 5. The
   alternative is magpie's way (any key accepted on loopback), which lets
   every program and every user of the computer spend the keys. This does
   not settle step 28d's `key_env` for other gateways, which stays open.
2. **One vendor per group first.** Recommended: yes, with mixed groups in
   31c. Starting with mixed groups means handling foreign reasoning blocks
   from the first version.
3. **The live run's upstream.** Recommended: DeepSeek, since its key is
   already in the owner's shell. Anthropic or OpenAI API keys work too if
   the owner has them; a `codex` lane needs an OpenAI key, as DeepSeek has
   no Responses API.
4. **The name.** `onerig-gateway` for the crate and the binary, and
   `onerig gateway` as the way in from onerig.

## 14. Later

- `smart` and `pace` inside a group, using the members' resets (as step 14c
  does for lanes).
- Member prices, so the gateway can say what a request cost.
- `onerig-gateway env <harness>`, printing the settings to point a harness
  run by hand at the gateway.
- Service files (launchd, systemd, a Windows service).
- `pi` lanes and the Gemini API.
