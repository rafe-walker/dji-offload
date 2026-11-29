//! Property tests for everything that parses outside input or does numeric
//! work that must never panic or leak NaN: SRT sidecars, MP4 headers,
//! parcel geometry, decoded flight-log CSVs, the config, circle fits and
//! flight grouping. Each property runs the proptest default (256 cases) or
//! fewer and finishes in well under two seconds. A failing case is shrunk and
//! saved under `proptest-regressions/` next to the source file.

use chrono::{Duration, NaiveDate, NaiveDateTime};
use proptest::prelude::*;

use crate::coverage::Shot;
use crate::flights::{self, Flight, Item};
use crate::geo::{self, Ring};
use crate::logs::decode::Sample as LogSampleRow;
use crate::pointing::LogTrack;
use crate::shots::series;
use crate::shots::{fit_circle, segment};
use crate::video::{self, SrtFrame};

// ---------- generators ----------

/// Any f64, with the awkward ones (NaN, infinities, huge, tiny, zero) weighted in.
fn any_f64() -> impl Strategy<Value = f64> {
    prop_oneof![
        6 => -1.0e6..1.0e6f64,
        1 => Just(f64::NAN),
        1 => Just(f64::INFINITY),
        1 => Just(f64::NEG_INFINITY),
        1 => Just(0.0),
        1 => Just(-0.0),
        1 => Just(f64::MAX),
        1 => Just(f64::MIN_POSITIVE),
        1 => any::<f64>(),
    ]
}

fn opt_f64() -> impl Strategy<Value = Option<f64>> {
    prop_oneof![1 => Just(None), 3 => any_f64().prop_map(Some)]
}

/// A valid fictional fix near 31.91, -110.01.
fn near_fix() -> impl Strategy<Value = (f64, f64)> {
    (31.90..31.92f64, -110.02..-110.00f64)
}

fn srt_stamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn srt_block(n: usize, start_ms: u64, lat: f64, lon: f64, alt: f64) -> String {
    format!(
        "{n}\n{} --> {}\n<font size=\"28\">FrameCnt: {n}, DiffTime: 33ms\n2026-11-28 15:41:{:02}.{:03}\n[iso: 160] [shutter: 1/1250.0] [fnum: 280] [ev: 0] [color_md: default] [focal_len: 70.00] [latitude: {lat:.6}] [longitude: {lon:.6}] [rel_alt: {alt:.3} abs_alt: 1559.013] </font>\n",
        srt_stamp(start_ms),
        srt_stamp(start_ms + 33),
        start_ms / 1000 % 60,
        start_ms % 1000
    )
}

/// Text that looks like SRT/CSV/JSON fragments, to reach deeper than random bytes.
fn srtish() -> impl Strategy<Value = String> {
    let atoms = prop::sample::select(vec![
        "-->",
        "\n",
        "\n\n",
        ",",
        ":",
        "[",
        "]",
        "latitude",
        "longitude",
        "rel_alt",
        "gb_yaw",
        "gb_pitch",
        "shutter",
        "fnum",
        "1/1250.0",
        "00:00:01,000",
        "99:59:59,999",
        "18446744073709551615:00:00",
        "-",
        "+",
        ".",
        "e",
        "NaN",
        "inf",
        "0",
        "31.91",
        "-110.01",
        "é",
        "\u{0}",
        "\r\n",
        "FrameCnt: 1",
        "2026-11-28 15:41:32.743",
        "color_md: dlog_m",
        "<font>",
        "</font>",
    ]);
    prop::collection::vec(prop_oneof![atoms.prop_map(String::from), ".{0,12}"], 0..60)
        .prop_map(|v| v.concat())
}

fn naive(secs: i64) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 11, 28)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        + Duration::seconds(secs)
}

// ---------- SRT ----------

