//! ffmpeg command line and filter graph for one render. Pure functions (no
//! process is started here), so every string can be checked against a golden value.

use super::plan::{self, Crop};
use std::path::{Path, PathBuf};

pub const CARD_FADE: f64 = 0.5;

#[derive(Debug, Clone, PartialEq)]
pub struct JobClip {
    /// File to read (a "Ready to edit" copy when there is one).
    pub src: PathBuf,
    pub tin: f64,
    pub src_secs: f64,
    pub speed: f64,
    pub xfade: f64,
    pub crop: Option<Crop>,
    /// LUT to apply (D-Log M original).
    pub lut: Option<PathBuf>,
}

impl JobClip {
    pub fn out_secs(&self) -> f64 {
        self.src_secs / self.speed
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct JobAudio {
    pub src: PathBuf,
    pub start: f64,
    pub gain_db: f64,
    pub fade_out: f64,
}

/// Everything one render needs, with cards already drawn to PNG files.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub title: Option<(PathBuf, f64)>,
    pub clips: Vec<JobClip>,
    pub end: Option<(PathBuf, f64)>,
    pub audio: Option<JobAudio>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Enc {
    /// libx264 at crf 18, with a bitrate ceiling in kbit/s.
    X264 { maxrate_kbps: u32 },
    /// Apple hardware H.264 at a target bitrate in kbit/s.
    Videotoolbox { kbps: u32 },
}

/// Trim trailing zeros: `1.5000` -> `1.5`.
pub fn num(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// D-Log M to Rec.709, same chain as the Ready to edit copies.
fn lut_filter(lut: &Path) -> String {
    format!(
        "scale=in_color_matrix=bt709,format=gbrpf32le,lut3d=file={}:interp=tetrahedral,scale=out_color_matrix=bt709:out_range=tv",
        crate::stills::filter_quote(lut)
    )
}

/// Fill the frame (scale up, centre crop).
pub fn cover(w: u32, h: u32) -> String {
    format!("scale={w}:{h}:force_original_aspect_ratio=increase:flags=lanczos,crop={w}:{h}")
}

/// A `w:h` window cut from the full-size frame whose centre slides linearly
/// from `x_start` to `x_end` over `secs`, then scaled to the output size.
pub fn pan(w: u32, h: u32, c: Crop, secs: f64) -> String {
    format!(
        "crop=w='trunc(ih*{w}/{h}/2)*2':h=ih:x='clip(iw*({a}+{b}*t/{d})-ow/2,0,iw-ow)':y=0,scale={w}:{h}:flags=lanczos",
        a = num(c.x_start),
        b = num(c.x_end - c.x_start),
        d = num(secs.max(0.1)),
    )
}

fn clip_chain(j: &Job, c: &JobClip, input: usize, label: &str) -> String {
    let mut f = vec![
        format!("setpts=(PTS-STARTPTS)/{}", num(c.speed)),
        format!("fps={}", j.fps),
    ];
    f.push(match c.crop {
        Some(k) if j.height > j.width => pan(j.width, j.height, k, c.out_secs()),
        _ => cover(j.width, j.height),
    });
    if let Some(l) = &c.lut {
        f.push(lut_filter(l));
    }
    f.push("format=yuv420p".into());
    f.push("setsar=1".into());
    format!("[{input}:v]{}[{label}]", f.join(","))
}

fn card_chain(j: &Job, input: usize, label: &str, secs: f64, fade_in: bool) -> String {
    let fade = if fade_in {
        format!("fade=t=in:st=0:d={}", num(CARD_FADE))
    } else {
        format!(
            "fade=t=out:st={}:d={}",
            num((secs - CARD_FADE).max(0.0)),
            num(CARD_FADE)
        )
    };
    format!(
        "[{input}:v]format=yuv420p,fps={},{fade},setsar=1[{label}]",
        j.fps
    )
}

/// Segment lengths and the crossfade wanted into each, in play order.
pub fn segments(j: &Job) -> Vec<(f64, f64)> {
    let mut v = Vec::new();
    if let Some((_, s)) = &j.title {
        v.push((*s, 0.0));
    }
    for (i, c) in j.clips.iter().enumerate() {
        let want = if i == 0 && j.title.is_none() {
            0.0
        } else {
            c.xfade
        };
        v.push((c.out_secs(), want));
    }
    if let Some((_, s)) = &j.end {
        v.push((*s, 0.5));
    }
    v
}

pub fn total_secs(j: &Job) -> f64 {
    let segs = segments(j);
    let mut total = 0.0;
    for (k, (len, want)) in segs.iter().enumerate() {
        total += if k == 0 {
            *len
        } else {
            len - plan::effective_xfade(*want, segs[k - 1].0, *len)
        };
    }
    total
}

/// The whole `-filter_complex` value. Output labels: `[v]`, and `[a]` when there is music.
pub fn filter_complex(j: &Job) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    let mut input = 0usize;
    if let Some((_, s)) = &j.title {
        parts.push(card_chain(j, input, "s0", *s, true));
        labels.push("s0".into());
        input += 1;
    }
    for c in &j.clips {
        let l = format!("s{}", labels.len());
        parts.push(clip_chain(j, c, input, &l));
        labels.push(l);
        input += 1;
    }
    if let Some((_, s)) = &j.end {
        let l = format!("s{}", labels.len());
        parts.push(card_chain(j, input, &l, *s, false));
        labels.push(l);
        input += 1;
    }
    let segs = segments(j);
    let mut cur = labels[0].clone();
    let mut len = segs[0].0;
    for k in 1..labels.len() {
        let out = if k + 1 == labels.len() {
            "v".to_string()
        } else {
            format!("x{k}")
        };
        let t = plan::effective_xfade(segs[k].1, segs[k - 1].0, segs[k].0);
        if t > 0.0 {
            parts.push(format!(
                "[{cur}][{}]xfade=transition=fade:duration={}:offset={}[{out}]",
                labels[k],
                num(t),
                num(len - t)
            ));
            len += segs[k].0 - t;
        } else {
            parts.push(format!("[{cur}][{}]concat=n=2:v=1:a=0[{out}]", labels[k]));
            len += segs[k].0;
        }
        cur = out;
    }
    if labels.len() == 1 {
        parts.push(format!("[{cur}]null[v]"));
    }
    if let Some(a) = &j.audio {
        let total = total_secs(j);
        let fade = a.fade_out.min(total).max(0.0);
        parts.push(format!(
            "[{input}:a]aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume={}dB,afade=t=in:st=0:d=0.5,afade=t=out:st={}:d={},atrim=duration={}[a]",
            num(a.gain_db),
            num(total - fade),
            num(fade),
            num(total),
        ));
    }
    parts.join(";")
}

fn s(v: &str) -> String {
    v.to_string()
}

/// The complete ffmpeg argument list (after the program name).
pub fn args(j: &Job, enc: Enc, out: &Path) -> Vec<String> {
    let mut a: Vec<String> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-nostats",
        "-progress",
        "pipe:1",
    ]
    .map(s)
    .to_vec();
    let fps = j.fps.to_string();
    if let Some((png, secs)) = &j.title {
        a.extend(["-loop", "1", "-framerate", &fps, "-t", &num(*secs), "-i"].map(s));
        a.push(png.to_string_lossy().into_owned());
    }
    for c in &j.clips {
        // Hardware decode of the (6K HEVC) source with the hardware encoder;
        // the x264 fallback decodes in software as before.
        if matches!(enc, Enc::Videotoolbox { .. }) {
            a.extend(["-hwaccel", "videotoolbox"].map(s));
        }
        // -ss before -i seeks fast; ffmpeg still decodes up to the exact frame.
        a.extend(["-ss", &num(c.tin), "-t", &num(c.src_secs), "-i"].map(s));
        a.push(c.src.to_string_lossy().into_owned());
    }
    if let Some((png, secs)) = &j.end {
        a.extend(["-loop", "1", "-framerate", &fps, "-t", &num(*secs), "-i"].map(s));
        a.push(png.to_string_lossy().into_owned());
    }
    if let Some(au) = &j.audio {
        a.extend(["-ss", &num(au.start), "-t", &num(total_secs(j) + 1.0), "-i"].map(s));
        a.push(au.src.to_string_lossy().into_owned());
    }
    a.extend([
        "-filter_complex".to_string(),
        filter_complex(j),
        "-map".into(),
        "[v]".into(),
    ]);
    if j.audio.is_some() {
        a.extend(["-map", "[a]", "-c:a", "aac", "-b:a", "160k"].map(s));
    } else {
        a.push("-an".into());
    }
    match enc {
        Enc::X264 { maxrate_kbps } => {
            a.extend(
                [
                    "-c:v",
                    "libx264",
                    "-preset",
                    "medium",
                    "-crf",
                    "18",
                    "-profile:v",
                    "high",
                ]
                .map(s),
            );
            a.extend([
                "-maxrate".to_string(),
                format!("{maxrate_kbps}k"),
                "-bufsize".into(),
                format!("{}k", maxrate_kbps * 2),
            ]);
        }
        Enc::Videotoolbox { kbps } => {
            a.extend(
                [
                    "-c:v",
                    "h264_videotoolbox",
                    "-profile:v",
                    "high",
                    "-allow_sw",
                    "0",
                ]
                .map(s),
            );
            a.extend([
                "-b:v".to_string(),
                format!("{kbps}k"),
                "-maxrate".into(),
                format!("{}k", kbps * 3 / 2),
            ]);
        }
    }
    a.extend(["-pix_fmt", "yuv420p", "-r", &fps].map(s));
    a.extend(
        [
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
        ]
        .map(s),
    );
    // No camera maker/model or any other source tags.
    a.extend(
        [
            "-map_metadata",
            "-1",
            "-fflags",
            "+bitexact",
            "-flags:v",
            "+bitexact",
        ]
        .map(s),
    );
    a.extend(["-movflags", "+faststart", "-f", "mp4"].map(s));
    a.push(out.to_string_lossy().into_owned());
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(src: &str, tin: f64, secs: f64) -> JobClip {
        JobClip {
            src: src.into(),
            tin,
            src_secs: secs,
            speed: 1.0,
            xfade: 0.5,
            crop: None,
            lut: None,
        }
    }

    fn job() -> Job {
        Job {
            width: 1920,
            height: 1080,
            fps: 30,
            title: Some(("/t/title.png".into(), 2.0)),
            clips: vec![
                clip("/f/a.MP4", 12.0, 6.0),
                JobClip {
                    speed: 2.0,
                    xfade: 1.0,
                    lut: Some("/my luts/D-Log M.cube".into()),
                    ..clip("/f/b.MP4", 0.0, 10.0)
                },
            ],
            end: Some(("/t/end.png".into(), 2.0)),
            audio: None,
        }
    }

    #[test]
    fn numbers_trim() {
        assert_eq!(num(1.5), "1.5");
        assert_eq!(num(2.0), "2");
        assert_eq!(num(0.3333333), "0.3333");
        assert_eq!(num(-0.00001), "0");
    }

    #[test]
    fn golden_filter_graph() {
        let want = "[0:v]format=yuv420p,fps=30,fade=t=in:st=0:d=0.5,setsar=1[s0];\
[1:v]setpts=(PTS-STARTPTS)/1,fps=30,scale=1920:1080:force_original_aspect_ratio=increase:flags=lanczos,crop=1920:1080,format=yuv420p,setsar=1[s1];\
[2:v]setpts=(PTS-STARTPTS)/2,fps=30,scale=1920:1080:force_original_aspect_ratio=increase:flags=lanczos,crop=1920:1080,\
scale=in_color_matrix=bt709,format=gbrpf32le,lut3d=file='/my luts/D-Log M.cube':interp=tetrahedral,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setsar=1[s2];\
[3:v]format=yuv420p,fps=30,fade=t=out:st=1.5:d=0.5,setsar=1[s3];\
[s0][s1]xfade=transition=fade:duration=0.5:offset=1.5[x1];\
[x1][s2]xfade=transition=fade:duration=1:offset=6.5[x2];\
[x2][s3]xfade=transition=fade:duration=0.5:offset=11[v]";
        assert_eq!(filter_complex(&job()), want);
        // 2 + 5.5 + 4 + 1.5
        assert!((total_secs(&job()) - 13.0).abs() < 1e-9);
    }

    #[test]
    fn vertical_pan_expression() {
        let c = Crop {
            x_start: 0.35,
            x_end: 0.65,
        };
        assert_eq!(
            pan(1080, 1920, c, 5.0),
            "crop=w='trunc(ih*1080/1920/2)*2':h=ih:x='clip(iw*(0.35+0.3*t/5)-ow/2,0,iw-ow)':y=0,scale=1080:1920:flags=lanczos"
        );
        let mut j = job();
        j.width = 1080;
        j.height = 1920;
        j.clips[0].crop = Some(c);
        let f = filter_complex(&j);
        assert!(
            f.contains("[1:v]setpts=(PTS-STARTPTS)/1,fps=30,crop=w='trunc(ih*1080/1920/2)*2'"),
            "{f}"
        );
        // a pan on a landscape job is ignored rather than producing a bad crop
        let mut l = job();
        l.clips[0].crop = Some(c);
        assert!(!filter_complex(&l).contains("trunc(ih"));
    }

    #[test]
    fn zero_xfade_is_a_hard_cut_and_no_cards_work() {
        let j = Job {
            width: 1280,
            height: 720,
            fps: 24,
            title: None,
            clips: vec![
                clip("/f/a.MP4", 0.0, 3.0),
                JobClip {
                    xfade: 0.0,
                    ..clip("/f/b.MP4", 1.0, 3.0)
                },
            ],
            end: None,
            audio: None,
        };
        let f = filter_complex(&j);
        assert!(f.ends_with("[s0][s1]concat=n=2:v=1:a=0[v]"), "{f}");
        assert!((total_secs(&j) - 6.0).abs() < 1e-9);
        let one = Job {
            clips: vec![clip("/f/a.MP4", 0.0, 3.0)],
            ..j
        };
        assert!(filter_complex(&one).ends_with("[s0]null[v]"));
    }

    #[test]
    fn audio_bed_filter() {
        let mut j = job();
        j.audio = Some(JobAudio {
            src: "/m/bed.m4a".into(),
            start: 4.0,
            gain_db: -6.0,
            fade_out: 1.5,
        });
        let f = filter_complex(&j);
        assert!(f.ends_with(
            ";[4:a]aformat=sample_fmts=fltp:sample_rates=48000:channel_layouts=stereo,volume=-6dB,afade=t=in:st=0:d=0.5,afade=t=out:st=11.5:d=1.5,atrim=duration=13[a]"
        ), "{f}");
    }

    #[test]
    fn golden_command_line() {
        let a = args(
            &job(),
            Enc::X264 {
                maxrate_kbps: 18000,
            },
            Path::new("/o/out.mp4"),
        );
        let line = a.join(" ");
        assert!(line.starts_with("-hide_banner -loglevel error -nostdin -y -nostats -progress pipe:1 -loop 1 -framerate 30 -t 2 -i /t/title.png -ss 12 -t 6 -i /f/a.MP4 -ss 0 -t 10 -i /f/b.MP4 -loop 1 -framerate 30 -t 2 -i /t/end.png -filter_complex "), "{line}");
        assert!(line.ends_with(
            "-map [v] -an -c:v libx264 -preset medium -crf 18 -profile:v high -maxrate 18000k -bufsize 36000k -pix_fmt yuv420p -r 30 \
-color_primaries bt709 -color_trc bt709 -colorspace bt709 -color_range tv -map_metadata -1 -fflags +bitexact -flags:v +bitexact -movflags +faststart -f mp4 /o/out.mp4"
        ), "{line}");
        // -ss always comes before the -i it applies to
        let ss = a.iter().position(|x| x == "-ss").unwrap();
        assert_eq!(a[ss + 4], "-i");
        let vt = args(
            &job(),
            Enc::Videotoolbox { kbps: 16000 },
            Path::new("o.mp4"),
        )
        .join(" ");
        assert!(vt.contains("-hwaccel videotoolbox -ss 12 -t 6 -i /f/a.MP4 -hwaccel videotoolbox -ss 0 -t 10 -i /f/b.MP4"), "{vt}");
        assert!(
            !line.contains("-hwaccel"),
            "the x264 fallback decodes in software"
        );
        assert!(
            vt.contains(
                "-c:v h264_videotoolbox -profile:v high -allow_sw 0 -b:v 16000k -maxrate 24000k"
            ),
            "{vt}"
        );
    }

    #[test]
    fn audio_is_mapped_and_encoded() {
        let mut j = job();
        j.audio = Some(JobAudio {
            src: "/m/bed.m4a".into(),
            start: 0.0,
            gain_db: 0.0,
            fade_out: 1.0,
        });
        let line = args(&j, Enc::X264 { maxrate_kbps: 1000 }, Path::new("o.mp4")).join(" ");
        assert!(
            line.contains("-ss 0 -t 14 -i /m/bed.m4a -filter_complex"),
            "{line}"
        );
        assert!(
            line.contains("-map [v] -map [a] -c:a aac -b:a 160k"),
            "{line}"
        );
        assert!(!line.contains("-an"));
    }
}
