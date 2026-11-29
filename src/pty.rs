//! Runs `claude setup-token` in a pseudo-terminal (it is interactive: it opens a browser and may ask for a code), shows its
//! output to the user as it comes, and captures the token it prints at the end.

use anyhow::{Context, Result, bail};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{Read, Write};

/// The prefix of a Claude OAuth token, which `setup-token` prints.
pub const CLAUDE_TOKEN_PREFIX: &str = "sk-ant-oat";

/// Runs `program args…` in a pty with the user's terminal attached, and returns the last token starting with `prefix` that
/// it printed.
pub fn capture_token(program: &str, args: &[&str], prefix: &str) -> Result<String> {
    let pty = native_pty_system();
    // Wide, so the token is never wrapped across lines.
    let pair = pty
        .openpty(PtySize {
            rows: 40,
            cols: 500,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("opening a pseudo-terminal")?;
    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    if let Ok(cwd) = std::env::current_dir() {
        cmd.cwd(cwd);
    }
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("running {program}"))?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    // The user's keystrokes (line by line) go to the program. This thread may outlive the program; it ends with the process.
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 1024];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || writer.write_all(&buf[..n]).is_err() {
                break;
            }
            let _ = writer.flush();
        }
    });
    let mut captured = Vec::new();
    let mut out = std::io::stdout();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break, // EOF, or EIO once the program exits (Linux)
            Ok(n) => {
                let _ = out.write_all(&buf[..n]);
                let _ = out.flush();
                captured.extend_from_slice(&buf[..n]);
            }
        }
    }
    let status = child.wait()?;
    drop(pair.master);
    let text = String::from_utf8_lossy(&captured);
    match extract_token(&text, prefix) {
        Some(t) => Ok(t),
        None if !status.success() => bail!("{program} exited with {status:?} and printed no token"),
        None => bail!("{program} printed no token starting with {prefix}"),
    }
}

/// Removes ANSI escape sequences (CSI and OSC) from terminal output.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                // CSI: parameters and intermediates, then a final byte in @..~
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                // OSC: until BEL or ESC \
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The last token starting with `prefix` in `output`.
pub fn extract_token(output: &str, prefix: &str) -> Option<String> {
    let clean = strip_ansi(output);
    let start = clean.rfind(prefix)?;
    let token: String = clean[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (token.len() > prefix.len() + 8).then_some(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_token_from_noisy_output() {
        let out = "\u{1b}[2J\u{1b}[1;32m✓ Long-lived authentication token created:\u{1b}[0m\r\n\r\n\u{1b}[1msk-ant-oat01-FAKE_abc-123xyz\u{1b}[22m\r\n\u{1b}]0;title\u{7}Store this token securely.\r\n";
        assert_eq!(
            extract_token(out, CLAUDE_TOKEN_PREFIX).as_deref(),
            Some("sk-ant-oat01-FAKE_abc-123xyz")
        );
        assert_eq!(extract_token("no token here", CLAUDE_TOKEN_PREFIX), None);
        assert_eq!(extract_token("sk-ant-oat", CLAUDE_TOKEN_PREFIX), None);
    }

    #[test]
    fn captures_from_a_program_in_a_pty() {
        let token = capture_token(
            "sh",
            &["-c", "printf 'Visit https://example.invalid\\r\\n\\033[1msk-ant-oat01-FAKE-pty-token\\033[0m\\r\\n'"],
            CLAUDE_TOKEN_PREFIX,
        )
        .unwrap();
        assert_eq!(token, "sk-ant-oat01-FAKE-pty-token");
        assert!(capture_token("sh", &["-c", "exit 3"], CLAUDE_TOKEN_PREFIX).is_err());
    }
}
