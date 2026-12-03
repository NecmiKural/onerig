//! Pure `/model` modal picker state machine for selecting roles, providers,
//! models, effort, and the ordered worker fail-over chain.

use onerig_core::adapter::{agy, opencode};
use onerig_core::catalog::{
    LaneSpec, ProviderId, RoleSlot, add_chain_lane, any_agy_risk_accepted, default_models,
    move_chain_lane, provider_of, providers_for_single_role, providers_for_worker,
    remove_chain_lane, role_lanes, set_chain_lane,
};
use onerig_core::config::{Config, Effort, HarnessKind, Lane};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerLine {
    pub text: String,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerView {
    pub title: String,
    pub lines: Vec<PickerLine>,
    pub footer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditTarget {
    Edit(RoleSlot, usize),
    Add(RoleSlot),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Roles {
        selected: usize,
    },
    RoleChain {
        slot: RoleSlot,
        selected: usize,
        notice: Option<String>,
    },
    ChooseProvider {
        target: EditTarget,
        selected: usize,
    },
    ChooseModel {
        target: EditTarget,
        provider: ProviderId,
        effort: Effort,
        ultracode: bool,
        selected: usize,
        custom: Option<String>,
    },
    ConfirmRisk {
        target: EditTarget,
        model: String,
        effort: Effort,
    },
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // `Apply` carries one configuration per picker choice.
pub enum PickerAction {
    None,
    Close,
    Apply(Config, String),
}

#[derive(Debug, Clone)]
pub struct ModelPicker {
    config: Config,
    agy_models: Vec<(String, String)>,
    opencode_models: Vec<(String, String)>,
    step: Step,
}

impl ModelPicker {
    pub fn new(config: Config, agy_models: Vec<(String, String)>) -> ModelPicker {
        ModelPicker {
            config,
            agy_models,
            opencode_models: Vec::new(),
            step: Step::Roles { selected: 0 },
        }
    }

    pub fn set_harness_models(&mut self, kind: HarnessKind, models: Vec<(String, String)>) {
        match kind {
            HarnessKind::Agy => self.agy_models = models,
            HarnessKind::OpenCode => self.opencode_models = models,
            _ => {}
        }
    }

    pub fn sync_config(&mut self, config: Config) {
        self.config = config;
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction {
        match self.step.clone() {
            Step::Roles { selected } => self.on_roles(key, selected),
            Step::RoleChain { slot, selected, .. } => self.on_role_chain(key, slot, selected),
            Step::ChooseProvider { target, selected } => {
                self.on_choose_provider(key, target, selected)
            }
            Step::ChooseModel {
                target,
                provider,
                effort,
                ultracode,
                selected,
                custom,
            } => self.on_choose_model(key, target, provider, effort, ultracode, selected, custom),
            Step::ConfirmRisk {
                target,
                model,
                effort,
            } => self.on_confirm_risk(key, target, &model, effort),
        }
    }

    fn on_roles(&mut self, key: KeyEvent, selected: usize) -> PickerAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => PickerAction::Close,
            KeyCode::Up => {
                self.step = Step::Roles {
                    selected: selected.saturating_sub(1),
                };
                PickerAction::None
            }
            KeyCode::Down => {
                self.step = Step::Roles {
                    selected: (selected + 1).min(2),
                };
                PickerAction::None
            }
            KeyCode::Enter => {
                let slot = slot_for_row(selected);
                self.step = Step::RoleChain {
                    slot,
                    selected: 0,
                    notice: None,
                };
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn on_role_chain(&mut self, key: KeyEvent, slot: RoleSlot, selected: usize) -> PickerAction {
        if let Some(action) = self.on_chain_nav_or_reorder(key, slot, selected) {
            return action;
        }
        let len = role_lanes(&self.config, slot).len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.step = Step::Roles {
                    selected: row_for_slot(slot),
                };
                PickerAction::None
            }
            KeyCode::Enter if len > 0 => {
                let target = EditTarget::Edit(slot, selected);
                if self
                    .current_lane(target)
                    .is_some_and(|lane| lane.harness == HarnessKind::Command)
                {
                    // A command lane is set in the file; the picker has no
                    // provider that could describe it, so it stays as it is.
                    self.step = Step::RoleChain {
                        slot,
                        selected,
                        notice: Some("command lane: edit it in the configuration file".into()),
                    };
                } else {
                    self.open_provider(target);
                }
                PickerAction::None
            }
            KeyCode::Char('a') => {
                self.open_provider(EditTarget::Add(slot));
                PickerAction::None
            }
            KeyCode::Char('x') | KeyCode::Delete => self.delete_chain_lane(slot, selected),
            _ => PickerAction::None,
        }
    }

    fn on_chain_nav_or_reorder(
        &mut self,
        key: KeyEvent,
        slot: RoleSlot,
        selected: usize,
    ) -> Option<PickerAction> {
        let len = role_lanes(&self.config, slot).len();
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Up if shift => Some(self.move_chain(slot, selected, -1)),
            KeyCode::Char('[') => Some(self.move_chain(slot, selected, -1)),
            KeyCode::Down if shift => Some(self.move_chain(slot, selected, 1)),
            KeyCode::Char(']') => Some(self.move_chain(slot, selected, 1)),
            KeyCode::Up => {
                self.step = Step::RoleChain {
                    slot,
                    selected: selected.saturating_sub(1),
                    notice: None,
                };
                Some(PickerAction::None)
            }
            KeyCode::Down => {
                self.step = Step::RoleChain {
                    slot,
                    selected: (selected + 1).min(len.saturating_sub(1)),
                    notice: None,
                };
                Some(PickerAction::None)
            }
            _ => None,
        }
    }

    fn move_chain(&mut self, slot: RoleSlot, selected: usize, delta: isize) -> PickerAction {
        let mut next = self.config.clone();
        if let Some(new_idx) = move_chain_lane(&mut next, slot, selected, delta) {
            self.config = next.clone();
            self.step = Step::RoleChain {
                slot,
                selected: new_idx,
                notice: None,
            };
            return PickerAction::Apply(
                next,
                format!(
                    "{} order: {}",
                    slot.label(),
                    role_lanes(&self.config, slot).join(" → ")
                ),
            );
        }
        PickerAction::None
    }

    fn delete_chain_lane(&mut self, slot: RoleSlot, selected: usize) -> PickerAction {
        let mut next = self.config.clone();
        match remove_chain_lane(&mut next, slot, selected) {
            Ok(()) => {
                let new_sel = selected.min(role_lanes(&next, slot).len().saturating_sub(1));
                self.config = next.clone();
                self.step = Step::RoleChain {
                    slot,
                    selected: new_sel,
                    notice: None,
                };
                PickerAction::Apply(
                    next,
                    format!(
                        "{} order: {}",
                        slot.label(),
                        role_lanes(&self.config, slot).join(" → ")
                    ),
                )
            }
            Err(msg) => {
                self.step = Step::RoleChain {
                    slot,
                    selected,
                    notice: Some(msg.to_string()),
                };
                PickerAction::None
            }
        }
    }

    fn open_provider(&mut self, target: EditTarget) {
        let list = providers_for(target);
        let current = self.current_lane(target).and_then(provider_of);
        let selected = current
            .and_then(|p| list.iter().position(|&item| item == p))
            .unwrap_or(0);
        self.step = Step::ChooseProvider { target, selected };
    }

    fn on_choose_provider(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        selected: usize,
    ) -> PickerAction {
        let list = providers_for(target);
        match key.code {
            KeyCode::Esc => {
                self.back_from_provider(target);
                PickerAction::None
            }
            KeyCode::Up => {
                self.step = Step::ChooseProvider {
                    target,
                    selected: selected.saturating_sub(1),
                };
                PickerAction::None
            }
            KeyCode::Down => {
                self.step = Step::ChooseProvider {
                    target,
                    selected: (selected + 1).min(list.len().saturating_sub(1)),
                };
                PickerAction::None
            }
            KeyCode::Enter => {
                let provider = list[selected];
                let current_lane = self.current_lane(target);
                let (effort, ultracode) = initial_effort(current_lane);
                let models = self.models_for(provider);
                let model_sel = current_lane
                    .and_then(|l| l.model.as_deref())
                    .and_then(|m| models.iter().position(|(id, _)| id == m))
                    .unwrap_or(0);
                // A gateway OpenCode lane's model is the gateway's name for it,
                // so the list of OpenCode model ids cannot offer it.
                let custom = current_lane
                    .filter(|l| l.harness == HarnessKind::OpenCode && l.base_url.is_some())
                    .map(|_| String::new());
                self.step = Step::ChooseModel {
                    target,
                    provider,
                    effort,
                    ultracode,
                    selected: model_sel,
                    custom,
                };
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_choose_model(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        provider: ProviderId,
        effort: Effort,
        ultracode: bool,
        selected: usize,
        custom: Option<String>,
    ) -> PickerAction {
        if let Some(buf) = custom {
            return self.on_custom_model(key, target, provider, effort, ultracode, selected, buf);
        }
        if key.code == KeyCode::Enter {
            return self.confirm_model_row(target, provider, effort, ultracode, selected);
        }
        if key.code == KeyCode::Esc {
            self.open_provider(target);
            return PickerAction::None;
        }
        let max_idx = self.models_for(provider).len();
        let (next_provider, next_effort_val, next_ultra, next_sel) = step_model_options(
            key.code, target, provider, effort, ultracode, selected, max_idx,
        );
        self.step = Step::ChooseModel {
            target,
            provider: next_provider,
            effort: next_effort_val,
            ultracode: next_ultra,
            selected: next_sel,
            custom: None,
        };
        PickerAction::None
    }

    fn confirm_model_row(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        effort: Effort,
        ultracode: bool,
        selected: usize,
    ) -> PickerAction {
        let models = self.models_for(provider);
        if selected >= models.len() {
            self.step = Step::ChooseModel {
                target,
                provider,
                effort,
                ultracode,
                selected,
                custom: Some(String::new()),
            };
            return PickerAction::None;
        }
        self.commit_selection(
            target,
            provider,
            models[selected].0.clone(),
            effort,
            ultracode,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn on_custom_model(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        provider: ProviderId,
        effort: Effort,
        ultracode: bool,
        selected: usize,
        mut buf: String,
    ) -> PickerAction {
        match key.code {
            KeyCode::Esc => {
                self.step = Step::ChooseModel {
                    target,
                    provider,
                    effort,
                    ultracode,
                    selected,
                    custom: None,
                };
                PickerAction::None
            }
            KeyCode::Enter => {
                let model = buf.trim().to_string();
                if model.is_empty() {
                    return PickerAction::None;
                }
                self.commit_selection(target, provider, model, effort, ultracode)
            }
            KeyCode::Backspace => {
                buf.pop();
                self.step = Step::ChooseModel {
                    target,
                    provider,
                    effort,
                    ultracode,
                    selected,
                    custom: Some(buf),
                };
                PickerAction::None
            }
            KeyCode::Char(c) if !c.is_control() => {
                buf.push(c);
                self.step = Step::ChooseModel {
                    target,
                    provider,
                    effort,
                    ultracode,
                    selected,
                    custom: Some(buf),
                };
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn on_confirm_risk(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        model: &str,
        effort: Effort,
    ) -> PickerAction {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => self.apply_spec(
                target,
                ProviderId::AgyDirect,
                model.to_string(),
                effort,
                false,
                true,
            ),
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.step = Step::ChooseModel {
                    target,
                    provider: ProviderId::AgyDirect,
                    effort,
                    ultracode: false,
                    selected: 0,
                    custom: None,
                };
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn commit_selection(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        model: String,
        effort: Effort,
        ultracode: bool,
    ) -> PickerAction {
        if provider == ProviderId::AgyDirect && !any_agy_risk_accepted(&self.config) {
            self.step = Step::ConfirmRisk {
                target,
                model,
                effort,
            };
            return PickerAction::None;
        }
        self.apply_spec(
            target,
            provider,
            model,
            effort,
            ultracode,
            provider == ProviderId::AgyDirect,
        )
    }

    fn apply_spec(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        model: String,
        effort: Effort,
        ultracode: bool,
        accept_risk: bool,
    ) -> PickerAction {
        let mut next = self.config.clone();
        let spec = LaneSpec {
            provider,
            model: model.clone(),
            effort,
            ultracode,
            accept_vendor_terms_risk: accept_risk,
        };
        let summary = match target {
            EditTarget::Edit(slot, idx) => {
                set_chain_lane(&mut next, slot, idx, spec);
                self.step = Step::RoleChain {
                    slot,
                    selected: idx,
                    notice: None,
                };
                format!(
                    "{}[{}] → {} ({model})",
                    slot.label(),
                    idx + 1,
                    provider.label()
                )
            }
            EditTarget::Add(slot) => {
                let name = add_chain_lane(&mut next, slot, spec);
                let idx = role_lanes(&next, slot).len().saturating_sub(1);
                self.step = Step::RoleChain {
                    slot,
                    selected: idx,
                    notice: None,
                };
                format!("{} added: {name} ({model})", slot.label())
            }
        };
        self.config = next.clone();
        PickerAction::Apply(next, summary)
    }

    fn back_from_provider(&mut self, target: EditTarget) {
        self.step = match target {
            EditTarget::Edit(slot, idx) => Step::RoleChain {
                slot,
                selected: idx,
                notice: None,
            },
            EditTarget::Add(slot) => Step::RoleChain {
                slot,
                selected: role_lanes(&self.config, slot).len().saturating_sub(1),
                notice: None,
            },
        };
    }

    fn current_lane(&self, target: EditTarget) -> Option<&Lane> {
        let name = match target {
            EditTarget::Edit(slot, idx) => role_lanes(&self.config, slot).get(idx)?,
            EditTarget::Add(_) => return None,
        };
        self.config.lanes.get(name)
    }

    fn models_for(&self, provider: ProviderId) -> Vec<(String, String)> {
        listed_models(provider, &self.agy_models, &self.opencode_models)
    }

    pub fn view(&self) -> PickerView {
        match &self.step {
            Step::Roles { selected } => self.view_roles(*selected),
            Step::RoleChain {
                slot,
                selected,
                notice,
            } => self.view_chain(*slot, *selected, notice.as_deref()),
            Step::ChooseProvider { target, selected } => self.view_providers(*target, *selected),
            Step::ChooseModel {
                target,
                provider,
                effort,
                ultracode,
                selected,
                custom,
            } => self.view_models(
                *target,
                *provider,
                *effort,
                *ultracode,
                *selected,
                custom.as_deref(),
            ),
            Step::ConfirmRisk { model, .. } => PickerView {
                title: " Accept Antigravity Terms Risk? ".into(),
                lines: vec![
                    PickerLine {
                        text: format!("Model: {model}"),
                        selected: false,
                    },
                    PickerLine {
                        text: "Google Antigravity terms treat driving agy from another agent on a"
                            .into(),
                        selected: false,
                    },
                    PickerLine {
                        text: "consumer sign-in as a breach that can suspend the account.".into(),
                        selected: false,
                    },
                ],
                footer: "y accept & save  n/Esc cancel".into(),
            },
        }
    }

    fn view_roles(&self, selected: usize) -> PickerView {
        let rows = [
            format!(
                "planner : {}",
                role_chain_summary(&self.config, &self.config.roles.planner)
            ),
            format!(
                "reviewer: {}",
                role_chain_summary(&self.config, &self.config.roles.reviewer)
            ),
            format!(
                "worker  : {}",
                role_chain_summary(&self.config, &self.config.roles.worker)
            ),
        ];
        PickerView {
            title: " Models & Providers ".into(),
            lines: to_picker_lines(rows, selected),
            footer: "Up/Down select  Enter edit  Esc/q close".into(),
        }
    }

    fn view_chain(&self, slot: RoleSlot, selected: usize, notice: Option<&str>) -> PickerView {
        let mut lines: Vec<PickerLine> = role_lanes(&self.config, slot)
            .iter()
            .enumerate()
            .map(|(i, name)| PickerLine {
                text: format!("{}. {}", i + 1, lane_summary(&self.config, name)),
                selected: i == selected,
            })
            .collect();
        if let Some(msg) = notice {
            lines.push(PickerLine {
                text: format!("! {msg}"),
                selected: false,
            });
        }
        let title = match slot {
            RoleSlot::Planner => " Planner Fail-Over Chain ",
            RoleSlot::Reviewer => " Reviewer Fail-Over Chain ",
            RoleSlot::Worker => " Worker Fail-Over Chain ",
        };
        PickerView {
            title: title.into(),
            lines,
            footer: "Enter edit  a add  x remove  [/] reorder  Esc back".into(),
        }
    }

    fn view_providers(&self, target: EditTarget, selected: usize) -> PickerView {
        let rows = providers_for(target).iter().map(|p| p.label().to_string());
        PickerView {
            title: format!(" Provider for {} ", target_label(target)),
            lines: to_picker_lines(rows, selected),
            footer: "Enter select  Esc back".into(),
        }
    }

    fn view_models(
        &self,
        target: EditTarget,
        provider: ProviderId,
        effort: Effort,
        ultracode: bool,
        selected: usize,
        custom: Option<&str>,
    ) -> PickerView {
        let mut lines = to_picker_lines(self.model_rows(provider), selected);
        if let Some(buf) = custom {
            lines.push(PickerLine {
                text: format!("Model name: {buf}_"),
                selected: true,
            });
        }
        PickerView {
            title: format!(" Model — {} ", provider.label()),
            lines,
            footer: model_footer(target, provider, effort, ultracode, custom.is_some()),
        }
    }

    fn model_rows(&self, provider: ProviderId) -> Vec<String> {
        let mut rows: Vec<String> = self
            .models_for(provider)
            .into_iter()
            .map(|(id, label)| {
                if id == label {
                    id
                } else {
                    format!("{id}  ({label})")
                }
            })
            .collect();
        rows.push("[Custom model...]".into());
        rows
    }
}

fn step_model_options(
    code: KeyCode,
    target: EditTarget,
    provider: ProviderId,
    effort: Effort,
    ultracode: bool,
    selected: usize,
    max_idx: usize,
) -> (ProviderId, Effort, bool, usize) {
    match code {
        KeyCode::Tab if provider == ProviderId::Claude => {
            (provider, next_effort(effort), ultracode, selected)
        }
        KeyCode::Char('u') if provider == ProviderId::Claude => {
            (provider, effort, !ultracode, selected)
        }
        KeyCode::Tab if is_worker_target(target) => {
            (toggle_agy_mode(provider), effort, ultracode, selected)
        }
        KeyCode::Up => (provider, effort, ultracode, selected.saturating_sub(1)),
        KeyCode::Down => (provider, effort, ultracode, (selected + 1).min(max_idx)),
        _ => (provider, effort, ultracode, selected),
    }
}

fn is_worker_target(target: EditTarget) -> bool {
    matches!(
        target,
        EditTarget::Edit(RoleSlot::Worker, _) | EditTarget::Add(RoleSlot::Worker)
    )
}

fn toggle_agy_mode(provider: ProviderId) -> ProviderId {
    match provider {
        ProviderId::AgyHandover => ProviderId::AgyDirect,
        ProviderId::AgyDirect => ProviderId::AgyHandover,
        other => other,
    }
}

fn model_footer(
    target: EditTarget,
    provider: ProviderId,
    effort: Effort,
    ultracode: bool,
    custom: bool,
) -> String {
    if custom {
        return "Type model name, Enter save, Esc back".into();
    }
    match provider {
        ProviderId::Claude => {
            let ultra = if ultracode { "on" } else { "off" };
            format!(
                "effort: {} (Tab)  ultracode: {ultra} (u)  Enter save  Esc back",
                effort.as_str()
            )
        }
        ProviderId::AgyDirect | ProviderId::AgyHandover if is_worker_target(target) => {
            let mode = if provider == ProviderId::AgyDirect {
                "direct"
            } else {
                "handover"
            };
            format!("mode: {mode} (Tab switch)  Enter save  Esc back")
        }
        ProviderId::AgyDirect => "mode: direct (auto required)  Enter save  Esc back".into(),
        _ => "Enter save  Esc back".into(),
    }
}

fn to_picker_lines(rows: impl IntoIterator<Item = String>, selected: usize) -> Vec<PickerLine> {
    rows.into_iter()
        .enumerate()
        .map(|(i, text)| PickerLine {
            text,
            selected: i == selected,
        })
        .collect()
}

fn slot_for_row(row: usize) -> RoleSlot {
    match row {
        0 => RoleSlot::Planner,
        1 => RoleSlot::Reviewer,
        _ => RoleSlot::Worker,
    }
}

fn row_for_slot(slot: RoleSlot) -> usize {
    match slot {
        RoleSlot::Planner => 0,
        RoleSlot::Reviewer => 1,
        RoleSlot::Worker => 2,
    }
}

fn providers_for(target: EditTarget) -> &'static [ProviderId] {
    let slot = match target {
        EditTarget::Edit(slot, _) | EditTarget::Add(slot) => slot,
    };
    match slot {
        RoleSlot::Planner | RoleSlot::Reviewer => providers_for_single_role(),
        RoleSlot::Worker => providers_for_worker(),
    }
}

fn target_label(target: EditTarget) -> &'static str {
    match target {
        EditTarget::Edit(RoleSlot::Planner, _) => "planner lane",
        EditTarget::Edit(RoleSlot::Reviewer, _) => "reviewer lane",
        EditTarget::Edit(RoleSlot::Worker, _) => "worker lane",
        EditTarget::Add(RoleSlot::Planner) => "new planner lane",
        EditTarget::Add(RoleSlot::Reviewer) => "new reviewer lane",
        EditTarget::Add(RoleSlot::Worker) => "new worker lane",
    }
}

fn next_effort(effort: Effort) -> Effort {
    match effort {
        Effort::Low => Effort::Medium,
        Effort::Medium => Effort::High,
        Effort::High => Effort::Xhigh,
        Effort::Xhigh => Effort::Max,
        Effort::Max => Effort::Low,
    }
}

pub fn lane_summary(config: &Config, name: &str) -> String {
    let Some(lane) = config.lanes.get(name) else {
        return name.to_string();
    };
    let model = lane.model.as_deref().unwrap_or("fake");
    let detail = match lane.harness {
        HarnessKind::Claude if lane.ultracode => {
            format!("claude · {model} ({}, ultracode)", lane.effort.as_str())
        }
        HarnessKind::Claude => format!("claude · {model} ({})", lane.effort.as_str()),
        HarnessKind::Codex => format!("codex/{} · {model}", codex_provider(lane)),
        HarnessKind::Agy => format!("agy/{} · {model}", agy_mode(lane)),
        HarnessKind::OpenCode if lane.base_url.is_some() => {
            format!("opencode/gateway · {model}")
        }
        HarnessKind::OpenCode => format!("opencode · {model}"),
        HarnessKind::Pi => format!("pi · {model}"),
        HarnessKind::Command => format!("command · {}", lane.bin),
        HarnessKind::Fake => "fake".to_string(),
    };
    format!("{name} [{detail}]")
}

fn codex_provider(lane: &onerig_core::config::Lane) -> &'static str {
    match lane.provider {
        Some(onerig_core::config::CodexProvider::Openai) => "openai",
        Some(onerig_core::config::CodexProvider::Gateway) => "gateway",
        Some(onerig_core::config::CodexProvider::Deepseek) | None => "deepseek",
    }
}

fn agy_mode(lane: &onerig_core::config::Lane) -> &'static str {
    if lane.is_manual() {
        "handover"
    } else if lane.is_off() {
        "off"
    } else {
        "direct"
    }
}

pub fn role_chain_summary(config: &Config, lanes: &[String]) -> String {
    if lanes.len() == 1 {
        lane_summary(config, &lanes[0])
    } else {
        lanes.join(" → ")
    }
}

/// The effort and ultracode a provider edit starts from: the current lane's
/// own values when it is a Claude lane, else the defaults.
pub(crate) fn initial_effort(current: Option<&Lane>) -> (Effort, bool) {
    match current.filter(|lane| lane.harness == HarnessKind::Claude) {
        Some(lane) => (lane.effort, lane.ultracode),
        None => (Effort::Medium, false),
    }
}

/// The models a provider offers: its fetched list when that is not empty,
/// else the catalog's defaults. Only Agy and OpenCode have fetched lists.
pub(crate) fn listed_models(
    provider: ProviderId,
    agy: &[(String, String)],
    opencode: &[(String, String)],
) -> Vec<(String, String)> {
    if matches!(provider, ProviderId::AgyDirect | ProviderId::AgyHandover) && !agy.is_empty() {
        return agy.to_vec();
    }
    if provider == ProviderId::OpenCode && !opencode.is_empty() {
        return opencode.to_vec();
    }
    default_models(provider)
        .iter()
        .map(|model| ((*model).to_string(), (*model).to_string()))
        .collect()
}

fn fetch_cli_models(
    bin: &str,
    extra_env: Option<(&str, &str)>,
    parse: fn(&[String]) -> Vec<(String, String)>,
) -> Vec<(String, String)> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("models");
    if let Some((k, v)) = extra_env {
        cmd.env(k, v);
    }
    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    parse(&lines)
}

/// Fetches live models from `agy models` (never starts a model turn).
pub fn fetch_agy_models(bin: &str) -> Vec<(String, String)> {
    fetch_cli_models(
        bin,
        Some(("AGY_CLI_DISABLE_AUTO_UPDATE", "true")),
        agy::parse_models,
    )
}

/// Fetches live models from `opencode models` (never starts a model turn).
pub fn fetch_opencode_models(bin: &str) -> Vec<(String, String)> {
    fetch_cli_models(bin, None, opencode::parse_models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config::{CodexProvider, EXAMPLE, parse};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn a_command_lane_is_labelled_command_and_the_picker_leaves_it_alone() {
        let cfg = parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"local\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
             [lanes.local]\nharness = \"command\"\ncommand = [\"/opt/llm\", \"--fast\"]\n",
            false,
        )
        .unwrap();

        assert_eq!(lane_summary(&cfg, "local"), "local [command · /opt/llm]");
        for provider in providers_for_single_role()
            .iter()
            .chain(providers_for_worker())
        {
            assert!(
                !provider.label().to_lowercase().contains("command"),
                "{}",
                provider.label()
            );
        }

        let mut picker = ModelPicker::new(cfg.clone(), Vec::new());
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter)); // worker chain

        let action = picker.handle_key(key(KeyCode::Enter)); // edit the command lane

        assert_eq!(action, PickerAction::None);
        assert!(picker.view().title.contains("Worker Fail-Over"));
        assert!(
            picker
                .view()
                .lines
                .iter()
                .any(|line| line.text.contains("configuration file")),
            "{:?}",
            picker.view().lines
        );
        assert!(matches!(
            picker.handle_key(key(KeyCode::Esc)),
            PickerAction::None
        ));
        assert_eq!(picker.view().title, " Models & Providers ");
    }

    #[test]
    fn initial_effort_keeps_a_claude_lanes_effort_and_ultracode_and_defaults_otherwise() {
        let cfg = parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"local\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\neffort = \"high\"\n\
             ultracode = true\n\n\
             [lanes.local]\nharness = \"fake\"\nscript = \"/tmp/script.json\"\n",
            true,
        )
        .unwrap();

        assert_eq!(initial_effort(cfg.lanes.get("plan")), (Effort::High, true));
        assert_eq!(
            initial_effort(cfg.lanes.get("local")),
            (Effort::Medium, false)
        );
        assert_eq!(initial_effort(None), (Effort::Medium, false));
    }

    #[test]
    fn listed_models_prefers_the_fetched_lists_for_agy_and_opencode_only() {
        let agy = vec![(
            "gemini-4-carbon-high".to_string(),
            "gemini-4-carbon-high".to_string(),
        )];
        let opencode = vec![("kimi".to_string(), "opencode-go/kimi-k3.1-pro".to_string())];

        assert_eq!(listed_models(ProviderId::AgyDirect, &agy, &opencode), agy);
        assert_eq!(listed_models(ProviderId::AgyHandover, &agy, &opencode), agy);
        assert_eq!(
            listed_models(ProviderId::OpenCode, &agy, &opencode),
            opencode
        );
        assert_eq!(
            listed_models(ProviderId::OpenCode, &[], &[]),
            defaults(ProviderId::OpenCode)
        );
        assert_eq!(
            listed_models(ProviderId::Claude, &agy, &opencode),
            defaults(ProviderId::Claude)
        );
    }

    fn defaults(provider: ProviderId) -> Vec<(String, String)> {
        default_models(provider)
            .iter()
            .map(|model| ((*model).to_string(), (*model).to_string()))
            .collect()
    }

    #[test]
    fn a_gateway_codex_lane_is_labelled_gateway() {
        let cfg = parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"pool\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
             [lanes.pool]\nharness = \"codex\"\nprovider = \"gateway\"\n\
             model = \"group/gpt-anywhere\"\nbase_url = \"http://127.0.0.1:3425\"\n",
            false,
        )
        .unwrap();

        assert_eq!(
            lane_summary(&cfg, "pool"),
            "pool [codex/gateway · group/gpt-anywhere]"
        );
    }

    #[test]
    fn a_gateway_opencode_lane_is_labelled_gateway_and_its_model_step_is_typed() {
        let cfg = parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"pool\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
             [lanes.pool]\nharness = \"opencode\"\n\
             model = \"group/coder-anywhere\"\nbase_url = \"http://127.0.0.1:3425\"\n",
            false,
        )
        .unwrap();

        assert_eq!(
            lane_summary(&cfg, "pool"),
            "pool [opencode/gateway · group/coder-anywhere]"
        );

        let mut picker = ModelPicker::new(cfg, Vec::new());
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter)); // Worker chain
        picker.handle_key(key(KeyCode::Enter)); // Edit pool -> provider
        picker.handle_key(key(KeyCode::Enter)); // OpenCode -> typed model entry
        assert!(picker.view().footer.contains("Type model name"));
        for c in "group/coder-next".chars() {
            picker.handle_key(key(KeyCode::Char(c)));
        }
        let PickerAction::Apply(updated, _) = picker.handle_key(key(KeyCode::Enter)) else {
            panic!("expected Apply");
        };

        assert_eq!(
            updated.lanes["pool"].model.as_deref(),
            Some("group/coder-next")
        );
        assert_eq!(
            updated.lanes["pool"].base_url.as_deref(),
            Some("http://127.0.0.1:3425/v1")
        );
    }

    #[test]
    fn picker_edits_planner_provider_model_and_effort() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut picker = ModelPicker::new(cfg, Vec::new());

        // Enter Planner chain, Enter index 0 -> ChooseProvider -> OpenAI (1) -> gpt-5.4 (0).
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().title.contains("Planner Fail-Over"));
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        let action = picker.handle_key(key(KeyCode::Enter));

        let PickerAction::Apply(updated, summary) = action else {
            panic!("expected Apply, got {action:?}");
        };
        assert!(summary.contains("OpenAI"));
        assert_eq!(
            updated.lanes[&updated.roles.planner[0]].provider,
            Some(CodexProvider::Openai)
        );
        assert_eq!(
            updated.lanes[&updated.roles.planner[0]].model.as_deref(),
            Some("gpt-5.4")
        );

        // Add backup DeepSeek planner lane in the planner chain.
        picker.handle_key(key(KeyCode::Char('a')));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        let PickerAction::Apply(with_backup, _) = picker.handle_key(key(KeyCode::Enter)) else {
            panic!("expected backup planner Apply");
        };
        assert_eq!(with_backup.roles.planner.len(), 2);
    }

    #[test]
    fn picker_reorders_adds_and_guards_last_worker() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut picker = ModelPicker::new(cfg, Vec::new());

        // Enter worker chain (row 2).
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));

        // Move index 0 down -> swaps gemini and deepseek.
        let PickerAction::Apply(reordered, _) = picker.handle_key(key(KeyCode::Char(']'))) else {
            panic!("expected reorder");
        };
        assert_eq!(reordered.roles.worker, ["deepseek", "gemini"]);

        // Add Claude worker (provider 0, Tab -> high, model 1 -> sonnet).
        picker.handle_key(key(KeyCode::Char('a')));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Tab));
        picker.handle_key(key(KeyCode::Down));
        let PickerAction::Apply(added, _) = picker.handle_key(key(KeyCode::Enter)) else {
            panic!("expected add");
        };
        assert_eq!(added.roles.worker.len(), 3);

        // Remove twice succeeds, removing last active shows inline notice instead of Apply.
        assert!(matches!(
            picker.handle_key(key(KeyCode::Char('x'))),
            PickerAction::Apply(_, _)
        ));
        assert!(matches!(
            picker.handle_key(key(KeyCode::Char('x'))),
            PickerAction::Apply(_, _)
        ));
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('x'))),
            PickerAction::None
        );
        assert!(
            picker
                .view()
                .lines
                .iter()
                .any(|l| l.text.contains("at least one active"))
        );
    }

    #[test]
    fn picker_requires_risk_confirmation_for_agy_direct_and_supports_custom_model() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut picker = ModelPicker::new(cfg, vec![("gemini-4-neon-high".into(), "Neon".into())]);

        // Reviewer (row 1) -> chain item 0 -> AgyDirect (row 3) -> live model 0 -> ConfirmRisk.
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        for _ in 0..3 {
            picker.handle_key(key(KeyCode::Down));
        }
        picker.handle_key(key(KeyCode::Enter));
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().title.contains("Risk"));

        let PickerAction::Apply(updated, _) = picker.handle_key(key(KeyCode::Char('y'))) else {
            panic!("expected Apply on y");
        };
        assert!(updated.lanes[&updated.roles.reviewer[0]].accept_vendor_terms_risk);
    }

    #[test]
    fn picker_custom_model_back_navigation_and_summaries_work() {
        let mut cfg = parse(EXAMPLE, false).unwrap();
        cfg.lanes.insert(
            "off".into(),
            Lane {
                harness: HarnessKind::Agy,
                mode: onerig_core::config::Mode::Off,
                model: Some("m".into()),
                base_url: None,
                account: None,
                effort: Effort::Medium,
                ultracode: false,
                provider: None,
                quota_group: None,
                accept_vendor_terms_risk: false,
                bin: "agy".into(),
                script: None,
                command: Vec::new(),
                probe: None,
                quota_signs: Vec::new(),
                auth_signs: Vec::new(),
                idle_timeout: None,
                price: None,
            },
        );
        assert!(lane_summary(&cfg, "off").contains("agy/off"));
        assert!(lane_summary(&cfg, "plan").contains("claude"));
        assert!(lane_summary(&cfg, "deepseek").contains("codex/deepseek"));
        assert!(lane_summary(&cfg, "gemini").contains("agy/handover"));
        assert_eq!(lane_summary(&cfg, "missing"), "missing");

        let mut picker = ModelPicker::new(cfg, Vec::new());
        // Planner -> chain 0 -> Claude -> move to [Custom model...], test Esc back and custom entry.
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().footer.contains("effort:"));
        for _ in 0..6 {
            picker.handle_key(key(KeyCode::Down));
        }
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().footer.contains("Type model name"));
        // Empty enter ignores; Backspace & Esc work.
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        picker.handle_key(key(KeyCode::Char('m')));
        picker.handle_key(key(KeyCode::Char('x')));
        picker.handle_key(key(KeyCode::Backspace));
        picker.handle_key(key(KeyCode::Char('1')));
        let PickerAction::Apply(saved, _) = picker.handle_key(key(KeyCode::Enter)) else {
            panic!("expected custom Apply");
        };
        assert_eq!(
            saved.lanes[&saved.roles.planner[0]].model.as_deref(),
            Some("m1")
        );

        // Back from Custom -> ChooseModel -> ChooseProvider -> RoleChain -> Roles.
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        for _ in 0..6 {
            picker.handle_key(key(KeyCode::Down));
        }
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Esc));
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Provider for planner lane"));
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Planner Fail-Over"));
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Models & Providers"));

        // Worker edit & ConfirmRisk cancel ('n') & RoleChain Esc.
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().title.contains("Worker Fail-Over"));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().title.contains("worker lane"));
        picker.handle_key(key(KeyCode::Up));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().title.contains("Risk"));
        picker.handle_key(key(KeyCode::Char('n')));
        assert!(picker.view().title.contains("Model —"));
        picker.handle_key(key(KeyCode::Esc));
        picker.handle_key(key(KeyCode::Esc));
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Models & Providers"));

        // Exercise Up / Down / Tab / Shift+Up / '[' / ']' / 'q' across Roles & WorkerChain.
        let shift = |code| KeyEvent::new(code, KeyModifiers::SHIFT);
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Up));
        picker.handle_key(key(KeyCode::Char('x')));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Up));
        assert!(matches!(
            picker.handle_key(shift(KeyCode::Down)),
            PickerAction::Apply(_, _)
        ));
        assert!(matches!(
            picker.handle_key(shift(KeyCode::Up)),
            PickerAction::Apply(_, _)
        ));
        assert!(matches!(
            picker.handle_key(key(KeyCode::Char('['))),
            PickerAction::None
        ));
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('q'))),
            PickerAction::None
        );
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('q'))),
            PickerAction::Close
        );

        assert_eq!(
            target_label(EditTarget::Edit(RoleSlot::Reviewer, 0)),
            "reviewer lane"
        );
        assert_eq!(
            target_label(EditTarget::Add(RoleSlot::Planner)),
            "new planner lane"
        );
        assert_eq!(
            target_label(EditTarget::Add(RoleSlot::Reviewer)),
            "new reviewer lane"
        );
        assert_eq!(
            target_label(EditTarget::Add(RoleSlot::Worker)),
            "new worker lane"
        );

        // Model list cursor Tab/Up/Down/u on Claude (xhigh, max, ultracode) and Tab mode switch on Agy worker.
        let mut m = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        m.handle_key(key(KeyCode::Enter));
        m.handle_key(key(KeyCode::Enter));
        m.handle_key(key(KeyCode::Enter));
        m.handle_key(key(KeyCode::Down));
        m.handle_key(key(KeyCode::Up));
        m.handle_key(key(KeyCode::Tab)); // High
        m.handle_key(key(KeyCode::Tab)); // Xhigh
        assert!(m.view().footer.contains("xhigh"));
        m.handle_key(key(KeyCode::Char('u'))); // ultracode on
        assert!(m.view().footer.contains("ultracode: on"));
        let PickerAction::Apply(claude_saved, _) = m.handle_key(key(KeyCode::Enter)) else {
            panic!("expected Claude Apply");
        };
        assert_eq!(claude_saved.lanes["plan"].effort, Effort::Xhigh);
        assert!(claude_saved.lanes["plan"].ultracode);
        assert!(lane_summary(&claude_saved, "plan").contains("ultracode"));

        // Agy worker handover <-> direct toggle with Tab.
        let mut w = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        w.handle_key(key(KeyCode::Down));
        w.handle_key(key(KeyCode::Down));
        w.handle_key(key(KeyCode::Enter)); // Worker chain -> gemini (handover)
        w.handle_key(key(KeyCode::Enter)); // Provider
        w.handle_key(key(KeyCode::Enter)); // Model (AgyHandover)
        assert!(w.view().footer.contains("mode: handover"));
        w.handle_key(key(KeyCode::Tab));
        assert!(w.view().footer.contains("mode: direct"));
        w.handle_key(key(KeyCode::Enter));
        assert!(w.view().title.contains("Risk"));

        // OpenCode provider + dynamic models + lane summary.
        let mut oc = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        oc.set_harness_models(
            HarnessKind::OpenCode,
            vec![("opencode-go/kimi-k3".into(), "opencode-go/kimi-k3".into())],
        );
        oc.handle_key(key(KeyCode::Down));
        oc.handle_key(key(KeyCode::Down));
        oc.handle_key(key(KeyCode::Enter)); // Worker chain
        oc.handle_key(key(KeyCode::Char('a'))); // Add worker lane
        for _ in 0..5 {
            oc.handle_key(key(KeyCode::Down)); // ProviderId::OpenCode
        }
        oc.handle_key(key(KeyCode::Enter));
        let PickerAction::Apply(oc_cfg, _) = oc.handle_key(key(KeyCode::Enter)) else {
            panic!("expected OpenCode Apply");
        };
        assert_eq!(
            oc_cfg.lanes["opencode"].model.as_deref(),
            Some("opencode-go/kimi-k3")
        );
        assert!(lane_summary(&oc_cfg, "opencode").contains("opencode · opencode-go/kimi-k3"));
    }
}
