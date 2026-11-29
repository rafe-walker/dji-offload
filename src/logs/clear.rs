//! Clearing archived flight logs off the controller.
//!
//! A log on the controller is only ever deleted when the archive can prove it
//! is saved: the ledger knows it by name and size, the archived file has that
//! size and its BLAKE3 matches the recorded hash, every mounted marked drive
//! holds a copy with the same hash, and the log was decoded. `plan` decides;
//! `execute` deletes exactly the planned ids and nothing else.

use std::collections::HashSet;

use anyhow::Result;

use crate::copy::hash_hex;

use super::Paths;
use super::mtp::{self, PullError, RemoteFile, Tools};
use super::store::Store;

#[derive(Debug, Clone, PartialEq)]
pub struct Clearable {
    pub file: RemoteFile,
    pub hash: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub clearable: Vec<Clearable>,
    /// Logs that stay on the controller, with the reason.
    pub kept: Vec<(RemoteFile, String)>,
    /// Mounted mirror drives that were checked.
    pub mirrors_checked: usize,
}

impl Plan {
    pub fn bytes(&self) -> u64 {
        self.clearable.iter().map(|c| c.file.size).sum()
    }
}

/// Why a log with this hash cannot be cleared, or None if every check passes.
fn problem(
    paths: &Paths,
    hash: &str,
    archived: &str,
    size: u64,
    decoded: &HashSet<String>,
) -> Option<String> {
    let mine = paths.root.join(archived);
    match std::fs::metadata(&mine) {
        Ok(m) if m.len() == size => {}
        Ok(m) => {
            return Some(format!(
                "archived copy is {} bytes, expected {size}",
                m.len()
            ));
        }
        Err(_) => return Some("archived copy is missing from the Mac".into()),
    }
    match hash_hex(&mine) {
        Ok(h) if h == hash => {}
        Ok(_) => return Some("archived copy does not match its recorded hash".into()),
        Err(_) => return Some("archived copy could not be read".into()),
    }
    for m in &paths.mirrors {
        let theirs = m.join(archived);
        if !theirs.exists() {
            return Some(format!("no copy on {}", m.display()));
        }
        match hash_hex(&theirs) {
            Ok(h) if h == hash => {}
            _ => return Some(format!("copy on {} does not match", m.display())),
        }
    }
    if !decoded.contains(hash) {
        return Some("not decoded yet (run `dji-offload logs decode`)".into());
    }
    None
}

/// Decide what may be cleared from `remote` (FlightRecord logs only).
pub fn plan(store: &Store, paths: &Paths, remote: Vec<RemoteFile>) -> Result<Plan> {
    let rows = store.logs()?;
    let decoded: HashSet<String> = store.summaries()?.into_iter().map(|s| s.hash).collect();
    let mut plan = Plan {
        mirrors_checked: paths.mirrors.len(),
        ..Plan::default()
    };
    for f in remote {
        // Defence in depth: the listing already filters, but never plan anything else.
        if !super::archive::is_log_name(&f.name) {
            continue;
        }
        let cands: Vec<_> = rows
            .iter()
            .filter(|r| r.name == f.name && r.size == f.size)
            .collect();
        if cands.is_empty() {
            plan.kept.push((
                f,
                "not in the archive (name and size unknown); run `logs pull`".into(),
            ));
            continue;
        }
        let mut first_problem = None;
        let mut ok_hash = None;
        for r in cands {
            match problem(paths, &r.hash, &r.archived, r.size, &decoded) {
                None => {
                    ok_hash = Some(r.hash.clone());
                    break;
                }
                Some(p) => {
                    first_problem.get_or_insert(p);
                }
            }
        }
        match ok_hash {
            Some(hash) => plan.clearable.push(Clearable { file: f, hash }),
            None => plan.kept.push((f, first_problem.unwrap_or_default())),
        }
    }
    Ok(plan)
}

/// List the controller and plan. Returns the device line too.
pub fn plan_for_controller(
    store: &Store,
    paths: &Paths,
    tools: &Tools,
) -> Result<(String, Plan), PullError> {
    let (device, remote) = mtp::list_logs(tools)?;
    let plan = plan(store, paths, remote).map_err(PullError::Other)?;
    Ok((device, plan))
}

pub fn print_plan(plan: &Plan) {
    println!(
        "{} log(s) can be cleared ({}); {} kept.",
        plan.clearable.len(),
        human(plan.bytes()),
        plan.kept.len()
    );
    if plan.mirrors_checked == 0 {
        println!("  No marked drive is mounted: checked the Mac copy only.");
    } else {
        println!(
            "  Checked the Mac copy and {} marked drive(s).",
            plan.mirrors_checked
        );
    }
    for c in &plan.clearable {
        println!("  clear  {} ({})", c.file.name, human(c.file.size));
    }
    for (f, why) in &plan.kept {
        println!("  keep   {}: {why}", f.name);
    }
}

