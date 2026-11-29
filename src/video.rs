//! Video clips in a flight folder: how many, how long, what format, where they
//! were shot, and which ones look wrong.
//!
//! Length, size and frame rate come from the MP4/MOV `moov` box (a tiny box
//! reader, no media library); when that cannot be read the length falls back
//! to the last timestamp in the `.SRT` telemetry sidecar. Positions come from
//! the `.SRT` track, thinned to about one sample per second.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

use crate::coverage::{self, TrackPoint, VideoCoverage, srt_field, valid_fix};
use crate::geo::Ring;
use crate::pointing::LogLookup;

/// Clips shorter than this are probably accidental recordings.
pub const MIN_CLIP_SECS: f64 = 3.0;
/// Telemetry is thinned to one sample per this many milliseconds.
const SAMPLE_MS: u64 = 1000;
/// A `moov` box bigger than this is not read.
const MAX_MOOV_BYTES: u64 = 64 * 1024 * 1024;

// ---------- MP4 ----------

/// What the container says about a clip.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mp4Info {
    pub secs: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Direct children of a box body: `(type, body)`.
fn children(buf: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= buf.len() {
        let Some(size) = be32(buf, at) else { break };
        let kind = &buf[at + 4..at + 8];
        let (hdr, len) = match size {
            0 => (8, buf.len() - at),
            1 => match be64(buf, at + 8) {
                Some(l) => (16, usize::try_from(l).unwrap_or(usize::MAX)),
                None => break,
            },
            n => (8, n as usize),
        };
        // `len` comes from the file: a lying 64-bit size must not wrap around.
        let Some(end) = at
            .checked_add(len)
            .filter(|&e| len >= hdr && e <= buf.len())
        else {
            break;
        };
        out.push((kind, &buf[at + hdr..end]));
        at = end;
    }
    out
}

fn child<'a>(buf: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    children(buf)
        .into_iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, b)| b)
}

/// The `moov` box body of an MP4/MOV, found by hopping over `mdat`.
fn read_moov(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let total = f.metadata().ok()?.len();
    let mut pos = 0u64;
    while pos + 8 <= total {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 16];
        let got = f.read(&mut h).ok()?;
        if got < 8 {
            return None;
        }
        let size = u32::from_be_bytes(h[..4].try_into().ok()?) as u64;
        let (hdr, len) = match size {
            0 => (8, total - pos),
            1 if got >= 16 => (16, u64::from_be_bytes(h[8..16].try_into().ok()?)),
            1 => return None,
            n => (8, n),
        };
        if len < hdr || pos + len > total {
            return None;
        }
        if &h[4..8] == b"moov" {
            let body = len - hdr;
            if body > MAX_MOOV_BYTES {
                return None;
            }
            f.seek(SeekFrom::Start(pos + hdr)).ok()?;
            let mut buf = vec![0u8; body as usize];
            f.read_exact(&mut buf).ok()?;
            return Some(buf);
        }
        pos += len;
    }
    None
}

/// (timescale, duration) from an `mvhd` or `mdhd` body.
fn time_header(b: &[u8]) -> Option<(u32, u64)> {
    match *b.first()? {
        0 => Some((be32(b, 12)?, be32(b, 16)? as u64)),
        1 => Some((be32(b, 20)?, be64(b, 24)?)),
        _ => None,
    }
}

