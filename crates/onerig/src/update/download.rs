//! The update of an onerig that came as a download (design packages 3): the
//! newest GitHub Release, checked, put in the place of the running program.

use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::{SEARCH_LIMIT, is_newer, parse_version};

pub(super) const RELEASES: &str = "https://github.com/NecmiKural/onerig/releases";
/// shortcut: Ctrl-C is not seen during a download, which this alone ends; read
/// the body in pieces when someone's line makes that matter.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(300);
/// An archive has 6 MB today.
const SIZE_LIMIT: u64 = 100 * 1024 * 1024;

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(crate::remote::telegram::agent_config())
}

/// The version in the address that `releases/latest` redirects to.
pub(super) fn latest(releases: &str) -> Option<String> {
    let response = agent()
        .get(format!("{releases}/latest"))
        .config()
        .max_redirects(0)
        .timeout_global(Some(SEARCH_LIMIT))
        .build()
        .call()
        .ok()?;
    let address = response.headers().get("location")?.to_str().ok()?;
    let version = address.rsplit_once("/tag/v")?.1;
    parse_version(version).map(|_| version.to_string())
}

/// Puts the newest release in the place of `exe`; with `current` the newest
/// already, does nothing. An `Err` says why `exe` is still the old one.
pub(super) fn renew(releases: &str, target: &str, exe: &Path, current: &str) -> Result<(), String> {
    let version = latest(releases).ok_or("cannot ask GitHub for the newest onerig")?;
    if !is_newer(current, &version) {
        return Ok(());
    }
    println!("updating onerig from {current} to {version}");
    // Beside the program, so putting the new one in place is a rename.
    let work = exe.with_file_name(".onerig-update");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir(&work).map_err(|error| {
        let folder = exe.parent().unwrap_or(exe);
        format!("cannot write in {}: {error}", folder.display())
    })?;
    let release = format!("{releases}/download/v{version}");
    let done = renew_in(&work, &release, target, exe, &version);
    let _ = fs::remove_dir_all(&work);
    done
}

fn renew_in(
    work: &Path,
    release: &str,
    target: &str,
    exe: &Path,
    version: &str,
) -> Result<(), String> {
    let archive = archive_of("onerig", target);
    let onerig = format!("onerig{EXE_SUFFIX}");
    let gateway = format!("onerig-gateway{EXE_SUFFIX}");
    download(work, release, &archive)?;
    unpack(work, &archive, &[&onerig, &gateway])?;
    let answer = version_of(&work.join(&onerig));
    if answer != format!("onerig {version}") {
        return Err(format!(
            "the downloaded onerig does not start here: {answer}"
        ));
    }
    let window_place = exe.with_file_name(format!("onerig-desktop{EXE_SUFFIX}"));
    if window_place.exists() {
        renew_window(work, release, target, &window_place);
    }
    let gateway_place = exe.with_file_name(&gateway);
    if gateway_place.exists() {
        put(&work.join(&gateway), &gateway_place)?;
    }
    put(&work.join(&onerig), exe)
}

fn archive_of(package: &str, target: &str) -> String {
    let kind = if cfg!(windows) { "zip" } else { "tar.gz" };
    format!("{package}-{target}.{kind}")
}

/// Not every release has the window: without it onerig is renewed alone.
fn renew_window(work: &Path, release: &str, target: &str, place: &Path) {
    let archive = archive_of("onerig-desktop", target);
    let window = format!("onerig-desktop{EXE_SUFFIX}");
    let done = download(work, release, &archive)
        .and_then(|()| unpack(work, &archive, &[&window]))
        .and_then(|()| put(&work.join(&window), place));
    if let Err(why) = done {
        println!("{why}; the desktop window was not updated");
    }
}

/// Saves the archive in `work`, once it is the one its release names.
fn download(work: &Path, release: &str, archive: &str) -> Result<(), String> {
    println!("downloading {release}/{archive}");
    let sums = fetch(&format!("{release}/SHA256SUMS"))?;
    let bytes = fetch(&format!("{release}/{archive}"))?;
    check(&String::from_utf8_lossy(&sums), archive, &bytes)?;
    fs::write(work.join(archive), bytes).map_err(|error| format!("cannot save {archive}: {error}"))
}

