//! Claude Code. Auth lives in the macOS Keychain item `Claude Code-credentials` (generic password, JSON) or in
//! `~/.claude/.credentials.json`; both hold `{ "claudeAiOauth": { accessToken, refreshToken, expiresAt, … }, "mcpOAuth": … }`.
//! A running session re-reads the file per request and runs without a refresh token (DESIGN.md, "What was established").

use super::{Account, Adapter};
use crate::{
    config::ClaudeConfig,
    credstore::{CredentialStore, FileStore, KeychainStore},
    proto::{Live, StandingAccount},
    util::{now_ms, read_json_file, write_json_private},
};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::{fs, sync::Arc};

/// The only `claudeAiOauth` fields a live credential carries. Everything else (`refreshToken`, `refreshTokenExpiresAt`, and
/// any field added later) stays on the source; `mcpOAuth` is outside `claudeAiOauth` and is never read into a message.
pub const LIVE_FIELDS: &[&str] = &[
    "accessToken",
    "expiresAt",
    "scopes",
    "subscriptionType",
    "subscriptionTypeSource",
    "rateLimitTier",
    "organizationUuid",
    "accountUuid",
];

/// Non-secret fields copied next to a standing token.
const META_FIELDS: &[&str] = &[
    "subscriptionType",
    "subscriptionTypeSource",
    "rateLimitTier",
    "organizationUuid",
];

/// The scope a `claude setup-token` token carries.
pub const STANDING_SCOPES: &[&str] = &["user:inference"];

/// A `claude setup-token` token lasts about a year.
pub const STANDING_LIFETIME_MS: i64 = 365 * 24 * 3600 * 1000;

pub struct Claude {
    cfg: ClaudeConfig,
    /// Where this machine's Claude Code keeps its credentials when it is a source: the Keychain item on macOS, else the
    /// credentials file.
    store: Arc<dyn CredentialStore>,
}

impl Claude {
    pub fn new(cfg: ClaudeConfig) -> Claude {
        let store: Arc<dyn CredentialStore> = match &cfg.keychain_service {
            Some(service) => Arc::new(KeychainStore::new(
                service,
                &cfg.security_bin,
                None,
                cfg.keychain_native,
            )),
            None => Arc::new(FileStore {
                path: cfg.credentials.clone(),
            }),
        };
        Claude { cfg, store }
    }

    fn oauth(state: &Value) -> Result<&Map<String, Value>> {
        state
            .get("claudeAiOauth")
            .and_then(Value::as_object)
            .context("no claudeAiOauth in Claude Code's credentials (not signed in with a Claude account?)")
    }

    fn settings(&self) -> Option<Value> {
        read_json_file(&self.cfg.settings).ok().flatten()
    }

    fn existing_file(&self) -> Result<Map<String, Value>> {
        Ok(match read_json_file(&self.cfg.credentials) {
            Ok(Some(Value::Object(m))) => m,
            Ok(_) => Map::new(),
            // An unreadable or corrupt file is replaced rather than blocking the write.
            Err(_) => Map::new(),
        })
    }

    fn write_oauth(&self, oauth: Map<String, Value>) -> Result<()> {
        let mut file = self.existing_file()?;
        file.insert("claudeAiOauth".into(), Value::Object(oauth));
        write_json_private(&self.cfg.credentials, &Value::Object(file))
    }
}

impl Adapter for Claude {
    fn harness(&self) -> &str {
        "claude"
    }

    fn read(&self) -> Result<Option<Value>> {
        match self.store.read_raw()? {
            None => Ok(None),
            Some(t) if t.trim().is_empty() => Ok(None),
            Some(t) => {
                Ok(Some(serde_json::from_str(&t).with_context(|| {
                    format!("{} is not JSON", self.store.describe())
                })?))
            }
        }
    }

    fn credential_store(&self) -> Option<Arc<dyn CredentialStore>> {
        Some(self.store.clone())
    }

