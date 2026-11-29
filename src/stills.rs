//! `dji-offload stills CLIP --at 0:12.4,1:03`: full-resolution frames from a
//! video clip, with the clip's telemetry written into the JPEG.
//!
//! Frames come from the Homebrew `ffmpeg` (never bundled), GPS and the like
//! are written by `exiftool` when it is installed. Everything that does not
//! need either program (time parsing, finding the telemetry for a moment,
//! building both command lines, the colour decision) is a plain function.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use chrono::NaiveDateTime;

use crate::config::Config;
use crate::pointing::LogLookup;
use crate::video::{self, SrtFrame};

/// A moment this far outside a subtitle block still uses it (frame rounding).
const TOLERANCE_MS: u64 = 100;
/// Frames shot slower than this are likely to be soft in motion.
const SOFT_SHUTTER_S: f64 = 1.0 / 100.0;

pub const FFMPEG_HINT: &str = "ffmpeg is not installed. Install it with `brew install ffmpeg` (dji-offload calls it, it does not bundle it).";
pub const EXIFTOOL_HINT: &str = "exiftool is not installed, so GPS and heading are not written into the stills. Install it with `brew install exiftool`.";

// ---------- times ----------

/// `12.4`, `0:12.4`, `1:03`, `1:02:03.5` -> seconds.
pub fn parse_time(s: &str) -> Result<f64> {
    let s = s.trim();
    let bad = || {
        anyhow::anyhow!(
            "`{s}` is not a time; use seconds (12.4), M:SS (1:03) or H:MM:SS (1:02:03.5)"
        )
    };
    if s.is_empty() {
        return Err(bad());
    }
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return Err(bad());
    }
    let (last, head) = parts.split_last().ok_or_else(bad)?;
    let secs: f64 = last.parse().map_err(|_| bad())?;
    if !secs.is_finite()
        || secs < 0.0
        || last.starts_with(['+', '-'])
        || (!head.is_empty() && secs >= 60.0)
    {
        return Err(bad());
    }
    let mut total = secs;
    let mut unit = 60.0;
    for (i, p) in head.iter().rev().enumerate() {
        let v: u64 = p.parse().map_err(|_| bad())?;
        // M:SS may run past 59 minutes; in H:MM:SS the minutes may not.
        if i == 0 && head.len() == 2 && v >= 60 {
            return Err(bad());
        }
        total += v as f64 * unit;
        unit *= 60.0;
    }
    Ok(total)
}

/// Comma-separated times, as given to `--at`.
pub fn parse_times(list: &[String]) -> Result<Vec<f64>> {
    let mut out = Vec::new();
    for item in list.iter().flat_map(|s| s.split(',')) {
        out.push(parse_time(item)?);
    }
    if out.is_empty() {
        bail!("give at least one time, e.g. --at 0:12.4,1:03");
    }
    Ok(out)
}

// ---------- telemetry for a moment ----------

/// The subtitle block covering `t` seconds into the clip. `frames` must be in
/// time order.
pub fn frame_at(frames: &[SrtFrame], t: f64) -> Option<&SrtFrame> {
    if !t.is_finite() || t < 0.0 {
        return None;
    }
    let ms = (t * 1000.0).round() as u64;
    let i = frames.partition_point(|f| f.start_ms <= ms);
    match i.checked_sub(1).map(|i| &frames[i]) {
        Some(f) if ms < f.end_ms.max(f.start_ms + 1) || ms - f.end_ms <= TOLERANCE_MS => Some(f),
        Some(_) => None,
        None => frames.first().filter(|f| f.start_ms - ms <= TOLERANCE_MS),
    }
}

/// What is written into one still.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StillMeta {
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub abs_alt_m: Option<f64>,
    pub rel_alt_m: Option<f64>,
    /// Camera local clock time.
    pub local_time: Option<NaiveDateTime>,
    pub utc_offset_min: i32,
    /// Degrees clockwise from north the camera faces.
    pub camera_heading: Option<f64>,
    pub gimbal_pitch: Option<f64>,
    /// Aircraft heading.
    pub flight_yaw: Option<f64>,
}

