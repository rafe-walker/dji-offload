//! Waypoint missions for DJI Fly: plan one over a parcel, write it as a KMZ,
//! look at the missions on a controller.
//!
//! `mission plan` builds the route (orbit, perimeter, grid or reveal), runs
//! the safety checks, and writes the KMZ plus a GeoJSON and PNG preview.
//! `mission list` and `mission inspect` read KMZ files.
//!
//! # Design: `mission push` (phase 2, not implemented)
//!
//! DJI Fly has no import button. The route is delivered by replacing the KMZ
//! of a mission DJI Fly already knows, over the same USB (MTP) link that
//! `logs pull` uses for flight records. Planned steps:
//!
//! 1. The pilot makes a placeholder mission in DJI Fly once (two dummy
//!    points, Save and Exit). That is the only manual step; make several
//!    placeholders to send several missions.
//! 2. Open the controller over MTP and list
//!    `Android/data/dji.go.v5/files/waypoint/<GUID>/`. Choose the slot: by
//!    default the newest folder, or `--slot GUID`; cross-check that
//!    `waypoint/map_preview/<GUID>.jpg` exists. Never touch `kmzTemp`.
//! 3. Back up first: download the existing `<GUID>.kmz` into
//!    `<state dir>/mission-backups/<GUID>-<timestamp>.kmz` and refuse to go on
//!    if that copy does not read back identical.
//! 4. Send the new KMZ under the EXACT original file name. MTP cannot
//!    overwrite, so delete then send (libmtp: `LIBMTP_Delete_Object`, then
//!    `LIBMTP_Send_File_From_File`); if the send fails, put the backup back.
//! 5. Download the file again and compare the BLAKE3 hash with what was sent.
//! 6. Tell the pilot to reopen the mission in DJI Fly, check the route on the
//!    map, and check altitude, heading and camera tilt at a few points.
//!
//! The plan step writes the structure DJI Fly itself wrote for a Mavic 4 Pro
//! (aircraft 68/0, see `wpml.rs`). A KMZ DJI Fly wrote (`--template`, or the
//! newest one in the staged folder) overrides the aircraft and camera
//! identifiers and the namespace version, so the same controller copy that
//! `mission list` reads also feeds `mission plan`.
//! Unverified over libmtp: whether `Android/data` is reachable on the RC 2
//! (the flight-record folder next to it is). The fallbacks are a microSD
//! card with the controller's file manager, or a Mac copy with Android File
//! Transfer; `mission push` should refuse, not guess, when the folder is not
//! there.

mod geom;
mod input;
mod pieces;
mod plan;
mod preview;
mod safety;
mod wpml;
mod zip;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use crate::config::{Config, state_dir};
use crate::geo::Ring;
use plan::{FT, Kind, MPH};

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)] // parsed once at start-up
pub enum MissionCmd {
    /// Plan a waypoint mission over a parcel and write it for DJI Fly:
    /// `mission plan 999-12-345A --kind orbit --alt-ft 200 --out orbit.kmz`.
    Plan(PlanArgs),
    /// List the missions in a staged copy of the controller's waypoint folder.
    List {
        /// The copied `waypoint` folder (default: `rc-waypoint` in the tool's data folder).
        #[arg(long)]
        from: Option<PathBuf>,
    },
    /// Print the waypoints of a mission KMZ.
    Inspect {
        /// The mission file.
        kmz: PathBuf,
    },
}

#[derive(Args)]
pub struct PlanArgs {
    /// The parcel: an APN (999-12-345A) from the offline parcel database, or a KML, KMZ or GeoJSON file holding the polygon.
    pub parcel: String,
    /// The kind of route.
    #[arg(long, value_enum)]
    pub kind: Kind,
    /// Height above take-off, feet (default 200; the Part 107 limit is 400).
    #[arg(long)]
    pub alt_ft: Option<f64>,
    /// Speed, miles per hour (default 8 for orbit and reveal, 10 for perimeter and grid).
    #[arg(long)]
    pub speed_mph: Option<f64>,
    /// What to aim at, LAT,LON (default: the flight's picked target, else the parcel centre).
    #[arg(long, allow_hyphen_values = true)]
    pub target: Option<String>,
    /// A flight folder: use the target saved there with `target`.
    #[arg(long)]
    pub flight: Option<PathBuf>,
    /// Where to write the KMZ (default: mission-KIND-APN.kmz here). The GeoJSON and PNG previews go beside it.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// A mission KMZ that DJI Fly wrote, to copy the aircraft and camera identifiers from (default: the newest in the staged folder).
    #[arg(long)]
    pub template: Option<PathBuf>,
    /// Orbit radius, feet (default: from the parcel size, kept inside it).
    #[arg(long)]
    pub radius_ft: Option<f64>,
    /// Orbit: points on the circle.
    #[arg(long, default_value_t = 24)]
    pub points: usize,
    /// Orbit and reveal: the start point lies in this compass direction from the target, degrees (default: south for an orbit, the roomiest direction for a reveal).
    #[arg(long)]
    pub from_bearing: Option<f64>,
    /// Perimeter: feet outside the boundary (negative = inside; default -25, 25 ft in).
    #[arg(long, default_value_t = -25.0, allow_hyphen_values = true)]
    pub offset_ft: f64,
    /// Grid: percent of overlap between photos along a pass.
    #[arg(long, default_value_t = 75.0)]
    pub front_overlap: f64,
    /// Grid: percent of overlap between neighbouring passes.
    #[arg(long, default_value_t = 65.0)]
    pub side_overlap: f64,
    /// Grid: compass direction of the passes (default: the way needing the fewest).
    #[arg(long)]
    pub grid_angle: Option<f64>,
    /// How far outside the parcel a point may be, metres.
    #[arg(long, default_value_t = 0.0)]
    pub buffer_m: f64,
    /// Let points lie outside the parcel (only with the neighbours' permission).
    #[arg(long)]
    pub allow_outside: bool,
    /// Minutes of battery you trust (not the rated time).
    #[arg(long, default_value_t = 25.0)]
    pub battery_min: f64,
    /// What the drone does at the end.
    #[arg(long, value_enum, default_value = "hover")]
    pub finish: wpml::Finish,
    /// Do not start and stop recording on the first and last point.
    #[arg(long)]
    pub no_record: bool,
    /// Aim with DJI's point-of-interest heading instead of an angle per point.
    #[arg(long)]
    pub poi_heading: bool,
    /// Write the files even though a safety check failed. You have read the warnings and take responsibility.
    #[arg(long)]
    pub i_understand: bool,
    /// Grid over a parcel in separate pieces: one flight over every piece, joined by transit legs (default: decided by size and gap, see `set mission-merge-max-acres`).
    #[arg(long, conflicts_with = "split")]
    pub merge: bool,
    /// Grid over a parcel in separate pieces: one flight per piece, written as -part1, -part2... (largest first).
    #[arg(long)]
    pub split: bool,
}

