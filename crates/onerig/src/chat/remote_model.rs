//! `/model` from the phone (design 6.4): each role's chain, the providers the
//! configuration already uses and their models as buttons, and a save of the
//! role's first lane through the screen's own undoable save.

use onerig_core::catalog::{
    LaneSpec, ProviderId, RoleSlot, provider_of, role_lanes, set_chain_lane,
};
use onerig_core::config::{Config, HarnessKind, Lane};

use super::picker::{initial_effort, lane_summary, listed_models, role_chain_summary};
use super::state::CommandAction;
use super::tabs::Screen;
use crate::remote::{provider_token, role_providers};

/// The provider of the role's first lane when the phone may change that lane.
/// Command, pi, gateway and Antigravity direct lanes are screen-only.
fn phone_lane_provider(config: &Config, role: RoleSlot) -> Option<ProviderId> {
    let name = role_lanes(config, role).first()?;
    config.lanes.get(name).and_then(lane_provider)
}

fn lane_provider(lane: &Lane) -> Option<ProviderId> {
    if lane.base_url.is_some() {
        return None;
    }
    let provider = provider_of(lane)?;
    provider_token(provider).map(|_| provider)
}

/// The providers the role takes that already have a lane with no gateway.
fn offered_providers(config: &Config, role: RoleSlot) -> Vec<ProviderId> {
    let lanes: Vec<ProviderId> = config.lanes.values().filter_map(lane_provider).collect();
    role_providers(role)
        .iter()
        .copied()
        .filter(|provider| lanes.contains(provider))
        .collect()
}

/// Why the phone may not change `role`, or use `provider` for it, if it may not.
fn model_refusal(config: &Config, role: RoleSlot, provider: Option<ProviderId>) -> Option<String> {
    if phone_lane_provider(config, role).is_none() {
        return Some(format!(
            "{}: {} — change it on the screen",
            role.label(),
            first_lane_summary(config, role)
        ));
    }
    let provider = provider?;
    if offered_providers(config, role).contains(&provider) {
        return None;
    }
    Some(format!(
        "{} has no lane in the configuration; add one on the screen",
        provider_token(provider).unwrap_or_default()
    ))
}

fn first_lane_summary(config: &Config, role: RoleSlot) -> String {
    role_lanes(config, role)
        .first()
        .map_or_else(|| "no lane".to_string(), |name| lane_summary(config, name))
}

/// The lane the phone saves: effort and ultracode from the role's current first
/// lane, and never Antigravity's vendor terms (design 6.4).
fn phone_lane_spec(provider: ProviderId, model: &str, current: Option<&Lane>) -> LaneSpec {
    let (effort, ultracode) = initial_effort(current);
    LaneSpec {
        provider,
        model: model.to_string(),
        effort,
        ultracode,
        accept_vendor_terms_risk: false,
    }
}

impl Screen {
    /// `/model` in its four forms: no role, a role, a role and provider, and
    /// all three with the model to save.
    pub(super) fn handle_remote_model(
        &mut self,
        index: usize,
        raw: &str,
        role: Option<RoleSlot>,
        provider: Option<ProviderId>,
        model: Option<String>,
    ) {
        let config = self.tabs[index].config.clone();
        match (role, provider) {
            (None, _) => self.remote_model_offer(index, raw, &config),
            (Some(role), None) => self.remote_model_provider_offer(index, raw, &config, role),
            (Some(role), Some(provider)) => match model {
                None => self.remote_model_model_offer(index, raw, &config, role, provider),
                Some(model) => {
                    self.remote_model_save(index, raw, &config, role, provider, &model);
                }
            },
        }
    }

    /// No role: each role's chain, with a button for each role.
    fn remote_model_offer(&mut self, index: usize, raw: &str, config: &Config) {
        let mut text = String::new();
        let mut choices = Vec::new();
        for role in [RoleSlot::Planner, RoleSlot::Reviewer, RoleSlot::Worker] {
            let chain = role_chain_summary(config, role_lanes(config, role));
            text.push_str(&format!("{}: {chain}\n", role.label()));
            choices.push((role.label().to_string(), format!("/model {}", role.label())));
        }
        text.push_str("change which role?");
        self.remote_offer(index, raw, &text, choices);
    }

    /// A role: its first lane, and the providers the configuration already uses.
    fn remote_model_provider_offer(
        &mut self,
        index: usize,
        raw: &str,
        config: &Config,
        role: RoleSlot,
    ) {
        if let Some(line) = model_refusal(config, role, None) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        let choices: Vec<(String, String)> = offered_providers(config, role)
            .into_iter()
            .filter_map(|provider| {
                let token = provider_token(provider)?;
                Some((
                    token.to_string(),
                    format!("/model {} {token}", role.label()),
                ))
            })
            .collect();
        let text = format!(
            "{}: {}\nwhich provider?",
            role.label(),
            first_lane_summary(config, role)
        );
        self.remote_offer(index, raw, &text, choices);
    }

    /// A role and provider: its models, by the screen picker's own rule.
    fn remote_model_model_offer(
        &mut self,
        index: usize,
        raw: &str,
        config: &Config,
        role: RoleSlot,
        provider: ProviderId,
    ) {
        if let Some(line) = model_refusal(config, role, Some(provider)) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        match provider {
            ProviderId::OpenCode => self.tabs[index].fetch_models(HarnessKind::OpenCode),
            ProviderId::AgyHandover => self.tabs[index].fetch_models(HarnessKind::Agy),
            _ => {}
        }
        let token = provider_token(provider).unwrap_or_default();
        let choices: Vec<(String, String)> = {
            let tab = &self.tabs[index];
            listed_models(provider, &tab.chat.agy_models, &tab.chat.opencode_models)
                .into_iter()
                .map(|(id, label)| (label, format!("/model {} {token} {id}", role.label())))
                .collect()
        };
        let text = format!("{} {token}: which model?", role.label());
        self.remote_offer(index, raw, &text, choices);
    }

