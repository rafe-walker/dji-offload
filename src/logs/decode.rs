//! Decoding flight logs: keychains are fetched once per log and cached next to
//! the archive, the parser sits behind a trait (so tests need no real logs),
//! and each log yields a 10 Hz CSV plus one summary row.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Paths;
use super::store::{LogRow, Store};

/// One decoded OSD record (about 10 per second).
#[derive(Debug, Clone, Default)]
pub struct Sample {
    /// Seconds since take-off, as the log counts them.
    pub t: f32,
    pub lat: f64,
    pub lon: f64,
    pub height_m: f32,
    pub h_speed_ms: f32,
    pub battery_pct: Option<u8>,
    pub is_photo: bool,
    pub is_video: bool,
    pub warn: bool,
    pub rth: bool,
    /// Home point as the log reports it at this sample.
    pub home: Option<(f64, f64)>,
    /// Gimbal pitch in degrees (-90 is straight down).
    pub gimbal_pitch: f32,
    /// Gimbal yaw in degrees, as the log reports it.
    pub gimbal_yaw: f32,
    /// Aircraft heading (yaw) in degrees, as the log reports it.
    pub heading: f32,
}

/// What a log says about itself without decrypting any records.
#[derive(Debug, Clone, Default)]
pub struct LogMeta {
    pub log_version: u8,
    pub product: String,
    pub start_utc: Option<DateTime<Utc>>,
    pub total_time_s: f64,
    pub aircraft_serial: String,
    pub battery_serial: String,
    pub app_version: String,
}

#[derive(Debug, Clone, Default)]
pub struct Decoded {
    pub samples: Vec<Sample>,
    pub aircraft_serial: Option<String>,
    pub battery_serial: Option<String>,
    /// Flight-controller (aircraft) firmware, e.g. "1.0.9.0", when the log carries it.
    pub aircraft_firmware: Option<String>,
    /// Remote-controller firmware, when the log carries it.
    pub rc_firmware: Option<String>,
}

/// A log file opened by a parser.
pub trait OpenLog {
    fn meta(&self) -> LogMeta;
    /// Ask DJI for this log's keychains; returns them as JSON for the cache.
    /// The only call that touches the network.
    fn fetch_keychains(&self, api_key: &str) -> Result<String>;
    /// Decode every record. `keychains` is the cached JSON (None for old logs).
    fn decode(&self, keychains: Option<&str>) -> Result<Decoded>;
}

pub trait LogParser {
    fn open(&self, bytes: Vec<u8>) -> Result<Box<dyn OpenLog>>;
}

/// Everything `match` and the spreadsheet need to know about one log.
/// Times are UTC unix seconds; local time is derived at export from the
/// configured offset. The aircraft serial stays in the ledger and is never
/// written to a spreadsheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogSummary {
    pub hash: String,
    pub name: String,
    pub product: String,
    pub log_version: u8,
    pub start_utc: i64,
    pub end_utc: i64,
    pub duration_s: f64,
    pub distance_m: f64,
    pub max_height_m: f64,
    pub max_h_speed_ms: f64,
    pub max_dist_home_m: f64,
    pub home: Option<(f64, f64)>,
    /// Mean position of the track.
    pub centre: Option<(f64, f64)>,
    pub battery_start: Option<u8>,
    pub battery_end: Option<u8>,
    pub battery_serial: String,
    pub aircraft_serial: String,
    pub app_version: String,
    pub warnings: u32,
    pub rth_events: u32,
    pub photos: u32,
    pub videos: u32,
    pub samples: u32,
}

impl LogSummary {
    pub fn start(&self) -> DateTime<Utc> {
        DateTime::from_timestamp(self.start_utc, 0).unwrap_or_default()
    }
    pub fn end(&self) -> DateTime<Utc> {
        DateTime::from_timestamp(self.end_utc, 0).unwrap_or_default()
    }
    /// Local wall-clock start/end for a fixed UTC offset in minutes.
    pub fn local_start(&self, offset_min: i32) -> NaiveDateTime {
        self.start().naive_utc() + Duration::minutes(offset_min as i64)
    }
    pub fn local_end(&self, offset_min: i32) -> NaiveDateTime {
        self.end().naive_utc() + Duration::minutes(offset_min as i64)
    }
}

pub fn haversine_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    let r = 6_371_000.0;
    let (la1, la2) = (a.0.to_radians(), b.0.to_radians());
    let dlat = la2 - la1;
    let dlon = (b.1 - a.1).to_radians();
    let h = (dlat / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * h.sqrt().asin()
}

