use agentferry::{
    Config, Daemon,
    control::{self, NotRunning, Request},
    daemon::{AccountSummary, Freshness, Status},
    pty, service, update,
    util::{human_until, now_ms},
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::{io::Read, time::Duration};

/// Keep every machine your coding agents run on signed in, as whatever account your main machine uses, peer to peer.
#[derive(Parser)]
#[command(name = "agentferry", version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground (what the service runs).
    Daemon,
    /// Make this machine the source for these harnesses (default: claude).
    Host {
        /// Harnesses: claude, codex, or a file adapter's name.
        harnesses: Vec<String>,
        /// Be the source for nothing.
        #[arg(long, conflicts_with = "harnesses")]
        none: bool,
    },
    /// Print a one-time ticket for `agentferry follow` (on the source; makes it the source for claude if it is for nothing).
    Pair {
        /// How long the ticket is valid, in seconds (default AGENTFERRY_PAIR_TTL_SECS, 600).
        #[arg(long)]
        ttl: Option<u64>,
    },
    /// Follow the source that printed this ticket. Without a ticket: show what this machine follows, or run the daemon.
    Follow { ticket: Option<String> },
    /// Show roles, peers, accounts and credential freshness.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// End a pairing: a follower (id, id prefix or label) on the source, or the source (`host`, id or label) on a follower.
    Unpair { peer: String },
    /// Standing credentials (held on the source, sent to followers).
    Account {
        #[command(subcommand)]
        cmd: AccountCmd,
    },
    /// Install or remove the daemon as a launchd agent (macOS) or systemd user unit (Linux).
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// Update this binary from the latest GitHub release (signature and checksum verified).
    Update {
        /// Only say whether an update is available.
        #[arg(long)]
        check: bool,
        /// Install this version (`0.2.0` or `v0.2.0`), even if it is older than this one.
        #[arg(long)]
        version: Option<String>,
    },
    /// Hooks for the Claude Code plugin.
    Hook {
        #[command(subcommand)]
        cmd: HookCmd,
    },
}

