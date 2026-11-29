//! The Still Grabber engine: everything behind the "Grab stills" window that
//! is not the window itself, so it runs (and is tested) on any OS.
//!
//! - which clips a flight has, and what to call them;
//! - the preview cache beside each flight (`.dji-offload/proxy/`): a small
//!   proxy video, a filmstrip and per-frame sharpness, made with ffmpeg;
//! - the exact preview frame and the full-resolution grab, from the original
//!   clip (never modified), with the LUT and the clip's telemetry;
//! - where stills are saved and how they are named;
//! - clips cut from the original between two frames, full size, LUT
//!   applied, no camera metadata.

pub mod ffmpeg;
pub mod range;
pub mod score;
pub mod serve;
pub mod session;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::stills::{self, ColorPlan, StillMeta};
use crate::video::{self, SrtFrame};
use ffmpeg::{Encoder, StripPlan};

/// Bump when the cache format or the proxy recipe changes.
const CACHE_VERSION: u32 = 1;

// ---------- clips ----------

/// Video clips directly in a flight folder, in name (= time) order.
pub fn find_clips(flight: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(flight)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy().to_uppercase();
            !n.starts_with('.') && (n.ends_with(".MP4") || n.ends_with(".MOV")) && p.is_file()
        })
        .collect();
    v.sort();
    v
}

/// The clip's counter, as the camera shows it: `DJI_20261128154132_0143_D.MP4` -> `0143`.
pub fn clip_no(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let base = match stem.rsplit_once('_') {
        Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_alphabetic()) => head.to_string(),
        _ => stem.clone(),
    };
    let digits: String = base.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    if digits.len() >= 3 {
        return digits[digits.len().saturating_sub(4)..].to_string();
    }
    let clean: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    clean.trim_matches('-').chars().take(24).collect()
}

/// `6K`, `4K`, `2.7K`, `1080p`.
pub fn size_label(w: u32, h: u32) -> String {
    let long = w.max(h);
    match long {
        0 => String::new(),
        l if l >= 5700 => "6K".into(),
        l if l >= 5000 => "5K".into(),
        l if l >= 3800 => "4K".into(),
        l if l >= 2600 => "2.7K".into(),
        l if l >= 1900 => "1080p".into(),
        _ => format!("{}p", w.min(h)),
    }
}

/// `D-Log M`, `HLG`, `D-Log` or nothing for a normal profile.
pub fn color_label(color_md: Option<&str>) -> Option<String> {
    let c = color_md?.trim();
    if stills::is_dlog_m(c) {
        Some("D-Log M".into())
    } else if stills::is_hlg(c) {
        Some("HLG".into())
    } else if c.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase().starts_with("dlog") {
        Some("D-Log".into())
    } else {
        None
    }
}

/// A clip as the window lists it.
#[derive(Debug, Clone, Serialize)]
pub struct ClipInfo {
    pub id: usize,
    /// Index into the session's flights.
    pub flight: usize,
    pub name: String,
    pub no: String,
    pub secs: f64,
    pub fps: f64,
    pub frames: u64,
    pub w: u32,
    pub h: u32,
    pub size: String,
    /// Megapixels of a grabbed still.
    pub mp: f64,
    pub color: Option<String>,
    /// LUT applied to previews and stills.
    pub lut: bool,
    /// A colour warning to show, if any.
    pub color_note: Option<String>,
    /// Shot on a tele lens (35 mm equivalent focal length over 50 mm).
    pub tele: bool,
    pub srt: bool,
    /// Stills of this clip already in the stills folder.
    pub grabbed: usize,
    /// Clips of this clip already in the clips folder.
    pub cut: usize,
}

/// A clip with its files, kept on the Rust side.
#[derive(Debug, Clone)]
pub struct Clip {
    pub info: ClipInfo,
    pub src: PathBuf,
    pub cache: CachePaths,
    /// The LUT to apply (D-Log M with a LUT set).
    pub lut: Option<PathBuf>,
    pub srt: Vec<SrtFrame>,
}

