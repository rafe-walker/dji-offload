//! `dji-offload nightly`: wake up to drafts.
//!
//! For each flight offloaded since the last good run: refresh the shot index,
//! draw the `see` sheets, pick shots (Claude when a key and budget allow, the
//! scoring rule otherwise), render drafts with `cut`, grab the picked stills,
//! and write a review page into `<drafts>/<date>/`. Every step is a run of
//! this same program, so a failure stays inside its flight, and the job is
//! idempotent and resumable (finished files are kept, flights already drafted
//! are skipped unless `--force`).
//!
//! All side effects go through [`Host`], so the selection, skip rules, resume
//! behaviour and the review are tested with a fake one.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))] // the window (macOS only) uses the review and taste parts

pub mod review;
pub mod taste;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use chrono::{Duration, Local, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};

use crate::config::{Config, state_dir};
use crate::cut::picks::Picks;
use crate::shots::{Move, ShotIndex};
use review::{Draft, FlightReview, Review, StillItem};

/// Flights older than this are not drafted on a first run (no history yet).
pub const LOOKBACK_DAYS: i64 = 7;
/// A flight that keeps failing is left alone after this many nights.
pub const MAX_ATTEMPTS: u32 = 3;
/// How many stills per flight.
const MAX_STILLS: usize = 6;
/// Every draft preset nightly can make.
const ALL_PRESETS: [&str; 3] = ["gbp30", "vertical15", "yt60"];

/// A yt60 draft needs this much usable footage.
pub const YT60_MIN_SECS: f64 = 60.0;
/// ...and picks adding up to at least this much, or the yt60 would barely
/// differ from the gbp30 (30 s) draft.
pub const YT60_MIN_PICK_SECS: f64 = 40.0;
const KEEP_RUN_FILES: usize = 30;

// ---------- state ----------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlightState {
    /// `ok` or `error`.
    pub status: String,
    pub at: String,
    pub attempts: u32,
    pub review_date: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub version: u32,
    /// When the last run that was not skipped finished (local time).
    pub last_success: Option<String>,
    /// By flight key (`2026-11-29/Flight-1_1827`).
    pub flights: BTreeMap<String, FlightState>,
}

const TS: &str = "%Y-%m-%d %H:%M:%S";

impl State {
    pub fn path(home: &Path) -> PathBuf {
        home.join("nightly.json")
    }

    pub fn load(home: &Path) -> State {
        std::fs::read(Self::path(home))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        std::fs::create_dir_all(home)?;
        crate::imaging::write_atomic(&Self::path(home), &serde_json::to_vec_pretty(self)?)
    }

    fn last_success_date(&self) -> Option<NaiveDate> {
        let t = NaiveDateTime::parse_from_str(self.last_success.as_deref()?, TS).ok()?;
        Some(t.date())
    }

    fn done(&self, key: &str) -> bool {
        self.flights.get(key).is_some_and(|f| f.status == "ok")
    }

    fn exhausted(&self, key: &str) -> bool {
        self.flights
            .get(key)
            .is_some_and(|f| f.status == "error" && f.attempts >= MAX_ATTEMPTS)
    }

    fn retry(&self, key: &str) -> bool {
        self.flights
            .get(key)
            .is_some_and(|f| f.status == "error" && f.attempts < MAX_ATTEMPTS)
    }
}

// ---------- flights ----------

#[derive(Debug, Clone, PartialEq)]
pub struct FlightRef {
    /// `<date>/<folder>`.
    pub key: String,
    /// The folder name.
    pub name: String,
    pub dir: PathBuf,
    pub date: NaiveDate,
}

impl FlightRef {
    /// A flight folder given by path, outside the ledger.
    pub fn from_dir(dir: &Path) -> FlightRef {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parent = dir
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let date = parent
            .parse::<NaiveDate>()
            .unwrap_or_else(|_| Local::now().date_naive());
        FlightRef {
            key: format!("{parent}/{name}"),
            name,
            dir: dir.to_path_buf(),
            date,
        }
    }
}

