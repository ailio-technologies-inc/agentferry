//! Remote sign-in: a follower runs its harness's own sign-in (`claude auth login`, `codex login`) in a pseudo-terminal,
//! captures the sign-in URL it prints and sends it to its source, which opens it in its browser. A localhost redirect is
//! forwarded back over Iroh; a code shown by the sign-in page is relayed by `agentferry login-code` and typed into the
//! harness's prompt. Only the URL leaves the follower: the harness's output, and whatever it stores, stay there.

use crate::pty::strip_ansi;
use anyhow::{Context, Result, bail};
use portable_pty::{ChildKiller, CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
use url::Url;

/// The sign-in sites a source opens without further configuration.
pub const SIGN_IN_HOSTS: &[&str] = &[
    "claude.ai",
    "claude.com",
    "platform.claude.com",
    "console.anthropic.com",
    "auth.openai.com",
];

/// The longest output kept while looking for the URL.
const MAX_SCAN: usize = 256 * 1024;

/// One sign-in, as `status` shows it (on the follower that signs in, and on the source that serves it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginStatus {
    pub id: String,
    pub harness: String,
    /// The other machine: the source (on a follower), the follower (on a source).
    pub peer: String,
    /// `starting`, `waiting` (for the source), `opened`, `done`, `failed`, `refused`.
    pub state: String,
    /// The sign-in site (`claude.ai`), never the URL itself.
    #[serde(default)]
    pub site: Option<String>,
    /// The localhost callback port being forwarded, if the page redirects to one.
    #[serde(default)]
    pub redirect_port: Option<u16>,
    /// The page shows a code to paste back (no localhost redirect): `agentferry login-code` on the source.
    #[serde(default)]
    pub wants_code: bool,
    pub started_at: i64,
    #[serde(default)]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub message: Option<String>,
}

impl LoginStatus {
    pub fn is_over(&self) -> bool {
        matches!(self.state.as_str(), "done" | "failed" | "refused")
    }
}

/// The command that signs a harness in on this machine, when agentferry knows one.
pub fn login_command(harness: &str, claude_bin: &str, codex_bin: &str) -> Option<Vec<String>> {
    match harness {
        // Stores a full session of its own (Keychain on macOS, ~/.claude/.credentials.json on Linux).
        "claude" => Some(vec![claude_bin.into(), "auth".into(), "login".into()]),
        "codex" => Some(vec![codex_bin.into(), "login".into()]),
        _ => None,
    }
}