/// Telemetry for the frame at `t`: position, height and time from the SRT;
/// pitch and heading from the SRT if it has them, else from the flight log.
pub fn meta_for(
    frame: Option<&SrtFrame>,
    logs: Option<&LogLookup>,
    utc_offset_min: i32,
) -> StillMeta {
    let mut m = StillMeta {
        utc_offset_min,
        ..Default::default()
    };
    let Some(f) = frame else { return m };
    m.lat = f.lat;
    m.lon = f.lon;
    m.abs_alt_m = f.abs_alt_m;
    m.rel_alt_m = f.rel_alt_m;
    m.local_time = f.time;
    m.gimbal_pitch = f.gimbal_pitch;
    m.camera_heading = f.gimbal_yaw;
    if (m.gimbal_pitch.is_none() || m.camera_heading.is_none())
        && let Some(p) = f.time.and_then(|t| logs?.at_local(t))
    {
        m.gimbal_pitch = m.gimbal_pitch.or(Some(p.gimbal_pitch));
        m.camera_heading = m.camera_heading.or(Some(p.camera_heading()));
        m.flight_yaw = Some(p.heading);
    }
    m
}

// ---------- colour ----------

/// What to do about the clip's colour profile.
#[derive(Debug, Clone, PartialEq)]
pub enum ColorPlan {
    /// D-Log M with a LUT: apply it.
    Apply(PathBuf),
    /// D-Log M but no LUT file: export flat, with a warning.
    DlogMNoLut,
    /// D-Log (not M): the D-Log M LUT does not fit.
    DlogOther,
    /// HLG: exported as-is.
    Hlg,
    /// A normal profile: nothing to do.
    Standard,
    /// No colour mode known (no SRT or no `color_md`).
    Unknown,
}

fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

pub fn is_dlog_m(color_md: &str) -> bool {
    squash(color_md) == "dlogm"
}

pub fn is_hlg(color_md: &str) -> bool {
    squash(color_md).contains("hlg")
}

/// `lut` is the LUT file to use, already checked to exist; `explicit` is true
/// when it came from `--lut` (applied even when the colour mode is unknown).
pub fn plan_color(color_md: Option<&str>, lut: Option<&Path>, explicit: bool) -> ColorPlan {
    match color_md.map(str::trim).filter(|c| !c.is_empty()) {
        Some(c) if is_dlog_m(c) => lut
            .map(|p| ColorPlan::Apply(p.to_path_buf()))
            .unwrap_or(ColorPlan::DlogMNoLut),
        Some(c) if is_hlg(c) => ColorPlan::Hlg,
        Some(c) if squash(c).starts_with("dlog") => ColorPlan::DlogOther,
        Some(_) => ColorPlan::Standard,
        None => match lut {
            Some(p) if explicit => ColorPlan::Apply(p.to_path_buf()),
            _ => ColorPlan::Unknown,
        },
    }
}

// ---------- command lines ----------

/// `lut3d` file argument, quoted for ffmpeg's filter syntax.
pub(crate) fn filter_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// ffmpeg arguments that write one frame: accurate seek (`-ss` before `-i`
/// decodes up to the frame), the first video stream only, one frame, JPEG
/// quality 2 at full resolution.
pub fn ffmpeg_args(clip: &Path, t: f64, out: &Path, lut: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-ss",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push(format!("{t:.3}"));
    a.push("-i".into());
    a.push(clip.to_string_lossy().into_owned());
    a.extend(["-map", "0:v:0", "-frames:v", "1"].map(String::from));
    if let Some(l) = lut {
        a.push("-vf".into());
        a.push(format!("lut3d=file={}", filter_quote(l)));
    }
    a.extend(["-q:v", "2"].map(String::from));
    a.push(out.to_string_lossy().into_owned());
    a
}

fn signed_offset(min: i32) -> String {
    let sign = if min < 0 { '-' } else { '+' };
    format!("{sign}{:02}:{:02}", min.abs() / 60, min.abs() % 60)
}

fn wrap180(a: f64) -> f64 {
    (a + 540.0).rem_euclid(360.0) - 180.0
}

