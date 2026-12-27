//! `/config`, `/profile` and `/mode` (design sections 1 and 2 of the profiles
//! design): configuration revisions, undo, named sets of role chains, and the
//! chat screen's work mode.

use onerig_core::config::{self, Config, HarnessKind, Profile, WorkMode};
use onerig_core::config_history;
use onerig_core::project_config;
use onerig_core::session::TranscriptEntry;
use onerig_core::settings;
use onerig_core::store::{local_time_text, write_text_atomically};

use super::Tab;
use super::picker::role_chain_summary;

/// What the screen should do after a configuration command.
pub(super) enum ConfigOutcome {
    /// The tab already said what happened.
    Handled,
    /// Save this configuration (and route it through every tab).
    Save(Config, String),
    /// The file is already written; adopt it and reload every tab.
    Reload(Config),
}

/// A project revision that differs from the approved copy, waiting for
/// `/config undo yes`.
pub(super) struct PendingUndo {
    config: Config,
    bytes: Vec<u8>,
    time: u64,
}

/// `/config history`: every kept revision, newest first.
pub(super) fn history(tab: &mut Tab) -> ConfigOutcome {
    match config_history::list(&tab.data_home, &tab.config_path) {
        Err(error) => tab
            .chat
            .push_system(&format!("cannot read config history: {error}")),
        Ok(revisions) if revisions.is_empty() => {
            tab.chat.push_system("no configuration revisions");
        }
        Ok(revisions) => {
            tab.chat.push_system("config revisions, newest first:");
            for revision in revisions {
                tab.chat.push_system(&format!(
                    "  {}  {}",
                    local_time_text(revision.time),
                    revision.summary
                ));
            }
        }
    }
    ConfigOutcome::Handled
}

/// `/config undo`: restore the newest revision, asking first for a project
/// revision that differs from the approved copy.
pub(super) fn undo(tab: &mut Tab) -> ConfigOutcome {
    let Some(revision) = newest(tab) else {
        return ConfigOutcome::Handled;
    };
    let bytes = match std::fs::read(&revision.path) {
        Ok(bytes) => bytes,
        Err(error) => {
            tab.chat.push_system(&format!(
                "cannot read config revision {}: {error}",
                revision.path.display()
            ));
            return ConfigOutcome::Handled;
        }
    };
    let config = match parse_revision(tab, &bytes) {
        Ok(config) => config,
        Err(reason) => {
            tab.chat
                .push_system(&format!("cannot restore the config revision: {reason}"));
            return ConfigOutcome::Handled;
        }
    };
    if is_project(tab) && !project_config::is_approved(&tab.data_home, &tab.launch_repo, &bytes) {
        tab.chat.push_system(&format!(
            "config revision from {}:",
            local_time_text(revision.time)
        ));
        tab.chat
            .push_lines(project_config::summary(&config, &tab.config_path));
        tab.chat.push_system(
            "this revision differs from the approved copy; reply /config undo yes to restore it",
        );
        tab.pending_undo = Some(PendingUndo {
            config,
            bytes,
            time: revision.time,
        });
        return ConfigOutcome::Handled;
    }
    restore(tab, config, bytes, revision.time)
}

/// `/config undo yes`: restore the project revision shown by `/config undo`.
pub(super) fn undo_yes(tab: &mut Tab) -> ConfigOutcome {
    let Some(pending) = tab.pending_undo.take() else {
        tab.chat
            .push_system("no configuration revision is waiting for approval");
        return ConfigOutcome::Handled;
    };
    restore(tab, pending.config, pending.bytes, pending.time)
}

