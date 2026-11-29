//! Refresh on sync: make the source's Claude Code refresh its access token now, so followers get one with the longest
//! possible remaining life. Claude Code stays the only refresher: agentferry never extracts, uses or sends the refresh
//! token. It marks the stored token as expired (rewriting only `claudeAiOauth.expiresAt`, every other byte kept), runs
//! Claude Code minimally so it refreshes as it would at expiry, and checks that the token changed and its expiry moved
//! forward. If it did not, the original `expiresAt` is put back, so the store is never left marked expired.
//!
//! The steps are separate (`prepare`, `mark`, `finish`, `recover`) so the daemon can record the marked state before
//! touching the store and undo it after a crash.

use crate::credstore::CredentialStore;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::Range;

/// Where the expiry and the access token are in Claude Code's credentials.
pub const OAUTH_KEY: &str = "claudeAiOauth";
pub const EXPIRES_KEY: &str = "expiresAt";
pub const TOKEN_KEY: &str = "accessToken";

/// What `expiresAt` is set to while Claude Code runs: an hour ago.
pub const MARK_AGO_MS: i64 = 3_600_000;

/// What a forced refresh did, as `agentferry refresh` and the protocol report it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefreshReport {
    pub ok: bool,
    /// Whether Claude Code was run (false: not needed, cooling down, busy, refused).
    pub ran: bool,
    pub message: String,
    /// The live token's expiry after the refresh (or now, if nothing ran).
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// The expiry before it.
    #[serde(default)]
    pub previous_expires_at: Option<i64>,
    /// Which machine's Claude Code it ran on.
    #[serde(default)]
    pub source: Option<String>,
    /// It failed because someone else (Claude Code, a sign-in) changed the stored credentials meanwhile.
    #[serde(default)]
    pub changed_elsewhere: bool,
}

/// Someone else changed the stored credentials while a forced refresh was preparing or restoring them.
#[derive(Debug)]
pub struct ChangedElsewhere(pub &'static str);

impl std::fmt::Display for ChangedElsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ChangedElsewhere {}

impl RefreshReport {
    pub fn not_run(ok: bool, message: impl Into<String>, expires_at: Option<i64>) -> RefreshReport {
        RefreshReport {
            ok,
            ran: false,
            message: message.into(),
            expires_at,
            previous_expires_at: expires_at,
            source: None,
            changed_elsewhere: false,
        }
    }
}

/// A forced refresh in progress, as recorded in `state.json` before the store is touched. No token in it, only a hash of
/// the access token it replaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub harness: String,
    pub marker: i64,
    /// The original `expiresAt`, exactly as its JSON text was.
    pub original_expires_text: String,
    pub token_hash: u64,
    pub started_at: i64,
}

/// The store as it was before marking, and as it is once marked. Holds the store's text (with the refresh token in it)
/// in memory only; it has no `Debug` and is never serialized.
pub struct Prepared {
    pub original: String,
    pub marked: String,
    pub original_expires_at: i64,
    pub pending: Pending,
}

pub fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

// ---- Editing one JSON value in place ------------------------------------------------------------------------------------

struct Scan<'a> {
    b: &'a [u8],
    i: usize,
}

impl Scan<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        self.ws();
        (self.b.get(self.i) == Some(&c)).then(|| self.i += 1)
    }

    /// A string starting at `i`; returns its whole span including the quotes.
    fn string(&mut self) -> Option<Range<usize>> {
        let start = self.i;
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        while self.i < self.b.len() {
            match self.b[self.i] {
                b'\\' => self.i += 2,
                b'"' => {
                    self.i += 1;
                    return Some(start..self.i);
                }
                _ => self.i += 1,
            }
        }
        None
    }

    fn value(&mut self) -> Option<Range<usize>> {
        self.ws();
        let start = self.i;
        match *self.b.get(self.i)? {
            b'"' => {
                self.string()?;
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                while self.i < self.b.len() {
                    match self.b[self.i] {
                        b'"' => {
                            self.string()?;
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                self.i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    self.i += 1;
                }
                if depth != 0 {
                    return None;
                }
            }
            _ => {
                while self.i < self.b.len()
                    && !matches!(
                        self.b[self.i],
                        b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
                    )
                {
                    self.i += 1;
                }
            }
        }
        (self.i > start).then_some(start..self.i)
    }

    /// The span of the value at `path` in the object starting here.
    fn find(&mut self, text: &str, path: &[&str]) -> Option<Range<usize>> {
        self.eat(b'{')?;
        let mut found = None;
        loop {
            self.ws();
            if self.b.get(self.i) == Some(&b'}') {
                self.i += 1;
                return found;
            }
            let key = self.string()?;
            let key: String = serde_json::from_str(&text[key]).ok()?;
            self.eat(b':')?;
            self.ws();
            if key == path[0] {
                if found.is_some() {
                    return None; // a duplicate key: ambiguous, refuse
                }
                if path.len() == 1 {
                    found = Some(self.value()?);
                } else {
                    let start = self.i;
                    let mut inner = Scan {
                        b: self.b,
                        i: start,
                    };
                    found = Some(inner.find(text, &path[1..])?);
                    self.i = start;
                    self.value()?;
                }
            } else {
                self.value()?;
            }
            self.ws();
            match self.b.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {}
                _ => return None,
            }
        }
    }
}

