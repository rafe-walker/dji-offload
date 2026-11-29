//! `dji-offload cut`: an edit list (`plan.json`) rendered by ffmpeg.
//!
//! The plan is plain JSON (see `plan.rs`); `picks.rs` can write one from a
//! flight's `picks.json`; `graph.rs` turns it into an ffmpeg command line.

pub mod graph;
pub mod picks;
pub mod plan;

use crate::config::Config;
use crate::stills::{self, ColorPlan};
use anyhow::{Context, Result, bail};
use graph::{Enc, Job, JobAudio, JobClip};
use image::{Rgb, RgbImage};
use plan::{Plan, Probe};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const GOLD: [u8; 3] = [0xC9, 0xA2, 0x27];
const NEAR_BLACK: [u8; 3] = [0x0B, 0x0B, 0x0C];

/// Everything the command line can say.
#[derive(Debug, Default, Clone)]
pub struct Args {
    pub plan: Option<PathBuf>,
    pub picks: Option<PathBuf>,
    pub auto: Option<PathBuf>,
    pub preset: Option<String>,
    pub four_k: bool,
    pub out: Option<PathBuf>,
    pub plan_only: bool,
    /// Test hook: multiply the output size (keeps tests fast).
    pub test_scale: Option<f64>,
}

// ---------- ffprobe ----------

fn find_ffprobe() -> Result<PathBuf> {
    stills::find_tool("ffprobe").context("ffprobe is not installed. Install ffmpeg with `brew install ffmpeg` (it comes with ffprobe).")
}

pub fn parse_probe(json: &str) -> Result<Probe> {
    let v: serde_json::Value = serde_json::from_str(json).context("reading ffprobe output")?;
    let duration = v["format"]["duration"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| v["format"]["duration"].as_f64());
    let st = v["streams"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["codec_type"] == "video"));
    Ok(Probe {
        duration: duration.context("the file has no length (not a media file?)")?,
        width: st.and_then(|s| s["width"].as_u64()).map(|w| w as u32),
        height: st.and_then(|s| s["height"].as_u64()).map(|w| w as u32),
    })
}

pub fn probe_file(ffprobe: &Path, p: &Path) -> Result<Probe> {
    if !p.is_file() {
        bail!("file not found: {}", p.display());
    }
    let o = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type,width,height",
            "-of",
            "json",
        ])
        .arg(p)
        .output()
        .context("running ffprobe")?;
    if !o.status.success() {
        bail!("ffprobe could not read {}", p.display());
    }
    parse_probe(&String::from_utf8_lossy(&o.stdout))
}

// ---------- cards ----------

/// `https://example.com/` -> `example.com`: brand style on a card is the bare
/// domain. Text that is not a web address is returned trimmed and unchanged.
pub fn bare_url(text: &str) -> String {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    for scheme in ["https://", "http://"] {
        if lower.starts_with(scheme) {
            return t[scheme.len()..].trim_end_matches('/').to_string();
        }
    }
    t.to_string()
}

/// A title or end card: gold text on near-black, centred. Text shrinks to fit.
/// A web address is drawn as the bare domain (no `https://`, no trailing slash).
pub fn draw_card(text: &str, w: u32, h: u32) -> RgbImage {
    use crate::imaging::{draw_text, text_width};
    let text = bare_url(text);
    let text = text.as_str();
    let mut img = RgbImage::from_pixel(w, h, Rgb(NEAR_BLACK));
    let mut px = (h.min(w) as f32 * 0.085).max(8.0);
    let max_w = w as f32 * 0.84;
    while px > 8.0 && text_width(text, px) as f32 > max_w {
        px -= 2.0;
    }
    let tw = text_width(text, px) as i32;
    let x = (w as i32 - tw) / 2;
    let y = (h as f32 * 0.5 - px * 0.55) as i32;
    draw_text(&mut img, x, y, text, px, GOLD);
    // thin gold rule under the text
    let rule_y = y + (px * 1.35) as i32;
    let rule_w = (tw as f32 * 0.35) as i32;
    let t = ((h as f32 * 0.004).round() as i32).max(1);
    for yy in rule_y..rule_y + t {
        for xx in (w as i32 - rule_w) / 2..(w as i32 + rule_w) / 2 {
            if xx >= 0 && yy >= 0 && (xx as u32) < w && (yy as u32) < h {
                img.put_pixel(xx as u32, yy as u32, Rgb(GOLD));
            }
        }
    }
    img
}

// ---------- sources and colour ----------

