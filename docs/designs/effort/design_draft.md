# Effort in `/model` (draft 2)

Owner's request (2026-12-13, through the session that fixed the codex model
list): pick a lane's reasoning effort ("how hard it thinks") from `/model` on
the screen and on Telegram, for every harness that takes one, offering only
the levels that harness and model take, saved to `config.toml` like the other
`/model` choices.

Draft 2 answers an independent implementation-readiness review of draft 1
(12 findings: the type change's reach, exact load/save rules, the codex
provider check, flag placement, the phone grammar, the picker steps, shared
lanes, plumbing names and missing tests).

## 1. What exists today

- `Lane.effort: Effort` (`low`, `medium`, `high`, `xhigh`, `max`), default
  `medium`, accepted in `config.toml` on `claude` lanes only. The claude
  adapter always passes `--effort <level>` (or `ultracode`).
- Screen: on a claude model list, `Tab` cycles the effort and `u` toggles
  ultracode; only the footer shows it. Nothing for other harnesses.
- Telegram: `/model <role> claude <model>` offers the five levels as buttons,
  `/model <role> claude <model> <effort>` saves. Nothing for other harnesses.
- Codex ignores `Lane.effort`; it runs with its own default. An OpenAI lane
  runs with `--ignore-user-config`, so that default is the model's
  `default_reasoning_level`.

## 2. Which harnesses take an effort, and which levels

