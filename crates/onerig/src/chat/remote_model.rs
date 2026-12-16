//! `/model` from the phone (harness-first + per-session overrides).

use onerig_core::catalog::{
    ALL_HARNESSES, CODEX_PROVIDERS, HarnessChoice, LaneSpec, ProviderId, RoleSlot,
    any_agy_risk_accepted, available_harnesses, codex_provider_by_token, effort_choices,
    harness_choice_of, harness_fits_role, opencode_groups, opencode_models_in_group, parse_effort,
    role_lanes, set_chain_lane,
};
use onerig_core::config::{CodexProvider, Config, Effort, HarnessKind};

use super::models::{FETCHED_PROVIDERS, listed_models};
use super::picker::{ModelScope, initial_effort, lane_summary, role_chain_summary};
use super::state::CommandAction;
use super::tabs::Screen;
use crate::remote::{RemoteModelCmd, RemoteModelScope};

/// Whether the role's first lane can be changed from the phone: only a lane
/// the picker offers, so command, pi, hermes, fake and gateway lanes (and any
/// harness added later) stay screen-only.
fn first_lane_editable(config: &Config, role: RoleSlot) -> bool {
    let Some(name) = role_lanes(config, role).first() else {
        return false;
    };
    let Some(lane) = config.lanes.get(name) else {
        return false;
    };
    lane.base_url.is_none()
        && lane.provider != Some(CodexProvider::Gateway)
        && harness_choice_of(lane).is_some()
}

fn first_lane_summary(config: &Config, role: RoleSlot) -> String {
    role_lanes(config, role)
        .first()
        .map_or_else(|| "no lane".to_string(), |name| lane_summary(config, name))
}

fn scope_prefix(scope: ModelScope) -> &'static str {
    match scope {
        ModelScope::Session => "/model session",
        ModelScope::Default => "/model default",
    }
}

fn resolve_scope(scope: RemoteModelScope, in_mapped_topic: bool) -> ModelScope {
    match scope {
        RemoteModelScope::Session => ModelScope::Session,
        RemoteModelScope::Default => ModelScope::Default,
        RemoteModelScope::Auto if in_mapped_topic => ModelScope::Session,
        RemoteModelScope::Auto => ModelScope::Default,
    }
}

fn remote_harnesses(config: &Config, installed: &[HarnessKind]) -> Vec<HarnessChoice> {
    let list = available_harnesses(config, installed);
    if list.is_empty() {
        ALL_HARNESSES.to_vec()
    } else {
        list
    }
}

fn phone_lane_spec(
    provider: ProviderId,
    model: &str,
    effort: Option<Effort>,
    ultracode: bool,
) -> LaneSpec {
    LaneSpec {
        provider,
        model: model.to_string(),
        effort,
        ultracode,
        accept_vendor_terms_risk: provider == ProviderId::AgyDirect,
    }
}

/// The codex effort buttons: `default` (with the model's own default when the
/// live list knows it), then each level the model takes.
fn codex_effort_buttons(
    prefix: &str,
    role: RoleSlot,
    sub: &str,
    model: &str,
    choices: &[Option<Effort>],
    known_default: Option<Effort>,
) -> Vec<(String, String)> {
    choices
        .iter()
        .map(|choice| match choice {
            Some(effort) => {
                let word = effort.as_str();
                (
                    word.to_string(),
                    format!("{prefix} {} codex {sub} {model} {word}", role.label()),
                )
            }
            None => {
                let label = known_default.map_or_else(
                    || "default".to_string(),
                    |default| format!("default ({})", default.as_str()),
                );
                (
                    label,
                    format!("{prefix} {} codex {sub} {model} default", role.label()),
                )
            }
        })
        .collect()
}

