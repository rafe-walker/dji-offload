//! Where the sun was, from position and UTC time, and what kind of light
//! that gives a shot. No network: the NOAA solar position equations (the
//! ones behind NOAA's Solar Calculator spreadsheet, after Meeus), good to
//! about 0.01° for 1901–2099, with NOAA's refraction correction.

use serde::{Deserialize, Serialize};

fn rad(d: f64) -> f64 {
    d.to_radians()
}

fn deg(r: f64) -> f64 {
    r.to_degrees()
}

/// Sun position at one instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SunPos {
    /// Apparent elevation above the horizon, degrees (refraction included).
    pub elevation: f64,
    /// Azimuth, degrees clockwise from north.
    pub azimuth: f64,
    /// Declination, degrees.
    pub declination: f64,
    /// Equation of time, minutes.
    pub eq_time_min: f64,
}

/// NOAA atmospheric refraction correction (degrees) for a true elevation.
fn refraction(e: f64) -> f64 {
    let t = rad(e).tan();
    let arcsec = if e > 85.0 {
        0.0
    } else if e > 5.0 {
        58.1 / t - 0.07 / t.powi(3) + 0.000086 / t.powi(5)
    } else if e > -0.575 {
        1735.0 + e * (-518.2 + e * (103.4 + e * (-12.79 + e * 0.711)))
    } else {
        -20.774 / t
    };
    arcsec / 3600.0
}

/// Sun position at `lat`, `lon` (degrees, east positive) and `utc_unix`
/// (seconds since 1970-01-01 UTC).
pub fn position(lat: f64, lon: f64, utc_unix: f64) -> SunPos {
    let jd = utc_unix / 86_400.0 + 2_440_587.5;
    let jc = (jd - 2_451_545.0) / 36_525.0;
    let l0 = (280.46646 + jc * (36000.76983 + jc * 0.0003032)).rem_euclid(360.0);
    let m = 357.52911 + jc * (35999.05029 - 0.0001537 * jc);
    let e = 0.016708634 - jc * (0.000042037 + 0.0000001267 * jc);
    let c = rad(m).sin() * (1.914602 - jc * (0.004817 + 0.000014 * jc))
        + rad(2.0 * m).sin() * (0.019993 - 0.000101 * jc)
        + rad(3.0 * m).sin() * 0.000289;
    let true_long = l0 + c;
    let omega = 125.04 - 1934.136 * jc;
    let app_long = true_long - 0.00569 - 0.00478 * rad(omega).sin();
    let mean_obliq =
        23.0 + (26.0 + (21.448 - jc * (46.815 + jc * (0.00059 - jc * 0.001813))) / 60.0) / 60.0;
    let obliq = mean_obliq + 0.00256 * rad(omega).cos();
    let decl = deg((rad(obliq).sin() * rad(app_long).sin()).asin());
    let y = (rad(obliq / 2.0)).tan().powi(2);
    let eq_time = 4.0
        * deg(y * (2.0 * rad(l0)).sin() - 2.0 * e * rad(m).sin()
            + 4.0 * e * y * rad(m).sin() * (2.0 * rad(l0)).cos()
            - 0.5 * y * y * (4.0 * rad(l0)).sin()
            - 1.25 * e * e * (2.0 * rad(m)).sin());
    let minutes_utc = (utc_unix.rem_euclid(86_400.0)) / 60.0;
    let tst = (minutes_utc + eq_time + 4.0 * lon).rem_euclid(1440.0);
    let ha = if tst / 4.0 < 0.0 {
        tst / 4.0 + 180.0
    } else {
        tst / 4.0 - 180.0
    };
    let (la, de) = (rad(lat), rad(decl));
    let cos_zen = (la.sin() * de.sin() + la.cos() * de.cos() * rad(ha).cos()).clamp(-1.0, 1.0);
    let zen = deg(cos_zen.acos());
    let true_elev = 90.0 - zen;
    let elevation = true_elev + refraction(true_elev);
    let denom = la.cos() * rad(zen).sin();
    let azimuth = if denom.abs() < 1e-12 {
        // At a pole or the sun overhead: azimuth is undefined; pick south/north.
        if lat >= decl { 180.0 } else { 0.0 }
    } else {
        let a = deg(((la.sin() * rad(zen).cos() - de.sin()) / denom)
            .clamp(-1.0, 1.0)
            .acos());
        if ha > 0.0 {
            (a + 180.0).rem_euclid(360.0)
        } else {
            (540.0 - a).rem_euclid(360.0)
        }
    };
    SunPos {
        elevation,
        azimuth,
        declination: decl,
        eq_time_min: eq_time,
    }
}

