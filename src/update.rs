//! Self-update from GitHub releases: `agentferry update [--check] [--version <v>]` and the daemon's periodic check.
//!
//! A release carries one archive per target (`agentferry-<target>.tar.gz`), a `SHA256SUMS` file and its minisign signature
//! (`SHA256SUMS.minisig`, trusted comment `agentferry <tag> SHA256SUMS`). The updater verifies the signature against the
//! public key embedded below, the archive's SHA-256 against `SHA256SUMS`, runs the new binary's `--version`, and only then
//! renames it over the current executable, keeping the previous one as `agentferry.old` next to it.

use crate::util::{now_ms, write_json_private};
use anyhow::{Context, Result, anyhow, bail};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tracing::{info, warn};

/// The repository releases come from.
pub const REPO: &str = "ailio-technologies-inc/agentferry";
/// The minisign public key release `SHA256SUMS` files are signed with (key id E92253EAE4B70884). The secret half is never in
/// this repository.
pub const PUBLIC_KEY: &str = "RWSECLfk6lMi6SK/3wZx91fBlS5s+Kvu9A8AWgOUma/IqtrGoN4EARfp";
/// The daemon's exit status after it replaced its binary: the service manager starts the new one.
pub const EXIT_UPDATED: i32 = 75;
/// This build's version.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
pub const SUMS: &str = "SHA256SUMS";
pub const SIG: &str = "SHA256SUMS.minisig";
/// A generic browser user agent: nothing that identifies the machine or its owner.
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// The largest download accepted.
const MAX_DOWNLOAD: usize = 256 << 20;

/// Which releases count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// Releases only (the default): prereleases are skipped.
    Stable,
    /// Prereleases too.
    Prerelease,
}

impl Channel {
    pub fn parse(s: &str) -> Result<Channel> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "stable" => Ok(Channel::Stable),
            "prerelease" | "pre" | "beta" => Ok(Channel::Prerelease),
            other => bail!("AGENTFERRY_UPDATE_CHANNEL: {other:?} is not stable or prerelease"),
        }
    }
}

/// The updater's settings, from the environment.
#[derive(Debug, Clone)]
pub struct Settings {
    /// `AGENTFERRY_AUTO_UPDATE` (default on; `0` turns the daemon's check off).
    pub auto: bool,
    /// `AGENTFERRY_UPDATE_INTERVAL` (default 6h), jittered by up to a tenth either way.
    pub interval: Duration,
    /// `AGENTFERRY_UPDATE_CHANNEL`.
    pub channel: Channel,
    /// `AGENTFERRY_GITHUB_TOKEN`, only to raise the API rate limit.
    pub token: Option<String>,
    /// `AGENTFERRY_UPDATE_API` (tests): the API base URL.
    pub api: String,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

impl Settings {
    pub fn from_env() -> Result<Settings> {
        Ok(Settings {
            auto: !matches!(
                env("AGENTFERRY_AUTO_UPDATE")
                    .map(|v| v.trim().to_ascii_lowercase())
                    .as_deref(),
                Some("0" | "false" | "no" | "off")
            ),
            interval: match env("AGENTFERRY_UPDATE_INTERVAL") {
                Some(v) => parse_interval(&v).context("AGENTFERRY_UPDATE_INTERVAL")?,
                None => Duration::from_secs(6 * 3600),
            },
            channel: Channel::parse(&env("AGENTFERRY_UPDATE_CHANNEL").unwrap_or_default())?,
            token: env("AGENTFERRY_GITHUB_TOKEN"),
            api: env("AGENTFERRY_UPDATE_API")
                .unwrap_or_else(|| "https://api.github.com".into())
                .trim_end_matches('/')
                .to_string(),
        })
    }
}

/// `90`, `90s`, `30m`, `6h`, `1d`. At least a minute.
pub fn parse_interval(s: &str) -> Result<Duration> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num
        .parse()
        .with_context(|| format!("{s:?}: expected a number and s, m, h or d"))?;
    let secs = match unit.trim() {
        "" | "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86400,
        u => bail!("{s:?}: unknown unit {u:?} (s, m, h, d)"),
    };
    if secs < 60 {
        bail!("{s:?}: at least 60 seconds");
    }
    Ok(Duration::from_secs(secs))
}

