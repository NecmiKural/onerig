# Concepts brief: onerig as a model provider for other apps (step 45)

The owner's request, 2026-12-07: "Later, let us add support for working as
a provider compatible with OpenAI and Anthropic keys too, like a proxy, like
Ollama." Another app on this computer (Cursor, Open WebUI, Zed, a script,
Claude Code started by hand) points its base URL and API key at onerig and
gets answers, as it would from Ollama or LiteLLM. This brief records the
owner's decisions and the direction for the design draft (`design_draft.md`,
not written yet).

## 1. Decisions already made (owner, 2026-12-07)

- **Three kinds of model behind the API, all wanted:**
  1. API keys and local models (Ollama, LM Studio, llama.cpp), with
     fail-over between members, as `onerig-gateway` already does for
     onerig's own lanes (step 31).
  2. The owner's subscriptions through their own CLIs: a request answered
     by running `claude -p` or `codex exec` for a lane of onerig's
     configuration.
  3. A whole onerig task as a model: the request's text becomes a run
     (plan, work, review, the next lane when one runs out), and the answer
     is its result.
- **This computer only:** a loopback address, as Ollama listens by default
  and `onerig-gateway` does today.
- **Translation between the APIs:** an app that speaks only Chat
  Completions can use a Claude model, and Claude Code an OpenAI or DeepSeek
  model. This brings step 31d forward.
- Designed and built in a cloud session with `cheap-worker`, under the
  usual rules of `docs/STATUS.md`. It builds on 31a and 31b, whose live runs
  are still open.

## 2. What exists today (checked at `bdc673d`)

- `onerig-gateway` (31a and 31b built; `docs/designs/gateway/design_draft.md`)
  listens on loopback and serves `POST /v1/messages` (and `count_tokens`),
  `/v1/responses` and `/v1/chat/completions`. A request's `model` names a
  group; a group's members are upstream APIs, each with a key variable and a
  model; a member that runs out is replaced before the first event. Every
  request carries the token from `<data home>/onerig/gateway/token`
  (`Authorization: Bearer` or `x-api-key`); `Host` is checked and a request
  with an `Origin` header is refused. A keyless local model is already an
  upstream (`[upstreams.ollama]` in design section 3).
- So kind 1 works for an app today, set up by hand: base URL
  `http://127.0.0.1:<port>/v1`, the token as the key, a group as the model.
  What apps miss: `GET /v1/models` (not served, design 4.1), a command that
  prints an app's settings (design section 14 lists
  `onerig-gateway env <harness>`), and translation, since a group serves
  only its own API.
- Two earlier limits change. The gateway design says "API keys and local
  models only. Never a subscription" (section 1), and `magpie.md` section 6
  did not take "offering a Claude subscription as an API to other agents"
  for want of an owner's need. The owner now has the need. What stays:
  onerig never reads sign-in files, the Keychain or any credential store.
  Kind 2 runs the vendor's own CLI, signed in as it already is, as onerig's
  lanes do.
- `onerig run "<goal>" --plain` already runs a whole task without the
  screen, one line per event (`crates/onerig/src/main.rs` `Options`).
- The CLIs on the owner's Mac (help texts, 2026-12-07): `claude` has
  `--tools ""` (no built-in tools), `--include-partial-messages` (text as it
  comes), `--no-session-persistence`, `--strict-mcp-config` and
  `--setting-sources`; `codex exec` has `--sandbox read-only`,
  `--skip-git-repo-check`, `--ephemeral`, `--json` and
  `-o, --output-last-message`.

## 3. How others do it

| Project | What an app calls | What is behind it |
|---|---|---|
| Ollama | OpenAI-compatible `/v1/...` and, from v0.14.0, Anthropic `/v1/messages` (streaming, system, multi-turn, images, tools); loopback `:11434` by default; any key accepted | local models |
| LiteLLM proxy | OpenAI-compatible endpoints and Anthropic `/v1/messages`; a virtual key per app, with budgets | API keys of many vendors, translated |
| CLIProxyAPI | OpenAI (Responses too), Claude and Gemini-compatible endpoints | subscriptions (Claude Code, Codex and others) signed in by its own OAuth login and called directly, round-robin over accounts; OpenAI-compatible upstreams too |
| magpie (`docs/designs/inspirations/magpie.md`) | four APIs, translated | keys, subscriptions and local models |