/// Read a clip: container info, the SRT, the colour decision.
pub fn load_clip(id: usize, flight: usize, src: &Path, cache_dir: &Path, lut: Option<&Path>, stills_dir: &Path, clips_dir: &Path) -> Clip {
    let probe = video::probe(src);
    let mut srt: Vec<SrtFrame> = video::srt_path(src)
        .and_then(|p| fs::read(p).ok())
        .map(|b| video::parse_srt_frames(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    srt.sort_by_key(|f| f.start_ms);
    let secs = probe.secs.or_else(|| srt.last().map(|f| f.end_ms as f64 / 1000.0)).unwrap_or(0.0);
    let fps = probe.fps.filter(|f| *f > 1.0 && *f < 1000.0).unwrap_or(30.0);
    let (w, h) = (probe.width.unwrap_or(0), probe.height.unwrap_or(0));
    let color_md = srt.iter().find_map(|f| f.color_md.as_deref());
    let plan = stills::plan_color(color_md, lut, false);
    let color_note = match &plan {
        ColorPlan::DlogMNoLut => Some("D-Log M without a LUT: stills come out flat. Set one with `dji-offload set dlogm-lut FILE.cube`.".into()),
        ColorPlan::DlogOther => Some("D-Log (not D-Log M): no LUT fits, so stills come out flat.".into()),
        ColorPlan::Hlg => Some("HLG: stills may look off on a normal screen.".into()),
        _ => None,
    };
    let lut = match plan {
        ColorPlan::Apply(p) => Some(p),
        _ => None,
    };
    let no = clip_no(src);
    let focal = srt.iter().find_map(|f| f.focal_len);
    let info = ClipInfo {
        id,
        flight,
        name: src.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        grabbed: count_grabbed(stills_dir, &no),
        cut: count_cut(clips_dir, &no),
        no,
        secs,
        fps,
        frames: score::frame_count(secs, fps),
        w,
        h,
        size: size_label(w, h),
        mp: ((w as f64 * h as f64) / 1e5).round() / 10.0,
        color: color_label(color_md),
        lut: lut.is_some(),
        color_note,
        tele: focal.is_some_and(|f| f > 50.0),
        srt: !srt.is_empty(),
    };
    Clip { info, src: src.to_path_buf(), cache: CachePaths::new(cache_dir, src), lut, srt }
}

// ---------- where things go ----------

/// The preview cache of a flight folder.
pub fn cache_dir(flight: &Path) -> PathBuf {
    flight.join(".dji-offload").join("proxy")
}

/// The cache files of one clip.
#[derive(Debug, Clone, PartialEq)]
pub struct CachePaths {
    pub proxy: PathBuf,
    pub strip: PathBuf,
    /// Cache bookkeeping, filmstrip layout and sharpness.
    pub meta: PathBuf,
}

impl CachePaths {
    pub fn new(dir: &Path, src: &Path) -> CachePaths {
        let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "clip".into());
        CachePaths { proxy: dir.join(format!("{stem}.mp4")), strip: dir.join(format!("{stem}.strip.jpg")), meta: dir.join(format!("{stem}.json")) }
    }
}

/// Where stills of a flight are saved, and whether that is a client
/// delivery: `Stills/` inside the flight's delivery folder (`Deliveries/`
/// or the newest `Delivery - …/`), else `<flight>/Stills/`.
pub fn stills_dir(flight: &Path) -> (PathBuf, bool) {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for e in fs::read_dir(flight).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name == "Deliveries" || name.starts_with("Delivery - ")) || !e.path().is_dir() {
            continue;
        }
        let t = e.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
        if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
            best = Some((t, e.path()));
        }
    }
    match best {
        Some((_, d)) => (d.join("Stills"), true),
        None => (flight.join("Stills"), false),
    }
}

/// Where clips cut in the window go: `Clips/` beside the stills folder.
pub fn clips_dir(stills: &Path) -> PathBuf {
    stills.parent().unwrap_or(stills).join("Clips")
}

/// `Flight-3_1651 › Delivery - 100 Example Rd - 2026-11-28 › Stills`.
pub fn place_label(flight: &Path, dir: &Path) -> String {
    let mut parts: Vec<String> = flight.file_name().map(|n| vec![n.to_string_lossy().into_owned()]).unwrap_or_default();
    if let Ok(rel) = dir.strip_prefix(flight) {
        parts.extend(rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    }
    parts.join(" › ")
}

/// `100-Example-Rd_still_0143_f04346.jpg`. No camera maker in the name.
pub fn still_name(prefix: &str, no: &str, n: u64) -> String {
    format!("{prefix}_still_{no}_f{n:05}.jpg")
}

/// `100-Example-Rd_clip_0143_f04346-f04851.mp4`: video 0143 from frame
/// 4346 to 4851. No camera maker in the name.
pub fn clip_name(prefix: &str, no: &str, a: u64, b: u64) -> String {
    format!("{prefix}_clip_{no}_f{a:05}-f{b:05}.mp4")
}

/// A free file name in `dir`: the name, else `-2`, `-3`… before the
/// extension.
pub fn free_name(dir: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && !taken(&p) {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((st, e)) if !st.is_empty() => (st, format!(".{e}")),
        _ => (name, String::new()),
    };
    (2..).map(|k| dir.join(format!("{stem}-{k}{ext}"))).find(|p| !p.exists() && !taken(p)).unwrap_or(p)
}

fn count_named(dir: &Path, key: &str) -> usize {
    fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().contains(key)).count()
}

