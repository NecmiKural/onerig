# Harness-First `/model`, Per-Session Overrides, and Telegram Implicit Topics — Design Draft

Status: draft 2, 2026-12-05 (revised after implementation-readiness and zoom-out Goldfish reviews). Follows `concepts_brief.md`.

## 1. Goals and Non-Goals

### Goals
- Unify TUI and remote `/model` around `Role -> Harness -> (Sub-group) -> Model -> (Effort)`.
- Offer all harnesses installed on the machine (`onerig_core::process::which`) or configured in `config.lanes`.
- Allow `Antigravity (direct)` on any role (including remote) once `accept_vendor_terms_risk = true` is present in `config.toml`.
- Support per-session model overrides (`<session_dir>/models.toml`) that survive tab close/reopen without affecting other tabs or requiring other tabs to be idle.
- Defer tab creation for Telegram implicit topics (`is_name_implicit: true`) so control commands and `/new` / `/resume <id>` never spawn stray empty sessions.

### Non-Goals
- Changing `config.toml` lane schema or breaking backwards compatibility with existing profiles and revisions.
- Accepting Antigravity vendor terms from Telegram/Web without terminal confirmation.
- Allowing `models.toml` to introduce `HarnessKind::Command`, `HarnessKind::Pi`, or untrusted `bin`/`base_url`/`account` values.

## 2. Catalog & Grammar (`onerig-core::catalog`)

### 2.1 `HarnessChoice`
`HarnessChoice { Claude, Codex, Agy, OpenCode }` with:
- `ALL_HARNESSES`: `[Claude, Codex, Agy, OpenCode]`
- `label()`: `"Claude Code"`, `"Codex"`, `"Antigravity"`, `"OpenCode"`
- `token()`: `"claude"`, `"codex"`, `"antigravity"`, `"opencode"`
- `from_token(word)`: matches `token()` plus `"agy"` alias for `Agy`.
- `available_harnesses(config, installed)`: returns `HarnessChoice` values in `ALL_HARNESSES` order where `kind()` is in `installed` OR in `config.lanes`. If empty (e.g. `Fake`-only test fixtures), UI callers fall back to `ALL_HARNESSES` so menus are never empty.

Legacy `PROVIDER_TOKENS` and `role_providers` in `remote/mod.rs` are removed in favor of `HarnessChoice` and `codex_provider_by_token`.

### 2.2 Sub-Groups & Effort
- **Codex (`codex`)**: `CODEX_PROVIDERS` = `[("openai", "OpenAI", ProviderId::CodexOpenai), ("deepseek", "DeepSeek", ProviderId::CodexDeepseek)]`.
- **OpenCode (`opencode`)**: `opencode_groups(models)` extracts unique prefixes before `'/'` (or `"other"` if no `'/'`) preserving order (`opencode-go` first per `opencode::parse_models`). `opencode_models_in_group(models, group)` returns `(full_id, short_label)` where `short_label` strips `"{group}/"` when `id == label` (for `"other"`, returns `(id, label)` directly).
- **Claude (`claude`)**: `ALL_EFFORTS` = `[Low, Medium, High, Xhigh, Max]`. `parse_effort(word)` accepts `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"extra"` (alias for `Xhigh`), `"max"`.

### 2.3 Remote Command Grammar (`crates/onerig/src/remote/mod.rs`)
```text
/model                                               -> Roles { scope: Auto }
/model default                                       -> Roles { scope: Default }
/model session                                       -> Roles { scope: Session }
/model reset                                         -> Reset
/model [default|session] <role>                      -> Harnesses { scope, role }
/model [default|session] <role> <harness> [a1 [a2]]  -> Step { scope, role, harness, args }
```
Where `<role>` is `planner|reviewer|worker`, `<harness>` is `claude|codex|antigravity|agy|opencode`, and at most 2 arguments follow `<harness>`:
- `claude`: `[<model> [<effort>]]`
- `codex`: `[<openai|deepseek> [<model>]]`
- `antigravity`: `[<model>]`
- `opencode`: `[<group> [<model>]]` or `[<full_model_with_slash>]`

## 3. Per-Session Overrides (`SessionModels`)

### 3.1 Storage & Trust Boundary (`crates/onerig-core/src/config.rs`, `session.rs`)
- Stored at `<repo>/.onerig/sessions/<session_id>/models.toml`:
  ```rust
  pub struct SessionModels {
      pub roles: Roles,
      pub lanes: BTreeMap<String, Lane>,
  }
  ```
