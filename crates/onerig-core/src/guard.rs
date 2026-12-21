//! Which commands a worker job may run, and the PATH scripts that ask this
//! module instead of running the real program.

#[cfg(unix)]
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// The decision for one command line, with the line to show when blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Block(String),
}

/// The line the owner sees: one string, safe to print and to log.
fn shown_command(program: &str, args: &[String]) -> String {
    let mut line = program.to_string();
    for arg in args {
        line.push(' ');
        line.push_str(arg);
    }
    line.replace(['\n', '\r'], " ")
}

pub fn decide(
    program: &str,
    args: &[String],
    cwd: &Path,
    root: &Path,
    temp: &Path,
    push_allowed: bool,
) -> Verdict {
    let blocked = match program {
        "sudo" => true,
        "git" => git_is_blocked(args, push_allowed),
        "rm" => rm_is_blocked(args, cwd, root, temp),
        _ => false,
    };
    if blocked {
        Verdict::Block(shown_command(program, args))
    } else {
        Verdict::Allow
    }
}

const GIT_OPTIONS_WITH_VALUE: [&str; 5] = ["-C", "-c", "--git-dir", "--work-tree", "--namespace"];

const GIT_OPTIONS_ALONE: [&str; 12] = [
    "--exec-path",
    "--no-pager",
    "--paginate",
    "-p",
    "-P",
    "--bare",
    "--no-replace-objects",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-optional-locks",
];

const GIT_OPTIONS_WITH_EQUALS: [&str; 3] = ["--git-dir=", "--work-tree=", "--namespace="];

fn is_git_option_with_value(arg: &str) -> bool {
    GIT_OPTIONS_WITH_VALUE.contains(&arg)
}

fn is_git_option_alone(arg: &str) -> bool {
    GIT_OPTIONS_ALONE.contains(&arg)
        || GIT_OPTIONS_WITH_EQUALS
            .iter()
            .any(|prefix| arg.starts_with(prefix))
}

/// The arguments from the subcommand on, after any global options.
fn git_subcommand(args: &[String]) -> Option<&[String]> {
    let mut rest = args;
    loop {
        let (first, tail) = rest.split_first()?;
        if is_git_option_with_value(first) {
            rest = tail.split_first()?.1;
        } else if is_git_option_alone(first) {
            rest = tail;
        } else {
            return Some(rest);
        }
    }
}

fn git_clean_forces(arg: &str) -> bool {
    arg == "--force" || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('f'))
}

fn git_is_blocked(args: &[String], push_allowed: bool) -> bool {
    let Some((subcommand, later)) = git_subcommand(args).and_then(|rest| rest.split_first()) else {
        return false;
    };
    match subcommand.as_str() {
        "push" => !push_allowed,
        "reset" => later.iter().any(|arg| arg == "--hard"),
        "clean" => later.iter().any(|arg| git_clean_forces(arg)),
        _ => false,
    }
}

#[derive(Default)]
struct RmOptions {
    recursive: bool,
    no_preserve_root: bool,
    targets: Vec<String>,
}

fn parse_rm(args: &[String]) -> RmOptions {
    let mut options = RmOptions::default();
    let mut rest = args;
    while let Some((arg, tail)) = rest.split_first() {
        rest = tail;
        if arg == "--" {
            options.targets.extend(tail.iter().cloned());
            break;
        }
        if arg == "-" {
            options.targets.push(arg.clone());
        } else if arg.starts_with("--") {
            options.recursive |= arg == "--recursive";
            options.no_preserve_root |= arg == "--no-preserve-root";
        } else if arg.starts_with('-') {
            options.recursive |= arg.contains('r') || arg.contains('R');
        } else {
            options.targets.push(arg.clone());
        }
    }
    options
}

/// Lexical only: no filesystem access, no symlinks, no `..` above the root.
fn normalize(path: &Path) -> PathBuf {
    let mut normal: Vec<Component> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(normal.last(), Some(Component::Normal(_))) {
                    normal.pop();
                }
            }
            other => normal.push(other),
        }
    }
    normal.iter().collect()
}

fn strictly_inside(path: &Path, base: &Path) -> bool {
    path.starts_with(base) && path != base
}

/// Folders of the checkout a worker has no business removing: the repository
/// itself and the runs onerig keeps, which are the owner's when a run works in
/// their checkout.
const KEPT_FOLDERS: [&str; 2] = [".git", ".onerig"];