/// Parse a `moov` body.
pub fn parse_moov(moov: &[u8]) -> Mp4Info {
    let mut info = Mp4Info::default();
    let secs = |ts: u32, d: u64| (ts > 0).then(|| d as f64 / ts as f64);
    if let Some((ts, d)) = child(moov, b"mvhd").and_then(time_header) {
        info.secs = secs(ts, d);
    }
    for (kind, trak) in children(moov) {
        if kind != b"trak" {
            continue;
        }
        let Some(mdia) = child(trak, b"mdia") else {
            continue;
        };
        // hdlr: version/flags, predefined, handler type.
        if child(mdia, b"hdlr").and_then(|h| h.get(8..12)) != Some(b"vide".as_slice()) {
            continue;
        }
        if let Some(tkhd) = child(trak, b"tkhd") {
            let at = if tkhd.first() == Some(&1) { 88 } else { 76 };
            let (w, h) = (be32(tkhd, at), be32(tkhd, at + 4));
            info.width = w.map(|w| w >> 16).filter(|w| *w > 0);
            info.height = h.map(|h| h >> 16).filter(|h| *h > 0);
        }
        let media_ts = child(mdia, b"mdhd").and_then(time_header);
        if let Some((ts, d)) = media_ts
            && let Some(s) = secs(ts, d)
        {
            info.secs = Some(s);
        }
        // Frame rate: samples over the time they span.
        if let (Some((ts, _)), Some(stts)) = (
            media_ts,
            child(mdia, b"minf")
                .and_then(|m| child(m, b"stbl"))
                .and_then(|s| child(s, b"stts")),
        ) {
            let n = be32(stts, 4).unwrap_or(0) as usize;
            let (mut samples, mut ticks) = (0u64, 0u64);
            for i in 0..n {
                let (Some(c), Some(d)) = (be32(stts, 8 + i * 8), be32(stts, 12 + i * 8)) else {
                    break;
                };
                samples += c as u64;
                ticks += c as u64 * d as u64;
            }
            if ticks > 0 && ts > 0 && samples > 1 {
                info.fps = Some(samples as f64 * ts as f64 / ticks as f64);
            }
        }
        break;
    }
    info
}

/// Length, size and frame rate of an MP4/MOV, as far as it can be read.
pub fn probe(path: &Path) -> Mp4Info {
    read_moov(path).map(|m| parse_moov(&m)).unwrap_or_default()
}

// ---------- SRT ----------

/// A parsed `.SRT` track.
#[derive(Debug, Default)]
pub struct SrtTrack {
    /// Valid fixes, thinned to about one per second.
    pub points: Vec<TrackPoint>,
    /// Valid fixes before thinning.
    pub fixes: usize,
    /// End time of the last subtitle block.
    pub end_secs: Option<f64>,
}

fn srt_time(s: &str) -> Option<u64> {
    let s = s.trim().replace(',', ".");
    let mut it = s.split(':');
    let (h, m, sec) = (
        it.next()?.parse::<u64>().ok()?,
        it.next()?.parse::<u64>().ok()?,
        it.next()?.parse::<f64>().ok()?,
    );
    Some(
        h.saturating_mul(3_600_000)
            .saturating_add(m.saturating_mul(60_000))
            .saturating_add((sec * 1000.0).round() as u64),
    )
}

/// One subtitle block of a `.SRT`: a video frame (or a few) with its telemetry.
/// Mavic 4 Pro blocks look like
/// `FrameCnt: 1, DiffTime: 16ms` / `2026-11-28 15:41:32.743` /
/// `[iso: 160] [shutter: 1/1250.0] [fnum: 2.8] [color_md: default] [focal_len: 70.00]
///  [latitude: 31.91] [longitude: -110.01] [rel_alt: 119.855 abs_alt: 1559.013]`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SrtFrame {
    /// Start and end of the block, ms from the start of the clip.
    pub start_ms: u64,
    pub end_ms: u64,
    /// Camera local clock time of the frame (the timestamp line).
    pub time: Option<NaiveDateTime>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub rel_alt_m: Option<f64>,
    pub abs_alt_m: Option<f64>,
    pub iso: Option<f64>,
    /// Shutter time in seconds (`1/1250.0` -> 0.0008).
    pub shutter_s: Option<f64>,
    pub fnum: Option<f64>,
    pub focal_len: Option<f64>,
    /// Colour profile as written, e.g. `default`, `dlog_m`, `hlg`.
    pub color_md: Option<String>,
    pub gimbal_pitch: Option<f64>,
    pub gimbal_yaw: Option<f64>,
}