fn count_grabbed(dir: &Path, no: &str) -> usize {
    count_named(dir, &format!("_still_{no}_"))
}

fn count_cut(dir: &Path, no: &str) -> usize {
    count_named(dir, &format!("_clip_{no}_"))
}

/// Shortest clip worth cutting, seconds.
pub const MIN_CLIP_SECS: f64 = 0.5;

/// Frames `a..=b` of a clip, ordered and inside it; `None` when shorter than
/// [`MIN_CLIP_SECS`].
pub fn clip_range(a: u64, b: u64, frames: u64, fps: f64) -> Option<(u64, u64)> {
    let last = frames.saturating_sub(1);
    let (a, b) = (a.min(b).min(last), a.max(b).min(last));
    ((b - a + 1) as f64 >= (MIN_CLIP_SECS * fps).ceil()).then_some((a, b))
}

/// `Frame 4346 of video 0143 at 01:12.43, 6K (6016x3384)`.
pub fn provenance(info: &ClipInfo, n: u64) -> String {
    let t = score::clock(score::frame_secs(n, info.fps));
    let size = if info.w > 0 { format!(", {} ({}x{})", info.size, info.w, info.h) } else { String::new() };
    format!("Frame {n} of video {} at {t}{size}", info.no)
}

// ---------- the cache ----------

/// The cache file of a clip: which original it was made from, and what is
/// ready.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CacheMeta {
    pub v: u32,
    pub size: u64,
    pub mtime: u64,
    pub lut: String,
    pub proxy: bool,
    pub strip: Option<StripPlan>,
    /// Raw sharpness of every frame.
    pub sharp: Vec<f32>,
}

/// Identity of the original and the LUT, for checking the cache.
pub fn source_key(src: &Path, lut: Option<&Path>) -> CacheMeta {
    let md = fs::metadata(src).ok();
    CacheMeta {
        v: CACHE_VERSION,
        size: md.as_ref().map(|m| m.len()).unwrap_or(0),
        mtime: md.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0),
        lut: lut.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        ..Default::default()
    }
}

/// The cache meta if it belongs to this original and LUT; else a fresh one.
pub fn load_meta(cache: &CachePaths, key: &CacheMeta) -> CacheMeta {
    let m: Option<CacheMeta> = fs::read(&cache.meta).ok().and_then(|b| serde_json::from_slice(&b).ok());
    match m {
        Some(m) if m.v == key.v && m.size == key.size && m.mtime == key.mtime && m.lut == key.lut => CacheMeta {
            proxy: m.proxy && cache.proxy.is_file(),
            strip: m.strip.filter(|_| cache.strip.is_file()),
            ..m
        },
        _ => key.clone(),
    }
}

pub fn save_meta(cache: &CachePaths, m: &CacheMeta) -> Result<()> {
    let tmp = ffmpeg::part_path(&cache.meta);
    fs::write(&tmp, serde_json::to_vec(m)?)?;
    fs::rename(&tmp, &cache.meta)?;
    Ok(())
}

// ---------- making the cache ----------

/// Make the proxy; on a VideoToolbox failure, try x264 once.
pub fn make_proxy(ff: &Path, enc: Encoder, clip: &Clip, cancel: &AtomicBool, mut on: impl FnMut(f64)) -> Result<()> {
    if let Some(d) = clip.cache.proxy.parent() {
        fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    let tmp = ffmpeg::part_path(&clip.cache.proxy);
    let run = |enc: Encoder, on: &mut dyn FnMut(f64)| ffmpeg::run_progress(ff, &ffmpeg::proxy_args(&clip.src, &tmp, clip.lut.as_deref(), enc), clip.info.secs, cancel, on);
    let mut r = run(enc, &mut on);
    if r.is_err() && enc == Encoder::VideoToolbox && !cancel.load(std::sync::atomic::Ordering::Relaxed) {
        r = run(Encoder::X264, &mut on);
    }
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, &clip.cache.proxy)?;
    Ok(())
}

