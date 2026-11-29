//! Checks that run before a mission is written, and the numbers for the
//! plain-English summary.
//!
//! Anything in `blocks` stops the write unless the pilot passes
//! `--i-understand`. `hard` problems (a file DJI Fly cannot load at all)
//! cannot be overridden.

use super::geom::{self, Area};
use super::plan::{Action, FT, MPH, Mission};

/// Part 107: 400 ft above ground level.
pub const MAX_ALT_M: f64 = 400.0 * FT;
/// Below this the drone is in the weeds and its own downwash.
pub const MIN_ALT_M: f64 = 10.0 * FT;
/// Below this, trees, power lines and poles are in the way of a route nobody steers.
pub const LOW_ALT_WARN_M: f64 = 60.0 * FT;
/// DJI Fly's own per-mission limits.
pub const MAX_WAYPOINTS: usize = 200;
pub const FLY_MIN_SPEED: f64 = 0.1;
pub const FLY_MAX_SPEED: f64 = 15.0;
/// Our (lower) limit for camera work near the ground: 25 mph.
pub const SAFE_MAX_SPEED: f64 = 25.0 * MPH;
/// Past this from the assumed take-off point, keeping the drone in sight gets hard.
pub const VLOS_WARN_M: f64 = 500.0;

#[derive(Debug, Clone)]
pub struct Limits {
    /// How far outside the parcel a point may be, metres.
    pub buffer_m: f64,
    pub allow_outside: bool,
    /// Battery minutes we trust (not the rated figure).
    pub battery_min: f64,
}

