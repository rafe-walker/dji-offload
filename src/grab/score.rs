//! Which frames are worth grabbing: frame/time math, the flight path from
//! the `.SRT`, steadiness, sharpness scores, suggested moments and the
//! "snap to sharpest" rule. No I/O here.

use serde::Serialize;

use crate::flights::distance_m;
use crate::geo::{self, Ring};
use crate::pointing::LogLookup;
use crate::video::SrtFrame;

/// Snap looks this far either side of the pressed frame.
pub const SNAP_SECS: f64 = 0.25;
/// The snapped frame must beat the pressed one by this factor.
pub const SNAP_MARGIN: f64 = 1.12;
/// Suggested moments per clip.
pub const BEST_COUNT: usize = 5;
/// Bins in the sharp/steady strip under the filmstrip.
pub const BINS: usize = 140;

// ---------- frames and time ----------

/// The frame on screen, from `requestVideoFrameCallback`'s `mediaTime`
/// (the frame's presentation time).
#[cfg_attr(not(test), allow(dead_code))] // the page does the same in JS; this is the tested reference
pub fn frame_of(media_time: f64, fps: f64) -> u64 {
    if !media_time.is_finite() || media_time <= 0.0 || fps <= 0.0 {
        return 0;
    }
    (media_time * fps + 1e-6).round() as u64
}

/// Presentation time of frame `n`.
pub fn frame_secs(n: u64, fps: f64) -> f64 {
    if fps > 0.0 { n as f64 / fps } else { 0.0 }
}

/// The `-ss` that makes ffmpeg return exactly frame `n`. ffmpeg keeps the
/// first frame whose timestamp is at or after `-ss`, so aim a quarter frame
/// early: rounding can then never skip to the next frame.
pub fn seek_secs(n: u64, fps: f64) -> f64 {
    if n == 0 || fps <= 0.0 {
        0.0
    } else {
        (n as f64 - 0.25) / fps
    }
}

/// Frames in a clip of `secs` at `fps`.
pub fn frame_count(secs: f64, fps: f64) -> u64 {
    if secs.is_finite() && secs > 0.0 && fps > 0.0 {
        ((secs * fps).round() as u64).max(1)
    } else {
        1
    }
}

/// `01:12.43`.
pub fn clock(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    format!("{:02}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

/// `60p`, `59.94p`, `29.97p`.
#[cfg_attr(not(test), allow(dead_code))] // the page does the same in JS; this is the tested reference
pub fn fps_label(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.005 {
        format!("{}p", fps.round() as u64)
    } else {
        format!("{:.2}p", fps)
    }
}

// ---------- the flight path ----------

/// One sample of where the drone was, about ten a second.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PathPt {
    /// Seconds into the clip.
    pub t: f64,
    pub lat: f64,
    pub lon: f64,
    /// Height above take-off, feet.
    pub ft: Option<f64>,
    /// Degrees the camera faces.
    pub head: Option<f64>,
    /// Horizontal speed, m/s.
    pub speed: f64,
    /// Climb rate, m/s (either way).
    pub climb: f64,
    /// Camera heading change, degrees a second.
    pub turn: f64,
}

fn turn_deg(a: f64, b: f64) -> f64 {
    ((b - a + 540.0).rem_euclid(360.0) - 180.0).abs()
}

/// The path from the SRT blocks (time order), thinned to one sample per
/// `step` seconds. Heading comes from the SRT gimbal yaw, else the flight
/// log. Speeds are measured across about a second.
pub fn path(frames: &[SrtFrame], logs: Option<&LogLookup>, step: f64) -> Vec<PathPt> {
    let step_ms = (step * 1000.0).max(1.0) as u64;
    // (t, lat, lon, height m, heading)
    type Raw = (f64, f64, f64, Option<f64>, Option<f64>);
    let mut raw: Vec<Raw> = Vec::new();
    let mut last: Option<u64> = None;
    for f in frames {
        let (Some(lat), Some(lon)) = (f.lat, f.lon) else {
            continue;
        };
        if last.is_some_and(|l| f.start_ms < l + step_ms) {
            continue;
        }
        last = Some(f.start_ms);
        let head = f.gimbal_yaw.or_else(|| {
            f.time
                .and_then(|t| logs?.at_local(t))
                .map(|p| p.camera_heading())
        });
        raw.push((
            f.start_ms as f64 / 1000.0,
            lat,
            lon,
            f.rel_alt_m,
            head.map(|h| h.rem_euclid(360.0)),
        ));
    }
    let span = ((1.0 / step).round() as usize / 2).max(1);
    (0..raw.len())
        .map(|i| {
            let (t, lat, lon, alt, head) = raw[i];
            let (a, b) = (i.saturating_sub(span), (i + span).min(raw.len() - 1));
            let dt = raw[b].0 - raw[a].0;
            let (speed, climb, turn) = if dt > 0.0 {
                let d = distance_m((raw[a].1, raw[a].2), (raw[b].1, raw[b].2));
                let c = match (raw[a].3, raw[b].3) {
                    (Some(x), Some(y)) => (y - x).abs() / dt,
                    _ => 0.0,
                };
                let tr = match (raw[a].4, raw[b].4) {
                    (Some(x), Some(y)) => turn_deg(x, y) / dt,
                    _ => 0.0,
                };
                (d / dt, c, tr)
            } else {
                (0.0, 0.0, 0.0)
            };
            PathPt {
                t,
                lat,
                lon,
                ft: alt.map(|m| m * 3.28084),
                head,
                speed,
                climb,
                turn,
            }
        })
        .collect()
}

/// The sample nearest `t`.
pub fn at(path: &[PathPt], t: f64) -> Option<&PathPt> {
    if path.is_empty() {
        return None;
    }
    let i = path.partition_point(|p| p.t <= t);
    let cand = [i.checked_sub(1), (i < path.len()).then_some(i)];
    cand.into_iter()
        .flatten()
        .map(|i| &path[i])
        .min_by(|a, b| (a.t - t).abs().total_cmp(&(b.t - t).abs()))
}

/// 1 when hovering still, towards 0 when flying fast, climbing or turning.
pub fn steadiness(p: &PathPt) -> f64 {
    1.0 / (1.0 + p.speed / 4.0 + p.climb / 1.5 + p.turn / 25.0)
}

/// A word for the chip: "hovering", "drifting", "moving".
#[cfg_attr(not(test), allow(dead_code))] // the page does the same in JS; this is the tested reference
pub fn motion_word(p: &PathPt) -> &'static str {
    match steadiness(p) {
        s if s > 0.8 => "hovering",
        s if s > 0.5 => "drifting",
        _ => "moving",
    }
}

