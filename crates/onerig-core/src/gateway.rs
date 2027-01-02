//! The files `onerig-gateway` and onerig share (design sections 5, 6 and 8):
//! the endpoint record, the token, the status file and the lane's key.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The address the companion listens on unless its configuration says otherwise.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:4610";
/// What a gateway lane sends when it is not ours or the token cannot be read.
pub const FALLBACK_KEY: &str = "onerig";

/// `<data home>/onerig/gateway`.
pub fn dir(data_home: &Path) -> PathBuf {
    data_home.join("onerig").join("gateway")
}

/// The token every request to our gateway carries.
pub fn token_path(data_home: &Path) -> PathBuf {
    dir(data_home).join("token")
}

/// The lasting record of where the gateway listens.
pub fn endpoint_path(data_home: &Path) -> PathBuf {
    dir(data_home).join("endpoint.json")
}

/// The state the companion reports while it runs.
pub fn status_path(data_home: &Path) -> PathBuf {
    dir(data_home).join("status.json")
}

/// One line per upstream attempt.
pub fn log_path(data_home: &Path) -> PathBuf {
    dir(data_home).join("log.jsonl")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRecord {
    pub v: u32,
    pub listen: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub v: u32,
    pub pid: u32,
    pub listen: String,
    pub updated_at: u64,
    pub groups: BTreeMap<String, GroupStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupStatus {
    pub api: String,
    pub members: Vec<MemberStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemberStatus {
    pub name: String,
    pub vendor: String,
    pub state: MemberState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberState {
    Ready,
    Cooling,
    Spent,
    Refused,
}

pub fn write_endpoint(data_home: &Path, listen: &str) -> std::io::Result<()> {
    let record = EndpointRecord {
        v: 1,
        listen: listen.to_string(),
    };
    let text = serde_json::to_string(&record).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(dir(data_home))?;
    crate::store::write_text_atomically_unique(&endpoint_path(data_home), &text)
}

pub fn read_endpoint(data_home: &Path) -> Option<EndpointRecord> {
    let text = std::fs::read_to_string(endpoint_path(data_home)).ok()?;
    let record: EndpointRecord = serde_json::from_str(&text).ok()?;
    (record.v == 1).then_some(record)
}

pub fn write_status(data_home: &Path, status: &Status) -> std::io::Result<()> {
    let text = serde_json::to_string(status).map_err(std::io::Error::other)?;
    let dir = dir(data_home);
    std::fs::create_dir_all(&dir)?;
    let temporary = unique_temporary(&dir);
    match write_then_rename(&temporary, &status_path(data_home), &text) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

pub fn read_status(data_home: &Path) -> Option<Status> {
    let text = std::fs::read_to_string(status_path(data_home)).ok()?;
    let status: Status = serde_json::from_str(&text).ok()?;
    (status.v == 1).then_some(status)
}

/// A status file not updated for this long means the gateway is not running
/// (design section 6).
pub const FRESH_MS: u64 = 30_000;

/// Reads the status file, kept only while it is fresh enough to trust.
pub fn read_fresh_status(data_home: &Path, now_ms: u64) -> Option<Status> {
    let status = read_status(data_home)?;
    (status.updated_at.saturating_add(FRESH_MS) > now_ms).then_some(status)
}

/// What onerig reads of its gateway once per decision: where it listens and,
/// while it runs, what it reports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    pub endpoint: Option<EndpointRecord>,
    pub status: Option<Status>,
}

impl View {
    /// Reads the endpoint record and the fresh status file.
    pub fn read(data_home: &Path, now_ms: u64) -> View {
        View {
            endpoint: read_endpoint(data_home),
            status: read_fresh_status(data_home, now_ms),
        }
    }

    /// Whether the lane uses this gateway: its harness sends our token and
    /// its `base_url` is this gateway.
    pub fn is_ours(&self, lane: &crate::config::Lane) -> bool {
        if !sends_token(lane.harness) {
            return false;
        }
        let Some(base_url) = lane.base_url.as_deref() else {
            return false;
        };
        let Some(record) = &self.endpoint else {
            return false;
        };
        is_ours(base_url, record)
    }

    /// The lane's group in the fresh status, found by the lane model, or
    /// `None` when the lane is not ours, has no model, or the group is absent.
    pub fn group(&self, lane: &crate::config::Lane) -> Option<&GroupStatus> {
        if !self.is_ours(lane) {
            return None;
        }
        let model = lane.model.as_deref()?;
        self.status.as_ref()?.groups.get(model)
    }

    /// The chat panel's text for a lane on this gateway: `gateway <ready>/
    /// <members>`, `gateway not running`, or `gateway has no group <model>`.
    /// `None` when the lane is not ours.
    pub fn panel_text(&self, lane: &crate::config::Lane, now_ms: u64) -> Option<String> {
        if !self.is_ours(lane) {
            return None;
        }
        let Some(status) = &self.status else {
            return Some("gateway not running".to_string());
        };
        let Some(model) = lane.model.as_deref() else {
            return Some("gateway has no group".to_string());
        };
        let Some(group) = status.groups.get(model) else {
            return Some(format!("gateway has no group {model}"));
        };
        let ready = group
            .members
            .iter()
            .filter(|member| is_ready(member, now_ms))
            .count();
        Some(format!("gateway {ready}/{}", group.members.len()))
    }

    /// `onerig doctor`'s lines for the groups the ours lanes use, in order of
    /// first use; empty when no lane is ours.
    pub fn doctor_lines<'a>(
        &self,
        lanes: impl IntoIterator<Item = &'a crate::config::Lane>,
        now_ms: u64,
    ) -> Vec<String> {
        self.doctor_lines_with(lanes, now_ms, crate::quota::clock_text)
    }

    /// Like `doctor_lines`, with the clock formatter given so tests do not
    /// depend on the machine's time zone.
    fn doctor_lines_with<'a>(
        &self,
        lanes: impl IntoIterator<Item = &'a crate::config::Lane>,
        now_ms: u64,
        clock: fn(u64) -> String,
    ) -> Vec<String> {
        let ours: Vec<&crate::config::Lane> = lanes
            .into_iter()
            .filter(|lane| self.is_ours(lane))
            .collect();
        if ours.is_empty() {
            return Vec::new();
        }
        let Some(status) = &self.status else {
            return vec!["gateway: onerig-gateway is not running".to_string()];
        };
        let mut seen: Vec<&str> = Vec::new();
        let mut lines = Vec::new();
        for lane in ours {
            let Some(model) = lane.model.as_deref() else {
                continue;
            };
            if seen.contains(&model) {
                continue;
            }
            seen.push(model);
            match status.groups.get(model) {
                Some(group) => {
                    let members: Vec<String> = group
                        .members
                        .iter()
                        .map(|member| member_text(member, now_ms, clock))
                        .collect();
                    lines.push(format!(
                        "gateway {model} ({}): {}",
                        group.api,
                        members.join(", ")
                    ));
                }
                None => lines.push(format!("gateway {model}: no such group in onerig-gateway")),
            }
        }
        lines
    }
}

/// How long a gateway on this computer gets to take a connection.
const ANSWER_LIMIT: std::time::Duration = std::time::Duration::from_millis(500);

/// One line per gateway on this computer that the lanes use, that is not ours
/// and that takes no connection. Only a connection is made: no request, no model
/// call. onerig never starts such a gateway, so the line says how to.
pub fn silent_gateways<'a>(
    view: &View,
    lanes: impl IntoIterator<Item = (&'a String, &'a crate::config::Lane)>,
) -> Vec<String> {
    let mut used: std::collections::BTreeMap<(String, u16), Vec<&str>> =
        std::collections::BTreeMap::new();
    for (name, lane) in lanes {
        if let Some(address) = lane.base_url.as_deref().and_then(loopback_address)
            && !view.is_ours(lane)
        {
            used.entry(address).or_default().push(name);
        }
    }
    used.into_iter()
        .filter(|((host, port), _)| !takes_a_connection(host, *port))
        .map(|((host, port), names)| {
            format!(
                "gateway {host}:{port} ({}): nothing answers; {}",
                names.join(", "),
                start_hint(port)
            )
        })
        .collect()
}

/// The two gateways the README describes, by the port each uses on its own.
fn start_hint(port: u16) -> String {
    match port {
        3425 => "start magpie, or run `magpie serve`".to_string(),
        4000 => "start LiteLLM: `litellm --config <file> --host 127.0.0.1`".to_string(),
        _ => "onerig does not start it, so start it before a run".to_string(),
    }
}

/// The host and port of a URL on this computer; `None` for any other URL.
fn loopback_address(url: &str) -> Option<(String, u16)> {
    if !crate::config::local_gateway(url) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split('/').next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, port.parse().ok()?),
        _ => (authority, if scheme == "https" { 443 } else { 80 }),
    };
    Some((host.to_string(), port))
}

