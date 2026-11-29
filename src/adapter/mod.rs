//! Harness adapters. An adapter knows where its harness keeps its auth, which account that is, what of it may be shared (the
//! live credential: the state with every refresh-capable secret removed), what a long-lived standing credential is, and how
//! a follower writes either so the harness and its running sessions pick it up.

pub mod claude;

use crate::{
    config::Config,
    proto::{Live, StandingAccount},
};
use anyhow::Result;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

/// Which account a harness's auth state is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Stable id (Claude's `accountUuid`, Codex's `account_id`).
    pub id: String,
    /// For people: an e-mail address when known.
    pub label: String,
}

pub trait Adapter: Send + Sync {
    /// The harness's name on the wire (`claude`, `codex`, or a file adapter's name).
    fn harness(&self) -> &str;

    /// The harness's current auth state, `None` if it is not signed in.
    fn read(&self) -> Result<Option<Value>>;

    /// Which account `state` is.
    fn account(&self, state: &Value) -> Result<Account>;

    /// The shareable live credential from `state`. Must never include a refresh token.
    fn live(&self, state: &Value) -> Result<Live>;

    /// Non-secret fields stored with a standing credential registered while `state` is current.
    fn standing_meta(&self, _state: &Value) -> Value {
        Value::Null
    }

    /// How long a standing credential lasts once issued, when known (milliseconds).
    fn standing_lifetime_ms(&self) -> Option<i64> {
        None
    }

    /// What a standing credential is for this harness and how to get one.
    fn standing_hint(&self) -> String;

    /// Whether this harness has standing credentials at all.
    fn has_standing(&self) -> bool {
        true
    }

    /// Writes a live credential into the harness's auth.
    fn write_live(&self, account: &Account, live: &Live) -> Result<()>;

    /// Writes a standing credential into the harness's auth.
    fn write_standing(&self, account: &StandingAccount) -> Result<()>;

    /// Removes what a follower wrote (on unpair).
    fn clear(&self) -> Result<()>;
}

/// Every adapter this machine knows.
pub fn registry(cfg: &Config) -> Result<BTreeMap<String, Arc<dyn Adapter>>> {
    let mut m: BTreeMap<String, Arc<dyn Adapter>> = BTreeMap::new();
    m.insert(
        "claude".into(),
        Arc::new(claude::Claude::new(cfg.claude.clone())),
    );
    Ok(m)
}