/// A tag (`v0.2.0` or `0.2.0`) as a version.
pub fn parse_version(tag: &str) -> Result<Version> {
    let t = tag.trim();
    Version::parse(t.strip_prefix('v').unwrap_or(t))
        .with_context(|| format!("{tag:?} is not a semver version"))
}

/// The release target this build updates from. Linux builds take the static musl build whatever libc they were built for.
pub fn target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-musl"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        _ => None,
    }
}

/// The archive for a target.
pub fn asset_name(target: &str) -> String {
    format!("agentferry-{target}.tar.gz")
}

/// The trusted comment a release's `SHA256SUMS.minisig` must carry, binding the signature to that tag (so an older signed
/// release cannot be passed off as a newer one).
pub fn trusted_comment(tag: &str) -> String {
    format!("agentferry {tag} {SUMS}")
}

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

impl Release {
    pub fn version(&self) -> Option<Version> {
        parse_version(&self.tag_name).ok()
    }

    fn asset(&self, name: &str) -> Result<&Asset> {
        self.assets
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| anyhow!("release {} has no {name}", self.tag_name))
    }
}

/// The highest-versioned release a channel allows (drafts and non-semver tags never count).
pub fn pick_release(releases: &[Release], channel: Channel) -> Option<&Release> {
    releases
        .iter()
        .filter(|r| !r.draft)
        .filter_map(|r| r.version().map(|v| (v, r)))
        .filter(|(v, r)| channel == Channel::Prerelease || (!r.prerelease && v.pre.is_empty()))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, r)| r)
}

/// The three files an update needs from a release.
#[derive(Debug, Clone)]
pub struct Picked {
    pub tag: String,
    pub version: Version,
    pub archive: Asset,
    pub sums: Asset,
    pub sig: Asset,
}

/// The assets for `target` in `release`; an unsigned release (no `SHA256SUMS` or no signature) is refused.
pub fn select_assets(release: &Release, target: &str) -> Result<Picked> {
    let version = parse_version(&release.tag_name)?;
    Ok(Picked {
        tag: release.tag_name.clone(),
        version,
        archive: release.asset(&asset_name(target))?.clone(),
        sums: release
            .asset(SUMS)
            .context("refusing an unsigned release")?
            .clone(),
        sig: release
            .asset(SIG)
            .context("refusing an unsigned release")?
            .clone(),
    })
}

/// What to do with a candidate version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Newer than this build: apply it.
    Upgrade,
    /// Older, and asked for by `--version`: apply it.
    Downgrade,
    /// The same version, or older without `--version`.
    Skip,
}

/// Only newer versions are applied, unless `explicit` (`--version`) names an older one.
pub fn decide(current: &Version, candidate: &Version, explicit: bool) -> Decision {
    if candidate > current {
        Decision::Upgrade
    } else if candidate < current && explicit {
        Decision::Downgrade
    } else {
        Decision::Skip
    }
}

/// Verifies `sig` (a minisign signature file) over `sums` with `public_key`, and that its trusted comment names `tag`.
pub fn verify_signature(sums: &[u8], sig: &str, public_key: &str, tag: &str) -> Result<()> {
    let pk = minisign_verify::PublicKey::from_base64(public_key)
        .map_err(|e| anyhow!("the embedded public key is invalid: {e}"))?;
    let sig = minisign_verify::Signature::decode(sig)
        .map_err(|e| anyhow!("{SIG} is not a minisign signature: {e}"))?;
    pk.verify(sums, &sig, false)
        .map_err(|e| anyhow!("{SIG} does not verify against the release key: {e}"))?;
    let want = trusted_comment(tag);
    if sig.trusted_comment() != want {
        bail!(
            "{SIG} was made for {:?}, not {want:?}",
            sig.trusted_comment()
        );
    }
    Ok(())
}

