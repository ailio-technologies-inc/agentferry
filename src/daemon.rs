//! The daemon: one per machine. It holds the Iroh endpoint, the pairings and the state, publishes the harnesses this machine
//! is the source for, and applies the ones it follows.

use crate::{
    adapter::{self, Account, Adapter},
    config::Config,
    net,
    proto::{
        ALPN, FEATURE_REFRESH, FEATURE_REMOTE_AUTH, Live, Msg, PROTO, Secret, Selection,
        StandingAccount, is_newer, next_generation, read_msg, write_msg,
    },
    refresh::{self, Decision, RefreshReport},
    remote_auth::{self, LoginStatus, PtyEvent, PtyLogin},
    state::{AccountSet, AppliedKind, Followed, FollowerPeer, HostPeer, RefreshRecord, Store},
    ticket::{PendingPairings, Ticket},
    util::now_ms,
};
use anyhow::{Context, Result, bail};
use iroh::{Endpoint, EndpointId, endpoint::Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc, oneshot, watch},
};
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
    /// On a source, for a follower: this follower may have its sign-in pages opened here (`agentferry remote-auth`).
    #[serde(default)]
    pub remote_auth: bool,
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
    /// Whether the credential is usable now: unexpired, and a live one not within the margin of its expiry.
    #[serde(default)]
    pub fresh: bool,
    /// Seconds until `expires_at` (negative once past).
    #[serde(default)]
    pub time_left_secs: Option<i64>,
}

/// The source keepalive (`AGENTFERRY_HOST_KEEPALIVE`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KeepaliveStatus {
    pub enabled: bool,
    /// When `claude -p` last ran (Unix ms).
    pub last_run_at: Option<i64>,
    /// `running`, `ok`, `exit <code>`, `timed out`, or why it could not run.
    pub last_result: Option<String>,
    /// Runs since the daemon started.
    pub runs: u64,
    /// With refresh on sync, where the fields above are the forced refreshes: the plain near-expiry `claude -p` keepalive
    /// stands in, because the last forced refresh failed for a reason other than someone else changing the credentials.
    #[serde(default)]
    pub fallback_active: bool,
    /// The plain keepalive's own runs while standing in: when it last ran, how that went, runs since the daemon started.
    #[serde(default)]
    pub fallback_last_run_at: Option<i64>,
    #[serde(default)]
    pub fallback_last_result: Option<String>,
    #[serde(default)]
    pub fallback_runs: u64,
}

/// Whether the keepalive should run now: the live token is within twice the margin of its expiry, and the last run is at
/// least `cooldown_ms` ago.
pub fn keepalive_due(
    expires_at: i64,
    now: i64,
    margin_ms: i64,
    last_run_at: Option<i64>,
    cooldown_ms: i64,
) -> bool {
    expires_at - now <= 2 * margin_ms && last_run_at.is_none_or(|t| now - t >= cooldown_ms)
}

/// With refresh on sync, whether the plain keepalive stands in for the forced refresh: none runs now, and the last one
/// failed for a reason other than someone else changing the credentials meanwhile (a refused Keychain write, no refresh
/// token, Claude Code not refreshing). Then the 0.3 keepalive runs `claude -p` near expiry as well, so the token never
/// lacks a way to renew.
pub fn keepalive_fallback(last: Option<&crate::state::RefreshRecord>, running: bool) -> bool {
    !running && last.is_some_and(|r| !r.ok && !r.changed_elsewhere)
}

/// Refresh on sync (`refresh.rs`): the settings and the last forced refresh.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RefreshStatus {
    /// `AGENTFERRY_REFRESH_ON_SYNC`: refresh when a follower connects, and when a follower asks.
    pub on_sync: bool,
    /// A forced refresh is running now.
    pub running: bool,
    /// `AGENTFERRY_REFRESH_MIN_LEFT`, `AGENTFERRY_REFRESH_COOLDOWN`.
    pub min_left_secs: u64,
    pub cooldown_secs: u64,
    /// The last attempt (on a follower: the last one it asked its source for).
    #[serde(default)]
    pub last: Option<RefreshRecord>,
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
    /// On a source: every follower may have its sign-in pages opened here (`AGENTFERRY_REMOTE_AUTH=1`).
    #[serde(default)]
    pub remote_auth: bool,
    /// This machine's own sign-in through its source (`agentferry login`), current or last.
    #[serde(default)]
    pub login: Option<LoginStatus>,
    /// A follower's sign-in this machine serves as its source, current or last.
    #[serde(default)]
    pub remote_login: Option<LoginStatus>,
    /// The keepalive, on a source for claude.
    #[serde(default)]
    pub keepalive: Option<KeepaliveStatus>,
    /// Refresh on sync, on a source for claude (or a follower that asked for one).
    #[serde(default)]
    pub refresh: Option<RefreshStatus>,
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
    keepalive: Mutex<KeepaliveStatus>,
    /// What the source said it supports, while connected to it.
    host_features: Mutex<Vec<String>>,
    /// This machine's sign-in through its source (`agentferry login`).
    login: Mutex<Option<FollowerLogin>>,
    /// A follower's sign-in served here.
    hosted: Mutex<Option<HostedLogin>>,
    /// Bumped whenever something `status` shows changes (for `status --wait`).
    revision: watch::Sender<u64>,
    /// Forced refreshes: whether one runs, and when the current token was first seen replacing another.
    refresh_rt: Mutex<RefreshRuntime>,
    /// Bumped when a forced refresh starts and ends: a source poll that saw it change discards what it read (the store
    /// may have been marked expired meanwhile).
    refresh_epoch: AtomicU64,
    /// On a follower: `agentferry refresh` requests waiting for the source's answer.
    refresh_waiters: Mutex<HashMap<String, oneshot::Sender<RefreshReport>>>,
}

#[derive(Default)]
struct RefreshRuntime {
    /// The harness a forced refresh is running for.
    running: Option<String>,
    /// The hash of the access token the source last read.
    last_token: Option<u64>,
    /// When the current token was first seen replacing another one (so roughly when it was issued).
    observed: Option<(u64, i64)>,
}

/// Clears the running flag when a forced refresh ends, however it ends.
struct RunningGuard(Arc<Inner>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        lock(&self.0.refresh_rt).running = None;
        self.0.refresh_epoch.fetch_add(1, Ordering::SeqCst);
        self.0.bump();
    }
}

struct FollowerLogin {
    status: LoginStatus,
    /// The harness's sign-in in its pty; `None` for a page opened from a link (`login --url`), or once it is over.
    pty: Option<Arc<PtyLogin>>,
    cancel: Arc<Notify>,
}

