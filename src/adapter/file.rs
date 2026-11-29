//! The generic file adapter: any harness whose auth is one JSON file, described in `adapters.json` (`AGENTFERRY_ADAPTERS`):
//!
//! ```json
//! { "adapters": [ {
//!     "name": "pi",
//!     "path": "~/.pi/agent/auth.json",
//!     "account": "/account/id",
//!     "label": "/account/email",
//!     "expires_at": "/expires",
//!     "strip": ["/refresh_token"],
//!     "standing": { "template": { "api_key": "{{token}}" }, "hint": "an API key from the provider's console" }
//! } ] }
//! ```
//!
//! `account`, `label` and `expires_at` are JSON pointers into the file (`expires_at` a number of seconds or milliseconds).
//! `strip` lists the pointers removed from the live credential: the refresh token and anything else that must not leave the
//! source. A follower writes the live credential as the whole file. `standing.template` is the whole file a standing
//! credential is written as, with every string `{{token}}` replaced by the token (and `{{account}}` by the account id).

use super::{Account, Adapter};
use crate::{
    proto::{Live, StandingAccount},
    util::{
        expand_tilde, read_json_file, remove_pointer, value_as_expiry_ms, value_as_id,
        write_json_private,
    },
};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::{fs, path::Path};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Standing {
    pub template: Value,
    #[serde(default)]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub name: String,
    pub path: String,
    pub account: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub strip: Vec<String>,
    #[serde(default)]
    pub standing: Option<Standing>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    adapters: Vec<Definition>,
}

/// Reads the definitions; a missing file is none.
pub fn load_definitions(path: &Path) -> Result<Vec<Definition>> {
    let Some(v) = read_json_file(path)? else {
        return Ok(vec![]);
    };
    let file: File = serde_json::from_value(v)
        .with_context(|| format!("{} is not a valid adapters file", path.display()))?;
    for d in &file.adapters {
        if d.name.is_empty()
            || !d
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!(
                "{}: adapter name {:?} must be letters, digits, - or _",
                path.display(),
                d.name
            );
        }
        for p in std::iter::once(&d.account)
            .chain(d.label.iter())
            .chain(d.expires_at.iter())
            .chain(d.strip.iter())
        {
            if !p.starts_with('/') {
                bail!(
                    "{}: {:?} in adapter {} is not a JSON pointer (it must start with /)",
                    path.display(),
                    p,
                    d.name
                );
            }
        }
    }
    Ok(file.adapters)
}

pub struct FileAdapter {
    def: Definition,
}

impl FileAdapter {
    pub fn new(def: Definition) -> FileAdapter {
        FileAdapter { def }
    }

    fn path(&self) -> std::path::PathBuf {
        expand_tilde(&self.def.path)
    }
}

