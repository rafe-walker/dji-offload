//! The primary target of a flight (the house on the property, say) and the
//! per-flight choices that steer the client deliverables.
//!
//! - **Target**: a ground point picked with `dji-offload target` (`--at`,
//!   `--photo`, or `--centre` for the parcel centre). Every photo is scored
//!   on how well it shows that point: is it inside the image frame (and how
//!   close to the middle), how near the camera's look-at ground point falls,
//!   how far away it is, and whether the camera was looking at the main
//!   parcel at all. Featured photos and the cover are picked by that score,
//!   so views of neighbouring plots stay out of the report.
//! - **Choices**: the cover, the featured photos and the photos left out,
//!   set with `dji-offload report`.
//!
//! Both are kept in `.dji-offload/choices.json` in the flight folder, so
//! every later rebuild (after an offload, `tag`, `report`) keeps them.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::coverage::{Shot, footprint_size};
use crate::naming::{Proj, Site};

/// The sidecar, relative to the flight folder.
pub const CHOICES_FILE: &str = ".dji-offload/choices.json";

/// What a target is called in captions and file names when no label is set.
pub const DEFAULT_LABEL: &str = "main building";

/// A photo with at least this score shows the target.
pub const SHOWS: f64 = 0.25;

/// Furthest a camera's look-at point is put from the drone (level or upward views).
const LOOK_AT_MAX_M: f64 = 500.0;
/// Look-at points this close to the target count fully.
const NEAR_M: f64 = 60.0;
/// The target is small in the frame beyond this slant range.
const RANGE_M: f64 = 600.0;
/// How quickly credit falls off once the target is outside the frame.
const EDGE_FALLOFF_DEG: f64 = 8.0;
/// Pitch assumed for an angled photo with no gimbal pitch.
const ASSUMED_PITCH: f64 = -30.0;
/// Height assumed for a photo with no altitude.
const ASSUMED_ALT_M: f64 = 40.0;

/// A target point, (lat, lon) in WGS 84.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub lat: f64,
    pub lon: f64,
    /// The photo whose look-at point this is, when picked with `--photo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<String>,
}

/// Everything saved for one flight. Photos are named by their original
/// file names, which never change between rebuilds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Choices {
    /// `None`: the centre of the main parcel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// What the target is, e.g. "house". `None`: [`DEFAULT_LABEL`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// Exactly the photos given full pages in the report, when not empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feature: Vec<String>,
    /// Left out of the delivery, report and samples.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

impl Choices {
    pub fn path(dir: &Path) -> PathBuf {
        dir.join(CHOICES_FILE)
    }

