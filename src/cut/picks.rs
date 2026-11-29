//! `picks.json` (the shared contract), the heuristic picker, and picks -> plan.

use super::plan::{self, Card, Crop, Plan, PlanClip, Preset};
use crate::shots::ShotIndex;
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
        let p: Picks = serde_json::from_slice(&b)
            .with_context(|| format!("{} is not a valid picks.json", path.display()))?;
        if p.version != 1 {
            bail!(
                "{}: picks version {} is not supported (expected 1)",
                path.display(),
                p.version
            );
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

// ---------- heuristic picker ----------

/// Shortest average piece in an auto-built plan, seconds.
const MIN_PIECE: f64 = 3.0;

/// The no-key picker, shared with `ai pick --heuristic` (it lives in
/// `ai::pick::heuristic`): scores by move confidence, smoothness, sharpness,
/// light (golden hour first), target coverage, with variety of moves, and
/// never take-off, landing or transit. Same signature as before.
pub fn heuristic_picks(flight_name: &str, index: &ShotIndex) -> Picks {
    crate::ai::pick::heuristic_for_secs(index, flight_name, crate::ai::pick::FILL_SECS)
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
            p.file_stem()
                .is_some_and(|s| s.to_string_lossy().to_ascii_lowercase() == want)
                || p.file_name()
                    .is_some_and(|s| s.to_string_lossy().to_ascii_lowercase() == want)
        })
        .with_context(|| format!("no clip called {stem} in {}", flight.display()))
}

/// Build an edit list from picks: order by role, drop the least important
/// pieces if the preset cannot hold them all, add cards. The renderer trims
/// whatever still runs over.
pub fn plan_from_picks(
    picks: &Picks,
    flight: &Path,
    pr: Preset,
    title: Option<&str>,
    end: Option<&str>,
) -> Result<Plan> {
    // Clip lengths (for filling the preset) come from a header-only ffprobe;
    // without ffprobe the picks are used exactly as given.
    let probe = super::find_ffprobe().ok();
    plan_from_picks_with(picks, flight, pr, title, end, &|p| {
        probe
            .as_ref()
            .and_then(|ff| super::probe_file(ff, p).ok())
            .map(|x| x.duration)
    })
}

/// Longest piece the filler will make out of one pick, seconds.
const MAX_PIECE: f64 = 8.0;

/// Stretch picks (out first, then in) so the cut fills the preset when the
/// clips have footage to spare; never past the preset length or `MAX_PIECE`.
fn fill_to_max(plan: &mut Plan, max_secs: f64, clip_len: &dyn Fn(&Path) -> Option<f64>) {
    let lens: Vec<Option<f64>> = plan.clips.iter().map(|c| clip_len(&c.src)).collect();
    for _ in 0..8 {
        let deficit = max_secs - 0.05 - plan::total_secs(plan);
        if deficit < 0.2 {
            return;
        }
        // headroom per clip in output seconds
        let room: Vec<f64> = plan
            .clips
            .iter()
            .zip(&lens)
            .map(|(c, l)| {
                let Some(l) = l else { return 0.0 };
                (((l - c.out).max(0.0) + c.tin) / c.speed)
                    .min((MAX_PIECE - plan::clip_out_secs(c)).max(0.0))
            })
            .collect();
        let total_room: f64 = room.iter().sum();
        if total_room < 0.05 {
            return;
        }
        let give = deficit.min(total_room);
        for (i, c) in plan.clips.iter_mut().enumerate() {
            let mut add = give * room[i] / total_room * c.speed; // source seconds
            if let Some(l) = lens[i] {
                let after = (l - c.out).max(0.0).min(add);
                c.out += after;
                add -= after;
                c.tin = (c.tin - add).max(0.0);
            }
            c.out = (c.out * 10.0).round() / 10.0;
            c.tin = (c.tin * 10.0).round() / 10.0;
        }
    }
}

