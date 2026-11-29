//! `dji-offload see CLIP|FLIGHT`: a clip boiled down to one picture an AI
//! (or a person) can read in a single look.
//!
//! - a 6 x 4 contact sheet of frames picked at shot boundaries and where
//!   the view changes most (not every N seconds), each with a tiny caption:
//!   timecode, height, speed, heading, gimbal pitch, sharpness, move;
//! - strips under it over time: speed, gimbal pitch, jitter, on-parcel, and
//!   the shots colour-coded by move.
//!
//! `see FLIGHT` writes one sheet per clip plus an overview with one row
//! per clip. Every image gets a `.see.json` sidecar with the same numbers.
//! Frames come from the Still Grabber's proxy when there is one, else the
//! original with the D-Log M LUT; without ffmpeg the frames are left grey
//! and the telemetry strips are still drawn. Layout is plain Rust on an
//! `RgbImage`, so it is tested without ffmpeg.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use image::{Rgb, RgbImage, imageops};
use serde::{Deserialize, Serialize};

use crate::imaging::{draw_text, text_width};
use crate::shots::series::{HZ, Series};
use crate::shots::{self, Ctx, LoadedClip, Move, Shot, clock, ft, mph};

/// Width of every image written.
pub const WIDTH: u32 = 1600;
pub const COLS: u32 = 6;
pub const ROWS: u32 = 4;
pub const FRAMES: usize = (COLS * ROWS) as usize;
const GAP: u32 = 4;
const HEADER_H: u32 = 30;
const LABEL_W: u32 = 132;
const STRIP_H: u32 = 40;
const PARCEL_H: u32 = 18;
const SHOTS_H: u32 = 28;
const TICKS_H: u32 = 14;
const CAPTION_PX: f32 = 12.0;
/// Frames per row in the flight overview.
const OVERVIEW_THUMBS: usize = 8;
const OVERVIEW_LABEL_W: u32 = 150;

const BG: [u8; 3] = [16, 16, 16];
const PANEL: [u8; 3] = [30, 30, 30];
const TEXT: [u8; 3] = [235, 235, 235];
const DIM: [u8; 3] = [150, 150, 150];

/// Colour of each move on the sheet.
pub fn move_color(m: Move) -> [u8; 3] {
    match m {
        Move::Takeoff | Move::Landing => [110, 110, 110],
        Move::Transit => [80, 120, 170],
        Move::Hover => [150, 150, 90],
        Move::Orbit => [230, 160, 40],
        Move::Reveal => [80, 200, 120],
        Move::PullBack => [200, 90, 200],
        Move::TopDown => [60, 190, 210],
        Move::Pan => [220, 110, 90],
        Move::Climb => [170, 210, 80],
        Move::Descend => [140, 120, 210],
    }
}

// ---------- what goes on a sheet ----------

/// One frame on the contact sheet and its caption numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pick {
    /// 1-based position on the sheet.
    pub index: usize,
    pub t: f64,
    pub timecode: String,
    pub height_ft: Option<f64>,
    pub speed_mph: Option<f64>,
    /// Camera heading, degrees.
    pub heading: Option<f64>,
    pub pitch: Option<f64>,
    #[serde(rename = "move")]
    pub kind: Option<Move>,
    pub shot: Option<String>,
    /// Laplacian variance of the frame at 320 px.
    pub sharpness: Option<f64>,
}

impl Pick {
    pub fn caption(&self) -> (String, String) {
        let l1 = format!(
            "#{} {}  {}",
            self.index,
            self.timecode,
            self.kind
                .map(|m| m.label().to_uppercase())
                .unwrap_or_default()
        );
        let mut parts = Vec::new();
        if let Some(h) = self.height_ft {
            parts.push(format!("{h:.0}ft"));
        }
        if let Some(s) = self.speed_mph {
            parts.push(format!("{s:.0}mph"));
        }
        if let Some(h) = self.heading {
            parts.push(format!("H{h:03.0}"));
        }
        if let Some(p) = self.pitch {
            parts.push(format!("P{p:.0}"));
        }
        if let Some(s) = self.sharpness {
            parts.push(format!("S{s:.0}"));
        }
        (l1, parts.join(" "))
    }
}

/// The strips under the sheet, sampled twice a second.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Strips {
    pub t: Vec<f64>,
    pub speed_mph: Vec<Option<f64>>,
    pub pitch: Vec<Option<f64>>,
    /// Camera turn/tilt wobble, °/s.
    pub jitter: Vec<Option<f64>>,
    pub on_parcel: Vec<Option<bool>>,
}

/// One clip's sheet: also the `.see.json` sidecar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
    pub schema: String,
    pub version: u32,
    pub clip: String,
    pub no: String,
    pub secs: f64,
    pub start_local: Option<String>,
    /// `proxy`, `original`, `original + LUT` or `none`.
    pub frames_from: String,
    pub picks: Vec<Pick>,
    pub shots: Vec<Shot>,
    pub strips: Strips,
}

pub const SEE_SCHEMA: &str = "dji-offload/see";
pub const SEE_VERSION: u32 = 1;

/// How fast the view changes at each sample, degrees/s: camera turn and
/// tilt plus how fast the ground slides by (speed over height).
pub fn view_change(s: &Series) -> Vec<f64> {
    s.samples
        .iter()
        .map(|p| {
            let h = p.alt.unwrap_or(30.0).abs().max(10.0);
            let flow = (p.speed.hypot(p.vspeed) / h).to_degrees();
            p.yaw_rate.unwrap_or(0.0).abs() + p.pitch_rate.unwrap_or(0.0).abs() + flow + 0.5
        })
        .collect()
}

