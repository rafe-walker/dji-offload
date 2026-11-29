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
        let missing: Vec<&'static str> = TOOLS
            .iter()
            .zip(&found)
            .filter(|(_, f)| f.is_none())
            .map(|(t, _)| *t)
            .collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        let mut it = found.into_iter().flatten();
        Ok([
            it.next().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
        ])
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
            bail!(
                "{} did not finish in {} s; unplug and replug the controller and try again",
                bin.display(),
                limit.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = t_out.join().unwrap_or_default();
    let stderr = t_err.join().unwrap_or_default();
    if !status.success() {
        let tail: String = stderr
            .lines()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        bail!(
            "{} failed ({status}){}",
            bin.file_name().unwrap_or_default().to_string_lossy(),
            if tail.is_empty() {
                String::new()
            } else {
                format!(": {tail}")
            }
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
                cur = Some(RemoteFile {
                    id,
                    name: String::new(),
                    size: 0,
                    parent: 0,
                });
            }
        } else if let Some(f) = cur.as_mut() {
            let t = line.trim();
            if let Some(n) = t.strip_prefix("Filename:") {
                f.name = n.trim().to_string();
            } else if let Some(s) = t.strip_prefix("File size ") {
                f.size = s
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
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
    folders
        .iter()
        .filter(|(_, n)| n.eq_ignore_ascii_case("FlightRecord"))
        .map(|(id, _)| *id)
        .collect()
}

/// Log files that sit directly in a FlightRecord folder.
pub fn select_logs(files: Vec<RemoteFile>, folders: &HashSet<u32>) -> Vec<RemoteFile> {
    files
        .into_iter()
        .filter(|f| folders.contains(&f.parent) && is_log_name(&f.name))
        .collect()
}

#[derive(Debug)]
pub struct PullReport {
    /// Device line from `mtp-detect`.
    pub device: String,
    pub listed: usize,
    pub downloaded: usize,
    pub skipped_known: usize,
    pub errors: Vec<String>,
    pub usage: ControllerUsage,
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
    detect_full(tools).map(|(line, _)| line)
}

/// The controller's own version string from `mtp-detect` (`Device version:`),
/// if a controller is plugged in and reports one.
pub fn device_version(tools: &Tools) -> Option<String> {
    let (_, out) = detect_full(tools).ok()?;
    parse_device_version(&out)
}

/// First non-empty `Device version:` value in `mtp-detect` output.
pub fn parse_device_version(out: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let v = l.trim().strip_prefix("Device version:")?.trim();
        (!v.is_empty()).then(|| v.to_string())
    })
}

/// Device line plus the whole `mtp-detect` output (it carries storage sizes).
fn detect_full(tools: &Tools) -> Result<(String, String), PullError> {
    let [detect, ..] = tools.resolve().map_err(PullError::MissingTools)?;
    let out = run(&detect, &[], Duration::from_secs(60))?;
    if out.contains("No raw devices found") {
        return Err(PullError::NoDevice);
    }
    let line = device_line(&out)?;
    Ok((line, out))
}

fn device_line(out: &str) -> Result<String, PullError> {
    let line = out
        .lines()
        .skip_while(|l| !l.contains("Found ") || !l.contains("device(s)"))
        .nth(1);
    match line {
        Some(l) => Ok(l.trim().to_string()),
        None if out.contains("device(s)") => Ok("MTP device".into()),
        None => Err(PullError::Other(anyhow::anyhow!(
            "mtp-detect gave no device list"
        ))),
    }
}

/// Storage sizes and DJI Fly preview-cache size on the controller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ControllerUsage {
    /// Total storage in bytes, if `mtp-detect` reported it.
    pub capacity: Option<u64>,
    pub free: Option<u64>,
    /// Bytes under any `MediaCaches` folder; `None` when there is no such folder.
    pub cache_bytes: Option<u64>,
}

/// What one listing pass learned about the controller.
#[derive(Debug)]
pub struct Listing {
    pub device: String,
    pub logs: Vec<RemoteFile>,
    pub usage: ControllerUsage,
}

