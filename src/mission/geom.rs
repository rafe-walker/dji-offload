//! Flat-earth geometry for mission planning. Everything works in local
//! metres (x east, y north) around the parcel, via the same projection the
//! rest of the tool uses; at parcel scale the error is far below a metre.

use crate::geo::Ring;
use crate::naming::Proj;

pub type P = (f64, f64);

pub fn dist(a: P, b: P) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// Compass bearing in degrees (0 = north, clockwise) from `a` to `b`.
pub fn bearing(a: P, b: P) -> f64 {
    (b.0 - a.0).atan2(b.1 - a.1).to_degrees().rem_euclid(360.0)
}

/// Signed area (positive = counter-clockwise).
pub fn signed_area(poly: &[P]) -> f64 {
    let n = poly.len();
    (0..n).map(|i| poly[i].0 * poly[(i + 1) % n].1 - poly[(i + 1) % n].0 * poly[i].1).sum::<f64>() / 2.0
}

pub fn centroid(poly: &[P]) -> P {
    let a = signed_area(poly);
    let n = poly.len();
    if a.abs() < 1e-9 {
        let k = n.max(1) as f64;
        return (poly.iter().map(|p| p.0).sum::<f64>() / k, poly.iter().map(|p| p.1).sum::<f64>() / k);
    }
    let (mut cx, mut cy) = (0.0, 0.0);
    for i in 0..n {
        let (p, q) = (poly[i], poly[(i + 1) % n]);
        let f = p.0 * q.1 - q.0 * p.1;
        cx += (p.0 + q.0) * f;
        cy += (p.1 + q.1) * f;
    }
    (cx / (6.0 * a), cy / (6.0 * a))
}

fn seg_dist(p: P, a: P, b: P) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) };
    dist(p, (a.0 + t * dx, a.1 + t * dy))
}

/// The parcel, projected to local metres.
pub struct Area {
    pub proj: Proj,
    /// Every ring (holes and multi-part parcels are kept for the inside test).
    pub rings: Vec<Vec<P>>,
    /// The largest ring, counter-clockwise: what perimeter flights follow.
    pub outer: Vec<P>,
    pub centroid: P,
    /// Area of the outer ring, square metres.
    /// (Sizes shown to people use [`Area::land_m2`], which counts every piece.)
    #[cfg_attr(not(test), allow(dead_code))]
    pub area_m2: f64,
}

impl Area {
    /// From lon/lat rings. `None` with no usable ring (fewer than 3 distinct points).
    pub fn new(rings: &[Ring]) -> Option<Area> {
        let usable: Vec<&Ring> = rings
            .iter()
            .filter(|r| r.len() >= 3 && r.iter().all(|&(x, y)| x.is_finite() && y.is_finite()))
            .collect();
        let pts: Vec<(f64, f64)> = usable.iter().flat_map(|r| r.iter().copied()).collect();
        if pts.is_empty() {
            return None;
        }
        let n = pts.len() as f64;
        let proj = Proj::new(pts.iter().map(|p| p.1).sum::<f64>() / n, pts.iter().map(|p| p.0).sum::<f64>() / n);
        let mut local: Vec<Vec<P>> = Vec::new();
        for r in usable {
            let mut v: Vec<P> = r.iter().map(|&(lon, lat)| proj.xy(lon, lat)).collect();
            if v.len() > 1 && dist(v[0], v[v.len() - 1]) < 1e-6 {
                v.pop();
            }
            if v.len() >= 3 && signed_area(&v).abs() > 1.0 {
                local.push(v);
            }
        }
        let mut outer = local.iter().max_by(|a, b| signed_area(a).abs().total_cmp(&signed_area(b).abs()))?.clone();
        if signed_area(&outer) < 0.0 {
            outer.reverse();
        }
        Some(Area { proj, centroid: centroid(&outer), area_m2: signed_area(&outer), outer, rings: local })
    }

    /// Land area of every piece, holes taken out, square metres. (`area_m2`
    /// is the largest piece only, which a two-piece parcel under-reports.)
    pub fn land_m2(&self) -> f64 {
        self.rings
            .iter()
            .enumerate()
            .map(|(i, r)| {
                // a ring inside an odd number of other rings is a hole
                let around = self.rings.iter().enumerate().filter(|(j, o)| *j != i && crate::geo::contains(std::slice::from_ref(*o), r[0].0, r[0].1)).count();
                let a = signed_area(r).abs();
                if around % 2 == 1 { -a } else { a }
            })
            .sum::<f64>()
            .max(0.0)
    }

