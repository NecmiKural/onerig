//! A project's own onerig configuration, used only once the owner approved
//! its exact content (design section 5a).

use std::path::{Path, PathBuf};

use crate::config::{Config, Routing};
use crate::shadow::stable_hash;

/// `<project>/.onerig/config.toml`.
pub fn local_path(project: &Path) -> PathBuf {
    project.join(".onerig").join("config.toml")
}

/// `<data home>/onerig/trusted/<16 hex digits of the project path hash>.toml`.
pub fn approved_copy(data_home: &Path, project: &Path) -> PathBuf {
    let hash = format!(
        "{:016x}",
        stable_hash(project.as_os_str().as_encoded_bytes())
    );
    data_home
        .join("onerig")
        .join("trusted")
        .join(format!("{hash}.toml"))
}

/// True only when the approved copy exists and its bytes equal `content`.
pub fn is_approved(data_home: &Path, project: &Path, content: &[u8]) -> bool {
    std::fs::read(approved_copy(data_home, project)).is_ok_and(|copy| copy == content)
}

/// Stores `content` as the approved copy, atomically within its directory.
pub fn approve(data_home: &Path, project: &Path, content: &[u8]) -> std::io::Result<()> {
    let copy = approved_copy(data_home, project);
    let dir = copy.parent().expect("the approved copy has a parent");
    std::fs::create_dir_all(dir)?;
    let temp = dir.join(format!(
        "{}.{}.tmp",
        copy.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&temp, content)?;
    std::fs::rename(&temp, &copy)
}

/// The lines shown before asking the owner whether to trust the file.
pub fn summary(config: &Config, path: &Path) -> Vec<String> {
    let mut lines = vec![format!("project configuration: {}", path.display())];
    if config.policy.routing != Routing::Order {
        lines.push(format!("  routing {}", config.policy.routing.name()));
    }
    for (name, lane) in &config.lanes {
        let mut line = format!("  lane {name}: {} (bin {})", lane.harness.name(), lane.bin);
        if lane.accept_vendor_terms_risk {
            line.push_str(" - accepts vendor terms risk");
        }
        if let Some(url) = &lane.base_url {
            line.push_str(&format!(" - base_url {url}"));
        }
        if let Some(account) = &lane.account {
            line.push_str(&format!(" - account {account}"));
        }
        if !lane.command.is_empty() {
            line.push_str(&format!(" - command {}", lane.command.join(" ")));
        }
        if let Some(price) = &lane.price {
            line.push_str(&format!(
                " - price {}/{} per Mtok",
                per_mtok(price.input),
                per_mtok(price.output)
            ));
        }
        if let Some(budget) = &lane.budget {
            line.push_str(&format!(" - budget {}", budget.text()));
        }
        lines.push(line);
    }
    for (name, profile) in &config.profiles {
        lines.push(format!(
            "  profile {name}: planner {}, reviewer {}, worker {}",
            profile.roles.planner.join(", "),
            profile.roles.reviewer.join(", "),
            profile.roles.worker.join(", ")
        ));
    }
    lines.extend(command_lines(config));
    lines
}

/// The shell commands the file would have onerig run, one line each.
fn command_lines(config: &Config) -> impl Iterator<Item = String> + '_ {
    [
        ("check", &config.run.check),
        ("worktree on_create", &config.worktree.on_create),
        ("worktree on_finish", &config.worktree.on_finish),
    ]
    .into_iter()
    .filter_map(|(name, command)| Some(format!("  {name}: {}", command.as_ref()?)))
}