#[derive(Subcommand)]
enum AccountCmd {
    /// Register a standing credential for the current account (runs `claude setup-token` unless --token - is given).
    Add {
        #[arg(long, default_value = "claude")]
        harness: String,
        /// `-` reads the token from stdin.
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// The account it belongs to (default: the harness's current account here).
        #[arg(long)]
        account: Option<String>,
    },
    /// List standing credentials (never the tokens).
    List {
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Remove a standing credential (followers delete it).
    Remove {
        /// Account id or label.
        account: String,
        #[arg(long, default_value = "claude")]
        harness: String,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Write the unit and start it.
    Install {
        /// Print the unit instead of installing it.
        #[arg(long)]
        print: bool,
    },
    /// Stop the service and remove the unit.
    Uninstall,
}

#[derive(Subcommand)]
enum HookCmd {
    /// Claude Code SessionStart: if this machine follows a source and its credential is stale, wait up to a few seconds for a
    /// fresh one. Never fails, never blocks longer than ~5s.
    SessionStart {
        #[arg(long, default_value = "claude")]
        harness: String,
        #[arg(long, default_value_t = 4000)]
        timeout_ms: u64,
    },
}

fn init_tracing(default: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_env("AGENTFERRY_LOG")
        .unwrap_or_else(|_| default.into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();
    let cli = Cli::parse();
    if let Cmd::Hook {
        cmd: HookCmd::SessionStart {
            harness,
            timeout_ms,
        },
    } = &cli.cmd
    {
        session_start(harness, *timeout_ms).await;
        return;
    }
    if let Err(e) = run(cli).await {
        eprintln!("agentferry: {e:#}");
        std::process::exit(if e.downcast_ref::<NotRunning>().is_some() {
            3
        } else {
            1
        });
    }
}

async fn ask(cfg: &Config, req: Request) -> Result<Value> {
    control::request(&cfg.socket(), &req, Duration::from_secs(60)).await
}

async fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Daemon => {
            init_tracing("agentferry=info,iroh=warn");
            run_daemon(Config::from_env()?).await
        }
        Cmd::Service {
            cmd: ServiceCmd::Install { print },
        } => {
            if print {
                let u = service::unit()?;
                println!("# {}\n{}", u.path.display(), u.contents);
            } else {
                let u = service::install()?;
                println!("installed and started {}", u.path.display());
                if cfg!(target_os = "linux") {
                    println!(
                        "on a machine nobody logs in to, also run: loginctl enable-linger $USER"
                    );
                }
            }
            Ok(())
        }
        Cmd::Service {
            cmd: ServiceCmd::Uninstall,
        } => {
            let p = service::uninstall()?;
            println!("stopped and removed {}", p.display());
            Ok(())
        }
        Cmd::Hook { .. } => unreachable!("handled in main"),
        Cmd::Update { check, version } => {
            init_tracing("warn");
            self_update(check, version.as_deref()).await
        }
        cmd => {
            init_tracing("warn");
            let cfg = Config::from_env()?;
            client(cfg, cmd).await
        }
    }
}

async fn run_daemon(cfg: Config) -> Result<()> {
    let listener = control::bind(&cfg.socket()).await?;
    let socket = cfg.socket();
    let home = cfg.home.clone();
    let d = Daemon::start(cfg).await?;
    tokio::spawn(control::serve(d.clone(), listener));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let updated = tokio::select! {
        _ = tokio::signal::ctrl_c() => None,
        _ = term.recv() => None,
        v = update::daemon_loop(home) => Some(v),
    };
    tracing::info!("shutting down");
    d.shutdown().await;
    let _ = std::fs::remove_file(socket);
    if let Some(v) = updated {
        restart_into_new_binary(&v);
    }
    Ok(())
}

/// After the updater replaced the binary: under a service manager, exit with `EXIT_UPDATED` so it starts the new binary;
/// in the foreground, exec it with the same arguments.
fn restart_into_new_binary(v: &semver::Version) -> ! {
    if !update::under_service_manager()
        && let Ok(exe) = update::current_exe()
    {
        use std::os::unix::process::CommandExt;
        tracing::info!(version = %v, "restarting into the new binary");
        let err = std::process::Command::new(&exe)
            .args(std::env::args_os().skip(1))
            .exec();
        tracing::warn!("exec {}: {err}", exe.display());
    }
    tracing::info!(version = %v, code = update::EXIT_UPDATED, "exiting so the service manager starts the new binary");
    std::process::exit(update::EXIT_UPDATED)
}

async fn self_update(check: bool, version: Option<&str>) -> Result<()> {
    let client = update::Client::new(update::Settings::from_env()?)?;
    let exe = update::current_exe()?;
    match update::run(&client, &exe, version, check).await? {
        update::Outcome::UpToDate { latest } => {
            println!(
                "agentferry {} is up to date (latest {latest})",
                update::CURRENT
            )
        }
        update::Outcome::Available { latest } => println!(
            "agentferry {latest} is available (this is {}); `agentferry update` installs it",
            update::CURRENT
        ),
        update::Outcome::Updated { from, to, exe, old } => {
            println!(
                "updated {} from {from} to {to} (signature and checksum verified); the previous binary is {}",
                exe.display(),
                old.display()
            );
            if let Ok(cfg) = Config::from_env()
                && ask(&cfg, Request::Status).await.is_ok()
            {
                println!(
                    "the running daemon picks it up at its next update check; to restart it now: {}",
                    if cfg!(target_os = "macos") {
                        "launchctl kickstart -k gui/$(id -u)/agentferry"
                    } else {
                        "systemctl --user restart agentferry"
                    }
                );
            }
        }
    }
    Ok(())
}

async fn client(cfg: Config, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Host { harnesses, none } => {
            let list = if none {
                vec![]
            } else if harnesses.is_empty() {
                vec!["claude".to_string()]
            } else {
                harnesses
            };
            let v = ask(&cfg, Request::Host { harnesses: list }).await?;
            let sources: Vec<String> = serde_json::from_value(v["sources"].clone())?;
            if sources.is_empty() {
                println!("this machine is the source for nothing");
            } else {
                println!("this machine is the source for {}", sources.join(", "));
            }
        }
        Cmd::Pair { ttl } => {
            let v = ask(&cfg, Request::Pair { ttl_secs: ttl }).await?;
            let ticket = v["ticket"].as_str().context("no ticket")?;
            let mins = ttl.map_or(cfg.pair_ttl, Duration::from_secs).as_secs() / 60;
            eprintln!("On the other machine, within {mins} min, run:\n");
            println!("agentferry follow {ticket}");
            eprintln!("\nThe ticket works once.");
        }
        Cmd::Follow {
            ticket: Some(ticket),
        } => {
            let v = ask(&cfg, Request::Follow { ticket }).await?;
            println!(
                "following {}; this machine now uses its accounts (`agentferry status` shows them)",
                v["source"].as_str().unwrap_or("the source")
            );
        }
        Cmd::Follow { ticket: None } => match ask(&cfg, Request::Status).await {
            Ok(v) => {
                let s: Status = serde_json::from_value(v)?;
                match s.host {
                    Some(h) => println!(
                        "following {} ({}), {}",
                        h.label,
                        short(&h.id),
                        if h.connected {
                            "connected"
                        } else {
                            "not connected"
                        }
                    ),
                    None => println!(
                        "not following anything: run `agentferry pair` on the source, then `agentferry follow <ticket>` here"
                    ),
                }
            }
            Err(e) if e.downcast_ref::<NotRunning>().is_some() => {
                init_tracing_late();
                run_daemon(cfg).await?;
            }
            Err(e) => return Err(e),
        },
        Cmd::Status { json } => {
            let v = ask(&cfg, Request::Status).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                print_status(&serde_json::from_value(v)?);
            }
        }
        Cmd::Unpair { peer } => {
            let v = ask(&cfg, Request::Unpair { peer }).await?;
            println!("unpaired {}", v["removed"].as_str().unwrap_or("?"));
        }
        Cmd::Account { cmd } => account(&cfg, cmd).await?,
        Cmd::Daemon | Cmd::Service { .. } | Cmd::Hook { .. } | Cmd::Update { .. } => {
            unreachable!()
        }
    }
    Ok(())
}

