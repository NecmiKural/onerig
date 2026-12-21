//! `/model` from the phone (harness-first + fail-over chains + per-session overrides).

use onerig_core::catalog::{
    ALL_HARNESSES, CODEX_PROVIDERS, HarnessChoice, LaneSpec, ProviderId, RoleSlot, add_chain_lane,
    any_agy_risk_accepted, available_harnesses, codex_provider_by_token, effort_choices,
    harness_choice_of, harness_fits_role, move_chain_lane, opencode_groups,
    opencode_models_in_group, parse_effort, remove_chain_lane, role_lanes, set_chain_lane,
};
use onerig_core::config::{CodexProvider, Config, Effort, HarnessKind, Lane};

use super::models::{FETCHED_PROVIDERS, listed_models};
use super::picker::{ModelScope, initial_effort, lane_summary, role_chain_summary};
use super::state::CommandAction;
use super::tabs::Screen;
use crate::remote::{ChainAction, RemoteModelCmd, RemoteModelScope, RemoteModelTarget};

#[derive(Debug, Clone, Copy)]
struct ModelCtx {
    index: usize,
    scope: ModelScope,
    role: RoleSlot,
    target: RemoteModelTarget,
}

impl ModelCtx {
    fn cmd_base(self) -> String {
        target_cmd(self.scope, self.role, self.target)
    }

    fn title(self) -> String {
        target_title(self.role, self.target)
    }
}

/// Whether a lane can be changed from the phone: only a lane the picker offers,
/// so command, pi, hermes, fake and gateway lanes (and any harness added later)
/// stay screen-only.
fn is_lane_editable(lane: &Lane) -> bool {
    lane.base_url.is_none()
        && lane.provider != Some(CodexProvider::Gateway)
        && harness_choice_of(lane).is_some()
}

fn slot_editable(config: &Config, role: RoleSlot, slot: usize) -> bool {
    role_lanes(config, role)
        .get(slot)
        .and_then(|name| config.lanes.get(name))
        .is_some_and(is_lane_editable)
}

fn slot_summary(config: &Config, role: RoleSlot, slot: usize) -> String {
    role_lanes(config, role)
        .get(slot)
        .map_or_else(|| "no lane".to_string(), |name| lane_summary(config, name))
}

fn target_lane(config: &Config, role: RoleSlot, target: RemoteModelTarget) -> Option<&Lane> {
    match target {
        RemoteModelTarget::Slot(slot) => role_lanes(config, role)
            .get(slot)
            .and_then(|name| config.lanes.get(name)),
        RemoteModelTarget::Add => None,
    }
}

fn scope_meta(scope: ModelScope) -> (&'static str, &'static str) {
    match scope {
        ModelScope::Session => ("/model session", "this session"),
        ModelScope::Default => ("/model default", "default config"),
    }
}

fn scope_prefix(scope: ModelScope) -> &'static str {
    scope_meta(scope).0
}

fn scope_label(scope: ModelScope) -> &'static str {
    scope_meta(scope).1
}

fn target_cmd(scope: ModelScope, role: RoleSlot, target: RemoteModelTarget) -> String {
    let prefix = scope_prefix(scope);
    match target {
        RemoteModelTarget::Slot(slot) => format!("{prefix} {} {}", role.label(), slot + 1),
        RemoteModelTarget::Add => format!("{prefix} {} add", role.label()),
    }
}

