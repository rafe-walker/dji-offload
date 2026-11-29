//! Choosing shots and stills and writing captions: the `picks.json` contract,
//! the heuristic picker (no key needed), the AI request and its validation.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use super::client::{Block, Req, Tool};
use crate::shots::sun::{Light, Lit};
use crate::shots::windows::Window;
use crate::shots::{Move, Shot, ShotIndex, clock, ft, mph};

pub const ROLES: [&str; 6] = ["establish", "reveal", "orbit", "detail", "hero", "closer"];
pub const MAX_TOKENS: u32 = 4096;
/// More clips than this: the overview plus the first this many sheets.
pub const MAX_SHEETS: usize = 20;

pub use crate::cut::picks::{Captions, Pick as PickedShot, Picks as PicksFile, StillPick as PickedStill};

pub fn picks_path(flight: &Path) -> PathBuf {
    PicksFile::path(flight)
}

pub fn write(flight: &Path, p: &PicksFile) -> Result<PathBuf> {
    p.save(flight)
}

fn stem(clip: &str) -> String {
    Path::new(clip).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| clip.to_string())
}

pub fn flight_name(flight: &Path) -> String {
    flight.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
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

/// A shot that may be cut from: in the air and with at least one usable
/// window (steady flying, no spin in place, no tilt sweep).
fn usable(s: &Shot) -> bool {
    !matches!(s.kind, Move::Takeoff | Move::Landing) && !s.wins.is_empty()
}

/// 0..1 quality of a stretch of footage: above all how well it flies (the
/// window score: moving, steady, no spin or tilt), then sharpness, light,
/// how much shows the target, and how clear the move is.
pub fn win_score(s: &Shot, w: &Window, max_sharp: f64) -> f64 {
    let sharp = match (s.sharpness, max_sharp > 0.0) {
        (Some(x), true) => (x / max_sharp).clamp(0.0, 1.0),
        _ => 0.5,
    };
    let base = 0.45 * w.score.clamp(0.0, 1.0) + 0.10 * sharp + 0.20 * light_score(s.light) + 0.10 * s.on_target.unwrap_or(0.5) + 0.15 * s.confidence.clamp(0.0, 1.0);
    // Looking into the sun (disc, flare, washed-out frame): up to 80% off.
    base * (1.0 - 0.8 * s.sun_in_frame.unwrap_or(0.0).clamp(0.0, 1.0))
}

/// A shot's quality by its best window; 0 when it has none.
#[cfg_attr(not(test), allow(dead_code))] // the tests compare shots by it
pub fn score(s: &Shot, max_sharp: f64) -> f64 {
    s.wins.iter().map(|w| win_score(s, w, max_sharp)).fold(0.0, f64::max)
}

fn role_of(m: Move) -> &'static str {
    match m {
        Move::TopDown | Move::Climb | Move::Transit => "establish",
        Move::Reveal => "reveal",
        Move::Orbit => "orbit",
        Move::PullBack | Move::Descend => "closer",
        Move::Hover | Move::Pan | Move::Takeoff | Move::Landing => "detail",
    }
}

/// Enough picks to fill the longest preset (yt60); `cut` trims per preset.
pub const FILL_SECS: f64 = 60.0;
/// Most picks the filling picker returns.
const MAX_FILL_PICKS: usize = 16;
/// Most picks taken from one shot (a long pass has several good windows).
const MAX_PER_SHOT: usize = 2;

/// Pick from the shot index by score, with variety, at most `n_picks`.
#[cfg(test)]
pub fn heuristic(idx: &ShotIndex, flight: &str, n_picks: usize) -> PicksFile {
    heuristic_with(idx, flight, n_picks, f64::INFINITY)
}

/// Like `heuristic`, but keeps picking until the windows add up to about
/// `secs` of footage (or the good footage runs out), so a short preset can
/// drop the weakest picks and a long one has enough to use. Footage that
/// fails the window rules is never used, even when that leaves few picks.
pub fn heuristic_for_secs(idx: &ShotIndex, flight: &str, secs: f64) -> PicksFile {
    heuristic_with(idx, flight, MAX_FILL_PICKS, secs)
}

