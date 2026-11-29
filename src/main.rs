//! dji-offload: plug in a DJI drone, and its photos and videos are copied,
//! verified and sorted into dated, per-flight folders tagged with the parcel
//! they were shot over.

mod ai;
mod backup;
mod bundle;
mod config;
mod copy;
mod coverage;
mod cut;
mod detect;
mod editcopy;
mod events;
mod firmware;
mod flights;
mod geo;
// The Still Grabber engine; its window is macOS-only, so on other systems
// only the tests use most of it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod grab;
#[cfg(target_os = "macos")]
mod gui;
mod help;
mod imaging;
mod jobs;
mod kml;
mod land;
mod ledger;
mod logs;
mod macos;
mod mcp;
mod media;
mod menu_ids;
mod mission;
mod naming;
mod nightly;
mod offload;
mod outputs;
mod overlay;
#[allow(dead_code)] // a small general-purpose PDF toolkit; not every primitive is used yet
mod pdfkit;
mod pipeline;
mod pointing;
#[cfg(test)]
mod proptests;
mod records;
mod report;
mod report_pdf;
mod see;
mod share;
mod shots;
mod space;
mod stills;
mod target;
mod term_ui;
#[cfg(test)]
mod testutil;
mod video;
mod wipe;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use config::{Config, state_dir};
use pipeline::{process_flight, rebuild_records, run_backups};