/// Make the filmstrip from the proxy.
pub fn make_strip(ff: &Path, clip: &Clip) -> Result<StripPlan> {
    let pr = video::probe(&clip.cache.proxy);
    let (w, h) = (pr.width.unwrap_or(clip.info.w), pr.height.unwrap_or(clip.info.h));
    let plan = ffmpeg::strip_plan(clip.info.secs, w, h);
    let tmp = ffmpeg::part_path(&clip.cache.strip);
    ffmpeg::run_output(ff, &ffmpeg::strip_args(&clip.cache.proxy, &tmp, &plan))?;
    if !tmp.is_file() {
        bail!("ffmpeg wrote no filmstrip");
    }
    fs::rename(&tmp, &clip.cache.strip)?;
    Ok(plan)
}

/// Size of the grey frames scored from the proxy.
pub fn score_size(proxy: &Path) -> (u32, u32) {
    let pr = video::probe(proxy);
    let w = ffmpeg::SCORE_WIDTH;
    let h = match (pr.width, pr.height) {
        (Some(pw), Some(ph)) if pw > 0 => (((w as f64 * ph as f64 / pw as f64).round() as u32).max(2) + 1) & !1,
        _ => 180,
    };
    (w, h)
}

/// Sharpness of every proxy frame.
pub fn make_sharpness(ff: &Path, clip: &Clip, cancel: &AtomicBool, mut on: impl FnMut(f64)) -> Result<Vec<f32>> {
    let (w, h) = score_size(&clip.cache.proxy);
    let total = clip.info.frames.max(1) as f64;
    let mut out = Vec::with_capacity(clip.info.frames as usize);
    ffmpeg::read_gray(ff, &ffmpeg::gray_args(&clip.cache.proxy, None, None, w, h), w, h, cancel, |y| {
        out.push(crate::imaging::laplacian_variance(y, w as usize, h as usize) as f32);
        if out.len() % 60 == 0 {
            on((out.len() as f64 / total).min(1.0));
        }
    })?;
    Ok(out)
}

/// Sharpness of `count` proxy frames from frame `first` (for a snap before
/// the whole clip is scored).
pub fn window_sharpness(ff: &Path, clip: &Clip, first: u64, count: u64) -> Result<Vec<f64>> {
    let (w, h) = score_size(&clip.cache.proxy);
    let mut out = Vec::new();
    let args = ffmpeg::gray_args(&clip.cache.proxy, Some(score::seek_secs(first, clip.info.fps)), Some(count), w, h);
    ffmpeg::read_gray(ff, &args, w, h, &AtomicBool::new(false), |y| out.push(crate::imaging::laplacian_variance(y, w as usize, h as usize)))?;
    Ok(out)
}

// ---------- frames from the original ----------

/// Exact frame `n` of the original, `width` wide, LUT applied: JPEG bytes.
pub fn preview_jpeg(ff: &Path, clip: &Clip, n: u64, width: u32) -> Result<Vec<u8>> {
    let n = n.min(clip.info.frames.saturating_sub(1));
    let b = ffmpeg::run_output(ff, &ffmpeg::preview_args(&clip.src, score::seek_secs(n, clip.info.fps), width, clip.lut.as_deref()))?;
    if b.len() < 4 || b[..2] != [0xFF, 0xD8] {
        bail!("ffmpeg returned no frame");
    }
    Ok(b)
}

/// What a saved still carries besides the pixels.
pub struct StillJob<'a> {
    pub clip: &'a Clip,
    pub n: u64,
    pub out: &'a Path,
    pub meta: &'a StillMeta,
    /// A client delivery: standard tags only.
    pub neutral: bool,
}

/// Write frame `n` of the original at full resolution to `out`, with the
/// LUT and (with exiftool) the telemetry. Returns notes (e.g. exiftool
/// missing). The original is only read.
pub fn save_still(ff: &Path, exiftool: Option<&Path>, job: &StillJob) -> Result<Vec<String>> {
    let clip = job.clip;
    if let Some(d) = job.out.parent() {
        fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    let tmp = ffmpeg::part_path(job.out);
    let n = job.n.min(clip.info.frames.saturating_sub(1));
    let r = ffmpeg::run_output(ff, &ffmpeg::grab_args(&clip.src, score::seek_secs(n, clip.info.fps), &tmp, clip.lut.as_deref()));
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if !tmp.is_file() {
        bail!("ffmpeg wrote no frame");
    }
    let mut notes = Vec::new();
    let desc = provenance(&clip.info, n);
    match exiftool {
        Some(x) => {
            let args = stills::exif_args_with(job.meta, &tmp, job.neutral, Some(&desc));
            if !args.is_empty() {
                match Command::new(x).args(&args).output() {
                    Ok(r) if r.status.success() => {}
                    Ok(r) => notes.push(format!("exiftool: {}", String::from_utf8_lossy(&r.stderr).trim())),
                    Err(e) => notes.push(format!("exiftool: {e}")),
                }
            }
        }
        None => notes.push("no exiftool, so no GPS in the file".into()),
    }
    fs::rename(&tmp, job.out)?;
    Ok(notes)
}

/// A clip to cut: frames `a..=b` of the original, to `out` (an `.mp4`).
pub struct CutJob<'a> {
    pub clip: &'a Clip,
    pub a: u64,
    pub b: u64,
    pub out: &'a Path,
}