/// Spans of the clip (seconds) with the drone over the parcel.
pub fn over_spans(path: &[PathPt], rings: &[Ring]) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::new();
    if rings.is_empty() {
        return out;
    }
    let mut open: Option<f64> = None;
    let mut prev_t = 0.0;
    for p in path {
        let inside = geo::contains(rings, p.lon, p.lat);
        match (inside, open) {
            (true, None) => open = Some(p.t),
            (false, Some(a)) => {
                out.push((a, p.t));
                open = None;
            }
            _ => {}
        }
        prev_t = p.t;
    }
    if let Some(a) = open {
        out.push((a, prev_t));
    }
    out
}

fn over(spans: &[(f64, f64)], t: f64) -> bool {
    spans.iter().any(|&(a, b)| t >= a && t <= b)
}

// ---------- scores ----------

/// Raw sharpness (Laplacian variance) scaled so the clip's 90th percentile
/// is 1. Sharpness depends on the scene, so only the clip's own frames are a
/// fair yardstick.
pub fn normalize(raw: &[f64]) -> Vec<f64> {
    let mut v: Vec<f64> = raw.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return vec![0.0; raw.len()];
    }
    v.sort_by(f64::total_cmp);
    let p90 = v[((v.len() - 1) as f64 * 0.9).round() as usize].max(1e-9);
    raw.iter()
        .map(|x| {
            if x.is_finite() {
                (x / p90).min(1.25)
            } else {
                0.0
            }
        })
        .collect()
}

/// Score of every frame: sharpness x steadiness, and a bit less when the
/// drone is not over the parcel (only when there is a parcel).
pub fn frame_scores(
    sharp: &[f64],
    fps: f64,
    path: &[PathPt],
    spans: &[(f64, f64)],
    have_parcel: bool,
) -> Vec<f64> {
    sharp
        .iter()
        .enumerate()
        .map(|(n, s)| {
            let t = frame_secs(n as u64, fps);
            let steady = at(path, t).map(steadiness).unwrap_or(1.0);
            let place = if have_parcel && !over(spans, t) {
                0.7
            } else {
                1.0
            };
            s * steady * place
        })
        .collect()
}

/// Up to `k` frames with the best scores, at least `min_gap` frames apart,
/// in time order. Frames scoring under a third of the best are not offered.
pub fn best_moments(scores: &[f64], k: usize, min_gap: u64) -> Vec<u64> {
    let top = scores.iter().copied().fold(0.0, f64::max);
    if top <= 0.0 {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..scores.len()).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
    let mut picked: Vec<u64> = Vec::new();
    for i in order {
        if picked.len() >= k || scores[i] < top / 3.0 {
            break;
        }
        let n = i as u64;
        if picked.iter().all(|&p| p.abs_diff(n) >= min_gap) {
            picked.push(n);
        }
    }
    picked.sort();
    picked
}