/// The byte span of the JSON value at `path` (object keys) in `text`, if it is there exactly once.
pub fn value_span(text: &str, path: &[&str]) -> Option<Range<usize>> {
    let mut s = Scan {
        b: text.as_bytes(),
        i: 0,
    };
    s.find(text, path)
}

/// `text` with the value at `path` replaced by `new` (JSON text), every other byte unchanged. Checked: the result parses
/// to the original with only that value changed.
pub fn replace_value(text: &str, path: &[&str], new: &str) -> Result<String> {
    let span = value_span(text, path)
        .with_context(|| format!("no single {} in the credentials", path.join(".")))?;
    let out = format!("{}{new}{}", &text[..span.start], &text[span.end..]);
    let mut want: Value = serde_json::from_str(text).context("the credentials are not JSON")?;
    let pointer = format!("/{}", path.join("/"));
    *want
        .pointer_mut(&pointer)
        .context("the credentials changed shape")? =
        serde_json::from_str(new).context("not a JSON value")?;
    let got: Value = serde_json::from_str(&out).context("the edit broke the JSON")?;
    if got != want {
        bail!(
            "editing {} would change more than that field",
            path.join(".")
        );
    }
    Ok(out)
}

// ---- Reading what matters -----------------------------------------------------------------------------------------------

/// The access token's hash and the expiry (with its exact JSON text).
fn token_and_expiry(text: &str) -> Result<(u64, i64, String)> {
    let v: Value = serde_json::from_str(text).context("the credentials are not JSON")?;
    let oauth = v
        .get(OAUTH_KEY)
        .and_then(Value::as_object)
        .context("no claudeAiOauth in the credentials (not signed in with a Claude account?)")?;
    let token = oauth
        .get(TOKEN_KEY)
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .context("the credentials hold no access token")?;
    let exp = oauth
        .get(EXPIRES_KEY)
        .and_then(Value::as_i64)
        .context("the credentials have no expiresAt")?;
    let span =
        value_span(text, &[OAUTH_KEY, EXPIRES_KEY]).context("no single claudeAiOauth.expiresAt")?;
    Ok((fnv(token), exp, text[span].to_string()))
}

/// Reads the store and works out the marked text. Changes nothing.
pub fn prepare(store: &dyn CredentialStore, harness: &str, now: i64) -> Result<Prepared> {
    let original = store.read_raw()?.with_context(|| {
        format!(
            "Claude Code is not signed in here ({} is empty)",
            store.describe()
        )
    })?;
    let v: Value = serde_json::from_str(&original).context("the credentials are not JSON")?;
    // Only whether it is there: without one Claude Code cannot refresh, and marking would only make things worse.
    if v.pointer("/claudeAiOauth/refreshToken")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        bail!(
            "Claude Code's credentials here hold no refresh token, so it cannot refresh (sign in again with /login)"
        );
    }
    let (token_hash, original_expires_at, original_expires_text) = token_and_expiry(&original)?;
    let marker = (now - MARK_AGO_MS).min(original_expires_at - 1);
    let marked = replace_value(&original, &[OAUTH_KEY, EXPIRES_KEY], &marker.to_string())?;
    Ok(Prepared {
        original,
        marked,
        original_expires_at,
        pending: Pending {
            harness: harness.into(),
            marker,
            original_expires_text,
            token_hash,
            started_at: now,
        },
    })
}

