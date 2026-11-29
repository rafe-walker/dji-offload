//! "Ready to edit" copies: iMovie cannot apply a LUT, so every clip shot in
//! D-Log M gets a colour-corrected copy with DJI's official D-Log M to Rec.709
//! LUT, written to `<flight folder>/Ready to edit/<clip>.mov`. Originals are
//! never touched.
//!
//! Encoding (Homebrew `ffmpeg`, never bundled): full resolution, source frame
//! timing kept (`-fps_mode passthrough`), audio copied as-is, HEVC 10-bit
//! tagged `hvc1` so QuickTime and iMovie open it, colour tagged Rec.709.
//! `hevc_videotoolbox` (Apple's hardware encoder) at 150 Mb/s main10 is the
//! first choice; `libx265` at CRF 14 (preset fast) is the fallback when
//! VideoToolbox is missing or fails. The LUT runs in 32-bit float RGB with
//! tetrahedral interpolation, so there is no banding from the conversion.
//!
//! One conversion at a time, under `nice`, so the Mac stays responsive. A copy
//! is written to a temporary name and renamed when complete; an up-to-date
//! copy (same source size/mtime and LUT) is skipped.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::stills::{self, ColorPlan, FFMPEG_HINT};
use crate::video;

pub const FOLDER: &str = "Ready to edit";

pub const NO_LUT_NOTE: &str = "Ready-to-edit copies need DJI's official \"Mavic 4 Pro D-Log M to Rec.709\" LUT. Download the .cube from DJI's \
website (Mavic 4 Pro downloads, LUT section), then run `dji-offload set dlogm-lut /path/to/file.cube`.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoder {
    VideoToolbox,
    X265,
}

/// ffmpeg arguments for one conversion into `out` (a temporary name).
pub fn ffmpeg_args(clip: &Path, out: &Path, lut: &Path, enc: Encoder) -> Vec<String> {
    let pix = match enc {
        Encoder::VideoToolbox => "p010le",
        Encoder::X265 => "yuv420p10le",
    };
    let vf = format!(
        "scale=in_color_matrix=bt709,format=gbrpf32le,lut3d=file={}:interp=tetrahedral,scale=out_color_matrix=bt709:out_range=tv,format={pix}",
        stills::filter_quote(lut)
    );
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"]
        .map(String::from)
        .to_vec();
    a.push(clip.to_string_lossy().into_owned());
    // Video and audio only: DJI's data tracks cannot go into a .mov.
    a.extend(["-map", "0:v:0", "-map", "0:a?", "-map_metadata", "0"].map(String::from));
    a.extend(["-vf".to_string(), vf]);
    a.extend(["-fps_mode", "passthrough"].map(String::from));
    match enc {
        Encoder::VideoToolbox => a.extend(
            [
                "-c:v",
                "hevc_videotoolbox",
                "-profile:v",
                "main10",
                "-b:v",
                "150M",
                "-allow_sw",
                "0",
            ]
            .map(String::from),
        ),
        Encoder::X265 => a.extend(
            [
                "-c:v",
                "libx265",
                "-preset",
                "fast",
                "-crf",
                "14",
                "-x265-params",
                "log-level=error",
            ]
            .map(String::from),
        ),
    }
    a.extend(["-pix_fmt", pix, "-tag:v", "hvc1"].map(String::from));
    a.extend(
        [
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
        ]
        .map(String::from),
    );
    a.extend(["-c:a", "copy", "-movflags", "+faststart", "-f", "mov"].map(String::from));
    a.push(out.to_string_lossy().into_owned());
    a
}

/// `ffmpeg -encoders` output lists the VideoToolbox HEVC encoder.
pub fn lists_videotoolbox(encoders_output: &str) -> bool {
    encoders_output
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some("hevc_videotoolbox"))
}

pub fn out_dir(flight_dir: &Path) -> PathBuf {
    flight_dir.join(FOLDER)
}

pub fn out_path(flight_dir: &Path, clip: &Path) -> PathBuf {
    out_dir(flight_dir).join(format!(
        "{}.mov",
        clip.file_stem().unwrap_or_default().to_string_lossy()
    ))
}

fn temp_path(out: &Path) -> PathBuf {
    let mut n = out.file_name().unwrap_or_default().to_os_string();
    n.push(".part");
    out.with_file_name(n)
}