/// Cut frames `a..=b` of the original to `out`: full size, the LUT applied,
/// no audio and no metadata from the camera. Tries the hardware encoder,
/// then software once. `on` gets 0..1. The original is only read.
pub fn save_clip(ff: &Path, enc: Encoder, job: &CutJob, cancel: &AtomicBool, mut on: impl FnMut(f64)) -> Result<()> {
    let clip = job.clip;
    if let Some(d) = job.out.parent() {
        fs::create_dir_all(d).with_context(|| format!("creating {}", d.display()))?;
    }
    let tmp = ffmpeg::part_path(job.out);
    let fps = clip.info.fps;
    let count = job.b.saturating_sub(job.a) + 1;
    let secs = count as f64 / fps;
    let run = |enc: Encoder, on: &mut dyn FnMut(f64)| {
        let args = ffmpeg::clip_args(&clip.src, score::seek_secs(job.a, fps), count, &tmp, clip.lut.as_deref(), enc, clip.info.w, clip.info.h);
        ffmpeg::run_progress(ff, &args, secs, cancel, on)
    };
    let mut r = run(enc, &mut on);
    if r.is_err() && enc == Encoder::VideoToolbox && !cancel.load(std::sync::atomic::Ordering::Relaxed) {
        r = run(Encoder::X264, &mut on);
    }
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if !tmp.is_file() {
        bail!("ffmpeg wrote no clip");
    }
    fs::rename(&tmp, job.out)?;
    Ok(())
}