struct HostedLogin {
    status: LoginStatus,
    follower: EndpointId,
    /// Stops the localhost listeners.
    stop: watch::Sender<bool>,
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
            keepalive: Mutex::new(KeepaliveStatus {
                enabled: cfg.keepalive,
                ..Default::default()
            }),
            host_features: Mutex::new(vec![]),
            login: Mutex::new(None),
            hosted: Mutex::new(None),
            revision: watch::Sender::new(0),
            refresh_rt: Mutex::new(RefreshRuntime::default()),
            refresh_epoch: AtomicU64::new(0),
            refresh_waiters: Mutex::new(HashMap::new()),
            cfg,
        });
        info!(node_id = %inner.ep.id(), label = %inner.cfg.label, "agentferry daemon started");
        recover_refresh(&inner).await;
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
        let now = now_ms();
        let margin = inner.margin_ms();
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
                    fresh: p
                        .and_then(|p| p.live.as_ref())
                        .is_some_and(|l| l.expires_at.is_none_or(|e| e - now > margin)),
                    time_left_secs: None,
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
                    fresh: is_fresh(f, now, margin),
                    time_left_secs: None,
                }
            } else {
                continue;
            };
            let time_left_secs = h.expires_at.map(|e| (e - now) / 1000);
            harnesses.push(HarnessStatus {
                time_left_secs,
                ..h
            });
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
                remote_auth: false,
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
                    remote_auth: inner.cfg.remote_auth.enabled || f.remote_auth,
                })
                .collect(),
            keepalive: (inner.cfg.keepalive || sh.state.sources.iter().any(|s| s == "claude"))
                .then(|| lock(&inner.keepalive).clone()),
            refresh: (sh.state.sources.iter().any(|s| s == "claude") || sh.state.refresh.is_some())
                .then(|| RefreshStatus {
                    on_sync: inner.cfg.refresh.on_sync,
                    running: lock(&inner.refresh_rt).running.is_some(),
                    min_left_secs: inner.cfg.refresh.min_left.as_secs(),
                    cooldown_secs: inner.cfg.refresh.cooldown.as_secs(),
                    last: sh.state.refresh.clone(),
                }),
            harnesses,
            update: crate::update::status(),
            remote_auth: inner.cfg.remote_auth.enabled,
            login: lock(&inner.login).as_ref().map(|l| l.status.clone()),
            remote_login: lock(&inner.hosted).as_ref().map(|h| h.status.clone()),
        }
    }

    /// Waits until something `status` shows changes, or `timeout`.
    pub async fn wait_change(&self, timeout: Duration) {
        let mut rx = self.inner.revision.subscribe();
        let _ = tokio::time::timeout(timeout, rx.changed()).await;
    }

    /// On a source: lets a follower (label, id or id prefix) have its sign-in pages opened here, or stops it.
    pub fn set_remote_auth(&self, peer: &str, allow: bool) -> Result<String> {
        let inner = &self.inner;
        let peer = peer.trim();
        let mut sh = lock(&inner.shared);
        let mut names = vec![];
        for f in sh.peers.followers.iter_mut() {
            let id = f.id.to_string();
            if f.label == peer || id == peer || (peer.len() >= 6 && id.starts_with(peer)) {
                f.remote_auth = allow;
                names.push(f.label.clone());
            }
        }
        if names.is_empty() {
            bail!("no paired follower matches {peer:?} (see `agentferry status`)");
        }
        inner.store.save_peers(&sh.peers)?;
        drop(sh);
        inner.bump();
        info!(followers = %names.join(", "), allow, "remote sign-in permission changed");
        Ok(names.join(", "))
    }

    /// On a follower: runs `harness`'s own sign-in here, with the browser side on the source. Returns at once; `status`
    /// shows how it goes.
    pub async fn login(&self, harness: &str, force: bool) -> Result<LoginStatus> {
        let inner = &self.inner;
        inner.adapter(harness)?;
        let argv = remote_auth::login_command(harness, &inner.cfg.claude.bin, &inner.cfg.codex.bin)
            .with_context(|| format!("agentferry knows no sign-in command for {harness}"))?;
        let source = self.login_preflight()?;
        {
            let sh = lock(&inner.shared);
            if !force && sh.state.followed.contains_key(harness) {
                bail!(
                    "this machine follows {harness} from {source}, which would overwrite a sign-in made here: sign in on {source} instead (or pass --force)"
                );
            }
            if sh.state.sources.iter().any(|s| s == harness) {
                bail!("this machine is the source for {harness}: sign in here directly");
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let pty = Arc::new(PtyLogin::spawn(&argv, tx.clone())?);
        let status = self.begin_login(harness, &source, Some(pty));
        info!(harness, %source, "started a sign-in through the source");
        tokio::spawn(follower_login_task(
            inner.clone(),
            status.id.clone(),
            harness.to_string(),
            rx,
            None,
        ));
        Ok(status)
    }

    /// On a follower: opens a sign-in page some program here printed (a link clicked in a terminal) in the source's
    /// browser, forwarding its localhost callback.
    pub async fn login_url(&self, url: &str) -> Result<LoginStatus> {
        let inner = &self.inner;
        let url = url.trim().to_string();
        remote_auth::check_url(&url, &inner.cfg.remote_auth.extra_hosts)?;
        let source = self.login_preflight()?;
        let harness = match remote_auth::site(&url).as_deref() {
            Some("auth.openai.com") => "codex",
            _ => "claude",
        };
        let (tx, rx) = mpsc::unbounded_channel();
        let status = self.begin_login(harness, &source, None);
        let _ = tx.send(PtyEvent::Url(url));
        tokio::spawn(follower_login_task(
            inner.clone(),
            status.id.clone(),
            harness.to_string(),
            rx,
            Some(tx),
        ));
        Ok(status)
    }

    /// Checks a follower can sign in through its source now; returns the source's label. Cancels a link-opened sign-in
    /// still running.
    fn login_preflight(&self) -> Result<String> {
        let inner = &self.inner;
        let source = lock(&inner.shared)
            .peers
            .host
            .as_ref()
            .map(|h| h.label.clone())
            .context("this machine follows no source: pair it first (`agentferry pair` there, `agentferry follow <ticket>` here)")?;
        if lock(&inner.host_tx).is_none() {
            bail!("the source ({source}) is not connected");
        }
        if !lock(&inner.host_features)
            .iter()
            .any(|f| f == FEATURE_REMOTE_AUTH)
        {
            bail!(
                "the source ({source}) runs an agentferry without remote sign-in (0.3.0 or newer has it)"
            );
        }
        let login = lock(&inner.login);
        if let Some(l) = login.as_ref()
            && !l.status.is_over()
        {
            if l.pty.is_some() {
                bail!(
                    "a sign-in is already running ({}); wait for it, or stop it with `agentferry login --cancel`",
                    l.status.harness
                );
            }
            l.cancel.notify_one();
        }
        Ok(source)
    }

    fn begin_login(&self, harness: &str, source: &str, pty: Option<Arc<PtyLogin>>) -> LoginStatus {
        let status = LoginStatus {
            id: format!("{:016x}", rand::random::<u64>()),
            harness: harness.into(),
            peer: source.into(),
            state: "starting".into(),
            site: None,
            redirect_port: None,
            wants_code: false,
            started_at: now_ms(),
            ended_at: None,
            message: Some(if pty.is_some() {
                format!("running {harness}'s sign-in")
            } else {
                "sending the page to the source".into()
            }),
        };
        *lock(&self.inner.login) = Some(FollowerLogin {
            status: status.clone(),
            pty,
            cancel: Arc::new(Notify::new()),
        });
        self.inner.bump();
        status
    }

    /// Stops the sign-in running here (on a follower) or served here (on a source).
    pub fn login_cancel(&self) -> Result<String> {
        let inner = &self.inner;
        if let Some(l) = lock(&inner.login).as_ref()
            && !l.status.is_over()
        {
            l.cancel.notify_one();
            return Ok(format!("{} sign-in", l.status.harness));
        }
        let hosted = lock(&inner.hosted)
            .as_ref()
            .filter(|h| !h.status.is_over())
            .map(|h| {
                (
                    h.status.id.clone(),
                    h.status.harness.clone(),
                    h.status.peer.clone(),
                )
            });
        if let Some((id, harness, peer)) = hosted {
            host_login_end(inner, &id, "failed", "cancelled on the source", true);
            return Ok(format!("{harness} sign-in for {peer}"));
        }
        bail!("no sign-in is running")
    }

    /// On a source: relays the code a follower's sign-in page showed to that follower, which types it into the harness.
    pub fn login_code(&self, code: &str) -> Result<LoginStatus> {
        let inner = &self.inner;
        let code = code.trim();
        if code.is_empty() {
            bail!("empty code");
        }
        let (follower, status) = lock(&inner.hosted)
            .as_ref()
            .filter(|h| !h.status.is_over())
            .map(|h| (h.follower, h.status.clone()))
            .context("no follower's sign-in is waiting here (a follower starts one with `agentferry login`)")?;
        let tx = lock(&inner.followers)
            .get(&follower)
            .map(|(_, tx)| tx.clone())
            .with_context(|| format!("{} is not connected", status.peer))?;
        tx.send(Msg::AuthCode {
            login_id: status.id.clone(),
            code: Secret(code.to_string()),
        })
        .map_err(|_| anyhow::anyhow!("{} is not connected", status.peer))?;
        info!(follower = %status.peer, harness = %status.harness, "relayed a sign-in code to the follower");
        update_hosted(inner, &status.id, |s| {
            s.message = Some(format!(
                "code sent to {}; finishing the sign-in there",
                s.peer
            ))
        });
        Ok(lock(&inner.hosted)
            .as_ref()
            .map(|h| h.status.clone())
            .unwrap_or(status))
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

    /// Makes `harness`'s token refresh now: here if this machine is its source, else on the source this machine follows
    /// (which honours it only with `AGENTFERRY_REFRESH_ON_SYNC` on). Unless `force`, only when it is due and not within
    /// the cooldown. On a follower, waits for the fresh credential to be written here too (a few seconds at most).
    pub async fn refresh(&self, harness: &str, force: bool) -> Result<RefreshReport> {
        let inner = &self.inner;
        inner.adapter(harness)?;
        let (is_source, host) = {
            let sh = lock(&inner.shared);
            (
                sh.state.sources.iter().any(|s| s == harness),
                sh.peers.host.as_ref().map(|h| h.label.clone()),
            )
        };
        if is_source {
            return Ok(run_refresh(inner, harness, force, "requested here".into()).await);
        }
        let Some(source) = host else {
            bail!(
                "this machine is neither the source for {harness} nor follows one (`agentferry pair` / `agentferry follow`)"
            );
        };
        if lock(&inner.host_tx).is_none() {
            bail!("the source ({source}) is not connected");
        }
        if !lock(&inner.host_features)
            .iter()
            .any(|f| f == FEATURE_REFRESH)
        {
            bail!(
                "the source ({source}) runs an agentferry without refresh on sync (0.4.0 or newer has it)"
            );
        }
        let id = format!("{:016x}", rand::random::<u64>());
        let (tx, rx) = oneshot::channel();
        lock(&inner.refresh_waiters).insert(id.clone(), tx);
        let started = now_ms();
        let sent = send_to_host(
            inner,
            Msg::RefreshRequest {
                request_id: id.clone(),
                harness: harness.into(),
                force,
            },
        );
        if !sent {
            lock(&inner.refresh_waiters).remove(&id);
            bail!("the source ({source}) is not connected");
        }
        info!(harness, %source, force, "asked the source to refresh");
        let wait = inner.cfg.refresh.timeout + Duration::from_secs(30);
        let report = match tokio::time::timeout(wait, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => bail!("lost the connection to the source ({source}) before it answered"),
            Err(_) => {
                lock(&inner.refresh_waiters).remove(&id);
                bail!(
                    "the source ({source}) did not answer within {}",
                    human_secs(wait.as_secs())
                );
            }
        };
        if report.ran {
            record_refresh(inner, started, &format!("asked {source}"), &report);
        }
        if report.ok
            && report.ran
            && let Some(exp) = report.expires_at
        {
            // The fresh Selection follows the answer; wait (briefly) until it is written here.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                let notified = inner.applied.notified();
                let have = lock(&inner.shared)
                    .state
                    .followed
                    .get(harness)
                    .and_then(|f| f.selection.live.as_ref())
                    .and_then(|l| l.expires_at)
                    .is_some_and(|e| e >= exp);
                if have || tokio::time::Instant::now() >= deadline {
                    break;
                }
                let _ = tokio::time::timeout(Duration::from_millis(250), notified).await;
            }
        }
        Ok(report)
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

    /// Something `status` shows changed.
    fn bump(&self) {
        self.revision.send_modify(|v| *v += 1);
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
        let Some((account, live)) = read_source(inner, &h).await else {
            continue;
        };
        if h == "claude" {
            observe_token(inner, &live);
            if inner.cfg.keepalive {
                if inner.cfg.refresh.on_sync && has_store(inner, &h) {
                    // Proactive: a forced refresh once the token is due (half its life, or less than the minimum left).
                    let started = auto_refresh(inner, &h, "keepalive");
                    // And if forced refreshes fail, the plain near-expiry keepalive too.
                    let last = lock(&inner.shared).state.refresh.clone();
                    let running = lock(&inner.refresh_rt).running.is_some();
                    let fallback = !started && keepalive_fallback(last.as_ref(), running);
                    let changed = {
                        let mut k = lock(&inner.keepalive);
                        let was = k.fallback_active;
                        // While a forced refresh runs, keep showing what the last one left.
                        if !started && !running {
                            k.fallback_active = fallback;
                        }
                        k.fallback_active != was
                    };
                    if changed {
                        inner.bump();
                    }
                    if fallback {
                        maybekeep_openalive(inner, &h, &live, true);
                    }
                } else {
                    maybekeep_openalive(inner, &h, &live, false);
                }
            }
        }
        if let Err(e) = publish(inner, &h, account, live) {
            inner.note_error(&format!("source {h}"), &e);
        }
    }
}

/// Reads a source harness's account and live credential. `None` (and nothing to publish) while a forced refresh of it
/// runs, or if one started while reading: the store may hold the token marked expired.
async fn read_source(inner: &Arc<Inner>, h: &str) -> Option<(Account, Live)> {
    let epoch = inner.refresh_epoch.load(Ordering::SeqCst);
    if lock(&inner.refresh_rt).running.as_deref() == Some(h) {
        return None;
    }
    let adapter = inner.adapter(h).ok()?;
    let read = tokio::task::spawn_blocking(move || -> Result<Option<(Account, Live)>> {
        let Some(s) = adapter.read()? else {
            return Ok(None);
        };
        Ok(Some((adapter.account(&s)?, adapter.live(&s)?)))
    })
    .await;
    if inner.refresh_epoch.load(Ordering::SeqCst) != epoch {
        return None;
    }
    let key = format!("source {h}");
    match read {
        Ok(Ok(Some(v))) => {
            inner.clear_error(&key);
            Some(v)
        }
        Ok(Ok(None)) => {
            inner.note_error(
                &key,
                &anyhow::anyhow!("{h} is not signed in on this machine"),
            );
            None
        }
        Ok(Err(e)) => {
            inner.note_error(&key, &e);
            None
        }
        Err(e) => {
            inner.note_error(&key, &e.into());
            None
        }
    }
}

fn token_hash(live: &Live) -> Option<u64> {
    live.credential
        .get(refresh::TOKEN_KEY)
        .and_then(serde_json::Value::as_str)
        .map(refresh::fnv)
}

/// Notes when the source's access token is replaced, as an estimate of when the new one was issued.
fn observe_token(inner: &Inner, live: &Live) {
    let Some(hash) = token_hash(live) else { return };
    let mut rt = lock(&inner.refresh_rt);
    if rt.last_token.is_some_and(|h| h != hash) {
        rt.observed = Some((hash, now_ms()));
    }
    rt.last_token = Some(hash);
}

fn has_store(inner: &Inner, harness: &str) -> bool {
    inner
        .adapters
        .get(harness)
        .is_some_and(|a| a.credential_store().is_some())
}

/// Whether a forced refresh of `harness` should run now, and the published token's expiry.
fn refresh_decision(inner: &Inner, harness: &str, force: bool) -> (Decision, Option<i64>) {
    let now = now_ms();
    let (live, last) = {
        let sh = lock(&inner.shared);
        (
            sh.state.published.get(harness).and_then(|p| p.live.clone()),
            sh.state.refresh.clone(),
        )
    };
    let expires_at = live.as_ref().and_then(|l| l.expires_at);
    let hash = live.as_ref().and_then(token_hash);
    let rt = lock(&inner.refresh_rt);
    // When the current token was issued, if known: our own refresh produced it, or it was seen replacing another.
    let issued_at = last
        .as_ref()
        .filter(|r| r.ok && r.expires_at.is_some() && r.expires_at == expires_at)
        .map(|r| r.at)
        .or_else(|| {
            rt.observed
                .filter(|(h, _)| Some(*h) == hash)
                .map(|(_, t)| t)
        });
    let d = refresh::decide(
        force,
        rt.running.is_some(),
        now,
        expires_at,
        issued_at,
        inner.cfg.refresh.min_left.as_millis() as i64,
        last.as_ref().map(|r| r.at),
        inner.cfg.refresh.cooldown.as_millis() as i64,
    );
    (d, expires_at)
}

/// Starts a forced refresh in the background if one is due (a follower connected, the keepalive); otherwise nothing.
/// Returns whether it started one.
fn auto_refresh(inner: &Arc<Inner>, harness: &str, trigger: &str) -> bool {
    if !has_store(inner, harness)
        || !lock(&inner.shared)
            .state
            .sources
            .iter()
            .any(|s| s == harness)
    {
        return false;
    }
    if refresh_decision(inner, harness, false).0 != Decision::Run {
        return false;
    }
    let inner = inner.clone();
    let harness = harness.to_string();
    let trigger = trigger.to_string();
    tokio::spawn(async move {
        run_refresh(&inner, &harness, false, trigger).await;
    });
    true
}

/// A forced refresh on this machine (the source), with its guard rails; see `refresh.rs`. Records attempts in the state
/// and publishes a fresh token at once.
async fn run_refresh(
    inner: &Arc<Inner>,
    harness: &str,
    force: bool,
    trigger: String,
) -> RefreshReport {
    let mut r = refresh_here(inner, harness, force, &trigger).await;
    r.source.get_or_insert_with(|| inner.cfg.label.clone());
    r
}

async fn refresh_here(
    inner: &Arc<Inner>,
    harness: &str,
    force: bool,
    trigger: &str,
) -> RefreshReport {
    let Some(store) = inner
        .adapters
        .get(harness)
        .and_then(|a| a.credential_store())
    else {
        return RefreshReport::not_run(
            false,
            format!("agentferry cannot refresh {harness}: only claude has refresh on sync"),
            None,
        );
    };
    if !lock(&inner.shared)
        .state
        .sources
        .iter()
        .any(|s| s == harness)
    {
        return RefreshReport::not_run(
            false,
            format!("this machine is not the source for {harness}"),
            None,
        );
    }
    // Decide and take the lock in one step, so two triggers cannot both run.
    let (decision, expires_at) = {
        let (d, e) = refresh_decision(inner, harness, force);
        let mut rt = lock(&inner.refresh_rt);
        let d = if d == Decision::Run && rt.running.is_some() {
            Decision::Busy
        } else {
            d
        };
        if d == Decision::Run {
            rt.running = Some(harness.to_string());
        }
        (d, e)
    };
    let now = now_ms();
    let cfg = &inner.cfg.refresh;
    match decision {
        Decision::Run => {}
        Decision::Busy => {
            return RefreshReport::not_run(
                false,
                "a refresh is already running; try again when it ends",
                expires_at,
            );
        }
        Decision::NotDue { left_ms } => {
            return RefreshReport::not_run(
                true,
                format!(
                    "not needed: the token has {} left (a refresh is due with less than {} left or half its life used); --force refreshes now",
                    crate::util::human_left(now + left_ms, now),
                    human_secs(cfg.min_left.as_secs())
                ),
                expires_at,
            );
        }
        Decision::Cooldown { wait_ms } => {
            return RefreshReport::not_run(
                false,
                format!(
                    "the last refresh was less than {} ago; the next can run in {} (or pass --force)",
                    human_secs(cfg.cooldown.as_secs()),
                    crate::util::human_left(now + wait_ms, now)
                ),
                expires_at,
            );
        }
        Decision::NoExpiry => {
            return RefreshReport::not_run(
                true,
                "the token has no known expiry: nothing to refresh",
                expires_at,
            );
        }
    }
    let guard = RunningGuard(inner.clone());
    inner.refresh_epoch.fetch_add(1, Ordering::SeqCst);
    inner.bump();
    if trigger == "keepalive" {
        let mut k = lock(&inner.keepalive);
        k.last_run_at = Some(now);
        k.last_result = Some("running".into());
        k.runs += 1;
    }
    info!(harness, %trigger, store = %store.describe(), "forcing a refresh: marking the stored token expired and running Claude Code");
    let report = forced_refresh(inner, harness, store, now).await;
    drop(guard);
    record_refresh(inner, now, trigger, &report);
    if trigger == "keepalive" {
        lock(&inner.keepalive).last_result = Some(if report.ok {
            "ok".into()
        } else {
            report.message.clone()
        });
    }
    let left = report
        .expires_at
        .map(|e| crate::util::human_left(e, now_ms()))
        .unwrap_or_else(|| "?".into());
    if report.ok {
        info!(harness, %trigger, expires_in = %left, "forced refresh done: {}", report.message);
        // Publish now rather than at the next poll.
        if let Some((account, live)) = read_source(inner, harness).await {
            observe_token(inner, &live);
            if let Err(e) = publish(inner, harness, account, live) {
                inner.note_error(&format!("source {harness}"), &e);
            }
        }
    } else {
        warn!(harness, %trigger, expires_in = %left, "forced refresh failed: {}", report.message);
    }
    report
}

/// Prepare, record, mark, run Claude Code, check (and restore). The running flag is held by the caller.
async fn forced_refresh(
    inner: &Arc<Inner>,
    harness: &str,
    store: Arc<dyn crate::credstore::CredentialStore>,
    now: i64,
) -> RefreshReport {
    let failed = |message: String| RefreshReport {
        ok: false,
        ran: true,
        message,
        expires_at: None,
        previous_expires_at: None,
        source: None,
        changed_elsewhere: false,
    };
    let (s, h) = (store.clone(), harness.to_string());
    let prepared = match tokio::task::spawn_blocking(move || refresh::prepare(&*s, &h, now)).await {
        Ok(Ok(p)) => Arc::new(p),
        Ok(Err(e)) => return failed(format!("{e:#}; nothing was changed")),
        Err(e) => return failed(format!("{e}")),
    };
    {
        let mut sh = lock(&inner.shared);
        sh.state.refresh_pending = Some(prepared.pending.clone());
        if let Err(e) = inner.store.save_state(&sh.state) {
            return failed(format!(
                "saving the state before marking: {e:#}; nothing was changed"
            ));
        }
    }
    let (s, p) = (store.clone(), prepared.clone());
    let marked = tokio::task::spawn_blocking(move || refresh::mark(&*s, &p)).await;
    let report = match marked {
        Ok(Ok(())) => {
            let run = run_claude(&inner.cfg.claude.bin, inner.cfg.refresh.timeout).await;
            let (s, p) = (store.clone(), prepared.clone());
            tokio::task::spawn_blocking(move || refresh::finish(&*s, &p, &run, now_ms()))
                .await
                .unwrap_or_else(|e| failed(format!("{e}")))
        }
        Ok(Err(e)) => {
            // The write may have half happened (a Keychain write that did not read back): put the expiry back if so.
            let (s, p) = (store.clone(), prepared.pending.clone());
            let _ = tokio::task::spawn_blocking(move || refresh::recover(&*s, &p)).await;
            RefreshReport {
                changed_elsewhere: e.downcast_ref::<refresh::ChangedElsewhere>().is_some(),
                ..failed(format!("marking the token expired failed: {e:#}"))
            }
        }
        Err(e) => failed(format!("{e}")),
    };
    let mut sh = lock(&inner.shared);
    sh.state.refresh_pending = None;
    if let Err(e) = inner.store.save_state(&sh.state) {
        warn!(error = %e, "saving state");
    }
    report
}

/// Runs the local Claude Code minimally (`claude -p "Reply with OK."`), output discarded; says how it ended.
async fn run_claude(bin: &str, timeout: Duration) -> String {
    let run = tokio::process::Command::new(bin)
        .args(["-p", "Reply with OK."])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(s)) => match s.code() {
            Some(c) => format!("`claude -p` exit {c}"),
            None => "`claude -p` was killed".into(),
        },
        Ok(Err(e)) => format!("could not run {bin}: {e}"),
        Err(_) => format!(
            "`claude -p` timed out after {}",
            human_secs(timeout.as_secs())
        ),
    }
}

