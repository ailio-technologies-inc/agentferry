//! agentferry as it runs: real daemons, in process, talking Iroh over loopback with relays and address lookup disabled. Each
//! has its own state directory and fake harness files in a temp dir; nothing touches the real ~/.claude, ~/.codex or the
//! Keychain.

use agentferry::{
    Config, Daemon,
    config::{ClaudeConfig, CodexConfig, Discovery, Relay},
    control::{self, Request},
    daemon::Freshness,
    proto::{ALPN, Msg, PROTO, read_msg, write_msg},
    util::now_ms,
};
use serde_json::{Value, json};
use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

struct Machine {
    root: PathBuf,
    label: String,
}

impl Machine {
    fn new(base: &Path, label: &str) -> Machine {
        let root = base.join(label);
        fs::create_dir_all(&root).unwrap();
        Machine {
            root,
            label: label.into(),
        }
    }

    fn cfg(&self, bind: Option<SocketAddr>) -> Config {
        Config {
            home: self.root.join("state"),
            label: self.label.clone(),
            relay: Relay::Disabled,
            discovery: Discovery {
                mdns: false,
                dns: false,
            },
            bind: Some(bind.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap())),
            claude: ClaudeConfig {
                credentials: self.claude_file(),
                keychain_service: None,
                settings: self.root.join(".claude.json"),
                bin: "/bin/false".into(),
            },
            codex: CodexConfig {
                auth: self.codex_file(),
            },
            adapters_file: self.root.join("adapters.json"),
            poll: Duration::from_millis(100),
            live_margin: Duration::from_secs(2),
            ping: Duration::from_secs(1),
            pair_ttl: Duration::from_secs(60),
            keepalive: false,
        }
    }

    fn claude_file(&self) -> PathBuf {
        self.root.join(".claude/.credentials.json")
    }

    fn codex_file(&self) -> PathBuf {
        self.root.join(".codex/auth.json")
    }

    /// What `/login` (or cswap) would leave on the source.
    fn sign_in_claude(&self, account: &str, access: &str, expires_at: i64) {
        fs::create_dir_all(self.claude_file().parent().unwrap()).unwrap();
        fs::write(
            self.claude_file(),
            json!({
                "claudeAiOauth": {
                    "accessToken": access,
                    "refreshToken": format!("FAKE-REFRESH-{account}"),
                    "refreshTokenExpiresAt": expires_at + 1_000_000,
                    "expiresAt": expires_at,
                    "scopes": ["user:inference", "user:profile"],
                    "subscriptionType": "max",
                    "accountUuid": account,
                },
                "mcpOAuth": { "srv": { "refreshToken": "FAKE-MCP-REFRESH" } }
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            self.root.join(".claude.json"),
            json!({"oauthAccount": {"accountUuid": account, "emailAddress": format!("{account}@example.com")}}).to_string(),
        )
        .unwrap();
    }

    fn claude_oauth(&self) -> Option<Value> {
        let v: Value = serde_json::from_slice(&fs::read(self.claude_file()).ok()?).ok()?;
        v.get("claudeAiOauth").cloned()
    }

    fn access_token(&self) -> Option<String> {
        self.claude_oauth()?
            .get("accessToken")?
            .as_str()
            .map(str::to_string)
    }
}

async fn eventually(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + timeout;
    while !f() {
        if tokio::time::Instant::now() > deadline {
            panic!("timed out waiting for: {what}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

const T: Duration = Duration::from_secs(15);

fn jwt(claims: Value) -> String {
    format!(
        "h.{}.s",
        data_encoding::BASE64URL_NOPAD.encode(claims.to_string().as_bytes())
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ferry_end_to_end() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("agentferry=debug")
        .with_test_writer()
        .try_init();
    let base = tempfile::Builder::new()
        .prefix("af")
        .tempdir_in("/tmp")
        .unwrap();
    let laptop = Machine::new(base.path(), "laptop");
    let vm = Machine::new(base.path(), "vm");
    let in_1h = now_ms() + 3_600_000;
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-A1", in_1h);

    let source = Daemon::start(laptop.cfg(None)).await.unwrap();
    let source_addr = source.bound_sockets()[0];
    let follower = Daemon::start(vm.cfg(None)).await.unwrap();

    // The control socket answers like the CLI expects.
    let socket = laptop.root.join("state/agentferry.sock");
    let listener = control::bind(&socket).await.unwrap();
    let serving = tokio::spawn(control::serve(source.clone(), listener));
    let status = control::request(&socket, &Request::Status, T)
        .await
        .unwrap();
    assert_eq!(status["label"], "laptop");
    assert!(
        control::bind(&socket).await.is_err(),
        "a second daemon is refused"
    );

    // Pair: the source becomes the source for claude; the follower gets the live credential.
    let ticket = source.pair(None).await.unwrap();
    assert_eq!(source.status().sources, vec!["claude"]);
    assert_eq!(follower.follow(&ticket).await.unwrap(), "laptop");
    eventually("the follower writes the live credential", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-A1")
    })
    .await;
    let written = fs::read_to_string(vm.claude_file()).unwrap();
    assert!(
        !written.contains("FAKE-REFRESH")
            && !written.contains("refreshToken")
            && !written.contains("FAKE-MCP")
    );
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &fs::metadata(vm.claude_file()).unwrap().permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);
    let s = follower.status();
    assert_eq!(s.host.as_ref().unwrap().label, "laptop");
    eventually("the source sees the follower connected", T, || {
        source
            .status()
            .followers
            .iter()
            .any(|f| f.label == "vm" && f.connected)
    })
    .await;
    assert_eq!(
        follower
            .wait_fresh("claude", Duration::from_millis(10))
            .await,
        Freshness::Fresh
    );

    // The ticket works once.
    let stranger = Machine::new(base.path(), "stranger");
    let stranger_d = Daemon::start(stranger.cfg(None)).await.unwrap();
    assert!(
        stranger_d.follow(&ticket).await.is_err(),
        "a used ticket is refused"
    );

    // Standing credentials for two accounts (one is not the current account, so it is named explicitly).
    let a = source
        .account_add("claude", "sk-ant-oat01-FAKE-STANDING-A", None, None)
        .await
        .unwrap();
    assert_eq!(a.account_id, "acct-A");
    assert_eq!(a.label, "acct-A@example.com");
    source
        .account_add(
            "claude",
            "sk-ant-oat01-FAKE-STANDING-B",
            Some("b".into()),
            Some("acct-B".into()),
        )
        .await
        .unwrap();
    eventually("the follower holds both standing accounts", T, || {
        follower.account_list(Some("claude")).len() == 2
    })
    .await;
    assert!(
        source.account_add("claude", "x", None, None).await.is_ok(),
        "re-adding replaces"
    );
    assert!(
        follower
            .account_add("claude", "x", None, None)
            .await
            .is_err(),
        "only the source holds accounts"
    );

    // Switch the source's account: the follower's file follows.
    laptop.sign_in_claude("acct-B", "FAKE-LIVE-B1", in_1h);
    eventually("the follower switches to account B", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-B1")
    })
    .await;
    assert_eq!(vm.claude_oauth().unwrap()["accountUuid"], "acct-B");

    // Codex rides the same pairing.
    fs::create_dir_all(laptop.codex_file().parent().unwrap()).unwrap();
    fs::write(
        laptop.codex_file(),
        json!({
            "OPENAI_API_KEY": null,
            "tokens": {
                "id_token": jwt(json!({"email": "c@example.com"})),
                "access_token": jwt(json!({"exp": (in_1h / 1000)})),
                "refresh_token": "FAKE-CODEX-REFRESH",
                "account_id": "acct-C"
            },
            "last_refresh": "2026-11-01T00:00:00Z"
        })
        .to_string(),
    )
    .unwrap();
    source
        .set_sources(vec!["claude".into(), "codex".into()])
        .unwrap();
    eventually("the follower writes codex's auth.json", T, || {
        vm.codex_file().exists()
    })
    .await;
    let codex: Value = serde_json::from_slice(&fs::read(vm.codex_file()).unwrap()).unwrap();
    assert_eq!(codex["tokens"]["account_id"], "acct-C");
    assert_eq!(codex["tokens"]["refresh_token"], "");

    // Back to A with a live token that expires soon; then the source goes away.
    let soon = now_ms() + 3_500;
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-A2", soon);
    eventually("the follower takes A's new live token", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-A2")
    })
    .await;
    serving.abort();
    let _ = serving.await;
    source.shutdown().await;
    drop(source);
    eventually("the follower notices the source is gone", T, || {
        follower.status().host.is_some_and(|h| !h.connected)
    })
    .await;
    assert_eq!(
        vm.access_token().as_deref(),
        Some("FAKE-LIVE-A2"),
        "the last selection is kept"
    );
    eventually(
        "the follower falls back to A's standing credential",
        T,
        || vm.access_token().as_deref() == Some("x"),
    )
    .await;
    let oauth = vm.claude_oauth().unwrap();
    assert_eq!(oauth["scopes"], json!(["user:inference"]));
    assert_eq!(oauth["accountUuid"], "acct-A");
    assert!(oauth["expiresAt"].as_i64().unwrap() > now_ms() + 300 * 24 * 3_600_000);
    let h = follower
        .status()
        .harnesses
        .into_iter()
        .find(|h| h.harness == "claude")
        .unwrap();
    assert_eq!(h.credential.as_deref(), Some("standing"));
    assert_eq!(
        follower
            .wait_fresh("claude", Duration::from_millis(10))
            .await,
        Freshness::Fresh
    );

    // The source comes back on the same address: the follower reconnects by itself and gets the current selection.
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-A3", in_1h);
    // (The old endpoint's socket is released once its tasks have wound down.)
    let mut tries = 0;
    let source = loop {
        match Daemon::start(laptop.cfg(Some(source_addr))).await {
            Ok(d) => break d,
            Err(e) if tries < 100 => {
                tries += 1;
                let _ = e;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => panic!("restarting the source: {e:#}"),
        }
    };
    eventually(
        "the follower reconnects and takes the fresh live token",
        Duration::from_secs(40),
        || vm.access_token().as_deref() == Some("FAKE-LIVE-A3"),
    )
    .await;

    // A stranger's node id is refused, with no reply, even holding the source's address.
    let ep = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .relay_mode(iroh::RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    let addr = iroh::EndpointAddr::new(source.id()).with_ip_addr(source_addr);
    let refused = tokio::time::timeout(T, async {
        let conn = ep.connect(addr, ALPN).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        write_msg(
            &mut send,
            &Msg::Hello {
                proto: PROTO,
                label: "stranger".into(),
                last_generation: Default::default(),
                accounts_version: Default::default(),
            },
        )
        .await?;
        anyhow::Ok(read_msg(&mut recv).await)
    })
    .await
    .expect("the stranger is dealt with promptly");
    match refused {
        Err(_) | Ok(Err(_)) | Ok(Ok(None)) => {}
        Ok(Ok(Some(m))) => panic!("a stranger got a reply: {m:?}"),
    }
    assert!(
        !source
            .status()
            .followers
            .iter()
            .any(|f| f.label == "stranger")
    );
    ep.close().await;

    // Removing a standing account on the source deletes it on the follower.
    source.account_remove("claude", "b").unwrap();
    eventually("the follower drops B", T, || {
        follower.account_list(Some("claude")).len() == 1
    })
    .await;

    // Unpair on the source: the follower deletes its credentials and forgets the source.
    eventually("the source sees the follower again", T, || {
        source.status().followers.iter().any(|f| f.connected)
    })
    .await;
    source.unpair("vm").unwrap();
    eventually("the follower deletes its credentials", T, || {
        !vm.claude_file().exists() && !vm.codex_file().exists()
    })
    .await;
    eventually("the follower forgets the source", T, || {
        follower.status().host.is_none()
    })
    .await;
    assert!(follower.account_list(None).is_empty());
    assert!(source.status().followers.is_empty());
    assert_eq!(
        follower
            .wait_fresh("claude", Duration::from_millis(10))
            .await,
        Freshness::NotFollowing
    );

    source.shutdown().await;
    follower.shutdown().await;
    stranger_d.shutdown().await;
}
