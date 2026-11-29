//! What gets made from a flight once it is safely on the Mac:
//!
//! - **Field checks** (every flight): blur/exposure flags, coverage of the
//!   main parcel, and `map.kml` with photo positions and parcel outlines.
//! - **Client**: `Delivery - <address or APN> - <date>/` with web-sized
//!   JPEGs renamed by content, the branded Aerial Report PDF, a photo index
//!   and a client map.
//! - **Library**: `Library Sample/` with watermarked previews to send to a
//!   prospective buyer.
//!
//! Originals are never modified. Everything here can be re-run safely.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::config::Config;
use crate::coverage::{self, Coverage, Shot};
use crate::flights::Flight;
use crate::geo::{Lookup, Place, title_case};
use crate::imaging::{self, Flagged};
use crate::jobs::Job;
use crate::naming::{self, Described};
use crate::report_pdf;
use crate::target::{self, Aim, Choices};
use crate::video::{self, VideoReport};

pub struct FieldReport {
    /// Photo coverage. Not computed for a flight that is mainly video.
    pub coverage: Option<Coverage>,
    pub flagged: Vec<Flagged>,
    pub photos: Vec<PathBuf>,
    /// Clips, length, sides filmed and clip problems; `None` with no video.
    pub video: Option<VideoReport>,
}

impl FieldReport {
    /// A flight with at least as many clips as photos: judged on its video.
    pub fn mainly_video(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(|v| !v.clips.is_empty() && v.clips.len() >= self.photos.len())
    }

    /// One line for a notification, e.g. "coverage OK · 2 soft photos (0042, 0043)",
    /// or "8 clips, 11 min, filmed N/E/W sides" for a video flight.
    pub fn headline(&self) -> String {
        let mut parts = Vec::new();
        let video = self.video.as_ref();
        if self.mainly_video() {
            parts.extend(video.map(VideoReport::headline));
        }
        if let Some(c) = &self.coverage {
            parts.push(if c.has_gaps() {
                c.summary()
            } else {
                "coverage OK".into()
            });
        }
        if self.flagged.is_empty() {
            // Nothing is said about photos on a video flight.
            if !self.photos.is_empty() && !self.mainly_video() {
                parts.push("all photos look sharp and well exposed".into());
            }
        } else {
            let names: Vec<String> = self
                .flagged
                .iter()
                .take(4)
                .map(|f| short_name(&f.path))
                .collect();
            let more = if self.flagged.len() > 4 { ", …" } else { "" };
            parts.push(format!(
                "{} to check ({}{more})",
                plural(self.flagged.len(), "photo", "photos"),
                names.join(", ")
            ));
        }
        if !self.mainly_video() {
            parts.extend(video.map(VideoReport::headline));
        }
        parts.extend(video.and_then(VideoReport::flag_line));
        parts.join(" · ")
    }

    pub fn needs_attention(&self) -> bool {
        !self.flagged.is_empty()
            || self.coverage.as_ref().is_some_and(Coverage::has_gaps)
            || self
                .video
                .as_ref()
                .is_some_and(VideoReport::needs_attention)
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Run `f` over `items` on all cores; returns the first error.
fn par_each<T: Sync>(items: &[T], f: impl Fn(&T) -> Result<()> + Sync) -> Result<()> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let first_err = std::sync::Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some(item) = items.get(i) else { break };
                    if let Err(e) = f(item) {
                        first_err.lock().unwrap().get_or_insert(e);
                        break;
                    }
                }
            });
        }
    });
    match first_err.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// `DJI_20260428182706_0042_D.JPG` -> `0042`.
pub(crate) fn short_name(p: &Path) -> String {
    let n = p
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    n.split('_').nth(2).map(str::to_string).unwrap_or(n)
}

fn media_in(dir: &Path, exts: &[&str]) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let n = p
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_uppercase();
                    !n.starts_with('.') && exts.iter().any(|x| n.ends_with(x))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The flight folder's photos (JPEGs), in name order.
pub fn photos_in(dir: &Path) -> Vec<PathBuf> {
    media_in(dir, &[".JPG", ".JPEG"])
}

/// Blur/exposure, coverage and the KML map for one flight folder.
pub fn field_checks(
    dir: &Path,
    title: &str,
    place: &Place,
    lookup: Option<&Lookup>,
    logs: Option<&crate::pointing::LogLookup>,
) -> Result<FieldReport> {
    let photos = media_in(dir, &[".JPG", ".JPEG"]);
    let videos = media_in(dir, &[".MP4", ".MOV"]);
    let photo_shots: Vec<Shot> = photos
        .iter()
        .filter_map(|p| coverage::read_shot(p))
        .collect();
    // The map shows every geotagged file; coverage is judged per kind of media.
    let mut shots = photo_shots.clone();
    shots.extend(videos.iter().filter_map(|p| coverage::read_shot(p)));

    let mut parcels = Vec::new();
    if let Some(l) = lookup {
        for (p, _) in place.parcels.iter().take(8) {
            if let Some(rings) = l.geometry(&p.apn)? {
                let label = p
                    .situs
                    .as_deref()
                    .map(title_case)
                    .unwrap_or_else(|| "no address on file".into());
                parcels.push((p.apn.clone(), label, rings));
            }
        }
    }
    let main_rings = parcels.first().map(|(_, _, rings)| rings.as_slice());
    let video = (!videos.is_empty()).then(|| video::analyze(&videos, main_rings, logs));
    let mainly_video = video
        .as_ref()
        .is_some_and(|v| v.clips.len() >= photos.len());
    // Photo coverage ignores clips, and is not asked of a flight that is mostly video.
    let cov = main_rings
        .filter(|_| !photo_shots.is_empty() && !mainly_video)
        .map(|rings| coverage::coverage(&photo_shots, rings));
    let flagged = imaging::assess(&photos);
    if !shots.is_empty() {
        crate::kml::write_kml(&dir.join("map.kml"), title, &shots, &parcels, cov.as_ref())?;
    }

    let mut txt = format!("Field checks for {title}\n\n");
    if let Some(v) = &video {
        txt += &v.text();
    }
    if !photos.is_empty() || video.is_none() {
        match &cov {
            Some(c) => txt += &format!("Coverage: {}\n", c.summary()),
            None if mainly_video => txt += "Photo coverage: not checked on a video flight\n",
            None => txt += "Coverage: not checked (needs GPS, altitude and the parcel database)\n",
        }
        if flagged.is_empty() {
            txt += "Photos: none flagged\n";
        } else {
            txt += &format!("Photos to check ({}):\n", flagged.len());
            for f in &flagged {
                txt += &format!(
                    "  {}  {}\n",
                    f.path.file_name().unwrap_or_default().to_string_lossy(),
                    f.reasons.join(", ")
                );
            }
        }
    }
    fs::write(dir.join("field-checks.txt"), txt)?;
    Ok(FieldReport {
        coverage: cov,
        flagged,
        photos,
        video,
    })
}

/// Library samples must be at least this high above take-off.
const SAMPLE_MIN_ALT_M: f64 = 20.0;

/// Most thumbnails in the report's photo index (Photo index.csv lists all).
const INDEX_MAX: usize = 300;