/// `key: text` (whitespace allowed before the colon), up to `]`, `,` or the
/// next `other_key:`; `None` when absent or empty.
pub(crate) fn srt_text(block: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(off) = block[from..].find(key) {
        let i = from + off;
        from = i + key.len();
        if block[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let Some(rest) = block[from..].trim_start().strip_prefix(':') else {
            continue;
        };
        let value = rest.split([']', ',', '\n']).next().unwrap_or("");
        let words: Vec<&str> = value
            .split_whitespace()
            .take_while(|w| !w.ends_with(':'))
            .collect();
        let v = words.join(" ");
        return (!v.is_empty()).then_some(v);
    }
    None
}

/// `1/1250.0` or `0.0008` -> seconds.
fn shutter_secs(text: &str) -> Option<f64> {
    let t = text.trim().trim_end_matches('s');
    let v = match t.split_once('/') {
        Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
        None => t.parse::<f64>().ok()?,
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

/// The timestamp line of a block: `2026-11-28 15:41:32.743`.
fn srt_clock(block: &str) -> Option<NaiveDateTime> {
    block.lines().find_map(|l| {
        let l = l.split('<').next().unwrap_or(l).trim();
        NaiveDateTime::parse_from_str(l, "%Y-%m-%d %H:%M:%S%.f").ok()
    })
}

fn parse_block(block: &str) -> Option<SrtFrame> {
    let arrow = block.lines().find(|l| l.contains("-->"))?;
    let (a, b) = arrow.split_once("-->")?;
    let (start_ms, end_ms) = (srt_time(a)?, srt_time(b)?);
    let f = |keys: &[&str]| keys.iter().find_map(|k| srt_field(block, k));
    let fix = srt_field(block, "latitude")
        .zip(srt_field(block, "longitude"))
        .and_then(|(la, lo)| valid_fix(la, lo));
    // Older firmware writes f-number x 100 (`fnum: 280`).
    let fnum = f(&["fnum"]).map(|n| if n >= 10.0 { n / 100.0 } else { n });
    Some(SrtFrame {
        start_ms,
        end_ms,
        time: srt_clock(block),
        lat: fix.map(|p| p.0),
        lon: fix.map(|p| p.1),
        rel_alt_m: f(&["rel_alt"]),
        abs_alt_m: f(&["abs_alt"]),
        iso: f(&["iso"]),
        shutter_s: srt_text(block, "shutter").and_then(|t| shutter_secs(&t)),
        fnum,
        focal_len: f(&["focal_len"]),
        color_md: srt_text(block, "color_md"),
        gimbal_pitch: f(&["gb_pitch", "gimbal_pitch"]),
        gimbal_yaw: f(&["gb_yaw", "gimbal_yaw"]),
    })
}

/// Every block of a `.SRT`, unthinned and in file order.
pub fn parse_srt_frames(text: &str) -> Vec<SrtFrame> {
    let mut out = Vec::new();
    let mut block = String::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            if !block.is_empty() {
                out.extend(parse_block(&block));
                block.clear();
            }
        } else {
            block.push_str(line);
            block.push('\n');
        }
    }
    out
}

pub fn parse_srt(text: &str) -> SrtTrack {
    let mut track = SrtTrack::default();
    let mut last_kept: Option<u64> = None;
    let mut end_ms = 0u64;
    let mut handle = |block: &str| {
        let Some(arrow) = block.lines().find(|l| l.contains("-->")) else {
            return;
        };
        let Some((a, b)) = arrow.split_once("-->") else {
            return;
        };
        let (Some(start), Some(end)) = (srt_time(a), srt_time(b)) else {
            return;
        };
        end_ms = end_ms.max(end);
        let (Some(lat), Some(lon)) = (srt_field(block, "latitude"), srt_field(block, "longitude"))
        else {
            return;
        };
        let Some((lat, lon)) = valid_fix(lat, lon) else {
            return;
        };
        track.fixes += 1;
        if last_kept.is_some_and(|t| start < t + SAMPLE_MS) {
            return;
        }
        last_kept = Some(start);
        let f = |keys: &[&str]| keys.iter().find_map(|k| srt_field(block, k));
        track.points.push(TrackPoint {
            lat,
            lon,
            yaw: f(&["gb_yaw", "gimbal_yaw"]),
            pitch: f(&["gb_pitch", "gimbal_pitch"]),
            rel_alt_m: f(&["rel_alt"]),
            time: srt_clock(block),
        });
    };
    let mut block = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !block.is_empty() {
                handle(&block);
                block.clear();
            }
        } else {
            block.push_str(line);
            block.push('\n');
        }
    }
    if !block.is_empty() {
        handle(&block);
    }
    track.end_secs = (end_ms > 0).then(|| end_ms as f64 / 1000.0);
    track
}