/// First number after `key` (e.g. `MaxCapacity:`) in `mtp-detect` output.
fn number_after(out: &str, key: &str) -> Option<u64> {
    let rest = &out[out.find(key)? + key.len()..];
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// (capacity, free) of the first storage in `mtp-detect` output. Anything odd gives `None`.
pub fn parse_storage(detect_out: &str) -> (Option<u64>, Option<u64>) {
    (
        number_after(detect_out, "MaxCapacity:"),
        number_after(detect_out, "FreeSpaceInBytes:"),
    )
}

/// Ids of every folder named `MediaCaches` and all folders below one, read from
/// the indentation in `mtp-folders` output (`<id>\t<indent><name>`).
pub fn cache_folders(folders_out: &str) -> HashSet<u32> {
    let mut found = HashSet::new();
    // (indent, in_cache) of the open ancestors
    let mut stack: Vec<(usize, bool)> = Vec::new();
    for line in folders_out.lines() {
        let Some((id, rest)) = line.split_once('\t') else {
            continue;
        };
        let Ok(id) = id.trim().parse::<u32>() else {
            continue;
        };
        let indent = rest.len() - rest.trim_start().len();
        while stack.last().is_some_and(|&(i, _)| i >= indent) {
            stack.pop();
        }
        let inside = stack.last().is_some_and(|&(_, c)| c)
            || rest.trim().eq_ignore_ascii_case("MediaCaches");
        if inside {
            found.insert(id);
        }
        stack.push((indent, inside));
    }
    found
}

/// Total size of files whose parent is one of `folders`.
pub fn sum_in(files: &[RemoteFile], folders: &HashSet<u32>) -> u64 {
    files
        .iter()
        .filter(|f| folders.contains(&f.parent))
        .map(|f| f.size)
        .sum()
}

pub fn usage_from(detect_out: &str, folders_out: &str, files: &[RemoteFile]) -> ControllerUsage {
    let (capacity, free) = parse_storage(detect_out);
    let cache = cache_folders(folders_out);
    ControllerUsage {
        capacity,
        free,
        cache_bytes: if cache.is_empty() {
            None
        } else {
            Some(sum_in(files, &cache))
        },
    }
}

const GB: f64 = 1e9;

/// The clear-cache tip, when DJI Fly's preview cache is at or over `warn_gb`
/// (0 turns it off).
pub fn cache_tip(u: &ControllerUsage, warn_gb: f64) -> Option<String> {
    let c = u.cache_bytes?;
    (warn_gb > 0.0 && c as f64 >= warn_gb * GB).then(|| {
        format!(
            "Tip: clear DJI Fly's cache on the controller (DJI Fly settings \u{2192} Clear cache) to free about {:.1} GB. It only holds preview copies.",
            c as f64 / GB
        )
    })
}

/// Console lines about controller storage and the DJI Fly preview cache.
/// `warn_gb` of 0 turns the reminder off.
pub fn usage_lines(u: &ControllerUsage, warn_gb: f64) -> Vec<String> {
    let mut out = Vec::new();
    let mut parts = Vec::new();
    match (u.free, u.capacity) {
        (Some(f), Some(c)) => parts.push(format!(
            "{:.1} of {:.1} GB free",
            f as f64 / GB,
            c as f64 / GB
        )),
        (Some(f), None) => parts.push(format!("{:.1} GB free", f as f64 / GB)),
        _ => {}
    }
    if let Some(c) = u.cache_bytes {
        parts.push(format!("DJI Fly preview cache {:.1} GB", c as f64 / GB));
    }
    if !parts.is_empty() {
        out.push(format!("Controller storage: {}.", parts.join("; ")));
    }
    out.extend(cache_tip(u, warn_gb));
    out
}

/// Device line and the FlightRecord logs on the controller, with retries
/// (the RC 2's MTP listing is flaky).
pub fn list_logs(tools: &Tools) -> Result<(String, Vec<RemoteFile>), PullError> {
    list_controller(tools).map(|l| (l.device, l.logs))
}

/// One listing pass: device, FlightRecord logs, and storage/cache usage, with
/// retries. Reads only; no extra USB pass for usage.
pub fn list_controller(tools: &Tools) -> Result<Listing, PullError> {
    let (device, detect_out) = detect_full(tools)?;
    let [_, folders_bin, files_bin, _] = tools.resolve().map_err(PullError::MissingTools)?;
    // The RC 2 sometimes answers the folder listing with nothing (more often
    // right after another tool let go of it): wait a moment and ask again.
    let mut fr = HashSet::new();
    let mut folders_out = String::new();
    for attempt in 0..4 {
        std::thread::sleep(RETRY_PAUSE * if attempt == 0 { 1 } else { 2 });
        folders_out = run(&folders_bin, &[], LIST_LIMIT)?;
        fr = flight_record_folders(&parse_folders(&folders_out));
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
    let mut files = Vec::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(RETRY_PAUSE * 2);
        }
        files = parse_files(&run(&files_bin, &[], LIST_LIMIT)?);
        logs = select_logs(files.clone(), &fr);
        if !logs.is_empty() {
            break;
        }
    }
    let usage = usage_from(&detect_out, &folders_out, &files);
    Ok(Listing {
        device,
        logs,
        usage,
    })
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
pub fn pull(
    tools: &Tools,
    staging: &Path,
    known: &dyn Fn(&str, u64) -> bool,
) -> Result<PullReport, PullError> {
    let Listing {
        device,
        logs,
        usage,
    } = list_controller(tools)?;
    let [_, _, _, get_bin] = tools.resolve().map_err(PullError::MissingTools)?;
    let mut rep = PullReport {
        device,
        listed: logs.len(),
        downloaded: 0,
        skipped_known: 0,
        errors: vec![],
        usage,
    };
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
    #[test]
    fn device_version_is_read_from_detect_output() {
        let out = "Device info:\n   Manufacturer: Example\n   Device version: 10.00.0900\n   Serial number: X\n";
        assert_eq!(parse_device_version(out).as_deref(), Some("10.00.0900"));
        assert_eq!(parse_device_version("   Device version:  \n"), None);
        assert_eq!(parse_device_version("nothing"), None);
    }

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
        assert_eq!(
            files[0],
            RemoteFile {
                id: 101,
                name: "FlightRecord_2026-04-28_[18-27-06].txt".into(),
                size: 1234,
                parent: 50
            }
        );
        let fr = flight_record_folders(&parse_folders(FOLDERS));
        assert_eq!(fr, HashSet::from([50]));
        let logs = select_logs(files, &fr);
        assert_eq!(
            logs.iter().map(|f| f.id).collect::<Vec<_>>(),
            vec![101, 102],
            "only log names directly inside FlightRecord"
        );
    }

    const DETECT_STORAGE: &str = "   StorageDescription: Internal shared storage\n   MaxCapacity: 64000000000\n   FreeSpaceInBytes: 21500000000\n   FreeSpaceInObjects: 4294967295\n";
    // Nested: one MediaCaches under files, another deeper under UAV; a lookalike name must not count.
    const CACHE_FOLDERS: &str = "Storage: Internal storage\n10\tAndroid\n20\t  data\n30\t    dji.go.v5\n40\t      files\n\
50\t        FlightRecord\n70\t        MediaCaches\n71\t          thumbs\n72\t            deep\n80\t        UAV\n81\t          MediaCaches\n\
82\t          other\n90\t        MediaCachesBackup\n99\tOther\nOK.\n";
    fn rf(id: u32, size: u64, parent: u32) -> RemoteFile {
        RemoteFile {
            id,
            name: format!("f{id}"),
            size,
            parent,
        }
    }

    #[test]
    fn sums_the_cache_across_nested_media_caches_folders() {
        let ids = cache_folders(CACHE_FOLDERS);
        assert_eq!(
            ids,
            HashSet::from([70, 71, 72, 81]),
            "MediaCaches, its descendants, nothing beside it"
        );
        let files = [
            rf(1, 1_000_000_000, 70),
            rf(2, 500_000_000, 72),
            rf(3, 250_000_000, 81),
            rf(4, 7, 82),
            rf(5, 9, 90),
            rf(6, 11, 50),
        ];
        assert_eq!(sum_in(&files, &ids), 1_750_000_000);
        let u = usage_from(DETECT_STORAGE, CACHE_FOLDERS, &files);
        assert_eq!(
            u,
            ControllerUsage {
                capacity: Some(64_000_000_000),
                free: Some(21_500_000_000),
                cache_bytes: Some(1_750_000_000)
            }
        );
        // no MediaCaches folder at all
        assert_eq!(usage_from("", FOLDERS, &files).cache_bytes, None);
    }

    #[test]
    fn storage_parsing_is_defensive() {
        assert_eq!(
            parse_storage(DETECT_STORAGE),
            (Some(64_000_000_000), Some(21_500_000_000))
        );
        assert_eq!(
            parse_storage("MaxCapacity: lots\nFreeSpaceInBytes:"),
            (None, None)
        );
        assert_eq!(parse_storage("nothing here"), (None, None));
        assert_eq!(parse_storage("FreeSpaceInBytes: 5"), (None, Some(5)));
    }

    #[test]
    fn threshold_turns_the_tip_on_and_off() {
        let u = ControllerUsage {
            capacity: Some(64_000_000_000),
            free: Some(21_500_000_000),
            cache_bytes: Some(2_000_000_000),
        };
        let l = usage_lines(&u, 1.5);
        assert_eq!(
            l[0],
            "Controller storage: 21.5 of 64.0 GB free; DJI Fly preview cache 2.0 GB."
        );
        assert_eq!(
            l[1],
            "Tip: clear DJI Fly's cache on the controller (DJI Fly settings \u{2192} Clear cache) to free about 2.0 GB. It only holds preview copies."
        );
        assert_eq!(usage_lines(&u, 2.0).len(), 2, "at the threshold counts");
        assert_eq!(
            usage_lines(&u, 2.5).len(),
            1,
            "below the threshold: storage line only"
        );
        assert_eq!(usage_lines(&u, 0.0).len(), 1, "0 disables the reminder");
        let none = ControllerUsage::default();
        assert!(usage_lines(&none, 1.5).is_empty());
    }

    #[test]
    fn a_pull_reports_usage_from_one_listing() {
        let (_d, tools) = fake_tools(true);
        let t = tools.dir.clone().unwrap();
        let q = |s: &str| s.replace('\'', "'\\''");
        script(
            &t,
            "mtp-detect",
            &format!(
                "echo '   Found 1 device(s):'; echo '   DJI: RC 2 (2ca3:0020) @ bus 1, dev 4'; printf '%s' '{}'",
                q(DETECT_STORAGE)
            ),
        );
        let folders = format!("{FOLDERS}70\t        MediaCaches\n71\t          sub\n");
        script(&t, "mtp-folders", &format!("printf '%s' '{}'", q(&folders)));
        let files = format!(
            "{FILES}File ID: 201\n   Filename: a.bin\n   File size 1000000000 (0x0) bytes\n   Parent ID: 70\n\
File ID: 202\n   Filename: b.bin\n   File size 800000000 (0x0) bytes\n   Parent ID: 71\n"
        );
        script(&t, "mtp-files", &format!("printf '%s' '{}'", q(&files)));
        let st = tempfile::tempdir().unwrap();
        let rep = pull(&tools, st.path(), &|_, _| true).unwrap();
        assert_eq!(rep.usage.cache_bytes, Some(1_800_000_000));
        assert_eq!(rep.usage.free, Some(21_500_000_000));
        assert_eq!(rep.listed, 2, "cache files are not logs");
    }

    #[test]
    fn missing_tools_say_how_to_install() {
        let d = tempfile::tempdir().unwrap();
        let tools = Tools {
            dir: Some(d.path().to_path_buf()),
        };
        let st = tempfile::tempdir().unwrap();
        let e = pull(&tools, st.path(), &|_, _| false).unwrap_err();
        assert!(matches!(e, PullError::MissingTools(ref m) if m.len() == 4));
        let msg = e.to_string();
        assert!(
            msg.contains("brew install libmtp")
                && msg.contains("OpenMTP")
                && msg.contains("logs import"),
            "{msg}"
        );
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
        assert_eq!(
            (rep.listed, rep.downloaded, rep.skipped_known),
            (2, 1, 1),
            "{rep:?}"
        );
        assert!(rep.errors.is_empty());
        let got = stage.join("FlightRecord_2026-04-28_[18-27-06].txt");
        assert_eq!(fs::metadata(got).unwrap().len(), 1234);
        assert_eq!(
            fs::read_dir(&stage).unwrap().count(),
            1,
            "no partial files left"
        );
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
