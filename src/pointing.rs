//! Where the camera was pointing at a given instant, from the controller's
//! decoded flight logs.
//!
//! Mavic 4 Pro `.SRT` sidecars carry position, height and camera settings but
//! no gimbal pitch or heading. The decoded flight log has both at about 10 Hz
//! with UTC time, so a video frame (local camera time, converted with the
//! `log-utc-offset` setting) can be joined to the log by time.

use std::cell::OnceCell;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{Duration, NaiveDateTime};

/// A sample further than this from the requested instant is not used.
pub const MAX_GAP_S: f64 = 0.5;
/// Two samples further apart than this are not interpolated between.
const MAX_BRACKET_S: f64 = 1.0;

/// Camera pointing at one instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pointing {
    /// Degrees; -90 is straight down.
    pub gimbal_pitch: f64,
    /// Gimbal yaw, degrees 0..360.
    pub gimbal_yaw: f64,
    /// Aircraft heading, degrees 0..360.
    pub heading: f64,
}

impl Pointing {
    /// Degrees clockwise from north the camera faces. The gimbal yaw is taken
    /// as absolute (it matches the aircraft heading while the gimbal follows
    /// the aircraft).
    pub fn camera_heading(&self) -> f64 {
        self.gimbal_yaw
    }
}

#[derive(Debug, Clone, Copy)]
struct LogSample {
    utc: f64,
    pitch: f64,
    gyaw: f64,
    heading: f64,
}

/// One decoded log's samples, in time order.
#[derive(Debug, Clone, Default)]
pub struct LogTrack {
    samples: Vec<LogSample>,
}

struct Cols {
    utc: usize,
    pitch: usize,
    gyaw: usize,
    heading: usize,
}

fn columns(header: &str) -> Option<Cols> {
    let names: Vec<&str> = header.trim().split(',').collect();
    let at = |n: &str| names.iter().position(|c| *c == n);
    Some(Cols { utc: at("utc")?, pitch: at("gimbal_pitch")?, gyaw: at("gimbal_yaw")?, heading: at("heading")? })
}

fn norm360(a: f64) -> f64 {
    a.rem_euclid(360.0)
}

/// Linear interpolation of an angle along the shortest arc.
fn lerp_angle(a: f64, b: f64, w: f64) -> f64 {
    let d = (b - a + 540.0).rem_euclid(360.0) - 180.0;
    norm360(a + d * w)
}

fn row(line: &str, c: &Cols) -> Option<LogSample> {
    let f: Vec<&str> = line.split(',').collect();
    let num = |i: usize| f.get(i)?.trim().parse::<f64>().ok().filter(|v| v.is_finite());
    Some(LogSample { utc: num(c.utc)?, pitch: num(c.pitch)?, gyaw: norm360(num(c.gyaw)?), heading: norm360(num(c.heading)?) })
}

impl LogTrack {
    /// Parse a decoded-log CSV. `None` when it lacks the `utc` and gimbal
    /// columns (a CSV made before they existed) or has no usable rows.
    pub fn from_csv(text: &str) -> Option<LogTrack> {
        let mut lines = text.lines();
        let cols = columns(lines.next()?)?;
        let mut samples: Vec<LogSample> = lines.filter_map(|l| row(l, &cols)).collect();
        if samples.is_empty() {
            return None;
        }
        samples.sort_by(|a, b| a.utc.total_cmp(&b.utc));
        Some(LogTrack { samples })
    }

    /// First and last sample time (UTC unix seconds).
    #[cfg(test)]
    fn span(&self) -> (f64, f64) {
        (self.samples[0].utc, self.samples[self.samples.len() - 1].utc)
    }

    /// Pointing at `utc` (unix seconds): interpolated between the two samples
    /// around it, or the nearest sample, and only when one is within 0.5 s.
    pub fn at(&self, utc: f64) -> Option<Pointing> {
        let s = &self.samples;
        let hi = s.partition_point(|x| x.utc <= utc);
        let prev = hi.checked_sub(1).map(|i| s[i]);
        let next = s.get(hi).copied();
        let near = |x: &LogSample| (x.utc - utc).abs() <= MAX_GAP_S;
        let p = |x: &LogSample| Pointing { gimbal_pitch: x.pitch, gimbal_yaw: x.gyaw, heading: x.heading };
        match (prev, next) {
            (Some(a), Some(b)) if near(&a) && near(&b) && b.utc - a.utc <= MAX_BRACKET_S && b.utc > a.utc => {
                let w = (utc - a.utc) / (b.utc - a.utc);
                Some(Pointing {
                    gimbal_pitch: a.pitch + (b.pitch - a.pitch) * w,
                    gimbal_yaw: lerp_angle(a.gyaw, b.gyaw, w),
                    heading: lerp_angle(a.heading, b.heading, w),
                })
            }
            (a, b) => {
                let best = [a, b]
                    .into_iter()
                    .flatten()
                    .filter(near)
                    .min_by(|x, y| (x.utc - utc).abs().total_cmp(&(y.utc - utc).abs()))?;
                Some(p(&best))
            }
        }
    }
}

