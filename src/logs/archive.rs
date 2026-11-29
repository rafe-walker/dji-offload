//! Registering log files and mirroring the archive. Sources are only ever
//! read; copies are verified (BLAKE3) before they appear under their name.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::copy::{copy_verified, hash_hex};

use super::Paths;
use super::store::{LogRow, Store};

#[derive(Debug, Default, PartialEq)]
pub struct ImportReport {
    /// Files registered for the first time.
    pub new: usize,
    /// Files whose content was already registered.
    pub known: usize,
    /// Files in the folder that are not flight logs.
    pub skipped: usize,
    /// Copies written to mounted mark-drive archives.
    pub mirrored: usize,
    pub errors: Vec<String>,
}

/// `FlightRecord_YYYY-MM-DD_[HH-MM-SS].txt`, or `DJIFlightRecord_...` from older apps.
pub fn is_log_name(name: &str) -> bool {
    let n = name.to_lowercase();
    !n.starts_with('.')
        && (n.starts_with("flightrecord_") || n.starts_with("djiflightrecord_"))
        && n.ends_with(".txt")
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Archive file name: the original, or `<stem>-<hash8>.<ext>` if a different
/// file already uses the name.
fn archive_name(dir: &Path, name: &str, hash: &str) -> String {
    let taken_by_other = match hash_hex(&dir.join(name)) {
        Ok(h) => h != hash,
        Err(_) => false,
    };
    if !dir.join(name).exists() || !taken_by_other {
        return name.to_string();
    }
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    format!("{stem}-{}{ext}", &hash[..8])
}

/// Register every flight log in `src` (a folder, or one file), copy new ones
/// into the archive and make sure every mounted mirror has every archived log.
pub fn import(store: &Store, paths: &Paths, src: &Path) -> Result<ImportReport> {
    let mut rep = ImportReport::default();
    let files: Vec<PathBuf> = if src.is_file() {
        vec![src.to_path_buf()]
    } else {
        let mut v: Vec<PathBuf> = fs::read_dir(src)
            .with_context(|| format!("reading {}", src.display()))?
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .map(|e| e.path())
            .collect();
        v.sort();
        v
    };
    let dir = paths.records_dir();
    for f in files {
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if !is_log_name(&name) {
            rep.skipped += 1;
            continue;
        }
        if let Err(e) = import_one(store, &dir, &f, &name, &mut rep) {
            rep.errors.push(format!("{name}: {e:#}"));
        }
    }
    rep.mirrored += sync_mirrors(store, paths, &mut rep.errors)?;
    Ok(rep)
}

fn import_one(
    store: &Store,
    dir: &Path,
    file: &Path,
    name: &str,
    rep: &mut ImportReport,
) -> Result<()> {
    let hash = hash_hex(file)?;
    if store.has_log(&hash)? {
        rep.known += 1;
        return Ok(());
    }
    let size = fs::metadata(file)?.len();
    let archived = archive_name(dir, name, &hash);
    let target = dir.join(&archived);
    if !same_file(file, &target) {
        copy_verified(file, &target)?;
    }
    store.add_log(&LogRow {
        hash,
        name: name.to_string(),
        size,
        source: file
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        archived: format!("FlightRecord/{archived}"),
    })?;
    rep.new += 1;
    Ok(())
}

/// Copy any archived log that a mounted mirror lacks. Returns copies made.
pub fn sync_mirrors(store: &Store, paths: &Paths, errors: &mut Vec<String>) -> Result<usize> {
    let mut n = 0;
    for m in &paths.mirrors {
        for row in store.logs()? {
            let from = paths.root.join(&row.archived);
            let to = m.join(&row.archived);
            if to.exists() || !from.exists() {
                continue;
            }
            match copy_verified(&from, &to) {
                Ok(_) => n += 1,
                Err(e) => errors.push(format!("{} on {}: {e:#}", row.name, m.display())),
            }
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Ledger;

    fn rig() -> (tempfile::TempDir, Ledger, Paths) {
        let d = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(&d.path().join("ledger.db")).unwrap();
        let paths = Paths {
            root: d.path().join("Drone/flight-logs"),
            mirrors: vec![],
        };
        (d, ledger, paths)
    }

    #[test]
    fn recognises_log_names() {
        assert!(is_log_name("FlightRecord_2026-04-28_[18-27-06].txt"));
        assert!(is_log_name("DJIFlightRecord_2022-01-01_[10-00-00].txt"));
        assert!(!is_log_name("notes.txt"));
        assert!(!is_log_name(
            "FlightRecord_2026-04-28_[18-27-06].txt.partial"
        ));
        assert!(!is_log_name("._FlightRecord_2026-04-28_[18-27-06].txt"));
    }

    #[test]
    fn imports_once_by_hash_and_never_touches_the_source() {
        let (d, ledger, paths) = rig();
        let store = Store::new(&ledger).unwrap();
        let src = d.path().join("incoming");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("FlightRecord_2026-04-28_[18-27-06].txt"), "aaa").unwrap();
        fs::write(src.join("FlightRecord_2026-04-28_[19-00-00].txt"), "bbb").unwrap();
        fs::write(src.join("readme.txt"), "x").unwrap();
        // same bytes under another name: deduped by hash
        fs::write(src.join("FlightRecord_copy_[18-27-06].txt"), "aaa").unwrap();

        let r = import(&store, &paths, &src).unwrap();
        assert_eq!((r.new, r.known, r.skipped), (2, 1, 1), "{r:?}");
        assert_eq!(store.logs().unwrap().len(), 2);
        assert!(
            paths
                .records_dir()
                .join("FlightRecord_2026-04-28_[18-27-06].txt")
                .exists()
        );
        assert!(
            src.join("FlightRecord_2026-04-28_[18-27-06].txt").exists(),
            "source untouched"
        );

        let r = import(&store, &paths, &src).unwrap();
        assert_eq!((r.new, r.known), (0, 3));
        assert_eq!(store.logs().unwrap().len(), 2);
    }

    #[test]
    fn importing_from_the_archive_itself_is_fine() {
        let (_d, ledger, paths) = rig();
        let store = Store::new(&ledger).unwrap();
        fs::create_dir_all(paths.records_dir()).unwrap();
        let f = paths
            .records_dir()
            .join("FlightRecord_2026-04-28_[18-27-06].txt");
        fs::write(&f, "aaa").unwrap();
        let r = import(&store, &paths, &paths.records_dir()).unwrap();
        assert_eq!((r.new, r.errors.len()), (1, 0), "{r:?}");
        assert_eq!(fs::read(&f).unwrap(), b"aaa");
    }

    #[test]
    fn same_name_different_content_gets_a_hash_suffix() {
        let (d, ledger, paths) = rig();
        let store = Store::new(&ledger).unwrap();
        let a = d.path().join("a");
        let b = d.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("FlightRecord_x_[1].txt"), "one").unwrap();
        fs::write(b.join("FlightRecord_x_[1].txt"), "two").unwrap();
        import(&store, &paths, &a).unwrap();
        let r = import(&store, &paths, &b).unwrap();
        assert_eq!(r.new, 1);
        let rows = store.logs().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|l| l.archived.contains('-')
            && l.archived.ends_with(".txt")
            && l.archived != "FlightRecord/FlightRecord_x_[1].txt"));
        assert!(rows.iter().all(|l| l.name == "FlightRecord_x_[1].txt"));
    }

    #[test]
    fn mirrors_to_a_mark_drive_and_catches_up_a_new_one() {
        let (d, ledger, mut paths) = rig();
        let store = Store::new(&ledger).unwrap();
        let src = d.path().join("incoming");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("FlightRecord_2026-04-28_[18-27-06].txt"), "aaa").unwrap();
        let t7 = d.path().join("Volumes/T7/Drone/flight-logs");
        paths.mirrors = vec![t7.clone()];
        let r = import(&store, &paths, &src).unwrap();
        assert_eq!((r.new, r.mirrored), (1, 1));
        assert_eq!(
            fs::read(t7.join("FlightRecord/FlightRecord_2026-04-28_[18-27-06].txt")).unwrap(),
            b"aaa"
        );

        // a second drive appears later: the next import catches it up
        let t8 = d.path().join("Volumes/T8/Drone/flight-logs");
        paths.mirrors.push(t8.clone());
        let r = import(&store, &paths, &src).unwrap();
        assert_eq!((r.new, r.mirrored), (0, 1));
        assert!(
            t8.join("FlightRecord/FlightRecord_2026-04-28_[18-27-06].txt")
                .exists()
        );
    }
}