/// Times (seconds) of up to `n` frames: one at the start of each shot
/// (longest shots first when there are too many), the rest spread evenly
/// over the accumulated view change, so busy stretches get more frames.
pub fn pick_times(secs: f64, shots: &[Shot], change: &[f64], n: usize) -> Vec<f64> {
    if secs <= 0.0 || n == 0 {
        return Vec::new();
    }
    let min_gap = (secs / (2.0 * n as f64)).min(0.5);
    let mut picks: Vec<f64> = Vec::new();
    let add = |picks: &mut Vec<f64>, t: f64| {
        let t = t.clamp(0.0, (secs - 0.05).max(0.0));
        if picks.iter().all(|p| (p - t).abs() >= min_gap) {
            picks.push(t);
            true
        } else {
            false
        }
    };
    let mut starts: Vec<&Shot> = shots.iter().filter(|s| !s.kind.is_ground()).collect();
    starts.sort_by(|a, b| b.dur_s.total_cmp(&a.dur_s));
    for s in starts.iter().take(n.div_ceil(2).max(1)) {
        add(&mut picks, s.start_s + (0.5f64).min(s.dur_s / 2.0));
    }
    // The rest by accumulated change.
    let mut cum = vec![0.0];
    for c in change {
        cum.push(cum.last().unwrap() + c.max(0.0));
    }
    let total = *cum.last().unwrap();
    let want = n.saturating_sub(picks.len());
    if want > 0 && total > 0.0 {
        // More slots than needed when some land too close to others.
        let mut k = want;
        loop {
            let mut trial = picks.clone();
            for j in 0..k {
                if trial.len() >= n {
                    break;
                }
                let target = total * (j as f64 + 0.5) / k as f64;
                let i = cum.partition_point(|c| *c < target).saturating_sub(1);
                add(&mut trial, i as f64 / HZ);
            }
            if trial.len() >= n || k >= 4 * n {
                picks = trial;
                break;
            }
            k += 1;
        }
    }
    // Still short (a very short clip): even spacing.
    for j in 0..4 * n {
        if picks.len() >= n {
            break;
        }
        add(&mut picks, secs * (j as f64 + 0.5) / (4 * n) as f64);
    }
    picks.truncate(n);
    picks.sort_by(f64::total_cmp);
    picks
}

/// The shot covering `t`.
pub fn shot_at(shots: &[Shot], t: f64) -> Option<&Shot> {
    shots
        .iter()
        .find(|s| t >= s.start_s && t < s.end_s)
        .or_else(|| shots.last().filter(|s| t >= s.start_s))
}

/// Build the sheet data for a clip (no frames yet).
pub fn sheet_for(c: &LoadedClip, shots: &[Shot], ctx: &Ctx) -> Sheet {
    let s = &c.series;
    let times = pick_times(s.secs, shots, &view_change(s), FRAMES);
    let picks = times
        .iter()
        .enumerate()
        .map(|(i, &t)| {
            let p = s.at(t);
            let sh = shot_at(shots, t);
            Pick {
                index: i + 1,
                t: shots::round(t, 2),
                timecode: clock(t),
                height_ft: p.and_then(|p| p.alt).map(|a| shots::round(ft(a), 0)),
                speed_mph: p
                    .filter(|_| s.has_gps)
                    .map(|p| shots::round(mph(p.speed), 0)),
                heading: p
                    .and_then(|p| p.cam_yaw)
                    .map(|h| shots::round(h.rem_euclid(360.0), 0)),
                pitch: p.and_then(|p| p.pitch).map(|x| shots::round(x, 0)),
                kind: sh.map(|x| x.kind),
                shot: sh.map(|x| x.id.clone()),
                sharpness: None,
            }
        })
        .collect();
    let step = (HZ / 2.0) as usize;
    let mut strips = Strips::default();
    for p in s.samples.iter().step_by(step.max(1)) {
        strips.t.push(shots::round(p.t, 1));
        strips
            .speed_mph
            .push(s.has_gps.then(|| shots::round(mph(p.speed), 1)));
        strips.pitch.push(p.pitch.map(|x| shots::round(x, 1)));
        strips.jitter.push(p.jitter.map(|x| shots::round(x, 2)));
        strips.on_parcel.push(shots::on_parcel_at(s, p, ctx));
    }
    Sheet {
        schema: SEE_SCHEMA.into(),
        version: SEE_VERSION,
        clip: c.name.clone(),
        no: c.no.clone(),
        secs: shots::round(s.secs, 1),
        start_local: s
            .samples
            .iter()
            .find_map(|p| p.local)
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string()),
        frames_from: "none".into(),
        picks,
        shots: shots.to_vec(),
        strips,
    }
}

// ---------- drawing ----------

fn fill(img: &mut RgbImage, x: i64, y: i64, w: i64, h: i64, c: [u8; 3]) {
    let (iw, ih) = (img.width() as i64, img.height() as i64);
    for yy in y.max(0)..(y + h).min(ih) {
        for xx in x.max(0)..(x + w).min(iw) {
            img.put_pixel(xx as u32, yy as u32, Rgb(c));
        }
    }
}

fn shade(img: &mut RgbImage, x: i64, y: i64, w: i64, h: i64, a: f32) {
    let (iw, ih) = (img.width() as i64, img.height() as i64);
    for yy in y.max(0)..(y + h).min(ih) {
        for xx in x.max(0)..(x + w).min(iw) {
            let p = img.get_pixel_mut(xx as u32, yy as u32);
            for ch in p.0.iter_mut() {
                *ch = (*ch as f32 * (1.0 - a)).round() as u8;
            }
        }
    }
}

/// A 2 px polyline through points (gaps where a point is missing).
fn polyline(img: &mut RgbImage, pts: &[Option<(f64, f64)>], c: [u8; 3]) {
    let mut prev: Option<(f64, f64)> = None;
    for p in pts {
        match (prev, p) {
            (Some(a), Some(b)) => {
                let steps = ((b.0 - a.0).abs().max((b.1 - a.1).abs()).ceil() as usize).max(1);
                for k in 0..=steps {
                    let w = k as f64 / steps as f64;
                    let (x, y) = (a.0 + (b.0 - a.0) * w, a.1 + (b.1 - a.1) * w);
                    fill(img, x.round() as i64, y.round() as i64 - 1, 1, 2, c);
                }
            }
            (None, Some(b)) => fill(img, b.0.round() as i64, b.1.round() as i64 - 1, 1, 2, c),
            _ => {}
        }
        prev = *p;
    }
}