fn safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '/' | ':' | '\\') {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// Everything `build` needs about a flight.
pub struct BuildCtx<'a> {
    pub dir: &'a Path,
    pub flight: &'a Flight,
    pub place: &'a Place,
    pub job: &'a Job,
    pub cfg: &'a Config,
    pub lookup: Option<&'a Lookup>,
    pub checks: Option<&'a FieldReport>,
    /// BLAKE3 over the verified originals, for the report's integrity page.
    pub fingerprint: Option<String>,
    /// When the parcel data was downloaded (YYYY-MM-DD).
    pub parcel_date: Option<String>,
    /// Videos captured on this flight (not delivered as files yet).
    pub videos: usize,
}

fn taken(p: &Path) -> chrono::NaiveDateTime {
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    crate::media::time_from_name(&name).unwrap_or_else(|| {
        fs::metadata(p)
            .and_then(|m| m.modified())
            .map(|t| chrono::DateTime::<chrono::Local>::from(t).naive_local())
            .unwrap_or_default()
    })
}

/// Describe the photos that will be delivered, numbered in time order, and
/// score each against the flight's target (`aim`). Photos that show a
/// chosen target are named relative to it (`label`).
fn describe_all(
    good: &[PathBuf],
    site: Option<&naming::Site>,
    prefix: &str,
    aim: Option<&Aim>,
    label: &str,
) -> Vec<Described> {
    let mut v: Vec<(chrono::NaiveDateTime, PathBuf)> =
        good.iter().map(|p| (taken(p), p.clone())).collect();
    v.sort();
    v.into_iter()
        .enumerate()
        .map(|(i, (t, p))| {
            let shot = coverage::read_shot(&p).unwrap_or(Shot {
                name: String::new(),
                lat: 0.0,
                lon: 0.0,
                rel_alt_m: None,
                abs_alt_m: None,
                gimbal_pitch: None,
                gimbal_yaw: None,
                focal_35mm: None,
                width: None,
                height: None,
            });
            let has_fix = shot.lat != 0.0 || shot.lon != 0.0;
            let aim = aim.filter(|_| has_fix);
            let score = aim.map(|a| a.score(&shot));
            let on_parcel = aim.and_then(|a| a.on_parcel(&shot));
            let subject = aim
                .filter(|a| a.explicit && score.is_some_and(|s| s >= target::SHOWS))
                .map(|a| {
                    let (lat, lon) = a.latlon();
                    naming::Subject { label, lat, lon }
                });
            let mut d = naming::describe(
                p,
                shot,
                t,
                site.filter(|_| has_fix),
                subject.as_ref(),
                i + 1,
                prefix,
            );
            d.score = score;
            d.on_parcel = on_parcel;
            d
        })
        .collect()
}

/// The cover photo: the sharpest angled shot that best shows the target
/// (or, with nothing to aim at, is aimed at the property), preferring golden
/// hour; falls back to any delivered photo.
fn pick_hero(described: &[Described]) -> Option<PathBuf> {
    let high = |d: &&Described| !d.nadir && d.shot.rel_alt_m.is_none_or(|a| a >= 20.0);
    let score = |d: &Described| d.score.unwrap_or(0.0);
    let scored = described.iter().any(|d| d.score.is_some());
    let pool: Vec<&Described> = if scored {
        let mut v: Vec<&Described> = described
            .iter()
            .filter(high)
            .filter(|d| score(d) >= target::SHOWS)
            .collect();
        if v.is_empty() {
            v = described.iter().collect();
        }
        // Image quality is costly to measure: only the dozen best views.
        v.sort_by(|a, b| score(b).total_cmp(&score(a)));
        v.truncate(12);
        v
    } else {
        let candidates: Vec<&Described> = described
            .iter()
            .filter(high)
            .filter(|d| d.facing_parcel)
            .collect();
        let pool: Vec<&Described> = if candidates.is_empty() {
            described.iter().collect()
        } else {
            candidates
        };
        let step = (pool.len() / 12).max(1);
        pool.into_iter().step_by(step).collect()
    };
    pool.iter()
        .filter_map(|d| {
            let q = imaging::quality(&d.path).ok()?;
            let bonus = if d.light == Some("golden hour") {
                1.3
            } else {
                1.0
            };
            let aim = if scored { 0.5 + score(d) } else { 1.0 };
            Some((q.sharpness * bonus * aim, d.path.clone()))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, p)| p)
        .or_else(|| pool.first().map(|d| d.path.clone()))
}

/// Up to `n` photos for the report: distinct angled views first (from at
/// least `SAMPLE_MIN_ALT_M` up, near-repeats dropped), then straight-down
/// frames spread across the flight. When photos are scored against a
/// target, only those that show it (or, for straight-down frames, look at
/// the main parcel) are used, the best views first; if none do, the old
/// unscored choice is used rather than an empty report.
fn feature(described: &[Described], n: usize) -> Vec<usize> {
    let scored = described.iter().any(|d| d.score.is_some());
    let v = feature_from(described, n, scored);
    if scored && v.is_empty() {
        feature_from(described, n, false)
    } else {
        v
    }
}

fn feature_from(described: &[Described], n: usize, by_target: bool) -> Vec<usize> {
    let spread = |idx: Vec<usize>, k: usize| -> Vec<usize> {
        if idx.len() <= k || k == 0 {
            return idx.into_iter().take(k).collect();
        }
        (0..k)
            .map(|i| idx[i * (idx.len() - 1) / (k - 1).max(1)])
            .collect()
    };
    let high = |d: &Described| d.shot.rel_alt_m.is_none_or(|a| a >= SAMPLE_MIN_ALT_M);
    let score = |i: usize| described[i].score.unwrap_or(0.0);
    let shows = |d: &Described| !by_target || d.score.is_none_or(|s| s >= target::SHOWS);
    let mut oblique: Vec<usize> = (0..described.len())
        .filter(|&i| !described[i].nadir && high(&described[i]) && shows(&described[i]))
        .collect();
    // Best first, so of two near-repeats the better one wins: the one that
    // shows the target best, else the loftier view.
    oblique.sort_by(|&a, &b| {
        let by_alt = alt(&described[b]).total_cmp(&alt(&described[a]));
        if by_target {
            score(b).total_cmp(&score(a)).then(by_alt)
        } else {
            by_alt
        }
    });
    let mut kept: Vec<usize> = Vec::new();
    for i in oblique {
        if !kept
            .iter()
            .any(|&j| near_repeat(&described[i], &described[j]))
        {
            kept.push(i);
        }
    }
    // Plenty to choose from: keep the best views, then spread them over the
    // flight (and so around the property) for variety.
    if by_target {
        kept.truncate(n.saturating_mul(2).max(1));
    }
    kept.sort();
    let nadir: Vec<usize> = (0..described.len())
        .filter(|&i| {
            let d = &described[i];
            d.nadir && high(d) && (shows(d) || d.on_parcel == Some(true))
        })
        .collect();
    let mut v = spread(kept, n);
    let room = n.saturating_sub(v.len());
    v.extend(spread(nadir, room));
    v.sort();
    v.dedup();
    v
}

fn alt(d: &Described) -> f64 {
    d.shot.rel_alt_m.unwrap_or(0.0)
}

