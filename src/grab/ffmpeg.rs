//! The ffmpeg command lines behind the Still Grabber, and the small runners
//! that drive them. Building a command line is a plain function (tested on
//! any OS); running one needs the Homebrew `ffmpeg`.
//!
//! - **Proxy**: a 1280-px H.264 copy of a clip for playback in the window,
//!   colour-corrected through the LUT when the clip is D-Log M. Same frame
//!   rate and timestamps as the original, short keyframe interval so seeks
//!   are instant, no audio.
//! - **Filmstrip**: one sprite JPEG of small frames from the proxy.
//! - **Grey frames**: low-res luma of every proxy frame for the sharpness
//!   score, read as raw bytes from a pipe.
//! - **Preview frame**: one exact frame of the ORIGINAL at window size.
//! - **Grab**: one exact full-resolution frame of the original.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};

/// Proxy width in pixels.
pub const PROXY_WIDTH: u32 = 1280;
/// Filmstrip cell width in pixels.
pub const CELL_WIDTH: u32 = 160;
/// Filmstrip sprite columns.
pub const STRIP_COLS: u32 = 16;
/// Most filmstrip frames per clip.
const STRIP_MAX: f64 = 240.0;
/// Width of the grey frames scored for sharpness.
pub const SCORE_WIDTH: u32 = 320;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoder {
    /// Apple's hardware H.264 encoder.
    VideoToolbox,
    /// Software x264.
    X264,
}

/// Whether `ffmpeg -encoders` output lists `name`.
pub fn lists_encoder(listing: &str, name: &str) -> bool {
    listing.lines().any(|l| l.split_whitespace().nth(1) == Some(name))
}

