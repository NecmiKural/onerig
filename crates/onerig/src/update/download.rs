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
    let kind = if cfg!(windows) { "zip" } else { "tar.gz" };
    let archive = format!("onerig-{target}.{kind}");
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
    let gateway_place = exe.with_file_name(&gateway);
    if gateway_place.exists() {
        put(&work.join(&gateway), &gateway_place)?;
    }
    put(&work.join(&onerig), exe)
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

        /// The release as `package.sh` makes it, from a program's text.
        fn releasing(program: &str) -> Page {
            let dir = tempfile::tempdir().unwrap();
            let names = [
                format!("onerig{EXE_SUFFIX}"),
                format!("onerig-gateway{EXE_SUFFIX}"),
            ];
            for name in &names {
                let path = dir.path().join(name);
                fs::write(&path, program).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            let packed = Command::new(tar())
                .arg(if cfg!(windows) { "-acf" } else { "-czf" })
                .arg(ARCHIVE)
                .args(&names)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(packed.success());
            let archive = fs::read(dir.path().join(ARCHIVE)).unwrap();
            let sums = format!("{:x}  {ARCHIVE}\n", Sha256::digest(&archive));
            Page::with(HashMap::from([
                (ARCHIVE.to_string(), archive),
                ("SHA256SUMS".to_string(), sums.into_bytes()),
            ]))
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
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
        let page = Page::releasing("not a program");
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

    #[cfg(unix)]
    #[test]
    fn a_newer_release_replaces_onerig_and_only_the_gateway_that_is_there() {
        let page = Page::releasing("#!/bin/sh\necho onerig 9.9.9\n");
        for gateway in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let names: &[&str] = if gateway {
                &["onerig", "onerig-gateway"]
            } else {
                &["onerig"]
            };
            let exe = installed(dir.path(), names);
            // What an update that was cut off left behind is no obstacle.
            fs::create_dir(dir.path().join(".onerig-update")).unwrap();
            fs::write(dir.path().join(".onerig-update/onerig"), "half").unwrap();

            renew(&page.releases, TARGET, &exe, "0.2.62").unwrap();

            assert_eq!(names_in(dir.path()), names);
            for name in names {
                let output = Command::new(dir.path().join(name)).output().unwrap();
                assert_eq!(output.stdout, b"onerig 9.9.9\n");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_of_another_version_replaces_nothing() {
        let page = Page::releasing("#!/bin/sh\necho onerig 9.9.8\n");
        let dir = tempfile::tempdir().unwrap();
        let exe = installed(dir.path(), &["onerig"]);

        let message = renew(&page.releases, TARGET, &exe, "0.2.62").unwrap_err();

        assert!(message.contains("onerig 9.9.8"), "{message}");
        assert_eq!(fs::read_to_string(&exe).unwrap(), "old onerig");
    }
}
