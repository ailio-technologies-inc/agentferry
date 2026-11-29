//! Remote sign-in across two daemons in process: a follower runs a fake harness sign-in in a pty, its source opens the page
//! with a fake browser, and the callback comes back two ways: a localhost redirect forwarded over Iroh (a codex-like
//! harness that waits for an HTTP hit on its port) and a code pasted on the source (a claude-like harness that reads it).
//! The source listens on [::1] here, because both "machines" share one loopback and the fake harness holds 127.0.0.1.

mod common;

use agentferry::{Daemon, remote_auth::LoginStatus};
use common::{Machine, T, eventually, free_port, script};
use std::{
    fs,
    io::{Read, Write},
    net::{IpAddr, Ipv6Addr, TcpStream},
    path::Path,
    time::Duration,
};

/// A codex-like sign-in: listens on `port`, prints a URL redirecting there, answers one HTTP request and records its
/// request line.
fn fake_codex(dir: &Path, port: u16) -> String {
    let record = dir.join(format!("codex-hit-{port}"));
    script(
        &dir.join(format!("codex-{port}")),
        &format!(
            r#"#!/usr/bin/env python3
import socket, sys
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", {port}))
s.listen(1)
print("Starting local login server on http://localhost:{port}.")
print("If your browser did not open, navigate to this URL to authenticate:")
print()
print("https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_FAKE&redirect_uri=http%3A%2F%2Flocalhost%3A{port}%2Fauth%2Fcallback&state=s", flush=True)
c, _ = s.accept()
req = c.recv(65536).decode()
open("{record}", "w").write(req.split("\r\n")[0])
c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 10\r\nConnection: close\r\n\r\nsigned in\n")
c.close()
print("Successfully logged in")
"#,
            record = record.display()
        ),
    )
    .display()
    .to_string()
}

/// A claude-like headless sign-in: prints a URL whose redirect is the provider's code page, then reads the code.
fn fake_claude(dir: &Path) -> String {
    let record = dir.join("claude-code");
    script(
        &dir.join("claude"),
        &format!(
            r#"#!/bin/sh
cat <<'EOF'
Browser didn't open? Use the url below to sign in (c to copy)

https://claude.ai/oauth/authorize?code=true&client_id=FAKE&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&state=s

EOF
printf 'Paste code here if prompted > '
read code
printf '%s' "$code" > '{record}'
[ "$code" = "FAKE-CODE#s" ] && echo "Login successful."
"#,
            record = record.display()
        ),
    )
    .display()
    .to_string()
}

fn login_of(d: &Daemon) -> Option<LoginStatus> {
    d.status().login
}

fn remote_of(d: &Daemon) -> Option<LoginStatus> {
    d.status().remote_login
}