/// The SHA-256 `SHA256SUMS` lists for `name` (lines of `<hex>  <name>`, or `<hex> *<name>`).
pub fn expected_sha256(sums: &str, name: &str) -> Result<String> {
    sums.lines()
        .filter_map(|l| {
            let (hash, file) = l.trim().split_once(char::is_whitespace)?;
            let file = file.trim_start();
            let file = file.strip_prefix('*').unwrap_or(file);
            (file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
                .then(|| hash.to_ascii_lowercase())
        })
        .next()
        .ok_or_else(|| anyhow!("{SUMS} does not list {name}"))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks `bytes` (the file `name`) against `SHA256SUMS`.
pub fn verify_checksum(sums: &str, name: &str, bytes: &[u8]) -> Result<()> {
    let want = expected_sha256(sums, name)?;
    let got = sha256_hex(bytes);
    if !crate::util::ct_eq(want.as_bytes(), got.as_bytes()) {
        bail!("{name}: SHA-256 {got} does not match {SUMS} ({want})");
    }
    Ok(())
}

/// Verifies the signature, then the archive's checksum; both must pass.
pub fn verify_release_files(
    tag: &str,
    archive_name: &str,
    archive: &[u8],
    sums: &[u8],
    sig: &str,
    public_key: &str,
) -> Result<()> {
    verify_signature(sums, sig, public_key, tag)?;
    let sums = std::str::from_utf8(sums).context("SHA256SUMS is not text")?;
    verify_checksum(sums, archive_name, archive)
}

/// The `agentferry` executable inside a `.tar.gz` archive.
pub fn extract_binary(archive: &[u8]) -> Result<Vec<u8>> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries().context("reading the archive")? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if entry.header().entry_type().is_file()
            && path.file_name().is_some_and(|n| n == "agentferry")
        {
            let mut bin = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bin)?;
            return Ok(bin);
        }
    }
    bail!("the archive holds no agentferry binary")
}

/// The binary to replace: this executable, symlinks resolved.
pub fn current_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("finding this binary")?;
    // On Linux, once the file was replaced, /proc/self/exe reads "<path> (deleted)".
    let exe = match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(s) => PathBuf::from(s),
        None => exe,
    };
    Ok(exe.canonicalize().unwrap_or(exe))
}

/// Raised when the binary's directory cannot be written (installed by cargo or a package manager as another user, say).
#[derive(Debug)]
pub struct NotWritable(pub PathBuf);

impl std::fmt::Display for NotWritable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is not writable by this user, so agentferry cannot update itself there; update it the way it was installed (`cargo install --git https://github.com/{REPO}`, or the install script)",
            self.0.display()
        )
    }
}

impl std::error::Error for NotWritable {}

