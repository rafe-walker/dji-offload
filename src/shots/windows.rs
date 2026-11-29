//! The best stretches of footage inside a shot, judged from telemetry only.
//!
//! What a client wants to watch is the drone *flying*: steady forward or
//! sideways travel, or a slow straight rise. What they do not want is the
//! drone sitting still while the camera spins round, swings up and down, or
//! a turnaround between two passes. A shot's "windows" are its stretches
//! that pass those rules, best first, so the picker cuts the good part of a
//! long run instead of its middle.

use serde::{Deserialize, Serialize};

use super::round;
use super::series::{HZ, Sample};

/// Length of a window, seconds.
pub const WIN_S: f64 = 8.0;
/// Shortest window; a shot shorter than this (plus its trimmed edges) has none.
pub const MIN_WIN_S: f64 = 5.0;
/// Left out at each end of a shot, where one move snaps into the next.
const EDGE_S: f64 = 0.5;
/// Windows are tried every this many seconds.
const STEP_S: f64 = 0.5;
/// Most windows kept per shot.
pub const MAX_WINS: usize = 3;
/// Windows scoring below this are not kept.
pub const MIN_SCORE: f64 = 0.25;

/// Mean camera turn rate above which a window is a spin, not usable, °/s.
pub const MAX_YAW_DPS: f64 = 8.0;
/// Turn rate that 90% of a window must stay under, °/s (no snap turns).
pub const MAX_YAW_P90_DPS: f64 = 14.0;
/// Mean gimbal tilt rate above which a window is a tilt sweep, °/s.
pub const MAX_TILT_DPS: f64 = 3.0;
/// Horizontal speed that counts as flying, m/s; full marks from `FULL_MS`.
pub const FLY_MS: f64 = 1.5;
const FULL_MS: f64 = 5.0;
/// A straight rise or descent this fast counts as moving, m/s.
const RISE_MS: f64 = 0.8;

/// One usable stretch of a shot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Seconds within the clip.
    #[serde(rename = "in")]
    pub t_in: f64,
    #[serde(rename = "out")]
    pub t_out: f64,
    /// 0–1: how much it moves times how steady it is.
    pub score: f64,
    /// Mean horizontal speed, m/s.
    pub speed_ms: f64,
    /// Mean camera turn rate (absolute), °/s.
    pub yaw_dps: f64,
    /// Mean gimbal tilt rate (absolute), °/s.
    pub tilt_dps: f64,
}

/// How one stretch of samples rates, and why.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rating {
    pub score: f64,
    pub speed_ms: f64,
    pub yaw_dps: f64,
    pub tilt_dps: f64,
    /// Too fast a spin or tilt: never used.
    pub rejected: bool,
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() { 0.0 } else { v.iter().sum::<f64>() / v.len() as f64 }
}

fn p90(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    v[((v.len() as f64 * 0.9).ceil() as usize).clamp(1, v.len()) - 1]
}

/// Rate a stretch of samples.
pub fn rate(v: &[Sample]) -> Rating {
    let yaws: Vec<f64> = v.iter().filter_map(|p| p.yaw_rate).map(f64::abs).collect();
    let tilts: Vec<f64> = v.iter().filter_map(|p| p.pitch_rate).map(f64::abs).collect();
    let speeds: Vec<f64> = v.iter().map(|p| p.speed).collect();
    let yaw = mean(&yaws);
    let tilt = mean(&tilts);
    let speed = mean(&speeds);
    let rise = mean(&v.iter().map(|p| p.vspeed).collect::<Vec<_>>()).abs();
    let rejected = yaw > MAX_YAW_DPS || p90(yaws.clone()) > MAX_YAW_P90_DPS || tilt > MAX_TILT_DPS;

    // How much it moves: flying counts fully, a straight rise half.
    let fly = ((speed - 1.0) / (FULL_MS - 1.0)).clamp(0.0, 1.0);
    let lift = 0.5 * (rise / (2.0 * RISE_MS)).clamp(0.0, 1.0);
    let motion = if speed >= FLY_MS || rise >= RISE_MS { fly.max(lift).max(0.3) } else { 0.0 };

    // How steady: no spin, no tilt, an even speed, no wobble.
    let sd = (mean(&speeds.iter().map(|s| (s - speed).powi(2)).collect::<Vec<_>>())).sqrt();
    let cv = if speed > 0.5 { sd / speed } else { 0.0 };
    let jit = mean(&v.iter().filter_map(|p| p.jitter).collect::<Vec<_>>());
    let steady = (-yaw / 4.0).exp() * (-tilt / 1.5).exp() * (-cv / 0.35).exp() * (-jit / 5.0).exp();
    // Without camera turn data a spin can't be ruled out: trust it less.
    let known = if yaws.is_empty() { 0.7 } else { 1.0 };

    let score = if rejected { 0.0 } else { motion * steady * known };
    Rating { score, speed_ms: speed, yaw_dps: yaw, tilt_dps: tilt, rejected }
}

