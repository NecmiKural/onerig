//! Reading and checking `gateway.toml` (design section 3).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// One readable message naming the key at fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    fn key(key: impl Into<String>, problem: impl Into<String>) -> Self {
        Self::new(format!("{}: {}", key.into(), problem.into()))
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl From<toml::de::Error> for ConfigError {
    fn from(error: toml::de::Error) -> Self {
        Self::new(error.to_string())
    }
}

/// The API a group and its upstreams speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    Messages,
    Responses,
    Chat,
}

impl Api {
    pub fn name(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::Responses => "responses",
            Self::Chat => "chat",
        }
    }
}

/// How an upstream expects its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum KeyHeader {
    #[serde(rename = "x-api-key")]
    XApiKey,
    #[serde(rename = "bearer")]
    Bearer,
}

/// Where an upstream's requests go on the way out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proxy {
    None,
    Env,
    Url(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub name: String,
    pub api: Api,
    pub url: String,
    pub key_env: Option<String>,
    pub key_header: KeyHeader,
    pub vendor: String,
    pub proxy: Proxy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub upstream: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub api: Api,
    pub members: Vec<Member>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayConfig {
    pub listen: String,
    pub upstreams: BTreeMap<String, Upstream>,
    pub groups: BTreeMap<String, Group>,
}

/// The keys read once at start, and the members a missing key disables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keys {
    pub by_env: BTreeMap<String, String>,
    pub disabled: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGateway {
    #[serde(default = "default_listen")]
    listen: String,
    #[serde(default)]
    upstreams: BTreeMap<String, RawUpstream>,
    #[serde(default)]
    groups: BTreeMap<String, RawGroup>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUpstream {
    api: Api,
    url: String,
    #[serde(default)]
    key_env: Option<String>,
    #[serde(default)]
    key_header: Option<KeyHeader>,
    #[serde(default)]
    vendor: Option<String>,
    #[serde(default)]
    proxy: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGroup {
    api: Api,
    members: Vec<RawMember>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMember {
    upstream: String,
    model: String,
}

fn default_listen() -> String {
    onerig_core::gateway::DEFAULT_LISTEN.to_string()
}

/// `gateway.toml` beside onerig's global `config.toml`.
pub fn default_path() -> Option<PathBuf> {
    onerig_core::config::env_default_path().map(|path| path.with_file_name("gateway.toml"))
}

/// Reads and checks the file at `path`.
pub fn load(path: &Path) -> Result<GatewayConfig, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ConfigError::new(format!(
                "there is no gateway configuration at {}; create it or pass --config",
                path.display()
            ))
        } else {
            ConfigError::new(format!("cannot read {}: {error}", path.display()))
        }
    })?;
    parse(&text)
}

/// Reads and checks one `gateway.toml` text.
pub fn parse(text: &str) -> Result<GatewayConfig, ConfigError> {
    let raw: RawGateway = toml::from_str(text)?;

    if !valid_listen(&raw.listen) {
        return Err(ConfigError::key(
            "listen",
            "use 127.0.0.1:<port> or [::1]:<port> with a port from 1 to 65535",
        ));
    }

    let mut upstreams = BTreeMap::new();
    for (name, raw) in raw.upstreams {
        let upstream = parse_upstream(name, raw)?;
        upstreams.insert(upstream.name.clone(), upstream);
    }

    let mut groups = BTreeMap::new();
    for (name, raw) in raw.groups {
        let group = parse_group(name, raw, &upstreams)?;
        groups.insert(group.name.clone(), group);
    }

    Ok(GatewayConfig {
        listen: raw.listen,
        upstreams,
        groups,
    })
}

fn parse_upstream(name: String, raw: RawUpstream) -> Result<Upstream, ConfigError> {
    let key = format!("upstreams.{name}");
    let (url, host) = normalize_url(&raw.url)
        .map_err(|problem| ConfigError::key(format!("{key}.url"), problem))?;
    let api = raw.api;
    let key_header = raw.key_header.unwrap_or_else(|| default_key_header(api));
    let vendor = raw.vendor.unwrap_or_else(|| host.clone());
    let proxy = if is_loopback_host(&host) {
        Proxy::None
    } else {
        match raw.proxy.as_deref() {
            None => Proxy::None,
            Some("env") => Proxy::Env,
            Some(url) => Proxy::Url(url.to_string()),
        }
    };
    Ok(Upstream {
        name,
        api,
        url,
        key_env: raw.key_env.filter(|value| !value.is_empty()),
        key_header,
        vendor,
        proxy,
    })
}

