//! The offload itself: find new files, sort them into flights, tag the
//! flights with parcels, copy and verify to every destination.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::Result;
use chrono::{Duration, NaiveDate};

use crate::config::Config;
use crate::copy::{Outcome, Phase, copy_verified_with};
use crate::detect::Source;
use crate::events::{CopyPhase, Destination, Event, FlightInfo, Kind, Ui};
use crate::flights::{self, Flight};
use crate::geo::{Lookup, Place};
use crate::ledger::Ledger;
use crate::media::{self, MediaFile};
use crate::report;

/// Shortest gap between two `CopyProgress` events for one pass (~4 a second).
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(Debug, Default)]
pub struct Summary {
    pub copied: usize,
    pub copied_bytes: u64,
    pub skipped: usize,
    pub errors: Vec<String>,
    /// Non-fatal notices (low space).
    pub warnings: Vec<String>,
    /// Files already verified at every destination (the drone had nothing new).
    pub nothing_new: bool,
    /// Copies that were already there with a matching hash.
    pub already_there: usize,
    /// One entry per flight that got new files, as sent in `Event::Flights`.
    pub flight_infos: BTreeMap<(NaiveDate, u32), FlightInfo>,
    /// e.g. "2026-04-28/Flight-1_1827_APN-999-12-345A"
    pub folders: BTreeSet<String>,
    /// Flights that received new files in the main destination, with their folder there.
    pub touched: Vec<(Flight, Place, PathBuf)>,
}

pub struct Offloader<'a> {
    pub cfg: &'a Config,
    pub ledger: &'a Ledger,
    pub lookup: Option<&'a Lookup>,
    pub dests: Vec<PathBuf>,
    pub dry_run: bool,
    pub ui: &'a dyn Ui,
}

type FlightKey = (NaiveDate, u32);