/// Scale `frame` to cover `w` x `h` (cropping the overflow).
fn cover(frame: &RgbImage, w: u32, h: u32) -> RgbImage {
    let (fw, fh) = frame.dimensions();
    if fw == 0 || fh == 0 {
        return RgbImage::from_pixel(w, h, Rgb(PANEL));
    }
    let k = (w as f64 / fw as f64).max(h as f64 / fh as f64);
    let (sw, sh) = (
        ((fw as f64 * k).round() as u32).max(w),
        ((fh as f64 * k).round() as u32).max(h),
    );
    let scaled = imageops::resize(frame, sw, sh, imageops::FilterType::Triangle);
    imageops::crop_imm(&scaled, (sw - w) / 2, (sh - h) / 2, w, h).to_image()
}

pub fn cell_size() -> (u32, u32) {
    let w = (WIDTH - GAP * (COLS + 1)) / COLS;
    (w, w * 9 / 16)
}

/// Where the timeline runs, in x pixels.
fn plot_span() -> (f64, f64) {
    ((LABEL_W + GAP) as f64, (WIDTH - GAP * 2) as f64)
}

#[allow(clippy::too_many_arguments)]
fn strip(
    img: &mut RgbImage,
    y: u32,
    h: u32,
    label: &str,
    range: &str,
    secs: f64,
    t: &[f64],
    v: &[Option<f64>],
    c: [u8; 3],
) {
    let (x0, x1) = plot_span();
    fill(img, x0 as i64, y as i64, (x1 - x0) as i64, h as i64, PANEL);
    draw_text(img, GAP as i32, y as i32 + 2, label, 12.0, TEXT);
    draw_text(img, GAP as i32, y as i32 + 17, range, 11.0, DIM);
    let vals: Vec<f64> = v.iter().flatten().copied().collect();
    if vals.is_empty() || secs <= 0.0 {
        draw_text(
            img,
            x0 as i32 + 6,
            y as i32 + (h as i32 - 14) / 2,
            "no data",
            11.0,
            DIM,
        );
        return;
    }
    let (mut lo, mut hi) = vals
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
    if hi - lo < 1e-6 {
        lo -= 1.0;
        hi += 1.0;
    }
    let pts: Vec<Option<(f64, f64)>> = t
        .iter()
        .zip(v)
        .map(|(t, v)| {
            v.map(|v| {
                (
                    x0 + (x1 - x0 - 1.0) * (t / secs).clamp(0.0, 1.0),
                    y as f64 + 3.0 + (h as f64 - 6.0) * (1.0 - (v - lo) / (hi - lo)),
                )
            })
        })
        .collect();
    polyline(img, &pts, c);
}

/// The range text of a strip: `0–24 mph`.
fn range_of(v: &[Option<f64>], unit: &str) -> String {
    let vals: Vec<f64> = v.iter().flatten().copied().collect();
    if vals.is_empty() {
        return String::new();
    }
    let (lo, hi) = vals
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(*x), b.max(*x)));
    format!("{lo:.0} to {hi:.0} {unit}")
}

#[allow(clippy::too_many_arguments)]
fn shots_bar(
    img: &mut RgbImage,
    x0: f64,
    x1: f64,
    y: u32,
    h: u32,
    secs: f64,
    shots: &[Shot],
    labels: bool,
) {
    fill(img, x0 as i64, y as i64, (x1 - x0) as i64, h as i64, PANEL);
    if secs <= 0.0 {
        return;
    }
    for s in shots {
        let a = x0 + (x1 - x0) * (s.start_s / secs).clamp(0.0, 1.0);
        let b = x0 + (x1 - x0) * (s.end_s / secs).clamp(0.0, 1.0);
        let c = move_color(s.kind);
        fill(
            img,
            a.round() as i64,
            y as i64,
            ((b - a).round() as i64 - 1).max(1),
            h as i64,
            c,
        );
        if labels {
            let name = s.kind.label();
            let px = (h as f32 * 0.5).clamp(9.0, 13.0);
            if (text_width(name, px) as f64) < b - a - 4.0 {
                draw_text(
                    img,
                    a as i32 + 3,
                    y as i32 + ((h as f32 - px * 1.25) / 2.0) as i32,
                    name,
                    px,
                    [10, 10, 10],
                );
            }
        }
    }
}

/// Height of the clip sheet image.
pub fn sheet_height() -> u32 {
    let (_, ch) = cell_size();
    HEADER_H
        + GAP
        + ROWS * (ch + GAP)
        + 3 * (STRIP_H + GAP)
        + PARCEL_H
        + GAP
        + TICKS_H
        + SHOTS_H
        + GAP
        + 18
        + GAP
}