fn fetch(address: &str) -> Result<Vec<u8>, String> {
    let failed = |why: String| format!("cannot download {address}: {why}");
    let mut response = agent()
        .get(address)
        .config()
        .timeout_global(Some(DOWNLOAD_LIMIT))
        .build()
        .call()
        .map_err(|error| failed(error.to_string()))?;
    if response.status() != 200 {
        return Err(failed(format!("HTTP {}", response.status().as_u16())));
    }
    let body = response.body_mut().with_config().limit(SIZE_LIMIT);
    body.read_to_vec()
        .map_err(|error| failed(error.to_string()))
}

/// Compares a file with its line in `SHA256SUMS`, `<sum>  <name>`.
fn check(sums: &str, name: &str, bytes: &[u8]) -> Result<(), String> {
    let wanted = sums
        .lines()
        .filter_map(|line| line.split_once("  "))
        .find_map(|(sum, file)| (file == name).then_some(sum))
        .ok_or_else(|| format!("{name} is not in SHA256SUMS"))?;
    if format!("{:x}", Sha256::digest(bytes)) == wanted {
        Ok(())
    } else {
        Err(format!("{name} does not have the checksum of its release"))
    }
}

/// Windows' own tar reads a zip; another one on the `PATH` may not.
fn tar() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
            .join("System32")
            .join("tar.exe")
    } else {
        "tar".into()
    }
}