/// The flights the ledger knows, with their folders under `destination`.
pub fn ledger_flights(cfg: &Config, home: &Path) -> Vec<FlightRef> {
    let Ok(l) = crate::ledger::Ledger::open(&home.join("ledger.db")) else {
        return Vec::new();
    };
    let mut v: Vec<FlightRef> = l
        .all_flights()
        .unwrap_or_default()
        .into_iter()
        .map(|(f, _)| {
            let name = f.folder.clone().unwrap_or_else(|| f.default_folder());
            // A folder name may already carry the date (`2026-04-28/Flight-1...`).
            let rel = if name.contains('/') {
                PathBuf::from(&name)
            } else {
                PathBuf::from(f.date.to_string()).join(&name)
            };
            let leaf = rel
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            FlightRef {
                key: format!("{}/{}", f.date, leaf),
                name: leaf,
                dir: cfg.destination.join(rel),
                date: f.date,
            }
        })
        .collect();
    v.sort_by(|a, b| a.key.cmp(&b.key));
    v
}

/// Which flights to draft tonight.
///
/// Normally: flights with video that are not drafted yet and are newer than
/// the last good run (a day of slack), or on a first run, from the last
/// [`LOOKBACK_DAYS`]; plus flights that failed before and are still within
/// [`MAX_ATTEMPTS`]. With `force` everything in that window is redone.
/// `only` names one flight and ignores the window.
pub fn select(
    all: &[FlightRef],
    st: &State,
    today: NaiveDate,
    force: bool,
    only: Option<&FlightRef>,
) -> Vec<FlightRef> {
    let has_video = |f: &FlightRef| !crate::grab::find_clips(&f.dir).is_empty();
    if let Some(o) = only {
        let skip = !force && st.done(&o.key);
        return if skip || !has_video(o) {
            Vec::new()
        } else {
            vec![o.clone()]
        };
    }
    let cutoff = st
        .last_success_date()
        .map(|d| d - Duration::days(1))
        .unwrap_or(today - Duration::days(LOOKBACK_DAYS));
    let mut v: Vec<FlightRef> = all
        .iter()
        .filter(|f| {
            if st.exhausted(&f.key) && !force {
                return false;
            }
            if st.done(&f.key) && !force {
                return false;
            }
            f.date >= cutoff || st.retry(&f.key)
        })
        .filter(|f| has_video(f))
        .cloned()
        .collect();
    v.sort_by(|a, b| a.key.cmp(&b.key));
    v
}

// ---------- the outside world ----------

/// One piece of work, run as this program with arguments.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Shots {
        flight: PathBuf,
    },
    See {
        flight: PathBuf,
    },
    Pick {
        flight: PathBuf,
        heuristic: bool,
    },
    Cut {
        flight: PathBuf,
        preset: String,
        out: PathBuf,
    },
    Still {
        clip: PathBuf,
        t: f64,
        out_dir: PathBuf,
    },
}

impl Step {
    pub fn argv(&self) -> Vec<String> {
        let s = |p: &Path| p.display().to_string();
        match self {
            Step::Shots { flight } => vec!["shots".into(), s(flight)],
            Step::See { flight } => vec!["see".into(), s(flight)],
            Step::Pick { flight, heuristic } => {
                let mut v = vec!["ai".into(), "pick".into(), s(flight)];
                if *heuristic {
                    v.push("--heuristic".into());
                }
                v
            }
            Step::Cut {
                flight,
                preset,
                out,
            } => vec![
                "cut".into(),
                "--picks".into(),
                s(&Picks::path(flight)),
                "--preset".into(),
                preset.clone(),
                "-o".into(),
                s(out),
            ],
            Step::Still { clip, t, out_dir } => vec![
                "stills".into(),
                s(clip),
                "--at".into(),
                format!("{t:.1}"),
                "--out".into(),
                s(out_dir),
            ],
        }
    }
}

pub trait Host {
    /// `Some(true)` on battery, `None` when it cannot be told (treated as mains).
    fn on_battery(&self) -> Option<bool>;
    fn free_bytes(&self, path: &Path) -> Option<u64>;
    fn run_step(&self, step: &Step) -> Result<()>;
    /// This month's estimated AI spend so far, US dollars.
    fn ai_spend(&self) -> f64;
    fn notify(&self, message: &str);
    fn log(&self, line: &str);
}

/// `Battery Power` / `AC Power` from `pmset -g batt`.
pub fn parse_pmset(text: &str) -> Option<bool> {
    let l = text.lines().find(|l| l.contains("Now drawing from"))?;
    if l.contains("Battery Power") {
        Some(true)
    } else if l.contains("AC Power") || l.contains("UPS Power") {
        Some(false)
    } else {
        None
    }
}