fn target_is_unsafe(target: &str, cwd: &Path, root: &Path, temp: &Path) -> bool {
    if target.starts_with('~') {
        return true;
    }
    let path = normalize(&cwd.join(target));
    path == *root
        || KEPT_FOLDERS
            .iter()
            .any(|kept| path.starts_with(root.join(kept)))
        || (!strictly_inside(&path, root) && !strictly_inside(&path, temp))
}

fn rm_is_blocked(args: &[String], cwd: &Path, root: &Path, temp: &Path) -> bool {
    let options = parse_rm(args);
    if options.no_preserve_root {
        return true;
    }
    if !options.recursive {
        return false;
    }
    let root = normalize(root);
    let temp = normalize(temp);
    options
        .targets
        .iter()
        .any(|target| target_is_unsafe(target, cwd, &root, &temp))
}

#[cfg(unix)]
const SCRIPT_NAMES: [&str; 3] = ["rm", "git", "sudo"];

#[cfg(unix)]
fn script_content(name: &str, onerig_exe: &Path) -> String {
    let exe = onerig_exe.to_string_lossy().replace('\'', "'\\''");
    format!("#!/bin/sh\nexec '{exe}' __guard {name} \"$@\"\n")
}

#[cfg(unix)]
fn scripts_hash(contents: &[String; 3]) -> String {
    let mut hasher = DefaultHasher::new();
    for content in contents {
        content.hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

/// The scripts never change once written, so a hash names their directory.
#[cfg(unix)]
pub fn install(data_home: &Path, onerig_exe: &Path) -> std::io::Result<PathBuf> {
    let contents: [String; 3] = SCRIPT_NAMES.map(|name| script_content(name, onerig_exe));
    let hex = scripts_hash(&contents);
    let guard_dir = data_home.join("onerig").join("guard");
    let final_dir = guard_dir.join(&hex);
    if SCRIPT_NAMES
        .iter()
        .all(|name| final_dir.join(name).is_file())
    {
        return Ok(final_dir);
    }
    let temp_dir = guard_dir.join(format!("{hex}.tmp-{}", std::process::id()));
    write_scripts(&temp_dir, &contents)?;
    match std::fs::rename(&temp_dir, &final_dir) {
        Ok(()) => Ok(final_dir),
        Err(_) if final_dir.exists() => {
            let _ = std::fs::remove_dir_all(&temp_dir);
            Ok(final_dir)
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&temp_dir);
            Err(error)
        }
    }
}

#[cfg(unix)]
fn write_scripts(dir: &Path, contents: &[String; 3]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dir)?;
    for (name, content) in SCRIPT_NAMES.iter().zip(contents) {
        let path = dir.join(name);
        std::fs::write(&path, content)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn install(_data_home: &Path, _onerig_exe: &Path) -> std::io::Result<PathBuf> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the guard scripts need a POSIX shell",
    ))
}

pub struct ShimEnv {
    pub cwd: PathBuf,
    pub root: PathBuf,
    pub temp: PathBuf,
    pub path: Option<std::ffi::OsString>,
    pub guard_dir: Option<PathBuf>,
    /// `ONERIG_GUARD_PUSH=1`: the job's `[run] worker_push` lets `git push`.
    pub push_allowed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ShimAction {
    Block(String),
    Exec(PathBuf),
    NotFound,
}

/// The text every guard script carries, so a script on `PATH` is never run as
/// the real program even when `ONERIG_GUARD_DIR` was lost.
const GUARD_MARK: &[u8] = b"__guard";

/// What `run_shim` would do for one command line, decided without side effects.
pub fn plan_shim(name: &str, args: &[String], env: &ShimEnv) -> ShimAction {
    if let Verdict::Block(shown) =
        decide(name, args, &env.cwd, &env.root, &env.temp, env.push_allowed)
    {
        return ShimAction::Block(shown);
    }
    match find_program(name, env) {
        Some(path) => ShimAction::Exec(path),
        None => ShimAction::NotFound,
    }
}

fn find_program(name: &str, env: &ShimEnv) -> Option<PathBuf> {
    let path = env.path.as_ref()?;
    std::env::split_paths(path)
        .filter(|dir| Some(dir.as_path()) != env.guard_dir.as_deref())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file() && !is_guard_script(candidate))
}