fn takes_a_connection(host: &str, port: u16) -> bool {
    use std::net::ToSocketAddrs;
    format!("{host}:{port}")
        .to_socket_addrs()
        .is_ok_and(|mut addresses| {
            addresses
                .any(|address| std::net::TcpStream::connect_timeout(&address, ANSWER_LIMIT).is_ok())
        })
}

/// The harnesses whose adapters send our token (`lane_key`). A `pi` lane at
/// the same address sends none, so the gateway refuses it and its group says
/// nothing about it.
fn sends_token(harness: crate::config::HarnessKind) -> bool {
    use crate::config::HarnessKind;
    matches!(
        harness,
        HarnessKind::Claude | HarnessKind::Codex | HarnessKind::OpenCode
    )
}

/// A member is ready at `now_ms` when it is Ready, or Cooling with an `until`
/// that is `<= now_ms`: the gateway tries it again then.
fn is_ready(member: &MemberStatus, now_ms: u64) -> bool {
    match member.state {
        MemberState::Ready => true,
        MemberState::Cooling => member.until.is_some_and(|until| until <= now_ms),
        MemberState::Spent | MemberState::Refused => false,
    }
}

/// One member of a doctor line: its name and what it is doing.
fn member_text(member: &MemberStatus, now_ms: u64, clock: fn(u64) -> String) -> String {
    format!("{} {}", member.name, state_text(member, now_ms, clock))
}