#[derive(Parser)]
#[command(
    version,
    about = "Auto-offload DJI drone media into dated, per-flight, parcel-tagged folders"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Offload every mounted DJI drone or card now.
    Run {
        /// Use this volume instead of scanning /Volumes.
        #[arg(long)]
        source: Option<PathBuf>,
        /// Show what would be copied without copying.
        #[arg(long)]
        dry_run: bool,
        /// Don't eject the drone afterwards.
        #[arg(long)]
        no_eject: bool,
        /// Mode used by the launchd agent: quiet when no drone is present.
        #[arg(long, hide = true)]
        auto: bool,
    },
    /// Offline parcel database.
    Parcels {
        #[command(subcommand)]
        cmd: ParcelCmd,
    },
    /// Mark an external drive so every offload is also copied onto it.
    MarkDrive { path: PathBuf },
    /// Stop copying onto a previously marked drive.
    UnmarkDrive { path: PathBuf },
    /// Mark a drive for backup mode: whenever it is plugged in, every DJI file
    /// found on this Mac is checked and any missing ones are copied to it.
    MarkBackup { path: PathBuf },
    /// Stop using a drive for backup mode.
    UnmarkBackup { path: PathBuf },
    /// Run a backup sweep now onto marked backup drives (or `--to PATH`).
    Backup {
        #[arg(long)]
        to: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Delete already-verified files from the connected drone.
    Wipe {
        #[arg(long)]
        source: Option<PathBuf>,
        /// Actually delete. Without it, only shows what would be removed.
        #[arg(long)]
        yes: bool,
    },
    /// Run automatically whenever the drone is plugged in (macOS launchd agent),
    /// and add a `dji-offload` shortcut for Terminal.
    Install {
        /// Don't add the Terminal shortcut (~/.local/bin/dji-offload).
        #[arg(long)]
        no_shortcut: bool,
        /// Start the menu-bar app at login instead; it watches for the drone
        /// and shows the copy in a panel (replaces the mount agent).
        #[arg(long)]
        menubar: bool,
        /// Instead: add the overnight drafts job (`nightly`) as a launchd
        /// agent; nothing else is changed.
        #[arg(long)]
        nightly: bool,
        /// With --nightly: what time to run, 24-hour (default 02:30).
        #[arg(long, requires = "nightly", default_value = "02:30")]
        at: String,
    },
    /// Remove the launchd agents. Copied footage is never touched.
    Uninstall {
        /// Remove only the overnight drafts agent.
        #[arg(long)]
        nightly: bool,
    },
    /// The menu-bar app (macOS): watches for the drone and shows each copy
    /// in a floating panel and a live map.
    Menubar {
        /// Replay a made-up run, to see the panel without a drone.
        #[arg(long)]
        demo: bool,
    },
    /// Say who a flight is for, then (re)build its deliverables:
    /// `tag ~/Drone/2026-04-28/Flight-1_1827 --client "Example Realty" --library`.
    Tag {
        /// The flight folder (or just its name, e.g. Flight-1_1827).
        folder: PathBuf,
        #[arg(long)]
        client: Option<String>,
        /// Add to the already-flown library (catalog + watermarked samples).
        #[arg(long)]
        library: bool,
        /// Mark for your own marketing.
        #[arg(long)]
        promo: bool,
        /// Also write parcel-boundary copies of the client photos.
        #[arg(long)]
        overlay: bool,
        #[arg(long)]
        package: Option<String>,
        /// Remove all tags first.
        #[arg(long)]
        clear: bool,
        /// Pick with the same dialog shown after an offload.
        #[arg(long)]
        ask: bool,
    },
    /// Pick a flight's main target (the house, say) so the report features
    /// photos that show it, not the neighbouring plots:
    /// `target ~/Drone/2026-04-28/Flight-1_1827 --at 31.91,-110.01 --label house`.
    /// With no option, shows the current target.
    Target {
        /// The flight folder (or just its name, e.g. Flight-1_1827).
        folder: PathBuf,
        /// The target's position, LAT,LON.
        #[arg(long, allow_hyphen_values = true, conflicts_with_all = ["photo", "centre"])]
        at: Option<String>,
        /// Aim at where the middle of this photo meets the ground (file name,
        /// delivered name or camera number such as 0042).
        #[arg(long, conflicts_with = "centre")]
        photo: Option<String>,
        /// Back to the centre of the main parcel (the default).
        #[arg(long, alias = "center")]
        centre: bool,
        /// What the target is, for captions and file names (default "main building").
        #[arg(long)]
        label: Option<String>,
    },
    /// Rebuild a flight's client delivery and report from the copied files
    /// (never touches the drone), with your picks. Each option replaces
    /// what was saved; options left out keep it. Also writes choose.html in
    /// the flight folder to pick photos by eye:
    /// `report ~/Drone/2026-04-28/Flight-1_1827 --cover 0042 --exclude 0050,0051`.
    Report {
        /// The flight folder (or just its name, e.g. Flight-1_1827).
        folder: PathBuf,
        /// The cover photo (file name, delivered name or camera number); `auto` to let it pick.
        #[arg(long)]
        cover: Option<String>,
        /// Exactly the photos given full pages, comma-separated.
        #[arg(long, value_delimiter = ',')]
        feature: Option<Vec<String>>,
        /// Photos to leave out of the delivery, report and samples, comma-separated.
        #[arg(long, value_delimiter = ',')]
        exclude: Option<Vec<String>>,
        #[arg(long)]
        client: Option<String>,
        /// Forget the saved cover, featured and left-out photos first (the target stays).
        #[arg(long)]
        reset: bool,
        /// Don't write choose.html.
        #[arg(long)]
        no_chooser: bool,
    },
    /// Controller flight logs: pull, import, decode, match, running flights.csv.
    Logs {
        #[command(subcommand)]
        cmd: logs::LogsCmd,
    },
    /// Pull full-resolution frames out of a video clip (needs ffmpeg; exiftool
    /// adds GPS and heading): `stills DJI_0042_D.MP4 --at 0:12.4,1:03`.
    Stills {
        clip: PathBuf,
        /// Times into the clip: seconds (12.4), M:SS (1:03) or H:MM:SS; comma-separated.
        #[arg(long, required = true, value_delimiter = ',')]
        at: Vec<String>,
        /// Where to write the JPEGs (default: a Stills folder beside the clip).
        #[arg(long)]
        out: Option<PathBuf>,
        /// D-Log M to Rec.709 .cube LUT (default: the `dlogm-lut` setting).
        #[arg(long)]
        lut: Option<PathBuf>,
    },
    /// Make "Ready to edit" copies of D-Log M clips (DJI's D-Log M to Rec.709
    /// LUT applied; for editors that cannot apply a LUT). Needs ffmpeg and
    /// `set dlogm-lut`. Without a folder: the flights of the last offload.
    EditCopies {
        /// A flight folder.
        flight: Option<PathBuf>,
        /// Redo copies that are already up to date.
        #[arg(long)]
        force: bool,
    },
    /// Cut a flight's clips into shots from the telemetry alone (orbit,
    /// reveal, pull-back, top-down, pan, hover, transit, climb, take-off and
    /// landing), each with height, speed, smoothness, sun and light, and how
    /// much shows the target. Saved in the flight's .dji-offload/shots.json:
    /// `shots ~/Drone/2026-11-28/Flight-1_1541`.
    Shots {
        /// The flight folder (or just its name, e.g. Flight-1_1541).
        folder: PathBuf,
        /// Print the whole index as JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Don't read any frames (no sharpness; faster).
        #[arg(long)]
        no_frames: bool,
    },
    /// Search a flight's shots, in words or with options:
    /// `find Flight-1_1541 "smoothest backlit reveal toward the house after 4pm"`,
    /// `find Flight-1_1541 --move reveal --light golden --smooth 0.7 --target --top 3`.
    Find {
        /// The flight folder (or just its name).
        folder: PathBuf,
        /// What to look for, in plain words.
        query: Vec<String>,
        /// Camera moves, comma-separated (orbit, reveal, pull-back, top-down, pan, hover, transit, climb, descend, takeoff, landing).
        #[arg(long = "move", value_delimiter = ',')]
        moves: Vec<String>,
        /// Light: golden, blue, daylight, harsh, night (comma-separated).
        #[arg(long, value_delimiter = ',')]
        light: Vec<String>,
        /// Sun direction: backlit, side-lit, front-lit (comma-separated).
        #[arg(long, value_delimiter = ',')]
        lit: Vec<String>,
        /// Smoothness at least this (0 to 1).
        #[arg(long)]
        smooth: Option<f64>,
        /// Shows the target (the picked building, else the parcel centre) for at least half the shot.
        #[arg(long)]
        target: bool,
        /// Looks at the main parcel for at least half the shot.
        #[arg(long)]
        parcel: bool,
        /// At least this many seconds long.
        #[arg(long)]
        min_secs: Option<f64>,
        /// Starts at or after this time of day (4pm, 16:30).
        #[arg(long)]
        after: Option<String>,
        /// Starts before this time of day.
        #[arg(long)]
        before: Option<String>,
        /// Order: best, smooth, target, sharp, long or time.
        #[arg(long)]
        sort: Option<String>,
        /// Show only the first N.
        #[arg(long)]
        top: Option<usize>,
        /// Print the matching shots as JSON.
        #[arg(long)]
        json: bool,
        /// Index the flight again even if shots.json is up to date.
        #[arg(long)]
        rebuild: bool,
    },
    /// One dense picture of a clip: a contact sheet of 24 frames picked
    /// where the shot or the view changes, captioned with height, speed,
    /// heading, gimbal and sharpness, over strips of speed, gimbal, jitter,
    /// on-parcel and the shots. For a flight folder: one per clip plus an
    /// overview with one row per clip. Needs ffmpeg for the frames:
    /// `see DJI_0042_D.MP4`, `see ~/Drone/2026-11-28/Flight-1_1541`.
    See {
        /// A clip, or a flight folder (or just its name).
        target: PathBuf,
        /// Where to write the picture (.jpg or .png); a .see.json goes beside it.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Don't read any frames (telemetry strips only).
        #[arg(long)]
        no_frames: bool,
        /// Send the picture(s) to Claude with this question and print the answer
        /// (needs an API key; see `how ai`).
        #[arg(long)]
        ask: Option<String>,
        /// Model for --ask: fast, smart, haiku, sonnet, opus or a model id.
        #[arg(long, requires = "ask")]
        model: Option<String>,
    },
    /// Show settings, destinations and parcel database age.
    Status,
    /// List the built-in help topics (one plain-language page per feature).
    HelpTopics,
    /// Print a help page in the terminal: `how offload`, `how clear-drone`.
    How {
        /// A topic from `help-topics` (a part of the name is enough).
        #[arg(required = true, num_args = 1..)]
        topic: Vec<String>,
    },
    /// Change a setting, e.g. `set wipe ask` (never | ask | always),
    /// `set gap 10`, `set split-distance 500` (metres, 0 = off), `set low-space 20`, `set rc-cache-warn 1.5` (GB, 0 = off), `set eject off`, `set controller-auto-pull off`, `set parcels on`, `set overlay on`, `set edit-copies off`,
    /// `set destination /Volumes/T7/Drone`. `set anthropic-key` reads an API
    /// key from the keyboard into the Keychain (`--remove` deletes it).
    Set {
        key: String,
        value: Option<String>,
        #[arg(long)]
        remove: bool,
    },
    /// Make a public-safe "free set" for the website, Google Business
    /// Profile and social posts: 1600 and 2400 px JPEGs with all camera
    /// metadata removed (only credit, licence and caption written), optional
    /// short clips, a manifest and CREDIT.txt in `<flight>/Share/<date>/`.
    /// Pictures with faces, people or plates are marked "needs review":
    /// `share ~/Drone/2026-11-28/Flight-1_1541`, `share a.jpg b.jpg --clips`.
    Share {
        /// A flight folder, or JPEGs / clips from one.
        #[arg(required_unless_present = "check_credits", num_args = 1..)]
        targets: Vec<PathBuf>,
        /// Where to write the set (default: Share/<date> in the flight folder).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Also make short 1080p clips (no sound, no metadata) with a poster each.
        #[arg(long)]
        clips: bool,
        /// Where in a clip file the clip starts, in seconds (default 0).
        #[arg(long)]
        clip_start: Option<f64>,
        /// Clip length in seconds (default 12, at most 16).
        #[arg(long, default_value_t = 12.0)]
        clip_secs: f64,
        /// JSON file mapping picture file name -> caption.
        #[arg(long)]
        caption_file: Option<PathBuf>,
        /// Keep the GPS position in the stills (it is removed by default).
        #[arg(long)]
        keep_gps: bool,
        /// Licence of the set: open (CC BY 4.0, default), partner (one named
        /// partner, needs --to) or area (local-area promotion only).
        #[arg(long = "set", default_value = "open")]
        licence_set: String,
        /// Partner name (--set partner) or area name (--set area).
        #[arg(long)]
        to: Option<String>,
        /// Make a set from a client's flight anyway.
        #[arg(long)]
        client_ok: bool,
        /// Instead of making a set, check an existing set folder still has
        /// the credit and licence and no maker or GPS data.
        #[arg(long, value_name = "DIR", conflicts_with_all = ["targets", "clips"])]
        check_credits: Option<PathBuf>,
    },
    /// Check whether the drone, the controller or DJI Fly needs a firmware
    /// update (looks at DJI's release notes at most once a week).
    Firmware {
        /// Ask DJI again now instead of using last week's answer.
        #[arg(long)]
        refresh: bool,
    },
    /// Waypoint missions for DJI Fly: plan one over a parcel, list or inspect mission files.
    Mission {
        #[command(subcommand)]
        cmd: mission::MissionCmd,
    },
    /// Render an edit list (plan.json) to a video with ffmpeg, or build one
    /// from picks: `cut plan.json -o out.mp4`, `cut --picks FILE --preset gbp30`,
    /// `cut --auto FLIGHT --preset vertical15`.
    Cut {
        /// The edit list to render.
        plan: Option<PathBuf>,
        /// Build the edit list from a picks.json.
        #[arg(long)]
        picks: Option<PathBuf>,
        /// Build it from a flight folder (picks shots by simple rules if there is no picks.json).
        #[arg(long)]
        auto: Option<PathBuf>,
        /// gbp30, yt60 or vertical15.
        #[arg(long)]
        preset: Option<String>,
        /// With yt60: 3840x2160 instead of 1920x1080.
        #[arg(long = "4k")]
        four_k: bool,
        /// Where to write the video (or the plan, with --plan-only).
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Only write the edit list so you can change it first.
        #[arg(long)]
        plan_only: bool,
        #[arg(long, hide = true)]
        test_scale: Option<f64>,
    },
    /// Claude in the loop: pick shots and write captions (see `how ai`).
    Ai {
        #[command(subcommand)]
        cmd: AiCmd,
    },
    /// Let Claude work on your drone footage: runs a Model Context Protocol
    /// server on stdin/stdout (see `how mcp`). `mcp --print-config` prints the
    /// settings to paste into Claude Desktop and the `claude mcp add` command.
    Mcp {
        /// Print ready-to-paste setup for Claude Desktop and Claude Code, then exit.
        #[arg(long)]
        print_config: bool,
        /// Another folder the tools may read and write in (besides the destination). Repeatable.
        #[arg(long = "root")]
        roots: Vec<PathBuf>,
    },
    /// Overnight drafts: for each flight offloaded since the last run, refresh
    /// the shot index, draw sheets, pick shots, render drafts and stills, and
    /// write a morning review in the Drafts folder.
    Nightly {
        /// Say what would be done; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Only this flight (a folder, or just its name), whatever the window or the battery.
        #[arg(long)]
        flight: Option<PathBuf>,
        /// Redo flights that were already drafted.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum AiCmd {
    /// Is a key set, which models, and this month's estimated spend.
    Status,
    /// Pick shots, stills and captions for a flight into .dji-offload/picks.json.
    Pick {
        /// A flight folder (or just its name).
        flight: PathBuf,
        /// fast, smart, haiku, sonnet, opus or a model id (default: the smart model).
        #[arg(long)]
        model: Option<String>,
        /// Show the request size and estimated cost; send nothing.
        #[arg(long)]
        dry_run: bool,
        /// Pick by score only, no AI.
        #[arg(long)]
        heuristic: bool,
        /// Use the Batch API (half price, ready within an hour or so).
        #[arg(long)]
        batch: bool,
    },
    /// Is this flight's batch finished?
    BatchStatus { flight: PathBuf },
    /// Fetch a finished batch and write picks.json.
    BatchCollect { flight: PathBuf },
}

#[derive(Subcommand)]
enum ParcelCmd {
    /// Download the latest Cochise County parcels and city limits (needs internet).
    Update,
    /// Look up the parcel at a point, offline (e.g. `lookup 31.55 -110.27`).
    #[command(allow_negative_numbers = true)]
    Lookup { lat: f64, lon: f64 },
}

/// `'path'` for a shell, so a printed command can be pasted as is.
fn shell_quote(p: &std::path::Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
}

fn parcel_db() -> Result<PathBuf> {
    Ok(pipeline::parcel_db(&state_dir()?))
}

fn open_lookup(cfg: &Config) -> Option<geo::Lookup> {
    pipeline::open_lookup(cfg, &state_dir().ok()?)
}

/// The ledger's flight for a folder path or name, its place, and the folder.
fn find_flight(
    cfg: &Config,
    ledger: &ledger::Ledger,
    folder: &std::path::Path,
) -> Result<(flights::Flight, geo::Place, PathBuf)> {
    let want = folder
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let date_hint = folder
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_string_lossy().parse::<chrono::NaiveDate>().ok());
    let matches: Vec<_> = ledger
        .all_flights()?
        .into_iter()
        .filter(|(f, _)| {
            f.folder.as_deref() == Some(want.as_str()) && date_hint.is_none_or(|d| d == f.date)
        })
        .collect();
    let (flight, place) = match matches.len() {
        0 => bail!("no flight folder named {want} in the ledger"),
        1 => matches.into_iter().next().unwrap(),
        _ => bail!("{want} exists on several dates; pass the full path"),
    };
    let dir = cfg
        .destination
        .join(flight.date.to_string())
        .join(flight.folder.clone().unwrap_or_default());
    // A full path to a copy elsewhere (a mirror drive) is used as given.
    let dir = if !dir.is_dir() && folder.is_dir() {
        folder.to_path_buf()
    } else {
        dir
    };
    Ok((flight, place, dir))
}