fn target_title(role: RoleSlot, target: RemoteModelTarget) -> String {
    match target {
        RemoteModelTarget::Slot(slot) => format!("{} #{}", role.label(), slot + 1),
        RemoteModelTarget::Add => format!("{} add", role.label()),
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

fn harness_buttons(
    config: &Config,
    installed: &[HarnessKind],
    scope: ModelScope,
    role: RoleSlot,
    target: RemoteModelTarget,
) -> Vec<(String, String)> {
    let base = target_cmd(scope, role, target);
    remote_harnesses(config, installed)
        .into_iter()
        .filter(|harness| harness_fits_role(*harness, role))
        .map(|harness| {
            (
                harness.label().to_string(),
                format!("{base} {}", harness.token()),
            )
        })
        .collect()
}

fn chain_offer_content(
    config: &Config,
    scope: ModelScope,
    role: RoleSlot,
) -> (String, Vec<(String, String)>) {
    let prefix = scope_prefix(scope);
    let lanes = role_lanes(config, role);
    let mut text = format!(
        "{} fail-over chain ({}):\n",
        role.label(),
        scope_label(scope)
    );
    let mut choices = Vec::new();
    if lanes.is_empty() {
        text.push_str("(no lanes)\n");
    }
    for (i, name) in lanes.iter().enumerate() {
        text.push_str(&format!("{}. {}\n", i + 1, lane_summary(config, name)));
        choices.push((
            format!("{}. {name}", i + 1),
            format!("{prefix} {} {}", role.label(), i + 1),
        ));
    }
    choices.push((
        "+ add fallback".to_string(),
        format!("{prefix} {} add", role.label()),
    ));
    choices.push(("← roles".to_string(), prefix.to_string()));
    text.push_str("pick a lane or add a fallback:");
    (text, choices)
}

fn can_remove_slot(config: &Config, role: RoleSlot, slot: usize) -> bool {
    let lanes = role_lanes(config, role);
    if slot >= lanes.len() {
        return false;
    }
    lanes
        .iter()
        .enumerate()
        .any(|(i, name)| i != slot && !config.lanes[name].is_off())
}

fn slot_action_buttons(
    config: &Config,
    scope: ModelScope,
    role: RoleSlot,
    slot: usize,
) -> Vec<(String, String)> {
    let len = role_lanes(config, role).len();
    let base = target_cmd(scope, role, RemoteModelTarget::Slot(slot));
    let mut buttons = Vec::new();
    if slot > 0 {
        buttons.push(("↑ move up".to_string(), format!("{base} up")));
    }
    if slot + 1 < len {
        buttons.push(("↓ move down".to_string(), format!("{base} down")));
    }
    if can_remove_slot(config, role, slot) {
        buttons.push(("remove".to_string(), format!("{base} remove")));
    }
    buttons
}

fn slot_offer_prompt(editable: bool, has_actions: bool) -> &'static str {
    match (editable, has_actions) {
        (false, _) => "change its model on the screen, or reorder/remove here:",
        (true, false) => "which harness?",
        (true, true) => "which harness, or reorder/remove?",
    }
}

fn order_summary(config: &Config, role: RoleSlot) -> String {
    format!(
        "{} order: {} (from remote control)",
        role.label(),
        role_lanes(config, role).join(" → ")
    )
}

fn apply_chain_action(
    config: &mut Config,
    role: RoleSlot,
    slot: usize,
    action: ChainAction,
) -> Result<String, String> {
    match action {
        ChainAction::Up => move_chain_lane(config, role, slot, -1)
            .map(|_| order_summary(config, role))
            .ok_or_else(|| format!("{} #{} is already first", role.label(), slot + 1)),
        ChainAction::Down => move_chain_lane(config, role, slot, 1)
            .map(|_| order_summary(config, role))
            .ok_or_else(|| format!("{} #{} is already last", role.label(), slot + 1)),
        ChainAction::Remove => remove_chain_lane(config, role, slot)
            .map(|()| order_summary(config, role))
            .map_err(str::to_string),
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
    base: &str,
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
                    format!("{base} codex {sub} {model} {word}"),
                )
            }
            None => {
                let label = known_default.map_or_else(
                    || "default".to_string(),
                    |default| format!("default ({})", default.as_str()),
                );
                (label, format!("{base} codex {sub} {model} default"))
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

fn parse_direct_effort(provider: ProviderId, effort_word: &str) -> Result<Option<Effort>, String> {
    if effort_word == "default" && effort_choices(provider, None).contains(&None) {
        return Ok(None);
    }
    parse_effort(effort_word).map(Some).ok_or_else(|| {
        let choices = choice_words(&effort_choices(provider, None));
        format!("unknown effort {effort_word}; use {choices}")
    })
}

fn direct_model_desc(word: &str, model: &str, effort: Option<Effort>, ultracode: bool) -> String {
    match effort {
        Some(effort) if ultracode => format!("{word} {model} ({}, ultracode)", effort.as_str()),
        Some(effort) => format!("{word} {model} ({})", effort.as_str()),
        None => format!("{word} {model}"),
    }
}

/// The effort buttons for a harness whose model list is a plain list: each
/// level `effort_choices` gives it, and `default` when the harness may run
/// without one (Copilot). Claude always names a level.
fn effort_buttons(
    base: &str,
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
            (label, format!("{base} {word} {model} {effort}"))
        })
        .collect()
}

