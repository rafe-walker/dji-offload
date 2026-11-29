//! The shot index: every clip of a flight cut into camera moves (orbit,
//! reveal, pull-back, top-down pass, pan, hover, transit, climb/descend,
//! take-off/landing) from telemetry alone, no pixels needed. Each shot gets
//! its height, speed, smoothness, sun and light, how much of it shows the
//! target and parcel, and (when frames can be read) sharpness.
//!
//! Stored in the flight folder as `.dji-offload/shots.json` (versioned), so
//! `find` can search footage like a database and only the best few shots
//! need looking at.

pub mod find;
pub mod series;
pub mod sun;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::coverage;
use crate::target::{Aim, SHOWS};
use series::{HZ, Sample, Series};
use sun::{Light, Lit};

/// Where the index is kept, inside the flight folder.
pub const SHOTS_FILE: &str = ".dji-offload/shots.json";
pub const SCHEMA: &str = "dji-offload/shots";
/// Bump when the meaning or shape of the file changes.
pub const VERSION: u32 = 2;

/// Shortest shot kept; shorter runs join a neighbour.
const MIN_SHOT_S: f64 = 2.0;
/// Moving horizontally faster than this, m/s.
const MOVING_MS: f64 = 0.7;
/// Climbing or descending faster than this, m/s.
const CLIMB_MS: f64 = 0.6;
/// Turning the camera faster than this while stationary is a pan, °/s.
const PAN_DPS: f64 = 5.0;
/// Turning the direction of travel faster than this may be an orbit, °/s.
const ORBIT_DPS: f64 = 1.5;
/// Tilting up faster than this while flying forward is a reveal, °/s.
const REVEAL_DPS: f64 = 1.0;
/// Gimbal at or below this is looking straight down.
const TOP_DOWN_PITCH: f64 = -75.0;
/// Below this height at the start or end of a clip: on the ground.
const GROUND_M: f64 = 2.0;
/// Take-off and landing run until the aircraft is this high.
const TAKEOFF_M: f64 = 5.0;
/// Jitter (°/s RMS) at which smoothness falls to 1/e.
const JITTER_SCALE: f64 = 5.0;

/// A camera move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Move {
    Takeoff,
    Landing,
    Transit,
    Hover,
    Orbit,
    Reveal,
    PullBack,
    TopDown,
    Pan,
    Climb,
    Descend,
}

pub const ALL_MOVES: [Move; 11] = [
    Move::Takeoff,
    Move::Landing,
    Move::Transit,
    Move::Hover,
    Move::Orbit,
    Move::Reveal,
    Move::PullBack,
    Move::TopDown,
    Move::Pan,
    Move::Climb,
    Move::Descend,
];

impl Move {
    pub fn label(self) -> &'static str {
        match self {
            Move::Takeoff => "takeoff",
            Move::Landing => "landing",
            Move::Transit => "transit",
            Move::Hover => "hover",
            Move::Orbit => "orbit",
            Move::Reveal => "reveal",
            Move::PullBack => "pull-back",
            Move::TopDown => "top-down",
            Move::Pan => "pan",
            Move::Climb => "climb",
            Move::Descend => "descend",
        }
    }

    /// `orbit`, `pull-back`, `pullback`, `dronie`, `topdown`, `top-down`, `nadir`…
    pub fn parse(s: &str) -> Option<Move> {
        let k: String = s
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphabetic())
            .collect();
        let k = k
            .strip_suffix('s')
            .filter(|_| k != "pass")
            .unwrap_or(&k)
            .to_string();
        Some(match k.as_str() {
            "takeoff" | "launch" => Move::Takeoff,
            "landing" | "land" => Move::Landing,
            "transit" | "fly" | "flight" => Move::Transit,
            "hover" | "still" | "static" => Move::Hover,
            "orbit" | "circle" | "poi" => Move::Orbit,
            "reveal" => Move::Reveal,
            "pullback" | "dronie" | "pullout" => Move::PullBack,
            "topdown" | "nadir" | "overhead" | "topdownpass" => Move::TopDown,
            "pan" => Move::Pan,
            "climb" | "rise" | "ascend" | "pedestalup" => Move::Climb,
            "descend" | "descent" | "drop" | "pedestaldown" => Move::Descend,
            _ => return None,
        })
    }

    /// Always cut from an edit.
    pub fn is_ground(self) -> bool {
        matches!(self, Move::Takeoff | Move::Landing)
    }
}

/// A fitted orbit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrbitFit {
    /// Centre of the circle.
    pub lat: f64,
    pub lon: f64,
    pub radius_m: f64,
    /// Degrees of the circle flown.
    pub arc_deg: f64,
    /// Average angle between the camera and the centre, degrees.
    pub aim_off_deg: Option<f64>,
}

/// One shot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shot {
    /// `0042-03`: clip number and shot number.
    pub id: String,
    pub clip: String,
    pub no: String,
    pub start_s: f64,
    pub end_s: f64,
    pub dur_s: f64,
    /// Camera local clock time at the start, `YYYY-MM-DD HH:MM:SS`.
    pub start_local: Option<String>,
    #[serde(rename = "move")]
    pub kind: Move,
    /// 0–1: how clearly the telemetry shows this move.
    pub confidence: f64,
    /// Mean height above take-off, metres.
    pub height_m: Option<f64>,
    /// Height change over the shot, metres.
    pub climb_m: Option<f64>,
    /// Mean and top horizontal speed, m/s.
    pub speed_ms: f64,
    pub max_speed_ms: f64,
    pub pitch_start: Option<f64>,
    pub pitch_end: Option<f64>,
    /// Average direction the camera faced.
    pub cam_heading: Option<f64>,
    /// How far the camera turned, degrees (signed, clockwise positive).
    pub turn_deg: Option<f64>,
    /// 0–1, 1 = perfectly steady turns and tilts.
    pub smoothness: Option<f64>,
    /// RMS wobble of camera turn/tilt rates, °/s.
    pub jitter_dps: Option<f64>,
    pub sun_elevation: Option<f64>,
    pub sun_azimuth: Option<f64>,
    pub light: Option<Light>,
    pub lit: Option<Lit>,
    /// Fraction of the shot that shows the target (0–1).
    pub on_target: Option<f64>,
    /// Fraction of the shot looking at the main parcel (0–1).
    pub on_parcel: Option<f64>,
    /// Laplacian variance of sampled frames at 320 px (higher is sharper).
    pub sharpness: Option<f64>,
    pub orbit: Option<OrbitFit>,
    /// Fraction of the shot (0–1) where the sun is in the frame or close
    /// enough to flare it (added in version 2; absent in older indexes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sun_in_frame: Option<f64>,
}

impl Shot {
    /// The sun is in frame for a real part of this shot.
    pub fn faces_sun(&self) -> bool {
        self.sun_in_frame.is_some_and(|f| f >= SUN_FRAME_MIN)
    }
}

/// Share of a shot with the sun in frame that counts as "sun!".
pub const SUN_FRAME_MIN: f64 = 0.25;

/// One clip's shots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipShots {
    pub clip: String,
    pub no: String,
    pub secs: f64,
    /// File size when indexed, to notice a changed or replaced clip.
    pub size: u64,
    pub has_gps: bool,
    /// Camera pitch/heading came from the controller flight log.
    pub from_log: bool,
    pub shots: Vec<Shot>,
}

/// `.dji-offload/shots.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShotIndex {
    pub schema: String,
    pub version: u32,
    pub flight: String,
    /// When it was made, local time.
    pub generated: String,
    /// Minutes east of UTC of the camera clock (the `log-utc-offset` setting).
    pub utc_offset_min: i32,
    /// Where the target came from: `picked`, `parcel centre` or none.
    pub target: Option<String>,
    /// `proxy`, `ffmpeg` or `none`.
    pub sharpness_from: String,
    pub clips: Vec<ClipShots>,
}