impl PlanArgs {
    fn pieces(&self) -> pieces::Pieces {
        if self.merge {
            pieces::Pieces::Merge
        } else if self.split {
            pieces::Pieces::Split
        } else {
            pieces::Pieces::Auto
        }
    }
}

pub fn run_cmd(cfg: &Config, cmd: MissionCmd) -> Result<()> {
    match cmd {
        MissionCmd::Plan(a) => plan_cmd(cfg, &a),
        MissionCmd::List { from } => list_cmd(from),
        MissionCmd::Inspect { kmz } => inspect_cmd(&kmz),
    }
}

fn staged_dir(from: Option<PathBuf>) -> Result<PathBuf> {
    Ok(match from {
        Some(p) => p,
        None => state_dir()?.join("rc-waypoint"),
    })
}

/// Rings, a label and the county's acreage (for an APN) for the parcel argument.
fn load_parcel(cfg: &Config, spec: &str) -> Result<(Vec<Ring>, String, Option<f64>)> {
    let path = Path::new(spec);
    if path.is_file() {
        let label = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "parcel".into());
        return Ok((input::load(path)?, label, None));
    }
    let apn = crate::geo::format_apn(spec);
    let lk = crate::pipeline::open_lookup(cfg, &state_dir()?)
        .with_context(|| format!("`{spec}` is not a file, and there is no parcel database to look it up in; run `dji-offload parcels update` or give a KML/GeoJSON file"))?;
    match lk.geometry(&apn)? {
        Some(r) => Ok((r, apn.clone(), lk.acres(&apn).ok().flatten())),
        None => bail!("no parcel {apn} in the offline database (is the APN right? a KML or GeoJSON file also works)"),
    }
}

/// The parcel's size: the county's figure for an APN (the same one
/// `list_flights` and the reports show), else the area of every piece of the outline.
fn acres(area: &geom::Area, county: Option<f64>) -> f64 {
    county.filter(|a| a.is_finite() && *a > 0.0).unwrap_or_else(|| area.land_m2() / pieces::M2_PER_ACRE)
}

/// One flight to write.
struct Part {
    /// The piece it covers, checked against; `None` = the whole parcel.
    area: Option<geom::Area>,
    mission: plan::Mission,
    /// Land under it, square metres.
    m2: f64,
}

impl Part {
    fn area<'a>(&'a self, whole: &'a geom::Area) -> &'a geom::Area {
        self.area.as_ref().unwrap_or(whole)
    }
}

/// The flights for a plan: one, or (a grid over a parcel in separate pieces
/// that are too big or too far apart) one per piece, largest first. The
/// second value says how the pieces were handled.
fn layout(cfg: &Config, kind: Kind, rings: &[Ring], area: &geom::Area, params: &plan::Params, mode: pieces::Pieces) -> (Vec<Part>, Option<String>) {
    let ps = pieces::split(rings);
    if ps.len() < 2 || kind != Kind::Grid {
        let note = (ps.len() > 1).then(|| format!("{} separate pieces; this {} covers the largest only (a grid covers every piece)", ps.len(), kind.name()));
        return (vec![Part { area: None, mission: plan::build(kind, area, params), m2: area.land_m2() }], note);
    }
    let (lon, lat) = area.lonlat(params.target);
    let target = (lat, lon);
    let (one, why) = pieces::decide(&ps, mode, cfg.mission_merge_max_acres, cfg.mission_merge_max_gap_m);
    let grids: Vec<(geom::Area, f64)> = ps.iter().filter_map(|p| Some((geom::Area::new(&p.rings)?, p.m2))).collect();
    let parts = if one {
        let joined = pieces::join(area, grids.iter().map(|(a, _)| pieces::grid(a, params, target)).collect());
        vec![Part { area: None, mission: joined, m2: area.land_m2() }]
    } else {
        grids.into_iter().map(|(a, m2)| Part { mission: pieces::grid(&a, params, target), area: Some(a), m2 }).collect()
    };
    (parts, Some(why))
}

/// `orbit.kmz` -> `orbit-part2.kmz` (unchanged when there is one part).
fn part_path(p: &Path, i: usize, n: usize) -> PathBuf {
    if n < 2 {
        return p.to_path_buf();
    }
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "mission".into());
    let name = match p.extension() {
        Some(e) => format!("{stem}-part{}.{}", i + 1, e.to_string_lossy()),
        None => format!("{stem}-part{}", i + 1),
    };
    p.with_file_name(name)
}

/// The checks, numbers and one-line summary of one flight.
struct Checked {
    report: safety::Report,
    est: safety::Estimate,
    max_alt: f64,
    /// Transit legs over land outside the parcel.
    transit_out: usize,
    one_line: String,
}