/// Two angled views from about the same spot, height and heading.
fn near_repeat(a: &Described, b: &Described) -> bool {
    let (dy, dx) = (
        (a.shot.lat - b.shot.lat) * 111_320.0,
        (a.shot.lon - b.shot.lon) * 111_320.0 * a.shot.lat.to_radians().cos(),
    );
    let close = dx.hypot(dy) < 15.0 && (alt(a) - alt(b)).abs() < 25.0;
    let heading = match (a.shot.gimbal_yaw, b.shot.gimbal_yaw) {
        (Some(x), Some(y)) => ((x - y + 540.0).rem_euclid(360.0) - 180.0).abs() < 30.0,
        _ => true,
    };
    close && heading
}

fn compass(bearing: f64) -> &'static str {
    [
        "north",
        "northeast",
        "east",
        "southeast",
        "south",
        "southwest",
        "west",
        "northwest",
    ][(((bearing.rem_euclid(360.0) + 22.5) / 45.0) as usize) % 8]
}

fn brand(cfg: &Config) -> report_pdf::Brand {
    let b = &cfg.brand;
    let opt = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_string());
    report_pdf::Brand {
        name: b.name.clone(),
        tagline: opt(&b.tagline),
        url: opt(&b.url),
        phone: opt(&b.phone),
        email: opt(&b.email),
        logo: opt(&b.logo).map(PathBuf::from).filter(|p| p.is_file()),
        dark: crate::config::hex_rgb(&b.dark).unwrap_or([27, 31, 36]),
        accent: crate::config::hex_rgb(&b.accent).unwrap_or([176, 141, 87]),
    }
}

/// Files earlier versions put in a Delivery folder that named the camera.
const LEGACY: [&str; 3] = ["Contact Sheet.pdf", "shoot-info.txt", "map.kml"];

/// What goes into a flight's deliverables once the saved choices
/// (`.dji-offload/choices.json`) are applied.
struct Selection {
    choices: Choices,
    /// Every JPEG in the flight folder, in name (capture) order.
    photos: Vec<PathBuf>,
    /// Photos not delivered, with why: "left out" (chosen) or the field-check reasons.
    left_out: std::collections::BTreeMap<PathBuf, String>,
    described: Vec<Described>,
    /// Indices into `described` given full report pages.
    featured: Vec<usize>,
    /// The chosen cover, when it is among the delivered photos.
    cover: Option<PathBuf>,
    parcels: Vec<(crate::geo::Parcel, Vec<crate::geo::Ring>)>,
    /// The chosen target (lat, lon); `None` for the parcel-centre default.
    target: Option<(f64, f64)>,
    name: String,
    /// Saved choices that no longer match a photo.
    notes: Vec<String>,
}

impl Selection {
    fn hero(&self) -> Option<PathBuf> {
        self.cover.clone().or_else(|| pick_hero(&self.described))
    }
}