/// The `.SRT` sidecar next to a clip, either case.
pub fn srt_path(video: &Path) -> Option<PathBuf> {
    [video.with_extension("SRT"), video.with_extension("srt")]
        .into_iter()
        .find(|p| p.is_file())
}

// ---------- per flight ----------

#[derive(Debug, Clone)]
pub struct Clip {
    pub secs: Option<f64>,
}

/// What the flight's video looks like.
#[derive(Debug, Clone)]
pub struct VideoReport {
    pub clips: Vec<Clip>,
    pub total_secs: f64,
    /// e.g. ("3840x2160 30 fps", 6), most common first.
    pub formats: Vec<(String, usize)>,
    /// Clips to look at, e.g. "0003 is under 3 s".
    pub flags: Vec<String>,
    /// Against the main parcel, when there is one and the clips have GPS.
    pub coverage: Option<VideoCoverage>,
    /// Samples whose gimbal pitch and heading came from the controller flight
    /// log because the `.SRT` has none.
    pub from_log_samples: usize,
}

/// `DJI_20260428182706_0042_D.MP4` -> `0042`.
fn short_name(p: &Path) -> String {
    let n = p
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    n.split('_').nth(2).map(str::to_string).unwrap_or(n)
}

pub fn fmt_duration(secs: f64) -> String {
    if secs < 90.0 {
        format!("{:.0} s", secs)
    } else {
        format!("{:.0} min", secs / 60.0)
    }
}

/// Fill missing gimbal pitch and heading from the flight log by time. Returns
/// how many samples were filled.
pub fn fill_from_logs(points: &mut [TrackPoint], logs: &LogLookup) -> usize {
    let mut n = 0;
    for p in points.iter_mut() {
        let Some(time) = p.time else { continue };
        if p.yaw.is_some() && p.pitch.is_some() {
            continue;
        }
        if let Some(pt) = logs.at_local(time) {
            p.yaw = p.yaw.or(Some(pt.camera_heading()));
            p.pitch = p.pitch.or(Some(pt.gimbal_pitch));
            n += 1;
        }
    }
    n
}

