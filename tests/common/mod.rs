//! Shared by the end-to-end suites: a "machine" is a temp dir with its own agentferry state and fake harness files, so no
//! test touches the real ~/.claude, ~/.codex or the Keychain.
#![allow(dead_code)]

use agentferry::{
    Config,
    config::{ClaudeConfig, CodexConfig, Discovery, RefreshConfig, Relay, RemoteAuthConfig},
};
use serde_json::{Value, json};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Machine {
    pub root: PathBuf,
    pub label: String,
}

impl Machine {
    pub fn new(base: &Path, label: &str) -> Machine {
        let root = base.join(label);
        fs::create_dir_all(&root).unwrap();
        Machine {
            root,
            label: label.into(),
        }
    }

    pub fn cfg(&self, bind: Option<SocketAddr>) -> Config {
        Config {
            home: self.root.join("state"),
            label: self.label.clone(),
            relay: Relay::Disabled,
            discovery: Discovery {
                mdns: false,
                dns: false,
            },
            bind: Some(bind.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap())),
            claude: ClaudeConfig {
                credentials: self.claude_file(),
                keychain_service: None,
                settings: self.root.join(".claude.json"),
                bin: "/bin/false".into(),
                security_bin: "/bin/false".into(),
                keychain_native: false,
            },
            codex: CodexConfig {
                auth: self.codex_file(),
                bin: "/bin/false".into(),
            },
            adapters_file: self.root.join("adapters.json"),
            poll: Duration::from_millis(100),
            live_margin: Duration::from_secs(2),
            ping: Duration::from_secs(1),
            pair_ttl: Duration::from_secs(60),
            keepalive: false,
            keepalive_cooldown: Duration::from_secs(600),
            remote_auth: RemoteAuthConfig {
                open_bin: "/bin/false".into(),
                ..RemoteAuthConfig::default()
            },
            // Off unless a test turns it on (tests/refresh.rs): the other suites' `claude` is /bin/false.
            refresh: RefreshConfig {
                on_sync: false,
                ..RefreshConfig::default()
            },
        }
    }

    pub fn claude_file(&self) -> PathBuf {
        self.root.join(".claude/.credentials.json")
    }

    pub fn codex_file(&self) -> PathBuf {
        self.root.join(".codex/auth.json")
    }

    /// What `/login` (or cswap) would leave on the source.
    pub fn sign_in_claude(&self, account: &str, access: &str, expires_at: i64) {
        fs::create_dir_all(self.claude_file().parent().unwrap()).unwrap();
        fs::write(
            self.claude_file(),
            json!({
                "claudeAiOauth": {
                    "accessToken": access,
                    "refreshToken": format!("FAKE-REFRESH-{account}"),
                    "refreshTokenExpiresAt": expires_at + 1_000_000,
                    "expiresAt": expires_at,
                    "scopes": ["user:inference", "user:profile"],
                    "subscriptionType": "max",
                    "accountUuid": account,
                },
                "mcpOAuth": { "srv": { "refreshToken": "FAKE-MCP-REFRESH" } }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            self.root.join(".claude.json"),
            json!({"oauthAccount": {"accountUuid": account, "emailAddress": format!("{account}@example.com")}}).to_string(),
        )
        .unwrap();
    }

    pub fn claude_oauth(&self) -> Option<Value> {
        let v: Value = serde_json::from_slice(&fs::read(self.claude_file()).ok()?).ok()?;
        v.get("claudeAiOauth").cloned()
    }

    pub fn access_token(&self) -> Option<String> {
        self.claude_oauth()?
            .get("accessToken")?
            .as_str()
            .map(str::to_string)
    }
}

pub async fn eventually(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while !f() {
        if tokio::time::Instant::now() > deadline {
            panic!("timed out waiting for: {what}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub const T: Duration = Duration::from_secs(15);

pub fn jwt(claims: Value) -> String {
    format!(
        "h.{}.s",
        data_encoding::BASE64URL_NOPAD.encode(claims.to_string().as_bytes())
    )
}

/// Writes an executable script.
pub fn script(path: &Path, body: &str) -> PathBuf {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

/// A loopback port nothing listens on right now.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
