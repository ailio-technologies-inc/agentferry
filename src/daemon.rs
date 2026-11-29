//! The daemon: one per machine. It holds the Iroh endpoint, the pairings and the state, publishes the harnesses this machine
//! is the source for, and applies the ones it follows.

use crate::{
    adapter::{self, Account, Adapter},
    config::Config,
    net,
    proto::{
        ALPN, Live, Msg, PROTO, Selection, StandingAccount, is_newer, next_generation, read_msg,
        write_msg,
    },
    state::{AccountSet, AppliedKind, Followed, FollowerPeer, HostPeer, Store},
    ticket::{PendingPairings, Ticket},
    util::now_ms,
};
use anyhow::{Context, Result, bail};
use iroh::{Endpoint, EndpointId, endpoint::Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc, watch};
use tracing::{debug, info, warn};

/// What a follower should write for a Selection now.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    /// The live credential: fresh enough.
    Live(Live),
    /// The account's standing credential: the live one is missing or too close to expiry.
    Standing(StandingAccount),
    /// Nothing usable.
    Nothing,
}

/// Live while it has more than `margin_ms` left (or never expires), else the account's standing credential, else nothing.
pub fn choose(sel: &Selection, standing: &[StandingAccount], now: i64, margin_ms: i64) -> Choice {
    if let Some(live) = &sel.live
        && live.expires_at.is_none_or(|e| e - now > margin_ms)
    {
        return Choice::Live(live.clone());
    }
    match standing
        .iter()
        .find(|a| a.account_id == sel.account_id && a.expires_at.is_none_or(|e| e > now))
    {
        Some(a) => Choice::Standing(a.clone()),
        None => Choice::Nothing,
    }
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn fingerprint(c: &Choice) -> String {
    match c {
        Choice::Live(l) => format!("live:{:016x}", fnv(&l.credential.to_string())),
        Choice::Standing(a) => format!("standing:{}:{:016x}", a.account_id, fnv(&a.token)),
        Choice::Nothing => "none".into(),
    }
}

/// Whether what a follower applied is still usable.
fn is_fresh(f: &Followed, now: i64, margin_ms: i64) -> bool {
    match f.applied {
        AppliedKind::Live => f.applied_expires_at.is_none_or(|e| e - now > margin_ms),
        AppliedKind::Standing => f.applied_expires_at.is_none_or(|e| e > now),
        AppliedKind::None => false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerStatus {
    pub id: String,
    pub label: String,
    pub connected: bool,
    pub paired_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessStatus {
    pub harness: String,
    /// `source`, `follower`, or `none`.
    pub role: String,
    pub account_id: Option<String>,
    pub account_label: Option<String>,
    /// On a follower: `live`, `standing` or `none`; on a source: `live`.
    pub credential: Option<String>,
    pub expires_at: Option<i64>,
    pub generation: Option<u64>,
    pub standing_accounts: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub node_id: String,
    pub label: String,
    pub version: String,
    pub sources: Vec<String>,
    pub host: Option<PeerStatus>,
    pub followers: Vec<PeerStatus>,
    pub harnesses: Vec<HarnessStatus>,
    /// The updater's state, when the daemon runs one.
    #[serde(default)]
    pub update: Option<crate::update::UpdateStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountSummary {
    pub harness: String,
    pub account_id: String,
    pub label: String,
    pub added_at: i64,
    pub expires_at: Option<i64>,
}

/// The hook's question: is this harness's credential fresh?
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    /// This machine does not follow a source for the harness.
    NotFollowing,
    Fresh,
    Stale,
}

struct Shared {
    peers: crate::state::Peers,
    accounts: crate::state::Accounts,
    state: crate::state::State,
}

struct Inner {
    cfg: Config,
    store: Store,
    ep: Endpoint,
    adapters: BTreeMap<String, Arc<dyn Adapter>>,
    shared: Mutex<Shared>,
    /// Bumped whenever what a source publishes changes.
    published: watch::Sender<u64>,
    /// Signalled when a follower applies something.
    applied: Notify,
    /// Wakes the follow loop (a new pairing).
    follow_wake: Notify,
    /// Wakes the source loop (sources changed).
    source_wake: Notify,
    pairings: Mutex<PendingPairings>,
    /// Connected followers: their connection's stable id and a sender for out-of-band messages.
    followers: Mutex<HashMap<EndpointId, (usize, mpsc::UnboundedSender<Msg>)>>,
    /// The connection to this machine's source, when up.
    host_tx: Mutex<Option<mpsc::UnboundedSender<Msg>>>,
    shutdown: watch::Sender<bool>,
    last_errors: Mutex<HashMap<String, String>>,
    last_keepalive: Mutex<Option<Instant>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A handle on a running daemon.
#[derive(Clone)]
pub struct Daemon {
    inner: Arc<Inner>,
}

enum SessionEnd {
    /// The pairing ended; the host is forgotten.
    Unpaired,
    Closed,
}

impl Daemon {
    /// Opens the state, binds the endpoint and starts the daemon's tasks.
    pub async fn start(cfg: Config) -> Result<Daemon> {
        let store = Store::open(&cfg.home)?;
        let key = store.key()?;
        let adapters = adapter::registry(&cfg)?;
        let shared = Shared {
            peers: store.peers()?,
            accounts: store.accounts()?,
            state: store.state()?,
        };
        let ep = net::bind(&cfg, key).await?;
        let inner = Arc::new(Inner {
            ep,
            store,
            adapters,
            shared: Mutex::new(shared),
            published: watch::Sender::new(0),
            applied: Notify::new(),
            follow_wake: Notify::new(),
            source_wake: Notify::new(),
            pairings: Mutex::new(PendingPairings::default()),
            followers: Mutex::new(HashMap::new()),
            host_tx: Mutex::new(None),
            shutdown: watch::Sender::new(false),
            last_errors: Mutex::new(HashMap::new()),
            last_keepalive: Mutex::new(None),
            cfg,
        });
        info!(node_id = %inner.ep.id(), label = %inner.cfg.label, "agentferry daemon started");
        tokio::spawn(accept_loop(inner.clone()));
        tokio::spawn(source_loop(inner.clone()));
        tokio::spawn(follow_loop(inner.clone()));
        tokio::spawn(apply_loop(inner.clone()));
        Ok(Daemon { inner })
    }

    pub fn id(&self) -> EndpointId {
        self.inner.ep.id()
    }

    /// The local sockets the endpoint is bound to.
    pub fn bound_sockets(&self) -> Vec<std::net::SocketAddr> {
        self.inner.ep.bound_sockets()
    }

    pub fn config(&self) -> &Config {
        &self.inner.cfg
    }

    /// Stops every task and closes the endpoint.
    pub async fn shutdown(&self) {
        self.inner.shutdown.send_replace(true);
        self.inner.ep.close().await;
    }

    /// Makes this machine the source for `harnesses` (replacing the list). A harness it followed stops being followed.
    pub fn set_sources(&self, harnesses: Vec<String>) -> Result<Vec<String>> {
        let inner = &self.inner;
        for h in &harnesses {
            if !inner.adapters.contains_key(h) {
                bail!(
                    "unknown harness {h:?} (known: {})",
                    inner
                        .adapters
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        let mut sh = lock(&inner.shared);
        let mut list = harnesses;
        list.sort();
        list.dedup();
        for h in &list {
            sh.state.followed.remove(h);
            if !sh.state.sources.contains(h) {
                sh.accounts.harnesses.remove(h);
            }
        }
        sh.state.published.retain(|h, _| list.contains(h));
        sh.state.sources = list.clone();
        inner.store.save_state(&sh.state)?;
        inner.store.save_accounts(&sh.accounts)?;
        drop(sh);
        inner.source_wake.notify_one();
        Ok(list)
    }

    /// Issues a pairing ticket. A machine that is the source for nothing becomes the source for `claude`.
    pub async fn pair(&self, ttl: Option<Duration>) -> Result<String> {
        let inner = &self.inner;
        let no_sources = lock(&inner.shared).state.sources.is_empty();
        if no_sources {
            self.set_sources(vec!["claude".into()])?;
            info!("this machine is now the source for claude");
        }
        let expires_at = now_ms() + ttl.unwrap_or(inner.cfg.pair_ttl).as_millis() as i64;
        let secret = lock(&inner.pairings).issue(expires_at);
        let addr = net::ticket_addr(&inner.ep, Duration::from_secs(5)).await;
        Ok(Ticket {
            addr,
            secret,
            expires_at,
        }
        .encode())
    }

    /// Pairs with the source that issued `ticket` and starts following it. Returns the source's label.
    pub async fn follow(&self, ticket: &str) -> Result<String> {
        let inner = &self.inner;
        let t = Ticket::decode(ticket)?;
        if t.is_expired(now_ms()) {
            bail!("the ticket has expired; run `agentferry pair` on the source again");
        }
        if t.addr.id == inner.ep.id() {
            bail!("that ticket is this machine's own");
        }
        if let Some(h) = &lock(&inner.shared).peers.host
            && h.id != t.addr.id
        {
            bail!(
                "already following {} ({}); run `agentferry unpair {}` first",
                h.label,
                h.id.fmt_short(),
                h.label
            );
        }
        let conn = tokio::time::timeout(
            Duration::from_secs(30),
            inner.ep.connect(t.addr.clone(), ALPN),
        )
        .await
        .context("could not reach the source within 30s")?
        .context("connecting to the source")?;
        let (mut send, mut recv) = conn.open_bi().await.context("opening a stream")?;
        write_msg(
            &mut send,
            &Msg::Pair {
                proto: PROTO,
                secret: t.secret.clone(),
                label: inner.cfg.label.clone(),
            },
        )
        .await?;
        let reply = tokio::time::timeout(Duration::from_secs(15), read_msg(&mut recv)).await;
        let label = match reply {
            Ok(Ok(Some(Msg::Paired { label }))) => label,
            _ => {
                conn.close(0u32.into(), b"");
                bail!(
                    "the source refused the ticket (already used, expired, or issued before its daemon restarted)"
                );
            }
        };
        {
            let mut sh = lock(&inner.shared);
            sh.peers.host = Some(HostPeer {
                id: t.addr.id,
                addr: t.addr.clone(),
                label: label.clone(),
                paired_at: now_ms(),
            });
            inner.store.save_peers(&sh.peers)?;
        }
        conn.close(0u32.into(), b"paired");
        info!(source = %t.addr.id.fmt_short(), %label, "paired with a source");
        inner.follow_wake.notify_one();
        Ok(label)
    }

    /// Ends a pairing: a follower (by id, id prefix or label) on a source, or the source (by id, label or `host`) on a follower.
    pub fn unpair(&self, peer: &str) -> Result<String> {
        let inner = &self.inner;
        let peer = peer.trim();
        let matches = |id: &EndpointId, label: &str| {
            label == peer
                || id.to_string() == peer
                || (peer.len() >= 6 && id.to_string().starts_with(peer))
        };
        let mut sh = lock(&inner.shared);
        let removed: Vec<FollowerPeer> = sh
            .peers
            .followers
            .iter()
            .filter(|f| matches(&f.id, &f.label))
            .cloned()
            .collect();
        if !removed.is_empty() {
            sh.peers
                .followers
                .retain(|f| !removed.iter().any(|r| r.id == f.id));
            inner.store.save_peers(&sh.peers)?;
            drop(sh);
            let conns = lock(&inner.followers);
            for f in &removed {
                if let Some((_, tx)) = conns.get(&f.id) {
                    let _ = tx.send(Msg::Unpair);
                }
                info!(peer = %f.id.fmt_short(), label = %f.label, "unpaired a follower");
            }
            return Ok(removed
                .iter()
                .map(|f| format!("follower {}", f.label))
                .collect::<Vec<_>>()
                .join(", "));
        }
        let host = sh.peers.host.clone();
        drop(sh);
        if let Some(h) = host
            && (peer == "host" || peer == "source" || matches(&h.id, &h.label))
        {
            if let Some(tx) = lock(&inner.host_tx).as_ref() {
                let _ = tx.send(Msg::Unpair);
            }
            forget_host(inner)?;
            info!(source = %h.id.fmt_short(), label = %h.label, "unpaired from the source");
            return Ok(format!("source {}", h.label));
        }
        bail!("no paired peer matches {peer:?} (see `agentferry status`)")
    }

    /// Registers a standing credential on the source. The account is the harness's current one unless `account_id` is given.
    pub async fn account_add(
        &self,
        harness: &str,
        token: &str,
        label: Option<String>,
        account_id: Option<String>,
    ) -> Result<AccountSummary> {
        let inner = &self.inner;
        let adapter = inner.adapter(harness)?;
        if !adapter.has_standing() {
            bail!("{}", adapter.standing_hint());
        }
        if !lock(&inner.shared)
            .state
            .sources
            .iter()
            .any(|s| s == harness)
        {
            bail!(
                "this machine is not the source for {harness}: add standing accounts on the source (or run `agentferry host {harness}` here)"
            );
        }
        let token = token.trim().to_string();
        if token.is_empty() {
            bail!("empty token");
        }
        let a = adapter.clone();
        let current =
            tokio::task::spawn_blocking(move || -> Result<Option<(Account, serde_json::Value)>> {
                let Some(s) = a.read()? else { return Ok(None) };
                Ok(Some((a.account(&s)?, s)))
            })
            .await??;
        let (account_id, default_label, meta) = match (account_id, &current) {
            (Some(id), Some((acct, s))) if acct.id == id => {
                (id, acct.label.clone(), adapter.standing_meta(s))
            }
            (Some(id), _) => (id.clone(), id, serde_json::Value::Null),
            (None, Some((acct, s))) => (
                acct.id.clone(),
                acct.label.clone(),
                adapter.standing_meta(s),
            ),
            (None, None) => bail!(
                "{harness} is not signed in here, so the account is unknown: pass --account <id>"
            ),
        };
        let now = now_ms();
        let account = StandingAccount {
            account_id: account_id.clone(),
            label: label.unwrap_or(default_label),
            token,
            added_at: now,
            expires_at: adapter.standing_lifetime_ms().map(|l| now + l),
            meta,
        };
        let summary = summarize(harness, &account);
        let mut sh = lock(&inner.shared);
        let set = sh
            .accounts
            .harnesses
            .entry(harness.to_string())
            .or_default();
        set.accounts.retain(|a| a.account_id != account_id);
        set.accounts.push(account);
        set.version += 1;
        inner.store.save_accounts(&sh.accounts)?;
        drop(sh);
        info!(harness, account = %summary.label, "standing account added");
        inner.published.send_modify(|v| *v += 1);
        Ok(summary)
    }

    /// The standing accounts this machine holds (never the tokens).
    pub fn account_list(&self, harness: Option<&str>) -> Vec<AccountSummary> {
        let sh = lock(&self.inner.shared);
        sh.accounts
            .harnesses
            .iter()
            .filter(|(h, _)| harness.is_none_or(|x| x == h.as_str()))
            .flat_map(|(h, set)| set.accounts.iter().map(|a| summarize(h, a)))
            .collect()
    }

    /// Removes a standing account (by id or label) on the source; followers delete it.
    pub fn account_remove(&self, harness: &str, account: &str) -> Result<AccountSummary> {
        let inner = &self.inner;
        let mut sh = lock(&inner.shared);
        if !sh.state.sources.iter().any(|s| s == harness) {
            bail!("this machine is not the source for {harness}");
        }
        let set = sh
            .accounts
            .harnesses
            .entry(harness.to_string())
            .or_default();
        let Some(i) = set
            .accounts
            .iter()
            .position(|a| a.account_id == account || a.label == account)
        else {
            bail!("no standing {harness} account {account:?}");
        };
        let removed = set.accounts.remove(i);
        set.version += 1;
        inner.store.save_accounts(&sh.accounts)?;
        drop(sh);
        info!(harness, account = %removed.label, "standing account removed");
        inner.published.send_modify(|v| *v += 1);
        Ok(summarize(harness, &removed))
    }

    pub fn status(&self) -> Status {
        let inner = &self.inner;
        let sh = lock(&inner.shared);
        let followers_conns = lock(&inner.followers);
        let host_connected = lock(&inner.host_tx).is_some();
        let mut harnesses = vec![];
        for name in inner.adapters.keys() {
            let standing = sh
                .accounts
                .harnesses
                .get(name)
                .map_or(0, |s| s.accounts.len());
            let h = if sh.state.sources.contains(name) {
                let p = sh.state.published.get(name);
                HarnessStatus {
                    harness: name.clone(),
                    role: "source".into(),
                    account_id: p.map(|p| p.account_id.clone()),
                    account_label: p.map(|p| p.label.clone()),
                    credential: p.map(|p| if p.live.is_some() { "live" } else { "none" }.into()),
                    expires_at: p.and_then(|p| p.live.as_ref()).and_then(|l| l.expires_at),
                    generation: p.map(|p| p.generation),
                    standing_accounts: standing,
                }
            } else if let Some(f) = sh.state.followed.get(name) {
                HarnessStatus {
                    harness: name.clone(),
                    role: "follower".into(),
                    account_id: Some(f.selection.account_id.clone()),
                    account_label: Some(f.selection.label.clone()),
                    credential: Some(
                        match f.applied {
                            AppliedKind::Live => "live",
                            AppliedKind::Standing => "standing",
                            AppliedKind::None => "none",
                        }
                        .into(),
                    ),
                    expires_at: f.applied_expires_at,
                    generation: Some(f.selection.generation),
                    standing_accounts: standing,
                }
            } else {
                continue;
            };
            harnesses.push(h);
        }
        Status {
            node_id: inner.ep.id().to_string(),
            label: inner.cfg.label.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
            sources: sh.state.sources.clone(),
            host: sh.peers.host.as_ref().map(|h| PeerStatus {
                id: h.id.to_string(),
                label: h.label.clone(),
                connected: host_connected,
                paired_at: h.paired_at,
            }),
            followers: sh
                .peers
                .followers
                .iter()
                .map(|f| PeerStatus {
                    id: f.id.to_string(),
                    label: f.label.clone(),
                    connected: followers_conns.contains_key(&f.id),
                    paired_at: f.paired_at,
                })
                .collect(),
            harnesses,
            update: crate::update::status(),
        }
    }

    /// Whether `harness`'s credential here is fresh; on a follower whose credential is stale, waits up to `timeout` for a
    /// fresh one.
    pub async fn wait_fresh(&self, harness: &str, timeout: Duration) -> Freshness {
        let inner = &self.inner;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = inner.applied.notified();
            let state = {
                let sh = lock(&inner.shared);
                if sh.peers.host.is_none() || sh.state.sources.iter().any(|s| s == harness) {
                    Freshness::NotFollowing
                } else {
                    match sh.state.followed.get(harness) {
                        Some(f) if is_fresh(f, now_ms(), inner.margin_ms()) => Freshness::Fresh,
                        _ => Freshness::Stale,
                    }
                }
            };
            if state != Freshness::Stale || tokio::time::Instant::now() >= deadline {
                return state;
            }
            let wait = deadline.min(tokio::time::Instant::now() + Duration::from_millis(250));
            let _ = tokio::time::timeout_at(wait, notified).await;
        }
    }

    /// Re-reads the sources and re-applies the followed harnesses now, rather than at the next poll.
    pub async fn poll_now(&self) {
        poll_sources(&self.inner).await;
        apply_all(&self.inner);
    }
}

fn summarize(harness: &str, a: &StandingAccount) -> AccountSummary {
    AccountSummary {
        harness: harness.into(),
        account_id: a.account_id.clone(),
        label: a.label.clone(),
        added_at: a.added_at,
        expires_at: a.expires_at,
    }
}

impl Inner {
    fn adapter(&self, harness: &str) -> Result<Arc<dyn Adapter>> {
        self.adapters
            .get(harness)
            .cloned()
            .with_context(|| format!("unknown harness {harness:?}"))
    }

    fn margin_ms(&self) -> i64 {
        self.cfg.live_margin.as_millis() as i64
    }

    fn stopping(&self) -> bool {
        *self.shutdown.borrow()
    }

    /// Logs an error once per distinct message per key.
    fn note_error(&self, key: &str, err: &anyhow::Error) {
        let msg = format!("{err:#}");
        let mut last = lock(&self.last_errors);
        if last.get(key) != Some(&msg) {
            warn!(%key, error = %msg);
            last.insert(key.to_string(), msg);
        }
    }

    fn clear_error(&self, key: &str) {
        lock(&self.last_errors).remove(key);
    }
}

async fn until_shutdown(inner: &Inner) {
    let mut rx = inner.shutdown.subscribe();
    let _ = rx.wait_for(|s| *s).await;
}

// ---- Source -------------------------------------------------------------------------------------------------------------

async fn source_loop(inner: Arc<Inner>) {
    loop {
        poll_sources(&inner).await;
        tokio::select! {
            _ = tokio::time::sleep(inner.cfg.poll) => {}
            _ = inner.source_wake.notified() => {}
            _ = until_shutdown(&inner) => return,
        }
    }
}

async fn poll_sources(inner: &Arc<Inner>) {
    let sources = lock(&inner.shared).state.sources.clone();
    for h in sources {
        let Ok(adapter) = inner.adapter(&h) else {
            continue;
        };
        let read = tokio::task::spawn_blocking(move || -> Result<Option<(Account, Live)>> {
            let Some(s) = adapter.read()? else {
                return Ok(None);
            };
            Ok(Some((adapter.account(&s)?, adapter.live(&s)?)))
        })
        .await;
        let key = format!("source {h}");
        match read {
            Ok(Ok(Some((account, live)))) => {
                inner.clear_error(&key);
                maybe_keepalive(inner, &h, &live);
                if let Err(e) = publish(inner, &h, account, live) {
                    inner.note_error(&key, &e);
                }
            }
            Ok(Ok(None)) => inner.note_error(
                &key,
                &anyhow::anyhow!("{h} is not signed in on this machine"),
            ),
            Ok(Err(e)) => inner.note_error(&key, &e),
            Err(e) => inner.note_error(&key, &e.into()),
        }
    }
}

fn publish(inner: &Inner, harness: &str, account: Account, live: Live) -> Result<()> {
    let mut sh = lock(&inner.shared);
    let prev = sh.state.published.get(harness);
    if prev.is_some_and(|p| {
        p.account_id == account.id && p.label == account.label && p.live.as_ref() == Some(&live)
    }) {
        return Ok(());
    }
    let generation = next_generation(prev.map_or(0, |p| p.generation), now_ms());
    let switched = prev.is_none_or(|p| p.account_id != account.id);
    sh.state.published.insert(
        harness.to_string(),
        Selection {
            harness: harness.to_string(),
            generation,
            account_id: account.id,
            label: account.label.clone(),
            live: Some(live),
        },
    );
    inner.store.save_state(&sh.state)?;
    drop(sh);
    if switched {
        info!(harness, account = %account.label, generation, "publishing a new account");
    } else {
        debug!(harness, account = %account.label, generation, "publishing a new live credential");
    }
    inner.published.send_modify(|v| *v += 1);
    Ok(())
}

/// With `AGENTFERRY_HOST_KEEPALIVE=1`, a minimal `claude -p` run shortly before the token expires, so Claude Code itself
/// refreshes it (Claude Code stays the only refresher). At most once every ten minutes.
fn maybe_keepalive(inner: &Arc<Inner>, harness: &str, live: &Live) {
    if !inner.cfg.keepalive || harness != "claude" {
        return;
    }
    let Some(exp) = live.expires_at else { return };
    if exp - now_ms() > 2 * inner.margin_ms() {
        return;
    }
    {
        let mut last = lock(&inner.last_keepalive);
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(600)) {
            return;
        }
        *last = Some(Instant::now());
    }
    let bin = inner.cfg.claude.bin.clone();
    info!("live token near expiry: running `claude -p` so Claude Code refreshes it");
    tokio::spawn(async move {
        let run = tokio::process::Command::new(&bin)
            .args(["-p", "Reply with OK."])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .status();
        match tokio::time::timeout(Duration::from_secs(120), run).await {
            Ok(Ok(s)) if s.success() => debug!("keepalive run finished"),
            Ok(Ok(s)) => warn!(status = ?s.code(), "keepalive run failed"),
            Ok(Err(e)) => warn!(error = %e, "keepalive: could not run {bin}"),
            Err(_) => warn!("keepalive run timed out"),
        }
    });
}

async fn accept_loop(inner: Arc<Inner>) {
    while let Some(incoming) = inner.ep.accept().await {
        let inner = inner.clone();
        tokio::spawn(async move {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(e) => {
                    debug!(error = %e, "incoming connection failed");
                    return;
                }
            };
            let remote = conn.remote_id();
            let paired = lock(&inner.shared).peers.is_follower(&remote);
            if paired {
                serve_follower(&inner, conn, remote).await;
            } else if lock(&inner.pairings).any(now_ms()) {
                serve_pairing(&inner, conn, remote).await;
            } else {
                debug!(peer = %remote.fmt_short(), "refused a connection from an unpaired node");
                conn.close(0u32.into(), b"");
            }
        });
    }
}

async fn serve_pairing(inner: &Inner, conn: Connection, remote: EndpointId) {
    let first = tokio::time::timeout(Duration::from_secs(10), async {
        let (send, mut recv) = conn.accept_bi().await?;
        let msg = read_msg(&mut recv).await?;
        anyhow::Ok((send, msg))
    })
    .await;
    let (mut send, label) = match first {
        Ok(Ok((
            send,
            Some(Msg::Pair {
                proto,
                secret,
                label,
            }),
        ))) if proto == PROTO && lock(&inner.pairings).redeem(&secret, now_ms()) => (send, label),
        _ => {
            warn!(peer = %remote.fmt_short(), "refused a pairing attempt (no valid ticket secret)");
            conn.close(0u32.into(), b"");
            return;
        }
    };
    {
        let mut sh = lock(&inner.shared);
        sh.peers.followers.retain(|f| f.id != remote);
        sh.peers.followers.push(FollowerPeer {
            id: remote,
            label: label.clone(),
            paired_at: now_ms(),
        });
        if let Err(e) = inner.store.save_peers(&sh.peers) {
            warn!(error = %e, "saving peers");
        }
    }
    info!(peer = %remote.fmt_short(), %label, "paired a follower");
    let _ = write_msg(
        &mut send,
        &Msg::Paired {
            label: inner.cfg.label.clone(),
        },
    )
    .await;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
}

/// Reads frames into a channel, so the session loop can `select!` without cancelling a half-read frame.
fn spawn_reader(mut recv: iroh::endpoint::RecvStream) -> mpsc::Receiver<Msg> {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        while let Ok(Some(m)) = read_msg(&mut recv).await {
            if tx.send(m).await.is_err() {
                break;
            }
        }
    });
    rx
}

async fn serve_follower(inner: &Arc<Inner>, conn: Connection, remote: EndpointId) {
    let opened = tokio::time::timeout(Duration::from_secs(30), async {
        let (send, mut recv) = conn.accept_bi().await?;
        let hello = read_msg(&mut recv).await?;
        anyhow::Ok((send, recv, hello))
    })
    .await;
    let (mut send, recv, label, mut sent_gen, mut sent_acc) = match opened {
        Ok(Ok((
            send,
            recv,
            Some(Msg::Hello {
                proto,
                label,
                last_generation,
                accounts_version,
            }),
        ))) if proto == PROTO => (send, recv, label, last_generation, accounts_version),
        _ => {
            debug!(peer = %remote.fmt_short(), "follower sent no valid Hello");
            conn.close(0u32.into(), b"");
            return;
        }
    };
    info!(peer = %remote.fmt_short(), %label, "follower connected");
    let (tx, mut ctrl) = mpsc::unbounded_channel();
    let stable = conn.stable_id();
    lock(&inner.followers).insert(remote, (stable, tx));
    let mut frames = spawn_reader(recv);
    let mut published = inner.published.subscribe();
    let mut ping = tokio::time::interval(inner.cfg.ping);
    ping.tick().await;
    let mut last_seen = Instant::now();
    let result: Result<()> = async {
        send_updates(inner, &mut send, &mut sent_gen, &mut sent_acc).await?;
        loop {
            tokio::select! {
                _ = published.changed() => send_updates(inner, &mut send, &mut sent_gen, &mut sent_acc).await?,
                m = frames.recv() => {
                    let Some(m) = m else { break };
                    last_seen = Instant::now();
                    match m {
                        Msg::Ping { nonce } => write_msg(&mut send, &Msg::Pong { nonce }).await?,
                        Msg::Unpair => {
                            let mut sh = lock(&inner.shared);
                            sh.peers.followers.retain(|f| f.id != remote);
                            inner.store.save_peers(&sh.peers)?;
                            info!(peer = %remote.fmt_short(), %label, "the follower unpaired");
                            break;
                        }
                        _ => {}
                    }
                }
                m = ctrl.recv() => match m {
                    Some(Msg::Unpair) => {
                        write_msg(&mut send, &Msg::Unpair).await?;
                        let _ = send.finish();
                        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                        break;
                    }
                    Some(m) => write_msg(&mut send, &m).await?,
                    None => break,
                },
                _ = ping.tick() => {
                    if last_seen.elapsed() > inner.cfg.ping * 3 {
                        warn!(peer = %remote.fmt_short(), %label, "follower went silent");
                        break;
                    }
                    write_msg(&mut send, &Msg::Ping { nonce: rand::random() }).await?;
                }
                _ = until_shutdown(inner) => break,
            }
        }
        Ok(())
    }
    .await;
    {
        let mut conns = lock(&inner.followers);
        if conns.get(&remote).is_some_and(|(id, _)| *id == stable) {
            conns.remove(&remote);
        }
    }
    match result {
        Ok(()) => info!(peer = %remote.fmt_short(), %label, "follower disconnected"),
        Err(e) => {
            info!(peer = %remote.fmt_short(), %label, error = %format!("{e:#}"), "follower disconnected")
        }
    }
    conn.close(0u32.into(), b"bye");
}

/// Sends a follower whatever it has not seen: newer standing-account sets first, then newer Selections.
async fn send_updates(
    inner: &Inner,
    send: &mut iroh::endpoint::SendStream,
    sent_gen: &mut BTreeMap<String, u64>,
    sent_acc: &mut BTreeMap<String, u64>,
) -> Result<()> {
    let (selections, accounts): (Vec<Selection>, BTreeMap<String, AccountSet>) = {
        let sh = lock(&inner.shared);
        (
            sh.state
                .published
                .values()
                .filter(|s| sh.state.sources.contains(&s.harness))
                .cloned()
                .collect(),
            sh.accounts
                .harnesses
                .iter()
                .filter(|(h, _)| sh.state.sources.contains(h))
                .map(|(h, s)| (h.clone(), s.clone()))
                .collect(),
        )
    };
    for (h, set) in accounts {
        if set.version > sent_acc.get(&h).copied().unwrap_or(0) {
            write_msg(
                send,
                &Msg::Accounts {
                    harness: h.clone(),
                    version: set.version,
                    accounts: set.accounts,
                },
            )
            .await?;
            sent_acc.insert(h, set.version);
        }
    }
    for sel in selections {
        if sel.generation > sent_gen.get(&sel.harness).copied().unwrap_or(0) {
            sent_gen.insert(sel.harness.clone(), sel.generation);
            write_msg(send, &Msg::Selection(sel)).await?;
        }
    }
    Ok(())
}

// ---- Follower -----------------------------------------------------------------------------------------------------------

async fn follow_loop(inner: Arc<Inner>) {
    let mut backoff = Duration::from_millis(500);
    loop {
        if inner.stopping() {
            return;
        }
        let host = lock(&inner.shared).peers.host.clone();
        let Some(host) = host else {
            tokio::select! {
                _ = inner.follow_wake.notified() => continue,
                _ = until_shutdown(&inner) => return,
            }
        };
        let started = Instant::now();
        match run_session(&inner, &host).await {
            Ok(SessionEnd::Unpaired) => continue,
            Ok(SessionEnd::Closed) => debug!(source = %host.label, "session closed"),
            Err(e) => inner.note_error("follow", &e),
        }
        *lock(&inner.host_tx) = None;
        if started.elapsed() > Duration::from_secs(30) {
            backoff = Duration::from_millis(500);
        }
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = inner.follow_wake.notified() => {}
            _ = until_shutdown(&inner) => return,
        }
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

async fn run_session(inner: &Arc<Inner>, host: &HostPeer) -> Result<SessionEnd> {
    let conn = tokio::time::timeout(
        Duration::from_secs(20),
        inner.ep.connect(host.addr.clone(), ALPN),
    )
    .await
    .context("source unreachable (timed out)")?
    .context("source unreachable")?;
    let (mut send, recv) = conn.open_bi().await?;
    let (last_generation, accounts_version) = {
        let sh = lock(&inner.shared);
        (
            sh.state
                .followed
                .iter()
                .map(|(h, f)| (h.clone(), f.selection.generation))
                .collect(),
            sh.accounts
                .harnesses
                .iter()
                .filter(|(h, _)| !sh.state.sources.contains(h))
                .map(|(h, s)| (h.clone(), s.version))
                .collect(),
        )
    };
    write_msg(
        &mut send,
        &Msg::Hello {
            proto: PROTO,
            label: inner.cfg.label.clone(),
            last_generation,
            accounts_version,
        },
    )
    .await?;
    let (tx, mut ctrl) = mpsc::unbounded_channel();
    *lock(&inner.host_tx) = Some(tx);
    inner.clear_error("follow");
    info!(source = %host.id.fmt_short(), label = %host.label, "connected to the source");
    let mut frames = spawn_reader(recv);
    let mut ping = tokio::time::interval(inner.cfg.ping);
    ping.tick().await;
    let mut last_seen = Instant::now();
    let end = async {
        loop {
            tokio::select! {
                m = frames.recv() => {
                    let Some(m) = m else { return Ok(SessionEnd::Closed) };
                    last_seen = Instant::now();
                    match m {
                        Msg::Accounts { harness, version, accounts } => on_accounts(inner, harness, version, accounts)?,
                        Msg::Selection(sel) => on_selection(inner, sel)?,
                        Msg::Ping { nonce } => write_msg(&mut send, &Msg::Pong { nonce }).await?,
                        Msg::Unpair => {
                            info!(source = %host.label, "the source unpaired this machine");
                            forget_host(inner)?;
                            return Ok(SessionEnd::Unpaired);
                        }
                        _ => {}
                    }
                }
                m = ctrl.recv() => match m {
                    Some(Msg::Unpair) => {
                        write_msg(&mut send, &Msg::Unpair).await?;
                        let _ = send.finish();
                        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
                        return Ok(SessionEnd::Unpaired);
                    }
                    Some(m) => write_msg(&mut send, &m).await?,
                    None => return Ok(SessionEnd::Closed),
                },
                _ = ping.tick() => {
                    if last_seen.elapsed() > inner.cfg.ping * 3 {
                        bail!("the source went silent");
                    }
                    write_msg(&mut send, &Msg::Ping { nonce: rand::random() }).await?;
                }
                _ = until_shutdown(inner) => return Ok(SessionEnd::Closed),
            }
        }
    }
    .await;
    *lock(&inner.host_tx) = None;
    conn.close(0u32.into(), b"bye");
    if matches!(end, Ok(SessionEnd::Closed)) {
        info!(source = %host.label, "disconnected from the source");
    }
    end
}

fn on_accounts(
    inner: &Inner,
    harness: String,
    version: u64,
    accounts: Vec<StandingAccount>,
) -> Result<()> {
    {
        let mut sh = lock(&inner.shared);
        if sh.state.sources.contains(&harness) {
            return Ok(());
        }
        let n = accounts.len();
        sh.accounts
            .harnesses
            .insert(harness.clone(), AccountSet { version, accounts });
        inner.store.save_accounts(&sh.accounts)?;
        info!(%harness, accounts = n, version, "standing accounts updated");
    }
    apply_harness(inner, &harness, None);
    Ok(())
}

fn on_selection(inner: &Inner, sel: Selection) -> Result<()> {
    {
        let sh = lock(&inner.shared);
        if sh.state.sources.contains(&sel.harness) {
            return Ok(());
        }
        if !inner.adapters.contains_key(&sel.harness) {
            debug!(harness = %sel.harness, "no adapter here for a followed harness; ignored");
            return Ok(());
        }
        let last = sh
            .state
            .followed
            .get(&sel.harness)
            .map(|f| f.selection.generation);
        if !is_newer(sel.generation, last) {
            debug!(harness = %sel.harness, generation = sel.generation, "ignored a stale Selection");
            return Ok(());
        }
    }
    let h = sel.harness.clone();
    apply_harness(inner, &h, Some(sel));
    Ok(())
}

async fn apply_loop(inner: Arc<Inner>) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(inner.cfg.poll) => {}
            _ = until_shutdown(&inner) => return,
        }
        apply_all(&inner);
    }
}

fn apply_all(inner: &Inner) {
    let harnesses: Vec<String> = lock(&inner.shared).state.followed.keys().cloned().collect();
    for h in harnesses {
        apply_harness(inner, &h, None);
    }
}

/// Writes what a followed harness should hold now: the new Selection if one arrived, else the last one (live while fresh,
/// then the standing credential).
fn apply_harness(inner: &Inner, harness: &str, new_sel: Option<Selection>) {
    let Ok(adapter) = inner.adapter(harness) else {
        return;
    };
    let mut sh = lock(&inner.shared);
    if sh.state.sources.iter().any(|s| s == harness) {
        return;
    }
    let prev = sh.state.followed.get(harness).cloned();
    let Some(sel) = new_sel.or_else(|| prev.as_ref().map(|p| p.selection.clone())) else {
        return;
    };
    let standing = sh
        .accounts
        .harnesses
        .get(harness)
        .map(|s| s.accounts.clone())
        .unwrap_or_default();
    let now = now_ms();
    let choice = choose(&sel, &standing, now, inner.margin_ms());
    let fp = fingerprint(&choice);
    let unchanged = prev.as_ref().is_some_and(|p| p.fingerprint == fp);
    let key = format!("apply {harness}");
    let (applied, expires) = match &choice {
        Choice::Live(l) => (AppliedKind::Live, l.expires_at),
        Choice::Standing(a) => (AppliedKind::Standing, a.expires_at),
        Choice::Nothing => (AppliedKind::None, None),
    };
    if !unchanged {
        let written = match &choice {
            Choice::Live(l) => adapter.write_live(
                &Account {
                    id: sel.account_id.clone(),
                    label: sel.label.clone(),
                },
                l,
            ),
            Choice::Standing(a) => adapter.write_standing(a),
            Choice::Nothing => {
                // A standing credential that was removed on the source is removed here too.
                if prev
                    .as_ref()
                    .is_some_and(|p| p.applied == AppliedKind::Standing)
                {
                    adapter.clear()
                } else {
                    Ok(())
                }
            }
        };
        if let Err(e) = written {
            inner.note_error(&key, &e);
            return;
        }
        inner.clear_error(&key);
        match &choice {
            Choice::Nothing => warn!(
                harness,
                account = %sel.label,
                "the live credential is expiring and there is no standing credential for this account: add one on the source with `agentferry account add`"
            ),
            _ => info!(harness, account = %sel.label, credential = ?applied, "credential written"),
        }
    }
    let applied_at = if unchanged {
        prev.as_ref().map_or(now, |p| p.applied_at)
    } else {
        now
    };
    let followed = Followed {
        selection: sel,
        applied,
        applied_expires_at: expires,
        applied_at,
        fingerprint: fp,
    };
    if prev.as_ref() != Some(&followed) {
        sh.state.followed.insert(harness.to_string(), followed);
        if let Err(e) = inner.store.save_state(&sh.state) {
            warn!(error = %e, "saving state");
        }
    }
    drop(sh);
    inner.applied.notify_waiters();
}

/// Forgets the source: deletes the credentials written for it, its standing accounts and the followed state.
fn forget_host(inner: &Inner) -> Result<()> {
    let mut sh = lock(&inner.shared);
    for h in sh.state.followed.keys() {
        if let Some(a) = inner.adapters.get(h)
            && let Err(e) = a.clear()
        {
            warn!(harness = %h, error = %e, "deleting credentials");
        }
    }
    sh.state.followed.clear();
    let sources = sh.state.sources.clone();
    sh.accounts.harnesses.retain(|h, _| sources.contains(h));
    sh.peers.host = None;
    inner.store.save_state(&sh.state)?;
    inner.store.save_accounts(&sh.accounts)?;
    inner.store.save_peers(&sh.peers)?;
    drop(sh);
    inner.applied.notify_waiters();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sel(live_exp: Option<Option<i64>>) -> Selection {
        Selection {
            harness: "claude".into(),
            generation: 1,
            account_id: "a".into(),
            label: "a".into(),
            live: live_exp.map(|e| Live {
                expires_at: e,
                credential: json!({"accessToken": "live"}),
            }),
        }
    }

    fn standing(id: &str, exp: Option<i64>) -> StandingAccount {
        StandingAccount {
            account_id: id.into(),
            label: id.into(),
            token: format!("standing-{id}"),
            added_at: 0,
            expires_at: exp,
            meta: serde_json::Value::Null,
        }
    }

    #[test]
    fn live_then_standing_near_expiry() {
        let accts = [standing("other", None), standing("a", Some(10_000))];
        assert!(matches!(
            choose(&sel(Some(Some(1_000))), &accts, 0, 100),
            Choice::Live(_)
        ));
        assert!(
            matches!(choose(&sel(Some(None)), &accts, 0, 100), Choice::Live(_)),
            "no expiry: always live"
        );
        match choose(&sel(Some(Some(1_000))), &accts, 950, 100) {
            Choice::Standing(a) => {
                assert_eq!(a.account_id, "a", "the same account's standing credential")
            }
            c => panic!("{c:?}"),
        }
        assert!(matches!(
            choose(&sel(None), &accts, 0, 100),
            Choice::Standing(_)
        ));
        assert_eq!(
            choose(&sel(Some(Some(1_000))), &accts, 20_000, 100),
            Choice::Nothing,
            "standing expired too"
        );
        assert_eq!(
            choose(
                &sel(Some(Some(1_000))),
                &[standing("other", None)],
                950,
                100
            ),
            Choice::Nothing
        );
    }
}