/// Look at every clip in `videos` (MP4/MOV paths) and, with the main parcel's
/// rings, work out which sides of it were filmed. `logs` supplies the camera
/// heading the `.SRT` lacks (Mavic 4 Pro), joined by time.
pub fn analyze(
    videos: &[PathBuf],
    parcel: Option<&[Ring]>,
    logs: Option<&LogLookup>,
) -> VideoReport {
    let mut clips = Vec::new();
    let mut points: Vec<TrackPoint> = Vec::new();
    let mut flags = Vec::new();
    let mut from_log = 0usize;
    let mut formats: BTreeMap<String, usize> = BTreeMap::new();
    for p in videos {
        let info = probe(p);
        let name = short_name(p);
        let srt = srt_path(p);
        let track = srt
            .as_ref()
            .and_then(|s| fs::read(s).ok())
            .map(|b| parse_srt(&String::from_utf8_lossy(&b)))
            .unwrap_or_default();
        let secs = info.secs.or(track.end_secs);
        if srt.is_none() {
            flags.push(format!("{name} has no .SRT"));
        } else if track.fixes == 0 {
            flags.push(format!("{name} has no GPS"));
        }
        if secs.is_some_and(|s| s < MIN_CLIP_SECS) {
            flags.push(format!("{name} is under {MIN_CLIP_SECS:.0} s"));
        }
        if let (Some(w), Some(h)) = (info.width, info.height) {
            let fps = info
                .fps
                .map(|f| format!(" {} fps", f.round() as u32))
                .unwrap_or_default();
            *formats.entry(format!("{w}x{h}{fps}")).or_default() += 1;
        }
        let mut clip_points = track.points.clone();
        if let Some(l) = logs {
            from_log += fill_from_logs(&mut clip_points, l);
        }
        points.extend(clip_points);
        clips.push(Clip { secs });
    }
    let mut formats: Vec<(String, usize)> = formats.into_iter().collect();
    formats.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let coverage = parcel
        .filter(|_| !points.is_empty())
        .and_then(|rings| coverage::video_coverage(&points, rings));
    let total_secs = clips.iter().filter_map(|c| c.secs).sum();
    VideoReport {
        clips,
        total_secs,
        formats,
        flags,
        coverage,
        from_log_samples: from_log,
    }
}

impl VideoReport {
    /// "8 clips, 11 min, filmed N/E/W sides"
    pub fn headline(&self) -> String {
        let n = self.clips.len();
        let mut s = format!(
            "{n} {}, {}",
            if n == 1 { "clip" } else { "clips" },
            fmt_duration(self.total_secs)
        );
        if let Some(c) = &self.coverage {
            s.push_str(", ");
            s.push_str(&c.describe());
        }
        s
    }

    /// "2 clips to check (0003 is under 3 s, 0005 has no GPS)", or `None`.
    pub fn flag_line(&self) -> Option<String> {
        if self.flags.is_empty() {
            return None;
        }
        let shown: Vec<&str> = self.flags.iter().take(4).map(String::as_str).collect();
        let more = if self.flags.len() > 4 { ", …" } else { "" };
        let n = self.flags.len();
        Some(format!(
            "{n} video {} ({}{more})",
            if n == 1 { "note" } else { "notes" },
            shown.join(", ")
        ))
    }

    /// Something worth re-shooting or fixing before leaving.
    pub fn needs_attention(&self) -> bool {
        !self.flags.is_empty() || self.coverage.as_ref().is_some_and(|c| !c.near_parcel())
    }