    fn account(&self, state: &Value) -> Result<Account> {
        let oauth = Self::oauth(state)?;
        let settings = self.settings();
        let settings_account = settings.as_ref().and_then(|s| s.get("oauthAccount"));
        let id = oauth
            .get("accountUuid")
            .and_then(Value::as_str)
            .or_else(|| {
                settings_account
                    .and_then(|a| a.get("accountUuid"))
                    .and_then(Value::as_str)
            })
            .context("Claude Code's credentials name no accountUuid")?
            .to_string();
        let label = settings_account
            .filter(|a| {
                a.get("accountUuid")
                    .and_then(Value::as_str)
                    .is_none_or(|u| u == id)
            })
            .and_then(|a| a.get("emailAddress"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| id.clone());
        Ok(Account { id, label })
    }

    fn live(&self, state: &Value) -> Result<Live> {
        let oauth = Self::oauth(state)?;
        if oauth
            .get("accessToken")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            bail!("Claude Code's credentials hold no access token");
        }
        let credential: Map<String, Value> = LIVE_FIELDS
            .iter()
            .filter_map(|k| oauth.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect();
        Ok(Live {
            expires_at: oauth.get("expiresAt").and_then(Value::as_i64),
            credential: Value::Object(credential),
        })
    }

    fn standing_meta(&self, state: &Value) -> Value {
        let Ok(oauth) = Self::oauth(state) else {
            return Value::Null;
        };
        Value::Object(
            META_FIELDS
                .iter()
                .filter_map(|k| oauth.get(*k).map(|v| (k.to_string(), v.clone())))
                .collect(),
        )
    }

    fn standing_lifetime_ms(&self) -> Option<i64> {
        Some(STANDING_LIFETIME_MS)
    }

    fn standing_hint(&self) -> String {
        "a `claude setup-token` token (about a year, no refresh): `agentferry account add` runs it for you".into()
    }

    fn write_live(&self, _account: &Account, live: &Live) -> Result<()> {
        let Value::Object(mut oauth) = live.credential.clone() else {
            bail!("a claude live credential must be an object");
        };
        // Defence in depth: a live credential never carries these, whatever sent it.
        oauth.remove("refreshToken");
        oauth.remove("refreshTokenExpiresAt");
        self.write_oauth(oauth)
    }

    fn write_standing(&self, account: &StandingAccount) -> Result<()> {
        let mut oauth = match &account.meta {
            Value::Object(m) => m
                .iter()
                .filter(|(k, _)| META_FIELDS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            _ => Map::new(),
        };
        oauth.insert("accessToken".into(), json!(account.token));
        oauth.insert(
            "expiresAt".into(),
            json!(
                account
                    .expires_at
                    .unwrap_or_else(|| now_ms() + STANDING_LIFETIME_MS)
            ),
        );
        oauth.insert("scopes".into(), json!(STANDING_SCOPES));
        oauth.insert("accountUuid".into(), json!(account.account_id));
        self.write_oauth(oauth)
    }

    fn clear(&self) -> Result<()> {
        let mut file = self.existing_file()?;
        if file.remove("claudeAiOauth").is_none() && !self.cfg.credentials.exists() {
            return Ok(());
        }
        if file.is_empty() {
            match fs::remove_file(&self.cfg.credentials) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
            }
        } else {
            write_json_private(&self.cfg.credentials, &Value::Object(file))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Msg, Selection};
    use std::os::unix::fs::PermissionsExt;

    const REFRESH: &str = "sk-ant-ort01-FAKE-REFRESH-never-leaves";

    fn source_state() -> Value {
        json!({
            "claudeAiOauth": {
                "accessToken": "sk-ant-oat01-FAKE-access",
                "refreshToken": REFRESH,
                "refreshTokenExpiresAt": 1_900_000_000_000i64,
                "expiresAt": 1_800_000_000_000i64,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max",
                "subscriptionTypeSource": "x",
                "rateLimitTier": "default_claude_max_20x",
                "organizationUuid": "org-1",
                "accountUuid": "acct-1",
                "someFutureSecret": "FUTURE-SECRET"
            },
            "mcpOAuth": { "server": { "refreshToken": "MCP-REFRESH" } }
        })
    }

    fn adapter(dir: &std::path::Path) -> Claude {
        Claude::new(ClaudeConfig {
            credentials: dir.join(".claude/.credentials.json"),
            keychain_service: None,
            settings: dir.join(".claude.json"),
            bin: "claude".into(),
            security_bin: "security".into(),
            keychain_native: false,
        })
    }

    #[test]
    fn the_refresh_token_can_never_be_serialized_into_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let a = adapter(dir.path());
        let state = source_state();
        let live = a.live(&state).unwrap();
        let msg = Msg::Selection(Selection {
            harness: "claude".into(),
            generation: 1,
            account_id: a.account(&state).unwrap().id,
            label: "x".into(),
            live: Some(live.clone()),
        });
        let wire = serde_json::to_string(&msg).unwrap();
        for secret in [
            REFRESH,
            "MCP-REFRESH",
            "FUTURE-SECRET",
            "refreshToken",
            "refreshTokenExpiresAt",
            "mcpOAuth",
        ] {
            assert!(!wire.contains(secret), "{secret} leaked into {wire}");
        }
        assert!(wire.contains("sk-ant-oat01-FAKE-access"));
        // Nor into a standing account's metadata.
        let meta = serde_json::to_string(&a.standing_meta(&state)).unwrap();
        assert!(!meta.contains(REFRESH) && !meta.contains("accessToken"));
        assert_eq!(live.expires_at, Some(1_800_000_000_000));
    }

    #[test]
    fn account_and_label() {
        let dir = tempfile::tempdir().unwrap();
        let a = adapter(dir.path());
        let state = source_state();
        assert_eq!(
            a.account(&state).unwrap().label,
            "acct-1",
            "no settings: the id"
        );
        fs::write(
            dir.path().join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"acct-1","emailAddress":"me@example.com"}}"#,
        )
        .unwrap();
        assert_eq!(
            a.account(&state).unwrap(),
            Account {
                id: "acct-1".into(),
                label: "me@example.com".into()
            }
        );
        fs::write(
            dir.path().join(".claude.json"),
            r#"{"oauthAccount":{"accountUuid":"other","emailAddress":"other@example.com"}}"#,
        )
        .unwrap();
        assert_eq!(
            a.account(&state).unwrap().label,
            "acct-1",
            "a different account's e-mail is not used"
        );
        assert!(a.account(&json!({})).is_err());
    }

    #[test]
    fn follower_writes_live_then_standing_atomically_0600_keeping_other_fields() {
        let dir = tempfile::tempdir().unwrap();
        let a = adapter(dir.path());
        let path = dir.path().join(".claude/.credentials.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"mcpOAuth":{"mine":{"accessToken":"follower-own"}},"claudeAiOauth":{"refreshToken":"old"}}"#).unwrap();

        let state = source_state();
        let account = a.account(&state).unwrap();
        a.write_live(&account, &a.live(&state).unwrap()).unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            written["claudeAiOauth"]["accessToken"],
            "sk-ant-oat01-FAKE-access"
        );
        assert_eq!(written["claudeAiOauth"]["expiresAt"], 1_800_000_000_000i64);
        assert_eq!(written["claudeAiOauth"]["subscriptionType"], "max");
        assert!(written["claudeAiOauth"].get("refreshToken").is_none());
        assert_eq!(
            written["mcpOAuth"]["mine"]["accessToken"], "follower-own",
            "passthrough"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let standing = StandingAccount {
            account_id: "acct-1".into(),
            label: "me".into(),
            token: "sk-ant-oat01-FAKE-standing".into(),
            added_at: 0,
            expires_at: Some(1_900_000_000_000),
            meta: a.standing_meta(&state),
        };
        a.write_standing(&standing).unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let o = &written["claudeAiOauth"];
        assert_eq!(o["accessToken"], "sk-ant-oat01-FAKE-standing");
        assert_eq!(o["expiresAt"], 1_900_000_000_000i64);
        assert_eq!(o["scopes"], json!(["user:inference"]));
        assert_eq!(o["subscriptionType"], "max");
        assert!(o.get("refreshToken").is_none());
        assert_eq!(written["mcpOAuth"]["mine"]["accessToken"], "follower-own");

        a.clear().unwrap();
        let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(written.get("claudeAiOauth").is_none());
        assert!(written.get("mcpOAuth").is_some());
        fs::write(&path, r#"{"claudeAiOauth":{}}"#).unwrap();
        a.clear().unwrap();
        assert!(!path.exists(), "nothing else in it: the file goes");
    }

    #[test]
    fn reads_the_file_when_no_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let a = adapter(dir.path());
        assert_eq!(a.read().unwrap(), None);
        let path = dir.path().join(".claude/.credentials.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, source_state().to_string()).unwrap();
        assert_eq!(a.read().unwrap(), Some(source_state()));
    }
}