fn valid_fix(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (lat.abs() > 1e-4 || lon.abs() > 1e-4)
        && lat.abs() <= 90.0
        && lon.abs() <= 180.0
}

/// Turn decoded samples into the summary row. Photo and video counts come from
/// state changes in the camera flags, not from the parser's own photo count
/// (it over-counts, see dji-log-parser issue 48).
pub fn summarize(hash: &str, name: &str, meta: &LogMeta, dec: &Decoded) -> Result<LogSummary> {
    let start = meta.start_utc.context("the log records no start time")?;
    let s = &dec.samples;
    let fixes: Vec<(f64, f64)> = s
        .iter()
        .filter(|x| valid_fix(x.lat, x.lon))
        .map(|x| (x.lat, x.lon))
        .collect();

    let mut distance = 0.0;
    for w in fixes.windows(2) {
        let d = haversine_m(w[0], w[1]);
        if d < 100.0 {
            distance += d; // a longer step in 0.1 s is a GPS glitch
        }
    }
    let home = s
        .iter()
        .filter_map(|x| x.home)
        .find(|h| valid_fix(h.0, h.1));
    let max_dist_home = home
        .map(|h| fixes.iter().map(|f| haversine_m(h, *f)).fold(0.0, f64::max))
        .unwrap_or(0.0);

    let rising = |f: fn(&Sample) -> bool| -> u32 {
        let mut prev = false;
        let mut n = 0;
        for x in s {
            let now = f(x);
            if now && !prev {
                n += 1;
            }
            prev = now;
        }
        n
    };

    let max_t = s.iter().map(|x| x.t).fold(0.0f32, f32::max) as f64;
    let duration = if max_t > 0.0 {
        max_t
    } else if meta.total_time_s > 0.0 {
        meta.total_time_s
    } else {
        s.len() as f64 / 10.0
    };
    let pct = |x: &&Sample| x.battery_pct.filter(|p| *p > 0);

    Ok(LogSummary {
        hash: hash.to_string(),
        name: name.to_string(),
        product: meta.product.clone(),
        log_version: meta.log_version,
        start_utc: start.timestamp(),
        end_utc: start.timestamp() + duration.round() as i64,
        duration_s: duration,
        distance_m: distance,
        max_height_m: s.iter().map(|x| x.height_m as f64).fold(0.0, f64::max),
        max_h_speed_ms: s.iter().map(|x| x.h_speed_ms as f64).fold(0.0, f64::max),
        max_dist_home_m: max_dist_home,
        home,
        centre: crate::geo::centre(&fixes),
        battery_start: s.iter().find_map(|x| pct(&x)),
        battery_end: s.iter().rev().find_map(|x| pct(&x)),
        battery_serial: dec
            .battery_serial
            .clone()
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| meta.battery_serial.clone()),
        aircraft_serial: dec
            .aircraft_serial
            .clone()
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| meta.aircraft_serial.clone()),
        app_version: meta.app_version.clone(),
        warnings: rising(|x| x.warn),
        rth_events: rising(|x| x.rth),
        photos: rising(|x| x.is_photo),
        videos: rising(|x| x.is_video),
        samples: s.len() as u32,
    })
}

/// The per-log CSV (no serial numbers in it). `utc` is the sample's UTC unix
/// time (log start + `t_s`), left empty when the log records no start time.
/// The last four columns were added for matching video frames to gimbal
/// angles (`pointing`); older CSVs without them are re-made by
/// `logs decode --force`.
pub fn frames_csv(start_utc: Option<i64>, samples: &[Sample]) -> String {
    let mut out = String::from(
        "t_s,lat,lon,height_m,h_speed_ms,battery_pct,photo,video,warning,rth,utc,gimbal_pitch,gimbal_yaw,heading\n",
    );
    for x in samples {
        let utc = start_utc
            .map(|s| format!("{:.2}", s as f64 + x.t as f64))
            .unwrap_or_default();
        out.push_str(&format!(
            "{:.1},{:.7},{:.7},{:.1},{:.2},{},{},{},{},{},{},{:.1},{:.1},{:.1}\n",
            x.t,
            x.lat,
            x.lon,
            x.height_m,
            x.h_speed_ms,
            x.battery_pct.map(|p| p.to_string()).unwrap_or_default(),
            x.is_photo as u8,
            x.is_video as u8,
            x.warn as u8,
            x.rth as u8,
            utc,
            x.gimbal_pitch,
            x.gimbal_yaw,
            x.heading
        ));
    }
    out
}

