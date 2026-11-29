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

    // A source is not following anything: the hook returns at once, silently.
    let t = Instant::now();
    let out = run(root, &["hook", "session-start"]);
    assert!(out.status.success() && out.stdout.is_empty());
    assert!(t.elapsed() < Duration::from_secs(3));

    assert!(ok(root, &["account", "remove", "work"]).contains("removed"));
    assert!(!run(root, &["unpair", "nobody"]).status.success());
    assert!(ok(root, &["service", "install", "--print"]).contains("daemon"));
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
}