fn marker_path(out: &Path) -> PathBuf {
    out.with_file_name(format!(
        ".{}.src",
        out.file_stem().unwrap_or_default().to_string_lossy()
    ))
}

fn stamp(p: &Path) -> String {
    match fs::metadata(p) {
        Ok(m) => {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("{}:{t}", m.len())
        }
        Err(_) => "missing".into(),
    }
}

/// What an existing copy must have been made from: source size/mtime, and the LUT.
fn marker(clip: &Path, lut: &Path) -> String {
    format!("{} | {} | {}", stamp(clip), lut.display(), stamp(lut))
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Convert,
    UpToDate,
    /// Not a clip that needs a copy, or cannot get one; the text is the note
    /// (empty = say nothing).
    Skip(String),
    /// D-Log M but no usable LUT.
    NoLut,
}

fn clip_name(clip: &Path) -> String {
    clip.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Decide what to do with one clip. `lut` is the configured LUT, already checked to exist.
pub fn judge(flight_dir: &Path, clip: &Path, lut: Option<&Path>, force: bool) -> Verdict {
    let color_md = video::srt_path(clip)
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|t| {
            let frames = video::parse_srt_frames(&t);
            frames.iter().find_map(|f| f.color_md.clone())
        });
    match stills::plan_color(color_md.as_deref(), lut, false) {
        ColorPlan::Apply(l) => {
            let out = out_path(flight_dir, clip);
            if !force
                && out.is_file()
                && fs::read_to_string(marker_path(&out)).ok().as_deref()
                    == Some(marker(clip, &l).as_str())
            {
                Verdict::UpToDate
            } else {
                Verdict::Convert
            }
        }
        ColorPlan::DlogMNoLut => Verdict::NoLut,
        ColorPlan::Hlg => Verdict::Skip(format!(
            "{}: HLG, tone mapping is not supported, so no ready-to-edit copy",
            clip_name(clip)
        )),
        ColorPlan::DlogOther => Verdict::Skip(format!(
            "{}: D-Log (not D-Log M), the D-Log M LUT does not fit, so no ready-to-edit copy",
            clip_name(clip)
        )),
        ColorPlan::Standard | ColorPlan::Unknown => Verdict::Skip(String::new()),
    }
}

/// Video clips directly inside a flight folder.
pub fn clips_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let n = p
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_uppercase();
                    p.is_file()
                        && !n.starts_with('.')
                        && (n.ends_with(".MP4") || n.ends_with(".MOV"))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// "Flight-2_1827_APN-999-12-345A" -> "Flight 2".
pub fn flight_label(dir: &Path) -> String {
    let n = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    match n.strip_prefix("Flight-").and_then(|r| r.split('_').next()) {
        Some(num) if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) => {
            format!("Flight {num}")
        }
        _ => n,
    }
}

fn find_ffmpeg() -> Result<PathBuf> {
    stills::find_tool("ffmpeg").context(FFMPEG_HINT)
}

