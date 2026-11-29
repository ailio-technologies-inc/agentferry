//! The wire protocol: one bidirectional QUIC stream per connection carrying length-prefixed JSON messages (a 4-byte big-endian
//! length, then the JSON). Every message about credentials is tagged with its harness, so one pairing carries all of them.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The ALPN every agentferry connection negotiates.
pub const ALPN: &[u8] = b"agentferry/1";
/// The protocol version carried in `Hello` and `Pair`.
pub const PROTO: u32 = 1;
/// The largest frame either side accepts.
pub const MAX_FRAME: usize = 1 << 20;
/// A capability: the source relays a follower's sign-in page to its browser (and forwards a localhost callback).
pub const FEATURE_REMOTE_AUTH: &str = "remote_auth";
/// A capability: the source makes its harness refresh its token when a follower asks (`agentferry refresh`).
pub const FEATURE_REFRESH: &str = "refresh";

/// A string that is never shown by `Debug` (a sign-in code typed into a follower's harness).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// A shareable live credential: the harness's current auth state with every refresh-capable secret removed. `credential` is
/// harness-specific JSON produced by the adapter's `live()`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Live {
    /// When the credential expires (Unix ms); `None` if it does not (an API key).
    pub expires_at: Option<i64>,
    pub credential: Value,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// A long-lived, non-rotating credential for one account (a Claude `setup-token`, an OpenAI API key).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct StandingAccount {
    pub account_id: String,
    pub label: String,
    pub token: String,
    /// When it was registered on the source (Unix ms).
    pub added_at: i64,
    /// Its known expiry (Unix ms), if it has one.
    pub expires_at: Option<i64>,
    /// Non-secret fields the adapter writes alongside the token (Claude's subscription type, for example).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

impl std::fmt::Debug for StandingAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StandingAccount")
            .field("account_id", &self.account_id)
            .field("label", &self.label)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Which account a harness on the source is using now, and its live credential.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub harness: String,
    pub generation: u64,
    pub account_id: String,
    pub label: String,
    pub live: Option<Live>,
}

/// Every message on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    /// Follower → source, first message of a pairing connection: the ticket's one-time secret.
    Pair {
        proto: u32,
        secret: String,
        label: String,
    },
    /// Source → follower: pairing accepted.
    Paired {
        label: String,
    },
    /// Follower → source, first message of a session.
    Hello {
        proto: u32,
        label: String,
        /// Per harness, the generation of the last Selection the follower applied.
        #[serde(default)]
        last_generation: BTreeMap<String, u64>,
        /// Per harness, the version of the standing-account set the follower holds.
        #[serde(default)]
        accounts_version: BTreeMap<String, u64>,
        /// What the follower understands beyond protocol 1 (`remote_auth`). A source answers with `Features` only if this
        /// is not empty, so a 0.2 follower never sees a message it does not know.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    /// Source → follower, after a `Hello` that listed features: what the source supports.
    Features {
        features: Vec<String>,
    },
    /// Follower → source: open this sign-in page in the source's browser. The source forwards the page's localhost
    /// redirect (if it has one) back to the follower for as long as the sign-in lasts.
    AuthRequest {
        login_id: String,
        harness: String,
        url: String,
        /// The follower runs the harness's sign-in and can type a code into it (`agentferry login-code` works); false
        /// for a page opened from a link, whose code the user pastes where the link was.
        #[serde(default)]
        code_prompt: bool,
    },
    /// Source → follower: the page is open; `forwarding` says whether its localhost callback is forwarded.
    AuthOpened {
        login_id: String,
        forwarding: bool,
    },
    /// Source → follower: the source will not open the page, and why.
    AuthRefused {
        login_id: String,
        reason: String,
    },
    /// Source → follower: the code the user copied from the sign-in page, to type into the harness's prompt.
    AuthCode {
        login_id: String,
        code: Secret,
    },
    /// Follower → source: the sign-in ended.
    AuthDone {
        login_id: String,
        ok: bool,
        message: String,
    },
    /// Source → follower, first frame of a new stream: what follows is a TCP connection to the sign-in's localhost
    /// callback port, raw bytes both ways.
    Forward {
        login_id: String,
    },
    /// Follower → source: make the harness on the source refresh its token now (`agentferry refresh` on the follower).
    /// Sent only to a source whose `Features` listed `refresh`.
    RefreshRequest {
        request_id: String,
        harness: String,
        #[serde(default)]
        force: bool,
    },
    /// Source → follower: how it went. A fresh token, if any, follows as the usual `Selection`.
    RefreshResult {
        request_id: String,
        report: crate::refresh::RefreshReport,
    },
    /// Source → follower: the full set of standing accounts for a harness (an account missing from it is deleted).
    Accounts {
        harness: String,
        version: u64,
        accounts: Vec<StandingAccount>,
    },
    /// Source → follower: the harness's current account.
    Selection(Selection),
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    /// Either way: the pairing is over. A follower that receives it deletes the credentials it holds.
    Unpair,
    /// A message from a newer version this one does not know; ignored.
    #[serde(other)]
    Unknown,
}

/// Writes one frame.
pub async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &Msg) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > MAX_FRAME {
        bail!("message too large ({} bytes)", body.len());
    }
    w.write_all(&(body.len() as u32).to_be_bytes()).await?;
    w.write_all(&body).await?;
    w.flush().await?;
    Ok(())
}

