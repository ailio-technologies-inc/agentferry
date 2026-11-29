//! `agentferry service install|uninstall`: the daemon as a launchd agent (macOS) or a systemd user unit (Linux).

use crate::util::{home, write_atomic};
use anyhow::{Context, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// The launchd label and systemd unit name.
pub const NAME: &str = "agentferry";

/// What gets installed where.
#[derive(Debug, Clone)]
pub struct Unit {
    pub path: PathBuf,
    pub contents: String,
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The launchd agent plist.
pub fn launchd_plist(exe: &Path, env: &[(String, String)], log: &Path) -> String {
    let env_xml: String = env
        .iter()
        .map(|(k, v)| {
            format!(
                "    <key>{}</key><string>{}</string>\n",
                xml_escape(k),
                xml_escape(v)
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{NAME}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe}</string>
    <string>daemon</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
{env_xml}  </dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        exe = xml_escape(&exe.display().to_string()),
        log = xml_escape(&log.display().to_string()),
    )
}

fn systemd_quote(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

/// The systemd user unit.
pub fn systemd_unit(exe: &Path, env: &[(String, String)]) -> String {
    let env_lines: String = env
        .iter()
        .map(|(k, v)| format!("Environment={}\n", systemd_quote(&format!("{k}={v}"))))
        .collect();
    format!(
        "[Unit]\nDescription=agentferry: keep this machine's coding agents signed in\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nExecStart={} daemon\n{env_lines}Restart=always\nRestartForceExitStatus={code}\nSuccessExitStatus={code}\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
        systemd_quote(&exe.display().to_string()),
        code = crate::update::EXIT_UPDATED,
    )
}

/// The environment the service runs with: every AGENTFERRY_* and CODEX_HOME setting of the installing shell, and its PATH
/// (so `security` and `claude` are found).
fn service_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            (k.starts_with("AGENTFERRY_")
                && k != "AGENTFERRY_SERVICE"
                && k != "AGENTFERRY_GITHUB_TOKEN")
                || k == "CODEX_HOME"
                || k == "PATH"
                || k == "HOME"
        })
        .collect();
    // Tells the daemon a service manager restarts it, so after an update it exits with EXIT_UPDATED.
    env.push(("AGENTFERRY_SERVICE".into(), "1".into()));
    env.sort();
    env
}

/// The unit this machine would install.
pub fn unit() -> Result<Unit> {
    let exe = std::env::current_exe().context("finding this binary")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let env = service_env();
    if cfg!(target_os = "macos") {
        Ok(Unit {
            path: home().join(format!("Library/LaunchAgents/{NAME}.plist")),
            contents: launchd_plist(&exe, &env, &home().join("Library/Logs/agentferry.log")),
        })
    } else if cfg!(target_os = "linux") {
        Ok(Unit {
            path: home().join(format!(".config/systemd/user/{NAME}.service")),
            contents: systemd_unit(&exe, &env),
        })
    } else {
        bail!("service install supports macOS (launchd) and Linux (systemd --user)")
    }
}

fn run(cmd: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(cmd)
        .args(args)
        .status()
        .with_context(|| format!("running {cmd}"))?;
    if !status.success() {
        bail!("{cmd} {} failed ({status})", args.join(" "));
    }
    Ok(())
}

fn uid() -> Result<String> {
    let out = Command::new("id").arg("-u").output()?;
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}

/// Writes the unit and starts it.
pub fn install() -> Result<Unit> {
    let u = unit()?;
    write_atomic(&u.path, u.contents.as_bytes(), 0o644)?;
    if cfg!(target_os = "macos") {
        let domain = format!("gui/{}", uid()?);
        let path = u.path.display().to_string();
        let _ = Command::new("launchctl")
            .args(["bootout", &domain, &path])
            .status();
        run("launchctl", &["bootstrap", &domain, &path])?;
    } else {
        run("systemctl", &["--user", "daemon-reload"])?;
        run(
            "systemctl",
            &["--user", "enable", "--now", &format!("{NAME}.service")],
        )?;
    }
    Ok(u)
}

/// Stops the service and removes the unit.
pub fn uninstall() -> Result<PathBuf> {
    let u = unit()?;
    if cfg!(target_os = "macos") {
        let domain = format!("gui/{}", uid()?);
        let _ = Command::new("launchctl")
            .args(["bootout", &domain, &u.path.display().to_string()])
            .status();
    } else {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", &format!("{NAME}.service")])
            .status();
    }
    match std::fs::remove_file(&u.path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if cfg!(target_os = "linux") {
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
    }
    Ok(u.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_render() {
        let env = vec![(
            "AGENTFERRY_HOME".to_string(),
            "/home/a b/.config/agentferry".to_string(),
        )];
        let p = launchd_plist(
            Path::new("/usr/local/bin/agentferry"),
            &env,
            Path::new("/tmp/af.log"),
        );
        assert!(p.contains("<string>/usr/local/bin/agentferry</string>"));
        assert!(
            p.contains("<key>AGENTFERRY_HOME</key><string>/home/a b/.config/agentferry</string>")
        );
        // Restarted whatever its exit status, including EXIT_UPDATED after a self-update.
        assert!(p.contains("<key>KeepAlive</key><true/>"));
        let s = systemd_unit(Path::new("/opt/agent ferry/agentferry"), &env);
        assert!(s.contains("ExecStart=\"/opt/agent ferry/agentferry\" daemon"));
        assert!(s.contains("Environment=\"AGENTFERRY_HOME=/home/a b/.config/agentferry\""));
        assert!(s.contains("WantedBy=default.target"));
        assert!(s.contains("Restart=always\n"));
        assert!(s.contains(&format!(
            "RestartForceExitStatus={}\n",
            crate::update::EXIT_UPDATED
        )));
    }
}