fn check_part(part: &Part, whole: &geom::Area, lim: &safety::Limits, hover: bool) -> Checked {
    let (m, a) = (&part.mission, part.area(whole));
    let report = safety::check(m, a, lim, hover);
    let est = safety::estimate(m, a);
    let max_alt = m.wps.iter().map(|w| w.alt_m).fold(0.0, f64::max);
    let transit_out = safety::transit_legs_outside(m, a, lim.buffer_m);
    let mut one_line = format!("{} points, {:.0} ft, about {}, up to {:.0} ft", m.wps.len(), est.distance_m / FT, minutes(est.total_s), max_alt / FT);
    if transit_out > 0 {
        one_line += &format!(", {}", safety::transit_note(transit_out));
    }
    Checked { report, est, max_alt, transit_out, one_line }
}

/// Every warning once, in order (the general ones would repeat for each part).
fn dedup(v: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in v {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn slug(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    t.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

fn minutes(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 60 { format!("{} min {} s", s / 60, s % 60) } else { format!("{s} s") }
}

fn plan_cmd(cfg: &Config, a: &PlanArgs) -> Result<()> {
    for (name, v) in [("--alt-ft", a.alt_ft), ("--speed-mph", a.speed_mph), ("--radius-ft", a.radius_ft)] {
        if let Some(v) = v
            && (!v.is_finite() || v <= 0.0)
        {
            bail!("{name} must be a positive number");
        }
    }
    if !(0.0..100.0).contains(&a.front_overlap) || !(0.0..100.0).contains(&a.side_overlap) {
        bail!("overlaps are percentages from 0 to 99");
    }
    let (rings, label, county_acres) = load_parcel(cfg, &a.parcel)?;
    let area = geom::Area::new(&rings).context("that parcel has no usable outline (needs a polygon of 3 or more points)")?;

    // What to aim at.
    let (target, target_note) = if let Some(t) = &a.target {
        let (lat, lon) = crate::target::parse_at(t)?;
        (area.xy(lat, lon), "the --target you gave".to_string())
    } else if let Some(dir) = &a.flight {
        match crate::target::Choices::load(dir).ok().and_then(|c| c.target) {
            Some(t) => (area.xy(t.lat, t.lon), "the target picked for that flight".to_string()),
            None => (area.centroid, "the parcel centre (no target is saved for that flight)".to_string()),
        }
    } else {
        (area.centroid, "the parcel centre".to_string())
    };

    let alt_m = a.alt_ft.unwrap_or(200.0) * FT;
    let speed_mph = a.speed_mph.unwrap_or(match a.kind {
        Kind::Orbit | Kind::Reveal => 8.0,
        Kind::Perimeter | Kind::Grid => 10.0,
    });
    let params = plan::Params {
        alt_m,
        speed_ms: speed_mph * MPH,
        target,
        radius_m: a.radius_ft.map(|f| f * FT),
        points: a.points,
        from_bearing: a.from_bearing.map(|b| b.rem_euclid(360.0)),
        offset_m: a.offset_ft * FT,
        front_overlap: a.front_overlap,
        side_overlap: a.side_overlap,
        grid_angle: a.grid_angle.map(|g| g.rem_euclid(180.0)),
        record: !a.no_record,
    };
    let (parts, pieces_note) = layout(cfg, a.kind, &rings, &area, &params, a.pieces());
    let n = parts.len();

    // Header from a template DJI Fly wrote.
    let (header, header_note) = match template_header(a)? {
        Some((h, from)) => (h, Some(from)),
        None => (wpml::Header::default(), None),
    };

    let lim = safety::Limits { buffer_m: a.buffer_m, allow_outside: a.allow_outside, battery_min: a.battery_min };
    let checked: Vec<Checked> = parts.iter().map(|p| check_part(p, &area, &lim, a.finish == wpml::Finish::Hover)).collect();

    let mut s = String::new();
    if n == 1 {
        let _ = writeln!(s, "{} mission over {label} ({:.1} acres)", capital(a.kind.name()), acres(&area, county_acres));
    } else {
        let _ = writeln!(s, "{} missions over {label} ({:.1} acres): {n} separate flights, one per piece, largest first", capital(a.kind.name()), acres(&area, county_acres));
    }
    if let Some(note) = &pieces_note {
        let _ = writeln!(s, "  Pieces:     {note}");
    }
    for (i, (part, c)) in parts.iter().zip(&checked).enumerate() {
        let (mission, est) = (&part.mission, &c.est);
        if n > 1 {
            let _ = writeln!(s, "Part {} of {n} ({:.1} acres)", i + 1, part.m2 / pieces::M2_PER_ACRE);
        }
        let _ = writeln!(s, "  Points:     {}", mission.wps.len());
        let _ = writeln!(s, "  Distance:   {:.0} ft ({:.0} m)", est.distance_m / FT, est.distance_m);
        let _ = writeln!(s, "  Time:       about {} on the route; about {} with the climb and the trip out and back (conservative)", minutes(est.route_s), minutes(est.total_s));
        let _ = writeln!(s, "  Battery:    about {:.0} % of the {:.0} min you trust", 100.0 * est.total_s / (a.battery_min * 60.0).max(1.0), a.battery_min);
        if !mission.transit.is_empty() {
            let k = mission.transit.len();
            let what = if c.transit_out > 0 { safety::transit_note(c.transit_out) } else { format!("{k} transit leg{} between pieces, no capture", if k == 1 { "" } else { "s" }) };
            let _ = writeln!(s, "  Transit:    {what}");
        }
        let _ = writeln!(s, "  Highest:    {:.0} ft above take-off", c.max_alt / FT);
    }
    let _ = writeln!(s, "  Speed:      {speed_mph:.0} mph");
    let _ = writeln!(s, "  Aimed at:   {:.5}, {:.5} ({target_note})", parts[0].mission.target.0, parts[0].mission.target.1);
    let _ = writeln!(s, "  At the end: {}", match a.finish { wpml::Finish::Hover => "hover", wpml::Finish::Rth => "fly home", wpml::Finish::Land => "land" });
    match &header_note {
        Some(f) => {
            let _ = writeln!(s, "  Header:     copied from {f}");
        }
        None => {
            let _ = writeln!(s, "  Header:     DJI Fly defaults for the Mavic 4 Pro (aircraft 68/0)");
        }
    }
    print!("{s}");

    let tag = |i: usize| if n > 1 { format!("part {}: ", i + 1) } else { String::new() };
    let hard: Vec<String> = checked.iter().enumerate().flat_map(|(i, c)| c.report.hard.iter().map(move |h| format!("{}{h}", tag(i)))).collect();
    let blocks: Vec<String> = checked.iter().enumerate().flat_map(|(i, c)| c.report.blocks.iter().map(move |b| format!("{}{b}", tag(i)))).collect();
    for h in &hard {
        eprintln!("CANNOT WRITE: {h}");
    }
    if !hard.is_empty() {
        bail!("nothing was written; this cannot be overridden");
    }
    for w in dedup(checked.iter().flat_map(|c| c.report.warns.iter().cloned())) {
        eprintln!("Warning: {w}");
    }
    if !blocks.is_empty() {
        if a.i_understand {
            for b in &blocks {
                eprintln!("OVERRIDDEN with --i-understand: {b}");
            }
        } else {
            for b in &blocks {
                eprintln!("REFUSED: {b}");
            }
            bail!("nothing was written. Change the plan, or add --i-understand if you have read the above and accept the risk");
        }
    }

    let out = a.out.clone().unwrap_or_else(|| PathBuf::from(format!("mission-{}-{}.kmz", a.kind.name(), slug(&label))));
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let now_ms = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    let opts = wpml::Opts { finish: a.finish, poi_heading: a.poi_heading, now_ms };
    for (i, (part, c)) in parts.iter().zip(&checked).enumerate() {
        let (mission, pa) = (&part.mission, part.area(&area));
        let kmz = part_path(&out, i, n);
        let bytes = wpml::kmz(mission, &header, &opts)?;
        std::fs::write(&kmz, &bytes).with_context(|| format!("writing {}", kmz.display()))?;
        // Read it back, as DJI Fly will.
        let back = wpml::parse_kmz(&bytes)?;
        if back.wps.len() != mission.wps.len() {
            bail!("internal error: the written file holds {} points, expected {}", back.wps.len(), mission.wps.len());
        }
        let gj = kmz.with_extension("geojson");
        std::fs::write(&gj, serde_json::to_string_pretty(&preview::geojson(mission, pa, &c.one_line))?)?;
        let png = kmz.with_extension("png");
        let part_label = if n > 1 { format!(" - part {} of {n}", i + 1) } else { String::new() };
        preview::png(mission, pa, &format!("{} mission - {label}{part_label}", capital(a.kind.name())), &c.one_line, &png)?;
        println!("{} {}", if i == 0 { "Wrote" } else { "     " }, kmz.display());
        println!("      {}", gj.display());
        println!("      {}", png.display());
    }
    if n > 1 {
        println!("Each part is its own flight: swap each KMZ into its own placeholder mission, and change batteries between them if you need to.");
    }
    println!("Next: put the KMZ into a placeholder mission on the controller (dji-offload how mission), and check the route on the map in DJI Fly before you fly it.");
    Ok(())
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The template to copy the header from: `--template`, else the newest KMZ in the staged folder.
fn template_header(a: &PlanArgs) -> Result<Option<(wpml::Header, String)>> {
    if let Some(t) = &a.template {
        let bytes = std::fs::read(t).with_context(|| format!("reading {}", t.display()))?;
        let h = wpml::Header::from_template(&bytes).with_context(|| format!("template {}", t.display()))?;
        return Ok(Some((h, t.display().to_string())));
    }
    let Ok(dir) = staged_dir(None) else { return Ok(None) };
    for k in find_kmz(&dir) {
        if let Ok(bytes) = std::fs::read(&k.path)
            && let Ok(h) = wpml::Header::from_template(&bytes)
        {
            return Ok(Some((h, k.path.display().to_string())));
        }
    }
    Ok(None)
}

struct Found {
    path: PathBuf,
    modified: SystemTime,
    size: u64,
}

/// Every .kmz under `dir` (three levels deep), newest first, skipping `kmzTemp`.
fn find_kmz(dir: &Path) -> Vec<Found> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<Found>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == "kmzTemp") {
                continue;
            }
            let Ok(md) = e.metadata() else { continue };
            if md.is_dir() {
                if depth < 3 {
                    walk(&p, depth + 1, out);
                }
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("kmz")) {
                out.push(Found { path: p, modified: md.modified().unwrap_or(SystemTime::UNIX_EPOCH), size: md.len() });
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 0, &mut out);
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));
    out
}

