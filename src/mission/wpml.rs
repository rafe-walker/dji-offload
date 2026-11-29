//! DJI Fly waypoint missions: write and read KMZ files in DJI's WPML format.
//!
//! A KMZ is a ZIP holding `wpmz/template.kml` (the editable template) and
//! `wpmz/waylines.wpml` (what the aircraft flies). Both carry the same
//! points and must agree.
//!
//! WHAT IS CONFIRMED AND WHAT IS NOT (research, 2026-11-28):
//! - Confirmed from sources: the file is a KMZ with those two files; DJI Fly
//!   loads KMZs written by other tools (Litchi Hub, Dronelink, WaypointMap);
//!   it applies one action per waypoint; interval photo/video is ignored;
//!   NaN headings make it fail; heading 0 once failed to load (1 works).
//! - NOT confirmed: the Mavic 4 Pro `droneEnumValue` / `payloadEnumValue`
//!   (DJI's published table lists only enterprise aircraft), the exact set
//!   of tags DJI Fly accepts, and the namespace version. The element layout
//!   below follows the WPML spec as remembered, not a fetched copy.
//!   So the header (`droneInfo`, `payloadInfo`, namespace version) is copied
//!   from a template KMZ that DJI Fly itself wrote, never guessed. Without a
//!   template those blocks are left out and the plan says so.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;

use super::plan::{Mission, Wp};
use super::zip;

/// Namespace version used when no template says otherwise. [unconfirmed]
pub const DEFAULT_NS: &str = "1.0.6";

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

/// What is copied from a DJI Fly-written template.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Header {
    /// `<wpml:droneInfo>...</wpml:droneInfo>` exactly as DJI Fly wrote it.
    pub drone_info: Option<String>,
    pub payload_info: Option<String>,
    /// `1.0.6` in `xmlns:wpml="http://www.dji.com/wpmz/1.0.6"`.
    pub ns_version: Option<String>,
}

impl Header {
    pub fn is_verified(&self) -> bool {
        self.drone_info.is_some() && self.payload_info.is_some()
    }

