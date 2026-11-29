//! DJI Fly waypoint missions: write and read KMZ files in DJI's WPML format.
//!
//! A KMZ is a ZIP holding `wpmz/template.kml` and `wpmz/waylines.wpml`.
//!
//! The structure here follows a real mission written by DJI Fly on an RC 2
//! with a Mavic 4 Pro (DJI Fly, November 2026), 17 waypoints; a sanitized copy
//! lives in `tests/fixtures/wpml/`. What that file showed, and we copy exactly:
//! - namespace `http://www.uav.com/wpmz/1.0.2` (not `www.dji.com`), author `fly`;
//! - `template.kml` holds only the author, times and `missionConfig`; the
//!   waypoints live in `waylines.wpml` only;
//! - `droneInfo` 68 / 0 for the Mavic 4 Pro, and no `payloadInfo`;
//! - per waypoint: index, executeHeight, waypointSpeed, heading, turn,
//!   useStraightLine, action groups, then a zeroed gimbal heading param;
//! - the camera tilt is driven by actions (`gimbalRotate` at the first point,
//!   `gimbalEvenlyRotate` over each leg), not by the gimbal heading param;
//! - coordinates `lon(9 dp),lat(8 dp)`, indented XML, zip entries without a
//!   directory entry and with 1980 timestamps.
//!
//! Still not confirmed by that file: other turn modes than
//! `toPointAndStopWithContinuityCurvature`, the `towardPOI` heading mode, the
//! parameters of `takePhoto` / `startRecord` / `stopRecord`, and a heading
//! angle enabled on interior points (DJI Fly enabled it on the first and last).

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;

use super::plan::{Mission, Wp};
use super::zip;

/// Namespace version DJI Fly wrote.
pub const DEFAULT_NS: &str = "1.0.2";
/// Namespace host DJI Fly wrote. Older notes and tools use `www.dji.com`; both are read.
const NS_BASE: &str = "http://www.uav.com/wpmz/";
const NS_BASES: [&str; 2] = ["http://www.uav.com/wpmz/", "http://www.dji.com/wpmz/"];
/// Mavic 4 Pro as DJI Fly writes it.
pub const DRONE_ENUM: u32 = 68;
pub const DRONE_SUB_ENUM: u32 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Finish {
    /// Wait at the last point (DJI `noAction`). Best while testing a route.
    Hover,
    /// Fly home and land (DJI `goHome`).
    Rth,
    /// Land where it is (DJI `autoLand`).
    Land,
}

impl Finish {
    pub fn wpml(self) -> &'static str {
        match self {
            Finish::Hover => "noAction",
            Finish::Rth => "goHome",
            Finish::Land => "autoLand",
        }
    }
}

/// Overrides copied from another DJI Fly-written mission (`--template`).
/// Anything left `None` takes DJI Fly's own Mavic 4 Pro value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Header {
    /// `<wpml:droneInfo>...</wpml:droneInfo>` as DJI Fly wrote it.
    pub drone_info: Option<String>,
    pub payload_info: Option<String>,
    /// `1.0.2` in `xmlns:wpml="http://www.uav.com/wpmz/1.0.2"`.
    pub ns_version: Option<String>,
}

impl Header {
    /// Read the header out of a DJI Fly-written KMZ.
    pub fn from_template(kmz: &[u8]) -> Result<Header> {
        let files = zip::read(kmz)?;
        let mut h = Header::default();
        for (name, data) in &files {
            if !(name.ends_with("template.kml") || name.ends_with("waylines.wpml")) {
                continue;
            }
            let xml = String::from_utf8_lossy(data);
            h.drone_info = h
                .drone_info
                .or_else(|| outer(&xml, "wpml:droneInfo").map(str::to_string));
            h.payload_info = h
                .payload_info
                .or_else(|| outer(&xml, "wpml:payloadInfo").map(str::to_string));
            if h.ns_version.is_none() {
                for base in NS_BASES {
                    if let Some(i) = xml.find(base) {
                        let v: String = xml[i + base.len()..]
                            .chars()
                            .take_while(|c| c.is_ascii_digit() || *c == '.')
                            .collect();
                        if !v.is_empty() {
                            h.ns_version = Some(v);
                            break;
                        }
                    }
                }
            }
        }
        if h.drone_info.is_none() && h.payload_info.is_none() {
            bail!("that KMZ has no droneInfo or payloadInfo; is it a DJI Fly waypoint mission?");
        }
        Ok(h)
    }
}

// ---------------------------------------------------------------------------
// Tiny XML helpers (the files are machine-written and flat enough for this)
// ---------------------------------------------------------------------------

/// `<name>...</name>` including the tags.
fn outer<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let start = s.find(&format!("<{name}>"))?;
    let close = format!("</{name}>");
    let end = s[start..].find(&close)? + start + close.len();
    Some(&s[start..end])
}