fn choice_words(choices: &[Option<Effort>]) -> String {
    choices
        .iter()
        .map(|choice| choice.map_or("default", |effort| effort.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `ultracode` / `no-ultracode` after a Claude effort word (or alone after
/// the model) says which way the ultracode toggle goes.
fn parse_ultracode_flag(word: &str) -> Option<bool> {
    match word {
        "ultracode" => Some(true),
        "no-ultracode" => Some(false),
        _ => None,
    }
}

/// The effort buttons for a harness whose model list is a plain list: each
/// level `effort_choices` gives it, and `default` when the harness may run
/// without one (Copilot). Claude always names a level.
fn effort_buttons(
    prefix: &str,
    role: RoleSlot,
    word: &str,
    model: &str,
    provider: ProviderId,
) -> Vec<(String, String)> {
    effort_choices(provider, None)
        .into_iter()
        .map(|choice| {
            let (label, effort) = match choice {
                Some(effort) => (effort.as_str().to_string(), effort.as_str()),
                None => ("default".to_string(), "default"),
            };
            (
                label,
                format!("{prefix} {} {word} {model} {effort}", role.label()),
            )
        })
        .collect()
}

/// Claude's effort buttons plus its ultracode toggle. Each level's command
/// carries the `ultracode` / `no-ultracode` flag only when the pending toggle
/// differs from the lane's own, so the common choices stay short; the toggle
/// button re-offers the same question with the flag flipped.
fn claude_effort_buttons(
    prefix: &str,
    role: RoleSlot,
    model: &str,
    pending_ultracode: bool,
    baseline_ultracode: bool,
) -> Vec<(String, String)> {
    let flag = if pending_ultracode == baseline_ultracode {
        String::new()
    } else if pending_ultracode {
        " ultracode".to_string()
    } else {
        " no-ultracode".to_string()
    };
    let mut buttons: Vec<(String, String)> =
        effort_buttons(prefix, role, "claude", model, ProviderId::Claude)
            .into_iter()
            .map(|(label, command)| (label, format!("{command}{flag}")))
            .collect();
    let (toggle_label, toggle_word) = if pending_ultracode {
        ("ultracode → off", "no-ultracode")
    } else {
        ("ultracode → on", "ultracode")
    };
    buttons.push((
        toggle_label.to_string(),
        format!("{prefix} {} claude {model} {toggle_word}", role.label()),
    ));
    buttons
}

impl Screen {
    pub(super) fn handle_remote_model(
        &mut self,
        index: usize,
        raw: &str,
        in_mapped_topic: bool,
        cmd: RemoteModelCmd,
    ) {
        for provider in FETCHED_PROVIDERS {
            self.fetch_provider_models(index, provider);
        }
        match cmd {
            RemoteModelCmd::Reset => self.remote_model_reset(index, raw),
            RemoteModelCmd::Roles { scope } => {
                let scope = resolve_scope(scope, in_mapped_topic);
                self.remote_model_roles(index, raw, scope);
            }
            RemoteModelCmd::Harnesses { scope, role } => {
                let scope = resolve_scope(scope, in_mapped_topic);
                self.remote_model_harnesses(index, raw, scope, role);
            }
            RemoteModelCmd::Step {
                scope,
                role,
                harness,
                args,
            } => {
                let scope = resolve_scope(scope, in_mapped_topic);
                self.remote_model_step(index, raw, scope, role, harness, &args);
            }
        }
    }

    fn scope_config(&self, index: usize, scope: ModelScope) -> Config {
        match scope {
            ModelScope::Session => self.tabs[index].config.clone(),
            ModelScope::Default => self.base.config.clone(),
        }
    }

    fn scope_refusal(&self, index: usize, scope: ModelScope) -> Option<String> {
        match scope {
            ModelScope::Session => self.remote_session_refusal(index),
            ModelScope::Default => self.remote_change_refusal(index),
        }
    }

    fn remote_session_refusal(&self, index: usize) -> Option<String> {
        if let Some(action) = self
            .tabs
            .get(index)
            .and_then(|tab| tab.chat.main_busy.clone())
        {
            return Some(format!("busy: {action} — wait or /stop it"));
        }
        if self.tabs.get(index).is_some_and(|tab| tab.chat.side_busy) {
            return Some("busy: btw — wait for its answer".to_string());
        }
        if self
            .tabs
            .get(index)
            .is_some_and(|tab| tab.chat.picker.is_some())
        {
            return Some("the model picker is open on the screen".to_string());
        }
        None
    }

    fn remote_model_reset(&mut self, index: usize, raw: &str) {
        if let Some(line) = self.remote_session_refusal(index) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        if self.tabs[index].session_models.is_none() {
            self.remote_record_and_answer(
                index,
                raw,
                "this session already uses the default configuration",
            );
            return;
        }
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        self.tabs[index].reset_session_config(&self.base.config);
        self.send_pushed(index, before);
    }

    fn remote_model_roles(&mut self, index: usize, raw: &str, scope: ModelScope) {
        let config = self.scope_config(index, scope);
        let prefix = scope_prefix(scope);
        let scope_label = match scope {
            ModelScope::Session => "this session",
            ModelScope::Default => "default config",
        };
        let mut text = format!("scope: {scope_label}\n");
        text.push_str(&format!("mode: {}\n", config.run.mode.name()));
        let mut choices = Vec::new();
        for role in RoleSlot::ALL {
            let chain = role_chain_summary(&config, role_lanes(&config, role));
            text.push_str(&format!("{}: {chain}\n", role.label()));
            choices.push((
                role.label().to_string(),
                format!("{prefix} {}", role.label()),
            ));
        }
        if scope == ModelScope::Session {
            choices.push(("default config".to_string(), "/model default".to_string()));
        }
        if self.tabs[index].session_models.is_some() {
            choices.push(("reset session".to_string(), "/model reset".to_string()));
        }
        text.push_str("change which role?");
        self.remote_offer(index, raw, &text, choices);
    }

    fn remote_model_harnesses(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
    ) {
        let config = self.scope_config(index, scope);
        if !first_lane_editable(&config, role) {
            self.remote_record_and_answer(
                index,
                raw,
                &format!(
                    "{}: {} — change it on the screen",
                    role.label(),
                    first_lane_summary(&config, role)
                ),
            );
            return;
        }
        let prefix = scope_prefix(scope);
        let choices: Vec<(String, String)> =
            remote_harnesses(&config, &self.base.installed_harnesses)
                .into_iter()
                .filter(|harness| harness_fits_role(*harness, role))
                .map(|harness| {
                    (
                        harness.label().to_string(),
                        format!("{prefix} {} {}", role.label(), harness.token()),
                    )
                })
                .collect();
        let text = format!(
            "{}: {}\nwhich harness?",
            role.label(),
            first_lane_summary(&config, role)
        );
        self.remote_offer(index, raw, &text, choices);
    }

    fn remote_model_step(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        harness: HarnessChoice,
        args: &[String],
    ) {
        if !harness_fits_role(harness, role) {
            let text = format!("only {} can lead", HarnessKind::lead_names());
            self.remote_record_and_answer(index, raw, &text);
            return;
        }
        let config = self.scope_config(index, scope);
        if !first_lane_editable(&config, role) {
            self.remote_record_and_answer(
                index,
                raw,
                &format!(
                    "{}: {} — change it on the screen",
                    role.label(),
                    first_lane_summary(&config, role)
                ),
            );
            return;
        }
        match harness {
            HarnessChoice::Claude => self.remote_model_claude(index, raw, scope, role, args),
            HarnessChoice::Copilot => self.remote_model_copilot(index, raw, scope, role, args),
            HarnessChoice::Codex => self.remote_model_codex(index, raw, scope, role, args),
            HarnessChoice::Agy => self.remote_model_agy(index, raw, scope, &config, role, args),
            HarnessChoice::OpenCode => self.remote_model_opencode(index, raw, scope, role, args),
        }
    }

    fn remote_model_claude(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        args: &[String],
    ) {
        self.remote_model_direct(index, raw, scope, role, args, ProviderId::Claude, "claude");
    }

    fn remote_model_copilot(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        args: &[String],
    ) {
        self.remote_model_direct(
            index,
            raw,
            scope,
            role,
            args,
            ProviderId::Copilot,
            "copilot",
        );
    }

    /// A harness with a plain model list and an effort step, Claude and
    /// Copilot: `… <word> <model>` offers the efforts, and
    /// `… <word> <model> <effort>|default` saves. Claude adds the ultracode
    /// toggle: `… <model> <ultracode|no-ultracode>` re-offers the efforts
    /// with the toggle flipped, and `… <model> <effort>
    /// <ultracode|no-ultracode>` saves it explicitly.
    #[allow(clippy::too_many_arguments)]
    fn remote_model_direct(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        args: &[String],
        provider: ProviderId,
        word: &str,
    ) {
        let prefix = scope_prefix(scope);
        let models = self.listed_remote_models(index, provider);
        match args {
            [] => {
                let choices = models
                    .into_iter()
                    .map(|(id, label)| (label, format!("{prefix} {} {word} {id}", role.label())))
                    .collect();
                self.remote_offer(
                    index,
                    raw,
                    &format!("{} {word}: which model?", role.label()),
                    choices,
                );
            }
            [model] => self.remote_model_direct_efforts(
                index, raw, scope, role, &models, model, provider, word, None,
            ),
            [model, second] => {
                if provider == ProviderId::Claude
                    && let Some(pending) = parse_ultracode_flag(second)
                {
                    self.remote_model_direct_efforts(
                        index,
                        raw,
                        scope,
                        role,
                        &models,
                        model,
                        provider,
                        word,
                        Some(pending),
                    );
                    return;
                }
                self.remote_model_direct_save(
                    index, raw, scope, role, &models, model, second, provider, word, None,
                );
            }
            [model, effort_word, flag] if provider == ProviderId::Claude => {
                let Some(explicit) = parse_ultracode_flag(flag) else {
                    self.remote_record_and_answer(
                        index,
                        raw,
                        &format!("unknown ultracode option {flag}; use ultracode or no-ultracode"),
                    );
                    return;
                };
                self.remote_model_direct_save(
                    index,
                    raw,
                    scope,
                    role,
                    &models,
                    model,
                    effort_word,
                    provider,
                    word,
                    Some(explicit),
                );
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_direct_efforts(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        models: &[(String, String)],
        model: &str,
        provider: ProviderId,
        word: &str,
        pending_ultracode: Option<bool>,
    ) {
        if !models.iter().any(|(id, _)| id == model) {
            let prefix = scope_prefix(scope);
            self.remote_missing_model(
                index,
                raw,
                &format!("{prefix} {} {word}", role.label()),
                word,
                model,
            );
            return;
        }
        let config = self.scope_config(index, scope);
        let first_lane = role_lanes(&config, role)
            .first()
            .and_then(|name| config.lanes.get(name));
        let (_, baseline) = initial_effort(first_lane, provider);
        let pending = pending_ultracode.unwrap_or(baseline);
        let (choices, text) = if provider == ProviderId::Claude {
            (
                claude_effort_buttons(scope_prefix(scope), role, model, pending, baseline),
                format!(
                    "{} {word} {model}: which effort? (ultracode: {})",
                    role.label(),
                    if pending { "on" } else { "off" }
                ),
            )
        } else {
            (
                effort_buttons(scope_prefix(scope), role, word, model, provider),
                format!("{} {word} {model}: which effort?", role.label()),
            )
        };
        self.remote_offer(index, raw, &text, choices);
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_direct_save(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        models: &[(String, String)],
        model: &str,
        effort_word: &str,
        provider: ProviderId,
        word: &str,
        ultracode: Option<bool>,
    ) {
        if !models.iter().any(|(id, _)| id == model) {
            let prefix = scope_prefix(scope);
            self.remote_missing_model(
                index,
                raw,
                &format!("{prefix} {} {word}", role.label()),
                word,
                model,
            );
            return;
        }
        let effort = match effort_word {
            "default" if effort_choices(provider, None).contains(&None) => None,
            other => match parse_effort(other) {
                Some(effort) => Some(effort),
                None => {
                    let choices = choice_words(&effort_choices(provider, None));
                    self.remote_record_and_answer(
                        index,
                        raw,
                        &format!("unknown effort {other}; use {choices}"),
                    );
                    return;
                }
            },
        };
        let config = self.scope_config(index, scope);
        let first_lane = role_lanes(&config, role)
            .first()
            .and_then(|name| config.lanes.get(name));
        let (_, inherited_ultracode) = initial_effort(first_lane, provider);
        let ultracode = ultracode.unwrap_or(inherited_ultracode) && provider == ProviderId::Claude;
        let desc = match effort {
            Some(effort) if ultracode => {
                format!("{word} {model} ({}, ultracode)", effort.as_str())
            }
            Some(effort) => format!("{word} {model} ({})", effort.as_str()),
            None => format!("{word} {model}"),
        };
        self.remote_model_save(
            index, raw, scope, role, provider, model, effort, ultracode, &desc,
        );
    }

    fn remote_model_codex(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        args: &[String],
    ) {
        let prefix = scope_prefix(scope);
        match args {
            [] => {
                let choices = CODEX_PROVIDERS
                    .iter()
                    .map(|(token, label, _)| {
                        (
                            (*label).to_string(),
                            format!("{prefix} {} codex {token}", role.label()),
                        )
                    })
                    .collect();
                self.remote_offer(
                    index,
                    raw,
                    &format!("{} codex: which provider?", role.label()),
                    choices,
                );
            }
            [sub] => {
                let Some(provider) = self.codex_provider(index, raw, sub) else {
                    return;
                };
                let choices = self
                    .listed_remote_models(index, provider)
                    .into_iter()
                    .map(|(id, label)| {
                        (label, format!("{prefix} {} codex {sub} {id}", role.label()))
                    })
                    .collect();
                self.remote_offer(
                    index,
                    raw,
                    &format!("{} codex {sub}: which model?", role.label()),
                    choices,
                );
            }
            [sub, model] => {
                self.remote_codex_choose_effort(index, raw, prefix, scope, role, sub, model)
            }
            [sub, model, word] => {
                self.remote_codex_save(index, raw, prefix, scope, role, sub, model, word)
            }
            _ => {}
        }
    }

    /// The provider a `codex <sub>` word names, or the answer it gets instead.
    fn codex_provider(&mut self, index: usize, raw: &str, sub: &str) -> Option<ProviderId> {
        let provider = codex_provider_by_token(sub);
        if provider.is_none() {
            self.remote_record_and_answer(
                index,
                raw,
                &format!("unknown codex provider {sub}; use openai or deepseek"),
            );
        }
        provider
    }

    /// The provider and model a `codex <sub> <model>` pair names, or the answer
    /// it gets instead when either is unknown.
    fn codex_listed_model(
        &mut self,
        index: usize,
        raw: &str,
        prefix: &str,
        role: RoleSlot,
        sub: &str,
        model: &str,
    ) -> Option<ProviderId> {
        let provider = self.codex_provider(index, raw, sub)?;
        let models = self.listed_remote_models(index, provider);
        if !models.iter().any(|(id, _)| id == model) {
            self.remote_missing_model(
                index,
                raw,
                &format!("{prefix} {} codex {sub}", role.label()),
                &format!("codex {sub}"),
                model,
            );
            return None;
        }
        Some(provider)
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_codex_choose_effort(
        &mut self,
        index: usize,
        raw: &str,
        prefix: &str,
        scope: ModelScope,
        role: RoleSlot,
        sub: &str,
        model: &str,
    ) {
        let Some(provider) = self.codex_listed_model(index, raw, prefix, role, sub, model) else {
            return;
        };
        let known = self.tabs[index].chat.efforts.get(model).cloned();
        let choices = effort_choices(provider, known.as_ref());
        if choices.is_empty() {
            self.remote_model_save(
                index,
                raw,
                scope,
                role,
                provider,
                model,
                None,
                false,
                &format!("codex/{sub} {model}"),
            );
            return;
        }
        let buttons = codex_effort_buttons(
            prefix,
            role,
            sub,
            model,
            &choices,
            known.as_ref().and_then(|known| known.default),
        );
        self.remote_offer(
            index,
            raw,
            &format!("{} codex {sub} {model}: which effort?", role.label()),
            buttons,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_codex_save(
        &mut self,
        index: usize,
        raw: &str,
        prefix: &str,
        scope: ModelScope,
        role: RoleSlot,
        sub: &str,
        model: &str,
        word: &str,
    ) {
        let Some(provider) = self.codex_listed_model(index, raw, prefix, role, sub, model) else {
            return;
        };
        let known = self.tabs[index].chat.efforts.get(model).cloned();
        let choices = effort_choices(provider, known.as_ref());
        if choices.is_empty() {
            self.remote_record_and_answer(index, raw, "deepseek lanes have no effort");
            return;
        }
        let effort = if word == "default" {
            None
        } else {
            match parse_effort(word).filter(|effort| choices.contains(&Some(*effort))) {
                Some(effort) => Some(effort),
                None => {
                    let text = format!("{model} takes: {}", choice_words(&choices));
                    self.remote_record_and_answer(index, raw, &text);
                    return;
                }
            }
        };
        let desc = match effort {
            Some(effort) => format!("codex/{sub} {model} ({})", effort.as_str()),
            None => format!("codex/{sub} {model}"),
        };
        self.remote_model_save(
            index, raw, scope, role, provider, model, effort, false, &desc,
        );
    }

    fn remote_model_agy(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        config: &Config,
        role: RoleSlot,
        args: &[String],
    ) {
        let risk_accepted =
            any_agy_risk_accepted(&self.base.config) || any_agy_risk_accepted(config);
        let provider = if risk_accepted {
            ProviderId::AgyDirect
        } else if role == RoleSlot::Worker {
            ProviderId::AgyHandover
        } else {
            self.remote_record_and_answer(
                index,
                raw,
                "antigravity direct requires accepting vendor terms once via /model on the screen",
            );
            return;
        };
        let prefix = scope_prefix(scope);
        let models = self.listed_remote_models(index, provider);
        match args {
            [] => {
                let choices = models
                    .into_iter()
                    .map(|(id, label)| {
                        (label, format!("{prefix} {} antigravity {id}", role.label()))
                    })
                    .collect();
                self.remote_offer(
                    index,
                    raw,
                    &format!("{} antigravity: which model?", role.label()),
                    choices,
                );
            }
            [model] => {
                if !models.iter().any(|(id, _)| id == model) {
                    self.remote_missing_model(
                        index,
                        raw,
                        &format!("{prefix} {} antigravity", role.label()),
                        "antigravity",
                        model,
                    );
                    return;
                }
                self.remote_model_save(
                    index,
                    raw,
                    scope,
                    role,
                    provider,
                    model,
                    None,
                    false,
                    &format!("antigravity {model}"),
                );
            }
            _ => self.remote_record_and_answer(
                index,
                raw,
                &format!("usage: {prefix} {} antigravity [<model>]", role.label()),
            ),
        }
    }

    fn remote_model_opencode(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        args: &[String],
    ) {
        let prefix = scope_prefix(scope);
        let models = self.listed_remote_models(index, ProviderId::OpenCode);
        let groups = opencode_groups(&models);
        match args {
            [] => {
                let choices = groups
                    .into_iter()
                    .map(|group| {
                        (
                            group.clone(),
                            format!("{prefix} {} opencode {group}", role.label()),
                        )
                    })
                    .collect();
                self.remote_offer(
                    index,
                    raw,
                    &format!("{} opencode: which group?", role.label()),
                    choices,
                );
            }
            [arg] => self.remote_model_opencode_one(index, raw, scope, role, &models, &groups, arg),
            [group, model] => {
                self.remote_model_opencode_pair(index, raw, scope, role, &models, group, model)
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_opencode_one(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        models: &[(String, String)],
        groups: &[String],
        arg: &str,
    ) {
        let prefix = scope_prefix(scope);
        if groups.iter().any(|g| g == arg) {
            let choices = opencode_models_in_group(models, arg)
                .into_iter()
                .map(|(id, label)| (label, format!("{prefix} {} opencode {id}", role.label())))
                .collect();
            self.remote_offer(
                index,
                raw,
                &format!("{} opencode {arg}: which model?", role.label()),
                choices,
            );
            return;
        }
        if models.iter().any(|(id, _)| id == arg) {
            self.remote_model_save(
                index,
                raw,
                scope,
                role,
                ProviderId::OpenCode,
                arg,
                None,
                false,
                &format!("opencode {arg}"),
            );
            return;
        }
        self.remote_missing_model(
            index,
            raw,
            &format!("{prefix} {} opencode", role.label()),
            "opencode",
            arg,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_opencode_pair(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        models: &[(String, String)],
        group: &str,
        model: &str,
    ) {
        let prefix = scope_prefix(scope);
        let candidate = (group != "other").then(|| format!("{group}/{model}"));
        let chosen = if models.iter().any(|(id, _)| id == model) {
            Some(model.to_string())
        } else {
            candidate.filter(|c| models.iter().any(|(id, _)| id == c))
        };
        let Some(chosen) = chosen else {
            self.remote_missing_model(
                index,
                raw,
                &format!("{prefix} {} opencode {group}", role.label()),
                &format!("opencode {group}"),
                model,
            );
            return;
        };
        self.remote_model_save(
            index,
            raw,
            scope,
            role,
            ProviderId::OpenCode,
            &chosen,
            None,
            false,
            &format!("opencode {chosen}"),
        );
    }

    fn listed_remote_models(&self, index: usize, provider: ProviderId) -> Vec<(String, String)> {
        listed_models(provider, &self.tabs[index].chat.models)
    }

    fn remote_missing_model(
        &mut self,
        index: usize,
        raw: &str,
        list_cmd: &str,
        label: &str,
        model: &str,
    ) {
        self.remote_record_and_answer(
            index,
            raw,
            &format!("no model {model} for {label}; {list_cmd} lists them"),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_save(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        provider: ProviderId,
        model: &str,
        effort: Option<Effort>,
        ultracode: bool,
        desc: &str,
    ) {
        if let Some(line) = self.scope_refusal(index, scope) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        let config = self.scope_config(index, scope);
        let mut copy = config;
        set_chain_lane(
            &mut copy,
            role,
            0,
            phone_lane_spec(provider, model, effort, ultracode),
        );
        let summary = format!("{}: {desc} (from remote control)", role.label());
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        match scope {
            ModelScope::Session => {
                if self.tabs[index].apply_session_config(copy, &summary, &self.base) {
                    self.say_to(index, "/model reset restores the default configuration");
                }
            }
            ModelScope::Default => {
                let _ =
                    self.handle_action_on(index, CommandAction::SaveConfig(copy.clone(), summary));
                if self.base.config == copy {
                    self.say_to(index, "/config undo on the screen reverts it");
                }
            }
        }
        self.send_pushed(index, before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Tab;
    use crate::chat::test_support::{Fixture, fixture};
    use onerig_core::catalog::ModelEffort;
    use onerig_core::config::parse;
    use onerig_core::session::SessionDir;

    fn config() -> Config {
        parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\nworker = [\"w1\", \"w2\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\neffort = \"high\"\n\
             ultracode = true\n\n\
             [lanes.review]\nharness = \"fake\"\nscript = \"/tmp/none.json\"\n\n\
             [lanes.w1]\nharness = \"opencode\"\nmodel = \"opencode-go/deepseek-v4.1-flash\"\n\n\
             [lanes.w2]\nharness = \"fake\"\nscript = \"/tmp/none.json\"\n",
            true,
        )
        .unwrap()
    }

    #[test]
    fn first_lane_editable_skips_fakes_commands_pis_and_gateways() {
        let cfg = config();
        assert!(first_lane_editable(&cfg, RoleSlot::Planner));
        assert!(first_lane_editable(&cfg, RoleSlot::Worker));
        assert!(!first_lane_editable(&cfg, RoleSlot::Reviewer));

        let mut gateway = config();
        gateway.lanes.get_mut("w1").unwrap().base_url = Some("http://127.0.0.1:3425".into());
        assert!(!first_lane_editable(&gateway, RoleSlot::Worker));

        let mut command = config();
        command.roles.worker = vec!["shell".into()];
        let mut lane = cfg.lanes["w1"].clone();
        lane.harness = HarnessKind::Command;
        lane.command = vec!["/opt/llm".into()];
        command.lanes.insert("shell".into(), lane);
        assert!(!first_lane_editable(&command, RoleSlot::Worker));

        let mut hermes = config();
        hermes.roles.worker = vec!["h".into()];
        let mut lane = cfg.lanes["w1"].clone();
        lane.harness = HarnessKind::Hermes;
        hermes.lanes.insert("h".into(), lane);
        assert!(!first_lane_editable(&hermes, RoleSlot::Worker));

        let mut empty = config();
        empty.roles.planner.clear();
        assert!(!first_lane_editable(&empty, RoleSlot::Planner));
    }

    #[test]
    fn resolve_scope_follows_mapped_topic_or_explicit_override() {
        assert_eq!(
            resolve_scope(RemoteModelScope::Auto, false),
            ModelScope::Default
        );
        assert_eq!(
            resolve_scope(RemoteModelScope::Auto, true),
            ModelScope::Session
        );
        assert_eq!(
            resolve_scope(RemoteModelScope::Default, true),
            ModelScope::Default
        );
        assert_eq!(
            resolve_scope(RemoteModelScope::Session, false),
            ModelScope::Session
        );
    }

    #[test]
    fn remote_harnesses_includes_installed_and_falls_back_when_empty() {
        let cfg = config();
        assert_eq!(
            remote_harnesses(&cfg, &[HarnessKind::Codex, HarnessKind::Agy]),
            [
                HarnessChoice::Claude,
                HarnessChoice::Codex,
                HarnessChoice::Agy,
                HarnessChoice::OpenCode
            ]
        );
        let fake = parse(
            "[roles]\nplanner = [\"f\"]\nreviewer = [\"f\"]\nworker = [\"f\"]\n\
             [lanes.f]\nharness = \"fake\"\nscript = \"/tmp/f.json\"\n",
            true,
        )
        .unwrap();
        assert_eq!(remote_harnesses(&fake, &[]), ALL_HARNESSES);
    }

    const MODEL: &str = "gpt-6.3-astra";

    /// A screen whose worker's first lane is an OpenAI codex lane.
    fn model_screen(case: &Fixture) -> Screen {
        let session = SessionDir::create(&case.base.main_repo, "s1").unwrap();
        let tab = Tab::new(&case.base, session, false).unwrap();
        Screen::new(case.base.clone(), vec![tab])
    }

    fn model_config(case: &mut Fixture) {
        case.base.config = parse(
            "[roles]\nplanner = [\"plan\"]\nreviewer = [\"plan\"]\nworker = [\"codex\"]\n\n\
             [lanes.plan]\nharness = \"claude\"\nmodel = \"opus\"\neffort = \"high\"\n\
             bin = \"/nonexistent/claude\"\n\n\
             [lanes.codex]\nharness = \"codex\"\nprovider = \"openai\"\nmodel = \"gpt-6.3-astra\"\n\
             bin = \"/nonexistent/codex\"\n",
            true,
        )
        .unwrap();
    }

    fn codex_step(args: &[&str]) -> RemoteModelCmd {
        RemoteModelCmd::Step {
            scope: RemoteModelScope::Default,
            role: RoleSlot::Worker,
            harness: HarnessChoice::Codex,
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    fn claude_step(role: RoleSlot, args: &[&str]) -> RemoteModelCmd {
        RemoteModelCmd::Step {
            scope: RemoteModelScope::Default,
            role,
            harness: HarnessChoice::Claude,
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    fn copilot_step(args: &[&str]) -> RemoteModelCmd {
        RemoteModelCmd::Step {
            scope: RemoteModelScope::Default,
            role: RoleSlot::Worker,
            harness: HarnessChoice::Copilot,
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    #[test]
    fn a_phone_copilot_model_saves_with_or_without_an_effort() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);

        screen.handle_remote_model(
            0,
            "/model worker copilot auto default",
            false,
            copilot_step(&["auto", "default"]),
        );
        assert_eq!(worker_lane(&screen).harness, HarnessKind::Copilot);
        assert_eq!(worker_lane(&screen).model.as_deref(), Some("auto"));
        assert_eq!(worker_lane(&screen).effort, None);
        assert!(
            lines(&screen).contains("copilot auto"),
            "{}",
            lines(&screen)
        );

        screen.handle_remote_model(
            0,
            "/model worker copilot auto high",
            false,
            copilot_step(&["auto", "high"]),
        );
        assert_eq!(worker_lane(&screen).effort, Some(Effort::High));
        assert!(
            lines(&screen).contains("copilot auto (high)"),
            "{}",
            lines(&screen)
        );
    }

    fn known_efforts(screen: &mut Screen) {
        screen.tabs[0].chat.efforts.insert(
            MODEL.to_string(),
            ModelEffort {
                levels: vec![Effort::Low, Effort::Medium, Effort::High],
                default: Some(Effort::Low),
            },
        );
    }

    fn lines(screen: &Screen) -> String {
        screen.tabs[0].chat.lines.join("\n")
    }

    fn worker_lane(screen: &Screen) -> &onerig_core::config::Lane {
        let config = &screen.tabs[0].config;
        &config.lanes[&config.roles.worker[0]]
    }

    #[test]
    fn a_codex_openai_model_offers_its_efforts() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);
        known_efforts(&mut screen);

        screen.handle_remote_model(
            0,
            "/model worker codex openai gpt-6.3-astra",
            false,
            codex_step(&["openai", MODEL]),
        );

        assert!(
            lines(&screen).contains("worker codex openai gpt-6.3-astra: which effort?"),
            "{}",
            lines(&screen)
        );
    }

    #[test]
    fn the_codex_effort_buttons_name_each_level_and_the_default() {
        let choices = effort_choices(ProviderId::CodexOpenai, None);
        let buttons = codex_effort_buttons(
            "/model default",
            RoleSlot::Worker,
            "openai",
            MODEL,
            &choices,
            None,
        );

        assert_eq!(
            buttons,
            [
                (
                    "default".to_string(),
                    format!("/model default worker codex openai {MODEL} default")
                ),
                (
                    "low".to_string(),
                    format!("/model default worker codex openai {MODEL} low")
                ),
                (
                    "medium".to_string(),
                    format!("/model default worker codex openai {MODEL} medium")
                ),
                (
                    "high".to_string(),
                    format!("/model default worker codex openai {MODEL} high")
                ),
            ]
        );
    }

    #[test]
    fn the_model_default_labels_the_codex_default_button() {
        let choices = effort_choices(ProviderId::CodexOpenai, None);

        let known = codex_effort_buttons(
            "/model default",
            RoleSlot::Worker,
            "openai",
            MODEL,
            &choices,
            Some(Effort::Low),
        );
        assert_eq!(known[0].0, "default (low)");
    }

    #[test]
    fn a_codex_level_word_saves_that_effort() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);
        known_efforts(&mut screen);

        screen.handle_remote_model(
            0,
            "/model worker codex openai gpt-6.3-astra high",
            false,
            codex_step(&["openai", MODEL, "high"]),
        );

        assert_eq!(worker_lane(&screen).effort, Some(Effort::High));
        assert!(
            lines(&screen).contains(&format!("codex/openai {MODEL} (high)")),
            "{}",
            lines(&screen)
        );
    }

    #[test]
    fn a_codex_default_word_saves_no_effort() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);
        known_efforts(&mut screen);

        screen.handle_remote_model(
            0,
            "/model worker codex openai gpt-6.3-astra default",
            false,
            codex_step(&["openai", MODEL, "default"]),
        );

        assert_eq!(worker_lane(&screen).effort, None);
    }

    #[test]
    fn a_codex_word_the_model_does_not_take_answers_with_its_choices() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);
        known_efforts(&mut screen);

        screen.handle_remote_model(
            0,
            "/model worker codex openai gpt-6.3-astra ultra",
            false,
            codex_step(&["openai", MODEL, "ultra"]),
        );

        let text = lines(&screen);
        assert!(
            text.contains(&format!("{MODEL} takes: default, low, medium, high")),
            "{text}"
        );
        assert_eq!(worker_lane(&screen).effort, None);
    }

    #[test]
    fn a_deepseek_third_word_says_deepseek_lanes_have_no_effort() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);

        screen.handle_remote_model(
            0,
            "/model worker codex deepseek deepseek-flash high",
            false,
            codex_step(&["deepseek", "deepseek-flash", "high"]),
        );

        assert!(
            lines(&screen).contains("deepseek lanes have no effort"),
            "{}",
            lines(&screen)
        );
        assert!(!lines(&screen).contains("codex/openai"));
    }

    #[test]
    fn a_deepseek_model_with_two_words_still_saves() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);

        screen.handle_remote_model(
            0,
            "/model worker codex deepseek deepseek-flash",
            false,
            codex_step(&["deepseek", "deepseek-flash"]),
        );

        let lane = worker_lane(&screen);
        assert_eq!(lane.provider, Some(CodexProvider::Deepseek));
        assert_eq!(lane.model.as_deref(), Some("deepseek-flash"));
        assert_eq!(lane.effort, None);
    }

    #[test]
    fn claude_still_offers_its_five_efforts_and_saves_one() {
        let mut expected: Vec<(String, String)> = ["low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .map(|word| {
                (
                    word.to_string(),
                    format!("/model default planner claude sonnet {word}"),
                )
            })
            .collect();
        expected.push((
            "ultracode → on".to_string(),
            "/model default planner claude sonnet ultracode".to_string(),
        ));
        assert_eq!(
            claude_effort_buttons("/model default", RoleSlot::Planner, "sonnet", false, false),
            expected
        );

        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);

        screen.handle_remote_model(
            0,
            "/model planner claude sonnet",
            false,
            claude_step(RoleSlot::Planner, &["sonnet"]),
        );
        assert!(
            lines(&screen).contains("planner claude sonnet: which effort? (ultracode: off)"),
            "{}",
            lines(&screen)
        );

        screen.handle_remote_model(
            0,
            "/model planner claude sonnet max",
            false,
            claude_step(RoleSlot::Planner, &["sonnet", "max"]),
        );
        let config = &screen.tabs[0].config;
        let lane = &config.lanes[&config.roles.planner[0]];
        assert_eq!(lane.effort, Some(Effort::Max));
    }

    #[test]
    fn claude_effort_buttons_carry_the_toggle_flag_only_when_it_moved() {
        let same =
            claude_effort_buttons("/model default", RoleSlot::Planner, "sonnet", false, false);
        assert_eq!(same[2].1, "/model default planner claude sonnet high");
        assert_eq!(
            same[5],
            (
                "ultracode → on".to_string(),
                "/model default planner claude sonnet ultracode".to_string()
            )
        );

        let on = claude_effort_buttons("/model default", RoleSlot::Planner, "sonnet", true, false);
        assert_eq!(
            on[0].1,
            "/model default planner claude sonnet low ultracode"
        );
        assert_eq!(on[5].0, "ultracode → off");
        assert_eq!(on[5].1, "/model default planner claude sonnet no-ultracode");

        let off = claude_effort_buttons("/model default", RoleSlot::Planner, "sonnet", false, true);
        assert_eq!(
            off[0].1,
            "/model default planner claude sonnet low no-ultracode"
        );
        assert_eq!(off[5].1, "/model default planner claude sonnet ultracode");

        // Back on the lane's own state the flag drops out again.
        let back = claude_effort_buttons("/model default", RoleSlot::Planner, "sonnet", true, true);
        assert_eq!(back[0].1, "/model default planner claude sonnet low");
        assert_eq!(back[5].0, "ultracode → off");
    }

    #[test]
    fn claude_ultracode_toggles_and_saves_explicitly_from_the_phone() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        let mut screen = model_screen(&case);

        // The toggle re-offers the efforts and does not save on its own.
        screen.handle_remote_model(
            0,
            "/model planner claude sonnet ultracode",
            false,
            claude_step(RoleSlot::Planner, &["sonnet", "ultracode"]),
        );
        assert!(
            lines(&screen).contains("planner claude sonnet: which effort? (ultracode: on)"),
            "{}",
            lines(&screen)
        );
        let config = &screen.tabs[0].config;
        let lane = &config.lanes[&config.roles.planner[0]];
        assert_eq!(lane.effort, Some(Effort::High));
        assert!(!lane.ultracode);

        // An effort with the flag saves both.
        screen.handle_remote_model(
            0,
            "/model planner claude sonnet max ultracode",
            false,
            claude_step(RoleSlot::Planner, &["sonnet", "max", "ultracode"]),
        );
        let config = &screen.tabs[0].config;
        let lane = &config.lanes[&config.roles.planner[0]];
        assert_eq!(lane.effort, Some(Effort::Max));
        assert!(lane.ultracode);
        assert!(
            lines(&screen).contains("planner: claude sonnet (max, ultracode)"),
            "{}",
            lines(&screen)
        );

        // A plain effort word keeps the lane's ultracode.
        screen.handle_remote_model(
            0,
            "/model planner claude sonnet high",
            false,
            claude_step(RoleSlot::Planner, &["sonnet", "high"]),
        );
        let config = &screen.tabs[0].config;
        let lane = &config.lanes[&config.roles.planner[0]];
        assert_eq!(lane.effort, Some(Effort::High));
        assert!(lane.ultracode);

        // `no-ultracode` saves the toggle off.
        screen.handle_remote_model(
            0,
            "/model planner claude sonnet low no-ultracode",
            false,
            claude_step(RoleSlot::Planner, &["sonnet", "low", "no-ultracode"]),
        );
        let config = &screen.tabs[0].config;
        let lane = &config.lanes[&config.roles.planner[0]];
        assert_eq!(lane.effort, Some(Effort::Low));
        assert!(!lane.ultracode);
        assert!(
            lines(&screen).contains("planner: claude sonnet (low)"),
            "{}",
            lines(&screen)
        );

        // A third word that is not a toggle flag is refused, not ignored.
        screen.handle_remote_model(
            0,
            "/model planner claude sonnet high maybe",
            false,
            claude_step(RoleSlot::Planner, &["sonnet", "high", "maybe"]),
        );
        assert!(
            lines(&screen).contains("unknown ultracode option maybe"),
            "{}",
            lines(&screen)
        );
    }
}