#[derive(Debug, Default)]
pub struct Report {
    /// Cannot be overridden.
    pub hard: Vec<String>,
    /// Stops the write unless `--i-understand`.
    pub blocks: Vec<String>,
    pub warns: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Estimate {
    /// Path length through the points, metres (3-D).
    pub distance_m: f64,
    /// Time on the route, seconds.
    pub route_s: f64,
    /// Time including climbing out, flying to the start, and coming home.
    pub total_s: f64,
}

pub fn path_distance(m: &Mission, area: &Area) -> f64 {
    let pts: Vec<(f64, f64, f64)> = m
        .wps
        .iter()
        .map(|w| {
            let p = area.xy(w.lat, w.lon);
            (p.0, p.1, w.alt_m)
        })
        .collect();
    pts.windows(2).map(|w| ((w[0].0 - w[1].0).powi(2) + (w[0].1 - w[1].1).powi(2) + (w[0].2 - w[1].2).powi(2)).sqrt()).sum()
}

/// Conservative time: every leg at the speed of the point it flies to, 2 s
/// lost at every corner, 3 s for each photo or recording action, plus a
/// climb from an assumed take-off at the parcel centre, the leg out to the
/// first point and the same home again at 5 m/s, and 15 % on top.
pub fn estimate(m: &Mission, area: &Area) -> Estimate {
    let pts: Vec<(f64, f64, f64)> = m
        .wps
        .iter()
        .map(|w| {
            let p = area.xy(w.lat, w.lon);
            (p.0, p.1, w.alt_m)
        })
        .collect();
    let mut route = 0.0;
    for (i, w) in pts.windows(2).enumerate() {
        let d = ((w[0].0 - w[1].0).powi(2) + (w[0].1 - w[1].1).powi(2) + (w[0].2 - w[1].2).powi(2)).sqrt();
        route += d / m.wps[i + 1].speed.max(FLY_MIN_SPEED);
    }
    route += m.wps.len() as f64 * 2.0;
    route += m.wps.iter().filter(|w| w.action.is_some()).count() as f64 * 3.0;
    let mut transit = 0.0;
    if let (Some(first), Some(last)) = (pts.first(), pts.last()) {
        let c = area.centroid;
        let out = geom::dist(c, (first.0, first.1));
        let home = geom::dist(c, (last.0, last.1));
        transit = first.2 / 2.5 + out / 5.0 + home / 5.0 + last.2 / 2.5;
    }
    Estimate { distance_m: path_distance(m, area), route_s: route, total_s: (route + transit) * 1.15 }
}

/// "1 transit leg over neighbouring land, no capture".
pub fn transit_note(n: usize) -> String {
    format!("{n} transit leg{} over neighbouring land, no capture", if n == 1 { "" } else { "s" })
}

/// How many transit legs leave the parcel (by more than the buffer).
pub fn transit_legs_outside(m: &Mission, area: &Area, buffer_m: f64) -> usize {
    m.transit
        .iter()
        .filter(|&&i| {
            let (Some(a), Some(b)) = (m.wps.get(i), m.wps.get(i + 1)) else { return false };
            let (a, b) = (area.xy(a.lat, a.lon), area.xy(b.lat, b.lon));
            let k = (geom::dist(a, b) / 2.0).ceil().max(1.0) as usize;
            (1..k).any(|j| {
                let t = j as f64 / k as f64;
                area.outside_by((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)) > buffer_m + 1e-6
            })
        })
        .count()
}

/// Run every check. `understood` only changes wording (overridden vs refused).
pub fn check(m: &Mission, area: &Area, lim: &Limits, finish_is_hover: bool) -> Report {
    let mut r = Report::default();
    let n = m.wps.len();
    if n < 2 {
        r.hard.push(format!("The mission has {n} waypoint(s); DJI Fly needs at least 2."));
    }
    if n > MAX_WAYPOINTS {
        r.hard.push(format!(
            "The mission has {n} waypoints; DJI Fly takes at most {MAX_WAYPOINTS}. For a grid, fly higher or use less overlap."
        ));
    }
    let bad = m.wps.iter().any(|w| ![w.lat, w.lon, w.alt_m, w.heading, w.pitch, w.speed].iter().all(|v| v.is_finite()));
    if bad {
        r.hard.push("A waypoint has a number that is not a number (NaN); DJI Fly would refuse the file.".into());
    }
    if n == 0 || bad {
        return r;
    }

    // Height.
    let max_alt = m.wps.iter().map(|w| w.alt_m).fold(f64::MIN, f64::max);
    let min_alt = m.wps.iter().map(|w| w.alt_m).fold(f64::MAX, f64::min);
    if max_alt > MAX_ALT_M + 1e-6 {
        r.blocks.push(format!(
            "Height {:.0} ft is over the 400 ft limit above ground (FAA Part 107). Heights here are above take-off, so ground that falls away makes it worse.",
            max_alt / FT
        ));
    }
    if min_alt < MIN_ALT_M - 1e-6 {
        r.blocks.push(format!("Lowest point is {:.0} ft; anything under {:.0} ft is too close to the ground for an unattended route.", min_alt / FT, MIN_ALT_M / FT));
    } else if min_alt < LOW_ALT_WARN_M - 1e-6 {
        r.warns.push(format!(
            "Lowest point is {:.0} ft. Under {:.0} ft, trees, power lines and poles can be in the way, and the drone does not steer around them on a route. Walk the route first or fly it higher.",
            min_alt / FT,
            LOW_ALT_WARN_M / FT
        ));
    }

    // Stay over the client's land: points and the straight lines between them.
    let mut outside: Vec<(usize, f64)> = Vec::new();
    let mut worst_line: f64 = 0.0;
    let mut lines_out = 0usize;
    let transit_out = transit_legs_outside(m, area, lim.buffer_m);
    let pts: Vec<(f64, f64)> = m.wps.iter().map(|w| area.xy(w.lat, w.lon)).collect();
    for (i, &p) in pts.iter().enumerate() {
        let d = area.outside_by(p);
        if d > lim.buffer_m + 1e-6 {
            outside.push((i, d));
        }
    }
    for (i, w) in pts.windows(2).enumerate() {
        let len = geom::dist(w[0], w[1]);
        let k = (len / 2.0).ceil().max(1.0) as usize;
        // A transit leg between two pieces of the parcel (straight, at
        // mission height, no photo or recording on it) is allowed, but said below.
        if m.transit.contains(&i) {
            continue;
        }
        let mut leg_out = false;
        for j in 1..k {
            let t = j as f64 / k as f64;
            let p = (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t);
            let d = area.outside_by(p);
            if d > lim.buffer_m + 1e-6 {
                leg_out = true;
                worst_line = worst_line.max(d);
            }
        }
        if leg_out && !outside.iter().any(|&(a, _)| a == i || a == i + 1) {
            lines_out += 1;
        }
    }
    if !outside.is_empty() || lines_out > 0 {
        let worst = outside.iter().map(|&(_, d)| d).fold(worst_line, f64::max);
        let msg = format!(
            "{} waypoint(s) and {} leg(s) leave the parcel by more than {:.0} m (worst {:.0} m / {:.0} ft). The drone would fly over land that is not the client's.",
            outside.len(),
            lines_out,
            lim.buffer_m,
            worst,
            worst / FT
        );
        if lim.allow_outside {
            r.warns.push(format!("{msg} (allowed by --allow-outside)"));
        } else {
            r.blocks.push(format!("{msg} Use --allow-outside only with the neighbours' permission."));
        }
    }
    if transit_out > 0 {
        r.warns.push(format!("{}. The drone crosses it at mission height on the way to the next piece of the parcel and takes no photos there.", transit_note(transit_out)));
    }

    // Speed.
    let (vmin, vmax) = m.wps.iter().map(|w| w.speed).fold((f64::MAX, f64::MIN), |(a, b), s| (a.min(s), b.max(s)));
    if vmin < FLY_MIN_SPEED || vmax > FLY_MAX_SPEED {
        r.hard.push(format!("Speed must be between {FLY_MIN_SPEED} and {FLY_MAX_SPEED} m/s ({:.1} to {:.0} mph) for DJI Fly.", FLY_MIN_SPEED / MPH, FLY_MAX_SPEED / MPH));
    } else if vmax > SAFE_MAX_SPEED + 1e-6 {
        r.blocks.push(format!("Speed {:.0} mph is faster than the {:.0} mph this tool allows for camera work with no obstacle avoidance.", vmax / MPH, SAFE_MAX_SPEED / MPH));
    }

    // Battery.
    let e = estimate(m, area);
    let budget = lim.battery_min * 60.0 * 0.6;
    if e.total_s > budget {
        r.blocks.push(format!(
            "Estimated {:.0} min including the trip out and back is more than 60 % of the {:.0} min of battery you trust ({:.0} min). Split it up or fly slower routes.",
            e.total_s / 60.0,
            lim.battery_min,
            budget / 60.0
        ));
    }

    // Always-on warnings.
    r.warns.push("DJI Fly waypoint flights have NO obstacle-avoidance guarantee: the drone may not steer around trees, poles or wires on this route. Walk or scan the site, set Obstacle Avoidance to Bypass or Brake, and keep your hand on the sticks.".into());
    r.warns.push("Heights are above the take-off point, not above the ground. Take off from the middle of the parcel and the highest nearby spot; where the ground rises, the drone gets closer to it.".into());
    let far = pts.iter().map(|&p| geom::dist(area.centroid, p)).fold(0.0, f64::max);
    if far > VLOS_WARN_M {
        r.warns.push(format!("A point is {:.0} m ({:.2} mi) from the parcel centre. Part 107 needs you to see the drone the whole time.", far, far / 1609.34));
    }
    r.warns.push("Check airspace and TFRs before flying (LAANC authorization near controlled airspace, Fort Huachuca restrictions). This tool does not check them.".into());
    if finish_is_hover && m.wps.iter().any(|w| w.action == Some(Action::StopRecord)) {
        r.warns.push("The finish action is Hover: the drone waits at the last point until you take over. Use --finish rth once you trust the route.".into());
    }
    r
}

#[cfg(test)]
mod tests {
    use super::super::geom::tests::rect_rings;
    use super::super::plan::{self, Kind, Params};
    use super::*;