fn human(b: u64) -> String {
    if b >= 1 << 20 {
        format!("{:.1} MiB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{:.1} KiB", b as f64 / 1024.0)
    }
}

#[derive(Debug, Default)]
pub struct ClearReport {
    pub attempted: usize,
    pub failed: Vec<String>,
    /// Planned logs no longer listed after deleting.
    pub gone: Option<usize>,
}

/// Delete exactly the planned files, then re-list and count how many are gone.
pub fn execute(tools: &Tools, plan: &Plan) -> Result<ClearReport, PullError> {
    let mut rep = ClearReport::default();
    for c in &plan.clearable {
        rep.attempted += 1;
        if let Err(e) = mtp::delete_file(tools, c.file.id) {
            rep.failed.push(format!("{}: {e:#}", c.file.name));
        }
    }
    // A failed re-list leaves `gone` unknown rather than guessing.
    if let Ok((_, after)) = mtp::list_logs(tools) {
        let still: HashSet<u32> = after.iter().map(|f| f.id).collect();
        rep.gone = Some(
            plan.clearable
                .iter()
                .filter(|c| !still.contains(&c.file.id))
                .count(),
        );
    }
    Ok(rep)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::ledger::Ledger;
    use crate::logs::archive;
    use crate::logs::decode::{
        self,
        fake::{FakeParser, track},
    };
    use std::cell::Cell;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    fn script(dir: &Path, name: &str, body: &str) {
        let p = dir.join(name);
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn name(n: u32) -> String {
        format!("FlightRecord_2026-04-28_[18-00-{n:02}].txt")
    }

    struct Rig {
        d: tempfile::TempDir,
        ledger: Ledger,
        paths: Paths,
        tools: Tools,
        remote_dir: PathBuf,
    }

    /// A controller with one block file per id; `mtp-delfile -n ID` removes that block and logs the call.
    fn controller(d: &Path, entries: &[(u32, String, u64, u32)]) -> (Tools, PathBuf) {
        let bin = d.join("bin");
        let rem = d.join("remote");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&rem).unwrap();
        for (id, n, size, parent) in entries {
            fs::write(
                rem.join(id.to_string()),
                format!(
                    "File ID: {id}\n   Filename: {n}\n   File size {size} (0x0) bytes\n   Parent ID: {parent}\n   Storage ID: 0x00010001\n"
                ),
            )
            .unwrap();
        }
        script(
            &bin,
            "mtp-detect",
            "echo '   Found 1 device(s):'; echo '   DJI: RC 2 (2ca3:0020) @ bus 1, dev 4'",
        );
        script(
            &bin,
            "mtp-folders",
            "printf '50\\tFlightRecord\\n60\\tMCDatFlightRecords\\n99\\tOther\\n'",
        );
        script(&bin, "mtp-getfile", "exit 1");
        script(
            &bin,
            "mtp-files",
            &format!("cat {}/* 2>/dev/null; true", rem.display()),
        );
        script(
            &bin,
            "mtp-delfile",
            &format!(
                "[ \"$1\" = -n ] || exit 2; echo \"$2\" >> {}/calls; rm -f {}/\"$2\"",
                d.display(),
                rem.display()
            ),
        );
        (Tools { dir: Some(bin) }, rem)
    }

    /// Archive logs 1..=5 (decoding the first four), a mirror drive, and a controller listing.
    fn rig() -> Rig {
        let d = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(&d.path().join("ledger.db")).unwrap();
        let mirror = d.path().join("Volumes/T7/Drone/flight-logs");
        let paths = Paths {
            root: d.path().join("Drone/flight-logs"),
            mirrors: vec![mirror],
        };
        let inc = d.path().join("incoming");
        fs::create_dir_all(&inc).unwrap();
        let store = Store::new(&ledger).unwrap();
        // 1 good, 2 remote size differs, 3 archive hash changes, 4 mirror copy removed, 5 never decoded
        for n in 1..=5u32 {
            fs::write(inc.join(name(n)), format!("17000000{n:02}\nbody{n}")).unwrap();
            if n == 5 {
                let parser = FakeParser {
                    version: 14,
                    fetches: Rc::new(Cell::new(0)),
                    samples: track(),
                };
                let key = || -> Result<String> { Ok("test-key".into()) };
                decode::decode_all(&store, &paths, &parser, &key, false).unwrap();
            }
            archive::import(&store, &paths, &inc).unwrap();
        }
        assert_eq!(store.summaries().unwrap().len(), 4, "log 5 stays undecoded");
        let size = |n: u32| fs::metadata(inc.join(name(n))).unwrap().len();
        let entries = vec![
            (101, name(1), size(1), 50),
            (102, name(2), size(2) + 1, 50),
            (103, name(3), size(3), 50),
            (104, name(4), size(4), 50),
            (105, name(5), size(5), 50),
            (
                106,
                "FlightRecord_2026-04-29_[10-00-00].txt".to_string(),
                9,
                50,
            ), // not archived
            (107, name(1), size(1), 99), // wrong folder
            (108, name(1), size(1), 60), // MCDatFlightRecords
        ];
        let (tools, remote_dir) = controller(d.path(), &entries);
        // damage the archive copy of 3 without changing its size, drop the mirror copy of 4
        let store = Store::new(&ledger).unwrap();
        let row = |n: u32| {
            store
                .logs()
                .unwrap()
                .into_iter()
                .find(|r| r.name == name(n))
                .unwrap()
        };
        let p3 = paths.root.join(row(3).archived);
        let mut b = fs::read(&p3).unwrap();
        b[0] = b'9';
        fs::write(&p3, b).unwrap();
        fs::remove_file(paths.mirrors[0].join(row(4).archived)).unwrap();
        Rig {
            d,
            ledger,
            paths,
            tools,
            remote_dir,
        }
    }

    #[test]
    fn plan_clears_only_verified_logs_and_says_why_for_the_rest() {
        let r = rig();
        let store = Store::new(&r.ledger).unwrap();
        let (dev, plan) = plan_for_controller(&store, &r.paths, &r.tools).unwrap();
        assert!(dev.contains("RC 2"));
        let ids: Vec<u32> = plan.clearable.iter().map(|c| c.file.id).collect();
        assert_eq!(ids, vec![101], "{plan:?}");
        let why = |id: u32| {
            plan.kept
                .iter()
                .find(|(f, _)| f.id == id)
                .map(|(_, w)| w.clone())
                .unwrap_or_default()
        };
        assert!(
            why(102).contains("not in the archive"),
            "size mismatch: {}",
            why(102)
        );
        assert!(why(103).contains("recorded hash"), "{}", why(103));
        assert!(why(104).contains("no copy on"), "{}", why(104));
        assert!(why(105).contains("not decoded"), "{}", why(105));
        assert!(why(106).contains("not in the archive"));
        assert!(
            plan.kept.iter().all(|(f, _)| f.id != 107 && f.id != 108),
            "other folders never listed"
        );
        assert_eq!(plan.mirrors_checked, 1);
        assert_eq!(plan.bytes(), plan.clearable[0].file.size);
    }

    #[test]
    fn no_mirror_mounted_means_mac_copy_only() {
        let mut r = rig();
        r.paths.mirrors.clear();
        let store = Store::new(&r.ledger).unwrap();
        let (_, plan) = plan_for_controller(&store, &r.paths, &r.tools).unwrap();
        let ids: Vec<u32> = plan.clearable.iter().map(|c| c.file.id).collect();
        assert_eq!(ids, vec![101, 104], "log 4 only lacked its mirror copy");
        assert_eq!(plan.mirrors_checked, 0);
    }

    #[test]
    fn execute_deletes_only_planned_ids_and_confirms() {
        let r = rig();
        let store = Store::new(&r.ledger).unwrap();
        let (_, plan) = plan_for_controller(&store, &r.paths, &r.tools).unwrap();
        let rep = execute(&r.tools, &plan).unwrap();
        assert_eq!(
            (rep.attempted, rep.gone, rep.failed.len()),
            (1, Some(1), 0),
            "{rep:?}"
        );
        let calls = fs::read_to_string(r.d.path().join("calls")).unwrap();
        assert_eq!(
            calls.trim(),
            "101",
            "delfile was called for the planned id only"
        );
        let left: HashSet<String> = fs::read_dir(&r.remote_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(
            !left.contains("101")
                && left.contains("102")
                && left.contains("107")
                && left.contains("108"),
            "{left:?}"
        );
    }

    #[test]
    fn a_failing_delete_is_retried_once_and_reported() {
        let r = rig();
        let bin = r.tools.dir.clone().unwrap();
        script(
            &bin,
            "mtp-delfile",
            &format!("echo \"$2\" >> {}/calls; exit 1", r.d.path().display()),
        );
        let store = Store::new(&r.ledger).unwrap();
        let (_, plan) = plan_for_controller(&store, &r.paths, &r.tools).unwrap();
        let rep = execute(&r.tools, &plan).unwrap();
        assert_eq!((rep.gone, rep.failed.len()), (Some(0), 1));
        assert_eq!(
            fs::read_to_string(r.d.path().join("calls"))
                .unwrap()
                .lines()
                .count(),
            2,
            "one retry"
        );
    }
}
