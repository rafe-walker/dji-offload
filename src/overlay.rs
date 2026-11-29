//! Optional parcel-boundary overlay on delivered photos.
//!
//! A pinhole camera is built from the photo's own metadata (position, height
//! above take-off, gimbal yaw / pitch / roll, focal length). The ground is a
//! flat plane at take-off height, and the parcel outline is projected onto
//! the frame. Each edge is clipped against the camera's near plane in 3-D
//! (points behind the camera or above the horizon never reach the divide),
//! projected, then clipped to the image rectangle.
//!
//! Nadir shots are accurate. Obliques are close, but drift by a few metres on
//! sloping ground and with GPS error (1-3 m). Overlay copies are separate
//! files; originals are never touched, and a photo that cannot be drawn is
//! simply skipped.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use anyhow::Result;

use crate::coverage::{Proj, Shot, footprint_size, read_gimbal_roll};
use crate::geo::Ring;
use crate::imaging;

/// Nothing closer than this (metres in front of the lens) is projected.
const NEAR_M: f64 = 0.5;
/// Less visible outline than this (share of the long edge) is not worth drawing.
const MIN_VISIBLE: f64 = 0.02;
/// JPEG quality of overlay copies (same as web copies).
const QUALITY: u8 = 90;

pub(crate) use crate::imaging::Seg;

/// Camera pose over flat ground. Local axes: x east, y north, z up, metres,
/// origin on the ground directly below the camera.
#[derive(Debug, Clone, Copy)]
pub struct Camera {
    /// Height above the ground plane (take-off height).
    pub height_m: f64,
    /// Degrees clockwise from north.
    pub yaw_deg: f64,
    /// Degrees; -90 is straight down.
    pub pitch_deg: f64,
    /// Degrees; positive lowers the right side of the frame.
    pub roll_deg: f64,
    /// Full frame width / height in tan(half-FOV) units: `2 * tan(hfov / 2)`.
    pub tan_span_x: f64,
    pub tan_span_y: f64,
}

type V3 = [f64; 3];

fn dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

impl Camera {
    /// Camera for an image of `w` x `h` pixels from a shot's lens data.
    /// With no focal length the default wide lens in `coverage` is assumed.
    pub fn new(
        height_m: f64,
        yaw_deg: f64,
        pitch_deg: f64,
        roll_deg: f64,
        focal_35mm: Option<f64>,
        w: u32,
        h: u32,
    ) -> Camera {
        // Footprint at 1 m height = frame size in tan units.
        let (sx, sy) = footprint_size(1.0, focal_35mm, Some(w), Some(h));
        Camera {
            height_m,
            yaw_deg,
            pitch_deg,
            roll_deg,
            tan_span_x: sx,
            tan_span_y: sy,
        }
    }

    /// (right, up, forward) unit vectors of the camera in local axes.
    fn basis(&self) -> (V3, V3, V3) {
        let (sy, cy) = self.yaw_deg.to_radians().sin_cos();
        let (sp, cp) = self.pitch_deg.to_radians().sin_cos();
        let f = [sy * cp, cy * cp, sp];
        let r0 = [cy, -sy, 0.0];
        let u0 = cross(r0, f);
        let (sr, cr) = self.roll_deg.to_radians().sin_cos();
        let r = [
            r0[0] * cr - u0[0] * sr,
            r0[1] * cr - u0[1] * sr,
            r0[2] * cr - u0[2] * sr,
        ];
        let u = [
            u0[0] * cr + r0[0] * sr,
            u0[1] * cr + r0[1] * sr,
            u0[2] * cr + r0[2] * sr,
        ];
        (r, u, f)
    }

    fn valid(&self) -> bool {
        [
            self.height_m,
            self.yaw_deg,
            self.pitch_deg,
            self.roll_deg,
            self.tan_span_x,
            self.tan_span_y,
        ]
        .iter()
        .all(|v| v.is_finite())
            && self.height_m > 0.0
            && self.tan_span_x > 0.0
            && self.tan_span_y > 0.0
    }
}