/// exiftool arguments for a still, empty when there is nothing to write.
/// Camera make and model are never written. The `drone-dji` XMP tags are the
/// ones DJI photos carry, so the tool's own photo checks can read them back.
pub fn exif_args(m: &StillMeta, file: &Path) -> Vec<String> {
    exif_args_with(m, file, false, None)
}

/// As [`exif_args`]. `neutral` (for stills that go to a client) writes only
/// standard EXIF/GPS tags: no maker XMP namespace and no software name.
/// `description` goes into ImageDescription (where the frame came from).
pub fn exif_args_with(
    m: &StillMeta,
    file: &Path,
    neutral: bool,
    description: Option<&str>,
) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut tag = |k: &str, v: String| a.push(format!("-{k}={v}"));
    if let (Some(lat), Some(lon)) = (m.lat, m.lon) {
        tag("GPSLatitude", format!("{:.7}", lat.abs()));
        tag("GPSLatitudeRef", if lat < 0.0 { "S" } else { "N" }.into());
        tag("GPSLongitude", format!("{:.7}", lon.abs()));
        tag("GPSLongitudeRef", if lon < 0.0 { "W" } else { "E" }.into());
    }
    if let Some(alt) = m.abs_alt_m {
        tag("GPSAltitude", format!("{:.3}", alt.abs()));
        tag("GPSAltitudeRef", if alt < 0.0 { "1" } else { "0" }.into());
        tag("XMP-drone-dji:AbsoluteAltitude", format!("{alt:.3}"));
    }
    if let Some(rel) = m.rel_alt_m {
        tag("XMP-drone-dji:RelativeAltitude", format!("{rel:.3}"));
    }
    if let Some(t) = m.local_time {
        tag(
            "DateTimeOriginal",
            t.format("%Y:%m:%d %H:%M:%S").to_string(),
        );
        tag("CreateDate", t.format("%Y:%m:%d %H:%M:%S").to_string());
        tag("SubSecTimeOriginal", t.format("%3f").to_string());
        tag("OffsetTimeOriginal", signed_offset(m.utc_offset_min));
    }
    if let Some(h) = m.camera_heading {
        tag("GPSImgDirection", format!("{:.1}", h.rem_euclid(360.0)));
        tag("GPSImgDirectionRef", "T".into());
        tag(
            "XMP-drone-dji:GimbalYawDegree",
            format!("{:.1}", wrap180(h)),
        );
    }
    if let Some(p) = m.gimbal_pitch {
        tag("XMP-drone-dji:GimbalPitchDegree", format!("{p:.1}"));
    }
    if let Some(y) = m.flight_yaw {
        tag(
            "XMP-drone-dji:FlightYawDegree",
            format!("{:.1}", wrap180(y)),
        );
    }
    if neutral {
        a.retain(|x| !x.starts_with("-XMP-drone-dji:"));
    }
    if let Some(d) = description.map(str::trim).filter(|d| !d.is_empty()) {
        a.push(format!("-ImageDescription={d}"));
    }
    if a.is_empty() {
        return a;
    }
    // Provenance: this is a frame from video, not an original photo.
    if !neutral {
        a.insert(0, "-Software=dji-offload (frame from video)".into());
    }
    a.insert(0, "-q".into());
    a.insert(0, "-overwrite_original".into());
    a.push(file.to_string_lossy().into_owned());
    a
}

/// `<clipstem>_t0012.4.jpg`.
pub fn still_name(clip: &Path, t: f64) -> String {
    let stem = clip
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".into());
    format!("{stem}_t{t:06.1}.jpg")
}

/// A program by name: each directory in `dirs` in order.
pub fn find_in(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// `ffmpeg`/`exiftool` on `PATH`, then Homebrew's two prefixes (launchd and
/// menu-bar processes have a short `PATH`).
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    find_in(name, &dirs)
}

// ---------- the command ----------

pub struct Opts {
    pub clip: PathBuf,
    pub at: Vec<String>,
    pub out: Option<PathBuf>,
    pub lut: Option<PathBuf>,
}

fn tail(stderr: &[u8]) -> String {
    let s = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(4)..].join(" | ")
}

