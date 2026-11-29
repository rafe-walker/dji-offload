//! Controller flight logs: pull them off the RC 2, archive them, decode them,
//! match them to offloaded flights and keep `~/Drone/flights.csv` current.
//!
//! Network is used in exactly one place: `decode` asks DJI for each log's
//! keychains once and caches them next to the archive.

pub mod archive;
pub mod clear;
pub mod decode;
pub mod export;
pub mod keys;
pub mod matching;
pub mod mtp;
pub mod parser;
pub mod store;
pub mod usb;

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::Subcommand;

use crate::config::{Config, state_dir};
use crate::ledger::Ledger;

use store::Store;

#[derive(Subcommand)]
pub enum LogsCmd {
    /// Register flight logs in a folder (default: ~/Drone/flight-logs/FlightRecord)
    /// and copy them into the archive and onto marked drives. Sources are never deleted.
    Import { dir: Option<PathBuf> },
    /// Copy new logs off a connected DJI RC 2 over USB (needs `brew install libmtp`), then import them.
    Pull,
    /// Decode logs not yet decoded (asks DJI for keychains once per log; offline afterwards).
    Decode {
        /// Decode every log again, from the cached keychains.
        #[arg(long)]
        force: bool,
    },
    /// Match decoded logs to offloaded flights by time, then rebuild flights.csv.
    Match,
    /// Delete logs from the controller that are verifiably saved (archive hash, every mounted
    /// marked drive, decoded). Without --yes it only prints the plan.
    ClearController {
        /// Actually delete the planned logs.
        #[arg(long)]
        yes: bool,
    },
    /// Pull (if a controller is attached), import, decode, match and export.
    Run,
    /// Rebuild ~/Drone/flights.csv from what is already decoded and matched.
    Export,
    /// Show the log archive, decode and match counts.
    Status,
    /// Store the DJI app key in the macOS Keychain. Reads the key from stdin, never from an argument.
    SetKey,
}

/// Where the log archive lives. Mirrors are the `flight-logs` folders on
/// mounted mark-drive destinations.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
    pub mirrors: Vec<PathBuf>,
}

impl Paths {
    pub fn from_config(cfg: &Config) -> Self {
        let dests = crate::offload::destinations(cfg);
        Paths {
            root: cfg.destination.join("flight-logs"),
            mirrors: dests
                .iter()
                .skip(1)
                .map(|d| d.join("flight-logs"))
                .collect(),
        }
    }
    /// Archived log files.
    pub fn records_dir(&self) -> PathBuf {
        self.root.join("FlightRecord")
    }
    pub fn keychains_dir(&self) -> PathBuf {
        self.root.join("keychains")
    }
    pub fn decoded_dir(&self) -> PathBuf {
        self.root.join("decoded")
    }
}

/// Where `logs run` lines also go (the menu-bar app feeds them to its panel).
/// Per thread, so the Terminal commands are unaffected.
type Sink = Box<dyn FnMut(bool, &str)>;

thread_local! {
    static SINK: std::cell::RefCell<Option<Sink>> = const { std::cell::RefCell::new(None) };
}