fn has_videotoolbox(ffmpeg: &Path) -> bool {
    Command::new(ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .output()
        .map(|o| lists_videotoolbox(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(false)
}

fn run_ffmpeg(ffmpeg: &Path, args: &[String]) -> Result<()> {
    let nice = Command::new("nice")
        .arg("-n")
        .arg("15")
        .arg(ffmpeg)
        .args(args)
        .output();
    // No `nice` on this system: run at normal priority.
    let res = match nice {
        Ok(o) => o,
        Err(_) => Command::new(ffmpeg)
            .args(args)
            .output()
            .context("running ffmpeg")?,
    };
    if !res.status.success() {
        let s = String::from_utf8_lossy(&res.stderr);
        let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
        bail!(
            "ffmpeg: {}",
            lines[lines.len().saturating_sub(3)..].join(" | ")
        );
    }
    Ok(())
}

/// Convert one clip: temporary name, then rename; marker written last.
fn convert(
    ffmpeg: &Path,
    vt: bool,
    flight_dir: &Path,
    clip: &Path,
    lut: &Path,
    note: &dyn Fn(&str),
) -> Result<PathBuf> {
    let out = out_path(flight_dir, clip);
    fs::create_dir_all(out_dir(flight_dir))?;
    let tmp = temp_path(&out);
    let _ = fs::remove_file(&tmp);
    let mut r = Err(anyhow::anyhow!("no encoder"));
    if vt {
        r = run_ffmpeg(ffmpeg, &ffmpeg_args(clip, &tmp, lut, Encoder::VideoToolbox));
        if let Err(e) = &r {
            note(&format!(
                "{}: hardware encoder failed ({e:#}); trying software",
                clip_name(clip)
            ));
            let _ = fs::remove_file(&tmp);
        }
    }
    if r.is_err() {
        r = run_ffmpeg(ffmpeg, &ffmpeg_args(clip, &tmp, lut, Encoder::X265));
    }
    if let Err(e) = r {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    let _ = fs::remove_file(marker_path(&out));
    fs::rename(&tmp, &out)?;
    fs::write(marker_path(&out), marker(clip, lut))?;
    Ok(out)
}

#[derive(Debug, Default)]
pub struct Report {
    /// (flight label, clips made)
    pub made: Vec<(String, usize)>,
    pub failed: usize,
}

impl Report {
    pub fn total(&self) -> usize {
        self.made.iter().map(|(_, n)| n).sum()
    }
    pub fn lines(&self) -> Vec<String> {
        self.made
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(f, n)| {
                format!(
                    "{n} clip{} ready to edit in {f}",
                    if *n == 1 { "" } else { "s" }
                )
            })
            .collect()
    }
}

/// The configured LUT, if it exists.
fn lut_of(cfg: &Config) -> Result<Option<PathBuf>, String> {
    if cfg.dlogm_lut.is_empty() {
        return Ok(None);
    }
    let p = PathBuf::from(&cfg.dlogm_lut);
    if p.is_file() {
        Ok(Some(p))
    } else {
        Err(format!(
            "the LUT file {} does not exist. {NO_LUT_NOTE}",
            p.display()
        ))
    }
}

/// Hold for the whole run: one conversion at a time, across processes.
struct Lock(#[allow(dead_code)] fs::File);
fn take_lock() -> Option<Lock> {
    let state = crate::config::state_dir().ok()?;
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("edit.lock"))
        .ok()?;
    f.try_lock().ok().map(|_| Lock(f))
}

/// Make the copies for these flight folders. `note` gets progress and notes.
pub fn run_flights(
    cfg: &Config,
    dirs: &[PathBuf],
    force: bool,
    note: &dyn Fn(&str),
) -> Result<Report> {
    let mut report = Report::default();
    if !cfg.edit_copies && !force {
        return Ok(report);
    }
    let lut = match lut_of(cfg) {
        Ok(l) => l,
        Err(e) => {
            note(&e);
            return Ok(report);
        }
    };
    // Judge everything first, so nothing (not even ffmpeg) is needed when there is no work.
    let mut work: Vec<(&PathBuf, PathBuf)> = Vec::new();
    let mut no_lut = false;
    for d in dirs {
        for clip in clips_in(d) {
            match judge(d, &clip, lut.as_deref(), force) {
                Verdict::Convert => work.push((d, clip)),
                Verdict::NoLut => no_lut = true,
                Verdict::Skip(s) if !s.is_empty() => note(&s),
                _ => {}
            }
        }
    }
    if no_lut {
        note(NO_LUT_NOTE);
    }
    let Some(lut) = lut.filter(|_| !work.is_empty()) else {
        return Ok(report);
    };
    let Some(_lock) = take_lock() else {
        note("Another ready-to-edit conversion is already running.");
        return Ok(report);
    };
    let ffmpeg = find_ffmpeg()?;
    let vt = has_videotoolbox(&ffmpeg);
    for d in dirs {
        let mut n = 0;
        for (wd, clip) in work.iter().filter(|(wd, _)| *wd == d) {
            note(&format!(
                "Making a ready-to-edit copy of {}…",
                clip_name(clip)
            ));
            match convert(&ffmpeg, vt, wd, clip, &lut, note) {
                Ok(_) => n += 1,
                Err(e) => {
                    report.failed += 1;
                    note(&format!(
                        "{}: no ready-to-edit copy: {e:#}",
                        clip_name(clip)
                    ));
                }
            }
        }
        if n > 0 {
            report.made.push((flight_label(d), n));
        }
    }
    Ok(report)
}

// ---------- which flights ----------

const LAST_FILE: &str = "last-offload.txt";

/// Called by the offload run: the flight folders that got new files.
pub fn remember_last(state: &Path, dirs: &[PathBuf]) {
    if dirs.is_empty() {
        return;
    }
    let text: String = dirs.iter().map(|d| format!("{}\n", d.display())).collect();
    let _ = fs::write(state.join(LAST_FILE), text);
}

/// Folders of the last offload; with `since`, only if that offload happened after it.
pub fn last_offload(state: &Path, since: Option<SystemTime>) -> Vec<PathBuf> {
    let p = state.join(LAST_FILE);
    if let Some(s) = since {
        let fresh = fs::metadata(&p)
            .and_then(|m| m.modified())
            .map(|m| m + Duration::from_secs(1) >= s)
            .unwrap_or(false);
        if !fresh {
            return vec![];
        }
    }
    fs::read_to_string(p)
        .map(|t| {
            t.lines()
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// After a run: copies for the flights it touched. `note` for progress.
pub fn after_run(cfg: &Config, since: SystemTime, note: &dyn Fn(&str)) -> Report {
    if !cfg.edit_copies {
        return Report::default();
    }
    let Ok(state) = crate::config::state_dir() else {
        return Report::default();
    };
    let dirs = last_offload(&state, Some(since));
    if dirs.is_empty() {
        return Report::default();
    }
    run_flights(cfg, &dirs, false, note).unwrap_or_else(|e| {
        note(&format!("Ready-to-edit copies: {e:#}"));
        Report::default()
    })
}

/// `dji-offload edit-copies [FLIGHT] [--force]`.
pub fn run_cmd(cfg: &Config, flight: Option<PathBuf>, force: bool) -> Result<()> {
    let dirs = match flight {
        Some(f) if f.is_dir() => vec![f],
        Some(f) => bail!("{} is not a folder", f.display()),
        None => {
            let d = last_offload(&crate::config::state_dir()?, None);
            if d.is_empty() {
                bail!("no offload on record yet; pass a flight folder");
            }
            d
        }
    };
    let r = run_flights(
        &Config {
            edit_copies: true,
            ..cfg.clone()
        },
        &dirs,
        force,
        &|l| println!("{l}"),
    )?;
    match (r.total(), r.failed) {
        (0, 0) => println!("Nothing to do: no D-Log M clips needing a copy."),
        _ => r.lines().iter().for_each(|l| println!("{l}")),
    }
    if r.failed > 0 {
        bail!("{} clip(s) failed", r.failed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRT_DLOGM: &str = "1\n00:00:00,000 --> 00:00:00,033\n<font size=\"28\">FrameCnt: 1, DiffTime: 33ms\n2026-04-28 18:27:06.000\n[iso: 100] [shutter: 1/1250.0] [fnum: 2.8] [color_md: d_log_m] [latitude: 31.91] [longitude: -110.01]</font>\n\n";

    fn clip_with(dir: &Path, name: &str, color: &str) -> PathBuf {
        let c = dir.join(name);
        fs::write(&c, b"video").unwrap();
        fs::write(c.with_extension("SRT"), SRT_DLOGM.replace("d_log_m", color)).unwrap();
        c
    }

    fn lut(dir: &Path) -> PathBuf {
        let l = dir.join("my luts").join("D-Log M's.cube");
        fs::create_dir_all(l.parent().unwrap()).unwrap();
        fs::write(&l, b"LUT_3D_SIZE 2").unwrap();
        l
    }

    #[test]
    fn args_videotoolbox() {
        let a = ffmpeg_args(
            Path::new("/f/DJI_0001.MP4"),
            Path::new("/f/Ready to edit/DJI_0001.mov.part"),
            Path::new("/my luts/D-Log M's.cube"),
            Encoder::VideoToolbox,
        );
        let s = a.join(" ");
        assert!(
            s.contains("-c:v hevc_videotoolbox")
                && s.contains("-profile:v main10")
                && s.contains("-b:v 150M"),
            "{s}"
        );
        assert!(
            s.contains("-tag:v hvc1")
                && s.contains("-pix_fmt p010le")
                && s.contains("format=p010le"),
            "{s}"
        );
        assert!(
            s.contains("-c:a copy")
                && s.contains("-movflags +faststart")
                && s.contains("-fps_mode passthrough"),
            "{s}"
        );
        assert!(
            s.contains("-color_primaries bt709 -color_trc bt709 -colorspace bt709"),
            "{s}"
        );
        assert!(s.contains("-map 0:v:0 -map 0:a?"), "{s}");
        assert!(!s.contains("libx265"));
        assert_eq!(a.last().unwrap(), "/f/Ready to edit/DJI_0001.mov.part");
        // Float RGB before the LUT, 10-bit after, in that order.
        let vf = &a[a.iter().position(|x| x == "-vf").unwrap() + 1];
        assert!(
            vf.find("gbrpf32le").unwrap() < vf.find("lut3d").unwrap()
                && vf.find("lut3d").unwrap() < vf.find("format=p010le").unwrap(),
            "{vf}"
        );
        assert!(
            vf.contains(r"lut3d=file='/my luts/D-Log M'\''s.cube':interp=tetrahedral"),
            "{vf}"
        );
    }

    #[test]
    fn args_x265() {
        let a = ffmpeg_args(
            Path::new("c.MP4"),
            Path::new("o.mov.part"),
            Path::new("l.cube"),
            Encoder::X265,
        );
        let s = a.join(" ");
        assert!(
            s.contains("-c:v libx265")
                && s.contains("-crf 14")
                && s.contains("-pix_fmt yuv420p10le")
                && s.contains("format=yuv420p10le"),
            "{s}"
        );
        assert!(
            s.contains("-tag:v hvc1") && !s.contains("videotoolbox") && !s.contains("p010le"),
            "{s}"
        );
    }

    #[test]
    fn videotoolbox_detection() {
        let with = " V....D libx265              libx265 H.265\n V....D hevc_videotoolbox    VideoToolbox H.265 Encoder (codec hevc)\n";
        assert!(lists_videotoolbox(with));
        assert!(!lists_videotoolbox(
            " V....D libx265 libx265 H.265\n V....D h264_videotoolbox x\n"
        ));
    }

    #[test]
    fn naming_and_labels() {
        let d = Path::new("/Drone/2026-04-28/Flight-2_1827_APN-999-12-345A");
        assert_eq!(
            out_path(d, Path::new("/x/DJI_20260428182706_0001_D.MP4")),
            d.join("Ready to edit/DJI_20260428182706_0001_D.mov")
        );
        assert_eq!(
            temp_path(&d.join("Ready to edit/a.mov")),
            d.join("Ready to edit/a.mov.part")
        );
        assert_eq!(flight_label(d), "Flight 2");
        assert_eq!(flight_label(Path::new("/x/Odd folder")), "Odd folder");
    }

    #[test]
    fn detection_routes_each_colour_mode() {
        let t = tempfile::tempdir().unwrap();
        let l = lut(t.path());
        let dlog = clip_with(t.path(), "A.MP4", "d_log_m");
        let hlg = clip_with(t.path(), "B.MP4", "hlg");
        let normal = clip_with(t.path(), "C.MP4", "default");
        let plain = t.path().join("D.MP4");
        fs::write(&plain, b"v").unwrap();
        assert_eq!(judge(t.path(), &dlog, Some(&l), false), Verdict::Convert);
        assert!(
            matches!(judge(t.path(), &hlg, Some(&l), false), Verdict::Skip(s) if s.contains("HLG"))
        );
        assert_eq!(
            judge(t.path(), &normal, Some(&l), false),
            Verdict::Skip(String::new())
        );
        assert_eq!(
            judge(t.path(), &plain, Some(&l), false),
            Verdict::Skip(String::new()),
            "no SRT: unknown colour, skipped"
        );
        assert_eq!(judge(t.path(), &dlog, None, false), Verdict::NoLut);
        assert_eq!(
            judge(t.path(), &normal, None, false),
            Verdict::Skip(String::new()),
            "normal clips never need the LUT"
        );
        assert!(
            NO_LUT_NOTE.contains("dji-offload set dlogm-lut")
                && NO_LUT_NOTE.contains("D-Log M to Rec.709")
        );
    }

    #[test]
    fn up_to_date_copy_is_skipped_until_something_changes() {
        let t = tempfile::tempdir().unwrap();
        let l = lut(t.path());
        let c = clip_with(t.path(), "A.MP4", "d_log_m");
        let out = out_path(t.path(), &c);
        fs::create_dir_all(out.parent().unwrap()).unwrap();
        fs::write(&out, b"mov").unwrap();
        assert_eq!(
            judge(t.path(), &c, Some(&l), false),
            Verdict::Convert,
            "no marker yet"
        );
        fs::write(marker_path(&out), marker(&c, &l)).unwrap();
        assert_eq!(judge(t.path(), &c, Some(&l), false), Verdict::UpToDate);
        assert_eq!(
            judge(t.path(), &c, Some(&l), true),
            Verdict::Convert,
            "--force"
        );
        fs::write(&c, b"a longer clip").unwrap();
        assert_eq!(
            judge(t.path(), &c, Some(&l), false),
            Verdict::Convert,
            "source changed"
        );
        fs::write(marker_path(&out), marker(&c, &l)).unwrap();
        fs::write(&l, b"another lut entirely").unwrap();
        assert_eq!(
            judge(t.path(), &c, Some(&l), false),
            Verdict::Convert,
            "LUT changed"
        );
        fs::write(marker_path(&out), marker(&c, &l)).unwrap();
        fs::remove_file(&out).unwrap();
        assert_eq!(
            judge(t.path(), &c, Some(&l), false),
            Verdict::Convert,
            "copy deleted"
        );
    }

    /// A stand-in ffmpeg: writes its last argument, or fails when told to.
    #[cfg(unix)]
    fn fake_ffmpeg(dir: &Path, fail: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("ffmpeg");
        let body = if fail {
            "#!/bin/sh\necho boom >&2\nfor a; do last=$a; done\necho partial > \"$last\"\nexit 1\n"
        } else {
            "#!/bin/sh\nfor a; do last=$a; done\necho mov > \"$last\"\n"
        };
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    #[test]
    fn written_to_a_temp_name_then_renamed() {
        let t = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let l = lut(t.path());
        let c = clip_with(t.path(), "A.MP4", "d_log_m");
        let out = convert(
            &fake_ffmpeg(tools.path(), false),
            false,
            t.path(),
            &c,
            &l,
            &|_| {},
        )
        .unwrap();
        assert_eq!(out, t.path().join("Ready to edit/A.mov"));
        assert!(out.is_file() && !temp_path(&out).exists());
        assert_eq!(judge(t.path(), &c, Some(&l), false), Verdict::UpToDate);
        assert!(c.is_file(), "original untouched");

        let c2 = clip_with(t.path(), "B.MP4", "d_log_m");
        let r = convert(
            &fake_ffmpeg(tools.path(), true),
            true,
            t.path(),
            &c2,
            &l,
            &|_| {},
        );
        assert!(r.is_err());
        let o2 = out_path(t.path(), &c2);
        assert!(
            !o2.exists() && !temp_path(&o2).exists(),
            "a failed conversion leaves no file behind"
        );
    }

    #[test]
    fn report_lines() {
        let r = Report {
            made: vec![
                ("Flight 2".into(), 3),
                ("Flight 3".into(), 1),
                ("Flight 4".into(), 0),
            ],
            failed: 0,
        };
        assert_eq!(
            r.lines(),
            vec![
                "3 clips ready to edit in Flight 2",
                "1 clip ready to edit in Flight 3"
            ]
        );
        assert_eq!(r.total(), 4);
    }

    #[test]
    fn last_offload_is_remembered() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("Flight-1_0900");
        fs::create_dir_all(&f).unwrap();
        assert!(last_offload(t.path(), None).is_empty());
        remember_last(t.path(), &[f.clone(), t.path().join("gone")]);
        assert_eq!(last_offload(t.path(), None), vec![f.clone()]);
        assert_eq!(
            last_offload(t.path(), Some(SystemTime::now() - Duration::from_secs(60))),
            vec![f]
        );
        assert!(
            last_offload(t.path(), Some(SystemTime::now() + Duration::from_secs(600))).is_empty(),
            "an older offload is not redone"
        );
    }

    #[test]
    fn nothing_runs_when_off_or_without_lut() {
        let t = tempfile::tempdir().unwrap();
        clip_with(t.path(), "A.MP4", "d_log_m");
        let notes = std::sync::Mutex::new(Vec::<String>::new());
        let note = |s: &str| notes.lock().unwrap().push(s.to_string());
        let off = Config {
            edit_copies: false,
            ..Config::default()
        };
        assert_eq!(
            run_flights(&off, &[t.path().to_path_buf()], false, &note)
                .unwrap()
                .total(),
            0
        );
        assert!(notes.lock().unwrap().is_empty());
        let on = Config {
            edit_copies: true,
            dlogm_lut: String::new(),
            ..Config::default()
        };
        assert_eq!(
            run_flights(&on, &[t.path().to_path_buf()], false, &note)
                .unwrap()
                .total(),
            0
        );
        let n = notes.lock().unwrap();
        assert_eq!(n.len(), 1, "one clear note, however many clips: {n:?}");
        assert!(n[0].contains("dlogm-lut"));
    }
}