fn dir_of(exe: &Path) -> &Path {
    exe.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Whether `exe` could be replaced (its directory takes a new file).
pub fn check_writable(exe: &Path) -> Result<()> {
    let probe = dir_of(exe).join(format!(".agentferry.probe.{:016x}", rand::random::<u64>()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            Err(NotWritable(dir_of(exe).to_path_buf()).into())
        }
        Err(e) => Err(e).with_context(|| format!("writing in {}", dir_of(exe).display())),
    }
}

/// The version an executable reports (`agentferry X.Y.Z`).
pub fn binary_version(exe: &Path) -> Result<Version> {
    // A file just written can briefly be "busy" (ETXTBSY) on Linux while another thread's fork still holds its write
    // descriptor; retry a few times.
    let mut tries = 0;
    let out = loop {
        match std::process::Command::new(exe)
            .arg("--version")
            .env_clear()
            .output()
        {
            Err(e) if e.raw_os_error() == Some(26) && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            r => break r.with_context(|| format!("running {} --version", exe.display()))?,
        }
    };
    if !out.status.success() {
        bail!("{} --version failed ({})", exe.display(), out.status);
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let v = s
        .trim()
        .strip_prefix("agentferry ")
        .ok_or_else(|| anyhow!("{} --version printed {:?}", exe.display(), s.trim()))?;
    parse_version(v)
}

/// The previous binary, kept for rollback.
pub fn old_path(exe: &Path) -> PathBuf {
    dir_of(exe).join("agentferry.old")
}

/// Replaces `exe` with `new_binary` atomically: writes it next to `exe`, checks it runs and reports `expect`, keeps the
/// current binary as `agentferry.old`, then renames the new one over `exe`.
pub fn swap(exe: &Path, new_binary: &[u8], expect: &Version) -> Result<PathBuf> {
    let dir = dir_of(exe);
    let tmp = dir.join(format!(".agentferry.new.{:016x}", rand::random::<u64>()));
    let result = (|| -> Result<PathBuf> {
        let mut f = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&tmp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(NotWritable(dir.to_path_buf()).into());
            }
            Err(e) => return Err(e).with_context(|| format!("creating {}", tmp.display())),
        };
        f.set_permissions(fs::Permissions::from_mode(0o755))?;
        f.write_all(new_binary)?;
        f.sync_all()?;
        drop(f);
        let got = binary_version(&tmp).context("the new binary does not run here")?;
        if &got != expect {
            bail!("the new binary reports {got}, expected {expect}");
        }
        let old = old_path(exe);
        if exe.exists() {
            let old_tmp = dir.join(format!(".agentferry.old.{:016x}", rand::random::<u64>()));
            if fs::hard_link(exe, &old_tmp).is_err() {
                fs::copy(exe, &old_tmp).with_context(|| format!("copying {}", exe.display()))?;
            }
            fs::rename(&old_tmp, &old).with_context(|| format!("keeping {}", old.display()))?;
        }
        fs::rename(&tmp, exe).with_context(|| format!("renaming over {}", exe.display()))?;
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(old)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Talks to the GitHub API and downloads release files.
pub struct Client {
    http: reqwest::Client,
    settings: Settings,
}

fn http_client() -> Result<reqwest::Client> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(300))
        .build()?)
}

impl Client {
    pub fn new(settings: Settings) -> Result<Client> {
        Ok(Client {
            http: http_client()?,
            settings,
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    async fn api<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}/repos/{REPO}/{path}", self.settings.api);
        let mut req = self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(t) = &self.settings.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.with_context(|| format!("GET {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            let hint = match status.as_u16() {
                403 | 429 => " (rate limited? set AGENTFERRY_GITHUB_TOKEN)",
                404 => " (no such release)",
                _ => "",
            };
            bail!("GET {url}: {status}{hint}");
        }
        let body = resp.bytes().await.with_context(|| format!("GET {url}"))?;
        serde_json::from_slice(&body).with_context(|| format!("parsing {url}"))
    }

    /// The release to consider: `version` if given, else the newest the channel allows.
    pub async fn release(&self, version: Option<&str>) -> Result<Release> {
        if let Some(v) = version {
            let v = parse_version(v)?;
            return self
                .api(&format!("releases/tags/v{v}"))
                .await
                .with_context(|| format!("no release v{v}"));
        }
        match self.settings.channel {
            Channel::Stable => self.api("releases/latest").await,
            Channel::Prerelease => {
                let all: Vec<Release> = self.api("releases?per_page=30").await?;
                pick_release(&all, Channel::Prerelease)
                    .cloned()
                    .context("no releases")
            }
        }
    }

    async fn download(&self, asset: &Asset) -> Result<Vec<u8>> {
        if asset.size as usize > MAX_DOWNLOAD {
            bail!("{} is too large ({} bytes)", asset.name, asset.size);
        }
        let resp = self
            .http
            .get(&asset.browser_download_url)
            .header("Accept", "application/octet-stream")
            .send()
            .await
            .with_context(|| format!("downloading {}", asset.name))?
            .error_for_status()
            .with_context(|| format!("downloading {}", asset.name))?;
        let bytes = resp.bytes().await?;
        if bytes.len() > MAX_DOWNLOAD {
            bail!("{} is too large", asset.name);
        }
        Ok(bytes.to_vec())
    }

    /// Downloads the archive, `SHA256SUMS` and its signature, verifies them, and returns the binary inside.
    pub async fn fetch_verified(&self, p: &Picked) -> Result<Vec<u8>> {
        let sums = self.download(&p.sums).await?;
        let sig = self.download(&p.sig).await?;
        let sig = String::from_utf8(sig).context("the signature is not text")?;
        verify_signature(&sums, &sig, PUBLIC_KEY, &p.tag)?;
        let archive = self.download(&p.archive).await?;
        let sums = std::str::from_utf8(&sums).context("SHA256SUMS is not text")?;
        verify_checksum(sums, &p.archive.name, &archive)?;
        extract_binary(&archive)
    }
}

/// What a check or update found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    UpToDate {
        latest: Version,
    },
    Available {
        latest: Version,
    },
    Updated {
        from: Version,
        to: Version,
        exe: PathBuf,
        old: PathBuf,
    },
}

