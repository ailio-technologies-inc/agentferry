//! The source keepalive (`AGENTFERRY_HOST_KEEPALIVE`) with a fake `claude` that only records how it was run: not while the
//! live token has more than twice the margin left, once when it gets that close, and not again within ten minutes
//! however many polls see the token near (or past) expiry. Nothing touches the real Claude Code or the Keychain.

mod common;

use agentferry::{Daemon, util::now_ms};
use common::{Machine, T, eventually, script};
use std::{fs, time::Duration};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keepalive_runs_claude_once_near_expiry() {
    let base = tempfile::Builder::new()
        .prefix("afka")
        .tempdir_in("/tmp")
        .unwrap();
    let laptop = Machine::new(base.path(), "laptop");
    let runs = base.path().join("runs");
    let fake = script(
        &base.path().join("claude"),
        &format!(
            "#!/bin/sh\nprintf '%s|' \"$@\" >> '{}'\necho >> '{}'\n",
            runs.display(),
            runs.display()
        ),
    );
    let mut cfg = laptop.cfg(None);
    cfg.keepalive = true;
    cfg.claude.bin = fake.display().to_string();
    // Polls every 100 ms; margin 2 s, so the keepalive window opens 4 s before expiry. The cooldown is the real one.
    assert_eq!(cfg.keepalive_cooldown, Duration::from_secs(600));
    let count = || {
        fs::read_to_string(&runs)
            .unwrap_or_default()
            .lines()
            .count()
    };

    laptop.sign_in_claude("acct-A", "FAKE-LIVE-1", now_ms() + 3_600_000);
    let source = Daemon::start(cfg).await.unwrap();
    source.set_sources(vec!["claude".into()]).unwrap();
    eventually("the source publishes", T, || {
        source.status().harnesses.iter().any(|h| h.role == "source")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(count(), 0, "an hour left: no keepalive");
    let k = source.status().keepalive.expect("shown on a claude source");
    assert!(k.enabled);
    assert_eq!((k.runs, k.last_run_at), (0, None));

    // Claude Code's token now expires in 3 s: inside twice the margin.
    laptop.sign_in_claude("acct-A", "FAKE-LIVE-2", now_ms() + 3_000);
    eventually("the keepalive runs claude", T, || count() == 1).await;
    assert_eq!(
        fs::read_to_string(&runs).unwrap(),
        "-p|Reply with OK.|\n",
        "a minimal print-mode run"
    );
    eventually("its result is shown", T, || {
        source
            .status()
            .keepalive
            .is_some_and(|k| k.last_result.as_deref() == Some("ok"))
    })
    .await;

    // Dozens more polls with the token near and then past expiry: still once (the next run is ten minutes away).
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(count(), 1, "at most once per ten minutes");
    let k = source.status().keepalive.unwrap();
    assert_eq!(k.runs, 1);
    assert!(k.last_run_at.is_some_and(|t| now_ms() - t < 10_000));
    source.shutdown().await;

    // Off: never runs, and status says so.
    let laptop2 = Machine::new(base.path(), "laptop2");
    laptop2.sign_in_claude("acct-A", "FAKE-LIVE-3", now_ms() + 1_000);
    let mut cfg = laptop2.cfg(None);
    cfg.claude.bin = fake.display().to_string();
    let source = Daemon::start(cfg).await.unwrap();
    source.set_sources(vec!["claude".into()]).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(count(), 1);
    assert!(!source.status().keepalive.unwrap().enabled);
    source.shutdown().await;
}