/// Draw a clip sheet. `frames[i]` is the frame for `sheet.picks[i]`
/// (`None`: a grey cell).
pub fn render_sheet(sheet: &Sheet, frames: &[Option<RgbImage>]) -> RgbImage {
    let (cw, ch) = cell_size();
    let mut img = RgbImage::from_pixel(WIDTH, sheet_height(), Rgb(BG));
    // Header.
    let when = sheet
        .start_local
        .as_deref()
        .and_then(|t| chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S").ok())
        .map(|t| t.format("%b %-d %Y %-I:%M %p").to_string())
        .unwrap_or_default();
    let n_shots = sheet.shots.iter().filter(|s| !s.kind.is_ground()).count();
    let head = format!(
        "Clip {}   {}   {}   {} {}   frames: {}",
        sheet.no,
        clock(sheet.secs),
        when,
        n_shots,
        if n_shots == 1 { "shot" } else { "shots" },
        sheet.frames_from
    );
    draw_text(&mut img, GAP as i32 + 2, 6, &head, 16.0, TEXT);

    // Contact sheet.
    let top = HEADER_H + GAP;
    for (i, pick) in sheet.picks.iter().enumerate().take(FRAMES) {
        let (col, row) = (i as u32 % COLS, i as u32 / COLS);
        let (x, y) = (GAP + col * (cw + GAP), top + row * (ch + GAP));
        match frames.get(i).and_then(|f| f.as_ref()) {
            Some(f) => imageops::replace(&mut img, &cover(f, cw, ch), x as i64, y as i64),
            None => {
                fill(&mut img, x as i64, y as i64, cw as i64, ch as i64, PANEL);
                draw_text(
                    &mut img,
                    x as i32 + 8,
                    y as i32 + (ch as i32 / 2) - 20,
                    "no frame",
                    12.0,
                    DIM,
                );
            }
        }
        let band = (CAPTION_PX * 2.6) as u32;
        shade(
            &mut img,
            x as i64,
            (y + ch - band) as i64,
            cw as i64,
            band as i64,
            0.62,
        );
        if let Some(k) = pick.kind {
            fill(
                &mut img,
                x as i64,
                (y + ch - band) as i64,
                4,
                band as i64,
                move_color(k),
            );
        }
        let (l1, l2) = pick.caption();
        draw_text(
            &mut img,
            x as i32 + 7,
            (y + ch - band) as i32,
            &l1,
            CAPTION_PX,
            TEXT,
        );
        draw_text(
            &mut img,
            x as i32 + 7,
            (y + ch - band) as i32 + (CAPTION_PX * 1.25) as i32,
            &l2,
            CAPTION_PX,
            TEXT,
        );
    }

    // Strips.
    let st = &sheet.strips;
    let mut y = top + ROWS * (ch + GAP);
    strip(
        &mut img,
        y,
        STRIP_H,
        "speed",
        &range_of(&st.speed_mph, "mph"),
        sheet.secs,
        &st.t,
        &st.speed_mph,
        [120, 190, 255],
    );
    y += STRIP_H + GAP;
    strip(
        &mut img,
        y,
        STRIP_H,
        "gimbal pitch",
        &range_of(&st.pitch, "deg"),
        sheet.secs,
        &st.t,
        &st.pitch,
        [255, 200, 90],
    );
    y += STRIP_H + GAP;
    strip(
        &mut img,
        y,
        STRIP_H,
        "jitter",
        &range_of(&st.jitter, "deg/s"),
        sheet.secs,
        &st.t,
        &st.jitter,
        [255, 110, 110],
    );
    y += STRIP_H + GAP;
    // On parcel: green where the camera looks at the parcel.
    let (x0, x1) = plot_span();
    fill(
        &mut img,
        x0 as i64,
        y as i64,
        (x1 - x0) as i64,
        PARCEL_H as i64,
        PANEL,
    );
    let known = st.on_parcel.iter().any(|v| v.is_some());
    draw_text(
        &mut img,
        GAP as i32,
        y as i32 + 2,
        if known { "on parcel" } else { "on parcel: n/a" },
        12.0,
        TEXT,
    );
    if sheet.secs > 0.0 {
        let dx = (x1 - x0) * 0.5 / sheet.secs;
        for (t, v) in st.t.iter().zip(&st.on_parcel) {
            if *v == Some(true) {
                let x = x0 + (x1 - x0) * (t / sheet.secs);
                fill(
                    &mut img,
                    x.floor() as i64,
                    y as i64 + 3,
                    dx.ceil().max(1.0) as i64,
                    PARCEL_H as i64 - 6,
                    [90, 200, 110],
                );
            }
        }
    }
    y += PARCEL_H + GAP;
    // Frame ticks with their numbers, then the shots.
    draw_text(
        &mut img,
        GAP as i32,
        y as i32 + TICKS_H as i32 - 2,
        "shots",
        12.0,
        TEXT,
    );
    if sheet.secs > 0.0 {
        let mut last_x = f64::MIN;
        for p in &sheet.picks {
            let x = x0 + (x1 - x0) * (p.t / sheet.secs).clamp(0.0, 1.0);
            fill(
                &mut img,
                x.round() as i64,
                (y + TICKS_H - 4) as i64,
                1,
                4 + SHOTS_H as i64,
                [220, 220, 220],
            );
            let label = p.index.to_string();
            if x - last_x > 16.0 {
                draw_text(&mut img, x as i32 - 4, y as i32 - 3, &label, 10.0, DIM);
                last_x = x;
            }
        }
    }
    y += TICKS_H;
    shots_bar(&mut img, x0, x1, y, SHOTS_H, sheet.secs, &sheet.shots, true);
    // Re-draw the tick marks over the bar so frames can be found on it.
    if sheet.secs > 0.0 {
        for p in &sheet.picks {
            let x = x0 + (x1 - x0) * (p.t / sheet.secs).clamp(0.0, 1.0);
            fill(&mut img, x.round() as i64, y as i64, 1, 5, [250, 250, 250]);
        }
    }
    y += SHOTS_H + GAP;
    // Legend of the moves present.
    let mut lx = x0 as i32;
    let mut seen: Vec<Move> = Vec::new();
    for s in &sheet.shots {
        if !seen.contains(&s.kind) {
            seen.push(s.kind);
        }
    }
    for m in seen {
        fill(&mut img, lx as i64, y as i64 + 4, 10, 10, move_color(m));
        lx += 14 + draw_text(&mut img, lx + 14, y as i32, m.label(), 12.0, DIM) as i32 + 10;
    }
    img
}

/// One overview row's data: a clip's sheet and frames.
pub struct Row<'a> {
    pub sheet: &'a Sheet,
    pub frames: &'a [Option<RgbImage>],
}

