//! Pure provider/model catalog and role-lane editing helpers for `Config`.

use std::collections::BTreeSet;

use crate::config::{CodexProvider, Config, Effort, HarnessKind, Lane, Mode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleSlot {
    Planner,
    Reviewer,
    Worker,
    Lead,
}

const ROLE_LABELS: [&str; 4] = ["planner", "reviewer", "worker", "lead"];

impl RoleSlot {
    /// Every slot, in the order `/model` lists them.
    pub const ALL: [RoleSlot; 4] = [
        RoleSlot::Planner,
        RoleSlot::Reviewer,
        RoleSlot::Worker,
        RoleSlot::Lead,
    ];

    pub fn label(self) -> &'static str {
        ROLE_LABELS[self as usize]
    }
}

/// The harnesses `/model` offers first; sub-groups (Codex provider, OpenCode
/// model group, Claude effort) come after the harness is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessChoice {
    Claude,
    Codex,
    Agy,
    OpenCode,
    Copilot,
}

pub const ALL_HARNESSES: [HarnessChoice; 5] = [
    HarnessChoice::Claude,
    HarnessChoice::Codex,
    HarnessChoice::Agy,
    HarnessChoice::OpenCode,
    HarnessChoice::Copilot,
];

const HARNESS_META: [(HarnessChoice, HarnessKind, &str, &[&str]); 5] = [
    (
        HarnessChoice::Claude,
        HarnessKind::Claude,
        "Claude Code",
        &["claude"],
    ),
    (
        HarnessChoice::Codex,
        HarnessKind::Codex,
        "Codex",
        &["codex"],
    ),
    (
        HarnessChoice::Agy,
        HarnessKind::Agy,
        "Antigravity",
        &["antigravity", "agy"],
    ),
    (
        HarnessChoice::OpenCode,
        HarnessKind::OpenCode,
        "OpenCode",
        &["opencode"],
    ),
    (
        HarnessChoice::Copilot,
        HarnessKind::Copilot,
        "GitHub Copilot",
        &["copilot"],
    ),
];

impl HarnessChoice {
    fn meta(
        self,
    ) -> &'static (
        HarnessChoice,
        HarnessKind,
        &'static str,
        &'static [&'static str],
    ) {
        &HARNESS_META[self as usize]
    }

    pub fn label(self) -> &'static str {
        self.meta().2
    }

    /// The word `/model` accepts for this harness.
    pub fn token(self) -> &'static str {
        self.meta().3[0]
    }

    pub fn kind(self) -> HarnessKind {
        self.meta().1
    }

    /// `token()`, plus the shorter `agy` alias for Antigravity.
    pub fn from_token(word: &str) -> Option<HarnessChoice> {
        HARNESS_META
            .iter()
            .find(|(_, _, _, words)| words.contains(&word))
            .map(|(choice, _, _, _)| *choice)
    }
}

pub fn harness_choice_of(lane: &Lane) -> Option<HarnessChoice> {
    match lane.harness {
        HarnessKind::Claude => Some(HarnessChoice::Claude),
        HarnessKind::Codex => Some(HarnessChoice::Codex),
        HarnessKind::Agy => Some(HarnessChoice::Agy),
        HarnessKind::OpenCode => Some(HarnessChoice::OpenCode),
        HarnessKind::Copilot => Some(HarnessChoice::Copilot),
        HarnessKind::Pi
        | HarnessKind::Hermes
        | HarnessKind::Freehand
        | HarnessKind::Cline
        | HarnessKind::Goose
        | HarnessKind::Command
        | HarnessKind::Fake => None,
    }
}

/// The harnesses installed on this machine or already configured in a lane,
/// in `ALL_HARNESSES` order.
pub fn available_harnesses(config: &Config, installed: &[HarnessKind]) -> Vec<HarnessChoice> {
    ALL_HARNESSES
        .into_iter()
        .filter(|choice| {
            installed.contains(&choice.kind())
                || config
                    .lanes
                    .values()
                    .any(|lane| lane.harness == choice.kind())
        })
        .collect()
}

/// The Codex sub-providers, in picker order.
pub const CODEX_PROVIDERS: [(&str, &str, ProviderId); 2] = [
    ("openai", "OpenAI", ProviderId::CodexOpenai),
    ("deepseek", "DeepSeek", ProviderId::CodexDeepseek),
];

pub fn codex_provider_by_token(token: &str) -> Option<ProviderId> {
    CODEX_PROVIDERS
        .iter()
        .find(|(word, _, _)| *word == token)
        .map(|(_, _, provider)| *provider)
}

pub fn codex_provider_token(provider: ProviderId) -> Option<&'static str> {
    CODEX_PROVIDERS
        .iter()
        .find(|(_, _, id)| *id == provider)
        .map(|(word, _, _)| *word)
}

fn opencode_group_of(id: &str) -> &str {
    id.split_once('/').map_or("other", |(prefix, _)| prefix)
}

/// Unique OpenCode model groups, in first-seen order.
pub fn opencode_groups(models: &[(String, String)]) -> Vec<String> {
    let mut groups: Vec<String> = Vec::new();
    for (id, _) in models {
        let group = opencode_group_of(id);
        if !groups.iter().any(|known| known == group) {
            groups.push(group.to_string());
        }
    }
    groups
}

/// The `(full_id, short_label)` entries of `group`, in their original order.
pub fn opencode_models_in_group(models: &[(String, String)], group: &str) -> Vec<(String, String)> {
    models
        .iter()
        .filter(|(id, _)| opencode_group_of(id) == group)
        .map(|(id, label)| {
            let short = if id == label {
                label
                    .strip_prefix(&format!("{group}/"))
                    .unwrap_or(label)
                    .to_string()
            } else {
                label.clone()
            };
            (id.clone(), short)
        })
        .collect()
}

/// The Claude effort levels, in picker order.
pub const ALL_EFFORTS: [Effort; 5] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::Xhigh,
    Effort::Max,
];

