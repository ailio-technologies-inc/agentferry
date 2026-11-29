//! Where a harness keeps its credential, as raw text: the macOS Keychain (through the `security` CLI) or a file. The claude
//! adapter reads through this, and a forced refresh (`refresh.rs`) rewrites one field of it in place, so a store hands back
//! exactly the bytes it holds and writes exactly the bytes it is given.
//!
//! Nothing here logs or returns the stored text in an error: `security` echoes a failed command line (which holds the item's
//! data) on stderr, so its output is never read into a message.

use crate::util::write_atomic;
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Mutex,
};

/// A credential store holding one text item (Claude Code's credentials JSON).
pub trait CredentialStore: Send + Sync {
    /// The item's text, `None` if there is none.
    fn read_raw(&self) -> Result<Option<String>>;
    /// Replaces the item's text with `text`, keeping everything else about the item (its name, account, label, access).
    fn write_raw(&self, text: &str) -> Result<()>;
    /// For people: where the item lives (never its contents).
    fn describe(&self) -> String;
}

/// A file, written atomically (temp file + rename) with the mode it had (0600 if new).
pub struct FileStore {
    pub path: PathBuf,
}

impl CredentialStore for FileStore {
    fn read_raw(&self) -> Result<Option<String>> {
        match fs::read(&self.path) {
            Ok(b) => {
                Ok(Some(String::from_utf8(b).with_context(|| {
                    format!("{} is not UTF-8", self.path.display())
                })?))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    fn write_raw(&self, text: &str) -> Result<()> {
        let mode = fs::metadata(&self.path)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600);
        write_atomic(&self.path, text.as_bytes(), mode)
    }

    fn describe(&self) -> String {
        self.path.display().to_string()
    }
}

/// The longest line `security -i` reads (it silently splits longer ones: measured at 4096 bytes on macOS 26); a margin
/// below that.
pub const SECURITY_MAX_LINE: usize = 4000;

/// A generic-password item in the macOS Keychain, read and written with the `security` CLI (the tool Claude Code itself
/// uses, so the item's access list already trusts it).
///
/// Writing: `security -i` reads one command from stdin, never argv (where other processes of this user could see it):
/// `add-generic-password -U -a <account> -s <service> -l <label> -X <hex of the text>`. `-U` updates the existing item in
/// place; its account and service are read from the item first, so the same item is updated, and its label is passed
/// because `-U` would otherwise reset it to the service name (every other attribute and the access list are kept). If the
/// hex form does not fit in one `security -i` line, the text is passed quoted with `-w` instead (it then must have no line
/// breaks); if that does not fit either, the write is refused rather than put on a command line.
pub struct KeychainStore {
    pub service: String,
    /// The `security` binary (`security`; a fake one in tests).
    pub security_bin: String,
    /// A keychain file to use instead of the default search list (tests and manual checks only).
    pub keychain: Option<PathBuf>,
}

/// An item's identifying attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemAttrs {
    pub account: String,
    pub label: Option<String>,
}

impl KeychainStore {
    fn command(&self) -> Command {
        let mut c = Command::new(&self.security_bin);
        c.stdin(Stdio::null());
        c
    }

    fn keychain_arg(&self) -> Vec<String> {
        self.keychain
            .iter()
            .map(|k| k.display().to_string())
            .collect()
    }