/// What a member is doing: `ready`, `cooling until Tue 13:00`, `spent, tried
/// again at Tue 14:00`, `refused (no key)` and the like.
fn state_text(member: &MemberStatus, now_ms: u64, clock: fn(u64) -> String) -> String {
    match member.state {
        _ if is_ready(member, now_ms) => "ready".to_string(),
        MemberState::Cooling => member
            .until
            .map_or("cooling until restart".to_string(), |until| {
                format!("cooling until {}", clock(until))
            }),
        MemberState::Spent => member.retry_at.map_or("spent".to_string(), |retry_at| {
            format!("spent, tried again at {}", clock(retry_at))
        }),
        _ => member
            .reason
            .as_ref()
            .map_or("refused".to_string(), |reason| {
                format!("refused ({reason})")
            }),
    }
}

/// The group report of design section 6: all of the quota while any member is
/// ready, none of it until the soonest cooling member is tried again.
pub fn group_report(group: &GroupStatus, now_ms: u64) -> crate::runner::QuotaReport {
    let ready = group.members.iter().any(|member| is_ready(member, now_ms));
    // Only a cooling member has an `until`; a spent key's `retry_at` is when
    // it is tried again, not a renewal, so it is no reset.
    let soonest = group.members.iter().filter_map(|member| member.until).min();
    crate::runner::QuotaReport {
        remaining_fraction: if ready { 1.0 } else { 0.0 },
        reset_at: if ready { None } else { soonest },
        window: None,
        overage: false,
    }
}

pub fn is_ours(base_url: &str, endpoint: &EndpointRecord) -> bool {
    let Some((record_family, record_port)) = listen_address(&endpoint.listen) else {
        return false;
    };
    let Some((url_family, url_port, path)) = http_url(base_url) else {
        return false;
    };
    url_family == record_family
        && url_port == record_port
        && matches!(path, "" | "/" | "/v1" | "/v1/")
}

pub fn key_for(base_url: &str, data_home: &Path) -> String {
    let ours = read_endpoint(data_home).is_some_and(|record| is_ours(base_url, &record));
    if !ours {
        return FALLBACK_KEY.to_string();
    }
    std::fs::read_to_string(token_path(data_home))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|token| !token.is_empty())
        .unwrap_or_else(|| FALLBACK_KEY.to_string())
}

/// The key a lane's gateway expects: ours gets its token, any other gateway
/// the fallback.
pub fn lane_key(lane: &crate::config::Lane, data_home: &Path) -> String {
    lane.base_url
        .as_deref()
        .map_or_else(|| FALLBACK_KEY.to_string(), |url| key_for(url, data_home))
}

/// The address family of a loopback host, so a `127.0.0.1` record never
/// matches a `[::1]` lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostFamily {
    V4,
    V6,
}

/// `<host>:<port>` of a listen address, or `None` for anything else.
fn listen_address(listen: &str) -> Option<(HostFamily, &str)> {
    if let Some(port) = listen.strip_prefix("[::1]:") {
        Some((HostFamily::V6, port))
    } else {
        listen
            .strip_prefix("127.0.0.1:")
            .map(|port| (HostFamily::V4, port))
    }
}

/// The host, port and path of an `http://` URL, or `None` for anything else.
fn http_url(url: &str) -> Option<(HostFamily, &str, &str)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let (family, port) = http_authority(authority)?;
    Some((family, port, path))
}

fn http_authority(authority: &str) -> Option<(HostFamily, &str)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host != "::1" {
            return None;
        }
        return after.strip_prefix(':').map(|port| (HostFamily::V6, port));
    }
    let (host, port) = authority.rsplit_once(':')?;
    match host {
        "127.0.0.1" | "localhost" => Some((HostFamily::V4, port)),
        _ => None,
    }
}

fn unique_temporary(dir: &Path) -> PathBuf {
    let mut bytes = [0u8; 8];
    let suffix = match getrandom::fill(&mut bytes) {
        Ok(()) => bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
        Err(_) => format!("{:08x}", std::process::id()),
    };
    dir.join(format!("status.tmp-{}-{suffix}", std::process::id()))
}