    /// The saved choices; defaults when there are none yet.
    pub fn load(dir: &Path) -> Result<Choices> {
        let p = Self::path(dir);
        match fs::read_to_string(&p) {
            Ok(s) => serde_json::from_str(&s)
                .with_context(|| format!("{} is not valid; fix or delete it", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Choices::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let p = Self::path(dir);
        fs::create_dir_all(p.parent().unwrap_or(dir))?;
        let tmp = p.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        fs::rename(&tmp, &p).with_context(|| format!("writing {}", p.display()))
    }

    pub fn label(&self) -> &str {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .unwrap_or(DEFAULT_LABEL)
    }

    pub fn is_excluded(&self, name: &str) -> bool {
        self.exclude.iter().any(|e| e.eq_ignore_ascii_case(name))
    }

    pub fn is_featured(&self, name: &str) -> bool {
        self.feature.iter().any(|e| e.eq_ignore_ascii_case(name))
    }

    pub fn is_cover(&self, name: &str) -> bool {
        self.cover
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(name))
    }
}

/// Parse `"31.91,-110.01"` (also with a space or semicolon).
pub fn parse_at(s: &str) -> Result<(f64, f64)> {
    let parts: Vec<&str> = s
        .split([',', ';', ' '])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let [lat, lon] = parts.as_slice() else {
        bail!("--at wants LAT,LON, e.g. 31.91,-110.01")
    };
    let (lat, lon): (f64, f64) = (
        lat.parse().context("latitude is not a number")?,
        lon.parse().context("longitude is not a number")?,
    );
    if crate::coverage::valid_fix(lat, lon).is_none() {
        bail!("{lat},{lon} is not a valid position");
    }
    Ok((lat, lon))
}

/// Find a photo in `photos` (the flight folder's JPEGs) by its original file
/// name or stem, its delivered name (via `delivery-names.csv`), or its
/// camera number (`0042` or `42`). Returns the original file name.
pub fn resolve(dir: &Path, photos: &[PathBuf], wanted: &str) -> Result<String> {
    let w = wanted.trim();
    let w = Path::new(w)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| w.to_string());
    let name = |p: &PathBuf| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    };
    let stem = |p: &PathBuf| {
        p.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    };
    if let Some(p) = photos
        .iter()
        .find(|p| name(p).eq_ignore_ascii_case(&w) || stem(p).eq_ignore_ascii_case(&w))
    {
        return Ok(name(p));
    }
    if let Ok(csv) = fs::read_to_string(dir.join("delivery-names.csv")) {
        for line in csv.lines().skip(1) {
            if let Some((delivered, original)) = line.split_once(',')
                && delivered.eq_ignore_ascii_case(&w)
                && let Some(p) = photos
                    .iter()
                    .find(|p| name(p).eq_ignore_ascii_case(original.trim()))
            {
                return Ok(name(p));
            }
        }
    }
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_digit()) {
        let n: u64 = w.parse().unwrap_or(u64::MAX);
        let hits: Vec<&PathBuf> = photos
            .iter()
            .filter(|p| {
                crate::outputs::short_name(p)
                    .parse::<u64>()
                    .is_ok_and(|k| k == n)
            })
            .collect();
        match hits.as_slice() {
            [one] => return Ok(name(one)),
            [] => {}
            many => bail!(
                "photo {w} is ambiguous: {}",
                many.iter().map(|p| name(p)).collect::<Vec<_>>().join(", ")
            ),
        }
    }
    bail!("no photo called {wanted} in {}", dir.display())
}

/// Where the middle of the photo meets the ground, (lon, lat), assuming flat
/// ground at the take-off height. `None` without a heading on an angled
/// photo (no way to tell where it looked).
pub fn look_at(s: &Shot) -> Option<(f64, f64)> {
    let pitch = s.gimbal_pitch.filter(|p| p.is_finite());
    let nadir = pitch.is_some_and(|p| p <= -75.0);
    let yaw = s
        .gimbal_yaw
        .filter(|y| y.is_finite())
        .or(nadir.then_some(0.0))?;
    let down = -pitch.unwrap_or(ASSUMED_PITCH);
    let alt = s.rel_alt_m.filter(|a| a.is_finite() && *a > 0.0);
    let reach = match alt {
        Some(_) if down >= 89.5 => 0.0,
        Some(a) if down > 0.5 => (a / down.to_radians().tan()).min(LOOK_AT_MAX_M),
        None if nadir => 0.0,
        None => (ASSUMED_ALT_M / down.max(0.5).to_radians().tan()).min(LOOK_AT_MAX_M),
        _ => LOOK_AT_MAX_M,
    };
    let (sy, cy) = yaw.to_radians().sin_cos();
    Some(Proj::new(s.lat, s.lon).lonlat(sy * reach, cy * reach))
}

/// Half the horizontal and vertical field of view, radians.
fn half_fov(s: &Shot) -> (f64, f64) {
    let (across, along) = footprint_size(1.0, s.focal_35mm, s.width, s.height);
    ((across / 2.0).atan(), (along / 2.0).atan())
}

type V3 = (f64, f64, f64);

fn dot(a: V3, b: V3) -> f64 {
    a.0 * b.0 + a.1 * b.1 + a.2 * b.2
}

fn cross(a: V3, b: V3) -> V3 {
    (
        a.1 * b.2 - a.2 * b.1,
        a.2 * b.0 - a.0 * b.2,
        a.0 * b.1 - a.1 * b.0,
    )
}

/// Scores photos against one target point.
pub struct Aim<'a> {
    proj: Proj,
    /// Picked by the user; `false` for the parcel-centre default.
    pub explicit: bool,
    site: Option<&'a Site>,
}