impl Offloader<'_> {
    pub fn run(&mut self, src: &Source) -> Result<Summary> {
        let mut sum = Summary::default();
        let files = media::scan(&src.mount, &self.cfg.skip_extensions)?;
        let dest_keys: Vec<String> = self.dests.iter().map(|d| d.display().to_string()).collect();

        let mut pending: Vec<&MediaFile> = Vec::new();
        for f in &files {
            let mut needed = false;
            for d in &dest_keys {
                if !self.ledger.is_copied(d, &f.key())? {
                    needed = true;
                }
            }
            if needed {
                pending.push(f)
            } else {
                sum.skipped += 1
            }
        }
        self.ui.emit(Event::DroneFound {
            model: src.model.clone(),
            mount: src.mount.display().to_string(),
            files: files.len(),
            new_files: pending.len(),
            new_bytes: pending.iter().map(|f| f.size).sum(),
        });
        self.log(format!(
            "{}: {} files on the drone, {} new",
            src.model,
            files.len(),
            pending.len()
        ));
        if pending.is_empty() {
            sum.nothing_new = true;
            self.ui.emit(Event::NothingNew {
                model: src.model.clone(),
                files_on_drone: files.len(),
            });
            return Ok(sum);
        }

        // 1. Flights: reuse earlier assignments, assign the rest.
        let dates: BTreeSet<NaiveDate> = pending.iter().map(|f| f.date()).collect();
        let mut known: Vec<Flight> = Vec::new();
        let mut places: Vec<Place> = Vec::new();
        for d in &dates {
            for (f, p) in self.ledger.flights_on(*d)? {
                known.push(f);
                places.push(p);
            }
        }
        let mut assigned: BTreeMap<String, FlightKey> = BTreeMap::new();
        let mut fresh: Vec<&MediaFile> = Vec::new();
        for f in &pending {
            match self.ledger.file_flight(&f.key())? {
                Some(k) => {
                    assigned.insert(f.key(), k);
                }
                None => fresh.push(f),
            }
        }
        // Positions of the new files: they split flights that move between properties.
        let fresh_gps: Vec<Option<(f64, f64)>> = fresh.iter().map(|f| media::gps(f)).collect();
        let items: Vec<flights::Item> = fresh
            .iter()
            .zip(&fresh_gps)
            .map(|(f, &pos)| flights::Item { time: f.taken, pos })
            .collect();
        let mut anchors: Vec<Option<(f64, f64)>> = places.iter().map(|p| p.centre).collect();
        let idx = flights::assign_geo(
            &mut known,
            &mut anchors,
            &items,
            Duration::minutes(self.cfg.flight_gap_minutes),
            self.cfg.flight_split_meters as f64,
        );
        places.resize(known.len(), Place::default());

        // 2. Where was each flight? Only the new files add information.
        let mut fixes: BTreeMap<usize, Vec<(f64, f64)>> = BTreeMap::new();
        for (g, &i) in fresh_gps.iter().zip(&idx) {
            if let Some(g) = *g {
                fixes.entry(i).or_default().push(g);
            }
        }
        let touched: BTreeSet<usize> = idx.iter().copied().collect();
        if !self.dry_run {
            self.ledger.begin()?;
        }
        for &i in &touched {
            let pts = fixes.get(&i).cloned().unwrap_or_default();
            let newer = match self.lookup {
                Some(l) => l.place(&pts)?,
                None => Place {
                    centre: crate::geo::centre(&pts),
                    geotagged: pts.len(),
                    ..Place::default()
                },
            };
            places[i] = places[i].merge(&newer);
            if known[i].folder.is_none() {
                known[i].folder = Some(report::folder_name(&known[i], &places[i]));
            }
            if !self.dry_run {
                self.ledger.save_flight(&known[i], &places[i])?;
            }
        }
        for (f, &i) in fresh.iter().zip(&idx) {
            let k = (known[i].date, known[i].num);
            assigned.insert(f.key(), k);
            if !self.dry_run {
                self.ledger.set_file_flight(&f.key(), k.0, k.1)?;
            }
        }
        if !self.dry_run {
            self.ledger.commit()?;
        }

        let by_key: BTreeMap<FlightKey, usize> = known
            .iter()
            .enumerate()
            .map(|(i, f)| ((f.date, f.num), i))
            .collect();
        let folder_of = |k: &FlightKey| -> Option<(PathBuf, usize)> {
            let i = *by_key.get(k)?;
            let f = &known[i];
            Some((PathBuf::from(f.date.to_string()).join(f.folder.clone()?), i))
        };

        // Tell the front end which flights these files belong to.
        let mut info_index: BTreeMap<usize, usize> = BTreeMap::new(); // known index -> position in the event
        let mut infos: Vec<FlightInfo> = Vec::new();
        for &i in &touched {
            info_index.insert(i, infos.len());
            let mine: Vec<&&MediaFile> = pending
                .iter()
                .filter(|f| assigned.get(&f.key()).and_then(|k| by_key.get(k)) == Some(&i))
                .collect();
            let info = self.flight_info(infos.len(), &known[i], &places[i], &mine);
            sum.flight_infos
                .insert((known[i].date, known[i].num), info.clone());
            infos.push(info);
        }
        self.ui.emit(Event::Flights { flights: infos });

        // 3. Copy and verify, destination by destination.
        let started = std::time::Instant::now();
        let mut done_files = 0usize;
        let mut done_bytes = 0u64;
        let mut failed = 0usize;
        let mut unique: BTreeSet<_> = BTreeSet::new();
        let mut unique_bytes = 0u64;
        let mut geo_cache: BTreeMap<String, Position> = BTreeMap::new();
        if !self.dry_run {
            let (mut total_files, mut total_bytes) = (0usize, 0u64);
            for (di, _) in self.dests.iter().enumerate() {
                for f in &pending {
                    if !self.ledger.is_copied(&dest_keys[di], &f.key())? {
                        total_files += 1;
                        total_bytes += f.size;
                    }
                }
            }
            self.ui.emit(Event::CopyStart {
                destinations: destination_infos(self.cfg, &self.dests),
                total_files,
                total_bytes,
            });
        }
        let mut written: BTreeSet<(usize, usize)> = BTreeSet::new(); // (dest, flight)
        for (di, dest) in self.dests.iter().enumerate() {
            let mut needed = 0u64;
            for f in &pending {
                if !self.ledger.is_copied(&dest_keys[di], &f.key())? {
                    needed += f.size;
                }
            }
            if !self.dry_run
                && let Some(msg) = crate::space::shortfall(dest, needed)
            {
                sum.errors.push(msg);
                continue;
            }
            for f in &pending {
                if self.ledger.is_copied(&dest_keys[di], &f.key())? {
                    continue;
                }
                let Some((rel_dir, fi)) = assigned.get(&f.key()).and_then(&folder_of) else {
                    sum.errors.push(format!("{}: no flight assigned", f.name));
                    continue;
                };
                let rel = rel_dir.join(&f.name);
                sum.folders.insert(rel_dir.display().to_string());
                if self.dry_run {
                    self.log(format!(
                        "would copy {} -> {}",
                        f.name,
                        dest.join(&rel).display()
                    ));
                    continue;
                }
                let flight_ix = info_index.get(&fi).copied().unwrap_or(0);
                let mut last_sent: Option<(std::time::Instant, Phase)> = None;
                let base_bytes = done_bytes;
                let ui = self.ui;
                let result = copy_verified_with(
                    &f.path,
                    &dest.join(&rel),
                    &mut |phase, pass_done, pass_total| {
                        // At most ~4 events a second, plus the first of each pass.
                        let now = std::time::Instant::now();
                        if let Some((t, p)) = last_sent
                            && p == phase
                            && now.duration_since(t) < PROGRESS_EVERY
                        {
                            return;
                        }
                        last_sent = Some((now, phase));
                        ui.emit(Event::CopyProgress {
                            dest: di,
                            flight: flight_ix,
                            name: f.name.clone(),
                            phase: if phase == Phase::Copy {
                                CopyPhase::Copy
                            } else {
                                CopyPhase::Check
                            },
                            pass_done,
                            pass_total,
                            file_bytes: f.size,
                            done_bytes: base_bytes,
                        });
                    },
                );
                match result {
                    Ok(out) => {
                        let hash = match out {
                            Outcome::Copied(h) => {
                                sum.copied += 1;
                                sum.copied_bytes += f.size;
                                h
                            }
                            Outcome::AlreadyThere(h) => {
                                sum.already_there += 1;
                                h
                            }
                        };
                        self.ledger.record_copy(
                            &dest_keys[di],
                            &f.key(),
                            &rel.display().to_string(),
                            &hash,
                        )?;
                        written.insert((di, fi));
                        if unique.insert(f.key()) {
                            unique_bytes += f.size;
                        }
                        done_files += 1;
                        done_bytes += f.size;
                        let (lat, lon, yaw, alt_m) =
                            *geo_cache.entry(f.key()).or_insert_with(|| position(f));
                        self.ui.emit(Event::FileDone {
                            dest: di,
                            flight: info_index.get(&fi).copied().unwrap_or(0),
                            name: f.name.clone(),
                            kind: kind_of(f),
                            bytes: f.size,
                            done_files,
                            done_bytes,
                            lat,
                            lon,
                            yaw,
                            alt_m,
                        });
                    }
                    Err(e) => {
                        let error = format!("{e:#}");
                        failed += 1;
                        self.ui.emit(Event::FileFailed {
                            dest: di,
                            name: f.name.clone(),
                            error: error.clone(),
                        });
                        sum.errors.push(format!("{}: {error}", f.name));
                    }
                }
            }
        }

        for dest in &self.dests {
            if let Some(w) = crate::space::low(dest, self.cfg.low_space_warn_gb) {
                sum.warnings.push(w);
            }
        }

        // 4. Summaries.
        let source_note = self
            .lookup
            .and_then(|l| l.updated())
            .map(|u| u.chars().take(10).collect::<String>());
        for &(di, fi) in &written {
            if di == 0 {
                let f = &known[fi];
                let dir = self.dests[0]
                    .join(f.date.to_string())
                    .join(f.folder.clone().unwrap_or_default());
                sum.touched.push((f.clone(), places[fi].clone(), dir));
            }
        }
        for (di, fi) in written {
            let f = &known[fi];
            let dir = self.dests[di]
                .join(f.date.to_string())
                .join(f.folder.clone().unwrap_or_default());
            if let Err(e) = report::write(&dir, f, &places[fi], &src.model, source_note.as_deref())
            {
                sum.errors
                    .push(format!("shoot-info.txt in {}: {e:#}", dir.display()));
            }
        }
        if !self.dry_run {
            self.ui.emit(Event::CopyDone {
                copied: sum.copied,
                bytes: sum.copied_bytes,
                already_there: sum.already_there,
                // Every problem counts, not only failed files (e.g. no room on a drive).
                failed: sum.errors.len().max(failed),
                seconds: started.elapsed().as_secs_f64(),
                unique_files: unique.len(),
                unique_bytes,
                drives: self.dests.len(),
            });
        }
        Ok(sum)
    }

    fn log(&self, line: String) {
        self.ui.emit(Event::Log { line });
    }

    fn flight_info(
        &self,
        index: usize,
        f: &Flight,
        place: &Place,
        files: &[&&MediaFile],
    ) -> FlightInfo {
        let main = place.main();
        let parcel_rings = match (self.lookup, main) {
            (Some(l), Some(p)) => l.geometry(&p.apn).ok().flatten().unwrap_or_default(),
            _ => Vec::new(),
        };
        FlightInfo {
            index,
            date: f.date.to_string(),
            num: f.num,
            start: f.start.format("%H:%M").to_string(),
            end: f.end.format("%H:%M").to_string(),
            photos: files.iter().filter(|m| m.is_photo()).count(),
            videos: files.iter().filter(|m| m.is_video()).count(),
            other: files
                .iter()
                .filter(|m| !m.is_photo() && !m.is_video())
                .count(),
            bytes: files.iter().map(|m| m.size).sum(),
            folder: format!(
                "{}/{}",
                f.date,
                f.folder.clone().unwrap_or_else(|| f.default_folder())
            ),
            apn: main.map(|p| p.apn.clone()),
            address: main
                .and_then(|p| p.situs.as_deref())
                .map(crate::geo::title_case),
            acres: main.and_then(|p| p.acres),
            city: place.city.clone(),
            county: self.lookup.is_some().then(|| "Cochise County".to_string()),
            centre: place.centre,
            parcel_rings,
        }
    }
}

