//! Small helpers: atomic 0600 writes, time, JSON pointers, JWT claims.

use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Writes `bytes` to `path` atomically: a temp file in the same directory, fsync, then rename. The file has `mode` whatever
/// the umask, and so does the result (rename keeps the temp file's mode).
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = dir.join(format!(".{name}.{:016x}.tmp", rand::random::<u64>()));
    let result = (|| -> Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Writes `value` as pretty JSON, atomically, 0600.
pub fn write_json_private(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes, 0o600)
}

/// Reads a JSON file; a missing file is `None`.
pub fn read_json_file(path: &Path) -> Result<Option<Value>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The user's home directory.
pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Expands a leading `~/`.
pub fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" {
        home()
    } else if let Some(rest) = p.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(p)
    }
}

/// Removes the value at a JSON pointer (RFC 6901), if present. Returns whether something was removed.
pub fn remove_pointer(v: &mut Value, pointer: &str) -> bool {
    let Some((parent, last)) = pointer.rsplit_once('/') else {
        return false;
    };
    let last = last.replace("~1", "/").replace("~0", "~");
    let Some(parent) = (if parent.is_empty() {
        Some(v)
    } else {
        v.pointer_mut(parent)
    }) else {
        return false;
    };
    match parent {
        Value::Object(m) => m.remove(&last).is_some(),
        Value::Array(a) => match last.parse::<usize>() {
            Ok(i) if i < a.len() => {
                a.remove(i);
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// Sets the value at a JSON pointer, creating objects on the way.
pub fn set_pointer(v: &mut Value, pointer: &str, new: Value) {
    if pointer.is_empty() {
        *v = new;
        return;
    }
    let mut cur = v;
    let parts: Vec<String> = pointer
        .trim_start_matches('/')
        .split('/')
        .map(|p| p.replace("~1", "/").replace("~0", "~"))
        .collect();
    for (i, part) in parts.iter().enumerate() {
        if !cur.is_object() {
            *cur = Value::Object(Default::default());
        }
        let map = cur.as_object_mut().expect("object");
        if i == parts.len() - 1 {
            map.insert(part.clone(), new);
            return;
        }
        cur = map.entry(part.clone()).or_insert(Value::Null);
    }
}

/// A JSON value as a string id: strings as they are, numbers in decimal.
pub fn value_as_id(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// An expiry timestamp as Unix milliseconds: numbers above 10^12 are taken as milliseconds, smaller ones as seconds.
pub fn value_as_expiry_ms(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    if n > 1e12 {
        Some(n as i64)
    } else {
        Some((n * 1000.0) as i64)
    }
}

/// The claims of a JWT, unverified (only used to read `exp` and `email` from tokens the harness itself holds).
pub fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = data_encoding::BASE64URL_NOPAD
        .decode(payload.trim_end_matches('=').as_bytes())
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// RFC 3339 UTC timestamp for Unix milliseconds, e.g. `2026-11-28T10:00:00.000Z`.
pub fn rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        tod / 3600,
        (tod / 60) % 60,
        tod % 60
    )
}

/// "in 3h 12m", "2m ago", for status output.
pub fn human_until(ms: i64, now: i64) -> String {
    let d = (ms - now) / 1000;
    let abs = d.unsigned_abs();
    let s = if abs >= 86_400 {
        format!("{}d {}h", abs / 86_400, (abs % 86_400) / 3600)
    } else if abs >= 3600 {
        format!("{}h {}m", abs / 3600, (abs % 3600) / 60)
    } else if abs >= 60 {
        format!("{}m", abs / 60)
    } else {
        format!("{abs}s")
    };
    if d >= 0 {
        format!("in {s}")
    } else {
        format!("{s} ago")
    }
}

/// "3h 58m", "12m", "expired": the time left until `ms`, for badges.
pub fn human_left(ms: i64, now: i64) -> String {
    let d = (ms - now) / 1000;
    if d <= 0 {
        return "expired".into();
    }
    let d = d as u64;
    if d >= 86_400 {
        format!("{}d {}h", d / 86_400, (d % 86_400) / 3600)
    } else if d >= 3600 {
        format!("{}h {}m", d / 3600, (d % 3600) / 60)
    } else if d >= 60 {
        format!("{}m", d / 60)
    } else {
        format!("{d}s")
    }
}

/// Constant-time byte comparison.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn atomic_write_is_0600_and_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/creds.json");
        write_atomic(&p, b"one", 0o600).unwrap();
        write_atomic(&p, b"two", 0o600).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let leftovers: Vec<_> = fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers.len(), 1, "no temp files left: {leftovers:?}");
    }

    #[test]
    fn pointers() {
        let mut v = json!({"a": {"b": 1, "c/d": 2}, "x": [1, 2]});
        assert!(remove_pointer(&mut v, "/a/b"));
        assert!(remove_pointer(&mut v, "/a/c~1d"));
        assert!(!remove_pointer(&mut v, "/a/zzz"));
        assert!(remove_pointer(&mut v, "/x/0"));
        assert_eq!(v, json!({"a": {}, "x": [2]}));
        set_pointer(&mut v, "/n/m", json!("k"));
        assert_eq!(v["n"]["m"], "k");
    }

    #[test]
    fn rfc3339_known_dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(1_798_000_000_123), "2026-12-23T04:26:40.123Z");
    }

    #[test]
    fn time_left() {
        assert_eq!(human_left(3_600_000 * 4 - 120_000, 0), "3h 58m");
        assert_eq!(human_left(90_000, 0), "1m");
        assert_eq!(human_left(0, 5), "expired");
    }

    #[test]
    fn jwt() {
        let payload =
            data_encoding::BASE64URL_NOPAD.encode(br#"{"exp":1700000000,"email":"a@example.com"}"#);
        let c = jwt_claims(&format!("x.{payload}.y")).unwrap();
        assert_eq!(c["email"], "a@example.com");
        assert_eq!(value_as_expiry_ms(&c["exp"]), Some(1_700_000_000_000));
    }
}
