//! Parcel outlines from files: GeoJSON, KML and KMZ polygons.

use anyhow::{Result, bail};
use serde_json::Value;

use super::zip;
use crate::geo::Ring;

fn point(v: &Value) -> Option<(f64, f64)> {
    let a = v.as_array()?;
    let (lon, lat) = (a.first()?.as_f64()?, a.get(1)?.as_f64()?);
    ((-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat)).then_some((lon, lat))
}

fn collect_geojson(v: &Value, out: &mut Vec<Ring>) {
    match v["type"].as_str() {
        Some("FeatureCollection") => v["features"]
            .as_array()
            .into_iter()
            .flatten()
            .for_each(|f| collect_geojson(f, out)),
        Some("Feature") => collect_geojson(&v["geometry"], out),
        Some("GeometryCollection") => v["geometries"]
            .as_array()
            .into_iter()
            .flatten()
            .for_each(|g| collect_geojson(g, out)),
        Some("Polygon") => polygon(&v["coordinates"], out),
        Some("MultiPolygon") => v["coordinates"]
            .as_array()
            .into_iter()
            .flatten()
            .for_each(|p| polygon(p, out)),
        _ => {}
    }
}

fn polygon(rings: &Value, out: &mut Vec<Ring>) {
    for r in rings.as_array().into_iter().flatten() {
        let ring: Ring = r
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(point)
            .collect();
        if ring.len() >= 3 {
            out.push(ring);
        }
    }
}

pub fn parse_geojson(text: &str) -> Result<Vec<Ring>> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| anyhow::anyhow!("not valid GeoJSON: {e}"))?;
    let mut out = Vec::new();
    collect_geojson(&v, &mut out);
    if out.is_empty() {
        bail!("no polygon found in the GeoJSON (need a Polygon or MultiPolygon)");
    }
    Ok(out)
}

/// Polygon rings from KML: every `<coordinates>` inside a `<Polygon>`.
pub fn parse_kml(text: &str) -> Result<Vec<Ring>> {
    let mut out = Vec::new();
    for poly in text.split("<Polygon").skip(1) {
        let poly = poly.split("</Polygon>").next().unwrap_or("");
        for c in poly.split("<coordinates").skip(1) {
            let body = c.split_once('>').map(|x| x.1).unwrap_or("");
            let body = body.split("</coordinates>").next().unwrap_or("");
            let ring: Ring = body
                .split_whitespace()
                .filter_map(|t| {
                    let mut it = t.split(',').map(|v| v.parse::<f64>());
                    match (it.next(), it.next()) {
                        (Some(Ok(lon)), Some(Ok(lat)))
                            if (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat) =>
                        {
                            Some((lon, lat))
                        }
                        _ => None,
                    }
                })
                .collect();
            if ring.len() >= 3 {
                out.push(ring);
            }
        }
    }
    if out.is_empty() {
        bail!("no polygon found in the KML (need a <Polygon> with coordinates)");
    }
    Ok(out)
}

pub fn parse_kmz(bytes: &[u8]) -> Result<Vec<Ring>> {
    let files = zip::read(bytes)?;
    let Some((_, kml)) = files
        .iter()
        .find(|(n, _)| n.to_lowercase().ends_with(".kml"))
    else {
        bail!("the KMZ holds no .kml file")
    };
    parse_kml(&String::from_utf8_lossy(kml))
}

/// By file extension.
pub fn load(path: &std::path::Path) -> Result<Vec<Ring>> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let bytes =
        std::fs::read(path).map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
    match ext.as_str() {
        "kml" => parse_kml(&String::from_utf8_lossy(&bytes)),
        "kmz" => parse_kmz(&bytes),
        "geojson" | "json" => parse_geojson(&String::from_utf8_lossy(&bytes)),
        other => bail!(
            "{}: expected a .kml, .kmz, .geojson or .json file, not .{other}",
            path.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GJ: &str = r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-110.0105,31.9095],[-110.0095,31.9095],[-110.0095,31.9105],[-110.0105,31.9105],[-110.0105,31.9095]]]}}]}"#;

    #[test]
    fn geojson_polygons_multipolygons_and_errors() {
        let r = parse_geojson(GJ).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0][0], (-110.0105, 31.9095));
        let multi = r#"{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]]],[[[5,5],[6,5],[6,6],[5,5]]]]}"#;
        assert_eq!(parse_geojson(multi).unwrap().len(), 2);
        assert!(parse_geojson(r#"{"type":"Point","coordinates":[1,2]}"#).is_err());
        assert!(parse_geojson("nonsense").is_err());
        assert!(
            parse_geojson(r#"{"type":"Polygon","coordinates":[[[500,95],[1,1],[2,2]]]}"#).is_err(),
            "out-of-range points are dropped"
        );
    }

    #[test]
    fn kml_polygon_coordinates_and_kmz() {
        let kml = r#"<kml><Document><Placemark><LineString><coordinates>1,1 2,2</coordinates></LineString></Placemark>
            <Placemark><Polygon><outerBoundaryIs><LinearRing><coordinates>
              -110.0105,31.9095,0 -110.0095,31.9095,0 -110.0095,31.9105,0 -110.0105,31.9095,0
            </coordinates></LinearRing></outerBoundaryIs></Polygon></Placemark></Document></kml>"#;
        let r = parse_kml(kml).unwrap();
        assert_eq!(r.len(), 1, "the LineString is ignored");
        assert_eq!(r[0].len(), 4);
        let z = zip::write(&[("doc.kml", kml.as_bytes())]);
        assert_eq!(parse_kmz(&z).unwrap(), r);
        assert!(parse_kml("<kml/>").is_err());
    }

    #[test]
    fn load_picks_the_parser_by_extension() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("p.geojson");
        std::fs::write(&p, GJ).unwrap();
        assert_eq!(load(&p).unwrap().len(), 1);
        let bad = d.path().join("p.txt");
        std::fs::write(&bad, "x").unwrap();
        assert!(load(&bad).is_err());
    }
}