fn thumb_size() -> (u32, u32) {
    let w =
        (WIDTH - OVERVIEW_LABEL_W - GAP * (OVERVIEW_THUMBS as u32 + 1)) / OVERVIEW_THUMBS as u32;
    (w, w * 9 / 16)
}

/// Which of a sheet's picks go in its overview row: spread evenly.
pub fn overview_picks(n: usize) -> Vec<usize> {
    if n <= OVERVIEW_THUMBS {
        return (0..n).collect();
    }
    (0..OVERVIEW_THUMBS)
        .map(|k| ((k as f64 + 0.5) * n as f64 / OVERVIEW_THUMBS as f64) as usize)
        .collect()
}

const ROW_BAR: u32 = 12;

pub fn overview_height(rows: usize) -> u32 {
    let (_, th) = thumb_size();
    HEADER_H + GAP + rows as u32 * (th + ROW_BAR + 2 * GAP + 2)
}

/// The flight overview: one row per clip.
pub fn render_overview(title: &str, rows: &[Row]) -> RgbImage {
    let (tw, th) = thumb_size();
    let mut img = RgbImage::from_pixel(WIDTH, overview_height(rows.len()), Rgb(BG));
    draw_text(&mut img, GAP as i32 + 2, 6, title, 16.0, TEXT);
    let mut y = HEADER_H + GAP;
    for r in rows {
        let s = r.sheet;
        let n_shots = s.shots.iter().filter(|x| !x.kind.is_ground()).count();
        draw_text(
            &mut img,
            GAP as i32,
            y as i32 + 4,
            &format!("Clip {}", s.no),
            16.0,
            TEXT,
        );
        draw_text(
            &mut img,
            GAP as i32,
            y as i32 + 26,
            &format!(
                "{}  {} {}",
                clock(s.secs),
                n_shots,
                if n_shots == 1 { "shot" } else { "shots" }
            ),
            12.0,
            DIM,
        );
        let h: Vec<f64> = s
            .shots
            .iter()
            .filter_map(|x| x.height_m.map(|h| h * x.dur_s))
            .collect();
        let dur: f64 = s
            .shots
            .iter()
            .filter(|x| x.height_m.is_some())
            .map(|x| x.dur_s)
            .sum();
        if dur > 0.0 {
            draw_text(
                &mut img,
                GAP as i32,
                y as i32 + 42,
                &format!("avg {:.0} ft", ft(h.iter().sum::<f64>() / dur)),
                12.0,
                DIM,
            );
        }
        let mut best: Vec<&Shot> = s.shots.iter().filter(|x| !x.kind.is_ground()).collect();
        best.sort_by(|a, b| b.dur_s.total_cmp(&a.dur_s));
        let mains: Vec<&str> = best.iter().take(2).map(|x| x.kind.label()).collect();
        draw_text(
            &mut img,
            GAP as i32,
            y as i32 + 58,
            &mains.join(", "),
            12.0,
            DIM,
        );
        for (k, &i) in overview_picks(s.picks.len()).iter().enumerate() {
            let x = OVERVIEW_LABEL_W + GAP + k as u32 * (tw + GAP);
            match r.frames.get(i).and_then(|f| f.as_ref()) {
                Some(f) => imageops::replace(&mut img, &cover(f, tw, th), x as i64, y as i64),
                None => fill(&mut img, x as i64, y as i64, tw as i64, th as i64, PANEL),
            }
            let p = &s.picks[i];
            let cap = format!("{} {}", p.timecode, p.kind.map(|m| m.label()).unwrap_or(""));
            shade(&mut img, x as i64, (y + th - 16) as i64, tw as i64, 16, 0.6);
            draw_text(
                &mut img,
                x as i32 + 4,
                (y + th - 16) as i32,
                &cap,
                11.0,
                TEXT,
            );
        }
        let x0 = (OVERVIEW_LABEL_W + GAP) as f64;
        let x1 = (WIDTH - GAP) as f64;
        shots_bar(
            &mut img,
            x0,
            x1,
            y + th + GAP,
            ROW_BAR,
            s.secs,
            &s.shots,
            false,
        );
        y += th + ROW_BAR + 2 * GAP + 2;
    }
    img
}

// ---------- frames ----------

/// Where frames for a clip come from.
pub struct FrameSource {
    pub ffmpeg: PathBuf,
    pub input: PathBuf,
    pub lut: Option<PathBuf>,
    pub label: String,
}

impl FrameSource {
    /// The proxy when the Still Grabber made one for this exact file (it
    /// already has the LUT), else the original (with the LUT for D-Log M).
    pub fn for_clip(c: &LoadedClip, ffmpeg: &Path, lut_setting: Option<&Path>) -> FrameSource {
        let lut = shots::clip_lut(c, lut_setting);
        let flight = c.path.parent().unwrap_or(Path::new("."));
        let cache = crate::grab::CachePaths::new(&crate::grab::cache_dir(flight), &c.path);
        let meta =
            crate::grab::load_meta(&cache, &crate::grab::source_key(&c.path, lut.as_deref()));
        if meta.proxy {
            return FrameSource {
                ffmpeg: ffmpeg.to_path_buf(),
                input: cache.proxy,
                lut: None,
                label: "proxy".into(),
            };
        }
        let label = if lut.is_some() {
            "original + LUT"
        } else {
            "original"
        };
        FrameSource {
            ffmpeg: ffmpeg.to_path_buf(),
            input: c.path.clone(),
            lut,
            label: label.into(),
        }
    }