/// Clip the segment `a`-`b` (camera space: x right, y up, z forward) to
/// `z >= NEAR_M`. `None` when it is entirely behind the near plane.
fn clip_near(a: V3, b: V3) -> Option<(V3, V3)> {
    let (ina, inb) = (a[2] >= NEAR_M, b[2] >= NEAR_M);
    if !ina && !inb {
        return None;
    }
    if ina && inb {
        return Some((a, b));
    }
    let t = (NEAR_M - a[2]) / (b[2] - a[2]);
    let p = [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]), NEAR_M];
    Some(if ina { (a, p) } else { (p, b) })
}

/// Liang-Barsky: clip a segment to `[0,w] x [0,h]`.
fn clip_rect(a: (f64, f64), b: (f64, f64), w: f64, h: f64) -> Option<Seg> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-dx, a.0), (dx, w - a.0), (-dy, a.1), (dy, h - a.1)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
        if t0 > t1 {
            return None;
        }
    }
    Some((
        (a.0 + t0 * dx, a.1 + t0 * dy),
        (a.0 + t1 * dx, a.1 + t1 * dy),
    ))
}

/// Project closed rings given in local metres (x east, y north of the point
/// below the camera) into pixel segments of a `w` x `h` image. Rings with
/// fewer than 2 distinct finite points yield nothing. Never panics.
pub fn project_rings(cam: &Camera, rings: &[Vec<(f64, f64)>], w: f64, h: f64) -> Vec<Seg> {
    let mut out = Vec::new();
    if !cam.valid() || !(w >= 1.0 && h >= 1.0) || !w.is_finite() || !h.is_finite() {
        return out;
    }
    let (r, u, f) = cam.basis();
    let to_cam = |(x, y): (f64, f64)| -> V3 {
        let p = [x, y, -cam.height_m];
        [dot(p, r), dot(p, u), dot(p, f)]
    };
    let to_px = |c: V3| -> (f64, f64) {
        let nx = c[0] / c[2] / cam.tan_span_x; // -0.5 .. 0.5 across the frame
        let ny = c[1] / c[2] / cam.tan_span_y;
        (w * (0.5 + nx), h * (0.5 - ny))
    };
    for ring in rings {
        let pts: Vec<(f64, f64)> = ring
            .iter()
            .copied()
            .filter(|p| p.0.is_finite() && p.1.is_finite())
            .collect();
        if pts.len() < 2 {
            continue;
        }
        for i in 0..pts.len() {
            let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
            if p == q {
                continue;
            }
            let Some((a, b)) = clip_near(to_cam(p), to_cam(q)) else {
                continue;
            };
            let (pa, pb) = (to_px(a), to_px(b));
            if ![pa.0, pa.1, pb.0, pb.1].iter().all(|v| v.is_finite()) {
                continue;
            }
            if let Some(s) = clip_rect(pa, pb, w, h) {
                out.push(s);
            }
        }
    }
    out
}

/// Pixel segments of the parcel `rings` (lon, lat) as seen from `shot`.
/// `None` when the pose data is incomplete or no part of the outline is
/// visible.
pub fn project_parcel(
    shot: &Shot,
    roll_deg: Option<f64>,
    rings: &[Ring],
    w: u32,
    h: u32,
) -> Option<Vec<Seg>> {
    let height = shot.rel_alt_m.filter(|a| *a > 0.0)?;
    let (yaw, pitch) = (shot.gimbal_yaw?, shot.gimbal_pitch?);
    if !(-90.0..=30.0).contains(&pitch) {
        return None;
    }
    crate::coverage::valid_fix(shot.lat, shot.lon)?;
    let cam = Camera::new(
        height,
        yaw,
        pitch,
        roll_deg.unwrap_or(0.0),
        shot.focal_35mm,
        w,
        h,
    );
    let proj = Proj::new(shot.lon, shot.lat);
    let local: Vec<Vec<(f64, f64)>> = rings
        .iter()
        .map(|r| r.iter().map(|&(lon, lat)| proj.xy(lon, lat)).collect())
        .collect();
    let segs = project_rings(&cam, &local, w as f64, h as f64);
    let visible: f64 = segs
        .iter()
        .map(|((x0, y0), (x1, y1))| (x1 - x0).hypot(y1 - y0))
        .sum();
    (visible >= MIN_VISIBLE * w.max(h) as f64).then_some(segs)
}