    /// Lines for `field-checks.txt`.
    pub fn text(&self) -> String {
        let mut t = format!("Video: {}\n", self.headline());
        if !self.formats.is_empty() {
            let f: Vec<String> = self
                .formats
                .iter()
                .map(|(f, n)| format!("{f} x{n}"))
                .collect();
            t += &format!("  Format: {}\n", f.join(", "));
        }
        if let Some(c) = &self.coverage {
            let l = ["north", "east", "south", "west"];
            let missing: Vec<&str> = (0..4)
                .filter(|&i| !c.sides_filmed()[i])
                .map(|i| l[i])
                .collect();
            let how = match (c.with_heading, self.from_log_samples > 0) {
                (true, true) => "camera heading from the controller flight log",
                (true, false) => "camera heading from the SRT",
                (false, _) => {
                    "position only, no camera heading in the SRT or a matching flight log"
                }
            };
            t += &format!("  Coverage: {} ({how})\n", c.describe());
            if c.near_parcel() && !missing.is_empty() && missing.len() < 4 {
                t += &format!("  Not filmed from the {} side(s)\n", missing.join(", "));
            }
        }
        for f in &self.flags {
            t += &format!("  Check: {f}\n");
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{mp4, srt_flight};

    #[test]
    fn reads_mp4_boxes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("DJI_20260428182706_0001_D.MP4");
        fs::write(&p, mp4(42.5, 3840, 2160, 30)).unwrap();
        let i = probe(&p);
        assert_eq!((i.width, i.height), (Some(3840), Some(2160)));
        assert!((i.secs.unwrap() - 42.5).abs() < 0.01, "{i:?}");
        assert!((i.fps.unwrap() - 30.0).abs() < 0.1, "{i:?}");
        // Junk is not an error.
        fs::write(&p, b"not an mp4 at all").unwrap();
        assert_eq!(probe(&p), Mp4Info::default());
    }

    #[test]
    fn thins_srt_to_one_sample_per_second() {
        let mut text = String::new();
        for k in 0..90u32 {
            // 30 frames per second of 3 seconds
            let (a, b) = (k * 33, k * 33 + 33);
            text += &format!(
                "{}\n00:00:{:02},{:03} --> 00:00:{:02},{:03}\n[latitude: 31.91] [longitude: -110.01] [gb_yaw: 90.0]\n\n",
                k + 1,
                a / 1000,
                a % 1000,
                b / 1000,
                b % 1000
            );
        }
        let t = parse_srt(&text);
        assert_eq!(t.fixes, 90);
        assert_eq!(t.points.len(), 3);
        assert_eq!(t.points[0].yaw, Some(90.0));
        assert!((t.end_secs.unwrap() - 2.97).abs() < 0.01);
    }

    /// Square parcel ~200 m wide centred near 31.91, -110.01 (as (lon, lat)).
    fn parcel() -> Vec<Ring> {
        vec![vec![
            (-110.011, 31.909),
            (-110.009, 31.909),
            (-110.009, 31.911),
            (-110.011, 31.911),
            (-110.011, 31.909),
        ]]
    }

    #[test]
    fn video_flight_report() {
        let d = tempfile::tempdir().unwrap();
        let n = |k: u32| d.path().join(format!("DJI_20260428182{k:03}_{k:04}_D.MP4"));
        // North, east and west of the parcel looking at it (yaw towards the centre).
        let north = [(31.9115, -110.0100)];
        let east = [(31.9100, -110.0085)];
        let west = [(31.9100, -110.0115)];
        let spec = [(north, 180.0), (east, 270.0), (west, 90.0)];
        let mut vids = Vec::new();
        for (k, (pt, yaw)) in spec.iter().enumerate() {
            let p = n(k as u32 + 1);
            fs::write(&p, mp4(60.0, 3840, 2160, 30)).unwrap();
            fs::write(
                p.with_extension("SRT"),
                srt_flight(&[pt[0]; 10], Some(*yaw)),
            )
            .unwrap();
            vids.push(p);
        }
        // Too short, no GPS, no SRT.
        let short = n(4);
        fs::write(&short, mp4(2.0, 1920, 1080, 60)).unwrap();
        fs::write(
            short.with_extension("SRT"),
            srt_flight(&[(31.9100, -110.0100); 2], None),
        )
        .unwrap();
        let nogps = n(5);
        fs::write(&nogps, mp4(30.0, 3840, 2160, 30)).unwrap();
        fs::write(
            nogps.with_extension("SRT"),
            "1\n00:00:00,000 --> 00:00:01,000\n[latitude: 0.0] [longitude: 0.0]\n",
        )
        .unwrap();
        let nosrt = n(6);
        fs::write(&nosrt, mp4(30.0, 3840, 2160, 30)).unwrap();
        vids.extend([short, nogps, nosrt]);

        let r = analyze(&vids, Some(&parcel()), None);
        assert_eq!(r.clips.len(), 6);
        assert!((r.total_secs - 242.0).abs() < 0.1, "{}", r.total_secs);
        assert_eq!(r.formats[0], ("3840x2160 30 fps".to_string(), 5));
        assert_eq!(
            r.flags,
            vec!["0004 is under 3 s", "0005 has no GPS", "0006 has no .SRT"]
        );
        let c = r.coverage.as_ref().unwrap();
        assert!(c.with_heading);
        assert_eq!(c.side_letters(), "N/E/W", "{c:?}");
        assert_eq!(r.headline(), "6 clips, 4 min, filmed N/E/W sides");
        assert!(r.needs_attention());
        assert!(
            r.text().contains("Not filmed from the south side"),
            "{}",
            r.text()
        );
    }

    #[test]
    fn position_only_and_far_away() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("DJI_20260428182706_0001_D.MP4");
        fs::write(&p, mp4(30.0, 3840, 2160, 30)).unwrap();
        let mut track = vec![(31.9100, -110.0100); 4]; // over the parcel
        track.extend([(31.9115, -110.0100); 4]); // north of it
        fs::write(p.with_extension("SRT"), srt_flight(&track, None)).unwrap();
        let r = analyze(std::slice::from_ref(&p), Some(&parcel()), None);
        let c = r.coverage.as_ref().unwrap();
        assert!(!c.with_heading);
        assert_eq!(c.describe(), "flew over the parcel and around its N side");
        assert!(!r.needs_attention());

        // Footage 1.5 km from the parcel.
        fs::write(
            p.with_extension("SRT"),
            srt_flight(&[(31.9235, -110.0100); 5], None),
        )
        .unwrap();
        let r = analyze(std::slice::from_ref(&p), Some(&parcel()), None);
        assert_eq!(
            r.headline(),
            "1 clip, 30 s, no footage within 1 km of the parcel"
        );
        assert!(r.needs_attention());
    }
    #[test]
    fn heading_comes_from_the_flight_log_when_the_srt_has_none() {
        use crate::pointing::{LogLookup, LogTrack};
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("DJI_20261128154132_0001_D.MP4");
        fs::write(&p, mp4(30.0, 3840, 2160, 30)).unwrap();
        // 10 s north of the parcel, one block a second, local clock 15:41:30 + k (UTC-7).
        let mut srt = String::new();
        for k in 0..10u32 {
            srt += &format!(
                "{}\n00:00:{:02},000 --> 00:00:{:02},000\n2026-11-28 15:41:{:02}.000\n[latitude: 31.9115] [longitude: -110.0100] [rel_alt: 40.0 abs_alt: 1440.0]\n\n",
                k + 1,
                k,
                k + 1,
                30 + k
            );
        }
        fs::write(p.with_extension("SRT"), srt).unwrap();
        let utc0 =
            chrono::NaiveDateTime::parse_from_str("2026-11-28 22:41:29", "%Y-%m-%d %H:%M:%S")
                .unwrap()
                .and_utc()
                .timestamp();
        let mut csv = String::from(
            "t_s,lat,lon,height_m,h_speed_ms,battery_pct,photo,video,warning,rth,utc,gimbal_pitch,gimbal_yaw,heading\n",
        );
        for i in 0..150 {
            // camera looks south (180), at the parcel
            csv += &format!(
                "{:.1},31.9115,-110.01,40,0,90,0,1,0,0,{:.2},-20.0,180.0,180.0\n",
                i as f64 / 10.0,
                utc0 as f64 + i as f64 / 10.0
            );
        }
        let logs = LogLookup::from_tracks(vec![LogTrack::from_csv(&csv).unwrap()], -420);

        let without = analyze(std::slice::from_ref(&p), Some(&parcel()), None);
        assert!(!without.coverage.as_ref().unwrap().with_heading);
        assert_eq!(without.from_log_samples, 0);

        let r = analyze(std::slice::from_ref(&p), Some(&parcel()), Some(&logs));
        assert_eq!(r.from_log_samples, 10);
        let c = r.coverage.as_ref().unwrap();
        assert!(c.with_heading);
        assert_eq!(c.side_letters(), "N");
        assert!(
            r.text()
                .contains("camera heading from the controller flight log"),
            "{}",
            r.text()
        );
    }
}