    /// The frame at `t`, `width` wide.
    pub fn frame(&self, t: f64, width: u32) -> Option<RgbImage> {
        let args = crate::grab::ffmpeg::preview_args(&self.input, t, width, self.lut.as_deref());
        // 6K originals: hardware decode on a Mac (a proxy is small, so no need);
        // if that fails the same frame is read in software.
        if self.hw_decode()
            && let Some(hw) = hw_args(&args)
            && let Ok(b) = crate::grab::ffmpeg::run_output(&self.ffmpeg, &hw)
            && let Ok(i) = image::load_from_memory(&b)
        {
            return Some(i.to_rgb8());
        }
        let b = crate::grab::ffmpeg::run_output(&self.ffmpeg, &args).ok()?;
        image::load_from_memory(&b).ok().map(|i| i.to_rgb8())
    }

    fn hw_decode(&self) -> bool {
        cfg!(target_os = "macos") && self.label != "proxy"
    }
}

/// The same ffmpeg arguments with VideoToolbox decoding, before the input's `-ss`.
fn hw_args(args: &[String]) -> Option<Vec<String>> {
    let i = args.iter().position(|a| a == "-ss")?;
    let mut v = args.to_vec();
    v.splice(i..i, ["-hwaccel".to_string(), "videotoolbox".to_string()]);
    Some(v)
}

/// Sharpness of a frame, measured like the photo checks (luma at 320 px).
pub fn frame_sharpness(f: &RgbImage) -> f64 {
    let w = crate::grab::ffmpeg::SCORE_WIDTH;
    let h = ((w as f64 * f.height() as f64 / f.width().max(1) as f64).round() as u32).max(3);
    let small = imageops::resize(f, w, h, imageops::FilterType::Triangle);
    let y: Vec<u8> = small
        .pixels()
        .map(|p| ((p.0[0] as u32 * 299 + p.0[1] as u32 * 587 + p.0[2] as u32 * 114) / 1000) as u8)
        .collect();
    crate::imaging::laplacian_variance(&y, w as usize, h as usize)
}

/// Read the frames of a sheet and fill in their sharpness.
pub fn grab_frames(sheet: &mut Sheet, src: Option<&FrameSource>) -> Vec<Option<RgbImage>> {
    let Some(src) = src else {
        return vec![None; sheet.picks.len()];
    };
    sheet.frames_from = src.label.clone();
    let (cw, _) = cell_size();
    sheet
        .picks
        .iter_mut()
        .map(|p| {
            let f = src.frame(p.t, cw.max(crate::grab::ffmpeg::SCORE_WIDTH));
            if let Some(f) = &f {
                p.sharpness = Some(shots::round(frame_sharpness(f), 0));
            }
            f
        })
        .collect()
}

// ---------- writing ----------

/// `X.jpg` / `X.png` -> `X.see.json` (an existing `.see` in the stem is kept once).
pub fn sidecar_path(img: &Path) -> PathBuf {
    let stem = img
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "see".into());
    let stem = stem.strip_suffix(".see").unwrap_or(&stem).to_string();
    img.with_file_name(format!("{stem}.see.json"))
}

/// Write the picture (PNG for `.png`, else JPEG) and its sidecar.
pub fn write_image<T: Serialize>(img: &RgbImage, path: &Path, sidecar: &T) -> Result<PathBuf> {
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    let png = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let bytes = if png {
        let mut b = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut b), image::ImageFormat::Png)?;
        b
    } else {
        crate::imaging::encode_jpeg(img, 88)?
    };
    crate::imaging::write_atomic(path, &bytes)?;
    let side = sidecar_path(path);
    crate::imaging::write_atomic(&side, &serde_json::to_vec_pretty(sidecar)?)?;
    Ok(side)
}

/// The flight overview's sidecar.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Overview {
    pub schema: String,
    pub version: u32,
    pub flight: String,
    pub clips: Vec<Sheet>,
}

/// Default folder for `see` images of a flight.
pub fn see_dir(flight: &Path) -> PathBuf {
    flight.join(".dji-offload").join("see")
}

// ---------- the command ----------

pub struct Opts<'a> {
    pub target: PathBuf,
    pub out: Option<PathBuf>,
    pub index: shots::IndexOpts<'a>,
}

fn sheet_of(c: &LoadedClip, o: &shots::IndexOpts) -> (Sheet, Vec<Option<RgbImage>>) {
    let (cs, _) = shots::index_clip(c, o);
    let ctx = Ctx {
        aim: o.aim,
        utc_offset_min: o.utc_offset_min,
        width: c.width,
        height: c.height,
    };
    let mut sheet = sheet_for(c, &cs.shots, &ctx);
    let src = o
        .ffmpeg
        .as_deref()
        .filter(|_| !o.no_frames)
        .map(|ff| FrameSource::for_clip(c, ff, o.lut.as_deref()));
    let frames = grab_frames(&mut sheet, src.as_ref());
    (sheet, frames)
}

