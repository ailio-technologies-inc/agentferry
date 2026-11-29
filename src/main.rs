use agentferry::{
    Config, Daemon,
    control::{self, NotRunning, Request},
    daemon::{AccountSummary, Freshness, Status},
    pty,
    refresh::RefreshReport,
    remote_auth::{self, LoginStatus},
    service, update,
    util::{human_left, human_until, now_ms},
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::{
    io::{IsTerminal, Read},
    time::Duration,
};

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
        /// One line for a status bar or the herdr plugin: `<state>\t<label · time left>\t<warning>`, where state is
        /// ok, offline (the source is not connected), stale, none (harness not ferried) or unpaired.
        #[arg(long, value_name = "HARNESS", conflicts_with = "json")]
        badge: Option<String>,
        /// First wait up to this many seconds for something to change (a credential, a connection, a sign-in).
        #[arg(long, value_name = "SECS")]
        wait: Option<u64>,
    },
    /// Sign a harness in on this machine (a follower) with the browser on its source: runs `claude auth login` or
    /// `codex login` here, opens its page on the source, and forwards the callback or relays the code.
    Login {
        /// claude or codex.
        #[arg(default_value = "claude")]
        harness: String,
        /// Start it and return; `agentferry status` shows how it goes.
        #[arg(long)]
        no_wait: bool,
        /// Sign in even though this machine follows the harness from its source (which would overwrite it).
        #[arg(long)]
        force: bool,
        /// Open this sign-in page (a link some program here printed) in the source's browser instead.
        #[arg(long, conflicts_with_all = ["force"])]
        url: Option<String>,
        /// Stop the sign-in running here (or, on a source, the one served for a follower).
        #[arg(long, conflicts_with_all = ["url", "force", "no_wait"])]
        cancel: bool,
    },
    /// Make Claude Code on the source refresh its token now, so followers get the longest-lived one (refresh on sync).
    /// On a follower it asks the source. Unless --force, only when the token is due (less than
    /// AGENTFERRY_REFRESH_MIN_LEFT left, or half its life used) and not within AGENTFERRY_REFRESH_COOLDOWN of the last.
    Refresh {
        #[arg(default_value = "claude")]
        harness: String,
        /// Refresh even if the token has plenty left or the last refresh was recent (never while one runs).
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// On the source: send the code a follower's sign-in page showed to that follower (`-` or nothing: read it from stdin).
    LoginCode { code: Option<String> },
    /// On the source: let a follower have its sign-in pages opened here (AGENTFERRY_REMOTE_AUTH=1 allows every follower).
    RemoteAuth {
        #[command(subcommand)]
        cmd: RemoteAuthCmd,
    },
    /// Helpers for the herdr plugin (`herdr/`); they read herdr's JSON on stdin.
    #[command(hide = true)]
    Herdr {
        #[command(subcommand)]
        cmd: HerdrCmd,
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
    /// Hooks for the coding-agent plugins.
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
enum RemoteAuthCmd {
    /// Allow it for a follower (label, id or id prefix).
    Allow { follower: String },
    /// Stop allowing it.
    Deny { follower: String },
}

#[derive(Subcommand)]
enum HerdrCmd {
    /// `herdr agent list` JSON → `<pane id>\t<harness>` per Claude Code or Codex pane.
    AgentPanes,
    /// `herdr machine list --json` → `<id>\t<label>\t<ssh target>\t<enabled>\t<selected>` per saved machine.
    Machines,
    /// A herdr event or invocation context (`$HERDR_PLUGIN_EVENT_JSON`, else `$HERDR_PLUGIN_CONTEXT_JSON`, else stdin) →
    /// `<pane id>\t<agent>\t<agent status>`.
    EventPane,
    /// Pane text on stdin: exit 0 if it looks like an agent blocked on its sign-in, 1 if not.
    AuthError,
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
    /// Coding-agent session start: if this machine follows a source and its credential is stale, wait up to a few seconds
    /// for a fresh one. Never fails, never blocks longer than ~5s.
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
        Cmd::Herdr { cmd } => herdr_helper(cmd),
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
        Cmd::Status { json, badge, wait } => {
            let v = match wait {
                Some(secs) => {
                    let req = Request::WaitStatus {
                        timeout_ms: secs.min(600) * 1000,
                    };
                    control::request(&cfg.socket(), &req, Duration::from_secs(secs.min(600) + 30))
                        .await?
                }
                None => ask(&cfg, Request::Status).await?,
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if let Some(h) = badge {
                let (state, token, warning) = badge_for(&serde_json::from_value(v)?, &h);
                println!("{state}\t{token}\t{warning}");
            } else {
                print_status(&serde_json::from_value(v)?);
            }
        }
        Cmd::Login {
            harness,
            no_wait,
            force,
            url,
            cancel,
        } => {
            if cancel {
                let v = ask(&cfg, Request::LoginCancel).await?;
                println!(
                    "stopped the {}",
                    v["cancelled"].as_str().unwrap_or("sign-in")
                );
                return Ok(());
            }
            let req = match url {
                Some(url) => Request::LoginUrl { url },
                None => Request::Login {
                    harness: harness.clone(),
                    force,
                },
            };
            let started: LoginStatus = serde_json::from_value(ask(&cfg, req).await?)?;
            println!(
                "{}: signing in on this machine; the sign-in page opens in the browser on {}",
                started.harness, started.peer
            );
            if !no_wait {
                wait_login(&cfg, &started).await?;
            }
        }
        Cmd::LoginCode { code } => {
            let code = match code.as_deref() {
                Some("-") | None => {
                    if std::io::stdin().is_terminal() {
                        eprint!("code from the sign-in page: ");
                    }
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    line.trim().to_string()
                }
                Some(c) => c.trim().to_string(),
            };
            let l: LoginStatus =
                serde_json::from_value(ask(&cfg, Request::LoginCode { code }).await?)?;
            println!(
                "sent the code to {}; its {} sign-in finishes there",
                l.peer, l.harness
            );
        }
        Cmd::RemoteAuth { cmd } => {
            let (peer, allow) = match cmd {
                RemoteAuthCmd::Allow { follower } => (follower, true),
                RemoteAuthCmd::Deny { follower } => (follower, false),
            };
            let v = ask(&cfg, Request::RemoteAuth { peer, allow }).await?;
            let names = v["followers"].as_str().unwrap_or("?");
            if allow {
                println!(
                    "{names} may now open its sign-in pages in this machine's browser (`agentferry login` there)"
                );
            } else {
                println!("{names} may no longer open sign-in pages here");
            }
        }
        Cmd::Refresh {
            harness,
            force,
            json,
        } => {
            // Claude Code may take up to AGENTFERRY_REFRESH_TIMEOUT; a follower waits for its source too.
            let wait = cfg.refresh.timeout + Duration::from_secs(60);
            let v =
                control::request(&cfg.socket(), &Request::Refresh { harness, force }, wait).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            }
            let r: RefreshReport = serde_json::from_value(v)?;
            if !json {
                print_refresh(&r);
            }
            if !r.ok {
                std::process::exit(1);
            }
        }
        Cmd::Unpair { peer } => {
            let v = ask(&cfg, Request::Unpair { peer }).await?;
            println!("unpaired {}", v["removed"].as_str().unwrap_or("?"));
        }
        Cmd::Account { cmd } => account(&cfg, cmd).await?,
        Cmd::Daemon
        | Cmd::Service { .. }
        | Cmd::Hook { .. }
        | Cmd::Update { .. }
        | Cmd::Herdr { .. } => {
            unreachable!()
        }
    }
    Ok(())
}

/// Follows a sign-in until it ends, printing each step.
async fn wait_login(cfg: &Config, started: &LoginStatus) -> Result<()> {
    let mut last = None;
    loop {
        let v = control::request(
            &cfg.socket(),
            &Request::WaitStatus { timeout_ms: 30_000 },
            Duration::from_secs(60),
        )
        .await?;
        let s: Status = serde_json::from_value(v)?;
        let Some(l) = s.login.filter(|l| l.id == started.id) else {
            bail!("the sign-in was replaced by another one");
        };
        if l.message != last {
            if let Some(m) = &l.message {
                println!("  {m}");
            }
            last = l.message.clone();
        }
        if l.is_over() {
            return match l.state.as_str() {
                "done" => Ok(()),
                _ => bail!("sign-in {}: {}", l.state, l.message.unwrap_or_default()),
            };
        }
    }
}

/// `agentferry status --badge`: the state, the token (`label · time left`) and a warning, for one harness.
fn badge_for(s: &Status, harness: &str) -> (&'static str, String, String) {
    let Some(h) = s.harnesses.iter().find(|h| h.harness == harness) else {
        return if s.sources.is_empty() && s.host.is_none() {
            ("unpaired", String::new(), String::new())
        } else {
            ("none", String::new(), String::new())
        };
    };
    let label = h.account_label.as_deref().unwrap_or("-");
    let token = match h.expires_at {
        Some(e) => format!("{label} · {}", human_left(e, now_ms())),
        None if h.credential.as_deref() == Some("none") => format!("{label} · no credential"),
        None => label.to_string(),
    };
    let connected = s.host.as_ref().is_none_or(|h| h.connected);
    let (state, warning) = match (h.role.as_str(), h.fresh, connected) {
        ("follower", false, false) => ("stale", "auth stale · source offline"),
        ("follower", false, true) => ("stale", "auth stale"),
        ("follower", true, false) => ("offline", "source offline"),
        ("source", false, _) => ("stale", "auth stale · sign in again"),
        _ => ("ok", ""),
    };
    (state, token, warning.to_string())
}

fn herdr_helper(cmd: HerdrCmd) -> Result<()> {
    let stdin = || -> Result<String> {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Ok(s)
    };
    let json = |text: &str| -> Result<Value> {
        serde_json::from_str(text).context("herdr's output is not JSON")
    };
    match cmd {
        HerdrCmd::AgentPanes => {
            let v = json(&stdin()?)?;
            let agents = v
                .pointer("/result/agents")
                .or_else(|| v.get("agents"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for a in agents {
                let kind = a["agent"].as_str().unwrap_or_default();
                let harness = match kind {
                    "claude" | "claude-code" => "claude",
                    "codex" => "codex",
                    _ => continue,
                };
                if let Some(p) = a["pane_id"].as_str() {
                    println!("{p}\t{harness}");
                }
            }
        }
        HerdrCmd::Machines => {
            let v = json(&stdin()?)?;
            let list = v
                .as_array()
                .or_else(|| v.pointer("/result/machines").and_then(Value::as_array))
                .or_else(|| v.get("machines").and_then(Value::as_array))
                .cloned()
                .unwrap_or_default();
            for m in list {
                let f = |k: &str| m[k].as_str().unwrap_or_default().replace('\t', " ");
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    f("id"),
                    f("label"),
                    f("target"),
                    m["enabled"].as_bool().unwrap_or(true),
                    m["selected"].as_bool().unwrap_or(false)
                );
            }
        }
        HerdrCmd::EventPane => {
            let from_env = ["HERDR_PLUGIN_EVENT_JSON", "HERDR_PLUGIN_CONTEXT_JSON"]
                .iter()
                .find_map(|k| std::env::var(k).ok().filter(|t| !t.trim().is_empty()));
            let text = match from_env {
                Some(t) => t,
                None => stdin()?,
            };
            let (pane, agent, status) = event_pane(&json(&text)?);
            println!("{pane}\t{agent}\t{status}");
        }
        HerdrCmd::AuthError => {
            if !remote_auth::looks_like_auth_error(&stdin()?) {
                std::process::exit(1);
            }
        }
    }
    Ok(())
}

/// The pane, agent and agent status of a herdr event (`{"event": …, "data": {"pane_id", "agent", "agent_status"}}`) or
/// of an action's invocation context (`focused_pane_id`, `focused_pane_agent`, `focused_pane_status`).
fn event_pane(v: &Value) -> (String, String, String) {
    let get = |keys: &[&str]| keys.iter().find_map(|k| find_key(v, k)).unwrap_or_default();
    (
        get(&["pane_id", "focused_pane_id"]),
        get(&["agent", "focused_pane_agent"]),
        get(&["agent_status", "focused_pane_status"]),
    )
}

/// The first string value under `key` anywhere in `v` (herdr's event payloads nest the pane differently per event).
fn find_key(v: &Value, key: &str) -> Option<String> {
    match v {
        Value::Object(m) => {
            if let Some(Value::String(s)) = m.get(key) {
                return Some(s.clone());
            }
            m.values().find_map(|x| find_key(x, key))
        }
        Value::Array(a) => a.iter().find_map(|x| find_key(x, key)),
        _ => None,
    }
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

fn human_secs(s: u64) -> String {
    match s {
        s if s >= 3600 && s % 3600 == 0 => format!("{}h", s / 3600),
        s if s >= 60 && s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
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
                    "{} ({}, {}{})",
                    f.label,
                    short(&f.id),
                    if f.connected { "connected" } else { "offline" },
                    if f.remote_auth && !s.remote_auth {
                        ", remote sign-in allowed"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        println!("followers: {}", f.join(", "));
        println!(
            "remote sign-in: {}",
            if s.remote_auth {
                "on for every follower (AGENTFERRY_REMOTE_AUTH=1)"
            } else if s.followers.iter().any(|f| f.remote_auth) {
                "on for the followers marked above"
            } else {
                "off (`agentferry remote-auth allow <follower>`, or AGENTFERRY_REMOTE_AUTH=1)"
            }
        );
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
    if let Some(k) = &s.keepalive {
        let forced = s.refresh.as_ref().is_some_and(|r| r.on_sync);
        if k.enabled {
            let last = match (k.last_run_at, &k.last_result) {
                (Some(t), Some(r)) => format!("last run {} ({r})", human_until(t, now_ms())),
                _ if forced => {
                    "not run yet (it refreshes once the token is due, as refresh on sync does)"
                        .into()
                }
                _ => {
                    "not run yet (it runs when the live token is within twice the margin of expiry)"
                        .into()
                }
            };
            if forced {
                println!("keepalive: on (a forced refresh once the token is due), {last}");
                let state = if k.fallback_active {
                    "standing in, as the last forced refresh failed"
                } else {
                    "standby (runs if a forced refresh fails)"
                };
                let last = match (k.fallback_last_run_at, &k.fallback_last_result) {
                    (Some(t), Some(r)) => format!("last run {} ({r})", human_until(t, now_ms())),
                    _ => "not run yet (it runs when the live token is within twice the margin of expiry)"
                        .into(),
                };
                println!("  fallback `claude -p` keepalive: {state}, {last}");
            } else {
                println!("keepalive: on, {last}");
            }
        } else if forced {
            println!(
                "keepalive: off (AGENTFERRY_HOST_KEEPALIVE=1 also refreshes when no follower connects or asks)"
            );
        } else {
            println!(
                "keepalive: off (AGENTFERRY_HOST_KEEPALIVE=1 runs `claude -p` before the live token expires)"
            );
        }
    }
    if let Some(r) = &s.refresh {
        let rule = format!(
            "when a follower connects or asks and the token has less than {} left or half its life used; cooldown {}",
            human_secs(r.min_left_secs),
            human_secs(r.cooldown_secs)
        );
        let state = if !s.sources.iter().any(|h| h == "claude") {
            "asks the source (`agentferry refresh`)".to_string()
        } else if r.on_sync {
            format!("on ({rule})")
        } else {
            "off for followers (AGENTFERRY_REFRESH_ON_SYNC=0); `agentferry refresh` here still works".into()
        };
        println!(
            "refresh on sync: {state}{}",
            if r.running { ", running now" } else { "" }
        );
        if let Some(l) = &r.last {
            let exp = match (l.ok, l.expires_at) {
                (true, Some(e)) => format!(", new token expires in {}", human_left(e, now_ms())),
                _ => String::new(),
            };
            println!(
                "  last: {} ({}), {}{exp}: {}",
                human_until(l.at, now_ms()),
                l.trigger,
                if l.ok { "ok" } else { "failed" },
                l.message
            );
        }
    }
    if let Some(l) = &s.login {
        print_login("sign-in", "via", l);
    }
    if let Some(l) = &s.remote_login {
        print_login("remote sign-in", "for", l);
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

fn print_refresh(r: &RefreshReport) {
    let on = r.source.as_deref().unwrap_or("the source");
    let now = now_ms();
    if r.ok && r.ran {
        let was = r
            .previous_expires_at
            .map(|e| format!(" (it had {} left)", human_left(e, now)))
            .unwrap_or_default();
        println!(
            "refreshed on {on}: Claude Code's new token expires in {}{was}; followers get it now",
            r.expires_at.map_or("?".into(), |e| human_left(e, now))
        );
    } else if r.ok {
        println!("{on}: {}", r.message);
    } else {
        eprintln!("agentferry: refresh on {on} failed: {}", r.message);
    }
}

fn print_login(what: &str, prep: &str, l: &LoginStatus) {
    let when = match l.ended_at {
        Some(t) => format!(", ended {}", human_until(t, now_ms())),
        None => format!(", started {}", human_until(l.started_at, now_ms())),
    };
    let site = l
        .site
        .as_deref()
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    println!(
        "{what}: {} {prep} {}{site}: {}{when}",
        l.harness, l.peer, l.state
    );
    if let Some(m) = &l.message {
        println!("  {m}");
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn herdr_events_and_contexts() {
        // As herdr 0.9.5 passes them in HERDR_PLUGIN_EVENT_JSON and HERDR_PLUGIN_CONTEXT_JSON.
        let ev = json!({"event":"pane_agent_status_changed","data":{"type":"pane_agent_status_changed","pane_id":"w1:p1","workspace_id":"w1","agent_status":"idle","agent":"claude"}});
        assert_eq!(
            event_pane(&ev),
            ("w1:p1".into(), "claude".into(), "idle".into())
        );
        let ctx = json!({"correlation_id":"cli:plugin","focused_pane_agent":"codex","focused_pane_id":"w1:p2","focused_pane_status":"idle","workspace_id":"w1"});
        assert_eq!(
            event_pane(&ctx),
            ("w1:p2".into(), "codex".into(), "idle".into())
        );
    }
}
