//! Menu-bar icons, drawn at run time into RGBA buffers (44 x 44 px, shown
//! at 22 pt on a Retina menu bar): the idle glyph (a template image, tinted
//! by macOS), the progress ring, the amber "waiting for you" ring and the
//! green "safe to unplug" check.

/// Pixel size of every icon (drawn at scale 2).
pub const SIZE: u32 = 44;

const C: f32 = SIZE as f32 / 2.0;
const RING_R: f32 = 15.5;
const RING_W: f32 = 5.0;

pub type Rgb = [u8; 3];

/// Track of the progress ring: mid grey, readable on light and dark menu bars.
const TRACK: [u8; 4] = [128, 128, 128, 150];

struct Canvas {
    px: Vec<u8>,
}

impl Canvas {
    fn new() -> Self {
        Canvas {
            px: vec![0; (SIZE * SIZE * 4) as usize],
        }
    }

    /// Paint `rgba` over pixel (x, y) with `cover` in 0..=1 (straight alpha "over").
    fn put(&mut self, x: u32, y: u32, rgba: [u8; 4], cover: f32) {
        let a = (rgba[3] as f32 / 255.0) * cover.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let i = ((y * SIZE + x) * 4) as usize;
        let da = self.px[i + 3] as f32 / 255.0;
        let oa = a + da * (1.0 - a);
        for (c, &s) in rgba[..3].iter().enumerate() {
            let d = self.px[i + c] as f32;
            self.px[i + c] = ((s as f32 * a + d * da * (1.0 - a)) / oa).round() as u8;
        }
        self.px[i + 3] = (oa * 255.0).round() as u8;
    }

    /// Fill every pixel whose centre is within a shape, anti-aliased by a
    /// signed distance (negative inside).
    fn fill(&mut self, rgba: [u8; 4], sdf: impl Fn(f32, f32) -> f32) {
        for y in 0..SIZE {
            for x in 0..SIZE {
                let d = sdf(x as f32 + 0.5, y as f32 + 0.5);
                self.put(x, y, rgba, 0.5 - d);
            }
        }
    }
}

fn ring_sdf(x: f32, y: f32, r: f32, w: f32) -> f32 {
    (((x - C).powi(2) + (y - C).powi(2)).sqrt() - r).abs() - w / 2.0
}

fn disc_sdf(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r
}

/// Distance to a line segment of half-width `w`.
fn seg_sdf(x: f32, y: f32, a: (f32, f32), b: (f32, f32), w: f32) -> f32 {
    let (px, py) = (x - a.0, y - a.1);
    let (bx, by) = (b.0 - a.0, b.1 - a.1);
    let t = ((px * bx + py * by) / (bx * bx + by * by)).clamp(0.0, 1.0);
    ((px - bx * t).powi(2) + (py - by * t).powi(2)).sqrt() - w
}

/// Angle of (x, y) around the centre, clockwise from 12 o'clock, in 0..1.
fn turn(x: f32, y: f32) -> f32 {
    let a = (x - C).atan2(C - y); // 0 at top, positive clockwise
    let t = a / std::f32::consts::TAU;
    if t < 0.0 { t + 1.0 } else { t }
}

/// Progress ring: `frac` (0..=1) of the ring in `fg`, the rest as track.
pub fn ring(frac: f64, fg: Rgb) -> Vec<u8> {
    let frac = frac.clamp(0.0, 1.0) as f32;
    let mut c = Canvas::new();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let cover = 0.5 - ring_sdf(fx, fy, RING_R, RING_W);
            if cover <= 0.0 {
                continue;
            }
            let on = frac >= 1.0 || turn(fx, fy) < frac;
            let col = if on {
                [fg[0], fg[1], fg[2], 255]
            } else {
                TRACK
            };
            c.put(x, y, col, cover);
        }
    }
    c.px
}

/// Waiting for an answer: a full ring with a dot in the middle.
pub fn waiting(fg: Rgb) -> Vec<u8> {
    let mut c = Canvas::new();
    let col = [fg[0], fg[1], fg[2], 255];
    c.fill(col, |x, y| ring_sdf(x, y, RING_R, RING_W));
    c.fill(col, |x, y| disc_sdf(x, y, C, C, 4.5));
    c.px
}

