//! What Claude Code would load in a job's folder: the MCP servers onerig has
//! to allow, and the `AGENTS.md` text Claude Code itself never reads.
//! Reading only; a missing or broken file is skipped, never an error
//! (docs/designs/customizations/design_draft.md, sections 3 and 4).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The most `AGENTS.md` text that goes into a system prompt.
const AGENTS_LIMIT: u64 = 32 * 1024;
const AGENTS_HEADING: &str = "# Project instructions from AGENTS.md\n\nClaude Code does not read AGENTS.md itself; onerig adds it here.\n\n";
const AGENTS_POINTER: &str = "This folder's AGENTS.md holds project instructions too long to include here; read it before you start.";

const MCP_SERVERS: &str = "mcpServers";
const SETTINGS: &str = "settings.json";
const INSTALLED_PLUGINS: &str = "plugins/installed_plugins.json";

/// Where Claude Code keeps its configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeHome {
    pub config_dir: PathBuf,
    pub global_json: PathBuf,
}

impl ClaudeHome {
    /// account_home: an account lane's CLAUDE_CONFIG_DIR; env_dir: onerig's own
    /// CLAUDE_CONFIG_DIR; home: `$HOME`. The first one found decides; a
    /// `CLAUDE_CONFIG_DIR` holds its own `.claude.json`, `$HOME` does not.
    pub fn resolve(
        account_home: Option<&Path>,
        env_dir: Option<&Path>,
        home: Option<&Path>,
    ) -> Option<ClaudeHome> {
        if let Some(dir) = account_home.or(env_dir) {
            return Some(ClaudeHome {
                config_dir: dir.to_path_buf(),
                global_json: dir.join(".claude.json"),
            });
        }
        let home = home?;
        Some(ClaudeHome {
            config_dir: home.join(".claude"),
            global_json: home.join(".claude.json"),
        })
    }
}

/// `mcp__<server>` allow rules for every MCP server Claude Code would load in
/// `cwd`, sorted and deduplicated.
pub fn mcp_allow_rules(home: &ClaudeHome, cwd: &Path) -> Vec<String> {
    let mut rules: BTreeSet<String> = configured_servers(home, cwd)
        .into_iter()
        .map(|server| format!("mcp__{}", normalize(&server)))
        .collect();
    rules.extend(plugin_rules(home, cwd));
    rules.into_iter().collect()
}

/// The servers the plain configuration files name for `cwd`, without plugins.
fn configured_servers(home: &ClaudeHome, cwd: &Path) -> Vec<String> {
    let mut servers = Vec::new();
    if let Some(global) = read_object(&home.global_json) {
        servers.extend(object_keys(&global, MCP_SERVERS));
        let folder = cwd.to_string_lossy().into_owned();
        if let Some(project) = global["projects"].get(folder.as_str()) {
            servers.extend(object_keys(project, MCP_SERVERS));
        }
    }
    servers.extend(file_keys(&home.config_dir.join(SETTINGS), MCP_SERVERS));
    servers.extend(file_keys(&cwd.join(".mcp.json"), MCP_SERVERS));
    servers
}

/// The rules of every enabled plugin's servers.
fn plugin_rules(home: &ClaudeHome, cwd: &Path) -> Vec<String> {
    let installed = read_object(&home.config_dir.join(INSTALLED_PLUGINS));
    let mut rules = Vec::new();
    for key in enabled_plugins(home, cwd) {
        let folder = installed.as_ref().and_then(|list| install_path(list, &key));
        let Some(folder) = folder else { continue };
        let name = normalize(plugin_name(&key));
        rules.extend(
            plugin_servers(&folder)
                .iter()
                .map(|server| format!("mcp__plugin_{name}_{}", normalize(server))),
        );
    }
    rules
}