/// What to read for a clip and whether to apply the LUT.
pub fn source_for(
    plan_lut: bool,
    clip: &Path,
    lut: Option<&Path>,
    notes: &mut Vec<String>,
) -> (PathBuf, Option<PathBuf>) {
    let flight = clip.parent().unwrap_or_else(|| Path::new("."));
    let ready = crate::editcopy::out_path(flight, clip);
    if ready.is_file() {
        return (ready, None);
    }
    if !plan_lut {
        return (clip.to_path_buf(), None);
    }
    let color_md = crate::video::srt_path(clip)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| {
            crate::video::parse_srt_frames(&t)
                .iter()
                .find_map(|f| f.color_md.clone())
        });
    match stills::plan_color(color_md.as_deref(), lut, false) {
        ColorPlan::Apply(l) => (clip.to_path_buf(), Some(l)),
        ColorPlan::DlogMNoLut => {
            notes.push(format!("{}: D-Log M but no colour fix is set, so it will look flat. Run `dji-offload set dlogm-lut /path/to/file.cube`.", clip.file_name().unwrap_or_default().to_string_lossy()));
            (clip.to_path_buf(), None)
        }
        _ => (clip.to_path_buf(), None),
    }
}

// ---------- encoder and rates ----------

fn has_videotoolbox(ffmpeg: &Path) -> bool {
    cfg!(target_os = "macos")
        && Command::new(ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("h264_videotoolbox"))
            .unwrap_or(false)
}

/// Video bitrate ceiling in kbit/s: a size budget when the preset has one, else a sane default.
pub fn rate_cap_kbps(
    width: u32,
    height: u32,
    secs: f64,
    max_mb: Option<f64>,
    has_audio: bool,
) -> u32 {
    let default = if width.max(height) > 2500 {
        60_000
    } else {
        20_000
    };
    match max_mb {
        Some(mb) => {
            let total_kbit = mb * 0.9 * 8000.0; // 10% headroom for the container and audio
            let audio = if has_audio { 160.0 * secs } else { 0.0 };
            let v = ((total_kbit - audio) / secs.max(1.0)) as u32;
            v.clamp(1000, default)
        }
        None => default,
    }
}

// ---------- running ffmpeg ----------

fn spawn(ffmpeg: &Path, a: &[String]) -> std::io::Result<std::process::Child> {
    let go = |nice: bool| {
        let mut c = if nice {
            let mut c = Command::new("nice");
            c.args(["-n", "10"]).arg(ffmpeg);
            c
        } else {
            Command::new(ffmpeg)
        };
        c.args(a)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    go(true).or_else(|_| go(false))
}

/// `out_time_us=1234567` or `out_time_ms=...` (microseconds despite the name) -> seconds.
pub fn progress_secs(line: &str) -> Option<f64> {
    let v = line
        .strip_prefix("out_time_us=")
        .or_else(|| line.strip_prefix("out_time_ms="))?;
    v.trim().parse::<f64>().ok().map(|us| us / 1e6)
}

fn run_ffmpeg(ffmpeg: &Path, a: &[String], total: f64, quiet: bool) -> Result<()> {
    let mut child = spawn(ffmpeg, a).context("starting ffmpeg")?;
    let mut err = child.stderr.take().unwrap();
    let t = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let out = child.stdout.take().unwrap();
    let mut last = -1i32;
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        if let Some(s) = progress_secs(&line) {
            let pct = ((s / total) * 100.0).clamp(0.0, 100.0) as i32;
            if pct != last && !quiet {
                eprint!("\rrendering {pct:>3}%");
                last = pct;
            }
        }
    }
    let status = child.wait()?;
    let stderr = t.join().unwrap_or_default();
    if !quiet && last >= 0 {
        eprintln!();
    }
    if !status.success() {
        let tail: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
        bail!(
            "ffmpeg failed: {}",
            tail[tail.len().saturating_sub(4)..].join(" | ")
        );
    }
    Ok(())
}

// ---------- render ----------

#[derive(Debug)]
pub struct Rendered {
    pub out: PathBuf,
    pub secs: f64,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    pub max_mb: Option<f64>,
    pub notes: Vec<String>,
}

pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Tools {
    pub fn find() -> Result<Tools> {
        Ok(Tools {
            ffmpeg: stills::find_tool("ffmpeg").context(stills::FFMPEG_HINT)?,
            ffprobe: find_ffprobe()?,
        })
    }
}

fn scaled(v: u32, f: f64) -> u32 {
    (((v as f64 * f) / 2.0).round() as u32 * 2).max(2)
}