/// Starts a sign-in, retrying while the session (and its feature exchange) is still coming up.
async fn start_login(d: &Daemon, harness: &str) -> LoginStatus {
    let deadline = tokio::time::Instant::now() + T;
    loop {
        match d.login(harness, false).await {
            Ok(s) => return s,
            Err(e) if tokio::time::Instant::now() < deadline => {
                let _ = e;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => panic!("login {harness}: {e:#}"),
        }
    }
}

/// An HTTP GET to `[::1]:port`, the way the source's browser would follow the redirect. Returns the whole response.
fn browser_hits(port: u16, path: &str) -> std::io::Result<String> {
    let mut c = TcpStream::connect((IpAddr::V6(Ipv6Addr::LOCALHOST), port))?;
    c.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(
        c,
        "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
    )?;
    let mut out = String::new();
    c.read_to_string(&mut out)?;
    Ok(out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_sign_in_end_to_end() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("agentferry=debug")
        .with_test_writer()
        .try_init();
    let base = tempfile::Builder::new()
        .prefix("afra")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = base.path();
    let laptop = Machine::new(dir, "laptop");
    let vm = Machine::new(dir, "vm");

    // The source's "browser" records every URL it is asked to open.
    let opened = dir.join("opened");
    let browser = script(
        &dir.join("browser"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n",
            opened.display()
        ),
    );
    let opened_urls = || -> Vec<String> {
        fs::read_to_string(&opened)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };

    let mut host_cfg = laptop.cfg(None);
    host_cfg.remote_auth.open_bin = browser.display().to_string();
    host_cfg.remote_auth.listen = vec![IpAddr::V6(Ipv6Addr::LOCALHOST)];
    host_cfg.remote_auth.timeout = Duration::from_secs(8);
    let refused_port = free_port();
    let mut vm_cfg = vm.cfg(None);
    vm_cfg.codex.bin = fake_codex(dir, refused_port);
    vm_cfg.claude.bin = fake_claude(dir);
    vm_cfg.remote_auth.timeout = Duration::from_secs(60);

    let source = Daemon::start(host_cfg).await.unwrap();
    let follower = Daemon::start(vm_cfg.clone()).await.unwrap();
    let ticket = source.pair(None).await.unwrap();
    follower.follow(&ticket).await.unwrap();
    eventually("the follower connects", T, || {
        follower.status().host.is_some_and(|h| h.connected)
    })
    .await;
    assert!(!source.status().remote_auth, "off by default");

    // 1. Off on the source: refused with a reason, and nothing is opened.
    let l = start_login(&follower, "codex").await;
    eventually("the source refuses", T, || {
        login_of(&follower).is_some_and(|s| s.id == l.id && s.state == "refused")
    })
    .await;
    let msg = login_of(&follower).unwrap().message.unwrap();
    assert!(
        msg.contains("AGENTFERRY_REMOTE_AUTH") && msg.contains("remote-auth allow vm"),
        "{msg}"
    );
    assert!(opened_urls().is_empty(), "nothing opened while it is off");

    // 2. Allowed for this follower; a localhost-redirect flow: the redirect is forwarded back to the follower.
    source.set_remote_auth("vm", true).unwrap();
    assert!(
        source
            .status()
            .followers
            .iter()
            .any(|f| f.label == "vm" && f.remote_auth)
    );
    let port = free_port();
    // (The daemon reads its config at start; a second follower daemon would need a new pairing, so the fake codex for
    // this port replaces the script the first one ran.)
    fs::copy(fake_codex(dir, port), &vm_cfg.codex.bin).unwrap();
    let l = start_login(&follower, "codex").await;
    eventually("the source opens the page and forwards the port", T, || {
        remote_of(&source).is_some_and(|s| s.id == l.id && s.state == "opened")
    })
    .await;
    let r = remote_of(&source).unwrap();
    assert_eq!(r.redirect_port, Some(port));
    assert_eq!(r.site.as_deref(), Some("auth.openai.com"));
    assert_eq!(r.peer, "vm");
    assert!(!r.wants_code);
    eventually("the follower hears it is open", T, || {
        login_of(&follower).is_some_and(|s| s.state == "opened")
    })
    .await;
    let urls = opened_urls();
    assert_eq!(urls.len(), 1);
    assert!(urls[0].starts_with("https://auth.openai.com/oauth/authorize?"));
    let reply = tokio::task::spawn_blocking(move || {
        browser_hits(port, "/auth/callback?code=FAKE-AUTH-CODE&state=s")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
    assert!(reply.ends_with("signed in\n"), "{reply}");
    assert_eq!(
        fs::read_to_string(dir.join(format!("codex-hit-{port}"))).unwrap(),
        "GET /auth/callback?code=FAKE-AUTH-CODE&state=s HTTP/1.1",
        "the harness on the follower got the browser's callback"
    );
    eventually("the sign-in ends well on both sides", T, || {
        login_of(&follower).is_some_and(|s| s.state == "done")
            && remote_of(&source).is_some_and(|s| s.state == "done")
    })
    .await;
    eventually("the forward is closed", T, || {
        browser_hits(port, "/").is_err()
    })
    .await;

    // 3. A code-paste flow: the source relays the code, the follower types it into the harness's prompt.
    let l = start_login(&follower, "claude").await;
    eventually(
        "the source opens claude's page and waits for a code",
        T,
        || remote_of(&source).is_some_and(|s| s.id == l.id && s.state == "opened" && s.wants_code),
    )
    .await;
    assert_eq!(remote_of(&source).unwrap().redirect_port, None);
    assert!(opened_urls()[1].starts_with("https://claude.ai/oauth/authorize?code=true"));
    let sent = source.login_code("FAKE-CODE#s").unwrap();
    assert_eq!(sent.peer, "vm");
    eventually(
        "the follower's harness takes the code and finishes",
        T,
        || login_of(&follower).is_some_and(|s| s.id == l.id && s.state == "done"),
    )
    .await;
    assert_eq!(
        fs::read_to_string(dir.join("claude-code")).unwrap(),
        "FAKE-CODE#s"
    );
    eventually("the source sees it done", T, || {
        remote_of(&source).is_some_and(|s| s.state == "done")
    })
    .await;
    for d in [&source, &follower] {
        let s = serde_json::to_string(&d.status()).unwrap();
        assert!(!s.contains("FAKE-CODE"), "status never shows a code: {s}");
        assert!(
            !s.contains("oauth/authorize"),
            "status shows the site, not the URL"
        );
    }
    assert!(
        source.login_code("again").is_err(),
        "no sign-in is waiting now"
    );

    // 4. One at a time, and the source closes the forward after its timeout (8 s here; 10 minutes by default), which
    //    stops the follower's harness too.
    let port = free_port();
    fs::copy(fake_codex(dir, port), &vm_cfg.codex.bin).unwrap();
    let l = start_login(&follower, "codex").await;
    assert!(
        follower.login("claude", false).await.is_err(),
        "one sign-in at a time"
    );
    eventually("the page is open", T, || {
        remote_of(&source).is_some_and(|s| s.id == l.id && s.state == "opened")
    })
    .await;
    assert_eq!(remote_of(&source).unwrap().redirect_port, Some(port));
    eventually(
        "the source times the sign-in out",
        Duration::from_secs(20),
        || remote_of(&source).is_some_and(|s| s.id == l.id && s.state == "failed"),
    )
    .await;
    assert!(
        remote_of(&source)
            .unwrap()
            .message
            .unwrap()
            .contains("timed out")
    );
    eventually("the follower's sign-in ends too", T, || {
        login_of(&follower).is_some_and(|s| s.id == l.id && s.state == "failed")
    })
    .await;
    eventually("the forward is closed", T, || {
        TcpStream::connect((IpAddr::V6(Ipv6Addr::LOCALHOST), port)).is_err()
    })
    .await;
    assert!(
        !dir.join(format!("codex-hit-{port}")).exists(),
        "nothing reached the harness"
    );

    // A link opened from a terminal on the follower goes to the source's browser too; only sign-in sites are opened.
    assert!(
        follower
            .login_url("https://evil.example/phish")
            .await
            .is_err()
    );
    let l = follower
        .login_url("https://claude.ai/oauth/authorize?code=true&state=t")
        .await
        .unwrap();
    eventually("the source opens the clicked link", T, || {
        remote_of(&source).is_some_and(|s| s.id == l.id && s.state == "opened")
    })
    .await;
    assert_eq!(opened_urls().len(), 4);
    follower.login_cancel().unwrap();
    eventually("cancelled on both sides", T, || {
        login_of(&follower).is_some_and(|s| s.state == "failed")
            && remote_of(&source).is_some_and(|s| s.is_over())
    })
    .await;

    // Taking the permission back refuses again.
    source.set_remote_auth("vm", false).unwrap();
    let l = start_login(&follower, "claude").await;
    eventually("refused again", T, || {
        login_of(&follower).is_some_and(|s| s.id == l.id && s.state == "refused")
    })
    .await;
    assert_eq!(opened_urls().len(), 4);

    source.shutdown().await;
    follower.shutdown().await;
}