/// The quality of light from the sun's height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Light {
    /// Sun below −6°.
    Night,
    /// Sun between −6° and −4°: soft, blue, no shadows.
    BlueHour,
    /// Sun between −4° and 6°: warm, long shadows.
    GoldenHour,
    /// Ordinary daylight (6° to 50°).
    Daylight,
    /// Sun above 50°: hard, short shadows.
    MiddayHarsh,
}

impl Light {
    pub fn from_elevation(e: f64) -> Light {
        match e {
            e if e < -6.0 => Light::Night,
            e if e < -4.0 => Light::BlueHour,
            e if e < 6.0 => Light::GoldenHour,
            e if e < 50.0 => Light::Daylight,
            _ => Light::MiddayHarsh,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Light::Night => "night",
            Light::BlueHour => "blue hour",
            Light::GoldenHour => "golden hour",
            Light::Daylight => "daylight",
            Light::MiddayHarsh => "midday harsh",
        }
    }

    /// `golden`, `golden-hour`, `blue`, `harsh`, `midday`… -> a light.
    pub fn parse(s: &str) -> Option<Light> {
        let s: String = s
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphabetic())
            .collect();
        Some(match s.as_str() {
            "night" => Light::Night,
            "blue" | "bluehour" | "twilight" => Light::BlueHour,
            "golden" | "goldenhour" | "gold" => Light::GoldenHour,
            "daylight" | "day" => Light::Daylight,
            "harsh" | "midday" | "middayharsh" | "noon" => Light::MiddayHarsh,
            _ => return None,
        })
    }
}

/// Which way the sun falls on what the camera sees.
#[allow(clippy::enum_variant_names)] // the photographers' words
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lit {
    /// Camera faces into the sun (within 60°): silhouettes, flare, rim light.
    Backlit,
    /// Sun to one side: texture and shadow.
    SideLit,
    /// Sun behind the camera (within 60°): flat, saturated, even.
    FrontLit,
}

impl Lit {
    /// From the camera heading and sun azimuth (degrees). `None` with the
    /// sun below the horizon.
    pub fn from(camera_heading: f64, sun: &SunPos) -> Option<Lit> {
        if sun.elevation < -0.833 {
            return None;
        }
        let d = ((camera_heading - sun.azimuth + 540.0).rem_euclid(360.0) - 180.0).abs();
        Some(match d {
            d if d <= 60.0 => Lit::Backlit,
            d if d >= 120.0 => Lit::FrontLit,
            _ => Lit::SideLit,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Lit::Backlit => "backlit",
            Lit::SideLit => "side-lit",
            Lit::FrontLit => "front-lit",
        }
    }

    pub fn parse(s: &str) -> Option<Lit> {
        let s: String = s
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphabetic())
            .collect();
        Some(match s.as_str() {
            "backlit" | "back" | "backlight" | "contrejour" => Lit::Backlit,
            "sidelit" | "side" | "sidelight" => Lit::SideLit,
            "frontlit" | "front" | "frontlight" => Lit::FrontLit,
            _ => return None,
        })
    }
}

/// Horizontal and vertical field of view assumed for the camera, degrees.
pub const HFOV_DEG: f64 = 72.0;
pub const VFOV_DEG: f64 = 50.0;
/// How far from the sun's azimuth the camera may point and still catch it
/// (half the horizontal field of view).
pub const SUN_AZ_WINDOW_DEG: f64 = HFOV_DEG / 2.0;

