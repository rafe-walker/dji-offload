//! Choosing shots and stills and writing captions: the `picks.json` contract,
//! the heuristic picker (no key needed), the AI request and its validation.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use super::client::{Block, Req, Tool};
use crate::shots::sun::{Light, Lit};
use crate::shots::{Move, Shot, ShotIndex, clock, ft, mph};

pub const ROLES: [&str; 6] = ["establish", "reveal", "orbit", "detail", "hero", "closer"];
pub const MAX_TOKENS: u32 = 4096;
/// More clips than this: the overview plus the first this many sheets.
pub const MAX_SHEETS: usize = 20;

pub use crate::cut::picks::{
    Captions, Pick as PickedShot, Picks as PicksFile, StillPick as PickedStill,
};

pub fn picks_path(flight: &Path) -> PathBuf {
    PicksFile::path(flight)
}

pub fn write(flight: &Path, p: &PicksFile) -> Result<PathBuf> {
    p.save(flight)
}

fn stem(clip: &str) -> String {
    Path::new(clip)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| clip.to_string())
}

pub fn flight_name(flight: &Path) -> String {
    flight
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

// ---------- heuristic ----------

fn light_score(l: Option<Light>) -> f64 {
    match l {
        Some(Light::GoldenHour) => 1.0,
        Some(Light::BlueHour) => 0.8,
        Some(Light::Daylight) => 0.7,
        Some(Light::MiddayHarsh) => 0.4,
        Some(Light::Night) => 0.1,
        None => 0.5,
    }
}

fn usable(s: &Shot) -> bool {
    !matches!(s.kind, Move::Takeoff | Move::Landing | Move::Transit) && s.dur_s >= 3.0
}

/// 0..1 quality of a shot by itself: how clear the move is, how smooth,
/// sharp, how nice the light, and how much of it shows the target.
pub fn score(s: &Shot, max_sharp: f64) -> f64 {
    let sharp = match (s.sharpness, max_sharp > 0.0) {
        (Some(x), true) => (x / max_sharp).clamp(0.0, 1.0),
        _ => 0.5,
    };
    let base = 0.30 * s.confidence.clamp(0.0, 1.0)
        + 0.20 * s.smoothness.unwrap_or(0.5)
        + 0.15 * sharp
        + 0.20 * light_score(s.light)
        + 0.15 * s.on_target.unwrap_or(0.5);
    // Looking into the sun (disc, flare, washed-out frame): up to 80% off.
    base * (1.0 - 0.8 * s.sun_in_frame.unwrap_or(0.0).clamp(0.0, 1.0))
}

fn role_of(m: Move) -> &'static str {
    match m {
        Move::TopDown | Move::Climb => "establish",
        Move::Reveal => "reveal",
        Move::Orbit => "orbit",
        Move::PullBack | Move::Descend => "closer",
        Move::Hover | Move::Pan | Move::Takeoff | Move::Landing | Move::Transit => "detail",
    }
}

fn window_len(m: Move) -> f64 {
    match m {
        Move::Orbit | Move::Reveal | Move::PullBack => 6.0,
        Move::TopDown => 5.0,
        _ => 4.0,
    }
}

/// The best stretch of a shot: centred, at most `window_len` seconds.
fn window(s: &Shot) -> (f64, f64) {
    let len = window_len(s.kind);
    if s.dur_s <= len {
        (s.start_s, s.end_s)
    } else {
        let a = s.start_s + (s.dur_s - len) / 2.0;
        (a, a + len)
    }
}

/// Enough picks to fill the longest preset (yt60); `cut` trims per preset.
pub const FILL_SECS: f64 = 60.0;
/// Most picks the filling picker returns.
const MAX_FILL_PICKS: usize = 16;

/// Pick from the shot index by score, with variety, no ground moves, at most
/// `n_picks` shots.
#[cfg(test)]
pub fn heuristic(idx: &ShotIndex, flight: &str, n_picks: usize) -> PicksFile {
    heuristic_with(idx, flight, n_picks, f64::INFINITY)
}

