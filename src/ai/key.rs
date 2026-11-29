//! The API key. It lives in the macOS login Keychain (item
//! `dji-offload-anthropic`, account `api-key`) or in `ANTHROPIC_API_KEY`.
//! It is never printed, logged, or written to the config or ledger.

use std::io::{BufRead, IsTerminal, Write};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

pub const SERVICE: &str = "dji-offload-anthropic";
pub const ACCOUNT: &str = "api-key";

/// Where a key was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Env,
    Keychain,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Env => "the ANTHROPIC_API_KEY environment variable",
            Source::Keychain => "the macOS Keychain",
        }
    }
}

/// Keys are `sk-ant-…` made of letters, digits, `-` and `_`. Anything else is
/// refused (this also keeps the Keychain command line free of quoting).
pub fn valid(k: &str) -> bool {
    (20..=400).contains(&k.len())
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn keychain_allowed() -> bool {
    cfg!(target_os = "macos") && std::env::var_os("DJI_OFFLOAD_NO_KEYCHAIN").is_none()
}

/// The key, if there is one. The environment wins.
pub fn find() -> Option<(String, Source)> {
    if let Ok(k) = std::env::var("ANTHROPIC_API_KEY") {
        let k = k.trim().to_string();
        if !k.is_empty() {
            return Some((k, Source::Env));
        }
    }
    keychain_get().map(|k| (k, Source::Keychain))
}

fn keychain_get() -> Option<String> {
    if !keychain_allowed() {
        return None;
    }
    let out = Command::new("security")
        .args(["find-generic-password", "-s", SERVICE, "-a", ACCOUNT, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let k = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!k.is_empty()).then_some(k)
}

/// Store the key in the login Keychain. `security` only takes the password as
/// an argument (`-w`), and arguments show up in `ps`. So the command is fed to
/// `security -i` (its interactive mode) on stdin instead: the key travels
/// through a pipe and never appears in any process list or shell string.
pub fn keychain_set(k: &str) -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!(
            "the Keychain is only on a Mac; on this computer set the ANTHROPIC_API_KEY environment variable instead"
        );
    }
    if !valid(k) {
        bail!("that does not look like an API key (expected letters, digits, - and _ only)");
    }
    let mut child = Command::new("security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("running `security`")?;
    {
        let mut si = child.stdin.take().context("no stdin")?;
        writeln!(
            si,
            "add-generic-password -U -s {SERVICE} -a {ACCOUNT} -w {k}"
        )?;
    }
    let _ = child.wait();
    // `security -i` does not reliably report failures, so read it back.
    if keychain_get().as_deref() != Some(k) {
        bail!("the Keychain did not save the key (is the login keychain unlocked?)");
    }
    Ok(())
}

pub fn keychain_remove() -> Result<bool> {
    if !cfg!(target_os = "macos") {
        return Ok(false);
    }
    let st = Command::new("security")
        .args(["delete-generic-password", "-s", SERVICE, "-a", ACCOUNT])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("running `security`")?;
    Ok(st.success())
}

/// One line from stdin. On a terminal, typing is hidden (`stty -echo`).
pub fn read_secret() -> Result<String> {
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprint!("Paste your Anthropic API key (it will not show), then press Return: ");
        let _ = std::io::stderr().flush();
        let _ = Command::new("stty").arg("-echo").status();
    }
    let mut line = String::new();
    let r = std::io::stdin().lock().read_line(&mut line);
    if tty {
        let _ = Command::new("stty").arg("echo").status();
        eprintln!();
    }
    r.context("reading the key")?;
    Ok(line.trim().to_string())
}

/// Hide the key (and a few ways it could be echoed) in text that may be shown.
pub fn redact(text: &str, key: &str) -> String {
    if key.len() < 8 {
        text.to_string()
    } else {
        text.replace(key, "[key]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_checked_and_redacted() {
        assert!(valid("sk-ant-api03-AbCdEf_0123456789-xyz"));
        assert!(!valid("short"));
        assert!(!valid("sk-ant-api03-has space in it......"));
        assert!(!valid("sk-ant-api03-quote\"; rm -rf /......."));
        assert_eq!(
            redact(
                "bad key sk-ant-api03-AbCdEf_0123456789 here",
                "sk-ant-api03-AbCdEf_0123456789"
            ),
            "bad key [key] here"
        );
    }
}
