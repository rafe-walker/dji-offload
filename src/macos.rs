//! The macOS glue: notifications, ejecting, and the launchd agents: either
//! the one that runs the offload every time a drive mounts, or the one that
//! starts the menu-bar app at login (never both).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::bundle;

pub const LABEL: &str = "io.github.rafe-walker.dji-offload";
/// The menu-bar app (`dji-offload menubar`), started at login.
pub const MENUBAR_LABEL: &str = "io.github.rafe-walker.dji-offload.menubar";
/// The overnight drafts job (`dji-offload nightly`), run on a schedule.
pub const NIGHTLY_LABEL: &str = "io.github.rafe-walker.dji-offload.nightly";

/// Escape text for use inside an AppleScript string literal.
pub fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', " ")
}

pub fn notify(title: &str, message: &str) {
    println!("{title}: {message}");
    if cfg!(target_os = "macos") {
        let script = format!(
            "display notification \"{}\" with title \"{}\" sound name \"Glass\"",
            applescript_escape(message),
            applescript_escape(title)
        );
        let _ = Command::new("osascript").args(["-e", &script]).status();
    }
}

fn alert_script(title: &str, message: &str) -> String {
    format!(
        "display alert \"{}\" message \"{}\" buttons {{\"OK\"}} default button \"OK\"",
        applescript_escape(title),
        applescript_escape(message)
    )
}

/// A message that stays on screen until the user clicks OK (a notification
/// is easy to miss). Prints it too. The returned child is the open dialog:
/// the caller waits for it before exiting, because launchd would otherwise
/// close it along with the finished run. `None` off macOS.
pub fn alert(title: &str, message: &str) -> Option<std::process::Child> {
    println!("{title}: {message}");
    if !cfg!(target_os = "macos") {
        return None;
    }
    Command::new("osascript")
        .args(["-e", &alert_script(title, message)])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()
}

pub fn eject(mount: &Path) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    let out = Command::new("diskutil").arg("eject").arg(mount).output()?;
    if !out.status.success() {
        bail!(
            "diskutil eject: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn plist_for(label: &str) -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home")?
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist")))
}

fn agent_plist() -> Result<PathBuf> {
    plist_for(LABEL)
}

fn uid() -> String {
    Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "501".into())
}

/// Copy this binary to `<state>/bin/dji-offload`. Written beside the old
/// one and renamed over it, so a copy that is running keeps its file.
fn install_binary(state: &Path) -> Result<PathBuf> {
    let bin_dir = state.join("bin");
    fs::create_dir_all(&bin_dir)?;
    let bin = bin_dir.join("dji-offload");
    let me = std::env::current_exe()?;
    if me != bin {
        let tmp = bin_dir.join(".dji-offload.new");
        fs::copy(&me, &tmp).context("copying the binary into place")?;
        fs::rename(&tmp, &bin).context("copying the binary into place")?;
    }
    Ok(bin)
}

fn log_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home")?
        .join("Library/Logs/dji-offload.log"))
}

fn plist_text(label: &str, bin: &Path, args: &[&str], keys: &str) -> Result<String> {
    let args: String = args
        .iter()
        .map(|a| format!("\n    <string>{a}</string>"))
        .collect();
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>{args}
  </array>
{keys}
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        bin = bin.display(),
        log = log_path()?.display()
    ))
}