fn write_then_rename(temporary: &Path, path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = std::fs::File::create(temporary)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    rename_with_retry(temporary, path, |from, to| std::fs::rename(from, to))
}

fn rename_with_retry(
    from: &Path,
    to: &Path,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut result = rename(from, to);
    for _ in 1..3 {
        if result.is_ok() {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        result = rename(from, to);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn record(listen: &str) -> EndpointRecord {
        EndpointRecord {
            v: 1,
            listen: listen.to_string(),
        }
    }

    fn lane(base_url: Option<&str>) -> crate::config::Lane {
        crate::config::Lane {
            harness: crate::config::HarnessKind::Claude,
            bin: "claude".into(),
            provider: None,
            model: Some("group/opus".into()),
            base_url: base_url.map(str::to_string),
            account: None,
            effort: Some(crate::config::Effort::Low),
            ultracode: false,
            mode: crate::config::Mode::Direct,
            quota_group: None,
            accept_vendor_terms_risk: false,
            script: None,
            command: Vec::new(),
            probe: None,
            quota_signs: Vec::new(),
            auth_signs: Vec::new(),
            idle_timeout: None,
            price: None,
            budget: None,
        }
    }

    fn status() -> Status {
        let members = vec![
            MemberStatus {
                name: "anthropic-work".into(),
                vendor: "api.anthropic.com".into(),
                state: MemberState::Ready,
                until: None,
                retry_at: None,
                reason: None,
            },
            MemberStatus {
                name: "anthropic-home".into(),
                vendor: "api.anthropic.com".into(),
                state: MemberState::Cooling,
                until: Some(1_764_001_200_000),
                retry_at: None,
                reason: Some("429".into()),
            },
        ];
        Status {
            v: 1,
            pid: 4242,
            listen: DEFAULT_LISTEN.into(),
            updated_at: 1_764_000_000_000,
            groups: BTreeMap::from([(
                "claude-api".to_string(),
                GroupStatus {
                    api: "messages".into(),
                    members,
                },
            )]),
        }
    }

    #[test]
    fn a_loopback_url_with_the_listen_port_and_a_known_path_is_ours() {
        let v4 = record("127.0.0.1:4610");
        let v6 = record("[::1]:4610");

        assert!(is_ours("http://127.0.0.1:4610", &v4));
        assert!(is_ours("http://localhost:4610/v1", &v4));
        assert!(is_ours("http://127.0.0.1:4610/", &v4));
        assert!(is_ours("http://[::1]:4610", &v6));
    }

    #[test]
    fn anything_else_is_not_ours() {
        let v4 = record("127.0.0.1:4610");
        let v6 = record("[::1]:4610");

        for url in [
            "https://127.0.0.1:4610",
            "http://127.0.0.1:3425",
            "http://127.0.0.1",
            "http://[::1]:4610",
            "http://localhost:4610/v2",
            "http://localhost:4610/v1/messages",
            "http://user@127.0.0.1:4610",
            "garbage",
        ] {
            assert!(!is_ours(url, &v4), "{url}");
        }
        assert!(!is_ours("http://localhost:4610", &v6));
    }

    #[test]
    fn our_lane_gets_the_token_and_any_other_lane_the_fallback() {
        let home = home();
        write(
            &endpoint_path(home.path()),
            r#"{"v":1,"listen":"127.0.0.1:4610"}"#,
        );
        write(&token_path(home.path()), "secret\n");

        assert_eq!(key_for("http://127.0.0.1:4610/v1", home.path()), "secret");
        assert_eq!(key_for("http://127.0.0.1:3425", home.path()), FALLBACK_KEY);
    }

    #[test]
    fn a_lane_without_an_endpoint_record_gets_the_fallback() {
        let home = home();
        write(&token_path(home.path()), "secret");

        assert_eq!(key_for("http://127.0.0.1:4610", home.path()), FALLBACK_KEY);
    }

    #[test]
    fn an_empty_or_missing_token_gives_the_fallback() {
        let home = home();
        write(
            &endpoint_path(home.path()),
            r#"{"v":1,"listen":"127.0.0.1:4610"}"#,
        );

        assert_eq!(key_for("http://127.0.0.1:4610", home.path()), FALLBACK_KEY);
        write(&token_path(home.path()), "  \n");
        assert_eq!(key_for("http://127.0.0.1:4610", home.path()), FALLBACK_KEY);
    }

    #[test]
    fn the_token_is_still_sent_when_the_gateway_is_stopped() {
        let home = home();
        write(
            &endpoint_path(home.path()),
            r#"{"v":1,"listen":"127.0.0.1:4610"}"#,
        );
        write(&token_path(home.path()), "secret");

        assert!(!status_path(home.path()).exists());
        assert_eq!(key_for("http://127.0.0.1:4610", home.path()), "secret");
    }

    #[test]
    fn a_lane_without_a_gateway_gets_the_fallback_and_an_ours_lane_the_token() {
        let home = home();
        write(
            &endpoint_path(home.path()),
            r#"{"v":1,"listen":"127.0.0.1:4610"}"#,
        );
        write(&token_path(home.path()), "secret");

        assert_eq!(lane_key(&lane(None), home.path()), FALLBACK_KEY);
        assert_eq!(
            lane_key(&lane(Some("http://127.0.0.1:4610")), home.path()),
            "secret"
        );
    }

    #[test]
    fn an_endpoint_record_round_trips_and_leaves_no_temporary() {
        let home = home();

        write_endpoint(home.path(), "127.0.0.1:4610").unwrap();

        assert_eq!(read_endpoint(home.path()), Some(record("127.0.0.1:4610")));
        let names: Vec<String> = std::fs::read_dir(dir(home.path()))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["endpoint.json"]);
    }

    #[test]
    fn a_rename_that_succeeds_at_once_is_called_once() {
        let calls = std::cell::Cell::new(0);

        let result = rename_with_retry(Path::new("from"), Path::new("to"), |_, _| {
            calls.set(calls.get() + 1);
            Ok(())
        });

        assert!(result.is_ok());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn a_missing_damaged_or_newer_endpoint_record_is_none() {
        let home = home();

        assert_eq!(read_endpoint(home.path()), None);
        write(&endpoint_path(home.path()), "not json");
        assert_eq!(read_endpoint(home.path()), None);
        write(
            &endpoint_path(home.path()),
            r#"{"v":2,"listen":"127.0.0.1:4610"}"#,
        );
        assert_eq!(read_endpoint(home.path()), None);
        write(
            &endpoint_path(home.path()),
            r#"{"v":1,"listen":"127.0.0.1:4610","extra":true}"#,
        );
        assert_eq!(read_endpoint(home.path()), Some(record("127.0.0.1:4610")));
    }

    #[test]
    fn a_missing_damaged_or_newer_status_is_none() {
        let home = home();

        assert_eq!(read_status(home.path()), None);
        write(&status_path(home.path()), "not json");
        assert_eq!(read_status(home.path()), None);
        write(
            &status_path(home.path()),
            r#"{"v":2,"pid":1,"listen":"127.0.0.1:4610","updated_at":0,"groups":{}}"#,
        );
        assert_eq!(read_status(home.path()), None);
        let text = serde_json::to_string(&status()).unwrap();
        write(
            &status_path(home.path()),
            &text.replacen('{', r#"{"extra":true,"#, 1),
        );
        assert_eq!(read_status(home.path()), Some(status()));
    }

    #[test]
    fn a_status_round_trips_without_a_url_or_key_and_leaves_no_temporary() {
        let home = home();

        write_status(home.path(), &status()).unwrap();

        assert_eq!(read_status(home.path()), Some(status()));
        let text = std::fs::read_to_string(status_path(home.path())).unwrap();
        assert!(!text.contains("\"url\""), "{text}");
        assert!(!text.contains("\"key\""), "{text}");
        let names: Vec<String> = std::fs::read_dir(dir(home.path()))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["status.json"]);
    }

    #[test]
    fn a_rename_that_fails_twice_still_succeeds_on_the_third_try() {
        let calls = std::cell::Cell::new(0);

        let result = rename_with_retry(Path::new("from"), Path::new("to"), |_, _| {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(std::io::Error::other("busy"))
            } else {
                Ok(())
            }
        });

        assert!(result.is_ok());
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn a_rename_that_always_fails_is_tried_three_times_and_returns_its_error() {
        let calls = std::cell::Cell::new(0);

        let result = rename_with_retry(Path::new("from"), Path::new("to"), |_, _| {
            calls.set(calls.get() + 1);
            Err(std::io::Error::other("locked"))
        });

        assert_eq!(result.unwrap_err().to_string(), "locked");
        assert_eq!(calls.get(), 3);
    }

    fn member(
        name: &str,
        state: MemberState,
        until: Option<u64>,
        retry_at: Option<u64>,
    ) -> MemberStatus {
        MemberStatus {
            name: name.into(),
            vendor: "api.anthropic.com".into(),
            state,
            until,
            retry_at,
            reason: None,
        }
    }

    fn group(members: Vec<MemberStatus>) -> GroupStatus {
        GroupStatus {
            api: "messages".into(),
            members,
        }
    }

    #[test]
    fn a_group_with_a_ready_member_reports_all_of_its_quota_and_no_reset() {
        let now = 10_000;
        let group = group(vec![
            member("ready", MemberState::Ready, None, None),
            member("cooling", MemberState::Cooling, Some(now + 5_000), None),
        ]);

        let report = group_report(&group, now);

        assert_eq!(report.remaining_fraction, 1.0);
        assert_eq!(report.reset_at, None);
        assert_eq!(report.window, None);
        assert!(!report.overage);
    }

    #[test]
    fn a_cooling_member_whose_until_has_come_counts_as_ready() {
        let now = 10_000;
        let group = group(vec![member(
            "cooling",
            MemberState::Cooling,
            Some(now),
            None,
        )]);

        let report = group_report(&group, now);

        assert_eq!(report.remaining_fraction, 1.0);
        assert_eq!(report.reset_at, None);
    }

    #[test]
    fn a_group_with_no_ready_member_reports_none_left_until_its_soonest_cooling_member() {
        let now = 10_000;
        let group = group(vec![
            member(
                "cooling-soon",
                MemberState::Cooling,
                Some(now + 20_000),
                None,
            ),
            member(
                "cooling-late",
                MemberState::Cooling,
                Some(now + 30_000),
                None,
            ),
            member("spent", MemberState::Spent, None, Some(now + 15_000)),
        ]);

        let report = group_report(&group, now);

        assert_eq!(report.remaining_fraction, 0.0);
        assert_eq!(report.reset_at, Some(now + 20_000));
        assert_eq!(report.window, None);
        assert!(!report.overage);
    }

    #[test]
    fn only_spent_and_refused_members_give_no_quota_and_no_reset() {
        let now = 10_000;
        let group = group(vec![
            member("spent", MemberState::Spent, None, Some(now + 1_000)),
            member("refused", MemberState::Refused, None, None),
        ]);

        let report = group_report(&group, now);

        assert_eq!(report.remaining_fraction, 0.0);
        assert_eq!(report.reset_at, None);
    }

    #[test]
    fn a_member_cooling_until_a_restart_gives_no_quota_and_no_reset() {
        let now = 10_000;
        let group = group(vec![member("cooling", MemberState::Cooling, None, None)]);

        let report = group_report(&group, now);

        assert_eq!(report.remaining_fraction, 0.0);
        assert_eq!(report.reset_at, None);
    }

    #[test]
    fn read_fresh_status_drops_a_file_exactly_fresh_ms_old_and_keeps_a_younger_one() {
        let home = home();
        let status = status();
        write_status(home.path(), &status).unwrap();
        let updated_at = status.updated_at;

        assert_eq!(read_fresh_status(home.path(), updated_at + FRESH_MS), None);
        assert_eq!(
            read_fresh_status(home.path(), updated_at + FRESH_MS - 1),
            Some(status)
        );
    }

    #[test]
    fn view_group_gives_the_group_only_for_our_fresh_lane_with_its_model() {
        let home = home();
        write_endpoint(home.path(), DEFAULT_LISTEN).unwrap();
        let mut fresh = status();
        fresh.updated_at = 1_000_000;
        write_status(home.path(), &fresh).unwrap();
        let ours = "http://127.0.0.1:4610";
        let mut lane = lane(Some(ours));
        lane.model = Some("claude-api".into());
        let view = View::read(home.path(), 1_010_000);

        assert_eq!(view.group(&lane), fresh.groups.get("claude-api"));

        let mut other_port = lane.clone();
        other_port.base_url = Some("http://127.0.0.1:3425".into());
        assert_eq!(view.group(&other_port), None);

        let mut no_model = lane.clone();
        no_model.model = None;
        assert_eq!(view.group(&no_model), None);

        let mut missing_group = lane.clone();
        missing_group.model = Some("other".into());
        assert_eq!(view.group(&missing_group), None);

        let stale = View::read(home.path(), 1_000_000 + FRESH_MS);
        assert_eq!(stale.group(&lane), None);
    }

    #[test]
    fn a_lane_without_a_base_url_or_a_gateway_without_an_endpoint_record_is_not_ours() {
        let home = home();
        let mut fresh = status();
        fresh.updated_at = 1_000_000;
        write_status(home.path(), &fresh).unwrap();
        let mut lane = lane(Some("http://127.0.0.1:4610"));
        lane.model = Some("claude-api".into());
        let no_record = View::read(home.path(), 1_010_000);

        assert_eq!(no_record.group(&lane), None);

        write_endpoint(home.path(), DEFAULT_LISTEN).unwrap();
        let mut no_url = lane.clone();
        no_url.base_url = None;
        let view = View::read(home.path(), 1_010_000);

        assert_eq!(view.group(&no_url), None);
        assert_eq!(view.group(&lane), fresh.groups.get("claude-api"));
    }

    #[test]
    fn only_a_harness_that_sends_our_token_uses_our_gateway() {
        let view = View {
            endpoint: Some(record(DEFAULT_LISTEN)),
            status: None,
        };
        let ours = lane(Some("http://127.0.0.1:4610"));

        for harness in [
            crate::config::HarnessKind::Claude,
            crate::config::HarnessKind::Codex,
            crate::config::HarnessKind::OpenCode,
        ] {
            let lane = crate::config::Lane {
                harness,
                ..ours.clone()
            };
            assert!(view.is_ours(&lane), "{harness:?}");
        }
        for harness in [
            crate::config::HarnessKind::Pi,
            crate::config::HarnessKind::Hermes,
            crate::config::HarnessKind::Copilot,
            crate::config::HarnessKind::Cline,
            crate::config::HarnessKind::Goose,
            crate::config::HarnessKind::Agy,
            crate::config::HarnessKind::Command,
            crate::config::HarnessKind::Fake,
        ] {
            let lane = crate::config::Lane {
                harness,
                ..ours.clone()
            };
            assert!(!view.is_ours(&lane), "{harness:?}");
            assert_eq!(view.panel_text(&lane, 0), None, "{harness:?}");
        }
    }

    fn gateway_lane(model: Option<&str>) -> crate::config::Lane {
        let mut lane = lane(Some("http://127.0.0.1:4610"));
        lane.model = model.map(str::to_string);
        lane
    }

    fn view_with(status: Option<Status>) -> View {
        View {
            endpoint: Some(record(DEFAULT_LISTEN)),
            status,
        }
    }

    fn status_of(groups: BTreeMap<String, GroupStatus>) -> Status {
        Status {
            v: 1,
            pid: 4242,
            listen: DEFAULT_LISTEN.into(),
            updated_at: 1_000_000,
            groups,
        }
    }

    #[test]
    fn the_panel_shows_an_ours_lane_by_its_ready_members() {
        let now = 10_000;
        let groups = BTreeMap::from([(
            "g".to_string(),
            group(vec![
                member("ready", MemberState::Ready, None, None),
                member("cooling", MemberState::Cooling, Some(now + 5_000), None),
            ]),
        )]);
        let view = view_with(Some(status_of(groups)));

        assert_eq!(
            view.panel_text(&gateway_lane(Some("g")), now).as_deref(),
            Some("gateway 1/2")
        );
    }

    #[test]
    fn a_cooling_member_past_its_until_counts_as_ready_in_the_panel() {
        let now = 10_000;
        let groups = BTreeMap::from([(
            "g".to_string(),
            group(vec![member(
                "cooling",
                MemberState::Cooling,
                Some(now),
                None,
            )]),
        )]);
        let view = view_with(Some(status_of(groups)));

        assert_eq!(
            view.panel_text(&gateway_lane(Some("g")), now).as_deref(),
            Some("gateway 1/1")
        );
    }

    #[test]
    fn the_panel_says_when_the_gateway_is_not_running_or_has_no_such_group() {
        let now = 10_000;
        let lane = gateway_lane(Some("g"));

        assert_eq!(
            view_with(None).panel_text(&lane, now).as_deref(),
            Some("gateway not running")
        );

        let view = view_with(Some(status_of(BTreeMap::new())));
        assert_eq!(
            view.panel_text(&lane, now).as_deref(),
            Some("gateway has no group g")
        );

        let mut no_model = lane.clone();
        no_model.model = None;
        assert_eq!(
            view.panel_text(&no_model, now).as_deref(),
            Some("gateway has no group")
        );
    }

    #[test]
    fn the_panel_says_nothing_for_a_lane_that_is_not_ours() {
        let view = view_with(Some(status_of(BTreeMap::new())));
        let mut other = gateway_lane(Some("g"));
        other.base_url = Some("http://127.0.0.1:3425".into());

        assert_eq!(view.panel_text(&other, 10_000), None);
        assert_eq!(
            View::default().panel_text(&gateway_lane(Some("g")), 10_000),
            None
        );
    }

    #[test]
    fn doctor_lines_describe_every_member_state() {
        let now = 10_000;
        let refused = MemberStatus {
            reason: Some("429".into()),
            ..member("refused", MemberState::Refused, None, None)
        };
        let groups = BTreeMap::from([(
            "g".to_string(),
            group(vec![
                member("ready", MemberState::Ready, None, None),
                member("cooling", MemberState::Cooling, Some(now + 5_000), None),
                member("restart", MemberState::Cooling, None, None),
                member("warm", MemberState::Cooling, Some(now - 1), None),
                member("spent", MemberState::Spent, None, Some(now + 7_000)),
                member("spent-forever", MemberState::Spent, None, None),
                refused,
                member("refused-bare", MemberState::Refused, None, None),
            ]),
        )]);
        let view = view_with(Some(status_of(groups)));
        let lanes = [gateway_lane(Some("g"))];

        let lines = view.doctor_lines_with(&lanes, now, |at| format!("t{at}"));

        assert_eq!(
            lines,
            [
                "gateway g (messages): ready ready, cooling cooling until t15000, \
                 restart cooling until restart, warm ready, spent spent, tried again \
                 at t17000, spent-forever spent, refused refused (429), refused-bare refused"
            ]
        );
    }

    #[test]
    fn doctor_lines_follow_first_use_skip_other_lanes_and_do_not_repeat_a_group() {
        let groups = BTreeMap::from([
            (
                "g1".to_string(),
                group(vec![member("one", MemberState::Ready, None, None)]),
            ),
            (
                "g2".to_string(),
                group(vec![member("two", MemberState::Ready, None, None)]),
            ),
        ]);
        let view = view_with(Some(status_of(groups)));
        let mut other = gateway_lane(Some("g2"));
        other.base_url = Some("http://127.0.0.1:3425".into());
        let lanes = [
            other,
            gateway_lane(Some("g1")),
            gateway_lane(Some("g1")),
            gateway_lane(Some("g2")),
        ];

        let lines = view.doctor_lines_with(&lanes, 10_000, |at| format!("t{at}"));

        assert_eq!(
            lines,
            [
                "gateway g1 (messages): one ready",
                "gateway g2 (messages): two ready"
            ]
        );
    }

    #[test]
    fn a_gateway_that_takes_no_connection_is_named_with_its_lanes_once() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = listener.local_addr().unwrap().port();
        // Keep a connected client's local port occupied but not listening.
        // Dropping a temporary listener would leave a race with other tests
        // inheriting the socket or reusing its now-free port.
        let client = std::net::TcpStream::connect(("127.0.0.1", open)).unwrap();
        let _peer = listener.accept().unwrap();
        let closed = client.local_addr().unwrap().port();
        let lane = |url: String| crate::config::Lane {
            base_url: Some(url),
            ..gateway_lane(Some("m"))
        };
        let lanes = BTreeMap::from([
            ("a".to_string(), lane(format!("http://127.0.0.1:{closed}"))),
            (
                "b".to_string(),
                lane(format!("http://127.0.0.1:{closed}/v1")),
            ),
            ("c".to_string(), lane(format!("http://127.0.0.1:{open}/v1"))),
            (
                "remote".to_string(),
                lane("https://example.invalid/v1".into()),
            ),
            ("ours".to_string(), gateway_lane(Some("g"))),
        ]);

        assert_eq!(
            silent_gateways(&view_with(None), &lanes),
            [format!(
                "gateway 127.0.0.1:{closed} (a, b): nothing answers; onerig does not start it, \
                 so start it before a run"
            )]
        );
    }

    #[test]
    fn a_loopback_address_is_read_with_its_port_or_the_schemes_own() {
        let read = |url| loopback_address(url).map(|(host, port)| format!("{host} {port}"));

        for (url, expected) in [
            ("http://127.0.0.1:3425", Some("127.0.0.1 3425")),
            ("http://localhost:4000/v1", Some("localhost 4000")),
            ("https://[::1]:8443/v1", Some("[::1] 8443")),
            ("http://localhost/v1", Some("localhost 80")),
            ("https://127.0.0.1", Some("127.0.0.1 443")),
            ("http://localhost.example.com:80", None),
            ("http://127.0.0.1:99999", None),
            ("http://192.168.1.4:4000", None),
            ("ftp://localhost:21", None),
        ] {
            assert_eq!(read(url).as_deref(), expected, "{url}");
        }
        assert!(start_hint(3425).contains("magpie serve"));
        assert!(start_hint(4000).contains("--host 127.0.0.1"));
    }

    #[test]
    fn doctor_lines_name_a_group_the_status_does_not_have() {
        let view = view_with(Some(status_of(BTreeMap::new())));
        let lanes = [gateway_lane(Some("missing"))];

        assert_eq!(
            view.doctor_lines_with(&lanes, 10_000, |at| format!("t{at}")),
            ["gateway missing: no such group in onerig-gateway"]
        );
    }

    #[test]
    fn doctor_lines_say_the_gateway_is_not_running_or_are_empty_without_an_ours_lane() {
        let lanes = [gateway_lane(Some("g"))];
        assert_eq!(
            view_with(None).doctor_lines_with(&lanes, 10_000, |at| format!("t{at}")),
            ["gateway: onerig-gateway is not running"]
        );
        assert_eq!(
            view_with(None).doctor_lines(&lanes, 10_000),
            ["gateway: onerig-gateway is not running"]
        );

        let mut other = gateway_lane(Some("g"));
        other.base_url = Some("http://127.0.0.1:3425".into());
        assert!(
            view_with(None)
                .doctor_lines_with(&[other], 10_000, |at| format!("t{at}"))
                .is_empty()
        );
    }
}
