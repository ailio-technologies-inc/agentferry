//! The local control socket (`$AGENTFERRY_HOME/agentferry.sock`, 0600): one JSON request per line, one JSON response per line.
//! The CLI and the plugin hook talk to the daemon through it.

use crate::daemon::Daemon;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};
use tracing::warn;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Status,
    Host {
        harnesses: Vec<String>,
    },
    Pair {
        ttl_secs: Option<u64>,
    },
    Follow {
        ticket: String,
    },
    Unpair {
        peer: String,
    },
    AccountAdd {
        harness: String,
        token: String,
        label: Option<String>,
        account_id: Option<String>,
    },
    AccountList {
        harness: Option<String>,
    },
    AccountRemove {
        harness: String,
        account: String,
    },
    WaitFresh {
        harness: String,
        timeout_ms: u64,
    },
    /// Waits until something `status` shows changes (or the timeout), then answers like `status`.
    WaitStatus {
        timeout_ms: u64,
    },
    /// Follower: sign `harness` in here, with the browser side on the source.
    Login {
        harness: String,
        #[serde(default)]
        force: bool,
    },
    /// Follower: open this sign-in page (a link clicked in a terminal) in the source's browser.
    LoginUrl {
        url: String,
    },
    /// Either side: stop the sign-in running or served here.
    LoginCancel,
    /// Source: relay the code a follower's sign-in page showed.
    LoginCode {
        code: String,
    },
    /// Source: let a follower have its sign-in pages opened here, or stop it.
    RemoteAuth {
        peer: String,
        allow: bool,
    },
    /// Make the harness's token refresh now: here on a source, through the source on a follower.
    Refresh {
        harness: String,
        #[serde(default)]
        force: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct Response {
    ok: bool,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn handle(d: &Daemon, req: Request) -> Result<Value> {
    Ok(match req {
        Request::Status => serde_json::to_value(d.status())?,
        Request::Host { harnesses } => json!({ "sources": d.set_sources(harnesses)? }),
        Request::Pair { ttl_secs } => {
            json!({ "ticket": d.pair(ttl_secs.map(Duration::from_secs)).await? })
        }
        Request::Follow { ticket } => json!({ "source": d.follow(&ticket).await? }),
        Request::Unpair { peer } => json!({ "removed": d.unpair(&peer)? }),
        Request::AccountAdd {
            harness,
            token,
            label,
            account_id,
        } => serde_json::to_value(d.account_add(&harness, &token, label, account_id).await?)?,
        Request::AccountList { harness } => {
            serde_json::to_value(d.account_list(harness.as_deref()))?
        }
        Request::AccountRemove { harness, account } => {
            serde_json::to_value(d.account_remove(&harness, &account)?)?
        }
        Request::WaitFresh {
            harness,
            timeout_ms,
        } => {
            let timeout = Duration::from_millis(timeout_ms.min(10_000));
            serde_json::to_value(d.wait_fresh(&harness, timeout).await)?
        }
        Request::WaitStatus { timeout_ms } => {
            d.wait_change(Duration::from_millis(timeout_ms.min(600_000)))
                .await;
            serde_json::to_value(d.status())?
        }
        Request::Login { harness, force } => serde_json::to_value(d.login(&harness, force).await?)?,
        Request::LoginUrl { url } => serde_json::to_value(d.login_url(&url).await?)?,
        Request::LoginCancel => json!({ "cancelled": d.login_cancel()? }),
        Request::LoginCode { code } => serde_json::to_value(d.login_code(&code)?)?,
        Request::RemoteAuth { peer, allow } => {
            json!({ "followers": d.set_remote_auth(&peer, allow)?, "allow": allow })
        }
        Request::Refresh { harness, force } => {
            serde_json::to_value(d.refresh(&harness, force).await?)?
        }
    })
}

/// Binds the control socket. Refuses if another daemon answers on it; removes a stale one.
pub async fn bind(path: &Path) -> Result<UnixListener> {
    if path.exists() {
        if UnixStream::connect(path).await.is_ok() {
            bail!(
                "another agentferry daemon is running ({} answers)",
                path.display()
            );
        }
        fs::remove_file(path)
            .with_context(|| format!("removing the stale socket {}", path.display()))?;
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Serves requests until the listener fails.
pub async fn serve(d: Daemon, listener: UnixListener) {
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, "control socket accept failed");
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        let d = d.clone();
        tokio::spawn(async move {
            let (r, mut w) = stream.into_split();
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let resp = match serde_json::from_str::<Request>(&line) {
                    Ok(req) => {
                        // Never log the request itself: AccountAdd carries a token, LoginCode a sign-in code.
                        match handle(&d, req).await {
                            Ok(data) => Response {
                                ok: true,
                                data,
                                error: None,
                            },
                            Err(e) => Response {
                                ok: false,
                                data: Value::Null,
                                error: Some(format!("{e:#}")),
                            },
                        }
                    }
                    Err(e) => Response {
                        ok: false,
                        data: Value::Null,
                        error: Some(format!("bad request: {e}")),
                    },
                };
                let mut out = serde_json::to_vec(&resp).unwrap_or_default();
                out.push(b'\n');
                if w.write_all(&out).await.is_err() {
                    break;
                }
            }
        });
    }
}

/// The daemon is not running (or not reachable on its socket).
#[derive(Debug)]
pub struct NotRunning(pub String);

impl std::fmt::Display for NotRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the agentferry daemon is not running ({}): start it with `agentferry daemon`, or install it with `agentferry service install`",
            self.0
        )
    }
}

impl std::error::Error for NotRunning {}

/// Sends one request and returns its data.
pub async fn request(socket: &Path, req: &Request, timeout: Duration) -> Result<Value> {
    let stream = tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(socket))
        .await
        .map_err(|_| NotRunning(format!("{} did not answer", socket.display())))?
        .map_err(|e| NotRunning(format!("{}: {e}", socket.display())))?;
    let (r, mut w) = stream.into_split();
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    let mut lines = BufReader::new(r).lines();
    let resp = tokio::time::timeout(timeout, lines.next_line())
        .await
        .context("the daemon did not answer in time")??
        .context("the daemon closed the connection")?;
    let resp: Response = serde_json::from_str(&resp)?;
    if resp.ok {
        Ok(resp.data)
    } else {
        bail!("{}", resp.error.unwrap_or_else(|| "failed".into()))
    }
}