    /// The item's account and label (`security find-generic-password -s <service>`, which prints attributes only).
    pub fn attributes(&self) -> Result<ItemAttrs> {
        let out = self
            .command()
            .args(["find-generic-password", "-s", &self.service])
            .args(self.keychain_arg())
            .stderr(Stdio::null())
            .output()
            .context("running `security` to read the Keychain item's attributes")?;
        if out.status.code() == Some(44) {
            bail!("there is no Keychain item {:?}", self.service);
        }
        if !out.status.success() {
            bail!(
                "reading the Keychain item {:?}'s attributes failed (exit {:?})",
                self.service,
                out.status.code()
            );
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let account = attribute(&text, "\"acct\"<blob>=")
            .flatten()
            .context("the Keychain item has no account name")?;
        let label = attribute(&text, "0x00000007 <blob>=").flatten();
        Ok(ItemAttrs { account, label })
    }

    /// The `security -i` line that writes `text`, or why there is none.
    pub fn write_line(&self, attrs: &ItemAttrs, text: &str) -> Result<String> {
        let mut head = format!(
            "add-generic-password -U -a {} -s {}",
            quote(&attrs.account),
            quote(&self.service)
        );
        if let Some(l) = &attrs.label {
            head.push_str(&format!(" -l {}", quote(l)));
        }
        let tail: String = self
            .keychain_arg()
            .iter()
            .map(|k| format!(" {}", quote(k)))
            .collect();
        let hex = format!(
            "{head} -X {}{tail}",
            data_encoding::HEXLOWER.encode(text.as_bytes())
        );
        if hex.len() <= SECURITY_MAX_LINE {
            return Ok(hex);
        }
        if !text.contains(['\n', '\r']) {
            let w = format!("{head} -w {}{tail}", quote(text));
            if w.len() <= SECURITY_MAX_LINE {
                return Ok(w);
            }
        }
        bail!(
            "the Keychain item is too large ({} bytes) to write through `security -i` without putting it on a command line",
            text.len()
        )
    }
}

impl CredentialStore for KeychainStore {
    fn read_raw(&self) -> Result<Option<String>> {
        let out = self
            .command()
            .args(["find-generic-password", "-s", &self.service, "-w"])
            .args(self.keychain_arg())
            .stderr(Stdio::piped())
            .output()
            .context("running `security` to read the Keychain")?;
        if out.status.code() == Some(44) {
            return Ok(None); // errSecItemNotFound
        }
        if !out.status.success() {
            bail!(
                "reading the Keychain item {:?} failed (exit {:?}): {}",
                self.service,
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let mut text = String::from_utf8(out.stdout).context("the Keychain item is not UTF-8")?;
        if text.ends_with('\n') {
            text.pop(); // `security -w` ends what it prints with a newline
        }
        if text.trim().is_empty() {
            return Ok(None);
        }
        // `security -w` prints data that is not plain printable ASCII (an é, a line break) as hex.
        if !text.trim_start().starts_with('{')
            && let Ok(bytes) = data_encoding::HEXLOWER_PERMISSIVE.decode(text.trim().as_bytes())
        {
            return Ok(Some(
                String::from_utf8(bytes).context("the Keychain item is not UTF-8")?,
            ));
        }
        Ok(Some(text))
    }

    fn write_raw(&self, text: &str) -> Result<()> {
        let attrs = self.attributes()?;
        let line = self.write_line(&attrs, text)?;
        let mut child = self
            .command()
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("running `security -i`")?;
        {
            let mut stdin = child.stdin.take().context("no stdin for `security -i`")?;
            stdin.write_all(line.as_bytes())?;
            stdin.write_all(b"\n")?;
        }
        let status = child.wait()?;
        if !status.success() {
            bail!(
                "writing the Keychain item {:?} failed (`security -i` exit {:?})",
                self.service,
                status.code()
            );
        }
        if self.read_raw()?.as_deref() != Some(text) {
            bail!(
                "the Keychain item {:?} did not read back as written",
                self.service
            );
        }
        Ok(())
    }

    fn describe(&self) -> String {
        format!("the Keychain item {:?}", self.service)
    }
}

/// A double-quoted `security -i` word: backslash escapes the next character (inside either kind of quotes).
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The value of one attribute line in `security find-generic-password` output: `Some(None)` for `<NULL>`, `None` if the
/// attribute is not there. Values come as `"text"` (non-printable bytes as `\ooo`) or `0xHEX  "text"`.
fn attribute(out: &str, prefix: &str) -> Option<Option<String>> {
    let line = out.lines().map(str::trim).find(|l| l.starts_with(prefix))?;
    let v = line[prefix.len()..].trim();
    if v == "<NULL>" {
        return Some(None);
    }
    if let Some(hex) = v.strip_prefix("0x") {
        let hex: String = hex.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        return Some(
            data_encoding::HEXUPPER_PERMISSIVE
                .decode(hex.as_bytes())
                .ok()
                .and_then(|b| String::from_utf8(b).ok()),
        );
    }
    let inner = v.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = vec![];
    let b = inner.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let n = b[i + 1..i + 4]
                .iter()
                .fold(0u32, |n, c| n * 8 + (c - b'0') as u32);
            bytes.push(n as u8);
            i += 4;
        } else {
            bytes.push(b[i]);
            i += 1;
        }
    }
    Some(String::from_utf8(bytes).ok())
}

/// An in-memory store, for tests: a fake Keychain.
#[derive(Default)]
pub struct MemStore {
    pub text: Mutex<Option<String>>,
    /// Every text written, in order.
    pub writes: Mutex<Vec<String>>,
}

impl MemStore {
    pub fn new(text: &str) -> MemStore {
        MemStore {
            text: Mutex::new(Some(text.to_string())),
            writes: Mutex::new(vec![]),
        }
    }

    pub fn get(&self) -> Option<String> {
        self.text.lock().unwrap().clone()
    }