/// `ALL_EFFORTS`' words; `"extra"` is an alias for `"xhigh"`.
pub fn parse_effort(word: &str) -> Option<Effort> {
    match word {
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" | "extra" => Some(Effort::Xhigh),
        "max" => Some(Effort::Max),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProviderId {
    Claude,
    CodexOpenai,
    CodexDeepseek,
    AgyDirect,
    OpenCode,
    AgyHandover,
    Copilot,
}

impl ProviderId {
    pub fn label(self) -> &'static str {
        match self {
            ProviderId::Claude => "Anthropic (Claude Code)",
            ProviderId::CodexOpenai => "OpenAI (Codex)",
            ProviderId::CodexDeepseek => "DeepSeek (Codex)",
            ProviderId::AgyDirect => "Antigravity (direct)",
            ProviderId::OpenCode => "OpenCode (Go / CLI)",
            ProviderId::AgyHandover => "Antigravity (manual handover)",
            ProviderId::Copilot => "GitHub Copilot (CLI)",
        }
    }

    pub fn base_lane_name(self) -> &'static str {
        match self {
            ProviderId::Claude => "claude",
            ProviderId::CodexOpenai => "openai",
            ProviderId::CodexDeepseek => "deepseek",
            ProviderId::OpenCode => "opencode",
            ProviderId::AgyDirect | ProviderId::AgyHandover => "gemini",
            ProviderId::Copilot => "copilot",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneSpec {
    pub provider: ProviderId,
    pub model: String,
    pub effort: Option<Effort>,
    pub ultracode: bool,
    pub accept_vendor_terms_risk: bool,
}

/// One model's reasoning levels, as `codex debug models` reports them: the
/// levels the model takes (in the output's order) and its own default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEffort {
    pub levels: Vec<Effort>,
    pub default: Option<Effort>,
}

/// The efforts a provider and model offer, in picker order; an empty result
/// means the provider has no effort step. `default` is `None`, which stands
/// for the harness's own default and comes first for codex. `known` is the
/// model's levels from the live list; without them codex offers low, medium
/// and high, which every model codex listed on 2026-12-13 takes.
pub fn effort_choices(provider: ProviderId, known: Option<&ModelEffort>) -> Vec<Option<Effort>> {
    match provider {
        ProviderId::Claude => ALL_EFFORTS.into_iter().map(Some).collect(),
        ProviderId::Copilot => {
            let mut choices = vec![None];
            choices.extend(ALL_EFFORTS.iter().copied().map(Some));
            choices
        }
        ProviderId::CodexOpenai => {
            let mut choices = vec![None];
            match known {
                Some(known) => choices.extend(known.levels.iter().copied().map(Some)),
                None => choices.extend([Effort::Low, Effort::Medium, Effort::High].map(Some)),
            }
            choices
        }
        _ => Vec::new(),
    }
}

const SINGLE_ROLE_PROVIDERS: [ProviderId; 6] = [
    ProviderId::Claude,
    ProviderId::CodexOpenai,
    ProviderId::CodexDeepseek,
    ProviderId::AgyDirect,
    ProviderId::OpenCode,
    ProviderId::Copilot,
];

const WORKER_PROVIDERS: [ProviderId; 7] = [
    ProviderId::Claude,
    ProviderId::CodexOpenai,
    ProviderId::CodexDeepseek,
    ProviderId::AgyDirect,
    ProviderId::AgyHandover,
    ProviderId::OpenCode,
    ProviderId::Copilot,
];

const CLAUDE_MODELS: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];
const OPENAI_MODELS: [&str; 9] = [
    "gpt-6.3-astra",
    "gpt-6.2-sol",
    "gpt-6.2-astra",
    "gpt-6.1-terra",
    "gpt-6.1-sol",
    "gpt-6-astra",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-luna",
];
const DEEPSEEK_MODELS: [&str; 2] = ["deepseek-flash", "deepseek-v4-pro"];
const AGY_MODELS: [&str; 8] = [
    "gemini-4-carbon-high",
    "gemini-4-hydrogen-medium",
    "gemini-4-neon-high",
    "gemini-4-neon-xhigh",
    "gemini-3.8-flash-high",
    "claude-opus-5-5-high",
    "claude-sonnet-5-5-medium",
    "gpt-oss-120b-medium",
];
const COPILOT_MODELS: [&str; 5] = [
    "auto",
    "mai-code-2-flash",
    "gpt-5.4",
    "claude-sonnet-4.5",
    "claude-haiku-4.5",
];
const OPENCODE_MODELS: [&str; 6] = [
    "opencode-go/deepseek-v4.1-flash",
    "opencode-go/deepseek-v4-pro",
    "opencode-go/kimi-k3.1-pro",
    "opencode-go/qwen4-max",
    "opencode-go/glm-5.3",
    "opencode-go/gpt-6-luna",
];

pub fn providers_for_single_role() -> &'static [ProviderId] {
    &SINGLE_ROLE_PROVIDERS
}

pub fn providers_for_worker() -> &'static [ProviderId] {
    &WORKER_PROVIDERS
}

pub fn default_models(provider: ProviderId) -> &'static [&'static str] {
    match provider {
        ProviderId::Claude => &CLAUDE_MODELS,
        ProviderId::CodexOpenai => &OPENAI_MODELS,
        ProviderId::CodexDeepseek => &DEEPSEEK_MODELS,
        ProviderId::AgyDirect | ProviderId::AgyHandover => &AGY_MODELS,
        ProviderId::OpenCode => &OPENCODE_MODELS,
        ProviderId::Copilot => &COPILOT_MODELS,
    }
}

pub fn agy_quota_group(model: &str) -> &'static str {
    if model.starts_with("claude-") || model.starts_with("gpt-") {
        "Claude and GPT models"
    } else {
        "Gemini Models"
    }
}

fn codex_provider_id(provider: Option<CodexProvider>) -> Option<ProviderId> {
    match provider.unwrap_or(CodexProvider::Deepseek) {
        CodexProvider::Deepseek => Some(ProviderId::CodexDeepseek),
        CodexProvider::Openai => Some(ProviderId::CodexOpenai),
        CodexProvider::Gateway => None,
    }
}