/// `/profile`: the profiles, marking the one equal to `[roles]` and the mode in `base_config`.
pub(super) fn profiles(tab: &mut Tab, base_config: &Config) -> ConfigOutcome {
    if base_config.profiles.is_empty() {
        tab.chat
            .push_system("no profiles; /profile save <name> stores the current roles");
        return ConfigOutcome::Handled;
    }
    tab.chat.push_system("profiles:");
    for (name, profile) in &base_config.profiles {
        let active = profile_is_active(profile, base_config);
        let mode = profile
            .mode
            .map(|mode| format!(", mode {}", mode.name()))
            .unwrap_or_default();
        tab.chat.push_system(&format!(
            "  {name}{}: plan {}, rev {}, work {}{mode}",
            if active { " (active)" } else { "" },
            profile.roles.planner.join(","),
            profile.roles.reviewer.join(","),
            profile.roles.worker.join(",")
        ));
    }
    ConfigOutcome::Handled
}

/// Whether `profile` names the chains and mode `config` has now.
pub(super) fn profile_is_active(profile: &Profile, config: &Config) -> bool {
    let mode_matches = match profile.mode {
        Some(mode) => mode == config.run.mode,
        None => true,
    };
    profile.roles == config.roles && mode_matches
}

/// The mode line `/mode` shows, on the screen and on the phone.
pub(super) fn mode_text(tab: &Tab) -> String {
    match tab.config.run.mode {
        WorkMode::Pipeline => {
            "mode: pipeline (messages go to the planner, /go starts the run)".to_string()
        }
        WorkMode::Lead if tab.lead_lanes().is_empty() => {
            format!(
                "mode: lead, but no lane in roles.lead can lead ({} can), so messages go to the planner",
                HarnessKind::lead_names()
            )
        }
        WorkMode::Lead => {
            let lead = role_chain_summary(&tab.config, &tab.config.roles.lead);
            format!("mode: lead (lead: {lead})")
        }
    }
}

/// `/mode`: show the mode, or switch `base_config` to the one named.
pub(super) fn mode(tab: &mut Tab, base_config: &Config, wanted: Option<WorkMode>) -> ConfigOutcome {
    let Some(wanted) = wanted else {
        tab.chat.push_system(&mode_text(tab));
        tab.chat
            .push_system("switch with /mode lead or /mode pipeline");
        return ConfigOutcome::Handled;
    };
    if wanted == base_config.run.mode {
        tab.chat
            .push_system(&format!("mode is already {}", wanted.name()));
        return ConfigOutcome::Handled;
    }
    let mut config = base_config.clone();
    config.run.mode = wanted;
    ConfigOutcome::Save(config, format!("mode {}", wanted.name()))
}

/// `/yolo`: show whether the lead may run any command, or switch it.
pub(super) fn yolo_text(tab: &Tab) -> String {
    if tab.config.lead.yolo {
        "yolo: on (the lead may run any command, merge and push included)".to_string()
    } else {
        "yolo: off (the lead runs read-only git only)".to_string()
    }
}

/// `/yolo`: show the switch, or save `base_config` with the one named.
pub(super) fn yolo(tab: &mut Tab, base_config: &Config, wanted: Option<bool>) -> ConfigOutcome {
    let Some(wanted) = wanted else {
        tab.chat.push_system(&yolo_text(tab));
        tab.chat.push_system("switch with /yolo on or /yolo off");
        return ConfigOutcome::Handled;
    };
    if wanted == base_config.lead.yolo {
        tab.chat.push_system(&format!(
            "yolo is already {}",
            if wanted { "on" } else { "off" }
        ));
        return ConfigOutcome::Handled;
    }
    let mut config = base_config.clone();
    config.lead.yolo = wanted;
    ConfigOutcome::Save(
        config,
        format!("yolo {}", if wanted { "on" } else { "off" }),
    )
}

