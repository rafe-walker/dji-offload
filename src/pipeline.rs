//! One complete offload run, driven through a [`Ui`]: find the drone, copy
//! and check, ask before clearing, eject, label the flights, sweep backups.
//! Both front ends call this: `dji-offload run` (Terminal and
//! notifications) and `dji-offload menubar` (panel, menu-bar icon, map).
//!
//! Event order for one drone: `DroneFound`, then either `NothingNew` or
//! `Flights`, `CopyStart`, `FileDone`/`FileFailed`..., `CopyDone`; then, if
//! everything verified, `WipeProgress`/`WipeDone` (after the wipe question),
//! `Ejected`, `BackupDone`, and always `Finished` last. `Warning`, `Error`
//! and `Log` can appear anywhere. A drone with nothing new is left mounted.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::config::{Config, state_dir};
use crate::events::{Event, JobChoice, JobQuestion, Ui, WipeAnswer, WipeQuestion};
use crate::{
    backup, detect, flights, geo, jobs, ledger, macos, offload, outputs, records, space, wipe,
};

#[derive(Clone, Debug, Default)]
pub struct RunOpts {
    /// A specific mount point instead of looking under the volumes root.
    pub source: Option<PathBuf>,
    pub dry_run: bool,
    pub no_eject: bool,
    /// Started automatically (launchd or the menu-bar watcher), not by hand.
    pub auto: bool,
}

/// Everything a run touches outside the drone, so tests can point it at
/// temporary folders and watch the eject call.
pub(crate) struct Env<'a> {
    pub cfg: Config,
    pub state: PathBuf,
    pub eject: &'a dyn Fn(&Path) -> Result<()>,
    pub save_cfg: &'a dyn Fn(&Config) -> Result<()>,
}

pub fn run(opts: &RunOpts, ui: &dyn Ui) -> Result<()> {
    let cfg = Config::load()?;
    let state = state_dir()?;
    run_with(
        opts,
        ui,
        Env {
            cfg,
            state,
            eject: &macos::eject,
            save_cfg: &|c: &Config| c.save(),
        },
    )
}

pub(crate) fn run_with(opts: &RunOpts, ui: &dyn Ui, mut env: Env) -> Result<()> {
    let mut safe = true;
    let r = run_inner(opts, ui, &mut env, &mut safe);
    if let Err(e) = &r {
        ui.emit(Event::Error {
            message: format!("{e:#}"),
            keep_drone: true,
        });
        safe = false;
    }
    ui.emit(Event::Finished {
        safe_to_unplug: safe,
    });
    r
}

fn log(ui: &dyn Ui, line: impl Into<String>) {
    ui.emit(Event::Log { line: line.into() });
}

fn warn(ui: &dyn Ui, message: impl Into<String>) {
    ui.emit(Event::Warning {
        message: message.into(),
    });
}

