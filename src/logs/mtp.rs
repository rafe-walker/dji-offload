//! Pulling logs off the DJI RC 2 over USB with the Homebrew `libmtp` command
//! line tools. `pull` is read-only. The only write is `delete_file`, used by
//! `logs clear-controller` for logs the archive has verified.
//!
//! Tools used (all from `brew install libmtp`):
//! - `mtp-detect`: is an MTP device attached? Prints `Found N device(s):` or
//!   `No raw devices found.`
//! - `mtp-folders`: folder tree, lines `<folder id>\t<indent><name>`.
//! - `mtp-files`: every file as a block `File ID: n`, `Filename: f`,
//!   `File size n (0x..) bytes`, `Parent ID: n`, `Storage ID: 0x..`.
//! - `mtp-getfile <file id> <local path>`: download one file.
//! - `mtp-delfile -n <file id>`: delete one file by numeric id (clearing only).

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::archive::is_log_name;

pub const MISSING_HELP: &str = "The libmtp tools are not installed. Run `brew install libmtp`, or copy the \
    FlightRecord files off the controller by hand with OpenMTP into ~/Drone/flight-logs/FlightRecord \
    and run `dji-offload logs import`.";

const DELFILE: &str = "mtp-delfile";
const TOOLS: [&str; 4] = ["mtp-detect", "mtp-folders", "mtp-files", "mtp-getfile"];

/// Where to find the tools. `dir` overrides the search (used by tests).
#[derive(Debug, Clone, Default)]
pub struct Tools {
    pub dir: Option<PathBuf>,
}

impl Tools {
    fn find(&self, name: &str) -> Option<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        match &self.dir {
            Some(d) => dirs.push(d.clone()),
            None => {
                if let Some(p) = std::env::var_os("PATH") {
                    dirs.extend(std::env::split_paths(&p));
                }
                // launchd and GUI launches have a short PATH
                dirs.push("/opt/homebrew/bin".into());
                dirs.push("/usr/local/bin".into());
            }
        }
        dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
    }

    /// Path of `mtp-delfile`, needed only for clearing the controller.
    pub fn delfile(&self) -> Option<PathBuf> {
        self.find(DELFILE)
    }

    /// Paths of all four tools, or the names of those missing.
    pub fn resolve(&self) -> Result<[PathBuf; 4], Vec<&'static str>> {
        let found: Vec<Option<PathBuf>> = TOOLS.iter().map(|t| self.find(t)).collect();
        let missing: Vec<&'static str> = TOOLS.iter().zip(&found).filter(|(_, f)| f.is_none()).map(|(t, _)| *t).collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        let mut it = found.into_iter().flatten();
        Ok([it.next().unwrap(), it.next().unwrap(), it.next().unwrap(), it.next().unwrap()])
    }
}

/// Run a tool with a deadline, returning stdout (stderr is folded in on failure).
fn run(bin: &Path, args: &[&str], limit: Duration) -> Result<String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", bin.display()))?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{} did not finish in {} s; unplug and replug the controller and try again", bin.display(), limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();
    if !status.success() {
        let tail: String = stderr.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
        bail!(
            "{} failed ({status}){}",
            bin.file_name().unwrap_or_default().to_string_lossy(),
            if tail.is_empty() { String::new() } else { format!(": {tail}") }
        );
    }
    Ok(stdout)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteFile {
    pub id: u32,
    pub name: String,
    pub size: u64,
    pub parent: u32,
}

/// Parse `mtp-files` output into files.
pub fn parse_files(out: &str) -> Vec<RemoteFile> {
    let mut files = Vec::new();
    let mut cur: Option<RemoteFile> = None;
    let flush = |cur: &mut Option<RemoteFile>, files: &mut Vec<RemoteFile>| {
        if let Some(f) = cur.take()
            && !f.name.is_empty()
        {
            files.push(f);
        }
    };
    for line in out.lines() {
        if let Some(id) = line.strip_prefix("File ID:") {
            flush(&mut cur, &mut files);
            if let Ok(id) = id.trim().parse() {
                cur = Some(RemoteFile { id, name: String::new(), size: 0, parent: 0 });
            }
        } else if let Some(f) = cur.as_mut() {
            let t = line.trim();
            if let Some(n) = t.strip_prefix("Filename:") {
                f.name = n.trim().to_string();
            } else if let Some(s) = t.strip_prefix("File size ") {
                f.size = s.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
            } else if let Some(p) = t.strip_prefix("Parent ID:") {
                f.parent = p.trim().parse().unwrap_or(0);
            }
        }
    }
    flush(&mut cur, &mut files);
    files
}