/// The encoder to make proxies with: VideoToolbox when this ffmpeg has it.
pub fn detect_encoder(ffmpeg: &Path) -> Encoder {
    let out = Command::new(ffmpeg).args(["-hide_banner", "-encoders"]).stdin(Stdio::null()).output();
    match out {
        Ok(o) if lists_encoder(&String::from_utf8_lossy(&o.stdout), "h264_videotoolbox") => Encoder::VideoToolbox,
        _ => Encoder::X264,
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `lut3d` file argument, quoted for ffmpeg's filter syntax.
pub fn lut_filter(lut: &Path) -> String {
    format!("lut3d=file='{}'", lut.to_string_lossy().replace('\'', "'\\''"))
}

/// Seconds with enough digits for any frame rate.
fn secs(t: f64) -> String {
    format!("{:.6}", t.max(0.0))
}

/// Scale to `width` (height to match, even), then the LUT. The LUT runs on
/// the small frame, which is much cheaper than on 6K.
fn scale_chain(width: u32, lut: Option<&Path>) -> String {
    let mut vf = format!("scale={width}:-2:flags=bicubic");
    if let Some(l) = lut {
        vf.push(',');
        vf.push_str(&lut_filter(l));
    }
    vf
}

/// The proxy of `src` written to `out` (an `.mp4`), with ffmpeg's progress
/// on stdout.
pub fn proxy_args(src: &Path, out: &Path, lut: Option<&Path>, enc: Encoder) -> Vec<String> {
    let mut a = s(&["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
    if enc == Encoder::VideoToolbox {
        a.extend(s(&["-hwaccel", "videotoolbox"]));
    }
    a.extend(["-i".into(), path(src)]);
    a.extend(s(&["-map", "0:v:0", "-an", "-sn", "-dn", "-map_metadata", "-1", "-fps_mode", "passthrough"]));
    a.push("-vf".into());
    a.push(format!("{},format=yuv420p", scale_chain(PROXY_WIDTH, lut)));
    match enc {
        Encoder::VideoToolbox => a.extend(s(&["-c:v", "h264_videotoolbox", "-b:v", "6M", "-profile:v", "high", "-bf", "0"])),
        Encoder::X264 => a.extend(s(&["-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-bf", "0"])),
    }
    // A keyframe every 15 frames: seeking never decodes far.
    a.extend(s(&["-g", "15", "-tag:v", "avc1", "-movflags", "+faststart", "-progress", "pipe:1", "-nostats", "-f", "mp4"]));
    a.push(path(out));
    a
}

/// How a clip's filmstrip is laid out: `rate` frames a second, `count`
/// frames in a `cols` x `rows` sprite.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StripPlan {
    pub rate: f64,
    pub count: u32,
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
}

/// Up to 4 frames a second, at most 240 frames.
pub fn strip_plan(clip_secs: f64, width: u32, height: u32) -> StripPlan {
    let secs = if clip_secs.is_finite() && clip_secs > 0.0 { clip_secs } else { 1.0 };
    let rate = (STRIP_MAX / secs).clamp(0.05, 4.0);
    let count = ((secs * rate).ceil() as u32).max(1);
    let rows = count.div_ceil(STRIP_COLS);
    let cell_h = if width > 0 && height > 0 { even((CELL_WIDTH as f64 * height as f64 / width as f64).round() as u32) } else { 90 };
    StripPlan { rate, count, cols: STRIP_COLS, rows, cell_w: CELL_WIDTH, cell_h }
}

fn even(v: u32) -> u32 {
    (v.max(2) + 1) & !1
}

impl StripPlan {
    /// The cell showing the moment `t` seconds into the clip.
    #[cfg_attr(not(test), allow(dead_code))] // the page does the same in JS
    pub fn cell_at(&self, t: f64) -> u32 {
        ((t.max(0.0) * self.rate).round() as u32).min(self.count - 1)
    }
}

/// The filmstrip sprite of `proxy`.
pub fn strip_args(proxy: &Path, out: &Path, plan: &StripPlan) -> Vec<String> {
    let mut a = s(&["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"]);
    a.push(path(proxy));
    a.push("-vf".into());
    a.push(format!("fps={:.6},scale={}:{},tile={}x{}", plan.rate, plan.cell_w, plan.cell_h, plan.cols, plan.rows));
    a.extend(s(&["-frames:v", "1", "-q:v", "5", "-f", "image2", "-c:v", "mjpeg"]));
    a.push(path(out));
    a
}

/// Raw 8-bit luma frames of `input`, `w` x `h`, on stdout: every frame, or
/// `frames` frames from `start` seconds.
pub fn gray_args(input: &Path, start: Option<f64>, frames: Option<u64>, w: u32, h: u32) -> Vec<String> {
    let mut a = s(&["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if let Some(t) = start {
        a.extend(["-ss".into(), secs(t)]);
    }
    a.extend(["-i".into(), path(input)]);
    a.extend(s(&["-map", "0:v:0", "-an", "-fps_mode", "passthrough"]));
    if let Some(n) = frames {
        a.extend(["-frames:v".into(), n.to_string()]);
    }
    a.extend(["-vf".into(), format!("scale={w}:{h},format=gray")]);
    a.extend(s(&["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]));
    a
}

/// One frame of the original at `t`, `width` pixels wide, as JPEG on stdout.
pub fn preview_args(src: &Path, t: f64, width: u32, lut: Option<&Path>) -> Vec<String> {
    let mut a = s(&["-hide_banner", "-loglevel", "error", "-nostdin", "-ss"]);
    a.push(secs(t));
    a.extend(["-i".into(), path(src)]);
    a.extend(s(&["-map", "0:v:0", "-frames:v", "1", "-an"]));
    a.extend(["-vf".into(), scale_chain(width, lut)]);
    a.extend(s(&["-q:v", "3", "-f", "image2pipe", "-c:v", "mjpeg", "pipe:1"]));
    a
}

/// One full-resolution frame of the original at `t`, written to `out` (a
/// `.jpg`). No metadata is copied from the clip.
pub fn grab_args(src: &Path, t: f64, out: &Path, lut: Option<&Path>) -> Vec<String> {
    let mut a = s(&["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-ss"]);
    a.push(secs(t));
    a.extend(["-i".into(), path(src)]);
    a.extend(s(&["-map", "0:v:0", "-frames:v", "1", "-an", "-map_metadata", "-1"]));
    if let Some(l) = lut {
        a.extend(["-vf".into(), lut_filter(l)]);
    }
    a.extend(s(&["-q:v", "2", "-f", "image2", "-c:v", "mjpeg"]));
    a.push(path(out));
    a
}

/// Longest side H.264 takes; bigger clips are cut as HEVC (or, in
/// software, scaled down to 4K).
pub const H264_MAX_SIDE: u32 = 4096;

/// Frames `frames` of the original from `t`, cut to `out` (an `.mp4`):
/// frame-accurate (decoded, not stream-copied), full size, the LUT applied,
/// 8-bit 4:2:0 for any player, no audio, no metadata or chapters from the
/// camera, progress on stdout. `w` x `h` is the original's size (0 when
/// unknown).
#[allow(clippy::too_many_arguments)]
pub fn clip_args(src: &Path, t: f64, frames: u64, out: &Path, lut: Option<&Path>, enc: Encoder, w: u32, h: u32) -> Vec<String> {
    let long = w.max(h);
    let mut a = s(&["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
    if enc == Encoder::VideoToolbox {
        a.extend(s(&["-hwaccel", "videotoolbox"]));
    }
    a.extend(["-ss".into(), secs(t), "-i".into(), path(src)]);
    a.extend(s(&["-map", "0:v:0", "-an", "-sn", "-dn", "-map_metadata", "-1", "-map_chapters", "-1"]));
    a.extend(["-frames:v".into(), frames.max(1).to_string()]);
    let mut vf: Vec<String> = Vec::new();
    if enc == Encoder::X264 && long > H264_MAX_SIDE {
        vf.push(if w >= h { "scale=3840:-2:flags=lanczos".into() } else { "scale=-2:3840:flags=lanczos".into() });
    }
    if let Some(l) = lut {
        vf.push(lut_filter(l));
    }
    vf.push("format=yuv420p".into());
    a.extend(["-vf".into(), vf.join(",")]);
    // About 0.2 bit a pixel at 30p: ~50 Mb/s for 4K, ~120 Mb/s for 6K; plenty
    // for fast passes over brush, and still small enough to share.
    let mbps = ((w.max(1920) as f64 * h.max(1080) as f64 * 30.0 * 0.2) / 1e6).round().clamp(20.0, 150.0) as u32;
    match enc {
        Encoder::VideoToolbox if long > H264_MAX_SIDE => a.extend(["-c:v".into(), "hevc_videotoolbox".into(), "-b:v".into(), format!("{mbps}M"), "-tag:v".into(), "hvc1".into()]),
        Encoder::VideoToolbox => a.extend(["-c:v".into(), "h264_videotoolbox".into(), "-b:v".into(), format!("{mbps}M"), "-profile:v".into(), "high".into(), "-tag:v".into(), "avc1".into()]),
        Encoder::X264 => a.extend(s(&["-c:v", "libx264", "-preset", "veryfast", "-crf", "17", "-tag:v", "avc1"])),
    }
    a.extend(s(&["-movflags", "+faststart", "-progress", "pipe:1", "-nostats", "-f", "mp4"]));
    a.push(path(out));
    a
}

/// Seconds of output written, from one `-progress` line.
pub fn progress_secs(line: &str) -> Option<f64> {
    let (k, v) = line.trim().split_once('=')?;
    match k {
        // Both are microseconds (out_time_ms is misnamed in ffmpeg).
        "out_time_us" | "out_time_ms" => v.trim().parse::<i64>().ok().filter(|v| *v >= 0).map(|v| v as f64 / 1e6),
        "out_time" => {
            let mut parts = v.trim().split(':');
            let (h, m, sec) = (parts.next()?.parse::<f64>().ok()?, parts.next()?.parse::<f64>().ok()?, parts.next()?.parse::<f64>().ok()?);
            Some(h * 3600.0 + m * 60.0 + sec)
        }
        _ => None,
    }
}

fn tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" | ")
}

/// Run ffmpeg with `-progress pipe:1` in `args`, calling `on` with the
/// fraction done. Stops (and fails) when `cancel` is set.
pub fn run_progress(ffmpeg: &Path, args: &[String], total_secs: f64, cancel: &AtomicBool, mut on: impl FnMut(f64)) -> Result<()> {
    let mut child = Command::new(ffmpeg).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running ffmpeg")?;
    let stderr = child.stderr.take();
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                break;
            }
            if let Some(t) = progress_secs(&line)
                && total_secs > 0.0
            {
                on((t / total_secs).clamp(0.0, 1.0));
            }
        }
    }
    let status = child.wait()?;
    let err = err.join().unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    if !status.success() {
        bail!("ffmpeg: {}", tail(&err));
    }
    Ok(())
}

/// Run ffmpeg and return its stdout.
pub fn run_output(ffmpeg: &Path, args: &[String]) -> Result<Vec<u8>> {
    let o = Command::new(ffmpeg).args(args).stdin(Stdio::null()).output().context("running ffmpeg")?;
    if !o.status.success() {
        bail!("ffmpeg: {}", tail(&String::from_utf8_lossy(&o.stderr)));
    }
    Ok(o.stdout)
}

/// Run ffmpeg producing raw `w` x `h` grey frames on stdout; `on` gets each
/// frame. Returns how many were read.
pub fn read_gray(ffmpeg: &Path, args: &[String], w: u32, h: u32, cancel: &AtomicBool, mut on: impl FnMut(&[u8])) -> Result<usize> {
    let size = (w * h) as usize;
    let mut child = Command::new(ffmpeg).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("running ffmpeg")?;
    let stderr = child.stderr.take();
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let mut n = 0;
    if let Some(mut out) = child.stdout.take() {
        let mut buf = vec![0u8; size];
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                break;
            }
            match out.read_exact(&mut buf) {
                Ok(()) => {
                    on(&buf);
                    n += 1;
                }
                Err(_) => break,
            }
        }
    }
    let status = child.wait()?;
    let err = err.join().unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    if !status.success() {
        bail!("ffmpeg: {}", tail(&err));
    }
    Ok(n)
}

/// `name.ext` -> `.name.part.ext` beside it: written there, then renamed, so
/// a half-written file is never taken for a finished one.
pub fn part_path(p: &Path) -> PathBuf {
    let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    p.with_file_name(format!(".{name}.part{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at<'a>(a: &'a [String], k: &str) -> &'a str {
        &a[a.iter().position(|x| x == k).unwrap_or_else(|| panic!("no {k} in {a:?}")) + 1]
    }

    #[test]
    fn clip_cut_args() {
        let src = Path::new("/f/DJI_0001_D.MP4");
        let out = Path::new("/f/Clips/x.mp4.part");
        let lut = Path::new("/l/D-Log M.cube");
        let a = clip_args(src, 12.5, 240, out, Some(lut), Encoder::VideoToolbox, 3840, 2160);
        let j = a.join(" ");
        // frame-accurate seek before the input, exact frame count
        let ss = a.iter().position(|x| x == "-ss").unwrap();
        assert!(ss < a.iter().position(|x| x == "-i").unwrap());
        assert_eq!(a[ss + 1], "12.500000");
        assert!(j.contains("-frames:v 240"), "{j}");
        // no audio, no camera metadata, LUT then 8-bit 4:2:0
        assert!(j.contains("-an") && j.contains("-map_metadata -1") && j.contains("-map_chapters -1"), "{j}");
        assert!(j.contains("lut3d=file='/l/D-Log M.cube',format=yuv420p"), "{j}");
        assert!(j.contains("h264_videotoolbox") && j.contains("-tag:v avc1") && j.contains("+faststart"), "{j}");
        assert!(j.contains("-b:v 50M"), "{j}");
        assert_eq!(a.last().unwrap(), "/f/Clips/x.mp4.part");
        assert!(!j.contains(" -c copy") && !j.contains("-c:v copy"));
        // over 4K: HEVC in hardware; software scales to 4K and stays H.264
        let a = clip_args(src, 0.0, 30, out, None, Encoder::VideoToolbox, 6016, 3384).join(" ");
        assert!(a.contains("hevc_videotoolbox") && a.contains("-tag:v hvc1") && a.contains("-vf format=yuv420p"), "{a}");
        assert!(a.contains("-b:v 122M"), "{a}");
        let a = clip_args(src, 0.0, 30, out, None, Encoder::X264, 6016, 3384).join(" ");
        assert!(a.contains("libx264") && a.contains("scale=3840:-2") && !a.contains("hwaccel"), "{a}");
        let a = clip_args(src, 0.0, 30, out, None, Encoder::X264, 3384, 6016).join(" ");
        assert!(a.contains("scale=-2:3840"), "{a}");
        // unknown size: a sane bitrate
        let a = clip_args(src, 0.0, 0, out, None, Encoder::VideoToolbox, 0, 0).join(" ");
        assert!(a.contains("-b:v 20M") && a.contains("-frames:v 1"), "{a}");
    }

    #[test]
    fn encoder_listing() {
        let l = " V....D libx264              libx264 H.264\n V....D h264_videotoolbox    VideoToolbox H.264 Encoder (codec h264)\n";
        assert!(lists_encoder(l, "h264_videotoolbox"));
        assert!(lists_encoder(l, "libx264"));
        assert!(!lists_encoder(l, "hevc_videotoolbox"));
        assert!(!lists_encoder("h264_videotoolbox is great", "h264_videotoolbox"));
    }

    #[test]
    fn proxy_command_lines() {
        let lut = Path::new("/luts/D-Log M's.cube");
        let a = proxy_args(Path::new("/f/DJI_0143.MP4"), Path::new("/f/.dji-offload/proxy/x.mp4"), Some(lut), Encoder::VideoToolbox);
        assert_eq!(at(&a, "-hwaccel"), "videotoolbox");
        assert!(a.iter().position(|x| x == "-hwaccel") < a.iter().position(|x| x == "-i"));
        assert_eq!(at(&a, "-i"), "/f/DJI_0143.MP4");
        assert_eq!(at(&a, "-c:v"), "h264_videotoolbox");
        assert_eq!(at(&a, "-vf"), "scale=1280:-2:flags=bicubic,lut3d=file='/luts/D-Log M'\\''s.cube',format=yuv420p");
        assert_eq!(at(&a, "-fps_mode"), "passthrough");
        assert_eq!(at(&a, "-g"), "15");
        assert_eq!(at(&a, "-progress"), "pipe:1");
        assert!(a.contains(&"-an".to_string()));
        assert_eq!(a.last().unwrap(), "/f/.dji-offload/proxy/x.mp4");
        let a = proxy_args(Path::new("c.MP4"), Path::new("o.mp4"), None, Encoder::X264);
        assert!(!a.contains(&"-hwaccel".to_string()));
        assert_eq!(at(&a, "-c:v"), "libx264");
        assert_eq!(at(&a, "-vf"), "scale=1280:-2:flags=bicubic,format=yuv420p");
    }

    #[test]
    fn filmstrip_layout() {
        // 2:41 at 4/s would be 644 frames: thinned to 240
        let p = strip_plan(161.0, 6016, 3384);
        assert_eq!(p.count, 240);
        assert!((p.rate - 240.0 / 161.0).abs() < 1e-9);
        assert_eq!((p.cols, p.rows, p.cell_w, p.cell_h), (16, 15, 160, 90));
        // a short clip: 4 a second
        let p = strip_plan(10.0, 1920, 1080);
        assert_eq!((p.rate, p.count, p.rows), (4.0, 40, 3));
        assert_eq!(p.cell_at(0.0), 0);
        assert_eq!(p.cell_at(2.0), 8);
        assert_eq!(p.cell_at(99.0), 39);
        // 4:3 and unknown sizes
        assert_eq!(strip_plan(10.0, 4000, 3000).cell_h, 120);
        assert_eq!(strip_plan(0.0, 0, 0).count, 4);
        let a = strip_args(Path::new("p.mp4"), Path::new("s.jpg"), &strip_plan(10.0, 1920, 1080));
        assert_eq!(at(&a, "-vf"), "fps=4.000000,scale=160:90,tile=16x3");
        assert_eq!(at(&a, "-frames:v"), "1");
    }

    #[test]
    fn frame_command_lines() {
        let a = gray_args(Path::new("p.mp4"), Some(1.25), Some(31), 320, 180);
        assert!(a.iter().position(|x| x == "-ss") < a.iter().position(|x| x == "-i"));
        assert_eq!(at(&a, "-ss"), "1.250000");
        assert_eq!(at(&a, "-frames:v"), "31");
        assert_eq!(at(&a, "-vf"), "scale=320:180,format=gray");
        assert_eq!(a.last().unwrap(), "pipe:1");
        let a = gray_args(Path::new("p.mp4"), None, None, 320, 180);
        assert!(!a.contains(&"-ss".to_string()) && !a.contains(&"-frames:v".to_string()));

        let a = preview_args(Path::new("/c/a.MP4"), 72.4, 1280, None);
        assert_eq!(at(&a, "-ss"), "72.400000");
        assert_eq!(at(&a, "-vf"), "scale=1280:-2:flags=bicubic");
        assert_eq!(at(&a, "-c:v"), "mjpeg");

        let a = grab_args(Path::new("/c/a.MP4"), -1.0, Path::new("/o/x.jpg"), Some(Path::new("/l.cube")));
        assert_eq!(at(&a, "-ss"), "0.000000");
        assert_eq!(at(&a, "-vf"), "lut3d=file='/l.cube'");
        assert_eq!(at(&a, "-map_metadata"), "-1");
        assert_eq!(at(&a, "-q:v"), "2");
        assert_eq!(a.last().unwrap(), "/o/x.jpg");
        let a = grab_args(Path::new("a.MP4"), 1.0, Path::new("x.jpg"), None);
        assert!(!a.contains(&"-vf".to_string()));
    }

    #[test]
    fn progress_lines() {
        assert_eq!(progress_secs("out_time_us=1500000"), Some(1.5));
        assert_eq!(progress_secs("out_time_ms=2000000"), Some(2.0));
        assert_eq!(progress_secs("out_time=00:01:02.500000"), Some(62.5));
        assert_eq!(progress_secs("out_time_us=N/A"), None);
        assert_eq!(progress_secs("out_time_us=-9223372036854775807"), None);
        assert_eq!(progress_secs("frame=120"), None);
        assert_eq!(progress_secs("progress=end"), None);
    }

    #[test]
    fn part_files_are_hidden_beside_the_target() {
        assert_eq!(part_path(Path::new("/a/b/x.jpg")), Path::new("/a/b/.x.part.jpg"));
        assert_eq!(part_path(Path::new("/a/p.mp4")), Path::new("/a/.p.part.mp4"));
    }
}
