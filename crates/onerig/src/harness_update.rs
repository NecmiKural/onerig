//! Whether a harness CLI is out of date, and how to update it the way it was
//! installed (design section 2 and 3). It only asks the package manager that
//! installed the program; onerig updates nothing itself.

use std::path::{Path, PathBuf};
use std::time::Duration;

use onerig_core::adapter::Spawn;
use onerig_core::halt::Halt;
use onerig_core::process::{self, Ended, Limits};
use onerig_core::worktree::canonical;

use crate::update::{is_newer, parse_version};

/// The longest a package manager may take to answer.
const CHECK_LIMIT: Duration = Duration::from_secs(10);
/// A shim larger than this is not read as text.
const SHIM_LIMIT: u64 = 16 * 1024;
/// A NUL byte in the first this many bytes means a binary, not a shim.
const TEXT_HEAD: usize = 1024;
const DEFAULT_TAP: &str = "homebrew/core";

/// How a harness program was installed, and what asks for its latest version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    HomebrewFormula {
        tap: String,
        formula: String,
    },
    HomebrewCask {
        cask: String,
    },
    Pnpm {
        package: String,
    },
    Bun {
        package: String,
    },
    Npm {
        package: String,
    },
    /// Claude Code's own installer.
    ClaudeInstaller,
    /// OpenCode's own installer.
    OpenCodeInstaller,
    /// `agy` updates itself and is never asked.
    Agy,
    Unknown {
        package: Option<String>,
    },
}

/// What `inspect` can learn from a program without asking anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    /// The canonical path, so two lanes of one program share it.
    pub path: PathBuf,
    /// The content of a small text shim, when the file is one.
    pub shim_text: Option<String>,
    /// `INSTALL_RECEIPT.json` of a Homebrew formula, when there is one.
    pub receipt: Option<String>,
}

/// The npm package named by the first `node_modules/<package>` in `text`.
/// A scope is kept: `node_modules/@scope/package`.
pub fn npm_package_in(text: &str) -> Option<String> {
    let normal = text.replace('\\', "/");
    let rest = &normal[normal.find("node_modules/")? + "node_modules/".len()..];
    let mut parts = rest.split('/');
    let first = parts.next().filter(|part| !part.is_empty())?;
    match first.strip_prefix('@') {
        Some(scope) if !scope.is_empty() => {
            let name = parts.next().filter(|part| !part.is_empty())?;
            Some(format!("@{scope}/{name}"))
        }
        Some(_) => None,
        None => Some(first.to_string()),
    }
}

/// The first segment after `marker` in `text`, or `None` when it is empty.
fn segment_after(text: &str, marker: &str) -> Option<String> {
    let rest = &text[text.find(marker)? + marker.len()..];
    let name = rest.split('/').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

/// How `canonical_path` and its shim text say the program was installed.
/// The Homebrew tap starts as `homebrew/core`; `apply_tap` reads a receipt.
pub fn install_method(
    harness: &str,
    canonical_path: &Path,
    shim_text: Option<&str>,
) -> InstallMethod {
    // A pip, uv or installer path says nothing reliable yet (design slice 3);
    // a pip install inside Homebrew's Python would read as that formula.
    if harness == "hermes" {
        return InstallMethod::Unknown { package: None };
    }
    let path = canonical_path.to_string_lossy().replace('\\', "/");
    if let Some(formula) = segment_after(&path, "/Cellar/") {
        return InstallMethod::HomebrewFormula {
            tap: DEFAULT_TAP.into(),
            formula,
        };
    }
    if let Some(cask) = segment_after(&path, "/Caskroom/") {
        return InstallMethod::HomebrewCask { cask };
    }
    if let Some(method) = node_install(&path, shim_text) {
        return method;
    }
    if harness == "claude" {
        return InstallMethod::ClaudeInstaller;
    }
    if harness == "opencode" && path.contains("/.opencode/bin/") {
        return InstallMethod::OpenCodeInstaller;
    }
    if harness == "agy" {
        return InstallMethod::Agy;
    }
    InstallMethod::Unknown {
        package: fallback_package(harness).map(str::to_string),
    }
}

/// An npm, pnpm or Bun install, read from the path or from the shim's text.
fn node_install(path: &str, shim_text: Option<&str>) -> Option<InstallMethod> {
    let package = npm_package_in(path).or_else(|| shim_text.and_then(npm_package_in))?;
    let shim = shim_text.unwrap_or("").replace('\\', "/");
    Some(if path.contains("/pnpm/") || shim.contains("/pnpm/") {
        InstallMethod::Pnpm { package }
    } else if path.contains("/.bun/") || shim.contains("/.bun/") {
        InstallMethod::Bun { package }
    } else {
        InstallMethod::Npm { package }
    })
}

fn fallback_package(harness: &str) -> Option<&'static str> {
    match harness {
        "claude" => Some("@anthropic-ai/claude-code"),
        "codex" => Some("@openai/codex"),
        "opencode" => Some("opencode-ai"),
        "cline" => Some("cline"),
        "pi" => Some("@mariozechner/pi-coding-agent"),
        _ => None,
    }
}

