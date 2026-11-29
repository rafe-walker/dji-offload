//! dji-offload: plug in a DJI drone, and its photos and videos are copied,
//! verified and sorted into dated, per-flight folders tagged with the parcel
//! they were shot over.

mod backup;
mod bundle;
mod config;
mod copy;
mod coverage;
mod detect;
mod editcopy;
mod events;
mod flights;
mod geo;
#[cfg(target_os = "macos")]
mod gui;
mod imaging;
mod jobs;
mod kml;
mod land;
mod ledger;
mod logs;
mod macos;
mod media;
mod naming;
mod offload;
mod outputs;
mod overlay;
#[allow(dead_code)] // a small general-purpose PDF toolkit; not every primitive is used yet
mod pdfkit;
mod pipeline;
mod pointing;
mod records;
mod report;
mod report_pdf;
mod space;
mod stills;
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
#[command(version, about = "Auto-offload DJI drone media into dated, per-flight, parcel-tagged folders")]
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
    },
    /// Remove the launchd agents. Copied footage is never touched.
    Uninstall,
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
    /// Show settings, destinations and parcel database age.
    Status,
    /// Change a setting, e.g. `set wipe ask` (never | ask | always),
    /// `set gap 10`, `set split-distance 500` (metres, 0 = off), `set low-space 20`, `set rc-cache-warn 1.5` (GB, 0 = off), `set eject off`, `set parcels on`, `set overlay on`, `set edit-copies off`,
    /// `set destination /Volumes/T7/Drone`.
    Set { key: String, value: String },
}

#[derive(Subcommand)]
enum ParcelCmd {
    /// Download the latest Cochise County parcels and city limits (needs internet).
    Update,
    /// Look up the parcel at a point, offline (e.g. `lookup 31.55 -110.27`).
    #[command(allow_negative_numbers = true)]
    Lookup { lat: f64, lon: f64 },
}

fn parcel_db() -> Result<PathBuf> {
    Ok(pipeline::parcel_db(&state_dir()?))
}