| Harness | How | Levels offered |
|---|---|---|
| `claude` | `--effort <level>` (Claude Code 2.x `--help`: low, medium, high, xhigh, max) | all five, every model; `ultracode` stays a claude toggle |
| `codex`, provider `openai` | `-c model_reasoning_effort="<level>"` | a `default` row (codex's own default for the model), then the model's `supported_reasoning_levels` from `codex debug models` that onerig knows (low..max); a model with no known levels: low, medium, high |
| `codex` deepseek or gateway | none checked | none |
| `agy` | part of the model name (`gemini-4-carbon-high`) | none: the model choice is the effort |
| `opencode` | `-m provider/model#variant` | none: OpenCode 2.4.6 lists no variants (`opencode models` prints ids only, `opencode api GET /api/provider` returns no models); a variant can still be typed as a custom model |
| `pi`, `hermes`, `command`, `fake` | none | none |

Evidence for the low/medium/high fallback: on 2026-12-13 every model in the
live lists of codex 0.175.0 (12 models) and 0.177.1 (13) and in 0.177.1's
bundled catalog (14) lists low, medium and high; the smallest set is
`gpt-5.5`'s low..xhigh.

Codex's `ultra` ("maximum reasoning with automatic task delegation") and
`persistent` (only `gpt-6.3-astra`, codex 0.177+) are left out: `Effort` has
no such level and claude has none either. Adding `ultra` later means an
`Effort::Ultra` that config refuses on claude lanes.

## 3. Configuration

- `Lane.effort` becomes `Option<Effort>`; `None` means the harness's own
  default. `LaneSpec.effort` becomes `Option<Effort>` too.
- Load (`effort_of`): a claude lane gets the key's level or `Some(Medium)`,
  so a claude lane is never `None` after loading (today's behaviour); a codex
  lane gets the key's level or `None`; every other harness `None`.
- `lane_from_spec`: a claude spec's `None` becomes `Some(Medium)`; otherwise
  the spec's effort is copied.
- Key rule: `effort` is allowed on `[Claude, Codex]`. After the provider is
  resolved, a codex lane with `effort` whose provider is not `openai` (a
  missing `provider` is deepseek) is refused with key `lanes.<name>.effort`
  and "effort applies to OpenAI codex lanes only".
- Save (`out_lane`): `effort` is written for a claude lane (as today) and for
  an OpenAI codex lane whose effort is set; never otherwise. A codex lane set
  back to `default` loses the key.
- `models.toml` (session overrides) and profiles go through the same
  `lane_from`/`out_lane`, so they follow these rules. No `models.toml`
  written so far holds `effort` on a codex lane (`out_lane` wrote it for
  claude only), so none becomes invalid.
- Reads of `Lane.effort` to update: the claude adapter (`unwrap_or(Medium)`),
  `picker::lane_summary`, `picker::initial_effort`, `remote_model` save path,
  and about 30 struct literals in tests across both crates
  (`effort: Effort::X` becomes `effort: Some(Effort::X)` for claude lanes,
  `effort: None` elsewhere).

## 4. Codex adapter

- `Codex` stores `effort: Option<Effort>`, taken from the lane only when the
  provider is `openai`.
- `head_args` (which every exec spawn uses: fresh, resumed, every role
  including the lead) pushes `-c` and `model_reasoning_effort="<level>"`
  beside `--ignore-user-config` when the effort is set. `exec resume` takes
  `-c` (the sandbox override already uses it).
- `interactive` (`/raw`) puts the same pair before `resume` or `--model`:
  `codex -c model_reasoning_effort="high" [resume <id> | --model <m>] <prompt>`
  (`codex --help` and `codex resume --help` both list `-c`).
- `codex::parse_model_efforts(stdout) -> BTreeMap<String, ModelEffort>` reads
  the same `codex debug models` output as `parse_models`, models with
  `visibility = "list"` only; `ModelEffort { levels: Vec<Effort>, default:
  Option<Effort> }` (in `catalog`), levels in the output's order, unknown
  words (`ultra`, `persistent`) dropped, a model with no known level left out.

## 5. Choosing levels: one function

`catalog::effort_choices(provider, known: Option<&ModelEffort>) ->
Vec<Option<Effort>>`: Claude: the five levels as `Some`; CodexOpenai: `None`
first, then the known levels, or low/medium/high when `known` is `None`;
every other provider: empty, which means no effort step. The screen and the
phone both call it.

## 6. Live list plumbing

- `chat/models.rs`: `pub(crate) type ModelEfforts = BTreeMap<String,
  ModelEffort>` (key: model id, codex only), and the fetch returns
  `pub(crate) struct Fetched { models: Vec<(String, String)>, efforts:
  ModelEfforts }`; `ModelFetch` becomes `fn(&str) -> Fetched`. Only the codex
  fetch fills `efforts` (it parses the one `codex debug models` output
  twice); the others return it empty.
- `BgEvent::Models(provider, Fetched)`; `Chat` keeps `efforts: ModelEfforts`
  beside `models` and merges a fetch's efforts into it; the screen's sharing
  of lists between tabs shares efforts the same way; the picker gets the map
  through `with_context`.
- The effort step's choices are computed once on entry; a list arriving
  while the step is open does not change them.

## 7. Screen

`Role -> Harness -> [Group] -> Model -> [Effort]`.

| From | Key | To |
|---|---|---|
| model list (any role: planner, reviewer, worker lane edit or add, lead) | Enter on a model whose `effort_choices` is not empty | effort step |
| model list | Enter on a model with no choices | saved as today (agy may still ask for vendor-terms confirmation) |
| custom model input | Enter | effort step when the provider has choices (codex: low/medium/high after `default`), else saved |
| effort step | Up/Down | moves |
| effort step (claude) | `u` | toggles ultracode |
| effort step | Enter | saves the lane with the highlighted effort (`default` = `None`) |
| effort step | Esc | back to the model list with that model highlighted, or to the custom input holding the typed text |

- The step's rows: `default (low)` (the model's default when known, else
  `default`) for codex, then the level words. The highlight starts on the
  lane's current effort when the edited lane already has the chosen
  provider and that choice is offered; otherwise claude starts on `medium`
  and codex on `default`. Ultracode starts from the lane's when it stays
  claude, else off. An effort never carries across providers.
- `Step::ChooseEffort { target, provider, group, model, choices:
  Vec<Option<Effort>>, selected, ultracode, custom: bool }` (`custom` says
  where Esc returns). `Step::ChooseModel` loses its effort and ultracode,
  which the new step owns; `ConfirmRisk` loses its effort, since agy
  direct has none.
- `Tab` no longer cycles the effort on the model list; `next_effort` and its
  test go. `Tab` still toggles agy handover/direct for workers. The model
  list footer for claude/codex says `Enter choose effort`.
- `lane_summary` shows a set codex effort like claude's:
  `codex/openai · gpt-6.3-astra (high)`; `None` shows no parentheses.
- Shared lanes: editing one role's lane already splits a lane two roles
  share (step 51), so an effort change on the lead leaves the planner's lane
  as it was. A test covers it.

## 8. Telegram and the web page

The web page sends the same `/model` commands and buttons as Telegram, so it
needs nothing of its own.

- Grammar (`remote::parse_model`): up to three words after `codex`
  (`openai <model> <effort>`), two after every other harness as today.
- Claude: `[model]` offers `effort_choices` as buttons; `[model, word]`
  saves; an unknown word answers with the levels.
- Codex: `[openai, model]` offers `default` (labelled `default (low)` when
  known) and the levels as buttons; `[openai, model, word]` saves, `default`
  meaning `None`; a word not among the model's choices answers "<model>
  takes: default, low, ...". `[deepseek, model]` saves as today; a third word
  after deepseek answers "deepseek lanes have no effort".
- The save path takes the effort explicitly (`Option<Effort>`); ultracode is
  kept from the lane only when it stays claude. The answer names the
  effort: `codex/openai gpt-6.3-astra (high)`, or no parentheses for `default`.
- A model must be in the listed models, as today (the phone has no custom
  model input).

## 9. Slices

1. Core (`onerig-core`): `Option<Effort>` with the load, key and save rules,
  `LaneSpec`, the codex adapter flags and `parse_model_efforts`,
  `ModelEffort` and `effort_choices`; every struct literal and reader
  updated so the workspace builds and the existing behaviour is unchanged.
2. Chat (`onerig`): `Fetched`/`ModelEfforts` plumbing, the screen's effort
  step, the phone's codex effort and the shared function for claude, the
  summaries, README and STATUS.

## 10. Tests

- config: `effort` on an OpenAI codex lane parses and round-trips; on a
  deepseek or provider-less codex lane it is refused as
  `lanes.<name>.effort`; a claude lane without `effort` loads
  `Some(Medium)` and writes `medium`; a codex lane without it writes none;
  a `models.toml` lane with a codex effort loads.
- codex adapter: the override appears for a set effort on OpenAI in fresh,
  resumed and lead spawns and in `interactive` (fresh and resume); never for
  `None`, deepseek or gateway lanes.
- `parse_model_efforts` on a `codex debug models` excerpt: `ultra` and
  `persistent` dropped, a hidden model and a model with no known level left
  out, the default read.
- `effort_choices` for every provider, a known and an unknown codex model.
- picker: claude and codex (each role, lead included) reach the step; Enter
  saves the highlighted effort; `default` saves `None` and removes the key;
  Esc returns to the same model, or to the custom text; `u` toggles
  ultracode; agy and opencode save without a step; a claude effort does not
  carry into a codex lane or back; a shared planner/lead lane splits.
- remote: codex model, then effort buttons, then save; `default`; a word the
  model does not take; deepseek with a third word; claude unchanged; the
  grammar refuses a third word after claude, agy and opencode.

## 11. Out of scope

OpenCode variants (needs a source that lists them), codex `ultra` and
`persistent`, DeepSeek reasoning settings, checking at run time that a saved
effort still suits a model changed by hand.

## 12. Addendum (2026-12-16): ultracode in both choosers

Owner's ask: when choosing the effort for Claude Code, offer both the effort
level and turning ultracode on and off, on the screen and on Telegram.
Ultracode stays Claude-only: `u` still toggles it on the effort step, and the
step now appends one `ultracode: off|on` row after the levels (Up/Down to it,
Enter toggles it without saving; Enter on a level saves the effort and the
toggle together). Telegram's Claude effort offer gets a matching toggle
button; `<model> <ultracode|no-ultracode>` re-offers the efforts with the
toggle flipped and `<model> <effort> <ultracode|no-ultracode>` saves both,
while a bare effort word keeps the lane's current ultracode. The flag is
only written into button commands when it differs from the lane's own state,
and the saved lane summary reads `claude · <model> (<effort>, ultracode)`.