/// Like `heuristic`, but keeps picking until the windows add up to about
/// `secs` of footage (or the footage runs out), so a short preset can drop
/// the weakest picks and a long one has enough to use.
pub fn heuristic_for_secs(idx: &ShotIndex, flight: &str, secs: f64) -> PicksFile {
    heuristic_with(idx, flight, MAX_FILL_PICKS, secs)
}

/// Shots to choose from, with a score multiplier. Good shots first; when they
/// add up to very little (a short flight, or mostly transit), steadier
/// transit and short shots come in, and as a last resort take-off/landing.
fn candidates(idx: &ShotIndex) -> Vec<(&Shot, f64)> {
    let all: Vec<&Shot> = idx.shots().collect();
    let secs = |v: &[(&Shot, f64)]| {
        v.iter()
            .map(|(s, _)| window(s).1 - window(s).0)
            .sum::<f64>()
    };
    let mut out: Vec<(&Shot, f64)> = all
        .iter()
        .filter(|s| usable(s))
        .map(|s| (*s, 1.0))
        .collect();
    if secs(&out) < 15.0 {
        let have: HashSet<&str> = out.iter().map(|(s, _)| s.id.as_str()).collect();
        out.extend(
            all.iter()
                .filter(|s| {
                    !have.contains(s.id.as_str())
                        && !matches!(s.kind, Move::Takeoff | Move::Landing)
                        && s.dur_s >= 2.0
                })
                .map(|s| (*s, 0.6)),
        );
    }
    if secs(&out) < 8.0 {
        let have: HashSet<&str> = out.iter().map(|(s, _)| s.id.as_str()).collect();
        out.extend(
            all.iter()
                .filter(|s| !have.contains(s.id.as_str()) && s.dur_s >= 3.0)
                .map(|s| (*s, 0.4)),
        );
    }
    out
}

