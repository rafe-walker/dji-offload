//! The app's modules, compiled as a library for the fuzz targets (see
//! build.rs), plus thin entry points. Targets only call `api::*`; each entry
//! point asserts the invariants the app relies on, so a violation is a crash
//! the fuzzer reports.
#![allow(warnings, clippy::all)]

include!(concat!(env!("OUT_DIR"), "/app.rs"));

pub mod api {
    use chrono::{Duration, NaiveDate};

    fn finite(v: Option<f64>) -> bool {
        v.is_none_or(|v| v.is_finite())
    }

    /// An `.SRT` sidecar: parse, then build and segment the telemetry series.
    pub fn srt(data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        let frames = crate::video::parse_srt_frames(&text);
        for f in &frames {
            assert!([f.lat, f.lon, f.rel_alt_m, f.abs_alt_m, f.iso, f.shutter_s, f.fnum, f.focal_len, f.gimbal_pitch, f.gimbal_yaw].into_iter().all(finite));
            if let (Some(la), Some(lo)) = (f.lat, f.lon) {
                assert!(la.abs() <= 90.0 && lo.abs() <= 180.0);
            }
        }
        let track = crate::video::parse_srt(&text);
        assert!(track.points.len() <= track.fixes);
        // Keep the series work bounded: the app caps clips at four hours, which is
        // still slow per input, so only longer-looking inputs are skipped.
        if frames.last().is_none_or(|f| f.end_ms <= 120_000) {
            let s = crate::shots::series::build(&frames, None, None);
            for p in &s.samples {
                assert!(p.ve.is_finite() && p.vn.is_finite() && p.speed.is_finite() && p.vspeed.is_finite(), "{p:?}");
            }
            for seg in crate::shots::segment(&s) {
                assert!(seg.start <= seg.end && seg.end <= s.samples.len() && seg.confidence.is_finite());
            }
        }
    }

    /// The `moov` box of an MP4.
    pub fn moov(data: &[u8]) {
        let i = crate::video::parse_moov(data);
        assert!(finite(i.secs) && finite(i.fps));
    }

    /// Parcel outlines: GeoJSON in, rings out, the stored blob both ways.
    pub fn parcels(data: &[u8]) {
        let _ = crate::geo::decode(data);
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(data) {
            let rings = crate::geo::rings_of(&v);
            let back = crate::geo::decode(&crate::geo::encode(&rings));
            assert_eq!(back.len(), rings.len());
            let _ = crate::geo::bbox(&rings);
            let (x, y) = if data.len() >= 2 { (data[0] as f64 - 128.0, data[1] as f64 - 128.0) } else { (0.0, 0.0) };
            let _ = crate::geo::contains(&rings, x, y);
        }
    }

    /// A decoded flight-log CSV.
    pub fn log_csv(data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        if let Some(t) = crate::pointing::LogTrack::from_csv(&text) {
            for q in [0.0, 1.0e9, 1.7e9, -5.0, f64::NAN] {
                if let Some(r) = t.row_at(q) {
                    let p = r.pointing;
                    assert!(p.gimbal_pitch.is_finite() && p.gimbal_yaw.is_finite() && p.heading.is_finite());
                }
            }
        }
    }

    /// `config set <key> <value>`: one text split in two at the first newline.
    pub fn config_set(data: &[u8]) {
        use std::sync::Once;
        static HOME: Once = Once::new();
        HOME.call_once(|| {
            let dir = std::env::temp_dir().join(format!("dji-offload-fuzz-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            unsafe { std::env::set_var("DJI_OFFLOAD_HOME", &dir) };
        });
        let text = String::from_utf8_lossy(data);
        let (k, v) = text.split_once('\n').unwrap_or((&text, ""));
        let mut c = crate::config::Config::default();
        if c.set(k.trim(), v).is_ok() {
            assert!(c.low_space_warn_gb.is_finite() && c.rc_cache_warn_gb.is_finite());
            let again: crate::config::Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
            assert_eq!(toml::to_string_pretty(&again).unwrap(), toml::to_string_pretty(&c).unwrap());
        }
    }

    /// KML text escaping and a whole KML file from odd shots.
    pub fn kml(data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        let e = crate::kml::escape(&text);
        assert!(!e.contains(['<', '>', '"', '\'']));
        let f = |i: usize| data.get(i * 8..i * 8 + 8).map(|b| f64::from_le_bytes(b.try_into().unwrap())).unwrap_or(0.0);
        let shots: Vec<crate::coverage::Shot> = (0..4)
            .map(|k| crate::coverage::Shot {
                name: text.chars().take(10).collect(),
                lat: f(k * 3),
                lon: f(k * 3 + 1),
                rel_alt_m: Some(f(k * 3 + 2)),
                abs_alt_m: None,
                gimbal_pitch: Some(f(k)),
                gimbal_yaw: Some(f(k + 1)),
                focal_35mm: None,
                width: None,
                height: None,
            })
            .collect();
        let dir = std::env::temp_dir().join(format!("dji-offload-fuzz-kml-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let out = dir.join("f.kml");
        if crate::kml::write_kml(&out, &text, &shots, &[], None).is_ok() {
            let body = std::fs::read_to_string(&out).unwrap();
            assert!(!body.contains("NaN") || !body.contains("<coordinates>NaN"));
            for c in body.split("<coordinates>").skip(1) {
                let c = c.split("</coordinates>").next().unwrap_or("");
                assert!(!c.contains("NaN") && !c.contains("inf"), "{c}");
            }
        }
    }

    /// Grouping files into flights: 7 bytes per file (time, has-position, position).
    pub fn flights(data: &[u8]) {
        let base = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap().and_hms_opt(0, 0, 0).unwrap();
        let (gap_min, split) = (1 + data.first().copied().unwrap_or(10) as i64 % 60, [0.0, 100.0, 500.0, 5000.0][data.get(1).copied().unwrap_or(0) as usize % 4]);
        let items: Vec<crate::flights::Item> = data
            .get(2..)
            .unwrap_or(&[])
            .chunks_exact(7)
            .take(200)
            .map(|c| crate::flights::Item {
                time: base + Duration::seconds(u32::from_le_bytes([c[0], c[1], c[2], 0]) as i64 * 7),
                pos: (c[3] & 1 == 1).then(|| (31.9 + u16::from_le_bytes([c[4], c[5]]) as f64 / 1.0e5, -110.0 + c[6] as f64 / 1.0e3)),
            })
            .collect();
        let mut known = Vec::new();
        let mut anchors = Vec::new();
        let out = crate::flights::assign_geo(&mut known, &mut anchors, &items, Duration::minutes(gap_min), split);
        assert_eq!(out.len(), items.len());
        for (it, &i) in items.iter().zip(&out) {
            let f = &known[i];
            assert!(f.start <= it.time && it.time <= f.end);
        }
    }
}
