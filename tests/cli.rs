//! The binary as a user runs it: `agentferry daemon` in the background, the CLI talking to it over the control socket, and
//! the SessionStart hook. HOME and every harness path point into a temp dir (never the real ~/.claude or the Keychain).

use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_agentferry");

fn cmd(root: &Path) -> Command {
    let mut c = Command::new(BIN);
    c.current_dir(root)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", root)
        .env("AGENTFERRY_HOME", root.join("state"))
        .env(
            "AGENTFERRY_CLAUDE_CREDENTIALS",
            root.join("claude-credentials.json"),
        )
        .env("AGENTFERRY_CLAUDE_CONFIG", root.join("claude.json"))
        .env("AGENTFERRY_CODEX_AUTH", root.join("codex-auth.json"))
        .env("AGENTFERRY_RELAY", "disabled")
        .env("AGENTFERRY_DISCOVERY", "none")
        .env("AGENTFERRY_BIND", "127.0.0.1:0")
        .env("AGENTFERRY_LABEL", "cli-test")
        .env("AGENTFERRY_POLL_SECS", "1")
        .env("AGENTFERRY_CLAUDE_BIN", "/bin/false")
        .env("AGENTFERRY_AUTO_UPDATE", "0");
    c
}

fn run(root: &Path, args: &[&str]) -> Output {
    cmd(root).args(args).output().unwrap()
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(root, args);
    assert!(
        out.status.success(),
        "agentferry {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn cli_against_a_running_daemon() {
    let dir = tempfile::Builder::new()
        .prefix("afcli")
        .tempdir_in("/tmp")
        .unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("claude-credentials.json"),
        json!({"claudeAiOauth": {"accessToken": "FAKE-A", "refreshToken": "FAKE-R", "expiresAt": 4_000_000_000_000i64, "accountUuid": "acct-A"}}).to_string(),
    )
    .unwrap();

    // No daemon: commands that need one say so (exit 3); the hook stays silent and succeeds.
    let out = run(root, &["status"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not running"));
    let out = run(root, &["hook", "session-start"]);
    assert!(out.status.success() && out.stdout.is_empty());

    let _d = Daemon(
        cmd(root)
            .arg("daemon")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    while run(root, &["status"]).status.code() == Some(3) {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "daemon did not come up"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(root.join("state/agentferry.sock"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o777, 0o600);

    assert!(ok(root, &["host"]).contains("source for claude"));
    let pair = ok(root, &["pair", "--ttl", "120"]);
    assert!(pair.trim().starts_with("agentferry follow af1"), "{pair}");

    // A standing credential from stdin; the token itself is never listed.
    let mut child = cmd(root)
        .args(["account", "add", "--token", "-", "--label", "work"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"sk-ant-oat01-FAKE-CLI\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let list: Value = serde_json::from_str(&ok(root, &["account", "list", "--json"])).unwrap();
    assert_eq!(list[0]["account_id"], "acct-A");
    assert_eq!(list[0]["label"], "work");
    assert!(!list.to_string().contains("FAKE-CLI"));
    assert!(!ok(root, &["account", "list"]).contains("FAKE-CLI"));
    let out = run(
        root,
        &["account", "add", "--token", "sk-on-the-command-line"],
    );
    assert!(!out.status.success(), "a token in argv is refused");

    let status: Value = serde_json::from_str(&ok(root, &["status", "--json"])).unwrap();
    assert_eq!(status["label"], "cli-test");
    assert_eq!(status["sources"], json!(["claude"]));
    let claude = status["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "claude")
        .cloned()
        .unwrap();
    assert_eq!(claude["role"], "source");
    assert_eq!(claude["standing_accounts"], 1);
    assert!(
        !status.to_string().contains("FAKE-A"),
        "status shows no tokens"
    );
    assert!(ok(root, &["status"]).contains("source for: claude"));

    // The badge line the herdr plugin reads: state, label · time left, warning.
    let badge = ok(root, &["status", "--badge", "claude"]);
    let fields: Vec<&str> = badge.trim_end_matches('\n').split('\t').collect();
    assert_eq!(fields.len(), 3, "{badge:?}");
    assert_eq!(fields[0], "ok");
    assert!(fields[1].starts_with("acct-A · "), "{badge:?}");
    assert!(!badge.contains("FAKE"));
    assert!(ok(root, &["status", "--badge", "codex"]).starts_with("none\t"));
    let t = Instant::now();
    let v: Value = serde_json::from_str(&ok(root, &["status", "--wait", "1", "--json"])).unwrap();
    assert_eq!(v["label"], "cli-test");
    assert!(t.elapsed() < Duration::from_secs(5));

    // Remote sign-in needs a source to follow; the source side needs a follower's sign-in waiting.
    let out = run(root, &["login", "--no-wait"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("follows no source"));
    let out = run(root, &["login-code", "abc"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no follower's sign-in is waiting"));
    assert!(
        !run(root, &["remote-auth", "allow", "nobody"])
            .status
            .success()
    );
    assert!(!run(root, &["login", "--cancel"]).status.success());
    assert!(ok(root, &["status"]).contains("keepalive: off"));

    // Refresh on sync is on by default; a token with years left needs no refresh (a no-op, exit 0).
    let st = ok(root, &["status"]);
    assert!(st.contains("refresh on sync: on"), "{st}");
    let r: Value = serde_json::from_str(&ok(root, &["refresh", "--json"])).unwrap();
    assert_eq!(
        (r["ok"].as_bool(), r["ran"].as_bool()),
        (Some(true), Some(false))
    );
    assert_eq!(r["source"], "cli-test");
    assert!(ok(root, &["refresh"]).contains("not needed"));
    assert!(
        !run(root, &["refresh", "codex"]).status.success(),
        "only claude"
    );
    assert_eq!(status_refresh(root)["on_sync"], true);

    // A source is not following anything: the hook returns at once, silently.
    let t = Instant::now();
    let out = run(root, &["hook", "session-start"]);
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(t.elapsed() < Duration::from_secs(3));

    assert!(ok(root, &["account", "remove", "work"]).contains("removed"));
    assert!(!run(root, &["unpair", "nobody"]).status.success());
    assert!(ok(root, &["service", "install", "--print"]).contains("daemon"));
}

fn status_refresh(root: &Path) -> Value {
    let v: Value = serde_json::from_str(&ok(root, &["status", "--json"])).unwrap();
    v["refresh"].clone()
}

#[test]
fn plugin_manifests_are_valid() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |p: &str| -> Value {
        serde_json::from_slice(&std::fs::read(root.join(p)).unwrap()).unwrap()
    };
    let manifest = read("plugin/.claude-plugin/plugin.json");
    assert_eq!(manifest["name"], "agentferry");
    assert_eq!(
        manifest["version"],
        env!("CARGO_PKG_VERSION"),
        "plugin version tracks the crate"
    );
    let hooks = read("plugin/hooks/hooks.json");
    let hook = &hooks["hooks"]["SessionStart"][0]["hooks"][0];
    assert!(
        hook["command"]
            .as_str()
            .unwrap()
            .contains("agentferry hook session-start")
    );
    assert!(
        hook["timeout"].as_u64().unwrap() <= 10,
        "the hook never blocks a session for long"
    );
    let market = read(".claude-plugin/marketplace.json");
    assert_eq!(market["plugins"][0]["source"], "./plugin");
    let command = std::fs::read_to_string(root.join("plugin/commands/agentferry.md")).unwrap();
    assert!(command.starts_with("---\n") && command.contains("allowed-tools: Bash(agentferry *)"));
    assert!(command.contains("login"));
    assert!(command.contains("agentferry refresh"));

    // The repository root and its pi workspace are installable pi packages, with versions tied to the crate.
    for path in ["package.json", "packages/pi/package.json"] {
        let pi = read(path);
        assert_eq!(pi["version"], env!("CARGO_PKG_VERSION"), "{path}");
        assert_eq!(
            pi["peerDependencies"]["@earendil-works/pi-coding-agent"],
            "*"
        );
        let extension = pi["pi"]["extensions"][0].as_str().unwrap();
        let package_root = root.join(path).parent().unwrap().to_path_buf();
        assert!(
            package_root.join(extension).is_file(),
            "{path}: {extension}"
        );
    }

    // The herdr plugin: its version tracks the crate, and every script a command names exists.
    let herdr = std::fs::read_to_string(root.join("herdr/herdr-plugin.toml")).unwrap();
    assert!(
        herdr.contains(&format!("\nversion = \"{}\"\n", env!("CARGO_PKG_VERSION"))),
        "herdr plugin version tracks the crate"
    );
    for line in herdr
        .lines()
        .filter(|l| l.starts_with("command = [\"sh\", "))
    {
        let script = line.split('"').nth(3).unwrap();
        assert!(root.join("herdr").join(script).exists(), "{script}");
    }
}

#[test]
fn herdr_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let pipe = |args: &[&str], input: &str| -> Output {
        let mut child = cmd(dir.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    // `herdr agent list` as herdr 0.9.5 prints it.
    let agents = r#"{"id":"cli:agent:list","result":{"agents":[{"agent":"claude","agent_status":"idle","pane_id":"w1:p1"},{"agent":"pi","pane_id":"w1:p2"},{"agent":"codex","pane_id":"w2:p1"}],"type":"agent_list"}}"#;
    let out = pipe(&["herdr", "agent-panes"], agents);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "w1:p1\tclaude\nw2:p1\tcodex\n"
    );
    let machines = r#"[{"id":"m_1","label":"workbox","target":"you@workbox","session":"default","enabled":true,"selected":false}]"#;
    let out = pipe(&["herdr", "machines"], machines);
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "m_1\tworkbox\tyou@workbox\ttrue\tfalse\n"
    );
    let out = pipe(
        &["herdr", "auth-error"],
        "\u{1b}[31mAPI Error: 401 {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\"}}\u{1b}[0m · Please run /login",
    );
    assert!(out.status.success());
    assert_eq!(
        pipe(&["herdr", "auth-error"], "all good").status.code(),
        Some(1)
    );
}