/// The real thing: steps are this binary under `nice`.
pub struct RealHost {
    exe: PathBuf,
    home: PathBuf,
}

impl RealHost {
    pub fn new(home: &Path) -> Result<RealHost> {
        Ok(RealHost {
            exe: std::env::current_exe()?,
            home: home.to_path_buf(),
        })
    }
}

fn tail(stderr: &[u8]) -> String {
    let s = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" | ")
}

impl Host for RealHost {
    fn on_battery(&self) -> Option<bool> {
        let out = Command::new("pmset").args(["-g", "batt"]).output().ok()?;
        parse_pmset(&String::from_utf8_lossy(&out.stdout))
    }

    fn free_bytes(&self, path: &Path) -> Option<u64> {
        crate::space::available(path)
    }

    fn run_step(&self, step: &Step) -> Result<()> {
        let args = step.argv();
        let run = |nice: bool| {
            let mut c = if nice {
                let mut c = Command::new("nice");
                c.args(["-n", "10"]).arg(&self.exe);
                c
            } else {
                Command::new(&self.exe)
            };
            c.args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
        };
        let out = match run(true) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => run(false)?,
            r => r?,
        };
        if !out.status.success() {
            bail!(
                "{} failed: {}",
                args.first().map(String::as_str).unwrap_or("step"),
                tail(&out.stderr)
            );
        }
        Ok(())
    }

    fn ai_spend(&self) -> f64 {
        crate::ai::budget::month_spend(&self.home, &crate::ai::budget::month_now()).0
    }

    fn notify(&self, message: &str) {
        crate::macos::notify("Drone offload", message);
    }

    fn log(&self, line: &str) {
        println!("[{}] {line}", Local::now().format("%H:%M:%S"));
    }
}

// ---------- one run ----------

pub struct Env<'a> {
    pub home: &'a Path,
    pub drafts_root: &'a Path,
    pub destination: &'a Path,
    pub low_space_gb: f64,
    pub now: NaiveDateTime,
    pub flights: Vec<FlightRef>,
    pub only: Option<FlightRef>,
    pub dry_run: bool,
    pub force: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlightResult {
    pub key: String,
    /// `ok`, `error` or `planned` (dry run).
    pub status: String,
    pub drafts: Vec<String>,
    pub stills: usize,
    pub source: String,
    pub ai_cost_usd: f64,
    pub error: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub version: u32,
    pub started: String,
    pub finished: String,
    /// `ok`, `nothing-to-do`, `skipped` or `dry-run`.
    pub status: String,
    pub skip_reason: Option<String>,
    pub review_dir: Option<String>,
    pub flights: Vec<FlightResult>,
}

/// Why the whole run should not start, if so.
pub fn skip_reason(host: &dyn Host, env: &Env) -> Option<String> {
    if env.only.is_none() && host.on_battery() == Some(true) {
        return Some("on battery power".into());
    }
    if env.only.is_none() {
        for p in [env.drafts_root, env.destination] {
            if let Some(free) = host.free_bytes(p)
                && (free as f64) < env.low_space_gb * 1e9
            {
                return Some(format!(
                    "low disk space on {} ({} free, the low-space setting is {} GB)",
                    p.display(),
                    crate::space::gb(free),
                    env.low_space_gb
                ));
            }
        }
    }
    None
}

/// Seconds of footage worth cutting from: shots that are not take-off,
/// landing or transit and last at least 3 s (the picker's own rule).
pub fn usable_secs(idx: &ShotIndex) -> f64 {
    idx.shots()
        .filter(|s| {
            !matches!(s.kind, Move::Takeoff | Move::Landing | Move::Transit) && s.dur_s >= 3.0
        })
        .map(|s| s.dur_s)
        .sum()
}

fn speed_word(ms: f64) -> &'static str {
    if ms < 3.0 {
        "slow"
    } else if ms < 9.0 {
        "steady"
    } else {
        "fast"
    }
}

/// `orbit 0001-03 (golden hour, slow)`.
fn describe_pick(idx: Option<&ShotIndex>, shot: &str, role: &str) -> String {
    match idx.and_then(|i| i.shots().find(|s| s.id == shot)) {
        Some(s) => {
            let mut bits: Vec<&str> = Vec::new();
            if let Some(l) = s.light {
                bits.push(l.label());
            }
            bits.push(speed_word(s.speed_ms));
            format!("{} {} ({})", s.kind.label(), shot, bits.join(", "))
        }
        None => format!("{role} {shot}"),
    }
}