fn list_cmd(from: Option<PathBuf>) -> Result<()> {
    let dir = staged_dir(from)?;
    if !dir.is_dir() {
        println!("No staged copy of the controller's waypoint folder at {}.", dir.display());
        println!("Copy Android/data/dji.go.v5/files/waypoint from the controller (Android File Transfer on a Mac, or via a microSD card) into that folder, or pass --from FOLDER.");
        return Ok(());
    }
    let found = find_kmz(&dir);
    if found.is_empty() {
        println!("No mission files (.kmz) under {}.", dir.display());
        return Ok(());
    }
    println!("{} mission(s) under {}, newest first:", found.len(), dir.display());
    for f in &found {
        let when: chrono::DateTime<chrono::Local> = f.modified.into();
        let what = match std::fs::read(&f.path).map_err(anyhow::Error::from).and_then(|b| wpml::parse_kmz(&b)) {
            Ok(p) => {
                let top = p.wps.iter().map(|w| w.height).fold(0.0, f64::max);
                format!("{} points, {:.0} ft path, up to {:.0} ft", p.wps.len(), p.distance_m() / FT, top / FT)
            }
            Err(e) => format!("unreadable: {e}"),
        };
        let slot = f.path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        println!("  {}  {:>7} B  {slot}  {what}", when.format("%Y-%m-%d %H:%M"), f.size);
    }
    Ok(())
}

