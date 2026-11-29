//! Previews of a planned mission: GeoJSON for any map tool, and a PNG map.

use std::path::Path;

use anyhow::{Context, Result};
use image::{Rgb, RgbImage};
use serde_json::{Value, json};

use super::geom::Area;
use super::plan::{FT, Mission};
use crate::imaging::{Seg, draw_parcel_lines, draw_text, text_width};

const SIZE: u32 = 1400;
const BG: [u8; 3] = [0x0B, 0x0B, 0x0C];
const GOLD: [u8; 3] = [0xC9, 0xA2, 0x27];
const PATH: [u8; 3] = [90, 200, 240];

fn lonlat_ring(area: &Area, ring: &[(f64, f64)]) -> Vec<Value> {
    let mut v: Vec<Value> = ring
        .iter()
        .map(|&p| {
            let (lon, lat) = area.lonlat(p);
            json!([lon, lat])
        })
        .collect();
    if let Some(first) = v.first().cloned() {
        v.push(first);
    }
    v
}

/// The parcel, the route, every waypoint and the target, as one GeoJSON FeatureCollection.
pub fn geojson(m: &Mission, area: &Area, summary: &str) -> Value {
    let mut features = vec![json!({
        "type": "Feature",
        "properties": { "role": "parcel" },
        "geometry": { "type": "Polygon", "coordinates": area.rings.iter().map(|r| lonlat_ring(area, r)).collect::<Vec<_>>() }
    })];
    features.push(json!({
        "type": "Feature",
        "properties": { "role": "route", "kind": m.kind.name(), "summary": summary },
        "geometry": { "type": "LineString", "coordinates": m.wps.iter().map(|w| json!([w.lon, w.lat])).collect::<Vec<_>>() }
    }));
    for (i, w) in m.wps.iter().enumerate() {
        features.push(json!({
            "type": "Feature",
            "properties": {
                "role": "waypoint",
                "index": i,
                "alt_m": (w.alt_m * 100.0).round() / 100.0,
                "alt_ft": (w.alt_m / FT * 10.0).round() / 10.0,
                "heading_deg": (w.heading * 10.0).round() / 10.0,
                "gimbal_pitch_deg": (w.pitch * 10.0).round() / 10.0,
                "speed_ms": (w.speed * 100.0).round() / 100.0,
                "action": w.action.map(|a| a.func()),
            },
            "geometry": { "type": "Point", "coordinates": [w.lon, w.lat] }
        }));
    }
    features.push(json!({
        "type": "Feature",
        "properties": { "role": "target" },
        "geometry": { "type": "Point", "coordinates": [m.target.1, m.target.0] }
    }));
    json!({ "type": "FeatureCollection", "features": features })
}

fn dot(img: &mut RgbImage, c: (f64, f64), r: f64, color: [u8; 3]) {
    let (w, h) = img.dimensions();
    let (x0, x1) = (
        (c.0 - r - 1.0).floor().max(0.0) as u32,
        ((c.0 + r + 1.0).ceil() as u32).min(w - 1),
    );
    let (y0, y1) = (
        (c.1 - r - 1.0).floor().max(0.0) as u32,
        ((c.1 + r + 1.0).ceil() as u32).min(h - 1),
    );
    for y in y0..=y1 {
        for x in x0..=x1 {
            let d =
                ((f64::from(x) + 0.5 - c.0).powi(2) + (f64::from(y) + 0.5 - c.1).powi(2)).sqrt();
            if d <= r {
                img.put_pixel(x, y, Rgb(color));
            } else if d <= r + 1.5 {
                img.put_pixel(x, y, Rgb([10, 10, 10]));
            }
        }
    }
}