fn unpack(work: &Path, archive: &str, names: &[&str]) -> Result<(), String> {
    let status = Command::new(tar())
        .args(["-xf", archive])
        .args(names)
        .current_dir(work)
        .stdin(Stdio::null())
        .status()
        .map_err(|error| format!("cannot run tar: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("tar cannot unpack {archive} ({status})"))
    }
}

/// What a program answers to `--version`, or why it does not start.
fn version_of(program: &Path) -> String {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output();
    match output {
        Ok(output) => {
            let said = [output.stdout, output.stderr].concat();
            String::from_utf8_lossy(&said).trim().to_string()
        }
        Err(error) => error.to_string(),
    }
}

fn put(new: &Path, place: &Path) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("cannot replace {}: {error}", place.display());
    #[cfg(windows)]
    super::move_aside(place, std::process::id()).map_err(failed)?;
    fs::rename(new, place).map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    const TARGET: &str = "test-target";
    const ARCHIVE: &str = if cfg!(windows) {
        "onerig-test-target.zip"
    } else {
        "onerig-test-target.tar.gz"
    };

    /// GitHub's releases page with one release, 9.9.9.
    struct Page {
        releases: String,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Page {
        fn with(files: HashMap<String, Vec<u8>>) -> Page {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let releases = format!("http://{}/releases", server.server_addr());
            let tag = format!("Location: {releases}/tag/v9.9.9");
            let asked = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&asked);
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    let path = request.url().to_string();
                    seen.lock().unwrap().push(path.clone());
                    let _ = if path == "/releases/latest" {
                        let to = tag.parse::<tiny_http::Header>().unwrap();
                        request.respond(tiny_http::Response::empty(302).with_header(to))
                    } else if let Some(file) = path
                        .strip_prefix("/releases/download/v9.9.9/")
                        .and_then(|name| files.get(name))
                    {
                        request.respond(tiny_http::Response::from_data(file.clone()))
                    } else {
                        request.respond(tiny_http::Response::empty(404))
                    };
                }
            });
            Page { releases, asked }
        }

        /// A release with these packages, made from one program's text.
        fn releasing(program: &str, packages: &[&str]) -> Page {
            let mut files = HashMap::new();
            let mut sums = String::new();
            for package in packages {
                let name = archive_of(package, TARGET);
                let archive = packed(package, &name, program);
                sums += &format!("{:x}  {name}\n", Sha256::digest(&archive));
                files.insert(name, archive);
            }
            files.insert("SHA256SUMS".to_string(), sums.into_bytes());
            Page::with(files)
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    /// A package as `package.sh` packs it, every program with the same text.
    fn packed(package: &str, archive: &str, program: &str) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let mut names = vec![format!("{package}{EXE_SUFFIX}")];
        if package == "onerig" {
            names.push(format!("onerig-gateway{EXE_SUFFIX}"));
        }
        for name in &names {
            let path = dir.path().join(name);
            fs::write(&path, program).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let status = Command::new(tar())
            .arg(if cfg!(windows) { "-acf" } else { "-czf" })
            .arg(archive)
            .args(&names)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        fs::read(dir.path().join(archive)).unwrap()
    }

    fn installed(dir: &Path, names: &[&str]) -> PathBuf {
        for name in names {
            fs::write(
                dir.join(format!("{name}{EXE_SUFFIX}")),
                format!("old {name}"),
            )
            .unwrap();
        }
        dir.join(format!("onerig{EXE_SUFFIX}"))
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_newest_version_is_where_the_page_leads_to() {
        let page = Page::with(HashMap::new());
        assert_eq!(latest(&page.releases).as_deref(), Some("9.9.9"));
        assert_eq!(page.asked(), ["/releases/latest"]);

        // A page that leads nowhere, and nobody at the address.
        assert_eq!(latest(&format!("{}/none", page.releases)), None);
        assert_eq!(latest("http://127.0.0.1:1/releases"), None);
    }

    #[test]
    fn a_file_must_be_the_one_its_checksum_names() {
        let sums = format!(
            "{:x}  other.zip\n{:x}  a.zip\n",
            Sha256::digest("b"),
            Sha256::digest("a")
        );

        assert_eq!(check(&sums, "a.zip", b"a"), Ok(()));
        let changed = check(&sums, "a.zip", b"b").unwrap_err();
        assert!(
            changed.contains("a.zip") && changed.contains("checksum"),
            "{changed}"
        );
        let missing = check(&sums, "zip", b"a").unwrap_err();
        assert!(missing.contains("SHA256SUMS"), "{missing}");
    }

    #[test]
    fn a_new_program_takes_the_place_of_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let place = installed(dir.path(), &["onerig"]);
        let new = dir.path().join("new");
        fs::write(&new, "new onerig").unwrap();

        put(&new, &place).unwrap();
        assert_eq!(fs::read_to_string(&place).unwrap(), "new onerig");
        assert!(!new.exists());

        let message = put(&new, &place).unwrap_err();
        assert!(message.contains("cannot replace"), "{message}");
        assert_eq!(fs::read_to_string(&place).unwrap(), "new onerig");
    }

    #[test]
    fn a_program_that_does_not_start_replaces_nothing() {
        let page = Page::releasing("not a program", &["onerig"]);
        let dir = tempfile::tempdir().unwrap();
        let exe = installed(dir.path(), &["onerig"]);

        let message = renew(&page.releases, TARGET, &exe, "0.2.62").unwrap_err();

        assert!(message.contains("does not start here"), "{message}");
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old onerig");
        assert_eq!(names_in(dir.path()), [format!("onerig{EXE_SUFFIX}")]);
    }

    #[test]
    fn a_damaged_or_missing_download_replaces_nothing() {
        let sums = format!("{:x}  {ARCHIVE}\n", Sha256::digest("whole"));
        let damaged = Page::with(HashMap::from([
            (ARCHIVE.to_string(), b"half".to_vec()),
            ("SHA256SUMS".to_string(), sums.into_bytes()),
        ]));
        let missing = Page::with(HashMap::new());
        let dir = tempfile::tempdir().unwrap();
        let exe = installed(dir.path(), &["onerig"]);

        let message = renew(&damaged.releases, TARGET, &exe, "0.2.62").unwrap_err();
        assert!(message.contains("checksum"), "{message}");
        let message = renew(&missing.releases, TARGET, &exe, "0.2.62").unwrap_err();
        assert!(message.contains("HTTP 404"), "{message}");

        assert_eq!(fs::read_to_string(&exe).unwrap(), "old onerig");
        assert_eq!(names_in(dir.path()), [format!("onerig{EXE_SUFFIX}")]);
    }

    #[test]
    fn the_newest_onerig_downloads_nothing() {
        let page = Page::with(HashMap::new());
        let dir = tempfile::tempdir().unwrap();
        let exe = installed(dir.path(), &["onerig"]);

        assert_eq!(renew(&page.releases, TARGET, &exe, "9.9.9"), Ok(()));
        assert_eq!(page.asked(), ["/releases/latest"]);
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old onerig");
    }

    #[test]
    fn a_folder_that_cannot_be_written_to_is_found_before_the_download() {
        let page = Page::with(HashMap::new());
        let dir = tempfile::tempdir().unwrap();
        // A file where the program's folder should be: no folder can be made.
        let not_a_folder = dir.path().join("file");
        fs::write(&not_a_folder, "").unwrap();

        let message = renew(
            &page.releases,
            TARGET,
            &not_a_folder.join("onerig"),
            "0.2.62",
        )
        .unwrap_err();

        assert!(message.contains("cannot write in"), "{message}");
        assert_eq!(page.asked(), ["/releases/latest"]);
    }

    #[test]
    fn the_window_is_renewed_when_its_release_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        fs::create_dir(&work).unwrap();
        installed(dir.path(), &["onerig-desktop"]);
        let place = dir.path().join(format!("onerig-desktop{EXE_SUFFIX}"));
        let renew = |page: &Page| {
            let release = format!("{}/download/v9.9.9", page.releases);
            renew_window(&work, &release, TARGET, &place);
            fs::read_to_string(&place).unwrap()
        };

        let without = Page::releasing("new window", &["onerig"]);
        assert_eq!(renew(&without), "old onerig-desktop");
        let with = Page::releasing("new window", &["onerig", "onerig-desktop"]);
        assert_eq!(renew(&with), "new window");
    }

    #[cfg(unix)]
    #[test]
    fn a_newer_release_replaces_onerig_and_only_what_lies_beside_it() {
        let program = "#!/bin/sh\necho onerig 9.9.9\n";
        let page = Page::releasing(program, &["onerig", "onerig-desktop"]);
        let beside: [&[&str]; 3] = [
            &["onerig"],
            &["onerig", "onerig-gateway"],
            &["onerig", "onerig-desktop"],
        ];
        for names in beside {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed(dir.path(), names);
            // What an update that was cut off left behind is no obstacle.
            fs::create_dir(dir.path().join(".onerig-update")).unwrap();
            fs::write(dir.path().join(".onerig-update/onerig"), "half").unwrap();

            renew(&page.releases, TARGET, &exe, "0.2.62").unwrap();

            let mut sorted = names.to_vec();
            sorted.sort_unstable();
            assert_eq!(names_in(dir.path()), sorted);
            for name in names {
                let output = Command::new(dir.path().join(name)).output().unwrap();
                assert_eq!(output.stdout, b"onerig 9.9.9\n");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_release_without_the_window_still_renews_onerig() {
        let page = Page::releasing("#!/bin/sh\necho onerig 9.9.9\n", &["onerig"]);
        let dir = tempfile::tempdir().unwrap();
        let exe = installed(dir.path(), &["onerig", "onerig-desktop"]);

        assert_eq!(renew(&page.releases, TARGET, &exe, "0.2.62"), Ok(()));

        assert_eq!(version_of(&exe), "onerig 9.9.9");
        let window = fs::read_to_string(dir.path().join("onerig-desktop")).unwrap();
        assert_eq!(window, "old onerig-desktop");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_of_another_version_replaces_nothing() {
        let page = Page::releasing("#!/bin/sh\necho onerig 9.9.8\n", &["onerig"]);
        let dir = tempfile::tempdir().unwrap();
        let exe = installed(dir.path(), &["onerig"]);

        let message = renew(&page.releases, TARGET, &exe, "0.2.62").unwrap_err();

        assert!(message.contains("onerig 9.9.8"), "{message}");
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old onerig");
    }
}