fn open_lookup(cfg: &Config) -> Option<geo::Lookup> {
    pipeline::open_lookup(cfg, &state_dir().ok()?)
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Run { source, dry_run, no_eject, auto } => {
            let ui = term_ui::TermUi::new(auto, dry_run);
            let started = std::time::SystemTime::now();
            let r = pipeline::run(&pipeline::RunOpts { source, dry_run, no_eject, auto }, &ui);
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
        Cmd::Parcels { cmd: ParcelCmd::Update } => {
            let db = parcel_db()?;
            println!("Downloading Cochise County parcels and Arizona city limits…");
            let (p, c) = geo::update(&db, &mut |what, n| {
                if what == "parcels" && n % 10_000 < 2000 {
                    println!("  {n} parcels");
                }
            })?;
            println!("Done: {p} parcels, {c} incorporated cities/towns -> {}", db.display());
            if let Ok(l) = geo::Lookup::open(&db) {
                println!("Public land: {}", l.land_summary());
            }
            Ok(())
        }
        Cmd::Parcels { cmd: ParcelCmd::Lookup { lat, lon } } => {
            let l = geo::Lookup::open(&parcel_db()?).context("no parcel database; run `parcels update`")?;
            match l.parcel(lat, lon)? {
                Some(p) => {
                    println!("APN:     {}", p.apn);
                    println!("Address: {}", p.situs.as_deref().map(geo::title_case).unwrap_or_else(|| "none on file".into()));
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
            println!("City:    {}", l.city(lat, lon)?.unwrap_or_else(|| "Unincorporated Cochise County".into()));
            Ok(())
        }
        Cmd::MarkDrive { path } => {
            detect::mark_destination(&path)?;
            println!("Marked. Offloads will also go to {}.", path.join(Config::load()?.external_folder).display());
            Ok(())
        }
        Cmd::UnmarkDrive { path } => {
            detect::unmark_destination(&path)?;
            println!("Unmarked {}.", path.display());
            Ok(())
        }
        Cmd::MarkBackup { path } => {
            backup::mark(&path)?;
            println!("Marked as a backup drive. Plugging it in will back up every DJI file on this Mac to {}.", path.join(Config::load()?.backup_folder).display());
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
            run_backups(&cfg, &ledger, &term_ui::TermUi::new(false, dry_run), to, dry_run)
        }
        Cmd::Wipe { source, yes } => {
            let cfg = Config::load()?;
            let src = match source {
                Some(p) => detect::inspect(&p).with_context(|| format!("{} has no DJI DCIM folder", p.display()))?,
                None => detect::sources(&cfg.volumes_root).into_iter().next().context("no DJI drone connected")?,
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
        Cmd::Install { no_shortcut, menubar } => {
            let plist = if menubar { macos::install_menubar(&state_dir()?, true)? } else { macos::install(&state_dir()?)? };
            println!("Installed launchd agent: {}", plist.display());
            if no_shortcut {
                macos::remove_shortcut()?;
            } else {
                let link = macos::add_shortcut(&state_dir()?.join("bin/dji-offload"))?;
                println!("Shortcut: {} (open a new Terminal window, then type `dji-offload`)", link.display());
            }
            if !parcel_db()?.exists() {
                println!("Fetching the parcel database (one time, ~50 MB download)…");
                if let Err(e) = geo::update(&parcel_db()?, &mut |_, _| {}) {
                    println!("Parcel download failed ({e:#}); run `dji-offload parcels update` when online.");
                }
            }
            println!("Plug in the drone to test. Copies go to {}.", Config::load()?.destination.display());
            Ok(())
        }
        Cmd::Uninstall => {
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
        Cmd::Tag { folder, client, library, promo, overlay, package, clear, ask } => {
            let cfg = Config::load()?;
            let ledger = ledger::Ledger::open(&state_dir()?.join("ledger.db"))?;
            let want = folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let date_hint = folder
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_string_lossy().parse::<chrono::NaiveDate>().ok());
            let matches: Vec<_> = ledger
                .all_flights()?
                .into_iter()
                .filter(|(f, _)| f.folder.as_deref() == Some(want.as_str()) && date_hint.is_none_or(|d| d == f.date))
                .collect();
            let (flight, place) = match matches.len() {
                0 => bail!("no flight folder named {want} in the ledger"),
                1 => matches.into_iter().next().unwrap(),
                _ => bail!("{want} exists on several dates; pass the full path"),
            };
            let mut job = if clear { jobs::Job::default() } else { ledger.job(flight.date, flight.num)?.unwrap_or(jobs::Job { overlay: cfg.overlay, ..jobs::Job::default() }) };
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
            let dir = cfg.destination.join(flight.date.to_string()).join(flight.folder.clone().unwrap_or_default());
            let lookup = open_lookup(&cfg);
            let label = format!("Flight {} on {}", flight.num, flight.date);
            process_flight(&cfg, &ledger, lookup.as_ref(), &flight, &place, &dir, &job, &label, &term_ui::TermUi::new(false, false), false)?;
            rebuild_records(&cfg, &ledger)?;
            println!("Spreadsheets updated in {}", cfg.destination.display());
            Ok(())
        }
        Cmd::Logs { cmd } => logs::run_cmd(cmd),
        Cmd::Stills { clip, at, out, lut } => stills::run(&stills::Opts { clip, at, out, lut }, &Config::load()?),
        Cmd::EditCopies { flight, force } => editcopy::run_cmd(&Config::load()?, flight, force),
        Cmd::Set { key, value } => {
            println!("{}", Config::load()?.set(&key, &value)?);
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
            for d in offload::destinations(&cfg) {
                println!("Destination:   {}", d.display());
            }
            for d in detect::marked_backups(&cfg.volumes_root) {
                println!("Backup drive:  {}", d.join(&cfg.backup_folder).display());
            }
            if let Some(free) = space::available(&cfg.destination) {
                println!("Free space:    {} at {}", space::gb(free), cfg.destination.display());
            }
            println!("Flight gap:    {} min", cfg.flight_gap_minutes);
            println!("Flight split:  {}", if cfg.flight_split_meters == 0 { "off".into() } else { format!("{} m", cfg.flight_split_meters) });
            println!("Wipe drone:    {}", cfg.wipe_after_offload);
            println!("Parcel lines:  {} by default", if cfg.overlay { "on" } else { "off" });
            let lut = if cfg.dlogm_lut.is_empty() { "no LUT set (dji-offload set dlogm-lut FILE)".to_string() } else { cfg.dlogm_lut.clone() };
            println!("Edit copies:   {} ({lut})", if cfg.edit_copies { "on" } else { "off" });
            match open_lookup(&cfg) {
                Some(l) => println!("Parcels:       local copy from {}", l.updated().unwrap_or_default()),
                None => println!("Parcels:       not downloaded (dji-offload parcels update)"),
            }
            let s = detect::sources(&cfg.volumes_root);
            println!("Drones now:    {}", if s.is_empty() { "none".into() } else { s.iter().map(|s| format!("{} at {}", s.model, s.mount.display())).collect::<Vec<_>>().join(", ") });
            Ok(())
        }
    }
}

