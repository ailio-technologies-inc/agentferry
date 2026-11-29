//! Where a harness keeps its credential, as raw text: the macOS Keychain or a file. The claude adapter reads through this,
//! and a forced refresh (`refresh.rs`) rewrites one field of it in place, so a store hands back exactly the bytes it holds
//! and writes exactly the bytes it is given.
//!
//! The Keychain item is updated natively (the Security framework's `SecItemUpdate`, with the new data and nothing else), so
//! its label, comment, access list and every other attribute stay as they are, at any size and with no secret on a command
//! line. Reading it natively needs agentferry to be on the item's access list, which an item Claude Code created through
//! `security` does not grant (and agentferry never asks: Keychain prompts are turned off for its calls), so reads then go
//! through `security`, which the item trusts. The `security` CLI is also the fallback for writes when the native call is
//! unavailable, within `security -i`'s line limit.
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
    sync::{Arc, Mutex},
};
use tracing::debug;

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

/// Why a native Keychain call did not do what was asked. Never holds the item's data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeError {
    /// No such item.
    NotFound,
    /// The item's access list does not let agentferry do this without asking, and agentferry never asks.
    Refused(String),
    /// Anything else: the native call is not usable here.
    Unavailable(String),
}

impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeError::NotFound => f.write_str("no such Keychain item"),
            NativeError::Refused(m) => write!(f, "refused by the item's access list: {m}"),
            NativeError::Unavailable(m) => f.write_str(m),
        }
    }
}

/// Native access to generic-password items: the Security framework on macOS (`SecurityFramework`), a fake in tests. It can
/// only find, read, and replace an existing item's data in place. There is no add and no delete on purpose: an item is never
/// recreated, since a new item would get a new access list (Claude Code could lose access to it, or be prompted).
pub trait NativeKeychain: Send + Sync {
    /// The items with this service: their attributes only, which needs no access.
    fn find(&self, service: &str) -> Result<Vec<ItemAttrs>, NativeError>;
    /// The data of the first item with this service.
    fn read(&self, service: &str) -> Result<Vec<u8>, NativeError>;
    /// Replaces the data of the item with this service and account, and nothing else (`SecItemUpdate` whose attributes to
    /// change are only `kSecValueData`).
    fn update_data(&self, service: &str, account: &str, data: &[u8]) -> Result<(), NativeError>;
}

/// A generic-password item in the macOS Keychain. Written natively when it can be (`native`: see the module comment), else
/// with the `security` CLI (the tool Claude Code itself uses, so the item's access list already trusts it), which is also
/// how it is read when the native read is refused.
///
/// The native write finds the item by its service (attributes only), refuses unless there is exactly one, and replaces its
/// data in place by service and account. If that update finds no item, the write is refused: agentferry never deletes and
/// recreates the item. Any other native failure falls back to the `security` CLI.
///
/// The CLI write: `security -i` reads one command from stdin, never argv (where other processes of this user could see it):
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
    /// The native Keychain, `None` to use only the `security` CLI.
    pub native: Option<Arc<dyn NativeKeychain>>,
}

/// An item's identifying attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemAttrs {
    pub account: String,
    pub label: Option<String>,
}

impl KeychainStore {
    /// The store for `service`, native on macOS when `native` is set.
    pub fn new(
        service: &str,
        security_bin: &str,
        keychain: Option<PathBuf>,
        native: bool,
    ) -> KeychainStore {
        KeychainStore {
            service: service.into(),
            security_bin: security_bin.into(),
            native: native.then(|| system_keychain(keychain.clone())).flatten(),
            keychain,
        }
    }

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

impl KeychainStore {
    /// Writes natively. `Ok(None)`: written; `Ok(Some(why))`: the native call was not usable (use the CLI); `Err`: refused,
    /// nothing changed.
    fn write_native(&self, n: &dyn NativeKeychain, text: &str) -> Result<Option<String>> {
        let items = match n.find(&self.service) {
            Ok(items) => items,
            Err(NativeError::NotFound) => vec![],
            Err(e) => return Ok(Some(e.to_string())),
        };
        let attrs = match items.as_slice() {
            [] => bail!(
                "there is no Keychain item {:?}; agentferry only updates an existing item in place and never creates one",
                self.service
            ),
            [a] => a,
            more => bail!(
                "there are {} Keychain items {:?}; agentferry updates a single one in place, so nothing was changed",
                more.len(),
                self.service
            ),
        };
        match n.update_data(&self.service, &attrs.account, text.as_bytes()) {
            Ok(()) => Ok(None),
            Err(NativeError::NotFound) => bail!(
                "the Keychain item {:?} could not be updated in place (it was not found by its service and account); \
                 agentferry does not delete and recreate it, as a new item would get a new access list and Claude Code \
                 could lose access to it or be prompted; nothing was changed",
                self.service
            ),
            Err(e) => Ok(Some(e.to_string())),
        }
    }