fn file_of(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

fn select(ctx: &BuildCtx) -> Result<Selection> {
    let (dir, place, cfg) = (ctx.dir, ctx.place, ctx.cfg);
    let choices = Choices::load(dir)?;
    let flagged: &[Flagged] = ctx.checks.map(|c| c.flagged.as_slice()).unwrap_or(&[]);
    let photos = media_in(dir, &[".JPG", ".JPEG"]);
    let mut left_out = std::collections::BTreeMap::new();
    let mut good = Vec::new();
    for p in &photos {
        let n = file_of(p);
        // Picking a flagged photo as the cover or a feature delivers it anyway.
        let forced = choices.is_cover(&n) || choices.is_featured(&n);
        if choices.is_excluded(&n) {
            left_out.insert(p.clone(), "left out".to_string());
        } else if let Some(f) = flagged.iter().find(|f| &f.path == p).filter(|_| !forced) {
            left_out.insert(p.clone(), f.reasons.join(", "));
        } else {
            good.push(p.clone());
        }
    }
    let main = place.main();
    let address = main.and_then(|p| p.situs.as_deref()).map(title_case);
    let name = address
        .clone()
        .or_else(|| main.map(|p| format!("APN {}", p.apn)))
        .unwrap_or_else(|| "Aerial photography".into());

    let mut parcels = Vec::new();
    if let Some(l) = ctx.lookup {
        for (p, _) in place.parcels.iter().take(8) {
            if let Some(rings) = l.geometry(&p.apn)? {
                parcels.push((p.clone(), rings));
            }
        }
    }
    let site = parcels
        .first()
        .and_then(|(_, rings)| naming::Site::new(rings));
    let prefix = naming::slug(address.as_deref(), main.map(|p| p.apn.as_str()));
    let aim = Aim::for_flight(&choices, site.as_ref());
    let described = describe_all(&good, site.as_ref(), &prefix, aim.as_ref(), choices.label());
    let target = aim.as_ref().filter(|a| a.explicit).map(Aim::latlon);

    let mut notes = Vec::new();
    let featured = if choices.feature.is_empty() {
        feature(&described, cfg.report_photos)
    } else {
        let v: Vec<usize> = (0..described.len())
            .filter(|&i| choices.is_featured(&file_of(&described[i].path)))
            .collect();
        let missing = choices.feature.len().saturating_sub(v.len());
        if missing > 0 {
            notes.push(format!(
                "{} no longer in the folder",
                plural(
                    missing,
                    "chosen featured photo is",
                    "chosen featured photos are"
                )
            ));
        }
        if v.is_empty() {
            feature(&described, cfg.report_photos)
        } else {
            v
        }
    };
    let cover = choices.cover.as_ref().and_then(|c| {
        let hit = described
            .iter()
            .find(|d| file_of(&d.path).eq_ignore_ascii_case(c))
            .map(|d| d.path.clone());
        if hit.is_none() {
            notes.push(format!(
                "chosen cover {c} is no longer in the folder; picked one automatically"
            ));
        }
        hit
    });
    Ok(Selection {
        choices,
        photos,
        left_out,
        described,
        featured,
        cover,
        parcels,
        target,
        name,
        notes,
    })
}

/// Make the client and library outputs for a flight. Returns short notes.
pub fn build(ctx: &BuildCtx) -> Result<Vec<String>> {
    let (dir, flight, job, cfg) = (ctx.dir, ctx.flight, ctx.job, ctx.cfg);
    let sel = select(ctx)?;
    let mut notes = sel.notes.clone();
    let (described, parcels, name) = (&sel.described, &sel.parcels, &sel.name);
    let file_name = |d: &Described| -> String {
        if cfg.rename_delivery {
            d.file_name.clone()
        } else {
            d.path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        }
    };

    if job.client.is_some() {
        let out = dir.join(format!("Delivery - {} - {}", safe(name), flight.date));
        for f in LEGACY {
            let _ = fs::remove_file(out.join(f));
        }
        let web = out.join("Photos (web)");
        fs::create_dir_all(&web)?;
        // A delivered name can pass to another photo when the picks change
        // (numbers shift): drop copies made from a different original, so no
        // web or parcel-line copy keeps showing a photo that was left out.
        let previous: std::collections::BTreeMap<String, String> =
            fs::read_to_string(dir.join("delivery-names.csv"))
                .unwrap_or_default()
                .lines()
                .skip(1)
                .filter_map(|l| l.split_once(','))
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
        for d in described {
            let n = file_name(d);
            if previous.get(&n).is_some_and(|o| *o != file_of(&d.path)) {
                let _ = fs::remove_file(web.join(&n));
                let _ = fs::remove_file(out.join(PARCEL_LINES_DIR).join(parcel_copy_name(&n)));
            }
        }
        // Remove web copies from an earlier naming scheme.
        let want: std::collections::BTreeSet<String> = described.iter().map(file_name).collect();
        for e in fs::read_dir(&web)?.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !want.contains(&n) {
                let _ = fs::remove_file(e.path());
            }
        }
        let jobs: Vec<(PathBuf, PathBuf)> = described
            .iter()
            .map(|d| (d.path.clone(), web.join(file_name(d))))
            .collect();
        par_each(&jobs, |(src, dst)| {
            if dst.exists() {
                Ok(())
            } else {
                imaging::web_copy(src, dst, cfg.delivery_long_edge, 90)
            }
        })?;

        // Index of what each delivered photo shows.
        let mut idx = String::from("number,file,title,position,details,latitude,longitude\n");
        let mut names = String::from("delivered,original\n");
        for d in described {
            let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
            idx += &format!(
                "{},{},{},{},{},{:.6},{:.6}\n",
                d.number,
                q(&file_name(d)),
                q(&d.title),
                q(&d.position),
                q(&d.meta),
                d.shot.lat,
                d.shot.lon
            );
            names += &format!(
                "{},{}\n",
                file_name(d),
                d.path.file_name().unwrap_or_default().to_string_lossy()
            );
        }
        fs::write(out.join("Photo index.csv"), idx)?;
        fs::write(dir.join("delivery-names.csv"), names)?; // internal: stays out of Delivery

        // Client map with delivered names only.
        let shots: Vec<Shot> = described
            .iter()
            .filter(|d| d.shot.lat != 0.0 || d.shot.lon != 0.0)
            .map(|d| Shot {
                name: file_name(d),
                ..d.shot.clone()
            })
            .collect();
        let kml_parcels: Vec<(String, String, Vec<crate::geo::Ring>)> = parcels
            .iter()
            .map(|(p, r)| {
                (
                    p.apn.clone(),
                    p.situs.as_deref().map(title_case).unwrap_or_default(),
                    r.clone(),
                )
            })
            .collect();
        let cov = ctx.checks.and_then(|c| c.coverage.as_ref());
        if !shots.is_empty() {
            crate::kml::write_kml(
                &out.join(format!("{} - Map.kml", safe(name))),
                name,
                &shots,
                &kml_parcels,
                cov,
            )?;
        }

        if job.overlay {
            // Only the photos actually delivered (choices applied), drawn
            // with the main parcel's outline.
            let apn = ctx.place.main().map(|p| p.apn.as_str());
            let main = parcels.iter().find(|(p, _)| Some(p.apn.as_str()) == apn);
            notes.push(parcel_lines(&out, described, main, cfg, &file_name));
        }

        let report = build_report(ctx, &sel, &file_name);
        imaging_report(
            &out.join(format!("{} - Aerial Report.pdf", safe(name))),
            &report,
        )?;
        let chosen = sel.left_out.values().filter(|r| *r == "left out").count();
        let flagged = sel.left_out.len() - chosen;
        let mut skipped = Vec::new();
        if flagged > 0 {
            skipped.push(format!(
                "{} left out",
                plural(flagged, "flagged photo", "flagged photos")
            ));
        }
        if chosen > 0 {
            skipped.push(format!(
                "{} you left out",
                plural(chosen, "photo", "photos")
            ));
        }
        let skipped = if skipped.is_empty() {
            String::new()
        } else {
            format!(" ({})", skipped.join(", "))
        };
        notes.push(format!(
            "client delivery ready: {} and the report{skipped}",
            plural(described.len(), "photo", "photos")
        ));
    }

    if job.library {
        let out = dir.join("Library Sample");
        fs::create_dir_all(&out)?;
        // The same distinct views the report features: angled first.
        let picks: Vec<&Described> = feature(described, cfg.library_sample_count)
            .into_iter()
            .map(|i| &described[i])
            .collect();
        let want: std::collections::BTreeSet<String> = picks
            .iter()
            .map(|d| format!("SAMPLE_{}", d.file_name))
            .collect();
        // Drop samples from earlier runs (older names, or named after the
        // camera files) so only the current set is offered.
        for e in fs::read_dir(&out)?.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if (n.starts_with("SAMPLE_") || n.to_uppercase().contains("DJI")) && !want.contains(&n)
            {
                let _ = fs::remove_file(e.path());
            }
        }
        let jobs: Vec<(PathBuf, PathBuf)> = picks
            .iter()
            .map(|d| (d.path.clone(), out.join(format!("SAMPLE_{}", d.file_name))))
            .collect();
        par_each(&jobs, |(src, dst)| {
            if dst.exists() {
                Ok(())
            } else {
                imaging::watermark(src, dst, 1600, &cfg.watermark_text)
            }
        })?;
        notes.push(plural(
            picks.len(),
            "watermarked library sample",
            "watermarked library samples",
        ));
    }
    Ok(notes)
}

/// One line on how many photos show the flight's target, and the best ones.
pub fn target_summary(ctx: &BuildCtx) -> Result<String> {
    let sel = select(ctx)?;
    let score = |d: &Described| d.score.unwrap_or(0.0);
    let mut scored: Vec<&Described> = sel.described.iter().filter(|d| d.score.is_some()).collect();
    if scored.is_empty() {
        return Ok(
            "No photo has the position and heading needed to check it against the target.".into(),
        );
    }
    let what = if sel.target.is_some() {
        format!("the {}", sel.choices.label())
    } else {
        "the parcel".to_string()
    };
    let shows = scored.iter().filter(|d| score(d) >= target::SHOWS).count();
    scored.sort_by(|a, b| score(b).total_cmp(&score(a)));
    let best: Vec<String> = scored
        .iter()
        .take(3)
        .filter(|d| score(d) > 0.0)
        .map(|d| format!("{} ({:.0}%)", file_of(&d.path), score(d) * 100.0))
        .collect();
    let mut line = format!(
        "{} of {} show {what}",
        shows,
        plural(scored.len(), "photo", "photos")
    );
    if !best.is_empty() {
        line += &format!("; best: {}", best.join(", "));
    }
    Ok(line)
}

/// Long edge of the chooser's thumbnails, pixels.
const THUMB_PX: u32 = 480;