/// Claude's effort buttons plus its ultracode toggle. Each level's command
/// carries the `ultracode` / `no-ultracode` flag only when the pending toggle
/// differs from the lane's own, so the common choices stay short; the toggle
/// button re-offers the same question with the flag flipped.
fn claude_effort_buttons(
    base: &str,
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
        effort_buttons(base, "claude", model, ProviderId::Claude)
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
        format!("{base} claude {model} {toggle_word}"),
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
            RemoteModelCmd::Chain { scope, role } => {
                let scope = resolve_scope(scope, in_mapped_topic);
                self.remote_model_chain(index, raw, scope, role);
            }
            RemoteModelCmd::ChainEdit {
                scope,
                role,
                index: slot,
                action,
            } => {
                let scope = resolve_scope(scope, in_mapped_topic);
                self.remote_model_chain_edit(index, raw, scope, role, slot, action);
            }
            RemoteModelCmd::Harnesses {
                scope,
                role,
                target,
            } => {
                let scope = resolve_scope(scope, in_mapped_topic);
                self.remote_model_harnesses(index, raw, scope, role, target);
            }
            RemoteModelCmd::Step {
                scope,
                role,
                target,
                harness,
                args,
            } => {
                let scope = resolve_scope(scope, in_mapped_topic);
                self.remote_model_step(index, raw, scope, role, target, harness, &args);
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
        let mut text = format!("scope: {}\n", scope_label(scope));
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

    fn remote_model_chain(&mut self, index: usize, raw: &str, scope: ModelScope, role: RoleSlot) {
        self.tabs[index].append_remote_line(raw);
        self.send_role_chain_offer(index, scope, role);
    }

    fn send_role_chain_offer(&mut self, index: usize, scope: ModelScope, role: RoleSlot) {
        let config = self.scope_config(index, scope);
        let (text, choices) = chain_offer_content(&config, scope, role);
        self.send_remote_offer(index, &text, choices);
    }

    fn check_slot_in_range(
        &mut self,
        index: usize,
        raw: &str,
        config: &Config,
        scope: ModelScope,
        role: RoleSlot,
        slot: usize,
    ) -> bool {
        let len = role_lanes(config, role).len();
        if slot < len {
            return true;
        }
        let prefix = scope_prefix(scope);
        self.remote_record_and_answer(
            index,
            raw,
            &format!(
                "{} has no lane #{} (chain has {len}); {prefix} {} lists them",
                role.label(),
                slot + 1,
                role.label()
            ),
        );
        false
    }

    fn remote_model_harnesses(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        target: RemoteModelTarget,
    ) {
        let config = self.scope_config(index, scope);
        match target {
            RemoteModelTarget::Slot(slot) => {
                self.remote_model_slot(index, raw, &config, scope, role, slot);
            }
            RemoteModelTarget::Add => {
                let choices = harness_buttons(
                    &config,
                    &self.base.installed_harnesses,
                    scope,
                    role,
                    RemoteModelTarget::Add,
                );
                let next_num = role_lanes(&config, role).len() + 1;
                let text = format!(
                    "{}: add fallback lane (#{next_num})\nwhich harness?",
                    role.label()
                );
                self.remote_offer(index, raw, &text, choices);
            }
        }
    }

    fn remote_model_slot(
        &mut self,
        index: usize,
        raw: &str,
        config: &Config,
        scope: ModelScope,
        role: RoleSlot,
        slot: usize,
    ) {
        if !self.check_slot_in_range(index, raw, config, scope, role, slot) {
            return;
        }
        let summary = slot_summary(config, role, slot);
        let editable = slot_editable(config, role, slot);
        let actions = slot_action_buttons(config, scope, role, slot);
        if !editable && actions.is_empty() {
            self.remote_record_and_answer(
                index,
                raw,
                &format!(
                    "{} #{}: {summary} — change it on the screen",
                    role.label(),
                    slot + 1
                ),
            );
            return;
        }
        let mut choices = if editable {
            harness_buttons(
                config,
                &self.base.installed_harnesses,
                scope,
                role,
                RemoteModelTarget::Slot(slot),
            )
        } else {
            Vec::new()
        };
        let prompt = slot_offer_prompt(editable, !actions.is_empty());
        choices.extend(actions);
        let text = format!("{} #{}: {summary}\n{prompt}", role.label(), slot + 1);
        self.remote_offer(index, raw, &text, choices);
    }

    fn remote_model_chain_edit(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        slot: usize,
        action: ChainAction,
    ) {
        if let Some(line) = self.scope_refusal(index, scope) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        let mut copy = self.scope_config(index, scope);
        if !self.check_slot_in_range(index, raw, &copy, scope, role, slot) {
            return;
        }
        match apply_chain_action(&mut copy, role, slot, action) {
            Ok(summary) => {
                if self.commit_remote_model_change(index, raw, scope, copy, &summary) {
                    self.send_role_chain_offer(index, scope, role);
                }
            }
            Err(msg) => self.remote_record_and_answer(index, raw, &msg),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_step(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        target: RemoteModelTarget,
        harness: HarnessChoice,
        args: &[String],
    ) {
        if !harness_fits_role(harness, role) {
            let text = format!("only {} can lead", HarnessKind::lead_names());
            self.remote_record_and_answer(index, raw, &text);
            return;
        }
        let config = self.scope_config(index, scope);
        if let RemoteModelTarget::Slot(slot) = target {
            if !self.check_slot_in_range(index, raw, &config, scope, role, slot) {
                return;
            }
            if !slot_editable(&config, role, slot) {
                self.remote_record_and_answer(
                    index,
                    raw,
                    &format!(
                        "{} #{}: {} — change it on the screen",
                        role.label(),
                        slot + 1,
                        slot_summary(&config, role, slot)
                    ),
                );
                return;
            }
        }
        let ctx = ModelCtx {
            index,
            scope,
            role,
            target,
        };
        self.dispatch_model_harness(ctx, raw, &config, harness, args);
    }

    fn dispatch_model_harness(
        &mut self,
        ctx: ModelCtx,
        raw: &str,
        config: &Config,
        harness: HarnessChoice,
        args: &[String],
    ) {
        match harness {
            HarnessChoice::Claude => self.remote_model_claude(ctx, raw, args),
            HarnessChoice::Copilot => self.remote_model_copilot(ctx, raw, args),
            HarnessChoice::Codex => self.remote_model_codex(ctx, raw, args),
            HarnessChoice::Agy => self.remote_model_agy(ctx, raw, config, args),
            HarnessChoice::OpenCode => self.remote_model_opencode(ctx, raw, args),
        }
    }

    fn remote_model_claude(&mut self, ctx: ModelCtx, raw: &str, args: &[String]) {
        self.remote_model_direct(ctx, raw, args, ProviderId::Claude, "claude");
    }

    fn remote_model_copilot(&mut self, ctx: ModelCtx, raw: &str, args: &[String]) {
        self.remote_model_direct(ctx, raw, args, ProviderId::Copilot, "copilot");
    }

    /// A harness with a plain model list and an effort step, Claude and
    /// Copilot: `… <word> <model>` offers the efforts, and
    /// `… <word> <model> <effort>|default` saves. Claude adds the ultracode
    /// toggle: `… <model> <ultracode|no-ultracode>` re-offers the efforts
    /// with the toggle flipped, and `… <model> <effort>
    /// <ultracode|no-ultracode>` saves it explicitly.
    fn remote_model_direct(
        &mut self,
        ctx: ModelCtx,
        raw: &str,
        args: &[String],
        provider: ProviderId,
        word: &str,
    ) {
        let base = ctx.cmd_base();
        let models = self.listed_remote_models(ctx.index, provider);
        match args {
            [] => {
                let choices = models
                    .into_iter()
                    .map(|(id, label)| (label, format!("{base} {word} {id}")))
                    .collect();
                self.remote_offer(
                    ctx.index,
                    raw,
                    &format!("{} {word}: which model?", ctx.title()),
                    choices,
                );
            }
            [model] => {
                self.remote_model_direct_efforts(ctx, raw, &models, model, provider, word, None);
            }
            [model, second] => {
                if provider == ProviderId::Claude
                    && let Some(pending) = parse_ultracode_flag(second)
                {
                    self.remote_model_direct_efforts(
                        ctx,
                        raw,
                        &models,
                        model,
                        provider,
                        word,
                        Some(pending),
                    );
                    return;
                }
                self.remote_model_direct_save(
                    ctx, raw, &models, model, second, provider, word, None,
                );
            }
            [model, effort_word, flag] if provider == ProviderId::Claude => {
                let Some(explicit) = parse_ultracode_flag(flag) else {
                    self.remote_record_and_answer(
                        ctx.index,
                        raw,
                        &format!("unknown ultracode option {flag}; use ultracode or no-ultracode"),
                    );
                    return;
                };
                self.remote_model_direct_save(
                    ctx,
                    raw,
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
        ctx: ModelCtx,
        raw: &str,
        models: &[(String, String)],
        model: &str,
        provider: ProviderId,
        word: &str,
        pending_ultracode: Option<bool>,
    ) {
        let base = ctx.cmd_base();
        if !models.iter().any(|(id, _)| id == model) {
            self.remote_missing_model(ctx.index, raw, &format!("{base} {word}"), word, model);
            return;
        }
        let config = self.scope_config(ctx.index, ctx.scope);
        let lane = target_lane(&config, ctx.role, ctx.target);
        let (_, baseline) = initial_effort(lane, provider);
        let pending = pending_ultracode.unwrap_or(baseline);
        let (choices, text) = if provider == ProviderId::Claude {
            (
                claude_effort_buttons(&base, model, pending, baseline),
                format!(
                    "{} {word} {model}: which effort? (ultracode: {})",
                    ctx.title(),
                    if pending { "on" } else { "off" }
                ),
            )
        } else {
            (
                effort_buttons(&base, word, model, provider),
                format!("{} {word} {model}: which effort?", ctx.title()),
            )
        };
        self.remote_offer(ctx.index, raw, &text, choices);
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_direct_save(
        &mut self,
        ctx: ModelCtx,
        raw: &str,
        models: &[(String, String)],
        model: &str,
        effort_word: &str,
        provider: ProviderId,
        word: &str,
        ultracode: Option<bool>,
    ) {
        let base = ctx.cmd_base();
        if !models.iter().any(|(id, _)| id == model) {
            self.remote_missing_model(ctx.index, raw, &format!("{base} {word}"), word, model);
            return;
        }
        let effort = match parse_direct_effort(provider, effort_word) {
            Ok(effort) => effort,
            Err(message) => {
                self.remote_record_and_answer(ctx.index, raw, &message);
                return;
            }
        };
        let config = self.scope_config(ctx.index, ctx.scope);
        let lane = target_lane(&config, ctx.role, ctx.target);
        let (_, inherited_ultracode) = initial_effort(lane, provider);
        let ultracode = ultracode.unwrap_or(inherited_ultracode) && provider == ProviderId::Claude;
        let desc = direct_model_desc(word, model, effort, ultracode);
        self.remote_model_save(ctx, raw, provider, model, effort, ultracode, &desc);
    }

    fn remote_model_codex(&mut self, ctx: ModelCtx, raw: &str, args: &[String]) {
        let base = ctx.cmd_base();
        match args {
            [] => {
                let choices = CODEX_PROVIDERS
                    .iter()
                    .map(|(token, label, _)| {
                        ((*label).to_string(), format!("{base} codex {token}"))
                    })
                    .collect();
                self.remote_offer(
                    ctx.index,
                    raw,
                    &format!("{} codex: which provider?", ctx.title()),
                    choices,
                );
            }
            [sub] => {
                let Some(provider) = self.codex_provider(ctx.index, raw, sub) else {
                    return;
                };
                let choices = self
                    .listed_remote_models(ctx.index, provider)
                    .into_iter()
                    .map(|(id, label)| (label, format!("{base} codex {sub} {id}")))
                    .collect();
                self.remote_offer(
                    ctx.index,
                    raw,
                    &format!("{} codex {sub}: which model?", ctx.title()),
                    choices,
                );
            }
            [sub, model] => self.remote_codex_choose_effort(ctx, raw, &base, sub, model),
            [sub, model, word] => self.remote_codex_save(ctx, raw, &base, sub, model, word),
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
        base: &str,
        sub: &str,
        model: &str,
    ) -> Option<ProviderId> {
        let provider = self.codex_provider(index, raw, sub)?;
        let models = self.listed_remote_models(index, provider);
        if !models.iter().any(|(id, _)| id == model) {
            self.remote_missing_model(
                index,
                raw,
                &format!("{base} codex {sub}"),
                &format!("codex {sub}"),
                model,
            );
            return None;
        }
        Some(provider)
    }

    fn remote_codex_choose_effort(
        &mut self,
        ctx: ModelCtx,
        raw: &str,
        base: &str,
        sub: &str,
        model: &str,
    ) {
        let Some(provider) = self.codex_listed_model(ctx.index, raw, base, sub, model) else {
            return;
        };
        let known = self.tabs[ctx.index].chat.efforts.get(model).cloned();
        let choices = effort_choices(provider, known.as_ref());
        if choices.is_empty() {
            self.remote_model_save(
                ctx,
                raw,
                provider,
                model,
                None,
                false,
                &format!("codex/{sub} {model}"),
            );
            return;
        }
        let buttons = codex_effort_buttons(
            base,
            sub,
            model,
            &choices,
            known.as_ref().and_then(|known| known.default),
        );
        self.remote_offer(
            ctx.index,
            raw,
            &format!("{} codex {sub} {model}: which effort?", ctx.title()),
            buttons,
        );
    }

    fn remote_codex_save(
        &mut self,
        ctx: ModelCtx,
        raw: &str,
        base: &str,
        sub: &str,
        model: &str,
        word: &str,
    ) {
        let Some(provider) = self.codex_listed_model(ctx.index, raw, base, sub, model) else {
            return;
        };
        let known = self.tabs[ctx.index].chat.efforts.get(model).cloned();
        let choices = effort_choices(provider, known.as_ref());
        if choices.is_empty() {
            self.remote_record_and_answer(ctx.index, raw, "deepseek lanes have no effort");
            return;
        }
        let effort = if word == "default" {
            None
        } else {
            match parse_effort(word).filter(|effort| choices.contains(&Some(*effort))) {
                Some(effort) => Some(effort),
                None => {
                    let text = format!("{model} takes: {}", choice_words(&choices));
                    self.remote_record_and_answer(ctx.index, raw, &text);
                    return;
                }
            }
        };
        let desc = match effort {
            Some(effort) => format!("codex/{sub} {model} ({})", effort.as_str()),
            None => format!("codex/{sub} {model}"),
        };
        self.remote_model_save(ctx, raw, provider, model, effort, false, &desc);
    }

    fn remote_model_agy(&mut self, ctx: ModelCtx, raw: &str, config: &Config, args: &[String]) {
        let risk_accepted =
            any_agy_risk_accepted(&self.base.config) || any_agy_risk_accepted(config);
        let provider = if risk_accepted {
            ProviderId::AgyDirect
        } else if ctx.role == RoleSlot::Worker {
            ProviderId::AgyHandover
        } else {
            self.remote_record_and_answer(
                ctx.index,
                raw,
                "antigravity direct requires accepting vendor terms once via /model on the screen",
            );
            return;
        };
        let base = ctx.cmd_base();
        let models = self.listed_remote_models(ctx.index, provider);
        match args {
            [] => {
                let choices = models
                    .into_iter()
                    .map(|(id, label)| (label, format!("{base} antigravity {id}")))
                    .collect();
                self.remote_offer(
                    ctx.index,
                    raw,
                    &format!("{} antigravity: which model?", ctx.title()),
                    choices,
                );
            }
            [model] => {
                if !models.iter().any(|(id, _)| id == model) {
                    self.remote_missing_model(
                        ctx.index,
                        raw,
                        &format!("{base} antigravity"),
                        "antigravity",
                        model,
                    );
                    return;
                }
                self.remote_model_save(
                    ctx,
                    raw,
                    provider,
                    model,
                    None,
                    false,
                    &format!("antigravity {model}"),
                );
            }
            _ => self.remote_record_and_answer(
                ctx.index,
                raw,
                &format!("usage: {base} antigravity [<model>]"),
            ),
        }
    }

    fn remote_model_opencode(&mut self, ctx: ModelCtx, raw: &str, args: &[String]) {
        let base = ctx.cmd_base();
        let models = self.listed_remote_models(ctx.index, ProviderId::OpenCode);
        let groups = opencode_groups(&models);
        match args {
            [] => {
                let choices = groups
                    .into_iter()
                    .map(|group| (group.clone(), format!("{base} opencode {group}")))
                    .collect();
                self.remote_offer(
                    ctx.index,
                    raw,
                    &format!("{} opencode: which group?", ctx.title()),
                    choices,
                );
            }
            [arg] => self.remote_model_opencode_one(ctx, raw, &base, &models, &groups, arg),
            [group, model] => {
                self.remote_model_opencode_pair(ctx, raw, &base, &models, group, model)
            }
            _ => {}
        }
    }

    fn remote_model_opencode_one(
        &mut self,
        ctx: ModelCtx,
        raw: &str,
        base: &str,
        models: &[(String, String)],
        groups: &[String],
        arg: &str,
    ) {
        if groups.iter().any(|g| g == arg) {
            let choices = opencode_models_in_group(models, arg)
                .into_iter()
                .map(|(id, label)| (label, format!("{base} opencode {id}")))
                .collect();
            self.remote_offer(
                ctx.index,
                raw,
                &format!("{} opencode {arg}: which model?", ctx.title()),
                choices,
            );
            return;
        }
        if models.iter().any(|(id, _)| id == arg) {
            self.remote_model_save(
                ctx,
                raw,
                ProviderId::OpenCode,
                arg,
                None,
                false,
                &format!("opencode {arg}"),
            );
            return;
        }
        self.remote_missing_model(ctx.index, raw, &format!("{base} opencode"), "opencode", arg);
    }

    fn remote_model_opencode_pair(
        &mut self,
        ctx: ModelCtx,
        raw: &str,
        base: &str,
        models: &[(String, String)],
        group: &str,
        model: &str,
    ) {
        let candidate = (group != "other").then(|| format!("{group}/{model}"));
        let chosen = if models.iter().any(|(id, _)| id == model) {
            Some(model.to_string())
        } else {
            candidate.filter(|c| models.iter().any(|(id, _)| id == c))
        };
        let Some(chosen) = chosen else {
            self.remote_missing_model(
                ctx.index,
                raw,
                &format!("{base} opencode {group}"),
                &format!("opencode {group}"),
                model,
            );
            return;
        };
        self.remote_model_save(
            ctx,
            raw,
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
        ctx: ModelCtx,
        raw: &str,
        provider: ProviderId,
        model: &str,
        effort: Option<Effort>,
        ultracode: bool,
        desc: &str,
    ) {
        let mut copy = self.scope_config(ctx.index, ctx.scope);
        let spec = phone_lane_spec(provider, model, effort, ultracode);
        let summary = match ctx.target {
            RemoteModelTarget::Slot(slot) => {
                set_chain_lane(&mut copy, ctx.role, slot, spec);
                format!(
                    "{} #{}: {desc} (from remote control)",
                    ctx.role.label(),
                    slot + 1
                )
            }
            RemoteModelTarget::Add => {
                let _ = add_chain_lane(&mut copy, ctx.role, spec);
                let pos = role_lanes(&copy, ctx.role).len();
                format!(
                    "{} added #{pos}: {desc} (from remote control)",
                    ctx.role.label()
                )
            }
        };
        if self.commit_remote_model_change(ctx.index, raw, ctx.scope, copy, &summary) {
            self.send_role_chain_offer(ctx.index, ctx.scope, ctx.role);
        }
    }

    fn commit_remote_model_change(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        copy: Config,
        summary: &str,
    ) -> bool {
        if let Some(line) = self.scope_refusal(index, scope) {
            self.remote_record_and_answer(index, raw, &line);
            return false;
        }
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        let saved = match scope {
            ModelScope::Session => {
                let ok = self.tabs[index].apply_session_config(copy, summary, &self.base);
                if ok {
                    self.say_to(index, "/model reset restores the default configuration");
                }
                ok
            }
            ModelScope::Default => {
                let _ = self.handle_action_on(
                    index,
                    CommandAction::SaveConfig(copy.clone(), summary.to_string()),
                );
                let ok = self.base.config == copy;
                if ok {
                    self.say_to(index, "/config undo on the screen reverts it");
                }
                ok
            }
        };
        self.send_pushed(index, before);
        saved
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
    fn slot_editable_skips_fakes_commands_pis_gateways_and_missing_slots() {
        let cfg = config();
        assert!(slot_editable(&cfg, RoleSlot::Planner, 0));
        assert!(slot_editable(&cfg, RoleSlot::Worker, 0));
        assert!(!slot_editable(&cfg, RoleSlot::Worker, 1));
        assert!(!slot_editable(&cfg, RoleSlot::Worker, 5));
        assert!(!slot_editable(&cfg, RoleSlot::Reviewer, 0));

        let mut gateway = config();
        gateway.lanes.get_mut("w1").unwrap().base_url = Some("http://127.0.0.1:3425".into());
        assert!(!slot_editable(&gateway, RoleSlot::Worker, 0));

        let mut command = config();
        command.roles.worker = vec!["shell".into()];
        let mut lane = cfg.lanes["w1"].clone();
        lane.harness = HarnessKind::Command;
        lane.command = vec!["/opt/llm".into()];
        command.lanes.insert("shell".into(), lane);
        assert!(!slot_editable(&command, RoleSlot::Worker, 0));

        let mut hermes = config();
        hermes.roles.worker = vec!["h".into()];
        let mut lane = cfg.lanes["w1"].clone();
        lane.harness = HarnessKind::Hermes;
        hermes.lanes.insert("h".into(), lane);
        assert!(!slot_editable(&hermes, RoleSlot::Worker, 0));

        let mut empty = config();
        empty.roles.planner.clear();
        assert!(!slot_editable(&empty, RoleSlot::Planner, 0));
    }

    #[test]
    fn chain_offer_content_lists_lanes_add_and_back_for_each_scope() {
        let cfg = config();
        let (text, choices) = chain_offer_content(&cfg, ModelScope::Default, RoleSlot::Worker);
        assert!(
            text.contains("worker fail-over chain (default config):"),
            "{text}"
        );
        assert!(
            text.contains("1. w1 [opencode · opencode-go/deepseek-v4.1-flash]"),
            "{text}"
        );
        assert!(text.contains("2. w2 [fake]"), "{text}");
        assert!(text.contains("pick a lane or add a fallback:"), "{text}");
        assert_eq!(
            choices,
            [
                ("1. w1".to_string(), "/model default worker 1".to_string()),
                ("2. w2".to_string(), "/model default worker 2".to_string()),
                (
                    "+ add fallback".to_string(),
                    "/model default worker add".to_string()
                ),
                ("← roles".to_string(), "/model default".to_string()),
            ]
        );

        let (sess_text, sess_choices) =
            chain_offer_content(&cfg, ModelScope::Session, RoleSlot::Planner);
        assert!(
            sess_text.contains("planner fail-over chain (this session):"),
            "{sess_text}"
        );
        assert_eq!(
            sess_choices,
            [
                (
                    "1. plan".to_string(),
                    "/model session planner 1".to_string()
                ),
                (
                    "+ add fallback".to_string(),
                    "/model session planner add".to_string()
                ),
                ("← roles".to_string(), "/model session".to_string()),
            ]
        );

        let mut empty = config();
        empty.roles.reviewer.clear();
        let (empty_text, empty_choices) =
            chain_offer_content(&empty, ModelScope::Default, RoleSlot::Reviewer);
        assert!(empty_text.contains("(no lanes)"), "{empty_text}");
        assert_eq!(
            empty_choices,
            [
                (
                    "+ add fallback".to_string(),
                    "/model default reviewer add".to_string()
                ),
                ("← roles".to_string(), "/model default".to_string()),
            ]
        );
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
            target: RemoteModelTarget::Slot(0),
            harness: HarnessChoice::Codex,
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    fn claude_step(role: RoleSlot, args: &[&str]) -> RemoteModelCmd {
        RemoteModelCmd::Step {
            scope: RemoteModelScope::Default,
            role,
            target: RemoteModelTarget::Slot(0),
            harness: HarnessChoice::Claude,
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
    }

    fn copilot_step(args: &[&str]) -> RemoteModelCmd {
        RemoteModelCmd::Step {
            scope: RemoteModelScope::Default,
            role: RoleSlot::Worker,
            target: RemoteModelTarget::Slot(0),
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
            lines(&screen).contains("worker #1 codex openai gpt-6.3-astra: which effort?"),
            "{}",
            lines(&screen)
        );
    }

    #[test]
    fn the_codex_effort_buttons_name_each_level_and_the_default() {
        let choices = effort_choices(ProviderId::CodexOpenai, None);
        let buttons =
            codex_effort_buttons("/model default worker 1", "openai", MODEL, &choices, None);

        assert_eq!(
            buttons,
            [
                (
                    "default".to_string(),
                    format!("/model default worker 1 codex openai {MODEL} default")
                ),
                (
                    "low".to_string(),
                    format!("/model default worker 1 codex openai {MODEL} low")
                ),
                (
                    "medium".to_string(),
                    format!("/model default worker 1 codex openai {MODEL} medium")
                ),
                (
                    "high".to_string(),
                    format!("/model default worker 1 codex openai {MODEL} high")
                ),
            ]
        );
    }

    #[test]
    fn the_model_default_labels_the_codex_default_button() {
        let choices = effort_choices(ProviderId::CodexOpenai, None);

        let known = codex_effort_buttons(
            "/model default worker 1",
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
                    format!("/model default planner 1 claude sonnet {word}"),
                )
            })
            .collect();
        expected.push((
            "ultracode → on".to_string(),
            "/model default planner 1 claude sonnet ultracode".to_string(),
        ));
        assert_eq!(
            claude_effort_buttons("/model default planner 1", "sonnet", false, false),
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
            lines(&screen).contains("planner #1 claude sonnet: which effort? (ultracode: off)"),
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
        let same = claude_effort_buttons("/model default planner 1", "sonnet", false, false);
        assert_eq!(same[2].1, "/model default planner 1 claude sonnet high");
        assert_eq!(
            same[5],
            (
                "ultracode → on".to_string(),
                "/model default planner 1 claude sonnet ultracode".to_string()
            )
        );

        let on = claude_effort_buttons("/model default planner 1", "sonnet", true, false);
        assert_eq!(
            on[0].1,
            "/model default planner 1 claude sonnet low ultracode"
        );
        assert_eq!(on[5].0, "ultracode → off");
        assert_eq!(
            on[5].1,
            "/model default planner 1 claude sonnet no-ultracode"
        );

        let off = claude_effort_buttons("/model default planner 1", "sonnet", false, true);
        assert_eq!(
            off[0].1,
            "/model default planner 1 claude sonnet low no-ultracode"
        );
        assert_eq!(off[5].1, "/model default planner 1 claude sonnet ultracode");

        // Back on the lane's own state the flag drops out again.
        let back = claude_effort_buttons("/model default planner 1", "sonnet", true, true);
        assert_eq!(back[0].1, "/model default planner 1 claude sonnet low");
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
            lines(&screen).contains("planner #1 claude sonnet: which effort? (ultracode: on)"),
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
            lines(&screen).contains("planner #1: claude sonnet (max, ultracode)"),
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
            lines(&screen).contains("planner #1: claude sonnet (low)"),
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

    #[test]
    fn adding_a_claude_fallback_does_not_inherit_slot_one_ultracode() {
        let mut case = fixture(vec![]);
        model_config(&mut case);
        case.base.config.lanes.get_mut("plan").unwrap().ultracode = true;
        let mut screen = model_screen(&case);

        screen.handle_remote_model(
            0,
            "/model planner add claude sonnet",
            false,
            RemoteModelCmd::Step {
                scope: RemoteModelScope::Default,
                role: RoleSlot::Planner,
                target: RemoteModelTarget::Add,
                harness: HarnessChoice::Claude,
                args: vec!["sonnet".into()],
            },
        );
        assert!(
            lines(&screen).contains("planner add claude sonnet: which effort? (ultracode: off)"),
            "{}",
            lines(&screen)
        );

        screen.handle_remote_model(
            0,
            "/model planner add claude sonnet high",
            false,
            RemoteModelCmd::Step {
                scope: RemoteModelScope::Default,
                role: RoleSlot::Planner,
                target: RemoteModelTarget::Add,
                harness: HarnessChoice::Claude,
                args: vec!["sonnet".into(), "high".into()],
            },
        );
        let cfg = &screen.tabs[0].config;
        assert_eq!(cfg.roles.planner.len(), 2);
        assert!(cfg.lanes[&cfg.roles.planner[0]].ultracode);
        assert!(!cfg.lanes[&cfg.roles.planner[1]].ultracode);
        assert_eq!(cfg.lanes[&cfg.roles.planner[1]].effort, Some(Effort::High));
        assert!(
            lines(&screen).contains("planner added #2: claude sonnet (high)"),
            "{}",
            lines(&screen)
        );
    }

    #[test]
    fn can_remove_slot_requires_another_active_lane() {
        let cfg = config();
        assert!(!can_remove_slot(&cfg, RoleSlot::Planner, 0));
        assert!(can_remove_slot(&cfg, RoleSlot::Worker, 0));
        assert!(can_remove_slot(&cfg, RoleSlot::Worker, 1));
        assert!(!can_remove_slot(&cfg, RoleSlot::Worker, 2));

        let mut with_off = config();
        let mut off_lane = with_off.lanes["w1"].clone();
        off_lane.harness = HarnessKind::Agy;
        off_lane.mode = onerig_core::config::Mode::Off;
        with_off.lanes.insert("w2".into(), off_lane);
        assert!(!can_remove_slot(&with_off, RoleSlot::Worker, 0));
        assert!(can_remove_slot(&with_off, RoleSlot::Worker, 1));
    }

    #[test]
    fn slot_action_buttons_and_prompts_match_position() {
        let mut cfg = config();
        assert!(slot_action_buttons(&cfg, ModelScope::Default, RoleSlot::Planner, 0).is_empty());
        assert_eq!(
            slot_action_buttons(&cfg, ModelScope::Default, RoleSlot::Worker, 0),
            [
                (
                    "↓ move down".to_string(),
                    "/model default worker 1 down".to_string()
                ),
                (
                    "remove".to_string(),
                    "/model default worker 1 remove".to_string()
                ),
            ]
        );
        assert_eq!(
            slot_action_buttons(&cfg, ModelScope::Session, RoleSlot::Worker, 1),
            [
                (
                    "↑ move up".to_string(),
                    "/model session worker 2 up".to_string()
                ),
                (
                    "remove".to_string(),
                    "/model session worker 2 remove".to_string()
                ),
            ]
        );
        let w3 = cfg.lanes["w1"].clone();
        cfg.lanes.insert("w3".into(), w3);
        cfg.roles.worker.push("w3".into());
        assert_eq!(
            slot_action_buttons(&cfg, ModelScope::Default, RoleSlot::Worker, 1),
            [
                (
                    "↑ move up".to_string(),
                    "/model default worker 2 up".to_string()
                ),
                (
                    "↓ move down".to_string(),
                    "/model default worker 2 down".to_string()
                ),
                (
                    "remove".to_string(),
                    "/model default worker 2 remove".to_string()
                ),
            ]
        );
        assert_eq!(slot_offer_prompt(true, false), "which harness?");
        assert_eq!(
            slot_offer_prompt(true, true),
            "which harness, or reorder/remove?"
        );
        assert_eq!(
            slot_offer_prompt(false, true),
            "change its model on the screen, or reorder/remove here:"
        );
    }

    #[test]
    fn apply_chain_action_reorders_removes_and_refuses_edges() {
        let mut cfg = config();
        assert_eq!(
            apply_chain_action(&mut cfg, RoleSlot::Worker, 0, ChainAction::Up),
            Err("worker #1 is already first".to_string())
        );
        assert_eq!(
            apply_chain_action(&mut cfg, RoleSlot::Worker, 1, ChainAction::Down),
            Err("worker #2 is already last".to_string())
        );
        assert_eq!(
            apply_chain_action(&mut cfg, RoleSlot::Planner, 0, ChainAction::Remove),
            Err("at least one active lane must remain".to_string())
        );
        assert_eq!(
            apply_chain_action(&mut cfg, RoleSlot::Worker, 0, ChainAction::Down),
            Ok("worker order: w2 → w1 (from remote control)".to_string())
        );
        assert_eq!(cfg.roles.worker, ["w2", "w1"]);
        assert_eq!(
            apply_chain_action(&mut cfg, RoleSlot::Worker, 1, ChainAction::Up),
            Ok("worker order: w1 → w2 (from remote control)".to_string())
        );
        assert_eq!(cfg.roles.worker, ["w1", "w2"]);
        assert_eq!(
            apply_chain_action(&mut cfg, RoleSlot::Worker, 1, ChainAction::Remove),
            Ok("worker order: w1 (from remote control)".to_string())
        );
        assert_eq!(cfg.roles.worker, ["w1"]);
    }
}