/// The update state `agentferry status` shows, and `update.json` keeps across restarts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub current: String,
    #[serde(default)]
    pub latest: Option<String>,
    #[serde(default)]
    pub last_check: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub channel: Option<Channel>,
    #[serde(default)]
    pub interval_secs: Option<u64>,
}

static STATUS: Mutex<Option<UpdateStatus>> = Mutex::new(None);

/// The daemon's update state, if its updater runs.
pub fn status() -> Option<UpdateStatus> {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_status(home: &Path, f: impl FnOnce(&mut UpdateStatus)) {
    let mut g = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(Default::default);
    f(s);
    let _ = write_json_private(&home.join("update.json"), s);
}

/// Checks for (and unless `check_only`, applies) an update to `exe`.
pub async fn run(
    client: &Client,
    exe: &Path,
    version: Option<&str>,
    check_only: bool,
) -> Result<Outcome> {
    let current = parse_version(CURRENT)?;
    let target = target().context("no release builds for this platform")?;
    let release = client.release(version).await?;
    let picked = select_assets(&release, target)?;
    let decision = decide(&current, &picked.version, version.is_some());
    if decision == Decision::Skip {
        return Ok(Outcome::UpToDate {
            latest: picked.version,
        });
    }
    if check_only {
        return Ok(Outcome::Available {
            latest: picked.version,
        });
    }
    check_writable(exe)?;
    let bin = client.fetch_verified(&picked).await?;
    let old = swap(exe, &bin, &picked.version)?;
    Ok(Outcome::Updated {
        from: current,
        to: picked.version,
        exe: exe.to_path_buf(),
        old,
    })
}

/// The daemon's check: at start (after a short random delay) and every interval, jittered. Returns the version it
/// installed, when it replaced the binary (or found a newer one already on disk), so the daemon can restart into it.
/// Errors are reported and never stop the daemon.
pub async fn daemon_loop(home: PathBuf) -> Version {
    let settings = match Settings::from_env() {
        Ok(s) => s,
        Err(e) => {
            warn!("update: {e:#}; automatic updates are off");
            return std::future::pending().await;
        }
    };
    let mut persisted: UpdateStatus = fs::read(home.join("update.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    persisted.current = CURRENT.into();
    persisted.auto_update = settings.auto;
    persisted.channel = Some(settings.channel);
    persisted.interval_secs = Some(settings.interval.as_secs());
    let current = parse_version(CURRENT).ok();
    let stale = |l: &String| parse_version(l).ok() < current;
    if persisted.latest.as_ref().is_none_or(stale) {
        persisted.latest = None;
    }
    set_status(&home, |s| *s = persisted);
    if !settings.auto {
        info!("automatic updates are off (AGENTFERRY_AUTO_UPDATE=0)");
        return std::future::pending().await;
    }
    let interval = settings.interval;
    let client = match Client::new(settings) {
        Ok(c) => c,
        Err(e) => {
            warn!("update: {e:#}; automatic updates are off");
            return std::future::pending().await;
        }
    };
    tokio::time::sleep(Duration::from_secs(5 + rand::random::<u64>() % 55)).await;
    let mut reported_unwritable = false;
    loop {
        match daemon_check(&client, &home, &mut reported_unwritable).await {
            Ok(Some(v)) => return v,
            Ok(None) => {}
            Err(e) => {
                warn!("update check failed: {e:#}");
                let msg = format!("{e:#}");
                set_status(&home, |s| {
                    s.last_check = Some(now_ms());
                    s.last_error = Some(msg);
                });
            }
        }
        tokio::time::sleep(jitter(interval)).await;
    }
}

/// `d` give or take up to a tenth.
pub fn jitter(d: Duration) -> Duration {
    let tenth = (d.as_millis() / 10).max(1) as u64;
    let offset = rand::random::<u64>() % (2 * tenth);
    Duration::from_millis((d.as_millis() as u64).saturating_sub(tenth) + offset)
}

async fn daemon_check(
    client: &Client,
    home: &Path,
    reported_unwritable: &mut bool,
) -> Result<Option<Version>> {
    let current = parse_version(CURRENT)?;
    let target = target().context("no release builds for this platform")?;
    let release = client.release(None).await?;
    let picked = select_assets(&release, target)?;
    let latest = picked.version.to_string();
    set_status(home, |s| {
        s.latest = Some(latest);
        s.last_check = Some(now_ms());
        s.last_error = None;
    });
    if decide(&current, &picked.version, false) != Decision::Upgrade {
        return Ok(None);
    }
    let exe = current_exe()?;
    // Already replaced on disk (by `agentferry update`): restart into it.
    if binary_version(&exe).is_ok_and(|v| v >= picked.version) {
        info!(version = %picked.version, "a newer binary is already installed; restarting into it");
        return Ok(Some(picked.version));
    }
    if let Err(e) = check_writable(&exe) {
        if e.downcast_ref::<NotWritable>().is_some() {
            if !*reported_unwritable {
                warn!(latest = %picked.version, "update available, skipped: {e}");
                *reported_unwritable = true;
            }
            let msg = e.to_string();
            set_status(home, |s| s.last_error = Some(msg));
            return Ok(None);
        }
        return Err(e);
    }
    info!(from = %current, to = %picked.version, "updating");
    let bin = client.fetch_verified(&picked).await?;
    let old = swap(&exe, &bin, &picked.version)?;
    info!(to = %picked.version, exe = %exe.display(), previous = %old.display(), "updated; restarting");
    Ok(Some(picked.version))
}

/// Whether this process runs under the service `service install` wrote (or any launchd/systemd service).
pub fn under_service_manager() -> bool {
    env("AGENTFERRY_SERVICE").is_some()
        || env("INVOCATION_ID").is_some()
        || env("XPC_SERVICE_NAME").is_some_and(|n| n == crate::service::NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn v(s: &str) -> Version {
        parse_version(s).unwrap()
    }

    struct Key {
        pk: String,
        sk: minisign::SecretKey,
        pkk: minisign::PublicKey,
    }

    fn keypair() -> Key {
        let kp = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        Key {
            pk: kp.pk.to_base64(),
            sk: kp.sk,
            pkk: kp.pk,
        }
    }

    fn sign(k: &Key, data: &[u8], comment: &str) -> String {
        minisign::sign(Some(&k.pkk), &k.sk, Cursor::new(data), Some(comment), None)
            .unwrap()
            .into_string()
    }

    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut b = tar::Builder::new(gz);
        for (name, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, name, *data).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap()
    }

    fn release(tag: &str, pre: bool, names: &[&str]) -> Release {
        Release {
            tag_name: tag.into(),
            prerelease: pre,
            draft: false,
            assets: names
                .iter()
                .map(|n| Asset {
                    name: n.to_string(),
                    browser_download_url: format!("https://example.invalid/{tag}/{n}"),
                    size: 1,
                })
                .collect(),
        }
    }

    #[test]
    fn version_comparison() {
        assert_eq!(v("v0.2.0"), v("0.2.0"));
        assert!(parse_version("latest").is_err());
        assert_eq!(decide(&v("0.1.0"), &v("0.2.0"), false), Decision::Upgrade);
        assert_eq!(decide(&v("0.1.9"), &v("0.1.10"), false), Decision::Upgrade);
        assert_eq!(decide(&v("0.2.0"), &v("0.2.0"), false), Decision::Skip);
        assert_eq!(decide(&v("0.2.0"), &v("0.2.0"), true), Decision::Skip);
        // A downgrade only when asked for by --version.
        assert_eq!(decide(&v("0.2.0"), &v("0.1.0"), false), Decision::Skip);
        assert_eq!(decide(&v("0.2.0"), &v("0.1.0"), true), Decision::Downgrade);
        assert!(v("0.3.0-rc.1") > v("0.2.0"));
        assert!(v("0.3.0-rc.1") < v("0.3.0"));
    }

    #[test]
    fn intervals() {
        assert_eq!(parse_interval("6h").unwrap(), Duration::from_secs(21600));
        assert_eq!(parse_interval("30m").unwrap(), Duration::from_secs(1800));
        assert_eq!(parse_interval("1d").unwrap(), Duration::from_secs(86400));
        assert_eq!(parse_interval("3600").unwrap(), Duration::from_secs(3600));
        assert!(parse_interval("5s").is_err());
        assert!(parse_interval("6 weeks").is_err());
        for _ in 0..100 {
            let j = jitter(Duration::from_secs(3600));
            assert!(j >= Duration::from_secs(3240) && j < Duration::from_secs(3960));
        }
        assert_eq!(Channel::parse("").unwrap(), Channel::Stable);
        assert_eq!(Channel::parse("prerelease").unwrap(), Channel::Prerelease);
        assert!(Channel::parse("nightly").is_err());
    }

    #[test]
    fn target_and_assets() {
        let t = target().expect("tests run on a release target");
        assert!(t.ends_with("-unknown-linux-musl") || t.ends_with("-apple-darwin"));
        assert_eq!(
            asset_name("aarch64-unknown-linux-musl"),
            "agentferry-aarch64-unknown-linux-musl.tar.gz"
        );
        let all = [
            "agentferry-x86_64-unknown-linux-musl.tar.gz",
            "agentferry-aarch64-unknown-linux-musl.tar.gz",
            "agentferry-aarch64-apple-darwin.tar.gz",
            "agentferry-x86_64-apple-darwin.tar.gz",
            SUMS,
            SIG,
        ];
        let r = release("v0.2.0", false, &all);
        let p = select_assets(&r, "aarch64-apple-darwin").unwrap();
        assert_eq!(p.archive.name, "agentferry-aarch64-apple-darwin.tar.gz");
        assert_eq!(p.version, v("0.2.0"));
        assert!(select_assets(&r, "riscv64gc-unknown-linux-musl").is_err());
        // No signature, no SHA256SUMS: refused.
        let unsigned = release("v0.2.0", false, &all[..5]);
        assert!(select_assets(&unsigned, "aarch64-apple-darwin").is_err());
        let nosums = release("v0.2.0", false, &[all[2], SIG]);
        assert!(select_assets(&nosums, "aarch64-apple-darwin").is_err());

        let list = vec![
            release("v0.2.0", false, &all),
            release("v0.3.0-rc.1", true, &all),
            release("v0.1.0", false, &all),
            release("nightly", false, &all),
        ];
        assert_eq!(
            pick_release(&list, Channel::Stable).unwrap().tag_name,
            "v0.2.0"
        );
        assert_eq!(
            pick_release(&list, Channel::Prerelease).unwrap().tag_name,
            "v0.3.0-rc.1"
        );
    }

    #[test]
    fn signature_and_checksum() {
        let k = keypair();
        let archive = tar_gz(&[("agentferry-x/agentferry", b"#!/bin/sh\n")]);
        let name = "agentferry-aarch64-apple-darwin.tar.gz";
        let sums = format!(
            "{}  {name}\n{}  other.tar.gz\n",
            sha256_hex(&archive),
            "0".repeat(64)
        );
        let sig = sign(&k, sums.as_bytes(), &trusted_comment("v0.2.0"));
        verify_release_files("v0.2.0", name, &archive, sums.as_bytes(), &sig, &k.pk).unwrap();
        assert_eq!(extract_binary(&archive).unwrap(), b"#!/bin/sh\n");

        // The real key is a valid key, and does not verify a test signature.
        assert!(verify_signature(sums.as_bytes(), &sig, PUBLIC_KEY, "v0.2.0").is_err());
        // Signed by another key.
        let other = keypair();
        let bad = sign(&other, sums.as_bytes(), &trusted_comment("v0.2.0"));
        assert!(
            verify_release_files("v0.2.0", name, &archive, sums.as_bytes(), &bad, &k.pk).is_err()
        );
        // SHA256SUMS changed after signing.
        let tampered = sums.replace(&sha256_hex(&archive), &sha256_hex(b"evil"));
        assert!(
            verify_release_files("v0.2.0", name, b"evil", tampered.as_bytes(), &sig, &k.pk)
                .is_err()
        );
        // A good signature but an archive that does not match.
        let e = verify_release_files("v0.2.0", name, b"evil", sums.as_bytes(), &sig, &k.pk)
            .unwrap_err();
        assert!(e.to_string().contains("does not match"), "{e}");
        // An archive SHA256SUMS does not list.
        assert!(
            verify_release_files("v0.2.0", "x.tar.gz", &archive, sums.as_bytes(), &sig, &k.pk)
                .is_err()
        );
        // An older release's signature passed off as this one.
        let old = sign(&k, sums.as_bytes(), &trusted_comment("v0.1.0"));
        let e = verify_release_files("v0.2.0", name, &archive, sums.as_bytes(), &old, &k.pk)
            .unwrap_err();
        assert!(e.to_string().contains("v0.1.0"), "{e}");
        // Garbage in place of a signature.
        assert!(verify_signature(sums.as_bytes(), "not a signature", &k.pk, "v0.2.0").is_err());
        assert!(extract_binary(&tar_gz(&[("README.md", b"hi")])).is_err());
    }

    #[test]
    fn checksum_formats() {
        let h = "ab".repeat(32);
        assert_eq!(
            expected_sha256(&format!("{h}  a.tar.gz\n"), "a.tar.gz").unwrap(),
            h
        );
        assert_eq!(
            expected_sha256(&format!("{h} *a.tar.gz\n"), "a.tar.gz").unwrap(),
            h
        );
        assert!(expected_sha256(&format!("{h}  a.tar.gz.bak\n"), "a.tar.gz").is_err());
        assert!(expected_sha256("xyz  a.tar.gz\n", "a.tar.gz").is_err());
    }

    fn fake_binary(version: &str) -> Vec<u8> {
        format!("#!/bin/sh\necho agentferry {version}\n").into_bytes()
    }

    #[test]
    fn atomic_swap() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agentferry");
        fs::write(&exe, fake_binary("0.1.0")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        check_writable(&exe).unwrap();

        let old = swap(&exe, &fake_binary("0.2.0"), &v("0.2.0")).unwrap();
        assert_eq!(old, dir.path().join("agentferry.old"));
        assert_eq!(binary_version(&exe).unwrap(), v("0.2.0"));
        assert_eq!(binary_version(&old).unwrap(), v("0.1.0"));
        assert_eq!(
            fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o755
        );

        // A binary that reports the wrong version, or does not run, is not swapped in; nothing is left behind.
        assert!(swap(&exe, &fake_binary("0.9.9"), &v("0.3.0")).is_err());
        assert!(swap(&exe, b"\x7fELF garbage", &v("0.3.0")).is_err());
        assert_eq!(binary_version(&exe).unwrap(), v("0.2.0"));
        assert_eq!(binary_version(&old).unwrap(), v("0.1.0"));
        let mut names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["agentferry", "agentferry.old"]);
    }

    #[test]
    fn unwritable_directory_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let exe = bin.join("agentferry");
        fs::write(&exe, fake_binary("0.1.0")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o555)).unwrap();
        let probe = fs::File::create(bin.join("x"));
        if probe.is_ok() {
            // Running as root: permissions do not apply.
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let e = check_writable(&exe).unwrap_err();
        assert!(e.downcast_ref::<NotWritable>().is_some(), "{e}");
        let e = swap(&exe, &fake_binary("0.2.0"), &v("0.2.0")).unwrap_err();
        assert!(e.downcast_ref::<NotWritable>().is_some(), "{e}");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
}