pub fn provider_of(lane: &Lane) -> Option<ProviderId> {
    match lane.harness {
        HarnessKind::Claude => Some(ProviderId::Claude),
        HarnessKind::Codex => codex_provider_id(lane.provider),
        HarnessKind::Agy if lane.mode == Mode::Direct => Some(ProviderId::AgyDirect),
        HarnessKind::Agy => Some(ProviderId::AgyHandover),
        HarnessKind::OpenCode => Some(ProviderId::OpenCode),
        HarnessKind::Copilot => Some(ProviderId::Copilot),
        HarnessKind::Pi
        | HarnessKind::Hermes
        | HarnessKind::Freehand
        | HarnessKind::Cline
        | HarnessKind::Goose
        | HarnessKind::Command
        | HarnessKind::Fake => None,
    }
}

fn harness_tuple(provider: ProviderId) -> (HarnessKind, Option<CodexProvider>, Mode) {
    match provider {
        ProviderId::Claude => (HarnessKind::Claude, None, Mode::Direct),
        ProviderId::CodexOpenai => (
            HarnessKind::Codex,
            Some(CodexProvider::Openai),
            Mode::Direct,
        ),
        ProviderId::CodexDeepseek => (
            HarnessKind::Codex,
            Some(CodexProvider::Deepseek),
            Mode::Direct,
        ),
        ProviderId::AgyDirect => (HarnessKind::Agy, None, Mode::Direct),
        ProviderId::AgyHandover => (HarnessKind::Agy, None, Mode::Handover),
        ProviderId::OpenCode => (HarnessKind::OpenCode, None, Mode::Direct),
        ProviderId::Copilot => (HarnessKind::Copilot, None, Mode::Direct),
    }
}

/// Builds a valid `Lane` from `spec`, optionally preserving `bin` on same-harness edits.
pub fn lane_from_spec(spec: &LaneSpec, existing_bin: Option<&str>) -> Lane {
    let (harness, provider, mode) = harness_tuple(spec.provider);
    let quota_group =
        (harness == HarnessKind::Agy).then(|| agy_quota_group(&spec.model).to_string());
    Lane {
        harness,
        bin: existing_bin
            .filter(|b| !b.is_empty())
            .unwrap_or(harness.name())
            .to_string(),
        provider,
        model: Some(spec.model.clone()),
        base_url: None,
        account: None,
        // As `config.toml` would load it, so a saved lane compares equal.
        effort: match spec.provider {
            ProviderId::Claude => Some(spec.effort.unwrap_or(Effort::Medium)),
            ProviderId::CodexOpenai | ProviderId::Copilot => spec.effort,
            _ => None,
        },
        ultracode: harness == HarnessKind::Claude && spec.ultracode,
        mode,
        quota_group,
        accept_vendor_terms_risk: harness == HarnessKind::Agy
            && mode == Mode::Direct
            && spec.accept_vendor_terms_risk,
        script: None,
        command: Vec::new(),
        probe: None,
        quota_signs: Vec::new(),
        auth_signs: Vec::new(),
        idle_timeout: None,
        price: None,
        budget: None,
    }
}

/// Whether `harness` may fill `slot`: the lead takes only harnesses whose
/// `HarnessKind::can_lead` is true, every other role takes any harness.
pub fn harness_fits_role(harness: HarnessChoice, slot: RoleSlot) -> bool {
    slot != RoleSlot::Lead || harness.kind().can_lead()
}

/// Returns the ordered lane chain for `slot`.
pub fn role_lanes(config: &Config, slot: RoleSlot) -> &[String] {
    match slot {
        RoleSlot::Planner => &config.roles.planner,
        RoleSlot::Reviewer => &config.roles.reviewer,
        RoleSlot::Worker => &config.roles.worker,
        RoleSlot::Lead => &config.roles.lead,
    }
}

fn role_lanes_mut(config: &mut Config, slot: RoleSlot) -> &mut Vec<String> {
    match slot {
        RoleSlot::Planner => &mut config.roles.planner,
        RoleSlot::Reviewer => &mut config.roles.reviewer,
        RoleSlot::Worker => &mut config.roles.worker,
        RoleSlot::Lead => &mut config.roles.lead,
    }
}

/// Updates lane `index` in `slot`, forking a new lane name if shared elsewhere.
pub fn set_chain_lane(config: &mut Config, slot: RoleSlot, index: usize, spec: LaneSpec) {
    let Some(current) = role_lanes(config, slot).get(index).cloned() else {
        return;
    };
    let target = if used_outside(config, slot, index, &current) {
        allocate_lane_name(config, spec.provider.base_lane_name())
    } else {
        current
    };
    let bin = preserved_bin(config.lanes.get(&target), spec.provider);
    let mut lane = lane_from_spec(&spec, bin);
    keep_gateway(config.lanes.get(&target), &mut lane);
    keep_account(config.lanes.get(&target), &mut lane);
    keep_price(config.lanes.get(&target), &mut lane);
    // The budget is the lane's, whatever model it runs.
    lane.budget = config.lanes.get(&target).and_then(|lane| lane.budget);
    config.lanes.insert(target.clone(), lane);
    role_lanes_mut(config, slot)[index] = target;
}

/// A picker edit keeps a Claude or OpenCode lane's gateway, and a codex lane's
/// gateway provider and URL; without this a save would send the lane back to a
/// subscription, or a gateway lane to DeepSeek or OpenAI.
fn keep_gateway(previous: Option<&Lane>, lane: &mut Lane) {
    let Some(previous) = previous else {
        return;
    };
    match (previous.harness, lane.harness) {
        (HarnessKind::Claude, HarnessKind::Claude)
        | (HarnessKind::OpenCode, HarnessKind::OpenCode) => {
            lane.base_url = previous.base_url.clone();
        }
        (HarnessKind::Codex, HarnessKind::Codex)
            if previous.provider == Some(CodexProvider::Gateway) =>
        {
            lane.provider = Some(CodexProvider::Gateway);
            lane.base_url = previous.base_url.clone();
        }
        _ => {}
    }
}