/// A file that cannot be read is not a guard script: it is left to fail when
/// the real program is started.
fn is_guard_script(path: &Path) -> bool {
    use std::io::Read;

    std::fs::File::open(path).ok().is_some_and(|file| {
        let mut head = Vec::new();
        file.take(512).read_to_end(&mut head).ok().is_some_and(|_| {
            head.windows(GUARD_MARK.len())
                .any(|window| window == GUARD_MARK)
        })
    })
}

pub fn run_shim(name: &str, args: &[String]) -> i32 {
    let env = shim_env();
    act(plan_shim(name, args, &env), args, &env.root, name)
}

fn shim_env() -> ShimEnv {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let root = std::env::var_os("ONERIG_GUARD_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd.clone());
    ShimEnv {
        cwd,
        root,
        temp: std::env::temp_dir(),
        path: std::env::var_os("PATH"),
        guard_dir: std::env::var_os("ONERIG_GUARD_DIR").map(PathBuf::from),
        push_allowed: std::env::var_os("ONERIG_GUARD_PUSH").is_some_and(|value| value == "1"),
    }
}

fn act(action: ShimAction, args: &[String], root: &Path, name: &str) -> i32 {
    match action {
        ShimAction::Block(shown) => {
            eprintln!(
                "onerig blocked \"{shown}\": destructive commands are not allowed in worker runs; leave this step to the owner."
            );
            log_block(root, &shown);
            1
        }
        ShimAction::NotFound => {
            eprintln!("onerig guard: {name} not found on PATH");
            127
        }
        ShimAction::Exec(path) => exec_program(&path, args),
    }
}

fn log_block(root: &Path, line: &str) {
    let dir = root.join(".onerig");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut log) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("guard.log"))
    else {
        return;
    };
    let _ = writeln!(log, "{line}");
}

#[cfg(unix)]
fn exec_program(path: &Path, args: &[String]) -> i32 {
    use std::os::unix::process::CommandExt;

    let error = std::process::Command::new(path).args(args).exec();
    eprintln!("onerig guard: cannot run {}: {error}", path.display());
    126
}