pub fn plan_from_picks_with(
    picks: &Picks,
    flight: &Path,
    pr: Preset,
    title: Option<&str>,
    end: Option<&str>,
    clip_len: &dyn Fn(&Path) -> Option<f64>,
) -> Result<Plan> {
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
    // Picks are made for the longest preset: a shorter one drops the weakest
    // while what is left still fills it (the renderer trims the last bit).
    let net = |items: &[(&Pick, PathBuf)]| {
        items.iter().map(|(p, _)| p.out - p.tin).sum::<f64>() - pr.xfade * items.len() as f64
    };
    let weakest = |items: &[(&Pick, PathBuf)]| {
        (0..items.len()).min_by(|&a, &b| {
            keep_priority(&items[a].0.role)
                .cmp(&keep_priority(&items[b].0.role))
                .then(
                    (items[b].0.out - items[b].0.tin).total_cmp(&(items[a].0.out - items[a].0.tin)),
                )
        })
    };
    let too_long = |items: &[(&Pick, PathBuf)]| {
        let w = weakest(items).unwrap();
        let rest: f64 = items
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != w)
            .map(|(_, (p, _))| p.out - p.tin)
            .sum::<f64>()
            - pr.xfade * (items.len() - 1) as f64;
        net(items) > budget && rest >= budget
    };
    while items.len() > 2 && (too_many(items.len()) || too_long(&items)) {
        let worst = (0..items.len()).min_by(|&a, &b| {
            keep_priority(&items[a].0.role)
                .cmp(&keep_priority(&items[b].0.role))
                .then(
                    (items[b].0.out - items[b].0.tin).total_cmp(&(items[a].0.out - items[a].0.tin)),
                )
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
            crop: vertical.then_some(if i % 2 == 0 {
                Crop {
                    x_start: 0.35,
                    x_end: 0.65,
                }
            } else {
                Crop {
                    x_start: 0.65,
                    x_end: 0.35,
                }
            }),
        })
        .collect();
    let mut plan = Plan {
        version: plan::PLAN_VERSION,
        preset: pr.name.into(),
        width: pr.width,
        height: pr.height,
        fps: pr.fps,
        lut: true,
        title: title.filter(|t| !t.trim().is_empty()).map(|t| Card {
            text: t.trim().into(),
            secs: pr.card_secs,
        }),
        end_card: end.filter(|t| !t.trim().is_empty()).map(|t| Card {
            text: super::bare_url(t),
            secs: pr.card_secs,
        }),
        clips,
        audio: None,
    };
    fill_to_max(&mut plan, pr.max_secs, clip_len);
    plan::fit_to_max(&mut plan, pr.max_secs);
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shots::{ClipShots, Move, Shot};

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
            sun_in_frame: None,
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
            clips: vec![ClipShots {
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
            }],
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
        assert!(
            p.picks
                .iter()
                .all(|x| x.shot != "0001-01" && x.shot != "0001-07" && x.shot != "0001-04"),
            "{:?}",
            p.picks
        );
        assert_eq!(
            p.picks.len(),
            3,
            "orbit, pull-back, reveal; transit is avoided"
        );
        assert!(
            p.picks
                .iter()
                .all(|x| x.out - x.tin <= 6.0 + 1e-9 && x.out > x.tin)
        );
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
        let mk = |clip: &str, role: &str, tin: f64, out: f64| Pick {
            shot: "s".into(),
            clip: clip.into(),
            tin,
            out,
            role: role.into(),
            reason: String::new(),
        };
        let picks = Picks {
            version: 1,
            flight: "F".into(),
            source: "heuristic".into(),
            picks: vec![
                mk("DJI_0002_D", "closer", 0.0, 4.0),
                mk("DJI_0001_D", "hero", 5.0, 9.0),
                mk("dji_0001_d", "establish", 1.0, 5.0),
                mk("DJI_0002_D", "reveal", 20.0, 24.0),
                mk("DJI_0001_D", "detail", 30.0, 34.0),
                mk("DJI_0001_D", "detail", 31.0, 35.0),
                mk("DJI_0001_D", "detail", 32.0, 36.0),
                mk("DJI_0002_D", "orbit", 40.0, 44.0),
            ],
            stills: vec![],
            captions: Captions::default(),
        };
        // gbp30 keeps all eight (about 3 s each), ordered by role
        let p = plan_from_picks(
            &picks,
            d.path(),
            plan::GBP30,
            Some("Example Aerials"),
            Some("example.com"),
        )
        .unwrap();
        assert!(
            plan::total_secs(&p) <= 30.01 && plan::total_secs(&p) > 28.0,
            "{}",
            plan::total_secs(&p)
        );
        assert_eq!(p.width, 1920);
        let ins: Vec<f64> = p.clips.iter().map(|c| c.tin).collect();
        assert_eq!(ins, vec![1.0, 20.0, 40.0, 30.0, 31.0, 32.0, 5.0, 0.0]);
        assert!(p.clips.iter().all(|c| c.crop.is_none()));
        assert_eq!(p.title.as_ref().unwrap().text, "Example Aerials");
        // vertical15 cannot hold eight: the detail pieces go first
        let v = plan_from_picks(&picks, d.path(), plan::VERTICAL15, None, None).unwrap();
        assert!(plan::total_secs(&v) <= 15.01);
        let vins: Vec<f64> = v.clips.iter().map(|c| c.tin).collect();
        // five pieces of 4 s fill 15 s; the weakest are gone
        assert_eq!(vins.len(), 5);
        assert_eq!(
            vins.iter().filter(|t| (30.0..40.0).contains(*t)).count(),
            0,
            "all three details dropped"
        );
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
            picks: vec![Pick {
                shot: "s".into(),
                clip: "DJI_0099_D".into(),
                tin: 0.0,
                out: 3.0,
                role: "hero".into(),
                reason: String::new(),
            }],
            stills: vec![],
            captions: Captions::default(),
        };
        let e = plan_from_picks(&picks, d.path(), plan::GBP30, None, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("DJI_0099_D"), "{e}");
    }

    #[test]
    fn short_picks_are_stretched_to_fill_the_preset_without_going_over() {
        let d = flight_with_clips(&["DJI_0001_D.MP4", "DJI_0002_D.MP4"]);
        let mk = |clip: &str, role: &str, tin: f64, out: f64| Pick {
            shot: "s".into(),
            clip: clip.into(),
            tin,
            out,
            role: role.into(),
            reason: String::new(),
        };
        let picks = Picks {
            version: 1,
            flight: "f".into(),
            source: "heuristic".into(),
            picks: vec![
                mk("DJI_0001_D", "establish", 10.0, 13.0),
                mk("DJI_0001_D", "orbit", 30.0, 33.5),
                mk("DJI_0002_D", "hero", 20.0, 24.0),
                mk("DJI_0002_D", "detail", 12.0, 15.0),
                mk("DJI_0001_D", "reveal", 50.0, 53.0),
                mk("DJI_0002_D", "closer", 5.0, 8.0),
            ],
            stills: vec![],
            captions: Default::default(),
        };
        let plain = plan_from_picks_with(
            &picks,
            d.path(),
            plan::GBP30,
            Some("Example Aerials"),
            Some("example.com"),
            &|_| None,
        )
        .unwrap();
        let short = plan::total_secs(&plain);
        assert!(short < 25.0, "{short}");
        // clips have plenty of footage: the cut now lands close to 30 s, never over
        let filled = plan_from_picks_with(
            &picks,
            d.path(),
            plan::GBP30,
            Some("Example Aerials"),
            Some("example.com"),
            &|_| Some(60.0),
        )
        .unwrap();
        let t = plan::total_secs(&filled);
        assert!(t > 29.0 && t <= 30.0 + 1e-6, "{t}");
        assert!(
            filled
                .clips
                .iter()
                .all(|c| c.tin >= 0.0 && c.out <= 60.0 && c.out - c.tin <= MAX_PIECE + 0.11)
        );
        // a clip that ends right after the pick cannot be stretched past its end
        let tight = plan_from_picks_with(
            &picks,
            d.path(),
            plan::GBP30,
            Some("Example Aerials"),
            Some("example.com"),
            &|p| {
                Some(if p.ends_with("DJI_0002_D.MP4") {
                    25.0
                } else {
                    60.0
                })
            },
        )
        .unwrap();
        assert!(
            tight
                .clips
                .iter()
                .filter(|c| c.src.ends_with("DJI_0002_D.MP4"))
                .all(|c| c.out <= 25.0 + 1e-9)
        );
        assert!(plan::total_secs(&tight) <= 30.0 + 1e-6);
    }

    fn index_of(shots: Vec<Shot>) -> ShotIndex {
        let mut i = index();
        i.clips[0].shots = shots;
        i.clips[0].secs = 300.0;
        i
    }

    #[test]
    fn picks_cover_a_long_flight_and_each_preset_uses_what_it_can() {
        let kinds = [
            Move::Orbit,
            Move::Reveal,
            Move::PullBack,
            Move::TopDown,
            Move::Pan,
            Move::Hover,
        ];
        let shots: Vec<Shot> = (0..14)
            .map(|i| {
                shot(
                    "DJI_0001_D.MP4",
                    &format!("{:02}", i + 1),
                    10.0 + 20.0 * i as f64,
                    12.0,
                    kinds[i % kinds.len()],
                    0.9,
                )
            })
            .collect();
        let idx = index_of(shots);
        let p = heuristic_picks("Flight-1", &idx);
        let secs: f64 = p.picks.iter().map(|x| x.out - x.tin).sum();
        assert!(secs >= 55.0, "picks add up to {secs}");
        let d = flight_with_clips(&["DJI_0001_D.MP4"]);
        let g =
            plan_from_picks_with(&p, d.path(), plan::GBP30, None, None, &|_| Some(300.0)).unwrap();
        let y =
            plan_from_picks_with(&p, d.path(), plan::YT60, None, None, &|_| Some(300.0)).unwrap();
        let (tg, ty) = (plan::total_secs(&g), plan::total_secs(&y));
        assert!(tg > 27.0 && tg <= 30.0 + 1e-6, "gbp30 {tg}");
        assert!(ty > 55.0 && ty <= 60.0 + 1e-6, "yt60 {ty}");
        assert!(
            y.clips.len() > g.clips.len(),
            "yt60 uses more pieces: {} vs {}",
            y.clips.len(),
            g.clips.len()
        );
        // gbp30 keeps the strongest roles
        assert!(g.clips.len() >= 4);
    }

    #[test]
    fn a_short_or_transit_only_flight_still_gets_a_reasonable_cut() {
        // Mostly transit: nothing "usable" by the strict rule.
        let shots = vec![
            shot("DJI_0001_D.MP4", "01", 0.0, 6.0, Move::Takeoff, 0.9),
            shot("DJI_0001_D.MP4", "02", 6.0, 14.0, Move::Transit, 0.8),
            shot("DJI_0001_D.MP4", "03", 20.0, 9.0, Move::Transit, 0.8),
            shot("DJI_0001_D.MP4", "04", 29.0, 2.5, Move::Hover, 0.8),
            shot("DJI_0001_D.MP4", "05", 31.5, 8.0, Move::Landing, 0.9),
        ];
        let p = heuristic_picks("Flight-1", &index_of(shots));
        let secs: f64 = p.picks.iter().map(|x| x.out - x.tin).sum();
        assert!(secs >= 10.0, "{secs} s from {:?}", p.picks);
        assert!(
            p.picks
                .iter()
                .all(|x| x.shot != "0001-01" && x.shot != "0001-05"),
            "ground moves stay out when something better exists: {:?}",
            p.picks
        );
        // only ground moves at all: still something rather than an error
        let only = vec![
            shot("DJI_0001_D.MP4", "01", 0.0, 8.0, Move::Takeoff, 0.9),
            shot("DJI_0001_D.MP4", "02", 8.0, 8.0, Move::Landing, 0.9),
        ];
        assert!(
            !heuristic_picks("Flight-1", &index_of(only))
                .picks
                .is_empty()
        );
    }
}