/// One offload at a time; launchd fires once per mount. An OS file lock is
/// released automatically if the process dies, so a crash never wedges it.
pub(crate) struct Lock(#[allow(dead_code)] fs::File);
impl Lock {
    pub(crate) fn take(state: &Path) -> Result<Option<Lock>> {
        let f = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(state.join("run.lock"))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(Lock(f))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

pub(crate) fn parcel_db(state: &Path) -> PathBuf {
    state.join("parcels.db")
}

pub(crate) fn open_lookup(cfg: &Config, state: &Path) -> Option<geo::Lookup> {
    if !cfg.parcels {
        return None;
    }
    let p = parcel_db(state);
    if !p.exists() {
        return None;
    }
    geo::Lookup::open(&p).ok()
}

fn run_inner(opts: &RunOpts, ui: &dyn Ui, env: &mut Env, safe: &mut bool) -> Result<()> {
    let Some(_lock) = Lock::take(&env.state)? else {
        if !opts.auto {
            log(ui, "Another offload is already running.");
        }
        *safe = false;
        return Ok(());
    };
    if opts.auto {
        std::thread::sleep(Duration::from_secs(3)); // let the volume settle
    }
    let sources = match &opts.source {
        Some(p) => vec![
            detect::inspect(p)
                .with_context(|| format!("{} has no DJI DCIM folder", p.display()))?,
        ],
        None => detect::sources(&env.cfg.volumes_root),
    };
    if sources.is_empty() {
        if !opts.auto {
            log(
                ui,
                format!(
                    "No DJI drone or card found under {}.",
                    env.cfg.volumes_root.display()
                ),
            );
        }
        if !opts.dry_run && !detect::marked_backups(&env.cfg.volumes_root).is_empty() {
            let ledger = ledger::Ledger::open(&env.state.join("ledger.db"))?;
            run_backups(&env.cfg, &ledger, ui, None, false)?;
        }
        return Ok(());
    }
    let dests = offload::destinations(&env.cfg);
    let ledger = ledger::Ledger::open(&env.state.join("ledger.db"))?;
    let lookup = open_lookup(&env.cfg, &env.state);
    if env.cfg.parcels && lookup.is_none() {
        log(
            ui,
            "Parcel database missing: run `dji-offload parcels update` once while online.",
        );
    }

    let mut touched_dirs: Vec<PathBuf> = Vec::new();
    for src in &sources {
        let mut off = offload::Offloader {
            cfg: &env.cfg,
            ledger: &ledger,
            lookup: lookup.as_ref(),
            dests: dests.clone(),
            dry_run: opts.dry_run,
            ui,
        };
        let sum = off.run(src)?;
        if opts.dry_run {
            continue;
        }
        if !sum.errors.is_empty() {
            let n = sum.errors.len();
            ui.emit(Event::Error {
                message: format!(
                    "{n} problem{} while copying, so the drone was not cleared. First: {}",
                    if n == 1 { "" } else { "s" },
                    sum.errors[0]
                ),
                keep_drone: true,
            });
            *safe = false;
            continue;
        }
        for w in &sum.warnings {
            warn(ui, w.clone());
        }

        // Clear the drone: only files checked on every destination.
        let mut wiped = 0usize;
        let mode = env.cfg.wipe_after_offload.to_lowercase();
        if mode == "ask" || mode == "always" {
            let plan = wipe::plan(&ledger, &src.mount, &dests, &env.cfg.skip_extensions)?;
            if !plan.delete.is_empty() {
                let answer = if mode == "always" {
                    WipeAnswer::Clear { always: false }
                } else {
                    ui.confirm_wipe(&wipe_question(&env.cfg, &ledger, &dests, &plan))
                };
                if let WipeAnswer::Clear { always } = answer {
                    if always {
                        env.cfg.wipe_after_offload = "always".into();
                        if let Err(e) = (env.save_cfg)(&env.cfg) {
                            warn(
                                ui,
                                format!("Could not save the setting to always clear: {e:#}"),
                            );
                        }
                    }
                    let (n, bytes, errs) =
                        wipe::execute_with_progress(&plan, &mut |deleted, total| {
                            ui.emit(Event::WipeProgress { deleted, total });
                        });
                    wiped = n;
                    ui.emit(Event::WipeDone {
                        deleted: n,
                        bytes,
                        kept: plan.keep.len(),
                        errors: errs,
                    });
                } else {
                    log(ui, "Drone not cleared (kept).");
                }
            }
            if !plan.keep.is_empty() {
                log(
                    ui,
                    format!(
                        "{} files left on the drone (not verified on every destination).",
                        plan.keep.len()
                    ),
                );
                for (name, why) in plan.keep.iter().take(10) {
                    log(ui, format!("  kept {name}: {why}"));
                }
            }
        }

        // Eject only after a run that moved files; a drone with nothing new
        // stays mounted so the user can look at it.
        if env.cfg.eject_when_done && !opts.no_eject && (sum.copied > 0 || wiped > 0) {
            match (env.eject)(&src.mount) {
                Ok(()) => ui.emit(Event::Ejected {
                    ok: true,
                    note: None,
                }),
                Err(e) => {
                    *safe = false;
                    ui.emit(Event::Ejected {
                        ok: false,
                        note: Some(format!("{e:#}")),
                    });
                }
            }
        }
        post_process(&env.cfg, &ledger, lookup.as_ref(), ui, &sum);
        touched_dirs.extend(sum.touched.iter().map(|(_, _, d)| d.clone()));
    }
    if !opts.dry_run {
        crate::editcopy::remember_last(&env.state, &touched_dirs);
    }

    if !opts.dry_run {
        run_backups(&env.cfg, &ledger, ui, None, false)?;
    }

    // Refresh the parcel copy in the background of a successful run, if stale.
    if env.cfg.parcels && !opts.dry_run {
        let stale = match &lookup {
            None => false, // first download is an explicit step
            Some(l) => l
                .updated()
                .and_then(|u| chrono::DateTime::parse_from_rfc3339(&u).ok())
                .map(|t| {
                    chrono::Local::now().signed_duration_since(t).num_days()
                        >= env.cfg.parcel_refresh_days
                })
                .unwrap_or(true),
        };
        if stale {
            drop(lookup);
            log(
                ui,
                format!(
                    "Parcel data is over {} days old; refreshing…",
                    env.cfg.parcel_refresh_days
                ),
            );
            match geo::update(&parcel_db(&env.state), &mut |_, _| {}) {
                Ok((p, c)) => log(
                    ui,
                    format!("Parcel data refreshed: {p} parcels, {c} cities."),
                ),
                Err(e) => log(ui, format!("Parcel refresh skipped (offline?): {e:#}")),
            }
        }
    }
    Ok(())
}

fn is_photo_ext(p: &Path) -> bool {
    matches!(
        p.extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .as_deref(),
        Some("JPG" | "JPEG" | "DNG")
    )
}

fn is_video_ext(p: &Path) -> bool {
    matches!(
        p.extension()
            .map(|e| e.to_string_lossy().to_uppercase())
            .as_deref(),
        Some("MP4" | "MOV")
    )
}

/// What the user is asked before the drone is cleared.
pub(crate) fn wipe_question(
    cfg: &Config,
    ledger: &ledger::Ledger,
    dests: &[PathBuf],
    plan: &wipe::Plan,
) -> WipeQuestion {
    let flights: BTreeSet<_> = plan
        .delete_keys
        .iter()
        .filter_map(|k| ledger.file_flight(k).ok().flatten())
        .collect();
    WipeQuestion {
        files: plan.delete.len(),
        bytes: plan.bytes,
        photos: plan.delete.iter().filter(|p| is_photo_ext(p)).count(),
        videos: plan.delete.iter().filter(|p| is_video_ext(p)).count(),
        flights: flights.len(),
        checked: dests
            .iter()
            .enumerate()
            .map(|(i, d)| {
                (
                    offload::dest_label(cfg, i, d),
                    plan.checked.get(i).copied().unwrap_or(0),
                    plan.total,
                )
            })
            .collect(),
        kept: plan.keep.clone(),
    }
}

fn flight_label(flight: &flights::Flight, place: &geo::Place) -> String {
    let where_ = place
        .main()
        .map(|p| format!("APN {}", p.apn))
        .or_else(|| place.land.as_ref().map(|l| l.label.clone()))
        .unwrap_or_else(|| "no parcel".into());
    format!("Flight {} on {} ({where_})", flight.num, flight.date)
}

/// After an offload: ask who each new flight is for (one question for all),
/// run the field checks, build deliverables, refresh the spreadsheets.
/// Problems here never undo or block the offload itself.
fn post_process(
    cfg: &Config,
    ledger: &ledger::Ledger,
    lookup: Option<&geo::Lookup>,
    ui: &dyn Ui,
    sum: &offload::Summary,
) {
    let mut chosen: Vec<jobs::Job> = Vec::new();
    let mut questions: Vec<JobQuestion> = Vec::new();
    let mut asked: Vec<usize> = Vec::new();
    let recent = ledger.recent_clients(8).unwrap_or_default();
    for (n, (flight, _, _)) in sum.touched.iter().enumerate() {
        let job = ledger
            .job(flight.date, flight.num)
            .ok()
            .flatten()
            .unwrap_or_default();
        if job.is_empty()
            && cfg.ask_job == "ask"
            && let Some(info) = sum.flight_infos.get(&(flight.date, flight.num))
        {
            questions.push(JobQuestion {
                flight: info.clone(),
                preset: JobChoice {
                    overlay: cfg.overlay,
                    ..JobChoice::default()
                },
                recent_clients: recent.clone(),
            });
            asked.push(n);
        }
        chosen.push(job);
    }
    if !questions.is_empty() {
        let answers = ui.ask_jobs(&questions);
        for (k, &n) in asked.iter().enumerate() {
            let Some(Some(c)) = answers.get(k) else {
                continue;
            };
            if c.is_later() {
                continue;
            }
            let job = jobs::Job {
                client: c.client.clone(),
                library: c.library,
                promo: c.promo,
                overlay: c.overlay,
                package: None,
            };
            let (flight, _, _) = &sum.touched[n];
            match ledger.set_job(flight.date, flight.num, &job) {
                Ok(()) => chosen[n] = job,
                Err(e) => warn(
                    ui,
                    format!("Could not save who flight {} is for: {e:#}", flight.num),
                ),
            }
        }
    }
    for ((flight, place, dir), job) in sum.touched.iter().zip(&chosen) {
        let label = flight_label(flight, place);
        if let Err(e) = process_flight(
            cfg, ledger, lookup, flight, place, dir, job, &label, ui, true,
        ) {
            log(ui, format!("after-offload step for {label}: {e:#}"));
            warn(ui, format!("{label}: {e:#}. Your files are safe."));
        }
    }
    if let Err(e) = rebuild_records(cfg, ledger) {
        log(ui, format!("updating spreadsheets: {e:#}"));
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn process_flight(
    cfg: &Config,
    ledger: &ledger::Ledger,
    lookup: Option<&geo::Lookup>,
    flight: &flights::Flight,
    place: &geo::Place,
    dir: &Path,
    job: &jobs::Job,
    label: &str,
    ui: &dyn Ui,
    notify: bool,
) -> Result<Option<outputs::FieldReport>> {
    let report = if cfg.field_checks {
        let logs = crate::pointing::LogLookup::open(
            &crate::logs::Paths::from_config(cfg).decoded_dir(),
            cfg.log_utc_offset_minutes,
        );
        Some(outputs::field_checks(
            dir,
            label,
            place,
            lookup,
            Some(&logs),
        )?)
    } else {
        None
    };
    if let Some(r) = &report {
        log(ui, format!("{label}: {}", r.headline()));
        if notify && r.needs_attention() {
            warn(
                ui,
                format!(
                    "Check before you leave. Flight {}: {}",
                    flight.num,
                    r.headline()
                ),
            );
        }
    }
    let ctx = outputs::BuildCtx {
        dir,
        flight,
        place,
        job,
        cfg,
        lookup,
        checks: report.as_ref(),
        fingerprint: fingerprint(cfg, ledger, dir),
        parcel_date: lookup
            .and_then(|l| l.updated())
            .map(|u| u.chars().take(10).collect()),
        videos: count_ext(dir, &["MP4", "MOV"]),
    };
    let notes = outputs::build(&ctx)?;
    if !notes.is_empty() {
        log(ui, format!("{label}: {}", notes.join("; ")));
    }
    Ok(report)
}

fn count_ext(dir: &Path, exts: &[&str]) -> usize {
    fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_uppercase();
                    !n.starts_with('.') && exts.iter().any(|x| n.ends_with(&format!(".{x}")))
                })
                .count()
        })
        .unwrap_or(0)
}

/// BLAKE3 over the sorted (name, hash) list of a flight's verified originals,
/// shown on the report so a client copy can be matched to the archive.
fn fingerprint(cfg: &Config, ledger: &ledger::Ledger, dir: &Path) -> Option<String> {
    let dest = cfg.destination.display().to_string();
    let mut lines = Vec::new();
    for e in fs::read_dir(dir).ok()?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        if let Ok(Some((_, hash))) = ledger.copy_record(&dest, &format!("{name}:{}", meta.len())) {
            lines.push(format!("{name} {hash}"));
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.sort();
    let h = blake3::hash(lines.join("\n").as_bytes())
        .to_hex()
        .to_string();
    Some(format!("{} {} {} {}", &h[0..8], &h[8..16], &h[16..24], &h[24..32]).to_uppercase())
}

pub(crate) fn rebuild_records(cfg: &Config, ledger: &ledger::Ledger) -> Result<()> {
    let mut rows = Vec::new();
    for (flight, place) in ledger.all_flights()? {
        let dir = cfg
            .destination
            .join(flight.date.to_string())
            .join(flight.folder.clone().unwrap_or_default());
        let job = ledger.job(flight.date, flight.num)?.unwrap_or_default();
        rows.push(records::Row {
            flight,
            place,
            job,
            dir,
        });
    }
    records::rebuild(&cfg.destination, &rows)?;
    // flights.csv (controller logs); silent no-op until a log has been decoded
    let _ = crate::logs::export::refresh(cfg, ledger);
    Ok(())
}

/// Backup sweep onto every marked backup drive (or just `to`).
pub(crate) fn run_backups(
    cfg: &Config,
    ledger: &ledger::Ledger,
    ui: &dyn Ui,
    to: Option<PathBuf>,
    dry_run: bool,
) -> Result<()> {
    let drives = match to {
        Some(p) => vec![p],
        None => detect::marked_backups(&cfg.volumes_root),
    };
    if drives.is_empty() {
        return Ok(());
    }
    let mut sorted_roots = vec![cfg.destination.clone()];
    for d in detect::marked_destinations(&cfg.volumes_root) {
        sorted_roots.push(d.join(&cfg.external_folder));
    }
    let mut roots = cfg.backup_scan_roots.clone();
    for r in &sorted_roots {
        if !roots.iter().any(|x| r.starts_with(x)) {
            roots.push(r.clone());
        }
    }
    for drive in drives {
        let target = drive.join(&cfg.backup_folder);
        let mut exclude = vec![drive.clone()];
        exclude.extend(
            detect::sources(&cfg.volumes_root)
                .into_iter()
                .map(|s| s.mount),
        );
        log(ui, "Backup: scanning this Mac for DJI files…");
        let found = backup::find(&roots, &exclude);
        let needed = backup::estimate(&found, &target);
        if !dry_run && let Some(msg) = space::shortfall(&target, needed) {
            warn(ui, format!("Drone backup: not enough space. {msg}"));
            continue;
        }
        let mut say = |s: &str| log(ui, s);
        let r = backup::sweep(ledger, &found, &target, &sorted_roots, dry_run, &mut say)?;
        let name = drive
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        for e in &r.errors {
            log(ui, format!("backup error: {e}"));
        }
        log(
            ui,
            format!(
                "Checked {} files{}: {} new ({}) backed up to {name}, {} already there{}{}.",
                r.found,
                if r.duplicates > 0 {
                    format!(" ({} duplicate copies on this Mac)", r.duplicates)
                } else {
                    String::new()
                },
                r.copied,
                space::gb(r.copied_bytes),
                r.already,
                if r.conflicts > 0 {
                    format!(", {} name clashes kept side by side", r.conflicts)
                } else {
                    String::new()
                },
                if r.errors.is_empty() {
                    String::new()
                } else {
                    format!(", {} errors (see log)", r.errors.len())
                },
            ),
        );
        if !dry_run {
            ui.emit(Event::BackupDone {
                drive: name,
                copied: r.copied,
                bytes: r.copied_bytes,
                failed: r.errors.len(),
            });
            if let Some(w) = space::low(&target, cfg.low_space_warn_gb) {
                warn(ui, w);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{RecordingUi, drone, srt, write_parcel_db};
    use std::sync::Mutex;

    struct Rig {
        tmp: tempfile::TempDir,
        ejected: Mutex<Vec<PathBuf>>,
        saved: Mutex<Vec<String>>,
    }

    impl Rig {
        fn new() -> Rig {
            let tmp = tempfile::tempdir().unwrap();
            fs::create_dir_all(tmp.path().join("Volumes")).unwrap();
            fs::create_dir_all(tmp.path().join("state")).unwrap();
            Rig {
                tmp,
                ejected: Mutex::new(vec![]),
                saved: Mutex::new(vec![]),
            }
        }
        fn vols(&self) -> PathBuf {
            self.tmp.path().join("Volumes")
        }
        fn home(&self) -> PathBuf {
            self.tmp.path().join("Drone")
        }
        fn cfg(&self) -> Config {
            Config {
                destination: self.home(),
                volumes_root: self.vols(),
                parcels: true,
                parcel_refresh_days: 100_000,
                ask_job: "never".into(),
                field_checks: false,
                backup_scan_roots: vec![],
                ..Config::default()
            }
        }
        fn run(&self, cfg: Config, ui: &RecordingUi) -> Result<()> {
            let eject = |p: &Path| -> Result<()> {
                self.ejected.lock().unwrap().push(p.to_path_buf());
                Ok(())
            };
            let save = |c: &Config| -> Result<()> {
                self.saved
                    .lock()
                    .unwrap()
                    .push(c.wipe_after_offload.clone());
                Ok(())
            };
            let env = Env {
                cfg,
                state: self.tmp.path().join("state"),
                eject: &eject,
                save_cfg: &save,
            };
            run_with(&RunOpts::default(), ui, env)
        }
        fn ejects(&self) -> usize {
            self.ejected.lock().unwrap().len()
        }
    }

    const FILES: [(&str, &[u8]); 3] = [
        ("DJI_20260428182706_0001_D.MP4", b"video-1"),
        ("DJI_20260428183000_0002_D.JPG", b"photo-2"),
        ("DJI_20260428183100_0003_D.JPG", b"photo-3"),
    ];

    fn add_fixture(rig: &Rig) -> crate::detect::Source {
        let mut files: Vec<(&str, Vec<u8>)> = FILES.iter().map(|(n, b)| (*n, b.to_vec())).collect();
        files.push(("DJI_20260428182706_0001_D.SRT", srt(31.912345, -110.012345)));
        let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        drone(&rig.vols(), &refs)
    }

    fn events_without_logs(ui: &RecordingUi) -> Vec<Event> {
        ui.events()
            .into_iter()
            .filter(|e| !matches!(e, Event::Log { .. } | Event::CopyProgress { .. }))
            .collect()
    }

    fn kinds_without_logs(ui: &RecordingUi) -> Vec<String> {
        ui.kinds()
            .into_iter()
            .filter(|k| k != "log" && k != "copy_progress")
            .collect()
    }

    #[test]
    fn copy_run_emits_events_in_order_and_ejects() {
        let rig = Rig::new();
        write_parcel_db(&rig.tmp.path().join("state/parcels.db"));
        let src = add_fixture(&rig);
        let ui = RecordingUi::default();
        rig.run(rig.cfg(), &ui).unwrap();

        let mut want = vec!["drone_found", "flights", "copy_start"];
        want.extend(["file_done"; 4]); // video, its SRT, two photos
        want.extend(["copy_done", "ejected", "finished"]);
        assert_eq!(kinds_without_logs(&ui), want);

        let ev = events_without_logs(&ui);
        let Event::DroneFound {
            model, new_files, ..
        } = &ev[0]
        else {
            panic!("{ev:?}")
        };
        assert_eq!((model.as_str(), *new_files), ("Mavic 4", 4));
        let flights = ev
            .iter()
            .find_map(|e| {
                if let Event::Flights { flights } = e {
                    Some(flights)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(flights.len(), 1);
        let f = &flights[0];
        assert_eq!(
            (f.apn.as_deref(), f.address.as_deref()),
            (Some("999-12-345A"), Some("100 Example Rd"))
        );
        assert_eq!(
            (f.county.as_deref(), f.acres, f.photos, f.videos, f.other),
            (Some("Cochise County"), Some(4.0), 2, 1, 1)
        );
        assert!(f.centre.is_some() && !f.parcel_rings.is_empty() && f.parcel_rings[0].len() >= 4);
        assert!(
            f.folder
                .starts_with("2026-04-28/Flight-1_1827_APN-999-12-345A"),
            "{}",
            f.folder
        );
        let Event::CopyStart {
            destinations,
            total_files,
            ..
        } = &ev[2]
        else {
            panic!("{ev:?}")
        };
        assert_eq!(
            (
                destinations.len(),
                destinations[0].label.as_str(),
                destinations[0].is_backup,
                *total_files
            ),
            (1, "Mac", false, 4)
        );
        // Running totals count up, and the video carries its position.
        let dones: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let Event::FileDone {
                    done_files,
                    name,
                    lat,
                    kind,
                    ..
                } = e
                {
                    Some((*done_files, name.clone(), *lat, *kind))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(dones.iter().map(|d| d.0).collect::<Vec<_>>(), [1, 2, 3, 4]);
        let video = dones.iter().find(|d| d.1.ends_with(".MP4")).unwrap();
        assert!((video.2.unwrap() - 31.912345).abs() < 1e-9);
        assert_eq!(video.3, crate::events::Kind::Video);
        assert_eq!(rig.ejects(), 1);
        assert_eq!(rig.ejected.lock().unwrap()[0], src.mount);
        assert_eq!(
            ev.last(),
            Some(&Event::Finished {
                safe_to_unplug: true
            })
        );
        // The drone is untouched when wiping is off.
        assert_eq!(
            fs::read_dir(src.mount.join("DCIM/DJI_001"))
                .unwrap()
                .count(),
            4
        );
    }

    #[test]
    fn nothing_new_does_not_eject() {
        let rig = Rig::new();
        let src = add_fixture(&rig);
        let first = RecordingUi::default();
        rig.run(rig.cfg(), &first).unwrap();
        assert_eq!(rig.ejects(), 1);

        let ui = RecordingUi::default();
        rig.run(rig.cfg(), &ui).unwrap();
        assert_eq!(
            kinds_without_logs(&ui),
            ["drone_found", "nothing_new", "finished"]
        );
        assert_eq!(
            rig.ejects(),
            1,
            "a second run with nothing new must not eject"
        );
        assert!(src.mount.join("DCIM/DJI_001").exists());
        assert!(ui.events().contains(&Event::Finished {
            safe_to_unplug: true
        }));
    }

    #[test]
    fn no_eject_flag_and_setting_are_honoured() {
        let rig = Rig::new();
        add_fixture(&rig);
        let ui = RecordingUi::default();
        let cfg = Config {
            eject_when_done: false,
            ..rig.cfg()
        };
        rig.run(cfg, &ui).unwrap();
        assert_eq!(rig.ejects(), 0);
        assert!(!ui.kinds().contains(&"ejected".to_string()));
    }

    #[test]
    fn keep_answer_leaves_every_file_on_the_drone() {
        let rig = Rig::new();
        let src = add_fixture(&rig);
        let ui = RecordingUi::default(); // answers Keep
        rig.run(
            Config {
                wipe_after_offload: "ask".into(),
                ..rig.cfg()
            },
            &ui,
        )
        .unwrap();
        let kinds = kinds_without_logs(&ui);
        assert!(!kinds.contains(&"wipe_done".to_string()), "{kinds:?}");
        assert_eq!(
            fs::read_dir(src.mount.join("DCIM/DJI_001"))
                .unwrap()
                .count(),
            4
        );
        let qs = ui.wipe_questions.lock().unwrap();
        assert_eq!(qs.len(), 1);
        assert_eq!(
            (qs[0].files, qs[0].photos, qs[0].videos, qs[0].flights),
            (4, 2, 1, 1)
        );
        assert_eq!(qs[0].checked, vec![("Mac".to_string(), 4, 4)]);
        assert!(qs[0].kept.is_empty());
        assert!(rig.saved.lock().unwrap().is_empty());
        assert_eq!(rig.ejects(), 1);
    }

    #[test]
    fn clear_answer_deletes_checked_files_and_can_switch_to_always() {
        let rig = Rig::new();
        let src = add_fixture(&rig);
        // A second, marked drive that must also hold every file.
        let t7 = rig.vols().join("T7");
        fs::create_dir_all(&t7).unwrap();
        fs::write(t7.join(crate::detect::DEST_MARKER), b"").unwrap();
        let ui = RecordingUi::default();
        *ui.wipe_answer.lock().unwrap() = WipeAnswer::Clear { always: true };
        rig.run(
            Config {
                wipe_after_offload: "ask".into(),
                ..rig.cfg()
            },
            &ui,
        )
        .unwrap();

        let mut want = vec!["drone_found", "flights", "copy_start"];
        want.extend(["file_done"; 8]); // 4 files x 2 destinations
        want.extend(["copy_done"]);
        want.extend(["wipe_progress"; 4]);
        want.extend(["wipe_done", "ejected", "finished"]);
        assert_eq!(kinds_without_logs(&ui), want);
        assert_eq!(*rig.saved.lock().unwrap(), vec!["always".to_string()]);
        let ev = events_without_logs(&ui);
        let Event::CopyStart {
            destinations,
            total_files,
            ..
        } = &ev[2]
        else {
            panic!()
        };
        assert_eq!(*total_files, 8);
        assert_eq!(
            destinations
                .iter()
                .map(|d| (d.label.as_str(), d.is_backup))
                .collect::<Vec<_>>(),
            [("Mac", false), ("T7", true)]
        );
        let q = ui.wipe_questions.lock().unwrap();
        assert_eq!(
            q[0].checked
                .iter()
                .map(|c| c.0.as_str())
                .collect::<Vec<_>>(),
            ["Mac", "T7"]
        );
        let wd = ev
            .iter()
            .find_map(|e| {
                if let Event::WipeDone {
                    deleted,
                    bytes,
                    kept,
                    errors,
                } = e
                {
                    Some((*deleted, *bytes, *kept, errors.clone()))
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!((wd.0, wd.2, wd.3.len()), (4, 0, 0));
        assert_eq!(
            wd.1,
            (7 + 7 + 7) as u64 + srt(31.912345, -110.012345).len() as u64
        );
        assert_eq!(
            fs::read_dir(src.mount.join("DCIM/DJI_001"))
                .unwrap()
                .count(),
            0
        );
        assert!(t7.join("Drone/2026-04-28").exists());
        assert_eq!(rig.ejects(), 1);
    }

    #[test]
    fn a_failed_copy_blocks_wipe_and_eject() {
        let rig = Rig::new();
        let src = add_fixture(&rig);
        // The main destination sits under a regular file, so nothing can be written.
        let blocker = rig.tmp.path().join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let cfg = Config {
            destination: blocker.join("Drone"),
            wipe_after_offload: "always".into(),
            ..rig.cfg()
        };
        let ui = RecordingUi::default();
        assert!(rig.run(cfg, &ui).is_ok());
        let ev = ui.events();
        assert!(ev.iter().any(|e| matches!(e, Event::FileFailed { .. })));
        assert!(
            ev.iter().any(|e| matches!(
                e,
                Event::Error {
                    keep_drone: true,
                    ..
                }
            )),
            "{ev:?}"
        );
        assert!(
            !ui.kinds()
                .iter()
                .any(|k| k == "wipe_done" || k == "ejected")
        );
        assert_eq!(rig.ejects(), 0);
        assert_eq!(
            ev.last(),
            Some(&Event::Finished {
                safe_to_unplug: false
            })
        );
        assert_eq!(
            fs::read_dir(src.mount.join("DCIM/DJI_001"))
                .unwrap()
                .count(),
            4
        );
    }

    #[test]
    fn eject_failure_is_reported() {
        let rig = Rig::new();
        add_fixture(&rig);
        let ui = RecordingUi::default();
        let eject = |_: &Path| -> Result<()> { anyhow::bail!("volume busy") };
        let save = |_: &Config| -> Result<()> { Ok(()) };
        let env = Env {
            cfg: rig.cfg(),
            state: rig.tmp.path().join("state"),
            eject: &eject,
            save_cfg: &save,
        };
        run_with(&RunOpts::default(), &ui, env).unwrap();
        let ev = ui.events();
        assert!(ev.iter().any(|e| matches!(e, Event::Ejected { ok: false, note: Some(n) } if n.contains("volume busy"))));
        assert_eq!(
            ev.last(),
            Some(&Event::Finished {
                safe_to_unplug: false
            })
        );
    }

    #[test]
    fn job_answers_are_saved_per_flight() {
        let rig = Rig::new();
        add_fixture(&rig);
        let ui = RecordingUi::default();
        *ui.job_answer.lock().unwrap() = Some(JobChoice {
            client: Some("Example Realty".into()),
            library: true,
            promo: false,
            overlay: false,
        });
        rig.run(
            Config {
                ask_job: "ask".into(),
                ..rig.cfg()
            },
            &ui,
        )
        .unwrap();
        let qs = ui.job_questions.lock().unwrap();
        assert_eq!(qs.len(), 1);
        assert_eq!(qs[0].flight.num, 1);
        let ledger = ledger::Ledger::open(&rig.tmp.path().join("state/ledger.db")).unwrap();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 4, 28).unwrap();
        let job = ledger.job(date, 1).unwrap().unwrap();
        assert_eq!(
            (job.client.as_deref(), job.library),
            (Some("Example Realty"), true)
        );
    }
}