    pub fn inside(&self, p: P) -> bool {
        crate::geo::contains(&self.rings, p.0, p.1)
    }

    /// Distance from `p` to the nearest boundary edge, metres.
    pub fn dist_to_boundary(&self, p: P) -> f64 {
        let mut best = f64::MAX;
        for r in &self.rings {
            for i in 0..r.len() {
                best = best.min(seg_dist(p, r[i], r[(i + 1) % r.len()]));
            }
        }
        best
    }

    /// Metres outside the parcel (0 when inside).
    pub fn outside_by(&self, p: P) -> f64 {
        if self.inside(p) { 0.0 } else { self.dist_to_boundary(p) }
    }

    pub fn lonlat(&self, p: P) -> (f64, f64) {
        self.proj.lonlat(p.0, p.1)
    }

    pub fn xy(&self, lat: f64, lon: f64) -> P {
        self.proj.xy(lon, lat)
    }
}

/// Move every edge of a counter-clockwise polygon sideways by `d` metres
/// (positive = outward, negative = inward), joining corners with a mitre
/// (limited to 3x so sharp corners do not shoot off).
pub fn offset_polygon(poly: &[P], d: f64) -> Vec<P> {
    let n = poly.len();
    let normal = |a: P, b: P| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let l = (dx * dx + dy * dy).sqrt().max(1e-12);
        (dy / l, -dx / l) // outward for counter-clockwise rings
    };
    (0..n)
        .map(|i| {
            let (prev, cur, next) = (poly[(i + n - 1) % n], poly[i], poly[(i + 1) % n]);
            let (n1, n2) = (normal(prev, cur), normal(cur, next));
            let dotp = n1.0 * n2.0 + n1.1 * n2.1;
            let k = (1.0 / (1.0 + dotp).max(1e-6)).min(3.0);
            (cur.0 + (n1.0 + n2.0) * k * d, cur.1 + (n1.1 + n2.1) * k * d)
        })
        .collect()
}

/// `n` points on a circle of radius `r` around `c`, the first at compass
/// bearing `start_deg` from the centre, going clockwise (seen from above)
/// or counter-clockwise.
pub fn circle_points(c: P, r: f64, n: usize, start_deg: f64, clockwise: bool) -> Vec<P> {
    (0..n)
        .map(|i| {
            let step = 360.0 * i as f64 / n as f64;
            let b = (start_deg + if clockwise { step } else { -step }).to_radians();
            (c.0 + r * b.sin(), c.1 + r * b.cos())
        })
        .collect()
}

/// Insert points so no step is longer than `max_step`.
pub fn densify(path: &[P], max_step: f64) -> Vec<P> {
    let mut out = Vec::new();
    for w in path.windows(2) {
        let d = dist(w[0], w[1]);
        let k = (d / max_step).ceil().max(1.0) as usize;
        for j in 0..k {
            let t = j as f64 / k as f64;
            out.push((w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t));
        }
    }
    if let Some(&last) = path.last() {
        out.push(last);
    }
    out
}

/// How far a ray from `from` along compass `bearing_deg` stays inside the parcel, metres.
pub fn ray_inside(area: &Area, from: P, bearing_deg: f64, max: f64) -> f64 {
    let b = bearing_deg.to_radians();
    let mut d = 0.0;
    while d < max {
        let p = (from.0 + (d + 2.0) * b.sin(), from.1 + (d + 2.0) * b.cos());
        if !area.inside(p) {
            break;
        }
        d += 2.0;
    }
    d
}

fn unit(angle_deg: f64) -> (P, P) {
    let a = angle_deg.to_radians();
    let u = (a.sin(), a.cos()); // along the lines
    (u, (-u.1, u.0)) // across (to the left)
}

fn across_extent(area: &Area, angle_deg: f64) -> f64 {
    let (_, v) = unit(angle_deg);
    let t: Vec<f64> = area.outer.iter().map(|p| p.0 * v.0 + p.1 * v.1).collect();
    t.iter().cloned().fold(f64::MIN, f64::max) - t.iter().cloned().fold(f64::MAX, f64::min)
}

