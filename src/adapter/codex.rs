//! Codex CLI. Auth lives in `$CODEX_HOME/auth.json` (default `~/.codex/auth.json`):
//! `{ "OPENAI_API_KEY": …, "tokens": { id_token, access_token, refresh_token, account_id }, "last_refresh": … }`.
//! A ChatGPT login's tokens rotate like Claude's, so the live credential is the access and id tokens without the refresh
//! token; a standing credential is an OpenAI API key (codex's API-key auth mode).
//!
//! NOT YET VERIFIED against a running Codex: that it re-reads auth.json per request, and that it works (and does not try to
//! refresh) with an empty refresh token while `last_refresh` is recent. See DESIGN.md.

use super::{Account, Adapter};
use crate::{
    proto::{Live, StandingAccount},
    util::{jwt_claims, now_ms, read_json_file, rfc3339, value_as_expiry_ms, write_json_private},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

pub struct Codex {
    auth: PathBuf,
}

impl Codex {
    pub fn new(auth: PathBuf) -> Codex {
        Codex { auth }
    }
}

fn api_key(state: &Value) -> Option<&str> {
    state
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
}

/// A short, stable, non-secret id for an API key (FNV-1a of the key).
fn key_id(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("api-key-{:08x}", h >> 32)
}

impl Adapter for Codex {
    fn harness(&self) -> &str {
        "codex"
    }

    fn read(&self) -> Result<Option<Value>> {
        read_json_file(&self.auth)
    }

    fn account(&self, state: &Value) -> Result<Account> {
        let tokens = state.get("tokens").filter(|t| t.is_object());
        if let Some(t) = tokens {
            let claims = t
                .get("id_token")
                .and_then(Value::as_str)
                .and_then(jwt_claims);
            let id = t
                .get("account_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    claims
                        .as_ref()
                        .and_then(|c| {
                            c.pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id")
                        })
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .context("codex auth.json names no account_id")?;
            let label = claims
                .as_ref()
                .and_then(|c| c.get("email"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| id.clone());
            return Ok(Account { id, label });
        }
        if let Some(key) = api_key(state) {
            let id = key_id(key);
            return Ok(Account {
                label: id.clone(),
                id,
            });
        }
        bail!("codex auth.json holds neither tokens nor an API key")
    }

    fn live(&self, state: &Value) -> Result<Live> {
        let mut credential = state.clone();
        let Some(obj) = credential.as_object_mut() else {
            bail!("codex auth.json is not an object");
        };
        let mut expires_at = None;
        if let Some(tokens) = obj.get_mut("tokens").and_then(Value::as_object_mut) {
            tokens.remove("refresh_token");
            expires_at = tokens
                .get("access_token")
                .and_then(Value::as_str)
                .and_then(jwt_claims)
                .and_then(|c| c.get("exp").and_then(value_as_expiry_ms));
        } else if api_key(state).is_none() {
            bail!("codex auth.json holds neither tokens nor an API key");
        }
        Ok(Live {
            expires_at,
            credential,
        })
    }

    fn standing_hint(&self) -> String {
        "an OpenAI API key (codex's API-key auth mode): `agentferry account add --harness codex --token -`".into()
    }

    fn write_live(&self, _account: &Account, live: &Live) -> Result<()> {
        let mut v = live.credential.clone();
        let Some(obj) = v.as_object_mut() else {
            bail!("a codex live credential must be an object");
        };
        if let Some(tokens) = obj.get_mut("tokens").and_then(Value::as_object_mut) {
            // Codex expects the field; an empty one cannot refresh anything.
            tokens.insert("refresh_token".into(), json!(""));
            // A recent last_refresh keeps Codex from trying to refresh on its own.
            obj.insert("last_refresh".into(), json!(rfc3339(now_ms())));
        }
        write_json_private(&self.auth, &v)
    }

    fn write_standing(&self, account: &StandingAccount) -> Result<()> {
        write_json_private(
            &self.auth,
            &json!({ "OPENAI_API_KEY": account.token, "tokens": null, "last_refresh": null }),
        )
    }

    fn clear(&self) -> Result<()> {
        match fs::remove_file(&self.auth) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Msg, Selection};

    fn jwt(claims: Value) -> String {
        format!(
            "h.{}.s",
            data_encoding::BASE64URL_NOPAD.encode(claims.to_string().as_bytes())
        )
    }

    fn state() -> Value {
        json!({
            "OPENAI_API_KEY": null,
            "tokens": {
                "id_token": jwt(json!({"email": "me@example.com"})),
                "access_token": jwt(json!({"exp": 1_800_000_000})),
                "refresh_token": "FAKE-CODEX-REFRESH",
                "account_id": "acct-c"
            },
            "last_refresh": "2026-11-01T00:00:00Z"
        })
    }

    #[test]
    fn live_strips_the_refresh_token_and_reads_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let c = Codex::new(dir.path().join("auth.json"));
        let s = state();
        let acct = c.account(&s).unwrap();
        assert_eq!(
            acct,
            Account {
                id: "acct-c".into(),
                label: "me@example.com".into()
            }
        );
        let live = c.live(&s).unwrap();
        assert_eq!(live.expires_at, Some(1_800_000_000_000));
        let wire = serde_json::to_string(&Msg::Selection(Selection {
            harness: "codex".into(),
            generation: 1,
            account_id: acct.id.clone(),
            label: acct.label.clone(),
            live: Some(live.clone()),
        }))
        .unwrap();
        assert!(!wire.contains("FAKE-CODEX-REFRESH"));

        c.write_live(&acct, &live).unwrap();
        let written = read_json_file(&dir.path().join("auth.json"))
            .unwrap()
            .unwrap();
        assert_eq!(written["tokens"]["refresh_token"], "");
        assert_eq!(written["tokens"]["account_id"], "acct-c");
        assert_ne!(written["last_refresh"], "2026-11-01T00:00:00Z");

        c.write_standing(&StandingAccount {
            account_id: "acct-c".into(),
            label: "me".into(),
            token: "sk-FAKE-api-key".into(),
            added_at: 0,
            expires_at: None,
            meta: Value::Null,
        })
        .unwrap();
        let written = read_json_file(&dir.path().join("auth.json"))
            .unwrap()
            .unwrap();
        assert_eq!(written["OPENAI_API_KEY"], "sk-FAKE-api-key");
        assert!(written["tokens"].is_null());
        c.clear().unwrap();
        assert!(!dir.path().join("auth.json").exists());
    }

    #[test]
    fn api_key_login() {
        let c = Codex::new("/nonexistent".into());
        let s = json!({"OPENAI_API_KEY": "sk-FAKE"});
        let a = c.account(&s).unwrap();
        assert!(a.id.starts_with("api-key-") && !a.id.contains("FAKE"));
        assert_eq!(c.live(&s).unwrap().expires_at, None);
    }
}