/// Resolve comma-separated photo names to original file names (no blanks, no repeats).
fn photo_names(
    dir: &std::path::Path,
    photos: &[PathBuf],
    wanted: &[String],
) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for w in wanted.iter().map(|w| w.trim()).filter(|w| !w.is_empty()) {
        let n = target::resolve(dir, photos, w)?;
        if !out.iter().any(|o| o.eq_ignore_ascii_case(&n)) {
            out.push(n);
        }
    }
    Ok(out)
}

/// What indexing a flight's shots needs: its folder, parcel, target, logs, tools.
struct ShotEnv {
    dir: PathBuf,
    site: Option<naming::Site>,
    choices: target::Choices,
    logs: Option<pointing::LogLookup>,
    ffmpeg: Option<PathBuf>,
    lut: Option<PathBuf>,
    offset: i32,
}

impl ShotEnv {
    /// For a flight folder (a path, or a name the ledger knows).
    fn new(cfg: &Config, folder: &std::path::Path) -> Result<ShotEnv> {
        let found = ledger::Ledger::open(&state_dir()?.join("ledger.db"))
            .ok()
            .and_then(|l| find_flight(cfg, &l, folder).ok());
        let (dir, rings) = match found {
            Some((_, place, dir)) => {
                let rings =
                    open_lookup(cfg).and_then(|lk| lk.geometry(&place.main()?.apn).ok().flatten());
                (dir, rings)
            }
            None if folder.is_dir() => (folder.to_path_buf(), None),
            None => bail!(
                "{} is not a flight folder (and no flight by that name is in the ledger)",
                folder.display()
            ),
        };
        let logs = pointing::LogLookup::open(
            &logs::Paths::from_config(cfg).decoded_dir(),
            cfg.log_utc_offset_minutes,
        );
        Ok(ShotEnv {
            site: rings.as_deref().and_then(naming::Site::new),
            choices: target::Choices::load(&dir).unwrap_or_default(),
            dir,
            logs: (!logs.is_empty()).then_some(logs),
            ffmpeg: stills::find_tool("ffmpeg"),
            lut: (!cfg.dlogm_lut.is_empty()).then(|| PathBuf::from(&cfg.dlogm_lut)),
            offset: cfg.log_utc_offset_minutes,
        })
    }