fn per_mtok(rate: Option<f64>) -> String {
    rate.map_or_else(|| "-".to_string(), |rate| rate.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[run]
check = "cargo test"

[roles]
planner = ["plan"]
reviewer = ["review"]
worker = ["deepseek"]

[lanes.plan]
harness = "claude"
model = "sonnet"

[lanes.review]
harness = "claude"
model = "sonnet"

[lanes.deepseek]
harness = "codex"
model = "deepseek-flash"
"#;

    const DIRECT_AGY: &str = r#"
[lanes.gemini]
harness = "agy"
model = "m"
mode = "direct"
quota_group = "G"
accept_vendor_terms_risk = true
"#;

    #[test]
    fn the_local_path_is_under_the_project_dot_onerig_directory() {
        let project = Path::new("/work/shop");

        assert_eq!(
            local_path(project),
            PathBuf::from("/work/shop/.onerig/config.toml")
        );
    }

    #[test]
    fn the_approved_copy_is_named_by_the_project_path_hash() {
        let data = Path::new("/data");
        let project = Path::new("/work/shop");
        let copy = approved_copy(data, project);
        let another = approved_copy(data, Path::new("/work/other"));

        assert_eq!(copy.parent(), Some(Path::new("/data/onerig/trusted")));
        assert_eq!(copy, approved_copy(data, project));
        assert_ne!(copy, another);
        let name = copy.file_name().unwrap().to_str().unwrap();
        let hash = name.strip_suffix(".toml").unwrap();
        assert_eq!(hash.len(), 16);
        assert!(
            hash.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }

    #[test]
    fn approving_the_content_makes_exactly_that_content_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let project = dir.path().join("shop");
        let content = b"[roles]\n";

        assert!(!is_approved(&data, &project, content));
        approve(&data, &project, content).unwrap();

        assert!(is_approved(&data, &project, content));
        assert!(!is_approved(&data, &project, b"other"));
        assert!(!is_approved(&data, &project, b"[roles]\n\n"));
    }

    #[test]
    fn the_summary_shows_every_command_the_file_would_run() {
        let text = format!(
            "{BASE}\n[worktree]\non_create = \"pnpm install\"\non_finish = \"cargo clean\"\n"
        );
        let config = crate::config::parse(&text, false).unwrap();

        let lines = summary(&config, Path::new("/p"));

        assert_eq!(
            lines[lines.len() - 3..],
            [
                "  check: cargo test",
                "  worktree on_create: pnpm install",
                "  worktree on_finish: cargo clean",
            ]
        );
    }

    #[test]
    fn the_summary_names_the_path_each_lane_and_the_vendor_risk() {
        let config = crate::config::parse(&format!("{BASE}{DIRECT_AGY}"), true).unwrap();
        let path = Path::new("/work/shop/.onerig/config.toml");

        let lines = summary(&config, path);

        assert_eq!(
            lines,
            [
                "project configuration: /work/shop/.onerig/config.toml",
                "  lane deepseek: codex (bin codex)",
                "  lane gemini: agy (bin agy) - accepts vendor terms risk",
                "  lane plan: claude (bin claude)",
                "  lane review: claude (bin claude)",
                "  check: cargo test",
            ]
        );
    }

    #[test]
    fn the_summary_shows_a_routing_mode_only_when_it_is_not_order() {
        let path = Path::new("/work/shop/.onerig/config.toml");
        let default = crate::config::parse(BASE, true).unwrap();
        assert!(
            !summary(&default, path)
                .iter()
                .any(|line| line.contains("routing"))
        );

        let text = format!("[policy]\nrouting = \"smart\"\n{BASE}");
        let smart = crate::config::parse(&text, true).unwrap();
        let lines = summary(&smart, path);

        assert_eq!(lines[1], "  routing smart");
    }

    #[test]
    fn the_summary_shows_a_lanes_account() {
        let text = format!(
            "{BASE}\n[lanes.work2]\nharness = \"claude\"\nmodel = \"opus\"\naccount = \"work\"\n"
        );
        let config = crate::config::parse(&text, true).unwrap();
        let path = Path::new("/work/shop/.onerig/config.toml");

        let lines = summary(&config, path);

        assert!(
            lines.contains(&"  lane work2: claude (bin claude) - account work".to_string()),
            "{lines:?}"
        );
    }

    #[test]
    fn the_summary_shows_a_lanes_price_per_million_tokens() {
        let text = format!(
            "{BASE}\n[lanes.priced]\nharness = \"codex\"\nmodel = \"deepseek-flash\"\n\
             price = {{ input = 0.27, output = 1.10, cache_read = 0.07 }}\n\
             budget = {{ usd = 5, per = \"day\" }}\n"
        );
        let config = crate::config::parse(&text, true).unwrap();
        let path = Path::new("/work/shop/.onerig/config.toml");

        let lines = summary(&config, path);

        assert!(
            lines.contains(
                &"  lane priced: codex (bin codex) - price 0.27/1.1 per Mtok - budget $5.00 a day"
                    .to_string()
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn the_summary_shows_a_command_lanes_command_line() {
        let text = format!(
            "{BASE}\n[lanes.local]\nharness = \"command\"\n\
             command = [\"llm\", \"-m\", \"qwen-coder\"]\n"
        );
        let config = crate::config::parse(&text, true).unwrap();
        let path = Path::new("/work/shop/.onerig/config.toml");

        let lines = summary(&config, path);

        assert!(
            lines.contains(
                &"  lane local: command (bin llm) - command llm -m qwen-coder".to_string()
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn the_summary_shows_a_lanes_gateway_url() {
        let text = format!(
            "{BASE}\n[lanes.pool]\nharness = \"claude\"\nmodel = \"group/opus-anywhere\"\n\
             base_url = \"http://127.0.0.1:3425\"\n"
        );
        let config = crate::config::parse(&text, true).unwrap();
        let path = Path::new("/work/shop/.onerig/config.toml");

        let lines = summary(&config, path);

        assert!(
            lines.contains(
                &"  lane pool: claude (bin claude) - base_url http://127.0.0.1:3425".to_string()
            ),
            "{lines:?}"
        );
    }

    #[test]
    fn the_summary_lists_the_profile_names_and_their_chains() {
        let text = format!(
            "{BASE}\n[profiles.cheap]\nplanner = [\"plan\"]\nreviewer = [\"review\"]\n\
             worker = [\"deepseek\"]\n"
        );
        let config = crate::config::parse(&text, true).unwrap();
        let path = Path::new("/work/shop/.onerig/config.toml");

        let lines = summary(&config, path);

        assert!(
            lines.contains(
                &"  profile cheap: planner plan, reviewer review, worker deepseek".to_string()
            ),
            "{lines:?}"
        );
    }
}