/// `/settings [<key> [<value>|default]]`: list the settings, show one or a
/// table of them (`lanes.<lane>`), or save `base_config` with one changed.
pub(super) fn settings(
    tab: &mut Tab,
    base_config: &Config,
    key: Option<&str>,
    value: Option<&str>,
) -> ConfigOutcome {
    let (Some(key), Some(value)) = (key, value) else {
        list_settings(tab, base_config, key);
        return ConfigOutcome::Handled;
    };
    match settings::change(base_config, key, value, allow_fake(tab)) {
        Ok(config) if config == *base_config => {
            tab.chat
                .push_system(&format!("{key} already has that value"));
            ConfigOutcome::Handled
        }
        Ok(config) => ConfigOutcome::Save(config, format!("{key} = {value}")),
        Err(error) => {
            tab.chat.push_system(&error);
            ConfigOutcome::Handled
        }
    }
}

/// The setting `key`, or those of the table `key`; without one, every setting
/// but the lanes'.
fn list_settings(tab: &mut Tab, base_config: &Config, key: Option<&str>) {
    let wanted = |listed: &str| match key {
        None => !listed.starts_with("lanes."),
        Some(key) => listed
            .strip_prefix(key)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.')),
    };
    let lines: Vec<String> = settings::all(base_config)
        .iter()
        .filter(|setting| wanted(&setting.key))
        .map(|setting| {
            let value = match setting.value.as_str() {
                "" => "(not set)",
                value => value,
            };
            format!("  {} = {value}  ({})", setting.key, setting.help)
        })
        .collect();
    if lines.is_empty() {
        tab.chat
            .push_system("no such setting; /settings lists them");
        return;
    }
    tab.chat.push_lines(lines);
    tab.chat
        .push_system("change one with /settings <key> <value>, or <key> default");
    if key.is_none() {
        tab.chat
            .push_system("a lane's own: /settings lanes.<lane>, or /settings lanes for all");
    }
}

/// `/profile <name>`: copy the profile's chains over `[roles]` in `base_config` and save.
pub(super) fn apply(tab: &mut Tab, base_config: &Config, name: &str) -> ConfigOutcome {
    match config::apply_profile(base_config, name) {
        Ok(config) => ConfigOutcome::Save(config, format!("profile {name}")),
        Err(error) => {
            tab.chat
                .push_system(&format!("cannot switch profile: {error}"));
            ConfigOutcome::Handled
        }
    }
}

/// `/profile save <name>`: store `base_config.roles` and the mode under `name`.
pub(super) fn save(base_config: &Config, name: &str) -> ConfigOutcome {
    let mut config = base_config.clone();
    let roles = config.roles.clone();
    let mode = Some(config.run.mode);
    config
        .profiles
        .insert(name.to_string(), config::Profile { roles, mode });
    ConfigOutcome::Save(config, format!("profile save {name}"))
}

fn newest(tab: &mut Tab) -> Option<config_history::Revision> {
    match config_history::newest(&tab.data_home, &tab.config_path) {
        Ok(Some(revision)) => Some(revision),
        Ok(None) => {
            tab.chat.push_system("nothing to undo");
            None
        }
        Err(error) => {
            tab.chat
                .push_system(&format!("cannot read config history: {error}"));
            None
        }
    }
}

fn parse_revision(tab: &Tab, bytes: &[u8]) -> Result<Config, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    config::parse(text, allow_fake(tab)).map_err(|error| error.to_string())
}

/// A test configuration may use scripted lanes; a real one never can.
fn allow_fake(tab: &Tab) -> bool {
    std::env::var_os("ONERIG_TEST").is_some()
        || tab
            .config
            .lanes
            .values()
            .any(|lane| lane.harness == config::HarnessKind::Fake)
}

