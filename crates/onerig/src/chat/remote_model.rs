//! `/model` from the phone (harness-first + per-session overrides).

use onerig_core::catalog::{
    ALL_EFFORTS, ALL_HARNESSES, CODEX_PROVIDERS, HarnessChoice, LaneSpec, ProviderId, RoleSlot,
    any_agy_risk_accepted, available_harnesses, codex_provider_by_token, harness_choice_of,
    harness_fits_role, opencode_groups, opencode_models_in_group, parse_effort, role_lanes,
    set_chain_lane,
};
use onerig_core::config::{CodexProvider, Config, Effort, HarnessKind};

use super::models::listed_models;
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

fn phone_lane_spec(provider: ProviderId, model: &str, effort: Effort, ultracode: bool) -> LaneSpec {
    LaneSpec {
        provider,
        model: model.to_string(),
        effort,
        ultracode,
        accept_vendor_terms_risk: provider == ProviderId::AgyDirect,
    }
}

impl Screen {
    pub(super) fn handle_remote_model(
        &mut self,
        index: usize,
        raw: &str,
        in_mapped_topic: bool,
        cmd: RemoteModelCmd,
    ) {
        self.fetch_harness_models(index, HarnessKind::Agy);
        self.fetch_harness_models(index, HarnessKind::OpenCode);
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
            self.remote_record_and_answer(index, raw, "only claude can lead");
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
        let prefix = scope_prefix(scope);
        let models = self.listed_remote_models(index, ProviderId::Claude);
        match args {
            [] => {
                let choices = models
                    .into_iter()
                    .map(|(id, label)| (label, format!("{prefix} {} claude {id}", role.label())))
                    .collect();
                self.remote_offer(
                    index,
                    raw,
                    &format!("{} claude: which model?", role.label()),
                    choices,
                );
            }
            [model] => self.remote_model_claude_efforts(index, raw, prefix, role, &models, model),
            [model, effort_word] => {
                self.remote_model_claude_save(index, raw, scope, role, &models, model, effort_word)
            }
            _ => {}
        }
    }

    fn remote_model_claude_efforts(
        &mut self,
        index: usize,
        raw: &str,
        prefix: &str,
        role: RoleSlot,
        models: &[(String, String)],
        model: &str,
    ) {
        if !models.iter().any(|(id, _)| id == model) {
            self.remote_missing_model(
                index,
                raw,
                &format!("{prefix} {} claude", role.label()),
                "claude",
                model,
            );
            return;
        }
        let choices = ALL_EFFORTS
            .iter()
            .map(|effort| {
                let e = effort.as_str();
                (
                    e.to_string(),
                    format!("{prefix} {} claude {model} {e}", role.label()),
                )
            })
            .collect();
        self.remote_offer(
            index,
            raw,
            &format!("{} claude {model}: which effort?", role.label()),
            choices,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn remote_model_claude_save(
        &mut self,
        index: usize,
        raw: &str,
        scope: ModelScope,
        role: RoleSlot,
        models: &[(String, String)],
        model: &str,
        effort_word: &str,
    ) {
        if !models.iter().any(|(id, _)| id == model) {
            let prefix = scope_prefix(scope);
            self.remote_missing_model(
                index,
                raw,
                &format!("{prefix} {} claude", role.label()),
                "claude",
                model,
            );
            return;
        }
        let Some(effort) = parse_effort(effort_word) else {
            self.remote_record_and_answer(
                index,
                raw,
                &format!("unknown effort {effort_word}; use low, medium, high, xhigh or max"),
            );
            return;
        };
        self.remote_model_save(
            index,
            raw,
            scope,
            role,
            ProviderId::Claude,
            model,
            Some(effort),
            &format!("claude {model} ({})", effort.as_str()),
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
                let Some(provider) = codex_provider_by_token(sub) else {
                    self.remote_record_and_answer(
                        index,
                        raw,
                        &format!("unknown codex provider {sub}; use openai or deepseek"),
                    );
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
                let Some(provider) = codex_provider_by_token(sub) else {
                    self.remote_record_and_answer(
                        index,
                        raw,
                        &format!("unknown codex provider {sub}; use openai or deepseek"),
                    );
                    return;
                };
                let models = self.listed_remote_models(index, provider);
                if !models.iter().any(|(id, _)| id == model) {
                    self.remote_missing_model(
                        index,
                        raw,
                        &format!("{prefix} {} codex {sub}", role.label()),
                        &format!("codex {sub}"),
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
                    &format!("codex/{sub} {model}"),
                );
            }
            _ => {}
        }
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
            &format!("opencode {chosen}"),
        );
    }

    fn listed_remote_models(&self, index: usize, provider: ProviderId) -> Vec<(String, String)> {
        let tab = &self.tabs[index];
        // OpenAI and DeepSeek lists come from `fetch_codex_models` and
        // `fetch_deepseek_models`; the phone does not gather them yet.
        listed_models(
            provider,
            &tab.chat.agy_models,
            &tab.chat.opencode_models,
            &[],
            &[],
        )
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
        effort_override: Option<Effort>,
        desc: &str,
    ) {
        if let Some(line) = self.scope_refusal(index, scope) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        let config = self.scope_config(index, scope);
        let first_lane = role_lanes(&config, role)
            .first()
            .and_then(|name| config.lanes.get(name));
        let (default_effort, ultracode) = initial_effort(first_lane);
        let effort = effort_override.unwrap_or(default_effort);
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
    use onerig_core::config::parse;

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
            ALL_HARNESSES
        );
        let fake = parse(
            "[roles]\nplanner = [\"f\"]\nreviewer = [\"f\"]\nworker = [\"f\"]\n\
             [lanes.f]\nharness = \"fake\"\nscript = \"/tmp/f.json\"\n",
            true,
        )
        .unwrap();
        assert_eq!(remote_harnesses(&fake, &[]), ALL_HARNESSES);
    }
}