    fn read_cli(&self) -> Result<Option<String>> {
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

    fn write_cli(&self, text: &str) -> Result<()> {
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
        Ok(())
    }
}

/// The stored text from the item's bytes; `None` if blank.
fn item_text(bytes: Vec<u8>) -> Result<Option<String>> {
    let text = String::from_utf8(bytes).context("the Keychain item is not UTF-8")?;
    Ok((!text.trim().is_empty()).then_some(text))
}

impl CredentialStore for KeychainStore {
    fn read_raw(&self) -> Result<Option<String>> {
        if let Some(n) = &self.native {
            match n.read(&self.service) {
                Ok(bytes) => return item_text(bytes),
                Err(NativeError::NotFound) => return Ok(None),
                // Expected for an item Claude Code created through `security`: only `security` may read it unasked.
                Err(e) => {
                    debug!(error = %e, "native Keychain read not possible; reading through `security`")
                }
            }
        }
        self.read_cli()
    }

    fn write_raw(&self, text: &str) -> Result<()> {
        let fallback = match &self.native {
            Some(n) => self.write_native(&**n, text)?,
            None => Some(String::new()),
        };
        if let Some(why) = fallback {
            if !why.is_empty() {
                debug!(error = %why, "native Keychain update not possible; writing through `security -i`");
            }
            self.write_cli(text).with_context(|| {
                if why.is_empty() {
                    "writing through `security`".to_string()
                } else {
                    format!(
                        "the native Keychain update was not possible ({why}), so through `security`"
                    )
                }
            })?;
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

/// The Security framework (macOS). Every call runs with Keychain user interaction off, one at a time: a call that would need
/// a prompt fails instead (`NativeError::Refused`), so a daemon never blocks on a dialog nobody answers.
#[cfg(target_os = "macos")]
pub struct SecurityFramework {
    /// A keychain file to search instead of the default search list (tests only).
    pub keychain: Option<PathBuf>,
}

/// The platform's native Keychain, if it has one.
pub fn system_keychain(keychain: Option<PathBuf>) -> Option<Arc<dyn NativeKeychain>> {
    #[cfg(target_os = "macos")]
    return Some(Arc::new(SecurityFramework { keychain }));
    #[cfg(not(target_os = "macos"))]
    {
        let _ = keychain;
        None
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::{ItemAttrs, NativeError, NativeKeychain, SecurityFramework};
    use core_foundation::data::CFData;
    use security_framework::{
        base::Error,
        item::{
            ItemClass, ItemSearchOptions, ItemUpdateOptions, ItemUpdateValue, Limit, SearchResult,
            update_item,
        },
        os::macos::keychain::SecKeychain,
    };
    use std::sync::Mutex;

    /// Keychain user interaction is process-wide: calls are serialized so one never re-enables it under another.
    static LOCK: Mutex<()> = Mutex::new(());

    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    const ERR_SEC_AUTH_FAILED: i32 = -25293;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;

    fn map(e: Error) -> NativeError {
        match e.code() {
            ERR_SEC_ITEM_NOT_FOUND => NativeError::NotFound,
            ERR_SEC_AUTH_FAILED | ERR_SEC_INTERACTION_NOT_ALLOWED => {
                NativeError::Refused(format!("{e} ({})", e.code()))
            }
            c => NativeError::Unavailable(format!("the Security framework said: {e} ({c})")),
        }
    }

    impl SecurityFramework {
        fn query(&self, service: &str) -> Result<ItemSearchOptions, NativeError> {
            let mut q = ItemSearchOptions::new();
            q.class(ItemClass::generic_password()).service(service);
            if let Some(path) = &self.keychain {
                q.keychains(&[SecKeychain::open(path).map_err(map)?]);
            }
            Ok(q)
        }

        fn quietly<T>(f: impl FnOnce() -> Result<T, NativeError>) -> Result<T, NativeError> {
            let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let _no_ui = SecKeychain::disable_user_interaction().map_err(map)?;
            f()
        }
    }

    impl NativeKeychain for SecurityFramework {
        fn find(&self, service: &str) -> Result<Vec<ItemAttrs>, NativeError> {
            Self::quietly(|| {
                let mut q = self.query(service)?;
                q.load_attributes(true).limit(Limit::All);
                let found = q.search().map_err(map)?;
                Ok(found
                    .iter()
                    .filter_map(SearchResult::simplify_dict)
                    .filter_map(|d| {
                        Some(ItemAttrs {
                            account: d.get("acct")?.clone(),
                            label: d.get("labl").cloned(),
                        })
                    })
                    .collect())
            })
        }

        fn read(&self, service: &str) -> Result<Vec<u8>, NativeError> {
            Self::quietly(|| {
                let mut q = self.query(service)?;
                q.load_data(true).limit(1);
                match q.search().map_err(map)?.into_iter().next() {
                    Some(SearchResult::Data(d)) => Ok(d),
                    Some(_) => Err(NativeError::Unavailable(
                        "the Security framework returned no data".into(),
                    )),
                    None => Err(NativeError::NotFound),
                }
            })
        }

        fn update_data(
            &self,
            service: &str,
            account: &str,
            data: &[u8],
        ) -> Result<(), NativeError> {
            Self::quietly(|| {
                let mut q = self.query(service)?;
                q.account(account);
                let mut change = ItemUpdateOptions::new();
                change.set_value(ItemUpdateValue::Data(CFData::from_buffer(data)));
                update_item(&q, &change).map_err(map)
            })
        }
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
            native: None,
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

    /// A fake item: service, attributes, comment, data.
    type FakeItem = (String, ItemAttrs, String, Vec<u8>);

    /// A fake native Keychain: its items, and every call it got.
    #[derive(Default)]
    struct FakeNative {
        items: Mutex<Vec<FakeItem>>,
        /// Reads are refused, as for an item Claude Code created through `security`.
        refuse_reads: bool,
        /// What `update_data` answers instead of updating.
        update_fails: Option<NativeError>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeNative {
        fn with(service: &str, data: &str) -> FakeNative {
            let f = FakeNative::default();
            f.items.lock().unwrap().push((
                service.into(),
                ItemAttrs {
                    account: "someone".into(),
                    label: Some("Claude Code-credentials".into()),
                },
                "a comment".into(),
                data.as_bytes().to_vec(),
            ));
            f
        }
        fn data(&self) -> Vec<Vec<u8>> {
            self.items
                .lock()
                .unwrap()
                .iter()
                .map(|i| i.3.clone())
                .collect()
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl NativeKeychain for FakeNative {
        fn find(&self, service: &str) -> Result<Vec<ItemAttrs>, NativeError> {
            self.calls.lock().unwrap().push(format!("find {service}"));
            let items = self.items.lock().unwrap();
            let found: Vec<_> = items
                .iter()
                .filter(|i| i.0 == service)
                .map(|i| i.1.clone())
                .collect();
            if found.is_empty() {
                return Err(NativeError::NotFound);
            }
            Ok(found)
        }
        fn read(&self, service: &str) -> Result<Vec<u8>, NativeError> {
            self.calls.lock().unwrap().push(format!("read {service}"));
            if self.refuse_reads {
                return Err(NativeError::Refused("errSecAuthFailed".into()));
            }
            let items = self.items.lock().unwrap();
            let i = items.iter().find(|i| i.0 == service);
            i.map(|i| i.3.clone()).ok_or(NativeError::NotFound)
        }
        fn update_data(
            &self,
            service: &str,
            account: &str,
            data: &[u8],
        ) -> Result<(), NativeError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("update {service} {account} {}", data.len()));
            if let Some(e) = &self.update_fails {
                return Err(e.clone());
            }
            let mut items = self.items.lock().unwrap();
            let i = items
                .iter_mut()
                .find(|i| i.0 == service && i.1.account == account)
                .ok_or(NativeError::NotFound)?;
            i.3 = data.to_vec();
            Ok(())
        }
    }

    const SVC: &str = "Claude Code-credentials";

    fn store(native: Arc<FakeNative>, security_bin: &str) -> KeychainStore {
        KeychainStore {
            service: SVC.into(),
            security_bin: security_bin.into(),
            keychain: None,
            native: Some(native),
        }
    }

    /// Claude Code's credentials as on the machine where 0.4.0 failed: about 36 KB, mostly `mcpOAuth`.
    fn big_creds() -> String {
        let mcp: Vec<String> = (0..120)
            .map(|i| {
                format!(
                    r#""server-{i}": {{"accessToken": "{}", "refreshToken": "FAKE-MCP-{i}", "expiresAt": {i}}}"#,
                    "m".repeat(240)
                )
            })
            .collect();
        let t = format!(
            "{{\"claudeAiOauth\":{{\"accessToken\":\"a\",\"refreshToken\":\"r\",\"expiresAt\":1}},\n \"mcpOAuth\": {{{}}}, \"é\": \"q\\\"\\\\\"}}",
            mcp.join(",\n  ")
        );
        assert!(t.len() > 36_000, "{}", t.len());
        serde_json::from_str::<serde_json::Value>(&t).unwrap();
        t
    }

    #[test]
    fn a_big_item_is_updated_in_place_natively() {
        let fake = Arc::new(FakeNative::with(SVC, "{}"));
        // The CLI must not be used at all: a `security` that does not exist.
        let k = store(fake.clone(), "/nonexistent/security");
        let text = big_creds();
        k.write_raw(&text).unwrap();
        assert_eq!(
            fake.calls(),
            [
                format!("find {SVC}"),
                format!("update {SVC} someone {}", text.len()),
                format!("read {SVC}"),
            ],
            "found by service, updated by service and account, read back"
        );
        let items = fake.items.lock().unwrap().clone();
        assert_eq!(items.len(), 1, "never added or recreated");
        assert_eq!(items[0].1.account, "someone");
        assert_eq!(items[0].1.label.as_deref(), Some(SVC));
        assert_eq!(items[0].2, "a comment");
        assert_eq!(items[0].3, text.as_bytes());
        assert_eq!(k.read_raw().unwrap().as_deref(), Some(text.as_str()));
    }

    #[test]
    fn a_native_write_that_would_recreate_the_item_is_refused() {
        // The item is found, but the in-place update does not find it: refused, not added, no CLI fallback.
        let fake = Arc::new(FakeNative {
            update_fails: Some(NativeError::NotFound),
            ..FakeNative::with(SVC, "{}")
        });
        let k = store(fake.clone(), "/nonexistent/security");
        let e = format!("{:#}", k.write_raw(&big_creds()).unwrap_err());
        assert!(e.contains("does not delete and recreate"), "{e}");
        assert!(e.contains("nothing was changed"), "{e}");
        assert_eq!(fake.data(), [b"{}".to_vec()]);

        // No item: never created.
        let fake = Arc::new(FakeNative::default());
        let k = store(fake.clone(), "/nonexistent/security");
        let e = format!("{:#}", k.write_raw("{}").unwrap_err());
        assert!(e.contains("never creates one"), "{e}");
        assert!(fake.items.lock().unwrap().is_empty());

        // Two items with the service: which one is ambiguous, so neither.
        let fake = Arc::new(FakeNative::with(SVC, "{}"));
        fake.items.lock().unwrap().push((
            SVC.into(),
            ItemAttrs {
                account: "other".into(),
                label: None,
            },
            String::new(),
            b"{}".to_vec(),
        ));
        let k = store(fake.clone(), "/nonexistent/security");
        let e = format!("{:#}", k.write_raw("{\"a\":1}").unwrap_err());
        assert!(e.contains("there are 2 Keychain items"), "{e}");
        assert_eq!(fake.data(), [b"{}".to_vec(), b"{}".to_vec()]);
        assert!(!fake.calls().iter().any(|c| c.starts_with("update")));
    }

    #[test]
    fn a_read_back_that_differs_is_an_error() {
        // The native update "succeeds" but the item reads back as something else (another writer).
        struct Lying(FakeNative);
        impl NativeKeychain for Lying {
            fn find(&self, s: &str) -> Result<Vec<ItemAttrs>, NativeError> {
                self.0.find(s)
            }
            fn read(&self, s: &str) -> Result<Vec<u8>, NativeError> {
                self.0.read(s).map(|_| b"{\"other\":1}".to_vec())
            }
            fn update_data(&self, s: &str, a: &str, d: &[u8]) -> Result<(), NativeError> {
                self.0.update_data(s, a, d)
            }
        }
        let k = KeychainStore {
            service: SVC.into(),
            security_bin: "/nonexistent/security".into(),
            keychain: None,
            native: Some(Arc::new(Lying(FakeNative::with(SVC, "{}")))),
        };
        let e = format!("{:#}", k.write_raw("{\"a\":1}").unwrap_err());
        assert!(e.contains("did not read back as written"), "{e}");
    }

    /// A fake `security` over `<dir>/data`: `find-generic-password -s <svc>` prints attributes, with `-w` the data; `-i`
    /// takes an `add-generic-password … -X <hex>` line and stores the decoded data. Each call's first word is logged.
    fn fake_security(dir: &std::path::Path) -> String {
        let bin = dir.join("security");
        let d = dir.display();
        fs::write(
            &bin,
            format!(
                r#"#!/bin/sh
echo "$1" >> '{d}/log'
case "$1" in
  find-generic-password)
    case "$*" in
      *" -w"*) cat '{d}/data'; echo ;;
      *) printf '    "acct"<blob>="someone"\n    0x00000007 <blob>="Claude Code-credentials"\n' ;;
    esac ;;
  -i) perl -ne 'print pack("H*", $1) if / -X ([0-9a-f]+)/' > '{d}/data' ;;
  *) exit 1 ;;
esac
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        bin.display().to_string()
    }

    #[test]
    fn without_the_native_call_it_falls_back_to_security_with_the_size_guard() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("data"), "{}").unwrap();
        let log = || fs::read_to_string(dir.path().join("log")).unwrap_or_default();
        let fake = Arc::new(FakeNative {
            refuse_reads: true,
            update_fails: Some(NativeError::Unavailable("not here".into())),
            ..FakeNative::with(SVC, "{}")
        });
        let k = store(fake.clone(), &fake_security(dir.path()));
        // Reads: the native read is refused, so `security -w` is used.
        assert_eq!(k.read_raw().unwrap().as_deref(), Some("{}"));
        // A small write goes through `security -i` and reads back.
        k.write_raw(r#"{"a":1}"#).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("data")).unwrap(),
            r#"{"a":1}"#
        );
        assert!(log().contains("-i"), "{}", log());
        // A 36 KB write cannot: refused before `security -i` runs, saying why the native call was not used.
        fs::remove_file(dir.path().join("log")).unwrap();
        let e = format!("{:#}", k.write_raw(&big_creds()).unwrap_err());
        assert!(
            e.contains("native Keychain update was not possible (not here)"),
            "{e}"
        );
        assert!(e.contains("too large"), "{e}");
        assert!(!log().contains("-i"), "{}", log());
        assert_eq!(
            fs::read_to_string(dir.path().join("data")).unwrap(),
            r#"{"a":1}"#
        );
    }

    /// Against the real Keychain and a throwaway keychain file (never the login keychain), on macOS only when asked:
    /// `AGENTFERRY_TEST_KEYCHAIN=/tmp/x.keychain-db` (created with `security create-keychain -p pw <path>` and unlocked
    /// with `security unlock-keychain -p pw <path>`), then `cargo test keychain_round_trip -- --ignored`. The item is made
    /// by `security`, as Claude Code makes its own, so its access list trusts only `security`; the native update of a
    /// payload over 36 KB must leave that access list, the label and the comment exactly as they were.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let Some(path) = std::env::var_os("AGENTFERRY_TEST_KEYCHAIN") else {
            return;
        };
        let path = PathBuf::from(path);
        assert!(
            !path.to_string_lossy().contains("login.keychain"),
            "never the login keychain"
        );
        let service = "agentferry-test-credentials";
        let cli = KeychainStore {
            service: service.into(),
            security_bin: "security".into(),
            keychain: Some(path.clone()),
            native: None,
        };
        let run = |args: &[&str]| {
            Command::new("security")
                .args(args)
                .arg(&path)
                .output()
                .unwrap()
        };
        // This item's attributes and access list, from `security dump-keychain -a` (no data), less its modification time.
        let acl = || {
            let out = String::from_utf8(run(&["dump-keychain", "-a"]).stdout).unwrap();
            let item = out
                .split("keychain: ")
                .find(|i| i.contains(&format!("\"svce\"<blob>=\"{service}\"")))
                .expect("the item")
                .to_string();
            item.lines()
                .filter(|l| !l.contains("\"mdat\""))
                .collect::<Vec<_>>()
                .join("\n")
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
        assert_eq!(cli.read_raw().unwrap().as_deref(), Some("{}"));
        for text in [
            r#"{"claudeAiOauth":{"accessToken":"a","expiresAt":1}}"#.to_string(),
            "{\n \"é\": \"q\\\"\\\\\" }\n".to_string(),
            format!(r#"{{"big":"{}"}}"#, "x".repeat(3000)),
            // Too big for hex, so quoted with -w: quotes, backslashes and shell-ish characters survive.
            format!(
                r#"{{"big":"{}","q":"a\"b\\c $HOME `x` %s #c 'y'"}}"#,
                "x".repeat(3000)
            ),
        ] {
            cli.write_raw(&text).unwrap();
            assert_eq!(cli.read_raw().unwrap().as_deref(), Some(text.as_str()));
        }
        let attrs = cli.attributes().unwrap();
        assert_eq!(attrs.account, "tester");
        assert_eq!(attrs.label.as_deref(), Some("a label"), "-U kept the label");
        let out = String::from_utf8(run(&["find-generic-password", "-s", service]).stdout).unwrap();
        assert!(out.contains("\"icmt\"<blob>=\"a comment\""), "{out}");
        assert!(
            cli.write_raw(&big_creds()).is_err(),
            "too big for `security -i`"
        );

        // Natively: over 36 KB, in place.
        let before = acl();
        assert!(before.contains("/usr/bin/security"), "{before}");
        let native = KeychainStore::new(service, "security", Some(path.clone()), true);
        assert!(native.native.is_some());
        let big = big_creds();
        native.write_raw(&big).unwrap();
        assert_eq!(native.read_raw().unwrap().as_deref(), Some(big.as_str()));
        assert_eq!(cli.read_raw().unwrap().as_deref(), Some(big.as_str()));
        let edited = big.replacen("\"expiresAt\":1", "\"expiresAt\":2", 1);
        native.write_raw(&edited).unwrap();
        assert_eq!(cli.read_raw().unwrap().as_deref(), Some(edited.as_str()));
        assert_eq!(acl(), before, "attributes and access list unchanged");
        // The native read of an item only `security` is trusted with is refused without a prompt.
        assert!(matches!(
            native.native.as_ref().unwrap().read(service),
            Err(NativeError::Refused(_))
        ));
        run(&["delete-generic-password", "-s", service]);
        // No item: refused, and none is created.
        let e = format!("{:#}", native.write_raw("{}").unwrap_err());
        assert!(e.contains("never creates one"), "{e}");
        assert!(
            !run(&["find-generic-password", "-s", service])
                .status
                .success()
        );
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