/// The tap in an `INSTALL_RECEIPT.json`, else `homebrew/core`.
pub fn brew_tap(receipt_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(receipt_json)
        .ok()
        .and_then(|value| {
            value
                .pointer("/source/tap")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| DEFAULT_TAP.into())
}

/// Replaces a formula's assumed tap with the one its receipt names.
pub fn apply_tap(method: InstallMethod, receipt: Option<&str>) -> InstallMethod {
    match (method, receipt) {
        (InstallMethod::HomebrewFormula { formula, .. }, Some(receipt)) => {
            InstallMethod::HomebrewFormula {
                tap: brew_tap(receipt),
                formula,
            }
        }
        (method, _) => method,
    }
}

/// The command that updates the program the way it was installed.
pub fn update_command(method: &InstallMethod) -> Option<String> {
    match method {
        InstallMethod::HomebrewFormula { tap, formula } if tap == DEFAULT_TAP => {
            Some(format!("brew upgrade {formula}"))
        }
        InstallMethod::HomebrewFormula { tap, formula } => {
            Some(format!("brew upgrade {tap}/{formula}"))
        }
        InstallMethod::HomebrewCask { cask } => Some(format!("brew upgrade --cask {cask}")),
        InstallMethod::Pnpm { package } => Some(format!("pnpm add -g {package}@latest")),
        InstallMethod::Bun { package } => Some(format!("bun add -g {package}@latest")),
        InstallMethod::Npm { package } => Some(format!("npm install -g {package}@latest")),
        InstallMethod::ClaudeInstaller => Some("claude update".into()),
        InstallMethod::OpenCodeInstaller => Some("opencode upgrade".into()),
        InstallMethod::Agy | InstallMethod::Unknown { .. } => None,
    }
}

/// The call that asks for the latest version, and the directory to run it in.
pub fn latest_spawn(method: &InstallMethod) -> Option<(Spawn, PathBuf)> {
    let (program, args) = match method {
        InstallMethod::HomebrewFormula { tap, formula } => (
            "brew",
            vec![
                "info".into(),
                "--json=v2".into(),
                format!("{tap}/{formula}"),
            ],
        ),
        InstallMethod::HomebrewCask { cask } => (
            "brew",
            vec![
                "info".into(),
                "--json=v2".into(),
                "--cask".into(),
                cask.clone(),
            ],
        ),
        InstallMethod::Pnpm { package }
        | InstallMethod::Bun { package }
        | InstallMethod::Npm { package } => ("npm", view_args(package)),
        InstallMethod::ClaudeInstaller => ("npm", view_args("@anthropic-ai/claude-code")),
        InstallMethod::OpenCodeInstaller => ("npm", view_args("opencode-ai")),
        InstallMethod::Agy => return None,
        InstallMethod::Unknown { package } => ("npm", view_args(package.as_deref()?)),
    };
    let spawn = Spawn {
        program: program.into(),
        args,
        ..Spawn::default()
    };
    Some((spawn, home_dir()))
}

fn view_args(package: &str) -> Vec<String> {
    vec!["view".into(), package.into(), "version".into()]
}

/// npm prints the bare version; brew prints JSON. An unparsable or
/// pre-release version is no version at all.
pub fn latest_from(method: &InstallMethod, output: &[String]) -> Result<String, String> {
    let version = match method {
        InstallMethod::HomebrewFormula { .. } | InstallMethod::HomebrewCask { .. } => {
            brew_version(method, &output.join("\n"))?
        }
        _ => output
            .iter()
            .map(|line| line.trim())
            .find(|line| !line.is_empty())
            .ok_or_else(no_version)?
            .to_string(),
    };
    parse_version(&version)
        .map(|_| version)
        .ok_or_else(no_version)
}

fn no_version() -> String {
    "no version in the answer".into()
}

fn brew_version(method: &InstallMethod, json: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(json).map_err(|_| no_version())?;
    let found = match method {
        InstallMethod::HomebrewFormula { .. } => value.pointer("/formulae/0/versions/stable"),
        InstallMethod::HomebrewCask { .. } => value.pointer("/casks/0/version"),
        _ => None,
    };
    found
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(no_version)
}

/// The first `x.y.z` in a probe's version text; a sentence-ending dot is not
/// a fourth version part (Copilot prints `GitHub Copilot CLI 1.0.105.`).
pub fn installed_version(probe_text: &str) -> Option<String> {
    probe_text
        .split(|character: char| !(character.is_ascii_digit() || character == '.'))
        .find_map(|token| {
            let token = token.trim_end_matches('.');
            parse_version(token).map(|_| token.to_string())
        })
}

/// Resolves and canonicalises `bin`, then reads a small shim and a Cellar
/// receipt when they are there.
pub fn inspect(bin: &str) -> Option<Install> {
    let found = process::which(Path::new(bin))?;
    let path = canonical(&found).unwrap_or(found);
    Some(Install {
        shim_text: read_small_text(&path),
        receipt: read_receipt(&path),
        path,
    })
}

fn read_small_text(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() >= SHIM_LIMIT {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(TEXT_HEAD).any(|byte| *byte == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// `INSTALL_RECEIPT.json` in the formula's Cellar directory, then in its
/// version directory as Homebrew actually writes it.
fn read_receipt(path: &Path) -> Option<String> {
    let text = path.to_string_lossy().replace('\\', "/");
    let (base, version) = cellar_formula(&text)?;
    let candidates = [
        format!("{base}/INSTALL_RECEIPT.json"),
        format!("{base}/{version}/INSTALL_RECEIPT.json"),
    ];
    candidates
        .iter()
        .find_map(|candidate| std::fs::read_to_string(candidate).ok())
}

/// The text through `/Cellar/<formula>`, and the version segment after it.
fn cellar_formula(text: &str) -> Option<(&str, &str)> {
    let start = text.find("/Cellar/")? + "/Cellar/".len();
    let rest = &text[start..];
    let end = rest.find('/')?;
    if end == 0 {
        return None;
    }
    let base = &text[..start + end];
    let version = text[start + end + 1..].split('/').next().unwrap_or("");
    Some((base, version))
}

/// Runs one check with the 10 s limit and returns its stdout lines.
pub fn check(spawn: &Spawn, cwd: &Path, stop: &Halt) -> Result<Vec<String>, String> {
    let name = spawn.program.to_string_lossy().into_owned();
    let program = process::which(&spawn.program).ok_or_else(|| format!("{name} not found"))?;
    let mut resolved = spawn.clone();
    resolved.program = program;
    let limits = Limits {
        idle: CHECK_LIMIT,
        total: CHECK_LIMIT,
    };
    match process::run(&resolved, cwd, limits, stop, &mut |_| {}, &mut |_| {}) {
        Ended::Exited(output) if output.exit_code == Some(0) => Ok(output.stdout),
        Ended::Exited(_) => Err(format!("{} failed", action_name(&name, spawn))),
        Ended::IdleTimeout(_) | Ended::JobTimeout(_) => Err("timed out".into()),
        Ended::Stopped(_) | Ended::Aborted(_) => Err("stopped".into()),
        Ended::SpawnFailed(_) => Err(format!("{name} not found")),
    }
}

fn action_name(name: &str, spawn: &Spawn) -> String {
    match spawn.args.first().map(String::as_str) {
        Some(action @ ("view" | "info")) => format!("{name} {action}"),
        _ => name.to_string(),
    }
}

/// The newest version of each harness that onerig's command line or parser was
/// tried against. Raise one only after such a try, and say in
/// `docs/STATUS.md` what was tried.
const CHECKED_WITH: [(&str, &str); 9] = [
    ("agy", "1.5.24"),
    ("claude", "2.1.346"),
    ("cline", "3.0.77"),
    ("codex", "0.179.0"),
    ("copilot", "1.0.105"),
    ("freehand", "0.1.5"),
    ("goose", "1.64.0"),
    ("opencode", "2.6.6"),
    ("pi", "1.5.0"),
];

/// Points at a possible cause when a harness acts up after an update.
fn newer_than_checked(harness: &str, installed: &str) -> String {
    match CHECKED_WITH.iter().find(|(name, _)| *name == harness) {
        Some((_, checked)) if is_newer(checked, installed) => {
            format!("; newer than the {checked} onerig was checked with")
        }
        _ => String::new(),
    }
}

/// One line for one program: the version, its path with the home directory as
/// `~`, whether a newer one is out, and whether onerig knows this one.
pub fn update_line(
    harness: &str,
    canonical_path: &Path,
    home: &Path,
    probe_text: &str,
    latest: Result<String, String>,
    method: &InstallMethod,
) -> String {
    let installed = installed_version(probe_text);
    let version = installed
        .clone()
        .unwrap_or_else(|| "could not read the installed version".into());
    let note = newer_than_checked(harness, &version);
    if matches!(method, InstallMethod::Agy) {
        return format!("{harness} {version}: updates itself{note}");
    }
    let shown = show_path(canonical_path, home);
    let Some(installed) = installed else {
        return format!("{harness} ({shown}): could not read the installed version");
    };
    let state = state_line(harness, &installed, latest, method);
    format!("{harness} {installed} ({shown}): {state}{note}")
}

fn state_line(
    harness: &str,
    installed: &str,
    latest: Result<String, String>,
    method: &InstallMethod,
) -> String {
    let latest = match latest {
        Ok(latest) => latest,
        Err(reason) => return format!("could not check ({reason})"),
    };
    if !is_newer(installed, &latest) {
        return "up to date".into();
    }
    if self_updating(harness) {
        return match update_command(method) {
            Some(command) => format!("{latest} is out; it updates itself, or run `{command}`"),
            None => format!("{latest} is out; it updates itself"),
        };
    }
    match update_command(method) {
        Some(command) if !matches!(method, InstallMethod::Unknown { .. }) => {
            format!("{latest} is out; run `{command}`")
        }
        _ => format!("{latest} is out; update it the way you installed it"),
    }
}

fn self_updating(harness: &str) -> bool {
    matches!(harness, "claude" | "opencode")
}

/// `path` with `home` replaced by `~`, and the platform's separator.
fn show_path(path: &Path, home: &Path) -> String {
    let normal = |value: &Path| value.to_string_lossy().replace('\\', "/");
    let path = normal(path);
    let home = normal(home);
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return path;
    }
    let rest = if path == home {
        ""
    } else if let Some(rest) = path.strip_prefix(&format!("{home}/")) {
        rest
    } else {
        return path;
    };
    let rest = rest.replace('/', std::path::MAIN_SEPARATOR_STR);
    if rest.is_empty() {
        "~".into()
    } else {
        format!("~{}{rest}", std::path::MAIN_SEPARATOR)
    }
}

fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// The real checker: `inspect` reads the machine, `latest` runs a spawn.
pub struct Checks {
    stop: Halt,
}

impl Checks {
    pub fn new(stop: Halt) -> Checks {
        Checks { stop }
    }

    pub fn inspect(&self, bin: &str) -> Option<Install> {
        inspect(bin)
    }

    pub fn latest(&self, spawn: &Spawn, cwd: &Path) -> Result<Vec<String>, String> {
        check(spawn, cwd, &self.stop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(harness: &str, path: &str) -> InstallMethod {
        install_method(harness, Path::new(path), None)
    }

    #[test]
    fn npm_package_in_reads_a_unix_path_a_scope_a_cmd_shim_and_a_pnpm_shim() {
        assert_eq!(
            npm_package_in("/usr/local/lib/node_modules/opencode-ai/bin/opencode").as_deref(),
            Some("opencode-ai")
        );
        assert_eq!(
            npm_package_in("/x/node_modules/@anthropic-ai/claude-code/cli.js").as_deref(),
            Some("@anthropic-ai/claude-code")
        );
        assert_eq!(
            npm_package_in(r"%dp0%\node_modules\@anthropic-ai\claude-code\cli.js").as_deref(),
            Some("@anthropic-ai/claude-code")
        );
        assert_eq!(
            npm_package_in(
                "#!/bin/sh\nexec node \"$basedir/../global/5/node_modules/opencode-ai/bin/opencode\" \"$@\""
            )
            .as_deref(),
            Some("opencode-ai")
        );
        assert_eq!(npm_package_in("no install here"), None);
        assert_eq!(npm_package_in("node_modules/"), None);
    }

    #[test]
    fn brew_formula_and_cask_are_read_from_the_path() {
        assert_eq!(
            method("codex", "/opt/homebrew/Cellar/codex/0.171.0/bin/codex"),
            InstallMethod::HomebrewFormula {
                tap: "homebrew/core".into(),
                formula: "codex".into(),
            }
        );
        assert_eq!(
            method("claude", "/opt/homebrew/Caskroom/claude/2.1.330/claude"),
            InstallMethod::HomebrewCask {
                cask: "claude".into(),
            }
        );
    }

    #[test]
    fn package_manager_rows_are_recognised_on_unix_and_windows_paths() {
        assert_eq!(
            method(
                "opencode",
                "/home/u/.npm-global/lib/node_modules/opencode-ai/bin/opencode"
            ),
            InstallMethod::Npm {
                package: "opencode-ai".into(),
            }
        );
        assert_eq!(
            method(
                "opencode",
                "/home/u/.local/share/pnpm/global/5/node_modules/opencode-ai/bin/opencode"
            ),
            InstallMethod::Pnpm {
                package: "opencode-ai".into(),
            }
        );
        assert_eq!(
            method(
                "opencode",
                "/home/u/.bun/install/global/node_modules/opencode-ai/bin/opencode"
            ),
            InstallMethod::Bun {
                package: "opencode-ai".into(),
            }
        );
        assert_eq!(
            install_method(
                "claude",
                Path::new(r"C:\Users\u\AppData\Roaming\npm\claude.cmd"),
                Some(r#""%dp0%\node_modules\@anthropic-ai\claude-code\cli.js" %*"#)
            ),
            InstallMethod::Npm {
                package: "@anthropic-ai/claude-code".into(),
            }
        );
    }

    #[test]
    fn a_pnpm_shim_names_its_package_and_its_manager() {
        let shim = "#!/bin/sh\nexec node \"$basedir/../global/5/node_modules/opencode-ai/bin/opencode\" \"$@\"";

        let found = install_method(
            "opencode",
            Path::new("/home/u/.local/share/pnpm/opencode"),
            Some(shim),
        );

        assert_eq!(
            found,
            InstallMethod::Pnpm {
                package: "opencode-ai".into(),
            }
        );
    }

    #[test]
    fn installers_are_recognised_by_harness_and_path_on_unix_and_windows() {
        assert_eq!(
            method("claude", "/home/u/.local/share/claude/versions/2.1.330"),
            InstallMethod::ClaudeInstaller
        );
        assert_eq!(
            method("claude", r"C:\Users\u\.local\bin\claude.exe"),
            InstallMethod::ClaudeInstaller
        );
        assert_eq!(
            method("opencode", "/home/u/.opencode/bin/opencode"),
            InstallMethod::OpenCodeInstaller
        );
        assert_eq!(
            method("opencode", "/usr/bin/opencode"),
            InstallMethod::Unknown {
                package: Some("opencode-ai".into()),
            }
        );
        assert_eq!(method("agy", "/usr/bin/agy"), InstallMethod::Agy);
        assert_eq!(
            method("codex", "/usr/bin/codex"),
            InstallMethod::Unknown {
                package: Some("@openai/codex".into()),
            }
        );
        assert_eq!(
            method("pi", "/usr/bin/pi"),
            InstallMethod::Unknown {
                package: Some("@mariozechner/pi-coding-agent".into()),
            }
        );
        assert_eq!(
            method("cline", "/usr/bin/cline"),
            InstallMethod::Unknown {
                package: Some("cline".into()),
            }
        );
        assert_eq!(
            method("other", "/usr/bin/other"),
            InstallMethod::Unknown { package: None }
        );
    }

    #[test]
    fn hermes_is_never_read_from_its_path_until_slice_three() {
        let unknown = InstallMethod::Unknown { package: None };
        for path in [
            "/opt/homebrew/Cellar/python@3.12/3.12.8/bin/hermes",
            "/home/u/.local/share/uv/tools/hermes-agent/bin/hermes",
            "/home/u/.hermes/hermes-agent/venv/bin/hermes",
            r"C:\Users\u\AppData\Roaming\npm\node_modules\hermes\hermes.cmd",
        ] {
            assert_eq!(method("hermes", path), unknown, "{path}");
        }
        assert_eq!(update_command(&unknown), None);
        assert!(latest_spawn(&unknown).is_none());
    }

    #[test]
    fn a_tap_formula_takes_its_tap_from_the_receipt() {
        let assumed = method(
            "opencode",
            "/opt/homebrew/Cellar/opencode/2.4.1/bin/opencode",
        );
        assert_eq!(
            assumed,
            InstallMethod::HomebrewFormula {
                tap: "homebrew/core".into(),
                formula: "opencode".into(),
            }
        );

        assert_eq!(brew_tap(r#"{"source":{"tap":"sst/tap"}}"#), "sst/tap");
        assert_eq!(brew_tap("{}"), "homebrew/core");
        assert_eq!(brew_tap("not json"), "homebrew/core");

        assert_eq!(
            apply_tap(assumed, Some(r#"{"source":{"tap":"sst/tap"}}"#)),
            InstallMethod::HomebrewFormula {
                tap: "sst/tap".into(),
                formula: "opencode".into(),
            }
        );
    }

    #[test]
    fn update_commands_name_the_program_and_its_manager() {
        let recipe = InstallMethod::HomebrewFormula {
            tap: "sst/tap".into(),
            formula: "opencode".into(),
        };
        assert_eq!(
            update_command(&recipe).as_deref(),
            Some("brew upgrade sst/tap/opencode")
        );
        let core = InstallMethod::HomebrewFormula {
            tap: DEFAULT_TAP.into(),
            formula: "codex".into(),
        };
        assert_eq!(update_command(&core).as_deref(), Some("brew upgrade codex"));
        assert_eq!(
            update_command(&InstallMethod::HomebrewCask {
                cask: "claude".into()
            })
            .as_deref(),
            Some("brew upgrade --cask claude")
        );
        assert_eq!(
            update_command(&InstallMethod::Pnpm {
                package: "opencode-ai".into()
            })
            .as_deref(),
            Some("pnpm add -g opencode-ai@latest")
        );
        assert_eq!(
            update_command(&InstallMethod::Bun {
                package: "opencode-ai".into()
            })
            .as_deref(),
            Some("bun add -g opencode-ai@latest")
        );
        assert_eq!(
            update_command(&InstallMethod::Npm {
                package: "opencode-ai".into()
            })
            .as_deref(),
            Some("npm install -g opencode-ai@latest")
        );
        assert_eq!(
            update_command(&InstallMethod::ClaudeInstaller).as_deref(),
            Some("claude update")
        );
        assert_eq!(
            update_command(&InstallMethod::OpenCodeInstaller).as_deref(),
            Some("opencode upgrade")
        );
        assert_eq!(update_command(&InstallMethod::Agy), None);
        assert_eq!(
            update_command(&InstallMethod::Unknown {
                package: Some("x".into())
            }),
            None
        );
    }

    #[test]
    fn a_latest_spawn_asks_the_manager_from_the_home_directory() {
        let home = home_dir();
        let args = |method: &InstallMethod| {
            let (spawn, cwd) = latest_spawn(method).expect("a spawn for this method");
            assert_eq!(cwd, home);
            (spawn.program, spawn.args)
        };

        assert_eq!(
            args(&InstallMethod::HomebrewFormula {
                tap: "sst/tap".into(),
                formula: "opencode".into(),
            }),
            (
                PathBuf::from("brew"),
                vec!["info", "--json=v2", "sst/tap/opencode"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            )
        );
        assert_eq!(
            args(&InstallMethod::HomebrewCask {
                cask: "claude".into()
            }),
            (
                PathBuf::from("brew"),
                vec!["info", "--json=v2", "--cask", "claude"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            )
        );
        let npm_view = |package: &str| {
            (
                PathBuf::from("npm"),
                vec!["view", package, "version"]
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            args(&InstallMethod::Npm {
                package: "opencode-ai".into()
            }),
            npm_view("opencode-ai")
        );
        assert_eq!(
            args(&InstallMethod::Pnpm {
                package: "opencode-ai".into()
            }),
            npm_view("opencode-ai")
        );
        assert_eq!(
            args(&InstallMethod::Bun {
                package: "opencode-ai".into()
            }),
            npm_view("opencode-ai")
        );
        assert_eq!(
            args(&InstallMethod::ClaudeInstaller),
            npm_view("@anthropic-ai/claude-code")
        );
        assert_eq!(
            args(&InstallMethod::OpenCodeInstaller),
            npm_view("opencode-ai")
        );
        assert_eq!(
            args(&InstallMethod::Unknown {
                package: Some("@openai/codex".into())
            }),
            npm_view("@openai/codex")
        );
        assert!(latest_spawn(&InstallMethod::Agy).is_none());
        assert!(latest_spawn(&InstallMethod::Unknown { package: None }).is_none());
    }

    #[test]
    fn the_latest_version_is_read_from_npm_text_and_brew_json() {
        let npm = InstallMethod::Npm {
            package: "opencode-ai".into(),
        };
        assert_eq!(latest_from(&npm, &["2.1.342".into()]), Ok("2.1.342".into()));
        assert_eq!(
            latest_from(&npm, &[]),
            Err("no version in the answer".into())
        );
        assert_eq!(
            latest_from(&npm, &["2.1.0-rc.1".into()]),
            Err("no version in the answer".into())
        );

        let formula = InstallMethod::HomebrewFormula {
            tap: "homebrew/core".into(),
            formula: "codex".into(),
        };
        assert_eq!(
            latest_from(
                &formula,
                &[r#"{"formulae":[{"versions":{"stable":"0.171.0"}}]}"#.into()]
            ),
            Ok("0.171.0".into())
        );
        let cask = InstallMethod::HomebrewCask {
            cask: "claude".into(),
        };
        assert_eq!(
            latest_from(
                &cask,
                &[r#"{"casks":[{"token":"claude","version":"2.1.330"}]}"#.into()]
            ),
            Ok("2.1.330".into())
        );
        assert_eq!(
            latest_from(&formula, &["not json".into()]),
            Err("no version in the answer".into())
        );
        assert_eq!(
            latest_from(&formula, &[r#"{"formulae":[]}"#.into()]),
            Err("no version in the answer".into())
        );
    }

    #[test]
    fn the_installed_version_is_the_first_x_y_z_in_the_probe_text() {
        assert_eq!(
            installed_version("2.1.330 (Claude Code)").as_deref(),
            Some("2.1.330")
        );
        assert_eq!(
            installed_version("codex-cli 0.171.0").as_deref(),
            Some("0.171.0")
        );
        assert_eq!(
            installed_version("opencode 2.4.1").as_deref(),
            Some("2.4.1")
        );
        assert_eq!(
            installed_version("GitHub Copilot CLI 1.0.105.").as_deref(),
            Some("1.0.105")
        );
        assert_eq!(installed_version("no version here"), None);
        assert_eq!(installed_version("1.2"), None);
    }

    #[test]
    fn a_line_shows_the_version_the_home_shortened_path_and_the_state() {
        let home = Path::new("/home/u");
        let path = Path::new("/home/u/.local/bin/claude");
        let sep = std::path::MAIN_SEPARATOR;
        let shown = format!("~{sep}.local{sep}bin{sep}claude");

        assert_eq!(
            update_line(
                "claude",
                path,
                home,
                "2.1.330 (Claude Code)",
                Ok("2.1.342".into()),
                &InstallMethod::ClaudeInstaller,
            ),
            format!(
                "claude 2.1.330 ({shown}): 2.1.342 is out; \
                 it updates itself, or run `claude update`"
            )
        );
        assert_eq!(
            update_line(
                "agy",
                path,
                home,
                "agy 1.5.14",
                Ok(String::new()),
                &InstallMethod::Agy,
            ),
            "agy 1.5.14: updates itself"
        );
        assert_eq!(
            update_line(
                "pi",
                path,
                home,
                "pi 0.9.1",
                Err("npm not found".into()),
                &InstallMethod::Unknown {
                    package: Some("@mariozechner/pi-coding-agent".into())
                },
            ),
            format!("pi 0.9.1 ({shown}): could not check (npm not found)")
        );
        assert_eq!(
            update_line(
                "pi",
                path,
                home,
                "no version",
                Ok("1.0.0".into()),
                &InstallMethod::Npm {
                    package: "pi".into()
                },
            ),
            format!("pi ({shown}): could not read the installed version")
        );
    }

    #[test]
    fn a_line_says_when_the_program_is_newer_than_onerig_knows() {
        let line = |harness: &str, version: &str, method: &InstallMethod| {
            let (path, home) = (Path::new("/bin/x"), Path::new("/home/u"));
            update_line(harness, path, home, version, Ok(version.into()), method)
        };
        let npm = InstallMethod::Npm {
            package: "x".into(),
        };

        for (harness, known) in CHECKED_WITH {
            assert!(line(harness, known, &npm).ends_with(": up to date"));
            assert!(line(harness, "0.0.1", &npm).ends_with(": up to date"));
            assert!(line(harness, "99.0.0", &npm).ends_with(&format!(
                ": up to date; newer than the {known} onerig was checked with"
            )));
        }
        assert!(
            line("agy", "99.0.0", &InstallMethod::Agy).starts_with("agy 99.0.0: updates itself; ")
        );
        assert!(line("other", "99.0.0", &npm).ends_with(": up to date"));
    }

    #[test]
    fn inspecting_a_shim_reads_its_text_and_a_cellar_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("opencode");
        std::fs::write(&shim, "node_modules/opencode-ai/bin/opencode").unwrap();

        let found = inspect(shim.to_str().unwrap()).unwrap();

        assert_eq!(found.path, canonical(&shim).unwrap());
        assert_eq!(
            found.shim_text.as_deref(),
            Some("node_modules/opencode-ai/bin/opencode")
        );
        assert_eq!(found.receipt, None);

        let formula = dir.path().join("Cellar/opencode/2.4.1");
        std::fs::create_dir_all(formula.join("bin")).unwrap();
        let bin = formula.join("bin/opencode");
        std::fs::write(&bin, "opencode 2.4.1").unwrap();
        std::fs::write(
            formula.join("INSTALL_RECEIPT.json"),
            r#"{"source":{"tap":"sst/tap"}}"#,
        )
        .unwrap();

        let found = inspect(bin.to_str().unwrap()).unwrap();

        assert_eq!(
            found.receipt.as_deref(),
            Some(r#"{"source":{"tap":"sst/tap"}}"#)
        );
        assert_eq!(
            apply_tap(
                install_method("opencode", &found.path, found.shim_text.as_deref()),
                found.receipt.as_deref()
            ),
            InstallMethod::HomebrewFormula {
                tap: "sst/tap".into(),
                formula: "opencode".into(),
            }
        );
    }

    #[test]
    fn a_large_or_binary_file_is_not_read_as_a_shim() {
        let dir = tempfile::tempdir().unwrap();

        let large = dir.path().join("large");
        std::fs::write(&large, vec![b'a'; SHIM_LIMIT as usize]).unwrap();
        assert_eq!(inspect(large.to_str().unwrap()).unwrap().shim_text, None);

        let binary = dir.path().join("binary");
        let mut bytes = b"#!sh\n".to_vec();
        bytes.push(0);
        std::fs::write(&binary, bytes).unwrap();
        assert_eq!(inspect(binary.to_str().unwrap()).unwrap().shim_text, None);

        assert!(inspect(dir.path().join("missing").to_str().unwrap()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_check_runs_a_program_and_says_why_it_could_not() {
        let dir = tempfile::tempdir().unwrap();
        let ok = Spawn {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "echo 2.1.342".into()],
            ..Spawn::default()
        };
        assert_eq!(
            check(&ok, dir.path(), &Halt::new()),
            Ok(vec!["2.1.342".into()])
        );

        let failed = Spawn {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "exit 1".into()],
            ..Spawn::default()
        };
        assert_eq!(
            check(&failed, dir.path(), &Halt::new()),
            Err("/bin/sh failed".into())
        );

        let missing = Spawn {
            program: "onerig-no-such-update-tool".into(),
            ..Spawn::default()
        };
        assert_eq!(
            check(&missing, dir.path(), &Halt::new()),
            Err("onerig-no-such-update-tool not found".into())
        );
    }
}
