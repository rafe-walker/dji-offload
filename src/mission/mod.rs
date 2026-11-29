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

/// Rings and a label for the parcel argument.
fn load_parcel(cfg: &Config, spec: &str) -> Result<(Vec<Ring>, String)> {
    let path = Path::new(spec);
    if path.is_file() {
        let label = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "parcel".into());
        return Ok((input::load(path)?, label));
    }
    let apn = crate::geo::format_apn(spec);
    let lk = crate::pipeline::open_lookup(cfg, &state_dir()?)
        .with_context(|| format!("`{spec}` is not a file, and there is no parcel database to look it up in; run `dji-offload parcels update` or give a KML/GeoJSON file"))?;
    match lk.geometry(&apn)? {
        Some(r) => Ok((r, apn)),
        None => bail!(
            "no parcel {apn} in the offline database (is the APN right? a KML or GeoJSON file also works)"
        ),
    }
}

fn slug(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    t.split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn minutes(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 60 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

fn plan_cmd(cfg: &Config, a: &PlanArgs) -> Result<()> {
    for (name, v) in [
        ("--alt-ft", a.alt_ft),
        ("--speed-mph", a.speed_mph),
        ("--radius-ft", a.radius_ft),
    ] {
        if let Some(v) = v
            && (!v.is_finite() || v <= 0.0)
        {
            bail!("{name} must be a positive number");
        }
    }
    if !(0.0..100.0).contains(&a.front_overlap) || !(0.0..100.0).contains(&a.side_overlap) {
        bail!("overlaps are percentages from 0 to 99");
    }
    let (rings, label) = load_parcel(cfg, &a.parcel)?;
    let area = geom::Area::new(&rings)
        .context("that parcel has no usable outline (needs a polygon of 3 or more points)")?;

    // What to aim at.
    let (target, target_note) = if let Some(t) = &a.target {
        let (lat, lon) = crate::target::parse_at(t)?;
        (area.xy(lat, lon), "the --target you gave".to_string())
    } else if let Some(dir) = &a.flight {
        match crate::target::Choices::load(dir)
            .ok()
            .and_then(|c| c.target)
        {
            Some(t) => (
                area.xy(t.lat, t.lon),
                "the target picked for that flight".to_string(),
            ),
            None => (
                area.centroid,
                "the parcel centre (no target is saved for that flight)".to_string(),
            ),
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
    let mission = plan::build(a.kind, &area, &params);

    // Header from a template DJI Fly wrote.
    let (header, header_note) = match template_header(a)? {
        Some((h, from)) => (h, Some(from)),
        None => (wpml::Header::default(), None),
    };

    let lim = safety::Limits {
        buffer_m: a.buffer_m,
        allow_outside: a.allow_outside,
        battery_min: a.battery_min,
    };
    let report = safety::check(&mission, &area, &lim, a.finish == wpml::Finish::Hover);
    let est = safety::estimate(&mission, &area);
    let max_alt = mission.wps.iter().map(|w| w.alt_m).fold(0.0, f64::max);

    let mut s = String::new();
    let _ = writeln!(
        s,
        "{} mission over {label} ({:.1} acres)",
        capital(a.kind.name()),
        area.area_m2 / 4046.856
    );
    let _ = writeln!(s, "  Points:     {}", mission.wps.len());
    let _ = writeln!(
        s,
        "  Distance:   {:.0} ft ({:.0} m)",
        est.distance_m / FT,
        est.distance_m
    );
    let _ = writeln!(
        s,
        "  Time:       about {} on the route; about {} with the climb and the trip out and back (conservative)",
        minutes(est.route_s),
        minutes(est.total_s)
    );
    let _ = writeln!(s, "  Highest:    {:.0} ft above take-off", max_alt / FT);
    let _ = writeln!(s, "  Speed:      {speed_mph:.0} mph");
    let _ = writeln!(
        s,
        "  Aimed at:   {:.5}, {:.5} ({target_note})",
        mission.target.0, mission.target.1
    );
    let _ = writeln!(
        s,
        "  At the end: {}",
        match a.finish {
            wpml::Finish::Hover => "hover",
            wpml::Finish::Rth => "fly home",
            wpml::Finish::Land => "land",
        }
    );
    match &header_note {
        Some(f) => {
            let _ = writeln!(s, "  Header:     copied from {f}");
        }
        None => {
            let _ = writeln!(
                s,
                "  Header:     DJI Fly defaults for the Mavic 4 Pro (aircraft 68/0)"
            );
        }
    }
    print!("{s}");

    for h in &report.hard {
        eprintln!("CANNOT WRITE: {h}");
    }
    if !report.hard.is_empty() {
        bail!("nothing was written; this cannot be overridden");
    }
    for w in &report.warns {
        eprintln!("Warning: {w}");
    }
    if !report.blocks.is_empty() {
        if a.i_understand {
            for b in &report.blocks {
                eprintln!("OVERRIDDEN with --i-understand: {b}");
            }
        } else {
            for b in &report.blocks {
                eprintln!("REFUSED: {b}");
            }
            bail!(
                "nothing was written. Change the plan, or add --i-understand if you have read the above and accept the risk"
            );
        }
    }

    let out = a.out.clone().unwrap_or_else(|| {
        PathBuf::from(format!("mission-{}-{}.kmz", a.kind.name(), slug(&label)))
    });
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let now_ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let opts = wpml::Opts {
        finish: a.finish,
        poi_heading: a.poi_heading,
        now_ms,
    };
    let bytes = wpml::kmz(&mission, &header, &opts)?;
    std::fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;
    // Read it back, as DJI Fly will.
    let back = wpml::parse_kmz(&bytes)?;
    if back.wps.len() != mission.wps.len() {
        bail!(
            "internal error: the written file holds {} points, expected {}",
            back.wps.len(),
            mission.wps.len()
        );
    }
    let gj = out.with_extension("geojson");
    let one_line = format!(
        "{} points, {:.0} ft, about {}, up to {:.0} ft",
        mission.wps.len(),
        est.distance_m / FT,
        minutes(est.total_s),
        max_alt / FT
    );
    std::fs::write(
        &gj,
        serde_json::to_string_pretty(&preview::geojson(&mission, &area, &one_line))?,
    )?;
    let png = out.with_extension("png");
    preview::png(
        &mission,
        &area,
        &format!("{} mission - {label}", capital(a.kind.name())),
        &one_line,
        &png,
    )?;
    println!("Wrote {}", out.display());
    println!("      {}", gj.display());
    println!("      {}", png.display());
    println!(
        "Next: put the KMZ into a placeholder mission on the controller (dji-offload how mission), and check the route on the map in DJI Fly before you fly it."
    );
    Ok(())
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// The template to copy the header from: `--template`, else the newest KMZ in the staged folder.
fn template_header(a: &PlanArgs) -> Result<Option<(wpml::Header, String)>> {
    if let Some(t) = &a.template {
        let bytes = std::fs::read(t).with_context(|| format!("reading {}", t.display()))?;
        let h = wpml::Header::from_template(&bytes)
            .with_context(|| format!("template {}", t.display()))?;
        return Ok(Some((h, t.display().to_string())));
    }
    let Ok(dir) = staged_dir(None) else {
        return Ok(None);
    };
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
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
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
                out.push(Found {
                    path: p,
                    modified: md.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    size: md.len(),
                });
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 0, &mut out);
    out.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

fn list_cmd(from: Option<PathBuf>) -> Result<()> {
    let dir = staged_dir(from)?;
    if !dir.is_dir() {
        println!(
            "No staged copy of the controller's waypoint folder at {}.",
            dir.display()
        );
        println!(
            "Copy Android/data/dji.go.v5/files/waypoint from the controller (Android File Transfer on a Mac, or via a microSD card) into that folder, or pass --from FOLDER."
        );
        return Ok(());
    }
    let found = find_kmz(&dir);
    if found.is_empty() {
        println!("No mission files (.kmz) under {}.", dir.display());
        return Ok(());
    }
    println!(
        "{} mission(s) under {}, newest first:",
        found.len(),
        dir.display()
    );
    for f in &found {
        let when: chrono::DateTime<chrono::Local> = f.modified.into();
        let what = match std::fs::read(&f.path)
            .map_err(anyhow::Error::from)
            .and_then(|b| wpml::parse_kmz(&b))
        {
            Ok(p) => {
                let top = p.wps.iter().map(|w| w.height).fold(0.0, f64::max);
                format!(
                    "{} points, {:.0} ft path, up to {:.0} ft",
                    p.wps.len(),
                    p.distance_m() / FT,
                    top / FT
                )
            }
            Err(e) => format!("unreadable: {e}"),
        };
        let slot = f
            .path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        println!(
            "  {}  {:>7} B  {slot}  {what}",
            when.format("%Y-%m-%d %H:%M"),
            f.size
        );
    }
    Ok(())
}

fn inspect_cmd(kmz: &Path) -> Result<()> {
    let bytes = std::fs::read(kmz).with_context(|| format!("reading {}", kmz.display()))?;
    let p = wpml::parse_kmz(&bytes)?;
    println!("{}", kmz.display());
    println!("  Files:           {}", p.files.join(", "));
    println!(
        "  Aircraft enum:   {}",
        p.drone_enum.as_deref().unwrap_or("(none)")
    );
    println!(
        "  Camera enum:     {}",
        p.payload_enum.as_deref().unwrap_or("(none)")
    );
    println!(
        "  Height mode:     {}",
        p.height_mode.as_deref().unwrap_or("(not stated)")
    );
    println!(
        "  At the end:      {}",
        p.finish.as_deref().unwrap_or("(not stated)")
    );
    println!("  Waypoints:       {}", p.wps.len());
    println!(
        "  Path length:     {:.0} ft ({:.0} m)",
        p.distance_m() / FT,
        p.distance_m()
    );
    println!();
    println!(
        "  {:>3}  {:>11} {:>12}  {:>7}  {:>6}  {:>7}  {:>6}  action",
        "#", "lat", "lon", "height", "mph", "heading", "tilt"
    );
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
            if w.actions.is_empty() {
                "-".to_string()
            } else {
                w.actions.join("+")
            }
        );
    }
    Ok(())
}

/// What a dry run of `mission plan` found: the text summary (with the safety
/// verdict) and the preview picture. Writes nothing but the PNG, and never
/// the KMZ or anything on a controller.
pub struct DryRun {
    pub summary: String,
    pub png: PathBuf,
}

/// Plan a mission with the default settings and draw its preview to `png`
/// (used by the MCP server). `parcel` is an APN or a KML/KMZ/GeoJSON file.
pub fn dry_run(
    cfg: &Config,
    parcel: &str,
    kind: &str,
    alt_ft: Option<f64>,
    speed_mph: Option<f64>,
    png: &Path,
) -> Result<DryRun> {
    use clap::ValueEnum;
    let kind = Kind::from_str(kind, true).map_err(|_| {
        anyhow::anyhow!("unknown kind `{kind}`; use orbit, perimeter, grid or reveal")
    })?;
    for (name, v) in [("alt_ft", alt_ft), ("speed_mph", speed_mph)] {
        if let Some(v) = v
            && (!v.is_finite() || v <= 0.0)
        {
            bail!("{name} must be a positive number");
        }
    }
    let (rings, label) = load_parcel(cfg, parcel)?;
    let area = geom::Area::new(&rings)
        .context("that parcel has no usable outline (needs a polygon of 3 or more points)")?;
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
    let mission = plan::build(kind, &area, &params);
    let lim = safety::Limits {
        buffer_m: 0.0,
        allow_outside: false,
        battery_min: 25.0,
    };
    let report = safety::check(&mission, &area, &lim, true);
    let est = safety::estimate(&mission, &area);
    let max_alt = mission.wps.iter().map(|w| w.alt_m).fold(0.0, f64::max);
    let one_line = format!(
        "{} points, {:.0} ft, about {}, up to {:.0} ft",
        mission.wps.len(),
        est.distance_m / FT,
        minutes(est.total_s),
        max_alt / FT
    );
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{} mission over {label} ({:.1} acres): {one_line}",
        capital(kind.name()),
        area.area_m2 / 4046.856
    );
    let _ = writeln!(
        s,
        "Speed {speed:.0} mph; at the end: hover. Dry run: no mission file was written and nothing was sent to a controller."
    );
    for h in &report.hard {
        let _ = writeln!(s, "CANNOT WRITE: {h}");
    }
    for b in &report.blocks {
        let _ = writeln!(s, "REFUSED: {b}");
    }
    for w in &report.warns {
        let _ = writeln!(s, "Warning: {w}");
    }
    if report.hard.is_empty() && report.blocks.is_empty() {
        let _ = writeln!(
            s,
            "Safety checks passed. To write the file, run `dji-offload mission plan` yourself and check the route in DJI Fly."
        );
    }
    if let Some(dir) = png.parent() {
        std::fs::create_dir_all(dir)?;
    }
    preview::png(
        &mission,
        &area,
        &format!("{} mission - {label}", capital(kind.name())),
        &one_line,
        png,
    )?;
    Ok(DryRun {
        summary: s,
        png: png.to_path_buf(),
    })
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
        }
    }

    fn lot(dir: &Path) -> PathBuf {
        let p = crate::naming::Proj::new(31.91, -110.01);
        let ring: Vec<_> = [
            (-100.0, -60.0),
            (100.0, -60.0),
            (100.0, 60.0),
            (-100.0, 60.0),
            (-100.0, -60.0),
        ]
        .iter()
        .map(|&(x, y)| {
            let (lon, lat) = p.lonlat(x, y);
            serde_json::json!([lon, lat])
        })
        .collect();
        let f = dir.join("lot-999-12-345A.geojson");
        std::fs::write(
            &f,
            serde_json::json!({"type": "Polygon", "coordinates": [ring]}).to_string(),
        )
        .unwrap();
        f
    }

    #[test]
    fn plan_writes_three_files_and_refuses_unsafe_plans_without_writing() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::default();
        let lot = lot(d.path());
        let out = d.path().join("o").join("orbit.kmz");
        plan_cmd(&cfg, &args(&lot, &out)).unwrap();
        assert!(
            out.is_file()
                && out.with_extension("geojson").is_file()
                && out.with_extension("png").is_file()
        );
        assert_eq!(
            wpml::parse_kmz(&std::fs::read(&out).unwrap())
                .unwrap()
                .wps
                .len(),
            25
        );

        let bad = d.path().join("bad.kmz");
        let mut a = args(&lot, &bad);
        a.alt_ft = Some(450.0);
        assert!(plan_cmd(&cfg, &a).is_err());
        assert!(
            !bad.exists() && !bad.with_extension("png").exists(),
            "a refused plan writes nothing"
        );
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
        assert_eq!(
            (p.drone_enum.as_deref(), p.payload_enum.as_deref()),
            (Some("7"), Some("8"))
        );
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