fn inspect_cmd(kmz: &Path) -> Result<()> {
    let bytes = std::fs::read(kmz).with_context(|| format!("reading {}", kmz.display()))?;
    let p = wpml::parse_kmz(&bytes)?;
    println!("{}", kmz.display());
    println!("  Files:           {}", p.files.join(", "));
    println!("  Aircraft enum:   {}", p.drone_enum.as_deref().unwrap_or("(none)"));
    println!("  Camera enum:     {}", p.payload_enum.as_deref().unwrap_or("(none)"));
    println!("  Height mode:     {}", p.height_mode.as_deref().unwrap_or("(not stated)"));
    println!("  At the end:      {}", p.finish.as_deref().unwrap_or("(not stated)"));
    println!("  Waypoints:       {}", p.wps.len());
    println!("  Path length:     {:.0} ft ({:.0} m)", p.distance_m() / FT, p.distance_m());
    println!();
    println!("  {:>3}  {:>11} {:>12}  {:>7}  {:>6}  {:>7}  {:>6}  action", "#", "lat", "lon", "height", "mph", "heading", "tilt");
    for w in &p.wps {
        println!(
            "  {:>3}  {:>11.6} {:>12.6}  {:>5.0} ft  {:>6}  {:>7}  {:>6}  {}",
            w.index,
            w.lat,
            w.lon,
            w.height / FT,
            w.speed.map_or("-".into(), |s| format!("{:.1}", s / MPH)),
            w.heading.map_or("-".into(), |h| format!("{h:.0}")),
            w.pitch.map_or("-".into(), |t| format!("{t:.0}")),
            if w.actions.is_empty() { "-".to_string() } else { w.actions.join("+") }
        );
    }
    Ok(())
}

/// What a dry run of `mission plan` found: the text summary (with the safety
/// verdict) and the preview picture. Writes nothing but the PNG, and never
/// the KMZ or anything on a controller.
pub struct DryRun {
    pub summary: String,
    /// One picture per flight (`-part1`, `-part2`... when a parcel in pieces is split).
    pub pngs: Vec<PathBuf>,
}

