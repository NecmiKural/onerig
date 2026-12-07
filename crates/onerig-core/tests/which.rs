//! `process::which` against a real, temporary `PATH`.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use onerig_core::process;

#[test]
fn which_finds_a_runnable_program_on_the_temporary_path_and_not_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("tool");
    std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Neither a directory nor a plain file with the same name is runnable.
    std::fs::create_dir(dir.path().join("foldered")).unwrap();
    std::fs::write(dir.path().join("plain"), "").unwrap();
    let path = std::env::join_paths([dir.path()]).unwrap();

    // SAFETY: this test binary runs no other test and starts no thread that
    // reads the environment; the whole process ends when it returns.
    unsafe {
        std::env::set_var("PATH", path);
    }

    assert_eq!(process::which(Path::new("tool")), Some(bin));
    assert_eq!(process::which(Path::new("missing")), None);
    assert_eq!(process::which(Path::new("foldered")), None);
    assert_eq!(process::which(Path::new("plain")), None);
}