/// The plugin keys the three settings files enable; a later file wins for its
/// keys, so a project file can switch off what the user file switched on.
fn enabled_plugins(home: &ClaudeHome, cwd: &Path) -> Vec<String> {
    let files = [
        home.config_dir.join(SETTINGS),
        cwd.join(".claude").join(SETTINGS),
        cwd.join(".claude/settings.local.json"),
    ];
    let mut enabled: BTreeMap<String, bool> = BTreeMap::new();
    for path in files {
        let Some(plugins) =
            read_object(&path).and_then(|file| file["enabledPlugins"].as_object().cloned())
        else {
            continue;
        };
        for (key, value) in plugins {
            enabled.insert(key, value == serde_json::Value::Bool(true));
        }
    }
    enabled
        .into_iter()
        .filter(|(_, on)| *on)
        .map(|(key, _)| key)
        .collect()
}

/// `plugins[<key>][0].installPath` in `installed_plugins.json`.
fn install_path(installed: &serde_json::Value, key: &str) -> Option<PathBuf> {
    let first = installed["plugins"].get(key)?.as_array()?.first()?;
    first["installPath"].as_str().map(PathBuf::from)
}

/// The part of `<name>@<marketplace>` before the `@`.
fn plugin_name(key: &str) -> &str {
    key.split('@').next().unwrap_or(key)
}

/// A plugin folder's servers: its `.mcp.json` plus its manifest's list.
fn plugin_servers(folder: &Path) -> Vec<String> {
    let mut servers = mcp_file_servers(&folder.join(".mcp.json"));
    servers.extend(file_keys(
        &folder.join(".claude-plugin/plugin.json"),
        MCP_SERVERS,
    ));
    servers
}

/// A `.mcp.json`: the servers under its key, or every key when it has none.
fn mcp_file_servers(path: &Path) -> Vec<String> {
    let Some(file) = read_object(path) else {
        return Vec::new();
    };
    if file.get(MCP_SERVERS).is_some() {
        return object_keys(&file, MCP_SERVERS);
    }
    file.as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}

/// A file parsed as a JSON object; anything else counts as absent.
fn read_object(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .filter(serde_json::Value::is_object)
}

/// The keys of `value[field]` when that is an object.
fn object_keys(value: &serde_json::Value, field: &str) -> Vec<String> {
    value[field]
        .as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default()
}

/// The keys of `field` in a JSON file, or nothing.
fn file_keys(path: &Path, field: &str) -> Vec<String> {
    read_object(path)
        .map(|file| object_keys(&file, field))
        .unwrap_or_default()
}

/// A server name as Claude Code writes it in a tool name.
fn normalize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The text appended to the system prompt for `cwd/AGENTS.md`, or None.
pub fn agents_note(cwd: &Path) -> Option<String> {
    let agents = cwd.join("AGENTS.md");
    let text = std::fs::read_to_string(&agents).ok()?;
    if imported_by_claude(cwd, &agents) {
        return None;
    }
    if text.len() as u64 > AGENTS_LIMIT {
        return Some(AGENTS_POINTER.to_string());
    }
    Some(format!("{AGENTS_HEADING}{text}"))
}

/// Whether a `CLAUDE.md` already pulls the file in, by text or as a symlink.
fn imported_by_claude(cwd: &Path, agents: &Path) -> bool {
    [cwd.join("CLAUDE.md"), cwd.join(".claude").join("CLAUDE.md")]
        .iter()
        .any(|claude| imports(claude, agents))
}

fn imports(claude: &Path, agents: &Path) -> bool {
    imports_by_text(claude) || same_file(claude, agents)
}

fn imports_by_text(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.contains("@AGENTS.md"))
}

fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(a), Ok(b)) = (a.canonicalize(), b.canonicalize()) else {
        return false;
    };
    a == b
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn home(root: &Path) -> ClaudeHome {
        ClaudeHome::resolve(None, None, Some(root)).unwrap()
    }

    /// Writes a JSON value, creating the folders above it.
    fn write(path: &Path, value: Value) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    }

    fn text(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// An enabled plugin named `mem@market` whose folder holds `mcp_file`.
    fn plugin(home: &ClaudeHome, folder: &Path, mcp_file: Value) {
        write(&folder.join(".mcp.json"), mcp_file);
        write(
            &home.config_dir.join("plugins/installed_plugins.json"),
            json!({ "plugins": { "mem@market": [{ "installPath": folder }] } }),
        );
        write(
            &home.config_dir.join("settings.json"),
            json!({ "enabledPlugins": { "mem@market": true } }),
        );
    }

    #[test]
    fn resolve_prefers_the_account_folder_then_the_environment_then_home() {
        let (account, env, root) = (Path::new("/a"), Path::new("/e"), Path::new("/r"));

        let chosen = ClaudeHome::resolve(Some(account), Some(env), Some(root)).unwrap();
        assert_eq!(
            chosen,
            ClaudeHome {
                config_dir: account.into(),
                global_json: account.join(".claude.json"),
            }
        );

        let chosen = ClaudeHome::resolve(None, Some(env), Some(root)).unwrap();
        assert_eq!(
            chosen,
            ClaudeHome {
                config_dir: env.into(),
                global_json: env.join(".claude.json"),
            }
        );

        let chosen = ClaudeHome::resolve(None, None, Some(root)).unwrap();
        assert_eq!(
            chosen,
            ClaudeHome {
                config_dir: root.join(".claude"),
                global_json: root.join(".claude.json"),
            }
        );

        assert_eq!(ClaudeHome::resolve(None, None, None), None);
    }

    #[test]
    fn each_configuration_source_names_its_servers() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());

        write(&home.global_json, json!({ "mcpServers": { "docs": {} } }));
        assert_eq!(mcp_allow_rules(&home, cwd.path()), ["mcp__docs"]);

        write(
            &home.config_dir.join("settings.json"),
            json!({ "mcpServers": { "jira": {} } }),
        );
        assert_eq!(
            mcp_allow_rules(&home, cwd.path()),
            ["mcp__docs", "mcp__jira"]
        );

        write(
            &cwd.path().join(".mcp.json"),
            json!({ "mcpServers": { "local": {} } }),
        );
        assert_eq!(
            mcp_allow_rules(&home, cwd.path()),
            ["mcp__docs", "mcp__jira", "mcp__local"]
        );
    }

    #[test]
    fn a_projects_own_servers_in_the_global_file_count_for_that_folder() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());
        let mut projects = serde_json::Map::new();
        projects.insert(
            cwd.path().to_string_lossy().into_owned(),
            json!({ "mcpServers": { "here": {} } }),
        );
        write(&home.global_json, json!({ "projects": projects }));

        assert_eq!(mcp_allow_rules(&home, cwd.path()), ["mcp__here"]);
        assert!(mcp_allow_rules(&home, Path::new("/elsewhere")).is_empty());
    }

    #[test]
    fn only_an_enabled_plugin_contributes_its_servers() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());
        let folder = root.path().join("mem");
        plugin(
            &home,
            &folder,
            json!({ "mcpServers": { "mem-search": {} } }),
        );
        write(
            &home.config_dir.join("settings.json"),
            json!({ "enabledPlugins": { "mem@market": false } }),
        );

        assert!(mcp_allow_rules(&home, cwd.path()).is_empty());

        write(
            &home.config_dir.join("settings.json"),
            json!({ "enabledPlugins": { "mem@market": true } }),
        );
        assert_eq!(
            mcp_allow_rules(&home, cwd.path()),
            ["mcp__plugin_mem_mem-search"]
        );
    }

    #[test]
    fn a_plugin_mcp_file_without_the_key_is_itself_the_server_map() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());
        plugin(&home, &root.path().join("mem"), json!({ "bare": {} }));

        assert_eq!(mcp_allow_rules(&home, cwd.path()), ["mcp__plugin_mem_bare"]);
    }

    #[test]
    fn a_plugin_manifest_names_more_servers() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());
        let folder = root.path().join("mem");
        plugin(
            &home,
            &folder,
            json!({ "mcpServers": { "mem-search": {} } }),
        );
        write(
            &folder.join(".claude-plugin/plugin.json"),
            json!({ "mcpServers": { "declared": {} } }),
        );

        assert_eq!(
            mcp_allow_rules(&home, cwd.path()),
            ["mcp__plugin_mem_declared", "mcp__plugin_mem_mem-search"]
        );
    }

    #[test]
    fn a_project_settings_file_can_disable_a_plugin_the_user_file_enables() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());
        plugin(
            &home,
            &root.path().join("mem"),
            json!({ "mcpServers": { "mem-search": {} } }),
        );
        write(
            &cwd.path().join(".claude/settings.json"),
            json!({ "enabledPlugins": { "mem@market": false } }),
        );

        assert!(mcp_allow_rules(&home, cwd.path()).is_empty());
    }

    #[test]
    fn a_rule_name_keeps_only_the_characters_claude_accepts() {
        assert_eq!(normalize("a.b c"), "a_b_c");
        assert_eq!(normalize("x-y_z"), "x-y_z");
    }

    #[test]
    fn a_broken_file_is_skipped_not_fatal() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());
        text(&home.global_json, "{not json");
        text(&home.config_dir.join("settings.json"), "[]");
        write(
            &cwd.path().join(".mcp.json"),
            json!({ "mcpServers": { "local": {} } }),
        );

        assert_eq!(mcp_allow_rules(&home, cwd.path()), ["mcp__local"]);
    }

    #[test]
    fn the_rules_are_sorted_and_unique() {
        let root = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let home = home(root.path());
        write(
            &home.global_json,
            json!({ "mcpServers": { "b": {}, "a": {} } }),
        );
        write(
            &home.config_dir.join("settings.json"),
            json!({ "mcpServers": { "a": {}, "c": {} } }),
        );

        assert_eq!(
            mcp_allow_rules(&home, cwd.path()),
            ["mcp__a", "mcp__b", "mcp__c"]
        );
    }

    #[test]
    fn an_agents_file_becomes_a_system_prompt_note() {
        let cwd = tempfile::tempdir().unwrap();
        text(&cwd.path().join("AGENTS.md"), "Always run the gates.\n");

        assert_eq!(
            agents_note(cwd.path()),
            Some(format!("{AGENTS_HEADING}Always run the gates.\n"))
        );
    }

    #[test]
    fn a_folder_without_an_agents_file_gets_no_note() {
        let cwd = tempfile::tempdir().unwrap();

        assert_eq!(agents_note(cwd.path()), None);
    }

    #[test]
    fn a_claude_file_that_imports_the_agents_file_leaves_it_out() {
        let cwd = tempfile::tempdir().unwrap();
        text(&cwd.path().join("AGENTS.md"), "Always run the gates.");
        text(&cwd.path().join("CLAUDE.md"), "See @AGENTS.md.");

        assert_eq!(agents_note(cwd.path()), None);
    }

    #[test]
    fn a_dot_claude_file_that_imports_the_agents_file_leaves_it_out() {
        let cwd = tempfile::tempdir().unwrap();
        text(&cwd.path().join("AGENTS.md"), "Always run the gates.");
        text(&cwd.path().join(".claude/CLAUDE.md"), "@AGENTS.md");

        assert_eq!(agents_note(cwd.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_claude_file_symlinked_to_the_agents_file_leaves_it_out() {
        let cwd = tempfile::tempdir().unwrap();
        text(&cwd.path().join("AGENTS.md"), "Always run the gates.");
        std::os::unix::fs::symlink(cwd.path().join("AGENTS.md"), cwd.path().join("CLAUDE.md"))
            .unwrap();

        assert_eq!(agents_note(cwd.path()), None);
    }

    #[test]
    fn an_agents_file_past_the_limit_gets_a_pointer_instead() {
        let cwd = tempfile::tempdir().unwrap();
        let at_limit = "x".repeat(32 * 1024);
        let past_limit = format!("{at_limit}x");

        text(&cwd.path().join("AGENTS.md"), &at_limit);
        assert!(agents_note(cwd.path()).unwrap().ends_with(&at_limit));

        text(&cwd.path().join("AGENTS.md"), &past_limit);
        assert_eq!(agents_note(cwd.path()), Some(AGENTS_POINTER.to_string()));
    }
}