    fn aim(&self) -> Option<target::Aim<'_>> {
        target::Aim::for_flight(&self.choices, self.site.as_ref())
    }

    fn opts<'a>(
        &'a self,
        aim: Option<&'a target::Aim<'a>>,
        no_frames: bool,
    ) -> shots::IndexOpts<'a> {
        let target_label = aim.map(|a| {
            if a.explicit {
                format!("picked ({})", self.choices.label())
            } else {
                "parcel centre".to_string()
            }
        });
        shots::IndexOpts {
            logs: self.logs.as_ref(),
            aim,
            target_label,
            utc_offset_min: self.offset,
            ffmpeg: self.ffmpeg.clone(),
            lut: self.lut.clone(),
            no_frames,
        }
    }

    fn notes(&self) {
        if self.logs.is_none() {
            eprintln!(
                "note: no decoded flight logs, so camera pitch and heading may be missing (run `dji-offload logs run`)"
            );
        }
        if self.site.is_none() && self.choices.target.is_none() {
            eprintln!(
                "note: no parcel or target for this flight, so on-target and on-parcel are left out"
            );
        }
    }
}

fn build_ctx<'a>(
    cfg: &'a Config,
    flight: &'a flights::Flight,
    place: &'a geo::Place,
    dir: &'a std::path::Path,
    job: &'a jobs::Job,
    lookup: Option<&'a geo::Lookup>,
    checks: Option<&'a outputs::FieldReport>,
) -> outputs::BuildCtx<'a> {
    outputs::BuildCtx {
        dir,
        flight,
        place,
        job,
        cfg,
        lookup,
        checks,
        fingerprint: None,
        parcel_date: None,
        videos: 0,
    }
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Run {
            source,
            dry_run,
            no_eject,
            auto,
        } => {
            let ui = term_ui::TermUi::new(auto, dry_run);
            let started = std::time::SystemTime::now();
            let r = pipeline::run(
                &pipeline::RunOpts {
                    source,
                    dry_run,
                    no_eject,
                    auto,
                },
                &ui,
            );
            // The summary is out and the drone is ejected: now the slow part.
            if r.is_ok()
                && !dry_run
                && let Ok(cfg) = Config::load()
            {
                let rep = editcopy::after_run(&cfg, started, &|l| println!("{l}"));
                rep.lines().iter().for_each(|l| println!("{l}"));
            }
            r
        }
        Cmd::Parcels {
            cmd: ParcelCmd::Update,
        } => {
            let db = parcel_db()?;
            println!("Downloading Cochise County parcels and Arizona city limits…");
            let (p, c) = geo::update(&db, &mut |what, n| {
                if what == "parcels" && n % 10_000 < 2000 {
                    println!("  {n} parcels");
                }
            })?;
            println!(
                "Done: {p} parcels, {c} incorporated cities/towns -> {}",
                db.display()
            );
            if let Ok(l) = geo::Lookup::open(&db) {
                println!("Public land: {}", l.land_summary());
            }
            Ok(())
        }
        Cmd::Parcels {
            cmd: ParcelCmd::Lookup { lat, lon },
        } => {
            let l = geo::Lookup::open(&parcel_db()?)
                .context("no parcel database; run `parcels update`")?;
            match l.parcel(lat, lon)? {
                Some(p) => {
                    println!("APN:     {}", p.apn);
                    println!(
                        "Address: {}",
                        p.situs
                            .as_deref()
                            .map(geo::title_case)
                            .unwrap_or_else(|| "none on file".into())
                    );
                    if let Some(a) = p.acres {
                        println!("Acres:   {a:.2}");
                    }
                }
                None => println!("No county parcel at that point."),
            }
            if let Some(land) = l.land_at(lat, lon)? {
                println!("Land:    {}", land.line());
            }
            if let Some(plss) = l.plss_at(lat, lon)? {
                println!("PLSS:    {plss}");
            }
            println!(
                "City:    {}",
                l.city(lat, lon)?
                    .unwrap_or_else(|| "Unincorporated Cochise County".into())
            );
            Ok(())
        }
        Cmd::MarkDrive { path } => {
            detect::mark_destination(&path)?;
            println!(
                "Marked. Offloads will also go to {}.",
                path.join(Config::load()?.external_folder).display()
            );
            Ok(())
        }
        Cmd::UnmarkDrive { path } => {
            detect::unmark_destination(&path)?;
            println!("Unmarked {}.", path.display());
            Ok(())
        }
        Cmd::MarkBackup { path } => {
            backup::mark(&path)?;
            println!(
                "Marked as a backup drive. Plugging it in will back up every DJI file on this Mac to {}.",
                path.join(Config::load()?.backup_folder).display()
            );
            Ok(())
        }
        Cmd::UnmarkBackup { path } => {
            backup::unmark(&path)?;
            println!("Unmarked {}.", path.display());
            Ok(())
        }
        Cmd::Backup { to, dry_run } => {
            let cfg = Config::load()?;
            let ledger = ledger::Ledger::open(&state_dir()?.join("ledger.db"))?;
            if to.is_none() && detect::marked_backups(&cfg.volumes_root).is_empty() {
                bail!("no backup drive marked; use `mark-backup PATH` or `backup --to PATH`");
            }
            run_backups(
                &cfg,
                &ledger,
                &term_ui::TermUi::new(false, dry_run),
                to,
                dry_run,
            )
        }
        Cmd::Wipe { source, yes } => {
            let cfg = Config::load()?;
            let src = match source {
                Some(p) => detect::inspect(&p)
                    .with_context(|| format!("{} has no DJI DCIM folder", p.display()))?,
                None => detect::sources(&cfg.volumes_root)
                    .into_iter()
                    .next()
                    .context("no DJI drone connected")?,
            };
            let ledger = ledger::Ledger::open(&state_dir()?.join("ledger.db"))?;
            let dests = offload::destinations(&cfg);
            let plan = wipe::plan(&ledger, &src.mount, &dests, &cfg.skip_extensions)?;
            println!(
                "{} files ({}) are verified on every destination and can be deleted; {} would stay.",
                plan.delete.len(),
                space::gb(plan.bytes),
                plan.keep.len()
            );
            for (name, why) in plan.keep.iter().take(10) {
                println!("  keep {name}: {why}");
            }
            if !yes {
                println!("Nothing deleted. Re-run with --yes to delete.");
                return Ok(());
            }
            let (n, errs) = wipe::execute(&plan);
            for e in &errs {
                eprintln!("error: {e}");
            }
            println!("Deleted {n} files from {}.", src.mount.display());
            Ok(())
        }
        Cmd::Install {
            nightly: true, at, ..
        } => {
            let plist = macos::install_nightly(&state_dir()?, &at)?;
            println!(
                "Installed the nightly drafts agent: {} (runs `dji-offload nightly` daily at {at}; log: ~/Library/Logs/dji-offload-nightly.log)",
                plist.display()
            );
            Ok(())
        }
        Cmd::Install {
            no_shortcut,
            menubar,
            ..
        } => {
            let plist = if menubar {
                macos::install_menubar(&state_dir()?, true)?
            } else {
                macos::install(&state_dir()?)?
            };
            println!("Installed launchd agent: {}", plist.display());
            if no_shortcut {
                macos::remove_shortcut()?;
            } else {
                let link = macos::add_shortcut(&state_dir()?.join("bin/dji-offload"))?;
                println!(
                    "Shortcut: {} (open a new Terminal window, then type `dji-offload`)",
                    link.display()
                );
            }
            if !parcel_db()?.exists() {
                println!("Fetching the parcel database (one time, ~50 MB download)…");
                if let Err(e) = geo::update(&parcel_db()?, &mut |_, _| {}) {
                    println!(
                        "Parcel download failed ({e:#}); run `dji-offload parcels update` when online."
                    );
                }
            }
            println!(
                "Plug in the drone to test. Copies go to {}.",
                Config::load()?.destination.display()
            );
            Ok(())
        }
        Cmd::Uninstall { nightly: true } => {
            macos::uninstall_nightly()?;
            println!("Removed the nightly drafts agent. Your drafts and footage were not touched.");
            Ok(())
        }
        Cmd::Uninstall { nightly: false } => {
            macos::uninstall()?;
            macos::remove_shortcut()?;
            println!("Removed the launchd agent. Your footage and settings were not touched.");
            Ok(())
        }
        #[cfg(target_os = "macos")]
        Cmd::Menubar { demo } => gui::run(demo),
        #[cfg(not(target_os = "macos"))]
        Cmd::Menubar { .. } => {
            println!("The menu-bar app is macOS-only. Use `dji-offload run` here.");
            Ok(())
        }
        Cmd::Tag {
            folder,
            client,
            library,
            promo,
            overlay,
            package,
            clear,
            ask,
        } => {
            let cfg = Config::load()?;
            let ledger = ledger::Ledger::open(&state_dir()?.join("ledger.db"))?;
            let (flight, place, dir) = find_flight(&cfg, &ledger, &folder)?;
            let mut job = if clear {
                jobs::Job::default()
            } else {
                ledger.job(flight.date, flight.num)?.unwrap_or(jobs::Job {
                    overlay: cfg.overlay,
                    ..jobs::Job::default()
                })
            };
            if ask {
                let label = format!("Flight {} on {}", flight.num, flight.date);
                job = jobs::ask(&label, &ledger.recent_clients(8)?, &job).context("cancelled")?;
            }
            if client.is_some() {
                job.client = client;
            }
            job.library |= library;
            job.promo |= promo;
            job.overlay |= overlay;
            if package.is_some() {
                job.package = package;
            }
            ledger.set_job(flight.date, flight.num, &job)?;
            println!("Flight {} on {}: {}", flight.num, flight.date, job.label());
            let lookup = open_lookup(&cfg);
            let label = format!("Flight {} on {}", flight.num, flight.date);
            process_flight(
                &cfg,
                &ledger,
                lookup.as_ref(),
                &flight,
                &place,
                &dir,
                &job,
                &label,
                &term_ui::TermUi::new(false, false),
                false,
            )?;
            rebuild_records(&cfg, &ledger)?;
            println!("Spreadsheets updated in {}", cfg.destination.display());
            Ok(())
        }
        Cmd::Target {
            folder,
            at,
            photo,
            centre,
            label,
        } => {
            let cfg = Config::load()?;
            let ledger = ledger::Ledger::open(&state_dir()?.join("ledger.db"))?;
            let found = find_flight(&cfg, &ledger, &folder);
            let dir = match &found {
                Ok((_, _, d)) => d.clone(),
                Err(_) if folder.is_dir() => folder.clone(),
                Err(e) => bail!("{e:#}"),
            };
            let before = target::Choices::load(&dir)?;
            let mut ch = before.clone();
            if let Some(a) = at {
                let (lat, lon) = target::parse_at(&a)?;
                ch.target = Some(target::Target {
                    lat,
                    lon,
                    photo: None,
                });
            } else if let Some(p) = photo {
                let name = target::resolve(&dir, &outputs::photos_in(&dir), &p)?;
                let shot = coverage::read_shot(&dir.join(&name))
                    .with_context(|| format!("{name} has no GPS position"))?;
                let (lon, lat) = target::look_at(&shot)
                    .with_context(|| format!("{name} has no camera heading, so where it looked is unknown; use --at LAT,LON"))?;
                if shot.gimbal_pitch.is_none_or(|p| p > -5.0) || shot.rel_alt_m.is_none() {
                    println!(
                        "Note: {name} looks at the horizon or has no height, so its centre point is a rough guess; --at is more exact."
                    );
                }
                ch.target = Some(target::Target {
                    lat,
                    lon,
                    photo: Some(name),
                });
            } else if centre {
                ch.target = None;
            }
            if let Some(l) = label {
                let l = l.trim().to_string();
                ch.label = (!l.is_empty()).then_some(l);
            }
            if ch != before {
                ch.save(&dir)?;
            }
            match &ch.target {
                Some(t) => println!(
                    "Target ({}): {:.6}, {:.6}{}",
                    ch.label(),
                    t.lat,
                    t.lon,
                    t.photo
                        .as_deref()
                        .map(|p| format!(", where {p} looks"))
                        .unwrap_or_default()
                ),
                None => {
                    println!("Target: the centre of the main parcel (pick one with --at, --photo)")
                }
            }
            if let Ok((flight, place, _)) = &found {
                let lookup = open_lookup(&cfg);
                let job = jobs::Job::default();
                println!(
                    "{}",
                    outputs::target_summary(&build_ctx(
                        &cfg,
                        flight,
                        place,
                        &dir,
                        &job,
                        lookup.as_ref(),
                        None
                    ))?
                );
            }
            if ch != before {
                println!(
                    "Saved in {}. Rebuild with: dji-offload report {}",
                    target::Choices::path(&dir).display(),
                    shell_quote(&dir)
                );
            }
            Ok(())
        }
        Cmd::Report {
            folder,
            cover,
            feature,
            exclude,
            client,
            reset,
            no_chooser,
        } => {
            let cfg = Config::load()?;
            let ledger = ledger::Ledger::open(&state_dir()?.join("ledger.db"))?;
            let (flight, place, dir) = find_flight(&cfg, &ledger, &folder)?;
            let photos = outputs::photos_in(&dir);
            if photos.is_empty() {
                bail!("no photos in {}", dir.display());
            }
            let before = target::Choices::load(&dir)?;
            let mut ch = before.clone();
            if reset {
                ch.cover = None;
                ch.feature.clear();
                ch.exclude.clear();
            }
            if let Some(c) = cover {
                let c = c.trim();
                ch.cover = if c.is_empty() || c.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(target::resolve(&dir, &photos, c)?)
                };
            }
            if let Some(f) = feature {
                ch.feature = photo_names(&dir, &photos, &f)?;
            }
            if let Some(x) = exclude {
                ch.exclude = photo_names(&dir, &photos, &x)?;
            }
            if let Some(n) = ch
                .exclude
                .iter()
                .find(|n| ch.is_cover(n) || ch.is_featured(n))
            {
                bail!(
                    "{n} is both left out and chosen as the cover or a feature; drop it from one"
                );
            }
            let mut job = ledger.job(flight.date, flight.num)?.unwrap_or(jobs::Job {
                overlay: cfg.overlay,
                ..jobs::Job::default()
            });
            if let Some(c) = client
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
            {
                job.client = Some(c);
                ledger.set_job(flight.date, flight.num, &job)?;
            }
            if job.client.is_none() {
                bail!("say who the report is for: add --client \"Name\"");
            }
            if ch != before {
                ch.save(&dir)?;
            }
            let lookup = open_lookup(&cfg);
            let label = format!("Flight {} on {}", flight.num, flight.date);
            let ui = term_ui::TermUi::new(false, false);
            let checks = process_flight(
                &cfg,
                &ledger,
                lookup.as_ref(),
                &flight,
                &place,
                &dir,
                &job,
                &label,
                &ui,
                false,
            )?;
            rebuild_records(&cfg, &ledger)?;
            let picked = |v: &[String]| {
                if v.is_empty() {
                    "automatic".to_string()
                } else {
                    v.len().to_string()
                }
            };
            println!(
                "Cover: {} · featured: {} · left out: {}",
                ch.cover.as_deref().unwrap_or("automatic"),
                picked(&ch.feature),
                ch.exclude.len()
            );
            if !no_chooser {
                let page = outputs::write_chooser(&build_ctx(
                    &cfg,
                    &flight,
                    &place,
                    &dir,
                    &job,
                    lookup.as_ref(),
                    checks.as_ref(),
                ))?;
                println!("To pick photos by eye, open {}", page.display());
            }
            Ok(())
        }
        Cmd::Logs { cmd } => logs::run_cmd(cmd),
        Cmd::Stills { clip, at, out, lut } => {
            stills::run(&stills::Opts { clip, at, out, lut }, &Config::load()?)
        }
        Cmd::EditCopies { flight, force } => editcopy::run_cmd(&Config::load()?, flight, force),
        Cmd::Shots {
            folder,
            json,
            no_frames,
        } => {
            let cfg = Config::load()?;
            let env = ShotEnv::new(&cfg, &folder)?;
            env.notes();
            let aim = env.aim();
            let idx = shots::index_flight(&env.dir, &env.opts(aim.as_ref(), no_frames), &|n| {
                eprintln!("  {n}")
            });
            let path = idx.save(&env.dir)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&idx)?);
            } else {
                println!("{}", shots::summary(&idx));
                print!("{}", shots::table(&idx.shots().collect::<Vec<_>>()));
                println!("Saved {}", path.display());
            }
            Ok(())
        }
        Cmd::Find {
            folder,
            query,
            moves,
            light,
            lit,
            smooth,
            target,
            parcel,
            min_secs,
            after,
            before,
            sort,
            top,
            json,
            rebuild,
        } => {
            use shots::find::{Filter, Sort, parse_clock, parse_query};
            let mut f = Filter {
                smooth,
                target,
                parcel,
                min_secs,
                top,
                ..Default::default()
            };
            for m in &moves {
                let m = shots::Move::parse(m).with_context(|| format!("unknown move `{m}`"))?;
                f.include_ground |= m.is_ground();
                f.moves.push(m);
            }
            for l in &light {
                f.light.push(shots::sun::Light::parse(l).with_context(|| {
                    format!("unknown light `{l}`; use golden, blue, daylight, harsh or night")
                })?);
            }
            for l in &lit {
                f.lit.push(shots::sun::Lit::parse(l).with_context(|| {
                    format!("unknown sun direction `{l}`; use backlit, side-lit or front-lit")
                })?);
            }
            let clock = |s: &str| {
                parse_clock(s)
                    .with_context(|| format!("`{s}` is not a time of day; use 4pm or 16:30"))
            };
            f.after = after.as_deref().map(clock).transpose()?;
            f.before = before.as_deref().map(clock).transpose()?;
            if let Some(s) = sort {
                f.sort = Sort::parse(&s)?;
            }
            parse_query(&query.join(" "), &mut f)?;
            let cfg = Config::load()?;
            let env = ShotEnv::new(&cfg, &folder)?;
            let clips = grab::find_clips(&env.dir);
            let idx = match shots::ShotIndex::load(&env.dir)
                .filter(|i| !rebuild && i.is_current(&clips))
            {
                Some(i) => i,
                None => {
                    eprintln!("Indexing the shots of {} first…", env.dir.display());
                    env.notes();
                    let aim = env.aim();
                    let i = shots::index_flight(&env.dir, &env.opts(aim.as_ref(), false), &|n| {
                        eprintln!("  {n}")
                    });
                    i.save(&env.dir)?;
                    i
                }
            };
            let hits = f.apply(idx.shots());
            if json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else if hits.is_empty() {
                println!("No shots match. {}", shots::summary(&idx));
            } else {
                print!("{}", shots::table(&hits));
                println!(
                    "Look closer: dji-offload see {}",
                    shell_quote(&env.dir.join(&hits[0].clip))
                );
            }
            Ok(())
        }
        Cmd::See {
            target: what,
            out,
            no_frames,
            ask,
            model,
        } => {
            let cfg = Config::load()?;
            let flight = if what.is_file() {
                what.parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from("."))
            } else {
                what.clone()
            };
            let env = ShotEnv::new(&cfg, &flight)?;
            env.notes();
            let aim = env.aim();
            let target = if what.is_file() {
                what.clone()
            } else {
                env.dir.clone()
            };
            let o = see::Opts {
                target,
                out,
                index: env.opts(aim.as_ref(), no_frames),
            };
            let written = see::run(&o, &|l| eprintln!("{l}"))?;
            for p in &written {
                println!("{}", p.display());
            }
            if let Some(q) = ask {
                ai::cmd::run_ask(&written, &q, model.as_deref())?;
            }
            Ok(())
        }
        Cmd::Set { key, value, remove } => {
            if key == "anthropic-key" {
                println!("{}", ai::cmd::set_key(remove)?);
                return Ok(());
            }
            let Some(value) = value else {
                bail!("`set {key}` needs a value")
            };
            println!("{}", Config::load()?.set(&key, &value)?);
            Ok(())
        }
        Cmd::Share {
            targets,
            out,
            clips,
            clip_start,
            clip_secs,
            caption_file,
            keep_gps,
            licence_set,
            to,
            client_ok,
            check_credits,
        } => {
            if let Some(dir) = check_credits {
                let bad = share::check_credits(&dir)?;
                if bad.is_empty() {
                    println!(
                        "{}: credit, licence and clean metadata on every picture",
                        dir.display()
                    );
                    return Ok(());
                }
                for b in &bad {
                    eprintln!("  {b}");
                }
                bail!("{} problem(s) in {}", bad.len(), dir.display());
            }
            let detector = share::default_detector();
            let env = share::env_for_machine(detector.as_ref());
            let o = share::Opts {
                targets,
                out,
                clips,
                clip_start,
                clip_secs,
                caption_file,
                keep_gps,
                set: share::SetKind::parse(&licence_set)?,
                to,
                client_ok,
            };
            let r = share::run(&o, &env, &|l| eprintln!("note: {l}"))?;
            println!("{}", r.out_dir.display());
            println!(
                "{} approved, {} need review (people and plate check: {})",
                r.manifest.auto_approved.len(),
                r.manifest.needs_review.len(),
                r.manifest.detector
            );
            for f in &r.manifest.needs_review {
                println!("  review: {f}");
            }
            Ok(())
        }
        Cmd::HelpTopics => {
            print!("{}", help::topics_text());
            Ok(())
        }
        Cmd::How { topic } => {
            print!("{}", help::how_text(&topic.join(" "))?);
            Ok(())
        }
        Cmd::Status => {
            let cfg = Config::load()?;
            println!("Config:        {}", config::config_path()?.display());
            let auto = if macos::menubar_installed() {
                "menu-bar app, starts at login"
            } else if macos::installed() {
                "installed"
            } else {
                "not installed (dji-offload install)"
            };
            println!("Auto-run:      {auto}");
            println!(
                "Nightly:       {}",
                if macos::nightly_installed() {
                    "installed (drafts overnight)"
                } else {
                    "not installed (dji-offload install --nightly)"
                }
            );
            for d in offload::destinations(&cfg) {
                println!("Destination:   {}", d.display());
            }
            for d in detect::marked_backups(&cfg.volumes_root) {
                println!("Backup drive:  {}", d.join(&cfg.backup_folder).display());
            }
            if let Some(free) = space::available(&cfg.destination) {
                println!(
                    "Free space:    {} at {}",
                    space::gb(free),
                    cfg.destination.display()
                );
            }
            println!("Flight gap:    {} min", cfg.flight_gap_minutes);
            println!(
                "Flight split:  {}",
                if cfg.flight_split_meters == 0 {
                    "off".into()
                } else {
                    format!("{} m", cfg.flight_split_meters)
                }
            );
            println!("Wipe drone:    {}", cfg.wipe_after_offload);
            println!(
                "Parcel lines:  {} by default",
                if cfg.overlay { "on" } else { "off" }
            );
            let lut = if cfg.dlogm_lut.is_empty() {
                "no LUT set (dji-offload set dlogm-lut FILE)".to_string()
            } else {
                cfg.dlogm_lut.clone()
            };
            println!(
                "Edit copies:   {} ({lut})",
                if cfg.edit_copies { "on" } else { "off" }
            );
            match open_lookup(&cfg) {
                Some(l) => println!(
                    "Parcels:       local copy from {}",
                    l.updated().unwrap_or_default()
                ),
                None => println!("Parcels:       not downloaded (dji-offload parcels update)"),
            }
            let s = detect::sources(&cfg.volumes_root);
            println!(
                "Drones now:    {}",
                if s.is_empty() {
                    "none".into()
                } else {
                    s.iter()
                        .map(|s| format!("{} at {}", s.model, s.mount.display()))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            );
            Ok(())
        }
        Cmd::Firmware { refresh } => {
            let cfg = Config::load()?;
            print!("{}", firmware::command(&cfg, refresh));
            Ok(())
        }
        Cmd::Mission { cmd } => mission::run_cmd(&Config::load()?, cmd),
        Cmd::Cut {
            plan,
            picks,
            auto,
            preset,
            four_k,
            out,
            plan_only,
            test_scale,
        } => {
            let cfg = Config::load()?;
            cut::run(
                cut::Args {
                    plan,
                    picks,
                    auto,
                    preset,
                    four_k,
                    out,
                    plan_only,
                    test_scale,
                },
                &cfg,
            )
        }
        Cmd::Ai { cmd } => match cmd {
            AiCmd::Status => ai::cmd::run_status(),
            AiCmd::Pick {
                flight,
                model,
                dry_run,
                heuristic,
                batch,
            } => ai::cmd::run_pick(&ai::cmd::PickArgs {
                flight,
                model,
                dry_run,
                heuristic,
                batch,
            }),
            AiCmd::BatchStatus { flight } => ai::cmd::run_batch_status(&flight),
            AiCmd::BatchCollect { flight } => ai::cmd::run_batch_collect(&flight),
        },
        Cmd::Mcp {
            print_config,
            roots,
        } => mcp::run_cmd(print_config, roots),
        Cmd::Nightly {
            dry_run,
            flight,
            force,
        } => nightly::run_cmd(&nightly::Opts {
            dry_run,
            flight,
            force,
        }),
    }
}
