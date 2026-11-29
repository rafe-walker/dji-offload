//! The DJI developer app key. It lives in the macOS Keychain (generic
//! password, service `dji-log-parser-api-key`) or the `DJI_API_KEY`
//! environment variable. It is never printed, logged or put in an error.

use std::io::{BufRead, IsTerminal};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

pub const SERVICE: &str = "dji-log-parser-api-key";
const ACCOUNT: &str = "dji-offload";
const ENV: &str = "DJI_API_KEY";

pub const HELP: &str = "No DJI app key found. Store one with `dji-offload logs set-key` (type or pipe it in; \
    it goes into the macOS Keychain) or set DJI_API_KEY. Create a key at developer.dji.com (CREATE APP, type Open API).";

/// The key from the environment, else the Keychain.
pub fn api_key() -> Result<String> {
    if let Ok(k) = std::env::var(ENV) {
        let k = k.trim().to_string();
        if !k.is_empty() {
            return Ok(k);
        }
    }
    let out = Command::new("security")
        .args(["find-generic-password", "-s", SERVICE, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    if let Ok(o) = out
        && o.status.success()
    {
        let k = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !k.is_empty() {
            return Ok(k);
        }
    }
    bail!(HELP)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyState {
    Found,
    /// The Keychain item exists but cannot be read here (login keychain locked, e.g. over SSH).
    Locked,
    Missing,
}

/// Whether a key is available. The value is read (so a locked keychain shows up)
/// but its output is captured and dropped, never printed.
pub fn key_state() -> KeyState {
    if std::env::var(ENV)
        .map(|k| !k.trim().is_empty())
        .unwrap_or(false)
    {
        return KeyState::Found;
    }
    // Without -w, `security` prints attributes only, never the password.
    let exists = Command::new("security")
        .args(["find-generic-password", "-s", SERVICE])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !exists {
        return KeyState::Missing;
    }
    let readable = Command::new("security")
        .args(["find-generic-password", "-s", SERVICE, "-w"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map(|o| o.status.success() && !o.stdout.iter().all(|b| b.is_ascii_whitespace()))
        .unwrap_or(false);
    if readable {
        KeyState::Found
    } else {
        KeyState::Locked
    }
}

/// Check a pasted key without ever echoing it back.
pub fn validate(key: &str) -> Result<String> {
    let k = key.trim();
    if k.is_empty() {
        bail!("no key received on stdin");
    }
    if k.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("that does not look like a key (it contains spaces or control characters)");
    }
    Ok(k.to_string())
}

/// Read one line from stdin (hiding typing on a terminal) and store it in the Keychain.
pub fn set_key_from_stdin() -> Result<()> {
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprintln!("Paste the DJI app key and press Return (it will not be shown):");
        let _ = Command::new("stty").arg("-echo").status();
    }
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if tty {
        let _ = Command::new("stty").arg("echo").status();
        eprintln!();
    }
    read.context("reading the key from stdin")?;
    let key = validate(&line)?;
    store(&key)
}

fn store(key: &str) -> Result<()> {
    // The key goes to `security` as its -w value; it is never passed to this program as an argument.
    let st = Command::new("security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            SERVICE,
            "-a",
            ACCOUNT,
            "-w",
            key,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("running `security` (the key can only be stored on macOS)")?;
    if !st.success() {
        bail!("the Keychain refused the key ({st})");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_without_echoing() {
        assert_eq!(validate("  abc123\n").unwrap(), "abc123");
        let e = validate("secret key with spaces").unwrap_err().to_string();
        assert!(!e.contains("secret"), "{e}");
        assert!(validate("   \n").is_err());
    }
}
