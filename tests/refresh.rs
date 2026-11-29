//! Refresh on sync, end to end: real daemons in process over loopback, a fake `claude` that "refreshes" (a new access
//! token, a rotated refresh token, a later expiry) only when its stored token is marked expired, and fake credential
//! stores: a temp credentials file, and a fake `security` CLI standing in for the macOS Keychain. Nothing touches the real
//! Claude Code, ~/.claude or the Keychain. Every log line and every frame a follower receives is checked for the refresh
//! token.

mod common;

use agentferry::{
    Daemon,
    config::RefreshConfig,
    proto::{ALPN, FEATURE_REFRESH, FEATURE_REMOTE_AUTH, Msg, PROTO, read_msg, write_msg},
    refresh::{self, Pending},
    ticket::Ticket,
    util::now_ms,
};
use common::{Machine, T, eventually, script};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

const H: i64 = 3_600_000;

/// Every secret the fake stores hold that must never reach a log line or the wire.
const NEVER: &[&str] = &["FAKE-REFRESH", "FAKE-MCP", "refreshToken", "mcpOAuth"];

// ---- Captured logs ------------------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Cap(Arc<Mutex<Vec<u8>>>);

impl Write for Cap {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn logs() -> Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(vec![]));
        let cap = Cap(buf.clone());
        tracing_subscriber::fmt()
            .with_env_filter("agentferry=debug")
            .with_ansi(false)
            .with_writer(move || cap.clone())
            .init();
        buf
    })
    .clone()
}

fn log_text() -> String {
    String::from_utf8_lossy(&logs().lock().unwrap()).into_owned()
}

fn assert_clean(what: &str, text: &str) {
    for s in NEVER {
        assert!(!text.contains(s), "{s} in {what}:\n{text}");
    }
}

// ---- Fakes --------------------------------------------------------------------------------------------------------------

/// A fake Claude Code. `<dir>/mode` says what it does: `refresh` (default: if the stored token is marked expired, write a
/// new one, numbered, with a rotated refresh token and 8 hours left), `slow` (the same after 2 s), `none` (exit 0 without
/// refreshing), `fail` (exit 3), `hang` (sleep 30 s). Each run's arguments go to `<dir>/runs`.
fn fake_claude(dir: &Path, creds: &Path) -> PathBuf {
    script(
        &dir.join("claude"),
        &format!(
            r#"#!/bin/sh
dir='{dir}'
creds='{creds}'
echo "$*" >> "$dir/runs"
mode=$(cat "$dir/mode" 2>/dev/null || echo refresh)
case $mode in
  slow) sleep 2 ;;
  none) exit 0 ;;
  fail) exit 3 ;;
  hang) sleep 30; exit 0 ;;
esac
now=$(date +%s)000
exp=$(tr -d '\n' < "$creds" | sed -n 's/.*"expiresAt": *\([0-9][0-9]*\).*/\1/p')
[ -n "$exp" ] && [ "$exp" -lt "$now" ] || exit 0
n=$(( $(cat "$dir/n" 2>/dev/null || echo 0) + 1 ))
echo $n > "$dir/n"
new=$(( $(date +%s) + 28800 + n ))000
printf '{{"claudeAiOauth":{{"accessToken":"FAKE-LIVE-NEW-%s","refreshToken":"FAKE-REFRESH-ROTATED-%s","expiresAt":%s,"scopes":["user:inference","user:profile"],"subscriptionType":"max","accountUuid":"acct-A"}},"mcpOAuth":{{"srv":{{"refreshToken":"FAKE-MCP-REFRESH"}}}}}}' $n $n $new > "$creds.tmp"
mv "$creds.tmp" "$creds"
"#,
            dir = dir.display(),
            creds = creds.display()
        ),
    )
}