impl<'a> Aim<'a> {
    pub fn new(lat: f64, lon: f64, explicit: bool, site: Option<&'a Site>) -> Aim<'a> {
        Aim {
            proj: Proj::new(lat, lon),
            explicit,
            site,
        }
    }

    /// The flight's saved target, else the main parcel's centre; `None`
    /// with neither (nothing to aim at).
    pub fn for_flight(choices: &Choices, site: Option<&'a Site>) -> Option<Aim<'a>> {
        match (&choices.target, site) {
            (Some(t), _) => Some(Aim::new(t.lat, t.lon, true, site)),
            (None, Some(s)) => {
                let (cx, cy) = s.centre();
                let (lon, lat) = s.proj.lonlat(cx, cy);
                Some(Aim::new(lat, lon, false, site))
            }
            (None, None) => None,
        }
    }

    /// The target, (lat, lon).
    pub fn latlon(&self) -> (f64, f64) {
        let (lon, lat) = self.proj.lonlat(0.0, 0.0);
        (lat, lon)
    }

    /// The look-at point falls inside the main parcel (or within 15 m of it).
    /// `None` without parcel geometry or a known look direction.
    pub fn on_parcel(&self, s: &Shot) -> Option<bool> {
        let site = self.site?;
        let (lon, lat) = look_at(s)?;
        let (x, y) = site.proj.xy(lon, lat);
        Some(site.inside(x, y) || site.distance(x, y) <= 15.0)
    }

    /// How well `s` shows the target, 0 (not at all) to 1 (dead centre,
    /// close, aimed at the main parcel).
    pub fn score(&self, s: &Shot) -> f64 {
        let target = self.target_score(s);
        if self.explicit {
            return target;
        }
        // No building picked: any view of the main parcel will do, the
        // centre just ranks higher.
        let parcel = if self.on_parcel(s) == Some(true) {
            0.5 * self.range_factor(s)
        } else {
            0.0
        };
        target.max(parcel)
    }

    fn range_factor(&self, s: &Shot) -> f64 {
        let (x, y) = self.proj.xy(s.lon, s.lat);
        let h = s
            .rel_alt_m
            .filter(|a| a.is_finite())
            .unwrap_or(ASSUMED_ALT_M)
            .max(0.0);
        let r = (x * x + y * y + h * h).sqrt();
        1.0 / (1.0 + (r / RANGE_M).powi(2))
    }

    fn target_score(&self, s: &Shot) -> f64 {
        let pitch = s.gimbal_pitch.filter(|p| p.is_finite());
        let nadir = pitch.is_some_and(|p| p <= -75.0);
        let yaw_known = s.gimbal_yaw.filter(|y| y.is_finite());
        let Some(yaw) = yaw_known.or(nadir.then_some(0.0)) else {
            return 0.0;
        };
        let mut confidence = 1.0;
        let p = pitch.unwrap_or_else(|| {
            confidence *= 0.7;
            ASSUMED_PITCH
        });
        let h = s.rel_alt_m.filter(|a| a.is_finite()).unwrap_or_else(|| {
            confidence *= 0.8;
            ASSUMED_ALT_M
        });
        let (cx, cy) = self.proj.xy(s.lon, s.lat);

        // Camera axes: forward, right, up (x east, y north, z up).
        let (sy, cyaw) = yaw.to_radians().sin_cos();
        let (sp, cp) = p.to_radians().sin_cos();
        let f = (sy * cp, cyaw * cp, sp);
        let r = (cyaw, -sy, 0.0);
        let u = cross(r, f);
        let d = (-cx, -cy, -h.max(0.0));
        let ahead = dot(d, f);
        let frame = if ahead <= 0.0 {
            0.0
        } else {
            let (hh, hv) = half_fov(s);
            let (ah, av) = (dot(d, r).atan2(ahead).abs(), dot(d, u).atan2(ahead).abs());
            // A straight-down photo with no heading: its rotation is unknown,
            // so only the circle inside the frame is trusted.
            let (ah, av, hh, hv) = if yaw_known.is_none() {
                let off = ah.hypot(av);
                (off, 0.0, hh.min(hv), 1.0)
            } else {
                (ah, av, hh, hv)
            };
            let e = (ah / hh).max(av / hv);
            if e <= 1.0 {
                1.0 - 0.5 * e * e
            } else {
                let excess = (ah - hh).max(av - hv).to_degrees();
                0.5 * (1.0 - excess / EDGE_FALLOFF_DEG).max(0.0)
            }
        };
        if frame == 0.0 {
            return 0.0;
        }
        let near = match look_at(s) {
            Some((lon, lat)) => {
                let (lx, ly) = self.proj.xy(lon, lat);
                1.0 / (1.0 + (lx.hypot(ly) / NEAR_M).powi(2))
            }
            None => 0.0,
        };
        let parcel = match (self.site, look_at(s)) {
            (Some(site), Some((lon, lat))) => {
                let (x, y) = site.proj.xy(lon, lat);
                if site.inside(x, y) {
                    1.0
                } else {
                    0.4 + 0.6 * (-site.distance(x, y) / 40.0).exp()
                }
            }
            _ => 1.0,
        };
        (frame * (0.4 + 0.6 * near) * self.range_factor(s) * parcel * confidence).clamp(0.0, 1.0)
    }

    /// Where the target falls in `s`'s frame, as (x, y) from the top-left
    /// corner, each 0 to 1. `None` when the heading is unknown, the target is
    /// behind the camera or outside the frame.
    pub fn frame_position(&self, s: &Shot) -> Option<(f64, f64)> {
        let pitch = s.gimbal_pitch.filter(|p| p.is_finite());
        let yaw = s
            .gimbal_yaw
            .filter(|y| y.is_finite())
            .or_else(|| pitch.is_some_and(|p| p <= -75.0).then_some(0.0))?;
        let p = pitch.unwrap_or(ASSUMED_PITCH);
        let h = s
            .rel_alt_m
            .filter(|a| a.is_finite())
            .unwrap_or(ASSUMED_ALT_M)
            .max(0.0);
        let (cx, cy) = self.proj.xy(s.lon, s.lat);
        let (sy, cyaw) = yaw.to_radians().sin_cos();
        let (sp, cp) = p.to_radians().sin_cos();
        let f = (sy * cp, cyaw * cp, sp);
        let r = (cyaw, -sy, 0.0);
        let u = cross(r, f);
        let d = (-cx, -cy, -h);
        let ahead = dot(d, f);
        if ahead <= 0.0 {
            return None;
        }
        let (across, along) = footprint_size(1.0, s.focal_35mm, s.width, s.height);
        let nx = dot(d, r) / ahead / (across / 2.0);
        let ny = dot(d, u) / ahead / (along / 2.0);
        let (x, y) = (0.5 + nx / 2.0, 0.5 - ny / 2.0);
        ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::Ring;

    const LAT: f64 = 31.91;
    const LON: f64 = -110.01;

    fn shot(lat: f64, lon: f64, alt: f64, pitch: f64, yaw: f64) -> Shot {
        Shot {
            name: "x.JPG".into(),
            lat,
            lon,
            rel_alt_m: Some(alt),
            abs_alt_m: None,
            gimbal_pitch: Some(pitch),
            gimbal_yaw: Some(yaw),
            focal_35mm: Some(24.0),
            width: Some(6000),
            height: Some(4000),
        }
    }

    /// Metres east/north of the target, as (lat, lon).
    fn off(east: f64, north: f64) -> (f64, f64) {
        let (lon, lat) = Proj::new(LAT, LON).lonlat(east, north);
        (lat, lon)
    }

    /// The main parcel: ~190 m square around the target (APN 999-12-345A).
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
    fn look_at_follows_height_pitch_and_heading() {
        // 60 m up, 45° down, looking east: the ground 60 m east.
        let (lon, lat) = look_at(&shot(LAT, LON, 60.0, -45.0, 90.0)).unwrap();
        let (x, y) = Proj::new(LAT, LON).xy(lon, lat);
        assert!((x - 60.0).abs() < 0.5 && y.abs() < 0.5, "{x} {y}");
        // Straight down: right below.
        let (lon, lat) = look_at(&shot(LAT, LON, 60.0, -90.0, 10.0)).unwrap();
        assert!((lon - LON).abs() < 1e-7 && (lat - LAT).abs() < 1e-7);
        // Level: clamped to the horizon distance.
        let (lon, lat) = look_at(&shot(LAT, LON, 60.0, 0.0, 0.0)).unwrap();
        let (_, y) = Proj::new(LAT, LON).xy(lon, lat);
        assert!((y - LOOK_AT_MAX_M).abs() < 1.0, "{y}");
        // Angled with no heading: unknown.
        assert!(
            look_at(&Shot {
                gimbal_yaw: None,
                ..shot(LAT, LON, 60.0, -30.0, 0.0)
            })
            .is_none()
        );
    }

    #[test]
    fn scoring_prefers_photos_aimed_at_the_target_over_neighbouring_land() {
        let site = Site::new(&parcel()).unwrap();
        let aim = Aim::new(LAT, LON, true, Some(&site));
        // 150 m southwest, 60 m up, 20° down, looking northeast at the house.
        let (la, lo) = off(-106.0, -106.0);
        let aimed = aim.score(&shot(la, lo, 60.0, -20.0, 45.0));
        // Same spot, turned 50° east: the frame sweeps the land south-east.
        let beside = aim.score(&shot(la, lo, 60.0, -20.0, 95.0));
        // Same spot, looking away.
        let away = aim.score(&shot(la, lo, 60.0, -20.0, 225.0));
        // Over the house but 120 m up looking almost level at the horizon (other plots).
        let horizon = aim.score(&shot(LAT, LON, 120.0, -5.0, 0.0));
        // 300 m north, looking further north at a neighbour's plot.
        let (nla, nlo) = off(0.0, 300.0);
        let neighbour = aim.score(&shot(nla, nlo, 60.0, -30.0, 0.0));
        assert!(aimed > 0.6, "{aimed}");
        for (what, s) in [
            ("beside", beside),
            ("away", away),
            ("horizon", horizon),
            ("neighbour", neighbour),
        ] {
            assert!(s < SHOWS && s < aimed / 3.0, "{what}: {s} vs {aimed}");
        }
        // Centred beats near the edge of the frame.
        let edge = aim.score(&shot(la, lo, 60.0, -20.0, 45.0 + 25.0));
        assert!(edge < aimed && edge > 0.0, "{edge} {aimed}");
        // A straight-down frame over the house shows it; one 200 m off does not.
        assert!(aim.score(&shot(LAT, LON, 80.0, -90.0, 0.0)) > 0.9);
        let (fla, flo) = off(200.0, 0.0);
        assert_eq!(aim.score(&shot(fla, flo, 80.0, -90.0, 0.0)), 0.0);
        // Aimed at the target, but from 1.5 km: tiny in the frame.
        let (xla, xlo) = off(0.0, -1500.0);
        assert!(aim.score(&shot(xla, xlo, 120.0, -4.6, 0.0)) < aimed / 3.0);
    }

    #[test]
    fn parcel_centre_default_credits_any_view_of_the_parcel() {
        let site = Site::new(&parcel()).unwrap();
        let aim = Aim::for_flight(&Choices::default(), Some(&site)).unwrap();
        assert!(!aim.explicit);
        let (lat, lon) = aim.latlon();
        assert!((lat - LAT).abs() < 1e-6 && (lon - LON).abs() < 1e-6);
        // Over the parcel's east part looking south, the centre out of frame.
        let (la, lo) = off(80.0, 40.0);
        let s = shot(la, lo, 30.0, -45.0, 180.0);
        assert_eq!(aim.on_parcel(&s), Some(true));
        assert!(aim.score(&s) >= SHOWS, "{}", aim.score(&s));
        // An explicit target there would not be shown.
        assert!(Aim::new(LAT, LON, true, Some(&site)).score(&s) < SHOWS);
        assert!(Aim::for_flight(&Choices::default(), None).is_none());
    }

    #[test]
    fn choices_round_trip_and_tolerate_missing_fields() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(Choices::load(d.path()).unwrap(), Choices::default());
        let c = Choices {
            target: Some(Target {
                lat: 31.91,
                lon: -110.01,
                photo: Some("DJI_20260428182706_0042_D.JPG".into()),
            }),
            label: Some("house".into()),
            cover: Some("DJI_20260428182706_0042_D.JPG".into()),
            feature: vec!["DJI_20260428182707_0043_D.JPG".into()],
            exclude: vec!["DJI_20260428182708_0044_D.JPG".into()],
        };
        c.save(d.path()).unwrap();
        assert!(d.path().join(".dji-offload/choices.json").is_file());
        assert_eq!(Choices::load(d.path()).unwrap(), c);
        assert!(
            c.is_excluded("dji_20260428182708_0044_d.jpg")
                && c.is_featured("DJI_20260428182707_0043_D.JPG")
        );
        assert_eq!(c.label(), "house");
        // Older or hand-edited files with fields missing still load.
        fs::write(Choices::path(d.path()), r#"{"label":"barn"}"#).unwrap();
        let c = Choices::load(d.path()).unwrap();
        assert_eq!(
            (c.label(), c.target.is_none(), c.exclude.is_empty()),
            ("barn", true, true)
        );
        assert_eq!(Choices::default().label(), DEFAULT_LABEL);
        fs::write(Choices::path(d.path()), "{oops").unwrap();
        assert!(Choices::load(d.path()).is_err());
    }

    #[test]
    fn parses_points_and_resolves_photo_names() {
        assert_eq!(parse_at("31.91,-110.01").unwrap(), (31.91, -110.01));
        assert_eq!(parse_at(" 31.91, -110.01 ").unwrap(), (31.91, -110.01));
        assert!(
            parse_at("31.91").is_err() && parse_at("91,0").is_err() && parse_at("a,b").is_err()
        );

        let d = tempfile::tempdir().unwrap();
        let photos: Vec<PathBuf> = [
            "DJI_20260428182706_0042_D.JPG",
            "DJI_20260428182707_0043_D.JPG",
        ]
        .iter()
        .map(|n| d.path().join(n))
        .collect();
        fs::write(
            d.path().join("delivery-names.csv"),
            "delivered,original\n100-Example-Rd_002_aerial.jpg,DJI_20260428182707_0043_D.JPG\n",
        )
        .unwrap();
        let r = |w: &str| resolve(d.path(), &photos, w);
        assert_eq!(
            r("DJI_20260428182706_0042_D.JPG").unwrap(),
            "DJI_20260428182706_0042_D.JPG"
        );
        assert_eq!(
            r("dji_20260428182706_0042_d").unwrap(),
            "DJI_20260428182706_0042_D.JPG"
        );
        assert_eq!(
            r("/somewhere/DJI_20260428182706_0042_D.JPG").unwrap(),
            "DJI_20260428182706_0042_D.JPG"
        );
        assert_eq!(
            r("100-Example-Rd_002_aerial.jpg").unwrap(),
            "DJI_20260428182707_0043_D.JPG"
        );
        assert_eq!(r("0043").unwrap(), "DJI_20260428182707_0043_D.JPG");
        assert_eq!(r("42").unwrap(), "DJI_20260428182706_0042_D.JPG");
        assert!(r("0099").is_err() && r("nope.jpg").is_err());
    }

    #[test]
    fn frame_position_follows_the_target() {
        let aim = Aim::new(LAT, LON, true, None);
        // 100 m south of the target, 50 m up, looking north and down
        let south = LAT - 100.0 / 111_195.0;
        let pitch = -(50.0f64 / 100.0).atan().to_degrees();
        let (x, y) = aim
            .frame_position(&shot(south, LON, 50.0, pitch, 0.0))
            .unwrap();
        assert!((x - 0.5).abs() < 0.02 && (y - 0.5).abs() < 0.02, "{x} {y}");
        // turned 10 degrees to the left, the target sits right of centre
        let (x, _) = aim
            .frame_position(&shot(south, LON, 50.0, pitch, -10.0))
            .unwrap();
        assert!(x > 0.6, "{x}");
        // looking away: not in frame
        assert!(
            aim.frame_position(&shot(south, LON, 50.0, pitch, 180.0))
                .is_none()
        );
    }
}