fn say(host: &dyn Host, line: &str) {
    host.log(line);
}

/// Draft one flight. Failures of single drafts or stills are notes; a flight
/// with no picks or no draft at all is an error (and is tried again).
fn draft_flight(
    host: &dyn Host,
    env: &Env,
    f: &FlightRef,
    out_dir: &Path,
) -> Result<(FlightReview, FlightResult)> {
    let clips = crate::grab::find_clips(&f.dir);
    let mut res = FlightResult {
        key: f.key.clone(),
        status: "ok".into(),
        ..Default::default()
    };
    let mut notes: Vec<String> = Vec::new();
    std::fs::create_dir_all(out_dir)?;

    // 1. shot index
    let current = ShotIndex::load(&f.dir).is_some_and(|i| i.is_current(&clips));
    if !current || env.force {
        say(host, &format!("{}: shot index", f.name));
        host.run_step(&Step::Shots {
            flight: f.dir.clone(),
        })
        .context("shot index")?;
    }
    // 2. see sheets (the picker draws its own if this fails)
    let overview_src = crate::see::see_dir(&f.dir).join("flight.see.jpg");
    if !overview_src.is_file() || env.force {
        say(host, &format!("{}: contact sheets", f.name));
        if let Err(e) = host.run_step(&Step::See {
            flight: f.dir.clone(),
        }) {
            notes.push(format!("contact sheets: {e:#}"));
        }
    }
    // 3. picks (a picks.json already there is reused unless --force)
    let picks_file = Picks::path(&f.dir);
    let before = host.ai_spend();
    if !picks_file.is_file() || env.force {
        say(host, &format!("{}: picking shots", f.name));
        // `ai pick` falls back to the heuristic by itself when AI is not
        // available; if it fails outright, try the heuristic directly.
        if let Err(e) = host.run_step(&Step::Pick {
            flight: f.dir.clone(),
            heuristic: false,
        }) {
            notes.push(format!("pick: {e:#}; used the scoring rule"));
            host.run_step(&Step::Pick {
                flight: f.dir.clone(),
                heuristic: true,
            })
            .context("pick")?;
        }
    }
    let picks = Picks::load(&picks_file).context("reading picks.json")?;
    res.source = picks.source.clone();
    res.ai_cost_usd = if picks.source.starts_with("ai:") {
        (host.ai_spend() - before).max(0.0)
    } else {
        0.0
    };
    let idx = ShotIndex::load(&f.dir);

    // 4. drafts
    let usable = idx.as_ref().map(usable_secs).unwrap_or(0.0);
    let mut presets = vec!["gbp30", "vertical15"];
    let pick_secs: f64 = picks.picks.iter().map(|p| p.out - p.tin).sum();
    if usable >= YT60_MIN_SECS && pick_secs >= YT60_MIN_PICK_SECS {
        presets.push("yt60");
    } else if usable >= YT60_MIN_SECS {
        notes.push(format!("no yt60 draft: the picks add up to only {pick_secs:.0} s, not much more than the 30 s draft"));
    }
    // A draft from an earlier run whose preset is no longer made (for example
    // a yt60 that the new picks are too short for) would otherwise sit next to
    // the fresh drafts and look current.
    for old in ALL_PRESETS.iter().filter(|p| !presets.contains(p)) {
        let _ = std::fs::remove_file(out_dir.join(format!("{old}.mp4")));
    }
    let pick_text: Vec<String> = picks
        .picks
        .iter()
        .map(|p| describe_pick(idx.as_ref(), &p.shot, &p.role))
        .collect();
    let mut drafts = Vec::new();
    for preset in presets {
        let rel = format!("{}/{preset}.mp4", f.name);
        let final_path = out_dir.join(format!("{preset}.mp4"));
        let exists = final_path.metadata().is_ok_and(|m| m.len() > 0);
        if !exists || env.force {
            say(host, &format!("{}: rendering {preset}", f.name));
            let part = out_dir.join(format!("{preset}.partial.mp4"));
            let _ = std::fs::remove_file(&part);
            let r = host
                .run_step(&Step::Cut {
                    flight: f.dir.clone(),
                    preset: preset.into(),
                    out: part.clone(),
                })
                .and_then(|_| std::fs::rename(&part, &final_path).map_err(Into::into));
            if let Err(e) = r {
                let _ = std::fs::remove_file(&part);
                notes.push(format!("{preset} draft: {e:#}"));
                continue;
            }
        }
        drafts.push(Draft {
            preset: preset.into(),
            file: rel,
            secs: None,
            picks: pick_text.clone(),
        });
    }
    if drafts.is_empty() {
        bail!("no draft could be rendered ({})", notes.join("; "));
    }
    // 5. stills
    let stills_dir = out_dir.join("stills");
    if env.force {
        // New picks mean new stills; drop the ones from the last run.
        let _ = std::fs::remove_dir_all(&stills_dir);
    }
    let mut stills = Vec::new();
    for sp in picks.stills.iter().take(MAX_STILLS) {
        let clip = match crate::cut::picks::resolve_clip(&f.dir, &sp.clip) {
            Ok(c) => c,
            Err(e) => {
                notes.push(format!("still at {:.1}s: {e:#}", sp.t));
                continue;
            }
        };
        let t: f64 = format!("{:.1}", sp.t).parse().unwrap_or(sp.t);
        let name = crate::stills::still_name(&clip, t);
        let path = stills_dir.join(&name);
        if !path.is_file() || env.force {
            std::fs::create_dir_all(&stills_dir)?;
            if let Err(e) = host.run_step(&Step::Still {
                clip: clip.clone(),
                t,
                out_dir: stills_dir.clone(),
            }) {
                notes.push(format!("still at {t:.1}s: {e:#}"));
                continue;
            }
        }
        stills.push(StillItem {
            file: format!("{}/stills/{name}", f.name),
            clip: sp.clip.clone(),
            t,
            reason: sp.reason.clone(),
        });
    }
    // 6. overview
    let overview = if overview_src.is_file() {
        let rel = format!("{}/overview.jpg", f.name);
        let dst = out_dir.join("overview.jpg");
        match std::fs::copy(&overview_src, &dst) {
            Ok(_) => Some(rel),
            Err(e) => {
                notes.push(format!("overview: {e}"));
                None
            }
        }
    } else {
        None
    };
    res.drafts = drafts.iter().map(|d| d.file.clone()).collect();
    res.stills = stills.len();
    res.notes = notes.clone();
    let review = FlightReview {
        name: f.name.clone(),
        source: picks.source,
        ai_cost_usd: res.ai_cost_usd,
        overview,
        drafts,
        stills,
        captions: picks.captions,
        notes,
    };
    Ok((review, res))
}