/// Telemetry for frame `n`.
pub fn still_meta(clip: &Clip, n: u64, logs: Option<&crate::pointing::LogLookup>, utc_offset_min: i32) -> StillMeta {
    let f = stills::frame_at(&clip.srt, score::frame_secs(n, clip.info.fps));
    stills::meta_for(f, logs, utc_offset_min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_numbers_and_labels() {
        assert_eq!(clip_no(Path::new("/f/DJI_20261128154132_0143_D.MP4")), "0143");
        assert_eq!(clip_no(Path::new("DJI_0042.MP4")), "0042");
        assert_eq!(clip_no(Path::new("DJI_20261128154132_10143_D.MP4")), "0143");
        assert_eq!(clip_no(Path::new("my clip.mov")), "my-clip");
        assert_eq!(size_label(6016, 3384), "6K");
        assert_eq!(size_label(5472, 3078), "5K");
        assert_eq!(size_label(3840, 2160), "4K");
        assert_eq!(size_label(2688, 1512), "2.7K");
        assert_eq!(size_label(1920, 1080), "1080p");
        assert_eq!(size_label(1280, 720), "720p");
        assert_eq!(size_label(0, 0), "");
        assert_eq!(color_label(Some("dlog_m")).as_deref(), Some("D-Log M"));
        assert_eq!(color_label(Some("D-Log")).as_deref(), Some("D-Log"));
        assert_eq!(color_label(Some("hlg")).as_deref(), Some("HLG"));
        assert_eq!(color_label(Some("default")), None);
        assert_eq!(color_label(None), None);
    }

    #[test]
    fn where_stills_go() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("Flight-3_1651");
        fs::create_dir_all(&f).unwrap();
        assert_eq!(stills_dir(&f), (f.join("Stills"), false));
        assert_eq!(place_label(&f, &f.join("Stills")), "Flight-3_1651 › Stills");
        let del = f.join("Delivery - 100 Example Rd - 2026-11-28");
        fs::create_dir_all(&del).unwrap();
        fs::write(f.join("Delivery - not a folder"), b"").unwrap();
        assert_eq!(stills_dir(&f), (del.join("Stills"), true));
        assert_eq!(place_label(&f, &del.join("Stills")), "Flight-3_1651 › Delivery - 100 Example Rd - 2026-11-28 › Stills");
        // a Deliveries folder counts too
        let g = d.path().join("Flight-4");
        fs::create_dir_all(g.join("Deliveries")).unwrap();
        assert_eq!(stills_dir(&g), (g.join("Deliveries/Stills"), true));
        assert_eq!(cache_dir(&f), f.join(".dji-offload/proxy"));
        let c = CachePaths::new(&cache_dir(&f), Path::new("/x/DJI_0143_D.MP4"));
        assert_eq!(c.proxy, f.join(".dji-offload/proxy/DJI_0143_D.mp4"));
        assert_eq!(c.strip, f.join(".dji-offload/proxy/DJI_0143_D.strip.jpg"));
    }

    #[test]
    fn names_never_collide() {
        let d = tempfile::tempdir().unwrap();
        let name = still_name("100-Example-Rd", "0143", 4346);
        assert_eq!(name, "100-Example-Rd_still_0143_f04346.jpg");
        assert!(!name.to_lowercase().contains("dji"));
        assert_eq!(free_name(d.path(), &name, |_| false), d.path().join(&name));
        fs::write(d.path().join(&name), b"x").unwrap();
        assert_eq!(free_name(d.path(), &name, |_| false), d.path().join("100-Example-Rd_still_0143_f04346-2.jpg"));
        let taken = d.path().join("100-Example-Rd_still_0143_f04346-2.jpg");
        assert_eq!(free_name(d.path(), &name, |p| p == taken), d.path().join("100-Example-Rd_still_0143_f04346-3.jpg"));
        assert_eq!(count_grabbed(d.path(), "0143"), 1);
        assert_eq!(count_grabbed(d.path(), "0144"), 0);
        // clips: any extension keeps its place
        let c = clip_name("100-Example-Rd", "0143", 4346, 4851);
        assert_eq!(c, "100-Example-Rd_clip_0143_f04346-f04851.mp4");
        fs::write(d.path().join(&c), b"x").unwrap();
        assert_eq!(free_name(d.path(), &c, |_| false), d.path().join("100-Example-Rd_clip_0143_f04346-f04851-2.mp4"));
        assert_eq!(free_name(d.path(), "noext", |_| false), d.path().join("noext"));
        assert_eq!(count_cut(d.path(), "0143"), 1);
        assert_eq!(count_grabbed(d.path(), "0143"), 1, "a clip is not a still");
    }

    #[test]
    fn clip_ranges() {
        // ordered, clamped to the clip, at least half a second
        assert_eq!(clip_range(100, 400, 1000, 30.0), Some((100, 400)));
        assert_eq!(clip_range(400, 100, 1000, 30.0), Some((100, 400)));
        assert_eq!(clip_range(900, 5000, 1000, 30.0), Some((900, 999)));
        assert_eq!(clip_range(100, 110, 1000, 30.0), None);
        assert_eq!(clip_range(100, 114, 1000, 30.0), Some((100, 114)));
        assert_eq!(clip_range(100, 120, 1000, 59.94), None);
        assert_eq!(clip_range(0, 0, 0, 30.0), None);
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("Flight-3_1651");
        assert_eq!(clips_dir(&f.join("Stills")), f.join("Clips"));
        assert_eq!(clips_dir(&f.join("Delivery - x/Stills")), f.join("Delivery - x/Clips"));
    }

    #[test]
    fn cache_follows_the_original() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("DJI_0001.MP4");
        fs::write(&src, b"video").unwrap();
        let cache = CachePaths::new(&d.path().join("c"), &src);
        fs::create_dir_all(d.path().join("c")).unwrap();
        let key = source_key(&src, None);
        assert_eq!(key.size, 5);
        // nothing cached yet
        assert_eq!(load_meta(&cache, &key), key);
        let mut m = key.clone();
        m.proxy = true;
        m.sharp = vec![1.0, 2.0];
        fs::write(&cache.proxy, b"p").unwrap();
        save_meta(&cache, &m).unwrap();
        assert_eq!(load_meta(&cache, &key), m);
        // a missing proxy file is not ready, whatever the meta says
        fs::remove_file(&cache.proxy).unwrap();
        assert!(!load_meta(&cache, &key).proxy);
        // a new LUT or a changed original starts over
        assert_eq!(load_meta(&cache, &source_key(&src, Some(Path::new("/l.cube")))).sharp, Vec::<f32>::new());
        fs::write(&src, b"longer video").unwrap();
        assert!(load_meta(&cache, &source_key(&src, None)).sharp.is_empty());
    }

    #[test]
    fn clip_without_telemetry_still_loads() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("DJI_20261128154132_0143_D.MP4");
        fs::write(&src, crate::testutil::mp4(12.5, 3840, 2160, 60)).unwrap();
        let c = load_clip(3, 1, &src, &cache_dir(d.path()), None, &d.path().join("Stills"), &d.path().join("Clips"));
        assert_eq!((c.info.id, c.info.flight, c.info.no.as_str()), (3, 1, "0143"));
        assert_eq!((c.info.secs, c.info.fps, c.info.frames), (12.5, 60.0, 750));
        assert_eq!((c.info.size.as_str(), c.info.mp), ("4K", 8.3));
        assert!(!c.info.srt && c.srt.is_empty() && c.lut.is_none() && c.info.color.is_none());
        let m = still_meta(&c, 10, None, -420);
        assert!(m.lat.is_none());
        assert_eq!(provenance(&c.info, 4346), "Frame 4346 of video 0143 at 01:12.43, 4K (3840x2160)");
    }

    #[test]
    fn dlog_m_clip_uses_the_lut() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("DJI_0007_D.MP4");
        fs::write(&src, crate::testutil::mp4(2.0, 6016, 3384, 30)).unwrap();
        fs::write(src.with_extension("SRT"), "1\n00:00:00,000 --> 00:00:00,033\n[color_md: dlog_m] [focal_len: 70.00] [latitude: 31.91] [longitude: -110.01] [rel_alt: 40.0 abs_alt: 1480.0]\n\n").unwrap();
        let lut = d.path().join("dlogm.cube");
        let c = load_clip(0, 0, &src, &cache_dir(d.path()), Some(&lut), &d.path().join("Stills"), &d.path().join("Clips"));
        assert_eq!(c.lut.as_deref(), Some(lut.as_path()));
        assert!(c.info.lut && c.info.tele && c.info.srt);
        assert_eq!(c.info.color.as_deref(), Some("D-Log M"));
        assert!(c.info.color_note.is_none());
        let c = load_clip(0, 0, &src, &cache_dir(d.path()), None, &d.path().join("Stills"), &d.path().join("Clips"));
        assert!(c.lut.is_none() && c.info.color_note.as_deref().unwrap().contains("flat"));
        assert_eq!(still_meta(&c, 0, None, -420).lat, Some(31.91));
    }
}

