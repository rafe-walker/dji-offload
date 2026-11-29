//! Parcels made of more than one separate piece of land.
//!
//! A grid has to cover every piece. Small pieces close together are flown as
//! one mission, joined by a straight transit leg with no photos on it; big or
//! far-apart pieces get one mission each (`mission-merge-max-acres`,
//! `mission-merge-max-gap-m`, or `--merge` / `--split`).

use clap::ValueEnum;

use super::geom::{self, Area, P};
use super::plan::{Kind, Mission, Params};
use crate::geo::Ring;

pub const M2_PER_ACRE: f64 = 4046.856;

/// What to do with a parcel of several pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Pieces {
    /// One flight when every piece is small and they are close; else one per piece.
    Auto,
    /// Always one flight over every piece.
    Merge,
    /// Always one flight per piece.
    Split,
}

/// One separate piece of land: its outer ring and its holes, lon/lat.
#[derive(Debug, Clone)]
pub struct Piece {
    pub rings: Vec<Ring>,
    /// Land area, holes taken out, square metres.
    pub m2: f64,
}

impl Piece {
    pub fn acres(&self) -> f64 {
        self.m2 / M2_PER_ACRE
    }
}

/// Split the rings into separate pieces, largest first. A ring inside an
/// odd number of other rings is a hole and goes with the smallest piece around it.
pub fn split(rings: &[Ring]) -> Vec<Piece> {
    let usable: Vec<&Ring> = rings.iter().filter(|r| r.len() >= 3 && r.iter().all(|&(x, y)| x.is_finite() && y.is_finite())).collect();
    let Some(all) = Area::new(&usable.iter().map(|r| (*r).clone()).collect::<Vec<_>>()) else { return Vec::new() };
    let size = |r: &Ring| geom::signed_area(&r.iter().map(|&(lon, lat)| all.xy(lat, lon)).collect::<Vec<P>>()).abs();
    let around = |i: usize| -> Vec<usize> {
        let (lon, lat) = usable[i][0];
        (0..usable.len()).filter(|&j| j != i && crate::geo::contains(std::slice::from_ref(usable[j]), lon, lat)).collect()
    };
    let depth: Vec<Vec<usize>> = (0..usable.len()).map(around).collect();
    let is_outer = |i: usize| depth[i].len().is_multiple_of(2);
    let mut out: Vec<(usize, Vec<Ring>)> = Vec::new();
    for (i, r) in usable.iter().enumerate() {
        if is_outer(i) && size(r) > 1.0 {
            out.push((i, vec![(*r).clone()]));
        }
    }
    for (i, d) in depth.iter().enumerate() {
        if !is_outer(i) {
            // the smallest outer ring around this hole
            let owner = d.iter().filter(|&&j| is_outer(j)).min_by(|&&a, &&b| size(usable[a]).total_cmp(&size(usable[b])));
            if let Some(o) = owner.and_then(|o| out.iter_mut().find(|(k, _)| k == o)) {
                o.1.push(usable[i].clone());
            }
        }
    }
    let mut pieces: Vec<Piece> = out
        .into_iter()
        .filter_map(|(_, rings)| {
            let m2 = Area::new(&rings)?.land_m2();
            (m2 > 1.0).then_some(Piece { rings, m2 })
        })
        .collect();
    pieces.sort_by(|a, b| b.m2.total_cmp(&a.m2));
    pieces
}

fn seg_dist(p: P, a: P, b: P) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) };
    geom::dist(p, (a.0 + t * dx, a.1 + t * dy))
}

/// Shortest distance between the outlines of two pieces, metres.
fn gap(all: &Area, a: &Piece, b: &Piece) -> f64 {
    let local = |p: &Piece| -> Vec<Vec<P>> { p.rings.iter().map(|r| r.iter().map(|&(lon, lat)| all.xy(lat, lon)).collect()).collect() };
    let (ra, rb) = (local(a), local(b));
    let one_way = |from: &[Vec<P>], to: &[Vec<P>]| {
        let mut best = f64::MAX;
        for p in from.iter().flatten() {
            for r in to {
                for i in 0..r.len() {
                    best = best.min(seg_dist(*p, r[i], r[(i + 1) % r.len()]));
                }
            }
        }
        best
    };
    one_way(&ra, &rb).min(one_way(&rb, &ra))
}

/// The largest gap a flight joining every piece has to cross: the longest
/// link of the shortest network connecting all the pieces, metres (0 for one piece).
pub fn largest_gap_m(pieces: &[Piece]) -> f64 {
    if pieces.len() < 2 {
        return 0.0;
    }
    let rings: Vec<Ring> = pieces.iter().flat_map(|p| p.rings.iter().cloned()).collect();
    let Some(all) = Area::new(&rings) else { return 0.0 };
    // Prim's algorithm; there are only ever a handful of pieces.
    let n = pieces.len();
    let mut joined = vec![false; n];
    let mut best = vec![f64::MAX; n];
    best[0] = 0.0;
    let mut largest: f64 = 0.0;
    for _ in 0..n {
        let Some(k) = (0..n).filter(|&i| !joined[i]).min_by(|&a, &b| best[a].total_cmp(&best[b])) else { break };
        joined[k] = true;
        largest = largest.max(best[k]);
        for j in 0..n {
            if !joined[j] {
                best[j] = best[j].min(gap(&all, &pieces[k], &pieces[j]));
            }
        }
    }
    largest
}