fn fill(template: &Value, token: &str, account: &str) -> Value {
    match template {
        Value::String(s) => Value::String(
            s.replace("{{token}}", token)
                .replace("{{account}}", account),
        ),
        Value::Array(a) => Value::Array(a.iter().map(|v| fill(v, token, account)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), fill(v, token, account)))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl Adapter for FileAdapter {
    fn harness(&self) -> &str {
        &self.def.name
    }

    fn read(&self) -> Result<Option<Value>> {
        read_json_file(&self.path())
    }

    fn account(&self, state: &Value) -> Result<Account> {
        let id = state
            .pointer(&self.def.account)
            .and_then(value_as_id)
            .with_context(|| {
                format!("{}: nothing at {}", self.path().display(), self.def.account)
            })?;
        let label = self
            .def
            .label
            .as_deref()
            .and_then(|p| state.pointer(p))
            .and_then(value_as_id)
            .unwrap_or_else(|| id.clone());
        Ok(Account { id, label })
    }

    fn live(&self, state: &Value) -> Result<Live> {
        let mut credential = state.clone();
        for p in &self.def.strip {
            remove_pointer(&mut credential, p);
        }
        Ok(Live {
            expires_at: self
                .def
                .expires_at
                .as_deref()
                .and_then(|p| state.pointer(p))
                .and_then(value_as_expiry_ms),
            credential,
        })
    }

    fn standing_hint(&self) -> String {
        match &self.def.standing {
            Some(s) => s
                .hint
                .clone()
                .unwrap_or_else(|| "a long-lived token for this harness".into()),
            None => format!(
                "none: adapter {} defines no standing credential",
                self.def.name
            ),
        }
    }

    fn has_standing(&self) -> bool {
        self.def.standing.is_some()
    }

    fn write_live(&self, _account: &Account, live: &Live) -> Result<()> {
        let mut v = live.credential.clone();
        for p in &self.def.strip {
            remove_pointer(&mut v, p);
        }
        write_json_private(&self.path(), &v)
    }

    fn write_standing(&self, account: &StandingAccount) -> Result<()> {
        let Some(s) = &self.def.standing else {
            bail!("adapter {} defines no standing credential", self.def.name);
        };
        write_json_private(
            &self.path(),
            &fill(&s.template, &account.token, &account.account_id),
        )
    }

    fn clear(&self) -> Result<()> {
        match fs::remove_file(self.path()) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn from_config() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("auth.json");
        let defs = dir.path().join("adapters.json");
        fs::write(
            &defs,
            json!({"adapters": [{
                "name": "pi",
                "path": auth.to_str().unwrap(),
                "account": "/account/id",
                "label": "/account/email",
                "expires_at": "/expires",
                "strip": ["/refresh_token", "/nested/secret"],
                "standing": {"template": {"api_key": "{{token}}", "for": "{{account}}"}}
            }]})
            .to_string(),
        )
        .unwrap();
        let def = load_definitions(&defs).unwrap().remove(0);
        let a = FileAdapter::new(def);
        assert_eq!(a.read().unwrap(), None);
        let state = json!({
            "account": {"id": 42, "email": "me@example.com"},
            "access_token": "FAKE-ACCESS",
            "refresh_token": "FAKE-REFRESH",
            "nested": {"secret": "FAKE-NESTED", "keep": 1},
            "expires": 1_800_000_000
        });
        assert_eq!(
            a.account(&state).unwrap(),
            Account {
                id: "42".into(),
                label: "me@example.com".into()
            }
        );
        let live = a.live(&state).unwrap();
        let wire = serde_json::to_string(&live).unwrap();
        assert!(!wire.contains("FAKE-REFRESH") && !wire.contains("FAKE-NESTED"));
        assert_eq!(live.expires_at, Some(1_800_000_000_000));
        a.write_live(&a.account(&state).unwrap(), &live).unwrap();
        assert_eq!(
            read_json_file(&auth).unwrap().unwrap()["access_token"],
            "FAKE-ACCESS"
        );
        a.write_standing(&StandingAccount {
            account_id: "42".into(),
            label: "me".into(),
            token: "FAKE-KEY".into(),
            added_at: 0,
            expires_at: None,
            meta: Value::Null,
        })
        .unwrap();
        assert_eq!(
            read_json_file(&auth).unwrap().unwrap(),
            json!({"api_key": "FAKE-KEY", "for": "42"})
        );
        a.clear().unwrap();
        assert!(!auth.exists());
    }

    #[test]
    fn bad_definitions_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let defs = dir.path().join("adapters.json");
        fs::write(
            &defs,
            r#"{"adapters":[{"name":"x y","path":"p","account":"/a"}]}"#,
        )
        .unwrap();
        assert!(load_definitions(&defs).is_err());
        fs::write(
            &defs,
            r#"{"adapters":[{"name":"x","path":"p","account":"a"}]}"#,
        )
        .unwrap();
        assert!(load_definitions(&defs).is_err());
        fs::write(
            &defs,
            r#"{"adapters":[{"name":"x","path":"p","account":"/a","typo":1}]}"#,
        )
        .unwrap();
        assert!(load_definitions(&defs).is_err());
        assert!(
            load_definitions(&dir.path().join("missing.json"))
                .unwrap()
                .is_empty()
        );
    }
}