/// The whole job. Never fails because one flight (or the AI) did.
pub fn run(host: &dyn Host, env: &Env) -> Result<Summary> {
    let mut sum = Summary {
        version: 1,
        started: env.now.format(TS).to_string(),
        ..Default::default()
    };
    let mut st = State::load(env.home);
    let date = env.now.format("%Y-%m-%d").to_string();
    let review_dir = env.drafts_root.join(&date);

    if let Some(why) = skip_reason(host, env) {
        host.log(&format!("Skipping tonight's run: {why}."));
        sum.status = "skipped".into();
        sum.skip_reason = Some(why);
        sum.finished = Local::now().naive_local().format(TS).to_string();
        if !env.dry_run {
            write_summary(env.home, &sum);
        }
        return Ok(sum);
    }

    let todo = select(
        &env.flights,
        &st,
        env.now.date(),
        env.force,
        env.only.as_ref(),
    );
    if env.dry_run {
        for f in &todo {
            host.log(&format!(
                "would draft {} -> {}",
                f.key,
                review_dir.join(&f.name).display()
            ));
            sum.flights.push(FlightResult {
                key: f.key.clone(),
                status: "planned".into(),
                ..Default::default()
            });
        }
        if todo.is_empty() {
            host.log("Dry run: no new flights to draft.");
        }
        sum.status = "dry-run".into();
        sum.finished = sum.started.clone();
        return Ok(sum);
    }
    if todo.is_empty() {
        host.log("No new flights to draft.");
        sum.status = "nothing-to-do".into();
    } else {
        sum.status = "ok".into();
        std::fs::create_dir_all(&review_dir)?;
        sum.review_dir = Some(review_dir.display().to_string());
        let mut review = Review::load(&review_dir)
            .unwrap_or_else(|_| Review::new(&date, &env.now.format(TS).to_string()));
        review.generated = env.now.format(TS).to_string();
        for f in &todo {
            if !env.force
                && env.only.is_none()
                && let Some(why) = skip_reason(host, env)
            {
                host.log(&format!(
                    "Stopping: {why}. Remaining flights wait for tomorrow."
                ));
                break;
            }
            let attempts = st.flights.get(&f.key).map(|s| s.attempts).unwrap_or(0) + 1;
            let stamp = Local::now().naive_local().format(TS).to_string();
            match draft_flight(host, env, f, &review_dir.join(&f.name)) {
                Ok((fr, res)) => {
                    host.log(&format!(
                        "{}: done ({} drafts, {} stills, {})",
                        f.name,
                        fr.drafts.len(),
                        fr.stills.len(),
                        fr.source
                    ));
                    review.upsert(fr);
                    st.flights.insert(
                        f.key.clone(),
                        FlightState {
                            status: "ok".into(),
                            at: stamp,
                            attempts,
                            review_date: date.clone(),
                            error: None,
                        },
                    );
                    sum.flights.push(res);
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    host.log(&format!("{}: FAILED, skipping: {msg}", f.name));
                    st.flights.insert(
                        f.key.clone(),
                        FlightState {
                            status: "error".into(),
                            at: stamp,
                            attempts,
                            review_date: date.clone(),
                            error: Some(msg.clone()),
                        },
                    );
                    sum.flights.push(FlightResult {
                        key: f.key.clone(),
                        status: "error".into(),
                        error: Some(msg),
                        ..Default::default()
                    });
                }
            }
            // Saved after every flight so a crash keeps what is done.
            review.save(&review_dir)?;
            st.save(env.home)?;
        }
        let ok = sum.flights.iter().filter(|f| f.status == "ok").count();
        if ok > 0 {
            host.notify(&format!(
                "Morning drafts ready: {ok} flight{}",
                if ok == 1 { "" } else { "s" }
            ));
        }
    }
    if env.only.is_none() {
        st.last_success = Some(env.now.format(TS).to_string());
    }
    st.save(env.home)?;
    sum.finished = Local::now().naive_local().format(TS).to_string();
    write_summary(env.home, &sum);
    Ok(sum)
}