/// End-to-end with a real ffmpeg (skipped when it is not installed): a
/// synthetic clip whose frame `n` has luma `16 + 3n`, so every frame says
/// which one it is.
#[cfg(test)]
mod ffmpeg_tests {
    use super::*;

    fn ff() -> Option<PathBuf> {
        let f = stills::find_tool("ffmpeg");
        if f.is_none() {
            eprintln!("skipped: ffmpeg is not installed");
        }
        f
    }

    fn has_x264(ff: &Path) -> bool {
        let o = Command::new(ff).args(["-hide_banner", "-encoders"]).output().unwrap();
        ffmpeg::lists_encoder(&String::from_utf8_lossy(&o.stdout), "libx264")
    }

    /// 1 s at 60p (or 59.94p), 160x90, numbered by brightness.
    fn numbered_clip(ff: &Path, dir: &Path, rate: &str) -> PathBuf {
        let p = dir.join("DJI_20261128154132_0143_D.MP4");
        let src = format!("color=c=black:s=160x90:r={rate}:d=1,geq=lum='16+3*N':cb=128:cr=128");
        let enc: &[&str] = if has_x264(ff) { &["-c:v", "libx264", "-crf", "0", "-g", "30"] } else { &["-c:v", "mpeg4", "-q:v", "1", "-g", "30"] };
        let st = Command::new(ff)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", &src])
            .args(enc)
            .args(["-pix_fmt", "yuv420p", "-f", "mp4"])
            .arg(&p)
            .status()
            .unwrap();
        assert!(st.success());
        p
    }

    /// Which frame a decoded JPEG is (inverse of 16 + 3n, full-range JPEG).
    fn which(jpeg: &[u8]) -> u64 {
        let img = image::load_from_memory(jpeg).unwrap().to_luma8();
        let mean = img.pixels().map(|p| p.0[0] as f64).sum::<f64>() / (img.width() * img.height()) as f64;
        (mean / (3.0 * 255.0 / 219.0)).round() as u64
    }

    fn clip(src: &Path, dir: &Path) -> Clip {
        load_clip(0, 0, src, &cache_dir(dir), None, &dir.join("Stills"), &dir.join("Clips"))
    }