/// A picker edit keeps a lane's `account` only when the new lane can sign in
/// to one: the same harness, and for Codex the OpenAI provider. A gateway URL
/// (`keep_gateway`) cannot take an account either.
fn keep_account(previous: Option<&Lane>, lane: &mut Lane) {
    let Some(previous) = previous else {
        return;
    };
    let same_harness = previous.harness == lane.harness;
    let takes_account = match lane.harness {
        HarnessKind::Claude | HarnessKind::OpenCode => true,
        HarnessKind::Codex => lane.provider == Some(CodexProvider::Openai),
        HarnessKind::Agy
        | HarnessKind::Pi
        | HarnessKind::Hermes
        | HarnessKind::Freehand
        | HarnessKind::Cline
        | HarnessKind::Goose
        | HarnessKind::Copilot
        | HarnessKind::Command
        | HarnessKind::Fake => false,
    };
    lane.account = if same_harness && takes_account && lane.base_url.is_none() {
        previous.account.clone()
    } else {
        None
    };
}

/// A picker edit keeps a lane's `price` only while the model stays the same:
/// the rates describe that one model, not a neighbour in the picker.
fn keep_price(previous: Option<&Lane>, lane: &mut Lane) {
    let Some(previous) = previous else {
        return;
    };
    lane.price = if previous.harness == lane.harness && previous.model == lane.model {
        previous.price
    } else {
        None
    };
}

/// Appends a new lane built from `spec` to `slot` and returns its name.
pub fn add_chain_lane(config: &mut Config, slot: RoleSlot, spec: LaneSpec) -> String {
    let name = allocate_lane_name(config, spec.provider.base_lane_name());
    config
        .lanes
        .insert(name.clone(), lane_from_spec(&spec, None));
    role_lanes_mut(config, slot).push(name.clone());
    name
}

/// Removes lane `index` from `slot` unless doing so leaves zero active lanes.
pub fn remove_chain_lane(
    config: &mut Config,
    slot: RoleSlot,
    index: usize,
) -> Result<(), &'static str> {
    let lanes = role_lanes(config, slot);
    if index >= lanes.len() {
        return Err("lane index out of range");
    }
    let has_other_active = lanes
        .iter()
        .enumerate()
        .any(|(i, name)| i != index && !config.lanes[name].is_off());
    if !has_other_active {
        return Err("at least one active lane must remain");
    }
    role_lanes_mut(config, slot).remove(index);
    Ok(())
}

/// Moves lane `index` in `slot` by `delta` (-1 or +1) and returns the new index.
pub fn move_chain_lane(
    config: &mut Config,
    slot: RoleSlot,
    index: usize,
    delta: isize,
) -> Option<usize> {
    let lanes = role_lanes_mut(config, slot);
    let target = index.checked_add_signed(delta)?;
    if target >= lanes.len() || target == index {
        return None;
    }
    lanes.swap(index, target);
    Some(target)
}

/// Returns `true` if any lane already carries `accept_vendor_terms_risk = true`.
pub fn any_agy_risk_accepted(config: &Config) -> bool {
    config
        .lanes
        .values()
        .any(|lane| lane.harness == HarnessKind::Agy && lane.accept_vendor_terms_risk)
}

fn used_outside(config: &Config, slot: RoleSlot, index: usize, name: &str) -> bool {
    RoleSlot::ALL.into_iter().any(|s| {
        role_lanes(config, s)
            .iter()
            .enumerate()
            .any(|(i, n)| (s != slot || i != index) && n == name)
    })
}

fn preserved_bin(existing: Option<&Lane>, provider: ProviderId) -> Option<&str> {
    let lane = existing?;
    (provider_of(lane) == Some(provider)).then_some(lane.bin.as_str())
}

