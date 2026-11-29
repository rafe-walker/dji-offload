//! `picks.json` (the shared contract), the heuristic picker, and picks -> plan.

use super::plan::{self, Card, Crop, Plan, PlanClip, Preset};
use crate::shots::{Move, Shot, ShotIndex};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PICKS_FILE: &str = ".dji-offload/picks.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pick {
    pub shot: String,
    pub clip: String,
    #[serde(rename = "in")]
    pub tin: f64,
    pub out: f64,
    pub role: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StillPick {
    pub clip: String,
    pub t: f64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Captions {
    #[serde(default)]
    pub gbp_post: String,
    #[serde(default)]
    pub youtube_title: String,
    #[serde(default)]
    pub youtube_description: String,
    #[serde(default)]
    pub x: String,
    #[serde(default)]
    pub bluesky: String,
    #[serde(default)]
    pub alt_text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Picks {
    pub version: u32,
    pub flight: String,
    pub source: String,
    pub picks: Vec<Pick>,
    #[serde(default)]
    pub stills: Vec<StillPick>,
    #[serde(default)]
    pub captions: Captions,
}

impl Picks {
    pub fn path(flight: &Path) -> PathBuf {
        flight.join(PICKS_FILE)
    }

    pub fn load(path: &Path) -> Result<Picks> {
        let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let p: Picks = serde_json::from_slice(&b).with_context(|| format!("{} is not a valid picks.json", path.display()))?;
        if p.version != 1 {
            bail!("{}: picks version {} is not supported (expected 1)", path.display(), p.version);
        }
        Ok(p)
    }

    pub fn save(&self, flight: &Path) -> Result<PathBuf> {
        let p = Self::path(flight);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        crate::imaging::write_atomic(&p, &serde_json::to_vec_pretty(self)?)?;
        Ok(p)
    }
}

// ---------- heuristic picker (swap point) ----------

/// Longest piece taken from one shot, seconds.
const MAX_PIECE: f64 = 6.0;
const MIN_SHOT: f64 = 3.0;
/// Shortest average piece in an auto-built plan, seconds.
const MIN_PIECE: f64 = 3.0;
const MAX_PICKS: usize = 6;

fn base_score(m: Move) -> f64 {
    match m {
        Move::Orbit | Move::Reveal => 3.0,
        Move::PullBack => 2.6,
        Move::TopDown => 2.0,
        Move::Pan => 1.5,
        Move::Climb | Move::Descend | Move::Hover => 1.0,
        Move::Transit => 0.8,
        Move::Takeoff | Move::Landing => 0.0,
    }
}

fn score(s: &Shot, max_sharp: f64) -> f64 {
    let sharp = match (s.sharpness, max_sharp > 0.0) {
        (Some(v), true) => v / max_sharp,
        _ => 0.5,
    };
    base_score(s.kind) * (0.5 + 0.5 * s.confidence) + s.smoothness.unwrap_or(0.5) + sharp + 1.5 * s.on_target.unwrap_or(0.0)
}

fn role_of(m: Move) -> &'static str {
    match m {
        Move::Reveal | Move::PullBack => "reveal",
        Move::Orbit => "orbit",
        Move::Transit => "establish",
        _ => "detail",
    }
}

/// Choose a cut from the shot index with simple rules: skip take-off and
/// landing, prefer orbits and reveals, steady, sharp, on-target shots; take
/// at most six pieces of up to six seconds. Replace this function (same
/// signature) to change the picker; nothing else depends on how it works.
pub fn heuristic_picks(flight_name: &str, index: &ShotIndex) -> Picks {
    let max_sharp = index.shots().filter_map(|s| s.sharpness).fold(0.0, f64::max);
    let mut cand: Vec<(&Shot, f64)> = index.shots().filter(|s| !s.kind.is_ground() && s.dur_s >= MIN_SHOT).map(|s| (s, score(s, max_sharp))).collect();
    cand.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    cand.truncate(MAX_PICKS);
    // chronological order for role assignment
    cand.sort_by(|a, b| a.0.clip.cmp(&b.0.clip).then(a.0.start_s.total_cmp(&b.0.start_s)));

    let best = cand.iter().enumerate().max_by(|a, b| a.1.1.total_cmp(&b.1.1)).map(|(i, _)| i);
    let mut roles: Vec<&str> = cand.iter().map(|(s, _)| role_of(s.kind)).collect();
    if let Some(b) = best {
        roles[b] = "hero";
    }
    if cand.len() > 2 {
        if let (false, Some(i)) = (roles.contains(&"establish"), (0..cand.len()).find(|&i| Some(i) != best)) {
            roles[i] = "establish";
        }
        let last = cand.len() - 1;
        let closer = (0..cand.len()).rev().find(|&i| cand[i].0.kind == Move::PullBack && Some(i) != best).unwrap_or(last);
        if Some(closer) != best && roles[closer] != "establish" {
            roles[closer] = "closer";
        }
    }
    let picks: Vec<Pick> = cand
        .iter()
        .zip(&roles)
        .map(|((s, sc), role)| {
            let len = s.dur_s.min(MAX_PIECE);
            let slack = s.dur_s - len;
            // orbits and holds: skip a moment of settling; reveals start at the beginning
            let off = if matches!(s.kind, Move::Reveal | Move::PullBack) { 0.0 } else { slack.min(1.0) };
            let tin = s.start_s + off;
            Pick {
                shot: s.id.clone(),
                clip: std::path::Path::new(&s.clip).file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                tin: crate::shots::round(tin, 2),
                out: crate::shots::round(tin + len, 2),
                role: role.to_string(),
                reason: format!("{} shot, score {:.1}", s.kind.label(), sc),
            }
        })
        .collect();
    let mut by_sharp: Vec<&(&Shot, f64)> = cand.iter().collect();
    by_sharp.sort_by(|a, b| b.1.total_cmp(&a.1));
    let stills = by_sharp
        .iter()
        .take(3)
        .map(|(s, _)| StillPick {
            clip: std::path::Path::new(&s.clip).file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            t: crate::shots::round((s.start_s + s.end_s) / 2.0, 1),
            reason: format!("middle of a {} shot", s.kind.label()),
        })
        .collect();
    Picks { version: 1, flight: flight_name.to_string(), source: "heuristic".into(), picks, stills, captions: Captions::default() }
}

// ---------- picks -> plan ----------

fn role_rank(r: &str) -> u8 {
    match r {
        "establish" => 0,
        "reveal" => 1,
        "orbit" => 2,
        "detail" => 3,
        "hero" => 4,
        "closer" => 5,
        _ => 3,
    }
}

/// How much we hate losing a pick when the cut is too long (higher = keep).
fn keep_priority(r: &str) -> u8 {
    match r {
        "closer" | "hero" => 5,
        "establish" => 4,
        "reveal" => 3,
        "orbit" => 2,
        _ => 1,
    }
}

/// Clip file for a stem (`DJI_0001_D`), matched on stem or full file name, any case.
pub fn resolve_clip(flight: &Path, stem: &str) -> Result<PathBuf> {
    let want = stem.to_ascii_lowercase();
    crate::grab::find_clips(flight)
        .into_iter()
        .find(|p| {
            p.file_stem().is_some_and(|s| s.to_string_lossy().to_ascii_lowercase() == want)
                || p.file_name().is_some_and(|s| s.to_string_lossy().to_ascii_lowercase() == want)
        })
        .with_context(|| format!("no clip called {stem} in {}", flight.display()))
}

/// Build an edit list from picks: order by role, drop the least important
/// pieces if the preset cannot hold them all, add cards. The renderer trims
/// whatever still runs over.
pub fn plan_from_picks(picks: &Picks, flight: &Path, pr: Preset, title: Option<&str>, end: Option<&str>) -> Result<Plan> {
    if picks.picks.is_empty() {
        bail!("picks.json has no picks");
    }
    let mut items: Vec<(&Pick, PathBuf)> = Vec::new();
    for p in &picks.picks {
        items.push((p, resolve_clip(flight, &p.clip)?));
    }
    items.sort_by_key(|(p, _)| role_rank(&p.role)); // stable: ties keep their given order
    let cards = title.map_or(0.0, |_| pr.card_secs) + end.map_or(0.0, |_| pr.card_secs);
    let budget = (pr.max_secs - cards).max(2.0);
    // Keep every piece unless the average piece would drop under MIN_PIECE seconds.
    let too_many = |n: usize| (budget + 0.5 * n as f64) / (n as f64) < MIN_PIECE;
    while items.len() > 2 && too_many(items.len()) {
        let worst = (0..items.len()).min_by(|&a, &b| {
            keep_priority(&items[a].0.role).cmp(&keep_priority(&items[b].0.role)).then((items[b].0.out - items[b].0.tin).total_cmp(&(items[a].0.out - items[a].0.tin)))
        });
        items.remove(worst.unwrap());
    }
    let vertical = pr.height > pr.width;
    let clips = items
        .iter()
        .enumerate()
        .map(|(i, (p, path))| PlanClip {
            src: path.clone(),
            tin: p.tin,
            out: p.out,
            speed: 1.0,
            xfade: pr.xfade,
            crop: vertical.then_some(if i % 2 == 0 { Crop { x_start: 0.35, x_end: 0.65 } } else { Crop { x_start: 0.65, x_end: 0.35 } }),
        })
        .collect();
    let mut plan = Plan {
        version: plan::PLAN_VERSION,
        preset: pr.name.into(),
        width: pr.width,
        height: pr.height,
        fps: pr.fps,
        lut: true,
        title: title.filter(|t| !t.trim().is_empty()).map(|t| Card { text: t.trim().into(), secs: pr.card_secs }),
        end_card: end.filter(|t| !t.trim().is_empty()).map(|t| Card { text: t.trim().into(), secs: pr.card_secs }),
        clips,
        audio: None,
    };
    plan::fit_to_max(&mut plan, pr.max_secs);
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shots::ClipShots;

    fn shot(clip: &str, no: &str, start: f64, dur: f64, kind: Move, conf: f64) -> Shot {
        Shot {
            id: format!("{}-{no}", &clip[4..8]),
            clip: clip.into(),
            no: no.into(),
            start_s: start,
            end_s: start + dur,
            dur_s: dur,
            start_local: None,
            kind,
            confidence: conf,
            height_m: None,
            climb_m: None,
            speed_ms: 3.0,
            max_speed_ms: 5.0,
            pitch_start: None,
            pitch_end: None,
            cam_heading: None,
            turn_deg: None,
            smoothness: Some(0.8),
            jitter_dps: None,
            sun_elevation: None,
            sun_azimuth: None,
            light: None,
            lit: None,
            on_target: Some(0.5),
            on_parcel: None,
            sharpness: None,
            orbit: None,
        }
    }

    pub fn index() -> ShotIndex {
        ShotIndex {
            schema: crate::shots::SCHEMA.into(),
            version: crate::shots::VERSION,
            flight: "Flight-1".into(),
            generated: "2026-11-28 12:00:00".into(),
            utc_offset_min: -420,
            target: None,
            sharpness_from: "none".into(),
            clips: vec![
                ClipShots {
                    clip: "DJI_0001_D.MP4".into(),
                    no: "0001".into(),
                    secs: 60.0,
                    size: 1,
                    has_gps: true,
                    from_log: false,
                    shots: vec![
                        shot("DJI_0001_D.MP4", "01", 0.0, 8.0, Move::Takeoff, 0.9),
                        shot("DJI_0001_D.MP4", "02", 8.0, 10.0, Move::Transit, 0.7),
                        shot("DJI_0001_D.MP4", "03", 18.0, 12.0, Move::Orbit, 0.95),
                        shot("DJI_0001_D.MP4", "04", 30.0, 2.0, Move::Hover, 0.9),
                        shot("DJI_0001_D.MP4", "05", 32.0, 9.0, Move::PullBack, 0.8),
                        shot("DJI_0001_D.MP4", "06", 41.0, 7.0, Move::Reveal, 0.8),
                        shot("DJI_0001_D.MP4", "07", 50.0, 10.0, Move::Landing, 0.9),
                    ],
                },
            ],
        }
    }

    #[test]
    fn contract_json_roundtrip_and_empty_captions() {
        let j = r#"{ "version": 1, "flight": "Flight-1", "source": "heuristic",
            "picks": [ { "shot": "0001-03", "clip": "DJI_0001_D", "in": 15.0, "out": 21.0, "role": "hero", "reason": "x" } ],
            "stills": [ { "clip": "DJI_0001_D", "t": 18.4, "reason": "y" } ],
            "captions": { "gbp_post": "", "youtube_title": "", "youtube_description": "", "x": "", "bluesky": "", "alt_text": "" } }"#;
        let p: Picks = serde_json::from_str(j).unwrap();
        assert_eq!(p.picks[0].tin, 15.0);
        let back = serde_json::to_string(&p).unwrap();
        assert!(back.contains("\"in\":15.0"));
    }

    #[test]
    fn heuristic_skips_ground_and_short_shots_and_assigns_roles() {
        let p = heuristic_picks("Flight-1", &index());
        assert_eq!(p.source, "heuristic");
        assert!(p.picks.iter().all(|x| x.shot != "0001-01" && x.shot != "0001-07" && x.shot != "0001-04"), "{:?}", p.picks);
        assert_eq!(p.picks.len(), 4);
        assert!(p.picks.iter().all(|x| x.out - x.tin <= MAX_PIECE + 1e-9 && x.out > x.tin));
        assert_eq!(p.picks.iter().filter(|x| x.role == "hero").count(), 1);
        assert_eq!(p.picks.iter().filter(|x| x.role == "closer").count(), 1);
        assert!(p.picks.iter().any(|x| x.role == "establish"));
        assert_eq!(p.picks[0].clip, "DJI_0001_D");
        assert!(!p.stills.is_empty());
    }

    fn flight_with_clips(names: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for n in names {
            std::fs::write(d.path().join(n), b"x").unwrap();
        }
        d
    }

    #[test]
    fn picks_become_an_ordered_plan_that_fits_the_preset() {
        let d = flight_with_clips(&["DJI_0001_D.MP4", "DJI_0002_D.MP4"]);
        let mk = |clip: &str, role: &str, tin: f64, out: f64| Pick { shot: "s".into(), clip: clip.into(), tin, out, role: role.into(), reason: String::new() };
        let picks = Picks {
            version: 1,
            flight: "F".into(),
            source: "heuristic".into(),
            picks: vec![
                mk("DJI_0002_D", "closer", 0.0, 10.0),
                mk("DJI_0001_D", "hero", 5.0, 15.0),
                mk("dji_0001_d", "establish", 1.0, 11.0),
                mk("DJI_0002_D", "reveal", 20.0, 30.0),
                mk("DJI_0001_D", "detail", 30.0, 40.0),
                mk("DJI_0001_D", "detail", 31.0, 41.0),
                mk("DJI_0001_D", "detail", 32.0, 42.0),
                mk("DJI_0002_D", "orbit", 40.0, 50.0),
            ],
            stills: vec![],
            captions: Captions::default(),
        };
        // gbp30 keeps all eight (about 3 s each), ordered by role
        let p = plan_from_picks(&picks, d.path(), plan::GBP30, Some("Example Aerials"), Some("example.com")).unwrap();
        assert!(plan::total_secs(&p) <= 30.01 && plan::total_secs(&p) > 28.0, "{}", plan::total_secs(&p));
        assert_eq!(p.width, 1920);
        let ins: Vec<f64> = p.clips.iter().map(|c| c.tin).collect();
        assert_eq!(ins, vec![1.0, 20.0, 40.0, 30.0, 31.0, 32.0, 5.0, 0.0]);
        assert!(p.clips.iter().all(|c| c.crop.is_none()));
        assert_eq!(p.title.as_ref().unwrap().text, "Example Aerials");
        // vertical15 cannot hold eight: the detail pieces go first
        let v = plan_from_picks(&picks, d.path(), plan::VERTICAL15, None, None).unwrap();
        assert!(plan::total_secs(&v) <= 15.01);
        let vins: Vec<f64> = v.clips.iter().map(|c| c.tin).collect();
        // six pieces of 3 s is the most that fits; two of three details are gone
        assert_eq!(vins.len(), 6);
        assert_eq!(vins.iter().filter(|t| (30.0..40.0).contains(*t)).count(), 1);
        assert!(v.clips.iter().all(|c| c.crop.is_some()));
        assert!(v.title.is_none());
        assert_ne!(v.clips[0].crop, v.clips[1].crop);
    }

    #[test]
    fn unknown_clip_is_an_error() {
        let d = flight_with_clips(&["DJI_0001_D.MP4"]);
        let picks = Picks {
            version: 1,
            flight: "F".into(),
            source: "heuristic".into(),
            picks: vec![Pick { shot: "s".into(), clip: "DJI_0099_D".into(), tin: 0.0, out: 3.0, role: "hero".into(), reason: String::new() }],
            stills: vec![],
            captions: Captions::default(),
        };
        let e = plan_from_picks(&picks, d.path(), plan::GBP30, None, None).unwrap_err().to_string();
        assert!(e.contains("DJI_0099_D"), "{e}");
    }
}