impl ShotIndex {
    pub fn path(flight: &Path) -> PathBuf {
        flight.join(SHOTS_FILE)
    }

    pub fn load(flight: &Path) -> Option<ShotIndex> {
        let b = fs::read(Self::path(flight)).ok()?;
        let i: ShotIndex = serde_json::from_slice(&b).ok()?;
        // older versions still read: new fields default to "unknown"
        (i.schema == SCHEMA && (1..=VERSION).contains(&i.version)).then_some(i)
    }

    pub fn save(&self, flight: &Path) -> Result<PathBuf> {
        let p = Self::path(flight);
        if let Some(d) = p.parent() {
            fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
        }
        crate::imaging::write_atomic(&p, &serde_json::to_vec_pretty(self)?)?;
        Ok(p)
    }

    pub fn shots(&self) -> impl Iterator<Item = &Shot> {
        self.clips.iter().flat_map(|c| c.shots.iter())
    }

    /// Still matches the clips in the folder (same names and sizes).
    pub fn is_current(&self, clips: &[PathBuf]) -> bool {
        self.clips.len() == clips.len()
            && self.clips.iter().zip(clips).all(|(c, p)| {
                p.file_name().is_some_and(|n| n.to_string_lossy() == c.clip)
                    && fs::metadata(p).map(|m| m.len()).ok() == Some(c.size)
            })
    }
}

// ---------- segmentation ----------

/// A run of samples `[start, end)` with one move.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start: usize,
    pub end: usize,
    pub kind: Move,
    pub confidence: f64,
    pub orbit: Option<Circle>,
}

/// A circle in the clip's local metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Circle {
    pub cx: f64,
    pub cy: f64,
    pub r: f64,
    /// RMS distance of the points from the circle, metres.
    pub rms: f64,
    pub arc_deg: f64,
    pub aim_off_deg: Option<f64>,
}

fn angle_diff(a: f64, b: f64) -> f64 {
    (a - b + 540.0).rem_euclid(360.0) - 180.0
}