proptest! {
    #[test]
    fn srt_parsers_never_panic_on_garbage(text in prop_oneof![any::<String>(), srtish()]) {
        let frames = video::parse_srt_frames(&text);
        let track = video::parse_srt(&text);
        prop_assert!(track.points.len() as u64 <= track.fixes as u64);
        for f in &frames {
            for v in [f.lat, f.lon, f.rel_alt_m, f.abs_alt_m, f.iso, f.shutter_s, f.fnum, f.focal_len, f.gimbal_pitch, f.gimbal_yaw].into_iter().flatten() {
                prop_assert!(v.is_finite(), "non-finite field in {f:?}");
            }
            if let (Some(la), Some(lo)) = (f.lat, f.lon) {
                prop_assert!(la.abs() <= 90.0 && lo.abs() <= 180.0);
            }
            if let Some(s) = f.shutter_s {
                prop_assert!(s > 0.0);
            }
        }
        for p in &track.points {
            prop_assert!(p.lat.is_finite() && p.lon.is_finite() && p.lat.abs() <= 90.0 && p.lon.abs() <= 180.0);
        }
        if let Some(e) = track.end_secs {
            prop_assert!(e.is_finite() && e >= 0.0);
        }
    }

    #[test]
    fn srt_round_trips_generated_blocks(fixes in prop::collection::vec((near_fix(), 0.0..500.0f64), 1..40)) {
        let mut text = String::new();
        for (i, ((lat, lon), alt)) in fixes.iter().enumerate() {
            text.push_str(&srt_block(i + 1, i as u64 * 33, *lat, *lon, *alt));
            text.push('\n');
        }
        let frames = video::parse_srt_frames(&text);
        prop_assert_eq!(frames.len(), fixes.len());
        for (f, ((lat, lon), alt)) in frames.iter().zip(&fixes) {
            prop_assert!((f.lat.unwrap() - lat).abs() < 1e-6 && (f.lon.unwrap() - lon).abs() < 1e-6);
            prop_assert!((f.rel_alt_m.unwrap() - alt).abs() < 1e-3);
            prop_assert_eq!(f.iso, Some(160.0));
            prop_assert_eq!(f.fnum, Some(2.8)); // old firmware wrote f-number x 100
            prop_assert!(f.time.is_some());
            prop_assert!(f.start_ms < f.end_ms);
        }
        let track = video::parse_srt(&text);
        prop_assert_eq!(track.fixes, fixes.len());
        prop_assert!(!track.points.is_empty() && track.points.len() <= fixes.len());
    }

    #[test]
    fn srt_text_and_numbers_never_panic(block in prop_oneof![any::<String>(), srtish()], key in "[a-z_]{1,8}") {
        let _ = video::srt_text(&block, &key);
        if let Some(v) = crate::coverage::srt_field(&block, &key) {
            prop_assert!(v.is_finite());
        }
    }
}

// ---------- MP4 header ----------

fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend(kind);
    b.extend(body);
    b
}

proptest! {
    #[test]
    fn moov_parser_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..400)) {
        let info = video::parse_moov(&bytes);
        for v in [info.secs, info.fps].into_iter().flatten() {
            prop_assert!(v.is_finite() && v >= 0.0);
        }
    }

    /// Boxes with random (often lying) sizes in front of plausible content.
    #[test]
    fn moov_parser_survives_lying_box_sizes(sizes in prop::collection::vec(any::<u32>(), 1..6), tail in prop::collection::vec(any::<u8>(), 0..64)) {
        let mut b = Vec::new();
        for (i, s) in sizes.iter().enumerate() {
            b.extend(s.to_be_bytes());
            b.extend(if i % 2 == 0 { *b"trak" } else { *b"mdia" });
        }
        b.extend(tail);
        let _ = video::parse_moov(&b);
    }

    #[test]
    fn moov_duration_is_duration_over_timescale(ts in 1u32..1_000_000, d in 0u32..4_000_000_000) {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&ts.to_be_bytes());
        mvhd[16..20].copy_from_slice(&d.to_be_bytes());
        let info = video::parse_moov(&mp4_box(b"mvhd", &mvhd));
        let want = d as f64 / ts as f64;
        prop_assert!((info.secs.unwrap() - want).abs() <= want * 1e-12 + 1e-12);
    }
}

// ---------- parcel geometry (GeoJSON in, rings out) ----------

