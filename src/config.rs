//! Every setting comes from the environment (a `.env` file in the working directory is read first). See `.env.example`.

use crate::util::{expand_tilde, home};
use anyhow::{Context, Result, bail};
use iroh::RelayUrl;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    time::Duration,
};

/// Which relays the endpoint uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Relay {
    /// n0's public relays (the default).
    N0,
    /// No relays: direct paths only.
    Disabled,
    /// A self-hosted iroh-relay.
    Custom(RelayUrl),
}

/// How peers' addresses are found besides what a ticket carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Discovery {
    /// Local network (mDNS-like swarm discovery).
    pub mdns: bool,
    /// n0's DNS / pkarr address lookup.
    pub dns: bool,
}

/// Where the claude adapter finds things.
#[derive(Debug, Clone)]
pub struct ClaudeConfig {
    /// The credentials file a follower writes, and a source reads when it does not use the Keychain.
    pub credentials: PathBuf,
    /// Read the macOS Keychain (on macOS, unless `AGENTFERRY_CLAUDE_CREDENTIALS` is set).
    pub keychain_service: Option<String>,
    /// `~/.claude.json`, for the account's e-mail address.
    pub settings: PathBuf,
    /// The `claude` binary (for `setup-token` and the optional keepalive).
    pub bin: String,
}

/// Where the codex adapter finds things.
#[derive(Debug, Clone)]
pub struct CodexConfig {
    /// `$CODEX_HOME/auth.json`.
    pub auth: PathBuf,
    /// The `codex` binary (for `agentferry login codex`).
    pub bin: String,
}

/// Remote sign-in: a follower's harness signs in with the browser on its source.
#[derive(Debug, Clone)]
pub struct RemoteAuthConfig {
    /// On a source: open sign-in pages for every paired follower (`AGENTFERRY_REMOTE_AUTH=1`). Without it, only followers
    /// allowed one by one with `agentferry remote-auth allow`.
    pub enabled: bool,
    /// Sign-in sites a source opens besides the built-in ones (`AGENTFERRY_REMOTE_AUTH_HOSTS`, comma list of host names).
    pub extra_hosts: Vec<String>,
    /// What opens a URL in the browser (default `open` on macOS, `xdg-open` elsewhere).
    pub open_bin: String,
    /// The loopback addresses a source listens on for a forwarded localhost callback. The first must bind; the others
    /// are best effort (a browser may try `localhost` as ::1 first).
    pub listen: Vec<IpAddr>,
    /// How long one sign-in may take before it is stopped (and its forward closed).
    pub timeout: Duration,
}

impl Default for RemoteAuthConfig {
    fn default() -> Self {
        RemoteAuthConfig {
            enabled: false,
            extra_hosts: vec![],
            open_bin: default_open_bin().into(),
            listen: vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ],
            timeout: Duration::from_secs(600),
        }
    }
}

/// `open` on macOS, `xdg-open` elsewhere.
pub fn default_open_bin() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// State directory (`AGENTFERRY_HOME`, default `~/.config/agentferry`).
    pub home: PathBuf,
    /// This machine's name as peers see it.
    pub label: String,
    pub relay: Relay,
    pub discovery: Discovery,
    /// Bind the endpoint to this address only (default: all interfaces, a random port).
    pub bind: Option<SocketAddr>,
    pub claude: ClaudeConfig,
    pub codex: CodexConfig,
    /// The generic file adapters' definitions (`AGENTFERRY_ADAPTERS`, default `$AGENTFERRY_HOME/adapters.json`).
    pub adapters_file: PathBuf,
    /// How often a source re-reads its harness's auth, and a follower re-checks expiry.
    pub poll: Duration,
    /// A live credential this close to expiry is no longer written; the standing one is.
    pub live_margin: Duration,
    /// Pings on an idle connection; a peer silent for three of these is dropped.
    pub ping: Duration,
    /// How long a pairing ticket is valid.
    pub pair_ttl: Duration,
    /// Nudge the local Claude Code to refresh before its token expires (source only).
    pub keepalive: bool,
    /// The least time between two keepalive runs (ten minutes).
    pub keepalive_cooldown: Duration,
    pub remote_auth: RemoteAuthConfig,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn env_secs(name: &str, default: u64) -> Result<Duration> {
    match env(name) {
        None => Ok(Duration::from_secs(default)),
        Some(v) => {
            Ok(Duration::from_secs(v.trim().parse().with_context(
                || format!("{name} must be a number of seconds"),
            )?))
        }
    }
}

fn env_bool(name: &str) -> bool {
    matches!(
        env(name).as_deref().map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// The machine's host name, for the default label.
pub fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "agentferry".into())
}

impl Relay {
    pub fn parse(s: &str) -> Result<Relay> {
        Ok(match s.trim() {
            "" | "n0" | "default" => Relay::N0,
            "disabled" | "none" | "off" => Relay::Disabled,
            url => Relay::Custom(
                url.parse()
                    .with_context(|| format!("AGENTFERRY_RELAY: not a relay URL: {url}"))?,
            ),
        })
    }
}

