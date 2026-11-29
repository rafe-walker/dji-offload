//! One clip's telemetry as an even 10 Hz series: position and height from
//! the `.SRT`, camera pitch/heading and aircraft speed/heading from the
//! decoded flight log (joined by time), then velocities, turn rates and
//! jitter worked out from those.

use chrono::{Duration, NaiveDateTime};

use crate::naming::Proj;
use crate::pointing::LogLookup;
use crate::stills::frame_at;
use crate::video::SrtFrame;

/// Samples per second.
pub const HZ: f64 = 10.0;
/// Longest clip a series is built for (4 hours; a battery lasts well under one).
pub const MAX_CLIP_SECS: f64 = 4.0 * 3600.0;
/// Half-window (samples) for velocities and smoothed rates: ±0.5 s.
const HALF: usize = 5;
/// Half-window (samples) of the trend that jitter is measured against: ±1 s.
const TREND: usize = 10;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sample {
    /// Seconds into the clip.
    pub t: f64,
    /// Camera local clock time.
    pub local: Option<NaiveDateTime>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// Height above take-off, metres.
    pub alt: Option<f64>,
    /// Gimbal pitch, degrees (-90 straight down).
    pub pitch: Option<f64>,
    /// Degrees clockwise from north the camera faces.
    pub cam_yaw: Option<f64>,
    /// Aircraft heading.
    pub heading: Option<f64>,
    /// East/north metres from the clip's first fix.
    pub x: Option<f64>,
    pub y: Option<f64>,
    /// Horizontal velocity, m/s east and north.
    pub ve: f64,
    pub vn: f64,
    /// Horizontal speed, m/s (the log's when it has one).
    pub speed: f64,
    /// Climb rate, m/s.
    pub vspeed: f64,
    /// Camera turn rate, degrees/s (smoothed over a second).
    pub yaw_rate: Option<f64>,
    /// Gimbal tilt rate, degrees/s, positive tilting up.
    pub pitch_rate: Option<f64>,
    /// Rate of change of the direction of travel, degrees/s.
    pub course_rate: Option<f64>,
    /// Short-term wobble of camera turn and tilt rates against their 2 s
    /// median, degrees/s.
    pub jitter: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct Series {
    pub samples: Vec<Sample>,
    /// Clip length, seconds.
    pub secs: f64,
    /// Gimbal/heading came from the flight log for at least some samples.
    pub from_log: bool,
    pub has_gps: bool,
    /// The origin of `x`/`y`, (lat, lon).
    pub origin: Option<(f64, f64)>,
    pub focal_35mm: Option<f64>,
    pub color_md: Option<String>,
}

fn unwrap_angles(v: &[Option<f64>]) -> Vec<Option<f64>> {
    let mut out = Vec::with_capacity(v.len());
    let mut prev: Option<(f64, f64)> = None; // (raw, unwrapped)
    for a in v {
        match a {
            Some(a) => {
                let u = match prev {
                    Some((raw, un)) => un + ((a - raw + 540.0).rem_euclid(360.0) - 180.0),
                    None => *a,
                };
                prev = Some((*a, u));
                out.push(Some(u));
            }
            None => out.push(None),
        }
    }
    out
}

/// Central difference over ±`half` samples (per second), where both ends exist.
fn rate(v: &[Option<f64>], half: usize) -> Vec<Option<f64>> {
    let n = v.len();
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half).min(n.saturating_sub(1)));
            if b <= a {
                return None;
            }
            Some((v[b]? - v[a]?) / ((b - a) as f64 / HZ))
        })
        .collect()
}

/// Median over ±`half` samples of the values present: a trend that a
/// single snap does not drag along.
fn median_filter(v: &[Option<f64>], half: usize) -> Vec<Option<f64>> {
    let n = v.len();
    (0..n)
        .map(|i| {
            let mut w: Vec<f64> = v[i.saturating_sub(half)..(i + half + 1).min(n)]
                .iter()
                .flatten()
                .copied()
                .collect();
            if w.is_empty() {
                return None;
            }
            w.sort_by(f64::total_cmp);
            Some(w[w.len() / 2])
        })
        .collect()
}