fn record_refresh(inner: &Inner, at: i64, trigger: &str, r: &RefreshReport) {
    let mut sh = lock(&inner.shared);
    let attempts = sh.state.refresh.as_ref().map_or(0, |r| r.attempts) + 1;
    sh.state.refresh = Some(RefreshRecord {
        at,
        trigger: trigger.into(),
        ok: r.ok,
        message: r.message.clone(),
        expires_at: r.expires_at,
        previous_expires_at: r.previous_expires_at,
        attempts,
        changed_elsewhere: r.changed_elsewhere,
    });
    if let Err(e) = inner.store.save_state(&sh.state) {
        warn!(error = %e, "saving state");
    }
    drop(sh);
    inner.bump();
}

/// At start: a forced refresh the daemon did not finish (it stopped while Claude Code ran) is undone if the store still
/// holds the token it marked.
async fn recover_refresh(inner: &Arc<Inner>) {
    let Some(p) = lock(&inner.shared).state.refresh_pending.clone() else {
        return;
    };
    if let Some(store) = inner
        .adapters
        .get(&p.harness)
        .and_then(|a| a.credential_store())
    {
        let p2 = p.clone();
        match tokio::task::spawn_blocking(move || refresh::recover(&*store, &p2)).await {
            Ok(Ok(true)) => {
                warn!(harness = %p.harness, "an unfinished forced refresh was undone: the original expiry is back")
            }
            Ok(Ok(false)) => {
                info!(harness = %p.harness, "an unfinished forced refresh left nothing to undo")
            }
            Ok(Err(e)) => {
                warn!(harness = %p.harness, error = %format!("{e:#}"), "undoing an unfinished forced refresh failed")
            }
            Err(e) => warn!(error = %e, "undoing an unfinished forced refresh failed"),
        }
    }
    let mut sh = lock(&inner.shared);
    sh.state.refresh_pending = None;
    if let Err(e) = inner.store.save_state(&sh.state) {
        warn!(error = %e, "saving state");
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
    inner.bump();
    Ok(())
}

/// With `AGENTFERRY_HOST_KEEPALIVE=1`, a minimal `claude -p` run shortly before the token expires, so Claude Code itself
/// refreshes it (Claude Code stays the only refresher). At most once every ten minutes. `fallback`: standing in for a
/// failing forced refresh (`keepalive_fallback`), recorded in the keepalive's `fallback_*` fields.
fn maybekeep_openalive(inner: &Arc<Inner>, harness: &str, live: &Live, fallback: bool) {
    if !inner.cfg.keepalive || harness != "claude" {
        return;
    }
    let Some(exp) = live.expires_at else { return };
    let now = now_ms();
    {
        let mut k = lock(&inner.keepalive);
        let k = &mut *k;
        let (last_run_at, last_result, runs) = if fallback {
            (
                &mut k.fallback_last_run_at,
                &mut k.fallback_last_result,
                &mut k.fallback_runs,
            )
        } else {
            (&mut k.last_run_at, &mut k.last_result, &mut k.runs)
        };
        if !keepalive_due(
            exp,
            now,
            inner.margin_ms(),
            *last_run_at,
            inner.cfg.keepalive_cooldown.as_millis() as i64,
        ) {
            return;
        }
        *last_run_at = Some(now);
        *last_result = Some("running".into());
        *runs += 1;
    }
    inner.bump();
    let bin = inner.cfg.claude.bin.clone();
    if fallback {
        warn!(
            "the last forced refresh failed and the live token is near expiry: running `claude -p` so Claude Code refreshes it"
        );
    } else {
        info!("live token near expiry: running `claude -p` so Claude Code refreshes it");
    }
    let inner = inner.clone();
    tokio::spawn(async move {
        let run = tokio::process::Command::new(&bin)
            .args(["-p", "Reply with OK."])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .status();
        let result = match tokio::time::timeout(Duration::from_secs(120), run).await {
            Ok(Ok(s)) if s.success() => {
                debug!("keepalive run finished");
                "ok".to_string()
            }
            Ok(Ok(s)) => {
                warn!(status = ?s.code(), "keepalive run failed");
                format!("exit {}", s.code().map_or("?".into(), |c| c.to_string()))
            }
            Ok(Err(e)) => {
                warn!(error = %e, "keepalive: could not run {bin}");
                format!("could not run {bin}: {e}")
            }
            Err(_) => {
                warn!("keepalive run timed out");
                "timed out".into()
            }
        };
        let mut k = lock(&inner.keepalive);
        if fallback {
            k.fallback_last_result = Some(result);
        } else {
            k.last_result = Some(result);
        }
        drop(k);
        inner.bump();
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
            remote_auth: false,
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
    let (mut send, recv, label, mut sent_gen, mut sent_acc, features) = match opened {
        Ok(Ok((
            send,
            recv,
            Some(Msg::Hello {
                proto,
                label,
                last_generation,
                accounts_version,
                features,
            }),
        ))) if proto == PROTO => (
            send,
            recv,
            label,
            last_generation,
            accounts_version,
            features,
        ),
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
    inner.bump();
    if inner.cfg.refresh.on_sync {
        // Refresh on sync: if the token is due, the follower gets a fresh one shortly after the current one.
        auto_refresh(inner, "claude", &format!("follower {label} connected"));
    }
    let mut frames = spawn_reader(recv);
    let mut published = inner.published.subscribe();
    let mut ping = tokio::time::interval(inner.cfg.ping);
    ping.tick().await;
    let mut last_seen = Instant::now();
    let result: Result<()> = async {
        if !features.is_empty() {
            write_msg(
                &mut send,
                &Msg::Features {
                    features: vec![FEATURE_REMOTE_AUTH.into(), FEATURE_REFRESH.into()],
                },
            )
            .await?;
        }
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
                        Msg::AuthRequest { login_id, harness, url, code_prompt } => {
                            let peer = FollowerConn { conn: &conn, id: remote, label: &label };
                            let reply = host_auth_request(inner, peer, login_id, harness, url, code_prompt).await;
                            write_msg(&mut send, &reply).await?;
                        }
                        Msg::AuthDone { login_id, ok, message } => {
                            host_login_finish(inner, &login_id, if ok { "done" } else { "failed" }, &message);
                        }
                        Msg::RefreshRequest { request_id, harness, force } => {
                            host_refresh_request(inner, remote, &label, request_id, harness, force);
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
    let hosted = lock(&inner.hosted)
        .as_ref()
        .filter(|h| h.follower == remote && !h.status.is_over())
        .map(|h| h.status.id.clone());
    if let Some(id) = hosted {
        host_login_finish(inner, &id, "failed", "the follower disconnected");
    }
    inner.bump();
    match result {
        Ok(()) => info!(peer = %remote.fmt_short(), %label, "follower disconnected"),
        Err(e) => {
            info!(peer = %remote.fmt_short(), %label, error = %format!("{e:#}"), "follower disconnected")
        }
    }
    conn.close(0u32.into(), b"bye");
}

/// A follower asks for a refresh: run it in the background (it takes as long as Claude Code does) and answer on the
/// follower's session.
fn host_refresh_request(
    inner: &Arc<Inner>,
    remote: EndpointId,
    label: &str,
    request_id: String,
    harness: String,
    force: bool,
) {
    let inner = inner.clone();
    let label = label.to_string();
    tokio::spawn(async move {
        let report = if inner.cfg.refresh.on_sync {
            run_refresh(&inner, &harness, force, format!("requested by {label}")).await
        } else {
            info!(follower = %label, "refused a refresh request: refresh on sync is off");
            RefreshReport {
                source: Some(inner.cfg.label.clone()),
                ..RefreshReport::not_run(
                    false,
                    format!(
                        "refresh on sync is off on {} (AGENTFERRY_REFRESH_ON_SYNC=0 there)",
                        inner.cfg.label
                    ),
                    None,
                )
            }
        };
        if let Some((_, tx)) = lock(&inner.followers).get(&remote) {
            let _ = tx.send(Msg::RefreshResult { request_id, report });
        }
    });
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
        lock(&inner.host_features).clear();
        lock(&inner.refresh_waiters).clear();
        let active = lock(&inner.login)
            .as_ref()
            .filter(|l| !l.status.is_over())
            .map(|l| l.status.id.clone());
        if let Some(id) = active {
            finish_login(&inner, &id, "failed", "lost the connection to the source");
        }
        inner.bump();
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
            features: vec![FEATURE_REMOTE_AUTH.into(), FEATURE_REFRESH.into()],
        },
    )
    .await?;
    let (tx, mut ctrl) = mpsc::unbounded_channel();
    *lock(&inner.host_tx) = Some(tx);
    inner.bump();
    let forwards = tokio::spawn(accept_forwards(inner.clone(), conn.clone()));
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
                        Msg::Features { features } => {
                            *lock(&inner.host_features) = features;
                            inner.bump();
                        }
                        Msg::AuthOpened { login_id, forwarding } => on_auth_opened(inner, &login_id, forwarding, &host.label),
                        Msg::AuthRefused { login_id, reason } => {
                            // Before the page opened, a refusal; after, the source ended it (timeout, cancel).
                            let opened = lock(&inner.login)
                                .as_ref()
                                .is_some_and(|l| l.status.id == login_id && l.status.state == "opened");
                            let state = if opened { "failed" } else { "refused" };
                            if finish_login(inner, &login_id, state, &reason) {
                                send_to_host(inner, Msg::AuthDone { login_id, ok: false, message: reason });
                            }
                        }
                        Msg::AuthCode { login_id, code } => on_auth_code(inner, &login_id, code),
                        Msg::RefreshResult { request_id, report } => {
                            if let Some(tx) = lock(&inner.refresh_waiters).remove(&request_id) {
                                let _ = tx.send(report);
                            }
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
    forwards.abort();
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
    if !unchanged {
        inner.bump();
    }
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
    inner.bump();
    Ok(())
}

// ---- Remote sign-in -----------------------------------------------------------------------------------------------------

fn send_to_host(inner: &Inner, m: Msg) -> bool {
    lock(&inner.host_tx)
        .as_ref()
        .is_some_and(|tx| tx.send(m).is_ok())
}

/// Changes this machine's sign-in `id`, if it is still the current one and not over.
fn update_login(inner: &Inner, id: &str, f: impl FnOnce(&mut LoginStatus)) {
    let changed = match lock(&inner.login).as_mut() {
        Some(l) if l.status.id == id && !l.status.is_over() => {
            f(&mut l.status);
            true
        }
        _ => false,
    };
    if changed {
        inner.bump();
    }
}

/// Ends this machine's sign-in `id` (stopping its pty). Returns whether it was still running.
fn finish_login(inner: &Inner, id: &str, state: &str, message: &str) -> bool {
    let pty = {
        let mut l = lock(&inner.login);
        let Some(l) = l
            .as_mut()
            .filter(|l| l.status.id == id && !l.status.is_over())
        else {
            return false;
        };
        l.status.state = state.into();
        l.status.ended_at = Some(now_ms());
        l.status.message = Some(message.into());
        l.pty.take()
    };
    if let Some(p) = pty {
        p.kill();
    }
    match state {
        "done" => info!(%message, "sign-in finished"),
        _ => warn!(state, %message, "sign-in ended"),
    }
    inner.bump();
    true
}

/// Follows one sign-in on a follower: sends the URL to the source, ends it when the harness exits, after the timeout, or
/// when cancelled. `keep_open` holds the event channel open for a sign-in that has no pty.
async fn follower_login_task(
    inner: Arc<Inner>,
    id: String,
    harness: String,
    mut rx: mpsc::UnboundedReceiver<PtyEvent>,
    keep_open: Option<mpsc::UnboundedSender<PtyEvent>>,
) {
    let timeout = inner.cfg.remote_auth.timeout;
    let deadline = tokio::time::Instant::now() + timeout;
    let cancel = match lock(&inner.login).as_ref() {
        Some(l) if l.status.id == id => l.cancel.clone(),
        _ => return,
    };
    let done = |ok: bool, message: String| {
        let state = if ok { "done" } else { "failed" };
        if finish_login(&inner, &id, state, &message) {
            send_to_host(
                &inner,
                Msg::AuthDone {
                    login_id: id.clone(),
                    ok,
                    message,
                },
            );
        }
    };
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(PtyEvent::Url(url)) => {
                    let port = remote_auth::redirect_port(&url);
                    update_login(&inner, &id, |s| {
                        s.state = "waiting".into();
                        s.site = remote_auth::site(&url);
                        s.redirect_port = port;
                        s.wants_code = port.is_none() && keep_open.is_none();
                        s.message = Some(format!("asking {} to open the sign-in page", s.peer));
                    });
                    let sent = send_to_host(&inner, Msg::AuthRequest {
                        login_id: id.clone(),
                        harness: harness.clone(),
                        url,
                        code_prompt: keep_open.is_none(),
                    });
                    if !sent {
                        done(false, "the source is not connected".into());
                        return;
                    }
                }
                Some(PtyEvent::Exited { ok, code }) => {
                    let message = if ok {
                        format!("{harness} is signed in on this machine")
                    } else {
                        format!("{harness}'s sign-in exited with status {code}")
                    };
                    done(ok, message);
                    return;
                }
                None => return,
            },
            _ = tokio::time::sleep_until(deadline) => {
                done(false, format!("timed out after {}", human_secs(timeout.as_secs())));
                return;
            }
            _ = cancel.notified() => {
                done(false, "cancelled".into());
                return;
            }
        }
    }
}

fn human_secs(s: u64) -> String {
    if s >= 60 && s.is_multiple_of(60) {
        format!("{} minutes", s / 60)
    } else {
        format!("{s}s")
    }
}

fn on_auth_opened(inner: &Inner, id: &str, forwarding: bool, source: &str) {
    let prompt = lock(&inner.login)
        .as_ref()
        .is_some_and(|l| l.status.id == id && l.pty.is_some());
    update_login(inner, id, |s| {
        s.state = "opened".into();
        s.message = Some(match (forwarding, s.redirect_port) {
            (false, _) if !prompt => format!(
                "approve it in the browser on {source}; paste a code it shows where the link was printed"
            ),
            (true, Some(p)) => format!(
                "approve it in the browser on {source}; its callback to localhost:{p} comes back here"
            ),
            _ => format!(
                "approve it in the browser on {source}, then run `agentferry login-code <code>` there with the code the page shows"
            ),
        });
    });
    info!(%source, "the source opened the sign-in page");
}

fn on_auth_code(inner: &Inner, id: &str, code: Secret) {
    let pty = lock(&inner.login)
        .as_ref()
        .filter(|l| l.status.id == id && !l.status.is_over())
        .and_then(|l| l.pty.clone());
    match pty {
        Some(p) => match p.type_line(&code.0) {
            Ok(()) => {
                info!("typed the sign-in code from the source into the harness");
                update_login(inner, id, |s| {
                    s.message = Some("code received; finishing the sign-in".into())
                });
            }
            Err(e) => warn!(error = %e, "could not type the sign-in code"),
        },
        None => warn!("got a sign-in code, but no sign-in here is waiting for one"),
    }
}

/// On a follower: the source opens a stream per TCP connection to the forwarded callback port.
async fn accept_forwards(inner: Arc<Inner>, conn: Connection) {
    while let Ok((send, recv)) = conn.accept_bi().await {
        let inner = inner.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_forward(&inner, send, recv).await {
                debug!(error = %format!("{e:#}"), "forwarded connection ended");
            }
        });
    }
}