Sources: Ollama's [Anthropic compatibility](https://docs.ollama.com/api/anthropic-compatibility)
page and [announcement](https://registry.ollama.ai/blog/claude); CLIProxyAPI
at [router-for-me/CLIProxyAPI](https://pkg.go.dev/github.com/router-for-me/CLIProxyAPI/v6@v6.2.8).

CLIProxyAPI's way (its own OAuth login, then the vendor's API called with
the subscription's token) is not taken: onerig holds no vendor credentials,
and that use of a Claude subscription is reported to be outside Anthropic's
terms. Kind 2 runs the official CLI instead.

## 4. Direction (to be drafted)

1. **One address for every app: `onerig-gateway`.** An app gets one base
   URL and one key. Kind 1 is what the gateway already does. Kinds 2 and 3
   need onerig's lanes and runs, which live in the `onerig` binary, so the
   gateway starts `onerig` for them, as `onerig gateway` starts
   `onerig-gateway`. Each program keeps its job: the gateway speaks HTTP and
   holds keys; onerig drives CLIs and still never calls a model API.
2. **Made for apps.**
   - `GET /v1/models` lists the groups, the lane models and the task models
     in OpenAI's shape (Anthropic's for a request with `anthropic-version`).
   - `onerig-gateway env <app>` prints the base URL, the key and a model for
     an app: Cursor, Open WebUI, Claude Code, Codex, a `curl` line.
   - Requests with an `Origin` header stay refused, so no web page can call
     it. An app that calls from inside a browser page cannot use it; one
     that calls from its own server (Open WebUI) can. `env` says so.
3. **Translation (31d).** Chat Completions and Messages first: system
   prompts, turns, images, tool definitions, tool calls and results, stream
   events, stop reasons, usage and errors. Responses later. Reasoning that
   one vendor signs or encrypts (Anthropic's thinking, OpenAI's encrypted
   reasoning) is dropped when the request goes to another (31c's rule).
   Fail-over between members works as before.
4. **Subscription members (kind 2).**
   - A group member may be an onerig lane, `lane = "<name>"` in
     `gateway.toml`, so one group can mix subscriptions and keys: when the
     subscription runs out, the next member takes the request, which is
     onerig's own idea one level down.
   - The gateway runs a new `onerig answer --lane <name>` with the request
     as JSON on stdin. onerig turns the messages into one prompt (the system
     prompt, earlier turns as a transcript, the last user message) and runs
     the lane's CLI as a plain chat: no tools (`claude --tools ""`,
     `codex exec --sandbox read-only`), in an empty temporary folder, no
     session kept, no MCP servers, no project settings. It prints JSON
     lines (text as it comes, usage, the outcome), and the gateway turns
     them into the endpoint's stream or answer.
   - The app's own tools cannot be offered to the CLI (open question 2).
   - Each request is a fresh CLI run with the whole conversation in the
     prompt: no memory between calls, a few seconds' start per call, and
     the whole history paid each time. Resuming the CLI's session for a
     conversation (step 18's kept sessions) is later.
   - A `Quota` outcome marks the member spent with the reset onerig already
     knows (14b), and the group moves on. Apps and onerig's own runs spend
     the same subscription windows, and both see the marks in `quota.json`.
   - A cap on CLI runs at once per lane. Off until the owner adds a lane
     member; `check` prints the terms warning of section 5.
5. **Task models (kind 3).**
   - A model such as `onerig/task`. The last user message is the goal; the
     repository is one the owner listed in `gateway.toml` (open question 3).
   - The gateway runs `onerig run "<goal>" --plain` (or a JSON form of it)
     in that repository. The stream carries progress lines as text, which
     keeps the connection alive and shows the app what happens; the final
     message is the result: done or not, the branch or worktree,
     `git diff --stat`, the reviewer's verdict. Nothing is merged or pushed.
   - One run per repository at a time (the run lock); a second request gets
     a busy error in the endpoint's shape. A run that stops to wait for the
     owner ends the answer with how to continue (`onerig resume <id>` or
     the chat screen).
6. **Usage.** Kind 1 passes the vendor's usage on, kind 2 reports the CLI's
   tokens, kind 3 the run's totals (14a).
7. **Safety.**
   - Loopback, the token, and the `Host` and `Origin` checks, as now.
   - Kinds 2 and 3 run CLIs as the owner: whatever holds the key can spend
     the owner's subscriptions and, with kind 3, change code in the owner's
     repositories (in a worktree, never merged). The key matters more than
     for kind 1 (open question 1).
   - Kind 2 runs with tools off in an empty folder, so an app's prompt
     cannot read the owner's files through the CLI.
   - No prompt is logged, as now.
8. **Out of scope:** listening beyond this computer (Tailscale or the
   network); embeddings, image generation and audio; the legacy
   `/v1/completions`; reading credential stores; calling a vendor's API with
   a subscription's token.

## 5. Risks

- **The vendors' terms for kind 2.** Whether answering another app's
  requests through the official `claude` CLI on a subscription is within
  Anthropic's current terms is not checked, nor the same for OpenAI's plans
  through `codex`. Check before building; off by default; the owner's own
  apps on this computer only, never shared with anyone.
- **Kind 2 is slow and costly per call:** a CLI start for every request and
  the whole history in every prompt.
- **Kind 3 runs long and changes code:** minutes to an hour per request,
  longer than many apps wait, and a run may stop to ask the owner.
- **Translation is the largest piece of code:** every API's corners (tool
  call ids, parallel tool calls, streamed tool arguments, stop reasons).

## 6. Open questions for the draft

1. Keys: the one token file, or a key per app (`onerig-gateway key add
   cursor`), each allowed only some models? With kinds 2 and 3, a key per
   app looks needed.
2. Kind 2 and the app's `tools`: refuse such a request with a 400 that says
   why, or answer without the tools? And later, reuse a CLI session per
   conversation to save tokens?
3. Kind 3: how a request names the repository (the model name, such as
   `onerig/task:<project>`, or a header), what the stream shows, and what
   happens when the run pauses.
4. Should apps be kept from spending a subscription window below a floor,
   so onerig's own runs keep room?
5. Model names: `lane/<name>`, `onerig/task`, or others.
6. The order of the slices, and whether translation comes before kinds 2
   and 3.

## 7. Slices (to refine in the draft)

1. Made for apps: `GET /v1/models` and `onerig-gateway env <app>`. Kind 1
   already answers apps; this makes setting one up easy.
2. Translation between Chat Completions and Messages (31d).
3. Keys per app, if the owner picks them in question 1 (before slice 4).
4. Subscription members (kind 2): `onerig answer` and `lane` members, plain
   chat with tools off.
5. Task models (kind 3).