fn parse_group(
    name: String,
    raw: RawGroup,
    upstreams: &BTreeMap<String, Upstream>,
) -> Result<Group, ConfigError> {
    let key = format!("groups.{name}");
    if !valid_group_name(&name) {
        return Err(ConfigError::key(
            key,
            "use 1 to 64 characters of a-z, 0-9, . _ - /",
        ));
    }
    let api = raw.api;
    if raw.members.is_empty() {
        return Err(ConfigError::key(key, "list at least one member"));
    }
    if api == Api::Responses && raw.members.len() > 1 {
        return Err(ConfigError::key(key, "a responses group takes one member"));
    }
    let mut seen = BTreeSet::new();
    let mut vendor = None;
    let mut members = Vec::new();
    for (index, member) in raw.members.into_iter().enumerate() {
        members.push(check_member(
            &key,
            index,
            member,
            api,
            upstreams,
            &mut seen,
            &mut vendor,
        )?);
    }
    Ok(Group { name, api, members })
}

fn check_member(
    group_key: &str,
    index: usize,
    member: RawMember,
    api: Api,
    upstreams: &BTreeMap<String, Upstream>,
    seen: &mut BTreeSet<String>,
    vendor: &mut Option<String>,
) -> Result<Member, ConfigError> {
    let member_key = format!("{group_key}.members[{index}]");
    let Some(found) = upstreams.get(&member.upstream) else {
        return Err(ConfigError::key(
            member_key,
            format!("no upstream named {}", member.upstream),
        ));
    };
    if found.api != api {
        return Err(ConfigError::key(
            member_key,
            format!(
                "{} speaks {}, not {}",
                member.upstream,
                found.api.name(),
                api.name()
            ),
        ));
    }
    if !seen.insert(member.upstream.clone()) {
        return Err(ConfigError::key(
            member_key,
            format!("{} appears twice", member.upstream),
        ));
    }
    match vendor {
        Some(first) if *first != found.vendor => {
            return Err(ConfigError::key(
                group_key,
                "members have more than one vendor",
            ));
        }
        Some(_) => {}
        None => *vendor = Some(found.vendor.clone()),
    }
    Ok(Member {
        upstream: member.upstream,
        model: member.model,
    })
}

/// The URL an upstream receives for a request path.
pub fn upstream_url(upstream: &Upstream, path_and_query: &str) -> String {
    let path = match upstream.api {
        Api::Messages => path_and_query,
        Api::Responses | Api::Chat => path_and_query.strip_prefix("/v1").unwrap_or(path_and_query),
    };
    format!("{}{path}", upstream.url)
}

/// Reads every upstream's key once through `env`.
pub fn read_keys(config: &GatewayConfig, env: impl Fn(&str) -> Option<String>) -> Keys {
    let mut by_env = BTreeMap::new();
    let mut disabled = Vec::new();
    let mut cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (name, upstream) in &config.upstreams {
        let Some(variable) = upstream.key_env.as_deref() else {
            continue;
        };
        let value = cache
            .entry(variable.to_string())
            .or_insert_with(|| env(variable).filter(|value| !value.is_empty()));
        match value {
            Some(key) => {
                by_env.insert(variable.to_string(), key.clone());
            }
            None => disabled.push(format!("member {name} is disabled: {variable} is not set")),
        }
    }
    Keys { by_env, disabled }
}

fn valid_listen(listen: &str) -> bool {
    listen
        .strip_prefix("127.0.0.1:")
        .or_else(|| listen.strip_prefix("[::1]:"))
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port != 0)
}

fn normalize_url(url: &str) -> Result<(String, String), &'static str> {
    let url = url.trim_end_matches('/');
    let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err("use https, or http only to 127.0.0.1, localhost or [::1]");
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.contains('@') {
        return Err("remove the user@ part of the url");
    }
    let host = host_of(authority);
    if host.is_empty() {
        return Err("the url has no host");
    }
    if !secure && !is_loopback_host(&host) {
        return Err("use https, or http only to 127.0.0.1, localhost or [::1]");
    }
    Ok((url.to_string(), host))
}

fn host_of(authority: &str) -> String {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some((host, _)) = rest.split_once(']')
    {
        return format!("[{host}]");
    }
    authority
        .rsplit_once(':')
        .map_or_else(|| authority.to_string(), |(host, _)| host.to_string())
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

fn default_key_header(api: Api) -> KeyHeader {
    if api == Api::Messages {
        KeyHeader::XApiKey
    } else {
        KeyHeader::Bearer
    }
}

fn valid_group_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 64
        && name
            .chars()
            .all(|character| matches!(character, 'a'..='z' | '0'..='9' | '.' | '_' | '-' | '/'))
}

#[cfg(test)]
mod tests;