/// Writes the marked text, only if the store still holds what `prepare` read.
pub fn mark(store: &dyn CredentialStore, p: &Prepared) -> Result<()> {
    if store.read_raw()?.as_deref() != Some(p.original.as_str()) {
        bail!(ChangedElsewhere(
            "the credentials changed while preparing (Claude Code wrote them?); nothing was changed"
        ));
    }
    store.write_raw(&p.marked)
}

/// Puts the original `expiresAt` back if the store still holds the token `pending` replaced, marked with its marker.
/// Everything else in the store as it is now is kept. Returns whether it wrote.
pub fn recover(store: &dyn CredentialStore, pending: &Pending) -> Result<bool> {
    let Some(now_text) = store.read_raw()? else {
        return Ok(false);
    };
    let Ok((hash, exp, _)) = token_and_expiry(&now_text) else {
        return Ok(false);
    };
    if hash != pending.token_hash || exp != pending.marker {
        return Ok(false);
    }
    let restored = replace_value(
        &now_text,
        &[OAUTH_KEY, EXPIRES_KEY],
        &pending.original_expires_text,
    )?;
    if store.read_raw()?.as_deref() != Some(now_text.as_str()) {
        bail!(ChangedElsewhere(
            "the credentials changed while restoring their expiry; left as they are"
        ));
    }
    store.write_raw(&restored)?;
    Ok(true)
}

/// After Claude Code ran (`run` says how that went): success if the access token changed and its expiry moved forward;
/// otherwise the original expiry is restored.
pub fn finish(store: &dyn CredentialStore, p: &Prepared, run: &str, now: i64) -> RefreshReport {
    let after = store.read_raw();
    let state = match &after {
        Ok(Some(t)) => token_and_expiry(t).ok(),
        _ => None,
    };
    let previous = Some(p.original_expires_at);
    if let Some((hash, exp, _)) = state
        && hash != p.pending.token_hash
    {
        if exp > p.original_expires_at && exp > now {
            return RefreshReport {
                ok: true,
                ran: true,
                message: format!("Claude Code refreshed its token ({run})"),
                expires_at: Some(exp),
                previous_expires_at: previous,
                source: None,
                changed_elsewhere: false,
            };
        }
        // A new token whose expiry did not move forward: not ours to undo. Not counted as changed elsewhere: it is not
        // known to be fresh.
        return RefreshReport {
            ok: false,
            ran: true,
            message: format!(
                "Claude Code wrote a new token, but its expiry did not move forward ({run}); left as it is"
            ),
            expires_at: Some(exp),
            previous_expires_at: previous,
            source: None,
            changed_elsewhere: false,
        };
    }
    let mut changed_elsewhere = false;
    let restored = match recover(store, &p.pending) {
        Ok(true) => "the original expiry was restored".to_string(),
        Ok(false) => {
            changed_elsewhere = true;
            "the credentials changed, so they were left as they are".to_string()
        }
        Err(e) => {
            changed_elsewhere = e.downcast_ref::<ChangedElsewhere>().is_some();
            format!("restoring the original expiry failed: {e:#}")
        }
    };
    RefreshReport {
        ok: false,
        ran: true,
        message: format!("Claude Code did not refresh its token ({run}); {restored}"),
        expires_at: previous,
        previous_expires_at: previous,
        source: None,
        changed_elsewhere,
    }
}

// ---- When to refresh ----------------------------------------------------------------------------------------------------

/// Whether a refresh should run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Run,
    /// Another refresh is in flight.
    Busy,
    /// The token has more than the threshold left and less than half its life used.
    NotDue {
        left_ms: i64,
    },
    /// The last attempt was too recent.
    Cooldown {
        wait_ms: i64,
    },
    /// The token has no known expiry.
    NoExpiry,
}