/// Every usable window, with its shot.
fn candidates(idx: &ShotIndex) -> Vec<(&Shot, Window)> {
    idx.shots().filter(|s| usable(s)).flat_map(|s| s.wins.iter().map(move |w| (s, *w))).collect()
}

fn heuristic_with(idx: &ShotIndex, flight: &str, n_picks: usize, fill_secs: f64) -> PicksFile {
    let all = candidates(idx);
    let max_sharp = idx.shots().filter_map(|s| s.sharpness).fold(0.0, f64::max);
    let mut left: Vec<(&Shot, Window, f64)> = all.into_iter().map(|(s, w)| (s, w, win_score(s, &w, max_sharp))).collect();
    let mut chosen: Vec<(&Shot, Window, f64)> = Vec::new();
    let mut have_secs = 0.0;
    // Greedy. Each pick of an already-used move is worth 15% less, of an
    // already-used shot 40% less, and a shot gives at most MAX_PER_SHOT.
    while chosen.len() < n_picks && have_secs < fill_secs {
        let adj = |(s, _, sc): &(&Shot, Window, f64)| {
            let same_move = chosen.iter().filter(|(c, _, _)| c.kind == s.kind).count() as i32;
            let same_shot = chosen.iter().filter(|(c, _, _)| c.id == s.id).count() as i32;
            sc * 0.85f64.powi(same_move) * 0.6f64.powi(same_shot)
        };
        left.retain(|(s, _, _)| chosen.iter().filter(|(c, _, _)| c.id == s.id).count() < MAX_PER_SHOT);
        let Some(i) = (0..left.len()).max_by(|a, b| adj(&left[*a]).total_cmp(&adj(&left[*b])).then(left[*b].1.t_in.total_cmp(&left[*a].1.t_in))) else { break };
        let c = left.remove(i);
        have_secs += c.1.t_out - c.1.t_in;
        chosen.push(c);
    }
    let best = chosen.iter().enumerate().max_by(|a, b| a.1.2.total_cmp(&b.1.2)).map(|(i, _)| i);
    let mut roles: Vec<&str> = chosen.iter().map(|(s, _, _)| role_of(s.kind)).collect();
    if let Some(b) = best.filter(|_| chosen.len() >= 3) {
        roles[b] = "hero";
    }
    if chosen.len() >= 3 {
        // chronological order decides the opener and the closer
        let mut chrono: Vec<usize> = (0..chosen.len()).collect();
        chrono.sort_by(|a, b| chosen[*a].0.clip.cmp(&chosen[*b].0.clip).then(chosen[*a].1.t_in.total_cmp(&chosen[*b].1.t_in)));
        if !roles.contains(&"establish") && let Some(i) = chrono.iter().copied().find(|i| Some(*i) != best) {
            roles[i] = "establish";
        }
        let closer = chrono.iter().rev().copied().find(|i| chosen[*i].0.kind == Move::PullBack && Some(*i) != best && roles[*i] != "establish").or_else(|| chrono.iter().rev().copied().find(|i| Some(*i) != best && roles[*i] != "establish"));
        if let Some(c) = closer {
            roles[c] = "closer";
        }
    }
    let mut picks: Vec<(usize, PickedShot)> = chosen
        .iter()
        .enumerate()
        .map(|(i, (s, w, sc))| {
            let role = roles[i];
            let r = format!("{} at {:.0} mph in {}, score {:.2}{}", s.kind.label(), mph(w.speed_ms), s.light.map(|l| l.label()).unwrap_or("unknown light"), sc, s.on_target.map(|t| format!(", {:.0}% on target", t * 100.0)).unwrap_or_default()) + if s.faces_sun() { ", faces the sun" } else { "" };
            let order = ROLES.iter().position(|x| *x == role).unwrap_or(3);
            (order, PickedShot { shot: s.id.clone(), clip: stem(&s.clip), tin: round1(w.t_in), out: round1(w.t_out), role: role.into(), reason: r })
        })
        .collect();
    picks.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.shot.cmp(&b.1.shot)).then(a.1.tin.total_cmp(&b.1.tin)));
    let stills = chosen
        .iter()
        .take(4)
        .map(|(s, w, sc)| PickedStill { clip: stem(&s.clip), t: round1((w.t_in + w.t_out) / 2.0), reason: format!("middle of a {} window, score {sc:.2}", s.kind.label()) })
        .collect();
    PicksFile { version: 1, flight: flight.into(), source: "heuristic".into(), picks: picks.into_iter().map(|p| p.1).collect(), stills, captions: Captions::default() }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

