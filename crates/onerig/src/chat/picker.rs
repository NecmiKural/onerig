//! Pure `/model` modal picker state machine for selecting roles, providers,
//! models, effort, and the ordered worker fail-over chain.

use onerig_core::catalog::{
    ALL_HARNESSES, CODEX_PROVIDERS, HarnessChoice, LaneSpec, ProviderId, RoleSlot, add_chain_lane,
    any_agy_risk_accepted, available_harnesses, effort_choices, harness_choice_of,
    harness_fits_role, move_chain_lane, opencode_groups, opencode_models_in_group, provider_of,
    remove_chain_lane, role_lanes, set_chain_lane,
};
use onerig_core::config::{CodexProvider, Config, Effort, HarnessKind, Lane};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::chat::models::{Fetched, ModelEfforts, ModelLists, list_key, listed_models};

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
pub enum ModelScope {
    Default,
    Session,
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
        notice: Option<String>,
    },
    RoleChain {
        slot: RoleSlot,
        selected: usize,
        notice: Option<String>,
    },
    ChooseHarness {
        target: EditTarget,
        selected: usize,
    },
    ChooseGroup {
        target: EditTarget,
        harness: HarnessChoice,
        selected: usize,
    },
    ChooseModel {
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        selected: usize,
        custom: Option<String>,
    },
    ChooseEffort {
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        model: String,
        choices: Vec<Option<Effort>>,
        selected: usize,
        ultracode: bool,
        custom: bool,
    },
    ConfirmRisk {
        target: EditTarget,
        model: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // `Apply` carries one configuration per picker choice.
pub enum PickerAction {
    None,
    Close,
    Apply {
        scope: ModelScope,
        config: Config,
        summary: String,
    },
    ResetSession,
}

#[derive(Debug, Clone)]
pub struct ModelPicker {
    default_config: Config,
    session_config: Config,
    scope: ModelScope,
    has_session_override: bool,
    can_edit_default: bool,
    installed: Option<Vec<HarnessKind>>,
    models: ModelLists,
    efforts: ModelEfforts,
    /// What the owner has typed to filter the model list.
    filter: String,
    step: Step,
}

impl ModelPicker {
    #[cfg(test)]
    pub fn new(config: Config, agy: Vec<(String, String)>) -> ModelPicker {
        let models = if agy.is_empty() {
            ModelLists::new()
        } else {
            ModelLists::from([(ProviderId::AgyDirect, agy)])
        };
        Self::with_context(
            config.clone(),
            config,
            models,
            ModelEfforts::new(),
            false,
            true,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_context(
        default_config: Config,
        session_config: Config,
        models: ModelLists,
        efforts: ModelEfforts,
        has_session_override: bool,
        can_edit_default: bool,
        installed: Option<Vec<HarnessKind>>,
    ) -> ModelPicker {
        let scope = if !can_edit_default || has_session_override {
            ModelScope::Session
        } else {
            ModelScope::Default
        };
        ModelPicker {
            default_config,
            session_config,
            scope,
            has_session_override,
            can_edit_default,
            installed,
            models,
            efforts,
            filter: String::new(),
            step: Step::Roles {
                selected: 0,
                notice: None,
            },
        }
    }

    pub fn set_models(&mut self, provider: ProviderId, fetched: Fetched) {
        let key = list_key(provider);
        let row = self.highlighted_row(key);
        self.models.insert(key, fetched.models);
        self.efforts.extend(fetched.efforts);
        if let Some(row) = row {
            self.reselect(row);
        }
    }

    /// The row under the highlight, when `key` feeds the list this step shows:
    /// the model id, or the OpenCode group name. The inner `None` is the
    /// `[Custom model...]` row.
    fn highlighted_row(&self, key: ProviderId) -> Option<Option<String>> {
        match &self.step {
            Step::ChooseModel {
                provider,
                group,
                selected,
                ..
            } if list_key(*provider) == key => {
                let rows = self.shown_models(*provider, group.as_deref());
                Some(rows.get(*selected).map(|(id, _)| id.clone()))
            }
            Step::ChooseGroup {
                harness: HarnessChoice::OpenCode,
                selected,
                ..
            } if key == ProviderId::OpenCode => {
                let groups = opencode_groups(&self.models_for(ProviderId::OpenCode));
                Some(groups.get(*selected).cloned())
            }
            _ => None,
        }
    }

    /// Moves the highlight back onto `row` in the current step's new list: its
    /// position when found, row 0 when it is gone, or the `[Custom model...]`
    /// row (the list length) for `None`.
    fn reselect(&mut self, row: Option<String>) {
        match self.step.clone() {
            Step::ChooseModel {
                target,
                provider,
                group,
                custom,
                ..
            } => {
                let models = self.shown_models(provider, group.as_deref());
                let selected = row.map_or(models.len(), |id| {
                    models
                        .iter()
                        .position(|(known, _)| *known == id)
                        .unwrap_or(0)
                });
                self.step = Step::ChooseModel {
                    target,
                    provider,
                    group,
                    selected,
                    custom,
                };
            }
            Step::ChooseGroup {
                target, harness, ..
            } => {
                let groups = opencode_groups(&self.models_for(ProviderId::OpenCode));
                let selected = row.map_or(groups.len(), |name| {
                    groups.iter().position(|known| *known == name).unwrap_or(0)
                });
                self.step = Step::ChooseGroup {
                    target,
                    harness,
                    selected,
                };
            }
            _ => {}
        }
    }

    pub fn sync_config(&mut self, config: Config) {
        self.default_config = config.clone();
        if !self.has_session_override {
            self.session_config = config;
        }
    }

    fn active_config(&self) -> &Config {
        match self.scope {
            ModelScope::Default => &self.default_config,
            ModelScope::Session => &self.session_config,
        }
    }

    fn set_active_config(&mut self, next: Config) {
        match self.scope {
            ModelScope::Default => {
                self.default_config = next.clone();
                if !self.has_session_override {
                    self.session_config = next;
                }
            }
            ModelScope::Session => {
                self.session_config = next;
                self.has_session_override = true;
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PickerAction {
        match self.step.clone() {
            Step::Roles { selected, .. } => self.on_roles(key, selected),
            Step::RoleChain { slot, selected, .. } => self.on_role_chain(key, slot, selected),
            Step::ChooseHarness { target, selected } => {
                self.on_choose_harness(key, target, selected)
            }
            Step::ChooseGroup {
                target,
                harness,
                selected,
            } => self.on_choose_group(key, target, harness, selected),
            Step::ChooseModel {
                target,
                provider,
                group,
                selected,
                custom,
            } => self.on_choose_model(key, target, provider, group, selected, custom),
            Step::ChooseEffort {
                target,
                provider,
                group,
                model,
                choices,
                selected,
                ultracode,
                custom,
            } => self.on_choose_effort(
                key, target, provider, group, model, choices, selected, ultracode, custom,
            ),
            Step::ConfirmRisk { target, model } => self.on_confirm_risk(key, target, &model),
        }
    }

    fn on_roles(&mut self, key: KeyEvent, selected: usize) -> PickerAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => PickerAction::Close,
            KeyCode::Up | KeyCode::Down => self.move_roles(key.code, selected),
            KeyCode::Char('s') if self.can_edit_default => self.toggle_roles_scope(selected),
            KeyCode::Char('r') if self.has_session_override => self.reset_roles_override(selected),
            KeyCode::Enter => {
                self.step = Step::RoleChain {
                    slot: slot_for_row(selected),
                    selected: 0,
                    notice: None,
                };
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn move_roles(&mut self, code: KeyCode, selected: usize) -> PickerAction {
        let next = if code == KeyCode::Up {
            selected.saturating_sub(1)
        } else {
            (selected + 1).min(3)
        };
        self.step = Step::Roles {
            selected: next,
            notice: None,
        };
        PickerAction::None
    }

    fn toggle_roles_scope(&mut self, selected: usize) -> PickerAction {
        self.scope = match self.scope {
            ModelScope::Default => ModelScope::Session,
            ModelScope::Session => ModelScope::Default,
        };
        self.step = Step::Roles {
            selected,
            notice: None,
        };
        PickerAction::None
    }

    fn reset_roles_override(&mut self, selected: usize) -> PickerAction {
        self.has_session_override = false;
        self.session_config = self.default_config.clone();
        if self.can_edit_default {
            self.scope = ModelScope::Default;
        }
        self.step = Step::Roles {
            selected,
            notice: None,
        };
        PickerAction::ResetSession
    }

    fn on_role_chain(&mut self, key: KeyEvent, slot: RoleSlot, selected: usize) -> PickerAction {
        if let Some(action) = self.on_chain_nav_or_reorder(key, slot, selected) {
            return action;
        }
        let len = role_lanes(self.active_config(), slot).len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.step = Step::Roles {
                    selected: row_for_slot(slot),
                    notice: None,
                };
                PickerAction::None
            }
            KeyCode::Enter if len > 0 => {
                let target = EditTarget::Edit(slot, selected);
                let kind = self.current_lane(target).map(|lane| lane.harness);
                if matches!(
                    kind,
                    Some(
                        HarnessKind::Command
                            | HarnessKind::Pi
                            | HarnessKind::Hermes
                            | HarnessKind::Freehand
                            | HarnessKind::Cline
                            | HarnessKind::Goose
                    )
                ) {
                    let word = kind.map_or("lane", HarnessKind::name);
                    self.step = Step::RoleChain {
                        slot,
                        selected,
                        notice: Some(format!("{word} lane: edit it in the configuration file")),
                    };
                } else {
                    self.open_harness(target);
                }
                PickerAction::None
            }
            KeyCode::Char('a') => {
                self.open_harness(EditTarget::Add(slot));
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
        let len = role_lanes(self.active_config(), slot).len();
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
        let mut next = self.active_config().clone();
        if let Some(new_idx) = move_chain_lane(&mut next, slot, selected, delta) {
            self.set_active_config(next.clone());
            self.step = Step::RoleChain {
                slot,
                selected: new_idx,
                notice: None,
            };
            return PickerAction::Apply {
                scope: self.scope,
                summary: format!(
                    "{} order: {}",
                    slot.label(),
                    role_lanes(&next, slot).join(" → ")
                ),
                config: next,
            };
        }
        PickerAction::None
    }

    fn delete_chain_lane(&mut self, slot: RoleSlot, selected: usize) -> PickerAction {
        let mut next = self.active_config().clone();
        match remove_chain_lane(&mut next, slot, selected) {
            Ok(()) => {
                let new_sel = selected.min(role_lanes(&next, slot).len().saturating_sub(1));
                self.set_active_config(next.clone());
                self.step = Step::RoleChain {
                    slot,
                    selected: new_sel,
                    notice: None,
                };
                PickerAction::Apply {
                    scope: self.scope,
                    summary: format!(
                        "{} order: {}",
                        slot.label(),
                        role_lanes(&next, slot).join(" → ")
                    ),
                    config: next,
                }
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

    fn harnesses_for_picker(&self, target: EditTarget) -> Vec<HarnessChoice> {
        let base = self.available_harnesses();
        base.into_iter()
            .filter(|harness| harness_fits_role(*harness, target_slot(target)))
            .collect()
    }

    fn available_harnesses(&self) -> Vec<HarnessChoice> {
        let Some(installed) = &self.installed else {
            return ALL_HARNESSES.to_vec();
        };
        let list = available_harnesses(self.active_config(), installed);
        if list.is_empty() {
            ALL_HARNESSES.to_vec()
        } else {
            list
        }
    }

    fn open_harness(&mut self, target: EditTarget) {
        self.filter.clear();
        let list = self.harnesses_for_picker(target);
        let current = self.current_lane(target).and_then(harness_choice_of);
        let selected = current
            .and_then(|h| list.iter().position(|&item| item == h))
            .unwrap_or(0);
        self.step = Step::ChooseHarness { target, selected };
    }

    fn on_choose_harness(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        selected: usize,
    ) -> PickerAction {
        let list = self.harnesses_for_picker(target);
        match key.code {
            KeyCode::Esc => {
                self.back_to_chain(target);
                PickerAction::None
            }
            KeyCode::Up => {
                self.step = Step::ChooseHarness {
                    target,
                    selected: selected.saturating_sub(1),
                };
                PickerAction::None
            }
            KeyCode::Down => {
                self.step = Step::ChooseHarness {
                    target,
                    selected: (selected + 1).min(list.len().saturating_sub(1)),
                };
                PickerAction::None
            }
            KeyCode::Enter => {
                self.select_harness(target, list[selected]);
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn select_harness(&mut self, target: EditTarget, harness: HarnessChoice) {
        match harness {
            HarnessChoice::Claude => self.enter_model(target, ProviderId::Claude, None, None),
            HarnessChoice::Copilot => self.enter_model(target, ProviderId::Copilot, None, None),
            HarnessChoice::Agy => self.enter_agy_model(target),
            HarnessChoice::Codex => {
                if self.is_gateway_codex(target) {
                    self.enter_model(target, ProviderId::CodexDeepseek, None, None);
                } else {
                    let current = self.current_lane(target).and_then(provider_of);
                    let selected = current
                        .and_then(|p| CODEX_PROVIDERS.iter().position(|(_, _, id)| *id == p))
                        .unwrap_or(0);
                    self.step = Step::ChooseGroup {
                        target,
                        harness,
                        selected,
                    };
                }
            }
            HarnessChoice::OpenCode => {
                if self.is_gateway_opencode(target) {
                    self.enter_model(target, ProviderId::OpenCode, None, Some(String::new()));
                } else {
                    let groups = opencode_groups(&self.models_for(ProviderId::OpenCode));
                    let current_group = self
                        .current_lane(target)
                        .filter(|l| l.harness == HarnessKind::OpenCode)
                        .and_then(|l| l.model.as_deref())
                        .map(|m| m.split_once('/').map_or("other", |(g, _)| g));
                    let selected = current_group
                        .and_then(|g| groups.iter().position(|item| item == g))
                        .unwrap_or(0);
                    self.step = Step::ChooseGroup {
                        target,
                        harness,
                        selected,
                    };
                }
            }
        }
    }

    fn is_gateway_codex(&self, target: EditTarget) -> bool {
        self.current_lane(target).is_some_and(|lane| {
            lane.harness == HarnessKind::Codex && lane.provider == Some(CodexProvider::Gateway)
        })
    }

    fn is_gateway_opencode(&self, target: EditTarget) -> bool {
        self.current_lane(target)
            .is_some_and(|lane| lane.harness == HarnessKind::OpenCode && lane.base_url.is_some())
    }

    fn enter_agy_model(&mut self, target: EditTarget) {
        let provider = if !is_worker_target(target) {
            ProviderId::AgyDirect
        } else if let Some(existing) = self
            .current_lane(target)
            .and_then(provider_of)
            .filter(|p| matches!(p, ProviderId::AgyDirect | ProviderId::AgyHandover))
        {
            existing
        } else if self.risk_accepted() {
            ProviderId::AgyDirect
        } else {
            ProviderId::AgyHandover
        };
        self.enter_model(target, provider, None, None);
    }

    fn on_choose_group(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        harness: HarnessChoice,
        selected: usize,
    ) -> PickerAction {
        let len = self.group_rows(harness).len();
        match key.code {
            KeyCode::Esc => {
                self.open_harness(target);
                PickerAction::None
            }
            KeyCode::Up => {
                self.step = Step::ChooseGroup {
                    target,
                    harness,
                    selected: selected.saturating_sub(1),
                };
                PickerAction::None
            }
            KeyCode::Down => {
                self.step = Step::ChooseGroup {
                    target,
                    harness,
                    selected: (selected + 1).min(len.saturating_sub(1)),
                };
                PickerAction::None
            }
            KeyCode::Enter => {
                self.select_group(target, harness, selected);
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn group_rows(&self, harness: HarnessChoice) -> Vec<String> {
        match harness {
            HarnessChoice::Codex => CODEX_PROVIDERS
                .iter()
                .map(|(_, label, _)| (*label).to_string())
                .collect(),
            HarnessChoice::OpenCode => {
                let mut rows = opencode_groups(&self.models_for(ProviderId::OpenCode));
                rows.push("[Custom model...]".to_string());
                rows
            }
            _ => Vec::new(),
        }
    }

    fn select_group(&mut self, target: EditTarget, harness: HarnessChoice, selected: usize) {
        match harness {
            HarnessChoice::Codex => {
                let provider = CODEX_PROVIDERS[selected].2;
                self.enter_model(target, provider, None, None);
            }
            HarnessChoice::OpenCode => {
                let groups = opencode_groups(&self.models_for(ProviderId::OpenCode));
                if let Some(group) = groups.get(selected) {
                    self.enter_model(target, ProviderId::OpenCode, Some(group.clone()), None);
                } else {
                    self.enter_model(target, ProviderId::OpenCode, None, Some(String::new()));
                }
            }
            _ => {}
        }
    }

    fn enter_model(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        custom: Option<String>,
    ) {
        self.filter.clear();
        let current_lane = self.current_lane(target);
        let models = self.listed_group_models(provider, group.as_deref());
        let selected = current_lane
            .and_then(|l| l.model.as_deref())
            .and_then(|m| models.iter().position(|(id, _)| id == m))
            .unwrap_or(0);
        self.step = Step::ChooseModel {
            target,
            provider,
            group,
            selected,
            custom,
        };
    }

    fn on_choose_model(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        selected: usize,
        custom: Option<String>,
    ) -> PickerAction {
        if let Some(buf) = custom {
            return self.on_custom_model(key, target, provider, group, selected, buf);
        }
        if key.code == KeyCode::Enter {
            return self.confirm_model_row(target, provider, group, selected);
        }
        if key.code == KeyCode::Esc {
            if !self.filter.is_empty() {
                self.filter.clear();
                self.step = Step::ChooseModel {
                    target,
                    provider,
                    group,
                    selected: 0,
                    custom: None,
                };
                return PickerAction::None;
            }
            self.back_from_model(target, provider, group);
            return PickerAction::None;
        }
        if key.code == KeyCode::Backspace && !self.filter.is_empty() {
            self.filter.pop();
            self.step = Step::ChooseModel {
                target,
                provider,
                group,
                selected: 0,
                custom: None,
            };
            return PickerAction::None;
        }
        if let KeyCode::Char(ch) = key.code
            && !ch.is_control()
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.filter.push(ch);
            self.step = Step::ChooseModel {
                target,
                provider,
                group,
                selected: 0,
                custom: None,
            };
            return PickerAction::None;
        }
        let max_idx = self.shown_models(provider, group.as_deref()).len();
        let (next_provider, next_sel) =
            step_model_options(key.code, target, provider, selected, max_idx);
        self.step = Step::ChooseModel {
            target,
            provider: next_provider,
            group,
            selected: next_sel,
            custom: None,
        };
        PickerAction::None
    }

    fn back_from_model(&mut self, target: EditTarget, provider: ProviderId, group: Option<String>) {
        self.filter.clear();
        if let Some(group) = group {
            let groups = opencode_groups(&self.models_for(ProviderId::OpenCode));
            let selected = groups.iter().position(|g| g == &group).unwrap_or(0);
            self.step = Step::ChooseGroup {
                target,
                harness: HarnessChoice::OpenCode,
                selected,
            };
            return;
        }
        if matches!(
            provider,
            ProviderId::CodexOpenai | ProviderId::CodexDeepseek
        ) && !self.is_gateway_codex(target)
        {
            let selected = CODEX_PROVIDERS
                .iter()
                .position(|(_, _, id)| *id == provider)
                .unwrap_or(0);
            self.step = Step::ChooseGroup {
                target,
                harness: HarnessChoice::Codex,
                selected,
            };
            return;
        }
        self.open_harness(target);
    }

    fn confirm_model_row(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        selected: usize,
    ) -> PickerAction {
        let models = self.shown_models(provider, group.as_deref());
        if selected >= models.len() {
            let typed = self.filter.trim().to_string();
            self.filter.clear();
            self.step = Step::ChooseModel {
                target,
                provider,
                group,
                selected,
                custom: Some(typed),
            };
            return PickerAction::None;
        }
        let model = models[selected].0.clone();
        self.enter_effort(target, provider, group, model, false)
    }

    /// Opens the effort step for `model`, or saves the lane when the provider
    /// offers no effort (agy, opencode, deepseek, gateway codex).
    fn enter_effort(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        model: String,
        custom: bool,
    ) -> PickerAction {
        self.filter.clear();
        let choices = effort_choices(provider, self.efforts.get(&model));
        if choices.is_empty() {
            return self.commit_selection(target, provider, model, None, false);
        }
        let (current, ultracode) = initial_effort(self.current_lane(target), provider);
        let selected = current
            .and_then(|effort| choices.iter().position(|choice| *choice == Some(effort)))
            .unwrap_or(0);
        self.step = Step::ChooseEffort {
            target,
            provider,
            group,
            model,
            choices,
            selected,
            ultracode,
            custom,
        };
        PickerAction::None
    }

    #[allow(clippy::too_many_arguments)]
    fn on_choose_effort(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        model: String,
        choices: Vec<Option<Effort>>,
        selected: usize,
        ultracode: bool,
        custom: bool,
    ) -> PickerAction {
        // Claude appends one `ultracode` row after the levels: moving to it
        // and pressing Enter (or pressing `u` anywhere) toggles it instead of
        // saving, and Enter on a level still saves the lane.
        let last = if provider == ProviderId::Claude {
            choices.len()
        } else {
            choices.len().saturating_sub(1)
        };
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                let selected = if key.code == KeyCode::Up {
                    selected.saturating_sub(1)
                } else {
                    (selected + 1).min(last)
                };
                self.step = Step::ChooseEffort {
                    target,
                    provider,
                    group,
                    model,
                    choices,
                    selected,
                    ultracode,
                    custom,
                };
                PickerAction::None
            }
            KeyCode::Char('u') if provider == ProviderId::Claude => {
                self.step = Step::ChooseEffort {
                    target,
                    provider,
                    group,
                    model,
                    choices,
                    selected,
                    ultracode: !ultracode,
                    custom,
                };
                PickerAction::None
            }
            KeyCode::Enter => {
                if provider == ProviderId::Claude && selected >= choices.len() {
                    self.step = Step::ChooseEffort {
                        target,
                        provider,
                        group,
                        model,
                        choices,
                        selected,
                        ultracode: !ultracode,
                        custom,
                    };
                    return PickerAction::None;
                }
                let effort = choices.get(selected).copied().flatten();
                let ultracode = ultracode && provider == ProviderId::Claude;
                self.apply_spec(target, provider, model, effort, ultracode, false)
            }
            KeyCode::Esc => {
                self.back_from_effort(target, provider, group, model, custom);
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    /// Esc on the effort step: the model row it came from, or the custom input
    /// still holding the typed name.
    fn back_from_effort(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        model: String,
        custom: bool,
    ) {
        self.filter.clear();
        let models = self.listed_group_models(provider, group.as_deref());
        if custom {
            self.step = Step::ChooseModel {
                target,
                provider,
                group,
                selected: models.len(),
                custom: Some(model),
            };
            return;
        }
        let selected = models.iter().position(|(id, _)| *id == model).unwrap_or(0);
        self.step = Step::ChooseModel {
            target,
            provider,
            group,
            selected,
            custom: None,
        };
    }

    fn on_custom_model(
        &mut self,
        key: KeyEvent,
        target: EditTarget,
        provider: ProviderId,
        group: Option<String>,
        selected: usize,
        mut buf: String,
    ) -> PickerAction {
        match key.code {
            KeyCode::Esc => {
                if self.is_gateway_opencode(target) {
                    self.open_harness(target);
                } else {
                    self.filter.clear();
                    self.step = Step::ChooseModel {
                        target,
                        provider,
                        group,
                        selected,
                        custom: None,
                    };
                }
                PickerAction::None
            }
            KeyCode::Enter => {
                let model = buf.trim().to_string();
                if model.is_empty() {
                    return PickerAction::None;
                }
                self.enter_effort(target, provider, group, model, true)
            }
            KeyCode::Backspace => {
                buf.pop();
                self.step = Step::ChooseModel {
                    target,
                    provider,
                    group,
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
                    group,
                    selected,
                    custom: Some(buf),
                };
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn on_confirm_risk(&mut self, key: KeyEvent, target: EditTarget, model: &str) -> PickerAction {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => self.apply_spec(
                target,
                ProviderId::AgyDirect,
                model.to_string(),
                None,
                false,
                true,
            ),
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                self.step = Step::ChooseModel {
                    target,
                    provider: ProviderId::AgyDirect,
                    group: None,
                    selected: 0,
                    custom: None,
                };
                PickerAction::None
            }
            _ => PickerAction::None,
        }
    }

    fn risk_accepted(&self) -> bool {
        any_agy_risk_accepted(&self.default_config) || any_agy_risk_accepted(self.active_config())
    }

    fn commit_selection(
        &mut self,
        target: EditTarget,
        provider: ProviderId,
        model: String,
        effort: Option<Effort>,
        ultracode: bool,
    ) -> PickerAction {
        if provider == ProviderId::AgyDirect && !self.risk_accepted() {
            if self.scope == ModelScope::Session {
                self.step = Step::Roles {
                    selected: row_for_slot(match target {
                        EditTarget::Edit(slot, _) | EditTarget::Add(slot) => slot,
                    }),
                    notice: Some(
                        "accept Antigravity risk in default config first (press s)".into(),
                    ),
                };
                return PickerAction::None;
            }
            self.step = Step::ConfirmRisk { target, model };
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
        effort: Option<Effort>,
        ultracode: bool,
        accept_risk: bool,
    ) -> PickerAction {
        let mut next = self.active_config().clone();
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
        let summary = match effort {
            Some(effort) => format!("{summary} ({})", effort.as_str()),
            None => summary,
        };
        self.set_active_config(next.clone());
        PickerAction::Apply {
            scope: self.scope,
            config: next,
            summary,
        }
    }

    fn back_to_chain(&mut self, target: EditTarget) {
        let active = self.active_config();
        self.step = match target {
            EditTarget::Edit(slot, idx) => Step::RoleChain {
                slot,
                selected: idx,
                notice: None,
            },
            EditTarget::Add(slot) => Step::RoleChain {
                slot,
                selected: role_lanes(active, slot).len().saturating_sub(1),
                notice: None,
            },
        };
    }

    fn current_lane(&self, target: EditTarget) -> Option<&Lane> {
        let active = self.active_config();
        let name = match target {
            EditTarget::Edit(slot, idx) => role_lanes(active, slot).get(idx)?,
            EditTarget::Add(_) => return None,
        };
        active.lanes.get(name)
    }

    fn models_for(&self, provider: ProviderId) -> Vec<(String, String)> {
        listed_models(provider, &self.models)
    }

    fn listed_group_models(
        &self,
        provider: ProviderId,
        group: Option<&str>,
    ) -> Vec<(String, String)> {
        let models = self.models_for(provider);
        match (provider, group) {
            (ProviderId::OpenCode, Some(group)) => opencode_models_in_group(&models, group),
            _ => models,
        }
    }

    /// The models the model step draws: the provider's list cut down by
    /// what the owner typed, matching the id or its label.
    fn shown_models(&self, provider: ProviderId, group: Option<&str>) -> Vec<(String, String)> {
        let models = self.listed_group_models(provider, group);
        let needle = self.filter.trim().to_lowercase();
        if needle.is_empty() {
            return models;
        }
        models
            .into_iter()
            .filter(|(id, label)| {
                id.to_lowercase().contains(&needle) || label.to_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn view(&self) -> PickerView {
        match &self.step {
            Step::Roles { selected, notice } => self.view_roles(*selected, notice.as_deref()),
            Step::RoleChain {
                slot,
                selected,
                notice,
            } => self.view_chain(*slot, *selected, notice.as_deref()),
            Step::ChooseHarness { target, selected } => self.view_harnesses(*target, *selected),
            Step::ChooseGroup {
                target,
                harness,
                selected,
            } => self.view_groups(*target, *harness, *selected),
            Step::ChooseModel {
                target,
                provider,
                group,
                selected,
                custom,
            } => self.view_models(
                *target,
                *provider,
                group.as_deref(),
                *selected,
                custom.as_deref(),
            ),
            Step::ChooseEffort {
                target,
                provider,
                model,
                choices,
                selected,
                ultracode,
                ..
            } => self.view_effort(*target, *provider, model, choices, *selected, *ultracode),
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

    fn view_roles(&self, selected: usize, notice: Option<&str>) -> PickerView {
        let active = self.active_config();
        let rows = [
            format!(
                "planner : {}",
                role_chain_summary(active, &active.roles.planner)
            ),
            format!(
                "reviewer: {}",
                role_chain_summary(active, &active.roles.reviewer)
            ),
            format!(
                "worker  : {}",
                role_chain_summary(active, &active.roles.worker)
            ),
            format!(
                "lead    : {}",
                role_chain_summary(active, &active.roles.lead)
            ),
        ];
        let mut lines = to_picker_lines(rows, selected);
        if let Some(msg) = notice {
            lines.push(PickerLine {
                text: format!("! {msg}"),
                selected: false,
            });
        }
        let title = match self.scope {
            ModelScope::Default => " Models & Providers ",
            ModelScope::Session => " Models & Providers (this session) ",
        };
        PickerView {
            title: title.into(),
            lines,
            footer: roles_footer(self.can_edit_default, self.has_session_override),
        }
    }

    fn view_chain(&self, slot: RoleSlot, selected: usize, notice: Option<&str>) -> PickerView {
        let active = self.active_config();
        let mut lines: Vec<PickerLine> = role_lanes(active, slot)
            .iter()
            .enumerate()
            .map(|(i, name)| PickerLine {
                text: format!("{}. {}", i + 1, lane_summary(active, name)),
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
            RoleSlot::Lead => " Lead Fail-Over Chain ",
        };
        PickerView {
            title: title.into(),
            lines,
            footer: "Enter edit  a add  x remove  [/] reorder  Esc back".into(),
        }
    }

    fn view_harnesses(&self, target: EditTarget, selected: usize) -> PickerView {
        let rows = self
            .harnesses_for_picker(target)
            .into_iter()
            .map(|h| h.label().to_string());
        PickerView {
            title: format!(" Harness for {} ", target_label(target)),
            lines: to_picker_lines(rows, selected),
            footer: "Enter select  Esc back".into(),
        }
    }

    fn view_groups(
        &self,
        target: EditTarget,
        harness: HarnessChoice,
        selected: usize,
    ) -> PickerView {
        let rows = self.group_rows(harness);
        let noun = if harness == HarnessChoice::Codex {
            "Provider"
        } else {
            "Group"
        };
        PickerView {
            title: format!(
                " {} — {noun} for {} ",
                harness.label(),
                target_label(target)
            ),
            lines: to_picker_lines(rows, selected),
            footer: "Enter select  Esc back".into(),
        }
    }

    fn view_models(
        &self,
        target: EditTarget,
        provider: ProviderId,
        group: Option<&str>,
        selected: usize,
        custom: Option<&str>,
    ) -> PickerView {
        let mut lines = to_picker_lines(self.model_rows(provider, group), selected);
        if let Some(buf) = custom {
            lines.push(PickerLine {
                text: format!("Model name: {buf}_"),
                selected: true,
            });
        }
        let filter = self.filter.trim();
        let filter = if filter.is_empty() {
            String::new()
        } else {
            format!(" · filter: {filter}")
        };
        let title = match group {
            Some(group) => format!(" Model — {} / {group}{filter} ", provider.label()),
            None => format!(" Model — {}{filter} ", provider.label()),
        };
        let footer = model_footer(target, provider, custom.is_some());
        let footer = if custom.is_some() {
            footer
        } else {
            format!("type to filter  {footer}")
        };
        PickerView {
            title,
            lines,
            footer,
        }
    }

    fn view_effort(
        &self,
        target: EditTarget,
        provider: ProviderId,
        model: &str,
        choices: &[Option<Effort>],
        selected: usize,
        ultracode: bool,
    ) -> PickerView {
        let known_default = self.efforts.get(model).and_then(|known| known.default);
        let mut rows: Vec<String> = choices
            .iter()
            .map(|choice| match choice {
                Some(effort) => effort.as_str().to_string(),
                None => match known_default {
                    Some(default) => format!("default ({})", default.as_str()),
                    None => "default".to_string(),
                },
            })
            .collect();
        if provider == ProviderId::Claude {
            rows.push(format!(
                "ultracode: {}",
                if ultracode { "on" } else { "off" }
            ));
        }
        PickerView {
            title: format!(
                " {} · {}: effort ",
                target_label(target),
                self.model_detail(provider, model)
            ),
            lines: to_picker_lines(rows, selected),
            footer: effort_footer(provider, ultracode),
        }
    }

    /// The model as the picker's own list labels it when that says more than
    /// the id: `opus` becomes `opus (Opus 5.5 · claude-opus-5-5)` once
    /// Claude Code's catalog has been read.
    fn model_detail(&self, provider: ProviderId, model: &str) -> String {
        match self.models.get(&list_key(provider)).and_then(|list| {
            list.iter()
                .find(|(id, _)| id == model)
                .map(|(_, label)| label.as_str())
        }) {
            Some(label) if label != model => format!("{model} ({label})"),
            _ => model.to_string(),
        }
    }

    fn model_rows(&self, provider: ProviderId, group: Option<&str>) -> Vec<String> {
        let mut rows: Vec<String> = self
            .shown_models(provider, group)
            .into_iter()
            .map(|(id, label)| {
                if id == label {
                    id
                } else if group.is_some() {
                    label
                } else {
                    format!("{id}  ({label})")
                }
            })
            .collect();
        rows.push("[Custom model...]".into());
        rows
    }
}

fn roles_footer(can_edit_default: bool, has_session_override: bool) -> String {
    let mut parts = vec!["Up/Down select", "Enter edit"];
    if can_edit_default {
        parts.push("s default/session");
    }
    if has_session_override {
        parts.push("r reset session");
    }
    parts.push("Esc/q close");
    parts.join("  ")
}

fn step_model_options(
    code: KeyCode,
    target: EditTarget,
    provider: ProviderId,
    selected: usize,
    max_idx: usize,
) -> (ProviderId, usize) {
    match code {
        KeyCode::Tab if is_worker_target(target) => (toggle_agy_mode(provider), selected),
        KeyCode::Up => (provider, selected.saturating_sub(1)),
        KeyCode::Down => (provider, (selected + 1).min(max_idx)),
        _ => (provider, selected),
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

fn model_footer(target: EditTarget, provider: ProviderId, custom: bool) -> String {
    if custom {
        return "Type model name, Enter save, Esc back".into();
    }
    match provider {
        ProviderId::Claude | ProviderId::CodexOpenai => "Enter choose effort  Esc back".into(),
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

fn effort_footer(provider: ProviderId, ultracode: bool) -> String {
    if provider != ProviderId::Claude {
        return "Enter save  Esc back".into();
    }
    let ultra = if ultracode { "on" } else { "off" };
    format!("ultracode: {ultra} (u)  Enter save  Esc back")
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
        2 => RoleSlot::Worker,
        _ => RoleSlot::Lead,
    }
}

fn row_for_slot(slot: RoleSlot) -> usize {
    match slot {
        RoleSlot::Planner => 0,
        RoleSlot::Reviewer => 1,
        RoleSlot::Worker => 2,
        RoleSlot::Lead => 3,
    }
}

fn target_slot(target: EditTarget) -> RoleSlot {
    match target {
        EditTarget::Edit(slot, _) | EditTarget::Add(slot) => slot,
    }
}

fn target_label(target: EditTarget) -> &'static str {
    match target {
        EditTarget::Edit(RoleSlot::Planner, _) => "planner lane",
        EditTarget::Edit(RoleSlot::Reviewer, _) => "reviewer lane",
        EditTarget::Edit(RoleSlot::Worker, _) => "worker lane",
        EditTarget::Edit(RoleSlot::Lead, _) => "lead lane",
        EditTarget::Add(RoleSlot::Planner) => "new planner lane",
        EditTarget::Add(RoleSlot::Reviewer) => "new reviewer lane",
        EditTarget::Add(RoleSlot::Worker) => "new worker lane",
        EditTarget::Add(RoleSlot::Lead) => "new lead lane",
    }
}

pub fn lane_summary(config: &Config, name: &str) -> String {
    let Some(lane) = config.lanes.get(name) else {
        return name.to_string();
    };
    let model = lane.model.as_deref().unwrap_or("fake");
    let detail = match lane.harness {
        HarnessKind::Claude => claude_lane_detail(lane, model),
        HarnessKind::Codex => codex_lane_detail(lane, model),
        HarnessKind::Agy => format!("agy/{} · {model}", agy_mode(lane)),
        HarnessKind::OpenCode if lane.base_url.is_some() => {
            format!("opencode/gateway · {model}")
        }
        HarnessKind::Copilot | HarnessKind::Cline | HarnessKind::Goose => {
            let harness = lane.harness.name();
            match lane.effort {
                Some(effort) => format!("{harness} · {model} ({})", effort.as_str()),
                None => format!("{harness} · {model}"),
            }
        }
        HarnessKind::OpenCode | HarnessKind::Pi | HarnessKind::Hermes | HarnessKind::Freehand => {
            format!("{} · {model}", lane.harness.name())
        }
        HarnessKind::Command => format!("command · {}", lane.bin),
        HarnessKind::Fake => "fake".to_string(),
    };
    format!("{name} [{detail}]")
}

fn claude_lane_detail(lane: &Lane, model: &str) -> String {
    let effort = lane.effort.unwrap_or(Effort::Medium);
    if lane.ultracode {
        format!("claude · {model} ({}, ultracode)", effort.as_str())
    } else {
        format!("claude · {model} ({})", effort.as_str())
    }
}

fn codex_lane_detail(lane: &Lane, model: &str) -> String {
    let provider = codex_provider(lane);
    match lane.effort {
        Some(effort) => format!("codex/{provider} · {model} ({})", effort.as_str()),
        None => format!("codex/{provider} · {model}"),
    }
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
/// own values when the edited lane already has that provider, else Claude's
/// medium (with ultracode only ever on Claude) and codex's own default. An
/// effort never carries across providers.
pub(crate) fn initial_effort(
    current: Option<&Lane>,
    provider: ProviderId,
) -> (Option<Effort>, bool) {
    match current.filter(|lane| provider_of(lane) == Some(provider)) {
        Some(lane) => (
            lane.effort,
            lane.ultracode && provider == ProviderId::Claude,
        ),
        None if provider == ProviderId::Claude => (Some(Effort::Medium), false),
        None => (None, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::models::{Fetched, ModelEfforts};
    use onerig_core::catalog::{ModelEffort, default_models};
    use onerig_core::config::{CodexProvider, EXAMPLE, parse};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// A fetched list with no efforts, for the tests that only care about models.
    fn fetched(models: Vec<(String, String)>) -> Fetched {
        Fetched {
            models,
            efforts: ModelEfforts::new(),
        }
    }

    fn selected_text(picker: &ModelPicker) -> String {
        picker
            .view()
            .lines
            .into_iter()
            .find(|line| line.selected)
            .expect("a selected line")
            .text
    }

    fn openai_model_picker() -> ModelPicker {
        let mut picker = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        picker.handle_key(key(KeyCode::Enter)); // planner chain
        picker.handle_key(key(KeyCode::Enter)); // edit lane 0 -> harness
        picker.handle_key(key(KeyCode::Down)); // Codex
        picker.handle_key(key(KeyCode::Enter)); // provider step, OpenAI selected
        picker.handle_key(key(KeyCode::Enter)); // OpenAI model list
        picker
    }

    fn opencode_group_picker(models: Vec<(String, String)>) -> ModelPicker {
        let mut picker = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        picker.set_models(ProviderId::OpenCode, fetched(models));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter)); // worker chain
        picker.handle_key(key(KeyCode::Char('a'))); // add worker lane
        for _ in 0..3 {
            picker.handle_key(key(KeyCode::Down)); // OpenCode
        }
        picker.handle_key(key(KeyCode::Enter)); // group step
        picker
    }

    #[test]
    fn a_hermes_lane_is_labelled_hermes_and_the_picker_leaves_it_alone() {
        let cfg = parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"h\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
             [lanes.h]\nharness = \"hermes\"\nmodel = \"deepseek-v4-flash\"\n",
            false,
        )
        .unwrap();

        assert_eq!(lane_summary(&cfg, "h"), "h [hermes · deepseek-v4-flash]");

        let mut picker = ModelPicker::new(cfg.clone(), Vec::new());
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter)); // worker chain

        let action = picker.handle_key(key(KeyCode::Enter)); // edit the hermes lane

        assert_eq!(action, PickerAction::None);
        assert!(
            picker.view().lines.iter().any(|line| line
                .text
                .contains("hermes lane: edit it in the configuration file")),
            "{:?}",
            picker.view().lines
        );
    }

    #[test]
    fn freehand_cline_and_goose_lanes_are_labelled_and_the_picker_leaves_them_alone() {
        for (harness, extra, label) in [
            ("freehand", "", "w [freehand · p/m]"),
            ("cline", "", "w [cline · p/m]"),
            ("cline", "effort = \"high\"\n", "w [cline · p/m (high)]"),
            ("goose", "", "w [goose · p/m]"),
            ("goose", "effort = \"high\"\n", "w [goose · p/m (high)]"),
        ] {
            let cfg = parse(
                &format!(
                    "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"w\"]\n\n\
                     [lanes.plan]\nharness = \"claude\"\nmodel = \"sonnet\"\n\n\
                     [lanes.w]\nharness = \"{harness}\"\nmodel = \"p/m\"\n{extra}"
                ),
                false,
            )
            .unwrap();

            assert_eq!(lane_summary(&cfg, "w"), label);

            let mut picker = ModelPicker::new(cfg, Vec::new());
            picker.handle_key(key(KeyCode::Down));
            picker.handle_key(key(KeyCode::Down));
            picker.handle_key(key(KeyCode::Enter)); // worker chain

            assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
            let notice = format!("{harness} lane: edit it in the configuration file");
            assert!(
                picker
                    .view()
                    .lines
                    .iter()
                    .any(|line| line.text.contains(&notice)),
                "{:?}",
                picker.view().lines
            );
        }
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
        for harness in ALL_HARNESSES {
            assert!(!harness.label().is_empty());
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
    fn initial_effort_keeps_a_lane_effort_only_for_its_own_provider() {
        let cfg = parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"local\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\neffort = \"high\"\n\
             ultracode = true\n\n\
             [lanes.gpt]\nharness = \"codex\"\nprovider = \"openai\"\n\
             model = \"gpt-6.3-astra\"\neffort = \"low\"\n\n\
             [lanes.local]\nharness = \"fake\"\nscript = \"/tmp/script.json\"\n",
            true,
        )
        .unwrap();

        assert_eq!(
            initial_effort(cfg.lanes.get("plan"), ProviderId::Claude),
            (Some(Effort::High), true)
        );
        assert_eq!(
            initial_effort(cfg.lanes.get("gpt"), ProviderId::CodexOpenai),
            (Some(Effort::Low), false)
        );
        // An effort never carries across providers.
        assert_eq!(
            initial_effort(cfg.lanes.get("plan"), ProviderId::CodexOpenai),
            (None, false)
        );
        assert_eq!(
            initial_effort(cfg.lanes.get("gpt"), ProviderId::Claude),
            (Some(Effort::Medium), false)
        );
        assert_eq!(
            initial_effort(None, ProviderId::Claude),
            (Some(Effort::Medium), false)
        );
        assert_eq!(initial_effort(None, ProviderId::CodexOpenai), (None, false));
        assert_eq!(
            initial_effort(cfg.lanes.get("local"), ProviderId::Claude),
            (Some(Effort::Medium), false)
        );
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
        picker.handle_key(key(KeyCode::Enter)); // Edit pool -> ChooseHarness (OpenCode pre-selected)
        picker.handle_key(key(KeyCode::Enter)); // OpenCode gateway -> typed model entry
        assert!(picker.view().footer.contains("Type model name"));
        for c in "group/coder-next".chars() {
            picker.handle_key(key(KeyCode::Char(c)));
        }
        let PickerAction::Apply {
            config: updated, ..
        } = picker.handle_key(key(KeyCode::Enter))
        else {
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

        // Enter Planner chain, Enter index 0 -> ChooseHarness (Claude=0) -> Down Codex (1) -> ChooseGroup (OpenAI=0) -> gpt-6.3-astra (0).
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().title.contains("Planner Fail-Over"));
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().title.contains("Harness for planner lane"));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().title.contains("Codex — Provider"));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter)); // effort step
        let action = picker.handle_key(key(KeyCode::Enter)); // default

        let PickerAction::Apply {
            config: updated,
            summary,
            ..
        } = action
        else {
            panic!("expected Apply, got {action:?}");
        };
        assert!(summary.contains("OpenAI"));
        assert_eq!(
            updated.lanes[&updated.roles.planner[0]].provider,
            Some(CodexProvider::Openai)
        );
        assert_eq!(
            updated.lanes[&updated.roles.planner[0]].model.as_deref(),
            Some("gpt-6.3-astra")
        );

        // Add backup DeepSeek planner lane in the planner chain.
        picker.handle_key(key(KeyCode::Char('a')));
        picker.handle_key(key(KeyCode::Down)); // Codex
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Down)); // DeepSeek
        picker.handle_key(key(KeyCode::Enter));
        let PickerAction::Apply {
            config: with_backup,
            ..
        } = picker.handle_key(key(KeyCode::Enter))
        else {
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
        let PickerAction::Apply {
            config: reordered, ..
        } = picker.handle_key(key(KeyCode::Char(']')))
        else {
            panic!("expected reorder");
        };
        assert_eq!(reordered.roles.worker, ["deepseek", "gemini"]);

        // Add Claude worker (harness 0, model 1 -> sonnet, Enter saves medium).
        picker.handle_key(key(KeyCode::Char('a')));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter)); // effort step
        let PickerAction::Apply { config: added, .. } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected add");
        };
        assert_eq!(added.roles.worker.len(), 3);

        // Remove twice succeeds, removing last active shows inline notice instead of Apply.
        assert!(matches!(
            picker.handle_key(key(KeyCode::Char('x'))),
            PickerAction::Apply { .. }
        ));
        assert!(matches!(
            picker.handle_key(key(KeyCode::Char('x'))),
            PickerAction::Apply { .. }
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

        // Reviewer (row 1) -> chain item 0 -> ChooseHarness -> Antigravity (row 2) -> live model 0 -> ConfirmRisk.
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().title.contains("Risk"));

        let PickerAction::Apply {
            config: updated, ..
        } = picker.handle_key(key(KeyCode::Char('y')))
        else {
            panic!("expected Apply on y");
        };
        assert!(updated.lanes[&updated.roles.reviewer[0]].accept_vendor_terms_risk);
    }

    #[test]
    fn the_effort_step_names_the_model_a_claude_alias_picks() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut picker = ModelPicker::new(cfg, Vec::new());
        picker.set_models(
            ProviderId::Claude,
            Fetched {
                models: vec![
                    ("opus".into(), "Opus 5.5 · claude-opus-5-5".into()),
                    ("sonnet".into(), "Sonnet 5.5 · claude-sonnet-5-5".into()),
                ],
                efforts: ModelEfforts::new(),
            },
        );

        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        let rows: Vec<String> = picker.view().lines.iter().map(|l| l.text.clone()).collect();
        assert!(
            rows.iter()
                .any(|row| row == "opus  (Opus 5.5 · claude-opus-5-5)"),
            "{rows:?}"
        );
        picker.handle_key(key(KeyCode::Enter));
        assert!(
            picker
                .view()
                .title
                .contains("opus (Opus 5.5 · claude-opus-5-5)"),
            "{}",
            picker.view().title
        );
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
                effort: None,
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
                budget: None,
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
        assert!(picker.view().footer.contains("Enter choose effort"));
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
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().title.contains("effort"));
        let PickerAction::Apply { config: saved, .. } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected custom Apply");
        };
        assert_eq!(
            saved.lanes[&saved.roles.planner[0]].model.as_deref(),
            Some("m1")
        );

        // Back from Custom -> ChooseModel -> ChooseHarness -> RoleChain -> Roles.
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        for _ in 0..6 {
            picker.handle_key(key(KeyCode::Down));
        }
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Esc));
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Harness for planner lane"));
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Planner Fail-Over"));
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Models & Providers"));

        // Worker edit: gemini (AgyHandover) -> ChooseHarness (Agy=2 pre-selected) -> Agy model -> Tab -> Direct -> ConfirmRisk -> 'n' cancels.
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().title.contains("Worker Fail-Over"));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().title.contains("Harness for worker lane"));
        picker.handle_key(key(KeyCode::Enter)); // Agy pre-selected
        assert!(picker.view().footer.contains("mode: handover"));
        picker.handle_key(key(KeyCode::Tab));
        assert!(picker.view().footer.contains("mode: direct"));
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
        picker.handle_key(key(KeyCode::Down)); // lead
        picker.handle_key(key(KeyCode::Up)); // worker
        picker.handle_key(key(KeyCode::Char('x')));
        picker.handle_key(key(KeyCode::Down)); // lead
        picker.handle_key(key(KeyCode::Up)); // worker
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Up));
        assert!(matches!(
            picker.handle_key(shift(KeyCode::Down)),
            PickerAction::Apply { .. }
        ));
        assert!(matches!(
            picker.handle_key(shift(KeyCode::Up)),
            PickerAction::Apply { .. }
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

        // Effort step on Claude: Up/Down move, `u` toggles ultracode.
        let mut m = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        m.handle_key(key(KeyCode::Enter));
        m.handle_key(key(KeyCode::Enter));
        m.handle_key(key(KeyCode::Enter)); // Claude model list
        m.handle_key(key(KeyCode::Enter)); // effort step (medium)
        m.handle_key(key(KeyCode::Down)); // high
        m.handle_key(key(KeyCode::Up)); // medium
        m.handle_key(key(KeyCode::Down)); // high
        m.handle_key(key(KeyCode::Down)); // xhigh
        assert!(selected_text(&m).contains("xhigh"));
        m.handle_key(key(KeyCode::Char('u'))); // ultracode on
        assert!(m.view().footer.contains("ultracode: on"));
        let PickerAction::Apply {
            config: claude_saved,
            ..
        } = m.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Claude Apply");
        };
        let planner_lane = &claude_saved.lanes[&claude_saved.roles.planner[0]];
        assert_eq!(planner_lane.effort, Some(Effort::Xhigh));
        assert!(planner_lane.ultracode);

        // OpenCode harness -> dynamic group -> model -> lane summary.
        let mut oc = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        oc.set_models(
            ProviderId::OpenCode,
            Fetched {
                models: vec![("opencode-go/kimi-k3".into(), "opencode-go/kimi-k3".into())],
                efforts: ModelEfforts::new(),
            },
        );
        oc.handle_key(key(KeyCode::Down));
        oc.handle_key(key(KeyCode::Down));
        oc.handle_key(key(KeyCode::Enter)); // Worker chain
        oc.handle_key(key(KeyCode::Char('a'))); // Add worker lane
        for _ in 0..3 {
            oc.handle_key(key(KeyCode::Down)); // OpenCode (index 3)
        }
        oc.handle_key(key(KeyCode::Enter));
        assert!(oc.view().title.contains("OpenCode — Group"));
        oc.handle_key(key(KeyCode::Enter)); // group "opencode-go"
        assert!(oc.view().title.contains("opencode-go"));
        let PickerAction::Apply { config: oc_cfg, .. } = oc.handle_key(key(KeyCode::Enter)) else {
            panic!("expected OpenCode Apply");
        };
        assert_eq!(
            oc_cfg.lanes["opencode"].model.as_deref(),
            Some("opencode-go/kimi-k3")
        );
        assert!(lane_summary(&oc_cfg, "opencode").contains("opencode · opencode-go/kimi-k3"));
    }

    #[test]
    fn the_lead_row_is_reachable_and_offers_only_harnesses_that_can_lead() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut picker = ModelPicker::new(cfg, Vec::new());

        for _ in 0..3 {
            picker.handle_key(key(KeyCode::Down));
        }
        picker.handle_key(key(KeyCode::Enter));
        assert!(
            picker.view().title.contains("Lead Fail-Over Chain"),
            "{}",
            picker.view().title
        );

        picker.handle_key(key(KeyCode::Enter));
        assert!(
            picker.view().title.contains("Harness for lead lane"),
            "{}",
            picker.view().title
        );
        let view = picker.view();
        let harnesses: Vec<&str> = view.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            harnesses,
            ["Claude Code", "Codex", "OpenCode", "GitHub Copilot"]
        );
    }

    #[test]
    fn session_scope_saves_session_override_and_reset_clears_it() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut picker = ModelPicker::with_context(
            cfg.clone(),
            cfg,
            ModelLists::new(),
            ModelEfforts::new(),
            false,
            true,
            Some(vec![HarnessKind::Claude]),
        );
        assert_eq!(picker.view().title, " Models & Providers ");
        assert!(picker.view().footer.contains("s default/session"));
        assert!(!picker.view().footer.contains("r reset session"));

        picker.handle_key(key(KeyCode::Char('s')));
        assert_eq!(picker.view().title, " Models & Providers (this session) ");

        // Edit planner -> Claude -> sonnet (index 1), Enter saves medium.
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter)); // effort step
        let PickerAction::Apply { scope, config, .. } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected session Apply");
        };
        assert_eq!(scope, ModelScope::Session);
        assert_eq!(
            config.lanes[&config.roles.planner[0]].model.as_deref(),
            Some("sonnet")
        );
        assert_eq!(config.lanes["plan"].model.as_deref(), Some("opus"));
        assert_eq!(
            picker.default_config.lanes["plan"].model.as_deref(),
            Some("opus")
        );

        // Back to Roles: 'r' reset session is now offered and resets to default.
        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().footer.contains("r reset session"));
        assert_eq!(
            picker.handle_key(key(KeyCode::Char('r'))),
            PickerAction::ResetSession
        );
        assert_eq!(picker.view().title, " Models & Providers ");
    }

    #[test]
    fn installed_slice_filters_harnesses_and_falls_back_when_empty() {
        let cfg = parse(EXAMPLE, false).unwrap();
        let mut picker = ModelPicker::with_context(
            cfg.clone(),
            cfg,
            ModelLists::new(),
            ModelEfforts::new(),
            false,
            false,
            Some(vec![HarnessKind::Claude]),
        );
        assert_eq!(picker.view().title, " Models & Providers (this session) ");
        assert!(!picker.view().footer.contains("s default/session"));
        // 's' is ignored when can_edit_default is false.
        picker.handle_key(key(KeyCode::Char('s')));
        assert_eq!(picker.view().title, " Models & Providers (this session) ");

        picker.handle_key(key(KeyCode::Enter));
        picker.handle_key(key(KeyCode::Enter));
        let view = picker.view();
        let labels: Vec<&str> = view.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(labels, ["Claude Code", "Codex", "Antigravity"]);

        let fake = parse(
            "[roles]\nplanner = [\"f\"]\nreviewer = [\"f\"]\nworker = [\"f\"]\n\
             [lanes.f]\nharness = \"fake\"\nscript = \"s.json\"\n",
            true,
        )
        .unwrap();
        let mut empty = ModelPicker::with_context(
            fake.clone(),
            fake,
            ModelLists::new(),
            ModelEfforts::new(),
            false,
            true,
            Some(Vec::new()),
        );
        empty.handle_key(key(KeyCode::Enter));
        empty.handle_key(key(KeyCode::Enter));
        assert_eq!(empty.view().lines.len(), 5);
    }

    #[test]
    fn a_live_list_keeps_the_highlighted_model() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Down)); // second model
        let model = default_models(ProviderId::CodexOpenai)[1];
        assert!(selected_text(&picker).contains(model));

        picker.set_models(
            ProviderId::CodexOpenai,
            fetched(vec![
                ("new-a".into(), "new-a".into()),
                ("new-b".into(), "new-b".into()),
                (model.into(), model.into()),
            ]),
        );
        assert!(selected_text(&picker).contains(model));

        picker.handle_key(key(KeyCode::Enter)); // effort step
        let PickerAction::Apply {
            config: updated, ..
        } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        assert_eq!(
            updated.lanes[&updated.roles.planner[0]].model.as_deref(),
            Some(model)
        );
    }

    #[test]
    fn a_live_list_keeps_the_custom_row() {
        let mut picker = openai_model_picker();
        for _ in 0..default_models(ProviderId::CodexOpenai).len() {
            picker.handle_key(key(KeyCode::Down));
        }
        assert_eq!(selected_text(&picker), "[Custom model...]");

        picker.set_models(
            ProviderId::CodexOpenai,
            fetched(
                (0..10)
                    .map(|i| (format!("live-{i}"), format!("Live {i}")))
                    .collect(),
            ),
        );
        assert_eq!(selected_text(&picker), "[Custom model...]");
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(matches!(
            picker.step,
            Step::ChooseModel {
                custom: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn a_model_missing_from_the_live_list_moves_the_highlight_to_the_top() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Down));
        picker.set_models(
            ProviderId::CodexOpenai,
            fetched(vec![("only".into(), "Only".into())]),
        );

        assert!(picker.view().lines[0].selected);
        assert!(!picker.view().lines[1].selected);
    }

    #[test]
    fn another_providers_list_leaves_the_highlight_alone() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Down));
        let before = selected_text(&picker);

        picker.set_models(
            ProviderId::CodexDeepseek,
            fetched(vec![("deepseek-flash".into(), "DeepSeek".into())]),
        );
        assert_eq!(selected_text(&picker), before);
    }

    #[test]
    fn a_live_opencode_list_keeps_the_highlighted_group() {
        let mut picker = opencode_group_picker(vec![
            ("opencode-go/a".into(), "opencode-go/a".into()),
            ("zen/b".into(), "zen/b".into()),
        ]);
        assert!(picker.view().title.contains("OpenCode — Group"));

        picker.handle_key(key(KeyCode::Down)); // zen
        assert_eq!(selected_text(&picker), "zen");
        picker.set_models(
            ProviderId::OpenCode,
            fetched(vec![
                ("aaa/c".into(), "aaa/c".into()),
                ("opencode-go/a".into(), "opencode-go/a".into()),
                ("zen/b".into(), "zen/b".into()),
            ]),
        );
        assert_eq!(selected_text(&picker), "zen");

        picker.handle_key(key(KeyCode::Down)); // [Custom model...]
        assert_eq!(selected_text(&picker), "[Custom model...]");
        picker.set_models(
            ProviderId::OpenCode,
            fetched(vec![
                ("aaa/c".into(), "aaa/c".into()),
                ("opencode-go/a".into(), "opencode-go/a".into()),
                ("zen/b".into(), "zen/b".into()),
                ("zzz/d".into(), "zzz/d".into()),
            ]),
        );
        assert_eq!(selected_text(&picker), "[Custom model...]");

        // A group that disappears from the list moves the highlight to row 0.
        let mut gone = opencode_group_picker(vec![
            ("opencode-go/a".into(), "opencode-go/a".into()),
            ("zen/b".into(), "zen/b".into()),
        ]);
        gone.handle_key(key(KeyCode::Down)); // zen
        gone.set_models(
            ProviderId::OpenCode,
            fetched(vec![("other/c".into(), "other/c".into())]),
        );
        assert_eq!(selected_text(&gone), "other");
    }

    /// One lane's section of the configuration as it would be written.
    fn lane_section(config: &Config, name: &str) -> String {
        let text = onerig_core::config::to_toml(config);
        let marker = format!("[lanes.{name}]");
        let start = text.find(&marker).expect("the lane's section") + marker.len();
        let rest = &text[start..];
        rest.split("\n[").next().unwrap_or(rest).to_string()
    }

    /// The planner's Claude model list, opened on lane 0.
    fn claude_model_picker() -> ModelPicker {
        let mut picker = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        picker.handle_key(key(KeyCode::Enter)); // planner chain
        picker.handle_key(key(KeyCode::Enter)); // edit lane 0 -> harness
        picker.handle_key(key(KeyCode::Enter)); // Claude -> model list
        picker
    }

    fn view_rows(picker: &ModelPicker) -> Vec<String> {
        picker
            .view()
            .lines
            .into_iter()
            .map(|line| line.text)
            .collect()
    }

    #[test]
    fn typing_filters_the_model_list_and_enter_picks_the_match() {
        let mut picker = claude_model_picker();
        for ch in "son".chars() {
            picker.handle_key(key(KeyCode::Char(ch)));
        }
        let rows = view_rows(&picker);
        assert!(rows[0].starts_with("sonnet"), "{rows:?}");
        assert!(rows.iter().all(|row| !row.starts_with("opus")), "{rows:?}");
        assert!(
            picker.view().title.contains("filter: son"),
            "{}",
            picker.view().title
        );

        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(picker.view().title.contains("effort"));
        assert!(picker.view().title.contains("sonnet"));
        picker.handle_key(key(KeyCode::Esc));
        let all = view_rows(&picker);
        assert!(all.iter().any(|row| row.starts_with("opus")), "{all:?}");
        assert!(
            !picker.view().title.contains("filter"),
            "{}",
            picker.view().title
        );
    }

    #[test]
    fn esc_clears_the_filter_before_leaving_the_model_list_and_backspace_edits_it() {
        let mut picker = claude_model_picker();
        for ch in "zzz".chars() {
            picker.handle_key(key(KeyCode::Char(ch)));
        }
        assert_eq!(view_rows(&picker), ["[Custom model...]"]);

        picker.handle_key(key(KeyCode::Backspace));
        assert!(picker.view().title.contains("filter: zz"));
        picker.handle_key(key(KeyCode::Esc));
        assert!(
            picker.view().title.contains("Model —"),
            "{}",
            picker.view().title
        );
        assert!(!picker.view().title.contains("filter"));
        assert!(view_rows(&picker).iter().any(|row| row.starts_with("opus")));

        picker.handle_key(key(KeyCode::Esc));
        assert!(picker.view().title.contains("Harness for planner lane"));
    }

    #[test]
    fn a_filter_with_no_matches_offers_the_typed_name_as_the_custom_model() {
        let mut picker = claude_model_picker();
        for ch in "my-model".chars() {
            picker.handle_key(key(KeyCode::Char(ch)));
        }
        assert_eq!(view_rows(&picker), ["[Custom model...]"]);
        picker.handle_key(key(KeyCode::Enter));
        assert!(
            view_rows(&picker)
                .iter()
                .any(|row| row == "Model name: my-model_"),
            "{:?}",
            view_rows(&picker)
        );
        assert!(picker.view().footer.contains("Enter save"));
        picker.handle_key(key(KeyCode::Enter));
        assert!(picker.view().title.contains("effort"));
        assert!(picker.view().title.contains("my-model"));
    }

    #[test]
    fn claude_reaches_the_effort_step_and_enter_saves_the_highlighted_effort() {
        let mut picker = claude_model_picker();
        assert!(picker.view().footer.contains("Enter choose effort"));

        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(
            picker.view().title.contains("effort"),
            "{}",
            picker.view().title
        );
        assert_eq!(selected_text(&picker), "medium");
        assert!(view_rows(&picker).iter().any(|row| row == "ultracode: off"));
        assert!(picker.view().footer.contains("ultracode: off (u)"));

        picker.handle_key(key(KeyCode::Down));
        assert_eq!(selected_text(&picker), "high");
        let PickerAction::Apply {
            config: saved,
            summary,
            ..
        } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        let lane = &saved.lanes[&saved.roles.planner[0]];
        assert_eq!(lane.effort, Some(Effort::High));
        assert!(!lane.ultracode);
        assert!(lane_section(&saved, &saved.roles.planner[0]).contains("effort = \"high\""));
        assert!(summary.contains("(high)"), "{summary}");
    }

    #[test]
    fn a_codex_lane_summary_shows_a_set_effort_like_claude() {
        let cfg = parse(
            "[roles]\nplanner = [\"gpt\"]\nreviewer = [\"gpt\"]\nworker = [\"plain\"]\n\n\
             [lanes.gpt]\nharness = \"codex\"\nprovider = \"openai\"\n\
             model = \"gpt-6.3-astra\"\neffort = \"high\"\n\n\
             [lanes.plain]\nharness = \"codex\"\nprovider = \"openai\"\n\
             model = \"gpt-6.3-astra\"\n",
            true,
        )
        .unwrap();

        assert_eq!(
            lane_summary(&cfg, "gpt"),
            "gpt [codex/openai · gpt-6.3-astra (high)]"
        );
        assert_eq!(
            lane_summary(&cfg, "plain"),
            "plain [codex/openai · gpt-6.3-astra]"
        );
    }

    #[test]
    fn a_codex_openai_lane_saves_default_with_no_effort_key() {
        let mut picker = openai_model_picker();
        assert!(picker.view().footer.contains("Enter choose effort"));
        picker.handle_key(key(KeyCode::Enter)); // effort step

        let PickerAction::Apply { config: saved, .. } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        let lane = &saved.lanes[&saved.roles.planner[0]];
        assert_eq!(lane.effort, None);
        assert!(
            !lane_section(&saved, &saved.roles.planner[0]).contains("effort"),
            "a default effort writes no key"
        );
    }

    #[test]
    fn a_codex_openai_level_is_saved_on_the_lane() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Enter)); // effort step
        picker.handle_key(key(KeyCode::Down)); // low

        let PickerAction::Apply { config: saved, .. } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        let lane = &saved.lanes[&saved.roles.planner[0]];
        assert_eq!(lane.effort, Some(Effort::Low));
        assert!(lane_section(&saved, &saved.roles.planner[0]).contains("effort = \"low\""));
    }

    #[test]
    fn the_codex_lead_reaches_the_effort_step_too() {
        let mut picker = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        for _ in 0..3 {
            picker.handle_key(key(KeyCode::Down));
        }
        picker.handle_key(key(KeyCode::Enter)); // lead chain
        picker.handle_key(key(KeyCode::Enter)); // edit lane -> harness
        picker.handle_key(key(KeyCode::Down)); // Codex
        picker.handle_key(key(KeyCode::Enter)); // provider step
        picker.handle_key(key(KeyCode::Enter)); // OpenAI model list
        assert_eq!(picker.handle_key(key(KeyCode::Enter)), PickerAction::None);
        assert!(
            picker.view().title.contains("effort"),
            "{}",
            picker.view().title
        );
    }

    #[test]
    fn a_known_codex_model_offers_its_default_and_levels() {
        let model = "gpt-6.3-astra";
        let mut picker = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        picker.set_models(
            ProviderId::CodexOpenai,
            Fetched {
                models: vec![(model.to_string(), "GPT-6.3 Astra".to_string())],
                efforts: ModelEfforts::from([(
                    model.to_string(),
                    ModelEffort {
                        levels: vec![Effort::Low],
                        default: Some(Effort::Low),
                    },
                )]),
            },
        );
        picker.handle_key(key(KeyCode::Enter)); // planner chain
        picker.handle_key(key(KeyCode::Enter)); // edit lane -> harness
        picker.handle_key(key(KeyCode::Down)); // Codex
        picker.handle_key(key(KeyCode::Enter)); // provider step
        picker.handle_key(key(KeyCode::Enter)); // OpenAI model list
        picker.handle_key(key(KeyCode::Enter)); // effort step

        assert_eq!(view_rows(&picker), ["default (low)", "low"]);
    }

    #[test]
    fn an_unknown_codex_model_offers_default_low_medium_high() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Enter)); // effort step
        assert_eq!(view_rows(&picker), ["default", "low", "medium", "high"]);
    }

    #[test]
    fn esc_on_the_effort_step_returns_to_the_model_row_or_the_custom_text() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Down)); // second model
        let model = default_models(ProviderId::CodexOpenai)[1];
        picker.handle_key(key(KeyCode::Enter)); // effort step
        picker.handle_key(key(KeyCode::Esc));
        assert!(selected_text(&picker).contains(model));
        assert!(picker.view().title.contains("Model —"));

        let mut custom = claude_model_picker();
        for _ in 0..default_models(ProviderId::Claude).len() {
            custom.handle_key(key(KeyCode::Down));
        }
        custom.handle_key(key(KeyCode::Enter)); // custom row
        for c in "my-model".chars() {
            custom.handle_key(key(KeyCode::Char(c)));
        }
        custom.handle_key(key(KeyCode::Enter)); // effort step
        assert!(custom.view().title.contains("effort"));
        custom.handle_key(key(KeyCode::Esc));
        assert!(
            custom
                .view()
                .lines
                .iter()
                .any(|line| line.text == "Model name: my-model_"),
            "{:?}",
            custom.view().lines
        );
    }

    #[test]
    fn down_reaches_the_ultracode_row_and_up_returns_to_the_last_effort() {
        let mut picker = claude_model_picker();
        picker.handle_key(key(KeyCode::Enter)); // effort step
        for _ in 0..10 {
            picker.handle_key(key(KeyCode::Down));
        }
        assert_eq!(selected_text(&picker), "ultracode: off");
        assert!(matches!(
            picker.handle_key(key(KeyCode::Enter)),
            PickerAction::None
        ));
        assert_eq!(selected_text(&picker), "ultracode: on");
        assert!(picker.view().footer.contains("ultracode: on"));

        picker.handle_key(key(KeyCode::Up));
        assert_eq!(selected_text(&picker), "max");
        let PickerAction::Apply { config: saved, .. } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        assert_eq!(
            saved.lanes[&saved.roles.planner[0]].effort,
            Some(Effort::Max)
        );
        assert!(saved.lanes[&saved.roles.planner[0]].ultracode);
    }

    #[test]
    fn the_ultracode_row_is_claude_only() {
        let mut claude = claude_model_picker();
        claude.handle_key(key(KeyCode::Enter)); // effort step
        assert_eq!(
            view_rows(&claude),
            ["low", "medium", "high", "xhigh", "max", "ultracode: off"]
        );

        let mut codex = openai_model_picker();
        codex.handle_key(key(KeyCode::Enter)); // effort step
        assert!(
            view_rows(&codex)
                .iter()
                .all(|row| !row.contains("ultracode")),
            "{:?}",
            view_rows(&codex)
        );
    }

    #[test]
    fn up_moves_back_on_the_model_list() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Down));
        assert!(selected_text(&picker).contains(default_models(ProviderId::CodexOpenai)[1]));

        picker.handle_key(key(KeyCode::Up));
        assert!(selected_text(&picker).contains(default_models(ProviderId::CodexOpenai)[0]));
    }

    #[test]
    fn esc_from_the_effort_step_lands_on_the_first_row_when_the_model_left_the_list() {
        let mut picker = openai_model_picker();
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Enter)); // effort step for model index 1
        picker.set_models(
            ProviderId::CodexOpenai,
            Fetched {
                models: vec![
                    ("other-a".to_string(), "other-a".to_string()),
                    ("other-b".to_string(), "other-b".to_string()),
                ],
                efforts: ModelEfforts::new(),
            },
        );
        picker.handle_key(key(KeyCode::Esc));

        let view = picker.view();
        let highlighted: Vec<&PickerLine> =
            view.lines.iter().filter(|line| line.selected).collect();
        assert_eq!(highlighted.len(), 1, "{:?}", view.lines);
        assert_eq!(highlighted[0].text, view.lines[0].text);
        assert!(highlighted[0].text.contains("other-a"));
    }

    #[test]
    fn u_toggles_ultracode_on_the_effort_step_only_for_claude() {
        let mut claude = claude_model_picker();
        claude.handle_key(key(KeyCode::Enter)); // effort step
        claude.handle_key(key(KeyCode::Char('u')));
        assert!(claude.view().footer.contains("ultracode: on (u)"));
        let PickerAction::Apply { config: saved, .. } = claude.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        assert!(saved.lanes[&saved.roles.planner[0]].ultracode);

        let mut codex = openai_model_picker();
        codex.handle_key(key(KeyCode::Enter)); // effort step
        codex.handle_key(key(KeyCode::Char('u')));
        assert!(!codex.view().footer.contains("ultracode"));
        let PickerAction::Apply { config: saved, .. } = codex.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        assert!(!saved.lanes[&saved.roles.planner[0]].ultracode);
    }

    #[test]
    fn agy_opencode_and_deepseek_save_without_an_effort_step() {
        // Agy handover worker: the model choice is the effort.
        let mut agy = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        agy.handle_key(key(KeyCode::Down));
        agy.handle_key(key(KeyCode::Down));
        agy.handle_key(key(KeyCode::Enter)); // worker chain
        agy.handle_key(key(KeyCode::Enter)); // edit gemini -> harness
        agy.handle_key(key(KeyCode::Enter)); // Agy handover -> model list
        assert!(agy.view().footer.contains("mode: handover"));
        assert!(matches!(
            agy.handle_key(key(KeyCode::Enter)),
            PickerAction::Apply { .. }
        ));

        // Codex deepseek: no effort.
        let mut deepseek = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        deepseek.handle_key(key(KeyCode::Enter));
        deepseek.handle_key(key(KeyCode::Enter));
        deepseek.handle_key(key(KeyCode::Down)); // Codex
        deepseek.handle_key(key(KeyCode::Enter)); // providers
        deepseek.handle_key(key(KeyCode::Down)); // DeepSeek
        deepseek.handle_key(key(KeyCode::Enter)); // model list
        assert!(deepseek.view().footer.contains("Enter save"));
        assert!(matches!(
            deepseek.handle_key(key(KeyCode::Enter)),
            PickerAction::Apply { .. }
        ));

        // OpenCode: no effort either.
        let mut opencode = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        opencode.set_models(
            ProviderId::OpenCode,
            fetched(vec![(
                "opencode-go/kimi-k3".into(),
                "opencode-go/kimi-k3".into(),
            )]),
        );
        opencode.handle_key(key(KeyCode::Down));
        opencode.handle_key(key(KeyCode::Down));
        opencode.handle_key(key(KeyCode::Enter)); // worker chain
        opencode.handle_key(key(KeyCode::Char('a'))); // add worker lane
        for _ in 0..3 {
            opencode.handle_key(key(KeyCode::Down)); // OpenCode
        }
        opencode.handle_key(key(KeyCode::Enter)); // group step
        opencode.handle_key(key(KeyCode::Enter)); // group
        assert!(matches!(
            opencode.handle_key(key(KeyCode::Enter)),
            PickerAction::Apply { .. }
        ));
    }

    #[test]
    fn an_effort_never_carries_across_providers() {
        // A claude lane's high effort does not follow it into codex.
        let mut to_codex = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        to_codex.handle_key(key(KeyCode::Enter));
        to_codex.handle_key(key(KeyCode::Enter));
        to_codex.handle_key(key(KeyCode::Down)); // Codex
        to_codex.handle_key(key(KeyCode::Enter)); // providers
        to_codex.handle_key(key(KeyCode::Enter)); // OpenAI models
        to_codex.handle_key(key(KeyCode::Enter)); // effort step
        assert_eq!(selected_text(&to_codex), "default");

        // A codex lane's high effort does not follow it into claude.
        let cfg = parse(
            "[roles]\nplanner = [\"gpt\"]\nreviewer = [\"gpt\"]\nworker = [\"gpt\"]\n\n\
             [lanes.gpt]\nharness = \"codex\"\nprovider = \"openai\"\n\
             model = \"gpt-6.3-astra\"\neffort = \"high\"\n",
            true,
        )
        .unwrap();
        let mut to_claude = ModelPicker::new(cfg, Vec::new());
        to_claude.handle_key(key(KeyCode::Enter));
        to_claude.handle_key(key(KeyCode::Enter)); // harness, Codex selected
        to_claude.handle_key(key(KeyCode::Up)); // Claude
        to_claude.handle_key(key(KeyCode::Enter)); // model list
        to_claude.handle_key(key(KeyCode::Enter)); // effort step
        assert_eq!(selected_text(&to_claude), "medium");
    }

    #[test]
    fn editing_the_leads_effort_splits_a_shared_lane_and_leaves_the_planner_alone() {
        let mut picker = ModelPicker::new(parse(EXAMPLE, false).unwrap(), Vec::new());
        for _ in 0..3 {
            picker.handle_key(key(KeyCode::Down));
        }
        picker.handle_key(key(KeyCode::Enter)); // lead chain
        picker.handle_key(key(KeyCode::Enter)); // edit the shared plan lane
        picker.handle_key(key(KeyCode::Enter)); // Claude
        picker.handle_key(key(KeyCode::Enter)); // model -> effort step
        picker.handle_key(key(KeyCode::Down)); // high

        let PickerAction::Apply { config: saved, .. } = picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected Apply");
        };
        assert_ne!(saved.roles.lead[0], saved.roles.planner[0]);
        let planner = &saved.lanes[&saved.roles.planner[0]];
        let lead = &saved.lanes[&saved.roles.lead[0]];
        assert_eq!(planner.effort, Some(Effort::Medium));
        assert_eq!(lead.effort, Some(Effort::High));
    }
}
