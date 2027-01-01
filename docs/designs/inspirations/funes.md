# What onerig could take from funes

Notes of 2026-12-31. Read at <https://github.com/huggingface/funes> commit
`5cdc424` (Apache-2.0, Rust): `README.md`, `Cargo.toml`, `docs/RATIONALE.md`,
`docs/funes-jsonl.md`, `docs/add.md`, `docs/recall.md`, `docs/sessions.md`,
`docs/push.md`, `docs/export.md`, `docs/ask.md`, `docs/landscape.md`,
`src/agents.rs`, `src/commands/mcp.rs`, `src/commands/scrub.rs`, and
`src/commands/sketch.rs`. Nothing was built, installed, or run; every claim
below is read from source or docs, not observed.

## 1. What it is

A standalone Rust CLI and MCP server (`funes mcp`) giving AI coding agents
(Claude Code, Codex, pi, and community integrations via `.funes.jsonl`)
durable, searchable, verbatim recall over past sessions across harnesses and
models.

- **No LLM at ingest, no proactive prompt injection:** converts transcripts
  into `.funes.jsonl` turns, chunks them into a local Lance (`lance` +
  Arrow/DataFusion) dataset, embeds with a pinned local model (from-scratch
  BLAS/Metal/CUDA forward in Rust over `safetensors` + `tokenizers`, ONNX
  optional), and serves fused vector + BM25 search reranked by a cross-encoder
  strictly on demand.
- **Read-only MCP tools:** `recall` (with a `oneline` index mode), `get` (by
  `session_id` + dense `seq` range), `sessions` (with `limit`/`offset`),
  `sketch` (cached digests), and `scan` (literal string search across stitched
  chunks).
- **Adjacent commands:** `funes ask <agent>` for one-shot grounded Q&A with
  tools and MCP disabled, optional Hub publishing (`funes push <org>/<repo>`,
  private by default) behind a fail-closed TruffleHog gate (`funes scrub`
  repairs local memory in place and sweeps old dataset versions), and ATIF v1.7
  trajectory export (`funes export`).

## 2. Taking its code or using it as a harness: no

- **Code:** pulls in `lance`, `arrow`, `DataFusion`, `tokenizers`,
  `safetensors`, and `faer` / Metal / CUDA backends plus hundreds of MB of
  local model weights, incompatible with onerig's single lightweight Rust
  binary.
- **Harness:** a read-only memory sidecar, not a coding agent (it runs no
  generative loop of its own).
- **Using it beside onerig today:** because step 56 (`adapter/claude_context.rs`)
  passes the owner's MCP servers (deferred via `ToolSearch`) to Claude workers
  and lead, and `onerig lead` opens the harness's own screen, a user who runs
  `funes add claude` or `funes add codex` already gets `funes` recall alongside
  onerig with no code here. Caveat: onerig disables Claude hooks
  (`disableAllHooks: true`) and passes `--strict-mcp-config` to planner and
  reviewer jobs, so `funes` hooks do not fire automatically inside onerig
  jobs.

## 3. What onerig already has

- Append-only plain-Markdown project memory (`.onerig/memory.md`, steps 16 and
  37c), worker lessons plus the kibitzer (step 58), budgeted worker hand-overs
  (steps 36 and 37a/b), and per-session `transcript.jsonl` + per-run
  `log.jsonl` stored on disk.
- What onerig lacks compared to `funes`: pull-on-demand search across past
  sessions and runs (currently only the newest 12 KiB of `.onerig/memory.md`
  and the current session's tail are visible), and a way to feed onerig's own
  cross-harness session/run history into `funes`.

## 4. Worth taking

In the order they look worth doing. The owner picks.

1. **Pull-on-demand literal history scan and range read for the lead (no
   embeddings)** (`docs/RATIONALE.md`, `docs/sessions.md`,
   `src/commands/mcp.rs`). A small read-only lead MCP tool or CLI
   (`search_history` / `onerig search`) that performs literal substring search
   across `.onerig/sessions/` and `.onerig/runs/` (never regex, so a zero-hit
   answer is trustworthy), returns a cheap `oneline`-style hit list with
   session/run id and line/seq range, and lets the lead read bounded ranges on
   demand. Zero new dependencies, zero LLM cost, zero proactive context bloat.
2. **An `onerig` -> `.funes.jsonl` exporter** (`docs/funes-jsonl.md`). For
   owners who want `funes`'s full semantic, reranked, cross-machine recall over
   onerig's own cross-harness sessions and run verdicts without embedding Lance
   in onerig. Deterministic `turn_uuid`, dense `seq`, `harness = "onerig"`,
   atomic write-and-rename off `.jsonl`, verified with `funes index --check`.
3. **Strict MCP request validation (`deny_unknown_fields`) and explicit clamp
   reporting** (`src/commands/mcp.rs`, `src/commands/sketch.rs`). Reject
   unknown fields on lead MCP tool calls by name instead of silently ignoring
   hallucinated parameters, and report when `wait(seconds)`,
   `delegate_in(seconds)`, or output caps were clamped.
4. **`oneline` index mode before drill-down** (`src/commands/mcp.rs`). Cheap
   single-line hits carrying provenance and a target handle before full fetch
   (matches `status()` omitting `summary`/`diffstat`, good default for any
   future `diff(task_id)` or history search tool).
5. **Fail-closed secret scanning and re-scan-after-redaction** (`docs/push.md`,
   `src/commands/scrub.rs`). Reference blueprint if onerig ever adds session or
   trajectory export/sharing: reconstruct split chunks before scanning, re-scan
   redacted text to catch newly exposed secrets, and drop blocks that cannot be
   cleanly redacted.
6. **Release build profile notes** (`Cargo.toml`).
   `[profile.release.package."*"] codegen-units = 1` (avoids macOS
   `__eh_frame` bloat) and a `thin` LTO `dist` profile for CI release binaries.

## 5. Not for onerig

- Bundling Lance/Arrow/DataFusion or local embedding/reranking models and
  Metal/CUDA backends into `onerig`.
- Hugging Face Hub syncing, dataset cards, or anonymous Hub install-id
  telemetry (`~/.funes/install-id`).
- Downloading third-party agent integration bundles (`funes add --from`).
- ATIF v1.7 trajectory export unless benchmarking or post-training becomes a
  goal.