    #[test]
    fn grab_returns_the_exact_frame() {
        let Some(ff) = ff() else { return };
        for rate in ["60", "60000/1001"] {
            let d = tempfile::tempdir().unwrap();
            let c = clip(&numbered_clip(&ff, d.path(), rate), d.path());
            assert!(c.info.frames >= 59, "{:?}", c.info);
            for n in [0u64, 1, 2, 29, 30, 31, 58] {
                let out = d.path().join("Stills").join(format!("f{n}.jpg"));
                let job = StillJob { clip: &c, n, out: &out, meta: &StillMeta::default(), neutral: true };
                let notes = save_still(&ff, None, &job).unwrap();
                assert_eq!(notes.len(), 1);
                assert_eq!(which(&fs::read(&out).unwrap()), n, "rate {rate} frame {n}");
                assert!(!ffmpeg::part_path(&out).exists());
                // the window's paused frame is the same frame
                assert_eq!(which(&preview_jpeg(&ff, &c, n, 320).unwrap()), n, "preview {rate} {n}");
            }
        }
    }

    #[test]
    fn cut_is_frame_exact_and_carries_nothing_from_the_camera() {
        let Some(ff) = ff() else { return };
        if !has_x264(&ff) {
            eprintln!("skipped: ffmpeg has no libx264");
            return;
        }
        for rate in ["60", "60000/1001"] {
            let d = tempfile::tempdir().unwrap();
            let c = clip(&numbered_clip(&ff, d.path(), rate), d.path());
            let out = d.path().join("Clips").join("cut.mp4");
            let mut fr = Vec::new();
            save_clip(&ff, Encoder::X264, &CutJob { clip: &c, a: 10, b: 40, out: &out }, &AtomicBool::new(false), |f| fr.push(f)).unwrap();
            assert!(out.is_file() && !ffmpeg::part_path(&out).exists());
            assert!(fr.iter().all(|f| (0.0..=1.0).contains(f)));
            // exactly frames 10..=40: first, middle and last
            let cut = Clip { src: out.clone(), info: ClipInfo { frames: 31, ..c.info.clone() }, ..c.clone() };
            for (k, n) in [(0u64, 10u64), (15, 25), (30, 40)] {
                assert_eq!(which(&preview_jpeg(&ff, &cut, k, 320).unwrap()), n, "rate {rate}: cut frame {k}");
            }
            let p = video::probe(&out);
            assert!((p.secs.unwrap() * p.fps.unwrap() - 31.0).abs() < 1.5, "rate {rate}: {p:?}");
            assert_eq!((p.width, p.height), (c.info.w.into(), c.info.h.into()));
            // no audio stream, no camera tags
            let probe = Command::new(ff.with_file_name("ffprobe")).args(["-v", "error", "-show_entries", "stream=codec_type:format_tags", "-of", "json"]).arg(&out).output();
            if let Ok(o) = probe {
                let j = String::from_utf8_lossy(&o.stdout).to_lowercase();
                assert!(!j.contains("\"audio\"") && !j.contains("dji") && !j.contains("make"), "{j}");
            }
        }
    }

    #[test]
    fn proxy_strip_and_scores() {
        let Some(ff) = ff() else { return };
        if !has_x264(&ff) {
            eprintln!("skipped: ffmpeg has no libx264");
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let c = clip(&numbered_clip(&ff, d.path(), "60"), d.path());
        let mut fr = Vec::new();
        make_proxy(&ff, Encoder::X264, &c, &AtomicBool::new(false), |f| fr.push(f)).unwrap();
        assert!(c.cache.proxy.is_file() && !ffmpeg::part_path(&c.cache.proxy).exists());
        assert!(fr.iter().all(|f| (0.0..=1.0).contains(f)));
        // same frame rate and the same frames at the same times
        let p = video::probe(&c.cache.proxy);
        assert_eq!((p.width, p.height), (Some(1280), Some(720)));
        assert!((p.fps.unwrap() - 60.0).abs() < 0.01, "{p:?}");
        let pc = Clip { src: c.cache.proxy.clone(), ..c.clone() };
        for n in [0u64, 17, 45] {
            assert_eq!(which(&preview_jpeg(&ff, &pc, n, 320).unwrap()), n, "proxy frame {n}");
        }
        // filmstrip: 4 frames a second for 1 s, one row of 16 cells
        let plan = make_strip(&ff, &c).unwrap();
        assert_eq!((plan.count, plan.rows, plan.cell_h), (4, 1, 90));
        let (w, h) = image::image_dimensions(&c.cache.strip).unwrap();
        assert_eq!((w, h), (16 * 160, 90));
        // a sharpness value for every frame
        let sharp = make_sharpness(&ff, &c, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(sharp.len(), 60);
        let win = window_sharpness(&ff, &c, 20, 31).unwrap();
        assert_eq!(win.len(), 31);
        // cancelling stops a run
        let cancel = AtomicBool::new(true);
        assert!(make_sharpness(&ff, &c, &cancel, |_| {}).is_err());
    }
}