fn json_value() -> impl Strategy<Value = serde_json::Value> {
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::from),
        any::<i64>().prop_map(serde_json::Value::from),
        (-1.0e3..1.0e3f64).prop_map(serde_json::Value::from),
        prop::sample::select(vec![
            "Polygon",
            "MultiPolygon",
            "Point",
            "coordinates",
            "type"
        ])
        .prop_map(serde_json::Value::from),
    ];
    leaf.prop_recursive(5, 64, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(serde_json::Value::Array),
            prop::collection::vec(
                (
                    prop::sample::select(vec!["type", "coordinates", "x"]),
                    inner
                ),
                0..4
            )
            .prop_map(|kv| serde_json::Value::Object(
                kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
            )),
        ]
    })
}

fn ring() -> impl Strategy<Value = Ring> {
    prop::collection::vec((-180.0..180.0f64, -90.0..90.0f64), 0..12)
}

fn square(cx: f64, cy: f64, h: f64) -> Ring {
    vec![
        (cx - h, cy - h),
        (cx + h, cy - h),
        (cx + h, cy + h),
        (cx - h, cy + h),
        (cx - h, cy - h),
    ]
}

proptest! {
    #[test]
    fn geojson_rings_never_panic(v in json_value()) {
        let _ = geo::rings_of(&v);
    }

    #[test]
    fn well_formed_polygons_parse_to_their_rings(rings in prop::collection::vec(ring(), 1..4), multi in any::<bool>()) {
        let coords = |r: &Ring| serde_json::Value::from(r.iter().map(|(x, y)| serde_json::json!([x, y])).collect::<Vec<_>>());
        let poly = serde_json::Value::from(rings.iter().map(coords).collect::<Vec<_>>());
        let geom = if multi {
            serde_json::json!({"type": "MultiPolygon", "coordinates": [poly]})
        } else {
            serde_json::json!({"type": "Polygon", "coordinates": poly})
        };
        prop_assert_eq!(geo::rings_of(&geom), rings);
    }

    #[test]
    fn ring_encoding_round_trips(rings in prop::collection::vec(ring(), 0..5)) {
        prop_assert_eq!(geo::decode(&geo::encode(&rings)), rings);
    }

    #[test]
    fn ring_decoding_never_panics_on_garbage(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
        let _ = geo::decode(&bytes);
    }

    #[test]
    fn inside_a_parcel_means_inside_its_bounding_box(rings in prop::collection::vec(ring(), 0..4), lon in -180.0..180.0f64, lat in -90.0..90.0f64) {
        if geo::contains(&rings, lon, lat) {
            let (x0, x1, y0, y1) = geo::bbox(&rings).unwrap();
            prop_assert!(lon >= x0 && lon <= x1 && lat >= y0 && lat <= y1);
        }
    }

    #[test]
    fn square_parcel_contains_its_centre_not_far_points(cx in -170.0..170.0f64, cy in -80.0..80.0f64, h in 0.0001..5.0f64) {
        let r = vec![square(cx, cy, h)];
        prop_assert!(geo::contains(&r, cx, cy));
        prop_assert!(!geo::contains(&r, cx + 3.0 * h, cy));
        prop_assert!(!geo::contains(&r, cx, cy - 3.0 * h));
        // A hole (second ring) takes the middle out.
        let holed = vec![square(cx, cy, h), square(cx, cy, h / 2.0)];
        prop_assert!(!geo::contains(&holed, cx, cy));
        prop_assert!(geo::contains(&holed, cx + 0.75 * h, cy));
    }

    #[test]
    fn contains_never_panics_on_odd_numbers(rings in prop::collection::vec(prop::collection::vec((any_f64(), any_f64()), 0..8), 0..3), lon in any_f64(), lat in any_f64()) {
        let _ = geo::contains(&rings, lon, lat);
        let _ = geo::bbox(&rings);
    }

    #[test]
    fn apn_and_address_text_never_panic(s in any::<String>()) {
        let _ = geo::format_apn(&s);
        let t = geo::title_case(&s);
        prop_assert!(!t.starts_with(char::is_whitespace));
        let slug = crate::naming::slug(Some(&s), Some(&s));
        prop_assert!(slug.chars().count() <= 48);
        prop_assert!(slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn cochise_apn_gets_dashes(a in "[0-9]{3}", b in "[0-9]{2}", c in "[0-9]{3}[A-Z]?") {
        prop_assert_eq!(geo::format_apn(&format!("{a}{b}{c}")), format!("{a}-{b}-{c}"));
    }
}

// ---------- KML ----------

fn shot() -> impl Strategy<Value = Shot> {
    (
        ".{0,20}",
        any_f64(),
        any_f64(),
        opt_f64(),
        opt_f64(),
        opt_f64(),
        opt_f64(),
    )
        .prop_map(|(name, lat, lon, rel, abs, pitch, yaw)| Shot {
            name,
            lat,
            lon,
            rel_alt_m: rel,
            abs_alt_m: abs,
            gimbal_pitch: pitch,
            gimbal_yaw: yaw,
            focal_35mm: None,
            width: None,
            height: None,
        })
}

proptest! {
    #[test]
    fn kml_escape_leaves_no_markup_or_control_characters(s in any::<String>()) {
        let e = crate::kml::escape(&s);
        prop_assert!(!e.contains(['<', '>', '"', '\'']));
        // Every '&' starts one of our five entities.
        for (i, _) in e.match_indices('&') {
            let rest = &e[i..];
            prop_assert!(["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"].iter().any(|x| rest.starts_with(x)), "{e}");
        }
        prop_assert!(e.chars().all(|c| (c as u32) >= 0x20 || matches!(c, '\t' | '\n' | '\r')));
    }

    #[test]
    fn kml_never_writes_nan_or_inf(shots in prop::collection::vec(shot(), 0..8), title in any::<String>(), parcel in prop::collection::vec(prop::collection::vec((any_f64(), any_f64()), 0..6), 0..2)) {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("flight.kml");
        let parcels = vec![("999-12-345A".to_string(), "100 Example Rd".to_string(), parcel)];
        if crate::kml::write_kml(&out, &title, &shots, &parcels, None).is_ok() {
            let text = std::fs::read_to_string(&out).unwrap();
            prop_assert!(text.starts_with("<?xml"));
            prop_assert!(text.trim_end().ends_with("</kml>"));
            for c in text.split("<coordinates>").skip(1) {
                let body = c.split("</coordinates>").next().unwrap();
                prop_assert!(!body.contains("NaN") && !body.contains("inf"), "{body}");
            }
            prop_assert!(!text.contains('\0'));
        }
    }
}

// ---------- decoded flight-log CSV ----------

fn log_row() -> impl Strategy<Value = LogSampleRow> {
    (
        0.0..3000.0f32,
        near_fix(),
        -10.0..500.0f32,
        0.0..30.0f32,
        prop::option::of(0u8..=100),
        any::<(bool, bool, bool, bool)>(),
        -90.0..30.0f32,
        -180.0..180.0f32,
        0.0..360.0f32,
    )
        .prop_map(
            |(
                t,
                (lat, lon),
                height_m,
                h_speed_ms,
                battery_pct,
                (is_photo, is_video, warn, rth),
                gimbal_pitch,
                gimbal_yaw,
                heading,
            )| LogSampleRow {
                t,
                lat,
                lon,
                height_m,
                h_speed_ms,
                battery_pct,
                is_photo,
                is_video,
                warn,
                rth,
                home: None,
                gimbal_pitch,
                gimbal_yaw,
                heading,
            },
        )
}

proptest! {
    #[test]
    fn log_csv_parser_never_panics_on_garbage(text in prop_oneof![any::<String>(), "t_s,lat,lon,utc,gimbal_pitch,gimbal_yaw,heading\n[-0-9.,eNaInf\n]{0,200}"]) {
        if let Some(t) = LogTrack::from_csv(&text) {
            for k in [0.0, 1.0, 1.7e9, f64::NAN, f64::INFINITY, -1.0] {
                if let Some(r) = t.row_at(k) {
                    prop_assert!(r.utc.is_finite() || !k.is_finite());
                    prop_assert!(r.pointing.gimbal_pitch.is_finite() && r.pointing.gimbal_yaw.is_finite() && r.pointing.heading.is_finite());
                    prop_assert!((0.0..360.0).contains(&r.pointing.gimbal_yaw) && (0.0..360.0).contains(&r.pointing.heading));
                    for v in [r.lat, r.lon, r.height_m, r.speed_ms].into_iter().flatten() {
                        prop_assert!(v.is_finite());
                    }
                }
            }
        }
    }

    #[test]
    fn log_csv_written_by_us_is_read_back(mut rows in prop::collection::vec(log_row(), 2..60), start in 1_700_000_000i64..1_800_000_000) {
        // Samples come at distinct, increasing times.
        for (i, r) in rows.iter_mut().enumerate() {
            r.t = i as f32 * 0.1;
        }
        let csv = crate::logs::decode::frames_csv(Some(start), &rows);
        let track = LogTrack::from_csv(&csv).expect("our own CSV parses");
        for r in &rows {
            let got = track.row_at(start as f64 + r.t as f64).expect("a sample exists at its own time");
            prop_assert!((got.lat.unwrap() - r.lat).abs() < 1e-5 && (got.lon.unwrap() - r.lon).abs() < 1e-5);
            let dy = (got.pointing.gimbal_pitch - r.gimbal_pitch as f64).abs();
            prop_assert!(dy < 0.06, "pitch {} vs {}", got.pointing.gimbal_pitch, r.gimbal_pitch);
        }
        // No start time: the utc column is empty and the CSV is unusable, not a panic.
        prop_assert!(LogTrack::from_csv(&crate::logs::decode::frames_csv(None, &rows)).is_none());
    }
}

// ---------- config ----------

const KEYS: &[&str] = &[
    "wipe",
    "ask-job",
    "watermark",
    "checks",
    "rename",
    "overlay",
    "report-photos",
    "brand-name",
    "brand-color",
    "gap",
    "split-distance",
    "low-space",
    "eject",
    "parcels",
    "log-utc-offset",
    "rc-cache-warn",
    "dlogm-lut",
    "edit-copies",
    "destination",
];

fn setting() -> impl Strategy<Value = (String, String)> {
    let key = prop_oneof![
        prop::sample::select(KEYS.to_vec()).prop_map(String::from),
        "[a-z-]{0,12}"
    ];
    let value = prop_oneof![
        prop::sample::select(vec![
            "on", "off", "yes", "no", "true", "false", "ask", "never", "always", "0", "1", "-1",
            "12", "1.5", "NaN", "inf", "-0", "1e999", "", "#C9A227", "#zzzzzz"
        ])
        .prop_map(String::from),
        any::<String>(),
        any::<i64>().prop_map(|n| n.to_string()),
    ];
    (key, value)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Any sequence of `config set` calls either errors (changing nothing the
    /// file can't reload) or saves a file that loads back to the same config.
    #[test]
    fn config_set_then_load_round_trips(ops in prop::collection::vec(setting(), 1..12)) {
        let _guard = crate::testutil::HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("DJI_OFFLOAD_HOME", dir.path()) };
        let mut cfg = crate::config::Config::load().unwrap();
        for (k, v) in &ops {
            let before = toml::to_string_pretty(&cfg).unwrap();
            match cfg.set(k, v) {
                Ok(msg) => {
                    prop_assert!(!msg.is_empty());
                    let loaded = crate::config::Config::load().unwrap();
                    prop_assert_eq!(toml::to_string_pretty(&loaded).unwrap(), toml::to_string_pretty(&cfg).unwrap(), "after set {} {}", k, v);
                }
                Err(e) => {
                    prop_assert!(!e.to_string().is_empty());
                    let _ = before;
                }
            }
        }
        // Floats set by the user never become NaN/inf in the file.
        let text = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        prop_assert!(toml::from_str::<toml::Table>(&text).is_ok());
        prop_assert!(cfg.low_space_warn_gb.is_finite() && cfg.rc_cache_warn_gb.is_finite());
    }
}

// ---------- shots: series and circle fit ----------

fn srt_frame_series() -> impl Strategy<Value = (Vec<SrtFrame>, Option<f64>)> {
    // The SRT parser only hands over finite values and valid fixes, so the
    // frames here do too (but over a wide range, with gaps).
    let fix = prop::option::of(near_fix());
    let num = || prop::option::of(prop_oneof![-1.0e6..1.0e6f64, -400.0..400.0f64]);
    let frame =
        (fix, num(), num(), num(), 0u64..200_000).prop_map(|(fix, alt, pitch, yaw, start)| {
            SrtFrame {
                start_ms: start,
                end_ms: start + 33,
                time: Some(naive(start as i64 / 1000)),
                lat: fix.map(|p| p.0),
                lon: fix.map(|p| p.1),
                rel_alt_m: alt,
                gimbal_pitch: pitch,
                gimbal_yaw: yaw,
                ..Default::default()
            }
        });
    (
        prop::collection::vec(frame, 0..120).prop_map(|mut v| {
            v.sort_by_key(|f| f.start_ms);
            v
        }),
        prop::option::of(prop_oneof![
            Just(f64::NAN),
            Just(f64::INFINITY),
            Just(-1.0),
            0.0..120.0f64
        ]),
    )
}

fn assert_series_finite(s: &Series) -> Result<(), TestCaseError> {
    prop_assert!(s.secs.is_finite() && s.secs >= 0.0);
    for p in &s.samples {
        prop_assert!(p.t.is_finite());
        for v in [p.ve, p.vn, p.speed, p.vspeed] {
            prop_assert!(v.is_finite(), "non-finite velocity in {p:?}");
        }
        for v in [
            p.lat,
            p.lon,
            p.alt,
            p.pitch,
            p.cam_yaw,
            p.heading,
            p.x,
            p.y,
            p.yaw_rate,
            p.pitch_rate,
            p.course_rate,
            p.jitter,
        ]
        .into_iter()
        .flatten()
        {
            prop_assert!(v.is_finite(), "non-finite field in {p:?}");
        }
    }
    Ok(())
}
type Series = series::Series;

proptest! {
    #[test]
    fn series_and_segmentation_never_panic_or_leak_nan((frames, secs) in srt_frame_series()) {
        let s = series::build(&frames, secs, None);
        assert_series_finite(&s)?;
        if let Some(sm) = s.samples.get(s.samples.len() / 2) {
            let _ = s.at(sm.t);
        }
        let _ = s.at(f64::NAN);
        for seg in segment(&s) {
            prop_assert!(seg.start <= seg.end && seg.end <= s.samples.len());
            prop_assert!(seg.confidence.is_finite());
            if let Some(c) = seg.orbit {
                for v in [c.cx, c.cy, c.r, c.rms, c.arc_deg] {
                    prop_assert!(v.is_finite());
                }
            }
        }
    }

    #[test]
    fn circle_fit_never_panics_or_returns_nan(pts in prop::collection::vec((any_f64(), any_f64()), 0..40)) {
        if let Some((cx, cy, r, rms)) = fit_circle(&pts) {
            let _ = (cx, cy);
            prop_assert!(r.is_finite() && r >= 0.0);
            prop_assert!(!rms.is_nan() || pts.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()));
        }
    }

    #[test]
    fn circle_fit_recovers_a_noise_free_circle(cx in -1000.0..1000.0f64, cy in -1000.0..1000.0f64, r in 5.0..500.0f64, start in 0.0..360.0f64, arc in 90.0..360.0f64, n in 8usize..60) {
        let pts: Vec<(f64, f64)> = (0..n).map(|i| {
            let a = (start + arc * i as f64 / n as f64).to_radians();
            (cx + r * a.sin(), cy + r * a.cos())
        }).collect();
        let (fx, fy, fr, rms) = fit_circle(&pts).expect("a circle fits");
        let tol = 1e-5 * (r + cx.abs() + cy.abs());
        prop_assert!((fx - cx).abs() < tol && (fy - cy).abs() < tol && (fr - r).abs() < tol, "({fx},{fy},{fr}) vs ({cx},{cy},{r})");
        prop_assert!(rms < tol);
    }

    #[test]
    fn collinear_points_give_no_circle(x0 in -100.0..100.0f64, y0 in -100.0..100.0f64, dx in -5.0..5.0f64, dy in -5.0..5.0f64, n in 3usize..30) {
        let pts: Vec<(f64, f64)> = (0..n).map(|i| (x0 + dx * i as f64, y0 + dy * i as f64)).collect();
        // Either rejected, or so large it is no real circle; never NaN.
        if let Some((_, _, r, rms)) = fit_circle(&pts) {
            prop_assert!(r.is_finite() && rms.is_finite());
        }
    }
}

// ---------- file names and flight grouping ----------

proptest! {
    #[test]
    fn dji_name_times_never_panic(name in prop_oneof![any::<String>(), "DJI_[0-9]{10,16}_[0-9]{4}_D\\.(JPG|MP4)", "DJI_20[0-9]{2}[0-9]{10}[^a-z]{0,6}"]) {
        let _ = crate::media::time_from_name(&name);
    }

    #[test]
    fn dji_name_time_round_trips(y in 2016i32..2036, mo in 1u32..=12, d in 1u32..=28, h in 0u32..24, mi in 0u32..60, s in 0u32..60, n in 1u32..9999) {
        let name = format!("DJI_{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}_{n:04}_D.JPG");
        let t = crate::media::time_from_name(&name).unwrap();
        prop_assert_eq!(t, NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_hms_opt(h, mi, s).unwrap());
    }

    #[test]
    fn flight_grouping_covers_every_file_and_keeps_spans_true(
        times in prop::collection::btree_set(0i64..3 * 86_400, 0..60),
        gap_min in 1i64..60,
        split in prop_oneof![Just(0.0), 50.0..2000.0f64],
        geo_bits in prop::collection::vec(prop::option::of((0.0..0.05f64, 0.0..0.05f64)), 60),
    ) {
        let items: Vec<Item> = times.iter().zip(geo_bits.iter().cycle()).map(|(&t, g)| Item { time: naive(t), pos: g.map(|(a, b)| (31.9 + a, -110.0 + b)) }).collect();
        let gap = Duration::minutes(gap_min);
        let mut known: Vec<Flight> = Vec::new();
        let mut anchors = Vec::new();
        let out = flights::assign_geo(&mut known, &mut anchors, &items, gap, split);
        prop_assert_eq!(out.len(), items.len());
        prop_assert!(items.is_empty() || !known.is_empty());
        for (it, &i) in items.iter().zip(&out) {
            prop_assert!(i < known.len(), "unassigned item");
            let f = &known[i];
            prop_assert!(f.start <= it.time && it.time <= f.end);
            prop_assert_eq!(f.date, it.time.date());
        }
        // Flight numbers are unique per day, and every flight has a file.
        for (a, fa) in known.iter().enumerate() {
            prop_assert!(fa.start <= fa.end);
            prop_assert!(out.contains(&a));
            for fb in &known[a + 1..] {
                prop_assert!(!(fa.date == fb.date && fa.num == fb.num), "duplicate flight number");
            }
        }
        // Without positions, flights on a day never come closer than the gap.
        if split == 0.0 || items.iter().all(|x| x.pos.is_none()) {
            for (a, fa) in known.iter().enumerate() {
                for fb in &known[a + 1..] {
                    if fa.date == fb.date {
                        let apart = if fa.end < fb.start { fb.start - fa.end } else if fb.end < fa.start { fa.start - fb.end } else { Duration::zero() };
                        prop_assert!(apart > gap, "flights {} and {} are only {apart} apart (gap {gap})", fa.num, fb.num);
                    }
                }
            }
        }
        // Time-only: running the same files again joins the flights that exist.
        // (With positions an anchor follows a flight's latest file, so an
        // earlier file may legitimately start a new one; files are only
        // grouped once, as they are copied.)
        if split == 0.0 || items.iter().all(|x| x.pos.is_none()) {
            let n = known.len();
            let again = flights::assign_geo(&mut known, &mut anchors, &items, gap, split);
            prop_assert_eq!(known.len(), n);
            prop_assert_eq!(again, out);
        }
    }
}

/// A lying header or SRT cannot make a clip hours long.
#[test]
fn absurd_clip_lengths_are_capped() {
    for secs in [f64::MAX, 1.0e12, 20_000.0] {
        let s = series::build(&[], Some(secs), None);
        assert!(s.secs <= series::MAX_CLIP_SECS, "{secs} -> {}", s.secs);
    }
}

/// Found by the mp4_moov fuzz target: a 64-bit box size near u64::MAX wrapped
/// the end offset and sliced out of bounds.
#[test]
fn moov_box_with_a_huge_64_bit_size_is_ignored() {
    for size in [u64::MAX, u64::MAX - 7, 1 << 63, usize::MAX as u64 - 4] {
        let mut b = vec![0, 0, 0, 1];
        b.extend(b"trak");
        b.extend(size.to_be_bytes());
        b.extend([0u8; 16]);
        assert_eq!(video::parse_moov(&b), video::Mp4Info::default());
    }
}