fn heuristic_with(idx: &ShotIndex, flight: &str, n_picks: usize, fill_secs: f64) -> PicksFile {
    let all = candidates(idx);
    let max_sharp = all
        .iter()
        .filter_map(|(s, _)| s.sharpness)
        .fold(0.0, f64::max);
    let mut left: Vec<(&Shot, f64)> = all
        .iter()
        .map(|(s, m)| (*s, score(s, max_sharp) * m))
        .collect();
    let mut chosen: Vec<(&Shot, f64)> = Vec::new();
    let mut have_secs = 0.0;
    // Greedy: each pick of an already-used move is worth 25% less.
    while chosen.len() < n_picks && have_secs < fill_secs && !left.is_empty() {
        let adj = |(s, sc): &(&Shot, f64)| {
            sc * 0.75f64.powi(chosen.iter().filter(|(c, _)| c.kind == s.kind).count() as i32)
        };
        let i = (0..left.len())
            .max_by(|a, b| {
                adj(&left[*a])
                    .total_cmp(&adj(&left[*b]))
                    .then(left[*b].0.id.cmp(&left[*a].0.id))
            })
            .unwrap();
        let c = left.remove(i);
        let (a, b) = window(c.0);
        have_secs += b - a;
        chosen.push(c);
    }
    let best = chosen
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.1.total_cmp(&b.1.1))
        .map(|(i, _)| i);
    let mut roles: Vec<&str> = chosen.iter().map(|(s, _)| role_of(s.kind)).collect();
    if let Some(b) = best.filter(|_| chosen.len() >= 3) {
        roles[b] = "hero";
    }
    if chosen.len() >= 3 {
        // chronological order decides the opener and the closer
        let mut chrono: Vec<usize> = (0..chosen.len()).collect();
        chrono.sort_by(|a, b| {
            chosen[*a]
                .0
                .clip
                .cmp(&chosen[*b].0.clip)
                .then(chosen[*a].0.start_s.total_cmp(&chosen[*b].0.start_s))
        });
        if !roles.contains(&"establish")
            && let Some(i) = chrono.iter().copied().find(|i| Some(*i) != best)
        {
            roles[i] = "establish";
        }
        let closer = chrono
            .iter()
            .rev()
            .copied()
            .find(|i| {
                chosen[*i].0.kind == Move::PullBack && Some(*i) != best && roles[*i] != "establish"
            })
            .or_else(|| {
                chrono
                    .iter()
                    .rev()
                    .copied()
                    .find(|i| Some(*i) != best && roles[*i] != "establish")
            });
        if let Some(c) = closer {
            roles[c] = "closer";
        }
    }
    let mut picks: Vec<(usize, PickedShot)> = chosen
        .iter()
        .enumerate()
        .map(|(i, (s, sc))| {
            let role = roles[i];
            let (a, b) = window(s);
            let r = format!(
                "{} in {}, score {:.2}{}",
                s.kind.label(),
                s.light.map(|l| l.label()).unwrap_or("unknown light"),
                sc,
                s.on_target
                    .map(|t| format!(", {:.0}% on target", t * 100.0))
                    .unwrap_or_default()
            ) + if s.faces_sun() { ", faces the sun" } else { "" };
            let order = ROLES.iter().position(|x| *x == role).unwrap_or(3);
            (
                order,
                PickedShot {
                    shot: s.id.clone(),
                    clip: stem(&s.clip),
                    tin: round1(a),
                    out: round1(b),
                    role: role.into(),
                    reason: r,
                },
            )
        })
        .collect();
    picks.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.shot.cmp(&b.1.shot)));
    let stills = chosen
        .iter()
        .take(4)
        .map(|(s, sc)| PickedStill {
            clip: stem(&s.clip),
            t: round1(s.start_s + s.dur_s / 2.0),
            reason: format!("middle of a {} shot, score {sc:.2}", s.kind.label()),
        })
        .collect();
    PicksFile {
        version: 1,
        flight: flight.into(),
        source: "heuristic".into(),
        picks: picks.into_iter().map(|p| p.1).collect(),
        stills,
        captions: Captions::default(),
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

// ---------- the AI request ----------

/// The compact shot table. Only relative information: no GPS, no parcel,
/// no address, no flight-folder name.
pub fn shot_text(idx: &ShotIndex) -> String {
    let mut t = String::from(
        "shot | clip | start | dur_s | move | conf | height_ft | speed_mph | smooth | light | sun | on_target | sharp\n",
    );
    for c in &idx.clips {
        for s in &c.shots {
            let lit = s.lit.map(|l: Lit| l.label()).unwrap_or("-");
            t += &format!(
                "{} | {} | {} | {:.1} | {} | {:.2} | {} | {:.0} | {} | {} | {} | {} | {}\n",
                s.id,
                stem(&s.clip),
                clock(s.start_s),
                s.dur_s,
                s.kind.label(),
                s.confidence,
                s.height_m
                    .map(|h| format!("{:.0}", ft(h)))
                    .unwrap_or_else(|| "-".into()),
                mph(s.speed_ms),
                s.smoothness
                    .map(|x| format!("{x:.2}"))
                    .unwrap_or_else(|| "-".into()),
                s.light.map(|l| l.label()).unwrap_or("-"),
                lit,
                s.on_target
                    .map(|x| format!("{:.0}%", x * 100.0))
                    .unwrap_or_else(|| "-".into()),
                s.sharpness
                    .map(|x| format!("{x:.0}"))
                    .unwrap_or_else(|| "-".into()),
            );
        }
    }
    t += "\nClips (file stem: length in seconds):\n";
    for c in &idx.clips {
        t += &format!("{}: {:.1}\n", stem(&c.clip), c.secs);
    }
    t
}

pub const SYSTEM: &str = "You are the video editor's assistant at Stronghold Precision Aerials, a drone services company in Cochise County, Arizona. You choose the best shots and stills from one flight's footage and write the captions that go with them.

What you are given: first a flight overview picture (one row per clip), then one contact sheet per clip. Each contact sheet is a grid of frames picked where the shot or the view changes, with small labels (time, height in feet, speed in mph, camera heading, gimbal tilt, sharpness, camera move), and strips underneath for speed, tilt, jitter and the shots. You also get a table of every detected shot (id like 0042-03, clip, start, duration, move, confidence, height, speed, smoothness, light quality, sun direction, share of the shot that shows the target, sharpness), and sometimes the owner's taste notes.

How to choose:
- Use the pictures to judge what is actually in the frame: composition, a clear subject, a sky or ground that looks good, nothing blurred, no props or fingers in view, no shadow of the aircraft on the subject.
- Use the table for the rest: prefer smooth, sharp shots with good light (golden hour first, then daylight; hard midday sun last). Prefer shots that show the target.
- Never choose takeoff, landing or plain transit shots. Vary the camera moves; do not pick five orbits.
- Pick 5 to 8 shots in the order they should play. Roles: establish (wide opening shot that shows the place), reveal, orbit, detail (close or slow shot of a feature), hero (the single best shot), closer (the last shot, a pull-back or a slow descent works well). Use each role at most twice; one hero.
- Each pick refers to a shot id from the table. Give in and out times in seconds within the clip, inside that shot's start and end, 3 to 8 seconds long. Start after the first half second of a shot and end before it fades into the next move.
- Pick 3 to 6 stills: moments that make a good photograph, with the clip file stem and the time in seconds within that clip.
- Every reason is one short plain sentence about why you chose it.

How to write the captions (Stronghold Precision Aerials voice): plain, confident, local. Short sentences. Say what the footage shows and who it is for. Write as a working drone pilot who knows this desert, not as an advertisement. Mention Cochise County in the Google Business Profile post and the YouTube description. Rules that never bend:
- Never name the drone maker or the drone model, or any camera brand.
- Never claim anything the footage does not show. No numbers that are not in the table, no named places, no addresses, no \"award-winning\" or \"best\" or \"the most\", no promises about results.
- No emoji. No hashtag spam: at most two hashtags on X and Bluesky, none elsewhere.
- Limits: gbp_post up to 1,200 characters; youtube_title up to 70; youtube_description up to 800; x up to 270; bluesky up to 290; alt_text up to 200 and plain description only.
If you cannot write a caption within these rules, leave that caption empty.

Always answer by calling the submit_picks tool, and nothing else.";

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "picks": {"type": "array", "items": {"type": "object", "properties": {
                "shot": {"type": "string", "description": "a shot id from the table, like 0042-03"},
                "in": {"type": "number", "description": "seconds within the clip"},
                "out": {"type": "number", "description": "seconds within the clip"},
                "role": {"type": "string", "enum": ROLES},
                "reason": {"type": "string"}
            }, "required": ["shot", "in", "out", "role", "reason"]}},
            "stills": {"type": "array", "items": {"type": "object", "properties": {
                "clip": {"type": "string", "description": "clip file stem"},
                "t": {"type": "number", "description": "seconds within the clip"},
                "reason": {"type": "string"}
            }, "required": ["clip", "t", "reason"]}},
            "captions": {"type": "object", "properties": {
                "gbp_post": {"type": "string"}, "youtube_title": {"type": "string"}, "youtube_description": {"type": "string"},
                "x": {"type": "string"}, "bluesky": {"type": "string"}, "alt_text": {"type": "string"}
            }, "required": ["gbp_post", "youtube_title", "youtube_description", "x", "bluesky", "alt_text"]}
        },
        "required": ["picks", "stills", "captions"]
    })
}