fn init_tracing_late() {
    // `follow` without a running daemon becomes the daemon; its logs are the daemon's.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            "agentferry=info,iroh=warn",
        ))
        .with_writer(std::io::stderr)
        .try_init();
}

async fn account(cfg: &Config, cmd: AccountCmd) -> Result<()> {
    match cmd {
        AccountCmd::Add {
            harness,
            token,
            label,
            account,
        } => {
            // Make sure the daemon is up before asking the user to approve anything in a browser.
            ask(cfg, Request::Status).await?;
            let token = match token.as_deref() {
                Some("-") => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    s.trim().to_string()
                }
                Some(_) => bail!(
                    "pass the token on stdin with `--token -` (a token on the command line ends up in shell history)"
                ),
                None if harness == "claude" => {
                    eprintln!(
                        "Running `{} setup-token`: approve it in the browser; agentferry captures the token.\n",
                        cfg.claude.bin
                    );
                    let bin = cfg.claude.bin.clone();
                    tokio::task::spawn_blocking(move || {
                        pty::capture_token(&bin, &["setup-token"], pty::CLAUDE_TOKEN_PREFIX)
                    })
                    .await??
                }
                None => bail!("{harness}: pass the standing credential on stdin with `--token -`"),
            };
            let v = ask(
                cfg,
                Request::AccountAdd {
                    harness,
                    token,
                    label,
                    account_id: account,
                },
            )
            .await?;
            let a: AccountSummary = serde_json::from_value(v)?;
            println!(
                "\nstanding credential added for {} ({}): {}",
                a.label,
                a.harness,
                expiry(a.expires_at)
            );
        }
        AccountCmd::List { harness, json } => {
            let v = ask(cfg, Request::AccountList { harness }).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                let list: Vec<AccountSummary> = serde_json::from_value(v)?;
                if list.is_empty() {
                    println!("no standing credentials");
                }
                for a in list {
                    println!(
                        "{:<8} {:<36} {:<32} {}",
                        a.harness,
                        a.account_id,
                        a.label,
                        expiry(a.expires_at)
                    );
                }
            }
        }
        AccountCmd::Remove { account, harness } => {
            let v = ask(cfg, Request::AccountRemove { harness, account }).await?;
            let a: AccountSummary = serde_json::from_value(v)?;
            println!(
                "removed the standing credential for {} ({})",
                a.label, a.harness
            );
        }
    }
    Ok(())
}