pub fn run(o: &Opts, say: &dyn Fn(&str)) -> Result<Vec<PathBuf>> {
    if o.index.ffmpeg.is_none() && !o.index.no_frames {
        say(&format!(
            "note: {} Drawing telemetry only; frames are left grey.",
            crate::stills::FFMPEG_HINT
        ));
    }
    let mut written = Vec::new();
    if o.target.is_file() {
        let c = shots::load_clip(&o.target, o.index.logs);
        let (sheet, frames) = sheet_of(&c, &o.index);
        let img = render_sheet(&sheet, &frames);
        let flight = o.target.parent().unwrap_or(Path::new("."));
        let stem = o
            .target
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let out = o
            .out
            .clone()
            .unwrap_or_else(|| see_dir(flight).join(format!("{stem}.see.jpg")));
        write_image(&img, &out, &sheet)?;
        written.push(out);
        return Ok(written);
    }
    if !o.target.is_dir() {
        bail!(
            "{} is neither a clip nor a flight folder",
            o.target.display()
        );
    }
    let clips = crate::grab::find_clips(&o.target);
    if clips.is_empty() {
        bail!("no video clips in {}", o.target.display());
    }
    let dir = see_dir(&o.target);
    let mut sheets = Vec::new();
    let mut all_frames = Vec::new();
    for p in &clips {
        say(&format!("  {}", crate::grab::clip_no(p)));
        let c = shots::load_clip(p, o.index.logs);
        let (sheet, frames) = sheet_of(&c, &o.index);
        let stem = p
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let out = dir.join(format!("{stem}.see.jpg"));
        write_image(&render_sheet(&sheet, &frames), &out, &sheet)?;
        written.push(out);
        sheets.push(sheet);
        all_frames.push(frames);
    }
    let name = o
        .target
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let total: f64 = sheets.iter().map(|s| s.secs).sum();
    let title = format!("{name}   {} clips   {}", sheets.len(), clock(total));
    let rows: Vec<Row> = sheets
        .iter()
        .zip(&all_frames)
        .map(|(s, f)| Row {
            sheet: s,
            frames: f,
        })
        .collect();
    let img = render_overview(&title, &rows);
    let out = o.out.clone().unwrap_or_else(|| dir.join("flight.see.jpg"));
    let side = Overview {
        schema: format!("{SEE_SCHEMA}-flight"),
        version: SEE_VERSION,
        flight: name,
        clips: sheets,
    };
    write_image(&img, &out, &side)?;
    written.insert(0, out);
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shots::synth::{self, st};

    fn loaded(secs: f64, f: &dyn Fn(f64) -> synth::State) -> LoadedClip {
        LoadedClip {
            path: PathBuf::from("/flight/DJI_20261128154130_0007_D.MP4"),
            name: "DJI_20261128154130_0007_D.MP4".into(),
            no: "0007".into(),
            size: 1,
            width: Some(3840),
            height: Some(2160),
            fps: Some(30.0),
            series: synth::series(secs, f),
        }
    }

    fn orbit_then_reveal(t: f64) -> synth::State {
        if t < 20.0 {
            let a = (6.0 * t).to_radians();
            st(
                60.0 * a.sin(),
                60.0 * a.cos(),
                40.0,
                -25.0,
                (6.0 * t + 180.0).rem_euclid(360.0),
            )
        } else {
            let a = 120f64.to_radians();
            st(
                60.0 * a.sin(),
                60.0 * a.cos() + 4.0 * (t - 20.0),
                40.0,
                -60.0 + 2.75 * (t - 20.0),
                0.0,
            )
        }
    }

    fn sheet() -> (LoadedClip, Sheet) {
        let c = loaded(40.0, &orbit_then_reveal);
        let ctx = Ctx {
            aim: None,
            utc_offset_min: -420,
            width: c.width,
            height: c.height,
        };
        let shots = shots::shots_of(&c.series, &c.name, &c.no, &ctx, &|_, _| None);
        let s = sheet_for(&c, &shots, &ctx);
        (c, s)
    }

    /// A synthetic "frame": a gradient with a bright square, so cover/crop
    /// and sharpness have something to work on.
    fn frame(w: u32, h: u32, k: u8) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let sq = (x / 20 + y / 20) % 2 == 0;
            Rgb([(x * 255 / w) as u8, k, if sq { 220 } else { 30 }])
        })
    }

    #[test]
    fn frames_are_picked_at_shot_starts_and_where_the_view_changes() {
        let (c, s) = sheet();
        assert_eq!(s.picks.len(), FRAMES);
        let t: Vec<f64> = s.picks.iter().map(|p| p.t).collect();
        assert!(t.windows(2).all(|w| w[1] > w[0]), "{t:?}");
        // every shot start is represented
        for sh in s.shots.iter().filter(|x| !x.kind.is_ground()) {
            assert!(
                t.iter().any(|x| (x - sh.start_s).abs() <= 0.6),
                "no frame at {} in {t:?}",
                sh.start_s
            );
        }
        // not a fixed interval: gaps differ
        let gaps: Vec<f64> = t.windows(2).map(|w| w[1] - w[0]).collect();
        let (lo, hi) = gaps
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), g| (a.min(*g), b.max(*g)));
        assert!(hi - lo > 0.3, "{gaps:?}");
        // captions carry the telemetry
        let p = &s.picks[3];
        assert_eq!(p.height_ft, Some(131.0));
        assert!(
            p.speed_mph.is_some() && p.heading.is_some() && p.pitch.is_some() && p.kind.is_some()
        );
        let (l1, l2) = p.caption();
        assert!(
            l1.starts_with("#4 ")
                && l2.contains("131ft")
                && l2.contains("mph")
                && l2.contains('H')
                && l2.contains('P'),
            "{l1} / {l2}"
        );
        // strips at 2 Hz over the clip
        assert_eq!(s.strips.t.len(), c.series.samples.len().div_ceil(5));
        assert!(s.strips.on_parcel.iter().all(|v| v.is_none()));
        // a hover gets frames spread out too; a tiny clip gets distinct times
        let few = pick_times(3.0, &[], &[1.0; 31], FRAMES);
        assert_eq!(few.len(), FRAMES);
        assert!(
            few.windows(2).all(|w| w[1] - w[0] >= 3.0 / 48.0 - 1e-9),
            "{few:?}"
        );
        assert!(pick_times(0.0, &[], &[], FRAMES).is_empty());
    }

    #[test]
    fn the_sheet_layout_without_ffmpeg() {
        let (_, mut s) = sheet();
        // no frames at all: grey cells, still a full picture
        let img = render_sheet(&s, &[]);
        assert_eq!(img.width(), WIDTH);
        assert!(
            img.width() <= 1600 && img.height() < 1000,
            "{}x{}",
            img.width(),
            img.height()
        );
        // synthetic frames go into their cells, with captions and sharpness
        let mut frames = Vec::new();
        for (i, p) in s.picks.iter_mut().enumerate() {
            let f = frame(640, 360, (i * 10) as u8);
            p.sharpness = Some(frame_sharpness(&f).round());
            frames.push(Some(f));
        }
        frames[5] = None;
        let img = render_sheet(&s, &frames);
        let (cw, ch) = cell_size();
        // cell 1 (top-left) shows the frame: its blue checker survives
        let px = img.get_pixel(GAP + 5, HEADER_H + GAP + 5);
        assert!(px.0[2] == 220 || px.0[2] == 30 || px.0[2] > 150, "{px:?}");
        // cell 6 is the grey placeholder
        let px = img.get_pixel(GAP + 5 * (cw + GAP) + cw / 2, HEADER_H + GAP + 6);
        assert_eq!(px.0, PANEL);
        // the caption band is darkened and has white text in it
        let band_y = HEADER_H + GAP + ch - 10;
        let row: Vec<&Rgb<u8>> = (GAP..GAP + cw).map(|x| img.get_pixel(x, band_y)).collect();
        assert!(
            row.iter().any(|p| p.0.iter().all(|c| *c > 180)),
            "no caption text"
        );
        // the shots bar uses the move colours
        let y_bar = sheet_height() - 18 - GAP - GAP - SHOTS_H / 2;
        let (x0, x1) = plot_span();
        let colours: Vec<[u8; 3]> = (x0 as u32..x1 as u32)
            .step_by(7)
            .map(|x| img.get_pixel(x, y_bar).0)
            .collect();
        assert!(
            colours.contains(&move_color(Move::Orbit)),
            "no orbit colour on the bar"
        );
        assert!(
            colours.contains(&move_color(Move::Reveal)),
            "no reveal colour on the bar"
        );
        // sharp frames score higher than flat ones
        assert!(
            frame_sharpness(&frame(640, 360, 0))
                > 10.0
                    * frame_sharpness(&RgbImage::from_pixel(640, 360, Rgb([90, 90, 90]))).max(0.1)
        );
    }

    #[test]
    fn overview_and_files() {
        let (_, s) = sheet();
        let frames: Vec<Option<RgbImage>> = (0..s.picks.len())
            .map(|i| Some(frame(320, 180, i as u8)))
            .collect();
        let rows = vec![
            Row {
                sheet: &s,
                frames: &frames,
            },
            Row {
                sheet: &s,
                frames: &[],
            },
        ];
        let img = render_overview("Flight-1_1541   2 clips", &rows);
        assert_eq!(img.width(), WIDTH);
        assert_eq!(img.height(), overview_height(2));
        assert_eq!(overview_picks(24), vec![1, 4, 7, 10, 13, 16, 19, 22]);
        assert_eq!(overview_picks(3), vec![0, 1, 2]);

        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("x").join("clip.see.jpg");
        let side = write_image(&render_sheet(&s, &frames), &out, &s).unwrap();
        assert_eq!(side, d.path().join("x").join("clip.see.json"));
        let back: Sheet = serde_json::from_slice(&std::fs::read(&side).unwrap()).unwrap();
        assert_eq!(back, s);
        let j = image::open(&out).unwrap();
        assert_eq!(j.width(), WIDTH);
        let png = d.path().join("o.png");
        write_image(&img, &png, &s).unwrap();
        assert_eq!(&std::fs::read(&png).unwrap()[1..4], b"PNG");
        assert_eq!(
            sidecar_path(Path::new("/a/b.png")),
            PathBuf::from("/a/b.see.json")
        );
        let text = std::fs::read_to_string(&side).unwrap().to_lowercase();
        assert!(!text.contains("mavic") && !text.contains("hasselblad"));
    }

    #[test]
    fn hardware_decode_goes_before_the_seek() {
        let a: Vec<String> = ["-hide_banner", "-nostdin", "-ss", "3.5", "-i", "/c/a.MP4"]
            .iter()
            .map(|x| x.to_string())
            .collect();
        let h = hw_args(&a).unwrap();
        assert_eq!(
            h.join(" "),
            "-hide_banner -nostdin -hwaccel videotoolbox -ss 3.5 -i /c/a.MP4"
        );
    }

    #[test]
    fn real_ffmpeg_frames_when_available() {
        let Some(ff) = crate::stills::find_tool("ffmpeg") else {
            return;
        };
        let d = tempfile::tempdir().unwrap();
        let clip = d.path().join("DJI_20261128154130_0001_D.MP4");
        // 4 s test pattern
        let ok = std::process::Command::new(&ff)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=640x360:rate=30:duration=4",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&clip)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return;
        }
        let (srt, csv) =
            synth::srt_and_log(4.0, "15:41:30", &|t| st(0.0, 3.0 * t, 30.0, -30.0, 0.0));
        std::fs::write(clip.with_extension("SRT"), srt).unwrap();
        let logs = synth::logs(&csv);
        let o = Opts {
            target: d.path().to_path_buf(),
            out: None,
            index: shots::IndexOpts {
                logs: Some(&logs),
                aim: None,
                target_label: None,
                utc_offset_min: -420,
                ffmpeg: Some(ff),
                lut: None,
                no_frames: false,
            },
        };
        let written = run(&o, &|_| {}).unwrap();
        assert_eq!(written.len(), 2);
        assert!(written[0].ends_with(".dji-offload/see/flight.see.jpg"));
        let side: Sheet =
            serde_json::from_slice(&std::fs::read(sidecar_path(&written[1])).unwrap()).unwrap();
        assert_eq!(side.frames_from, "original");
        assert!(
            side.picks
                .iter()
                .all(|p| p.sharpness.is_some_and(|s| s > 0.0)),
            "{:?}",
            side.picks
        );
        let img = image::open(&written[1]).unwrap().to_rgb8();
        assert_eq!(img.width(), WIDTH);
        // the test pattern is colourful; a grey placeholder is not
        let (cw, ch) = cell_size();
        let p = img.get_pixel(GAP + cw / 3, HEADER_H + GAP + ch / 3).0;
        assert_ne!(p, PANEL);
    }
}