/// Write `choose.html` in the flight folder (never in the Delivery folder):
/// every photo as a thumbnail with cover / feature / leave-out controls
/// that spell out the exact `dji-offload report` command to run. Static,
/// offline, no network. Thumbnails go in `.dji-offload/thumbs/`.
pub fn write_chooser(ctx: &BuildCtx) -> Result<PathBuf> {
    let sel = select(ctx)?;
    let thumbs = ctx.dir.join(".dji-offload/thumbs");
    fs::create_dir_all(&thumbs)?;
    let thumb_name = |p: &Path| format!("{}.jpg", file_of(p));
    let jobs: Vec<(PathBuf, PathBuf)> = sel
        .photos
        .iter()
        .map(|p| (p.clone(), thumbs.join(thumb_name(p))))
        .collect();
    // A photo that cannot be decoded simply has no thumbnail.
    par_each(&jobs, |(src, dst)| {
        if !dst.exists() {
            let _ = imaging::web_copy(src, dst, THUMB_PX, 78);
        }
        Ok(())
    })?;
    let hero = sel.hero();
    let at: std::collections::HashMap<&PathBuf, usize> = sel
        .described
        .iter()
        .enumerate()
        .map(|(i, d)| (&d.path, i))
        .collect();
    let photos: Vec<serde_json::Value> = sel
        .photos
        .iter()
        .map(|p| {
            let n = file_of(p);
            let i = at.get(p).copied();
            let d = i.map(|i| &sel.described[i]);
            serde_json::json!({
                "file": n,
                "thumb": thumbs.join(thumb_name(p)).is_file().then(|| thumb_name(p)),
                "number": d.map(|d| d.number),
                "title": d.map(|d| d.title.clone()),
                "meta": d.map(|d| d.meta.clone()),
                "score": d.and_then(|d| d.score).map(|s| (s * 100.0).round() as i64),
                "featured": i.is_some_and(|i| sel.featured.contains(&i)),
                "cover": hero.as_ref() == Some(p),
                "excluded": sel.choices.is_excluded(&n),
                "flag": sel.left_out.get(p).filter(|r| r.as_str() != "left out"),
            })
        })
        .collect();
    let data = serde_json::json!({
        "folder": ctx.dir.display().to_string(),
        "title": format!("{} · {}", sel.name, ctx.flight.date),
        "target": sel.target.map(|(lat, lon)| format!("{} at {lat:.6}, {lon:.6}", sel.choices.label())),
        "featurePinned": !sel.choices.feature.is_empty(),
        "coverPinned": sel.cover.is_some(),
        "photos": photos,
    });
    // Inside <script>: no "<", ">" or "&" can end the block or start markup.
    let json = serde_json::to_string(&data)?
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    let out = ctx.dir.join("choose.html");
    fs::write(&out, CHOOSER_HTML.replacen("/*DATA*/", &json, 1))?;
    Ok(out)
}

const CHOOSER_HTML: &str = include_str!("choose.html");

/// Subfolder of a client delivery that holds the parcel-line copies.
const PARCEL_LINES_DIR: &str = "Parcel lines";

/// `<stem>_parcel.jpg`: the parcel-line copy of the delivered photo `delivered`.
fn parcel_copy_name(delivered: &str) -> String {
    let stem = Path::new(delivered)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| delivered.to_string());
    format!("{stem}_parcel.jpg")
}

/// Write `Parcel lines/<name>_parcel.jpg` for every delivered photo that
/// shows the main parcel. Photos without pose data, or where the parcel is not
/// in frame, are skipped. Never fails the build: problems become the note.
fn parcel_lines(
    out: &Path,
    described: &[Described],
    main: Option<&(crate::geo::Parcel, Vec<crate::geo::Ring>)>,
    cfg: &Config,
    file_name: &(dyn Fn(&Described) -> String + Sync),
) -> String {
    let Some((parcel, rings)) = main.filter(|(_, r)| !r.is_empty()) else {
        return "parcel lines skipped: no parcel outline on file".into();
    };
    let dir = out.join(PARCEL_LINES_DIR);
    let want: std::collections::BTreeSet<String> = described
        .iter()
        .map(|d| parcel_copy_name(&file_name(d)))
        .collect();
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            if !want.contains(&e.file_name().to_string_lossy().to_string()) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let accent = crate::config::hex_rgb(&cfg.brand.accent).unwrap_or([0xB0, 0x8D, 0x57]);
    let results = imaging::par_map(described, |d| -> bool {
        let dst = dir.join(parcel_copy_name(&file_name(d)));
        if dst.exists() {
            return true;
        }
        crate::overlay::render(
            &d.path,
            &dst,
            cfg.delivery_long_edge,
            rings,
            &parcel.apn,
            accent,
        )
        .unwrap_or(false)
    });
    let made = results.iter().filter(|r| **r).count();
    if made == 0 {
        let _ = fs::remove_dir(&dir);
        return "parcel lines: the parcel is not visible in any photo".into();
    }
    format!(
        "parcel lines drawn on {} of {}",
        made,
        plural(described.len(), "photo", "photos")
    )
}

fn imaging_report(dst: &Path, r: &report_pdf::Report) -> Result<()> {
    report_pdf::write_report(dst, r)
}