/// The first sign-in URL in terminal output: an `https://` URL that is not on localhost. Escape sequences are removed
/// first, so a URL printed in colour or as an OSC 8 hyperlink is found too.
pub fn find_sign_in_url(output: &str) -> Option<String> {
    let clean = strip_ansi(output);
    let mut rest = clean.as_str();
    while let Some(i) = rest.find("https://") {
        let candidate: String = rest[i..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .collect();
        let candidate = candidate
            .trim_end_matches(['.', ',', ')', ']', ';'])
            .to_string();
        rest = &rest[i + 8..];
        if let Ok(u) = Url::parse(&candidate)
            && let Some(h) = u.host_str()
            && !is_loopback_host(h)
        {
            return Some(candidate);
        }
    }
    None
}

fn is_loopback_host(h: &str) -> bool {
    matches!(h, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// The localhost port a sign-in URL redirects to (`redirect_uri=http://localhost:1455/auth/callback`), if any.
pub fn redirect_port(url: &str) -> Option<u16> {
    let u = Url::parse(url).ok()?;
    let redirect = u
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .map(|(_, v)| v.into_owned())?;
    let r = Url::parse(&redirect).ok()?;
    if r.scheme() != "http" || !is_loopback_host(r.host_str()?) {
        return None;
    }
    r.port().filter(|p| *p >= 1024)
}

/// The site a URL is on, for status and logs.
pub fn site(url: &str) -> Option<String> {
    Url::parse(url).ok()?.host_str().map(str::to_string)
}

/// Whether a source may open `url`: `https`, on a known sign-in site (or one listed in `AGENTFERRY_REMOTE_AUTH_HOSTS`).
pub fn check_url(url: &str, extra_hosts: &[String]) -> Result<()> {
    let u = Url::parse(url).context("not a URL")?;
    if u.scheme() != "https" {
        bail!("only https sign-in pages are opened");
    }
    let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
    if !u.username().is_empty() || u.password().is_some() {
        bail!("a URL with credentials in it is not opened");
    }
    if SIGN_IN_HOSTS.contains(&host.as_str()) || extra_hosts.contains(&host) {
        Ok(())
    } else {
        bail!(
            "{host} is not a known sign-in site (allow it with AGENTFERRY_REMOTE_AUTH_HOSTS on the source)"
        )
    }
}

/// Opens `url` in the browser with `bin` (`open`, `xdg-open`). The URL is one argument, never passed through a shell.
pub async fn open_in_browser(bin: &str, url: &str) -> Result<()> {
    let run = tokio::process::Command::new(bin)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(std::time::Duration::from_secs(15), run).await {
        Ok(Ok(s)) if s.success() => Ok(()),
        Ok(Ok(s)) => bail!("{bin} exited with {:?}", s.code()),
        Ok(Err(e)) => bail!("could not run {bin}: {e}"),
        Err(_) => bail!("{bin} did not return within 15s"),
    }
}

/// What a sign-in running in a pty reports.
#[derive(Debug, Clone, PartialEq)]
pub enum PtyEvent {
    /// The first sign-in URL it printed.
    Url(String),
    /// It exited.
    Exited { ok: bool, code: u32 },
}

/// A harness's sign-in running in a pty: a handle to type into it and to stop it.
pub struct PtyLogin {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

impl PtyLogin {
    /// Starts `argv` in a pty. Its output is read on a thread and never logged; the first sign-in URL in it and its exit
    /// are sent on `events`.
    pub fn spawn(argv: &[String], events: mpsc::UnboundedSender<PtyEvent>) -> Result<PtyLogin> {
        let (program, args) = argv.split_first().context("no sign-in command")?;
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 50,
                // Wide, so a long URL is never wrapped across lines.
                cols: 4000,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("opening a pseudo-terminal")?;
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(crate::util::home());
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("running {program}"))?;
        drop(pair.slave);
        let killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let master = pair.master;
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut sent_url = false;
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break, // EOF, or EIO once the program exits (Linux)
                    Ok(n) if !sent_url => {
                        seen.extend_from_slice(&buf[..n]);
                        if seen.len() > MAX_SCAN {
                            seen.drain(..seen.len() - MAX_SCAN);
                        }
                        if let Some(url) = find_sign_in_url(&String::from_utf8_lossy(&seen)) {
                            sent_url = true;
                            seen.clear();
                            let _ = events.send(PtyEvent::Url(url));
                        }
                    }
                    Ok(_) => {}
                }
            }
            let (ok, code) = match child.wait() {
                Ok(s) => (s.success(), s.exit_code()),
                Err(_) => (false, 1),
            };
            drop(master);
            let _ = events.send(PtyEvent::Exited { ok, code });
        });
        Ok(PtyLogin {
            writer: Arc::new(Mutex::new(writer)),
            killer: Mutex::new(killer),
        })
    }

    /// Types `text` and Enter into the sign-in's prompt.
    pub fn type_line(&self, text: &str) -> Result<()> {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(text.trim().as_bytes())?;
        w.write_all(b"\r")?;
        w.flush()?;
        Ok(())
    }

    /// Stops the sign-in.
    pub fn kill(&self) {
        let _ = self.killer.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
}