fn short(id: &str) -> &str {
    &id[..id.len().min(10)]
}

fn expiry(e: Option<i64>) -> String {
    match e {
        Some(e) if e > now_ms() => format!("expires {}", human_until(e, now_ms())),
        Some(e) => format!("expired {}", human_until(e, now_ms())),
        None => "does not expire".into(),
    }
}

fn print_status(s: &Status) {
    println!(
        "agentferry {} on {} (node {})",
        s.version,
        s.label,
        short(&s.node_id)
    );
    if !s.sources.is_empty() {
        println!("source for: {}", s.sources.join(", "));
    }
    if !s.followers.is_empty() {
        let f: Vec<String> = s
            .followers
            .iter()
            .map(|f| {
                format!(
                    "{} ({}, {})",
                    f.label,
                    short(&f.id),
                    if f.connected { "connected" } else { "offline" }
                )
            })
            .collect();
        println!("followers: {}", f.join(", "));
    }
    if let Some(h) = &s.host {
        println!(
            "following: {} ({}, {})",
            h.label,
            short(&h.id),
            if h.connected {
                "connected"
            } else {
                "not connected"
            }
        );
    }
    if s.sources.is_empty() && s.host.is_none() {
        println!(
            "not paired: `agentferry pair` on the main machine, `agentferry follow <ticket>` here"
        );
    }
    if let Some(u) = &s.update {
        let checked = match u.last_check {
            Some(t) => format!("checked {}", human_until(t, now_ms())),
            None => "not checked yet".into(),
        };
        let auto = if u.auto_update {
            format!(
                "auto-update on ({}, every {})",
                match u.channel {
                    Some(update::Channel::Prerelease) => "prerelease",
                    _ => "stable",
                },
                u.interval_secs.map_or("?".into(), |s| match s {
                    s if s % 3600 == 0 => format!("{}h", s / 3600),
                    s if s % 60 == 0 => format!("{}m", s / 60),
                    s => format!("{s}s"),
                })
            )
        } else {
            "auto-update off".into()
        };
        println!(
            "updates: current {}, latest {}, {checked}, {auto}",
            u.current,
            u.latest.as_deref().unwrap_or("unknown"),
        );
        if let Some(e) = &u.last_error {
            println!("  last update error: {e}");
        }
    }
    for h in &s.harnesses {
        println!(
            "{:<8} {:<9} {:<32} {}, {}, {} standing",
            h.harness,
            h.role,
            h.account_label.as_deref().unwrap_or("-"),
            h.credential.as_deref().unwrap_or("none"),
            expiry(h.expires_at),
            h.standing_accounts
        );
    }
}

/// The SessionStart hook: best effort, silent unless the credential is stale, always exit 0, never more than ~5s.
async fn session_start(harness: &str, timeout_ms: u64) {
    let Ok(cfg) = Config::from_env() else { return };
    let timeout_ms = timeout_ms.min(4500);
    let req = Request::WaitFresh {
        harness: harness.to_string(),
        timeout_ms,
    };
    let socket = cfg.socket();
    let fut = control::request(&socket, &req, Duration::from_millis(timeout_ms + 500));
    if let Ok(Ok(v)) = tokio::time::timeout(Duration::from_millis(timeout_ms + 700), fut).await
        && serde_json::from_value::<Freshness>(v).ok() == Some(Freshness::Stale)
    {
        println!(
            "agentferry: this machine's {harness} credential from its source is stale (the source is unreachable and no standing credential covers the account). Requests may fail with 401 until the source is back."
        );
    }
}