/// First and last `utc` of a decoded CSV without reading all of it.
fn csv_span(path: &Path) -> Option<(f64, f64)> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = vec![0u8; len.min(4096) as usize];
    f.read_exact(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head);
    let mut lines = head.lines();
    let cols = columns(lines.next()?)?;
    let first = lines.next().and_then(|l| row(l, &cols))?;
    let tail_len = len.min(4096);
    f.seek(SeekFrom::Start(len - tail_len)).ok()?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);
    let last = tail.lines().rev().find_map(|l| row(l, &cols))?;
    Some((first.utc.min(last.utc), first.utc.max(last.utc)))
}

struct Entry {
    path: PathBuf,
    span: (f64, f64),
    track: OnceCell<Option<LogTrack>>,
}

/// All decoded logs in a folder, indexed by time span; a log is read in full
/// only when an instant falls inside its span.
pub struct LogLookup {
    entries: Vec<Entry>,
    offset_min: i32,
}

impl LogLookup {
    /// Index the `*.csv` files in `decoded_dir` (the `logs decode` output).
    /// `offset_min` is the `log-utc-offset` setting: minutes east of UTC that
    /// the camera's local clock is ahead by.
    pub fn open(decoded_dir: &Path, offset_min: i32) -> LogLookup {
        let mut entries: Vec<Entry> = fs::read_dir(decoded_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "csv"))
            .filter_map(|path| Some(Entry { span: csv_span(&path)?, path, track: OnceCell::new() }))
            .collect();
        entries.sort_by(|a, b| a.span.0.total_cmp(&b.span.0));
        LogLookup { entries, offset_min }
    }

    /// A lookup over logs already in memory.
    #[cfg(test)]
    pub fn from_tracks(tracks: Vec<LogTrack>, offset_min: i32) -> LogLookup {
        let entries = tracks
            .into_iter()
            .map(|t| {
                let cell = OnceCell::new();
                let span = t.span();
                let _ = cell.set(Some(t));
                Entry { path: PathBuf::new(), span, track: cell }
            })
            .collect();
        LogLookup { entries, offset_min }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Camera local clock time -> UTC unix seconds.
    pub fn local_to_utc(&self, local: NaiveDateTime) -> f64 {
        let utc = local - Duration::minutes(self.offset_min as i64);
        utc.and_utc().timestamp() as f64 + utc.and_utc().timestamp_subsec_millis() as f64 / 1000.0
    }

    /// Pointing at a UTC instant (unix seconds).
    pub fn at_utc(&self, utc: f64) -> Option<Pointing> {
        self.entries
            .iter()
            .filter(|e| e.span.0 - MAX_GAP_S <= utc && utc <= e.span.1 + MAX_GAP_S)
            .find_map(|e| {
                let track = e.track.get_or_init(|| fs::read_to_string(&e.path).ok().and_then(|t| LogTrack::from_csv(&t)));
                track.as_ref()?.at(utc)
            })
    }

    /// Pointing at a camera local clock time (what the `.SRT` timestamps are).
    pub fn at_local(&self, local: NaiveDateTime) -> Option<Pointing> {
        self.at_utc(self.local_to_utc(local))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2023-11-14 22:13:20 UTC, ten samples a second.
    const T0: i64 = 1_700_000_000;

    fn csv(rows: &[(f64, f64, f64, f64)]) -> String {
        let mut s = String::from("t_s,lat,lon,height_m,h_speed_ms,battery_pct,photo,video,warning,rth,utc,gimbal_pitch,gimbal_yaw,heading\n");
        for (i, (utc, p, gy, h)) in rows.iter().enumerate() {
            s += &format!("{:.1},31.91,-110.01,10.0,1.00,90,0,0,0,0,{utc:.2},{p:.1},{gy:.1},{h:.1}\n", i as f64 / 10.0);
        }
        s
    }

    fn ramp() -> Vec<(f64, f64, f64, f64)> {
        // pitch -10 -> -20 over a second, gimbal yaw 350 -> 10 (through north)
        (0..=10).map(|i| (T0 as f64 + i as f64 / 10.0, -10.0 - i as f64, 350.0 + 2.0 * i as f64, 20.0)).collect()
    }

    #[test]
    fn old_csv_without_columns_gives_nothing() {
        assert!(LogTrack::from_csv("t_s,lat,lon\n0.0,31.91,-110.01\n").is_none());
        assert!(LogTrack::from_csv("").is_none());
    }

    #[test]
    fn interpolates_between_samples_and_across_north() {
        let t = LogTrack::from_csv(&csv(&ramp())).unwrap();
        assert_eq!(t.samples.len(), 11);
        let p = t.at(T0 as f64 + 0.55).unwrap();
        assert!((p.gimbal_pitch - -15.5).abs() < 1e-6, "{p:?}");
        // halfway between 350 + 10 = 360 and 350 + 12 = 2: 1 degree
        assert!((p.gimbal_yaw - 1.0).abs() < 1e-6, "{p:?}");
        assert!((p.heading - 20.0).abs() < 1e-6);
        assert!((p.camera_heading() - 1.0).abs() < 1e-6);
        // exactly on a sample
        let p = t.at(T0 as f64 + 0.3).unwrap();
        assert!((p.gimbal_pitch - -13.0).abs() < 1e-6, "{p:?}");
    }

    #[test]
    fn nearest_within_half_a_second_only() {
        let t = LogTrack::from_csv(&csv(&ramp())).unwrap();
        // 0.3 s past the last sample: nearest sample
        let p = t.at(T0 as f64 + 1.3).unwrap();
        assert_eq!(p.gimbal_pitch, -20.0);
        // 0.2 s before the first
        assert_eq!(t.at(T0 as f64 - 0.2).unwrap().gimbal_pitch, -10.0);
        // too far either side
        assert!(t.at(T0 as f64 + 1.6).is_none());
        assert!(t.at(T0 as f64 - 0.6).is_none());
    }

    #[test]
    fn a_gap_in_the_log_is_not_bridged() {
        let rows = vec![(T0 as f64, -10.0, 0.0, 0.0), (T0 as f64 + 3.0, -20.0, 0.0, 0.0)];
        let t = LogTrack::from_csv(&csv(&rows)).unwrap();
        assert_eq!(t.at(T0 as f64 + 0.4).unwrap().gimbal_pitch, -10.0);
        assert!(t.at(T0 as f64 + 1.5).is_none());
        assert_eq!(t.at(T0 as f64 + 2.7).unwrap().gimbal_pitch, -20.0);
    }

    #[test]
    fn repeated_timestamps_do_not_divide_by_zero() {
        let rows = vec![(T0 as f64, -10.0, 5.0, 5.0), (T0 as f64, -12.0, 5.0, 5.0), (T0 as f64 + 0.1, -14.0, 5.0, 5.0)];
        let t = LogTrack::from_csv(&csv(&rows)).unwrap();
        let p = t.at(T0 as f64).unwrap();
        assert!(p.gimbal_pitch.is_finite());
    }

    #[test]
    fn local_camera_time_maps_through_the_offset() {
        let l = LogLookup::from_tracks(vec![LogTrack::from_csv(&csv(&ramp())).unwrap()], -420);
        // T0 is 22:13:20 UTC = 15:13:20 local at UTC-7
        let local = NaiveDateTime::parse_from_str("2023-11-14 15:13:20.550", "%Y-%m-%d %H:%M:%S%.f").unwrap();
        assert!((l.local_to_utc(local) - (T0 as f64 + 0.55)).abs() < 1e-6);
        let p = l.at_local(local).unwrap();
        assert!((p.gimbal_pitch - -15.5).abs() < 1e-6);
        // a wrong offset misses the log
        let l = LogLookup::from_tracks(vec![LogTrack::from_csv(&csv(&ramp())).unwrap()], 0);
        assert!(l.at_local(local).is_none());
    }

    #[test]
    fn opens_a_decoded_folder_and_picks_the_log_by_time() {
        let d = tempfile::tempdir().unwrap();
        let a = csv(&ramp());
        let later: Vec<_> = ramp().into_iter().map(|(u, p, g, h)| (u + 3600.0, p - 50.0, g, h)).collect();
        fs::write(d.path().join("FlightRecord_a.csv"), a).unwrap();
        fs::write(d.path().join("FlightRecord_b.csv"), csv(&later)).unwrap();
        fs::write(d.path().join("old.csv"), "t_s,lat,lon\n0.0,1,2\n").unwrap();
        fs::write(d.path().join("notes.txt"), "x").unwrap();
        let l = LogLookup::open(d.path(), -420);
        assert!(!l.is_empty());
        assert_eq!(l.entries.len(), 2);
        assert_eq!(l.at_utc(T0 as f64 + 0.5).unwrap().gimbal_pitch, -15.0);
        assert_eq!(l.at_utc(T0 as f64 + 3600.5).unwrap().gimbal_pitch, -65.0);
        assert!(l.at_utc(T0 as f64 + 1800.0).is_none());
        assert!(LogLookup::open(&d.path().join("missing"), 0).is_empty());
    }
}