/// The line direction (compass degrees, 0..180) that needs the fewest passes.
pub fn best_grid_angle(area: &Area) -> f64 {
    (0..12)
        .map(|k| f64::from(k) * 15.0)
        .min_by(|a, b| across_extent(area, *a).total_cmp(&across_extent(area, *b)))
        .unwrap_or(0.0)
}

/// Lawnmower passes over the parcel: parallel lines `line_gap` apart along
/// compass direction `angle_deg`, a point every `step` metres, ends pulled
/// `inset` metres in from the boundary. Alternate passes run in opposite
/// directions. Each pass is returned with its direction of travel (compass degrees).
pub fn lawnmower(area: &Area, angle_deg: f64, line_gap: f64, step: f64, inset: f64) -> Vec<(Vec<P>, f64)> {
    let (u, v) = unit(angle_deg);
    let to_st = |p: P| (p.0 * u.0 + p.1 * u.1, p.0 * v.0 + p.1 * v.1);
    let from_st = |s: f64, t: f64| (s * u.0 + t * v.0, s * u.1 + t * v.1);
    let rings: Vec<Vec<P>> = area.rings.iter().map(|r| r.iter().map(|&p| to_st(p)).collect()).collect();
    let (t0, t1) = rings.iter().flatten().fold((f64::MAX, f64::MIN), |(a, b), &(_, t)| (a.min(t), b.max(t)));
    let mut ts = Vec::new();
    let mut t = t0 + line_gap / 2.0;
    while t < t1 {
        ts.push(t);
        t += line_gap;
    }
    if ts.is_empty() {
        ts.push((t0 + t1) / 2.0);
    }
    let mut out: Vec<(Vec<P>, f64)> = Vec::new();
    let mut forward = true;
    for t in ts {
        let mut hits: Vec<f64> = Vec::new();
        for r in &rings {
            for i in 0..r.len() {
                let (a, b) = (r[i], r[(i + 1) % r.len()]);
                if (a.1 > t) != (b.1 > t) {
                    hits.push(a.0 + (t - a.1) / (b.1 - a.1) * (b.0 - a.0));
                }
            }
        }
        hits.sort_by(f64::total_cmp);
        for k in 0..hits.len() / 2 {
            let pair = [hits[2 * k], hits[2 * k + 1]];
            let (mut sa, mut sb) = (pair[0] + inset, pair[1] - inset);
            if sb < sa {
                if pair[1] - pair[0] < 1.0 {
                    continue; // a sliver
                }
                let mid = (pair[0] + pair[1]) / 2.0;
                (sa, sb) = (mid, mid);
            }
            let k = ((sb - sa) / step).ceil().max(1.0) as usize;
            let mut pts: Vec<P> = if sb > sa {
                (0..=k).map(|j| from_st(sa + (sb - sa) * j as f64 / k as f64, t)).collect()
            } else {
                vec![from_st(sa, t)]
            };
            let mut heading = angle_deg;
            if !forward {
                pts.reverse();
                heading = (angle_deg + 180.0).rem_euclid(360.0);
            }
            forward = !forward;
            out.push((pts, heading));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fictional 200 m x 120 m parcel near 31.91, -110.01.
    pub fn rect_rings() -> Vec<Ring> {
        let p = Proj::new(31.91, -110.01);
        let pts = [(-100.0, -60.0), (100.0, -60.0), (100.0, 60.0), (-100.0, 60.0), (-100.0, -60.0)];
        vec![pts.iter().map(|&(x, y)| p.lonlat(x, y)).collect()]
    }

    /// An L-shaped fictional parcel.
    pub fn l_rings() -> Vec<Ring> {
        let p = Proj::new(31.91, -110.01);
        let pts = [(0.0, 0.0), (200.0, 0.0), (200.0, 80.0), (80.0, 80.0), (80.0, 200.0), (0.0, 200.0), (0.0, 0.0)];
        vec![pts.iter().map(|&(x, y)| p.lonlat(x, y)).collect()]
    }

    #[test]
    fn land_area_counts_every_piece_and_takes_out_holes() {
        let p = Proj::new(31.91, -110.01);
        let ring = |pts: &[(f64, f64)]| -> Ring { pts.iter().map(|&(x, y)| p.lonlat(x, y)).collect() };
        // two pieces: 200 x 120 (24 000 m²) and 100 x 60 (6 000 m²) apart from it
        let two = vec![rect_rings()[0].clone(), ring(&[(300.0, 0.0), (400.0, 0.0), (400.0, 60.0), (300.0, 60.0), (300.0, 0.0)])];
        let a = Area::new(&two).unwrap();
        assert!((a.area_m2 - 24_000.0).abs() < 50.0, "the largest piece alone: {}", a.area_m2);
        assert!((a.land_m2() - 30_000.0).abs() < 80.0, "both pieces: {}", a.land_m2());
        // a 20 x 20 hole in the big piece
        let holed = vec![rect_rings()[0].clone(), ring(&[(-10.0, -10.0), (10.0, -10.0), (10.0, 10.0), (-10.0, 10.0), (-10.0, -10.0)])];
        assert!((Area::new(&holed).unwrap().land_m2() - 23_600.0).abs() < 50.0);
    }

    #[test]
    fn area_centroid_and_orientation() {
        let a = Area::new(&rect_rings()).unwrap();
        assert!((a.area_m2 - 24_000.0).abs() < 50.0, "{}", a.area_m2);
        let ll = a.lonlat(a.centroid);
        assert!((ll.1 - 31.91).abs() < 1e-4 && (ll.0 + 110.01).abs() < 1e-4);
        let mut cw = rect_rings();
        cw[0].reverse();
        assert!(Area::new(&cw).unwrap().area_m2 > 0.0, "outer ring is normalised to counter-clockwise");
        assert!(Area::new(&[vec![(1.0, 1.0), (2.0, 2.0)]]).is_none());
    }

    #[test]
    fn circle_points_are_on_the_circle_and_start_at_the_bearing() {
        let c = (10.0, -5.0);
        let pts = circle_points(c, 40.0, 24, 180.0, true);
        assert_eq!(pts.len(), 24);
        assert!(pts.iter().all(|&p| (dist(p, c) - 40.0).abs() < 1e-9));
        assert!((bearing(c, pts[0]) - 180.0).abs() < 1e-6, "first point is due south of the centre");
        assert!((bearing(c, pts[6]) - 270.0).abs() < 1e-6, "clockwise from south goes west");
        let ccw = circle_points(c, 40.0, 24, 180.0, false);
        assert!((bearing(c, ccw[6]) - 90.0).abs() < 1e-6);
    }

    #[test]
    fn offset_polygon_moves_edges_by_the_distance() {
        let sq = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)];
        let out = offset_polygon(&sq, 10.0);
        assert!((signed_area(&out) - 120.0 * 120.0).abs() < 1.0);
        let inn = offset_polygon(&sq, -10.0);
        assert!((signed_area(&inn) - 80.0 * 80.0).abs() < 1.0);
        assert!(inn.iter().all(|p| p.0 > 9.9 && p.0 < 90.1 && p.1 > 9.9 && p.1 < 90.1));
    }

    #[test]
    fn densify_caps_the_step() {
        let d = densify(&[(0.0, 0.0), (100.0, 0.0)], 30.0);
        assert_eq!(d.len(), 5);
        assert!(d.windows(2).all(|w| dist(w[0], w[1]) <= 30.0 + 1e-9));
    }

    #[test]
    fn lawnmower_stays_inside_and_alternates() {
        for rings in [rect_rings(), l_rings()] {
            let a = Area::new(&rings).unwrap();
            let passes = lawnmower(&a, best_grid_angle(&a), 30.0, 25.0, 1.5);
            assert!(passes.len() >= 3);
            for (pts, _) in &passes {
                assert!(pts.iter().all(|&p| a.inside(p)), "every grid point is inside the parcel");
            }
            let (a0, a1) = (passes[0].1, passes[1].1);
            assert!(((a0 - a1).rem_euclid(360.0) - 180.0).abs() < 1e-6, "passes alternate direction");
        }
    }

    #[test]
    fn best_grid_angle_runs_along_the_long_side() {
        let a = Area::new(&rect_rings()).unwrap();
        let ang = best_grid_angle(&a);
        assert!((ang - 90.0).abs() < 1e-9, "east-west lines over a 200 x 120 m parcel, got {ang}");
    }
}