pub fn run(o: &Opts, cfg: &Config) -> Result<()> {
    run_with(o, cfg, &mut |p, extra| println!("{}{extra}", p.display())).map(|_| ())
}

/// Like `run`, but each exported still is handed to `done` (path, note text)
/// instead of being printed, so a caller that owns stdout (the MCP server) can
/// collect them. Returns the paths written.
pub fn run_with(o: &Opts, cfg: &Config, done: &mut dyn FnMut(&Path, &str)) -> Result<Vec<PathBuf>> {
    let mut written: Vec<PathBuf> = Vec::new();
    if !o.clip.is_file() {
        bail!("{} is not a file", o.clip.display());
    }
    let times = parse_times(&o.at)?;
    let ffmpeg = find_tool("ffmpeg").context(FFMPEG_HINT)?;
    let exiftool = find_tool("exiftool");
    if exiftool.is_none() {
        eprintln!("note: {EXIFTOOL_HINT}");
    }

    let mut frames: Vec<SrtFrame> = video::srt_path(&o.clip)
        .and_then(|p| std::fs::read(p).ok())
        .map(|b| video::parse_srt_frames(&String::from_utf8_lossy(&b)))
        .unwrap_or_default();
    frames.sort_by_key(|f| f.start_ms);
    if frames.is_empty() {
        eprintln!("note: no .SRT next to the clip, so there is no GPS, time or colour mode to use");
    }
    let secs = video::probe(&o.clip)
        .secs
        .or_else(|| frames.last().map(|f| f.end_ms as f64 / 1000.0));
    let logs = LogLookup::open(
        &crate::logs::Paths::from_config(cfg).decoded_dir(),
        cfg.log_utc_offset_minutes,
    );
    let logs = (!logs.is_empty()).then_some(logs);

    // The LUT: --lut wins over the `dlogm-lut` setting.
    let explicit = o.lut.is_some();
    let lut_path = o
        .lut
        .clone()
        .or_else(|| (!cfg.dlogm_lut.is_empty()).then(|| PathBuf::from(&cfg.dlogm_lut)));
    let lut = lut_path.as_deref().filter(|p| {
        let ok = p.is_file();
        if !ok {
            eprintln!("warning: the LUT file {} does not exist", p.display());
        }
        ok
    });

    let out_dir = o.out.clone().unwrap_or_else(|| {
        o.clip
            .parent()
            .map(|p| p.join("Stills"))
            .unwrap_or_else(|| PathBuf::from("Stills"))
    });
    std::fs::create_dir_all(&out_dir).with_context(|| format!("creating {}", out_dir.display()))?;

    let mut failed = 0;
    let mut warned_colour = false;
    for t in times {
        if let Some(len) = secs
            && t > len + 0.1
        {
            eprintln!("skip {t:.1} s: the clip is only {len:.1} s long");
            failed += 1;
            continue;
        }
        let frame = frame_at(&frames, t);
        if frame.is_none() && !frames.is_empty() {
            eprintln!("note: no telemetry for {t:.1} s");
        }
        let color_md = frame
            .and_then(|f| f.color_md.as_deref())
            .or_else(|| frames.iter().find_map(|f| f.color_md.as_deref()));
        let plan = plan_color(color_md, lut, explicit);
        if !warned_colour {
            warned_colour = true;
            match &plan {
                ColorPlan::DlogMNoLut => eprintln!(
                    "warning: this clip is D-Log M, so stills come out flat. Download DJI's official D-Log M to Rec.709 .cube \
                     and set it with `dji-offload set dlogm-lut /path/to/file.cube` (or pass --lut)."
                ),
                ColorPlan::DlogOther => eprintln!(
                    "warning: this clip is D-Log (not D-Log M); the D-Log M LUT does not fit, so stills are exported flat"
                ),
                ColorPlan::Hlg => eprintln!(
                    "warning: this clip is HLG; stills are exported as-is and will look flat or wrong on a normal screen"
                ),
                ColorPlan::Standard if explicit => eprintln!(
                    "note: --lut ignored; the clip's colour mode is {}",
                    color_md.unwrap_or("standard")
                ),
                ColorPlan::Unknown if frames.is_empty() || color_md.is_none() => {
                    eprintln!(
                        "note: the colour mode is unknown (no color_md in the SRT); exported as-is"
                    )
                }
                _ => {}
            }
        }
        if let Some(s) = frame
            .and_then(|f| f.shutter_s)
            .filter(|s| *s > SOFT_SHUTTER_S)
        {
            eprintln!(
                "note: {t:.1} s was shot at 1/{:.0} s; a moving subject may be soft",
                1.0 / s
            );
        }
        let applied = match &plan {
            ColorPlan::Apply(p) => Some(p.as_path()),
            _ => None,
        };

        let out = out_dir.join(still_name(&o.clip, t));
        let res = Command::new(&ffmpeg)
            .args(ffmpeg_args(&o.clip, t, &out, applied))
            .output()
            .context("running ffmpeg")?;
        if !res.status.success() || !out.is_file() {
            eprintln!("failed {t:.1} s: ffmpeg: {}", tail(&res.stderr));
            failed += 1;
            continue;
        }
        let meta = meta_for(frame, logs.as_ref(), cfg.log_utc_offset_minutes);
        let mut notes = Vec::new();
        if let Some(x) = &exiftool {
            let args = exif_args(&meta, &out);
            if !args.is_empty() {
                match Command::new(x).args(&args).output() {
                    Ok(r) if r.status.success() => {}
                    Ok(r) => notes.push(format!("exiftool failed: {}", tail(&r.stderr))),
                    Err(e) => notes.push(format!("exiftool failed: {e}")),
                }
            }
        }
        if meta.lat.is_none() {
            notes.push("no GPS".into());
        }
        if meta.camera_heading.is_none() {
            notes.push(
                "no heading/gimbal (no matching decoded flight log; run `dji-offload logs run`)"
                    .into(),
            );
        }
        if applied.is_some() {
            notes.push("D-Log M LUT applied".into());
        }
        let extra = if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join(", "))
        };
        done(&out, &extra);
        written.push(out);
    }
    if failed > 0 {
        bail!("{failed} still(s) not exported");
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointing::LogTrack;

    fn block(n: u32, start: u32, end: u32, clock: &str, extra: &str) -> String {
        format!(
            "{n}\n00:00:{:02},{:03} --> 00:00:{:02},{:03}\n<font size=\"28\">FrameCnt: {n}, DiffTime: 16ms\n{clock}\n\
             [iso: 160] [shutter: 1/1250.0] [fnum: 2.8] [ev: 0] [color_md: default] [focal_len: 70.00] \
             [latitude: 31.91] [longitude: -110.01] [rel_alt: 119.855 abs_alt: 1559.013]{extra} [ct: 4879, tint: 4] </font>\n\n",
            start / 1000,
            start % 1000,
            end / 1000,
            end % 1000
        )
    }

    fn srt() -> Vec<SrtFrame> {
        let mut t = String::new();
        for k in 0..120u32 {
            let start = k * 16 + k * 2 / 3; // ~16.7 ms
            let end = (k + 1) * 16 + (k + 1) * 2 / 3;
            let ms = 32_743 + start;
            let clock = format!("2026-11-28 15:41:{:02}.{:03}", ms / 1000, ms % 1000);
            t += &block(k + 1, start, end, &clock, "");
        }
        video::parse_srt_frames(&t)
    }

    #[test]
    fn times_parse() {
        assert_eq!(parse_time("12.4").unwrap(), 12.4);
        assert_eq!(parse_time("0:12.4").unwrap(), 12.4);
        assert_eq!(parse_time("1:03").unwrap(), 63.0);
        assert_eq!(parse_time(" 1:02:03.5 ").unwrap(), 3723.5);
        assert_eq!(parse_time("0").unwrap(), 0.0);
        assert_eq!(parse_time("75:00").unwrap(), 4500.0);
        for bad in [
            "", "abc", "-1", "1:75", "1:2:3:4", "1:-5", "+3", "1::2", "nan", "inf", "1:75:00",
            "1:2:3x",
        ] {
            assert!(parse_time(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_times(&["0:12.4,1:03".into()]).unwrap(),
            vec![12.4, 63.0]
        );
        assert_eq!(
            parse_times(&["5".into(), "6,7".into()]).unwrap(),
            vec![5.0, 6.0, 7.0]
        );
        assert!(parse_times(&["5,".into()]).is_err());
        assert!(parse_times(&[]).is_err());
    }

    #[test]
    fn real_srt_block_is_fully_parsed() {
        let f = &video::parse_srt_frames(&block(1, 0, 16, "2026-11-28 15:41:32.743", ""))[0];
        assert_eq!((f.start_ms, f.end_ms), (0, 16));
        assert_eq!(f.time.unwrap().to_string(), "2026-11-28 15:41:32.743");
        assert_eq!((f.lat, f.lon), (Some(31.91), Some(-110.01)));
        assert_eq!((f.rel_alt_m, f.abs_alt_m), (Some(119.855), Some(1559.013)));
        assert_eq!(f.iso, Some(160.0));
        assert!((f.shutter_s.unwrap() - 0.0008).abs() < 1e-9);
        assert_eq!(f.fnum, Some(2.8));
        assert_eq!(f.focal_len, Some(70.0));
        assert_eq!(f.color_md.as_deref(), Some("default"));
        assert_eq!((f.gimbal_pitch, f.gimbal_yaw), (None, None));
    }

    #[test]
    fn srt_text_fields_and_odd_forms() {
        let b =
            "x\n[color_md : D-Log M] [shutter: 1/50] [fnum: 280] [gb_yaw: 10.0 gb_pitch: -30.5]\n";
        let f =
            video::parse_srt_frames(&format!("1\n00:00:00,000 --> 00:00:00,033\n{b}"))[0].clone();
        assert_eq!(f.color_md.as_deref(), Some("D-Log M"));
        assert_eq!(f.shutter_s, Some(0.02));
        assert_eq!(f.fnum, Some(2.8));
        assert_eq!((f.gimbal_yaw, f.gimbal_pitch), (Some(10.0), Some(-30.5)));
        assert_eq!(
            video::srt_text("[color_md: dlog_m focal_len: 24]", "color_md").as_deref(),
            Some("dlog_m")
        );
        assert_eq!(video::srt_text("[xcolor_md: a]", "color_md"), None);
    }

    #[test]
    fn frame_lookup_by_time() {
        let frames = srt();
        assert_eq!(frames.len(), 120);
        let f = frame_at(&frames, 0.0).unwrap();
        assert_eq!(f.start_ms, 0);
        let f = frame_at(&frames, 1.0).unwrap();
        assert!(f.start_ms <= 1000 && 1000 < f.end_ms, "{f:?}");
        // the last block, then just past the end (inside tolerance), then well past it
        let end = frames.last().unwrap().end_ms as f64 / 1000.0;
        assert!(frame_at(&frames, end - 0.005).is_some());
        assert!(frame_at(&frames, end + 0.05).is_some());
        assert!(frame_at(&frames, end + 0.5).is_none());
        assert!(frame_at(&frames, -1.0).is_none());
        assert!(frame_at(&[], 1.0).is_none());
    }

    #[test]
    fn telemetry_prefers_the_srt_then_the_flight_log() {
        let frames = srt();
        let f = frame_at(&frames, 0.5).unwrap();
        // flight log covering the clip: 2026-11-28 15:41:32 local = 22:41:32 UTC
        let utc0 = NaiveDateTime::parse_from_str("2026-11-28 22:41:30", "%Y-%m-%d %H:%M:%S")
            .unwrap()
            .and_utc()
            .timestamp() as f64;
        let rows: Vec<String> = (0..80)
            .map(|i| {
                format!(
                    "{:.1},31.91,-110.01,10,1,90,0,0,0,0,{:.2},-35.0,270.0,265.0",
                    i as f64 / 10.0,
                    utc0 + i as f64 / 10.0
                )
            })
            .collect();
        let csv = format!(
            "t_s,lat,lon,height_m,h_speed_ms,battery_pct,photo,video,warning,rth,utc,gimbal_pitch,gimbal_yaw,heading\n{}\n",
            rows.join("\n")
        );
        let logs = LogLookup::from_tracks(vec![LogTrack::from_csv(&csv).unwrap()], -420);
        let m = meta_for(Some(f), Some(&logs), -420);
        assert_eq!((m.lat, m.lon), (Some(31.91), Some(-110.01)));
        assert_eq!(m.abs_alt_m, Some(1559.013));
        assert_eq!(m.gimbal_pitch, Some(-35.0));
        assert_eq!(m.camera_heading, Some(270.0));
        assert_eq!(m.flight_yaw, Some(265.0));
        // without a log: position only
        let m = meta_for(Some(f), None, -420);
        assert_eq!((m.gimbal_pitch, m.camera_heading), (None, None));
        // SRT gimbal values win over the log
        let mut g = f.clone();
        g.gimbal_pitch = Some(-10.0);
        g.gimbal_yaw = Some(45.0);
        let m = meta_for(Some(&g), Some(&logs), -420);
        assert_eq!(
            (m.gimbal_pitch, m.camera_heading),
            (Some(-10.0), Some(45.0))
        );
        assert_eq!(
            meta_for(None, Some(&logs), -420),
            StillMeta {
                utc_offset_min: -420,
                ..Default::default()
            }
        );
    }

    #[test]
    fn color_decisions() {
        let lut = Path::new("/luts/dlogm.cube");
        for md in ["dlog_m", "D-Log M", "d-log m", "DLOGM", "D_Log_M"] {
            assert_eq!(
                plan_color(Some(md), Some(lut), false),
                ColorPlan::Apply(lut.into()),
                "{md}"
            );
            assert_eq!(
                plan_color(Some(md), None, false),
                ColorPlan::DlogMNoLut,
                "{md}"
            );
        }
        assert_eq!(plan_color(Some("hlg"), Some(lut), true), ColorPlan::Hlg);
        assert_eq!(plan_color(Some("HLG"), None, false), ColorPlan::Hlg);
        assert_eq!(
            plan_color(Some("d_log"), Some(lut), false),
            ColorPlan::DlogOther
        );
        assert_eq!(
            plan_color(Some("default"), Some(lut), true),
            ColorPlan::Standard
        );
        assert_eq!(
            plan_color(None, Some(lut), true),
            ColorPlan::Apply(lut.into())
        );
        assert_eq!(plan_color(None, Some(lut), false), ColorPlan::Unknown);
        assert_eq!(plan_color(Some(" "), None, false), ColorPlan::Unknown);
    }

    #[test]
    fn ffmpeg_command_line() {
        let a = ffmpeg_args(
            Path::new("/clips/DJI_0001.MP4"),
            12.4,
            Path::new("/out/a.jpg"),
            None,
        );
        let at = |k: &str| a.iter().position(|x| x == k).unwrap();
        // -ss comes before -i (fast seek that stays frame accurate when decoding)
        assert!(at("-ss") < at("-i"));
        assert_eq!(a[at("-ss") + 1], "12.400");
        assert_eq!(a[at("-i") + 1], "/clips/DJI_0001.MP4");
        assert_eq!(a[at("-frames:v") + 1], "1");
        assert_eq!(a[at("-q:v") + 1], "2");
        assert_eq!(a.last().unwrap(), "/out/a.jpg");
        assert!(!a.contains(&"-vf".to_string()));
        let a = ffmpeg_args(
            Path::new("c.MP4"),
            0.0,
            Path::new("o.jpg"),
            Some(Path::new("/my luts/D-Log M's.cube")),
        );
        let vf = &a[a.iter().position(|x| x == "-vf").unwrap() + 1];
        assert_eq!(vf, "lut3d=file='/my luts/D-Log M'\\''s.cube'");
    }

    #[test]
    fn exif_command_line() {
        let m = StillMeta {
            lat: Some(31.91),
            lon: Some(-110.01),
            abs_alt_m: Some(1559.013),
            rel_alt_m: Some(119.855),
            local_time: NaiveDateTime::parse_from_str(
                "2026-11-28 15:41:32.743",
                "%Y-%m-%d %H:%M:%S%.f",
            )
            .ok(),
            utc_offset_min: -420,
            camera_heading: Some(270.0),
            gimbal_pitch: Some(-35.0),
            flight_yaw: Some(265.0),
        };
        let a = exif_args(&m, Path::new("/out/a.jpg"));
        for want in [
            "-GPSLatitude=31.9100000",
            "-GPSLatitudeRef=N",
            "-GPSLongitude=110.0100000",
            "-GPSLongitudeRef=W",
            "-GPSAltitude=1559.013",
            "-GPSAltitudeRef=0",
            "-DateTimeOriginal=2026:11:28 15:41:32",
            "-SubSecTimeOriginal=743",
            "-OffsetTimeOriginal=-07:00",
            "-GPSImgDirection=270.0",
            "-GPSImgDirectionRef=T",
            "-XMP-drone-dji:GimbalYawDegree=-90.0",
            "-XMP-drone-dji:GimbalPitchDegree=-35.0",
            "-XMP-drone-dji:FlightYawDegree=-95.0",
            "-overwrite_original",
        ] {
            assert!(a.contains(&want.to_string()), "missing {want} in {a:?}");
        }
        assert_eq!(a.last().unwrap(), "/out/a.jpg");
        assert!(
            !a.iter().any(|x| x.contains("Make") || x.contains("Model")),
            "{a:?}"
        );
        // nothing known: nothing to write
        assert!(exif_args(&StillMeta::default(), Path::new("a.jpg")).is_empty());
        // southern/eastern hemispheres and below sea level
        let s = StillMeta {
            lat: Some(-33.5),
            lon: Some(151.2),
            abs_alt_m: Some(-3.0),
            ..Default::default()
        };
        let a = exif_args(&s, Path::new("a.jpg"));
        assert!(
            a.contains(&"-GPSLatitudeRef=S".to_string())
                && a.contains(&"-GPSLongitudeRef=E".to_string())
        );
        assert!(
            a.contains(&"-GPSAltitudeRef=1".to_string())
                && a.contains(&"-GPSAltitude=3.000".to_string())
        );
        assert_eq!(signed_offset(330), "+05:30");
        // for a client: standard tags only, plus where the frame came from
        let a = exif_args_with(
            &m,
            Path::new("/out/a.jpg"),
            true,
            Some("Frame 4346 of video 0143 at 01:12.43"),
        );
        assert!(
            a.contains(&"-GPSImgDirection=270.0".to_string())
                && a.contains(&"-GPSLatitude=31.9100000".to_string())
        );
        assert!(a.contains(&"-ImageDescription=Frame 4346 of video 0143 at 01:12.43".to_string()));
        assert!(
            !a.iter().any(|x| x.to_lowercase().contains("dji")
                || x.contains("Make")
                || x.contains("Model")
                || x.contains("Software")),
            "{a:?}"
        );
        // a description alone is still written
        let a = exif_args_with(
            &StillMeta::default(),
            Path::new("a.jpg"),
            true,
            Some("Frame 1"),
        );
        assert_eq!(
            a,
            vec![
                "-overwrite_original",
                "-q",
                "-ImageDescription=Frame 1",
                "a.jpg"
            ]
        );
        assert!(
            exif_args_with(&StillMeta::default(), Path::new("a.jpg"), true, Some(" ")).is_empty()
        );
    }

    #[test]
    fn names_and_tool_lookup() {
        assert_eq!(
            still_name(Path::new("/c/DJI_20261128154132_0001_D.MP4"), 12.4),
            "DJI_20261128154132_0001_D_t0012.4.jpg"
        );
        assert_eq!(still_name(Path::new("a.MP4"), 63.0), "a_t0063.0.jpg");
        let d = tempfile::tempdir().unwrap();
        let e = tempfile::tempdir().unwrap();
        std::fs::write(e.path().join("ffmpeg"), b"").unwrap();
        let dirs = vec![d.path().to_path_buf(), e.path().to_path_buf()];
        assert_eq!(find_in("ffmpeg", &dirs), Some(e.path().join("ffmpeg")));
        assert_eq!(find_in("exiftool", &dirs), None);
    }
}