/// Guard rails: one at a time (even forced); unless `force`, only once the token has used more than half its life (when
/// its issue time is known) or has less than `min_left_ms` left, and not within `cooldown_ms` of the last attempt.
#[allow(clippy::too_many_arguments)]
pub fn decide(
    force: bool,
    busy: bool,
    now: i64,
    expires_at: Option<i64>,
    issued_at: Option<i64>,
    min_left_ms: i64,
    last_attempt_at: Option<i64>,
    cooldown_ms: i64,
) -> Decision {
    if busy {
        return Decision::Busy;
    }
    if force {
        return Decision::Run;
    }
    let Some(exp) = expires_at else {
        return Decision::NoExpiry;
    };
    let left = exp - now;
    let half_used = issued_at.is_some_and(|i| exp > i && now - i >= (exp - i) / 2);
    if left >= min_left_ms && !half_used {
        return Decision::NotDue { left_ms: left };
    }
    if let Some(t) = last_attempt_at
        && now - t < cooldown_ms
    {
        return Decision::Cooldown {
            wait_ms: cooldown_ms - (now - t),
        };
    }
    Decision::Run
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credstore::MemStore;

    const REFRESH: &str = "sk-ant-ort01-FAKE-REFRESH-never-leaves";

    fn creds(token: &str, exp: i64) -> String {
        // Odd spacing, key order and escapes on purpose: the edit must keep every byte but the expiry.
        format!(
            "{{\"mcpOAuth\": {{\"s\": {{\"expiresAt\": 5, \"x\": \"a\\\"}}b\"}}}},\n  \"claudeAiOauth\" : {{ \"accessToken\":\"{token}\", \"refreshToken\": \"{REFRESH}\",\"expiresAt\" :  {exp} , \"scopes\": [\"user:inference\"], \"nested\": {{\"expiresAt\": 1}} }}, \"z\": [1, {{\"expiresAt\": 2}}]}}\n"
        )
    }

    #[test]
    fn the_span_is_the_right_expiresat() {
        let t = creds("tok", 1_800_000_000_000);
        let span = value_span(&t, &["claudeAiOauth", "expiresAt"]).unwrap();
        assert_eq!(&t[span.clone()], "1800000000000");
        let out = replace_value(&t, &["claudeAiOauth", "expiresAt"], "42").unwrap();
        assert_eq!(&out[..span.start], &t[..span.start]);
        assert_eq!(&out[span.start + 2..], &t[span.end..]);
        assert!(value_span(&t, &["claudeAiOauth", "missing"]).is_none());
        // A duplicate key is ambiguous: refused.
        assert!(value_span(r#"{"a":{"b":1,"b":2}}"#, &["a", "b"]).is_none());
        assert!(
            value_span(r#"{"a":{"b":1}"#, &["a", "b"]).is_none(),
            "truncated"
        );
        assert_eq!(
            value_span(r#"{"ab":{"c":[1,"]"]}}"#, &["ab", "c"]).map(|r| r.len()),
            Some(7)
        );
    }

    #[test]
    fn a_refresh_that_happens() {
        let now = 1_000_000_000_000;
        let original = creds("OLD", now + 3_600_000);
        let store = MemStore::new(&original);
        let p = prepare(&store, "claude", now).unwrap();
        assert_eq!(p.original_expires_at, now + 3_600_000);
        assert_eq!(p.pending.marker, now - MARK_AGO_MS);
        mark(&store, &p).unwrap();
        let marked = store.get().unwrap();
        assert_eq!(
            marked,
            original.replace(
                &format!("{}", now + 3_600_000),
                &format!("{}", now - MARK_AGO_MS)
            ),
            "only the expiry changed"
        );
        // Claude Code refreshes: a new token, a later expiry, a rotated refresh token.
        store.set(&creds("NEW", now + 8 * 3_600_000).replace(REFRESH, "ROTATED"));
        let r = finish(&store, &p, "exit 0", now);
        assert!(r.ok && r.ran, "{r:?}");
        assert_eq!(r.expires_at, Some(now + 8 * 3_600_000));
        assert_eq!(r.previous_expires_at, Some(now + 3_600_000));
        assert!(
            store.get().unwrap().contains("ROTATED"),
            "left as Claude Code wrote it"
        );
        let wire = serde_json::to_string(&r).unwrap() + &serde_json::to_string(&p.pending).unwrap();
        assert!(!wire.contains(REFRESH) && !wire.contains("OLD") && !wire.contains("NEW"));
    }

    #[test]
    fn a_refresh_that_does_not_happen_is_undone() {
        let now = 1_000_000_000_000;
        let original = creds("OLD", now + 3_600_000);
        let store = MemStore::new(&original);
        let p = prepare(&store, "claude", now).unwrap();
        mark(&store, &p).unwrap();
        let r = finish(&store, &p, "exit 0", now);
        assert!(!r.ok && r.ran);
        assert!(r.message.contains("restored"), "{}", r.message);
        assert!(!r.changed_elsewhere);
        assert_eq!(store.get().unwrap(), original, "byte for byte");
        assert_eq!(store.writes.lock().unwrap().len(), 2, "marked, restored");

        // Claude Code rewrote the file meanwhile (same token, still marked, something else changed): only the expiry
        // goes back; the other change stays.
        mark(&store, &p).unwrap();
        let rewritten = store
            .get()
            .unwrap()
            .replace("user:inference", "user:inference2");
        store.set(&rewritten);
        let r = finish(&store, &p, "exit 1", now);
        assert!(!r.ok);
        assert_eq!(
            store.get().unwrap(),
            original.replace("user:inference", "user:inference2")
        );

        // Someone signed in to something else meanwhile: not touched.
        store.set(&original);
        mark(&store, &p).unwrap();
        let other = creds("OTHER", now - 5);
        store.set(&other);
        let r = finish(&store, &p, "timed out", now);
        assert!(!r.ok && r.message.contains("left as"), "{}", r.message);
        // Not known to be fresh (its expiry did not move forward), so not counted as changed elsewhere: the keepalive's
        // fallback stays allowed.
        assert!(!r.changed_elsewhere);
        assert_eq!(store.get().unwrap(), other);
        // The same token, no longer marked (someone put an expiry back): changed elsewhere.
        store.set(&original);
        mark(&store, &p).unwrap();
        store.set(&original.replace("user:inference", "user:other"));
        let r = finish(&store, &p, "exit 0", now);
        assert!(!r.ok && r.changed_elsewhere, "{}", r.message);
    }

    #[test]
    fn nothing_is_marked_without_a_refresh_token_or_when_the_store_moved() {
        let now = 1_000_000_000_000;
        let store = MemStore::new(&creds("OLD", now + 1).replace(REFRESH, ""));
        assert!(prepare(&store, "claude", now).is_err());
        let store = MemStore::new(
            r#"{"claudeAiOauth":{"accessToken":"a","expiresAt":"soon","refreshToken":"r"}}"#,
        );
        assert!(
            prepare(&store, "claude", now).is_err(),
            "a non-numeric expiry"
        );
        let store = MemStore::new(&creds("OLD", now + 1));
        let p = prepare(&store, "claude", now).unwrap();
        assert!(p.pending.marker < now + 1);
        store.set(&creds("CHANGED", now + 1));
        let e = mark(&store, &p).unwrap_err();
        assert!(e.downcast_ref::<ChangedElsewhere>().is_some(), "{e:#}");
        assert!(store.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn guard_rails() {
        let h = 3_600_000;
        let min = 4 * h;
        let cd = h / 2;
        let now = 100 * h;
        // 6h left of an 8h token: not due; 3h left: due; half of the life used: due even with more than 4h left.
        assert_eq!(
            decide(
                false,
                false,
                now,
                Some(now + 6 * h),
                Some(now - 2 * h),
                min,
                None,
                cd
            ),
            Decision::NotDue { left_ms: 6 * h }
        );
        assert_eq!(
            decide(false, false, now, Some(now + 3 * h), None, min, None, cd),
            Decision::Run
        );
        assert_eq!(
            decide(
                false,
                false,
                now,
                Some(now + 5 * h),
                Some(now - 5 * h),
                min,
                None,
                cd
            ),
            Decision::Run
        );
        // Cooldown, and --force past it and the threshold, but never past a refresh in flight.
        assert_eq!(
            decide(
                false,
                false,
                now,
                Some(now + h),
                None,
                min,
                Some(now - 10 * 60_000),
                cd
            ),
            Decision::Cooldown {
                wait_ms: 20 * 60_000
            }
        );
        assert_eq!(
            decide(
                true,
                false,
                now,
                Some(now + 7 * h),
                None,
                min,
                Some(now),
                cd
            ),
            Decision::Run
        );
        assert_eq!(
            decide(true, true, now, Some(now + h), None, min, None, cd),
            Decision::Busy
        );
        assert_eq!(
            decide(false, false, now, None, None, min, None, cd),
            Decision::NoExpiry
        );
    }
}