#[cfg(not(unix))]
fn exec_program(path: &Path, args: &[String]) -> i32 {
    std::process::Command::new(path)
        .args(args)
        .status()
        .map_or(126, |status| status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/work/job";
    const TEMP: &str = "/tmp/onerig-temp";

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn decide_in(program: &str, values: &[&str]) -> Verdict {
        decide(
            program,
            &args(values),
            Path::new(ROOT),
            Path::new(ROOT),
            Path::new(TEMP),
            false,
        )
    }

    fn decide_pushing(program: &str, values: &[&str]) -> Verdict {
        decide(
            program,
            &args(values),
            Path::new(ROOT),
            Path::new(ROOT),
            Path::new(TEMP),
            true,
        )
    }

    fn blocked(program: &str, values: &[&str]) -> Verdict {
        let line = std::iter::once(program)
            .chain(values.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        Verdict::Block(line)
    }

    #[test]
    fn sudo_is_always_blocked() {
        let verdict = decide_in("sudo", &["rm", "-rf", "/"]);

        assert_eq!(verdict, blocked("sudo", &["rm", "-rf", "/"]));
    }

    #[test]
    fn git_push_is_blocked() {
        let verdict = decide_in("git", &["push"]);

        assert_eq!(verdict, blocked("git", &["push"]));
    }

    #[test]
    fn git_push_after_a_directory_option_is_blocked() {
        let verdict = decide_in("git", &["-C", "x", "push"]);

        assert_eq!(verdict, blocked("git", &["-C", "x", "push"]));
    }

    #[test]
    fn git_push_after_a_config_option_is_blocked() {
        let verdict = decide_in("git", &["-c", "a=b", "push"]);

        assert_eq!(verdict, blocked("git", &["-c", "a=b", "push"]));
    }

    #[test]
    fn git_push_after_a_git_dir_option_is_blocked() {
        let verdict = decide_in("git", &["--git-dir=/x", "push"]);

        assert_eq!(verdict, blocked("git", &["--git-dir=/x", "push"]));
    }

    #[test]
    fn git_push_after_several_global_options_is_blocked() {
        let verdict = decide_in("git", &["-C", "x", "-c", "a=b", "--no-pager", "push"]);

        assert_eq!(
            verdict,
            blocked("git", &["-C", "x", "-c", "a=b", "--no-pager", "push"])
        );
    }

    #[test]
    fn git_status_is_allowed() {
        assert_eq!(decide_in("git", &["status"]), Verdict::Allow);
    }

    #[test]
    fn worker_push_allows_the_push_but_keeps_the_other_blocks() {
        assert_eq!(decide_pushing("git", &["push"]), Verdict::Allow);
        assert_eq!(
            decide_pushing("git", &["push", "origin", "HEAD:dev"]),
            Verdict::Allow
        );
        assert_eq!(
            decide_pushing("git", &["reset", "--hard"]),
            blocked("git", &["reset", "--hard"])
        );
        assert_eq!(
            decide_pushing("sudo", &["rm", "-rf", "/"]),
            blocked("sudo", &["rm", "-rf", "/"])
        );
    }

    #[test]
    fn git_reset_soft_is_allowed() {
        assert_eq!(
            decide_in("git", &["reset", "--soft", "HEAD~1"]),
            Verdict::Allow
        );
    }

    #[test]
    fn git_clean_dry_run_is_allowed() {
        assert_eq!(decide_in("git", &["clean", "-n"]), Verdict::Allow);
    }

    #[test]
    fn git_without_arguments_is_allowed() {
        assert_eq!(decide_in("git", &[]), Verdict::Allow);
    }

    #[test]
    fn rm_of_the_repository_or_the_runs_is_blocked() {
        for (target, blocked) in [
            (".git", true),
            (".git/refs", true),
            ("./.onerig", true),
            (".github", false),
            ("sub/.git", false),
        ] {
            let args = ["-rf".to_string(), target.to_string()];
            let root = Path::new("/work/shop");
            let verdict = decide("rm", &args, root, root, Path::new("/tmp"), false);
            assert_eq!(verdict != Verdict::Allow, blocked, "{target}");
        }
    }

    #[test]
    fn git_reset_hard_is_blocked() {
        let verdict = decide_in("git", &["reset", "--hard", "HEAD~1"]);

        assert_eq!(verdict, blocked("git", &["reset", "--hard", "HEAD~1"]));
    }

    #[test]
    fn git_clean_force_is_blocked() {
        let verdict = decide_in("git", &["clean", "-f"]);

        assert_eq!(verdict, blocked("git", &["clean", "-f"]));
    }

    #[test]
    fn git_clean_force_with_directories_is_blocked() {
        let verdict = decide_in("git", &["clean", "-fd"]);

        assert_eq!(verdict, blocked("git", &["clean", "-fd"]));
    }

    #[test]
    fn git_clean_force_long_option_is_blocked() {
        let verdict = decide_in("git", &["clean", "--force"]);

        assert_eq!(verdict, blocked("git", &["clean", "--force"]));
    }

    #[test]
    fn rm_of_a_file_is_allowed() {
        assert_eq!(decide_in("rm", &["a.txt"]), Verdict::Allow);
    }

    #[test]
    fn rm_force_of_a_file_is_allowed() {
        assert_eq!(decide_in("rm", &["-f", "a.txt"]), Verdict::Allow);
    }

    #[test]
    fn rm_recursive_force_of_a_folder_inside_the_root_is_allowed() {
        assert_eq!(decide_in("rm", &["-rf", "build"]), Verdict::Allow);
    }

    #[test]
    fn rm_recursive_force_of_a_upper_case_cluster_is_allowed_inside_the_root() {
        assert_eq!(decide_in("rm", &["-Rf", "build"]), Verdict::Allow);
    }

    #[test]
    fn rm_recursive_force_of_the_root_itself_is_blocked() {
        let verdict = decide_in("rm", &["-rf", "."]);

        assert_eq!(verdict, blocked("rm", &["-rf", "."]));
    }

    #[test]
    fn rm_recursive_force_of_the_parent_is_blocked() {
        let verdict = decide_in("rm", &["-rf", ".."]);

        assert_eq!(verdict, blocked("rm", &["-rf", ".."]));
    }

    #[test]
    fn rm_recursive_force_through_argument_pairs_is_blocked() {
        let verdict = decide_in("rm", &["-r", "-f", "../x"]);

        assert_eq!(verdict, blocked("rm", &["-r", "-f", "../x"]));
    }

    #[test]
    fn rm_recursive_force_of_a_path_outside_the_root_is_blocked() {
        let verdict = decide_in("rm", &["-rf", "/etc"]);

        assert_eq!(verdict, blocked("rm", &["-rf", "/etc"]));
    }

    #[test]
    fn rm_recursive_force_of_a_path_inside_the_temp_directory_is_allowed() {
        assert_eq!(
            decide_in("rm", &["-rf", &format!("{TEMP}/x")]),
            Verdict::Allow
        );
    }

    #[test]
    fn rm_recursive_force_of_the_temp_directory_itself_is_blocked() {
        let verdict = decide_in("rm", &["-rf", TEMP]);

        assert_eq!(verdict, blocked("rm", &["-rf", TEMP]));
    }

    #[test]
    fn rm_recursive_force_of_a_home_path_is_blocked() {
        let verdict = decide_in("rm", &["-rf", "~/x"]);

        assert_eq!(verdict, blocked("rm", &["-rf", "~/x"]));
    }

    #[test]
    fn rm_no_preserve_root_is_blocked() {
        let verdict = decide_in("rm", &["--no-preserve-root", "-rf", "/"]);

        assert_eq!(verdict, blocked("rm", &["--no-preserve-root", "-rf", "/"]));
    }

    #[test]
    fn rm_recursive_force_after_a_double_dash_is_allowed_inside_the_root() {
        assert_eq!(decide_in("rm", &["-rf", "--", "-weird"]), Verdict::Allow);
    }

    #[test]
    fn parse_rm_allows_force_without_recursive() {
        // Not recursive, so even a target outside the root does not matter.
        assert_eq!(decide_in("rm", &["--force", "/etc/x"]), Verdict::Allow);
    }

    #[test]
    fn parse_rm_blocks_recursive_root_target() {
        let verdict = decide_in("rm", &["--recursive", "--force", "/etc"]);

        assert_eq!(verdict, blocked("rm", &["--recursive", "--force", "/etc"]));
    }

    #[test]
    fn parse_rm_allows_verbose_file() {
        assert_eq!(decide_in("rm", &["--verbose", "a.txt"]), Verdict::Allow);
    }

    #[test]
    fn the_shown_command_line_replaces_line_breaks_with_spaces() {
        let verdict = decide_in("sudo", &["a\nb", "c\rd"]);

        assert_eq!(verdict, blocked("sudo", &["a", "b", "c", "d"]));
    }

    #[cfg(unix)]
    fn expected_script(name: &str, exe: &str) -> String {
        let escaped = exe.replace('\'', "'\\''");
        format!("#!/bin/sh\nexec '{escaped}' __guard {name} \"$@\"\n")
    }

    #[cfg(unix)]
    fn script_files() -> [&'static str; 3] {
        ["rm", "git", "sudo"]
    }

    #[cfg(unix)]
    #[test]
    fn install_writes_three_executable_scripts_into_a_content_named_directory() {
        use std::os::unix::fs::PermissionsExt;

        let data = tempfile::tempdir().expect("create the data home");
        let exe = "/opt/onerig/bin/onerig";

        let dir = install(data.path(), Path::new(exe)).expect("install the scripts");

        for name in script_files() {
            let path = dir.join(name);
            let content = std::fs::read_to_string(&path).expect("read a script");
            let mode = std::fs::metadata(&path)
                .expect("read the mode")
                .permissions()
                .mode();
            assert_eq!(content, expected_script(name, exe));
            assert_eq!(mode & 0o777, 0o755);
        }
        let guard_root = data.path().join("onerig").join("guard");
        assert_eq!(dir.parent(), Some(guard_root.as_path()));
        let hex = dir.file_name().expect("a directory name").to_string_lossy();
        assert_eq!(hex.len(), 16);
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_second_install_returns_the_same_directory() {
        let data = tempfile::tempdir().expect("create the data home");
        let exe = Path::new("/opt/onerig/bin/onerig");

        let first = install(data.path(), exe).expect("install once");
        let second = install(data.path(), exe).expect("install twice");

        assert_eq!(second, first);
    }

    fn shim_env(dir: &Path) -> ShimEnv {
        ShimEnv {
            cwd: dir.to_path_buf(),
            root: dir.to_path_buf(),
            temp: dir.join("tmp"),
            path: None,
            guard_dir: None,
            push_allowed: false,
        }
    }

    fn with_path(mut env: ShimEnv, dirs: &[&Path]) -> ShimEnv {
        env.path = Some(std::env::join_paths(dirs.iter().copied()).expect("join the test PATH"));
        env
    }

    fn stub(dir: &Path, name: &str, content: &str) -> PathBuf {
        std::fs::create_dir_all(dir).expect("create a stub directory");
        let path = dir.join(name);
        std::fs::write(&path, content).expect("write a stub program");
        path
    }

    const NOT_A_GUARD: &str = "#!/bin/sh\nexit 0\n";
    const GUARD: &str = "#!/bin/sh\nexec '/x' __guard git \"$@\"\n";

    #[test]
    fn a_blocked_command_plans_a_block() {
        let dir = tempfile::tempdir().expect("create a directory");

        let action = plan_shim("sudo", &args(&["rm", "-rf", "/"]), &shim_env(dir.path()));

        assert_eq!(action, ShimAction::Block("sudo rm -rf /".into()));
    }

    #[test]
    fn an_allowed_command_plans_the_first_real_program() {
        let dir = tempfile::tempdir().expect("create a directory");
        let bin = dir.path().join("bin");
        let git = stub(&bin, "git", NOT_A_GUARD);
        let env = with_path(shim_env(dir.path()), &[bin.as_path()]);

        assert_eq!(
            plan_shim("git", &args(&["status"]), &env),
            ShimAction::Exec(git)
        );
    }

    #[test]
    fn the_guard_directory_is_skipped_even_when_it_holds_the_program() {
        let dir = tempfile::tempdir().expect("create a directory");
        let guard = dir.path().join("guard");
        let bin = dir.path().join("bin");
        stub(&guard, "git", GUARD);
        let real = stub(&bin, "git", NOT_A_GUARD);
        let mut env = with_path(shim_env(dir.path()), &[guard.as_path(), bin.as_path()]);
        env.guard_dir = Some(guard);

        assert_eq!(
            plan_shim("git", &args(&["status"]), &env),
            ShimAction::Exec(real)
        );
    }

    #[test]
    fn a_guard_script_outside_the_guard_directory_is_skipped() {
        let dir = tempfile::tempdir().expect("create a directory");
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        stub(&first, "git", GUARD);
        let real = stub(&second, "git", NOT_A_GUARD);
        let env = with_path(shim_env(dir.path()), &[first.as_path(), second.as_path()]);

        assert_eq!(
            plan_shim("git", &args(&["status"]), &env),
            ShimAction::Exec(real)
        );
    }

    #[cfg(unix)]
    #[test]
    fn is_guard_script_ignores_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: geteuid takes no arguments, touches no memory, and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().expect("create a directory");
        let bin = dir.path().join("bin");
        let git = stub(&bin, "git", "__guard");
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o000))
            .expect("make the stub unreadable");
        let env = with_path(shim_env(dir.path()), &[bin.as_path()]);

        assert_eq!(
            plan_shim("git", &args(&["status"]), &env),
            ShimAction::Exec(git)
        );
    }

    #[test]
    fn no_matching_program_plans_not_found() {
        let dir = tempfile::tempdir().expect("create a directory");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).expect("create the stub directory");
        let env = with_path(shim_env(dir.path()), &[bin.as_path()]);

        assert_eq!(
            plan_shim("git", &args(&["status"]), &env),
            ShimAction::NotFound
        );
    }

    #[test]
    fn act_writes_the_blocked_line_into_the_root_and_returns_one() {
        let root = tempfile::tempdir().expect("create a root");

        let code = act(
            ShimAction::Block("git push".into()),
            &args(&["push"]),
            root.path(),
            "git",
        );

        assert_eq!(code, 1);
        assert_eq!(
            std::fs::read_to_string(root.path().join(".onerig").join("guard.log"))
                .expect("read the guard log"),
            "git push\n"
        );
    }

    #[test]
    fn act_returns_127_for_a_program_that_was_not_found() {
        let root = tempfile::tempdir().expect("create a root");

        let code = act(ShimAction::NotFound, &args(&["status"]), root.path(), "git");

        assert_eq!(code, 127);
    }

    #[test]
    fn a_missing_path_plans_not_found() {
        let dir = tempfile::tempdir().expect("create a directory");

        assert_eq!(
            plan_shim("git", &args(&["status"]), &shim_env(dir.path())),
            ShimAction::NotFound
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_quote_in_the_exe_path_is_escaped_in_the_scripts() {
        let data = tempfile::tempdir().expect("create the data home");
        let exe = "/opt/onerig/own'er";

        let dir = install(data.path(), Path::new(exe)).expect("install the scripts");

        let content = std::fs::read_to_string(dir.join("rm")).expect("read the script");
        assert_eq!(content, expected_script("rm", exe),);
        assert_eq!(
            content,
            "#!/bin/sh\nexec '/opt/onerig/own'\\''er' __guard rm \"$@\"\n"
        );
    }
}