/// Where a log's cached keychains live.
pub fn keychain_path(paths: &Paths, hash: &str) -> PathBuf {
    paths.keychains_dir().join(format!("{hash}.json"))
}

fn write_private(path: &Path, text: &str) -> Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension("json.partial");
    fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(tmp, path)?;
    Ok(())
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension("csv.partial");
    fs::write(&tmp, text)?;
    fs::rename(tmp, path)?;
    Ok(())
}

#[derive(Debug, Default)]
pub struct DecodeReport {
    pub decoded: usize,
    /// Keychain requests sent to DJI.
    pub fetched: usize,
    /// (log name, reason). Reasons never contain the API key.
    pub failed: Vec<(String, String)>,
}

fn archive_bytes(paths: &Paths, row: &LogRow) -> Result<Vec<u8>> {
    let p = paths.root.join(&row.archived);
    fs::read(&p).with_context(|| format!("reading {}", p.display()))
}

/// Decode every log that has no summary yet (or all, with `force`).
/// `api_key` is only called when a log needs keychains that are not cached.
pub fn decode_all(
    store: &Store,
    paths: &Paths,
    parser: &dyn LogParser,
    api_key: &dyn Fn() -> Result<String>,
    force: bool,
) -> Result<DecodeReport> {
    let todo = if force {
        store.logs()?
    } else {
        store.undecoded()?
    };
    let mut rep = DecodeReport::default();
    let mut key_error: Option<String> = None;
    for row in todo {
        match decode_one(
            store,
            paths,
            parser,
            api_key,
            &mut key_error,
            &mut rep,
            &row,
        ) {
            Ok(()) => rep.decoded += 1,
            Err(e) => rep.failed.push((row.name.clone(), format!("{e:#}"))),
        }
    }
    Ok(rep)
}