    /// Read the header out of a DJI Fly-written KMZ.
    pub fn from_template(kmz: &[u8]) -> Result<Header> {
        let files = zip::read(kmz)?;
        let mut h = Header::default();
        for (name, data) in &files {
            if !(name.ends_with("template.kml") || name.ends_with("waylines.wpml")) {
                continue;
            }
            let xml = String::from_utf8_lossy(data);
            h.drone_info = h.drone_info.or_else(|| outer(&xml, "wpml:droneInfo").map(str::to_string));
            h.payload_info = h.payload_info.or_else(|| outer(&xml, "wpml:payloadInfo").map(str::to_string));
            if h.ns_version.is_none()
                && let Some(i) = xml.find("http://www.dji.com/wpmz/")
            {
                let v: String = xml[i + "http://www.dji.com/wpmz/".len()..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                if !v.is_empty() {
                    h.ns_version = Some(v);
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

// ---------------------------------------------------------------------------
// Number formatting
// ---------------------------------------------------------------------------

/// A plain decimal, `dp` places at most, no trailing zeros, no exponent, no "-0".
pub fn num(x: f64, dp: usize) -> String {
    let mut s = format!("{x:.dp$}");
    if s.contains('.') {
        s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if s == "-0" || s.is_empty() { "0".to_string() } else { s }
}

/// DJI wants headings in -180..180, and a literal 0 once failed to load on the Mavic 4 Pro, so 0 becomes 1.
pub fn wpml_heading(compass: f64) -> f64 {
    let mut h = compass.rem_euclid(360.0);
    if h > 180.0 {
        h -= 360.0;
    }
    if h.abs() < 0.5 { 1.0 } else { (h * 10.0).round() / 10.0 }
}

fn coord(w: &Wp) -> String {
    format!("{},{}", num(w.lon, 8), num(w.lat, 8))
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
    pub distance_m: f64,
    pub duration_s: f64,
}

fn mission_config(h: &Header, o: &Opts, speed: f64) -> String {
    let mut s = String::new();
    s.push_str("  <wpml:missionConfig>\n");
    s.push_str("   <wpml:flyToWaylineMode>safely</wpml:flyToWaylineMode>\n");
    let _ = writeln!(s, "   <wpml:finishAction>{}</wpml:finishAction>", o.finish.wpml());
    s.push_str("   <wpml:exitOnRCLost>executeLostAction</wpml:exitOnRCLost>\n");
    s.push_str("   <wpml:executeRCLostAction>goBack</wpml:executeRCLostAction>\n");
    let _ = writeln!(s, "   <wpml:globalTransitionalSpeed>{}</wpml:globalTransitionalSpeed>", num(speed, 2));
    if let Some(d) = &h.drone_info {
        let _ = writeln!(s, "   {d}");
    }
    if let Some(p) = &h.payload_info {
        let _ = writeln!(s, "   {p}");
    }
    s.push_str("  </wpml:missionConfig>\n");
    s
}

fn heading_param(m: &Mission, w: &Wp, o: &Opts) -> String {
    if o.poi_heading {
        format!(
            "<wpml:waypointHeadingParam><wpml:waypointHeadingMode>towardPOI</wpml:waypointHeadingMode><wpml:waypointHeadingAngle>0</wpml:waypointHeadingAngle><wpml:waypointPoiPoint>{},{},0</wpml:waypointPoiPoint><wpml:waypointHeadingPathMode>followBadArc</wpml:waypointHeadingPathMode></wpml:waypointHeadingParam>",
            num(m.target.0, 6),
            num(m.target.1, 6)
        )
    } else {
        format!(
            "<wpml:waypointHeadingParam><wpml:waypointHeadingMode>smoothTransition</wpml:waypointHeadingMode><wpml:waypointHeadingAngle>{}</wpml:waypointHeadingAngle><wpml:waypointPoiPoint>0.000000,0.000000,0.000000</wpml:waypointPoiPoint><wpml:waypointHeadingPathMode>followBadArc</wpml:waypointHeadingPathMode></wpml:waypointHeadingParam>",
            num(wpml_heading(w.heading), 1)
        )
    }
}

/// Smooth routes round each corner a little; the damping distance is kept
/// well under half of either neighbouring leg.
fn damping(m: &Mission, i: usize, dist: &[f64]) -> f64 {
    if !m.smooth {
        return 0.2;
    }
    let before = if i > 0 { dist[i - 1] } else { f64::MAX };
    let after = dist.get(i).copied().unwrap_or(f64::MAX);
    let d = before.min(after) / 3.0;
    if d.is_finite() { d.clamp(0.2, 5.0) } else { 0.2 }
}

fn turn_param(m: &Mission, i: usize, dist: &[f64]) -> String {
    let mode = if m.smooth { "toPointAndPassWithContinuityCurvature" } else { "toPointAndStopWithDiscontinuityCurvature" };
    format!(
        "<wpml:waypointTurnParam><wpml:waypointTurnMode>{mode}</wpml:waypointTurnMode><wpml:waypointTurnDampingDist>{}</wpml:waypointTurnDampingDist></wpml:waypointTurnParam>",
        num(damping(m, i, dist), 2)
    )
}

fn action_group(w: &Wp, i: usize) -> String {
    let Some(a) = w.action else { return String::new() };
    format!(
        "    <wpml:actionGroup>\n     <wpml:actionGroupId>{i}</wpml:actionGroupId>\n     <wpml:actionGroupStartIndex>{i}</wpml:actionGroupStartIndex>\n     <wpml:actionGroupEndIndex>{i}</wpml:actionGroupEndIndex>\n     <wpml:actionGroupMode>sequence</wpml:actionGroupMode>\n     <wpml:actionTrigger><wpml:actionTriggerType>reachPoint</wpml:actionTriggerType></wpml:actionTrigger>\n     <wpml:action><wpml:actionId>0</wpml:actionId><wpml:actionActuatorFunc>{}</wpml:actionActuatorFunc><wpml:actionActuatorFuncParam><wpml:payloadPositionIndex>0</wpml:payloadPositionIndex></wpml:actionActuatorFuncParam></wpml:action>\n    </wpml:actionGroup>\n",
        a.func()
    )
}

fn gimbal_param(w: &Wp) -> String {
    format!(
        "<wpml:waypointGimbalHeadingParam><wpml:waypointGimbalPitchAngle>{}</wpml:waypointGimbalPitchAngle><wpml:waypointGimbalYawAngle>0</wpml:waypointGimbalYawAngle></wpml:waypointGimbalHeadingParam>",
        num(w.pitch.clamp(-90.0, 35.0), 1)
    )
}

fn leg_lengths(m: &Mission) -> Vec<f64> {
    let Some(first) = m.wps.first() else { return Vec::new() };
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

fn mean_alt(m: &Mission) -> f64 {
    m.wps.iter().map(|w| w.alt_m).sum::<f64>() / m.wps.len().max(1) as f64
}

/// The two XML documents: (`template.kml`, `waylines.wpml`).
pub fn build(m: &Mission, h: &Header, o: &Opts) -> (String, String) {
    let ns = h.ns_version.as_deref().unwrap_or(DEFAULT_NS);
    let head = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<kml xmlns=\"http://www.opengis.net/kml/2.2\" xmlns:wpml=\"http://www.dji.com/wpmz/{ns}\">\n <Document>\n"
    );
    let dist = leg_lengths(m);
    let speed = mean_speed(m);
    let straight = if m.smooth { 0 } else { 1 };

    // template.kml
    let mut t = head.clone();
    let _ = writeln!(t, "  <wpml:createTime>{}</wpml:createTime>\n  <wpml:updateTime>{}</wpml:updateTime>", o.now_ms, o.now_ms);
    t.push_str(&mission_config(h, o, speed));
    t.push_str("  <Folder>\n   <wpml:templateType>waypoint</wpml:templateType>\n   <wpml:templateId>0</wpml:templateId>\n");
    t.push_str("   <wpml:waylineCoordinateSysParam><wpml:coordinateMode>WGS84</wpml:coordinateMode><wpml:heightMode>relativeToStartPoint</wpml:heightMode></wpml:waylineCoordinateSysParam>\n");
    let _ = writeln!(t, "   <wpml:autoFlightSpeed>{}</wpml:autoFlightSpeed>", num(speed, 2));
    let _ = writeln!(t, "   <wpml:globalHeight>{}</wpml:globalHeight>", num(mean_alt(m), 2));
    t.push_str("   <wpml:caliFlightEnable>0</wpml:caliFlightEnable>\n   <wpml:gimbalPitchMode>usePointSetting</wpml:gimbalPitchMode>\n");
    t.push_str("   <wpml:globalWaypointHeadingParam><wpml:waypointHeadingMode>smoothTransition</wpml:waypointHeadingMode><wpml:waypointHeadingAngle>1</wpml:waypointHeadingAngle><wpml:waypointPoiPoint>0.000000,0.000000,0.000000</wpml:waypointPoiPoint><wpml:waypointHeadingPathMode>followBadArc</wpml:waypointHeadingPathMode></wpml:globalWaypointHeadingParam>\n");
    let _ = writeln!(
        t,
        "   <wpml:globalWaypointTurnMode>{}</wpml:globalWaypointTurnMode>\n   <wpml:globalUseStraightLine>{straight}</wpml:globalUseStraightLine>",
        if m.smooth { "toPointAndPassWithContinuityCurvature" } else { "toPointAndStopWithDiscontinuityCurvature" }
    );
    for (i, w) in m.wps.iter().enumerate() {
        let _ = write!(
            t,
            "   <Placemark>\n    <Point><coordinates>{}</coordinates></Point>\n    <wpml:index>{i}</wpml:index>\n    <wpml:ellipsoidHeight>{h}</wpml:ellipsoidHeight>\n    <wpml:height>{h}</wpml:height>\n    <wpml:useGlobalHeight>0</wpml:useGlobalHeight>\n    <wpml:useGlobalSpeed>0</wpml:useGlobalSpeed>\n    <wpml:waypointSpeed>{}</wpml:waypointSpeed>\n    <wpml:useGlobalHeadingParam>0</wpml:useGlobalHeadingParam>\n    {}\n    <wpml:useGlobalTurnParam>0</wpml:useGlobalTurnParam>\n    {}\n    <wpml:useStraightLine>{straight}</wpml:useStraightLine>\n{}    {}\n   </Placemark>\n",
            coord(w),
            num(w.speed, 2),
            heading_param(m, w, o),
            turn_param(m, i, &dist),
            action_group(w, i),
            gimbal_param(w),
            h = num(w.alt_m, 2),
        );
    }
    t.push_str("  </Folder>\n </Document>\n</kml>\n");

    // waylines.wpml
    let mut l = head;
    l.push_str(&mission_config(h, o, speed));
    let _ = write!(
        l,
        "  <Folder>\n   <wpml:templateId>0</wpml:templateId>\n   <wpml:executeHeightMode>relativeToStartPoint</wpml:executeHeightMode>\n   <wpml:waylineId>0</wpml:waylineId>\n   <wpml:distance>{}</wpml:distance>\n   <wpml:duration>{}</wpml:duration>\n   <wpml:autoFlightSpeed>{}</wpml:autoFlightSpeed>\n",
        num(o.distance_m, 2),
        num(o.duration_s, 1),
        num(speed, 2)
    );
    for (i, w) in m.wps.iter().enumerate() {
        let _ = write!(
            l,
            "   <Placemark>\n    <Point><coordinates>{}</coordinates></Point>\n    <wpml:index>{i}</wpml:index>\n    <wpml:executeHeight>{}</wpml:executeHeight>\n    <wpml:waypointSpeed>{}</wpml:waypointSpeed>\n    {}\n    {}\n    <wpml:useStraightLine>{straight}</wpml:useStraightLine>\n{}    {}\n   </Placemark>\n",
            coord(w),
            num(w.alt_m, 2),
            num(w.speed, 2),
            heading_param(m, w, o),
            turn_param(m, i, &dist),
            action_group(w, i),
            gimbal_param(w),
        );
    }
    l.push_str("  </Folder>\n </Document>\n</kml>\n");
    (t, l)
}

/// The finished KMZ bytes. Both documents are checked for balanced tags first.
pub fn kmz(m: &Mission, h: &Header, o: &Opts) -> Result<Vec<u8>> {
    let (t, l) = build(m, h, o);
    check_balanced(&t).context("template.kml")?;
    check_balanced(&l).context("waylines.wpml")?;
    Ok(zip::write(&[("wpmz/template.kml", t.as_bytes()), ("wpmz/waylines.wpml", l.as_bytes())]))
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
        let Some(first) = self.wps.first() else { return 0.0 };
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
    let mut p = Parsed { files: files.iter().map(|(n, _)| n.clone()).collect(), ..Parsed::default() };
    let pick = |suffix: &str| files.iter().find(|(n, _)| n.ends_with(suffix)).map(|(_, d)| String::from_utf8_lossy(d).to_string());
    let xml = pick("waylines.wpml").or_else(|| pick("template.kml")).context("the KMZ has neither wpmz/waylines.wpml nor wpmz/template.kml")?;
    check_balanced(&xml).context("the mission XML is damaged")?;
    p.drone_enum = tag(&xml, "wpml:droneEnumValue").map(str::to_string);
    p.payload_enum = tag(&xml, "wpml:payloadEnumValue").map(str::to_string);
    p.finish = tag(&xml, "wpml:finishAction").map(str::to_string);
    p.height_mode = tag(&xml, "wpml:executeHeightMode").or_else(|| tag(&xml, "wpml:heightMode")).map(str::to_string);
    for b in blocks(&xml, "Placemark") {
        let c = tag(b, "coordinates").context("a waypoint has no coordinates")?;
        let mut it = c.split(',').map(|v| v.trim().parse::<f64>());
        let (Some(Ok(lon)), Some(Ok(lat))) = (it.next(), it.next()) else { bail!("bad coordinates `{c}`") };
        let f = |name: &str| tag(b, name).and_then(|v| v.parse::<f64>().ok());
        p.wps.push(ParsedWp {
            index: tag(b, "wpml:index").and_then(|v| v.parse().ok()).unwrap_or(p.wps.len()),
            lon,
            lat,
            height: f("wpml:executeHeight").or_else(|| f("wpml:height")).unwrap_or(0.0),
            speed: f("wpml:waypointSpeed"),
            heading: f("wpml:waypointHeadingAngle"),
            pitch: f("wpml:waypointGimbalPitchAngle"),
            actions: blocks(b, "wpml:actionActuatorFunc").into_iter().map(|a| a.trim().to_string()).collect(),
        });
    }
    Ok(p)
}


#[cfg(test)]
mod tests {
    use super::super::geom::{Area, tests::rect_rings};
    use super::super::plan::{self, FT, Kind, MPH, Params};
    use super::*;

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
        Opts { finish: Finish::Hover, poi_heading: false, now_ms: 1_800_000_000_000, distance_m: 250.0, duration_s: 90.0 }
    }

    fn header() -> Header {
        Header {
            drone_info: Some("<wpml:droneInfo><wpml:droneEnumValue>99</wpml:droneEnumValue><wpml:droneSubEnumValue>1</wpml:droneSubEnumValue></wpml:droneInfo>".into()),
            payload_info: Some("<wpml:payloadInfo><wpml:payloadEnumValue>88</wpml:payloadEnumValue><wpml:payloadSubEnumValue>0</wpml:payloadSubEnumValue><wpml:payloadPositionIndex>0</wpml:payloadPositionIndex></wpml:payloadInfo>".into()),
            ns_version: Some("1.0.6".into()),
        }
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
            assert!((-180.0..=180.0).contains(&h) && h.abs() >= 1.0 - 1e-9 || h.abs() >= 0.5, "{k}: {h}");
        }
    }

    #[test]
    fn kmz_holds_both_files_and_round_trips() {
        let m = mission(Kind::Orbit);
        let bytes = kmz(&m, &header(), &opts()).unwrap();
        let files = zip::read(&bytes).unwrap();
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["wpmz/template.kml", "wpmz/waylines.wpml"]);
        for (n, d) in &files {
            let xml = String::from_utf8(d.clone()).unwrap();
            assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"), "{n}");
            check_balanced(&xml).unwrap();
            assert!(xml.contains("xmlns:wpml=\"http://www.dji.com/wpmz/1.0.6\""));
            for bad in ["NaN", "inf", "e-", "E-"] {
                assert!(!xml.contains(bad), "{n} contains {bad}");
            }
        }
        let p = parse_kmz(&bytes).unwrap();
        assert_eq!(p.wps.len(), m.wps.len());
        assert_eq!(p.drone_enum.as_deref(), Some("99"));
        assert_eq!(p.payload_enum.as_deref(), Some("88"));
        assert_eq!(p.height_mode.as_deref(), Some("relativeToStartPoint"));
        assert_eq!(p.finish.as_deref(), Some("noAction"));
        for (a, b) in p.wps.iter().zip(&m.wps) {
            assert!((a.lat - b.lat).abs() < 1e-7 && (a.lon - b.lon).abs() < 1e-7);
            assert!((a.height - b.alt_m).abs() < 0.01);
            assert!((a.speed.unwrap() - b.speed).abs() < 0.01);
            assert!((a.pitch.unwrap() - b.pitch).abs() < 0.06);
            assert!(a.heading.unwrap().is_finite());
        }
        assert!(p.distance_m() > 100.0);
    }

    #[test]
    fn required_wpml_elements_are_present_in_both_files() {
        let m = mission(Kind::Orbit);
        let (t, l) = build(&m, &header(), &opts());
        for tag in [
            "wpml:missionConfig", "wpml:flyToWaylineMode", "wpml:finishAction", "wpml:exitOnRCLost", "wpml:executeRCLostAction",
            "wpml:globalTransitionalSpeed", "wpml:droneInfo", "wpml:payloadInfo", "wpml:autoFlightSpeed", "wpml:templateId",
            "wpml:waypointHeadingParam", "wpml:waypointTurnParam", "wpml:waypointGimbalHeadingParam", "wpml:waypointGimbalPitchAngle",
            "wpml:useStraightLine", "wpml:index", "wpml:waypointSpeed",
        ] {
            assert!(t.contains(&format!("<{tag}>")), "template.kml lacks {tag}");
            assert!(l.contains(&format!("<{tag}>")), "waylines.wpml lacks {tag}");
        }
        for tag in ["wpml:templateType", "wpml:waylineCoordinateSysParam", "wpml:gimbalPitchMode", "wpml:globalHeight", "wpml:height", "wpml:ellipsoidHeight"] {
            assert!(t.contains(&format!("<{tag}>")), "template.kml lacks {tag}");
        }
        for tag in ["wpml:executeHeightMode", "wpml:executeHeight", "wpml:waylineId", "wpml:distance", "wpml:duration"] {
            assert!(l.contains(&format!("<{tag}>")), "waylines.wpml lacks {tag}");
        }
        assert_eq!(l.matches("<Placemark>").count(), m.wps.len());
        assert_eq!(t.matches("<Placemark>").count(), m.wps.len());
        assert!(t.contains("<coordinates>") && !t.contains("<coordinates>NaN"));
    }

    #[test]
    fn at_most_one_action_per_waypoint_and_the_right_ones() {
        let (_, l) = build(&mission(Kind::Orbit), &header(), &opts());
        for pm in blocks(&l, "Placemark") {
            assert!(pm.matches("<wpml:action>").count() <= 1, "DJI Fly applies one action per waypoint");
        }
        assert_eq!(l.matches("<wpml:actionActuatorFunc>startRecord<").count(), 1);
        assert_eq!(l.matches("<wpml:actionActuatorFunc>stopRecord<").count(), 1);
        assert!(!l.contains("gimbalRotate"), "gimbal pitch is a per-point parameter, not an action");
        let (_, g) = build(&mission(Kind::Grid), &header(), &opts());
        let n = blocks(&g, "Placemark").len();
        assert_eq!(g.matches("<wpml:actionActuatorFunc>takePhoto<").count(), n, "one photo per grid point");
        assert!(g.contains("<wpml:useStraightLine>1<") && g.contains("toPointAndStop"));
    }

    #[test]
    fn poi_heading_mode_writes_the_target() {
        let m = mission(Kind::Orbit);
        let mut o = opts();
        o.poi_heading = true;
        let (_, l) = build(&m, &header(), &o);
        assert!(l.contains("<wpml:waypointHeadingMode>towardPOI<"));
        assert!(l.contains(&format!("<wpml:waypointPoiPoint>{},{},0<", num(m.target.0, 6), num(m.target.1, 6))));
    }

    #[test]
    fn without_a_template_the_identifiers_are_left_out_not_guessed() {
        let (t, _) = build(&mission(Kind::Orbit), &Header::default(), &opts());
        assert!(!t.contains("droneEnumValue") && !t.contains("payloadEnumValue"));
        assert!(t.contains(&format!("wpmz/{DEFAULT_NS}")));
        assert!(!Header::default().is_verified());
    }

    #[test]
    fn header_is_copied_from_a_template_kmz() {
        let m = mission(Kind::Orbit);
        let mut h = header();
        h.ns_version = Some("1.0.9".into());
        let bytes = kmz(&m, &h, &opts()).unwrap();
        let got = Header::from_template(&bytes).unwrap();
        assert_eq!(got.drone_info, h.drone_info);
        assert_eq!(got.payload_info, h.payload_info);
        assert_eq!(got.ns_version.as_deref(), Some("1.0.9"));
        assert!(got.is_verified());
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