/// One flight (`true`) or one per piece, and why, in plain words.
pub fn decide(pieces: &[Piece], mode: Pieces, max_acres: f64, max_gap_m: f64) -> (bool, String) {
    let n = pieces.len();
    let biggest = pieces.iter().map(Piece::acres).fold(0.0, f64::max);
    let gap = largest_gap_m(pieces);
    let facts = format!("{n} separate pieces, the largest {biggest:.1} acres, up to {gap:.0} m apart");
    match mode {
        Pieces::Merge => (true, format!("{facts}: one flight over all of them (--merge)")),
        Pieces::Split => (false, format!("{facts}: one flight per piece (--split)")),
        Pieces::Auto if biggest <= max_acres + 1e-9 && gap <= max_gap_m + 1e-9 => {
            (true, format!("{facts}: one flight over all of them (every piece is {max_acres} acres or less and no gap is over {max_gap_m} m)"))
        }
        Pieces::Auto => {
            let why = if biggest > max_acres + 1e-9 { format!("a piece is over {max_acres} acres") } else { format!("a gap is over {max_gap_m} m") };
            (false, format!("{facts}: one flight per piece ({why}; --merge flies them together)"))
        }
    }
}

/// A grid over one piece, with the target (lat, lon) the whole parcel uses.
pub fn grid(area: &Area, pr: &Params, target: (f64, f64)) -> Mission {
    let mut pr = pr.clone();
    pr.target = area.xy(target.0, target.1);
    let mut m = super::plan::build(Kind::Grid, area, &pr);
    m.target = target;
    m
}

/// Join grids over several pieces into one flight: the nearest piece next,
/// flown from whichever end is closer, with a straight transit leg between
/// pieces (no waypoint and no photo on it). The first piece goes first.
pub fn join(all: &Area, parts: Vec<Mission>) -> Mission {
    let mut parts = parts.into_iter().filter(|m| !m.wps.is_empty());
    let Some(mut out) = parts.next() else { return Mission { kind: Kind::Grid, wps: Vec::new(), target: (0.0, 0.0), smooth: false, transit: Vec::new() } };
    let mut rest: Vec<Mission> = parts.collect();
    let xy = |w: &super::plan::Wp| all.xy(w.lat, w.lon);
    while !rest.is_empty() {
        let end = xy(out.wps.last().expect("not empty"));
        let mut pick = (0, false, f64::MAX);
        for (i, m) in rest.iter().enumerate() {
            let (a, b) = (geom::dist(end, xy(&m.wps[0])), geom::dist(end, xy(m.wps.last().expect("not empty"))));
            if a < pick.2 {
                pick = (i, false, a);
            }
            if b < pick.2 {
                pick = (i, true, b);
            }
        }
        let mut next = rest.remove(pick.0);
        if pick.1 {
            next.wps.reverse();
            for w in &mut next.wps {
                w.heading = (w.heading + 180.0).rem_euclid(360.0);
            }
        }
        out.transit.push(out.wps.len() - 1);
        out.wps.extend(next.wps);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::naming::Proj;

    /// A fictional square `side` metres across, south-west corner at (x, y)
    /// metres from 31.91, -110.01.
    pub fn square(x: f64, y: f64, side: f64) -> Ring {
        let p = Proj::new(31.91, -110.01);
        [(x, y), (x + side, y), (x + side, y + side), (x, y + side), (x, y)].iter().map(|&(a, b)| p.lonlat(a, b)).collect()
    }

    #[test]
    fn pieces_are_found_largest_first_with_their_holes() {
        // 60 x 60 m (0.9 acre) and 80 x 80 m with a 20 x 20 hole
        let rings = vec![square(0.0, 0.0, 60.0), square(100.0, 0.0, 80.0), square(130.0, 30.0, 20.0)];
        let p = split(&rings);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].rings.len(), 2, "the hole stays with the piece around it");
        assert!((p[0].m2 - (6400.0 - 400.0)).abs() < 20.0, "{}", p[0].m2);
        assert!((p[1].m2 - 3600.0).abs() < 20.0);
        assert!((largest_gap_m(&p) - 40.0).abs() < 0.5, "{}", largest_gap_m(&p));
        assert_eq!(split(&[square(0.0, 0.0, 60.0), square(20.0, 20.0, 10.0)]).len(), 1, "a parcel with a hole is one piece");
    }

    #[test]
    fn largest_gap_is_the_longest_link_needed() {
        // three in a row 40 m and 70 m apart: the joining network needs 70 m, not 170
        let p = split(&[square(0.0, 0.0, 50.0), square(90.0, 0.0, 50.0), square(210.0, 0.0, 50.0)]);
        assert!((largest_gap_m(&p) - 70.0).abs() < 0.5, "{}", largest_gap_m(&p));
    }

    #[test]
    fn decide_by_size_gap_and_flags() {
        let small = split(&[square(0.0, 0.0, 60.0), square(100.0, 0.0, 60.0)]);
        assert!(decide(&small, Pieces::Auto, 5.0, 100.0).0, "two small pieces 40 m apart fly as one");
        assert!(!decide(&small, Pieces::Split, 5.0, 100.0).0);
        assert!(!decide(&small, Pieces::Auto, 5.0, 30.0).0, "a tighter gap setting splits them");
        let far = split(&[square(0.0, 0.0, 60.0), square(400.0, 0.0, 60.0)]);
        let (one, why) = decide(&far, Pieces::Auto, 5.0, 100.0);
        assert!(!one && why.contains("gap is over 100 m"), "{why}");
        // two 640 m squares, about 100 acres each
        let big = split(&[square(0.0, 0.0, 640.0), square(660.0, 0.0, 640.0)]);
        let (one, why) = decide(&big, Pieces::Auto, 5.0, 100.0);
        assert!(!one && why.contains("over 5 acres"), "{why}");
        assert!(decide(&big, Pieces::Merge, 5.0, 100.0).0, "--merge overrides");
    }
}