- `session_models_from_config(config)` extracts `config.roles` and only the lanes referenced by those three chains.
- `apply_session_models(base, models)` clones `base`, inserts `models.lanes` into `config.lanes`, and sets `config.roles = models.roles.clone()`.
- Serialization (`session_models_to_toml`) and parsing (`parse_session_models`) stay inside `config.rs`, reusing `OutRoles`, `out_lane`, `RawRoles`, `lane_from`, and `roles_from`.
- **Trust validation (`validate_session_models(&models, &base_config)`):**
  Because `models.toml` resides inside `<repo>/.onerig/sessions/`, a cloned repo could plant an arbitrary `models.toml`. Before applying `SessionModels` in `Tab::new`:
  - Only allow `HarnessKind::{Claude, Codex, Agy, OpenCode}` (plus `Fake` when `allow_fake`). Reject `Command` and `Pi`.
  - Require `bin == harness.name()`, `base_url.is_none()`, and `account.is_none()`, unless an existing lane in `base_config.lanes` has that exact `(harness, bin, base_url, account)` tuple.
  - Require `accept_vendor_terms_risk == false`, or `any_agy_risk_accepted(base_config)` is `true` for `Agy` direct lanes.

### 3.2 Tab & Screen Lifecycle (`chat/mod.rs`, `chat/tabs.rs`, `chat/picker.rs`, `chat/render.rs`)
- `TabBase` carries `allow_fake: bool` and `installed_harnesses: Vec<HarnessKind>` (populated in `open_screen` using `onerig_core::process::which`; empty in test fixtures).
- `Tab` holds `session_models: Option<SessionModels>` and `Chat.has_session_models: bool`.
- **`Tab::new` order:** Load and validate `session.read_models(base.allow_fake)` *before* `Lanes::build` and `Chat::new`. Apply `apply_session_models(&base.config, &models)` if valid (falling back to `base.config` with a system notice if invalid or `Lanes::build` fails).
- **Shared `Tab::install_config`:** `adopt_config`, `apply_session_config`, and `reset_session_config` share one helper that rebuilds `Lanes`, sets `self.config` & `self.runner`, refreshes `self.chat` & quota, and pushes any status message.
- **`Tab::reload_config(&mut self, base_config)`:** If `self.session_models` is `Some(models)`, re-applies `apply_session_models(base_config, &models)` so global `config.toml` saves never overwrite a session's override.
- **Default vs Session isolation:**
  - `SaveConfig(new_cfg, summary)` saves `config.toml`, updates `self.base.config`, and reloads all tabs (while keeping each tab's own `session_models` if present).
  - `SaveSessionConfig(new_cfg, summary)` saves only to `tabs[index]`'s `models.toml` without checking `refuse_other_tab_work` and without mutating `config.toml` or other tabs.
  - `ResetSessionConfig` clears `models.toml` on `tabs[index]` and adopts `self.base.config`.
  - `/profile <name>` / `/profile save <name>` read `self.base.config` (not `tabs[index].config`) so session overrides never leak into `config.toml` or fail `check_profiles`.
- **Shared Live Models Cache:** `Screen` caches `agy_models` and `opencode_models` plus `agy_fetched`/`opencode_fetched`. `BgEvent::Models` updates `Screen` and all open tabs; `push_tab` seeds new tabs from `Screen`'s cache.
- **TUI `ModelPicker`:**
  - Holds both `default_config: Config` (`base.config`) and `session_config: Config` (`tab.config`), plus `scope: ModelScope`, `has_session_override: bool`, `can_edit_default: bool`, `installed: Option<&[HarnessKind]>`.
  - `/model` opens even while other tabs work (`can_edit_default = false`, initial `scope = Session`). When `can_edit_default == true`, starts in `Session` if `has_session_override` else `Default`.
  - In `Step::Roles`: `s` toggles `Default` <-> `Session` (when `can_edit_default`); `r` triggers `PickerAction::ResetSession` (when `has_session_override`).
  - Steps: `Roles` -> `RoleChain` -> `ChooseHarness` -> (`ChooseGroup` for non-gateway `Codex`/`OpenCode`) -> `ChooseModel` -> (`ConfirmRisk` if Agy direct unaccepted). `Pi` lanes in `RoleChain` show `"pi lane: edit it in the configuration file"` like `Command`.
  - Panel title in `render.rs`: `" Lanes "` or `" Lanes · session "`.

### 3.3 Remote `/model` Scope & Flows (`chat/remote_model.rs`)
- **Scope resolution:**
  - Inside a mapped topic: `Auto` resolves to `ModelScope::Session`.
  - Outside a mapped topic (unmapped topic or non-topic mode): `Auto` resolves to explicit `ModelScope::Default` (so generated buttons use `/model default ...` and never drift if a session opens later).
  - `/model session ...` always targets `ModelScope::Session` (on the topic's tab or `remote_target`).
  - `/model default ...` always targets `ModelScope::Default` using `self.base.config`.
  - `/model reset` in a mapped topic or non-topic target tab runs `ResetSessionConfig`; in an unmapped topic it answers `"no session override outside a session topic"` without opening a tab.
- **Live model fetch:** Trigger `fetch_models` for `Agy` and `OpenCode` (when available) at `Roles`, `Harnesses`, and `Step`.
- **Refusals:** `ModelScope::Session` checks only `tab_busy_line(index)` (target tab's own `main_busy`/`side_busy`) and `tabs[index].chat.picker.is_some()`. `ModelScope::Default` checks `remote_change_refusal(index)` (all tabs idle + no open picker). Existing gateway/command/pi/fake first lanes return `"change it on the screen"`.
- **Harnesses & Steps:**
  - `Claude`: `[]` -> models; `[model]` -> effort buttons (`low`, `medium`, `high`, `xhigh`, `max`); `[model, effort]` -> save (keeping existing `ultracode`).
  - `Codex`: `[]` -> `[openai, deepseek]`; `[sub]` -> models; `[sub, model]` -> save.
  - `Agy`: checks `any_agy_risk_accepted(&self.base.config) || any_agy_risk_accepted(config)`: if true -> `AgyDirect` (`accept_vendor_terms_risk: true`) for all roles; if false -> `AgyHandover` for `Worker`, or clear refusal for `Planner`/`Reviewer` directing to terminal `/model`.
  - `OpenCode`: `[]` -> prefix groups (`opencode_groups`); `[group]` -> models in group (or direct save if `arg` contains `'/'` or matches a slashless model); `[group, model]` -> save.
  - Save confirmation says `"/model reset restores the default configuration"` for `Session` and `"/config undo on the screen reverts it"` for `Default`.

## 4. Telegram Implicit Topic Routing (`chat/remote.rs`)

- `open_created_topic(thread, implicit)`: when `implicit == true`, return immediately without opening a tab. Only explicit topic creation (`implicit == false`) opens a tab eagerly.
- `handle_unmapped_topic(thread, command, raw)`:
  - **No tab opened** for: `Help`, `Status`, `Profile(_)`, `Update { .. }`, `Pair(_)`, `Refused(_)`, `Resume(None)`, `Tab(_)` (`"in a topic, the topic is the tab"`), `Model(Reset)` (`"no session override outside a session topic"`), and `Model` when scope is `Auto` or `Default` (calling `ensure_remote_target()` and passing `in_mapped_topic = false`).
  - **`/new`**: calls `new_tab()`, restores `self.active`; on `Ok(new)` maps `thread` to `new`, sends `Outbound::RenameTopic { chat_id, thread, name: format!("session {}", new + 1) }`, calls `say_to(new, &line)` + `tell_phone(&line)` (without recording `/new` in `transcript.jsonl` so empty sessions don't become `SessionDir::latest`); on `Err(err)` answers `err` in `thread`.
  - **`/resume <id>`**: calls `open_session(id)`, restores `self.active`; on `Ok(new)` if `new` already has a topic answers `made_topic_line`, else maps `thread` to `new`, renames `thread` via `topic_name`, and answers in `thread`; on `Err(err)` answers `err` in `thread`.
  - **Session/work commands** (`Planner`, `Lane`, `Btw`, `Go`, `Stop`, `Model` with explicit `Session`): calls `open_topic_tab(thread, true)` and dispatches `handle_in_topic(index, command, raw)`.

## 5. Rollout Slices

1. `onerig-core` (`catalog.rs`, `config.rs`, `session.rs`): `HarnessChoice`, sub-group/effort helpers, `SessionModels` + trust validation.
2. TUI (`picker.rs`, `state.rs`, `mod.rs`, `tabs.rs`, `render.rs`): harness-first picker, `Default`/`Session` separation, shared model cache, `/profile` reading `base.config`.
3. Remote (`remote/mod.rs`, `chat/remote_model.rs`, `chat/remote.rs`): remote `/model`, implicit topic deferral.
4. Docs & Gates: `docs/STATUS.md`, `README.md`, `fmt`, `clippy`, `test`, `crapper`, `dryer`, `mutator`.