// ---------- the AI request ----------

/// The compact shot table. Only relative information: no GPS, no parcel,
/// no address, no flight-folder name.
pub fn shot_text(idx: &ShotIndex) -> String {
    let mut t = String::from("Only shots with usable windows are listed; everything else (hovering, spinning in place, tilting the camera, turnarounds, take-off, landing) has been left out on purpose.\n");
    t += "shot | clip | start | dur_s | move | conf | height_ft | speed_mph | smooth | light | sun | on_target | sharp | windows (in-out s, score, mph, spin deg/s)\n";
    for c in &idx.clips {
        for s in c.shots.iter().filter(|s| usable(s)) {
            let lit = s.lit.map(|l: Lit| l.label()).unwrap_or("-");
            let wins = s.wins.iter().map(|w| format!("{:.1}-{:.1} {:.2} {:.0}mph {:.1}", w.t_in, w.t_out, w.score, mph(w.speed_ms), w.yaw_dps)).collect::<Vec<_>>().join("; ");
            t += &format!(
                "{} | {} | {} | {:.1} | {} | {:.2} | {} | {:.0} | {} | {} | {} | {} | {} | {}\n",
                s.id,
                stem(&s.clip),
                clock(s.start_s),
                s.dur_s,
                s.kind.label(),
                s.confidence,
                s.height_m.map(|h| format!("{:.0}", ft(h))).unwrap_or_else(|| "-".into()),
                mph(s.speed_ms),
                s.smoothness.map(|x| format!("{x:.2}")).unwrap_or_else(|| "-".into()),
                s.light.map(|l| l.label()).unwrap_or("-"),
                lit,
                s.on_target.map(|x| format!("{:.0}%", x * 100.0)).unwrap_or_else(|| "-".into()),
                s.sharpness.map(|x| format!("{x:.0}")).unwrap_or_else(|| "-".into()),
                wins,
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
- What the owner wants is the drone flying: steady forward or sideways passes over the land, mountains, orchards and buildings, or a slow straight rise. Never footage of the drone sitting still while the camera spins round, swings up and down, or turns around between passes; those stretches are not in the table and must not be picked.
- Every pick must be one of the listed windows of a shot: use its in and out times as given (you may trim up to a second off either end). A long pass can give two picks from different windows.
- Use the pictures to judge what is in the frame: a strong subject (a mountain range, sunrise, orchard rows, a property), a good sky, nothing blurred, no props or shadow of the aircraft on the subject.
- Use the table for the rest: higher window scores fly more steadily; prefer good light (golden hour first, then daylight; hard midday sun last) and shots that show the target.
- Pick 4 to 8 picks in the order they should play, spread over the flight. Fewer good picks beat filling the list with weak ones. Roles: establish (wide opening pass that shows the place), reveal, orbit, detail (a slow close pass over a feature), hero (the single best pick), closer (the last pick, a pull-back or a slow rise works well). Use each role at most twice; one hero.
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
pub fn request(model: &str, idx: &ShotIndex, sheets: Vec<(String, Block)>, taste: Option<&str>) -> Req {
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
    blocks.push(Block::Text("Choose the picks and stills and write the captions. Call submit_picks.".into()));
    Req {
        model: model.into(),
        max_tokens: MAX_TOKENS,
        system: SYSTEM.into(),
        blocks,
        tool: Some(Tool { name: "submit_picks", description: "Submit the chosen shots, stills and captions for this flight.", schema: schema() }),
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

const BRANDS: [&str; 8] = ["dji", "mavic", "hasselblad", "phantom", "inspire", "mini 4", "air 3", "matrice"];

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

/// Models sometimes send a nested object or list as a JSON string, e.g.
/// `"captions": "{\"gbp_post\": ...}"` (seen from claude-opus-5-5 on
/// 2026-11-29). Decode such top-level strings so a good answer isn't thrown
/// away; anything that doesn't parse is left as is.
pub(crate) fn unstringify(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(map) = v.as_object_mut() {
        for val in map.values_mut() {
            if let Some(s) = val.as_str() {
                let t = s.trim();
                if (t.starts_with('{') || t.starts_with('['))
                    && let Ok(inner @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str::<Value>(t)
                {
                    *val = inner;
                }
            }
        }
    }
    v
}

/// Check the model's JSON against the real shot index: unknown shots and
/// picks outside a usable window are dropped, times snap to the window,
/// captions are policed.
pub fn validate(v: &Value, idx: &ShotIndex, flight: &str, source: &str) -> Result<(PicksFile, Vec<String>)> {
    let out: AiOut = serde_json::from_value(unstringify(v)).map_err(|e| anyhow::anyhow!("the answer did not match the expected shape: {e}"))?;
    let mut warn = Vec::new();
    let mut picks = Vec::new();
    let mut seen = HashSet::new();
    for p in out.picks {
        let Some(s) = idx.shots().find(|s| s.id == p.shot) else {
            warn.push(format!("dropped pick of unknown shot {}", p.shot));
            continue;
        };
        if !p.t_in.is_finite() || !p.t_out.is_finite() {
            warn.push(format!("dropped pick {} (bad times)", p.shot));
            continue;
        }
        // The telemetry decides where: snap to the shot's window that
        // overlaps the asked-for times most. No window, no pick.
        let overlap = |w: &Window| (p.t_out.min(w.t_out) - p.t_in.max(w.t_in)).max(0.0);
        let Some((wi, w)) = s.wins.iter().enumerate().filter(|(_, w)| overlap(w) >= 1.0).max_by(|a, b| overlap(a.1).total_cmp(&overlap(b.1))) else {
            warn.push(format!("dropped pick {}: not a steady flying window (hover, spin, tilt or turnaround), or less than a second inside one", p.shot));
            continue;
        };
        if !seen.insert((s.id.clone(), wi)) {
            warn.push(format!("dropped pick {}: same window picked twice", p.shot));
            continue;
        }
        // a trim of up to a second either end is allowed, never more
        let a = p.t_in.clamp(w.t_in, w.t_in + 1.0);
        let b = p.t_out.clamp(w.t_out - 1.0, w.t_out);
        let role = if ROLES.contains(&p.role.as_str()) { p.role } else { "detail".into() };
        picks.push(PickedShot { shot: s.id.clone(), clip: stem(&s.clip), tin: round1(a), out: round1(b), role, reason: p.reason.trim().chars().take(240).collect() });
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
            warn.push(format!("dropped still at {} s in {}: outside the clip", s.t, s.clip));
            continue;
        }
        stills.push(PickedStill { clip: s.clip, t: round1(s.t), reason: s.reason.trim().chars().take(240).collect() });
    }
    let c = out.captions;
    let captions = Captions {
        gbp_post: clean_caption(&c.gbp_post, 1200, "Google post", &mut warn),
        youtube_title: clean_caption(&c.youtube_title, 100, "YouTube title", &mut warn),
        youtube_description: clean_caption(&c.youtube_description, 1000, "YouTube description", &mut warn),
        x: clean_caption(&c.x, 280, "X", &mut warn),
        bluesky: clean_caption(&c.bluesky, 300, "Bluesky", &mut warn),
        alt_text: clean_caption(&c.alt_text, 250, "alt text", &mut warn),
    };
    Ok((PicksFile { version: 1, flight: flight.into(), source: source.into(), picks, stills, captions }, warn))
}