fn write_summary(home: &Path, sum: &Summary) {
    let dir = home.join("nightly-runs");
    let _ = std::fs::create_dir_all(&dir);
    let name = format!("{}.json", sum.started.replace([':', ' '], "-"));
    if let Ok(b) = serde_json::to_vec_pretty(sum) {
        let _ = crate::imaging::write_atomic(&dir.join(name), &b);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();
    let extra = files.len().saturating_sub(KEEP_RUN_FILES);
    for p in files.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
}

// ---------- the command ----------

pub struct Opts {
    pub dry_run: bool,
    pub flight: Option<PathBuf>,
    pub force: bool,
}

pub fn run_cmd(o: &Opts) -> Result<()> {
    let cfg = Config::load()?;
    let home = state_dir()?;
    let drafts_root = cfg.drafts_root();
    let host = RealHost::new(&home)?;
    let flights = ledger_flights(&cfg, &home);
    let only = match &o.flight {
        None => None,
        Some(p) if p.is_dir() => Some(FlightRef::from_dir(p)),
        Some(p) => {
            let want = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            Some(flights.iter().find(|f| f.name == want).cloned().with_context(|| format!("{} is not a flight folder (and no flight by that name is in the ledger)", p.display()))?)
        }
    };
    // One nightly at a time (not for a dry run: it writes nothing).
    let _lock = if o.dry_run {
        None
    } else {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(home.join("nightly.lock"))?;
        match f.try_lock() {
            Ok(()) => Some(f),
            Err(std::fs::TryLockError::WouldBlock) => {
                println!("Another nightly run is going. Nothing to do.");
                return Ok(());
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
    };
    let env = Env {
        home: &home,
        drafts_root: &drafts_root,
        destination: &cfg.destination,
        low_space_gb: cfg.low_space_warn_gb,
        now: Local::now().naive_local(),
        flights,
        only,
        dry_run: o.dry_run,
        force: o.force,
    };
    let sum = run(&host, &env)?;
    let bad = sum.flights.iter().filter(|f| f.status == "error").count();
    println!(
        "Nightly: {} ({} flight(s), {} failed).",
        sum.status,
        sum.flights.len(),
        bad
    );
    if let Some(d) = &sum.review_dir {
        println!("Review: {d}/{}", review::INDEX_FILE);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
