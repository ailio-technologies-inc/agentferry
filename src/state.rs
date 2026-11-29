//! The state directory (`$AGENTFERRY_HOME`): `key` (the endpoint's ed25519 secret key), `peers.json`, `accounts.json` and
//! `state.json`, all 0600 in a 0700 directory.

use crate::{
    proto::{Selection, StandingAccount},
    util::write_json_private,
};
use anyhow::{Context, Result, bail};
use iroh::{EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// The source this machine follows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostPeer {
    pub id: EndpointId,
    pub addr: EndpointAddr,
    pub label: String,
    pub paired_at: i64,
}

/// A follower paired with this machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowerPeer {
    pub id: EndpointId,
    pub label: String,
    pub paired_at: i64,
    /// This follower may have its sign-in pages opened here (`agentferry remote-auth allow`).
    #[serde(default)]
    pub remote_auth: bool,
}

/// `peers.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Peers {
    /// The source this machine follows, if any.
    #[serde(default)]
    pub host: Option<HostPeer>,
    /// The followers paired with this machine.
    #[serde(default)]
    pub followers: Vec<FollowerPeer>,
}

impl Peers {
    pub fn is_follower(&self, id: &EndpointId) -> bool {
        self.followers.iter().any(|f| &f.id == id)
    }
}

/// One harness's standing accounts and the set's version.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountSet {
    pub version: u64,
    pub accounts: Vec<StandingAccount>,
}

/// `accounts.json`: on a source the accounts it holds, on a follower the ones its source sent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Accounts {
    #[serde(default)]
    pub harnesses: BTreeMap<String, AccountSet>,
}

/// What a follower last wrote into a harness's auth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppliedKind {
    Live,
    Standing,
    /// Nothing usable: the live credential is too close to expiry and there is no standing one for the account.
    None,
}

/// A follower's view of one harness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Followed {
    pub selection: Selection,
    pub applied: AppliedKind,
    /// When what was written expires (Unix ms).
    pub applied_expires_at: Option<i64>,
    pub applied_at: i64,
    /// Identifies what was written, so an unchanged credential is not rewritten.
    pub fingerprint: String,
}

/// `state.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The harnesses this machine is the source for.
    #[serde(default)]
    pub sources: Vec<String>,
    /// On a source, the last Selection published per harness.
    #[serde(default)]
    pub published: BTreeMap<String, Selection>,
    /// On a follower, the last Selection applied per harness.
    #[serde(default)]
    pub followed: BTreeMap<String, Followed>,
    /// The last forced refresh (refresh on sync): run here on a source, or asked of the source on a follower.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<RefreshRecord>,
    /// A forced refresh that marked the store and has not finished: undone at the next start if the daemon stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_pending: Option<crate::refresh::Pending>,
}

/// The last forced refresh.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RefreshRecord {
    /// When it started (Unix ms).
    pub at: i64,
    /// What started it: `follower <label> connected`, `requested here`, `requested by <label>`, `keepalive`, `asked <source>`.
    pub trigger: String,
    pub ok: bool,
    pub message: String,
    /// The live token's expiry after it, and before.
    pub expires_at: Option<i64>,
    pub previous_expires_at: Option<i64>,
    /// Attempts recorded in this state file.
    #[serde(default)]
    pub attempts: u64,
    /// It failed because someone else changed the stored credentials meanwhile.
    #[serde(default)]
    pub changed_elsewhere: bool,
}

/// The state directory.
#[derive(Debug, Clone)]
pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    /// Opens (creating, 0700) the state directory.
    pub fn open(dir: &Path) -> Result<Store> {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        Ok(Store {
            dir: dir.to_path_buf(),
        })
    }

    /// The endpoint's secret key, created on first use.
    pub fn key(&self) -> Result<SecretKey> {
        let path = self.dir.join("key");
        match fs::read_to_string(&path) {
            Ok(s) => {
                let bytes = data_encoding::HEXLOWER_PERMISSIVE
                    .decode(s.trim().as_bytes())
                    .with_context(|| format!("{} is not a hex key", path.display()))?;
                let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice()) else {
                    bail!("{} does not hold a 32-byte key", path.display());
                };
                Ok(SecretKey::from_bytes(&arr))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = SecretKey::generate();
                let hex = data_encoding::HEXLOWER.encode(&key.to_bytes());
                crate::util::write_atomic(&path, format!("{hex}\n").as_bytes(), 0o600)?;
                Ok(key)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn load<T: DeserializeOwned + Default>(&self, name: &str) -> Result<T> {
        let path = self.dir.join(name);
        match fs::read(&path) {
            Ok(b) => {
                serde_json::from_slice(&b).with_context(|| format!("parsing {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn peers(&self) -> Result<Peers> {
        self.load("peers.json")
    }
    pub fn save_peers(&self, p: &Peers) -> Result<()> {
        write_json_private(&self.dir.join("peers.json"), p)
    }
    pub fn accounts(&self) -> Result<Accounts> {
        self.load("accounts.json")
    }
    pub fn save_accounts(&self, a: &Accounts) -> Result<()> {
        write_json_private(&self.dir.join("accounts.json"), a)
    }
    pub fn state(&self) -> Result<State> {
        self.load("state.json")
    }
    pub fn save_state(&self, s: &State) -> Result<()> {
        write_json_private(&self.dir.join("state.json"), s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_stable_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("home")).unwrap();
        let a = store.key().unwrap();
        let b = store.key().unwrap();
        assert_eq!(a.public(), b.public());
        let mode = fs::metadata(store.dir.join("key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let mode = fs::metadata(&store.dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn files_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.peers().unwrap(), Peers::default());
        let id = SecretKey::generate().public();
        let peers = Peers {
            host: None,
            followers: vec![FollowerPeer {
                id,
                label: "vm".into(),
                paired_at: 1,
                remote_auth: true,
            }],
        };
        store.save_peers(&peers).unwrap();
        assert_eq!(store.peers().unwrap(), peers);
        assert!(peers.is_follower(&id));
    }
}