/// Write `dst`, a copy of `src` at `long_edge` with the parcel outline and
/// APN label drawn on it. `Ok(false)` when the photo was skipped (no pose
/// data, parcel not visible). Never overwrites `src`.
pub fn render(
    src: &Path,
    dst: &Path,
    long_edge: u32,
    rings: &[Ring],
    apn: &str,
    accent: [u8; 3],
) -> Result<bool> {
    let Some(shot) = crate::coverage::read_shot(src) else {
        return Ok(false);
    };
    let roll = read_gimbal_roll(src);
    let res = catch_unwind(AssertUnwindSafe(|| -> Result<bool> {
        let mut img = imaging::fit_long_edge(imaging::load_rgb(src, long_edge)?, long_edge);
        let (w, h) = img.dimensions();
        let Some(segs) = project_parcel(&shot, roll, rings, w, h) else {
            return Ok(false);
        };
        let label = format!("APN {apn}");
        imaging::draw_parcel_lines(&mut img, &segs, accent, Some(label.as_str()));
        imaging::ensure_distinct(src, dst)?;
        imaging::write_atomic(dst, &imaging::encode_jpeg(&img, QUALITY)?)?;
        Ok(true)
    }));
    res.unwrap_or(Ok(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nadir(h: f64) -> Camera {
        // 24 mm-equivalent on 3:2: tan span x = 36/24 = 1.5.
        Camera::new(h, 0.0, -90.0, 0.0, Some(24.0), 6000, 4000)
    }

    fn square(c: (f64, f64), half: f64) -> Vec<Vec<(f64, f64)>> {
        vec![vec![
            (c.0 - half, c.1 - half),
            (c.0 + half, c.1 - half),
            (c.0 + half, c.1 + half),
            (c.0 - half, c.1 + half),
        ]]
    }

    fn bounds(segs: &[Seg]) -> (f64, f64, f64, f64) {
        let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for (p, q) in segs {
            for (x, y) in [p, q] {
                b = (b.0.min(*x), b.1.min(*y), b.2.max(*x), b.3.max(*y));
            }
        }
        b
    }

    #[test]
    fn nadir_square_is_a_centred_square() {
        // 100 m up: frame covers 150 m x 100 m; a 20 m square is 800 x 800 px.
        let segs = project_rings(&nadir(100.0), &square((0.0, 0.0), 10.0), 6000.0, 4000.0);
        assert_eq!(segs.len(), 4);
        let (x0, y0, x1, y1) = bounds(&segs);
        let (w, h) = (x1 - x0, y1 - y0);
        assert!(
            (w - 800.0).abs() < 1.0 && (h - 800.0).abs() < 1.0,
            "{w} x {h}"
        );
        assert!(((x0 + x1) / 2.0 - 3000.0).abs() < 1.0 && ((y0 + y1) / 2.0 - 2000.0).abs() < 1.0);
    }

    #[test]
    fn north_is_up_and_east_is_right_when_heading_north() {
        let segs = project_rings(&nadir(100.0), &square((20.0, 30.0), 2.0), 6000.0, 4000.0);
        let (x0, y0, x1, y1) = bounds(&segs);
        assert!((x0 + x1) / 2.0 > 3000.0, "east of centre goes right");
        assert!((y0 + y1) / 2.0 < 2000.0, "north of centre goes up");
    }

    #[test]
    fn yaw_rotates_the_view() {
        // Heading east: a feature to the east is straight ahead (up in the frame).
        let mut cam = nadir(100.0);
        cam.yaw_deg = 90.0;
        let (x0, y0, x1, y1) = bounds(&project_rings(
            &cam,
            &square((30.0, 0.0), 2.0),
            6000.0,
            4000.0,
        ));
        assert!(((x0 + x1) / 2.0 - 3000.0).abs() < 1.0, "centred across");
        assert!((y0 + y1) / 2.0 < 2000.0, "ahead is up");
        // A feature to the south is then on the right.
        let (x0, _, x1, _) = bounds(&project_rings(
            &cam,
            &square((0.0, -30.0), 2.0),
            6000.0,
            4000.0,
        ));
        assert!((x0 + x1) / 2.0 > 3000.0);
    }

    #[test]
    fn roll_tilts_the_horizon_of_the_frame() {
        let mut cam = nadir(100.0);
        cam.roll_deg = 90.0; // a quarter turn about the view axis moves the feature
        let a = bounds(&project_rings(
            &cam,
            &square((0.0, 30.0), 2.0),
            6000.0,
            4000.0,
        ));
        let b = bounds(&project_rings(
            &nadir(100.0),
            &square((0.0, 30.0), 2.0),
            6000.0,
            4000.0,
        ));
        assert!(
            ((a.0 + a.2) / 2.0 - (b.0 + b.2) / 2.0).abs() > 100.0
                || ((a.1 + a.3) / 2.0 - (b.1 + b.3) / 2.0).abs() > 100.0
        );
    }

    #[test]
    fn point_behind_the_camera_is_clipped() {
        // Oblique, pitched 30 degrees down, heading north, 50 m up. Ground
        // 400 m behind the camera must not appear; the segment from behind to
        // far ahead must be cut at the near plane, not drawn through.
        let cam = Camera::new(50.0, 0.0, -30.0, 0.0, Some(24.0), 6000, 4000);
        let behind = vec![vec![(0.0, -400.0), (10.0, -400.0)]];
        assert!(project_rings(&cam, &behind, 6000.0, 4000.0).is_empty());
        let line = vec![vec![(0.0, -400.0), (0.0, 60.0)]];
        let segs = project_rings(&cam, &line, 6000.0, 4000.0);
        assert!(!segs.is_empty());
        for ((x0, y0), (x1, y1)) in &segs {
            for v in [x0, x1] {
                assert!((0.0..=6000.0).contains(v));
            }
            for v in [y0, y1] {
                assert!((0.0..=4000.0).contains(v));
            }
        }
    }

    #[test]
    fn horizon_looking_camera_never_blows_up() {
        // Pitch 0: the whole ground is below the horizon line of the frame.
        let cam = Camera::new(30.0, 45.0, 0.0, 0.0, Some(24.0), 6000, 4000);
        let ring = vec![vec![
            (-50.0, -50.0),
            (900.0, -50.0),
            (900.0, 900.0),
            (-50.0, 900.0),
        ]];
        for ((x0, y0), (x1, y1)) in project_rings(&cam, &ring, 6000.0, 4000.0) {
            assert!([x0, y0, x1, y1].iter().all(|v| v.is_finite()));
            assert!(
                y0 >= 2000.0 - 1e-6 && y1 >= 2000.0 - 1e-6,
                "ground stays below the horizon"
            );
        }
    }

    #[test]
    fn partially_visible_outline_is_cut_to_the_frame() {
        // Square far larger than the 150 x 100 m frame: edges leave the frame,
        // so visible lengths are clipped to the rectangle.
        let segs = project_rings(&nadir(100.0), &square((0.0, 0.0), 60.0), 6000.0, 4000.0);
        assert!(!segs.is_empty());
        for ((x0, y0), (x1, y1)) in &segs {
            assert!(
                [x0, x1]
                    .iter()
                    .all(|v| (-1e-6..=6000.0 + 1e-6).contains(*v))
            );
            assert!(
                [y0, y1]
                    .iter()
                    .all(|v| (-1e-6..=4000.0 + 1e-6).contains(*v))
            );
        }
    }

    #[test]
    fn degenerate_polygons_do_not_panic() {
        let cam = nadir(100.0);
        let nan = f64::NAN;
        let cases: Vec<Vec<Vec<(f64, f64)>>> = vec![
            vec![],
            vec![vec![]],
            vec![vec![(1.0, 1.0)]],
            vec![vec![(1.0, 1.0), (1.0, 1.0), (1.0, 1.0)]],
            vec![vec![(0.0, 0.0), (10.0, 0.0), (20.0, 0.0)]], // collinear
            vec![vec![(nan, 0.0), (0.0, nan), (f64::INFINITY, 1.0)]],
            vec![vec![(1e300, 1e300), (-1e300, 1e300), (0.0, -1e300)]],
        ];
        for c in &cases {
            let _ = project_rings(&cam, c, 6000.0, 4000.0);
        }
        // Bad cameras and sizes.
        let mut bad = nadir(100.0);
        bad.height_m = 0.0;
        assert!(project_rings(&bad, &square((0.0, 0.0), 5.0), 6000.0, 4000.0).is_empty());
        bad.height_m = f64::NAN;
        assert!(project_rings(&bad, &square((0.0, 0.0), 5.0), 6000.0, 4000.0).is_empty());
        assert!(project_rings(&cam, &square((0.0, 0.0), 5.0), 0.0, 0.0).is_empty());
        assert!(project_rings(&cam, &square((0.0, 0.0), 5.0), f64::NAN, 10.0).is_empty());
    }

    fn shot() -> Shot {
        Shot {
            name: "x.JPG".into(),
            lat: 31.91,
            lon: -110.01,
            rel_alt_m: Some(100.0),
            abs_alt_m: None,
            gimbal_pitch: Some(-90.0),
            gimbal_yaw: Some(0.0),
            focal_35mm: Some(24.0),
            width: Some(6000),
            height: Some(4000),
        }
    }

    fn parcel_around(lat: f64, lon: f64, half_m: f64) -> Vec<Ring> {
        let ky = 6_371_008.8 * std::f64::consts::PI / 180.0;
        let kx = ky * lat.to_radians().cos();
        let (dy, dx) = (half_m / ky, half_m / kx);
        vec![vec![
            (lon - dx, lat - dy),
            (lon + dx, lat - dy),
            (lon + dx, lat + dy),
            (lon - dx, lat + dy),
            (lon - dx, lat - dy),
        ]]
    }

    #[test]
    fn geographic_parcel_under_the_drone_is_centred() {
        let rings = parcel_around(31.91, -110.01, 10.0);
        let segs = project_parcel(&shot(), None, &rings, 6000, 4000).expect("visible");
        let (x0, y0, x1, y1) = bounds(&segs);
        assert!(((x0 + x1) / 2.0 - 3000.0).abs() < 2.0 && ((y0 + y1) / 2.0 - 2000.0).abs() < 2.0);
        assert!(((x1 - x0) - 800.0).abs() < 3.0);
    }

    #[test]
    fn missing_pose_or_hidden_parcel_is_skipped() {
        let rings = parcel_around(31.91, -110.01, 10.0);
        for f in [
            |s: &mut Shot| s.rel_alt_m = None,
            |s: &mut Shot| s.gimbal_yaw = None,
            |s: &mut Shot| s.gimbal_pitch = None,
            |s: &mut Shot| s.rel_alt_m = Some(0.0),
            |s: &mut Shot| s.gimbal_pitch = Some(80.0),
        ] {
            let mut s = shot();
            f(&mut s);
            assert!(project_parcel(&s, None, &rings, 6000, 4000).is_none());
        }
        // Parcel 2 km away is outside the frame.
        let far = parcel_around(31.93, -110.01, 10.0);
        assert!(project_parcel(&shot(), None, &far, 6000, 4000).is_none());
        assert!(project_parcel(&shot(), None, &[], 6000, 4000).is_none());
    }

    /// A real JPEG carrying pose data as XMP, as the camera writes it.
    fn jpeg_with_pose(w: u32, h: u32, alt: f64, pitch: f64, yaw: f64) -> Vec<u8> {
        use image::{Rgb, RgbImage};
        let xmp = format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description xmlns:drone-dji=\"http://www.dji.com/drone-dji/1.0/\" drone-dji:GpsLatitude=\"+31.910000\" \
drone-dji:GpsLongitude=\"-110.010000\" drone-dji:RelativeAltitude=\"{alt:+.3}\" drone-dji:GimbalPitchDegree=\"{pitch:+.2}\" \
drone-dji:GimbalYawDegree=\"{yaw:+.2}\" drone-dji:GimbalRollDegree=\"+0.00\"/></rdf:RDF></x:xmpmeta>"
        );
        let jpeg =
            imaging::encode_jpeg(&RgbImage::from_pixel(w, h, Rgb([90, 120, 80])), 90).unwrap();
        let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        payload.extend_from_slice(xmp.as_bytes());
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE1];
        b.extend(((payload.len() + 2) as u16).to_be_bytes());
        b.extend(payload);
        b.extend_from_slice(&jpeg[2..]);
        b
    }

    #[test]
    fn render_draws_the_outline_on_a_separate_copy() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.jpg");
        std::fs::write(&src, jpeg_with_pose(600, 400, 100.0, -90.0, 0.0)).unwrap();
        let before = std::fs::read(&src).unwrap();
        let dst = d.path().join("Parcel lines").join("a_parcel.jpg");
        let rings = parcel_around(31.91, -110.01, 20.0);
        assert!(render(&src, &dst, 600, &rings, "999-12-345A", [176, 141, 87]).unwrap());
        assert_eq!(std::fs::read(&src).unwrap(), before, "original untouched");
        let out = image::open(&dst).unwrap().to_rgb8();
        assert_eq!(out.dimensions(), (600, 400));
        // 100 m up, default 28 mm lens (no focal length in the file): the frame
        // is 128.6 m wide, so the 40 m square is ~187 px wide and centred; its
        // left edge crosses x = 300 - 93 at mid height.
        let near = (203..=211).any(|x| {
            let p = out.get_pixel(x, 200).0;
            p[0] > p[2] + 40 // gold, not the green-grey ground
        });
        assert!(near, "outline not found at the expected place");
        // Same photo, parcel elsewhere: skipped, nothing written.
        let dst2 = d.path().join("b_parcel.jpg");
        assert!(
            !render(
                &src,
                &dst2,
                600,
                &parcel_around(31.95, -110.01, 20.0),
                "x",
                [1, 2, 3]
            )
            .unwrap()
        );
        assert!(!dst2.exists());
    }

    #[test]
    fn render_writes_a_separate_file_and_leaves_the_original() {
        use image::{Rgb, RgbImage};
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.jpg");
        // No XMP or EXIF: no pose, so the photo is skipped and nothing is written.
        let img = RgbImage::from_pixel(300, 200, Rgb([90, 120, 80]));
        std::fs::write(&src, imaging::encode_jpeg(&img, 90).unwrap()).unwrap();
        let before = std::fs::read(&src).unwrap();
        let dst = d.path().join("out").join("a_parcel.jpg");
        let rings = parcel_around(31.91, -110.01, 10.0);
        assert!(!render(&src, &dst, 300, &rings, "999-12-345A", [176, 141, 87]).unwrap());
        assert!(!dst.exists());
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }
}
