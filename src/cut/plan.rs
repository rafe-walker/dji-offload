//! The edit list (`plan.json`), its presets and its validation.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PLAN_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub text: String,
    pub secs: f64,
}

/// Vertical crop: horizontal centre (0 = left edge, 1 = right edge) of the
/// 9:16 window at the start and end of the clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Crop {
    pub x_start: f64,
    pub x_end: f64,
}

fn one() -> f64 {
    1.0
}
fn half() -> f64 {
    0.5
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanClip {
    pub src: PathBuf,
    #[serde(rename = "in")]
    pub tin: f64,
    pub out: f64,
    #[serde(default = "one")]
    pub speed: f64,
    /// Seconds of crossfade from the previous clip (or the title card) into this one.
    #[serde(default = "half")]
    pub xfade: f64,
    #[serde(default)]
    pub crop: Option<Crop>,
}

fn fade_default() -> f64 {
    1.5
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Audio {
    pub src: PathBuf,
    /// Where in the music file to start, seconds.
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default = "fade_default")]
    pub fade_out: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub version: u32,
    pub preset: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(default)]
    pub lut: bool,
    #[serde(default)]
    pub title: Option<Card>,
    #[serde(default)]
    pub end_card: Option<Card>,
    pub clips: Vec<PlanClip>,
    #[serde(default)]
    pub audio: Option<Audio>,
}