    pub fn set(&self, text: &str) {
        *self.text.lock().unwrap() = Some(text.to_string());
    }
}

impl CredentialStore for MemStore {
    fn read_raw(&self) -> Result<Option<String>> {
        Ok(self.get())
    }
    fn write_raw(&self, text: &str) -> Result<()> {
        self.writes.lock().unwrap().push(text.to_string());
        self.set(text);
        Ok(())
    }
    fn describe(&self) -> String {
        "a test store".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = r#"keychain: "/Users/x/Library/Keychains/login.keychain-db"
version: 512
class: "genp"
attributes:
    0x00000007 <blob>="Claude Code-credentials"
    0x00000008 <blob>=<NULL>
    "acct"<blob>="someone"
    "cdat"<timedate>=0x32303236313132393136323335345A00  "20261129162354Z\000"
    "icmt"<blob>=<NULL>
    "svce"<blob>="Claude Code-credentials"
"#;

    #[test]
    fn attributes_are_parsed() {
        assert_eq!(
            attribute(OUT, "\"acct\"<blob>="),
            Some(Some("someone".into()))
        );
        assert_eq!(
            attribute(OUT, "0x00000007 <blob>="),
            Some(Some("Claude Code-credentials".into()))
        );
        assert_eq!(attribute(OUT, "\"icmt\"<blob>="), Some(None));
        assert_eq!(attribute(OUT, "\"gena\"<blob>="), None);
        assert_eq!(
            attribute(
                "    \"acct\"<blob>=0x6AC3A9  \"j\\303\\251\"",
                "\"acct\"<blob>="
            ),
            Some(Some("jé".into()))
        );
        assert_eq!(
            attribute("    \"acct\"<blob>=\"j\\303\\251\"", "\"acct\"<blob>="),
            Some(Some("jé".into()))
        );
    }

    #[test]
    fn the_write_line_is_hex_then_quoted_then_refused() {
        let k = KeychainStore {
            service: "Claude Code-credentials".into(),
            security_bin: "security".into(),
            keychain: None,
        };
        let attrs = ItemAttrs {
            account: "some \"one\"".into(),
            label: Some("Claude Code-credentials".into()),
        };
        let line = k.write_line(&attrs, r#"{"a":1}"#).unwrap();
        assert_eq!(
            line,
            r#"add-generic-password -U -a "some \"one\"" -s "Claude Code-credentials" -l "Claude Code-credentials" -X 7b2261223a317d"#
        );
        // Too long for hex: quoted, with backslashes and quotes escaped.
        let mid = format!(r#"{{"a":"{}\"\\"}}"#, "x".repeat(2500));
        let line = k.write_line(&attrs, &mid).unwrap();
        assert!(
            line.contains(" -w \"{\\\"a\\\":\\\"xxx"),
            "{}",
            &line[..120]
        );
        assert!(
            line.ends_with(r#"\\\"\\\\\"}""#),
            "{}",
            &line[line.len() - 20..]
        );
        // Too long either way, or a line break with no room for hex: refused.
        assert!(k.write_line(&attrs, &"x".repeat(5000)).is_err());
        assert!(
            k.write_line(&attrs, &format!("{}\n", "x".repeat(2500)))
                .is_err()
        );
    }

    /// Against the real `security` and a throwaway keychain file (never the login keychain), on macOS only when asked:
    /// `AGENTFERRY_TEST_KEYCHAIN=/tmp/x.keychain-db` (created with `security create-keychain -p pw <path>` and unlocked
    /// with `security unlock-keychain -p pw <path>`), then `cargo test keychain_round_trip -- --ignored`.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let Some(path) = std::env::var_os("AGENTFERRY_TEST_KEYCHAIN") else {
            return;
        };
        let service = "agentferry-test-credentials";
        let k = KeychainStore {
            service: service.into(),
            security_bin: "security".into(),
            keychain: Some(PathBuf::from(&path)),
        };
        let run = |args: &[&str]| {
            Command::new("security")
                .args(args)
                .arg(&path)
                .output()
                .unwrap()
        };
        run(&["delete-generic-password", "-s", service]);
        let made = run(&[
            "add-generic-password",
            "-a",
            "tester",
            "-s",
            service,
            "-l",
            "a label",
            "-j",
            "a comment",
            "-w",
            "{}",
        ]);
        assert!(made.status.success());
        assert_eq!(k.read_raw().unwrap().as_deref(), Some("{}"));
        for text in [
            r#"{"claudeAiOauth":{"accessToken":"a","expiresAt":1}}"#.to_string(),
            "{\n \"é\": \"q\\\"\\\\\" }\n".to_string(),
            format!(r#"{{"big":"{}"}}"#, "x".repeat(3000)),
            // Too big for hex, so quoted with -w: quotes, backslashes and shell-ish characters survive.
            format!(
                r#"{{"big":"{}","q":"a"b\c $HOME `x` %s #c 'y'"}}"#,
                "x".repeat(3000)
            ),
        ] {
            k.write_raw(&text).unwrap();
            assert_eq!(k.read_raw().unwrap().as_deref(), Some(text.as_str()));
        }
        let attrs = k.attributes().unwrap();
        assert_eq!(attrs.account, "tester");
        assert_eq!(attrs.label.as_deref(), Some("a label"), "-U kept the label");
        let out = String::from_utf8(run(&["find-generic-password", "-s", service]).stdout).unwrap();
        assert!(out.contains("\"icmt\"<blob>=\"a comment\""), "{out}");
        run(&["delete-generic-password", "-s", service]);
    }

    #[test]
    fn a_file_store_keeps_bytes_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileStore {
            path: dir.path().join("c.json"),
        };
        assert_eq!(s.read_raw().unwrap(), None);
        s.write_raw("{ \"a\" : 1 }\n").unwrap();
        assert_eq!(s.read_raw().unwrap().unwrap(), "{ \"a\" : 1 }\n");
        assert_eq!(
            fs::metadata(&s.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&s.path, fs::Permissions::from_mode(0o640)).unwrap();
        s.write_raw("{}").unwrap();
        assert_eq!(
            fs::metadata(&s.path).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}