    fn setup(alt_ft: f64, speed_mph: f64) -> (Area, Mission) {
        let a = Area::new(&rect_rings()).unwrap();
        let pr = Params {
            alt_m: alt_ft * FT,
            speed_ms: speed_mph * MPH,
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

    fn lim() -> Limits {
        Limits { buffer_m: 0.0, allow_outside: false, battery_min: 25.0 }
    }

    #[test]
    fn a_normal_orbit_passes_with_only_warnings() {
        let (a, m) = setup(200.0, 8.0);
        let r = check(&m, &a, &lim(), true);
        assert!(r.hard.is_empty() && r.blocks.is_empty(), "{:?}", r);
        assert!(r.warns.iter().any(|w| w.contains("NO obstacle-avoidance guarantee")));
    }

    #[test]
    fn refuses_over_400_ft() {
        let (a, m) = setup(401.0, 8.0);
        let r = check(&m, &a, &lim(), true);
        assert!(r.blocks.iter().any(|b| b.contains("400 ft")), "{:?}", r.blocks);
        let (a, m) = setup(400.0, 8.0);
        assert!(check(&m, &a, &lim(), true).blocks.iter().all(|b| !b.contains("400 ft")), "exactly 400 ft is allowed");
    }

    #[test]
    fn refuses_too_low() {
        let (a, m) = setup(5.0, 8.0);
        assert!(check(&m, &a, &lim(), true).blocks.iter().any(|b| b.contains("too close to the ground")));
    }

    #[test]
    fn warns_under_60_ft() {
        let low = |ft: f64| {
            let (a, m) = setup(ft, 8.0);
            let r = check(&m, &a, &lim(), true);
            r.warns.iter().any(|w| w.contains("power lines"))
        };
        assert!(low(10.0) && low(59.0), "10 and 59 ft get the trees-and-wires warning");
        assert!(!low(60.0) && !low(200.0));
        let (a, m) = setup(10.0, 8.0);
        assert!(check(&m, &a, &lim(), true).blocks.iter().all(|b| !b.contains("too close")), "10 ft itself is a warning, not a refusal");
    }

    #[test]
    fn refuses_points_outside_the_parcel_unless_allowed() {
        let (a, mut m) = setup(200.0, 8.0);
        m.wps[5].lat += 0.01; // a kilometre north
        let r = check(&m, &a, &lim(), true);
        assert!(r.blocks.iter().any(|b| b.contains("leave the parcel")), "{:?}", r.blocks);
        let allowed = Limits { allow_outside: true, ..lim() };
        let r = check(&m, &a, &allowed, true);
        assert!(r.blocks.iter().all(|b| !b.contains("leave the parcel")));
        assert!(r.warns.iter().any(|w| w.contains("--allow-outside")));
        let roomy = Limits { buffer_m: 5_000.0, ..lim() };
        assert!(check(&m, &a, &roomy, true).blocks.iter().all(|b| !b.contains("leave the parcel")), "a big enough buffer accepts it");
    }

    #[test]
    fn catches_a_leg_that_cuts_outside_a_concave_parcel() {
        let a = Area::new(&super::super::geom::tests::l_rings()).unwrap();
        let frame = crate::naming::Proj::new(31.91, -110.01); // the frame l_rings() is drawn in
        let (_, mut m) = setup(200.0, 8.0);
        let at = |x: f64, y: f64| {
            let (lon, lat) = frame.lonlat(x, y);
            let mut w = m.wps[0].clone();
            (w.lon, w.lat) = (lon, lat);
            w
        };
        let (w1, w2) = (at(150.0, 40.0), at(40.0, 150.0)); // one in each arm of the L
        m.wps = vec![w1, w2];
        assert!(m.wps.iter().all(|w| a.inside(a.xy(w.lat, w.lon))), "both ends are inside");
        let r = check(&m, &a, &lim(), true);
        assert!(r.blocks.iter().any(|b| b.contains("1 leg(s)")), "the leg across the notch is caught: {:?}", r.blocks);
    }

    #[test]
    fn refuses_fast_and_impossible_speeds() {
        let (a, m) = setup(200.0, 30.0);
        assert!(check(&m, &a, &lim(), true).blocks.iter().any(|b| b.contains("mph")));
        let (a, m) = setup(200.0, 40.0); // 17.9 m/s, past what DJI Fly accepts
        assert!(!check(&m, &a, &lim(), true).hard.is_empty());
        let (a, m) = setup(200.0, 0.0);
        assert!(!check(&m, &a, &lim(), true).hard.is_empty());
    }

    #[test]
    fn refuses_a_mission_longer_than_the_battery_allows() {
        let (a, m) = setup(200.0, 1.0); // 1 mph: a very long time
        let r = check(&m, &a, &lim(), true);
        assert!(r.blocks.iter().any(|b| b.contains("battery")), "{:?}", r.blocks);
        let e = estimate(&m, &a);
        assert!(e.total_s > e.route_s, "transit and margin are added");
    }

    #[test]
    fn hard_limits_cannot_be_ignored() {
        let (a, mut m) = setup(200.0, 8.0);
        m.wps[2].heading = f64::NAN;
        assert!(!check(&m, &a, &lim(), true).hard.is_empty());
        let (a, mut m) = setup(200.0, 8.0);
        m.wps.truncate(1);
        assert!(!check(&m, &a, &lim(), true).hard.is_empty());
        let (a, m) = setup(200.0, 8.0);
        let mut big = m.clone();
        while big.wps.len() <= MAX_WAYPOINTS {
            big.wps.push(m.wps[0].clone());
        }
        assert!(check(&big, &a, &lim(), true).hard.iter().any(|h| h.contains("200")));
    }
}