/// Is the sun inside the frame (or close enough to flare it) when the camera
/// faces `heading` with gimbal `pitch` (degrees, negative = down)? True when
/// the camera is within 36° (half the horizontal field of view) of the sun's azimuth and the sun's elevation is
/// inside the vertical field of view around the pitch.
pub fn in_frame(heading: f64, pitch: f64, sun: &SunPos) -> bool {
    if sun.elevation < -0.833 {
        return false;
    }
    let d = ((heading - sun.azimuth + 540.0).rem_euclid(360.0) - 180.0).abs();
    d <= SUN_AZ_WINDOW_DEG && (sun.elevation - pitch).abs() <= VFOV_DEG / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDateTime;

    fn unix(s: &str) -> f64 {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
            .unwrap()
            .and_utc()
            .timestamp() as f64
    }

    #[test]
    fn matches_the_published_spa_reference_case() {
        // Reda & Andreas, "Solar Position Algorithm for Solar Radiation
        // Applications" (NREL/TP-560-34302), the worked example:
        // 2003-10-17 12:30:30 local (UTC-7), 39.742476 N, 105.1786 W ->
        // topocentric zenith 50.11162°, azimuth 194.34024°. NOAA's simpler
        // equations agree to a few hundredths of a degree.
        let s = position(39.742476, -105.1786, unix("2003-10-17 19:30:30"));
        assert!((s.elevation - (90.0 - 50.11162)).abs() < 0.03, "{s:?}");
        assert!((s.azimuth - 194.34024).abs() < 0.03, "{s:?}");
    }

    #[test]
    fn declination_and_equation_of_time_match_the_almanac() {
        // Solstices: declination ±23.44°.
        let june = position(31.91, -110.01, unix("2026-06-21 12:00:00"));
        assert!((june.declination - 23.44).abs() < 0.02, "{june:?}");
        let dec = position(31.91, -110.01, unix("2026-12-21 12:00:00"));
        assert!((dec.declination + 23.44).abs() < 0.02, "{dec:?}");
        // Equation of time extremes: about -14.2 min mid-February and
        // +16.4 min early November.
        let feb = position(0.0, 0.0, unix("2026-02-11 12:00:00"));
        assert!((feb.eq_time_min + 14.2).abs() < 0.15, "{feb:?}");
        let nov = position(0.0, 0.0, unix("2026-11-03 12:00:00"));
        assert!((nov.eq_time_min - 16.45).abs() < 0.15, "{nov:?}");
    }

    #[test]
    fn noon_sunrise_and_direction_near_the_example_parcel() {
        // 31.91 N, 110.01 W on 2026-11-28: solar noon is about 12:08 MST
        // (19:08 UTC), sun due south, ~36.8° up (90 - 31.91 - 21.3).
        let noon = position(31.91, -110.01, unix("2026-11-28 19:08:00"));
        assert!((noon.azimuth - 180.0).abs() < 1.0, "{noon:?}");
        assert!((noon.elevation - 36.8).abs() < 0.4, "{noon:?}");
        // Mid-afternoon: sun in the south-west and lower.
        let pm = position(31.91, -110.01, unix("2026-11-28 22:41:30"));
        assert!(pm.azimuth > 200.0 && pm.azimuth < 245.0, "{pm:?}");
        assert!(pm.elevation > 10.0 && pm.elevation < 25.0, "{pm:?}");
        // Late afternoon: golden hour, then below the horizon.
        let late = position(31.91, -110.01, unix("2026-11-29 00:05:00"));
        assert_eq!(
            Light::from_elevation(late.elevation),
            Light::GoldenHour,
            "{late:?}"
        );
        let dark = position(31.91, -110.01, unix("2026-11-29 01:30:00"));
        assert_eq!(
            Light::from_elevation(dark.elevation),
            Light::Night,
            "{dark:?}"
        );
        // Southern hemisphere summer midday: sun to the north.
        let syd = position(-33.87, 151.21, unix("2026-01-15 02:00:00"));
        assert!(syd.azimuth < 60.0 || syd.azimuth > 300.0, "{syd:?}");
        assert!(syd.elevation > 70.0, "{syd:?}");
        assert_eq!(Light::from_elevation(syd.elevation), Light::MiddayHarsh);
    }

    #[test]
    fn refraction_is_continuous_and_lifts_the_horizon() {
        // About 0.57° at the horizon (why the sun is visible at -0.833° centre).
        assert!((refraction(0.0) - 0.48).abs() < 0.1, "{}", refraction(0.0));
        assert!(refraction(89.0) == 0.0);
        for e in [-0.575f64, 5.0, 85.0] {
            let (a, b) = (refraction(e - 1e-6), refraction(e + 1e-6));
            assert!((a - b).abs() < 0.01, "jump at {e}: {a} vs {b}");
        }
    }

    #[test]
    fn light_and_direction_labels() {
        assert_eq!(Light::from_elevation(-7.0), Light::Night);
        assert_eq!(Light::from_elevation(-5.0), Light::BlueHour);
        assert_eq!(Light::from_elevation(-1.0), Light::GoldenHour);
        assert_eq!(Light::from_elevation(5.9), Light::GoldenHour);
        assert_eq!(Light::from_elevation(30.0), Light::Daylight);
        assert_eq!(Light::from_elevation(70.0), Light::MiddayHarsh);
        assert_eq!(Light::parse("Golden-Hour"), Some(Light::GoldenHour));
        assert_eq!(Light::parse("harsh"), Some(Light::MiddayHarsh));
        assert_eq!(Light::parse("purple"), None);
        let sun = SunPos {
            elevation: 10.0,
            azimuth: 240.0,
            declination: 0.0,
            eq_time_min: 0.0,
        };
        assert_eq!(Lit::from(250.0, &sun), Some(Lit::Backlit));
        assert_eq!(Lit::from(60.0, &sun), Some(Lit::FrontLit));
        assert_eq!(Lit::from(150.0, &sun), Some(Lit::SideLit));
        assert_eq!(Lit::from(330.0, &sun), Some(Lit::SideLit));
        // across north: camera 10°, sun 350° -> facing the sun
        let n = SunPos {
            azimuth: 350.0,
            ..sun
        };
        assert_eq!(Lit::from(10.0, &n), Some(Lit::Backlit));
        let down = SunPos {
            elevation: -3.0,
            ..sun
        };
        assert_eq!(Lit::from(240.0, &down), None);
        assert_eq!(Lit::parse("side-lit"), Some(Lit::SideLit));
        assert_eq!(Lit::parse("backlit"), Some(Lit::Backlit));
    }

    #[test]
    fn sun_in_frame_geometry() {
        let sun = SunPos {
            elevation: 20.0,
            azimuth: 200.0,
            declination: 0.0,
            eq_time_min: 0.0,
        };
        // facing the sun, level-ish: in frame
        assert!(in_frame(200.0, 0.0, &sun));
        assert!(in_frame(230.0, 0.0, &sun));
        // tilted down 10 deg: the top of the frame is at +15, the sun at 20 is above it
        assert!(!in_frame(200.0, -10.0, &sun));
        // too far to the side
        assert!(!in_frame(240.0, 0.0, &sun));
        // facing away
        assert!(!in_frame(20.0, 0.0, &sun));
        // looking steeply down: sun (20 deg up) is outside the 50 deg vertical FOV
        assert!(!in_frame(200.0, -60.0, &sun));
        assert!(in_frame(200.0, -5.0, &sun));
        // across north
        let n = SunPos {
            azimuth: 355.0,
            ..sun
        };
        assert!(in_frame(10.0, 0.0, &n));
        // sun below the horizon never flares
        let down = SunPos {
            elevation: -5.0,
            ..sun
        };
        assert!(!in_frame(200.0, 0.0, &down));
    }
}