/// Plan a mission with the default settings and draw its preview to `png`
/// (used by the MCP server). `parcel` is an APN or a KML/KMZ/GeoJSON file;
/// `pieces` is auto, merge or split (default auto).
pub fn dry_run(cfg: &Config, parcel: &str, kind: &str, alt_ft: Option<f64>, speed_mph: Option<f64>, pieces: Option<&str>, png: &Path) -> Result<DryRun> {
    use clap::ValueEnum;
    let kind = Kind::from_str(kind, true).map_err(|_| anyhow::anyhow!("unknown kind `{kind}`; use orbit, perimeter, grid or reveal"))?;
    let mode = match pieces {
        None => pieces::Pieces::Auto,
        Some(p) => pieces::Pieces::from_str(p, true).map_err(|_| anyhow::anyhow!("unknown pieces `{p}`; use auto, merge or split"))?,
    };
    for (name, v) in [("alt_ft", alt_ft), ("speed_mph", speed_mph)] {
        if let Some(v) = v
            && (!v.is_finite() || v <= 0.0)
        {
            bail!("{name} must be a positive number");
        }
    }
    let (rings, label, county_acres) = load_parcel(cfg, parcel)?;
    let area = geom::Area::new(&rings).context("that parcel has no usable outline (needs a polygon of 3 or more points)")?;
    let speed = speed_mph.unwrap_or(match kind {
        Kind::Orbit | Kind::Reveal => 8.0,
        Kind::Perimeter | Kind::Grid => 10.0,
    });
    let params = plan::Params {
        alt_m: alt_ft.unwrap_or(200.0) * FT,
        speed_ms: speed * MPH,
        target: area.centroid,
        radius_m: None,
        points: 24,
        from_bearing: None,
        offset_m: -25.0 * FT,
        front_overlap: 75.0,
        side_overlap: 65.0,
        grid_angle: None,
        record: true,
    };
    let (parts, pieces_note) = layout(cfg, kind, &rings, &area, &params, mode);
    let n = parts.len();
    let lim = safety::Limits { buffer_m: 0.0, allow_outside: false, battery_min: 25.0 };
    let checked: Vec<Checked> = parts.iter().map(|p| check_part(p, &area, &lim, true)).collect();
    let mut s = String::new();
    if n == 1 {
        let _ = writeln!(s, "{} mission over {label} ({:.1} acres): {}", capital(kind.name()), acres(&area, county_acres), checked[0].one_line);
    } else {
        let _ = writeln!(s, "{} missions over {label} ({:.1} acres): {n} separate flights, one per piece, largest first", capital(kind.name()), acres(&area, county_acres));
        for (i, (part, c)) in parts.iter().zip(&checked).enumerate() {
            let _ = writeln!(s, "Part {} of {n} ({:.1} acres): {}; about {:.0} % of a 25 min battery", i + 1, part.m2 / pieces::M2_PER_ACRE, c.one_line, 100.0 * c.est.total_s / 1500.0);
        }
    }
    if let Some(note) = &pieces_note {
        let _ = writeln!(s, "Pieces: {note}.");
    }
    let _ = writeln!(s, "Speed {speed:.0} mph; at the end: hover. Dry run: no mission file was written and nothing was sent to a controller.");
    let tag = |i: usize| if n > 1 { format!("part {}: ", i + 1) } else { String::new() };
    let mut ok = true;
    for (i, c) in checked.iter().enumerate() {
        for h in &c.report.hard {
            let _ = writeln!(s, "CANNOT WRITE: {}{h}", tag(i));
        }
        for b in &c.report.blocks {
            let _ = writeln!(s, "REFUSED: {}{b}", tag(i));
        }
        ok &= c.report.hard.is_empty() && c.report.blocks.is_empty();
    }
    for w in dedup(checked.iter().flat_map(|c| c.report.warns.iter().cloned())) {
        let _ = writeln!(s, "Warning: {w}");
    }
    if ok {
        let _ = writeln!(s, "Safety checks passed. To write the file, run `dji-offload mission plan` yourself and check the route in DJI Fly.");
    }
    if let Some(dir) = png.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut pngs = Vec::new();
    for (i, (part, c)) in parts.iter().zip(&checked).enumerate() {
        let p = part_path(png, i, n);
        let part_label = if n > 1 { format!(" - part {} of {n}", i + 1) } else { String::new() };
        preview::png(&part.mission, part.area(&area), &format!("{} mission - {label}{part_label}", capital(kind.name())), &c.one_line, &p)?;
        pngs.push(p);
    }
    Ok(DryRun { summary: s, pngs })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(parcel: &Path, out: &Path) -> PlanArgs {
        PlanArgs {
            parcel: parcel.display().to_string(),
            kind: Kind::Orbit,
            alt_ft: None,
            speed_mph: None,
            target: None,
            flight: None,
            out: Some(out.to_path_buf()),
            template: None,
            radius_ft: None,
            points: 24,
            from_bearing: None,
            offset_ft: -25.0,
            front_overlap: 75.0,
            side_overlap: 65.0,
            grid_angle: None,
            buffer_m: 0.0,
            allow_outside: false,
            battery_min: 25.0,
            finish: wpml::Finish::Hover,
            no_record: false,
            poi_heading: false,
            i_understand: false,
            merge: false,
            split: false,
        }
    }

    #[test]
    fn acres_prefer_the_county_figure() {
        let a = geom::Area::new(&geom::tests::rect_rings()).unwrap();
        assert_eq!(acres(&a, Some(4.0)), 4.0, "the same number list_flights shows");
        assert!((acres(&a, None) - 24_000.0 / 4046.856).abs() < 0.02, "else the outline");
        assert!((acres(&a, Some(0.0)) - 24_000.0 / 4046.856).abs() < 0.02, "a zero in the database is not a size");
    }

    fn lot(dir: &Path) -> PathBuf {
        let p = crate::naming::Proj::new(31.91, -110.01);
        let ring: Vec<_> = [(-100.0, -60.0), (100.0, -60.0), (100.0, 60.0), (-100.0, 60.0), (-100.0, -60.0)]
            .iter()
            .map(|&(x, y)| {
                let (lon, lat) = p.lonlat(x, y);
                serde_json::json!([lon, lat])
            })
            .collect();
        let f = dir.join("lot-999-12-345A.geojson");
        std::fs::write(&f, serde_json::json!({"type": "Polygon", "coordinates": [ring]}).to_string()).unwrap();
        f
    }

    #[test]
    fn plan_writes_three_files_and_refuses_unsafe_plans_without_writing() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::default();
        let lot = lot(d.path());
        let out = d.path().join("o").join("orbit.kmz");
        plan_cmd(&cfg, &args(&lot, &out)).unwrap();
        assert!(out.is_file() && out.with_extension("geojson").is_file() && out.with_extension("png").is_file());
        assert_eq!(wpml::parse_kmz(&std::fs::read(&out).unwrap()).unwrap().wps.len(), 25);

        let bad = d.path().join("bad.kmz");
        let mut a = args(&lot, &bad);
        a.alt_ft = Some(450.0);
        assert!(plan_cmd(&cfg, &a).is_err());
        assert!(!bad.exists() && !bad.with_extension("png").exists(), "a refused plan writes nothing");
        a.i_understand = true;
        plan_cmd(&cfg, &a).unwrap();
        assert!(bad.is_file(), "--i-understand writes it");

        // Hard limits stay hard.
        let hard = d.path().join("hard.kmz");
        let mut a = args(&lot, &hard);
        a.speed_mph = Some(60.0);
        a.i_understand = true;
        assert!(plan_cmd(&cfg, &a).is_err() && !hard.exists());
    }

    /// A fictional parcel file holding these rings as separate polygons.
    fn multi(dir: &Path, name: &str, rings: &[Ring]) -> PathBuf {
        let polys: Vec<serde_json::Value> = rings.iter().map(|r| serde_json::json!([r.iter().map(|&(lon, lat)| serde_json::json!([lon, lat])).collect::<Vec<_>>()])).collect();
        let f = dir.join(name);
        std::fs::write(&f, serde_json::json!({"type": "MultiPolygon", "coordinates": polys}).to_string()).unwrap();
        f
    }

    fn grid_params(area: &geom::Area) -> plan::Params {
        plan::Params {
            alt_m: 200.0 * FT,
            speed_ms: 10.0 * MPH,
            target: area.centroid,
            radius_m: None,
            points: 24,
            from_bearing: None,
            offset_m: -25.0 * FT,
            front_overlap: 75.0,
            side_overlap: 65.0,
            grid_angle: None,
            record: true,
        }
    }

    fn grid_layout(rings: &[Ring], mode: pieces::Pieces) -> (geom::Area, Vec<Part>, Option<String>) {
        let area = geom::Area::new(rings).unwrap();
        let (parts, note) = layout(&Config::default(), Kind::Grid, rings, &area, &grid_params(&area), mode);
        (area, parts, note)
    }

    #[test]
    fn two_small_close_pieces_are_one_grid_with_a_transit_leg_and_no_capture_on_it() {
        use pieces::tests::square;
        // two 60 m squares (0.9 acre each), 40 m apart
        let rings = vec![square(0.0, 0.0, 60.0), square(100.0, 0.0, 60.0)];
        let (area, parts, note) = grid_layout(&rings, pieces::Pieces::Auto);
        assert_eq!(parts.len(), 1, "{note:?}");
        assert!(note.unwrap().contains("one flight over all of them"));
        let m = &parts[0].mission;
        assert_eq!(m.transit.len(), 1, "one leg joins the two pieces");
        let (a, b) = (geom::Area::new(&rings[..1]).unwrap(), geom::Area::new(&rings[1..]).unwrap());
        let on = |x: &geom::Area| m.wps.iter().filter(|w| x.inside(x.xy(w.lat, w.lon))).count();
        assert!(on(&a) > 0 && on(&b) > 0, "both pieces are covered ({} and {} points)", on(&a), on(&b));
        assert_eq!(on(&a) + on(&b), m.wps.len(), "every point (and so every photo) is over one of the pieces");
        let t = m.transit[0];
        let (p, q) = (&m.wps[t], &m.wps[t + 1]);
        assert!(a.inside(a.xy(p.lat, p.lon)) != a.inside(a.xy(q.lat, q.lon)), "the transit leg goes from one piece to the other");
        assert!(geom::dist(area.xy(p.lat, p.lon), area.xy(q.lat, q.lon)) < 120.0, "it starts from the nearer end");

        let lim = safety::Limits { buffer_m: 0.0, allow_outside: false, battery_min: 25.0 };
        let c = check_part(&parts[0], &area, &lim, true);
        assert!(c.report.blocks.is_empty() && c.report.hard.is_empty(), "the transit leg is allowed: {:?}", c.report.blocks);
        assert_eq!(c.transit_out, 1);
        assert!(c.one_line.contains("1 transit leg over neighbouring land, no capture"), "{}", c.one_line);
        assert!(c.report.warns.iter().any(|w| w.contains("1 transit leg over neighbouring land")));

        // The same leg without the transit mark is still refused.
        let mut bare = parts[0].mission.clone();
        bare.transit.clear();
        assert!(safety::check(&bare, &area, &lim, true).blocks.iter().any(|b| b.contains("leave the parcel")));

        // Written as one KMZ, the transit end points take their photos over the parcel and nothing else is added.
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("g.kmz");
        let mut args = args(&multi(d.path(), "two-small.geojson", &rings), &out);
        args.kind = Kind::Grid;
        plan_cmd(&Config::default(), &args).unwrap();
        assert!(out.is_file() && !part_path(&out, 0, 2).exists());
        assert_eq!(wpml::parse_kmz(&std::fs::read(&out).unwrap()).unwrap().wps.len(), m.wps.len());
        let gj: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out.with_extension("geojson")).unwrap()).unwrap();
        assert_eq!(gj["features"][1]["properties"]["transit_legs"], serde_json::json!([t]));
    }

    #[test]
    fn big_or_far_apart_pieces_are_one_mission_each() {
        use pieces::tests::square;
        // two 640 m squares, about 100 acres each, 20 m apart
        let (_, parts, note) = grid_layout(&[square(0.0, 0.0, 640.0), square(660.0, 0.0, 640.0)], pieces::Pieces::Auto);
        assert_eq!(parts.len(), 2);
        assert!(note.unwrap().contains("over 5 acres"));
        assert!(parts.iter().all(|p| p.mission.transit.is_empty() && !p.mission.wps.is_empty()));

        // two small squares 400 m apart, different sizes: written as -part1 (the larger) and -part2
        let d = tempfile::tempdir().unwrap();
        let rings = vec![square(0.0, 0.0, 50.0), square(450.0, 0.0, 70.0)];
        let out = d.path().join("far.kmz");
        let mut a = args(&multi(d.path(), "far.geojson", &rings), &out);
        a.kind = Kind::Grid;
        plan_cmd(&Config::default(), &a).unwrap();
        let (p1, p2) = (d.path().join("far-part1.kmz"), d.path().join("far-part2.kmz"));
        assert!(!out.exists());
        for p in [&p1, &p2] {
            assert!(p.is_file() && p.with_extension("geojson").is_file() && p.with_extension("png").is_file(), "{}", p.display());
        }
        let big = geom::Area::new(&rings[1..]).unwrap();
        let first = wpml::parse_kmz(&std::fs::read(&p1).unwrap()).unwrap();
        assert!(first.wps.iter().all(|w| big.inside(big.xy(w.lat, w.lon))), "part 1 is the larger piece");
        let second = wpml::parse_kmz(&std::fs::read(&p2).unwrap()).unwrap();
        assert!(second.wps.iter().all(|w| !big.inside(big.xy(w.lat, w.lon))));
        assert_eq!(part_path(Path::new("x/m.kmz"), 1, 2), Path::new("x/m-part2.kmz"));
    }

    #[test]
    fn merge_and_split_flags_override_and_settings_move_the_line() {
        use pieces::tests::square;
        let small = vec![square(0.0, 0.0, 60.0), square(100.0, 0.0, 60.0)];
        assert_eq!(grid_layout(&small, pieces::Pieces::Split).1.len(), 2, "--split");
        let far = vec![square(0.0, 0.0, 60.0), square(400.0, 0.0, 60.0)];
        let (area, parts, _) = grid_layout(&far, pieces::Pieces::Merge);
        assert_eq!(parts.len(), 1, "--merge");
        assert_eq!(parts[0].mission.transit.len(), 1);
        let lim = safety::Limits { buffer_m: 0.0, allow_outside: false, battery_min: 25.0 };
        assert!(check_part(&parts[0], &area, &lim, true).report.blocks.is_empty());

        let cfg = Config { mission_merge_max_gap_m: 30.0, ..Config::default() };
        let area = geom::Area::new(&small).unwrap();
        assert_eq!(layout(&cfg, Kind::Grid, &small, &area, &grid_params(&area), pieces::Pieces::Auto).0.len(), 2, "a 40 m gap is over a 30 m setting");

        // The flags reach the command line.
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            plan: PlanArgs,
        }
        let p = Cli::try_parse_from(["x", "lot.geojson", "--kind", "grid", "--split"]).unwrap().plan;
        assert_eq!(p.pieces(), pieces::Pieces::Split);
        assert_eq!(Cli::try_parse_from(["x", "lot.geojson", "--kind", "grid", "--merge"]).unwrap().plan.pieces(), pieces::Pieces::Merge);
        assert!(Cli::try_parse_from(["x", "lot.geojson", "--kind", "grid", "--merge", "--split"]).is_err());
    }

    #[test]
    fn a_parcel_with_a_hole_is_one_grid_that_skips_the_hole() {
        use pieces::tests::square;
        let rings = vec![square(0.0, 0.0, 200.0), square(80.0, 80.0, 40.0)];
        let (area, parts, note) = grid_layout(&rings, pieces::Pieces::Auto);
        assert_eq!(parts.len(), 1);
        assert!(note.is_none(), "one piece needs no note");
        let m = &parts[0].mission;
        assert!(m.transit.is_empty() && m.wps.len() > 10);
        assert!(m.wps.iter().all(|w| area.inside(area.xy(w.lat, w.lon))), "no photo point in the hole");
    }

    #[test]
    fn other_kinds_over_pieces_say_they_cover_the_largest() {
        use pieces::tests::square;
        let rings = vec![square(0.0, 0.0, 60.0), square(300.0, 0.0, 120.0)];
        let area = geom::Area::new(&rings).unwrap();
        let (parts, note) = layout(&Config::default(), Kind::Orbit, &rings, &area, &grid_params(&area), pieces::Pieces::Auto);
        assert_eq!(parts.len(), 1);
        assert!(note.unwrap().contains("covers the largest only"));
    }

    #[test]
    fn dry_run_splits_and_draws_one_picture_per_part() {
        use pieces::tests::square;
        let d = tempfile::tempdir().unwrap();
        let f = multi(d.path(), "two.geojson", &[square(0.0, 0.0, 60.0), square(100.0, 0.0, 60.0)]);
        let cfg = Config::default();
        let png = d.path().join("p").join("m.png");
        let one = dry_run(&cfg, &f.display().to_string(), "grid", None, None, None, &png).unwrap();
        assert_eq!(one.pngs, vec![png.clone()]);
        assert!(one.summary.contains("1 transit leg over neighbouring land, no capture") && one.summary.contains("Safety checks passed"), "{}", one.summary);
        let two = dry_run(&cfg, &f.display().to_string(), "grid", None, None, Some("split"), &png).unwrap();
        assert_eq!(two.pngs.len(), 2);
        assert!(two.pngs.iter().all(|p| p.is_file()));
        assert!(two.summary.contains("Part 2 of 2") && two.summary.contains("largest first"), "{}", two.summary);
        assert!(dry_run(&cfg, &f.display().to_string(), "grid", None, None, Some("both"), &png).is_err());
    }

    #[test]
    fn template_flag_copies_the_header_into_the_plan() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::default();
        let lot = lot(d.path());
        // A stand-in for a mission DJI Fly wrote (fictional enum numbers).
        let fly = zip::write(&[(
            "wpmz/template.kml",
            b"<kml xmlns:wpml=\"http://www.dji.com/wpmz/1.0.9\"><Document><wpml:missionConfig><wpml:droneInfo><wpml:droneEnumValue>7</wpml:droneEnumValue></wpml:droneInfo><wpml:payloadInfo><wpml:payloadEnumValue>8</wpml:payloadEnumValue></wpml:payloadInfo></wpml:missionConfig></Document></kml>",
        )]);
        let t = d.path().join("fly.kmz");
        std::fs::write(&t, fly).unwrap();
        let out = d.path().join("m.kmz");
        let mut a = args(&lot, &out);
        a.template = Some(t);
        plan_cmd(&cfg, &a).unwrap();
        let p = wpml::parse_kmz(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!((p.drone_enum.as_deref(), p.payload_enum.as_deref()), (Some("7"), Some("8")));
    }

    #[test]
    fn list_and_inspect_read_a_staged_folder() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::default();
        let lot = lot(d.path());
        let slot = d.path().join("waypoint").join("ABCD-1234");
        std::fs::create_dir_all(slot.join("kmzTemp")).unwrap();
        plan_cmd(&cfg, &args(&lot, &slot.join("ABCD-1234.kmz"))).unwrap();
        std::fs::write(slot.join("kmzTemp").join("junk.kmz"), b"x").unwrap();
        let found = find_kmz(&d.path().join("waypoint"));
        assert_eq!(found.len(), 1, "kmzTemp is skipped");
        list_cmd(Some(d.path().join("waypoint"))).unwrap();
        inspect_cmd(&found[0].path).unwrap();
        assert!(inspect_cmd(&d.path().join("nope.kmz")).is_err());
        list_cmd(Some(d.path().join("missing"))).unwrap();
    }
}