/// Validate and render a plan to `out`.
pub fn render(
    mut p: Plan,
    out: &Path,
    lut: Option<&Path>,
    test_scale: Option<f64>,
    quiet: bool,
    tools: &Tools,
) -> Result<Rendered> {
    plan::validate(&p, &|f| probe_file(&tools.ffprobe, f))
        .map_err(|e| anyhow::anyhow!("the plan has problems:\n  - {}", e.join("\n  - ")))?;
    for c in p.clips.iter_mut() {
        // out points a hair past the end (container rounding) are fine; the clamp keeps ffmpeg from waiting
        c.out = c.out.max(c.tin + 0.1);
    }
    let limits = plan::limits_of(&p);
    if let Some(l) = limits {
        plan::fit_to_max(&mut p, l.max_secs);
    }
    if let Some(f) = test_scale {
        p.width = scaled(p.width, f);
        p.height = scaled(p.height, f);
    }
    let mut notes = Vec::new();
    let tmp = std::env::temp_dir().join(format!(
        "dji-offload-cut-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&tmp)?;
    let result = (|| -> Result<Rendered> {
        let card = |name: &str, c: &Option<plan::Card>| -> Result<Option<(PathBuf, f64)>> {
            match c {
                None => Ok(None),
                Some(c) => {
                    let path = tmp.join(format!("{name}.png"));
                    draw_card(&c.text, p.width, p.height)
                        .save(&path)
                        .with_context(|| format!("writing {}", path.display()))?;
                    Ok(Some((path, c.secs)))
                }
            }
        };
        let clips: Vec<JobClip> = p
            .clips
            .iter()
            .map(|c| {
                let (src, l) = source_for(p.lut, &c.src, lut, &mut notes);
                JobClip {
                    src,
                    tin: c.tin,
                    src_secs: c.out - c.tin,
                    speed: c.speed,
                    xfade: c.xfade,
                    crop: c.crop,
                    lut: l,
                }
            })
            .collect();
        let job = Job {
            width: p.width,
            height: p.height,
            fps: p.fps,
            title: card("title", &p.title)?,
            clips,
            end: card("end", &p.end_card)?,
            audio: p.audio.as_ref().map(|a| JobAudio {
                src: a.src.clone(),
                start: a.start,
                gain_db: a.gain_db,
                fade_out: a.fade_out,
            }),
        };
        let total = graph::total_secs(&job);
        if let Some(d) = out.parent() {
            std::fs::create_dir_all(d)?;
        }
        let part = out.with_extension("mp4.part");
        let vt = has_videotoolbox(&tools.ffmpeg);
        let max_mb = limits.and_then(|l| l.max_mb);
        let mut cap = rate_cap_kbps(p.width, p.height, total, max_mb, job.audio.is_some());
        let mut tries = 0;
        let mut size;
        loop {
            let enc = if vt {
                Enc::Videotoolbox {
                    kbps: cap.min(if p.width.max(p.height) > 2500 {
                        40_000
                    } else {
                        16_000
                    }),
                }
            } else {
                Enc::X264 { maxrate_kbps: cap }
            };
            let a = graph::args(&job, enc, &part);
            if let Err(e) = run_ffmpeg(&tools.ffmpeg, &a, total, quiet) {
                if vt {
                    notes.push("hardware encoder failed, used the software one".into());
                    run_ffmpeg(
                        &tools.ffmpeg,
                        &graph::args(&job, Enc::X264 { maxrate_kbps: cap }, &part),
                        total,
                        quiet,
                    )?;
                } else {
                    return Err(e);
                }
            }
            size = std::fs::metadata(&part)?.len();
            tries += 1;
            match max_mb {
                Some(mb) if size as f64 > mb * 1_000_000.0 && tries < 3 => {
                    cap = (cap as f64 * 0.7) as u32;
                    notes.push(format!(
                        "first pass was {:.1} MB, over the {mb} MB limit; trying again smaller",
                        size as f64 / 1e6
                    ));
                }
                Some(mb) if size as f64 > mb * 1_000_000.0 => {
                    bail!("could not get the video under {mb} MB")
                }
                _ => break,
            }
        }
        std::fs::rename(&part, out).with_context(|| format!("writing {}", out.display()))?;
        let secs = probe_file(&tools.ffprobe, out)
            .map(|p| p.duration)
            .unwrap_or(total);
        Ok(Rendered {
            out: out.to_path_buf(),
            secs,
            bytes: size,
            width: p.width,
            height: p.height,
            max_mb,
            notes,
        })
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

pub fn summary(r: &Rendered) -> String {
    let mb = r.bytes as f64 / 1e6;
    let lim = r
        .max_mb
        .map(|m| format!(" (limit {m} MB)"))
        .unwrap_or_default();
    format!(
        "{}\n{:.1} s, {}x{}, {:.1} MB{lim}",
        r.out.display(),
        r.secs,
        r.width,
        r.height,
        mb
    )
}

// ---------- command ----------

fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn flight_of_picks(p: &Path) -> PathBuf {
    // <flight>/.dji-offload/picks.json
    p.parent()
        .and_then(|d| {
            if d.file_name().is_some_and(|n| n == ".dji-offload") {
                d.parent()
            } else {
                None
            }
        })
        .or_else(|| p.parent())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn lut_of(cfg: &Config) -> Option<PathBuf> {
    (!cfg.dlogm_lut.is_empty())
        .then(|| PathBuf::from(&cfg.dlogm_lut))
        .filter(|p| p.is_file())
}

fn index_for(flight: &Path, cfg: &Config) -> crate::shots::ShotIndex {
    let clips = crate::grab::find_clips(flight);
    if let Some(i) = crate::shots::ShotIndex::load(flight).filter(|i| i.is_current(&clips)) {
        return i;
    }
    eprintln!("indexing the flight (no shot index yet)...");
    let logs = crate::pointing::LogLookup::open(
        &crate::logs::Paths::from_config(cfg).decoded_dir(),
        cfg.log_utc_offset_minutes,
    );
    let o = crate::shots::IndexOpts {
        logs: (!logs.is_empty()).then_some(&logs),
        aim: None,
        target_label: None,
        utc_offset_min: cfg.log_utc_offset_minutes,
        ffmpeg: None,
        lut: None,
        no_frames: true,
    };
    let idx = crate::shots::index_flight(flight, &o, &|_| {});
    let _ = idx.save(flight);
    idx
}

pub fn run(a: Args, cfg: &Config) -> Result<()> {
    let from_picks = a.picks.is_some() || a.auto.is_some();
    if a.plan.is_some() == from_picks {
        bail!("give either a plan.json, or --picks FILE, or --auto FLIGHT");
    }
    let pr_name = a.preset.clone();
    let (mut plan, flight, default_name) = if let Some(pf) = &a.plan {
        (
            Plan::load(pf)?,
            None,
            pf.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "cut".into()),
        )
    } else {
        let pr = plan::preset(pr_name.as_deref().unwrap_or("gbp30"), a.four_k)?;
        let (flight, picks) = if let Some(f) = &a.auto {
            let existing = picks::Picks::path(f);
            let picks = if existing.is_file() {
                picks::Picks::load(&existing)?
            } else {
                let idx = index_for(f, cfg);
                let name = f
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let p = picks::heuristic_picks(&name, &idx);
                let path = p.save(f)?;
                eprintln!(
                    "no picks.json yet; chose shots by simple rules and saved {}",
                    path.display()
                );
                p
            };
            (f.clone(), picks)
        } else {
            let pf = a.picks.clone().unwrap();
            (flight_of_picks(&pf), picks::Picks::load(&pf)?)
        };
        let title = (!cfg.brand.name.trim().is_empty()).then(|| cfg.brand.name.clone());
        let end = (!cfg.brand.url.trim().is_empty()).then(|| cfg.brand.url.clone());
        let mut p = picks::plan_from_picks(&picks, &flight, pr, title.as_deref(), end.as_deref())?;
        p.lut = true;
        (p, Some(flight), format!("{}_{}", pr.name, stamp()))
    };
    if let (true, Some(n)) = (a.plan.is_some(), &pr_name) {
        plan::apply_preset(&mut plan, plan::preset(n, a.four_k)?);
    }
    let ext_default = |ext: &str| -> PathBuf {
        match (&flight, &a.plan) {
            (Some(f), _) => f.join("Cuts").join(format!("{default_name}.{ext}")),
            (None, Some(pf)) => pf.with_file_name(format!("{default_name}.{ext}")),
            _ => PathBuf::from(format!("{default_name}.{ext}")),
        }
    };
    if a.plan_only {
        let path = a.out.clone().unwrap_or_else(|| ext_default("plan.json"));
        plan.save(&path)?;
        println!("{}", path.display());
        return Ok(());
    }
    let out = a.out.clone().unwrap_or_else(|| ext_default("mp4"));
    let tools = Tools::find()?;
    let lut = lut_of(cfg);
    let r = render(plan, &out, lut.as_deref(), a.test_scale, false, &tools)?;
    for n in &r.notes {
        eprintln!("note: {n}");
    }
    println!("{}", summary(&r));
    Ok(())
}

#[cfg(test)]
mod tests;