    /// A role, provider and model: the screen's own save of the first lane.
    fn remote_model_save(
        &mut self,
        index: usize,
        raw: &str,
        config: &Config,
        role: RoleSlot,
        provider: ProviderId,
        model: &str,
    ) {
        if let Some(line) = self.remote_change_refusal(index) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        if let Some(line) = model_refusal(config, role, Some(provider)) {
            self.remote_record_and_answer(index, raw, &line);
            return;
        }
        let token = provider_token(provider).unwrap_or_default();
        let models = {
            let tab = &self.tabs[index];
            listed_models(provider, &tab.chat.agy_models, &tab.chat.opencode_models)
        };
        if !models.iter().any(|(id, _)| id == model) {
            self.remote_record_and_answer(
                index,
                raw,
                &format!(
                    "no model {model} for {token}; /model {} {token} lists them",
                    role.label()
                ),
            );
            return;
        }
        let first_lane = role_lanes(config, role)
            .first()
            .and_then(|name| config.lanes.get(name));
        let mut copy = config.clone();
        set_chain_lane(
            &mut copy,
            role,
            0,
            phone_lane_spec(provider, model, first_lane),
        );
        let summary = format!("{}: {token} {model} (from remote control)", role.label());
        self.tabs[index].append_remote_line(raw);
        let before = self.tabs[index].chat.push_count;
        let _ = self.handle_action_on(index, CommandAction::SaveConfig(copy.clone(), summary));
        if self.tabs[index].config == copy {
            self.say_to(index, "/config undo on the screen reverts it");
        }
        self.send_pushed(index, before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onerig_core::config::{Effort, parse};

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
    fn phone_lane_provider_is_the_first_lane_when_the_phone_may_change_it() {
        let cfg = config();
        assert_eq!(
            phone_lane_provider(&cfg, RoleSlot::Planner),
            Some(ProviderId::Claude)
        );
        assert_eq!(
            phone_lane_provider(&cfg, RoleSlot::Worker),
            Some(ProviderId::OpenCode)
        );
        assert_eq!(phone_lane_provider(&cfg, RoleSlot::Reviewer), None);

        let mut gateway = config();
        if let Some(lane) = gateway.lanes.get_mut("w1") {
            lane.base_url = Some("http://127.0.0.1:3425".to_string());
        }
        assert_eq!(phone_lane_provider(&gateway, RoleSlot::Worker), None);

        let mut command = config();
        command.roles.worker = vec!["shell".to_string()];
        let mut lane = cfg.lanes["w1"].clone();
        lane.harness = HarnessKind::Command;
        lane.command = vec!["/opt/llm".to_string()];
        command.lanes.insert("shell".to_string(), lane);
        assert_eq!(phone_lane_provider(&command, RoleSlot::Worker), None);

        let mut direct = config();
        if let Some(lane) = direct.lanes.get_mut("w1") {
            lane.harness = HarnessKind::Agy;
            lane.mode = onerig_core::config::Mode::Direct;
        }
        assert_eq!(phone_lane_provider(&direct, RoleSlot::Worker), None);

        let mut empty = config();
        empty.roles.planner.clear();
        assert_eq!(phone_lane_provider(&empty, RoleSlot::Planner), None);
    }

    #[test]
    fn offered_providers_follow_the_roles_order_and_skip_gateways_and_fakes() {
        let cfg = config();
        assert_eq!(
            offered_providers(&cfg, RoleSlot::Worker),
            vec![ProviderId::Claude, ProviderId::OpenCode]
        );
        assert_eq!(
            offered_providers(&cfg, RoleSlot::Planner),
            vec![ProviderId::Claude, ProviderId::OpenCode]
        );
        assert_eq!(
            offered_providers(&cfg, RoleSlot::Reviewer),
            vec![ProviderId::Claude, ProviderId::OpenCode]
        );
    }

    #[test]
    fn phone_lane_spec_never_accepts_antigravity_terms_and_keeps_claude_effort() {
        let direct = phone_lane_spec(ProviderId::AgyDirect, "gemini-4-pro", None);
        assert!(!direct.accept_vendor_terms_risk);
        assert_eq!(direct.model, "gemini-4-pro");
        assert_eq!(direct.effort, Effort::Medium);
        assert!(!direct.ultracode);

        let cfg = config();
        let kept = phone_lane_spec(ProviderId::Claude, "sonnet", cfg.lanes.get("plan"));
        assert_eq!(kept.effort, Effort::High);
        assert!(kept.ultracode);
    }

    #[test]
    fn model_refusal_names_the_screen_for_lanes_the_phone_cannot_change() {
        let cfg = config();
        assert_eq!(model_refusal(&cfg, RoleSlot::Worker, None), None);
        assert_eq!(
            model_refusal(&cfg, RoleSlot::Worker, Some(ProviderId::OpenCode)),
            None
        );
        assert_eq!(
            model_refusal(&cfg, RoleSlot::Reviewer, None),
            Some("reviewer: review [fake] — change it on the screen".to_string())
        );
        assert_eq!(
            model_refusal(&cfg, RoleSlot::Worker, Some(ProviderId::CodexOpenai)),
            Some("openai has no lane in the configuration; add one on the screen".to_string())
        );

        let mut empty = config();
        empty.roles.planner.clear();
        assert_eq!(
            model_refusal(&empty, RoleSlot::Planner, None),
            Some("planner: no lane — change it on the screen".to_string())
        );
    }
}
