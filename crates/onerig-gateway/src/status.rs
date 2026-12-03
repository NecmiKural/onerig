//! The status file and the `status` table (design sections 6 and 7): what
//! `serve` reports while it runs, and what another terminal prints.

use std::collections::BTreeMap;
use std::path::Path;

use onerig_core::gateway::{GroupStatus, MemberState, MemberStatus, Status};

use crate::config::{GatewayConfig, Keys};
use crate::state::{self, MemberId, States};

/// A status file not updated for this long means the gateway is not running
/// (design section 6).
const FRESH_MS: u64 = 30_000;

/// What the running gateway reports: every group and member in listed order,
/// with each member's state at `now_ms`.
pub fn snapshot(
    config: &GatewayConfig,
    keys: &Keys,
    states: &States,
    pid: u32,
    listen: &str,
    now_ms: u64,
) -> Status {
    let mut groups = BTreeMap::new();
    for (name, group) in &config.groups {
        let members = group
            .members
            .iter()
            .filter_map(|member| {
                let upstream = config.upstreams.get(&member.upstream)?;
                let id = MemberId {
                    upstream: upstream.name.clone(),
                    model: member.model.clone(),
                };
                let (state, until, retry_at) =
                    states.member_state(&state::key_id(upstream), &id, now_ms);
                let no_key = upstream
                    .key_env
                    .as_deref()
                    .is_some_and(|variable| !keys.by_env.contains_key(variable));
                let (state, until, retry_at, reason) = if no_key {
                    (MemberState::Refused, None, None, Some("no key".to_string()))
                } else {
                    (state, until, retry_at, None)
                };
                Some(MemberStatus {
                    name: upstream.name.clone(),
                    vendor: upstream.vendor.clone(),
                    state,
                    until,
                    retry_at,
                    reason,
                })
            })
            .collect();
        groups.insert(
            name.clone(),
            GroupStatus {
                api: group.api.name().to_string(),
                members,
            },
        );
    }
    Status {
        v: 1,
        pid,
        listen: listen.to_string(),
        updated_at: now_ms,
        groups,
    }
}

/// The header of the table, and the order of each row's cells.
const COLUMNS: [&str; 6] = ["group", "api", "member", "vendor", "state", "until"];

/// The table `status` prints: one line for the gateway, a header, and one
/// row per member. Columns are as wide as their widest cell and separated by
/// two spaces.
pub fn table(status: &Status) -> String {
    let mut rows: Vec<[String; 6]> = Vec::new();
    let mut widths = COLUMNS.map(str::len);
    for (group, report) in &status.groups {
        for member in &report.members {
            let row = [
                group.clone(),
                report.api.clone(),
                member.name.clone(),
                member.vendor.clone(),
                state_word(member.state).to_string(),
                until_word(member),
            ];
            for (width, cell) in widths.iter_mut().zip(&row) {
                *width = (*width).max(cell.len());
            }
            rows.push(row);
        }
    }
    let header = COLUMNS.map(str::to_string);
    let mut lines = vec![format!(
        "onerig-gateway on http://{} (pid {}), updated {} UTC",
        status.listen,
        status.pid,
        state::clock(status.updated_at / 1000)
    )];
    lines.push(render(&header, &widths));
    lines.extend(rows.iter().map(|row| render(row, &widths)));
    lines.join("\n")
}

/// One table line: cells padded to `widths`, two spaces apart, the last cell
/// not padded (so no line ends in spaces).
fn render(cells: &[String; 6], widths: &[usize; 6]) -> String {
    cells
        .iter()
        .enumerate()
        .map(|(index, cell)| {
            if index + 1 == cells.len() {
                cell.clone()
            } else {
                format!("{:<width$}", cell, width = widths[index])
            }
        })
        .collect::<Vec<_>>()
        .join("  ")
}

/// Reads the status file for `status`: the table when it is fresh, else the
/// word that the gateway is not running, with the exit code to give.
pub fn report(data_home: &Path, now_ms: u64) -> (u8, String) {
    let path = onerig_core::gateway::status_path(data_home);
    match onerig_core::gateway::read_status(data_home) {
        Some(status) if status.updated_at.saturating_add(FRESH_MS) > now_ms => (0, table(&status)),
        _ => (
            1,
            format!(
                "onerig-gateway is not running (no fresh status file at {})",
                path.display()
            ),
        ),
    }
}