fn kind_of(f: &MediaFile) -> Kind {
    if f.is_photo() {
        Kind::Photo
    } else if f.is_video() {
        Kind::Video
    } else {
        Kind::Other
    }
}

type Position = (Option<f64>, Option<f64>, Option<f64>, Option<f64>);

/// (lat, lon, yaw, height above take-off) of a file. Photos are read once
/// (EXIF plus the DJI XMP block, the first 256 KB); videos use their `.SRT`.
fn position(f: &MediaFile) -> Position {
    if f.is_photo()
        && let Some(s) = crate::coverage::read_shot(&f.path)
    {
        return (Some(s.lat), Some(s.lon), s.gimbal_yaw, s.rel_alt_m);
    }
    match media::gps(f) {
        Some((lat, lon)) => (Some(lat), Some(lon), None, None),
        None => (None, None, None, None),
    }
}

/// Label shown for a destination: "Mac" for the main folder, else the
/// volume name of the drive.
pub fn dest_label(cfg: &Config, index: usize, dest: &std::path::Path) -> String {
    if index == 0 {
        return "Mac".into();
    }
    let rel = dest.strip_prefix(&cfg.volumes_root).unwrap_or(dest);
    rel.components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .unwrap_or_else(|| dest.display().to_string())
}

pub fn destination_infos(cfg: &Config, dests: &[PathBuf]) -> Vec<Destination> {
    dests
        .iter()
        .enumerate()
        .map(|(i, d)| Destination {
            label: dest_label(cfg, i, d),
            path: d.display().to_string(),
            is_backup: i > 0,
        })
        .collect()
}