/// Reads one frame; `None` at a clean end of stream (before a frame starts).
pub async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Msg>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        let n = r.read(&mut len[got..]).await?;
        if n == 0 {
            if got == 0 {
                return Ok(None);
            }
            bail!("stream ended inside a frame header");
        }
        got += n;
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        bail!("frame too large ({len} bytes)");
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Whether a Selection with `generation` should replace the last applied one.
pub fn is_newer(generation: u64, last_applied: Option<u64>) -> bool {
    last_applied.is_none_or(|last| generation > last)
}

/// The next generation a source publishes: strictly greater than the last, and at least the current time in milliseconds,
/// so generations keep increasing across restarts even if the state file is lost.
pub fn next_generation(last: u64, now_ms: i64) -> u64 {
    (last + 1).max(now_ms.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Vec<Msg> {
        vec![
            Msg::Pair {
                proto: PROTO,
                secret: "s".into(),
                label: "vm".into(),
            },
            Msg::Paired {
                label: "laptop".into(),
            },
            Msg::Hello {
                proto: PROTO,
                label: "vm".into(),
                last_generation: [("claude".to_string(), 7)].into(),
                accounts_version: Default::default(),
                features: vec![FEATURE_REMOTE_AUTH.into()],
            },
            Msg::Features {
                features: vec![FEATURE_REMOTE_AUTH.into()],
            },
            Msg::AuthRequest {
                login_id: "l1".into(),
                harness: "codex".into(),
                url: "https://auth.openai.com/oauth/authorize?x=1".into(),
                code_prompt: true,
            },
            Msg::AuthOpened {
                login_id: "l1".into(),
                forwarding: true,
            },
            Msg::AuthRefused {
                login_id: "l1".into(),
                reason: "no".into(),
            },
            Msg::AuthCode {
                login_id: "l1".into(),
                code: Secret("c".into()),
            },
            Msg::AuthDone {
                login_id: "l1".into(),
                ok: true,
                message: "".into(),
            },
            Msg::Forward {
                login_id: "l1".into(),
            },
            Msg::RefreshRequest {
                request_id: "r1".into(),
                harness: "claude".into(),
                force: true,
            },
            Msg::RefreshResult {
                request_id: "r1".into(),
                report: crate::refresh::RefreshReport::not_run(true, "not needed", Some(5)),
            },
            Msg::Accounts {
                harness: "claude".into(),
                version: 2,
                accounts: vec![StandingAccount {
                    account_id: "acct".into(),
                    label: "a@example.com".into(),
                    token: "tok".into(),
                    added_at: 1,
                    expires_at: Some(2),
                    meta: Value::Null,
                }],
            },
            Msg::Selection(Selection {
                harness: "codex".into(),
                generation: 9,
                account_id: "acct".into(),
                label: "a".into(),
                live: Some(Live {
                    expires_at: Some(5),
                    credential: json!({"accessToken": "x"}),
                }),
            }),
            Msg::Ping { nonce: 1 },
            Msg::Pong { nonce: 1 },
            Msg::Unpair,
        ]
    }

    #[tokio::test]
    async fn framing_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(64);
        let msgs = sample();
        let sent = msgs.clone();
        let writer = tokio::spawn(async move {
            for m in &sent {
                write_msg(&mut a, m).await.unwrap();
            }
        });
        for m in &msgs {
            assert_eq!(read_msg(&mut b).await.unwrap().as_ref(), Some(m));
        }
        writer.await.unwrap();
        assert_eq!(read_msg(&mut b).await.unwrap(), None, "clean end of stream");
    }

    #[test]
    fn messages_are_tagged() {
        let v = serde_json::to_value(
            sample()
                .iter()
                .find(|m| matches!(m, Msg::Selection(_)))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(v["type"], "selection");
        assert_eq!(v["harness"], "codex");
        let v = serde_json::to_value(Msg::Unpair).unwrap();
        assert_eq!(v, json!({"type": "unpair"}));
    }

    #[test]
    fn old_and_new_versions_get_along() {
        // A 0.2 Hello (no features) still parses, and serializes without the field.
        let old: Msg = serde_json::from_value(
            json!({"type": "hello", "proto": 1, "label": "vm", "last_generation": {}, "accounts_version": {}}),
        )
        .unwrap();
        assert!(matches!(&old, Msg::Hello { features, .. } if features.is_empty()));
        assert!(
            serde_json::to_value(&old)
                .unwrap()
                .get("features")
                .is_none()
        );
        // A message type from a newer version is ignored rather than ending the session.
        let future: Msg = serde_json::from_value(json!({"type": "something_new", "x": 1})).unwrap();
        assert_eq!(future, Msg::Unknown);
        // A sign-in code is never in Debug output.
        let m = Msg::AuthCode {
            login_id: "l".into(),
            code: Secret("THE-CODE".into()),
        };
        assert!(!format!("{m:?}").contains("THE-CODE"));
    }

    #[tokio::test]
    async fn oversized_and_truncated_frames_are_refused() {
        let mut big: &[u8] = &((MAX_FRAME as u32 + 1).to_be_bytes());
        assert!(read_msg(&mut big).await.is_err());
        let mut short: &[u8] = &[0, 0];
        assert!(read_msg(&mut short).await.is_err());
        let mut garbage: &[u8] = &[0, 0, 0, 2, b'{', b'x'];
        assert!(read_msg(&mut garbage).await.is_err());
    }

    #[test]
    fn generation_ordering() {
        assert!(is_newer(1, None));
        assert!(is_newer(5, Some(4)));
        assert!(!is_newer(4, Some(4)), "a replay is ignored");
        assert!(!is_newer(3, Some(4)), "a stale message is ignored");
        assert_eq!(next_generation(10, 5), 11);
        assert_eq!(next_generation(10, 1_000), 1_000);
        assert!(next_generation(1_000, 1_000) > 1_000);
    }
}