/// Algebraic (Kåsa) circle fit to points.
pub fn fit_circle(pts: &[(f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    if pts.len() < 3 {
        return None;
    }
    let n = pts.len() as f64;
    let (mx, my) = pts
        .iter()
        .fold((0.0, 0.0), |(a, b), (x, y)| (a + x / n, b + y / n));
    let (mut suu, mut svv, mut suv, mut suuu, mut svvv, mut suvv, mut svuu) =
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (x, y) in pts {
        let (u, v) = (x - mx, y - my);
        suu += u * u;
        svv += v * v;
        suv += u * v;
        suuu += u * u * u;
        svvv += v * v * v;
        suvv += u * v * v;
        svuu += v * u * u;
    }
    let det = suu * svv - suv * suv;
    if det.abs() < 1e-9 {
        return None;
    }
    let (b1, b2) = (0.5 * (suuu + suvv), 0.5 * (svvv + svuu));
    let uc = (b1 * svv - b2 * suv) / det;
    let vc = (suu * b2 - suv * b1) / det;
    let r = (uc * uc + vc * vc + (suu + svv) / n).sqrt();
    let (cx, cy) = (uc + mx, vc + my);
    let rms = (pts
        .iter()
        .map(|(x, y)| ((x - cx).hypot(y - cy) - r).powi(2))
        .sum::<f64>()
        / n)
        .sqrt();
    (r.is_finite()).then_some((cx, cy, r, rms))
}

fn orbit_check(v: &[Sample]) -> Option<Circle> {
    let pts: Vec<(f64, f64)> = v.iter().filter_map(|p| Some((p.x?, p.y?))).collect();
    if (pts.len() as f64) < 3.0 * HZ {
        return None;
    }
    let (cx, cy, r, rms) = fit_circle(&pts)?;
    if !(5.0..=1000.0).contains(&r) || rms / r > 0.2 {
        return None;
    }
    let mut swept = 0.0;
    let mut prev: Option<f64> = None;
    for (x, y) in &pts {
        let a = (x - cx).atan2(y - cy).to_degrees();
        if let Some(p) = prev {
            swept += angle_diff(a, p);
        }
        prev = Some(a);
    }
    let arc = swept.abs();
    if arc < 45.0 {
        return None;
    }
    // The camera should face the centre.
    let offs: Vec<f64> = v
        .iter()
        .filter_map(|p| {
            let b = (cx - p.x?).atan2(cy - p.y?).to_degrees();
            Some(angle_diff(p.cam_yaw?, b).abs())
        })
        .collect();
    let aim_off = (!offs.is_empty()).then(|| offs.iter().sum::<f64>() / offs.len() as f64);
    if aim_off.is_some_and(|a| a > 45.0) {
        return None;
    }
    Some(Circle {
        cx,
        cy,
        r,
        rms,
        arc_deg: arc,
        aim_off_deg: aim_off,
    })
}

/// Take-off and landing: the start and end of the clip spent near the ground.
fn ground_zones(v: &[Sample]) -> Vec<Option<Move>> {
    let n = v.len();
    let mut out = vec![None; n];
    let first = v.iter().position(|p| p.alt.is_some());
    let last = v.iter().rposition(|p| p.alt.is_some());
    let (Some(first), Some(last)) = (first, last) else {
        return out;
    };
    let (a0, a1) = (v[first].alt.unwrap(), v[last].alt.unwrap());
    let high_first = v.iter().position(|p| p.alt.is_some_and(|a| a >= TAKEOFF_M));
    let high_last = v
        .iter()
        .rposition(|p| p.alt.is_some_and(|a| a >= TAKEOFF_M));
    match (high_first, high_last) {
        (Some(hf), Some(hl)) => {
            if a0 < GROUND_M {
                out[..hf].iter_mut().for_each(|o| *o = Some(Move::Takeoff));
            }
            if a1 < GROUND_M {
                out[hl + 1..]
                    .iter_mut()
                    .for_each(|o| *o = Some(Move::Landing));
            }
        }
        _ if a0.min(a1) < GROUND_M => {
            let m = if a1 > a0 {
                Move::Takeoff
            } else {
                Move::Landing
            };
            out.iter_mut().for_each(|o| *o = Some(m));
        }
        _ => {}
    }
    out
}

/// The move each sample looks like on its own.
pub fn raw_labels(v: &[Sample]) -> Vec<Move> {
    let ground = ground_zones(v);
    v.iter()
        .zip(ground)
        .map(|(p, g)| {
            if let Some(g) = g {
                return g;
            }
            let moving = p.speed >= MOVING_MS && p.ve.hypot(p.vn) >= MOVING_MS * 0.5;
            let climb = |up: bool| if up { Move::Climb } else { Move::Descend };
            if moving && p.pitch.is_some_and(|x| x <= TOP_DOWN_PITCH) {
                return Move::TopDown;
            }
            if !moving {
                if p.vspeed.abs() >= CLIMB_MS {
                    return climb(p.vspeed > 0.0);
                }
                if p.yaw_rate.is_some_and(|r| r.abs() >= PAN_DPS) {
                    return Move::Pan;
                }
                return Move::Hover;
            }
            let hs = p.ve.hypot(p.vn);
            if let Some(cr) = p.course_rate
                && hs >= 1.0
                && cr.abs() >= ORBIT_DPS
                && p.yaw_rate
                    .is_none_or(|yr| yr.abs() >= ORBIT_DPS * 0.5 && yr.signum() == cr.signum())
            {
                return Move::Orbit;
            }
            let look = p.cam_yaw.or(p.heading);
            let fwd = look.map(|y| {
                (p.ve * y.to_radians().sin() + p.vn * y.to_radians().cos()) / hs.max(1e-6)
            });
            if fwd.is_some_and(|f| f >= 0.5) && p.pitch_rate.is_some_and(|r| r >= REVEAL_DPS) {
                return Move::Reveal;
            }
            if fwd.is_some_and(|f| f <= -0.5) && p.vspeed >= 0.3 {
                return Move::PullBack;
            }
            if p.vspeed.abs() >= CLIMB_MS && p.vspeed.abs() > hs {
                return climb(p.vspeed > 0.0);
            }
            Move::Transit
        })
        .collect()
}

/// Most common label within ±`half` samples (ties keep the sample's own).
fn mode_filter(l: &[Move], half: usize) -> Vec<Move> {
    let n = l.len();
    (0..n)
        .map(|i| {
            if l[i].is_ground() {
                return l[i];
            }
            let mut counts: Vec<(Move, usize)> = Vec::new();
            for m in &l[i.saturating_sub(half)..(i + half + 1).min(n)] {
                if m.is_ground() {
                    continue;
                }
                match counts.iter_mut().find(|(k, _)| k == m) {
                    Some(c) => c.1 += 1,
                    None => counts.push((*m, 1)),
                }
            }
            let own = counts
                .iter()
                .find(|(k, _)| *k == l[i])
                .map(|c| c.1)
                .unwrap_or(0);
            counts
                .into_iter()
                .filter(|c| c.1 > own)
                .max_by_key(|c| c.1)
                .map(|c| c.0)
                .unwrap_or(l[i])
        })
        .collect()
}

fn runs(l: &[Move]) -> Vec<(usize, usize, Move)> {
    let mut out: Vec<(usize, usize, Move)> = Vec::new();
    for (i, m) in l.iter().enumerate() {
        match out.last_mut() {
            Some(r) if r.2 == *m => r.1 = i + 1,
            _ => out.push((i, i + 1, *m)),
        }
    }
    out
}

fn merge_equal(r: &mut Vec<(usize, usize, Move)>) {
    let mut i = 1;
    while i < r.len() {
        if r[i].2 == r[i - 1].2 {
            r[i - 1].1 = r[i].1;
            r.remove(i);
        } else {
            i += 1;
        }
    }
}

/// Fold runs shorter than `min` samples into a neighbour (never into or out
/// of take-off/landing).
fn absorb_short(r: &mut Vec<(usize, usize, Move)>, min: usize) {
    loop {
        let cand = r
            .iter()
            .enumerate()
            .filter(|(_, x)| x.1 - x.0 < min && !x.2.is_ground())
            .filter(|(i, _)| {
                (*i > 0 && !r[i - 1].2.is_ground()) || (i + 1 < r.len() && !r[i + 1].2.is_ground())
            })
            .min_by_key(|(_, x)| x.1 - x.0)
            .map(|(i, _)| i);
        let Some(i) = cand else { break };
        let len = |j: usize| r[j].1 - r[j].0;
        let left = (i > 0 && !r[i - 1].2.is_ground()).then(|| i - 1);
        let right = (i + 1 < r.len() && !r[i + 1].2.is_ground()).then_some(i + 1);
        let into = match (left, right) {
            (Some(a), Some(b)) => {
                if r[a].2 == r[b].2 || len(a) >= len(b) {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        r[i].2 = r[into].2;
        merge_equal(r);
    }
}

fn mean(v: impl Iterator<Item = f64>) -> Option<f64> {
    let (s, n) = v.fold((0.0, 0usize), |(s, n), x| (s + x, n + 1));
    (n > 0).then(|| s / n as f64)
}

/// Mean of a column over the first / last second of a run.
fn ends(v: &[Sample], f: impl Fn(&Sample) -> Option<f64>) -> Option<(f64, f64)> {
    let k = (HZ as usize).min(v.len()).max(1);
    Some((
        mean(v[..k].iter().filter_map(&f))?,
        mean(v[v.len() - k..].iter().filter_map(&f))?,
    ))
}

/// Check a run's move against the whole run; returns the move it really is.
fn validate(v: &[Sample], kind: Move) -> (Move, Option<Circle>) {
    match kind {
        Move::Orbit => match orbit_check(v) {
            Some(c) => (Move::Orbit, Some(c)),
            None => (Move::Transit, None),
        },
        Move::Reveal => match ends(v, |p| p.pitch) {
            Some((a, b)) if b - a >= 8.0 => (Move::Reveal, None),
            _ => (Move::Transit, None),
        },
        Move::PullBack => match ends(v, |p| p.alt) {
            Some((a, b)) if b - a >= 3.0 => (Move::PullBack, None),
            _ => (Move::Transit, None),
        },
        Move::Pan => {
            let turn: f64 = v.iter().filter_map(|p| p.yaw_rate).sum::<f64>() / HZ;
            if turn.abs() >= 20.0 {
                (Move::Pan, None)
            } else {
                (Move::Hover, None)
            }
        }
        Move::Climb | Move::Descend => match ends(v, |p| p.alt) {
            Some((a, b)) if (b - a).abs() >= 3.0 => {
                (if b > a { Move::Climb } else { Move::Descend }, None)
            }
            _ => (Move::Hover, None),
        },
        k => (k, None),
    }
}

/// Cut a clip's series into shots.
pub fn segment(s: &Series) -> Vec<Segment> {
    let v = &s.samples;
    if v.is_empty() {
        return Vec::new();
    }
    let raw = raw_labels(v);
    let smoothed = mode_filter(&raw, HZ as usize);
    let min = (MIN_SHOT_S * HZ) as usize;
    let mut r = runs(&smoothed);
    absorb_short(&mut r, min);
    // Check each run as a whole; a failed check renames it, then neighbours
    // with the same move join up.
    let mut circles: Vec<Option<Circle>> = Vec::new();
    for x in r.iter_mut() {
        let (k, c) = validate(&v[x.0..x.1], x.2);
        x.2 = k;
        circles.push(c);
    }
    let mut out: Vec<Segment> = Vec::new();
    for (x, c) in r.into_iter().zip(circles) {
        match out.last_mut() {
            Some(last) if last.kind == x.2 && x.2 != Move::Orbit => last.end = x.1,
            _ => out.push(Segment {
                start: x.0,
                end: x.1,
                kind: x.2,
                confidence: 0.0,
                orbit: c,
            }),
        }
    }
    for seg in &mut out {
        let agree = raw[seg.start..seg.end]
            .iter()
            .filter(|m| **m == seg.kind)
            .count() as f64
            / (seg.end - seg.start) as f64;
        let mut conf = if seg.kind == Move::Transit || seg.kind == Move::Hover {
            agree.max(0.5)
        } else {
            agree
        };
        if let Some(c) = &seg.orbit {
            conf *= 1.0 - 0.5 * (c.rms / c.r / 0.2).min(1.0);
            if let Some(a) = c.aim_off_deg {
                conf *= 1.0 - 0.5 * (a / 45.0).min(1.0);
            }
            conf = conf.max(0.3);
        }
        seg.confidence = round(conf, 2);
    }
    out
}

// ---------- per-shot numbers ----------

pub fn round(v: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (v * k).round() / k
}

/// What the analysis needs besides the clip.
pub struct Ctx<'a> {
    pub aim: Option<&'a Aim<'a>>,
    pub utc_offset_min: i32,
    /// Video frame size, for the field of view.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// The sample as a photo-like shot, for the target and parcel checks.
pub fn coverage_shot(s: &Series, p: &Sample, ctx: &Ctx) -> Option<coverage::Shot> {
    Some(coverage::Shot {
        name: String::new(),
        lat: p.lat?,
        lon: p.lon?,
        rel_alt_m: p.alt,
        abs_alt_m: None,
        gimbal_pitch: p.pitch,
        gimbal_yaw: p.cam_yaw,
        focal_35mm: s.focal_35mm,
        width: ctx.width,
        height: ctx.height,
    })
}

/// Whether the camera looks at the main parcel at this sample.
pub fn on_parcel_at(s: &Series, p: &Sample, ctx: &Ctx) -> Option<bool> {
    ctx.aim?.on_parcel(&coverage_shot(s, p, ctx)?)
}

/// Whether the camera shows the target at this sample.
pub fn on_target_at(s: &Series, p: &Sample, ctx: &Ctx) -> Option<bool> {
    let aim = ctx.aim?;
    Some(aim.score(&coverage_shot(s, p, ctx)?) >= SHOWS)
}

pub fn utc_of(local: chrono::NaiveDateTime, offset_min: i32) -> f64 {
    let u = local - chrono::Duration::minutes(offset_min as i64);
    u.and_utc().timestamp() as f64 + u.and_utc().timestamp_subsec_millis() as f64 / 1000.0
}

/// Circular mean of angles, degrees.
fn mean_angle(v: impl Iterator<Item = f64>) -> Option<f64> {
    let (s, c, n) = v.fold((0.0, 0.0, 0usize), |(s, c, n), a| {
        (s + a.to_radians().sin(), c + a.to_radians().cos(), n + 1)
    });
    (n > 0 && s.hypot(c) > 1e-9).then(|| s.atan2(c).to_degrees().rem_euclid(360.0))
}

/// RMS jitter of a shot, leaving out the half second at each end (where
/// one move snaps into the next; an edit trims there) and the worst 5% of
/// samples (one bump is not a shaky shot).
pub fn shot_jitter(v: &[Sample]) -> Option<f64> {
    let edge = if v.len() as f64 >= 2.0 * HZ {
        (HZ / 2.0) as usize
    } else {
        0
    };
    let mut j: Vec<f64> = v[edge..v.len() - edge]
        .iter()
        .filter_map(|p| p.jitter)
        .collect();
    if j.is_empty() {
        return None;
    }
    j.sort_by(f64::total_cmp);
    j.truncate(((j.len() as f64 * 0.95).ceil() as usize).max(1));
    Some((j.iter().map(|x| x * x).sum::<f64>() / j.len() as f64).sqrt())
}

/// Smoothness 0–1 from RMS jitter (°/s).
pub fn smoothness_of(jitter_rms: f64) -> f64 {
    (-jitter_rms / JITTER_SCALE).exp()
}

/// Numbers for one segment. `sharp` measures frames between two times.
pub fn make_shot(
    s: &Series,
    seg: &Segment,
    clip: &str,
    no: &str,
    idx: usize,
    ctx: &Ctx,
    sharp: &dyn Fn(f64, f64) -> Option<f64>,
) -> Shot {
    let v = &s.samples[seg.start..seg.end];
    let start_s = v[0].t;
    let end_s = if seg.end < s.samples.len() {
        s.samples[seg.end].t
    } else {
        s.secs.max(v[v.len() - 1].t)
    };
    let height = mean(v.iter().filter_map(|p| p.alt));
    let climb = ends(v, |p| p.alt).map(|(a, b)| round(b - a, 1));
    let speed = mean(v.iter().map(|p| p.speed)).unwrap_or(0.0);
    let max_speed = v.iter().map(|p| p.speed).fold(0.0, f64::max);
    let pitch = ends(v, |p| p.pitch);
    let jitter = shot_jitter(v);
    let turn = (v.iter().any(|p| p.yaw_rate.is_some()))
        .then(|| v.iter().filter_map(|p| p.yaw_rate).sum::<f64>() / HZ);
    let cam_heading = mean_angle(v.iter().filter_map(|p| p.cam_yaw));

    // Sun at the middle of the shot, from the mean position.
    let mid = &v[v.len() / 2];
    let pos = mean(v.iter().filter_map(|p| p.lat)).zip(mean(v.iter().filter_map(|p| p.lon)));
    let sun = match (pos, mid.local.or_else(|| v.iter().find_map(|p| p.local))) {
        (Some((lat, lon)), Some(local)) => {
            Some(sun::position(lat, lon, utc_of(local, ctx.utc_offset_min)))
        }
        _ => None,
    };
    let lit = sun.as_ref().and_then(|sp| {
        let mut votes = [0usize; 3];
        for p in v.iter().step_by(5) {
            if p.pitch.is_some_and(|x| x <= TOP_DOWN_PITCH) {
                continue;
            }
            if let Some(l) = p.cam_yaw.and_then(|y| Lit::from(y, sp)) {
                votes[l as usize] += 1;
            }
        }
        let best = (0..3).max_by_key(|&i| votes[i])?;
        (votes[best] > 0).then(|| [Lit::Backlit, Lit::SideLit, Lit::FrontLit][best])
    });

    let sun_in_frame = sun.as_ref().and_then(|sp| {
        let hits: Vec<bool> = v
            .iter()
            .step_by(5)
            .filter_map(|p| Some(sun::in_frame(p.cam_yaw?, p.pitch?, sp)))
            .collect();
        (!hits.is_empty()).then(|| {
            round(
                hits.iter().filter(|h| **h).count() as f64 / hits.len() as f64,
                2,
            )
        })
    });

    let frac = |f: &dyn Fn(&Sample) -> Option<bool>| -> Option<f64> {
        let hits: Vec<bool> = v.iter().step_by(HZ as usize).filter_map(f).collect();
        (!hits.is_empty()).then(|| {
            round(
                hits.iter().filter(|h| **h).count() as f64 / hits.len() as f64,
                2,
            )
        })
    };
    let on_target = frac(&|p| on_target_at(s, p, ctx));
    let on_parcel = frac(&|p| on_parcel_at(s, p, ctx));

    let orbit = seg.orbit.and_then(|c| {
        let (la, lo) = s.origin?;
        let (lon, lat) = crate::naming::Proj::new(la, lo).lonlat(c.cx, c.cy);
        Some(OrbitFit {
            lat: round(lat, 6),
            lon: round(lon, 6),
            radius_m: round(c.r, 1),
            arc_deg: round(c.arc_deg, 0),
            aim_off_deg: c.aim_off_deg.map(|a| round(a, 0)),
        })
    });
    Shot {
        id: format!("{no}-{:02}", idx + 1),
        clip: clip.to_string(),
        no: no.to_string(),
        start_s: round(start_s, 1),
        end_s: round(end_s, 1),
        dur_s: round(end_s - start_s, 1),
        start_local: v[0]
            .local
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string()),
        kind: seg.kind,
        confidence: seg.confidence,
        height_m: height.map(|h| round(h, 1)),
        climb_m: climb,
        speed_ms: round(speed, 1),
        max_speed_ms: round(max_speed, 1),
        pitch_start: pitch.map(|p| round(p.0, 0)),
        pitch_end: pitch.map(|p| round(p.1, 0)),
        cam_heading: cam_heading.map(|h| round(h, 0)),
        turn_deg: turn.map(|t| round(t, 0)),
        smoothness: jitter.map(|j| round(smoothness_of(j), 2)),
        jitter_dps: jitter.map(|j| round(j, 2)),
        sun_elevation: sun.map(|x| round(x.elevation, 1)),
        sun_azimuth: sun.map(|x| round(x.azimuth, 0)),
        light: sun.map(|x| Light::from_elevation(x.elevation)),
        lit,
        on_target,
        on_parcel,
        sharpness: sharp(start_s, end_s).map(|x| round(x, 0)),
        orbit,
        sun_in_frame,
    }
}

/// All shots of one clip's series.
pub fn shots_of(
    s: &Series,
    clip: &str,
    no: &str,
    ctx: &Ctx,
    sharp: &dyn Fn(f64, f64) -> Option<f64>,
) -> Vec<Shot> {
    segment(s)
        .iter()
        .enumerate()
        .map(|(i, seg)| make_shot(s, seg, clip, no, i, ctx, sharp))
        .collect()
}

// ---------- reading a clip ----------

/// A clip read from disk: telemetry series and container facts.
pub struct LoadedClip {
    pub path: PathBuf,
    pub name: String,
    pub no: String,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub series: Series,
}

pub fn load_clip(path: &Path, logs: Option<&crate::pointing::LogLookup>) -> LoadedClip {
    let probe = crate::video::probe(path);
    let mut frames: Vec<crate::video::SrtFrame> = crate::video::srt_path(path)
        .and_then(|p| fs::read(p).ok())
        .map(|b| crate::video::parse_srt_frames(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    frames.sort_by_key(|f| f.start_ms);
    let series = series::build(&frames, probe.secs, logs);
    LoadedClip {
        path: path.to_path_buf(),
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        no: crate::grab::clip_no(path),
        size: fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        width: probe.width,
        height: probe.height,
        fps: probe.fps,
        series,
    }
}

// ---------- sharpness ----------

/// Where sharpness numbers come from for a clip.
pub enum Sharpener {
    /// Per-frame sharpness already in the Still Grabber's cache.
    Cached {
        per_frame: Vec<f32>,
        fps: f64,
    },
    /// Read a few frames with ffmpeg.
    Ffmpeg {
        ffmpeg: PathBuf,
        input: PathBuf,
        lut: Option<PathBuf>,
        w: u32,
        h: u32,
    },
    None,
}

impl Sharpener {
    /// For a clip: the cache if it has per-frame sharpness for this exact
    /// file, else ffmpeg on the proxy or the original, else nothing.
    pub fn for_clip(c: &LoadedClip, ffmpeg: Option<&Path>, lut: Option<&Path>) -> Sharpener {
        let flight = c.path.parent().unwrap_or(Path::new("."));
        let cache = crate::grab::CachePaths::new(&crate::grab::cache_dir(flight), &c.path);
        let meta = crate::grab::load_meta(&cache, &crate::grab::source_key(&c.path, lut));
        let fps = c.fps.filter(|f| *f > 1.0).unwrap_or(30.0);
        if !meta.sharp.is_empty() {
            return Sharpener::Cached {
                per_frame: meta.sharp,
                fps,
            };
        }
        let Some(ff) = ffmpeg else {
            return Sharpener::None;
        };
        let (input, lut) = if meta.proxy {
            (cache.proxy.clone(), None)
        } else {
            (c.path.clone(), lut.map(Path::to_path_buf))
        };
        let w = crate::grab::ffmpeg::SCORE_WIDTH;
        let h = match (c.width, c.height) {
            (Some(vw), Some(vh)) if vw > 0 => {
                (((w as f64 * vh as f64 / vw as f64).round() as u32).max(2) + 1) & !1
            }
            _ => 180,
        };
        Sharpener::Ffmpeg {
            ffmpeg: ff.to_path_buf(),
            input,
            lut,
            w,
            h,
        }
    }

    pub fn source(&self) -> &'static str {
        match self {
            Sharpener::Cached { .. } => "proxy",
            Sharpener::Ffmpeg { .. } => "ffmpeg",
            Sharpener::None => "none",
        }
    }

    /// Mean sharpness between two times.
    pub fn between(&self, a: f64, b: f64) -> Option<f64> {
        match self {
            Sharpener::Cached { per_frame, fps } => {
                let (i, j) = (
                    (a * fps).floor().max(0.0) as usize,
                    ((b * fps).ceil() as usize).min(per_frame.len()),
                );
                mean(per_frame.get(i..j)?.iter().map(|x| *x as f64))
            }
            Sharpener::Ffmpeg { .. } => {
                // Three frames inside the shot, away from its edges.
                let d = (b - a).max(0.0);
                let vals: Vec<f64> = [0.2, 0.5, 0.8]
                    .iter()
                    .filter_map(|k| self.at(a + d * k))
                    .collect();
                mean(vals.into_iter())
            }
            Sharpener::None => None,
        }
    }

    /// Sharpness of the frame at `t`.
    pub fn at(&self, t: f64) -> Option<f64> {
        match self {
            Sharpener::Cached { per_frame, fps } => per_frame
                .get((t * fps).round().max(0.0) as usize)
                .map(|x| *x as f64),
            Sharpener::Ffmpeg {
                ffmpeg,
                input,
                lut,
                w,
                h,
            } => {
                let mut args = crate::grab::ffmpeg::gray_args(input, Some(t), Some(1), *w, *h);
                if let Some(l) = lut
                    && let Some(i) = args.iter().position(|x| x == "-vf")
                {
                    args[i + 1] = format!("{},{}", crate::grab::ffmpeg::lut_filter(l), args[i + 1]);
                }
                let mut out = None;
                crate::grab::ffmpeg::read_gray(
                    ffmpeg,
                    &args,
                    *w,
                    *h,
                    &std::sync::atomic::AtomicBool::new(false),
                    |y| {
                        out = Some(crate::imaging::laplacian_variance(
                            y,
                            *w as usize,
                            *h as usize,
                        ));
                    },
                )
                .ok()?;
                out
            }
            Sharpener::None => None,
        }
    }
}

// ---------- a whole flight ----------

/// Options for indexing a flight.
pub struct IndexOpts<'a> {
    pub logs: Option<&'a crate::pointing::LogLookup>,
    pub aim: Option<&'a Aim<'a>>,
    pub target_label: Option<String>,
    pub utc_offset_min: i32,
    pub ffmpeg: Option<PathBuf>,
    /// The D-Log M LUT setting (for frames read from the original).
    pub lut: Option<PathBuf>,
    /// Skip reading frames (no sharpness).
    pub no_frames: bool,
}

/// The LUT to apply to a clip's frames, by its colour mode.
pub fn clip_lut(c: &LoadedClip, lut: Option<&Path>) -> Option<PathBuf> {
    match crate::stills::plan_color(
        c.series.color_md.as_deref(),
        lut.filter(|p| p.is_file()),
        false,
    ) {
        crate::stills::ColorPlan::Apply(p) => Some(p),
        _ => None,
    }
}

pub fn index_clip(c: &LoadedClip, o: &IndexOpts) -> (ClipShots, &'static str) {
    let ctx = Ctx {
        aim: o.aim,
        utc_offset_min: o.utc_offset_min,
        width: c.width,
        height: c.height,
    };
    let lut = clip_lut(c, o.lut.as_deref());
    let sharp = if o.no_frames {
        Sharpener::None
    } else {
        Sharpener::for_clip(c, o.ffmpeg.as_deref(), lut.as_deref())
    };
    let shots = shots_of(&c.series, &c.name, &c.no, &ctx, &|a, b| sharp.between(a, b));
    (
        ClipShots {
            clip: c.name.clone(),
            no: c.no.clone(),
            secs: round(c.series.secs, 1),
            size: c.size,
            has_gps: c.series.has_gps,
            from_log: c.series.from_log,
            shots,
        },
        sharp.source(),
    )
}

/// Index every clip of a flight folder.
pub fn index_flight(flight: &Path, o: &IndexOpts, progress: &dyn Fn(&str)) -> ShotIndex {
    let clips = crate::grab::find_clips(flight);
    let mut out = Vec::new();
    let mut from = "none";
    for p in &clips {
        progress(&p.file_name().unwrap_or_default().to_string_lossy());
        let c = load_clip(p, o.logs);
        let (cs, src) = index_clip(&c, o);
        if src != "none" {
            from = src;
        }
        out.push(cs);
    }
    ShotIndex {
        schema: SCHEMA.into(),
        version: VERSION,
        flight: flight
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        generated: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        utc_offset_min: o.utc_offset_min,
        target: o.target_label.clone(),
        sharpness_from: from.into(),
        clips: out,
    }
}

// ---------- printing ----------

pub fn clock(t: f64) -> String {
    let t = t.max(0.0);
    format!("{}:{:04.1}", (t / 60.0).floor() as u64, t % 60.0)
}

pub fn ft(m: f64) -> f64 {
    m * 3.28084
}

pub fn mph(ms: f64) -> f64 {
    ms * 2.236_94
}

fn pct(v: Option<f64>) -> String {
    v.map(|x| format!("{:.0}%", x * 100.0))
        .unwrap_or_else(|| "-".into())
}

/// The compact table `shots` prints.
pub fn table(shots: &[&Shot]) -> String {
    let mut t = format!(
        "{:<8} {:>7} {:>6}  {:<10} {:>4} {:>7} {:>6} {:>6}  {:<12} {:<9} {:>6} {:>6} {:>5}\n",
        "shot",
        "start",
        "dur",
        "move",
        "conf",
        "height",
        "speed",
        "smooth",
        "light",
        "sun",
        "target",
        "parcel",
        "sharp"
    );
    for s in shots {
        t += &format!(
            "{:<8} {:>7} {:>5.1}s  {:<10} {:>4.2} {:>7} {:>6} {:>6}  {:<12} {:<9} {:>6} {:>6} {:>5}\n",
            s.id,
            clock(s.start_s),
            s.dur_s,
            s.kind.label(),
            s.confidence,
            s.height_m
                .map(|h| format!("{:.0} ft", ft(h)))
                .unwrap_or_else(|| "-".into()),
            format!("{:.0} mph", mph(s.speed_ms)),
            s.smoothness
                .map(|x| format!("{x:.2}"))
                .unwrap_or_else(|| "-".into()),
            s.light.map(|l| l.label()).unwrap_or("-"),
            if s.faces_sun() {
                "sun!"
            } else {
                s.lit.map(|l| l.label()).unwrap_or("-")
            },
            pct(s.on_target),
            pct(s.on_parcel),
            s.sharpness
                .map(|x| format!("{x:.0}"))
                .unwrap_or_else(|| "-".into()),
        );
    }
    t
}

/// A one-line summary: "23 shots in 6 clips: 4 orbit, 3 reveal, …".
pub fn summary(i: &ShotIndex) -> String {
    let mut counts: std::collections::BTreeMap<Move, usize> = Default::default();
    for s in i.shots() {
        *counts.entry(s.kind).or_default() += 1;
    }
    let n: usize = counts.values().sum();
    let mut parts: Vec<(Move, usize)> = counts.into_iter().collect();
    parts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let list: Vec<String> = parts
        .iter()
        .map(|(m, c)| format!("{c} {}", m.label()))
        .collect();
    let pl = |k: usize, one: &str, many: &str| format!("{k} {}", if k == 1 { one } else { many });
    format!(
        "{} in {}: {}",
        pl(n, "shot", "shots"),
        pl(i.clips.len(), "clip", "clips"),
        list.join(", ")
    )
}

#[cfg(test)]
pub(crate) mod synth {
    //! Made-up clips: an SRT and a 10 Hz flight log from a function of time.
    use super::*;
    use crate::pointing::{LogLookup, LogTrack};

    /// Fictional origin near the example parcel.
    pub const ORIGIN: (f64, f64) = (31.91, -110.01);

    #[derive(Debug, Clone, Copy)]
    pub struct State {
        /// Metres east and north of the origin.
        pub x: f64,
        pub y: f64,
        pub alt: f64,
        pub pitch: f64,
        /// Camera heading.
        pub yaw: f64,
    }

    pub fn st(x: f64, y: f64, alt: f64, pitch: f64, yaw: f64) -> State {
        State {
            x,
            y,
            alt,
            pitch,
            yaw,
        }
    }

    fn ll(x: f64, y: f64) -> (f64, f64) {
        let (lon, lat) = crate::naming::Proj::new(ORIGIN.0, ORIGIN.1).lonlat(x, y);
        (lat, lon)
    }

    fn ts(ms: u64) -> String {
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    }

    /// `secs` of footage at 30 fps starting 2026-11-28 `clock` local (UTC-7).
    pub fn srt_and_log(secs: f64, clock: &str, f: &dyn Fn(f64) -> State) -> (String, String) {
        let start = chrono::NaiveDateTime::parse_from_str(
            &format!("2026-11-28 {clock}"),
            "%Y-%m-%d %H:%M:%S",
        )
        .unwrap();
        let mut srt = String::new();
        let frames = (secs * 30.0).round() as u64;
        for k in 0..frames {
            let (a, b) = (k * 1000 / 30, (k + 1) * 1000 / 30);
            let s = f(a as f64 / 1000.0);
            let (lat, lon) = ll(s.x, s.y);
            let t = start + chrono::Duration::milliseconds(a as i64);
            srt += &format!(
                "{}\n{} --> {}\n<font size=\"28\">FrameCnt: {}, DiffTime: 33ms\n{}\n[iso: 100] [shutter: 1/500.0] [fnum: 2.8] [ev: 0] [color_md: default] [focal_len: 24.00] [latitude: {lat:.7}] [longitude: {lon:.7}] [rel_alt: {:.3} abs_alt: {:.3}] </font>\n\n",
                k + 1,
                ts(a),
                ts(b),
                k + 1,
                t.format("%Y-%m-%d %H:%M:%S%.3f"),
                s.alt,
                s.alt + 1400.0
            );
        }
        let utc0 = (start + chrono::Duration::minutes(420))
            .and_utc()
            .timestamp() as f64;
        let mut csv = String::from(
            "t_s,lat,lon,height_m,h_speed_ms,battery_pct,photo,video,warning,rth,utc,gimbal_pitch,gimbal_yaw,heading\n",
        );
        let n = (secs * 10.0).round() as usize;
        for i in 0..=n + 5 {
            let t = i as f64 / 10.0;
            let s = f(t);
            let (a, b) = (f((t - 0.05).max(0.0)), f(t + 0.05));
            let sp = (b.x - a.x).hypot(b.y - a.y) / (if t >= 0.05 { 0.1 } else { 0.05 + t });
            let (lat, lon) = ll(s.x, s.y);
            csv += &format!(
                "{t:.1},{lat:.7},{lon:.7},{:.2},{sp:.2},90,0,1,0,0,{:.2},{:.2},{:.2},{:.2}\n",
                s.alt,
                utc0 + t,
                s.pitch,
                s.yaw.rem_euclid(360.0),
                s.yaw.rem_euclid(360.0)
            );
        }
        (srt, csv)
    }

    pub fn logs(csv: &str) -> LogLookup {
        LogLookup::from_tracks(vec![LogTrack::from_csv(csv).unwrap()], -420)
    }

    /// The series of a made-up clip.
    pub fn series(secs: f64, f: &dyn Fn(f64) -> State) -> Series {
        let (srt, csv) = srt_and_log(secs, "15:41:30", f);
        let frames = crate::video::parse_srt_frames(&srt);
        series::build(&frames, Some(secs), Some(&logs(&csv)))
    }

    /// A tiny deterministic noise source, -1..1.
    pub fn noise(seed: u64) -> f64 {
        let mut x = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51afd7ed558ccd);
        x ^= x >> 33;
        (x % 20001) as f64 / 10000.0 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::synth::*;
    use super::*;

    fn one(secs: f64, f: &dyn Fn(f64) -> State) -> (Move, Vec<Segment>, Series) {
        let s = series(secs, f);
        let segs = segment(&s);
        let k = segs.iter().max_by_key(|g| g.end - g.start).unwrap().kind;
        (k, segs, s)
    }

    #[test]
    fn hover_pan_and_climb() {
        let (k, segs, _) = one(15.0, &|_| st(0.0, 0.0, 40.0, -20.0, 90.0));
        assert_eq!(k, Move::Hover, "{segs:?}");
        assert_eq!(segs.len(), 1);
        let (k, segs, _) = one(15.0, &|t| st(0.0, 0.0, 40.0, -20.0, 10.0 * t));
        assert_eq!(k, Move::Pan, "{segs:?}");
        let (k, segs, _) = one(15.0, &|t| st(0.0, 0.0, 20.0 + 2.0 * t, -20.0, 0.0));
        assert_eq!(k, Move::Climb, "{segs:?}");
        let (k, _, _) = one(15.0, &|t| st(0.0, 0.0, 60.0 - 2.0 * t, -20.0, 0.0));
        assert_eq!(k, Move::Descend);
    }

    #[test]
    fn orbit_reveal_pullback_topdown_transit() {
        // Orbit: 60 m radius around the origin, 6°/s, camera on the centre.
        let orbit = |t: f64| {
            let a = (6.0 * t).to_radians();
            st(
                60.0 * a.sin(),
                60.0 * a.cos(),
                40.0,
                -25.0,
                (6.0 * t + 180.0).rem_euclid(360.0),
            )
        };
        let (k, segs, s) = one(20.0, &orbit);
        assert_eq!(k, Move::Orbit, "{segs:?}");
        let c = segs
            .iter()
            .find(|g| g.kind == Move::Orbit)
            .unwrap()
            .orbit
            .unwrap();
        assert!((c.r - 60.0).abs() < 2.0, "{c:?}");
        assert!(c.arc_deg > 90.0, "{c:?}");
        // the fitted centre is the origin
        let ctx = Ctx {
            aim: None,
            utc_offset_min: -420,
            width: None,
            height: None,
        };
        let shot = make_shot(
            &s,
            segs.iter().find(|g| g.kind == Move::Orbit).unwrap(),
            "c.MP4",
            "0001",
            0,
            &ctx,
            &|_, _| None,
        );
        let o = shot.orbit.clone().unwrap();
        assert!(
            (o.lat - ORIGIN.0).abs() < 2e-5 && (o.lon - ORIGIN.1).abs() < 2e-5,
            "{o:?}"
        );
        assert!(shot.confidence > 0.6, "{shot:?}");

        // Reveal: forward north at 4 m/s, tilting up from -60° to -5°.
        let (k, segs, _) = one(20.0, &|t| st(0.0, 4.0 * t, 30.0, -60.0 + 2.75 * t, 0.0));
        assert_eq!(k, Move::Reveal, "{segs:?}");
        // Pull-back: backwards (south, camera north) and climbing.
        let (k, segs, _) = one(20.0, &|t| st(0.0, -3.0 * t, 10.0 + 1.0 * t, -30.0, 0.0));
        assert_eq!(k, Move::PullBack, "{segs:?}");
        // Top-down pass: straight down, flying east.
        let (k, segs, _) = one(20.0, &|t| st(5.0 * t, 0.0, 60.0, -90.0, 90.0));
        assert_eq!(k, Move::TopDown, "{segs:?}");
        // Transit: straight and level, camera ahead.
        let (k, segs, _) = one(20.0, &|t| st(0.0, 8.0 * t, 50.0, -10.0, 0.0));
        assert_eq!(k, Move::Transit, "{segs:?}");
        assert_eq!(segs.len(), 1);
        // Flying a curve with the camera looking ahead is not an orbit.
        let curve = |t: f64| {
            let a = (6.0 * t).to_radians();
            st(
                60.0 * a.sin(),
                60.0 * a.cos(),
                40.0,
                -10.0,
                (6.0 * t + 90.0).rem_euclid(360.0),
            )
        };
        let (k, segs, _) = one(20.0, &curve);
        assert_eq!(k, Move::Transit, "{segs:?}");
    }

    #[test]
    fn a_flight_is_cut_at_the_moves() {
        // take off to 20 m (10 s), fly north 10 s, orbit 20 s, hover 6 s, land.
        let f = |t: f64| -> State {
            if t < 10.0 {
                st(0.0, 0.0, 2.0 * t, -10.0, 0.0)
            } else if t < 20.0 {
                st(0.0, 6.0 * (t - 10.0), 20.0, -10.0, 0.0)
            } else if t < 40.0 {
                // orbit around (0, 60 + 60) entering heading east
                let a = (6.0 * (t - 20.0)).to_radians();
                let (cx, cy) = (60.0, 60.0);
                st(
                    cx - 60.0 * a.cos(),
                    cy + 60.0 * a.sin(),
                    20.0,
                    -25.0,
                    (90.0 + 6.0 * (t - 20.0)).rem_euclid(360.0),
                )
            } else if t < 46.0 {
                let a = (6.0 * 20.0f64).to_radians();
                st(
                    60.0 - 60.0 * a.cos(),
                    60.0 + 60.0 * a.sin(),
                    20.0,
                    -25.0,
                    210.0,
                )
            } else {
                let a = (6.0 * 20.0f64).to_radians();
                st(
                    60.0 - 60.0 * a.cos(),
                    60.0 + 60.0 * a.sin(),
                    (20.0 - 3.0 * (t - 46.0)).max(0.0),
                    -25.0,
                    210.0,
                )
            }
        };
        let s = series(56.0, &f);
        let segs = segment(&s);
        let k: Vec<Move> = segs.iter().map(|g| g.kind).collect();
        assert_eq!(k.first(), Some(&Move::Takeoff), "{k:?}");
        assert_eq!(k.last(), Some(&Move::Landing), "{k:?}");
        let orbit = segs
            .iter()
            .find(|g| g.kind == Move::Orbit)
            .unwrap_or_else(|| panic!("{segs:?}"));
        let (a, b) = (orbit.start as f64 / HZ, orbit.end as f64 / HZ);
        assert!(
            (a - 20.0).abs() < 2.0 && (b - 40.0).abs() < 2.0,
            "orbit {a}..{b} {k:?}"
        );
        assert!(
            k.contains(&Move::Transit) && k.contains(&Move::Hover),
            "{k:?}"
        );
        // no shot shorter than the minimum, except take-off/landing
        for g in &segs {
            assert!(
                g.kind.is_ground() || (g.end - g.start) as f64 >= MIN_SHOT_S * HZ,
                "{g:?}"
            );
        }
        // the shots tile the clip
        assert_eq!(segs[0].start, 0);
        assert_eq!(segs.last().unwrap().end, s.samples.len());
        assert!(segs.windows(2).all(|w| w[0].end == w[1].start));
    }

    #[test]
    fn smoothness_drops_with_a_jerky_camera() {
        let clean = series(20.0, &|t| st(0.0, 5.0 * t, 40.0, -20.0, 0.0));
        let jerky = series(20.0, &|t| {
            st(
                0.0,
                5.0 * t,
                40.0,
                -20.0 + 1.5 * noise((t * 10.0) as u64 + 7),
                4.0 * noise((t * 10.0) as u64),
            )
        });
        let ctx = Ctx {
            aim: None,
            utc_offset_min: -420,
            width: None,
            height: None,
        };
        let a = shots_of(&clean, "a", "0001", &ctx, &|_, _| None);
        let b = shots_of(&jerky, "b", "0002", &ctx, &|_, _| None);
        let (sa, sb) = (a[0].smoothness.unwrap(), b[0].smoothness.unwrap());
        assert!(sa > 0.95, "{sa}");
        assert!(sb < 0.5, "{sb}");
        assert!(smoothness_of(0.0) == 1.0 && smoothness_of(5.0) < 0.4);
        // One snap at a cut point does not make a steady shot shaky.
        let snap = series(20.0, &|t| {
            st(0.0, 5.0 * t, 40.0, -20.0, if t < 10.0 { 0.0 } else { 30.0 })
        });
        let one = Segment {
            start: 0,
            end: snap.samples.len(),
            kind: Move::Transit,
            confidence: 1.0,
            orbit: None,
        };
        let sh = make_shot(&snap, &one, "c", "0003", 0, &ctx, &|_, _| None);
        assert!(sh.smoothness.unwrap() > 0.8, "{sh:?}");
    }

    #[test]
    fn sun_in_frame_from_heading_and_pitch() {
        let ctx = Ctx {
            aim: None,
            utc_offset_min: -420,
            width: None,
            height: None,
        };
        // 22:41 UTC: sun in the south-west, ~16 deg up. Camera looking at it, nearly level.
        let into = shots_of(
            &series(12.0, &|_| st(60.0, 60.0, 40.0, -5.0, 225.0)),
            "a",
            "0001",
            &ctx,
            &|_, _| None,
        );
        assert!(
            into[0].sun_in_frame.unwrap() > 0.9 && into[0].faces_sun(),
            "{:?}",
            into[0]
        );
        assert!(table(&[&into[0]]).contains("sun!"));
        // same heading but tilted well down: the sun is above the frame
        let down = shots_of(
            &series(12.0, &|_| st(60.0, 60.0, 40.0, -50.0, 225.0)),
            "a",
            "0002",
            &ctx,
            &|_, _| None,
        );
        assert_eq!(down[0].sun_in_frame, Some(0.0));
        assert!(!table(&[&down[0]]).contains("sun!"));
        // looking away from the sun
        let away = shots_of(
            &series(12.0, &|_| st(60.0, 60.0, 40.0, -5.0, 45.0)),
            "a",
            "0003",
            &ctx,
            &|_, _| None,
        );
        assert_eq!(away[0].sun_in_frame, Some(0.0));
    }

    #[test]
    fn shot_numbers_sun_light_and_target() {
        use crate::naming::Site;
        use crate::target::{Aim, Choices};
        // Late afternoon in November, camera facing the low south-west sun,
        // the example parcel 80 m to the south-west.
        let s = series(12.0, &|_| st(60.0, 60.0, 40.0, -20.0, 225.0));
        let ring = vec![vec![
            (-110.0102, 31.9098),
            (-110.0098, 31.9098),
            (-110.0098, 31.9102),
            (-110.0102, 31.9102),
            (-110.0102, 31.9098),
        ]];
        let site = Site::new(&ring).unwrap();
        let aim = Aim::for_flight(&Choices::default(), Some(&site)).unwrap();
        let ctx = Ctx {
            aim: Some(&aim),
            utc_offset_min: -420,
            width: Some(3840),
            height: Some(2160),
        };
        let shots = shots_of(
            &s,
            "DJI_20261128154130_0001_D.MP4",
            "0001",
            &ctx,
            &|a, b| Some(100.0 + a + b),
        );
        assert_eq!(shots.len(), 1);
        let sh = &shots[0];
        assert_eq!(sh.id, "0001-01");
        assert_eq!(sh.kind, Move::Hover);
        assert_eq!(sh.start_local.as_deref(), Some("2026-11-28 15:41:30"));
        assert!((ft(sh.height_m.unwrap()) - 131.0).abs() < 1.0, "{sh:?}");
        assert!(sh.speed_ms < 0.3, "{sh:?}");
        // 22:41 UTC: sun ~16° up in the south-west -> daylight, backlit
        let el = sh.sun_elevation.unwrap();
        assert!(el > 10.0 && el < 25.0, "{sh:?}");
        assert_eq!(sh.light, Some(Light::Daylight));
        assert_eq!(sh.lit, Some(Lit::Backlit));
        assert_eq!(sh.on_parcel, Some(1.0), "{sh:?}");
        assert!(sh.on_target.unwrap() > 0.9, "{sh:?}");
        assert_eq!(sh.sharpness, Some(112.0));
        // Same spot facing away: front-lit, parcel behind the camera.
        let s = series(12.0, &|_| st(60.0, 60.0, 40.0, -20.0, 45.0));
        let sh = &shots_of(&s, "x", "0002", &ctx, &|_, _| None)[0];
        assert_eq!(sh.lit, Some(Lit::FrontLit));
        assert_eq!(sh.on_parcel, Some(0.0));
        assert_eq!(sh.on_target, Some(0.0));
        assert_eq!(sh.sharpness, None);
    }

    #[test]
    fn circle_fit() {
        let pts: Vec<(f64, f64)> = (0..50)
            .map(|i| (i as f64 * 0.05f64).sin_cos())
            .map(|(s, c)| (10.0 + 25.0 * s, -5.0 + 25.0 * c))
            .collect();
        let (cx, cy, r, rms) = fit_circle(&pts).unwrap();
        assert!(
            (cx - 10.0).abs() < 1e-6
                && (cy + 5.0).abs() < 1e-6
                && (r - 25.0).abs() < 1e-6
                && rms < 1e-6
        );
        assert!(fit_circle(&[(0.0, 0.0), (1.0, 1.0), (2.0, 2.0)]).is_none());
        assert!(fit_circle(&[(0.0, 0.0)]).is_none());
    }

    #[test]
    fn json_round_trip_and_staleness() {
        let s = series(20.0, &|t| st(0.0, 4.0 * t, 30.0, -60.0 + 2.75 * t, 0.0));
        let ctx = Ctx {
            aim: None,
            utc_offset_min: -420,
            width: None,
            height: None,
        };
        let shots = shots_of(
            &s,
            "DJI_20261128154130_0001_D.MP4",
            "0001",
            &ctx,
            &|_, _| None,
        );
        let d = tempfile::tempdir().unwrap();
        let clip = d.path().join("DJI_20261128154130_0001_D.MP4");
        fs::write(&clip, b"0123456789").unwrap();
        let idx = ShotIndex {
            schema: SCHEMA.into(),
            version: VERSION,
            flight: "Flight-1_1541".into(),
            generated: "2026-11-28 16:00:00".into(),
            utc_offset_min: -420,
            target: None,
            sharpness_from: "none".into(),
            clips: vec![ClipShots {
                clip: "DJI_20261128154130_0001_D.MP4".into(),
                no: "0001".into(),
                secs: 20.0,
                size: 10,
                has_gps: true,
                from_log: true,
                shots,
            }],
        };
        let p = idx.save(d.path()).unwrap();
        assert!(p.ends_with(".dji-offload/shots.json"));
        let back = ShotIndex::load(d.path()).unwrap();
        assert_eq!(back, idx);
        let text = fs::read_to_string(&p).unwrap();
        assert!(
            text.contains("\"move\": \"reveal\"")
                && text.contains("\"schema\": \"dji-offload/shots\""),
            "{text}"
        );
        assert!(!text.to_lowercase().contains("mavic") && !text.contains("DJI Mini"));
        assert!(back.is_current(std::slice::from_ref(&clip)));
        fs::write(&clip, b"changed size").unwrap();
        assert!(!back.is_current(std::slice::from_ref(&clip)));
        // an older version still reads (new fields default to unknown); a newer one does not
        fs::write(&p, text.replace("\"version\": 2", "\"version\": 1")).unwrap();
        assert_eq!(
            ShotIndex::load(d.path())
                .unwrap()
                .shots()
                .next()
                .unwrap()
                .sun_in_frame,
            back.shots().next().unwrap().sun_in_frame
        );
        fs::write(&p, text.replace("\"version\": 2", "\"version\": 99")).unwrap();
        assert!(ShotIndex::load(d.path()).is_none());
        // the table and summary
        let t = table(&back.shots().collect::<Vec<_>>());
        assert!(
            t.contains("0001-01") && t.contains("reveal") && t.contains("98 ft"),
            "{t}"
        );
        assert!(
            summary(&back).starts_with("1 shot in 1 clip: 1 reveal"),
            "{}",
            summary(&back)
        );
    }

    #[test]
    fn moves_parse_and_label() {
        for m in ALL_MOVES {
            assert_eq!(Move::parse(m.label()), Some(m));
        }
        assert_eq!(Move::parse("dronie"), Some(Move::PullBack));
        assert_eq!(Move::parse("Top-Down"), Some(Move::TopDown));
        assert_eq!(Move::parse("orbits"), Some(Move::Orbit));
        assert_eq!(Move::parse("reveals"), Some(Move::Reveal));
        assert_eq!(Move::parse("banana"), None);
        assert_eq!(clock(75.25), "1:15.2");
        assert_eq!(clock(5.0), "0:05.0");
    }
}