/// Print a line (stderr when `warn`) and pass it to this thread's sink, if any.
fn say(warn: bool, line: String) {
    if warn {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
    SINK.with(|s| {
        if let Some(f) = s.borrow_mut().as_mut() {
            f(warn, &line);
        }
    });
}

macro_rules! say {
    ($($a:tt)*) => { say(false, format!($($a)*)) };
}
macro_rules! warn_say {
    ($($a:tt)*) => { say(true, format!($($a)*)) };
}

fn do_import(store: &Store, paths: &Paths, dir: &Path) -> Result<()> {
    let r = archive::import(store, paths, dir)?;
    say!(
        "Import from {}: {} new, {} already known{}{}.",
        dir.display(),
        r.new,
        r.known,
        if r.skipped > 0 {
            format!(", {} other files ignored", r.skipped)
        } else {
            String::new()
        },
        if r.mirrored > 0 {
            format!("; {} copies to marked drives", r.mirrored)
        } else {
            String::new()
        },
    );
    for e in &r.errors {
        warn_say!("  error: {e}");
    }
    if !r.errors.is_empty() {
        bail!("{} file(s) could not be imported", r.errors.len());
    }
    Ok(())
}

/// `None` if the controller could not be reached (not an error for `run`),
/// else what the listing learned about its storage.
fn do_pull(
    store: &Store,
    paths: &Paths,
    tools: &mtp::Tools,
    cache_warn_gb: f64,
) -> Result<Option<mtp::ControllerUsage>> {
    let staging = state_dir()?.join("log-staging");
    let rep = match mtp::pull(tools, &staging, &|n, s| {
        store.knows_name_size(n, s).unwrap_or(false)
    }) {
        Ok(r) => r,
        Err(e @ (mtp::PullError::MissingTools(_) | mtp::PullError::NoDevice)) => {
            say!("{e}");
            return Ok(None);
        }
        Err(e) => bail!("{e}"),
    };
    say!(
        "Controller: {}. {} logs on it, {} already archived, {} downloaded.",
        rep.device,
        rep.listed,
        rep.skipped_known,
        rep.downloaded
    );
    for l in mtp::usage_lines(&rep.usage, cache_warn_gb) {
        say(false, l);
    }
    for e in &rep.errors {
        warn_say!("  error: {e}");
    }
    let imported = do_import(store, paths, &staging);
    // Staging holds only our own temporary copies; the controller is never written to.
    if imported.is_ok() {
        remove_staged(&staging);
    }
    imported?;
    Ok(Some(rep.usage))
}

fn remove_staged(staging: &Path) {
    if let Ok(rd) = std::fs::read_dir(staging) {
        for e in rd.flatten() {
            if archive::is_log_name(&e.file_name().to_string_lossy()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn do_decode(store: &Store, paths: &Paths, force: bool) -> Result<()> {
    let todo = if force {
        store.logs()?.len()
    } else {
        store.undecoded()?.len()
    };
    if todo == 0 {
        say!("Decode: nothing to do.");
        return Ok(());
    }
    let rep = decode::decode_all(store, paths, &parser::DjiParser, &keys::api_key, force)?;
    say!(
        "Decode: {} decoded, {} keychain request(s) to DJI, {} failed.",
        rep.decoded,
        rep.fetched,
        rep.failed.len()
    );
    for (name, why) in &rep.failed {
        warn_say!("  {name}: {why}");
    }
    Ok(())
}

fn do_match(cfg: &Config, ledger: &Ledger, store: &Store) -> Result<()> {
    let logs = store.summaries()?;
    let flights = ledger.all_flights()?;
    let mut rows = matching::match_logs(&logs, &flights, cfg.log_utc_offset_minutes);
    let lookup = crate::pipeline::open_lookup(cfg, &state_dir()?);
    if let Some(l) = &lookup {
        for m in rows.iter_mut().filter(|m| m.flight.is_none()) {
            if let Some(c) = logs
                .iter()
                .find(|s| s.hash == m.hash)
                .and_then(|s| s.centre)
            {
                m.place = l.place(&[c]).ok();
            }
        }
    }
    store.replace_matches(&rows)?;
    // a log of a split flight has one row per part: count logs, not rows
    let hashes: std::collections::BTreeSet<&str> = rows.iter().map(|m| m.hash.as_str()).collect();
    let matched_hashes: std::collections::BTreeSet<&str> = rows
        .iter()
        .filter(|m| m.flight.is_some())
        .map(|m| m.hash.as_str())
        .collect();
    let (total, matched) = (hashes.len(), matched_hashes.len());
    say!(
        "Match: {matched} of {total} logs matched to a flight, {} unmatched (flight without footage).",
        total - matched
    );
    Ok(())
}

fn do_export(cfg: &Config, ledger: &Ledger) -> Result<()> {
    let changed = export::rebuild(cfg, ledger)?;
    say!(
        "{} {}",
        if changed { "Updated" } else { "Up to date:" },
        cfg.destination.join("flights.csv").display()
    );
    Ok(())
}

fn do_status(cfg: &Config, store: &Store, paths: &Paths) -> Result<()> {
    let logs = store.logs()?;
    let sums = store.summaries()?;
    let matches = store.matches()?;
    say!(
        "Log archive:   {} ({} logs)",
        paths.records_dir().display(),
        logs.len()
    );
    for m in &paths.mirrors {
        say!("Mirror:        {}", m.display());
    }
    say!("Decoded:       {} of {}", sums.len(), logs.len());
    say!(
        "Matched:       {} to a flight, {} unmatched",
        matches.iter().filter(|m| m.flight.is_some()).count(),
        matches.iter().filter(|m| m.flight.is_none()).count()
    );
    say!("Undecoded:     {}", logs.len() - sums.len().min(logs.len()));
    say!(
        "Local time:    UTC{:+} min (dji-offload set log-utc-offset N)",
        cfg.log_utc_offset_minutes
    );
    say!(
        "DJI app key:   {}",
        match keys::key_state() {
            keys::KeyState::Found => "found",
            keys::KeyState::Locked => "found, but locked here (run from the Mac's own session)",
            keys::KeyState::Missing => "not set (dji-offload logs set-key)",
        }
    );
    match mtp::Tools::default().resolve() {
        Ok(_) => say!("libmtp tools:  installed"),
        Err(m) => say!(
            "libmtp tools:  missing {} (brew install libmtp)",
            m.join(", ")
        ),
    }
    // Only when a controller answers mtp-detect; no controller costs one quick call.
    let tools = mtp::Tools::default();
    if tools.resolve().is_ok() && mtp::detect(&tools).is_ok() {
        match mtp::list_controller(&tools) {
            Ok(l) => {
                match clear::plan(store, paths, l.logs) {
                    Ok(p) => say!(
                        "On controller: {} logs, {} clearable",
                        p.clearable.len() + p.kept.len(),
                        p.clearable.len()
                    ),
                    Err(e) => say!("On controller: could not list ({e})"),
                }
                for line in mtp::usage_lines(&l.usage, cfg.rc_cache_warn_gb) {
                    say(false, line);
                }
            }
            Err(e) => say!("On controller: could not list ({e})"),
        }
    }
    Ok(())
}

fn do_clear(store: &Store, paths: &Paths, tools: &mtp::Tools, yes: bool) -> Result<()> {
    let (device, plan) = match clear::plan_for_controller(store, paths, tools) {
        Ok(r) => r,
        Err(e) => bail!("{e}"),
    };
    say!("Controller: {device}.");
    clear::print_plan(&plan);
    if !yes {
        if !plan.clearable.is_empty() {
            say!("Nothing deleted. Run `dji-offload logs clear-controller --yes` to clear them.");
        }
        return Ok(());
    }
    if plan.clearable.is_empty() {
        return Ok(());
    }
    if tools.delfile().is_none() {
        bail!("mtp-delfile is not installed (it ships with `brew install libmtp`)");
    }
    let rep = match clear::execute(tools, &plan) {
        Ok(r) => r,
        Err(e) => bail!("{e}"),
    };
    for f in &rep.failed {
        warn_say!("  error: {f}");
    }
    match rep.gone {
        Some(g) => say!(
            "Cleared: {g} of {} planned log(s) are gone from the controller.",
            plan.clearable.len()
        ),
        None => say!(
            "Sent {} delete request(s); could not re-list the controller to confirm.",
            rep.attempted
        ),
    }
    if rep.gone != Some(plan.clearable.len()) {
        bail!("not every planned log was cleared");
    }
    Ok(())
}

/// One-line hint after `run` when logs on the attached controller are safe to clear.
fn clear_hint(store: &Store, paths: &Paths, tools: &mtp::Tools) {
    if let Ok((_, plan)) = clear::plan_for_controller(store, paths, tools)
        && !plan.clearable.is_empty()
    {
        say!(
            "{} logs are saved and checked; clear them off the controller with `dji-offload logs clear-controller --yes`.",
            plan.clearable.len()
        );
    }
}

/// What one `logs run` found, for callers that show it somewhere else than the Terminal.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the menu-bar app
#[derive(Debug, Default)]
pub struct RunOutcome {
    /// Every line it printed, `(is_warning, text)`.
    pub lines: Vec<(bool, String)>,
    /// Controller storage, when a controller answered.
    pub usage: Option<mtp::ControllerUsage>,
}

/// Pull (if a controller is attached), import, decode, match and export.
fn run_all(
    cfg: &Config,
    ledger: &Ledger,
    store: &Store,
    paths: &Paths,
) -> Result<Option<mtp::ControllerUsage>> {
    // A missing controller is normal (logs may already be copied in by hand).
    let pulled = do_pull(store, paths, &mtp::Tools::default(), cfg.rc_cache_warn_gb)?;
    if paths.records_dir().is_dir() {
        do_import(store, paths, &paths.records_dir())?;
    }
    do_decode(store, paths, false)?;
    do_match(cfg, ledger, store)?;
    do_export(cfg, ledger)?;
    if pulled.is_some() {
        clear_hint(store, paths, &mtp::Tools::default());
    }
    Ok(pulled)
}

/// `dji-offload logs run`, for the menu-bar app: the same steps, with each
/// printed line also handed to `on_line(is_warning, text)` as it happens.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the menu-bar app
pub fn run_with(on_line: impl FnMut(bool, &str) + 'static) -> Result<RunOutcome> {
    use std::{cell::RefCell, rc::Rc};
    let lines = Rc::new(RefCell::new(Vec::new()));
    let (l2, mut f) = (lines.clone(), on_line);
    SINK.with(|s| {
        *s.borrow_mut() = Some(Box::new(move |warn, line| {
            l2.borrow_mut().push((warn, line.to_string()));
            f(warn, line);
        }));
    });
    let r = (|| {
        let cfg = Config::load()?;
        let ledger = Ledger::open(&state_dir()?.join("ledger.db"))?;
        let store = Store::new(&ledger)?;
        let paths = Paths::from_config(&cfg);
        run_all(&cfg, &ledger, &store, &paths)
    })();
    SINK.with(|s| *s.borrow_mut() = None);
    let usage = r?;
    let lines = lines.borrow().clone();
    Ok(RunOutcome { lines, usage })
}

/// The notification text for a finished run: the report lines without the
/// per-file error detail and the storage/tip lines (those get their own note).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the menu-bar app
pub fn summarize(lines: &[(bool, String)]) -> String {
    let keep: Vec<&str> = lines
        .iter()
        .filter(|(w, l)| {
            !w && !l.starts_with("Controller storage:")
                && !l.starts_with("Tip:")
                && !l.starts_with("Import from")
        })
        .map(|(_, l)| l.trim())
        .collect();
    let warns = lines.iter().filter(|(w, _)| *w).count();
    let mut s = keep.join(" ");
    if warns > 0 {
        s.push_str(&format!(
            " ({warns} problem{}; see the log)",
            if warns == 1 { "" } else { "s" }
        ));
    }
    s
}

/// One line for the notification after a menu-bar pull, always starting
/// "Controller:": what arrived, what it did, or what went wrong.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the menu-bar app
pub fn controller_summary(lines: &[(bool, String)]) -> String {
    let text = |p: &str| {
        lines
            .iter()
            .find(|(_, l)| l.starts_with(p))
            .map(|(_, l)| l.as_str())
    };
    if text("No controller found").is_some() {
        return "Controller: problem: not found over USB (unlock it and choose file transfer)"
            .into();
    }
    if text("missing ").is_some() {
        return "Controller: problem: USB helper not installed (brew install libmtp)".into();
    }
    if let Some((_, w)) = lines.iter().find(|(w, _)| *w) {
        return format!("Controller: problem: {}", short_reason(w));
    }
    let downloaded = text("Controller: ")
        .and_then(|l| {
            l.split(", ").find_map(|p| {
                p.trim()
                    .strip_suffix(" downloaded.")?
                    .rsplit(' ')
                    .next()?
                    .parse::<u32>()
                    .ok()
            })
        })
        .unwrap_or(0);
    if downloaded == 0 {
        return "Controller: nothing new".into();
    }
    let decoded = text("Decode: ")
        .and_then(|l| {
            l.strip_prefix("Decode: ")?
                .split(' ')
                .next()?
                .parse::<u32>()
                .ok()
        })
        .unwrap_or(0);
    let mut s = format!(
        "Controller: {downloaded} new flight log{}",
        if downloaded == 1 { "" } else { "s" }
    );
    if decoded > 0 {
        s.push_str(", decoded");
    }
    if text("Updated").is_some() {
        s.push_str(", flight log updated");
    }
    s
}

/// A failed pull as the same one-line notification.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the menu-bar app
pub fn problem_summary(e: &anyhow::Error) -> String {
    format!("Controller: problem: {}", short_reason(&format!("{e:#}")))
}

/// First line, trimmed and capped, for a one-line notification.
fn short_reason(s: &str) -> String {
    let first = s.lines().next().unwrap_or("").trim();
    let mut r: String = first.chars().take(110).collect();
    if first.chars().count() > 110 {
        r.push('…');
    }
    r
}

pub fn run_cmd(cmd: LogsCmd) -> Result<()> {
    if let LogsCmd::SetKey = cmd {
        keys::set_key_from_stdin()?;
        say!("Stored in the Keychain as service `{}`.", keys::SERVICE);
        return Ok(());
    }
    let cfg = Config::load()?;
    let ledger = Ledger::open(&state_dir()?.join("ledger.db"))?;
    let store = Store::new(&ledger)?;
    let paths = Paths::from_config(&cfg);
    match cmd {
        LogsCmd::Import { dir } => {
            do_import(&store, &paths, &dir.unwrap_or_else(|| paths.records_dir()))
        }
        LogsCmd::Pull => {
            if do_pull(&store, &paths, &mtp::Tools::default(), cfg.rc_cache_warn_gb)?.is_none() {
                bail!("could not pull from the controller");
            }
            Ok(())
        }
        LogsCmd::Decode { force } => do_decode(&store, &paths, force),
        LogsCmd::Match => {
            do_match(&cfg, &ledger, &store)?;
            do_export(&cfg, &ledger)
        }
        LogsCmd::Export => do_export(&cfg, &ledger),
        LogsCmd::ClearController { yes } => do_clear(&store, &paths, &mtp::Tools::default(), yes),
        LogsCmd::Status => do_status(&cfg, &store, &paths),
        LogsCmd::Run => run_all(&cfg, &ledger, &store, &paths).map(drop),
        LogsCmd::SetKey => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flights::Flight;
    use crate::geo::Place;
    use crate::testutil::parcel_db;
    use chrono::NaiveDateTime;
    use decode::fake::{FakeParser, track};
    use std::cell::Cell;
    use std::fs;
    use std::rc::Rc;

    fn t(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    /// Whole pipeline on fictional data: import two logs, decode with the fake
    /// parser, match against a ledger flight, export flights.csv.
    #[test]
    fn import_decode_match_export() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config {
            destination: d.path().join("Drone"),
            volumes_root: d.path().join("Volumes"),
            ..Config::default()
        };
        let ledger = Ledger::open(&d.path().join("ledger.db")).unwrap();
        let store = Store::new(&ledger).unwrap();
        let paths = Paths::from_config(&cfg);

        // 1_700_000_000 = 2023-11-14 22:13:20 UTC = 15:13:20 local (UTC-7)
        ledger
            .save_flight(
                &Flight {
                    date: t("2023-11-14 15:13:00").date(),
                    num: 1,
                    start: t("2023-11-14 15:13:30"),
                    end: t("2023-11-14 15:13:50"),
                    folder: Some("Flight-1_1513".into()),
                },
                &Place {
                    centre: Some((31.9102, -110.01)),
                    geotagged: 1,
                    ..Default::default()
                },
            )
            .unwrap();

        let inc = d.path().join("incoming");
        fs::create_dir_all(&inc).unwrap();
        fs::write(
            inc.join("FlightRecord_2023-11-14_[15-13-20].txt"),
            "1700000000\none",
        )
        .unwrap(); // matches flight 1
        fs::write(
            inc.join("FlightRecord_2023-11-20_[09-00-00].txt"),
            "1700470800\ntwo",
        )
        .unwrap(); // no flight, near the fictional parcel
        do_import(&store, &paths, &inc).unwrap();
        // re-import: nothing new
        assert_eq!(archive::import(&store, &paths, &inc).unwrap().new, 0);

        let fetches = Rc::new(Cell::new(0));
        let parser = FakeParser {
            version: 14,
            fetches: fetches.clone(),
            samples: track(),
        };
        let key = || -> Result<String> { Ok("test-key".into()) };
        let rep = decode::decode_all(&store, &paths, &parser, &key, false).unwrap();
        assert_eq!((rep.decoded, rep.failed.len()), (2, 0));

        // parcel lookup for the unmatched log (fictional parcel around 31.91, -110.01)
        let lookup = parcel_db(d.path());
        let logs = store.summaries().unwrap();
        let mut rows = matching::match_logs(
            &logs,
            &ledger.all_flights().unwrap(),
            cfg.log_utc_offset_minutes,
        );
        for m in rows.iter_mut().filter(|m| m.flight.is_none()) {
            let c = logs
                .iter()
                .find(|s| s.hash == m.hash)
                .and_then(|s| s.centre)
                .unwrap();
            m.place = Some(lookup.place(&[c]).unwrap());
        }
        store.replace_matches(&rows).unwrap();
        let back = store.matches().unwrap();
        assert_eq!(back.iter().filter(|m| m.flight.is_some()).count(), 1);
        let loose = back.iter().find(|m| m.flight.is_none()).unwrap();
        assert_eq!(
            loose.place.as_ref().unwrap().main().unwrap().apn,
            "999-12-345A"
        );

        assert!(export::rebuild(&cfg, &ledger).unwrap());
        assert!(
            !export::rebuild(&cfg, &ledger).unwrap(),
            "second export changes nothing"
        );
        let csv = fs::read_to_string(cfg.destination.join("flights.csv")).unwrap();
        assert_eq!(csv.lines().count(), 3, "{csv}");
        assert!(csv.contains("2023-11-14,1,15:13,15:13,2023-11-14 15:13:20,"));
        assert!(csv.contains(",log-only,"));
        assert!(csv.contains("999-12-345A"));
        assert!(!csv.contains("FAKE-AIRCRAFT-SERIAL"));

        // the offload hook is quiet and cheap, and refreshes when logs exist
        fs::remove_file(cfg.destination.join("flights.csv")).unwrap();
        export::refresh(&cfg, &ledger).unwrap();
        assert!(cfg.destination.join("flights.csv").exists());
    }

    #[test]
    fn the_offload_hook_does_nothing_without_logs() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config {
            destination: d.path().join("Drone"),
            ..Config::default()
        };
        let ledger = Ledger::open(&d.path().join("ledger.db")).unwrap();
        export::refresh(&cfg, &ledger).unwrap();
        assert!(!cfg.destination.join("flights.csv").exists());
    }

    #[test]
    fn mirrors_follow_marked_drives() {
        let d = tempfile::tempdir().unwrap();
        let vols = d.path().join("Volumes");
        fs::create_dir_all(vols.join("T7")).unwrap();
        fs::write(vols.join("T7").join(crate::detect::DEST_MARKER), "x").unwrap();
        let cfg = Config {
            destination: d.path().join("Drone"),
            volumes_root: vols.clone(),
            ..Config::default()
        };
        let p = Paths::from_config(&cfg);
        assert_eq!(p.root, d.path().join("Drone/flight-logs"));
        assert_eq!(p.mirrors, vec![vols.join("T7/Drone/flight-logs")]);
        assert_eq!(p.keychains_dir(), p.root.join("keychains"));
    }

    #[test]
    fn summary_hides_storage_lines_and_counts_problems() {
        let l = |w: bool, t: &str| (w, t.to_string());
        let lines = vec![
            l(
                false,
                "Controller: Fictional RC. 4 logs on it, 1 already archived, 3 downloaded.",
            ),
            l(false, "Controller storage: 1.0 of 8.0 GB free."),
            l(false, "Import from /x: 3 new, 0 already known."),
            l(true, "  error: one.txt: bad"),
            l(
                false,
                "Match: 3 of 3 logs matched to a flight, 0 unmatched (flight without footage).",
            ),
            l(false, "Tip: clear DJI Fly's cache"),
        ];
        let s = summarize(&lines);
        assert_eq!(
            s,
            "Controller: Fictional RC. 4 logs on it, 1 already archived, 3 downloaded. Match: 3 of 3 logs matched to a flight, 0 unmatched (flight without footage). (1 problem; see the log)"
        );
        assert_eq!(summarize(&[]), "");
    }

    #[test]
    fn lines_reach_the_sink_only_on_this_thread() {
        use std::{cell::RefCell, rc::Rc};
        let got = Rc::new(RefCell::new(Vec::new()));
        let g = got.clone();
        SINK.with(|s| {
            *s.borrow_mut() = Some(Box::new(move |w, l| {
                g.borrow_mut().push((w, l.to_string()))
            }))
        });
        say!("hello {}", 1);
        warn_say!("oops");
        SINK.with(|s| *s.borrow_mut() = None);
        say!("after");
        assert_eq!(
            *got.borrow(),
            vec![(false, "hello 1".to_string()), (true, "oops".to_string())]
        );
    }

    #[test]
    fn controller_summaries() {
        let l = |w: bool, t: &str| (w, t.to_string());
        let new = vec![
            l(
                false,
                "Controller: DJI RC 2. 9 logs on it, 7 already archived, 2 downloaded.",
            ),
            l(false, "Import from /x: 2 new, 0 already known."),
            l(
                false,
                "Decode: 2 decoded, 1 keychain request(s) to DJI, 0 failed.",
            ),
            l(
                false,
                "Match: 2 of 9 logs matched to a flight, 7 unmatched (flight without footage).",
            ),
            l(false, "Updated /x/flights.csv"),
        ];
        assert_eq!(
            controller_summary(&new),
            "Controller: 2 new flight logs, decoded, flight log updated"
        );
        let none = vec![
            l(
                false,
                "Controller: DJI RC 2. 9 logs on it, 9 already archived, 0 downloaded.",
            ),
            l(false, "Decode: nothing to do."),
        ];
        assert_eq!(controller_summary(&none), "Controller: nothing new");
        let nodev = vec![l(
            false,
            "No controller found over USB. Plug in the RC 2, unlock it.",
        )];
        assert!(controller_summary(&nodev).starts_with("Controller: problem: not found over USB"));
        let miss = vec![l(false, "missing mtp-detect. Run brew install libmtp")];
        assert!(controller_summary(&miss).contains("brew install libmtp"));
        let warn = vec![
            l(
                false,
                "Controller: DJI RC 2. 9 logs on it, 7 already archived, 2 downloaded.",
            ),
            l(true, "  error: FakeLog.txt: short read"),
        ];
        assert_eq!(
            controller_summary(&warn),
            "Controller: problem: error: FakeLog.txt: short read"
        );
        assert_eq!(controller_summary(&[]), "Controller: nothing new");
        let e = anyhow::anyhow!("disk full\nmore detail");
        assert_eq!(problem_summary(&e), "Controller: problem: disk full");
    }
}
