//! Pairing tickets: base32 of `{ source's endpoint address, one-time secret, expiry }`, and the source's set of outstanding
//! secrets (each redeemable once, before it expires).

use crate::util::ct_eq;
use anyhow::{Context, Result, bail};
use data_encoding::BASE32_NOPAD;
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

/// What a ticket string starts with.
pub const PREFIX: &str = "af1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ticket {
    /// The source's id, relay URL and direct addresses.
    pub addr: EndpointAddr,
    /// The one-time pairing secret (hex).
    pub secret: String,
    /// When the secret stops being accepted (Unix ms).
    pub expires_at: i64,
}

impl Ticket {
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("a ticket serializes");
        format!(
            "{PREFIX}{}",
            BASE32_NOPAD.encode(&json).to_ascii_lowercase()
        )
    }

    pub fn decode(s: &str) -> Result<Ticket> {
        let s: String = s.split_whitespace().collect();
        let Some(body) = s.strip_prefix(PREFIX) else {
            bail!("not an agentferry ticket (it should start with {PREFIX})");
        };
        let bytes = BASE32_NOPAD
            .decode(body.to_ascii_uppercase().as_bytes())
            .context("the ticket is not valid base32 (was it cut short?)")?;
        serde_json::from_slice(&bytes).context("the ticket's contents are not valid")
    }

    pub fn is_expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_at
    }
}

/// A fresh random secret: 128 bits, hex.
pub fn new_secret() -> String {
    let bytes: [u8; 16] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The source's outstanding pairing secrets. Kept in memory only: restarting the daemon invalidates unused tickets.
#[derive(Debug, Default)]
pub struct PendingPairings {
    pending: Vec<(String, i64)>,
}

impl PendingPairings {
    /// Issues a secret valid until `expires_at`.
    pub fn issue(&mut self, expires_at: i64) -> String {
        let s = new_secret();
        self.pending.push((s.clone(), expires_at));
        s
    }

    /// Whether any unexpired secret is outstanding (strangers are only listened to while one is).
    pub fn any(&mut self, now_ms: i64) -> bool {
        self.pending.retain(|(_, exp)| now_ms < *exp);
        !self.pending.is_empty()
    }

    /// Redeems a secret: true once, if it was issued and has not expired; it is gone afterwards either way.
    pub fn redeem(&mut self, secret: &str, now_ms: i64) -> bool {
        self.pending.retain(|(_, exp)| now_ms < *exp);
        match self
            .pending
            .iter()
            .position(|(s, _)| ct_eq(s.as_bytes(), secret.as_bytes()))
        {
            Some(i) => {
                self.pending.remove(i);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr() -> EndpointAddr {
        let id = iroh::SecretKey::generate().public();
        EndpointAddr::new(id)
            .with_ip_addr("127.0.0.1:4433".parse().unwrap())
            .with_relay_url("https://relay.example.com".parse().unwrap())
    }

    #[test]
    fn round_trip() {
        let t = Ticket {
            addr: addr(),
            secret: new_secret(),
            expires_at: 1_000,
        };
        let s = t.encode();
        assert!(s.starts_with(PREFIX));
        assert!(
            s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
        assert_eq!(Ticket::decode(&s).unwrap(), t);
        // Pasted with a line break in the middle still works.
        let (a, b) = s.split_at(20);
        assert_eq!(Ticket::decode(&format!("{a}\n  {b}")).unwrap(), t);
        assert!(Ticket::decode("nope").is_err());
        assert!(Ticket::decode(&s[..s.len() - 9]).is_err());
    }

    #[test]
    fn expiry() {
        let t = Ticket {
            addr: addr(),
            secret: new_secret(),
            expires_at: 1_000,
        };
        assert!(!t.is_expired(999));
        assert!(t.is_expired(1_000));
    }

    #[test]
    fn secrets_are_single_use_and_expire() {
        let mut p = PendingPairings::default();
        let a = p.issue(1_000);
        let b = p.issue(2_000);
        assert_ne!(a, b);
        assert!(p.any(0));
        assert!(!p.redeem("wrong", 0));
        assert!(p.redeem(&a, 500));
        assert!(!p.redeem(&a, 500), "single use");
        assert!(!p.redeem(&b, 2_000), "expired");
        assert!(!p.any(2_000));
    }
}