/// Keeps the current file, writes the revision's bytes back verbatim, and
/// asks the screen to reload every tab.
fn restore(tab: &mut Tab, config: Config, bytes: Vec<u8>, time: u64) -> ConfigOutcome {
    if let Err(error) = config_history::keep(&tab.data_home, &tab.config_path, "undo") {
        tab.chat.push_system(&format!(
            "cannot keep the current config as a revision: {error}"
        ));
        return ConfigOutcome::Handled;
    }
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(error) => {
            tab.chat
                .push_system(&format!("cannot restore the config revision: {error}"));
            return ConfigOutcome::Handled;
        }
    };
    if let Err(error) = write_text_atomically(&tab.config_path, text) {
        tab.chat
            .push_system(&format!("cannot restore the config revision: {error}"));
        return ConfigOutcome::Handled;
    }
    if is_project(tab)
        && let Err(error) = project_config::approve(&tab.data_home, &tab.launch_repo, &bytes)
    {
        tab.chat.push_system(&format!(
            "cannot record the restored project configuration as approved: {error}"
        ));
    }
    tab.pending_undo = None;
    tab.append_record(TranscriptEntry::System {
        text: format!("restored config revision from {}", local_time_text(time)),
    });
    ConfigOutcome::Reload(config)
}

fn is_project(tab: &Tab) -> bool {
    tab.config_path == project_config::local_path(&tab.launch_repo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::test_support::{Fixture, fixture};
    use onerig_core::config::Roles;
    use onerig_core::session::SessionDir;

    struct Case {
        _tmp: tempfile::TempDir,
        tab: Tab,
    }

    fn case() -> Case {
        let Fixture { _tmp, base } = fixture(vec![]);
        let session = SessionDir::create(&base.main_repo, "s1").unwrap();
        let tab = Tab::new(&base, session, false).unwrap();
        Case { _tmp, tab }
    }

    fn text(tab: &Tab) -> String {
        std::fs::read_to_string(&tab.config_path).unwrap()
    }

    fn lines(tab: &Tab) -> String {
        tab.chat.lines.join("\n")
    }

    fn chains(reviewer: &str, worker: &str) -> config::Profile {
        config::Profile {
            roles: Roles {
                planner: vec!["plan".into()],
                reviewer: vec![reviewer.into()],
                worker: vec![worker.into()],
                lead: vec!["plan".into()],
            },
            mode: None,
        }
    }

    #[test]
    fn mode_text_speaks_for_lead_with_and_without_a_lane_that_can_lead() {
        let mut c = case();
        c.tab.config.run.mode = config::WorkMode::Lead;
        assert_eq!(
            mode_text(&c.tab),
            "mode: lead, but no lane in roles.lead can lead (claude, codex, opencode or copilot can), so \
             messages go to the planner"
        );

        let mut lane = c.tab.config.lanes["plan"].clone();
        lane.harness = config::HarnessKind::Claude;
        lane.model = Some("opus".into());
        c.tab.config.lanes.insert("chief".into(), lane);
        c.tab.config.roles.lead = vec!["chief".into()];
        let summary =
            crate::chat::picker::role_chain_summary(&c.tab.config, &c.tab.config.roles.lead);
        assert_eq!(mode_text(&c.tab), format!("mode: lead (lead: {summary})"));

        c.tab.config.run.mode = config::WorkMode::Pipeline;
        assert_eq!(
            mode_text(&c.tab),
            "mode: pipeline (messages go to the planner, /go starts the run)"
        );
    }

    #[test]
    fn a_bare_mode_shows_the_mode_and_how_to_switch() {
        let mut c = case();
        let base = c.tab.config.clone();
        let text = mode_text(&c.tab);

        assert!(matches!(
            mode(&mut c.tab, &base, None),
            ConfigOutcome::Handled
        ));

        let lines = &c.tab.chat.lines;
        assert!(
            lines[lines.len() - 2].contains(&text),
            "{:?}",
            &lines[lines.len() - 2..]
        );
        assert!(
            lines[lines.len() - 1].contains("switch with /mode lead or /mode pipeline"),
            "{:?}",
            &lines[lines.len() - 2..]
        );
    }

    #[test]
    fn the_mode_it_already_has_is_not_saved_again() {
        let mut c = case();
        let base = c.tab.config.clone();

        assert!(matches!(
            mode(&mut c.tab, &base, Some(config::WorkMode::Pipeline)),
            ConfigOutcome::Handled
        ));

        assert!(lines(&c.tab).contains("mode is already pipeline"));
    }

    #[test]
    fn a_different_mode_saves_the_base_config_with_its_summary() {
        let mut c = case();
        let mut base = c.tab.config.clone();
        base.run.mode = config::WorkMode::Lead;
        c.tab.config.run.mode = config::WorkMode::Lead;

        let ConfigOutcome::Save(saved, summary) =
            mode(&mut c.tab, &base, Some(config::WorkMode::Pipeline))
        else {
            panic!("expected a save");
        };

        assert_eq!(summary, "mode pipeline");
        assert_eq!(saved.run.mode, config::WorkMode::Pipeline);
        assert_eq!(saved.roles, base.roles);
    }

    #[test]
    fn a_bare_yolo_shows_the_switch_and_how_to_change_it() {
        let mut c = case();
        let base = c.tab.config.clone();
        assert!(base.lead.yolo);
        let text = yolo_text(&c.tab);

        assert!(matches!(
            yolo(&mut c.tab, &base, None),
            ConfigOutcome::Handled
        ));

        let lines = &c.tab.chat.lines;
        assert!(
            lines[lines.len() - 2].contains(&text),
            "{:?}",
            &lines[lines.len() - 2..]
        );
        assert_eq!(
            text,
            "yolo: on (the lead may run any command, merge and push included)"
        );
        assert!(
            lines[lines.len() - 1].contains("switch with /yolo on or /yolo off"),
            "{:?}",
            &lines[lines.len() - 2..]
        );
    }

    #[test]
    fn the_yolo_it_already_has_is_not_saved_again() {
        let mut c = case();
        let base = c.tab.config.clone();

        assert!(matches!(
            yolo(&mut c.tab, &base, Some(true)),
            ConfigOutcome::Handled
        ));

        assert!(lines(&c.tab).contains("yolo is already on"));
    }

    #[test]
    fn a_different_yolo_saves_the_base_config_with_its_summary() {
        let mut c = case();
        let base = c.tab.config.clone();

        let ConfigOutcome::Save(saved, summary) = yolo(&mut c.tab, &base, Some(false)) else {
            panic!("expected a save");
        };

        assert_eq!(summary, "yolo off");
        assert!(!saved.lead.yolo);
        assert_eq!(saved.roles, base.roles);
        let mut off = case();
        off.tab.config.lead.yolo = false;
        assert_eq!(
            yolo_text(&off.tab),
            "yolo: off (the lead runs read-only git only)"
        );
    }

    #[test]
    fn settings_lists_all_shows_one_and_names_a_missing_one() {
        let mut c = case();
        let base = c.tab.config.clone();
        settings(&mut c.tab, &base, None, None);
        let all = lines(&c.tab);
        assert!(all.contains("run.check = (not set)"), "{all}");
        assert!(all.contains("policy.routing = order"), "{all}");
        assert!(!all.contains("lanes.plan.budget"), "{all}");
        assert!(all.contains("/settings lanes.<lane>"), "{all}");
        c.tab.chat.lines.clear();
        settings(&mut c.tab, &base, Some("lanes.plan"), None);
        let lane = lines(&c.tab);
        assert!(lane.contains("lanes.plan.budget = (not set)"), "{lane}");
        assert!(!lane.contains("run.check"), "{lane}");
        assert!(!lane.contains("lanes.deepseek"), "{lane}");
        c.tab.chat.lines.clear();
        settings(&mut c.tab, &base, Some("run.max_attempts"), None);
        let one = lines(&c.tab);
        assert!(one.contains("run.max_attempts = "), "{one}");
        assert!(!one.contains("policy.routing"), "{one}");
        settings(&mut c.tab, &base, Some("run.nope"), None);
        assert!(lines(&c.tab).contains("no such setting"));
    }

    #[test]
    fn a_changed_setting_is_saved_and_a_bad_or_equal_one_is_not() {
        let mut c = case();
        let base = c.tab.config.clone();
        let outcome = settings(&mut c.tab, &base, Some("run.check"), Some("make test"));
        let ConfigOutcome::Save(saved, summary) = outcome else {
            panic!("expected a save");
        };
        assert_eq!(summary, "run.check = make test");
        assert_eq!(saved.run.check.as_deref(), Some("make test"));
        assert!(matches!(
            settings(&mut c.tab, &saved, Some("run.check"), Some("make test")),
            ConfigOutcome::Handled
        ));
        assert!(lines(&c.tab).contains("run.check already has that value"));
        assert!(matches!(
            settings(&mut c.tab, &base, Some("run.max_attempts"), Some("99")),
            ConfigOutcome::Handled
        ));
        assert!(lines(&c.tab).contains("from 1 to 20"));
    }

    #[test]
    fn saving_a_profile_records_the_mode_with_the_roles() {
        let mut c = case();
        c.tab.config.run.mode = config::WorkMode::Pipeline;

        let ConfigOutcome::Save(saved, _) = save(&c.tab.config, "best") else {
            panic!("expected a save");
        };

        assert_eq!(
            saved.profiles["best"].mode,
            Some(config::WorkMode::Pipeline)
        );
    }

    #[test]
    fn a_profile_is_active_only_when_its_mode_matches() {
        let mut c = case();
        c.tab.config.run.mode = config::WorkMode::Pipeline;
        let roles = c.tab.config.roles.clone();
        let profile = config::Profile {
            roles: roles.clone(),
            mode: Some(config::WorkMode::Lead),
        };
        assert!(!profile_is_active(&profile, &c.tab.config));
        let profile = config::Profile { roles, mode: None };
        assert!(profile_is_active(&profile, &c.tab.config));
    }

    #[test]
    fn profiles_show_the_mode_they_name() {
        let mut c = case();
        c.tab.config.profiles.insert(
            "cheap".into(),
            config::Profile {
                roles: c.tab.config.roles.clone(),
                mode: Some(config::WorkMode::Pipeline),
            },
        );

        let base = c.tab.config.clone();
        assert!(matches!(
            profiles(&mut c.tab, &base),
            ConfigOutcome::Handled
        ));

        let joined = lines(&c.tab);
        assert!(joined.contains("cheap (active)"), "{joined}");
        assert!(joined.contains(", mode pipeline"), "{joined}");
    }

    #[test]
    fn history_lists_revisions_newest_first_with_their_summaries() {
        let mut c = case();
        let mut first = c.tab.config.clone();
        first.run.max_attempts = 6;
        assert!(c.tab.apply_new_config(first, "first change"));
        // Two revisions made in the same millisecond share their file name.
        std::thread::sleep(std::time::Duration::from_millis(2));
        let mut second = c.tab.config.clone();
        second.run.max_attempts = 7;
        assert!(c.tab.apply_new_config(second, "second change"));

        assert!(matches!(history(&mut c.tab), ConfigOutcome::Handled));

        let joined = lines(&c.tab);
        let revisions_part = joined
            .split("config revisions, newest first:")
            .nth(1)
            .expect("the history heading");
        let first_at = revisions_part.find("first change").expect("first summary");
        let second_at = revisions_part
            .find("second change")
            .expect("second summary");
        assert!(second_at < first_at, "{joined}");
        assert!(joined.contains("config revisions, newest first"));
        // The fixture's `--config` path, not the default one, has the history.
        assert_eq!(
            config_history::list(&c.tab.data_home, &c.tab.config_path)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn undo_writes_the_revision_bytes_back_with_comments_and_twice_returns() {
        let mut c = case();
        let original = format!("# owner's layout\n{}", text(&c.tab));
        std::fs::write(&c.tab.config_path, &original).unwrap();
        let mut updated = c.tab.config.clone();
        updated.run.max_attempts = 7;
        assert!(c.tab.apply_new_config(updated, "max_attempts=7"));
        let saved = text(&c.tab);
        assert!(!saved.contains("# owner's layout"));

        assert!(matches!(undo(&mut c.tab), ConfigOutcome::Reload(_)));
        assert_eq!(text(&c.tab), original);

        assert!(matches!(undo(&mut c.tab), ConfigOutcome::Reload(_)));
        assert_eq!(text(&c.tab), saved);
    }

    #[test]
    fn undo_with_no_revision_says_there_is_nothing_to_undo() {
        let mut c = case();
        let before = text(&c.tab);

        assert!(matches!(undo(&mut c.tab), ConfigOutcome::Handled));

        assert!(
            lines(&c.tab).contains("nothing to undo"),
            "{}",
            lines(&c.tab)
        );
        assert_eq!(text(&c.tab), before);
    }

    #[test]
    fn an_unloadable_revision_is_refused_with_its_reason() {
        let mut c = case();
        let valid = text(&c.tab);
        std::fs::write(&c.tab.config_path, "not = [").unwrap();
        config_history::keep(&c.tab.data_home, &c.tab.config_path, "broken").unwrap();
        std::fs::write(&c.tab.config_path, &valid).unwrap();

        assert!(matches!(undo(&mut c.tab), ConfigOutcome::Handled));

        assert_eq!(text(&c.tab), valid);
        let joined = lines(&c.tab);
        assert!(
            joined.contains("cannot restore the config revision"),
            "{joined}"
        );
        assert!(
            joined.contains("TOML") || joined.contains("expected"),
            "{joined}"
        );
    }

    #[test]
    fn a_project_revision_that_differs_from_the_approved_copy_asks_then_restores() {
        let mut c = case();
        let local = project_config::local_path(&c.tab.launch_repo);
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        c.tab.config_path = local.clone();

        let mut old = c.tab.config.clone();
        old.run.max_attempts = 3;
        let old_bytes = config::to_toml(&old);
        std::fs::write(&local, &old_bytes).unwrap();
        config_history::keep(&c.tab.data_home, &local, "old").unwrap();

        let mut current = c.tab.config.clone();
        current.run.max_attempts = 4;
        let current_bytes = config::to_toml(&current);
        std::fs::write(&local, &current_bytes).unwrap();
        project_config::approve(
            &c.tab.data_home,
            &c.tab.launch_repo,
            current_bytes.as_bytes(),
        )
        .unwrap();
        c.tab.config = current;

        assert!(matches!(undo(&mut c.tab), ConfigOutcome::Handled));

        assert_eq!(std::fs::read(&local).unwrap(), current_bytes.as_bytes());
        let joined = lines(&c.tab);
        assert!(joined.contains("project configuration:"), "{joined}");
        assert!(joined.contains("/config undo yes"), "{joined}");
        assert!(c.tab.pending_undo.is_some());

        let ConfigOutcome::Reload(restored) = undo_yes(&mut c.tab) else {
            panic!("the approved revision must restore");
        };
        assert_eq!(restored.run.max_attempts, 3);
        assert_eq!(std::fs::read(&local).unwrap(), old_bytes.as_bytes());
        assert!(project_config::is_approved(
            &c.tab.data_home,
            &c.tab.launch_repo,
            old_bytes.as_bytes()
        ));
    }

    #[test]
    fn a_project_revision_equal_to_the_approved_copy_restores_at_once() {
        let mut c = case();
        let local = project_config::local_path(&c.tab.launch_repo);
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        c.tab.config_path = local.clone();

        let mut approved = c.tab.config.clone();
        approved.run.max_attempts = 3;
        let approved_bytes = config::to_toml(&approved);
        std::fs::write(&local, &approved_bytes).unwrap();
        config_history::keep(&c.tab.data_home, &local, "approved").unwrap();
        project_config::approve(
            &c.tab.data_home,
            &c.tab.launch_repo,
            approved_bytes.as_bytes(),
        )
        .unwrap();

        let mut current = c.tab.config.clone();
        current.run.max_attempts = 4;
        std::fs::write(&local, config::to_toml(&current)).unwrap();

        let outcome = undo(&mut c.tab);

        assert!(matches!(outcome, ConfigOutcome::Reload(_)));
        assert!(c.tab.pending_undo.is_none());
        assert_eq!(std::fs::read(&local).unwrap(), approved_bytes.as_bytes());
        assert!(!lines(&c.tab).contains("/config undo yes"));
    }

    #[test]
    fn profiles_are_listed_with_the_active_one_marked() {
        let mut c = case();
        c.tab.config.profiles.insert(
            "cheap".into(),
            config::Profile {
                roles: c.tab.config.roles.clone(),
                mode: None,
            },
        );
        c.tab
            .config
            .profiles
            .insert("other".into(), chains("plan", "w1"));

        let base = c.tab.config.clone();
        assert!(matches!(
            profiles(&mut c.tab, &base),
            ConfigOutcome::Handled
        ));

        let joined = lines(&c.tab);
        assert!(joined.contains("cheap (active)"), "{joined}");
        assert!(!joined.contains("other (active)"), "{joined}");
    }

    #[test]
    fn saving_a_profile_stores_the_current_roles() {
        let c = case();
        let roles = c.tab.config.roles.clone();

        let ConfigOutcome::Save(saved, summary) = save(&c.tab.config, "best") else {
            panic!("expected a save");
        };

        assert_eq!(summary, "profile save best");
        assert_eq!(saved.profiles["best"].roles, roles);
        assert_eq!(saved.roles, roles);
    }

    #[test]
    fn switching_to_a_missing_profile_says_so() {
        let mut c = case();

        let base = c.tab.config.clone();
        assert!(matches!(
            apply(&mut c.tab, &base, "nope"),
            ConfigOutcome::Handled
        ));

        assert!(
            lines(&c.tab).contains("there is no profile named nope"),
            "{}",
            lines(&c.tab)
        );
    }

    #[test]
    fn a_save_that_would_break_a_profile_is_refused_and_the_file_is_kept() {
        let mut c = case();
        let mut config = c.tab.config.clone();
        config.lanes.insert("w2".into(), config.lanes["w1"].clone());
        config
            .profiles
            .insert("cheap".into(), chains("review", "w2"));
        assert!(c.tab.apply_new_config(config.clone(), "add w2"));
        let before = text(&c.tab);

        let mut broken = config;
        broken.lanes.remove("w2");

        assert!(!c.tab.apply_new_config(broken, "remove w2"));

        assert_eq!(text(&c.tab), before);
        assert!(
            lines(&c.tab).contains("profiles.cheap"),
            "{}",
            lines(&c.tab)
        );
    }

    #[test]
    fn a_project_tab_keeps_its_configuration_approval_on_the_launch_folder() {
        let Fixture { _tmp, mut base } = fixture(vec![]);
        let elsewhere_tmp = tempfile::tempdir().unwrap();
        let elsewhere = onerig_core::worktree::canonical(elsewhere_tmp.path()).unwrap();
        let launch_repo = base.main_repo.clone();
        base.config_path = onerig_core::project_config::local_path(&launch_repo);
        let folder = crate::chat::Folder {
            repo: elsewhere.clone(),
            plain_folder: false,
            project: Some("other".into()),
        };
        let session = SessionDir::create(&elsewhere, "s1").unwrap();

        let mut tab = Tab::open_in(&base, folder, session, false).unwrap();

        assert_eq!(tab.launch_repo, launch_repo);
        assert_eq!(tab.main_repo, elsewhere);
        assert!(tab.is_project_config());

        tab.config_path = onerig_core::project_config::local_path(&elsewhere);

        assert!(!tab.is_project_config());
    }
}