async fn serve_forward(
    inner: &Inner,
    mut send: iroh::endpoint::SendStream,
    mut recv: iroh::endpoint::RecvStream,
) -> Result<()> {
    let first = tokio::time::timeout(Duration::from_secs(10), read_msg(&mut recv))
        .await
        .context("no header")??;
    let Some(Msg::Forward { login_id }) = first else {
        bail!("not a forward");
    };
    // Only the port this machine's own sign-in parsed from its own URL: the source cannot pick one.
    let port = lock(&inner.login)
        .as_ref()
        .filter(|l| l.status.id == login_id && !l.status.is_over())
        .and_then(|l| l.status.redirect_port)
        .context("no sign-in here is waiting for a callback")?;
    let tcp = match TcpStream::connect(("127.0.0.1", port)).await {
        Ok(t) => t,
        Err(_) => TcpStream::connect(("::1", port))
            .await
            .with_context(|| format!("connecting to localhost:{port}"))?,
    };
    debug!(port, "forwarding a sign-in callback");
    let (mut r, mut w) = tcp.into_split();
    let up = async {
        let _ = tokio::io::copy(&mut r, &mut send).await;
        let _ = send.finish();
    };
    let down = async {
        let _ = tokio::io::copy(&mut recv, &mut w).await;
        let _ = w.shutdown().await;
    };
    tokio::join!(up, down);
    Ok(())
}