fn build_report(
    ctx: &BuildCtx,
    sel: &Selection,
    file_name: &dyn Fn(&Described) -> String,
) -> report_pdf::Report {
    let (flight, place, job, cfg) = (ctx.flight, ctx.place, ctx.job, ctx.cfg);
    let (name, described, parcels, featured) = (
        sel.name.as_str(),
        &sel.described,
        &sel.parcels,
        &sel.featured,
    );
    let cov = ctx.checks.and_then(|c| c.coverage.as_ref());
    let mapping = cov.is_some_and(|c| c.kind == coverage::Kind::Mapping);
    let main = place.main();

    // Map.
    let fixes: Vec<&Described> = described
        .iter()
        .filter(|d| d.shot.lat != 0.0 || d.shot.lon != 0.0)
        .collect();
    let map = report_pdf::MapData {
        parcels: parcels
            .iter()
            .enumerate()
            .map(|(i, (p, rings))| report_pdf::MapParcel {
                apn: p.apn.clone(),
                rings: rings.clone(),
                main: i == 0,
            })
            .collect(),
        path: fixes.iter().map(|d| (d.shot.lon, d.shot.lat)).collect(),
        shots: fixes
            .iter()
            .map(|d| report_pdf::MapShot {
                lon: d.shot.lon,
                lat: d.shot.lat,
                number: featured.contains(&(d.number - 1)).then_some(d.number),
                nadir: d.nadir,
            })
            .collect(),
        footprints: fixes
            .iter()
            .filter_map(|d| naming::footprint(&d.shot))
            .take(600)
            .collect(),
        target: sel.target.map(|(lat, lon)| report_pdf::MapTarget {
            lon,
            lat,
            label: capitalise(sel.choices.label()),
        }),
    };

    // Light at mid-flight.
    let mid = fixes.get(fixes.len() / 2);
    let light_line = mid.and_then(|d| {
        let e = d.sun_elev?;
        let t = chrono::TimeZone::from_local_datetime(&chrono::Local, &taken(&d.path)).single()?;
        let (_, az) = naming::sun(d.shot.lat, d.shot.lon, t.with_timezone(&chrono::Utc));
        Some(match d.light {
            Some(l) => format!(
                "{}: sun {:.0}° above the {} horizon",
                capitalise(l),
                e.max(0.0),
                compass(az)
            ),
            None if e > 0.0 => format!("Daylight: sun {:.0}° high in the {}", e, compass(az)),
            None => "After dark".to_string(),
        })
    });
    let date_long = flight.date.format("%A, %B %-d, %Y").to_string();
    let window = format!(
        "{}–{} ({} min)",
        flight.start.format("%-I:%M %p"),
        flight.end.format("%-I:%M %p"),
        ((flight.end - flight.start).num_seconds() as f64 / 60.0)
            .round()
            .max(1.0)
    );
    let fact = |l: &str, v: String| report_pdf::Fact {
        label: l.into(),
        value: v,
    };
    let mut facts = Vec::new();
    if let Some(p) = main {
        if let Some(a) = &p.situs {
            facts.push(fact("Address", title_case(a)));
        }
        facts.push(fact("Parcel (APN)", p.apn.clone()));
        if let Some(a) = p.acres {
            facts.push(fact("Acreage", format!("{a:.2} acres")));
        }
        facts.push(fact("Jurisdiction", place.city_label()));
    } else if place.land.is_some() && place.geotagged > 0 {
        facts.push(fact("Jurisdiction", place.city_label()));
    }
    if let Some(l) = &place.land {
        facts.push(fact("Land manager", l.line()));
    }
    if let Some(p) = &place.plss {
        facts.push(fact("Legal location", p.clone()));
    }
    facts.push(fact("Date flown", date_long.clone()));
    facts.push(fact("Capture window", window.clone()));
    facts.push(fact("Photos delivered", described.len().to_string()));
    if ctx.videos > 0 {
        facts.push(fact("Video clips captured", ctx.videos.to_string()));
    }
    if let Some(c) = cov.and_then(|c| c.covered_pct) {
        facts.push(fact(
            "Parcel coverage",
            format!("{c:.0}% of the parcel photographed from above"),
        ));
    }
    if let Some(l) = &light_line {
        facts.push(fact("Light", l.clone()));
    }

    // Technical appendix.
    let alts: Vec<f64> = fixes.iter().filter_map(|d| d.shot.rel_alt_m).collect();
    let mut technical = vec![fact("Capture window", format!("{date_long}, {window}"))];
    if !alts.is_empty() {
        let (lo, hi) = alts
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
        technical.push(fact(
            "Altitude",
            format!(
                "{lo:.0}–{hi:.0} m ({:.0}–{:.0} ft) above take-off",
                lo * 3.28084,
                hi * 3.28084
            ),
        ));
    }
    let mut gsds: Vec<f64> = fixes
        .iter()
        .filter(|d| d.nadir)
        .filter_map(|d| naming::gsd_cm(&d.shot))
        .collect();
    if !gsds.is_empty() {
        gsds.sort_by(f64::total_cmp);
        technical.push(fact(
            "Ground resolution",
            format!(
                "≈{:.1} cm per pixel (straight-down frames)",
                gsds[gsds.len() / 2]
            ),
        ));
    }
    if let Some(c) = cov {
        technical.push(fact("Coverage check", c.summary()));
    }
    let oblique = described.iter().filter(|d| !d.nadir).count();
    technical.push(fact(
        "Frames",
        format!(
            "{} delivered ({} angled, {} straight-down)",
            described.len(),
            oblique,
            described.len() - oblique
        ),
    ));
    if let Some(l) = light_line {
        technical.push(fact("Sun", l));
    }
    technical.push(fact(
        "Coordinates",
        "WGS 84 (EPSG:4326), from the aircraft's GNSS".into(),
    ));
    if let Some(d) = &ctx.parcel_date {
        technical.push(fact(
            "Parcel data",
            format!("Cochise County Assessor public records, retrieved {d}"),
        ));
    }

    let mut integrity = vec![
        "Every original file was verified byte-for-byte (BLAKE3 checksum) as it was copied off the aircraft, and archived unaltered.".to_string(),
        "Delivered photos are colour-managed sRGB copies with location and device metadata removed; positions are listed in Photo index.csv.".to_string(),
    ];
    if let Some(f) = &ctx.fingerprint {
        integrity.push(format!("Archive fingerprint: {f}"));
    }

    let hero = sel.hero();
    let photos = featured
        .iter()
        .map(|&i| {
            let d = &described[i];
            report_pdf::PhotoPage {
                path: d.path.clone(),
                number: d.number,
                title: d.title.clone(),
                meta: d.meta.clone(),
                position: d.position.clone(),
                file_name: file_name(d),
                wide: !d.nadir,
            }
        })
        .collect();
    let index = described
        .iter()
        .take(INDEX_MAX)
        .map(|d| report_pdf::IndexItem {
            path: d.path.clone(),
            label: format!("{:03}  {}", d.number, d.short),
        })
        .collect();
    let mut subtitle = Vec::new();
    if let Some(p) = main {
        subtitle.push(format!("APN {}", p.apn));
        if let Some(a) = p.acres {
            subtitle.push(format!("{a:.2} acres"));
        }
        subtitle.push(place.city_label());
    } else {
        subtitle.extend(place.land.as_ref().map(|l| l.label.clone()));
        subtitle.extend(place.plss.clone());
    }
    let b = brand(cfg);
    report_pdf::Report {
        qr_url: b.url.clone(),
        brand: b,
        kicker: if mapping { "AERIAL MAPPING REPORT".into() } else { "AERIAL PHOTOGRAPHY REPORT".into() },
        title: name.to_string(),
        subtitle: subtitle.join("  ·  "),
        prepared_for: job.client.clone(),
        date_line: format!("Flown {date_long}"),
        hero,
        facts,
        map,
        photos,
        index,
        index_total: described.len(),
        technical,
        integrity,
        disclaimer: "Parcel boundaries, addresses and acreage come from public county records and are shown for reference only; this report is not a survey. Positions are from satellite navigation and are typically accurate to a few metres.".into(),
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::naming::Proj;
    use crate::target::Target;
    use crate::testutil::{geo_photo, mp4, parcel_db, srt_flight};

    const LAT: f64 = 31.91;
    const LON: f64 = -110.01;

    /// (lat, lon) `east`/`north` metres from the target.
    fn off(east: f64, north: f64) -> (f64, f64) {
        let (lon, lat) = Proj::new(LAT, LON).lonlat(east, north);
        (lat, lon)
    }

    fn shot(at: (f64, f64), alt: f64, pitch: f64, yaw: f64) -> Shot {
        Shot {
            name: String::new(),
            lat: at.0,
            lon: at.1,
            rel_alt_m: Some(alt),
            abs_alt_m: None,
            gimbal_pitch: Some(pitch),
            gimbal_yaw: Some(yaw),
            focal_35mm: Some(24.0),
            width: Some(6000),
            height: Some(4000),
        }
    }

    /// ~190 m square main parcel around the target (fictional APN 999-12-345A).
    fn small_parcel() -> Vec<crate::geo::Ring> {
        vec![vec![
            (-110.011, 31.909),
            (-110.009, 31.909),
            (-110.009, 31.911),
            (-110.011, 31.911),
            (-110.011, 31.909),
        ]]
    }

    #[test]
    fn featured_photos_show_the_target_not_neighbouring_plots() {
        let site = naming::Site::new(&small_parcel()).unwrap();
        let aim = Aim::new(LAT, LON, true, Some(&site));
        let t0 = chrono::NaiveDate::from_ymd_opt(2026, 4, 28)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        // Alternating: a view of the house from one side (40 m up), then a
        // loftier one from the same orbit turned out over the next plot.
        let mut shots = Vec::new();
        for k in 0..6 {
            let bearing = k as f64 * 60.0;
            let (sb, cb) = bearing.to_radians().sin_cos();
            let at = off(150.0 * sb, 150.0 * cb);
            let toward = (bearing + 180.0) % 360.0;
            shots.push(shot(at, 40.0, -15.0, toward));
            shots.push(shot(at, 110.0, -10.0, bearing));
        }
        let described: Vec<Described> = shots
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                let (score, on) = (aim.score(&s), aim.on_parcel(&s));
                let path = PathBuf::from(format!("DJI_20260428120{i:03}_{:04}_D.JPG", i + 1));
                let mut d = naming::describe(
                    path,
                    s,
                    t0 + chrono::Duration::seconds(i as i64),
                    Some(&site),
                    None,
                    i + 1,
                    "P",
                );
                d.score = Some(score);
                d.on_parcel = on;
                d
            })
            .collect();
        let towards = |i: usize| i.is_multiple_of(2);
        let picked = feature(&described, 4);
        assert_eq!(picked.len(), 4, "{picked:?}");
        assert!(
            picked.iter().all(|&i| towards(i)),
            "picked a neighbouring plot: {picked:?}"
        );
        // Without scores (the old behaviour) the loftier off-target views get in.
        let unscored: Vec<Described> = described
            .iter()
            .cloned()
            .map(|mut d| {
                d.score = None;
                d
            })
            .collect();
        assert!(feature(&unscored, 4).iter().any(|&i| !towards(i)));
        // Nothing shows the target at all: still a report, not an empty one.
        let blind: Vec<Described> = described
            .iter()
            .cloned()
            .map(|mut d| {
                d.score = Some(0.0);
                d
            })
            .collect();
        assert_eq!(feature(&blind, 4).len(), 4);
    }

    /// A client flight folder: six geotagged photos around the target (all
    /// fictional), with photo 4 looking away from it.
    fn client_flight() -> (tempfile::TempDir, Lookup, Vec<String>) {
        let d = tempfile::tempdir().unwrap();
        let lookup = parcel_db(d.path());
        let dir = d.path().join("Flight-1_1827");
        fs::create_dir_all(&dir).unwrap();
        let views = [
            (off(-106.0, -106.0), 60.0, -20.0, 45.0),
            (off(106.0, 106.0), 60.0, -20.0, 225.0),
            (off(106.0, -106.0), 60.0, -20.0, 315.0),
            (off(-106.0, -106.0), 60.0, -20.0, 225.0),
            (off(-106.0, 106.0), 60.0, -20.0, 135.0),
            (off(0.0, 0.0), 80.0, -90.0, 0.0),
        ];
        let mut names = Vec::new();
        for (k, (at, alt, pitch, yaw)) in views.into_iter().enumerate() {
            let n = format!("DJI_2026042818270{k}_{:04}_D.JPG", k + 1);
            fs::write(
                dir.join(&n),
                geo_photo(at.0, at.1, alt, pitch, yaw, k as u32),
            )
            .unwrap();
            names.push(n);
        }
        (d, lookup, names)
    }

    fn flight() -> Flight {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 4, 28).unwrap();
        Flight {
            date: day,
            num: 1,
            start: day.and_hms_opt(18, 27, 0).unwrap(),
            end: day.and_hms_opt(18, 40, 0).unwrap(),
            folder: Some("Flight-1_1827".into()),
        }
    }

    #[test]
    fn report_follows_the_target_and_saved_choices() {
        let (d, lookup, names) = client_flight();
        let dir = d.path().join("Flight-1_1827");
        let place = lookup.place(&[(LAT, LON)]).unwrap();
        let (flight, cfg) = (flight(), Config::default());
        let job = Job {
            client: Some("Example Realty".into()),
            library: true,
            ..Job::default()
        };
        let ctx = BuildCtx {
            dir: &dir,
            flight: &flight,
            place: &place,
            job: &job,
            cfg: &cfg,
            lookup: Some(&lookup),
            checks: None,
            fingerprint: None,
            parcel_date: None,
            videos: 0,
        };
        let out = dir.join("Delivery - 100 Example Rd - 2026-04-28");

        // A target with a label: photos that show it are named after it, and
        // the one looking away is never featured or the cover.
        Choices {
            target: Some(Target {
                lat: LAT,
                lon: LON,
                photo: None,
            }),
            label: Some("house".into()),
            ..Choices::default()
        }
        .save(&dir)
        .unwrap();
        build(&ctx).unwrap();
        let sel = select(&ctx).unwrap();
        let file = |i: usize| file_of(&sel.described[i].path);
        assert!(
            !sel.featured.is_empty() && sel.featured.iter().all(|&i| file(i) != names[3]),
            "{:?}",
            sel.featured
        );
        assert_ne!(sel.hero().map(|p| file_of(&p)), Some(names[3].clone()));
        let web: Vec<String> = fs::read_dir(out.join("Photos (web)"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(web.len(), 6, "{web:?}");
        assert!(
            web.iter()
                .any(|n| n.contains("aerial-of-house-from-southwest")),
            "{web:?}"
        );
        assert!(
            web.iter().any(|n| n.contains("top-down-over-house")),
            "{web:?}"
        );
        assert!(
            web.iter().all(|n| !n.to_uppercase().contains("DJI")),
            "{web:?}"
        );
        assert!(out.join("100 Example Rd - Aerial Report.pdf").is_file());

        // Now the client's picks: the off-target photo as cover and a feature,
        // photo 5 left out. A rebuild honours them; the target stays.
        let mut ch = Choices::load(&dir).unwrap();
        ch.cover = Some(names[3].clone());
        ch.feature = vec![names[3].clone(), names[5].clone()];
        ch.exclude = vec![names[4].clone()];
        ch.save(&dir).unwrap();
        let notes = build(&ctx).unwrap();
        assert!(
            notes
                .iter()
                .any(|n| n.contains("5 photos") && n.contains("1 photo you left out")),
            "{notes:?}"
        );
        let sel = select(&ctx).unwrap();
        let featured: Vec<String> = sel
            .featured
            .iter()
            .map(|&i| file_of(&sel.described[i].path))
            .collect();
        assert_eq!(featured, vec![names[3].clone(), names[5].clone()]);
        assert_eq!(sel.hero().map(|p| file_of(&p)), Some(names[3].clone()));
        assert!(sel.described.iter().all(|d| file_of(&d.path) != names[4]));
        assert_eq!(fs::read_dir(out.join("Photos (web)")).unwrap().count(), 5);
        let index = fs::read_to_string(dir.join("delivery-names.csv")).unwrap();
        assert!(
            !index.contains(&names[4]) && index.contains(&names[3]),
            "{index}"
        );
        assert!(fs::read_dir(dir.join("Library Sample")).unwrap().count() > 0);
        assert_eq!(Choices::load(&dir).unwrap().label(), "house");

        // A cover that has since been removed falls back, with a note.
        fs::remove_file(dir.join(&names[3])).unwrap();
        let notes = build(&ctx).unwrap();
        assert!(
            notes.iter().any(|n| n.contains("chosen cover")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("1 chosen featured photo is no longer")),
            "{notes:?}"
        );
    }

    #[test]
    fn parcel_lines_follow_the_delivered_selection() {
        let (d, lookup, names) = client_flight();
        let dir = d.path().join("Flight-1_1827");
        let place = lookup.place(&[(LAT, LON)]).unwrap();
        let (flight, cfg) = (flight(), Config::default());
        let job = Job {
            client: Some("Example Realty".into()),
            overlay: true,
            ..Job::default()
        };
        let ctx = BuildCtx {
            dir: &dir,
            flight: &flight,
            place: &place,
            job: &job,
            cfg: &cfg,
            lookup: Some(&lookup),
            checks: None,
            fingerprint: None,
            parcel_date: None,
            videos: 0,
        };
        let lines = dir
            .join("Delivery - 100 Example Rd - 2026-04-28")
            .join(PARCEL_LINES_DIR);
        // The originals that have a parcel-line copy, via the delivered names.
        let with_lines = || -> std::collections::BTreeSet<String> {
            let names = fs::read_to_string(dir.join("delivery-names.csv")).unwrap();
            let copies: std::collections::BTreeSet<String> = fs::read_dir(&lines)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect()
                })
                .unwrap_or_default();
            let delivered: Vec<(String, String)> = names
                .lines()
                .skip(1)
                .filter_map(|l| l.split_once(','))
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
            for c in &copies {
                assert!(
                    delivered.iter().any(|(n, _)| parcel_copy_name(n) == *c),
                    "stray copy {c}"
                );
            }
            delivered
                .into_iter()
                .filter(|(n, _)| copies.contains(&parcel_copy_name(n)))
                .map(|(_, o)| o)
                .collect()
        };

        let notes = build(&ctx).unwrap();
        assert!(
            notes.iter().any(|n| n.starts_with("parcel lines drawn on")),
            "{notes:?}"
        );
        let before = with_lines();
        let gone = names
            .iter()
            .find(|n| before.contains(*n))
            .expect("some photo shows the parcel")
            .clone();

        // Leave that photo out: its parcel-line copy goes with it.
        Choices {
            exclude: vec![gone.clone()],
            ..Choices::default()
        }
        .save(&dir)
        .unwrap();
        build(&ctx).unwrap();
        let after = with_lines();
        assert!(
            !after.contains(&gone),
            "{gone} left out but still has parcel lines"
        );
        let mut expect = before.clone();
        expect.remove(&gone);
        assert_eq!(after, expect);
    }

    #[test]
    fn chooser_page_is_offline_and_escapes_names() {
        let (d, lookup, names) = client_flight();
        let dir = d.path().join("Flight-1_1827");
        // A hostile file name must stay data.
        let odd = "DJI_20260428182709_0009_<b>&x'.JPG";
        fs::copy(dir.join(&names[0]), dir.join(odd)).unwrap();
        let place = lookup.place(&[(LAT, LON)]).unwrap();
        let (flight, cfg) = (flight(), Config::default());
        let job = Job {
            client: Some("Example Realty".into()),
            ..Job::default()
        };
        let ctx = BuildCtx {
            dir: &dir,
            flight: &flight,
            place: &place,
            job: &job,
            cfg: &cfg,
            lookup: Some(&lookup),
            checks: None,
            fingerprint: None,
            parcel_date: None,
            videos: 0,
        };
        Choices {
            exclude: vec![names[1].clone()],
            ..Choices::default()
        }
        .save(&dir)
        .unwrap();
        let page = write_chooser(&ctx).unwrap();
        assert_eq!(page, dir.join("choose.html"));
        let html = fs::read_to_string(&page).unwrap();
        assert!(
            !html.contains("<b>") && html.contains("\\u003cb\\u003e\\u0026x"),
            "name not escaped"
        );
        assert_eq!(html.matches("</script>").count(), 2);
        assert!(
            !html.contains("http://") && !html.contains("https://"),
            "no remote resources"
        );
        assert!(!html.contains("innerHTML"));
        let json = html
            .split("id=\"data\">")
            .nth(1)
            .unwrap()
            .split("</script>")
            .next()
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        let photos = v["photos"].as_array().unwrap();
        assert_eq!(photos.len(), 7);
        assert!(photos.iter().any(|p| p["file"] == names[1].as_str()
            && p["excluded"] == true
            && p["number"].is_null()));
        assert_eq!(photos.iter().filter(|p| p["cover"] == true).count(), 1);
        assert!(
            dir.join(".dji-offload/thumbs")
                .join(format!("{}.jpg", names[0]))
                .is_file()
        );
        // Never shipped to the client.
        assert!(
            !dir.join("Delivery - 100 Example Rd - 2026-04-28/choose.html")
                .exists()
        );
    }

    fn video_dir(clips: usize, with_srt: bool) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for k in 1..=clips {
            let p = d.path().join(format!("DJI_20260428182{k:03}_{k:04}_D.MP4"));
            fs::write(&p, mp4(30.0, 3840, 2160, 30)).unwrap();
            if with_srt {
                fs::write(
                    p.with_extension("SRT"),
                    srt_flight(&[(31.9100, -110.0100); 10], Some(90.0)),
                )
                .unwrap();
            }
        }
        d
    }

    #[test]
    fn video_flight_headline_describes_the_footage() {
        let d = video_dir(2, true);
        let lookup = parcel_db(d.path());
        let place = lookup.place(&[(31.91, -110.01)]).unwrap();
        let r = field_checks(d.path(), "Flight 1", &place, Some(&lookup), None).unwrap();
        assert_eq!(r.headline(), "2 clips, 60 s, flew over the parcel");
        assert!(!r.needs_attention());
        let txt = fs::read_to_string(d.path().join("field-checks.txt")).unwrap();
        assert!(
            txt.contains("Video: 2 clips") && txt.contains("3840x2160 30 fps x2"),
            "{txt}"
        );
        assert!(
            !txt.contains("Oblique") && !txt.contains("Photos: none flagged"),
            "{txt}"
        );
    }

    #[test]
    fn mainly_video_never_warns_about_photos() {
        let d = video_dir(8, true);
        let lookup = parcel_db(d.path());
        let place = lookup.place(&[(31.91, -110.01)]).unwrap();
        let mut r = field_checks(d.path(), "Flight 1", &place, Some(&lookup), None).unwrap();
        // Five photos next to eight clips: the photo-only message must not appear.
        r.photos = (1..=5)
            .map(|k| PathBuf::from(format!("DJI_20260428182706_{k:04}_D.JPG")))
            .collect();
        assert!(r.mainly_video());
        let h = r.headline();
        assert!(h.starts_with("8 clips, 4 min"), "{h}");
        assert!(!h.contains("Oblique") && !h.contains("photo"), "{h}");
    }

    #[test]
    fn missing_sidecars_are_flagged_and_photo_flights_unchanged() {
        let d = video_dir(1, false);
        let r = field_checks(d.path(), "Flight 1", &Place::default(), None, None).unwrap();
        assert!(r.needs_attention());
        assert_eq!(
            r.headline(),
            "1 clip, 30 s · 1 video note (0001 has no .SRT)"
        );

        // No video: exactly the old photo headline.
        let e = tempfile::tempdir().unwrap();
        let r = field_checks(e.path(), "Flight 1", &Place::default(), None, None).unwrap();
        assert!(r.video.is_none());
        assert_eq!(r.headline(), "");
    }
}
