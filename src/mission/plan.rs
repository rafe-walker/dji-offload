//! Turn a parcel, a target and a kind of shot into waypoints.
//!
//! Heights are metres above the take-off point (DJI's `relativeToStartPoint`):
//! over flat ground that equals height above ground. The target is assumed to
//! sit at take-off height, which is what the camera pitch is worked out from.

use clap::ValueEnum;

use super::geom::{self, Area, P};

pub const FT: f64 = 0.3048;
pub const MPH: f64 = 0.447_04;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// A circle around the target, camera always on it.
    Orbit,
    /// Around the edge of the parcel, camera looking in.
    Perimeter,
    /// Lawnmower passes straight down: a photo at every point.
    Grid,
    /// Start low behind a point, rise and push in toward the target.
    Reveal,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Orbit => "orbit",
            Kind::Perimeter => "perimeter",
            Kind::Grid => "grid",
            Kind::Reveal => "reveal",
        }
    }
}

/// The one thing DJI Fly will do at a waypoint (it ignores a second one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    TakePhoto,
    StartRecord,
    StopRecord,
}

impl Action {
    pub fn func(self) -> &'static str {
        match self {
            Action::TakePhoto => "takePhoto",
            Action::StartRecord => "startRecord",
            Action::StopRecord => "stopRecord",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Wp {
    pub lat: f64,
    pub lon: f64,
    /// Metres above take-off.
    pub alt_m: f64,
    /// Compass heading, degrees clockwise from true north, 0..360.
    pub heading: f64,
    /// Gimbal pitch, degrees: 0 level, -90 straight down.
    pub pitch: f64,
    /// Metres per second.
    pub speed: f64,
    pub action: Option<Action>,
}

#[derive(Debug, Clone)]
pub struct Mission {
    pub kind: Kind,
    pub wps: Vec<Wp>,
    /// What the camera is aimed at, (lat, lon).
    pub target: (f64, f64),
    /// Fly smoothly through the points (video) instead of stopping at each (stills).
    pub smooth: bool,
}

/// Everything the planners need; units are SI here, the CLI converts.
#[derive(Debug, Clone)]
pub struct Params {
    pub alt_m: f64,
    pub speed_ms: f64,
    pub target: P,
    pub radius_m: Option<f64>,
    pub points: usize,
    pub from_bearing: Option<f64>,
    /// Perimeter: metres outside the boundary (negative = inside).
    pub offset_m: f64,
    pub front_overlap: f64,
    pub side_overlap: f64,
    pub grid_angle: Option<f64>,
    pub record: bool,
}

/// Wide camera, 3:2 sensor, about 24 mm equivalent: ground footprint per metre of height.
const FOOT_ACROSS: f64 = 1.5;
const FOOT_ALONG: f64 = 1.0;
/// Low start of a reveal.
const REVEAL_LOW_M: f64 = 25.0 * FT;

fn pitch_at(alt: f64, horizontal: f64, lo: f64, hi: f64) -> f64 {
    (-(alt.atan2(horizontal.max(0.5))).to_degrees()).clamp(lo, hi)
}

fn make(area: &Area, p: P, alt: f64, aim: P, speed: f64, lo: f64, hi: f64) -> Wp {
    let (lon, lat) = area.lonlat(p);
    Wp {
        lat,
        lon,
        alt_m: alt,
        heading: geom::bearing(p, aim),
        pitch: pitch_at(alt, geom::dist(p, aim), lo, hi),
        speed,
        action: None,
    }
}

fn record_ends(wps: &mut [Wp], record: bool) {
    if record && wps.len() >= 2 {
        wps[0].action = Some(Action::StartRecord);
        let n = wps.len();
        wps[n - 1].action = Some(Action::StopRecord);
    }
}

pub fn build(kind: Kind, area: &Area, pr: &Params) -> Mission {
    let t = pr.target;
    let (tlon, tlat) = area.lonlat(t);
    let mut wps = Vec::new();
    let mut smooth = true;
    match kind {
        Kind::Orbit => {
            let d_edge = if area.inside(t) {
                area.dist_to_boundary(t)
            } else {
                0.0
            };
            let n = pr.points.clamp(8, 120);
            let start = pr.from_bearing.unwrap_or(180.0);
            let mut r = pr.radius_m.unwrap_or((0.8 * d_edge).clamp(15.0, 80.0));
            if pr.radius_m.is_none() {
                // Shrink until the whole circle is over the parcel (or we hit the floor).
                while r > 15.0
                    && geom::circle_points(t, r, n, start, true)
                        .iter()
                        .any(|&p| !area.inside(p))
                {
                    r *= 0.93;
                }
                r = r.max(15.0);
            }
            let mut pts = geom::circle_points(t, r, n, start, true);
            pts.push(pts[0]); // close the circle
            wps = pts
                .into_iter()
                .map(|p| make(area, p, pr.alt_m, t, pr.speed_ms, -90.0, -5.0))
                .collect();
            record_ends(&mut wps, pr.record);
        }
        Kind::Reveal => {
            let bearing = pr.from_bearing.unwrap_or_else(|| {
                (0..16)
                    .map(|k| f64::from(k) * 22.5)
                    .max_by(|a, b| {
                        geom::ray_inside(area, t, *a, 200.0)
                            .total_cmp(&geom::ray_inside(area, t, *b, 200.0))
                    })
                    .unwrap_or(180.0)
            });
            let room = geom::ray_inside(area, t, bearing, 200.0);
            let d0 = (room * 0.9).clamp(20.0, 100.0);
            let d1 = (d0 * 0.4).clamp(15.0, 35.0).min(d0 - 5.0);
            let a0 = REVEAL_LOW_M.min(pr.alt_m);
            let n = 8;
            let (sb, cb) = bearing.to_radians().sin_cos();
            for i in 0..n {
                let f = i as f64 / (n - 1) as f64;
                let d = d0 + (d1 - d0) * f;
                let alt = a0 + (pr.alt_m - a0) * f * f; // stay low, then climb
                wps.push(make(
                    area,
                    (t.0 + d * sb, t.1 + d * cb),
                    alt,
                    t,
                    pr.speed_ms,
                    -90.0,
                    -3.0,
                ));
            }
            record_ends(&mut wps, pr.record);
        }
        Kind::Perimeter => {
            let ring = geom::offset_polygon(&area.outer, pr.offset_m);
            let mut closed = ring.clone();
            closed.push(ring[0]);
            let pts = geom::densify(&closed, 50.0);
            wps = pts
                .into_iter()
                .map(|p| make(area, p, pr.alt_m, t, pr.speed_ms, -75.0, -10.0))
                .collect();
            record_ends(&mut wps, pr.record);
        }
        Kind::Grid => {
            smooth = false;
            let across = FOOT_ACROSS * pr.alt_m;
            let along = FOOT_ALONG * pr.alt_m;
            let line_gap = (across * (1.0 - pr.side_overlap / 100.0)).max(2.0);
            let step = (along * (1.0 - pr.front_overlap / 100.0)).max(2.0);
            let angle = pr.grid_angle.unwrap_or_else(|| geom::best_grid_angle(area));
            for (pts, heading) in geom::lawnmower(area, angle, line_gap, step, 1.5) {
                for p in pts {
                    let (lon, lat) = area.lonlat(p);
                    wps.push(Wp {
                        lat,
                        lon,
                        alt_m: pr.alt_m,
                        heading,
                        pitch: -90.0,
                        speed: pr.speed_ms,
                        action: Some(Action::TakePhoto),
                    });
                }
            }
        }
    }
    Mission {
        kind,
        wps,
        target: (tlat, tlon),
        smooth,
    }
}

#[cfg(test)]
/// Footprint of one photo at `alt_m`: (across the line of flight, along it), metres.
pub fn footprint(alt_m: f64) -> (f64, f64) {
    (FOOT_ACROSS * alt_m, FOOT_ALONG * alt_m)
}

#[cfg(test)]
mod tests {
    use super::super::geom::tests::{l_rings, rect_rings};
    use super::*;

    fn params(area: &Area) -> Params {
        Params {
            alt_m: 60.96,
            speed_ms: 4.0,
            target: area.centroid,
            radius_m: None,
            points: 24,
            from_bearing: None,
            offset_m: -8.0,
            front_overlap: 75.0,
            side_overlap: 65.0,
            grid_angle: None,
            record: true,
        }
    }

    fn local(a: &Area, w: &Wp) -> P {
        a.xy(w.lat, w.lon)
    }

    #[test]
    fn orbit_points_sit_on_one_circle_aimed_at_the_target() {
        let a = Area::new(&rect_rings()).unwrap();
        let m = build(Kind::Orbit, &a, &params(&a));
        assert_eq!(m.wps.len(), 25, "24 points plus the closing point");
        let t = a.centroid;
        let r0 = geom::dist(local(&a, &m.wps[0]), t);
        assert!(r0 >= 15.0);
        for w in &m.wps {
            let p = local(&a, w);
            assert!((geom::dist(p, t) - r0).abs() < 0.01, "one radius");
            assert!(a.inside(p), "inside the parcel");
            let back = (geom::bearing(p, t) - w.heading).abs();
            assert!(
                back < 0.01 || (back - 360.0).abs() < 0.01,
                "heading points at the target"
            );
            let want = -(w.alt_m / r0).atan().to_degrees();
            assert!(
                (w.pitch - want).abs() < 0.1 || w.pitch == -90.0,
                "pitch {} want {want}",
                w.pitch
            );
            assert!(w.alt_m == 60.96 && w.speed == 4.0);
        }
        assert_eq!(m.wps[0].action, Some(Action::StartRecord));
        assert_eq!(m.wps[24].action, Some(Action::StopRecord));
        assert!(
            m.wps[1..24].iter().all(|w| w.action.is_none()),
            "one action per waypoint at most, and none mid-orbit"
        );
        assert_eq!(m.wps[0].lat, m.wps[24].lat);
    }

    #[test]
    fn orbit_radius_follows_a_user_value() {
        let a = Area::new(&rect_rings()).unwrap();
        let mut p = params(&a);
        p.radius_m = Some(30.0);
        let m = build(Kind::Orbit, &a, &p);
        assert!((geom::dist(local(&a, &m.wps[3]), a.centroid) - 30.0).abs() < 0.01);
    }

    #[test]
    fn perimeter_hugs_the_boundary_inside_and_looks_in() {
        let a = Area::new(&rect_rings()).unwrap();
        let m = build(Kind::Perimeter, &a, &params(&a));
        assert!(m.wps.len() >= 10);
        for w in &m.wps {
            let p = local(&a, w);
            assert!(a.inside(p));
            assert!(
                (a.dist_to_boundary(p) - 8.0).abs() < 0.05,
                "8 m in from the boundary"
            );
            let back = (geom::bearing(p, a.centroid) - w.heading).abs();
            assert!(back < 0.01 || (back - 360.0).abs() < 0.01);
        }
        let (first, last) = (&m.wps[0], &m.wps[m.wps.len() - 1]);
        assert_eq!(
            (first.lat, first.lon),
            (last.lat, last.lon),
            "the loop closes"
        );
        let ring: Vec<P> = m.wps.iter().map(|w| local(&a, w)).collect();
        assert!(
            ring.windows(2).all(|w| geom::dist(w[0], w[1]) <= 50.001),
            "no gap over 50 m"
        );
    }

    #[test]
    fn perimeter_outside_offset_leaves_the_parcel() {
        let a = Area::new(&rect_rings()).unwrap();
        let mut p = params(&a);
        p.offset_m = 10.0;
        let m = build(Kind::Perimeter, &a, &p);
        assert!(m.wps.iter().all(|w| !a.inside(local(&a, w))));
    }

    #[test]
    fn grid_covers_the_parcel_with_overlap() {
        for rings in [rect_rings(), l_rings()] {
            let a = Area::new(&rings).unwrap();
            let m = build(Kind::Grid, &a, &params(&a));
            assert!(
                m.wps.len() > 6 && m.wps.len() <= 200,
                "{} points",
                m.wps.len()
            );
            assert!(!m.smooth);
            let pts: Vec<(P, f64)> = m.wps.iter().map(|w| (local(&a, w), w.heading)).collect();
            assert!(pts.iter().all(|(p, _)| a.inside(*p)));
            assert!(
                m.wps
                    .iter()
                    .all(|w| w.pitch == -90.0 && w.action == Some(Action::TakePhoto))
            );
            // Every interior sample point falls inside some photo footprint.
            let (across, along) = footprint(60.96);
            let mut uncovered = 0;
            let mut tested = 0;
            let (x0, x1, y0, y1) = a
                .rings
                .iter()
                .flatten()
                .fold((f64::MAX, f64::MIN, f64::MAX, f64::MIN), |b, &(x, y)| {
                    (b.0.min(x), b.1.max(x), b.2.min(y), b.3.max(y))
                });
            let mut x = x0;
            while x < x1 {
                let mut y = y0;
                while y < y1 {
                    let s = (x, y);
                    if a.inside(s) {
                        tested += 1;
                        let covered = pts.iter().any(|&(p, h)| {
                            let hr = h.to_radians();
                            let (dx, dy) = (s.0 - p.0, s.1 - p.1);
                            let along_d = dx * hr.sin() + dy * hr.cos();
                            let across_d = -dx * hr.cos() + dy * hr.sin();
                            across_d.abs() <= across / 2.0 && along_d.abs() <= along / 2.0
                        });
                        if !covered {
                            uncovered += 1;
                        }
                    }
                    y += 7.0;
                }
                x += 7.0;
            }
            assert!(tested > 50);
            assert_eq!(
                uncovered, 0,
                "{uncovered} of {tested} sample points not in any photo"
            );
        }
    }

    #[test]
    fn grid_overlap_settings_change_the_spacing() {
        let a = Area::new(&rect_rings()).unwrap();
        let tight = build(Kind::Grid, &a, &params(&a)).wps.len();
        let mut p = params(&a);
        p.front_overlap = 50.0;
        p.side_overlap = 40.0;
        let loose = build(Kind::Grid, &a, &p).wps.len();
        assert!(
            loose < tight,
            "less overlap, fewer photos ({loose} vs {tight})"
        );
    }

    #[test]
    fn reveal_starts_low_far_back_and_ends_high_and_close() {
        let a = Area::new(&rect_rings()).unwrap();
        let mut p = params(&a);
        p.from_bearing = Some(270.0);
        let m = build(Kind::Reveal, &a, &p);
        assert_eq!(m.wps.len(), 8);
        let t = a.centroid;
        let (first, last) = (&m.wps[0], &m.wps[7]);
        assert!((first.alt_m - 25.0 * FT).abs() < 1e-9);
        assert!((last.alt_m - 60.96).abs() < 1e-9);
        assert!(geom::dist(local(&a, first), t) > geom::dist(local(&a, last), t) + 20.0);
        assert!(
            (geom::bearing(t, local(&a, first)) - 270.0).abs() < 0.01,
            "start is west of the target"
        );
        assert!(
            m.wps.windows(2).all(|w| w[1].alt_m >= w[0].alt_m),
            "always rising"
        );
        assert!(
            first.pitch > last.pitch,
            "the camera tilts down as it rises"
        );
        assert!(m.wps.iter().all(|w| a.inside(local(&a, w))));
    }
}