/// A fake `security` CLI over `<dir>/kc-data`, as macOS's behaves: `find-generic-password -s <svc> -w` prints the data
/// (as hex if it is not printable ASCII), without `-w` the attributes; `-i` reads one `add-generic-password` line from
/// stdin (double quotes, backslash escapes, `-X <hex>` or `-w <text>`). Logs each call's options (never the data).
fn fake_security(dir: &Path) -> PathBuf {
    script(
        &dir.join("security"),
        &format!(
            r#"#!/usr/bin/perl
use strict; use warnings;
my $dir = '{dir}';
sub logit {{ open(my $h, '>>', "$dir/security-log") or die; print $h join(' ', @_) . "\n"; close $h }}
my @a = @ARGV;
if (@a && $a[0] eq '-i') {{
  my $line = <STDIN>; chomp $line;
  my @t;
  while ($line =~ /\G\s*(?:"((?:[^"\\]|\\.)*)"|(\S+))/gc) {{
    my $w = defined $1 ? $1 : $2; $w =~ s/\\(.)/$1/g if defined $1; push @t, $w;
  }}
  my $cmd = shift @t; my %o; my @flags;
  while (@t) {{ my $k = shift @t; push @flags, $k; next if $k eq '-U'; $o{{$k}} = shift @t; }}
  logit('-i', $cmd, @flags, 'acct=' . ($o{{'-a'}} // ''), 'svce=' . ($o{{'-s'}} // ''), 'labl=' . ($o{{'-l'}} // ''));
  exit 1 unless $cmd eq 'add-generic-password' && ($o{{'-s'}} // '') eq 'Claude Code-credentials' && ($o{{'-a'}} // '') eq 'tester';
  my $data = defined $o{{'-X'}} ? pack('H*', $o{{'-X'}}) : $o{{'-w'}};
  open(my $h, '>', "$dir/kc-data.tmp") or die; print $h $data; close $h;
  rename("$dir/kc-data.tmp", "$dir/kc-data") or die;
  exit 0;
}}
my $cmd = shift @a; my %o; my $w = 0;
while (@a) {{ my $k = shift @a; if ($k eq '-w') {{ $w = 1; next }} $o{{$k}} = shift @a; }}
logit($cmd, $w ? '-w' : '(attributes)');
exit 44 unless ($o{{'-s'}} // '') eq 'Claude Code-credentials' && -e "$dir/kc-data";
if ($w) {{
  open(my $h, '<', "$dir/kc-data") or die; local $/; my $d = <$h>; close $h;
  if ($d =~ /^[\x20-\x7e]*$/) {{ print "$d\n" }} else {{ print unpack('H*', $d) . "\n" }}
  exit 0;
}}
print qq{{keychain: "$dir/fake.keychain-db"\nclass: "genp"\nattributes:\n    0x00000007 <blob>="Claude Code-credentials"\n    "acct"<blob>="tester"\n    "svce"<blob>="Claude Code-credentials"\n}};
exit 0;
"#,
            dir = dir.display()
        ),
    )
}

fn set_mode(dir: &Path, mode: &str) {
    fs::write(dir.join("mode"), mode).unwrap();
}

fn runs(dir: &Path) -> usize {
    fs::read_to_string(dir.join("runs"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn refresh_on() -> RefreshConfig {
    RefreshConfig {
        on_sync: true,
        timeout: Duration::from_secs(20),
        ..RefreshConfig::default()
    }
}

fn base() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("afrf")
        .tempdir_in("/tmp")
        .unwrap()
}

fn source_expiry(d: &Daemon) -> Option<i64> {
    d.status()
        .harnesses
        .into_iter()
        .find(|h| h.harness == "claude" && h.role == "source")
        .and_then(|h| h.expires_at)
}

fn vm_expiry(vm: &Machine) -> Option<i64> {
    vm.claude_oauth()?.get("expiresAt")?.as_i64()
}

// ---- Tests --------------------------------------------------------------------------------------------------------------

/// The file store (Linux): a follower connecting while the token is due gets a fresh one; `refresh` from the follower is
/// a no-op while not due, runs with --force, is refused within the cooldown, and never runs twice at once; the follower
/// never sees the token marked expired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_on_sync_with_a_credentials_file() {
    logs();
    let base = base();
    let laptop = Machine::new(base.path(), "laptop");
    let vm = Machine::new(base.path(), "vm");
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-OLD", now_ms() + H); // 1h left: due (less than 4h)
    let fake = fake_claude(&laptop.root, &laptop.claude_file());
    let mut cfg = laptop.cfg(None);
    cfg.claude.bin = fake.display().to_string();
    cfg.refresh = refresh_on();
    let source = Daemon::start(cfg).await.unwrap();
    let follower = Daemon::start(vm.cfg(None)).await.unwrap();
    let ticket = source.pair(None).await.unwrap();
    eventually("the source publishes", T, || {
        source_expiry(&source).is_some()
    })
    .await;
    assert_eq!(runs(&laptop.root), 0, "no follower yet: nothing runs");

    // (a) The follower connects: the source's Claude Code refreshes and the follower gets the fresh token.
    follower.follow(&ticket).await.unwrap();
    eventually("the follower gets the refreshed token", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-NEW-1")
    })
    .await;
    assert!(vm_expiry(&vm).unwrap() > now_ms() + 7 * H);
    assert_eq!(
        fs::read_to_string(laptop.root.join("runs")).unwrap(),
        "-p Reply with OK.\n"
    );
    let st = source.status().refresh.unwrap();
    let last = st.last.unwrap();
    assert!(st.on_sync && !st.running);
    assert!(last.ok, "{last:?}");
    assert_eq!(last.trigger, "follower vm connected");
    assert!(last.expires_at.unwrap() > now_ms() + 7 * H);
    assert!(last.previous_expires_at.unwrap() < now_ms() + H + 1);
    let source_file = fs::read_to_string(laptop.claude_file()).unwrap();
    assert!(
        source_file.contains("FAKE-REFRESH-ROTATED-1"),
        "left as Claude Code wrote it"
    );

    // (b) Not due any more (8h left, just issued): a no-op, unless forced.
    let r = follower.refresh("claude", false).await.unwrap();
    assert!(r.ok && !r.ran, "{r:?}");
    assert!(r.message.contains("not needed"), "{}", r.message);
    let r = follower.refresh("claude", true).await.unwrap();
    assert!(r.ok && r.ran, "{r:?}");
    assert_eq!(r.source.as_deref(), Some("laptop"));
    assert_eq!(
        vm.access_token().as_deref(),
        Some("FAKE-LIVE-NEW-2"),
        "written here before `refresh` returns"
    );
    assert_eq!(runs(&laptop.root), 2);
    assert_eq!(
        follower.status().refresh.unwrap().last.unwrap().trigger,
        "asked laptop"
    );

    // Cooldown: the token is due again (someone signed in with 1h left), but the last attempt was seconds ago.
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-OLD2", now_ms() + H);
    eventually("the source publishes the 1h token", T, || {
        source_expiry(&source).is_some_and(|e| e < now_ms() + 2 * H)
    })
    .await;
    let r = follower.refresh("claude", false).await.unwrap();
    assert!(!r.ok && !r.ran, "{r:?}");
    assert!(r.message.contains("next can run"), "{}", r.message);
    assert_eq!(runs(&laptop.root), 2, "the cooldown held");

    // Lock: one forced refresh at a time; the source never publishes the marked token meanwhile.
    set_mode(&laptop.root, "slow");
    let s2 = source.clone();
    let first = tokio::spawn(async move { s2.refresh("claude", true).await });
    eventually("the refresh is running", T, || {
        source.status().refresh.is_some_and(|r| r.running)
    })
    .await;
    let busy = follower.refresh("claude", true).await.unwrap();
    assert!(
        !busy.ok && !busy.ran && busy.message.contains("already running"),
        "{busy:?}"
    );
    let busy = source.refresh("claude", true).await.unwrap();
    assert!(
        !busy.ok && busy.message.contains("already running"),
        "{busy:?}"
    );
    while source.status().refresh.is_some_and(|r| r.running) {
        assert!(
            source_expiry(&source).is_some_and(|e| e > now_ms()),
            "published a marked token"
        );
        assert!(
            vm_expiry(&vm).is_some_and(|e| e > now_ms()),
            "the follower got a marked token"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r = first.await.unwrap().unwrap();
    assert!(r.ok && r.ran, "{r:?}");
    assert_eq!(runs(&laptop.root), 3, "the busy ones never ran Claude Code");
    eventually("the follower gets the third token", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-NEW-3")
    })
    .await;
    assert_eq!(source.status().refresh.unwrap().last.unwrap().attempts, 3);

    assert_clean(
        "the follower's credentials",
        &fs::read_to_string(vm.claude_file()).unwrap(),
    );
    assert_clean(
        "the follower's state",
        &fs::read_to_string(vm.root.join("state/state.json")).unwrap(),
    );
    assert_clean("the logs", &log_text());
    source.shutdown().await;
    follower.shutdown().await;
}

/// The Keychain path (through a fake `security`): a Claude Code that does not refresh (exits 0, fails, or hangs past the
/// timeout) leaves the item byte for byte as it was, and the failure shows in status; one that does is published. Every
/// write is one `security -i` line updating the same item (account, service and label kept), with the data as hex.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refresh_that_does_not_happen_is_undone_in_the_keychain() {
    logs();
    let base = base();
    let laptop = Machine::new(base.path(), "laptop");
    let vm = Machine::new(base.path(), "vm");
    let kc = laptop.root.join("kc-data");
    // Pretty-printed with odd spacing, as no serializer here would write it: the restore must give back these bytes.
    let original_exp = now_ms() + H;
    let original = format!(
        "{{\n  \"claudeAiOauth\" : {{\"accessToken\": \"FAKE-LIVE-KC\", \"refreshToken\":\"FAKE-REFRESH-KC\",\n   \"expiresAt\":   {original_exp}, \"scopes\": [\"user:inference\"], \"subscriptionType\": \"max\", \"accountUuid\": \"acct-A\"}},\n  \"mcpOAuth\": {{\"s\": {{\"refreshToken\": \"FAKE-MCP-KC\", \"expiresAt\": 1}}}}\n}}\n"
    );
    fs::write(&kc, &original).unwrap();
    let fake = fake_claude(&laptop.root, &kc);
    let security = fake_security(&laptop.root);
    let mut cfg = laptop.cfg(None);
    cfg.claude.keychain_service = Some("Claude Code-credentials".into());
    cfg.claude.security_bin = security.display().to_string();
    cfg.claude.bin = fake.display().to_string();
    cfg.refresh = RefreshConfig {
        timeout: Duration::from_secs(3),
        ..refresh_on()
    };
    set_mode(&laptop.root, "none");
    let source = Daemon::start(cfg).await.unwrap();
    let follower = Daemon::start(vm.cfg(None)).await.unwrap();
    let ticket = source.pair(None).await.unwrap();
    eventually("the source reads the Keychain", T, || {
        source_expiry(&source) == Some(original_exp)
    })
    .await;
    follower.follow(&ticket).await.unwrap();

    // The connect triggers a refresh that does not happen: restored, reported, and the follower keeps the token as it was.
    eventually("the failed attempt is recorded", T, || {
        source.status().refresh.and_then(|r| r.last).is_some()
    })
    .await;
    let last = source.status().refresh.unwrap().last.unwrap();
    assert!(!last.ok, "{last:?}");
    assert!(
        last.message.contains("did not refresh") && last.message.contains("restored"),
        "{}",
        last.message
    );
    assert_eq!(fs::read_to_string(&kc).unwrap(), original, "byte for byte");
    eventually("the follower has the token", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-KC")
    })
    .await;
    assert_eq!(
        vm_expiry(&vm),
        Some(original_exp),
        "never the marked expiry"
    );
    let log = fs::read_to_string(laptop.root.join("security-log")).unwrap();
    let writes: Vec<&str> = log.lines().filter(|l| l.starts_with("-i")).collect();
    assert_eq!(writes.len(), 2, "mark, restore:\n{log}");
    for w in writes {
        assert_eq!(
            w,
            "-i add-generic-password -U -a -s -l -X acct=tester svce=Claude Code-credentials labl=Claude Code-credentials"
        );
    }

    // Claude Code fails, or hangs past the timeout: the same.
    for (mode, says) in [("fail", "exit 3"), ("hang", "timed out")] {
        set_mode(&laptop.root, mode);
        let r = follower.refresh("claude", true).await.unwrap();
        assert!(!r.ok && r.ran, "{r:?}");
        assert!(
            r.message.contains(says) && r.message.contains("restored"),
            "{}",
            r.message
        );
        assert_eq!(
            fs::read_to_string(&kc).unwrap(),
            original,
            "{mode}: byte for byte"
        );
        let st = source.status().refresh.unwrap();
        assert!(!st.running && !st.last.unwrap().ok);
    }
    assert_eq!(vm.access_token().as_deref(), Some("FAKE-LIVE-KC"));

    // And one that refreshes: through the Keychain to the follower.
    set_mode(&laptop.root, "refresh");
    let r = follower.refresh("claude", true).await.unwrap();
    assert!(r.ok && r.ran, "{r:?}");
    assert_eq!(r.previous_expires_at, Some(original_exp));
    assert_eq!(vm.access_token().as_deref(), Some("FAKE-LIVE-NEW-1"));
    assert!(
        fs::read_to_string(&kc)
            .unwrap()
            .contains("FAKE-REFRESH-ROTATED-1")
    );

    assert_clean(
        "the follower's credentials",
        &fs::read_to_string(vm.claude_file()).unwrap(),
    );
    assert_clean("the logs", &log_text());
    source.shutdown().await;
    follower.shutdown().await;
}