fn allocate_lane_name(config: &Config, base: &str) -> String {
    let used: BTreeSet<&str> = config.lanes.keys().map(String::as_str).collect();
    let trimmed: String = base.chars().take(28).collect();
    if !used.contains(trimmed.as_str()) {
        return trimmed;
    }
    (2..)
        .map(|n| format!("{trimmed}-{n}"))
        .find(|candidate| !used.contains(candidate.as_str()))
        .expect("infinite range yields an unused lane name")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EXAMPLE, Price, parse, to_toml};

    fn base_config() -> Config {
        parse(EXAMPLE, false).unwrap()
    }

    fn claude_spec(model: &str) -> LaneSpec {
        LaneSpec {
            provider: ProviderId::Claude,
            model: model.into(),
            effort: Some(Effort::Medium),
            ultracode: false,
            accept_vendor_terms_risk: false,
        }
    }

    #[test]
    fn the_slots_name_themselves_in_order_with_the_lead_last() {
        assert_eq!(
            RoleSlot::ALL.map(RoleSlot::label),
            ["planner", "reviewer", "worker", "lead"]
        );
    }

    #[test]
    fn the_lead_slot_reads_and_writes_the_lead_chain() {
        let mut config = base_config();
        assert_eq!(role_lanes(&config, RoleSlot::Lead), ["plan"]);

        let mut own = config.lanes["plan"].clone();
        own.model = Some("sonnet".into());
        config.lanes.insert("lead-only".into(), own);
        config.roles.lead = vec!["lead-only".into()];
        assert_eq!(role_lanes(&config, RoleSlot::Lead), ["lead-only"]);

        set_chain_lane(&mut config, RoleSlot::Lead, 0, claude_spec("haiku"));

        assert_eq!(config.roles.lead, ["lead-only"]);
        assert_eq!(config.lanes["lead-only"].model.as_deref(), Some("haiku"));
    }

    #[test]
    fn editing_the_lead_forks_the_lane_it_shares_with_the_planner() {
        let mut config = base_config();
        assert_eq!(config.roles.lead, config.roles.planner);

        set_chain_lane(&mut config, RoleSlot::Lead, 0, claude_spec("haiku"));

        assert_eq!(config.roles.planner, ["plan"]);
        assert_eq!(config.lanes["plan"].model.as_deref(), Some("opus"));
        assert_ne!(config.roles.lead, ["plan"]);
        assert_eq!(
            config.lanes[&config.roles.lead[0]].model.as_deref(),
            Some("haiku")
        );
    }

    #[test]
    fn editing_the_planner_forks_the_lane_it_shares_with_the_lead() {
        let mut config = base_config();

        set_chain_lane(&mut config, RoleSlot::Planner, 0, claude_spec("haiku"));

        assert_eq!(config.roles.lead, ["plan"]);
        assert_eq!(config.lanes["plan"].model.as_deref(), Some("opus"));
        assert_ne!(config.roles.planner, ["plan"]);
        assert_eq!(
            config.lanes[&config.roles.planner[0]].model.as_deref(),
            Some("haiku")
        );
    }

    #[test]
    fn claude_codex_and_opencode_fit_the_lead_role_but_agy_does_not() {
        for harness in [
            HarnessChoice::Claude,
            HarnessChoice::Codex,
            HarnessChoice::OpenCode,
        ] {
            assert!(harness_fits_role(harness, RoleSlot::Lead), "{harness:?}");
        }
        for harness in [
            HarnessChoice::Agy,
            HarnessChoice::Claude,
            HarnessChoice::Codex,
            HarnessChoice::OpenCode,
        ] {
            assert!(harness_fits_role(harness, RoleSlot::Worker), "{harness:?}");
            assert!(
                harness_fits_role(harness, RoleSlot::Reviewer),
                "{harness:?}"
            );
        }
        assert!(!harness_fits_role(HarnessChoice::Agy, RoleSlot::Lead));
    }

    #[test]
    fn changing_a_gateway_lanes_model_keeps_its_base_url() {
        let mut config = base_config();
        // The lead shares the planner chain by default; give it another one so
        // this planner edit lands on `plan` itself.
        config.roles.lead = vec!["review".into()];
        config.lanes.get_mut("plan").unwrap().base_url = Some("http://127.0.0.1:3425".into());

        set_chain_lane(
            &mut config,
            RoleSlot::Planner,
            0,
            LaneSpec {
                provider: ProviderId::Claude,
                model: "haiku".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );

        let lane = &config.lanes["plan"];
        assert_eq!(lane.model.as_deref(), Some("haiku"));
        assert_eq!(lane.base_url.as_deref(), Some("http://127.0.0.1:3425"));
    }

    #[test]
    fn changing_a_gateway_codex_lanes_model_keeps_its_provider_and_base_url() {
        let mut config = base_config();
        let gateway = "http://127.0.0.1:3425/v1";
        let lane = config.lanes.get_mut("deepseek").unwrap();
        lane.provider = Some(CodexProvider::Gateway);
        lane.base_url = Some(gateway.into());
        assert_eq!(provider_of(&config.lanes["deepseek"]), None);

        set_chain_lane(
            &mut config,
            RoleSlot::Worker,
            1,
            LaneSpec {
                provider: ProviderId::CodexDeepseek,
                model: "deepseek-chat".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );

        let lane = &config.lanes["deepseek"];
        assert_eq!(lane.provider, Some(CodexProvider::Gateway));
        assert_eq!(lane.base_url.as_deref(), Some(gateway));
        assert_eq!(lane.model.as_deref(), Some("deepseek-chat"));
    }

    #[test]
    fn changing_a_gateway_opencode_lanes_model_keeps_its_base_url() {
        let mut config = base_config();
        let gateway = "http://127.0.0.1:3425/v1";
        config.lanes.insert(
            "oc".into(),
            Lane {
                harness: HarnessKind::OpenCode,
                bin: "opencode".into(),
                provider: None,
                model: Some("group/coder-anywhere".into()),
                base_url: Some(gateway.into()),
                account: None,
                effort: None,
                ultracode: false,
                mode: Mode::Direct,
                quota_group: None,
                accept_vendor_terms_risk: false,
                script: None,
                command: Vec::new(),
                probe: None,
                quota_signs: Vec::new(),
                auth_signs: Vec::new(),
                idle_timeout: None,
                price: None,
                budget: None,
            },
        );
        config.roles.worker.push("oc".into());

        set_chain_lane(
            &mut config,
            RoleSlot::Worker,
            2,
            LaneSpec {
                provider: ProviderId::OpenCode,
                model: "group/coder-next".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );

        let lane = &config.lanes["oc"];
        assert_eq!(lane.model.as_deref(), Some("group/coder-next"));
        assert_eq!(lane.base_url.as_deref(), Some(gateway));
    }

    #[test]
    fn a_model_change_keeps_an_account_when_the_new_lane_can_sign_in() {
        let mut claude = base_config();
        claude.lanes.get_mut("plan").unwrap().account = Some("work".into());
        set_chain_lane(
            &mut claude,
            RoleSlot::Planner,
            0,
            LaneSpec {
                provider: ProviderId::Claude,
                model: "haiku".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );
        assert_eq!(claude.lanes["plan"].account.as_deref(), Some("work"));

        let mut codex = base_config();
        let lane = codex.lanes.get_mut("deepseek").unwrap();
        lane.provider = Some(CodexProvider::Openai);
        lane.model = Some("gpt-5.4".into());
        lane.account = Some("home".into());
        set_chain_lane(
            &mut codex,
            RoleSlot::Worker,
            1,
            LaneSpec {
                provider: ProviderId::CodexOpenai,
                model: "o3".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );
        assert_eq!(codex.lanes["deepseek"].account.as_deref(), Some("home"));
    }

    #[test]
    fn a_model_change_drops_an_account_when_the_new_lane_cannot_sign_in() {
        let mut config = base_config();
        config.lanes.get_mut("plan").unwrap().account = Some("work".into());
        set_chain_lane(
            &mut config,
            RoleSlot::Planner,
            0,
            LaneSpec {
                provider: ProviderId::CodexOpenai,
                model: "gpt-5.4".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );
        assert_eq!(config.lanes[&config.roles.planner[0]].account, None);

        let mut codex = base_config();
        let lane = codex.lanes.get_mut("deepseek").unwrap();
        lane.provider = Some(CodexProvider::Openai);
        lane.model = Some("gpt-5.4".into());
        lane.account = Some("home".into());
        set_chain_lane(
            &mut codex,
            RoleSlot::Worker,
            1,
            LaneSpec {
                provider: ProviderId::CodexDeepseek,
                model: "deepseek-chat".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );
        assert_eq!(codex.lanes["deepseek"].account, None);
    }

    #[test]
    fn a_model_change_keeps_a_price_only_when_the_model_stays_the_same() {
        let price = Price {
            input: Some(0.27),
            output: Some(1.10),
            cache_read: None,
            cache_write: None,
        };
        let spec = |model: &str| LaneSpec {
            provider: ProviderId::CodexDeepseek,
            model: model.into(),
            effort: Some(Effort::Medium),
            ultracode: false,
            accept_vendor_terms_risk: false,
        };

        let mut same = base_config();
        same.lanes.get_mut("deepseek").unwrap().price = Some(price);
        set_chain_lane(&mut same, RoleSlot::Worker, 1, spec("deepseek-flash"));
        assert_eq!(same.lanes["deepseek"].price, Some(price));

        let mut changed = base_config();
        changed.lanes.get_mut("deepseek").unwrap().price = Some(price);
        set_chain_lane(&mut changed, RoleSlot::Worker, 1, spec("deepseek-chat"));
        assert_eq!(changed.lanes["deepseek"].price, None);
    }

    #[test]
    fn a_model_change_keeps_the_lanes_budget() {
        let mut config = base_config();
        let budget = crate::config::Budget {
            usd: Some(5.0),
            tokens: None,
            per: crate::config::Period::Day,
        };
        config.lanes.get_mut("deepseek").unwrap().budget = Some(budget);

        set_chain_lane(
            &mut config,
            RoleSlot::Worker,
            1,
            LaneSpec {
                provider: ProviderId::CodexDeepseek,
                model: "deepseek-chat".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );

        assert_eq!(config.lanes["deepseek"].budget, Some(budget));
    }

    #[test]
    fn quota_group_follows_model_family() {
        assert_eq!(agy_quota_group("gemini-4-carbon-high"), "Gemini Models");
        assert_eq!(
            agy_quota_group("claude-sonnet-5-5-medium"),
            "Claude and GPT models"
        );
        assert_eq!(
            agy_quota_group("gpt-oss-120b-medium"),
            "Claude and GPT models"
        );
    }

    #[test]
    fn role_editors_keep_roles_isolated_and_round_trip_through_toml() {
        let mut config = base_config();
        config.roles.reviewer = vec!["plan".into()];

        set_chain_lane(
            &mut config,
            RoleSlot::Reviewer,
            0,
            LaneSpec {
                provider: ProviderId::CodexOpenai,
                model: "gpt-5.4".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );

        assert_eq!(config.roles.planner, ["plan"]);
        assert_ne!(config.roles.reviewer, ["plan"]);
        assert_eq!(
            config.lanes[&config.roles.reviewer[0]].provider,
            Some(CodexProvider::Openai)
        );
        let reparsed = parse(&to_toml(&config), false).unwrap();
        assert_eq!(reparsed, config);
    }

    #[test]
    fn role_chains_support_add_edit_move_and_guard_last_active_remove() {
        let mut config = base_config();
        let spec = |provider, model: &str, effort, accept| LaneSpec {
            provider,
            model: model.into(),
            effort: Some(effort),
            ultracode: false,
            accept_vendor_terms_risk: accept,
        };

        let backup_plan = add_chain_lane(
            &mut config,
            RoleSlot::Planner,
            spec(ProviderId::CodexOpenai, "gpt-5.4", Effort::Medium, false),
        );
        assert_eq!(config.roles.planner, ["plan", backup_plan.as_str()]);
        assert_eq!(
            move_chain_lane(&mut config, RoleSlot::Planner, 1, -1),
            Some(0)
        );
        assert_eq!(config.roles.planner, [backup_plan.as_str(), "plan"]);
        assert!(remove_chain_lane(&mut config, RoleSlot::Planner, 0).is_ok());
        assert!(remove_chain_lane(&mut config, RoleSlot::Planner, 0).is_err());

        let added = add_chain_lane(
            &mut config,
            RoleSlot::Worker,
            spec(ProviderId::Claude, "sonnet", Effort::High, false),
        );
        assert_eq!(config.roles.worker, ["gemini", "deepseek", added.as_str()]);

        assert_eq!(
            move_chain_lane(&mut config, RoleSlot::Worker, 2, -1),
            Some(1)
        );
        assert_eq!(config.roles.worker, ["gemini", added.as_str(), "deepseek"]);
        assert_eq!(move_chain_lane(&mut config, RoleSlot::Worker, 0, -1), None);

        set_chain_lane(
            &mut config,
            RoleSlot::Worker,
            0,
            spec(
                ProviderId::AgyDirect,
                "claude-sonnet-5-5-medium",
                Effort::Medium,
                true,
            ),
        );
        assert_eq!(
            config.lanes[&config.roles.worker[0]].quota_group.as_deref(),
            Some("Claude and GPT models")
        );

        assert!(remove_chain_lane(&mut config, RoleSlot::Worker, 99).is_err());
        assert!(remove_chain_lane(&mut config, RoleSlot::Worker, 2).is_ok());
        assert!(remove_chain_lane(&mut config, RoleSlot::Worker, 1).is_ok());
        assert!(remove_chain_lane(&mut config, RoleSlot::Worker, 0).is_err());
        assert!(parse(&to_toml(&config), false).is_ok());
    }

    #[test]
    fn shared_worker_forks_and_bin_is_preserved_only_when_provider_matches() {
        let mut config = base_config();
        config.lanes.get_mut("plan").unwrap().bin = "/opt/claude".into();
        config.roles.worker.push("plan".into());
        config.roles.worker.push("review".into());

        // Shared with planner -> forks instead of overwriting `plan`.
        set_chain_lane(
            &mut config,
            RoleSlot::Worker,
            2,
            LaneSpec {
                provider: ProviderId::CodexDeepseek,
                model: "deepseek-chat".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );
        assert_ne!(config.roles.worker[2], "plan");
        assert_eq!(config.lanes["plan"].bin, "/opt/claude");
        // Collides with existing `deepseek` -> allocates `deepseek-2`.
        assert_eq!(config.roles.worker[2], "deepseek-2");

        // Shared with reviewer -> forks too.
        set_chain_lane(
            &mut config,
            RoleSlot::Worker,
            3,
            LaneSpec {
                provider: ProviderId::Claude,
                model: "haiku".into(),
                effort: Some(Effort::Low),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );
        assert_ne!(config.roles.worker[3], "review");

        // Same provider on non-shared planner preserves custom bin; switching resets it.
        config.roles.worker.retain(|w| w != "plan");
        config.roles.lead = vec!["review".into()];
        set_chain_lane(
            &mut config,
            RoleSlot::Planner,
            0,
            LaneSpec {
                provider: ProviderId::Claude,
                model: "sonnet".into(),
                effort: Some(Effort::Xhigh),
                ultracode: true,
                accept_vendor_terms_risk: false,
            },
        );
        assert_eq!(config.lanes[&config.roles.planner[0]].bin, "/opt/claude");
        assert!(config.lanes[&config.roles.planner[0]].ultracode);
        set_chain_lane(
            &mut config,
            RoleSlot::Planner,
            0,
            LaneSpec {
                provider: ProviderId::CodexOpenai,
                model: "gpt-5.4".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: false,
            },
        );
        assert_eq!(config.lanes[&config.roles.planner[0]].bin, "codex");

        let last = config.roles.worker.len() - 1;
        assert_eq!(
            move_chain_lane(&mut config, RoleSlot::Worker, last, 1),
            None
        );
        assert_eq!(move_chain_lane(&mut config, RoleSlot::Worker, 0, 0), None);
    }

    #[test]
    fn a_command_lane_has_no_provider() {
        let config = parse(
            "[roles]\nplanner = [\"local\"]\nreviewer = [\"local\"]\nworker = [\"local\"]\n\n\
             [lanes.local]\nharness = \"command\"\ncommand = [\"llm\"]\n",
            false,
        )
        .unwrap();

        assert_eq!(provider_of(&config.lanes["local"]), None);
    }

    #[test]
    fn catalog_lists_labels_models_and_detects_provider_and_risk() {
        assert_eq!(RoleSlot::Planner.label(), "planner");
        assert_eq!(RoleSlot::Reviewer.label(), "reviewer");
        assert_eq!(RoleSlot::Worker.label(), "worker");
        assert!(!providers_for_single_role().contains(&ProviderId::AgyHandover));
        assert!(providers_for_worker().contains(&ProviderId::AgyHandover));
        for &provider in providers_for_worker() {
            assert!(!provider.label().is_empty());
            assert!(!default_models(provider).is_empty());
            let lane = lane_from_spec(
                &LaneSpec {
                    provider,
                    model: default_models(provider)[0].into(),
                    effort: Some(Effort::Medium),
                    ultracode: false,
                    accept_vendor_terms_risk: provider == ProviderId::AgyDirect,
                },
                None,
            );
            assert_eq!(provider_of(&lane), Some(provider));
        }

        let mut config = base_config();
        assert!(!any_agy_risk_accepted(&config));
        set_chain_lane(
            &mut config,
            RoleSlot::Planner,
            0,
            LaneSpec {
                provider: ProviderId::AgyDirect,
                model: "gemini-4-carbon-high".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: true,
            },
        );
        assert!(any_agy_risk_accepted(&config));
        assert_eq!(
            config.lanes[&config.roles.planner[0]].harness,
            HarnessKind::Agy
        );

        // Out-of-bounds index at `len` must error, and non-direct lanes ignore risk flag.
        let oob = config.roles.worker.len();
        assert_eq!(
            remove_chain_lane(&mut config, RoleSlot::Worker, oob),
            Err("lane index out of range")
        );
        let handover_with_risk = lane_from_spec(
            &LaneSpec {
                provider: ProviderId::AgyHandover,
                model: "gemini-4-carbon-high".into(),
                effort: Some(Effort::Medium),
                ultracode: false,
                accept_vendor_terms_risk: true,
            },
            None,
        );
        assert!(!handover_with_risk.accept_vendor_terms_risk);
    }

    #[test]
    fn harness_choices_have_stable_labels_tokens_and_aliases() {
        assert_eq!(
            ALL_HARNESSES,
            [
                HarnessChoice::Claude,
                HarnessChoice::Codex,
                HarnessChoice::Agy,
                HarnessChoice::OpenCode,
                HarnessChoice::Copilot
            ]
        );
        assert_eq!(HarnessChoice::Claude.label(), "Claude Code");
        assert_eq!(HarnessChoice::Codex.label(), "Codex");
        assert_eq!(HarnessChoice::Agy.label(), "Antigravity");
        assert_eq!(HarnessChoice::OpenCode.label(), "OpenCode");
        assert_eq!(HarnessChoice::Copilot.label(), "GitHub Copilot");
        assert_eq!(
            ALL_HARNESSES.map(HarnessChoice::token),
            ["claude", "codex", "antigravity", "opencode", "copilot"]
        );
        for choice in ALL_HARNESSES {
            assert_eq!(HarnessChoice::from_token(choice.token()), Some(choice));
            let lane = Lane {
                harness: choice.kind(),
                bin: choice.kind().name().into(),
                provider: None,
                model: Some("m".into()),
                base_url: None,
                account: None,
                effort: None,
                ultracode: false,
                mode: Mode::Direct,
                quota_group: None,
                accept_vendor_terms_risk: false,
                script: None,
                command: Vec::new(),
                probe: None,
                quota_signs: Vec::new(),
                auth_signs: Vec::new(),
                idle_timeout: None,
                price: None,
                budget: None,
            };
            assert_eq!(harness_choice_of(&lane), Some(choice));
        }
        assert_eq!(HarnessChoice::from_token("agy"), Some(HarnessChoice::Agy));
        assert_eq!(HarnessChoice::from_token("pi"), None);
    }

    #[test]
    fn a_hermes_lane_is_no_picker_choice_has_no_provider_and_keeps_no_account() {
        let mut config = base_config();
        let mut lane = config.lanes["plan"].clone();
        lane.harness = HarnessKind::Hermes;
        lane.account = None;
        config.lanes.insert("h".into(), lane.clone());

        assert_eq!(harness_choice_of(&lane), None);
        assert_eq!(provider_of(&lane), None);
        assert_eq!(HarnessChoice::from_token("hermes"), None);
        assert_eq!(
            available_harnesses(&config, &[HarnessKind::Hermes]),
            available_harnesses(&config, &[])
        );

        let previous = Lane {
            account: Some("work".into()),
            ..lane.clone()
        };
        keep_account(Some(&previous), &mut lane);
        assert_eq!(lane.account, None);
    }

    #[test]
    fn available_harnesses_merges_installed_and_configured_in_order() {
        let config = base_config();
        assert_eq!(
            available_harnesses(&config, &[]),
            [
                HarnessChoice::Claude,
                HarnessChoice::Codex,
                HarnessChoice::Agy
            ]
        );
        assert_eq!(
            available_harnesses(&config, &[HarnessKind::OpenCode]),
            [
                HarnessChoice::Claude,
                HarnessChoice::Codex,
                HarnessChoice::Agy,
                HarnessChoice::OpenCode
            ]
        );
        assert_eq!(
            available_harnesses(&config, &[HarnessKind::Copilot]),
            [
                HarnessChoice::Claude,
                HarnessChoice::Codex,
                HarnessChoice::Agy,
                HarnessChoice::Copilot
            ]
        );
        let fake = parse(
            "[roles]\nplanner = [\"f\"]\nreviewer = [\"f\"]\nworker = [\"f\"]\n\n\
             [lanes.f]\nharness = \"fake\"\nscript = \"s.json\"\n",
            true,
        )
        .unwrap();
        assert!(available_harnesses(&fake, &[]).is_empty());
        assert_eq!(harness_choice_of(&fake.lanes["f"]), None);
    }

    #[test]
    fn codex_sub_providers_and_claude_efforts_parse_expected_tokens() {
        assert_eq!(
            CODEX_PROVIDERS.map(|(token, label, _)| (token, label)),
            [("openai", "OpenAI"), ("deepseek", "DeepSeek")]
        );
        assert_eq!(
            codex_provider_by_token("openai"),
            Some(ProviderId::CodexOpenai)
        );
        assert_eq!(
            codex_provider_by_token("deepseek"),
            Some(ProviderId::CodexDeepseek)
        );
        assert_eq!(codex_provider_by_token("gateway"), None);
        assert_eq!(
            codex_provider_token(ProviderId::CodexOpenai),
            Some("openai")
        );
        assert_eq!(
            codex_provider_token(ProviderId::CodexDeepseek),
            Some("deepseek")
        );
        assert_eq!(codex_provider_token(ProviderId::Claude), None);

        for effort in ALL_EFFORTS {
            assert_eq!(parse_effort(effort.as_str()), Some(effort));
        }
        assert_eq!(parse_effort("extra"), Some(Effort::Xhigh));
        assert_eq!(parse_effort("none"), None);
    }

    #[test]
    fn effort_choices_offer_only_what_each_provider_takes() {
        assert_eq!(
            effort_choices(ProviderId::Claude, None),
            [
                Some(Effort::Low),
                Some(Effort::Medium),
                Some(Effort::High),
                Some(Effort::Xhigh),
                Some(Effort::Max)
            ]
        );

        let known = ModelEffort {
            levels: vec![Effort::Low, Effort::Xhigh],
            default: Some(Effort::Low),
        };
        assert_eq!(
            effort_choices(ProviderId::CodexOpenai, Some(&known)),
            [None, Some(Effort::Low), Some(Effort::Xhigh)]
        );
        assert_eq!(
            effort_choices(ProviderId::CodexOpenai, None),
            [
                None,
                Some(Effort::Low),
                Some(Effort::Medium),
                Some(Effort::High)
            ]
        );
        assert_eq!(
            effort_choices(ProviderId::Copilot, None),
            [
                None,
                Some(Effort::Low),
                Some(Effort::Medium),
                Some(Effort::High),
                Some(Effort::Xhigh),
                Some(Effort::Max)
            ]
        );
        for provider in [
            ProviderId::CodexDeepseek,
            ProviderId::AgyDirect,
            ProviderId::AgyHandover,
            ProviderId::OpenCode,
        ] {
            assert!(effort_choices(provider, None).is_empty(), "{provider:?}");
        }
    }

    #[test]
    fn a_spec_keeps_its_effort_only_where_config_would_load_one() {
        let lane = |provider, effort| {
            let spec = LaneSpec {
                provider,
                model: "m".to_string(),
                effort,
                ultracode: false,
                accept_vendor_terms_risk: false,
            };
            lane_from_spec(&spec, None).effort
        };

        assert_eq!(lane(ProviderId::Claude, None), Some(Effort::Medium));
        assert_eq!(
            lane(ProviderId::Claude, Some(Effort::Max)),
            Some(Effort::Max)
        );
        assert_eq!(lane(ProviderId::CodexOpenai, None), None);
        assert_eq!(
            lane(ProviderId::CodexOpenai, Some(Effort::High)),
            Some(Effort::High)
        );
        for provider in [
            ProviderId::CodexDeepseek,
            ProviderId::AgyDirect,
            ProviderId::AgyHandover,
            ProviderId::OpenCode,
        ] {
            assert_eq!(lane(provider, Some(Effort::High)), None, "{provider:?}");
        }
    }

    #[test]
    fn opencode_groups_and_models_split_on_first_slash() {
        let models = vec![
            (
                "opencode-go/deepseek-v4-pro".to_string(),
                "opencode-go/deepseek-v4-pro".to_string(),
            ),
            ("zeta/alpha".to_string(), "zeta/Alpha Custom".to_string()),
            ("solo".to_string(), "Solo".to_string()),
            (
                "opencode-go/kimi-k3.1-pro".to_string(),
                "opencode-go/kimi-k3.1-pro".to_string(),
            ),
        ];
        assert_eq!(opencode_groups(&models), ["opencode-go", "zeta", "other"]);
        assert_eq!(
            opencode_models_in_group(&models, "opencode-go"),
            [
                (
                    "opencode-go/deepseek-v4-pro".to_string(),
                    "deepseek-v4-pro".to_string()
                ),
                (
                    "opencode-go/kimi-k3.1-pro".to_string(),
                    "kimi-k3.1-pro".to_string()
                ),
            ]
        );
        assert_eq!(
            opencode_models_in_group(&models, "zeta"),
            [("zeta/alpha".to_string(), "zeta/Alpha Custom".to_string())]
        );
        assert_eq!(
            opencode_models_in_group(&models, "other"),
            [("solo".to_string(), "Solo".to_string())]
        );
    }
}