/// Parse `mtp-folders` output into (folder id, name).
pub fn parse_folders(out: &str) -> Vec<(u32, String)> {
    out.lines()
        .filter_map(|l| {
            let (id, name) = l.split_once('\t')?;
            Some((id.trim().parse().ok()?, name.trim().to_string()))
        })
        .collect()
}

/// Ids of folders named `FlightRecord` (DJI Fly and DJI Pilot both use it).
pub fn flight_record_folders(folders: &[(u32, String)]) -> HashSet<u32> {
    folders.iter().filter(|(_, n)| n.eq_ignore_ascii_case("FlightRecord")).map(|(id, _)| *id).collect()
}

/// Log files that sit directly in a FlightRecord folder.
pub fn select_logs(files: Vec<RemoteFile>, folders: &HashSet<u32>) -> Vec<RemoteFile> {
    files.into_iter().filter(|f| folders.contains(&f.parent) && is_log_name(&f.name)).collect()
}

#[derive(Debug)]
pub struct PullReport {
    /// Device line from `mtp-detect`.
    pub device: String,
    pub listed: usize,
    pub downloaded: usize,
    pub skipped_known: usize,
    pub errors: Vec<String>,
}

#[derive(Debug)]
pub enum PullError {
    MissingTools(Vec<&'static str>),
    NoDevice,
    Other(anyhow::Error),
}

impl std::fmt::Display for PullError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PullError::MissingTools(m) => write!(f, "missing {}. {MISSING_HELP}", m.join(", ")),
            PullError::NoDevice => write!(
                f,
                "No controller found over USB. Plug in the RC 2, unlock it, choose file transfer (MTP) on its USB prompt, \
                 and close OpenMTP or Android File Transfer if they are open (only one program can use the controller at a time)."
            ),
            PullError::Other(e) => write!(f, "{e:#}"),
        }
    }
}
impl std::error::Error for PullError {}

impl From<anyhow::Error> for PullError {
    fn from(e: anyhow::Error) -> Self {
        PullError::Other(e)
    }
}

const LIST_LIMIT: Duration = Duration::from_secs(180);
/// Pause before (re)listing the controller; zero in tests.
#[cfg(not(test))]
const RETRY_PAUSE: Duration = Duration::from_secs(1);
#[cfg(test)]
const RETRY_PAUSE: Duration = Duration::ZERO;
const GET_LIMIT: Duration = Duration::from_secs(300);

/// One-line device description if an MTP device is attached.
pub fn detect(tools: &Tools) -> Result<String, PullError> {
    let [detect, ..] = tools.resolve().map_err(PullError::MissingTools)?;
    let out = run(&detect, &[], Duration::from_secs(60))?;
    if out.contains("No raw devices found") {
        return Err(PullError::NoDevice);
    }
    let line = out.lines().skip_while(|l| !l.contains("Found ") || !l.contains("device(s)")).nth(1);
    match line {
        Some(l) => Ok(l.trim().to_string()),
        None if out.contains("device(s)") => Ok("MTP device".into()),
        None => Err(PullError::Other(anyhow::anyhow!("mtp-detect gave no device list"))),
    }
}

/// Device line and the FlightRecord logs on the controller, with retries
/// (the RC 2's MTP listing is flaky).
pub fn list_logs(tools: &Tools) -> Result<(String, Vec<RemoteFile>), PullError> {
    let device = detect(tools)?;
    let [_, folders_bin, files_bin, _] = tools.resolve().map_err(PullError::MissingTools)?;
    // The RC 2 sometimes answers the folder listing with nothing (more often
    // right after another tool let go of it): wait a moment and ask again.
    let mut fr = HashSet::new();
    for attempt in 0..4 {
        std::thread::sleep(RETRY_PAUSE * if attempt == 0 { 1 } else { 2 });
        fr = flight_record_folders(&parse_folders(&run(&folders_bin, &[], LIST_LIMIT)?));
        if !fr.is_empty() {
            break;
        }
    }
    if fr.is_empty() {
        return Err(PullError::Other(anyhow::anyhow!(
            "no FlightRecord folder on the controller. Open DJI Fly on it and fly or open a flight once, then try again."
        )));
    }
    // Same flakiness for the file listing.
    let mut logs = Vec::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(RETRY_PAUSE * 2);
        }
        logs = select_logs(parse_files(&run(&files_bin, &[], LIST_LIMIT)?), &fr);
        if !logs.is_empty() {
            break;
        }
    }
    Ok((device, logs))
}