/// The text inside the first `<name>`.
fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&format!("</{name}>"))? + start;
    Some(s[start..end].trim())
}

fn blocks<'a>(s: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find(&open) {
        let body = &rest[i + open.len()..];
        let Some(j) = body.find(&close) else { break };
        out.push(&body[..j]);
        rest = &body[j + close.len()..];
    }
    out
}

/// Every tag opens and closes in order (the only well-formedness we need to promise).
pub fn check_balanced(xml: &str) -> Result<()> {
    let mut stack: Vec<&str> = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        let after = &rest[i + 1..];
        let end = after.find('>').context("an XML tag is never closed")?;
        let t = &after[..end];
        rest = &after[end + 1..];
        if t.starts_with('?') || t.starts_with('!') || t.ends_with('/') {
            continue;
        }
        if let Some(name) = t.strip_prefix('/') {
            match stack.pop() {
                Some(top) if top == name.trim() => {}
                other => bail!("mismatched </{name}> (expected {other:?})"),
            }
        } else {
            stack.push(t.split_whitespace().next().unwrap_or(t));
        }
    }
    if let Some(open) = stack.last() {
        bail!("<{open}> is never closed");
    }
    Ok(())
}

/// Indented XML, two spaces per level, as DJI Fly writes it.
struct Xml {
    s: String,
}