/// Build the series of a clip. `frames` in time order; `secs` the clip
/// length when known (else the SRT's end).
pub fn build(frames: &[SrtFrame], secs: Option<f64>, logs: Option<&LogLookup>) -> Series {
    // A corrupt header or SRT must not ask for an hours-long series.
    let secs = secs
        .filter(|s| s.is_finite() && *s > 0.0)
        .or_else(|| frames.last().map(|f| f.end_ms as f64 / 1000.0))
        .unwrap_or(0.0)
        .min(MAX_CLIP_SECS);
    let n = (secs * HZ).floor() as usize + 1;
    let mut s = Series {
        secs,
        focal_35mm: frames.iter().find_map(|f| f.focal_len),
        color_md: frames.iter().find_map(|f| f.color_md.clone()),
        ..Default::default()
    };
    if secs <= 0.0 {
        return s;
    }
    let mut log_speed: Vec<Option<f64>> = Vec::with_capacity(n);
    // The local clock runs with the clip: a frame's time plus the offset into it.
    let first_clock = frames.iter().find_map(|f| f.time.map(|t| (t, f.start_ms)));
    for k in 0..n {
        let t = k as f64 / HZ;
        let f = frame_at(frames, t);
        let local = f
            .and_then(|f| {
                f.time.map(|c| {
                    c + Duration::milliseconds((t * 1000.0).round() as i64 - f.start_ms as i64)
                })
            })
            .or_else(|| {
                first_clock.map(|(c, ms)| {
                    c + Duration::milliseconds((t * 1000.0).round() as i64 - ms as i64)
                })
            });
        let row = local.and_then(|l| logs?.row_local(l));
        let mut smp = Sample {
            t,
            local,
            lat: f.and_then(|f| f.lat).or(row.and_then(|r| r.lat)),
            lon: f.and_then(|f| f.lon).or(row.and_then(|r| r.lon)),
            alt: f.and_then(|f| f.rel_alt_m).or(row.and_then(|r| r.height_m)),
            pitch: f.and_then(|f| f.gimbal_pitch),
            cam_yaw: f.and_then(|f| f.gimbal_yaw),
            heading: row.map(|r| r.pointing.heading),
            ..Default::default()
        };
        if let Some(r) = row {
            if smp.pitch.is_none() || smp.cam_yaw.is_none() {
                s.from_log = true;
            }
            smp.pitch = smp.pitch.or(Some(r.pointing.gimbal_pitch));
            smp.cam_yaw = smp.cam_yaw.or(Some(r.pointing.camera_heading()));
        }
        if smp.lat.is_none() || smp.lon.is_none() {
            smp.lat = None;
            smp.lon = None;
        }
        log_speed.push(row.and_then(|r| r.speed_ms));
        s.samples.push(smp);
    }
    s.origin = s.samples.iter().find_map(|p| Some((p.lat?, p.lon?)));
    s.has_gps = s.origin.is_some();
    if let Some((la, lo)) = s.origin {
        let proj = Proj::new(la, lo);
        for p in &mut s.samples {
            if let (Some(lat), Some(lon)) = (p.lat, p.lon) {
                let (x, y) = proj.xy(lon, lat);
                p.x = Some(x);
                p.y = Some(y);
            }
        }
    }
    derive(&mut s.samples, &log_speed);
    s
}