/// Gap between suggested moments: 3 s, or a twelfth of a long clip.
pub fn best_gap(frames: u64, fps: f64) -> u64 {
    ((fps * 3.0).round() as u64).max(frames / 12).max(1)
}

/// The frame to keep when G is pressed on `pressed`: the best-scoring frame
/// within ±`SNAP_SECS`, but only if it clearly beats the pressed one.
pub fn snap(scores: &[f64], pressed: u64, fps: f64) -> u64 {
    if scores.is_empty() {
        return pressed;
    }
    let reach = ((SNAP_SECS * fps).round() as u64).max(1);
    let last = scores.len() as u64 - 1;
    let p = pressed.min(last);
    let (lo, hi) = (p.saturating_sub(reach), (p + reach).min(last));
    let here = scores[p as usize];
    // Nearest wins a tie, so the snap never wanders for nothing.
    let best = (lo..=hi)
        .max_by(|&a, &b| {
            scores[a as usize]
                .total_cmp(&scores[b as usize])
                .then(b.abs_diff(p).cmp(&a.abs_diff(p)))
        })
        .unwrap_or(p);
    if scores[best as usize] > here * SNAP_MARGIN && scores[best as usize] > here + 1e-6 {
        best
    } else {
        pressed
    }
}

/// Mean score in `n` equal bins, 0-100.
pub fn bins(scores: &[f64], n: usize) -> Vec<u8> {
    if scores.is_empty() || n == 0 {
        return Vec::new();
    }
    (0..n)
        .map(|b| {
            let (a, z) = (
                b * scores.len() / n,
                ((b + 1) * scores.len() / n)
                    .max(b * scores.len() / n + 1)
                    .min(scores.len()),
            );
            let m = scores[a..z].iter().sum::<f64>() / (z - a) as f64;
            (m * 100.0).round().clamp(0.0, 100.0) as u8
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_time_math() {
        for fps in [24.0, 29.97, 30.0, 59.94, 60.0, 120.0] {
            for n in [0u64, 1, 2, 59, 4346, 9659] {
                assert_eq!(frame_of(frame_secs(n, fps), fps), n, "{fps} {n}");
                // a seek lands between the previous frame and this one
                let s = seek_secs(n, fps);
                assert!(s <= frame_secs(n, fps));
                if n > 0 {
                    assert!(s > frame_secs(n - 1, fps));
                }
            }
        }
        // rVFC times are a hair off sometimes
        assert_eq!(frame_of(72.43333 + 0.000004, 60.0), 4346);
        assert_eq!(frame_of(-1.0, 60.0), 0);
        assert_eq!(frame_of(f64::NAN, 60.0), 0);
        assert_eq!(frame_count(161.0, 60.0), 9660);
        assert_eq!(frame_count(0.0, 60.0), 1);
        assert_eq!(clock(72.43), "01:12.43");
        assert_eq!(clock(3.0), "00:03.00");
        assert_eq!(fps_label(60.0), "60p");
        assert_eq!(fps_label(59.94), "59.94p");
    }

    fn srt(n: usize, f: impl Fn(usize) -> (f64, f64, f64)) -> Vec<SrtFrame> {
        (0..n)
            .map(|i| {
                let (lat, lon, alt) = f(i);
                SrtFrame {
                    start_ms: i as u64 * 100,
                    end_ms: (i as u64 + 1) * 100,
                    lat: Some(lat),
                    lon: Some(lon),
                    rel_alt_m: Some(alt),
                    gimbal_yaw: Some(214.0),
                    ..Default::default()
                }
            })
            .collect()
    }

    #[test]
    fn path_speeds_and_steadiness() {
        // 5 s hovering, then 5 s flying east at about 10 m/s
        let m_lon = 1.0 / (111_320.0 * (31.91f64).to_radians().cos());
        let frames = srt(100, |i| {
            let x = if i < 50 { 0.0 } else { (i - 50) as f64 * 1.0 };
            (31.91, -110.01 + x * m_lon, 40.0)
        });
        let p = path(&frames, None, 0.1);
        assert_eq!(p.len(), 100);
        let hover = at(&p, 2.0).unwrap();
        let fly = at(&p, 8.0).unwrap();
        assert!(hover.speed < 0.1, "{hover:?}");
        assert!((fly.speed - 10.0).abs() < 0.5, "{fly:?}");
        assert!((hover.ft.unwrap() - 131.2).abs() < 0.1);
        assert_eq!(hover.head, Some(214.0));
        assert!(steadiness(hover) > 0.95 && steadiness(fly) < 0.35);
        assert_eq!(motion_word(hover), "hovering");
        assert_eq!(motion_word(fly), "moving");
        // thinning
        assert_eq!(path(&frames, None, 1.0).len(), 10);
        // nearest sample
        assert_eq!(at(&p, 2.04).unwrap().t, 2.0);
        assert_eq!(at(&p, 99.0).unwrap().t, 9.9);
        assert!(at(&[], 1.0).is_none());
        // blocks without a fix are skipped
        let mut f = frames.clone();
        f[0].lat = None;
        assert_eq!(path(&f, None, 0.1)[0].t, 0.1);
        // turning counts too
        assert!(turn_deg(350.0, 10.0) == 20.0 && turn_deg(10.0, 350.0) == 20.0);
    }

    #[test]
    fn spans_over_the_parcel() {
        // the drone flies west to east through a square parcel
        let ring: Ring = vec![
            (-110.011, 31.909),
            (-110.009, 31.909),
            (-110.009, 31.911),
            (-110.011, 31.911),
            (-110.011, 31.909),
        ];
        let frames = srt(60, |i| (31.91, -110.012 + i as f64 * 0.0001, 40.0));
        let p = path(&frames, None, 0.1);
        let s = over_spans(&p, std::slice::from_ref(&ring));
        assert_eq!(s.len(), 1);
        let (a, b) = s[0];
        assert!((a - 1.1).abs() < 0.15 && (b - 3.1).abs() < 0.15, "{s:?}");
        assert!(over_spans(&p, &[]).is_empty());
        // ends inside: the span closes at the last sample
        let frames = srt(20, |i| (31.91, -110.012 + i as f64 * 0.0001, 40.0));
        let s = over_spans(&path(&frames, None, 0.1), &[ring]);
        assert_eq!(s.last().unwrap().1, 1.9);
    }

    #[test]
    fn scores_and_best_moments() {
        let raw: Vec<f64> = (0..600)
            .map(|i| 100.0 + 50.0 * ((i as f64) / 40.0).sin())
            .collect();
        let n = normalize(&raw);
        assert!(n.iter().all(|v| *v <= 1.25 && *v >= 0.0));
        assert!(n.iter().filter(|v| **v > 1.0).count() > 0);
        assert_eq!(normalize(&[]).len(), 0);
        assert_eq!(normalize(&[f64::NAN, 1.0]), vec![0.0, 1.0]);

        // a parcel only over the second half makes the first half less good
        let frames = srt(100, |_| (31.91, -110.01, 40.0));
        let p = path(&frames, None, 0.1);
        let flat = vec![1.0; 600];
        let sc = frame_scores(&flat, 60.0, &p, &[(5.0, 10.0)], true);
        assert!(sc[10] < sc[400]);
        assert_eq!(frame_scores(&flat, 60.0, &p, &[], false)[10], sc[400]);

        let best = best_moments(&n, 5, best_gap(600, 60.0));
        assert!(!best.is_empty() && best.len() <= 5);
        assert!(best.windows(2).all(|w| w[1] - w[0] >= 180), "{best:?}");
        assert!(best_moments(&[0.0; 10], 5, 1).is_empty());
        assert_eq!(best_gap(9660, 60.0), 805);
        assert_eq!(best_gap(600, 60.0), 180);
    }

    #[test]
    fn snap_rule() {
        let mut s = vec![0.5; 200];
        s[110] = 0.9; // clearly sharper, 10 frames later
        assert_eq!(snap(&s, 100, 60.0), 110);
        // a tiny gain does not move a chosen frame
        let mut s = vec![0.5; 200];
        s[104] = 0.54;
        assert_eq!(snap(&s, 100, 60.0), 100);
        // out of reach (±15 frames at 60p)
        let mut s = vec![0.5; 200];
        s[120] = 1.0;
        assert_eq!(snap(&s, 100, 60.0), 100);
        // at 30p the reach is ±8 frames
        let mut s = vec![0.5; 200];
        s[91] = 1.0;
        assert_eq!(snap(&s, 100, 30.0), 100);
        s[108] = 1.0;
        assert_eq!(snap(&s, 100, 30.0), 108);
        // ties go to the nearest
        let mut s = vec![0.2; 200];
        s[95] = 1.0;
        s[103] = 1.0;
        assert_eq!(snap(&s, 100, 60.0), 103);
        // edges and nothing to go on
        let mut s = vec![0.5; 10];
        s[0] = 1.0;
        assert_eq!(snap(&s, 3, 60.0), 0);
        assert_eq!(snap(&[], 42, 60.0), 42);
        assert_eq!(snap(&[0.0; 50], 20, 60.0), 20);
    }

    #[test]
    fn strip_bins() {
        let b = bins(&[0.0, 0.0, 1.0, 1.0], 2);
        assert_eq!(b, vec![0, 100]);
        assert_eq!(bins(&[0.5; 3], 140).len(), 140);
        assert!(bins(&[], 10).is_empty());
        assert_eq!(bins(&[2.0], 1), vec![100]);
    }
}