impl Plan {
    pub fn load(path: &Path) -> Result<Plan> {
        let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&b)
            .with_context(|| format!("{} is not a valid edit list (plan.json)", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub max_secs: f64,
    pub max_mb: Option<f64>,
    pub card_secs: f64,
    pub xfade: f64,
}

pub const GBP30: Preset = Preset {
    name: "gbp30",
    width: 1920,
    height: 1080,
    fps: 30,
    max_secs: 30.0,
    max_mb: Some(75.0),
    card_secs: 2.0,
    xfade: 0.5,
};
pub const YT60: Preset = Preset {
    name: "yt60",
    width: 1920,
    height: 1080,
    fps: 30,
    max_secs: 60.0,
    max_mb: None,
    card_secs: 2.0,
    xfade: 0.5,
};
pub const YT60_4K: Preset = Preset {
    name: "yt60",
    width: 3840,
    height: 2160,
    fps: 30,
    max_secs: 60.0,
    max_mb: None,
    card_secs: 2.0,
    xfade: 0.5,
};
pub const VERTICAL15: Preset = Preset {
    name: "vertical15",
    width: 1080,
    height: 1920,
    fps: 30,
    max_secs: 15.0,
    max_mb: None,
    card_secs: 1.2,
    xfade: 0.4,
};

pub fn preset(name: &str, four_k: bool) -> Result<Preset> {
    Ok(match name.trim().to_ascii_lowercase().as_str() {
        "gbp30" => GBP30,
        "yt60" if four_k => YT60_4K,
        "yt60" => YT60,
        "vertical15" => VERTICAL15,
        other => bail!("unknown preset `{other}`; use gbp30, yt60 or vertical15"),
    })
}

/// The limits that go with a plan's preset name (custom has none).
pub fn limits_of(p: &Plan) -> Option<Preset> {
    match p.preset.as_str() {
        "gbp30" => Some(GBP30),
        "yt60" => Some(if p.width >= 3840 { YT60_4K } else { YT60 }),
        "vertical15" => Some(VERTICAL15),
        _ => None,
    }
}

/// Put a preset's size, frame rate and name on a plan.
pub fn apply_preset(p: &mut Plan, pr: Preset) {
    p.preset = pr.name.into();
    p.width = pr.width;
    p.height = pr.height;
    p.fps = pr.fps;
}

/// What the checks need to know about a media file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    pub duration: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Seconds a clip adds to the cut after speed.
pub fn clip_out_secs(c: &PlanClip) -> f64 {
    (c.out - c.tin) / c.speed
}

/// Crossfade actually used into segment `i` (>= 1) given the two lengths.
pub fn effective_xfade(want: f64, prev_len: f64, len: f64) -> f64 {
    let t = want.min(prev_len * 0.5).min(len * 0.5);
    if t < 0.02 { 0.0 } else { t }
}

/// Total length of the finished video.
pub fn total_secs(p: &Plan) -> f64 {
    let mut lens: Vec<(f64, f64)> = Vec::new(); // (length, wanted xfade into it)
    if let Some(t) = &p.title {
        lens.push((t.secs, 0.0));
    }
    for (i, c) in p.clips.iter().enumerate() {
        let x = if i == 0 && p.title.is_none() {
            0.0
        } else {
            c.xfade
        };
        lens.push((clip_out_secs(c), x));
    }
    if let Some(e) = &p.end_card {
        lens.push((e.secs, 0.5));
    }
    let mut total = 0.0;
    let mut prev = 0.0;
    for (k, (len, want)) in lens.iter().enumerate() {
        if k == 0 {
            total = *len;
        } else {
            total += len - effective_xfade(*want, prev, *len);
        }
        prev = *len;
    }
    total
}

/// Trim every clip's out point by the same factor so the cut is no longer than `max_secs`.
pub fn fit_to_max(p: &mut Plan, max_secs: f64) {
    let total = total_secs(p);
    if total <= max_secs || p.clips.is_empty() {
        return;
    }
    let content: f64 = p.clips.iter().map(clip_out_secs).sum();
    let extra = total - max_secs;
    let f = ((content - extra) / content).clamp(0.05, 1.0);
    for _ in 0..4 {
        for c in p.clips.iter_mut() {
            c.out = c.tin + (c.out - c.tin) * f;
        }
        let t = total_secs(p);
        if t <= max_secs + 0.01 {
            break;
        }
        // Crossfade shrinkage changes the sum a little; nudge again.
        let content: f64 = p.clips.iter().map(clip_out_secs).sum();
        let ff = ((content - (t - max_secs)) / content).clamp(0.05, 1.0);
        for c in p.clips.iter_mut() {
            c.out = c.tin + (c.out - c.tin) * ff;
        }
    }
}

fn even(v: u32) -> bool {
    v.is_multiple_of(2)
}

/// Check a plan. `probe` reads a media file's length and size. Returns every problem found.
pub fn validate(p: &Plan, probe: &dyn Fn(&Path) -> Result<Probe>) -> Result<(), Vec<String>> {
    let mut e: Vec<String> = Vec::new();
    if p.version != PLAN_VERSION {
        e.push(format!(
            "version must be {PLAN_VERSION}, found {}",
            p.version
        ));
    }
    if !(160..=7680).contains(&p.width)
        || !(160..=7680).contains(&p.height)
        || !even(p.width)
        || !even(p.height)
    {
        e.push(format!(
            "size {}x{} is not sane (160 to 7680, even numbers)",
            p.width, p.height
        ));
    }
    if !(10..=60).contains(&p.fps) {
        e.push(format!("fps {} is not sane (10 to 60)", p.fps));
    }
    if p.clips.is_empty() {
        e.push("the plan has no clips".into());
    }
    if p.clips.len() > 60 {
        e.push(format!("{} clips is too many (60 at most)", p.clips.len()));
    }
    for (name, c) in [("title", &p.title), ("end_card", &p.end_card)] {
        if let Some(c) = c {
            if c.text.trim().is_empty() || c.text.chars().count() > 80 {
                e.push(format!("{name}: text must be 1 to 80 characters"));
            }
            if !(0.5..=10.0).contains(&c.secs) {
                e.push(format!("{name}: secs must be 0.5 to 10"));
            }
        }
    }
    let vertical = p.height > p.width;
    for (i, c) in p.clips.iter().enumerate() {
        let n = i + 1;
        let tag = format!(
            "clip {n} ({})",
            c.src.file_name().unwrap_or_default().to_string_lossy()
        );
        if !(0.25..=8.0).contains(&c.speed) {
            e.push(format!("{tag}: speed {} must be 0.25 to 8", c.speed));
        }
        if !(0.0..=3.0).contains(&c.xfade) {
            e.push(format!("{tag}: xfade {} must be 0 to 3", c.xfade));
        }
        if c.tin < 0.0 || c.out <= c.tin {
            e.push(format!(
                "{tag}: in ({}) must be 0 or more and less than out ({})",
                c.tin, c.out
            ));
        }
        if let Some(k) = c.crop {
            if !vertical {
                e.push(format!(
                    "{tag}: crop only works for a vertical (portrait) size"
                ));
            }
            if !(0.0..=1.0).contains(&k.x_start) || !(0.0..=1.0).contains(&k.x_end) {
                e.push(format!(
                    "{tag}: crop x_start and x_end must be between 0 and 1"
                ));
            }
        }
        match probe(&c.src) {
            Ok(pr) => {
                if c.out > pr.duration + 0.05 {
                    e.push(format!(
                        "{tag}: out ({:.2}) is past the end of the clip ({:.2} s)",
                        c.out, pr.duration
                    ));
                }
                if pr.width.is_none() {
                    e.push(format!("{tag}: no video found in the file"));
                }
            }
            Err(err) => e.push(format!("{tag}: {err}")),
        }
    }
    if let Some(a) = &p.audio {
        if !(-40.0..=12.0).contains(&a.gain_db) || a.fade_out < 0.0 || a.start < 0.0 {
            e.push("audio: gain_db must be -40 to 12, fade_out and start 0 or more".into());
        }
        match probe(&a.src) {
            Ok(pr) if a.start >= pr.duration => e.push(format!(
                "audio: start ({}) is past the end of the music ({:.1} s)",
                a.start, pr.duration
            )),
            Ok(_) => {}
            Err(err) => e.push(format!("audio: {err}")),
        }
    }
    if e.is_empty() { Ok(()) } else { Err(e) }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sample() -> Plan {
        serde_json::from_str(
            r#"{ "version": 1, "preset": "gbp30", "width": 1920, "height": 1080, "fps": 30, "lut": true,
               "title": { "text": "Example Aerials", "secs": 2.0 },
               "end_card": { "text": "example.com", "secs": 2.0 },
               "clips": [ { "src": "/f/DJI_0001.MP4", "in": 12.0, "out": 18.0 },
                          { "src": "/f/DJI_0002.MP4", "in": 0.0, "out": 10.0, "speed": 2.0, "xfade": 1.0 } ],
               "audio": null }"#,
        )
        .unwrap()
    }

    fn probe_len(d: f64) -> impl Fn(&Path) -> Result<Probe> {
        move |p: &Path| {
            if p.to_string_lossy().contains("missing") {
                bail!("file not found");
            }
            Ok(Probe {
                duration: d,
                width: Some(3840),
                height: Some(2160),
            })
        }
    }

    #[test]
    fn contract_json_parses_with_defaults() {
        let p = sample();
        assert_eq!(p.clips[0].speed, 1.0);
        assert_eq!(p.clips[0].xfade, 0.5);
        assert_eq!(p.clips[0].tin, 12.0);
        assert!(p.audio.is_none() && p.clips[0].crop.is_none());
    }

    #[test]
    fn good_plan_validates() {
        assert!(validate(&sample(), &probe_len(60.0)).is_ok());
    }

    #[test]
    fn collects_every_problem() {
        let mut p = sample();
        p.width = 1921;
        p.fps = 240;
        p.clips[0].tin = 20.0;
        p.clips[1].src = "/f/missing.MP4".into();
        p.clips[1].speed = 0.0;
        p.clips[1].crop = Some(Crop {
            x_start: -1.0,
            x_end: 0.5,
        });
        let errs = validate(&p, &probe_len(60.0)).unwrap_err();
        let all = errs.join("\n");
        assert!(all.contains("size 1921x1080"), "{all}");
        assert!(all.contains("fps 240"), "{all}");
        assert!(all.contains("must be 0 or more and less than out"), "{all}");
        assert!(all.contains("file not found"), "{all}");
        assert!(all.contains("speed 0 must be"), "{all}");
        assert!(all.contains("crop only works for a vertical"), "{all}");
    }

    #[test]
    fn out_past_end_of_clip_is_caught() {
        let errs = validate(&sample(), &probe_len(15.0)).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.contains("clip 1") && e.contains("past the end")),
            "{errs:?}"
        );
    }

    #[test]
    fn empty_plan_and_bad_cards() {
        let mut p = sample();
        p.clips.clear();
        p.title = Some(Card {
            text: " ".into(),
            secs: 99.0,
        });
        let errs = validate(&p, &probe_len(60.0)).unwrap_err().join("\n");
        assert!(
            errs.contains("no clips")
                && errs.contains("title: text")
                && errs.contains("title: secs"),
            "{errs}"
        );
    }

    #[test]
    fn vertical_crop_range_is_checked() {
        let mut p = sample();
        p.width = 1080;
        p.height = 1920;
        p.clips[0].crop = Some(Crop {
            x_start: 0.2,
            x_end: 1.4,
        });
        let errs = validate(&p, &probe_len(60.0)).unwrap_err().join("\n");
        assert!(errs.contains("between 0 and 1"), "{errs}");
        p.clips[0].crop = Some(Crop {
            x_start: 0.2,
            x_end: 0.8,
        });
        assert!(validate(&p, &probe_len(60.0)).is_ok());
    }

    #[test]
    fn total_counts_cards_speed_and_crossfades() {
        let p = sample();
        // title 2 + clip1 6 (xfade .5 from title) + clip2 5 (xfade 1.0) + end 2 (xfade .5)
        let want = 2.0 + (6.0 - 0.5) + (5.0 - 1.0) + (2.0 - 0.5);
        assert!((total_secs(&p) - want).abs() < 1e-9, "{}", total_secs(&p));
    }

    #[test]
    fn fit_trims_proportionally_to_the_max() {
        let mut p = sample();
        p.clips[0].out = 40.0; // 28 s
        p.clips[1].out = 40.0; // 40 s at 2x = 20 s
        fit_to_max(&mut p, 30.0);
        assert!(total_secs(&p) <= 30.01, "{}", total_secs(&p));
        assert!(total_secs(&p) > 29.0);
        // ratio between the clips kept
        let r = clip_out_secs(&p.clips[0]) / clip_out_secs(&p.clips[1]);
        assert!((r - 28.0 / 20.0).abs() < 0.05, "{r}");
        // ins untouched
        assert_eq!(p.clips[0].tin, 12.0);
        // shorter plans are left alone
        let mut q = sample();
        let before = q.clone();
        fit_to_max(&mut q, 30.0);
        assert_eq!(q, before);
    }

    #[test]
    fn presets() {
        assert_eq!(preset("GBP30", false).unwrap().max_mb, Some(75.0));
        assert_eq!(preset("yt60", true).unwrap().width, 3840);
        assert_eq!(
            (VERTICAL15.width, VERTICAL15.height, VERTICAL15.max_secs),
            (1080, 1920, 15.0)
        );
        assert!(preset("tiktok", false).is_err());
        let mut p = sample();
        apply_preset(&mut p, VERTICAL15);
        assert_eq!(
            (p.width, p.height, p.preset.as_str()),
            (1080, 1920, "vertical15")
        );
        assert_eq!(limits_of(&p).unwrap().max_secs, 15.0);
    }
}