/// A north-up map: parcel outline in gold, route in blue, start green, end red, target ringed in gold.
pub fn png(m: &Mission, area: &Area, title: &str, summary: &str, out: &Path) -> Result<()> {
    let pts: Vec<(f64, f64)> = m.wps.iter().map(|w| area.xy(w.lat, w.lon)).collect();
    let target = area.xy(m.target.0, m.target.1);
    let all: Vec<(f64, f64)> = area
        .rings
        .iter()
        .flatten()
        .copied()
        .chain(pts.iter().copied())
        .chain([target])
        .collect();
    let (x0, x1, y0, y1) = all
        .iter()
        .fold((f64::MAX, f64::MIN, f64::MAX, f64::MIN), |b, &(x, y)| {
            (b.0.min(x), b.1.max(x), b.2.min(y), b.3.max(y))
        });
    let (top, bottom, side) = (120.0, 60.0, 70.0);
    let (aw, ah) = (f64::from(SIZE) - 2.0 * side, f64::from(SIZE) - top - bottom);
    let scale = (aw / (x1 - x0).max(1.0)).min(ah / (y1 - y0).max(1.0));
    let (ox, oy) = (
        side + (aw - (x1 - x0) * scale) / 2.0,
        top + (ah - (y1 - y0) * scale) / 2.0,
    );
    let px = |p: (f64, f64)| (ox + (p.0 - x0) * scale, oy + (y1 - p.1) * scale);

    let mut img = RgbImage::from_pixel(SIZE, SIZE, Rgb(BG));
    let mut parcel: Vec<Seg> = Vec::new();
    for r in &area.rings {
        for i in 0..r.len() {
            parcel.push((px(r[i]), px(r[(i + 1) % r.len()])));
        }
    }
    draw_parcel_lines(&mut img, &parcel, GOLD, None);
    let route: Vec<Seg> = pts.windows(2).map(|w| (px(w[0]), px(w[1]))).collect();
    draw_parcel_lines(&mut img, &route, PATH, None);
    // Last to first, so the start marker stays on top of the end of a closed loop.
    for (i, &p) in pts.iter().enumerate().rev() {
        let color = if i == 0 {
            [60, 220, 90]
        } else if i == pts.len() - 1 {
            [235, 70, 70]
        } else {
            [245, 245, 245]
        };
        dot(
            &mut img,
            px(p),
            if i == 0 || i == pts.len() - 1 {
                7.0
            } else {
                3.5
            },
            color,
        );
    }
    let t = px(target);
    dot(&mut img, t, 9.0, GOLD);
    dot(&mut img, t, 4.0, BG);

    draw_text(&mut img, 40, 28, title, 40.0, [235, 235, 235]);
    draw_text(&mut img, 40, 78, summary, 24.0, GOLD);
    // Scale bar (a round length near a fifth of the width) and north arrow.
    let want = (x1 - x0).max(1.0) / 5.0;
    let mag = 10f64.powf(want.log10().floor());
    let len = [1.0, 2.0, 5.0, 10.0]
        .iter()
        .map(|k| k * mag)
        .filter(|l| *l <= want * 1.2)
        .fold(mag, f64::max);
    let y = f64::from(SIZE) - 40.0;
    let seg: Vec<Seg> = vec![((40.0, y), (40.0 + len * scale, y))];
    draw_parcel_lines(&mut img, &seg, [235, 235, 235], None);
    draw_text(
        &mut img,
        40,
        SIZE as i32 - 34 - 28,
        &format!("{} m", len.round()),
        22.0,
        [235, 235, 235],
    );
    let nx = f64::from(SIZE) - 60.0;
    draw_parcel_lines(
        &mut img,
        &[((nx, 120.0), (nx, 70.0))],
        [235, 235, 235],
        None,
    );
    draw_text(
        &mut img,
        nx as i32 - (text_width("N", 26.0) / 2) as i32,
        36,
        "N",
        26.0,
        [235, 235, 235],
    );
    draw_text(
        &mut img,
        SIZE as i32 - 330,
        SIZE as i32 - 36,
        "gold: parcel  blue: route",
        20.0,
        [160, 160, 160],
    );

    img.save(out)
        .with_context(|| format!("writing {}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::super::geom::tests::rect_rings;
    use super::super::plan::{self, Kind, MPH, Params};
    use super::*;

    fn mission() -> (Area, Mission) {
        let a = Area::new(&rect_rings()).unwrap();
        let pr = Params {
            alt_m: 200.0 * FT,
            speed_ms: 8.0 * MPH,
            target: a.centroid,
            radius_m: None,
            points: 24,
            from_bearing: None,
            offset_m: -8.0,
            front_overlap: 75.0,
            side_overlap: 65.0,
            grid_angle: None,
            record: true,
        };
        let m = plan::build(Kind::Orbit, &a, &pr);
        (a, m)
    }

    #[test]
    fn geojson_has_parcel_route_waypoints_and_target() {
        let (a, m) = mission();
        let g = geojson(&m, &a, "test");
        let f = g["features"].as_array().unwrap();
        assert_eq!(f.len(), 1 + 1 + m.wps.len() + 1);
        assert_eq!(f[0]["geometry"]["type"], "Polygon");
        assert_eq!(f[1]["geometry"]["type"], "LineString");
        assert_eq!(f[2]["properties"]["action"], "startRecord");
        let lat = f[2]["geometry"]["coordinates"][1].as_f64().unwrap();
        assert!((lat - 31.91).abs() < 0.01, "fictional parcel near 31.91");
    }

    #[test]
    fn png_is_written_at_the_expected_size() {
        let (a, m) = mission();
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("m.png");
        png(&m, &a, "Orbit, parcel 999-12-345A", "25 points", &p).unwrap();
        let img = image::open(&p).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (SIZE, SIZE));
        let gold = img.pixels().filter(|p| p.0 == GOLD).count();
        assert!(gold > 200, "the parcel outline is drawn");
        assert!(img.pixels().any(|p| p.0 == [60, 220, 90]), "start marker");
    }
}