/// The best non-overlapping windows of a shot's samples, best first.
/// `keep` scales a window's score by things the telemetry alone can't see
/// (0..1; the sun in the frame, say).
pub fn best(v: &[Sample], keep: &dyn Fn(&[Sample]) -> f64) -> Vec<Window> {
    let edge = (EDGE_S * HZ) as usize;
    if v.len() < 2 * edge + (MIN_WIN_S * HZ) as usize {
        return Vec::new();
    }
    let body = &v[edge..v.len() - edge];
    let len = ((WIN_S * HZ) as usize).min(body.len());
    let step = ((STEP_S * HZ) as usize).max(1);
    let mut cands: Vec<(usize, Rating)> = (0..=body.len() - len)
        .step_by(step)
        .map(|i| {
            let w = &body[i..i + len];
            let mut r = rate(w);
            r.score *= keep(w).clamp(0.0, 1.0);
            (i, r)
        })
        .filter(|(_, r)| r.score >= MIN_SCORE).collect();
    cands.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then(a.0.cmp(&b.0)));
    let mut out: Vec<(usize, Rating)> = Vec::new();
    for (i, r) in cands {
        if out.len() >= MAX_WINS {
            break;
        }
        if out.iter().all(|(j, _)| i + len <= *j || *j + len <= i) {
            out.push((i, r));
        }
    }
    let dt = 1.0 / HZ;
    out.into_iter()
        .map(|(i, r)| Window {
            t_in: round(body[i].t, 1),
            t_out: round(body[i + len - 1].t + dt, 1),
            score: round(r.score, 2),
            speed_ms: round(r.speed_ms, 1),
            yaw_dps: round(r.yaw_dps, 1),
            tilt_dps: round(r.tilt_dps, 1),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(secs: f64, f: impl Fn(f64) -> (f64, f64, f64)) -> Vec<Sample> {
        (0..(secs * HZ) as usize)
            .map(|i| {
                let t = i as f64 / HZ;
                let (speed, yaw, tilt) = f(t);
                Sample { t, speed, yaw_rate: Some(yaw), pitch_rate: Some(tilt), jitter: Some(0.2), ..Default::default() }
            })
            .collect()
    }

    #[test]
    fn steady_forward_flight_scores_well() {
        let r = rate(&run(8.0, |_| (6.0, 0.5, 0.0)));
        assert!(!r.rejected);
        assert!(r.score > 0.7, "{r:?}");
    }

    #[test]
    fn spinning_in_place_is_never_used() {
        let r = rate(&run(8.0, |_| (0.1, 25.0, 0.0)));
        assert!(r.rejected);
        assert_eq!(r.score, 0.0);
    }

    #[test]
    fn a_slow_pan_while_hovering_scores_nothing() {
        // under the spin limit, but the drone isn't going anywhere
        let r = rate(&run(8.0, |_| (0.2, 5.0, 0.0)));
        assert_eq!(r.score, 0.0, "{r:?}");
    }

    #[test]
    fn a_tilt_sweep_is_never_used() {
        let r = rate(&run(8.0, |_| (4.0, 0.0, 6.0)));
        assert!(r.rejected);
    }

    #[test]
    fn hovering_still_scores_nothing() {
        assert_eq!(rate(&run(8.0, |_| (0.0, 0.0, 0.0))).score, 0.0);
    }

    #[test]
    fn the_window_skips_the_turnaround() {
        // hover and spin for 10 s, then fly straight for 12 s
        let v = run(22.0, |t| if t < 10.0 { (0.2, 30.0, 0.0) } else { (6.0, 0.3, 0.0) });
        let w = best(&v, &|_| 1.0);
        assert!(!w.is_empty());
        assert!(w[0].t_in >= 10.0, "{w:?}");
        assert!((w[0].t_out - w[0].t_in - WIN_S).abs() < 0.2, "{w:?}");
    }

    #[test]
    fn a_long_run_gives_separate_windows() {
        let v = run(40.0, |_| (6.0, 0.3, 0.0));
        let w = best(&v, &|_| 1.0);
        assert_eq!(w.len(), MAX_WINS);
        for (i, a) in w.iter().enumerate() {
            for b in &w[i + 1..] {
                assert!(a.t_out <= b.t_in || b.t_out <= a.t_in, "{w:?}");
            }
        }
    }

    #[test]
    fn a_window_facing_the_sun_is_dropped() {
        // the first 12 s look into the sun: the window comes from after that
        let v = run(30.0, |_| (6.0, 0.3, 0.0));
        let w = best(&v, &|s| if s[0].t < 12.0 { 0.0 } else { 1.0 });
        assert!(!w.is_empty() && w.iter().all(|w| w.t_in >= 12.0), "{w:?}");
    }

    #[test]
    fn a_short_shot_has_no_windows() {
        assert!(best(&run(4.0, |_| (6.0, 0.0, 0.0)), &|_| 1.0).is_empty());
    }
}