/// Write the agent's plist and, when `start`, (re)load it into launchd.
fn write_agent(label: &str, text: &str, start: bool) -> Result<PathBuf> {
    let path = plist_for(label)?;
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, text)?;
    if start && cfg!(target_os = "macos") {
        let domain = format!("gui/{}", uid());
        let _ = Command::new("launchctl")
            .args(["bootout", &domain])
            .arg(&path)
            .output();
        let out = Command::new("launchctl")
            .args(["bootstrap", &domain])
            .arg(&path)
            .output()?;
        if !out.status.success() {
            bail!(
                "launchctl bootstrap: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    Ok(path)
}

/// Remove an agent. With `stop`, also unload it from launchd, which stops
/// its process; without, it keeps running until logout and does not start
/// again.
fn remove_agent(label: &str, stop: bool) -> Result<()> {
    let path = plist_for(label)?;
    if stop && cfg!(target_os = "macos") {
        let domain = format!("gui/{}", uid());
        let _ = Command::new("launchctl")
            .args(["bootout", &domain])
            .arg(&path)
            .output();
    }
    if path.exists() {
        fs::remove_file(&path)?;
    }
    Ok(())
}

/// Is this process the one launchd started for `label`?
pub fn running_as(label: &str) -> bool {
    std::env::var("XPC_SERVICE_NAME").is_ok_and(|v| v == label)
}

/// Copy this binary somewhere stable and register a launchd agent with
/// `StartOnMount`, so macOS runs `dji-offload run --auto` on every mount.
/// Switches off the menu-bar agent, so the two never both run.
pub fn install(state: &Path) -> Result<PathBuf> {
    let bin = install_binary(state)?;
    let keys = "  <key>StartOnMount</key><true/>\n  <key>RunAtLoad</key><false/>";
    let path = write_agent(
        LABEL,
        &plist_text(LABEL, &bin, &["run", "--auto"], keys)?,
        true,
    )?;
    remove_agent(MENUBAR_LABEL, !running_as(MENUBAR_LABEL))?;
    Ok(path)
}

/// Menu-bar mode: a launchd agent that starts `dji-offload menubar` at login
/// and restarts it if it crashes (not after Quit). The menu-bar app watches
/// for the drone itself, so the `StartOnMount` agent is removed. With
/// `start`, the app is (re)started now.
pub fn install_menubar(state: &Path, start: bool) -> Result<PathBuf> {
    // The state copy stays: the Terminal shortcut points at it.
    install_binary(state)?;
    let home = dirs::home_dir().context("no home")?;
    let apps = bundle::apps_dir(&home, bundle::dir_writable);
    fs::create_dir_all(&apps)?;
    let me = std::env::current_exe()?;
    let app = bundle::create(&me, &apps, env!("CARGO_PKG_VERSION"), None)?;
    let bin = bundle::exe_in(&app);
    // Not while running from this very bundle: nothing was replaced, and
    // re-signing a live binary is asking for trouble.
    if me != bin
        && let Err(why) = bundle::sign(&app)
    {
        eprintln!(
            "warning: could not sign {} ({why}); it runs unsigned",
            app.display()
        );
    }
    println!("App: {}", app.display());
    remove_agent(LABEL, true)?;
    let keys = "  <key>RunAtLoad</key><true/>\n  <key>KeepAlive</key>\n  <dict><key>SuccessfulExit</key><false/></dict>\n  <key>LimitLoadToSessionType</key><string>Aqua</string>";
    write_agent(
        MENUBAR_LABEL,
        &plist_text(MENUBAR_LABEL, &bin, &["menubar"], keys)?,
        start,
    )
}

/// Remove both agents (a running menu-bar app quits) and the app bundle.
pub fn uninstall() -> Result<()> {
    remove_agent(NIGHTLY_LABEL, true)?;
    remove_agent(LABEL, true)?;
    remove_agent(MENUBAR_LABEL, !running_as(MENUBAR_LABEL))?;
    let home = dirs::home_dir().context("no home")?;
    // The agents are gone either way; a bundle we cannot delete is a warning.
    match bundle::remove(&bundle::candidate_dirs(&home)) {
        Ok(gone) => gone
            .iter()
            .for_each(|app| println!("Removed {}", app.display())),
        Err(e) => eprintln!("warning: {e:#}"),
    }
    Ok(())
}

/// `02:30` -> (2, 30).
pub fn parse_at(s: &str) -> Result<(u32, u32)> {
    let bad = || anyhow::anyhow!("--at takes a time like 02:30 (24-hour)");
    let (h, m) = s.trim().split_once(':').ok_or_else(bad)?;
    let (h, m): (u32, u32) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    if h > 23 || m > 59 {
        return Err(bad());
    }
    Ok((h, m))
}

fn nightly_log_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home")?
        .join("Library/Logs/dji-offload-nightly.log"))
}

/// The nightly agent's plist: `dji-offload nightly` every day at `hour:minute`
/// (launchd runs a missed time when the Mac wakes), at low priority.
pub fn nightly_plist_text(bin: &Path, hour: u32, minute: u32, log: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{NIGHTLY_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>nightly</string>
  </array>
  <key>StartCalendarInterval</key>
  <dict>
    <key>Hour</key><integer>{hour}</integer>
    <key>Minute</key><integer>{minute}</integer>
  </dict>
  <key>RunAtLoad</key><false/>
  <key>Nice</key><integer>10</integer>
  <key>LowPriorityIO</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        bin = bin.display(),
        log = log.display()
    )
}

/// Install the nightly agent (the other agents are left as they are).
pub fn install_nightly(state: &Path, at: &str) -> Result<PathBuf> {
    let (h, m) = parse_at(at)?;
    let bin = install_binary(state)?;
    write_agent(
        NIGHTLY_LABEL,
        &nightly_plist_text(&bin, h, m, &nightly_log_path()?),
        true,
    )
}

/// Remove only the nightly agent.
pub fn uninstall_nightly() -> Result<()> {
    remove_agent(NIGHTLY_LABEL, true)
}

pub fn nightly_installed() -> bool {
    plist_for(NIGHTLY_LABEL)
        .map(|p| p.exists())
        .unwrap_or(false)
}

/// The `StartOnMount` agent (`run --auto` on every mount) is installed.
pub fn installed() -> bool {
    agent_plist().map(|p| p.exists()).unwrap_or(false)
}