/// The `status` subcommand: prints the table on stdout, or on stderr with a
/// code when the gateway is not running or the data home is unknown.
pub fn command() -> u8 {
    show(
        onerig_core::worktree::env_data_home().as_deref(),
        crate::serve::now_ms(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}

/// Writes the text `report` gives to `out` for 0 and to `err` otherwise, or
/// the missing-data-home message to `err` for 2. Write errors are ignored,
/// as a terminal that has gone away has nothing left to do with them.
fn show(
    data_home: Option<&Path>,
    now_ms: u64,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> u8 {
    let Some(data_home) = data_home else {
        let _ = writeln!(err, "set HOME or XDG_DATA_HOME");
        return 2;
    };
    let (code, text) = report(data_home, now_ms);
    if code == 0 {
        let _ = writeln!(out, "{text}");
    } else {
        let _ = writeln!(err, "{text}");
    }
    code
}

fn state_word(state: MemberState) -> &'static str {
    match state {
        MemberState::Ready => "ready",
        MemberState::Cooling => "cooling",
        MemberState::Spent => "spent",
        MemberState::Refused => "refused",
    }
}

/// When a member is tried again: a cooling member's `until`, a spent key's
/// `retry_at`, or `restart` when only a restart brings it back.
fn until_word(member: &MemberStatus) -> String {
    match member.state {
        MemberState::Cooling => member
            .until
            .map_or_else(|| "restart".to_string(), |at| state::clock(at / 1000)),
        MemberState::Spent => member
            .retry_at
            .map_or_else(|| "-".to_string(), |at| state::clock(at / 1000)),
        MemberState::Refused => "restart".to_string(),
        MemberState::Ready => "-".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use onerig_core::gateway::{GroupStatus, MemberState, MemberStatus, Status};

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn status() -> Status {
        let member = |name: &str, state: MemberState, until, retry_at| MemberStatus {
            name: name.to_string(),
            vendor: "fake".to_string(),
            state,
            until,
            retry_at,
            reason: None,
        };
        Status {
            v: 1,
            pid: 4242,
            listen: "127.0.0.1:4610".to_string(),
            updated_at: 3_661_000,
            groups: BTreeMap::from([(
                "g".to_string(),
                GroupStatus {
                    api: "messages".to_string(),
                    members: vec![
                        member("a", MemberState::Ready, None, None),
                        member("b", MemberState::Cooling, Some(30_000), None),
                        member("c", MemberState::Spent, None, Some(60_000)),
                        member("d", MemberState::Refused, None, None),
                    ],
                },
            )]),
        }
    }

    const EXPECTED: &str =
        "onerig-gateway on http://127.0.0.1:4610 (pid 4242), updated 01:01:01 UTC
group  api       member  vendor  state    until
g      messages  a       fake    ready    -
g      messages  b       fake    cooling  00:00:30
g      messages  c       fake    spent    00:01:00
g      messages  d       fake    refused  restart";

    #[test]
    fn the_table_has_a_line_for_every_member_and_its_state() {
        assert_eq!(table(&status()), EXPECTED);
    }

    #[test]
    fn a_missing_status_file_says_the_gateway_is_not_running() {
        let home = home();

        let (code, text) = report(home.path(), 0);

        assert_eq!(code, 1);
        assert_eq!(
            text,
            format!(
                "onerig-gateway is not running (no fresh status file at {})",
                onerig_core::gateway::status_path(home.path()).display()
            )
        );
    }

    #[test]
    fn an_unreadable_status_file_says_the_gateway_is_not_running() {
        let home = home();
        std::fs::create_dir_all(home.path().join("onerig/gateway")).unwrap();
        std::fs::write(onerig_core::gateway::status_path(home.path()), "not json").unwrap();

        let (code, _) = report(home.path(), 0);

        assert_eq!(code, 1);
    }

    #[test]
    fn a_stale_status_file_says_the_gateway_is_not_running() {
        let home = home();
        let status = status();
        onerig_core::gateway::write_status(home.path(), &status).unwrap();

        let (code, _) = report(home.path(), status.updated_at + 30_000);

        assert_eq!(code, 1);
    }

    #[test]
    fn a_fresh_status_file_gives_the_table() {
        let home = home();
        let status = status();
        onerig_core::gateway::write_status(home.path(), &status).unwrap();

        assert_eq!(
            report(home.path(), status.updated_at + 29_999),
            (0, table(&status))
        );
    }

    #[test]
    fn show_without_a_data_home_says_to_set_one() {
        let mut out = Vec::new();
        let mut err = Vec::new();

        assert_eq!(show(None, 0, &mut out, &mut err), 2);
        assert!(out.is_empty());
        assert_eq!(err, b"set HOME or XDG_DATA_HOME\n");
    }

    #[test]
    fn show_with_a_fresh_file_writes_the_table_to_stdout() {
        let home = home();
        let status = status();
        onerig_core::gateway::write_status(home.path(), &status).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();

        assert_eq!(
            show(
                Some(home.path()),
                status.updated_at + 29_999,
                &mut out,
                &mut err
            ),
            0
        );
        assert!(err.is_empty());
        assert_eq!(out, format!("{}\n", table(&status)).into_bytes());
    }

    #[test]
    fn show_with_no_file_writes_the_not_running_message_to_stderr() {
        let home = home();
        let mut out = Vec::new();
        let mut err = Vec::new();

        assert_eq!(show(Some(home.path()), 0, &mut out, &mut err), 1);
        assert!(out.is_empty());
        assert_eq!(err, format!("{}\n", report(home.path(), 0).1).into_bytes());
    }
}