/// What a follower receives on the wire, frame by frame, as a bare Iroh endpoint speaking the protocol: the connect-time
/// refresh, a `RefreshRequest` answered by a `RefreshResult` and the fresh `Selection`, and no refresh token anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_wire_never_carries_the_refresh_token() {
    logs();
    let base = base();
    let laptop = Machine::new(base.path(), "laptop");
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-OLD", now_ms() + H);
    let fake = fake_claude(&laptop.root, &laptop.claude_file());
    let mut cfg = laptop.cfg(None);
    cfg.claude.bin = fake.display().to_string();
    cfg.refresh = refresh_on();
    let source = Daemon::start(cfg).await.unwrap();
    let ticket = Ticket::decode(&source.pair(None).await.unwrap()).unwrap();

    let ep = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
        .relay_mode(iroh::RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap();
    // Pair, then open a session.
    let conn = ep.connect(ticket.addr.clone(), ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_msg(
        &mut send,
        &Msg::Pair {
            proto: PROTO,
            secret: ticket.secret.clone(),
            label: "raw".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read_msg(&mut recv).await.unwrap(),
        Some(Msg::Paired { .. })
    ));
    conn.close(0u32.into(), b"");
    let conn = ep.connect(ticket.addr.clone(), ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_msg(
        &mut send,
        &Msg::Hello {
            proto: PROTO,
            label: "raw".into(),
            last_generation: Default::default(),
            accounts_version: Default::default(),
            features: vec![FEATURE_REMOTE_AUTH.into(), FEATURE_REFRESH.into()],
        },
    )
    .await
    .unwrap();
    let mut wire: Vec<String> = vec![];
    // Reads frames (answering pings) until `done` says so.
    async fn pump(
        recv: &mut iroh::endpoint::RecvStream,
        send: &mut iroh::endpoint::SendStream,
        wire: &mut Vec<String>,
        mut done: impl FnMut(&Msg) -> bool,
    ) -> Msg {
        tokio::time::timeout(T, async {
            loop {
                let m = read_msg(recv)
                    .await
                    .unwrap()
                    .expect("the source closed the session");
                wire.push(serde_json::to_string(&m).unwrap());
                if let Msg::Ping { nonce } = m {
                    write_msg(send, &Msg::Pong { nonce }).await.unwrap();
                }
                if done(&m) {
                    return m;
                }
            }
        })
        .await
        .expect("timed out reading frames")
    }
    let token = |m: &Msg| match m {
        Msg::Selection(s) => s
            .live
            .as_ref()
            .and_then(|l| l.credential["accessToken"].as_str().map(str::to_string)),
        _ => None,
    };
    let f = pump(&mut recv, &mut send, &mut wire, |m| {
        matches!(m, Msg::Features { .. })
    })
    .await;
    assert!(
        matches!(&f, Msg::Features { features } if features.iter().any(|x| x == FEATURE_REFRESH))
    );
    pump(&mut recv, &mut send, &mut wire, |m| {
        token(m).as_deref() == Some("FAKE-LIVE-NEW-1")
    })
    .await;

    write_msg(
        &mut send,
        &Msg::RefreshRequest {
            request_id: "q1".into(),
            harness: "claude".into(),
            force: true,
        },
    )
    .await
    .unwrap();
    let mut got_result = false;
    let mut got_token = false;
    pump(&mut recv, &mut send, &mut wire, |m| {
        if let Msg::RefreshResult { request_id, report } = m {
            assert_eq!(request_id, "q1");
            assert!(report.ok && report.ran, "{report:?}");
            got_result = true;
        }
        got_token |= token(m).as_deref() == Some("FAKE-LIVE-NEW-2");
        got_result && got_token
    })
    .await;
    let all = wire.join("\n");
    assert!(all.contains("\"type\":\"refresh_result\""));
    assert_clean("the wire", &all);
    assert_clean("the logs", &log_text());
    conn.close(0u32.into(), b"");
    ep.close().await;
    source.shutdown().await;
}

/// `AGENTFERRY_REFRESH_ON_SYNC=0` on the source: a connecting follower triggers nothing and its requests are refused, but
/// `agentferry refresh` on the source works. And a forced refresh the daemon did not finish (it stopped while Claude Code
/// ran) is undone when it starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn off_for_followers_and_undone_after_a_crash() {
    logs();
    let base = base();
    let laptop = Machine::new(base.path(), "laptop");
    let vm = Machine::new(base.path(), "vm");
    let exp = now_ms() + H;
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-OLD", exp);
    let original = fs::read_to_string(laptop.claude_file()).unwrap();
    // As a daemon stopped mid-refresh leaves it: the store marked, the pending record in state.json.
    let marker = now_ms() - H;
    fs::write(
        laptop.claude_file(),
        original.replace(
            &format!("\"expiresAt\":{exp}"),
            &format!("\"expiresAt\":{marker}"),
        ),
    )
    .unwrap();
    let pending = Pending {
        harness: "claude".into(),
        marker,
        original_expires_text: exp.to_string(),
        token_hash: refresh::fnv("FAKE-LIVE-OLD"),
        started_at: now_ms() - 1000,
    };
    fs::create_dir_all(laptop.root.join("state")).unwrap();
    fs::write(
        laptop.root.join("state/state.json"),
        serde_json::json!({ "sources": ["claude"], "refresh_pending": pending }).to_string(),
    )
    .unwrap();
    let fake = fake_claude(&laptop.root, &laptop.claude_file());
    let mut cfg = laptop.cfg(None);
    cfg.claude.bin = fake.display().to_string();
    cfg.refresh = RefreshConfig {
        on_sync: false,
        ..refresh_on()
    };
    let source = Daemon::start(cfg).await.unwrap();
    assert_eq!(
        fs::read_to_string(laptop.claude_file()).unwrap(),
        original,
        "undone at start"
    );
    assert!(
        !fs::read_to_string(laptop.root.join("state/state.json"))
            .unwrap()
            .contains("refresh_pending")
    );

    let follower = Daemon::start(vm.cfg(None)).await.unwrap();
    follower
        .follow(&source.pair(None).await.unwrap())
        .await
        .unwrap();
    eventually("the follower has the token", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-OLD")
    })
    .await;
    assert_eq!(vm_expiry(&vm), Some(exp));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(runs(&laptop.root), 0, "off: a connect triggers nothing");
    let r = follower.refresh("claude", false).await.unwrap();
    assert!(
        !r.ok && !r.ran && r.message.contains("AGENTFERRY_REFRESH_ON_SYNC=0"),
        "{r:?}"
    );
    assert_eq!(runs(&laptop.root), 0);
    let r = source.refresh("claude", false).await.unwrap();
    assert!(r.ok && r.ran, "on the source itself it works: {r:?}");
    eventually("the follower gets it", T, || {
        vm.access_token().as_deref() == Some("FAKE-LIVE-NEW-1")
    })
    .await;
    let st = source.status().refresh.unwrap();
    assert!(!st.on_sync);
    assert_eq!(st.last.unwrap().trigger, "requested here");
    assert_clean("the logs", &log_text());
    source.shutdown().await;
    follower.shutdown().await;
}