/// The menu-bar app starts at login.
pub fn menubar_installed() -> bool {
    plist_for(MENUBAR_LABEL)
        .map(|p| p.exists())
        .unwrap_or(false)
}

/// `~/.local/bin/dji-offload` -> the installed binary, so `dji-offload` works
/// in Terminal. Adds `~/.local/bin` to PATH in ~/.zprofile if no shell
/// startup file mentions it yet. Returns the shortcut path.
pub fn add_shortcut(bin: &Path) -> Result<PathBuf> {
    let home = dirs::home_dir().context("no home")?;
    let dir = home.join(".local/bin");
    fs::create_dir_all(&dir)?;
    let link = dir.join("dji-offload");
    if link.symlink_metadata().is_ok() {
        fs::remove_file(&link)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(bin, &link).context("creating the shortcut")?;
    let mentioned = [
        ".zshrc",
        ".zprofile",
        ".bash_profile",
        ".bashrc",
        ".profile",
    ]
    .iter()
    .filter_map(|f| fs::read_to_string(home.join(f)).ok())
    .any(|t| {
        t.lines()
            .any(|l| !l.trim_start().starts_with('#') && l.contains(".local/bin"))
    });
    if !mentioned {
        let mut text = fs::read_to_string(home.join(".zprofile")).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("# added by dji-offload: lets you type `dji-offload` in Terminal\nexport PATH=\"$HOME/.local/bin:$PATH\"\n");
        fs::write(home.join(".zprofile"), text)?;
    }
    Ok(link)
}

/// Remove the shortcut if it points at our binary.
pub fn remove_shortcut() -> Result<()> {
    let link = dirs::home_dir()
        .context("no home")?
        .join(".local/bin/dji-offload");
    if let Ok(target) = fs::read_link(&link)
        && target
            .to_string_lossy()
            .contains("dji-offload/bin/dji-offload")
    {
        fs::remove_file(&link)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applescript_text_is_escaped() {
        assert_eq!(applescript_escape("a \"b\" \\c"), "a \\\"b\\\" \\\\c");
        assert_eq!(applescript_escape("x\ny"), "x\\ny");
        let s = alert_script("T\" & (do shell script \"x\") & \"", "m");
        assert!(!s.contains("T\" &"), "{s}");
        assert!(s.contains("T\\\" &"), "{s}");
    }
}

#[cfg(test)]
mod agent_tests {
    use super::*;

    #[test]
    fn the_two_agents_differ_as_intended() {
        let bin = Path::new("/x/bin/dji-offload");
        let mount = plist_text(
            LABEL,
            bin,
            &["run", "--auto"],
            "  <key>StartOnMount</key><true/>",
        )
        .unwrap();
        assert!(
            mount.contains("<string>run</string>\n    <string>--auto</string>")
                && mount.contains("StartOnMount")
        );
        let keys = "  <key>RunAtLoad</key><true/>";
        let mb = plist_text(MENUBAR_LABEL, bin, &["menubar"], keys).unwrap();
        assert!(
            mb.contains(&format!("<string>{MENUBAR_LABEL}</string>"))
                && mb.contains("<string>menubar</string>")
        );
        assert!(!mb.contains("StartOnMount"));
        assert_ne!(plist_for(LABEL).unwrap(), plist_for(MENUBAR_LABEL).unwrap());
    }
}

#[cfg(test)]
mod nightly_tests {
    use super::*;

    #[test]
    fn nightly_plist_is_stable() {
        let text = nightly_plist_text(
            Path::new("/Users/x/Library/Application Support/dji-offload/bin/dji-offload"),
            2,
            30,
            Path::new("/Users/x/Library/Logs/dji-offload-nightly.log"),
        );
        let want = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>io.github.rafe-walker.dji-offload.nightly</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/x/Library/Application Support/dji-offload/bin/dji-offload</string>
    <string>nightly</string>
  </array>
  <key>StartCalendarInterval</key>
  <dict>
    <key>Hour</key><integer>2</integer>
    <key>Minute</key><integer>30</integer>
  </dict>
  <key>RunAtLoad</key><false/>
  <key>Nice</key><integer>10</integer>
  <key>LowPriorityIO</key><true/>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>/Users/x/Library/Logs/dji-offload-nightly.log</string>
  <key>StandardErrorPath</key><string>/Users/x/Library/Logs/dji-offload-nightly.log</string>
</dict>
</plist>
"#;
        assert_eq!(text, want);
    }

    #[test]
    fn at_times_are_checked() {
        assert_eq!(parse_at("02:30").unwrap(), (2, 30));
        assert_eq!(parse_at(" 23:59 ").unwrap(), (23, 59));
        assert_eq!(parse_at("0:05").unwrap(), (0, 5));
        for bad in ["24:00", "2:60", "2", "ab:cd", "", "02:30:00", "-1:00"] {
            assert!(parse_at(bad).is_err(), "{bad}");
        }
    }
}