impl Discovery {
    pub fn parse(s: &str) -> Result<Discovery> {
        let mut d = Discovery {
            mdns: false,
            dns: false,
        };
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part {
                "mdns" => d.mdns = true,
                "dns" => d.dns = true,
                "none" => {}
                other => bail!("AGENTFERRY_DISCOVERY: unknown method {other:?} (mdns, dns, none)"),
            }
        }
        Ok(d)
    }
}

impl Config {
    /// Reads the configuration from the environment.
    pub fn from_env() -> Result<Config> {
        let home_dir = env("AGENTFERRY_HOME")
            .map(|p| expand_tilde(&p))
            .unwrap_or_else(|| home().join(".config/agentferry"));
        let claude_override = env("AGENTFERRY_CLAUDE_CREDENTIALS").map(|p| expand_tilde(&p));
        let keychain_service = if cfg!(target_os = "macos") && claude_override.is_none() {
            Some(
                env("AGENTFERRY_CLAUDE_KEYCHAIN_SERVICE")
                    .unwrap_or_else(|| "Claude Code-credentials".into()),
            )
        } else {
            None
        };
        let codex_home = env("CODEX_HOME")
            .map(|p| expand_tilde(&p))
            .unwrap_or_else(|| home().join(".codex"));
        Ok(Config {
            label: env("AGENTFERRY_LABEL").unwrap_or_else(hostname),
            relay: Relay::parse(&env("AGENTFERRY_RELAY").unwrap_or_default())?,
            discovery: Discovery::parse(
                &env("AGENTFERRY_DISCOVERY").unwrap_or_else(|| "mdns,dns".into()),
            )?,
            bind: env("AGENTFERRY_BIND")
                .map(|b| b.parse().context("AGENTFERRY_BIND must be ip:port"))
                .transpose()?,
            claude: ClaudeConfig {
                credentials: claude_override
                    .unwrap_or_else(|| home().join(".claude/.credentials.json")),
                keychain_service,
                settings: env("AGENTFERRY_CLAUDE_CONFIG")
                    .map(|p| expand_tilde(&p))
                    .unwrap_or_else(|| home().join(".claude.json")),
                bin: env("AGENTFERRY_CLAUDE_BIN").unwrap_or_else(|| "claude".into()),
            },
            codex: CodexConfig {
                auth: env("AGENTFERRY_CODEX_AUTH")
                    .map(|p| expand_tilde(&p))
                    .unwrap_or_else(|| codex_home.join("auth.json")),
                bin: env("AGENTFERRY_CODEX_BIN").unwrap_or_else(|| "codex".into()),
            },
            adapters_file: env("AGENTFERRY_ADAPTERS")
                .map(|p| expand_tilde(&p))
                .unwrap_or_else(|| home_dir.join("adapters.json")),
            poll: env_secs("AGENTFERRY_POLL_SECS", 5)?,
            live_margin: env_secs("AGENTFERRY_LIVE_MARGIN_SECS", 300)?,
            ping: env_secs("AGENTFERRY_PING_SECS", 15)?,
            pair_ttl: env_secs("AGENTFERRY_PAIR_TTL_SECS", 600)?,
            keepalive: env_bool("AGENTFERRY_HOST_KEEPALIVE"),
            keepalive_cooldown: Duration::from_secs(600),
            remote_auth: RemoteAuthConfig {
                enabled: env_bool("AGENTFERRY_REMOTE_AUTH"),
                extra_hosts: env("AGENTFERRY_REMOTE_AUTH_HOSTS")
                    .map(|v| {
                        v.split(',')
                            .map(|h| h.trim().to_ascii_lowercase())
                            .filter(|h| !h.is_empty())
                            .collect()
                    })
                    .unwrap_or_default(),
                open_bin: env("AGENTFERRY_OPEN_BIN").unwrap_or_else(|| default_open_bin().into()),
                ..RemoteAuthConfig::default()
            },
            home: home_dir,
        })
    }

    /// The control socket.
    pub fn socket(&self) -> PathBuf {
        self.home.join("agentferry.sock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_and_discovery() {
        assert_eq!(Relay::parse("").unwrap(), Relay::N0);
        assert_eq!(Relay::parse("disabled").unwrap(), Relay::Disabled);
        assert!(matches!(
            Relay::parse("https://relay.example.com").unwrap(),
            Relay::Custom(_)
        ));
        assert_eq!(
            Discovery::parse("mdns, dns").unwrap(),
            Discovery {
                mdns: true,
                dns: true
            }
        );
        assert_eq!(
            Discovery::parse("none").unwrap(),
            Discovery {
                mdns: false,
                dns: false
            }
        );
        assert!(Discovery::parse("carrier-pigeon").is_err());
    }
}