/// Delete one file from the controller by id (`mtp-delfile -n <id>`), one retry.
pub fn delete_file(tools: &Tools, id: u32) -> Result<()> {
    let Some(bin) = tools.delfile() else {
        bail!("mtp-delfile is not installed (it ships with `brew install libmtp`)");
    };
    let id = id.to_string();
    let del = || run(&bin, &["-n", &id], GET_LIMIT).map(|_| ());
    del().or_else(|_| {
        std::thread::sleep(RETRY_PAUSE * 2);
        del()
    })
}

/// List FlightRecord logs on the controller and download those not already
/// known (`known(name, size)`) into `staging`.
pub fn pull(tools: &Tools, staging: &Path, known: &dyn Fn(&str, u64) -> bool) -> Result<PullReport, PullError> {
    let (device, logs) = list_logs(tools)?;
    let [_, _, _, get_bin] = tools.resolve().map_err(PullError::MissingTools)?;
    let mut rep = PullReport { device, listed: logs.len(), downloaded: 0, skipped_known: 0, errors: vec![] };
    std::fs::create_dir_all(staging).map_err(|e| PullError::Other(e.into()))?;
    for f in logs {
        if known(&f.name, f.size) {
            rep.skipped_known += 1;
            continue;
        }
        // File names come from the controller: only ever use the last component.
        let Some(safe) = Path::new(&f.name).file_name().map(|n| n.to_owned()) else {
            continue;
        };
        let dest = staging.join(&safe);
        let partial = staging.join(format!(".{}.partial", safe.to_string_lossy()));
        let _ = std::fs::remove_file(&partial);
        let id = f.id.to_string();
        let get = || {
            run(&get_bin, &[&id, &partial.display().to_string()], GET_LIMIT).and_then(|_| {
                let got = std::fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
                if got != f.size {
                    bail!("incomplete download ({got} of {} bytes)", f.size);
                }
                std::fs::rename(&partial, &dest)?;
                Ok(())
            })
        };
        // One more try after a pause: the controller drops a session now and then.
        let res = get().or_else(|_| {
            let _ = std::fs::remove_file(&partial);
            std::thread::sleep(RETRY_PAUSE * 2);
            get()
        });
        match res {
            Ok(()) => rep.downloaded += 1,
            Err(e) => {
                let _ = std::fs::remove_file(&partial);
                rep.errors.push(format!("{}: {e:#}", f.name));
            }
        }
    }
    Ok(rep)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    const FILES: &str = "libmtp version: 1.1.22\n\nmtp-files: Successfully connected\n\
Listing File Information on Device with name: RC 2 [SN:FAKE]\n\
File ID: 101\n   Filename: FlightRecord_2026-04-28_[18-27-06].txt\n   File size 1234 (0x00000000000004D2) bytes\n   Parent ID: 50\n   Storage ID: 0x00010001\n   Filetype: Unknown filetype\n\
File ID: 102\n   Filename: FlightRecord_2026-04-28_[19-00-00].txt\n   File size 5 (0x0000000000000005) bytes\n   Parent ID: 50\n   Storage ID: 0x00010001\n   Filetype: Unknown filetype\n\
File ID: 103\n   Filename: photo.jpg\n   File size 9 (0x0000000000000009) bytes\n   Parent ID: 50\n   Storage ID: 0x00010001\n   Filetype: JPEG\n\
File ID: 104\n   Filename: FlightRecord_2026-04-28_[20-00-00].txt\n   File size 7 (0x0000000000000007) bytes\n   Parent ID: 99\n   Storage ID: 0x00010001\n   Filetype: Unknown filetype\nOK.\n";
    const FOLDERS: &str = "Attempting to connect device(s)\nmtp-folders: Successfully connected\nFriendly name: RC 2\nStorage: Internal storage\n\
10\tAndroid\n20\t  data\n30\t    dji.go.v5\n40\t      files\n50\t        FlightRecord\n60\t        MCDatFlightRecords\n99\tOther\nOK.\n";

    fn script(dir: &Path, name: &str, body: &str) {
        let p = dir.join(name);
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A directory of fake libmtp tools. `device` false makes mtp-detect say nothing is attached.
    fn fake_tools(device: bool) -> (tempfile::TempDir, Tools) {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("bin");
        fs::create_dir_all(&t).unwrap();
        let detect = if device {
            "echo 'Listing raw device(s)'; echo '   Found 1 device(s):'; echo '   DJI: RC 2 (2ca3:0020) @ bus 1, dev 4'; echo 'Attempting to connect device(s)'"
        } else {
            "echo 'Listing raw device(s)'; echo '   No raw devices found.'"
        };
        script(&t, "mtp-detect", detect);
        let q = |s: &str| s.replace('\'', "'\\''");
        script(&t, "mtp-folders", &format!("printf '%s' '{}'", q(FOLDERS)));
        script(&t, "mtp-files", &format!("printf '%s' '{}'", q(FILES)));
        // mtp-getfile ID PATH: write 1234 bytes for 101, 5 bytes for 102, and a short file for anything else
        script(
            &t,
            "mtp-getfile",
            "case \"$1\" in 101) head -c 1234 /dev/zero > \"$2\";; 102) printf 'hello' > \"$2\";; *) printf 'x' > \"$2\";; esac; echo Getting",
        );
        (d, Tools { dir: Some(t) })
    }

    #[test]
    fn parses_libmtp_output() {
        let files = parse_files(FILES);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0], RemoteFile { id: 101, name: "FlightRecord_2026-04-28_[18-27-06].txt".into(), size: 1234, parent: 50 });
        let fr = flight_record_folders(&parse_folders(FOLDERS));
        assert_eq!(fr, HashSet::from([50]));
        let logs = select_logs(files, &fr);
        assert_eq!(logs.iter().map(|f| f.id).collect::<Vec<_>>(), vec![101, 102], "only log names directly inside FlightRecord");
    }

    #[test]
    fn missing_tools_say_how_to_install() {
        let d = tempfile::tempdir().unwrap();
        let tools = Tools { dir: Some(d.path().to_path_buf()) };
        let st = tempfile::tempdir().unwrap();
        let e = pull(&tools, st.path(), &|_, _| false).unwrap_err();
        assert!(matches!(e, PullError::MissingTools(ref m) if m.len() == 4));
        let msg = e.to_string();
        assert!(msg.contains("brew install libmtp") && msg.contains("OpenMTP") && msg.contains("logs import"), "{msg}");
    }

    #[test]
    fn no_device_is_a_clear_message() {
        let (_d, tools) = fake_tools(false);
        let st = tempfile::tempdir().unwrap();
        let e = pull(&tools, st.path(), &|_, _| false).unwrap_err();
        assert!(matches!(e, PullError::NoDevice));
        assert!(e.to_string().contains("RC 2"));
        assert_eq!(fs::read_dir(st.path()).unwrap().count(), 0);
    }

    #[test]
    fn downloads_only_new_logs_into_staging() {
        let (_d, tools) = fake_tools(true);
        assert!(detect(&tools).unwrap().contains("RC 2"));
        let st = tempfile::tempdir().unwrap();
        let stage = st.path().join("stage");
        // 102 is already in the archive
        let rep = pull(&tools, &stage, &|n, s| n.contains("19-00-00") && s == 5).unwrap();
        assert_eq!((rep.listed, rep.downloaded, rep.skipped_known), (2, 1, 1), "{rep:?}");
        assert!(rep.errors.is_empty());
        let got = stage.join("FlightRecord_2026-04-28_[18-27-06].txt");
        assert_eq!(fs::metadata(got).unwrap().len(), 1234);
        assert_eq!(fs::read_dir(&stage).unwrap().count(), 1, "no partial files left");
    }

    #[test]
    fn a_short_download_is_discarded() {
        let (_d, tools) = fake_tools(true);
        let t = tools.dir.clone().unwrap();
        script(&t, "mtp-getfile", "printf 'x' > \"$2\"");
        let st = tempfile::tempdir().unwrap();
        let rep = pull(&tools, st.path(), &|_, _| false).unwrap();
        assert_eq!(rep.downloaded, 0);
        assert_eq!(rep.errors.len(), 2);
        assert!(rep.errors[0].contains("incomplete"));
        assert_eq!(fs::read_dir(st.path()).unwrap().count(), 0);
    }
}