impl Drop for PtyLogin {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Whether text a coding agent's pane shows looks like it is blocked on its sign-in (for the herdr plugin).
pub fn looks_like_auth_error(text: &str) -> bool {
    let t = strip_ansi(text).to_ascii_lowercase();
    [
        "authentication_error",
        "oauth token has expired",
        "invalid api key",
        "please run /login",
        "run /login",
        "not logged in",
        "401 unauthorized",
        "api error: 401",
        "status 401",
        "token expired or incorrect",
        "sign in again",
        "your access token could not be refreshed",
    ]
    .iter()
    .any(|p| t.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODEX: &str = "Starting local login server on http://localhost:1455.\r\nIf your browser did not open, navigate to this URL to authenticate:\r\n\r\n\u{1b}[4mhttps://auth.openai.com/oauth/authorize?response_type=code&client_id=app_X&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&scope=openid&state=abc\u{1b}[0m\r\n";
    const CLAUDE: &str = "Browser didn't open? Use the url below to sign in (c to copy)\r\n\r\n\u{1b}]8;;https://claude.ai/oauth/authorize?code=true&client_id=x&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&state=s\u{7}https://claude.ai/oauth/authorize?code=true&client_id=x&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&state=s\u{1b}]8;;\u{7}\r\n\r\nPaste code here if prompted > ";

    #[test]
    fn finds_the_url_and_its_redirect() {
        let u = find_sign_in_url(CODEX).unwrap();
        assert!(u.starts_with("https://auth.openai.com/oauth/authorize?"));
        assert!(u.ends_with("state=abc"));
        assert_eq!(redirect_port(&u), Some(1455));
        assert_eq!(site(&u).as_deref(), Some("auth.openai.com"));

        let u = find_sign_in_url(CLAUDE).unwrap();
        assert!(u.starts_with("https://claude.ai/oauth/authorize?code=true"));
        assert_eq!(
            redirect_port(&u),
            None,
            "a code-paste flow has no localhost redirect"
        );

        assert_eq!(
            find_sign_in_url("listening on https://localhost:8443/x"),
            None
        );
        assert_eq!(find_sign_in_url("no url here"), None);
        assert_eq!(
            find_sign_in_url("see (https://claude.ai/oauth/authorize?a=1)."),
            Some("https://claude.ai/oauth/authorize?a=1".into())
        );
        assert_eq!(
            redirect_port("https://x.example/?redirect_uri=http%3A%2F%2Fevil.example%3A1455%2F"),
            None,
            "only a loopback redirect is forwarded"
        );
        assert_eq!(
            redirect_port("https://x.example/?redirect_uri=http%3A%2F%2F127.0.0.1%3A22%2F"),
            None,
            "never a privileged port"
        );
    }

    #[test]
    fn only_https_sign_in_sites_are_opened() {
        assert!(check_url("https://claude.ai/oauth/authorize?x", &[]).is_ok());
        assert!(check_url("https://auth.openai.com/oauth/authorize?x", &[]).is_ok());
        assert!(check_url("http://claude.ai/oauth", &[]).is_err());
        assert!(check_url("file:///etc/passwd", &[]).is_err());
        assert!(check_url("https://evil.example/claude.ai", &[]).is_err());
        assert!(check_url("https://claude.ai.evil.example/", &[]).is_err());
        assert!(check_url("https://u:p@claude.ai/", &[]).is_err());
        assert!(check_url("https://sso.example.com/x", &["sso.example.com".into()]).is_ok());
    }

    #[test]
    fn login_commands() {
        assert_eq!(
            login_command("claude", "claude", "codex").unwrap(),
            ["claude", "auth", "login"]
        );
        assert_eq!(
            login_command("codex", "claude", "/x/codex").unwrap(),
            ["/x/codex", "login"]
        );
        assert_eq!(login_command("pi", "claude", "codex"), None);
    }

    #[test]
    fn auth_errors() {
        assert!(looks_like_auth_error(
            "API Error: 401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\"}} · Please run /login"
        ));
        assert!(looks_like_auth_error("OAuth token has expired"));
        assert!(!looks_like_auth_error("All tests passed."));
    }

    #[tokio::test]
    async fn a_pty_sign_in_reports_its_url_and_takes_a_code() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let login = PtyLogin::spawn(
            &[
                "sh".into(),
                "-c".into(),
                "printf 'Visit \\033[1mhttps://claude.ai/oauth/authorize?code=true&state=s\\033[0m\\r\\nPaste code here > '; read c; [ \"$c\" = CODE-123 ]".into(),
            ],
            tx,
        )
        .unwrap();
        let ev = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ev,
            PtyEvent::Url("https://claude.ai/oauth/authorize?code=true&state=s".into())
        );
        login.type_line("CODE-123").unwrap();
        let ev = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev, PtyEvent::Exited { ok: true, code: 0 });
    }
}