/// On a source: a follower asks to open its sign-in page here.
/// A connected follower, as the source's session with it knows it.
struct FollowerConn<'a> {
    conn: &'a Connection,
    id: EndpointId,
    label: &'a str,
}

async fn host_auth_request(
    inner: &Arc<Inner>,
    peer: FollowerConn<'_>,
    login_id: String,
    harness: String,
    url: String,
    code_prompt: bool,
) -> Msg {
    let FollowerConn {
        conn,
        id: remote,
        label,
    } = peer;
    let refuse = |reason: String| {
        warn!(follower = %label, %harness, %reason, "refused a follower's sign-in");
        Msg::AuthRefused {
            login_id: login_id.clone(),
            reason,
        }
    };
    let ra = &inner.cfg.remote_auth;
    let allowed = ra.enabled
        || lock(&inner.shared)
            .peers
            .followers
            .iter()
            .any(|f| f.id == remote && f.remote_auth);
    if !allowed {
        return refuse(format!(
            "remote sign-in is off on {}: set AGENTFERRY_REMOTE_AUTH=1 for its daemon, or run `agentferry remote-auth allow {label}` there",
            inner.cfg.label
        ));
    }
    if let Err(e) = remote_auth::check_url(&url, &ra.extra_hosts) {
        return refuse(format!("{e:#}"));
    }
    if let Some(h) = lock(&inner.hosted).as_ref()
        && !h.status.is_over()
        && h.status.id != login_id
    {
        return refuse(format!(
            "another sign-in is in progress on {} ({} for {}); try again when it ends",
            inner.cfg.label, h.status.harness, h.status.peer
        ));
    }
    let port = remote_auth::redirect_port(&url);
    let mut listeners = vec![];
    if let Some(p) = port {
        for (i, ip) in ra.listen.iter().enumerate() {
            match TcpListener::bind((*ip, p)).await {
                Ok(l) => listeners.push(l),
                Err(e) if i == 0 => {
                    return refuse(format!(
                        "cannot listen on localhost:{p} on {} ({e}); close what uses it and try again",
                        inner.cfg.label
                    ));
                }
                Err(_) => {}
            }
        }
    }
    if let Err(e) = remote_auth::open_in_browser(&ra.open_bin, &url).await {
        return refuse(format!(
            "could not open the browser on {}: {e:#}",
            inner.cfg.label
        ));
    }
    let site = remote_auth::site(&url);
    let (stop, stop_rx) = watch::channel(false);
    let status = LoginStatus {
        id: login_id.clone(),
        harness: harness.clone(),
        peer: label.into(),
        state: "opened".into(),
        site: site.clone(),
        redirect_port: port,
        wants_code: port.is_none() && code_prompt,
        started_at: now_ms(),
        ended_at: None,
        message: Some(match port {
            Some(p) => format!(
                "approve it in the browser; localhost:{p} is forwarded to {label} until the sign-in ends"
            ),
            None if code_prompt => "approve it in the browser, then run `agentferry login-code <code>` with the code the page shows".into(),
            None => format!("approve it in the browser; paste a code it shows where {label} printed the link"),
        }),
    };
    if let Some(old) = lock(&inner.hosted).replace(HostedLogin {
        status,
        follower: remote,
        stop,
    }) {
        old.stop.send_replace(true);
    }
    for l in listeners {
        tokio::spawn(forward_listener(
            conn.clone(),
            login_id.clone(),
            l,
            stop_rx.clone(),
        ));
    }
    let timeout = ra.timeout;
    let i2 = inner.clone();
    let id2 = login_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(timeout).await;
        host_login_end(
            &i2,
            &id2,
            "failed",
            &format!("timed out after {}", human_secs(timeout.as_secs())),
            true,
        );
    });
    info!(
        follower = %label,
        %harness,
        site = site.as_deref().unwrap_or("?"),
        forwarding = ?port,
        "opened a follower's sign-in page in the browser"
    );
    inner.bump();
    Msg::AuthOpened {
        login_id,
        forwarding: port.is_some(),
    }
}

