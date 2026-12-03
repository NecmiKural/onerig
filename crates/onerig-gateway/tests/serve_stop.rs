#![cfg(unix)]

//! A clean stop on a signal (design section 6): the real `serve` command
//! stops taking requests, deletes the status file, keeps the endpoint
//! record and exits 0 on Ctrl-C (SIGINT) or SIGTERM.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn write_config(dir: &Path, port: u16) -> PathBuf {
    let path = dir.join("gateway.toml");
    std::fs::write(
        &path,
        format!(
            r#"listen = "127.0.0.1:{port}"

[upstreams.a]
api = "messages"
url = "https://api.anthropic.com"

[groups.g]
api = "messages"
members = [{{ upstream = "a", model = "m" }}]
"#
        ),
    )
    .unwrap();
    path
}

fn serve(config: &Path, data_home: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_onerig-gateway"))
        .args(["serve", "--config"])
        .arg(config)
        .env("XDG_DATA_HOME", data_home)
        .env("HOME", data_home)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn wait_for_status(child: &mut Child, data_home: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while onerig_core::gateway::read_status(data_home).is_none() {
        if Instant::now() >= deadline {
            kill(child);
            panic!("the gateway wrote no status file within 10 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait().unwrap() {
            Some(status) => return status,
            None if Instant::now() >= deadline => {
                kill(child);
                panic!("the gateway did not stop within 10 s");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn stop_with(signal: &str) {
    let data_home = tempfile::tempdir().unwrap();
    let config_home = tempfile::tempdir().unwrap();
    let config = write_config(config_home.path(), free_port());
    let mut child = serve(&config, data_home.path());

    // `serve` watches the signals before it starts, so once the status
    // file is there a signal is handled, not left to its default action.
    wait_for_status(&mut child, data_home.path());

    let killed = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success(), "kill {signal} failed");

    let exit = wait_for_exit(&mut child);

    assert_eq!(exit.code(), Some(0));
    assert!(!onerig_core::gateway::status_path(data_home.path()).exists());
    assert!(onerig_core::gateway::endpoint_path(data_home.path()).exists());
}

#[test]
fn sigint_stops_the_gateway_cleanly() {
    stop_with("-INT");
}

#[test]
fn sigterm_stops_the_gateway_cleanly() {
    stop_with("-TERM");
}