/// Safe to unplug: a filled disc with a white check mark.
pub fn check(fg: Rgb) -> Vec<u8> {
    let mut c = Canvas::new();
    c.fill([fg[0], fg[1], fg[2], 255], |x, y| {
        disc_sdf(x, y, C, C, 18.0)
    });
    let white = [255, 255, 255, 255];
    let (a, b, d) = ((13.0, 22.5), (19.5, 29.0), (31.0, 15.5));
    c.fill(white, |x, y| {
        seg_sdf(x, y, a, b, 2.2).min(seg_sdf(x, y, b, d, 2.2))
    });
    c.px
}

/// Idle: a small quadcopter seen from above, black on clear, for use as a
/// template image (macOS tints it to match the menu bar).
pub fn idle() -> Vec<u8> {
    let mut c = Canvas::new();
    let ink = [0, 0, 0, 255];
    let rotors = [(10.0, 10.0), (34.0, 10.0), (10.0, 34.0), (34.0, 34.0)];
    c.fill(ink, |x, y| {
        let mut d = f32::MAX;
        for &(rx, ry) in &rotors {
            d = d.min((disc_sdf(x, y, rx, ry, 6.5)).abs() - 1.3); // rotor rings
            d = d.min(seg_sdf(x, y, (C, C), (rx, ry), 1.6).max(-disc_sdf(x, y, rx, ry, 7.8))); // arms
        }
        let body = (x - C).abs().max((y - C).abs()) - 5.0;
        d.min(body)
    });
    c.px
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLD: Rgb = [201, 168, 76];

    /// (pixels drawn in `fg`, pixels drawn as track). Each ring pixel is
    /// painted once, so its colour is exact even at the soft edges.
    fn counts(px: &[u8], fg: Rgb) -> (usize, usize) {
        let mut on = 0;
        let mut track = 0;
        for p in px.as_chunks::<4>().0 {
            if p[3] == 0 {
                continue;
            }
            if [p[0], p[1], p[2]] == fg {
                on += 1;
            } else if [p[0], p[1], p[2]] == [TRACK[0], TRACK[1], TRACK[2]] {
                track += 1;
            }
        }
        (on, track)
    }

    #[test]
    fn ring_fills_with_progress() {
        let n = (SIZE * SIZE * 4) as usize;
        let zero = ring(0.0, GOLD);
        let half = ring(0.5, GOLD);
        let full = ring(1.0, GOLD);
        assert_eq!((zero.len(), half.len(), full.len()), (n, n, n));

        let (z_on, z_track) = counts(&zero, GOLD);
        let (h_on, h_track) = counts(&half, GOLD);
        let (f_on, f_track) = counts(&full, GOLD);
        assert_eq!(z_on, 0);
        assert_eq!(f_track, 0);
        assert!(z_track > 300, "ring too thin: {z_track} px");
        // Same ring each time; only the split changes.
        assert_eq!(z_track, f_on);
        let total = h_on + h_track;
        assert!(
            (total as i64 - z_track as i64).abs() <= 4,
            "{total} vs {z_track}"
        );
        let share = h_on as f64 / total as f64;
        assert!((share - 0.5).abs() < 0.03, "half ring is {share:.3} filled");
        // The filled half is the right-hand one (clockwise from the top).
        let right = half
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                p[3] > 0 && [p[0], p[1], p[2]] == GOLD && (*i as u32 % SIZE) >= SIZE / 2
            })
            .count();
        assert_eq!(right, h_on);
    }

    #[test]
    fn ring_clamps_out_of_range() {
        assert_eq!(ring(-1.0, GOLD), ring(0.0, GOLD));
        assert_eq!(ring(7.0, GOLD), ring(1.0, GOLD));
    }

    #[test]
    fn other_icons_draw_something() {
        for (name, px) in [
            ("idle", idle()),
            ("check", check([95, 165, 120])),
            ("waiting", waiting([224, 163, 58])),
        ] {
            let opaque = px.as_chunks::<4>().0.iter().filter(|p| p[3] >= 128).count();
            assert!(
                opaque > 150 && opaque < (SIZE * SIZE) as usize,
                "{name}: {opaque} px"
            );
        }
        // The idle glyph is a template: colour comes from alpha only.
        assert!(
            idle()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0)
        );
    }
}