/// Build the request: overview, sheets (each labelled), table, taste notes.
/// `sheets` are `(label, prepared image)`; the overview comes first.
pub fn request(
    model: &str,
    idx: &ShotIndex,
    sheets: Vec<(String, Block)>,
    taste: Option<&str>,
) -> Req {
    let mut blocks = Vec::new();
    for (label, img) in sheets {
        blocks.push(Block::Text(label));
        blocks.push(img);
    }
    blocks.push(Block::Text(format!("Shot table:\n{}", shot_text(idx))));
    if let Some(t) = taste.map(str::trim).filter(|t| !t.is_empty()) {
        let t: String = t.chars().take(4000).collect();
        blocks.push(Block::Text(format!("The owner's taste notes:\n{t}")));
    }
    blocks.push(Block::Text(
        "Choose the picks and stills and write the captions. Call submit_picks.".into(),
    ));
    Req {
        model: model.into(),
        max_tokens: MAX_TOKENS,
        system: SYSTEM.into(),
        blocks,
        tool: Some(Tool {
            name: "submit_picks",
            description: "Submit the chosen shots, stills and captions for this flight.",
            schema: schema(),
        }),
    }
}

// ---------- validating the answer ----------

#[derive(Deserialize)]
struct AiPick {
    shot: String,
    #[serde(rename = "in")]
    t_in: f64,
    #[serde(rename = "out")]
    t_out: f64,
    #[serde(default)]
    role: String,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
struct AiStill {
    clip: String,
    t: f64,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
struct AiOut {
    #[serde(default)]
    picks: Vec<AiPick>,
    #[serde(default)]
    stills: Vec<AiStill>,
    #[serde(default)]
    captions: Captions,
}

const BRANDS: [&str; 8] = [
    "dji",
    "mavic",
    "hasselblad",
    "phantom",
    "inspire",
    "mini 4",
    "air 3",
    "matrice",
];

fn clean_caption(s: &str, max: usize, what: &str, warn: &mut Vec<String>) -> String {
    let t = s.trim();
    let low = t.to_ascii_lowercase();
    if BRANDS.iter().any(|b| low.contains(b)) {
        warn.push(format!("dropped the {what} caption: it named the drone"));
        return String::new();
    }
    if t.chars().count() > max {
        warn.push(format!("shortened the {what} caption to {max} characters"));
        let cut: String = t.chars().take(max).collect();
        return cut.trim_end().to_string();
    }
    t.to_string()
}

/// Check the model's JSON against the real shot index: unknown shots are
/// dropped, times are clamped into their shot, captions are policed.
pub fn validate(
    v: &Value,
    idx: &ShotIndex,
    flight: &str,
    source: &str,
) -> Result<(PicksFile, Vec<String>)> {
    let out: AiOut = serde_json::from_value(v.clone())
        .map_err(|e| anyhow::anyhow!("the answer did not match the expected shape: {e}"))?;
    let mut warn = Vec::new();
    let mut picks = Vec::new();
    let mut seen = HashSet::new();
    for p in out.picks {
        let Some(s) = idx.shots().find(|s| s.id == p.shot) else {
            warn.push(format!("dropped pick of unknown shot {}", p.shot));
            continue;
        };
        if !p.t_in.is_finite() || !p.t_out.is_finite() || !seen.insert(p.shot.clone()) {
            warn.push(format!("dropped pick {} (bad times or a repeat)", p.shot));
            continue;
        }
        let (a, b) = (p.t_in.max(s.start_s), p.t_out.min(s.end_s));
        let b = b.min(a + 20.0);
        if b - a < 1.0 {
            warn.push(format!(
                "dropped pick {}: less than a second inside the shot",
                p.shot
            ));
            continue;
        }
        let role = if ROLES.contains(&p.role.as_str()) {
            p.role
        } else {
            "detail".into()
        };
        picks.push(PickedShot {
            shot: s.id.clone(),
            clip: stem(&s.clip),
            tin: round1(a),
            out: round1(b),
            role,
            reason: p.reason.trim().chars().take(240).collect(),
        });
    }
    if picks.is_empty() {
        bail!("the answer had no usable picks");
    }
    let mut stills = Vec::new();
    for s in out.stills {
        let Some(c) = idx.clips.iter().find(|c| stem(&c.clip) == s.clip) else {
            warn.push(format!("dropped still from unknown clip {}", s.clip));
            continue;
        };
        if !s.t.is_finite() || s.t < 0.0 || s.t > c.secs {
            warn.push(format!(
                "dropped still at {} s in {}: outside the clip",
                s.t, s.clip
            ));
            continue;
        }
        stills.push(PickedStill {
            clip: s.clip,
            t: round1(s.t),
            reason: s.reason.trim().chars().take(240).collect(),
        });
    }
    let c = out.captions;
    let captions = Captions {
        gbp_post: clean_caption(&c.gbp_post, 1200, "Google post", &mut warn),
        youtube_title: clean_caption(&c.youtube_title, 100, "YouTube title", &mut warn),
        youtube_description: clean_caption(
            &c.youtube_description,
            1000,
            "YouTube description",
            &mut warn,
        ),
        x: clean_caption(&c.x, 280, "X", &mut warn),
        bluesky: clean_caption(&c.bluesky, 300, "Bluesky", &mut warn),
        alt_text: clean_caption(&c.alt_text, 250, "alt text", &mut warn),
    };
    Ok((
        PicksFile {
            version: 1,
            flight: flight.into(),
            source: source.into(),
            picks,
            stills,
            captions,
        },
        warn,
    ))
}
