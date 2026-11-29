use super::*;
use crate::testutil;
use std::process::Command;

#[test]
fn progress_lines() {
    assert_eq!(progress_secs("out_time_us=2500000"), Some(2.5));
    assert_eq!(progress_secs("out_time_ms=1000000"), Some(1.0));
    assert_eq!(progress_secs("frame=12"), None);
}

#[test]
fn probe_json() {
    let p = parse_probe(r#"{"streams":[{"codec_type":"video","width":3840,"height":2160}],"format":{"duration":"12.500000"}}"#).unwrap();
    assert_eq!(
        (p.width, p.height, p.duration),
        (Some(3840), Some(2160), 12.5)
    );
    let a = parse_probe(r#"{"streams":[{"codec_type":"audio"}],"format":{"duration":"30.0"}}"#)
        .unwrap();
    assert_eq!(a.width, None);
    assert!(parse_probe(r#"{"streams":[],"format":{}}"#).is_err());
}

#[test]
fn rate_cap_keeps_gbp_under_75_mb() {
    let k = rate_cap_kbps(1920, 1080, 30.0, Some(75.0), true);
    // 30 s at that rate plus audio stays under 75 MB
    assert!(
        (k as f64 * 30.0 / 8000.0 + 160.0 * 30.0 / 8000.0) < 75.0,
        "{k}"
    );
    assert_eq!(rate_cap_kbps(1920, 1080, 60.0, None, false), 20_000);
    assert_eq!(rate_cap_kbps(3840, 2160, 60.0, None, false), 60_000);
}

#[test]
fn card_is_gold_on_near_black_and_fits() {
    let img = draw_card(
        "example.com/a-rather-long-address-that-has-to-shrink-to-fit-the-frame",
        640,
        360,
    );
    assert_eq!(img.get_pixel(2, 2).0, NEAR_BLACK);
    let mut gold = 0;
    let (mut min_x, mut max_x) = (u32::MAX, 0);
    for (x, _, p) in img.enumerate_pixels() {
        if p.0 != NEAR_BLACK {
            gold += 1;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
        }
    }
    assert!(gold > 200, "{gold}");
    assert!(min_x > 20 && max_x < 620, "{min_x}..{max_x}");
}

#[test]
fn ready_to_edit_copy_is_preferred_and_skips_the_lut() {
    let d = tempfile::tempdir().unwrap();
    let clip = d.path().join("DJI_20261128154130_0001_D.MP4");
    std::fs::write(&clip, b"x").unwrap();
    std::fs::write(clip.with_extension("SRT"), "1\n00:00:00,000 --> 00:00:00,033\n[color_md: dlog_m] [latitude: 31.91] [longitude: -110.01]\n").unwrap();
    let lut = d.path().join("l.cube");
    std::fs::write(&lut, b"x").unwrap();
    let mut notes = vec![];
    // D-Log M original: LUT applied
    let (src, l) = source_for(true, &clip, Some(&lut), &mut notes);
    assert_eq!(
        (src.as_path(), l.as_deref()),
        (clip.as_path(), Some(lut.as_path()))
    );
    // lut false: untouched
    assert_eq!(source_for(false, &clip, Some(&lut), &mut notes).1, None);
    // no LUT configured: a note, no filter
    assert_eq!(source_for(true, &clip, None, &mut notes).1, None);
    assert!(notes[0].contains("dlogm-lut"), "{notes:?}");
    // a Ready to edit copy wins and carries no LUT
    let ready = crate::editcopy::out_path(d.path(), &clip);
    std::fs::create_dir_all(ready.parent().unwrap()).unwrap();
    std::fs::write(&ready, b"y").unwrap();
    let (src, l) = source_for(true, &clip, Some(&lut), &mut notes);
    assert_eq!((src, l), (ready, None));
}

#[test]
fn plan_only_writes_a_plan_from_picks() {
    let d = tempfile::tempdir().unwrap();
    let flight = d.path().join("Flight-1");
    std::fs::create_dir_all(&flight).unwrap();
    std::fs::write(flight.join("DJI_0001_D.MP4"), b"x").unwrap();
    let p = picks::Picks {
        version: 1,
        flight: "Flight-1".into(),
        source: "heuristic".into(),
        picks: vec![picks::Pick {
            shot: "0001-01".into(),
            clip: "DJI_0001_D".into(),
            tin: 1.0,
            out: 4.0,
            role: "hero".into(),
            reason: String::new(),
        }],
        stills: vec![],
        captions: Default::default(),
    };
    let pf = p.save(&flight).unwrap();
    assert_eq!(flight_of_picks(&pf), flight);
    let a = Args {
        picks: Some(pf),
        preset: Some("vertical15".into()),
        plan_only: true,
        ..Default::default()
    };
    let mut cfg = Config::default();
    cfg.brand.name = "Example Aerials".into();
    run(a, &cfg).unwrap();
    let written = std::fs::read_dir(flight.join("Cuts"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    assert!(
        written
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("vertical15_")
    );
    let plan = Plan::load(&written).unwrap();
    assert_eq!((plan.width, plan.height), (1080, 1920));
    assert_eq!(plan.title.unwrap().text, "Example Aerials");
    assert!(plan.clips[0].crop.is_some());
}

#[test]
fn bad_argument_mixes_are_refused() {
    let cfg = Config::default();
    assert!(run(Args::default(), &cfg).is_err());
    assert!(
        run(
            Args {
                plan: Some("a.json".into()),
                auto: Some("/x".into()),
                ..Default::default()
            },
            &cfg
        )
        .is_err()
    );
}

fn make_clip(ff: &Path, path: &Path, secs: u32) -> bool {
    let ok = Command::new(ff)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(format!("testsrc2=size=640x360:rate=30:duration={secs}"))
        .args(["-pix_fmt", "yuv420p", "-c:v", "libx264", "-g", "15"])
        .arg(path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        let pts: Vec<(f64, f64)> = (0..secs)
            .map(|k| (31.91 + k as f64 * 1e-5, -110.01))
            .collect();
        std::fs::write(
            path.with_extension("SRT"),
            testutil::srt_flight(&pts, Some(90.0)),
        )
        .unwrap();
    }
    ok
}

fn tags_of(ffprobe: &Path, f: &Path) -> String {
    let o = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format_tags:stream_tags",
            "-of",
            "json",
        ])
        .arg(f)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).to_ascii_lowercase()
}

#[test]
fn real_ffmpeg_renders_gbp30_and_vertical15_when_available() {
    let (Some(ff), Some(fp)) = (stills::find_tool("ffmpeg"), stills::find_tool("ffprobe")) else {
        return;
    };
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("DJI_20261128154130_0001_D.MP4");
    let b = d.path().join("DJI_20261128154140_0002_D.MP4");
    if !make_clip(&ff, &a, 3) || !make_clip(&ff, &b, 3) {
        return;
    }
    let tools = Tools {
        ffmpeg: ff,
        ffprobe: fp.clone(),
    };
    let clip =
        |p: &Path, tin: f64, out: f64, speed: f64, crop: Option<plan::Crop>| plan::PlanClip {
            src: p.to_path_buf(),
            tin,
            out,
            speed,
            xfade: 0.5,
            crop,
        };
    let mut p = Plan {
        version: 1,
        preset: "gbp30".into(),
        width: 1920,
        height: 1080,
        fps: 30,
        lut: true,
        title: Some(plan::Card {
            text: "Example Aerials".into(),
            secs: 1.0,
        }),
        end_card: Some(plan::Card {
            text: "example.com".into(),
            secs: 1.0,
        }),
        clips: vec![clip(&a, 0.0, 3.0, 1.0, None), clip(&b, 0.5, 3.0, 1.0, None)],
        audio: None,
    };
    // gbp30 at 1/6 scale
    let out = d.path().join("Cuts").join("gbp.mp4");
    let r = render(p.clone(), &out, None, Some(1.0 / 6.0), true, &tools).unwrap();
    assert_eq!((r.width, r.height), (320, 180));
    let o = Command::new(&fp)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,profile,width,height,pix_fmt:format=duration",
            "-of",
            "json",
        ])
        .arg(&out)
        .output()
        .unwrap();
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let s = &j["streams"][0];
    assert_eq!(s["codec_name"], "h264");
    assert_eq!(s["profile"], "High");
    assert_eq!(s["pix_fmt"], "yuv420p");
    assert_eq!(
        (s["width"].as_u64(), s["height"].as_u64()),
        (Some(320), Some(180))
    );
    // 1 + (3-.5) + (2.5-.5) + (1-.5) = 6
    let dur: f64 = j["format"]["duration"].as_str().unwrap().parse().unwrap();
    assert!((dur - 6.0).abs() < 0.3, "{dur}");
    assert!(std::fs::metadata(&out).unwrap().len() < 75_000_000);
    let tags = tags_of(&fp, &out);
    assert!(
        !tags.contains("make") && !tags.contains("model") && !tags.contains("dji"),
        "{tags}"
    );

    // vertical15 with a pan and a 2x clip, at 1/10 scale
    p.preset = "vertical15".into();
    p.width = 1080;
    p.height = 1920;
    p.clips = vec![
        clip(
            &a,
            0.0,
            3.0,
            1.0,
            Some(plan::Crop {
                x_start: 0.3,
                x_end: 0.7,
            }),
        ),
        clip(
            &b,
            0.0,
            3.0,
            2.0,
            Some(plan::Crop {
                x_start: 0.7,
                x_end: 0.3,
            }),
        ),
    ];
    let outv = d.path().join("Cuts").join("v.mp4");
    let r = render(p, &outv, None, Some(0.1), true, &tools).unwrap();
    assert_eq!((r.width, r.height), (108, 192));
    let o = Command::new(&fp)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height:format=duration",
            "-of",
            "json",
        ])
        .arg(&outv)
        .output()
        .unwrap();
    let j: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(
        (
            j["streams"][0]["width"].as_u64(),
            j["streams"][0]["height"].as_u64()
        ),
        (Some(108), Some(192))
    );
    assert_eq!(j["streams"][0]["codec_name"], "h264");
    let dur: f64 = j["format"]["duration"].as_str().unwrap().parse().unwrap();
    // 1 + (3-.5) + (1.5-.5) + 1... = within the 15 s cap
    assert!(dur > 3.0 && dur <= 15.1, "{dur}");
    let tags = tags_of(&fp, &outv);
    assert!(!tags.contains("make") && !tags.contains("model"), "{tags}");

    // a bad plan is refused before ffmpeg runs
    let mut bad = Plan::load(&{
        let f = d.path().join("p.json");
        Plan {
            clips: vec![clip(&a, 2.0, 9.0, 1.0, None)],
            ..Plan {
                version: 1,
                preset: "custom".into(),
                width: 320,
                height: 180,
                fps: 30,
                lut: false,
                title: None,
                end_card: None,
                clips: vec![],
                audio: None,
            }
        }
        .save(&f)
        .unwrap();
        f
    })
    .unwrap();
    bad.fps = 30;
    let e = render(bad, &d.path().join("x.mp4"), None, None, true, &tools)
        .unwrap_err()
        .to_string();
    assert!(e.contains("past the end"), "{e}");
}

#[test]
fn urls_on_cards_are_bare_domains() {
    assert_eq!(
        bare_url("https://strongholdprecisionaerials.com"),
        "strongholdprecisionaerials.com"
    );
    assert_eq!(bare_url(" HTTP://Example.com/ "), "Example.com");
    assert_eq!(
        bare_url("https://example.com/free-aerials/"),
        "example.com/free-aerials"
    );
    assert_eq!(bare_url("example.com"), "example.com");
    assert_eq!(bare_url("Example Aerials"), "Example Aerials");
    // the card is drawn exactly as the bare text would be
    assert_eq!(
        draw_card("https://example.com/", 640, 360),
        draw_card("example.com", 640, 360)
    );
}