impl Xml {
    fn line(&mut self, depth: usize, text: &str) {
        let _ = writeln!(self.s, "{:1$}{text}", "", depth * 2);
    }
    fn leaf(&mut self, depth: usize, name: &str, val: impl std::fmt::Display) {
        self.line(depth, &format!("<wpml:{name}>{val}</wpml:{name}>"));
    }
    fn open(&mut self, depth: usize, name: &str) {
        self.line(depth, &format!("<{name}>"));
    }
    fn close(&mut self, depth: usize, name: &str) {
        self.line(depth, &format!("</{name}>"));
    }
    /// A copied block (e.g. droneInfo), re-indented to `depth`.
    fn block(&mut self, depth: usize, raw: &str) {
        let mut d = depth;
        for l in raw
            .replace("><", ">\n<")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            if l.starts_with("</") {
                d = d.saturating_sub(1);
            }
            self.line(d, l);
            if l.starts_with('<') && !l.starts_with("</") && !l.contains("</") && !l.ends_with("/>")
            {
                d += 1;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Number formatting
// ---------------------------------------------------------------------------

/// A plain decimal, `dp` places at most, no trailing zeros, no exponent, no "-0".
pub fn num(x: f64, dp: usize) -> String {
    let mut s = format!("{x:.dp$}");
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if s == "-0" || s.is_empty() {
        "0".to_string()
    } else {
        s
    }
}

/// DJI wants headings in -180..180, and a literal 0 once failed to load on the Mavic 4 Pro, so 0 becomes 1.
pub fn wpml_heading(compass: f64) -> f64 {
    let mut h = compass.rem_euclid(360.0);
    if h > 180.0 {
        h -= 360.0;
    }
    if h.abs() < 0.5 {
        1.0
    } else {
        (h * 10.0).round() / 10.0
    }
}

/// DJI Fly's fixed-width form: longitude 9 places, latitude 8.
fn coord(w: &Wp) -> String {
    format!("{:.9},{:.8}", w.lon, w.lat)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

pub struct Opts {
    pub finish: Finish,
    /// Aim with DJI's point-of-interest heading instead of a computed angle per point.
    pub poi_heading: bool,
    /// Milliseconds since the epoch, for createTime/updateTime.
    pub now_ms: i64,
}

fn mission_config(x: &mut Xml, h: &Header, o: &Opts, speed: f64) {
    x.open(2, "wpml:missionConfig");
    x.leaf(3, "flyToWaylineMode", "safely");
    x.leaf(3, "finishAction", o.finish.wpml());
    x.leaf(3, "exitOnRCLost", "executeLostAction");
    x.leaf(3, "executeRCLostAction", "goBack");
    x.leaf(3, "globalTransitionalSpeed", num(speed, 2));
    match &h.drone_info {
        Some(d) => x.block(3, d),
        None => {
            x.open(3, "wpml:droneInfo");
            x.leaf(4, "droneEnumValue", DRONE_ENUM);
            x.leaf(4, "droneSubEnumValue", DRONE_SUB_ENUM);
            x.close(3, "wpml:droneInfo");
        }
    }
    if let Some(p) = &h.payload_info {
        x.block(3, p);
    }
    x.close(2, "wpml:missionConfig");
}

fn heading_param(x: &mut Xml, m: &Mission, w: &Wp, o: &Opts) {
    x.open(4, "wpml:waypointHeadingParam");
    if o.poi_heading {
        x.leaf(5, "waypointHeadingMode", "towardPOI");
        x.leaf(5, "waypointHeadingAngle", 0);
        x.leaf(
            5,
            "waypointPoiPoint",
            format!("{:.6},{:.6},0.000000", m.target.0, m.target.1),
        );
        x.leaf(5, "waypointHeadingAngleEnable", 0);
    } else {
        x.leaf(5, "waypointHeadingMode", "smoothTransition");
        x.leaf(5, "waypointHeadingAngle", num(wpml_heading(w.heading), 1));
        x.leaf(5, "waypointPoiPoint", "0.000000,0.000000,0.000000");
        x.leaf(5, "waypointHeadingAngleEnable", 1);
    }
    x.leaf(5, "waypointHeadingPathMode", "followBadArc");
    x.leaf(5, "waypointHeadingPoiIndex", 0);
    x.close(4, "wpml:waypointHeadingParam");
}

fn turn_mode(m: &Mission) -> &'static str {
    // DJI Fly wrote the Stop + Continuity form with damping 0 and curved lines.
    if m.smooth {
        "toPointAndPassWithContinuityCurvature"
    } else {
        "toPointAndStopWithContinuityCurvature"
    }
}

/// Smooth routes round each corner a little; the damping distance is kept
/// well under half of either neighbouring leg. Stopping points use 0, as DJI Fly does.
fn damping(m: &Mission, i: usize, dist: &[f64]) -> f64 {
    if !m.smooth {
        return 0.0;
    }
    let before = if i > 0 { dist[i - 1] } else { f64::MAX };
    let after = dist.get(i).copied().unwrap_or(f64::MAX);
    let d = before.min(after) / 3.0;
    if d.is_finite() {
        d.clamp(0.2, 5.0)
    } else {
        0.2
    }
}

/// One `<wpml:actionGroup>` holding one action, shaped like DJI Fly's.
fn action_group(
    x: &mut Xml,
    group_id: u32,
    start: usize,
    end: usize,
    action_id: u32,
    func: &str,
    params: &[(&str, String)],
) {
    x.open(4, "wpml:actionGroup");
    x.leaf(5, "actionGroupId", group_id);
    x.leaf(5, "actionGroupStartIndex", start);
    x.leaf(5, "actionGroupEndIndex", end);
    x.leaf(5, "actionGroupMode", "parallel");
    x.open(5, "wpml:actionTrigger");
    x.leaf(6, "actionTriggerType", "reachPoint");
    x.close(5, "wpml:actionTrigger");
    x.open(5, "wpml:action");
    x.leaf(6, "actionId", action_id);
    x.leaf(6, "actionActuatorFunc", func);
    x.open(6, "wpml:actionActuatorFuncParam");
    for (k, v) in params {
        x.leaf(7, k, v);
    }
    x.close(6, "wpml:actionActuatorFuncParam");
    x.close(5, "wpml:action");
    x.close(4, "wpml:actionGroup");
}

fn pitch_of(w: &Wp) -> String {
    num(w.pitch.clamp(-90.0, 35.0), 1)
}

fn leg_lengths(m: &Mission) -> Vec<f64> {
    let Some(first) = m.wps.first() else {
        return Vec::new();
    };
    let k = first.lat.to_radians().cos();
    m.wps
        .windows(2)
        .map(|w| {
            let dx = (w[1].lon - w[0].lon).to_radians() * 6_371_000.0 * k;
            let dy = (w[1].lat - w[0].lat).to_radians() * 6_371_000.0;
            let dz = w[1].alt_m - w[0].alt_m;
            (dx * dx + dy * dy + dz * dz).sqrt()
        })
        .collect()
}

fn mean_speed(m: &Mission) -> f64 {
    m.wps.iter().map(|w| w.speed).sum::<f64>() / m.wps.len().max(1) as f64
}

/// The two XML documents: (`template.kml`, `waylines.wpml`).
pub fn build(m: &Mission, h: &Header, o: &Opts) -> (String, String) {
    let ns = h.ns_version.as_deref().unwrap_or(DEFAULT_NS);
    let head = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<kml xmlns=\"http://www.opengis.net/kml/2.2\" xmlns:wpml=\"{NS_BASE}{ns}\">\n  <Document>\n"
    );
    let dist = leg_lengths(m);
    let speed = mean_speed(m);
    let straight = if m.smooth { 0 } else { 1 };

    // template.kml: DJI Fly keeps no waypoints here, only the header.
    let mut t = Xml { s: head.clone() };
    t.leaf(2, "author", "fly");
    t.leaf(2, "createTime", o.now_ms);
    t.leaf(2, "updateTime", o.now_ms);
    mission_config(&mut t, h, o, speed);
    t.s.push_str("  </Document>\n</kml>\n");

    // waylines.wpml: what the aircraft flies.
    let mut l = Xml { s: head };
    mission_config(&mut l, h, o, speed);
    l.open(2, "Folder");
    l.leaf(3, "templateId", 0);
    l.leaf(3, "executeHeightMode", "relativeToStartPoint");
    l.leaf(3, "waylineId", 0);
    // DJI Fly writes 0 for both and works them out itself.
    l.leaf(3, "distance", 0);
    l.leaf(3, "duration", 0);
    l.leaf(3, "autoFlightSpeed", num(speed, 2));
    let last = m.wps.len().saturating_sub(1);
    let mut action_id = 0u32;
    let mut next_id = || {
        action_id += 1;
        action_id
    };
    for (i, w) in m.wps.iter().enumerate() {
        l.open(3, "Placemark");
        l.open(4, "Point");
        l.open(5, "coordinates");
        l.line(6, &coord(w));
        l.close(5, "coordinates");
        l.close(4, "Point");
        l.leaf(4, "index", i);
        l.leaf(4, "executeHeight", num(w.alt_m, 2));
        l.leaf(4, "waypointSpeed", num(w.speed, 2));
        heading_param(&mut l, m, w, o);
        l.open(4, "wpml:waypointTurnParam");
        l.leaf(5, "waypointTurnMode", turn_mode(m));
        l.leaf(5, "waypointTurnDampingDist", num(damping(m, i, &dist), 2));
        l.close(4, "wpml:waypointTurnParam");
        l.leaf(4, "useStraightLine", straight);
        if i == 0 {
            action_group(
                &mut l,
                1,
                0,
                0,
                next_id(),
                "gimbalRotate",
                &[
                    ("gimbalHeadingYawBase", "aircraft".into()),
                    ("gimbalRotateMode", "absoluteAngle".into()),
                    ("gimbalPitchRotateEnable", "1".into()),
                    ("gimbalPitchRotateAngle", pitch_of(w)),
                    ("gimbalRollRotateEnable", "0".into()),
                    ("gimbalRollRotateAngle", "0".into()),
                    ("gimbalYawRotateEnable", "0".into()),
                    ("gimbalYawRotateAngle", "0".into()),
                    ("gimbalRotateTimeEnable", "0".into()),
                    ("gimbalRotateTime", "0".into()),
                    ("payloadPositionIndex", "0".into()),
                ],
            );
        }
        if i < last {
            action_group(
                &mut l,
                2,
                i,
                i + 1,
                next_id(),
                "gimbalEvenlyRotate",
                &[
                    ("gimbalPitchRotateAngle", pitch_of(&m.wps[i + 1])),
                    ("gimbalRollRotateAngle", "0".into()),
                    ("payloadPositionIndex", "0".into()),
                ],
            );
        }
        if let Some(a) = w.action {
            action_group(
                &mut l,
                3,
                i,
                i,
                next_id(),
                a.func(),
                &[("payloadPositionIndex", "0".into())],
            );
        }
        l.open(4, "wpml:waypointGimbalHeadingParam");
        l.leaf(5, "waypointGimbalPitchAngle", 0);
        l.leaf(5, "waypointGimbalYawAngle", 0);
        l.close(4, "wpml:waypointGimbalHeadingParam");
        l.close(3, "Placemark");
    }
    l.close(2, "Folder");
    l.s.push_str("  </Document>\n</kml>\n");
    (t.s, l.s)
}

/// The finished KMZ bytes. Both documents are checked for balanced tags first.
pub fn kmz(m: &Mission, h: &Header, o: &Opts) -> Result<Vec<u8>> {
    let (t, l) = build(m, h, o);
    check_balanced(&t).context("template.kml")?;
    check_balanced(&l).context("waylines.wpml")?;
    Ok(zip::write(&[
        ("wpmz/template.kml", t.as_bytes()),
        ("wpmz/waylines.wpml", l.as_bytes()),
    ]))
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedWp {
    pub index: usize,
    pub lon: f64,
    pub lat: f64,
    pub height: f64,
    pub speed: Option<f64>,
    pub heading: Option<f64>,
    pub pitch: Option<f64>,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub drone_enum: Option<String>,
    pub payload_enum: Option<String>,
    pub height_mode: Option<String>,
    pub finish: Option<String>,
    pub files: Vec<String>,
    pub wps: Vec<ParsedWp>,
}

impl Parsed {
    /// Straight-line length through the points (3-D), metres.
    pub fn distance_m(&self) -> f64 {
        let Some(first) = self.wps.first() else {
            return 0.0;
        };
        let k = first.lat.to_radians().cos();
        self.wps
            .windows(2)
            .map(|w| {
                let dx = (w[1].lon - w[0].lon).to_radians() * 6_371_000.0 * k;
                let dy = (w[1].lat - w[0].lat).to_radians() * 6_371_000.0;
                let dz = w[1].height - w[0].height;
                (dx * dx + dy * dy + dz * dz).sqrt()
            })
            .sum()
    }
}

/// Read a waypoint KMZ (ours or DJI Fly's). Uses `waylines.wpml`, else `template.kml`.
pub fn parse_kmz(bytes: &[u8]) -> Result<Parsed> {
    let files = zip::read(bytes)?;
    let mut p = Parsed {
        files: files.iter().map(|(n, _)| n.clone()).collect(),
        ..Parsed::default()
    };
    let pick = |suffix: &str| {
        files
            .iter()
            .find(|(n, _)| n.ends_with(suffix))
            .map(|(_, d)| String::from_utf8_lossy(d).to_string())
    };
    let xml = pick("waylines.wpml")
        .or_else(|| pick("template.kml"))
        .context("the KMZ has neither wpmz/waylines.wpml nor wpmz/template.kml")?;
    check_balanced(&xml).context("the mission XML is damaged")?;
    p.drone_enum = tag(&xml, "wpml:droneEnumValue").map(str::to_string);
    p.payload_enum = tag(&xml, "wpml:payloadEnumValue").map(str::to_string);
    p.finish = tag(&xml, "wpml:finishAction").map(str::to_string);
    p.height_mode = tag(&xml, "wpml:executeHeightMode")
        .or_else(|| tag(&xml, "wpml:heightMode"))
        .map(str::to_string);
    let mut tilts: Vec<(usize, f64)> = Vec::new();
    for b in blocks(&xml, "Placemark") {
        let c = tag(b, "coordinates").context("a waypoint has no coordinates")?;
        let mut it = c.split(',').map(|v| v.trim().parse::<f64>());
        let (Some(Ok(lon)), Some(Ok(lat))) = (it.next(), it.next()) else {
            bail!("bad coordinates `{c}`")
        };
        let f = |name: &str| tag(b, name).and_then(|v| v.parse::<f64>().ok());
        p.wps.push(ParsedWp {
            index: tag(b, "wpml:index")
                .and_then(|v| v.parse().ok())
                .unwrap_or(p.wps.len()),
            lon,
            lat,
            height: f("wpml:executeHeight")
                .or_else(|| f("wpml:height"))
                .unwrap_or(0.0),
            speed: f("wpml:waypointSpeed"),
            heading: f("wpml:waypointHeadingAngle"),
            pitch: f("wpml:waypointGimbalPitchAngle"),
            actions: blocks(b, "wpml:actionActuatorFunc")
                .into_iter()
                .map(|a| a.trim().to_string())
                .collect(),
        });
        // DJI Fly sets the camera tilt with actions: `gimbalRotate` at its own point,
        // `gimbalEvenlyRotate` as the tilt reached at the END of its group.
        for g in blocks(b, "wpml:actionGroup") {
            let (Some(func), Some(angle)) = (
                tag(g, "wpml:actionActuatorFunc"),
                tag(g, "wpml:gimbalPitchRotateAngle").and_then(|v| v.parse::<f64>().ok()),
            ) else {
                continue;
            };
            let idx = |n: &str| tag(g, n).and_then(|v| v.parse::<usize>().ok());
            let at = match func {
                "gimbalRotate" => idx("wpml:actionGroupStartIndex"),
                "gimbalEvenlyRotate" => idx("wpml:actionGroupEndIndex"),
                _ => None,
            };
            if let Some(at) = at {
                tilts.push((at, angle));
            }
        }
    }
    for (at, angle) in tilts {
        if let Some(w) = p.wps.iter_mut().find(|w| w.index == at) {
            w.pitch = Some(angle);
        }
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::super::geom::{Area, tests::rect_rings};
    use super::super::plan::{self, Action, FT, Kind, MPH, Params};
    use super::*;

    const REF_TEMPLATE: &str = include_str!("../../tests/fixtures/wpml/template.kml");
    const REF_WAYLINES: &str = include_str!("../../tests/fixtures/wpml/waylines.wpml");

    fn mission(kind: Kind) -> Mission {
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
        plan::build(kind, &a, &pr)
    }

    fn opts() -> Opts {
        Opts {
            finish: Finish::Hover,
            poi_heading: false,
            now_ms: 1_800_000_000_000,
        }
    }

    /// Element tree as `depth name[sorted attribute names]`, in document order, values ignored.
    fn shape(xml: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut depth = 0usize;
        let mut rest = xml;
        while let Some(i) = rest.find('<') {
            let after = &rest[i + 1..];
            let end = after.find('>').unwrap();
            let t = &after[..end];
            rest = &after[end + 1..];
            if t.starts_with('?') || t.starts_with('!') {
                continue;
            }
            if t.starts_with('/') {
                depth -= 1;
                continue;
            }
            let self_closing = t.ends_with('/');
            let mut parts = t.trim_end_matches('/').split_whitespace();
            let name = parts.next().unwrap();
            let mut attrs: Vec<&str> = parts.map(|a| a.split('=').next().unwrap()).collect();
            attrs.sort_unstable();
            out.push(format!("{depth} {name}[{}]", attrs.join(",")));
            if !self_closing {
                depth += 1;
            }
        }
        out
    }

    /// 17 points like the DJI Fly reference, no photo/record actions.
    fn comparable() -> Mission {
        let mut m = mission(Kind::Grid);
        m.smooth = false;
        m.wps.truncate(17);
        while m.wps.len() < 17 {
            m.wps.push(m.wps[0].clone());
        }
        for w in &mut m.wps {
            w.action = None;
        }
        m
    }

    #[test]
    fn fixture_has_only_fictional_coordinates() {
        for x in [REF_TEMPLATE, REF_WAYLINES] {
            assert!(
                !x.contains("32.03") && !x.contains("109.96"),
                "real coordinates in the fixture"
            );
        }
        for c in blocks(REF_WAYLINES, "coordinates") {
            let (lon, lat) = c.trim().split_once(',').unwrap();
            let (lon, lat): (f64, f64) = (lon.parse().unwrap(), lat.parse().unwrap());
            assert!(
                (lat - 31.91).abs() < 0.01 && (lon + 110.01).abs() < 0.01,
                "{c}"
            );
        }
    }

    #[test]
    fn element_tree_matches_a_real_dji_fly_mission() {
        let m = comparable();
        let (t, l) = build(&m, &Header::default(), &opts());
        assert_eq!(shape(&t), shape(REF_TEMPLATE), "template.kml");
        assert_eq!(shape(&l), shape(REF_WAYLINES), "waylines.wpml");
        // Same line count, i.e. the same indentation and one element per line.
        assert_eq!(l.lines().count(), REF_WAYLINES.lines().count());
        assert_eq!(t.lines().count(), REF_TEMPLATE.lines().count());
    }

    #[test]
    fn fixed_values_match_the_reference_exactly() {
        let m = comparable();
        let mut o = opts();
        o.finish = Finish::Rth;
        let (t, l) = build(&m, &Header::default(), &o);
        let first = |s: &str, n: &str| tag(s, n).map(str::to_string);
        for name in [
            "wpml:flyToWaylineMode",
            "wpml:finishAction",
            "wpml:exitOnRCLost",
            "wpml:executeRCLostAction",
            "wpml:droneEnumValue",
            "wpml:droneSubEnumValue",
        ] {
            assert_eq!(first(&l, name), first(REF_WAYLINES, name), "{name}");
            assert_eq!(first(&t, name), first(REF_TEMPLATE, name), "{name}");
        }
        assert_eq!(first(&t, "wpml:author").as_deref(), Some("fly"));
        assert_eq!(
            first(&l, "wpml:executeHeightMode"),
            first(REF_WAYLINES, "wpml:executeHeightMode")
        );
        for s in [&t, &l] {
            assert!(s.contains("xmlns:wpml=\"http://www.uav.com/wpmz/1.0.2\""));
            assert!(!s.contains("payloadInfo"));
        }
        assert!(t.starts_with(REF_TEMPLATE.lines().next().unwrap()));
        assert!(
            !t.contains("Placemark"),
            "DJI Fly keeps waypoints out of template.kml"
        );
        // Coordinates: longitude 9 places, latitude 8, like the reference.
        let ours = blocks(&l, "coordinates")[0].trim().to_string();
        let theirs = blocks(REF_WAYLINES, "coordinates")[0].trim().to_string();
        let places = |c: &str| {
            c.split(',')
                .map(|v| v.split('.').nth(1).unwrap().len())
                .collect::<Vec<_>>()
        };
        assert_eq!(places(&ours), places(&theirs));
        // Same literal numbers where the settings agree: stop at each point, 0 damping, curved lines.
        for name in [
            "wpml:waypointTurnMode",
            "wpml:waypointTurnDampingDist",
            "wpml:waypointPoiPoint",
            "wpml:waypointHeadingPathMode",
            "wpml:waypointHeadingPoiIndex",
            "wpml:waypointGimbalPitchAngle",
        ] {
            assert_eq!(first(&l, name), first(REF_WAYLINES, name), "{name}");
        }
    }

    #[test]
    fn gimbal_actions_have_the_reference_shape() {
        let mut m = comparable();
        for w in &mut m.wps {
            w.pitch = -90.0;
        }
        let (_, l) = build(&m, &Header::default(), &opts());
        let g = |s: &str| -> Vec<String> {
            blocks(s, "wpml:actionGroup")
                .iter()
                .map(|b| format!("<g>{}", b.split_whitespace().collect::<String>()))
                .collect()
        };
        // Reference action groups are written with `-90`; ours with the same pitch are identical.
        assert_eq!(g(&l), g(REF_WAYLINES));
    }

    #[test]
    fn kmz_holds_both_files_and_round_trips() {
        let m = mission(Kind::Orbit);
        let bytes = kmz(&m, &Header::default(), &opts()).unwrap();
        let files = zip::read(&bytes).unwrap();
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["wpmz/template.kml", "wpmz/waylines.wpml"],
            "two entries, no directory entry"
        );
        for (n, d) in &files {
            let xml = String::from_utf8(d.clone()).unwrap();
            assert!(
                xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
                "{n}"
            );
            check_balanced(&xml).unwrap();
            for bad in ["NaN", "inf", "e-", "E-"] {
                assert!(!xml.contains(bad), "{n} contains {bad}");
            }
        }
        let p = parse_kmz(&bytes).unwrap();
        assert_eq!(p.wps.len(), m.wps.len());
        assert_eq!(p.drone_enum.as_deref(), Some("68"));
        assert_eq!(p.payload_enum, None);
        assert_eq!(p.height_mode.as_deref(), Some("relativeToStartPoint"));
        assert_eq!(p.finish.as_deref(), Some("noAction"));
        for (a, b) in p.wps.iter().zip(&m.wps) {
            assert!((a.lat - b.lat).abs() < 1e-7 && (a.lon - b.lon).abs() < 1e-7);
            assert!((a.height - b.alt_m).abs() < 0.01);
            assert!((a.speed.unwrap() - b.speed).abs() < 0.01);
            assert!(
                (a.pitch.unwrap() - b.pitch.clamp(-90.0, 35.0)).abs() < 0.06,
                "tilt survives the action encoding"
            );
            assert!(a.heading.unwrap().is_finite());
        }
        assert!(p.distance_m() > 100.0);
    }

    #[test]
    fn the_reference_mission_itself_parses() {
        let z = zip::write(&[
            ("wpmz/template.kml", REF_TEMPLATE.as_bytes()),
            ("wpmz/waylines.wpml", REF_WAYLINES.as_bytes()),
        ]);
        let p = parse_kmz(&z).unwrap();
        assert_eq!(p.wps.len(), 17);
        assert_eq!(p.drone_enum.as_deref(), Some("68"));
        assert_eq!(p.finish.as_deref(), Some("goHome"));
        assert!(p.wps.iter().all(|w| w.pitch == Some(-90.0)));
        assert!((p.wps[0].lon + 110.01).abs() < 1e-9 && (p.wps[0].lat - 31.91).abs() < 1e-9);
        let h = Header::from_template(&z).unwrap();
        assert_eq!(h.ns_version.as_deref(), Some("1.0.2"));
        assert!(h.payload_info.is_none());
        // Re-using it as a template reproduces the same droneInfo block.
        let (t, _) = build(&comparable(), &h, &opts());
        assert_eq!(shape(&t), shape(REF_TEMPLATE));
        assert_eq!(tag(&t, "wpml:droneEnumValue"), Some("68"));
    }

    #[test]
    fn number_formatting_is_plain_decimal() {
        assert_eq!(num(60.96, 2), "60.96");
        assert_eq!(num(5.0, 2), "5");
        assert_eq!(num(-0.0001, 2), "0");
        assert_eq!(num(-110.0123456789, 8), "-110.01234568");
        assert_eq!(num(1e-9, 8), "0");
        assert!(!num(123456789.5, 2).contains('e'));
    }

    #[test]
    fn headings_are_numeric_in_range_and_never_exactly_zero() {
        assert_eq!(wpml_heading(0.0), 1.0);
        assert_eq!(wpml_heading(360.0), 1.0);
        assert_eq!(wpml_heading(90.0), 90.0);
        assert_eq!(wpml_heading(270.0), -90.0);
        assert_eq!(wpml_heading(181.0), -179.0);
        assert_eq!(wpml_heading(180.0), 180.0);
        for k in -720..=720 {
            let h = wpml_heading(f64::from(k) * 0.5);
            assert!(
                (-180.0..=180.0).contains(&h) && h.abs() >= 1.0 - 1e-9 || h.abs() >= 0.5,
                "{k}: {h}"
            );
        }
    }

    #[test]
    fn our_actions_are_extra_groups_after_the_gimbal_ones() {
        let (_, l) = build(&mission(Kind::Orbit), &Header::default(), &opts());
        assert_eq!(
            l.matches("<wpml:actionActuatorFunc>startRecord<").count(),
            1
        );
        assert_eq!(l.matches("<wpml:actionActuatorFunc>stopRecord<").count(), 1);
        assert_eq!(
            l.matches("<wpml:actionActuatorFunc>gimbalRotate<").count(),
            1,
            "one absolute tilt, at the first point"
        );
        let n = blocks(&l, "Placemark").len();
        assert_eq!(
            l.matches("<wpml:actionActuatorFunc>gimbalEvenlyRotate<")
                .count(),
            n - 1
        );
        // Action ids are 1, 2, 3, ... in file order.
        let ids: Vec<u32> = blocks(&l, "wpml:actionId")
            .iter()
            .map(|v| v.parse().unwrap())
            .collect();
        assert_eq!(ids, (1..=ids.len() as u32).collect::<Vec<_>>());
        let (_, g) = build(&mission(Kind::Grid), &Header::default(), &opts());
        let n = blocks(&g, "Placemark").len();
        assert_eq!(
            g.matches("<wpml:actionActuatorFunc>takePhoto<").count(),
            n,
            "one photo per grid point"
        );
        assert!(g.contains("<wpml:useStraightLine>1<") && g.contains("toPointAndStop"));
        let mut m = mission(Kind::Grid);
        m.wps[0].action = Some(Action::TakePhoto);
        let (_, one) = build(&m, &Header::default(), &opts());
        assert!(one.contains("<wpml:actionGroupId>3<"));
    }

    #[test]
    fn poi_heading_mode_writes_the_target() {
        let m = mission(Kind::Orbit);
        let mut o = opts();
        o.poi_heading = true;
        let (_, l) = build(&m, &Header::default(), &o);
        assert!(l.contains("<wpml:waypointHeadingMode>towardPOI<"));
        assert!(l.contains(&format!(
            "<wpml:waypointPoiPoint>{:.6},{:.6},0.000000<",
            m.target.0, m.target.1
        )));
        assert!(l.contains("<wpml:waypointHeadingAngleEnable>0<"));
    }

    #[test]
    fn without_a_template_the_mavic_4_pro_defaults_are_written() {
        let (t, l) = build(&mission(Kind::Orbit), &Header::default(), &opts());
        for s in [&t, &l] {
            assert!(
                s.contains("<wpml:droneEnumValue>68<") && s.contains("<wpml:droneSubEnumValue>0<")
            );
            assert!(s.contains("wpmz/1.0.2"));
        }
    }

    #[test]
    fn header_is_copied_from_a_template_kmz() {
        let m = mission(Kind::Orbit);
        let h = Header {
            drone_info: Some("<wpml:droneInfo><wpml:droneEnumValue>99</wpml:droneEnumValue><wpml:droneSubEnumValue>1</wpml:droneSubEnumValue></wpml:droneInfo>".into()),
            payload_info: Some("<wpml:payloadInfo><wpml:payloadEnumValue>88</wpml:payloadEnumValue><wpml:payloadSubEnumValue>0</wpml:payloadSubEnumValue><wpml:payloadPositionIndex>0</wpml:payloadPositionIndex></wpml:payloadInfo>".into()),
            ns_version: Some("1.0.9".into()),
        };
        let bytes = kmz(&m, &h, &opts()).unwrap();
        let p = parse_kmz(&bytes).unwrap();
        assert_eq!(
            (p.drone_enum.as_deref(), p.payload_enum.as_deref()),
            (Some("99"), Some("88"))
        );
        let got = Header::from_template(&bytes).unwrap();
        assert_eq!(got.ns_version.as_deref(), Some("1.0.9"));
        assert!(got.drone_info.unwrap().contains("99") && got.payload_info.unwrap().contains("88"));
        // The older `www.dji.com` host is still read from templates.
        let old = zip::write(&[("wpmz/template.kml", b"<kml xmlns:wpml=\"http://www.dji.com/wpmz/1.0.6\"><wpml:droneInfo><wpml:droneEnumValue>7</wpml:droneEnumValue></wpml:droneInfo></kml>")]);
        assert_eq!(
            Header::from_template(&old).unwrap().ns_version.as_deref(),
            Some("1.0.6")
        );
        let junk = zip::write(&[("readme.txt", b"hello")]);
        assert!(Header::from_template(&junk).is_err());
    }

    #[test]
    fn balanced_checker_catches_damage() {
        assert!(check_balanced("<a><b>1</b><c/></a>").is_ok());
        assert!(check_balanced("<a><b></a>").is_err());
        assert!(check_balanced("<a><b>1</b>").is_err());
    }
}