/// The main destination plus any marked external drives that are mounted.
pub fn destinations(cfg: &Config) -> Vec<PathBuf> {
    let mut v = vec![cfg.destination.clone()];
    for drive in crate::detect::marked_destinations(&cfg.volumes_root) {
        v.push(drive.join(&cfg.external_folder));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{RecordingUi, drone, parcel_db, srt};
    use std::fs;

    #[test]
    fn moving_between_properties_splits_flights_and_stays_stable() {
        let tmp = tempfile::tempdir().unwrap();
        let vols = tmp.path().join("Volumes");
        let home = tmp.path().join("Drone");
        let cfg = Config {
            destination: home.clone(),
            volumes_root: vols.clone(),
            ..Config::default()
        };
        let ledger = Ledger::open(&tmp.path().join("ledger.db")).unwrap();
        let lookup = parcel_db(tmp.path());
        let ui = RecordingUi::default();
        // Clips two minutes apart, 1.5 km apart (the second is off the fictional parcel).
        let src = drone(
            &vols,
            &[
                ("DJI_20260428182706_0001_D.MP4", b"video-1"),
                ("DJI_20260428182706_0001_D.SRT", &srt(31.9100, -110.0100)),
                ("DJI_20260428182906_0002_D.MP4", b"video-2"),
                ("DJI_20260428182906_0002_D.SRT", &srt(31.9235, -110.0100)),
            ],
        );
        let day = home.join("2026-04-28");
        let dirs = |p: &std::path::Path| {
            let mut v: Vec<String> = fs::read_dir(p)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            v.sort();
            v
        };
        let mut off = Offloader {
            cfg: &cfg,
            ledger: &ledger,
            lookup: Some(&lookup),
            dests: vec![home.clone()],
            dry_run: false,
            ui: &ui,
        };
        let s = off.run(&src).unwrap();
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        let d = dirs(&day);
        assert_eq!(d.len(), 2, "{d:?}");
        assert!(d[0].starts_with("Flight-1_1827_APN-999-12-345A"), "{d:?}");
        assert!(
            day.join(&d[0])
                .join("DJI_20260428182706_0001_D.SRT")
                .exists(),
            "sidecar follows its clip"
        );
        assert!(
            day.join(&d[1])
                .join("DJI_20260428182906_0002_D.SRT")
                .exists()
        );

        // Next plug-in: a clip still at the second spot joins that flight; one
        // back at the first spot rejoins the first.
        fs::write(
            src.mount.join("DCIM/DJI_001/DJI_20260428183106_0003_D.MP4"),
            b"video-3",
        )
        .unwrap();
        fs::write(
            src.mount.join("DCIM/DJI_001/DJI_20260428183106_0003_D.SRT"),
            srt(31.9236, -110.0101),
        )
        .unwrap();
        fs::write(
            src.mount.join("DCIM/DJI_001/DJI_20260428183306_0004_D.MP4"),
            b"video-4",
        )
        .unwrap();
        fs::write(
            src.mount.join("DCIM/DJI_001/DJI_20260428183306_0004_D.SRT"),
            srt(31.9101, -110.0100),
        )
        .unwrap();
        let mut off = Offloader {
            cfg: &cfg,
            ledger: &ledger,
            lookup: Some(&lookup),
            dests: vec![home.clone()],
            dry_run: false,
            ui: &ui,
        };
        let s = off.run(&src).unwrap();
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        assert_eq!(dirs(&day), d, "no new flight folders");
        assert!(
            day.join(&d[1])
                .join("DJI_20260428183106_0003_D.MP4")
                .exists()
        );
        assert!(
            day.join(&d[0])
                .join("DJI_20260428183306_0004_D.MP4")
                .exists()
        );

        // With splitting off, a fresh day stays one flight.
        let cfg0 = Config {
            flight_split_meters: 0,
            ..cfg.clone()
        };
        let ledger0 = Ledger::open(&tmp.path().join("ledger0.db")).unwrap();
        let home0 = tmp.path().join("Drone0");
        let cfg0 = Config {
            destination: home0.clone(),
            ..cfg0
        };
        let mut off = Offloader {
            cfg: &cfg0,
            ledger: &ledger0,
            lookup: Some(&lookup),
            dests: vec![home0.clone()],
            dry_run: false,
            ui: &ui,
        };
        off.run(&src).unwrap();
        assert_eq!(dirs(&home0.join("2026-04-28")).len(), 1);
    }

    #[test]
    fn full_offload_twice_then_new_drive() {
        let tmp = tempfile::tempdir().unwrap();
        let vols = tmp.path().join("Volumes");
        let home = tmp.path().join("Drone");
        let cfg = Config {
            destination: home.clone(),
            volumes_root: vols.clone(),
            ..Config::default()
        };
        let ledger = Ledger::open(&tmp.path().join("ledger.db")).unwrap();
        let lookup = parcel_db(tmp.path());
        let ui = RecordingUi::default();

        // Flight 1 (video with GPS over the parcel) and flight 2 (photos, no GPS).
        let src = drone(
            &vols,
            &[
                ("DJI_20260428182706_0001_D.MP4", b"video-1"),
                (
                    "DJI_20260428182706_0001_D.SRT",
                    &srt(31.912345, -110.012345),
                ),
                ("DJI_20260428182706_0001_D.LRF", b"preview"),
                ("DJI_20260428183000_0002_D.JPG", b"photo-2"),
                ("DJI_20260428190500_0003_D.JPG", b"photo-3"),
            ],
        );
        let mut off = Offloader {
            cfg: &cfg,
            ledger: &ledger,
            lookup: Some(&lookup),
            dests: vec![home.clone()],
            dry_run: false,
            ui: &ui,
        };
        let s = off.run(&src).unwrap();
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        assert_eq!(s.copied, 4); // LRF skipped
        let f1 = home.join("2026-04-28/Flight-1_1827_APN-999-12-345A");
        assert!(f1.join("DJI_20260428182706_0001_D.MP4").exists());
        assert!(f1.join("DJI_20260428183000_0002_D.JPG").exists());
        assert!(!f1.join("DJI_20260428182706_0001_D.LRF").exists());
        assert!(
            home.join("2026-04-28/Flight-2_1905/DJI_20260428190500_0003_D.JPG")
                .exists()
        );
        let info = fs::read_to_string(f1.join("shoot-info.txt")).unwrap();
        assert!(
            info.contains("999-12-345A")
                && info.contains("100 Example Rd")
                && info.contains("Unincorporated"),
            "{info}"
        );

        // Plug in again after another flight: only the new file moves, into Flight-3.
        fs::write(
            src.mount.join("DCIM/DJI_001/DJI_20260428194000_0004_D.JPG"),
            b"photo-4",
        )
        .unwrap();
        let mut off = Offloader {
            cfg: &cfg,
            ledger: &ledger,
            lookup: Some(&lookup),
            dests: vec![home.clone()],
            dry_run: false,
            ui: &ui,
        };
        let s = off.run(&src).unwrap();
        assert_eq!((s.copied, s.skipped), (1, 4));
        assert!(
            home.join("2026-04-28/Flight-3_1940/DJI_20260428194000_0004_D.JPG")
                .exists()
        );

        // A backup drive marked later receives everything, in the same folders.
        let t7 = vols.join("T7");
        fs::create_dir_all(&t7).unwrap();
        fs::write(t7.join(crate::detect::DEST_MARKER), b"").unwrap();
        let dests = destinations(&cfg);
        assert_eq!(dests.len(), 2);
        let mut off = Offloader {
            cfg: &cfg,
            ledger: &ledger,
            lookup: Some(&lookup),
            dests,
            dry_run: false,
            ui: &ui,
        };
        let s = off.run(&src).unwrap();
        assert_eq!(s.copied, 5);
        assert!(
            t7.join("Drone/2026-04-28/Flight-1_1827_APN-999-12-345A/DJI_20260428182706_0001_D.SRT")
                .exists()
        );
        assert!(
            t7.join("Drone/2026-04-28/Flight-3_1940/shoot-info.txt")
                .exists()
        );
        // The drone itself is never modified.
        assert_eq!(
            fs::read_dir(src.mount.join("DCIM/DJI_001"))
                .unwrap()
                .count(),
            6
        );
    }

    #[test]
    fn marked_drives_are_destinations_and_gate_the_wipe() {
        let tmp = tempfile::tempdir().unwrap();
        let vols = tmp.path().join("Volumes");
        let home = tmp.path().join("Drone");
        let cfg = Config {
            destination: home.clone(),
            volumes_root: vols.clone(),
            parcels: false,
            ..Config::default()
        };
        let ledger = Ledger::open(&tmp.path().join("ledger.db")).unwrap();
        let ui = RecordingUi::default();
        let src = drone(
            &vols,
            &[
                ("DJI_20260428183000_0001_D.JPG", b"photo-1"),
                ("DJI_20260428183100_0002_D.JPG", b"photo-2"),
            ],
        );

        // A drive marked as an offload drive is a destination; a sweep-only
        // backup drive (mark-backup) is not.
        let t7 = vols.join("T7");
        let sweep = vols.join("Sweep");
        fs::create_dir_all(&t7).unwrap();
        fs::create_dir_all(&sweep).unwrap();
        fs::write(t7.join(crate::detect::DEST_MARKER), b"").unwrap();
        fs::write(sweep.join(crate::detect::BACKUP_MARKER), b"").unwrap();
        let dests = destinations(&cfg);
        assert_eq!(dests, vec![home.clone(), t7.join("Drone")]);
        let labels: Vec<String> = destination_infos(&cfg, &dests)
            .into_iter()
            .map(|d| d.label)
            .collect();
        assert_eq!(labels, ["Mac", "T7"]);

        // Both get every file, copied and checked.
        let mut off = Offloader {
            cfg: &cfg,
            ledger: &ledger,
            lookup: None,
            dests: dests.clone(),
            dry_run: false,
            ui: &ui,
        };
        let s = off.run(&src).unwrap();
        assert!(s.errors.is_empty(), "{:?}", s.errors);
        assert_eq!(s.copied, 4); // 2 files x 2 destinations
        for d in &dests {
            assert!(
                d.join("2026-04-28/Flight-1_1830/DJI_20260428183000_0001_D.JPG")
                    .exists(),
                "{}",
                d.display()
            );
        }
        let done = ui
            .events()
            .into_iter()
            .filter(|e| matches!(e, Event::FileDone { .. }))
            .count();
        assert_eq!(done, 4);
        // CopyDone counts copies and, separately, each file once.
        let cd = ui.events().into_iter().find_map(|e| match e {
            Event::CopyDone {
                copied,
                unique_files,
                unique_bytes,
                drives,
                ..
            } => Some((copied, unique_files, unique_bytes, drives)),
            _ => None,
        });
        assert_eq!(cd, Some((4, 2, 14, 2)));
        // Progress events come before their file's FileDone and never run backwards within a pass.
        let evs = ui.events();
        for (i, e) in evs.iter().enumerate() {
            if let Event::CopyProgress {
                name,
                pass_done,
                pass_total,
                file_bytes,
                ..
            } = e
            {
                assert!(pass_done <= pass_total && *file_bytes == 7, "{e:?}");
                assert!(
                    evs[i..]
                        .iter()
                        .any(|l| matches!(l, Event::FileDone { name: n, .. } if n == name))
                );
            }
        }
        assert!(evs.iter().any(|e| matches!(
            e,
            Event::CopyProgress {
                phase: CopyPhase::Copy,
                ..
            }
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            Event::CopyProgress {
                phase: CopyPhase::Check,
                ..
            }
        )));
        let plan = crate::wipe::plan(&ledger, &src.mount, &dests, &cfg.skip_extensions).unwrap();
        assert_eq!((plan.delete.len(), plan.keep.len()), (2, 0));
        assert_eq!(plan.checked, vec![2, 2]);

        // A file that reached the Mac but not the mounted drive stays on the drone.
        fs::write(
            src.mount.join("DCIM/DJI_001/DJI_20260428184000_0003_D.JPG"),
            b"photo-3",
        )
        .unwrap();
        let mut off = Offloader {
            cfg: &cfg,
            ledger: &ledger,
            lookup: None,
            dests: vec![home.clone()],
            dry_run: false,
            ui: &ui,
        };
        off.run(&src).unwrap();
        let plan = crate::wipe::plan(&ledger, &src.mount, &dests, &cfg.skip_extensions).unwrap();
        assert_eq!(plan.delete.len(), 2);
        assert_eq!(plan.keep.len(), 1);
        assert!(
            plan.keep[0].0.contains("0003") && plan.keep[0].1.contains("not copied to"),
            "{:?}",
            plan.keep
        );
        assert_eq!(plan.checked, vec![3, 2]);

        // A copy on the drive that no longer matches also keeps the original.
        fs::write(
            t7.join("Drone/2026-04-28/Flight-1_1830/DJI_20260428183000_0001_D.JPG"),
            b"rotten!!",
        )
        .unwrap();
        let plan = crate::wipe::plan(&ledger, &src.mount, &dests, &cfg.skip_extensions).unwrap();
        assert_eq!(plan.delete.len(), 1);
        assert!(
            plan.keep
                .iter()
                .any(|(n, why)| n.contains("0001") && why.contains("no longer matches"))
        );
    }
}