/// Velocities, rates and jitter from the raw columns.
fn derive(v: &mut [Sample], log_speed: &[Option<f64>]) {
    let xs: Vec<Option<f64>> = v.iter().map(|p| p.x).collect();
    let ys: Vec<Option<f64>> = v.iter().map(|p| p.y).collect();
    let alts: Vec<Option<f64>> = v.iter().map(|p| p.alt).collect();
    let (ve, vn, vu) = (rate(&xs, HALF), rate(&ys, HALF), rate(&alts, HALF));
    let yaw = unwrap_angles(&v.iter().map(|p| p.cam_yaw).collect::<Vec<_>>());
    let pitch: Vec<Option<f64>> = v.iter().map(|p| p.pitch).collect();
    let yaw_rate = rate(&yaw, HALF);
    let pitch_rate = rate(&pitch, HALF);
    // Jitter: the 0.2 s rate against its 2 s trend.
    let (yaw_fast, pitch_fast) = (rate(&yaw, 1), rate(&pitch, 1));
    let (yaw_trend, pitch_trend) = (
        median_filter(&yaw_fast, TREND),
        median_filter(&pitch_fast, TREND),
    );
    for (i, p) in v.iter_mut().enumerate() {
        p.ve = ve[i].unwrap_or(0.0);
        p.vn = vn[i].unwrap_or(0.0);
        p.vspeed = vu[i].unwrap_or(0.0);
        p.speed = log_speed
            .get(i)
            .copied()
            .flatten()
            .unwrap_or_else(|| p.ve.hypot(p.vn));
        p.yaw_rate = yaw_rate[i];
        p.pitch_rate = pitch_rate[i];
        let jy = yaw_fast[i].zip(yaw_trend[i]).map(|(a, b)| (a - b).abs());
        let jp = pitch_fast[i]
            .zip(pitch_trend[i])
            .map(|(a, b)| (a - b).abs());
        p.jitter = match (jy, jp) {
            (Some(a), Some(b)) => Some(a.hypot(b)),
            (a, b) => a.or(b),
        };
    }
    // Course (direction of travel), only while really moving.
    let course: Vec<Option<f64>> = v
        .iter()
        .map(|p| (p.ve.hypot(p.vn) >= 0.7).then(|| p.ve.atan2(p.vn).to_degrees().rem_euclid(360.0)))
        .collect();
    let course_rate = rate(&unwrap_angles_gapped(&course), HALF);
    for (p, c) in v.iter_mut().zip(course_rate) {
        p.course_rate = c;
    }
}

/// As [`unwrap_angles`], restarting after a gap so a stop does not link
/// unrelated headings.
fn unwrap_angles_gapped(v: &[Option<f64>]) -> Vec<Option<f64>> {
    let mut out = vec![None; v.len()];
    let mut i = 0;
    while i < v.len() {
        if v[i].is_none() {
            i += 1;
            continue;
        }
        let j = (i..v.len()).find(|&k| v[k].is_none()).unwrap_or(v.len());
        out[i..j].copy_from_slice(&unwrap_angles(&v[i..j]));
        i = j;
    }
    out
}

impl Series {
    /// The sample nearest `t` seconds into the clip.
    pub fn at(&self, t: f64) -> Option<&Sample> {
        if self.samples.is_empty() || !t.is_finite() {
            return None;
        }
        let i = ((t * HZ).round().max(0.0) as usize).min(self.samples.len() - 1);
        self.samples.get(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angles_unwrap_across_north_and_rates_follow() {
        let v = vec![
            Some(350.0),
            Some(355.0),
            Some(0.0),
            Some(5.0),
            None,
            Some(15.0),
        ];
        let u = unwrap_angles(&v);
        assert_eq!(
            u,
            vec![
                Some(350.0),
                Some(355.0),
                Some(360.0),
                Some(365.0),
                None,
                Some(375.0)
            ]
        );
        let r = rate(&u, 1);
        assert!((r[1].unwrap() - 50.0).abs() < 1e-9, "{r:?}"); // 10° in 0.2 s
        assert_eq!(r[3], None);
        let s = median_filter(&[Some(1.0), None, Some(3.0), Some(100.0), Some(4.0)], 1);
        assert_eq!(
            s,
            vec![Some(1.0), Some(3.0), Some(100.0), Some(4.0), Some(100.0)]
        );
    }
}