fn decode_one(
    store: &Store,
    paths: &Paths,
    parser: &dyn LogParser,
    api_key: &dyn Fn() -> Result<String>,
    key_error: &mut Option<String>,
    rep: &mut DecodeReport,
    row: &LogRow,
) -> Result<()> {
    let log = parser.open(archive_bytes(paths, row)?)?;
    let meta = log.meta();

    let cache = keychain_path(paths, &row.hash);
    let keychains: Option<String> = if meta.log_version >= 13 {
        if cache.exists() {
            Some(
                fs::read_to_string(&cache)
                    .with_context(|| format!("reading {}", cache.display()))?,
            )
        } else {
            if let Some(e) = key_error {
                bail!("{e}");
            }
            let key = match api_key() {
                Ok(k) => k,
                Err(e) => {
                    let msg = format!("{e:#}");
                    *key_error = Some(msg.clone());
                    bail!("{msg}");
                }
            };
            let json = log
                .fetch_keychains(&key)
                .context("fetching keychains from DJI")?;
            rep.fetched += 1;
            write_private(&cache, &json)?;
            Some(json)
        }
    } else {
        None
    };
    // A copy next to every mirrored archive, so a lost key or an offline day
    // can never strand an old log.
    if let Some(json) = &keychains {
        for m in &paths.mirrors {
            let p = m.join("keychains").join(format!("{}.json", row.hash));
            if !p.exists() {
                let _ = write_private(&p, json);
            }
        }
    }

    let dec = log.decode(keychains.as_deref())?;
    let summary = summarize(&row.hash, &row.name, &meta, &dec)?;
    let start_ts = summary.start_utc;
    let stem = Path::new(&row.archived)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| row.hash.clone());
    write_text(
        &paths.decoded_dir().join(format!("{stem}.csv")),
        &frames_csv(Some(start_ts), &dec.samples),
    )?;
    store.save_summary(&summary)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod fake {
    //! A parser that returns canned data, so decode logic runs without real logs.
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    pub struct FakeParser {
        pub version: u8,
        pub fetches: Rc<Cell<usize>>,
        pub samples: Vec<Sample>,
    }

    struct FakeLog {
        version: u8,
        fetches: Rc<Cell<usize>>,
        samples: Vec<Sample>,
        bytes: Vec<u8>,
    }

    impl LogParser for FakeParser {
        fn open(&self, bytes: Vec<u8>) -> Result<Box<dyn OpenLog>> {
            if bytes.starts_with(b"BAD") {
                bail!("not a flight record");
            }
            Ok(Box::new(FakeLog {
                version: self.version,
                fetches: self.fetches.clone(),
                samples: self.samples.clone(),
                bytes,
            }))
        }
    }

    impl OpenLog for FakeLog {
        fn meta(&self) -> LogMeta {
            // The first bytes of the fake file are the start time (unix seconds).
            let secs: i64 = String::from_utf8_lossy(&self.bytes)
                .lines()
                .next()
                .and_then(|l| l.parse().ok())
                .unwrap_or(1_700_000_000);
            LogMeta {
                log_version: self.version,
                product: "FakeCopter".into(),
                start_utc: DateTime::from_timestamp(secs, 0),
                total_time_s: 0.0,
                aircraft_serial: "FAKE-AIRCRAFT-SERIAL".into(),
                battery_serial: "FAKE-BATTERY-1".into(),
                app_version: "1.2.3".into(),
            }
        }
        fn fetch_keychains(&self, api_key: &str) -> Result<String> {
            assert_eq!(api_key, "test-key");
            self.fetches.set(self.fetches.get() + 1);
            Ok("[[]]".into())
        }
        fn decode(&self, keychains: Option<&str>) -> Result<Decoded> {
            if self.version >= 13 {
                assert_eq!(keychains, Some("[[]]"));
            }
            Ok(Decoded {
                samples: self.samples.clone(),
                ..Default::default()
            })
        }
    }

    /// A short fictional track near 31.91, -110.01: 5 s, one photo, one video, one warning, one RTH.
    pub fn track() -> Vec<Sample> {
        let mut v = Vec::new();
        for i in 0..50 {
            let t = i as f32 / 10.0;
            v.push(Sample {
                t,
                lat: 31.91 + i as f64 * 0.00001,
                lon: -110.01,
                height_m: 10.0 + t,
                h_speed_ms: 2.0 + (i % 5) as f32,
                battery_pct: Some(90 - (i / 10) as u8),
                is_photo: i == 5 || i == 6 || i == 30,
                is_video: (10..20).contains(&i),
                warn: (40..42).contains(&i),
                rth: i >= 45,
                home: Some((31.91, -110.01)),
                gimbal_pitch: -30.0,
                gimbal_yaw: 90.0,
                heading: 90.0,
            });
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use crate::ledger::Ledger;
    use crate::logs::archive;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn summary_numbers() {
        let meta = LogMeta {
            log_version: 14,
            start_utc: DateTime::from_timestamp(1_700_000_000, 0),
            ..Default::default()
        };
        let dec = Decoded {
            samples: track(),
            ..Default::default()
        };
        let s = summarize("h", "n", &meta, &dec).unwrap();
        assert_eq!(s.photos, 2, "bursts of consecutive photo flags count once");
        assert_eq!(s.videos, 1);
        assert_eq!(s.warnings, 1);
        assert_eq!(s.rth_events, 1);
        assert_eq!((s.battery_start, s.battery_end), (Some(90), Some(86)));
        assert!((s.duration_s - 4.9).abs() < 1e-6);
        assert_eq!(s.end_utc - s.start_utc, 5);
        assert!((s.max_height_m - 14.9).abs() < 0.01);
        assert!((s.max_h_speed_ms - 6.0).abs() < 1e-6);
        // 49 steps of 0.00001 deg latitude, about 1.11 m each
        assert!((s.distance_m - 54.5).abs() < 1.0, "{}", s.distance_m);
        assert!((s.max_dist_home_m - 54.5).abs() < 1.0);
        assert_eq!(s.home, Some((31.91, -110.01)));
        assert!(s.centre.is_some());
    }

    #[test]
    fn summary_needs_a_start_time_and_ignores_glitch_jumps() {
        let mut dec = Decoded {
            samples: track(),
            ..Default::default()
        };
        assert!(summarize("h", "n", &LogMeta::default(), &dec).is_err());
        dec.samples[20].lat = 40.0; // one wild fix
        let meta = LogMeta {
            start_utc: DateTime::from_timestamp(1_700_000_000, 0),
            ..Default::default()
        };
        let s = summarize("h", "n", &meta, &dec).unwrap();
        assert!(
            s.distance_m < 100.0,
            "glitch steps are skipped: {}",
            s.distance_m
        );
    }

    #[test]
    fn local_time_uses_the_offset() {
        let meta = LogMeta {
            start_utc: DateTime::from_timestamp(1_700_000_000, 0),
            ..Default::default()
        };
        let s = summarize(
            "h",
            "n",
            &meta,
            &Decoded {
                samples: track(),
                ..Default::default()
            },
        )
        .unwrap();
        // 2023-11-14 22:13:20 UTC
        assert_eq!(s.local_start(-420).to_string(), "2023-11-14 15:13:20");
        assert_eq!(s.local_end(0).to_string(), "2023-11-14 22:13:25");
    }

    #[test]
    fn csv_has_no_serials_and_one_row_per_sample() {
        let csv = frames_csv(Some(1_700_000_000), &track());
        assert_eq!(csv.lines().count(), 51);
        assert!(csv.starts_with("t_s,lat,lon,"));
        assert!(
            csv.lines()
                .next()
                .unwrap()
                .ends_with(",utc,gimbal_pitch,gimbal_yaw,heading")
        );
        let row: Vec<&str> = csv.lines().nth(11).unwrap().split(',').collect();
        assert_eq!(&row[10..], ["1700000001.00", "-30.0", "90.0", "90.0"]);
        assert!(!csv.contains("FAKE"));
    }

    fn rig() -> (tempfile::TempDir, Ledger, Paths) {
        let d = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(&d.path().join("ledger.db")).unwrap();
        let paths = Paths {
            root: d.path().join("Drone/flight-logs"),
            mirrors: vec![d.path().join("T7/Drone/flight-logs")],
        };
        let src = d.path().join("incoming");
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("FlightRecord_2023-11-14_[15-13-20].txt"),
            "1700000000\nlog one",
        )
        .unwrap();
        fs::write(
            src.join("FlightRecord_2023-11-14_[16-00-00].txt"),
            "1700003600\nlog two",
        )
        .unwrap();
        fs::write(src.join("FlightRecord_2023-11-14_[17-00-00].txt"), "BAD").unwrap();
        archive::import(&Store::new(&ledger).unwrap(), &paths, &src).unwrap();
        (d, ledger, paths)
    }

    #[test]
    fn keychains_are_fetched_once_and_cached_for_offline_decodes() {
        let (_d, ledger, paths) = rig();
        let store = Store::new(&ledger).unwrap();
        let fetches = Rc::new(Cell::new(0));
        let parser = FakeParser {
            version: 14,
            fetches: fetches.clone(),
            samples: track(),
        };
        let key = || -> Result<String> { Ok("test-key".into()) };
        let rep = decode_all(&store, &paths, &parser, &key, false).unwrap();
        assert_eq!((rep.decoded, rep.fetched, rep.failed.len()), (2, 2, 1));
        assert_eq!(rep.failed[0].0, "FlightRecord_2023-11-14_[17-00-00].txt");
        assert_eq!(fetches.get(), 2);
        let logs = store.logs().unwrap();
        for l in &logs {
            assert!(keychain_path(&paths, &l.hash).exists() || l.name.contains("17-00-00"));
        }
        // mirrored next to the fake mark-drive archive
        let h = &store.summaries().unwrap()[0].hash;
        assert!(
            paths.mirrors[0]
                .join("keychains")
                .join(format!("{h}.json"))
                .exists()
        );
        assert!(
            paths
                .decoded_dir()
                .join("FlightRecord_2023-11-14_[15-13-20].csv")
                .exists()
        );

        // forced re-decode with no key at all works from the cache
        let no_key = || -> Result<String> { bail!("no key configured") };
        let rep = decode_all(&store, &paths, &parser, &no_key, true).unwrap();
        assert_eq!((rep.decoded, rep.fetched), (2, 0));
        assert_eq!(fetches.get(), 2);
    }

    #[test]
    fn a_missing_key_fails_politely_and_asks_once() {
        let (_d, ledger, paths) = rig();
        let store = Store::new(&ledger).unwrap();
        let parser = FakeParser {
            version: 14,
            fetches: Rc::new(Cell::new(0)),
            samples: track(),
        };
        let asked = Cell::new(0);
        let no_key = || -> Result<String> {
            asked.set(asked.get() + 1);
            bail!("no DJI API key")
        };
        let rep = decode_all(&store, &paths, &parser, &no_key, false).unwrap();
        assert_eq!(rep.decoded, 0);
        assert_eq!(asked.get(), 1);
        assert!(
            rep.failed
                .iter()
                .any(|(_, why)| why.contains("no DJI API key"))
        );
        assert!(store.summaries().unwrap().is_empty());
    }

    #[test]
    fn old_logs_need_no_key() {
        let (_d, ledger, paths) = rig();
        let store = Store::new(&ledger).unwrap();
        let parser = FakeParser {
            version: 12,
            fetches: Rc::new(Cell::new(0)),
            samples: track(),
        };
        let no_key = || -> Result<String> { bail!("must not be asked") };
        let rep = decode_all(&store, &paths, &parser, &no_key, false).unwrap();
        assert_eq!(rep.decoded, 2);
        assert!(!paths.keychains_dir().exists());
    }
}