fn update_hosted(inner: &Inner, id: &str, f: impl FnOnce(&mut LoginStatus)) {
    let changed = match lock(&inner.hosted).as_mut() {
        Some(h) if h.status.id == id && !h.status.is_over() => {
            f(&mut h.status);
            true
        }
        _ => false,
    };
    if changed {
        inner.bump();
    }
}

/// Ends a follower's sign-in served here and closes its localhost listeners. When the source ends it (timeout, cancel),
/// the follower is told, so its harness's sign-in stops too.
fn host_login_finish(inner: &Inner, id: &str, state: &str, message: &str) {
    host_login_end(inner, id, state, message, false)
}

fn host_login_end(inner: &Inner, id: &str, state: &str, message: &str, tell_follower: bool) {
    let follower = {
        let mut guard = lock(&inner.hosted);
        let Some(h) = guard
            .as_mut()
            .filter(|h| h.status.id == id && !h.status.is_over())
        else {
            return;
        };
        h.status.state = state.into();
        h.status.ended_at = Some(now_ms());
        h.status.message = Some(message.into());
        h.stop.send_replace(true);
        info!(follower = %h.status.peer, harness = %h.status.harness, state, %message, "a follower's sign-in ended");
        h.follower
    };
    if tell_follower && let Some((_, tx)) = lock(&inner.followers).get(&follower) {
        let _ = tx.send(Msg::AuthRefused {
            login_id: id.into(),
            reason: message.into(),
        });
    }
    inner.bump();
}

/// Accepts connections to a forwarded callback port until the sign-in ends, and carries each one to the follower.
async fn forward_listener(
    conn: Connection,
    login_id: String,
    listener: TcpListener,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            r = listener.accept() => match r {
                Ok((tcp, _)) => {
                    let conn = conn.clone();
                    let id = login_id.clone();
                    tokio::spawn(async move {
                        if let Err(e) = forward_out(conn, id, tcp).await {
                            debug!(error = %format!("{e:#}"), "forwarding a callback failed");
                        }
                    });
                }
                Err(e) => {
                    debug!(error = %e, "callback listener failed");
                    break;
                }
            },
            _ = stop.wait_for(|s| *s) => break,
        }
    }
}

async fn forward_out(conn: Connection, login_id: String, tcp: TcpStream) -> Result<()> {
    let (mut send, mut recv) = conn.open_bi().await?;
    write_msg(&mut send, &Msg::Forward { login_id }).await?;
    let (mut r, mut w) = tcp.into_split();
    let up = async {
        let _ = tokio::io::copy(&mut r, &mut send).await;
        let _ = send.finish();
    };
    let down = async {
        let _ = tokio::io::copy(&mut recv, &mut w).await;
        let _ = w.shutdown().await;
    };
    tokio::join!(up, down);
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
    fn keepalive_runs_near_expiry_at_most_every_ten_minutes() {
        let margin = 300_000;
        let ten_min = 600_000;
        let exp = 10_000_000;
        // More than twice the margin left: not yet.
        assert!(!keepalive_due(
            exp,
            exp - 2 * margin - 1,
            margin,
            None,
            ten_min
        ));
        // Within twice the margin: yes, the first time.
        assert!(keepalive_due(exp, exp - 2 * margin, margin, None, ten_min));
        let ran = exp - 2 * margin;
        // Not again for ten minutes, however close to expiry (or past it).
        assert!(!keepalive_due(exp, ran + 1, margin, Some(ran), ten_min));
        assert!(!keepalive_due(
            exp,
            ran + ten_min - 1,
            margin,
            Some(ran),
            ten_min
        ));
        assert!(keepalive_due(
            exp,
            ran + ten_min,
            margin,
            Some(ran),
            ten_min
        ));
    }

    #[test]
    fn the_plain_keepalive_stands_in_when_forced_refreshes_fail() {
        let rec = |ok: bool, changed_elsewhere: bool| crate::state::RefreshRecord {
            ok,
            changed_elsewhere,
            message: "marking the token expired failed: the Keychain item is too large".into(),
            ..Default::default()
        };
        // None yet (it is attempted before the token is near expiry), or the last one worked: not needed.
        assert!(!keepalive_fallback(None, false));
        assert!(!keepalive_fallback(Some(&rec(true, false)), false));
        // It failed: stand in, unless one runs now.
        assert!(keepalive_fallback(Some(&rec(false, false)), false));
        assert!(!keepalive_fallback(Some(&rec(false, false)), true));
        // Someone else changed the credentials meanwhile (Claude Code refreshed on its own): not a failure to cover.
        assert!(!keepalive_fallback(Some(&rec(false, true)), false));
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
