//! The MCP tools: thin wrappers over the library functions the command line
//! uses (never a shell-out to `dji-offload`). Each tool has a JSON Schema for
//! its arguments; `validate_args` checks a call against that same schema, so
//! what `tools/list` says and what `tools/call` accepts cannot drift apart.

use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use serde_json::{Map, Value, json};

use super::Progress;
use crate::config::{Config, state_dir};
use crate::{ai, cut, firmware, grab, ledger, mission, see, share, shots, stills};

/// What the tools need to know about the machine.
pub struct Ctx {
    /// A fixed configuration (tests); `None` reads the real settings on every call.
    pub cfg: Option<Config>,
    /// Folders besides the destination that paths may point into (`--root`).
    pub extra_roots: Vec<PathBuf>,
}

impl Ctx {
    fn config(&self) -> Result<Config> {
        match &self.cfg {
            Some(c) => Ok(c.clone()),
            None => Config::load(),
        }
    }

    /// The allowed folders, resolved (symlinks followed).
    fn roots(&self, cfg: &Config) -> Vec<PathBuf> {
        std::iter::once(cfg.destination.clone())
            .chain(std::iter::once(cfg.drafts_root()))
            .chain(self.extra_roots.iter().cloned())
            .filter_map(|p| p.canonicalize().ok())
            .collect()
    }

    /// A path from an argument, checked: no `..`, and once symlinks are
    /// resolved it lies inside the destination (or a `--root`). Relative paths
    /// are taken from `base` (default: the destination). The file need not exist yet.
    fn inside(&self, cfg: &Config, raw: &str, base: Option<&Path>) -> Result<PathBuf> {
        if raw.trim().is_empty() || raw.contains('\0') {
            bail!("an empty or invalid path was given");
        }
        let p = Path::new(raw);
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            bail!("path traversal (`..`) is not allowed: {raw}");
        }
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            base.unwrap_or(&cfg.destination).join(p)
        };
        let mut existing = abs.clone();
        let mut tail = Vec::new();
        while !existing.exists() {
            match existing.file_name() {
                Some(n) => {
                    tail.push(n.to_os_string());
                    existing.pop();
                }
                None => bail!("{raw} cannot be resolved"),
            }
        }
        let mut canon = existing
            .canonicalize()
            .with_context(|| format!("resolving {raw}"))?;
        for t in tail.into_iter().rev() {
            canon.push(t);
        }
        let roots = self.roots(cfg);
        if !roots.iter().any(|r| canon.starts_with(r)) {
            bail!(
                "{raw} is outside the allowed folders (the destination {}{})",
                cfg.destination.display(),
                if self.extra_roots.is_empty() {
                    ""
                } else {
                    " and the --root folders"
                }
            );
        }
        Ok(canon)
    }

    /// A flight folder from `2026-11-28/Flight-1_1541`, `Flight-1_1541`, or a path.
    fn flight(&self, cfg: &Config, arg: &str) -> Result<PathBuf> {
        let arg = arg.trim();
        let p = Path::new(arg);
        if p.is_absolute() || arg.contains('/') || arg.contains('\\') {
            let d = self.inside(cfg, arg, None)?;
            if !d.is_dir() {
                bail!("{arg} is not a flight folder");
            }
            return Ok(d);
        }
        if arg.is_empty() || arg == ".." || arg.starts_with('.') {
            bail!("`{arg}` is not a flight name");
        }
        let found: Vec<_> = scan_flights(cfg)
            .into_iter()
            .filter(|(_, n, _)| n == arg)
            .collect();
        match found.len() {
            0 => bail!(
                "no flight named {arg} under {}; call list_flights",
                cfg.destination.display()
            ),
            1 => Ok(found.into_iter().next().map(|f| f.2).unwrap_or_default()),
            _ => bail!(
                "{arg} exists on several dates ({}); pass the date too, like {}/{arg}",
                found
                    .iter()
                    .map(|f| f.0.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                found[0].0
            ),
        }
    }
}

// ---------- tool table ----------

type Run = fn(&Ctx, &Value, &Progress) -> Result<Vec<Value>>;

pub struct Tool {
    pub name: &'static str,
    title: &'static str,
    description: &'static str,
    props: fn() -> Value,
    required: &'static [&'static str],
    read_only: bool,
    pub run: Run,
}

impl Tool {
    pub fn schema(&self) -> Value {
        json!({"type": "object", "properties": (self.props)(), "required": self.required, "additionalProperties": false})
    }

    fn definition(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": self.schema(),
            "annotations": {"readOnlyHint": self.read_only, "destructiveHint": false, "idempotentHint": self.read_only, "openWorldHint": false},
        })
    }
}

fn flight_prop() -> Value {
    json!({"type": "string", "description": "A flight from list_flights: `2026-11-28/Flight-1_1541`, or just `Flight-1_1541` when the name is unique."})
}

fn all() -> Vec<Tool> {
    vec![
        Tool {
            name: "list_flights",
            title: "List flights",
            description: "Recent flights in the destination folder: date, clip and photo counts, whether a shot index and picks exist, and the parcel (APN and street address) when known. No coordinates.",
            props: || json!({"limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "How many flights, newest first (default 10)."}}),
            required: &[],
            read_only: true,
            run: list_flights,
        },
        Tool {
            name: "index_flight",
            title: "Index a flight's shots",
            description: "Cut a flight's clips into shots from the telemetry (orbit, reveal, pull-back, top-down, pan, hover, transit, climb, descend, take-off, landing) and return the shot table as text. Saved in the flight's .dji-offload/shots.json; reused unless the clips changed or rebuild is true.",
            props: || json!({"flight": flight_prop(), "rebuild": {"type": "boolean", "description": "Index again even if the saved index is current."}, "no_frames": {"type": "boolean", "description": "Do not read video frames (no sharpness numbers; faster)."}}),
            required: &["flight"],
            read_only: false,
            run: index_flight,
        },
        Tool {
            name: "find_shots",
            title: "Find shots",
            description: "Search a flight's shots. `query` takes plain words (\"smoothest backlit reveal toward the house after 4pm\"); the other fields are the same filters as the `find` command. Indexes the flight first if needed. Returns a table, best first.",
            props: || {
                json!({
                    "flight": flight_prop(),
                    "query": {"type": "string", "description": "What to look for, in plain words."},
                    "moves": {"type": "array", "items": {"type": "string"}, "description": "orbit, reveal, pull-back, top-down, pan, hover, transit, climb, descend, takeoff, landing."},
                    "light": {"type": "array", "items": {"type": "string"}, "description": "golden, blue, daylight, harsh, night."},
                    "lit": {"type": "array", "items": {"type": "string"}, "description": "backlit, side-lit, front-lit."},
                    "smooth": {"type": "number", "minimum": 0, "maximum": 1, "description": "Smoothness at least this."},
                    "target": {"type": "boolean", "description": "Shows the target for at least half the shot."},
                    "parcel": {"type": "boolean", "description": "Looks at the main parcel for at least half the shot."},
                    "min_secs": {"type": "number", "minimum": 0, "description": "At least this many seconds long."},
                    "after": {"type": "string", "description": "Starts at or after this time of day (4pm, 16:30)."},
                    "before": {"type": "string", "description": "Starts before this time of day."},
                    "sort": {"type": "string", "enum": ["best", "smooth", "target", "sharp", "long", "time"]},
                    "top": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Show only the first N (default 20)."},
                    "rebuild": {"type": "boolean", "description": "Index again first."},
                })
            },
            required: &["flight"],
            read_only: false,
            run: find_shots,
        },
        Tool {
            name: "see",
            title: "See a flight or a clip",
            description: "A picture of the footage as MCP image content (JPEG, scaled down to a size cap): the flight overview (one row per clip, shots underneath), or with `clip` that clip's 24-frame contact sheet captioned with height, speed, heading, gimbal and sharpness. Needs ffmpeg for the frames.",
            props: || json!({"flight": flight_prop(), "clip": {"type": "string", "description": "A clip file name or stem (DJI_0042_D). Omit for the flight overview."}, "no_frames": {"type": "boolean", "description": "Telemetry strips only; no video frames."}}),
            required: &["flight"],
            read_only: false,
            run: see_tool,
        },
        Tool {
            name: "grab_still",
            title: "Grab a still",
            description: "Export one full-quality frame from a clip as a JPEG with GPS, time and heading written in, into the flight's Stills folder. Returns its path and the picture. Needs ffmpeg.",
            props: || json!({"flight": flight_prop(), "clip": {"type": "string", "description": "A clip file name or stem."}, "time": {"type": ["string", "number"], "description": "Seconds (12.4) or M:SS (1:03) into the clip."}}),
            required: &["flight", "clip", "time"],
            read_only: false,
            run: grab_still,
        },
        Tool {
            name: "render_cut",
            title: "Render a video cut",
            description: "Render a video with ffmpeg from a plan (an edit list object, see the plan.json format) or from a flight's picks.json with a preset (gbp30, yt60, vertical15). Costs minutes of CPU, so it needs confirm: true; without it, returns what would be rendered. Output stays inside the flight folder unless `out` says otherwise (still inside the allowed folders).",
            props: || {
                json!({
                    "flight": {"type": "string", "description": "The flight whose picks.json to use (not needed with a plan that has full paths)."},
                    "preset": {"type": "string", "enum": ["gbp30", "yt60", "vertical15"], "description": "With picks: the shape of the video (default gbp30)."},
                    "plan": {"type": "object", "description": "An edit list: {version:1, preset, width, height, fps, lut, title, end_card, clips:[{src, in, out, speed, xfade, crop}], audio}. Clip sources must be inside the allowed folders."},
                    "four_k": {"type": "boolean", "description": "With yt60: 3840x2160."},
                    "out": {"type": "string", "description": "Where to write the .mp4 (default: Cuts/<preset>_<time>.mp4 in the flight). Must not exist yet."},
                    "confirm": {"type": "boolean", "description": "true to actually render."},
                })
            },
            required: &[],
            read_only: false,
            run: render_cut,
        },
        Tool {
            name: "pick_shots",
            title: "Pick shots",
            description: "Choose shots, stills and captions for a flight and write .dji-offload/picks.json (returned). mode `heuristic` picks by score and costs nothing; `ai` asks a Claude model (costs money: needs confirm: true, otherwise returns the request size and estimated cost); `auto` (default) uses the AI when the ai setting and an API key allow it, else the heuristic. An existing picks.json is only replaced with overwrite: true.",
            props: || {
                json!({
                    "flight": flight_prop(),
                    "mode": {"type": "string", "enum": ["auto", "heuristic", "ai"]},
                    "model": {"type": "string", "description": "fast, smart, haiku, sonnet, opus or a model id (default smart)."},
                    "overwrite": {"type": "boolean", "description": "Replace an existing picks.json."},
                    "confirm": {"type": "boolean", "description": "true to send the request to the model and spend the money."},
                })
            },
            required: &["flight"],
            read_only: false,
            run: pick_shots,
        },
        Tool {
            name: "share_set",
            title: "Make a public-safe picture set",
            description: "Make the free set for the website and social posts: 1600 and 2400 px JPEGs with all camera metadata removed, optional short clips, a manifest and CREDIT.txt in <flight>/Share/<date>/. Pictures with people, faces or plates are marked needs_review. Writes files, so it needs confirm: true; without it, says what it would do.",
            props: || {
                json!({
                    "flight": {"type": "string", "description": "A flight; used for relative targets and, with no targets, shares the flight's stills."},
                    "targets": {"type": "array", "items": {"type": "string"}, "description": "JPEGs or clips (names inside the flight, or paths inside the allowed folders)."},
                    "clips": {"type": "boolean", "description": "Also make short 1080p clips with no sound or metadata."},
                    "confirm": {"type": "boolean", "description": "true to write the set."},
                })
            },
            required: &[],
            read_only: false,
            run: share_set,
        },
        Tool {
            name: "plan_mission",
            title: "Plan a mission (dry run)",
            description: "Plan a waypoint mission over a parcel and return the summary, the safety verdict and a preview picture. Dry run only: no mission file is written and nothing is ever sent to the controller.",
            props: || {
                json!({
                    "parcel": {"type": "string", "description": "An APN from the offline parcel database (999-12-345A), or a KML/KMZ/GeoJSON file inside the allowed folders."},
                    "kind": {"type": "string", "enum": ["orbit", "perimeter", "grid", "reveal"]},
                    "alt_ft": {"type": "number", "exclusiveMinimum": 0, "description": "Height above take-off in feet (default 200; the Part 107 limit is 400)."},
                    "speed_mph": {"type": "number", "exclusiveMinimum": 0},
                })
            },
            required: &["parcel", "kind"],
            read_only: true,
            run: plan_mission,
        },
        Tool {
            name: "morning_drafts",
            title: "Morning drafts and overnight status",
            description: "Read-only: the newest morning review made by the overnight `nightly` job (per flight: overview picture, draft videos, stills, how the shots were picked, captions, notes) with the full paths of the files, plus the overnight job's state (last success, per-flight ok/error). Use see or grab_still to look closer; render_cut to make more.",
            props: || json!({}),
            required: &[],
            read_only: true,
            run: morning_drafts,
        },
        Tool {
            name: "firmware_status",
            title: "Firmware status",
            description: "Whether the drone, the controller or DJI Fly needs a firmware update, from the last check. Does not contact DJI unless refresh is true.",
            props: || json!({"refresh": {"type": "boolean", "description": "Ask DJI's release notes now (needs internet)."}}),
            required: &[],
            read_only: true,
            run: firmware_status,
        },
    ]
}

pub fn find(name: &str) -> Option<Tool> {
    all().into_iter().find(|t| t.name == name)
}

pub fn definitions() -> Vec<Value> {
    all().iter().map(Tool::definition).collect()
}

// ---------- argument checking ----------

fn type_ok(want: &str, v: &Value) -> bool {
    match want {
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => true,
    }
}

fn check_value(name: &str, spec: &Value, v: &Value) -> Result<(), String> {
    let types: Vec<&str> = match spec.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    if !types.is_empty() && !types.iter().any(|t| type_ok(t, v)) {
        return Err(format!("`{name}` must be {}", types.join(" or ")));
    }
    if let Some(e) = spec.get("enum").and_then(Value::as_array)
        && !e.contains(v)
    {
        return Err(format!(
            "`{name}` must be one of {}",
            e.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(x) = v.as_f64() {
        if spec
            .get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|m| x < m)
        {
            return Err(format!("`{name}` is below the minimum {}", spec["minimum"]));
        }
        if spec
            .get("maximum")
            .and_then(Value::as_f64)
            .is_some_and(|m| x > m)
        {
            return Err(format!("`{name}` is above the maximum {}", spec["maximum"]));
        }
        if spec
            .get("exclusiveMinimum")
            .and_then(Value::as_f64)
            .is_some_and(|m| x <= m)
        {
            return Err(format!(
                "`{name}` must be greater than {}",
                spec["exclusiveMinimum"]
            ));
        }
    }
    if let (Some(items), Some(arr)) = (spec.get("items"), v.as_array()) {
        for (i, it) in arr.iter().enumerate() {
            check_value(&format!("{name}[{i}]"), items, it)?;
        }
    }
    Ok(())
}

/// Check call arguments against a tool's inputSchema: required fields, no
/// unknown fields, types, enums and bounds.
pub fn validate_args(schema: &Value, args: &Value) -> Result<(), String> {
    let empty = Map::new();
    let given = args.as_object().unwrap_or(&empty);
    let props = schema["properties"].as_object().unwrap_or(&empty);
    for r in schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !given.contains_key(r) {
            return Err(format!("missing required argument `{r}`"));
        }
    }
    for (k, v) in given {
        match props.get(k) {
            None => {
                return Err(format!(
                    "unknown argument `{k}` (this tool takes: {})",
                    props.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            Some(spec) => check_value(k, spec, v)?,
        }
    }
    Ok(())
}

fn text(s: impl Into<String>) -> Value {
    json!({"type": "text", "text": s.into()})
}

fn str_arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn flag(a: &Value, k: &str) -> bool {
    a.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn strings(a: &Value, k: &str) -> Vec<String> {
    a.get(k)
        .and_then(Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

// ---------- images ----------

/// Longest edge and byte size of a picture sent back to the model.
const IMAGE_MAX_EDGE: u32 = 1568;
const IMAGE_MAX_BYTES: usize = 900_000;

/// The picture as a JPEG no bigger than the caps (scaled and recompressed as needed).
pub fn capped_jpeg(path: &Path) -> Result<Vec<u8>> {
    let img = image::open(path)
        .with_context(|| format!("{} is not a picture", path.display()))?
        .to_rgb8();
    let (w, h) = (img.width(), img.height());
    let mut scale = (IMAGE_MAX_EDGE as f64 / w.max(h) as f64).min(1.0);
    let mut quality = 82u8;
    loop {
        let (nw, nh) = (
            ((w as f64 * scale).round() as u32).max(1),
            ((h as f64 * scale).round() as u32).max(1),
        );
        let resized;
        let rgb = if scale < 1.0 {
            resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3);
            &resized
        } else {
            &img
        };
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(rgb)?;
        if out.len() <= IMAGE_MAX_BYTES {
            return Ok(out);
        }
        if quality > 55 {
            quality -= 9;
        } else if scale > 0.2 {
            scale *= 0.8;
        } else {
            bail!("could not make {} small enough to send", path.display());
        }
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(B64[(n >> 18) as usize & 63] as char);
        s.push(B64[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

fn image_content(path: &Path) -> Result<Value> {
    Ok(json!({"type": "image", "data": base64(&capped_jpeg(path)?), "mimeType": "image/jpeg"}))
}

// ---------- flights ----------

/// `(date, folder name, path)` of every flight folder in the destination, newest first.
fn scan_flights(cfg: &Config) -> Vec<(NaiveDate, String, PathBuf)> {
    let mut v = Vec::new();
    let Ok(days) = std::fs::read_dir(&cfg.destination) else {
        return v;
    };
    for day in days.flatten() {
        let Some(date) = day.file_name().to_string_lossy().parse::<NaiveDate>().ok() else {
            continue;
        };
        if !day.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for f in std::fs::read_dir(day.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = f.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') && f.file_type().is_ok_and(|t| t.is_dir()) {
                v.push((date, name, f.path()));
            }
        }
    }
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    v
}

fn photo_count(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            !n.starts_with('.')
                && (n.ends_with(".jpg") || n.ends_with(".jpeg") || n.ends_with(".dng"))
                && e.path().is_file()
        })
        .count()
}

fn list_flights(ctx: &Ctx, a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
    let known = state_dir()
        .ok()
        .and_then(|d| ledger::Ledger::open(&d.join("ledger.db")).ok())
        .and_then(|l| l.all_flights().ok())
        .unwrap_or_default();
    let flights: Vec<Value> = scan_flights(&cfg)
        .into_iter()
        .take(limit)
        .map(|(date, name, path)| {
            let parcel = known
                .iter()
                .find(|(f, _)| f.date == date && f.folder.as_deref() == Some(name.as_str()))
                .and_then(|(_, place)| {
                    place
                        .main()
                        .map(|p| json!({"apn": p.apn, "address": p.situs, "acres": p.acres}))
                });
            json!({
                "flight": format!("{date}/{name}"),
                "date": date.to_string(),
                "clips": grab::find_clips(&path).len(),
                "photos": photo_count(&path),
                "has_shot_index": shots::ShotIndex::path(&path).is_file(),
                "has_picks": ai::pick::picks_path(&path).is_file(),
                "parcel": parcel,
            })
        })
        .collect();
    if flights.is_empty() {
        return Ok(vec![text(format!(
            "No flights found under {}.",
            cfg.destination.display()
        ))]);
    }
    Ok(vec![text(serde_json::to_string_pretty(
        &json!({"destination": cfg.destination.display().to_string(), "flights": flights}),
    )?)])
}

// ---------- shots ----------

fn ensure_index(env: &crate::ShotEnv, rebuild: bool, no_frames: bool) -> Result<shots::ShotIndex> {
    let clips = grab::find_clips(&env.dir);
    if clips.is_empty() {
        bail!("no video clips in {}", env.dir.display());
    }
    if !rebuild && let Some(i) = shots::ShotIndex::load(&env.dir).filter(|i| i.is_current(&clips)) {
        return Ok(i);
    }
    env.notes();
    let aim = env.aim();
    let i = shots::index_flight(&env.dir, &env.opts(aim.as_ref(), no_frames), &|n| {
        eprintln!("  {n}")
    });
    i.save(&env.dir)?;
    Ok(i)
}

fn index_flight(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let idx = p.working("Indexing shots", || {
        ensure_index(&env, flag(a, "rebuild"), flag(a, "no_frames"))
    })?;
    let mut t = shots::summary(&idx);
    t.push('\n');
    t += &shots::table(&idx.shots().collect::<Vec<_>>());
    t += &format!("Saved {}\n", shots::ShotIndex::path(&env.dir).display());
    Ok(vec![text(t)])
}

fn find_shots(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    use shots::find::{Filter, Sort, parse_clock, parse_query};
    let mut f = Filter {
        smooth: a.get("smooth").and_then(Value::as_f64),
        target: flag(a, "target"),
        parcel: flag(a, "parcel"),
        min_secs: a.get("min_secs").and_then(Value::as_f64),
        top: Some(a.get("top").and_then(Value::as_u64).unwrap_or(20) as usize),
        ..Default::default()
    };
    for m in strings(a, "moves") {
        let mv = shots::Move::parse(&m).with_context(|| format!("unknown move `{m}`"))?;
        f.include_ground |= mv.is_ground();
        f.moves.push(mv);
    }
    for l in strings(a, "light") {
        f.light.push(shots::sun::Light::parse(&l).with_context(|| {
            format!("unknown light `{l}`; use golden, blue, daylight, harsh or night")
        })?);
    }
    for l in strings(a, "lit") {
        f.lit.push(shots::sun::Lit::parse(&l).with_context(|| {
            format!("unknown sun direction `{l}`; use backlit, side-lit or front-lit")
        })?);
    }
    let clock = |s: &str| {
        parse_clock(s).with_context(|| format!("`{s}` is not a time of day; use 4pm or 16:30"))
    };
    f.after = str_arg(a, "after").map(clock).transpose()?;
    f.before = str_arg(a, "before").map(clock).transpose()?;
    if let Some(s) = str_arg(a, "sort") {
        f.sort = Sort::parse(s)?;
    }
    parse_query(str_arg(a, "query").unwrap_or(""), &mut f)?;
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let idx = p.working("Indexing shots", || {
        ensure_index(&env, flag(a, "rebuild"), false)
    })?;
    let hits = f.apply(idx.shots());
    if hits.is_empty() {
        return Ok(vec![text(format!(
            "No shots match. {}",
            shots::summary(&idx)
        ))]);
    }
    let mut t = shots::table(&hits);
    t += &format!(
        "Look closer with see (flight {}, clip {}) or grab_still.\n",
        env.dir.file_name().unwrap_or_default().to_string_lossy(),
        hits[0].clip
    );
    Ok(vec![text(t)])
}

fn see_tool(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let target = match str_arg(a, "clip") {
        Some(c) => cut::picks::resolve_clip(&env.dir, c)?,
        None => env.dir.clone(),
    };
    let aim = env.aim();
    let o = see::Opts {
        target: target.clone(),
        out: None,
        index: env.opts(aim.as_ref(), flag(a, "no_frames")),
    };
    let written = p.working("Drawing the contact sheet", || {
        see::run(&o, &|l| eprintln!("{l}"))
    })?;
    let shown = if target.is_file() {
        written.first()
    } else {
        written
            .iter()
            .find(|w| w.file_name().is_some_and(|n| n == "flight.see.jpg"))
            .or(written.first())
    };
    let Some(shown) = shown else {
        bail!("nothing was drawn")
    };
    let img = image_content(shown)?;
    Ok(vec![
        text(format!(
            "{} ({} picture(s) written under {})",
            shown.display(),
            written.len(),
            see::see_dir(&env.dir).display()
        )),
        img,
    ])
}

fn grab_still(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let clip = cut::picks::resolve_clip(&dir, str_arg(a, "clip").unwrap_or_default())?;
    let t = match a.get("time") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => bail!("`time` must be seconds or M:SS"),
    };
    let out = dir.join("Stills");
    let o = stills::Opts {
        clip,
        at: vec![t],
        out: Some(out),
        lut: None,
    };
    let notes = RefCell::new(String::new());
    let written = p.working("Exporting the frame", || {
        stills::run_with(&o, &cfg, &mut |_, extra| notes.borrow_mut().push_str(extra))
    })?;
    let path = written.first().context("no still was written")?;
    Ok(vec![
        text(format!("{}{}", path.display(), notes.borrow())),
        image_content(path)?,
    ])
}

// ---------- cuts ----------

fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

fn render_cut(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let flight = str_arg(a, "flight")
        .map(|f| ctx.flight(&cfg, f))
        .transpose()?;
    let preset_name = str_arg(a, "preset").unwrap_or("gbp30");
    let (mut plan, label) = if let Some(pv) = a.get("plan") {
        let plan: cut::plan::Plan =
            serde_json::from_value(pv.clone()).context("the plan is not a valid edit list")?;
        (
            plan,
            if flight.is_some() && str_arg(a, "preset").is_some() {
                preset_name.to_string()
            } else {
                "plan".to_string()
            },
        )
    } else {
        let Some(f) = &flight else {
            bail!("give a flight (to cut from its picks.json) or a plan")
        };
        let pf = cut::picks::Picks::path(f);
        if !pf.is_file() {
            bail!(
                "{} has no picks.json yet; call pick_shots first",
                f.display()
            );
        }
        let picks = cut::picks::Picks::load(&pf)?;
        let pr = cut::plan::preset(preset_name, flag(a, "four_k"))?;
        let title = (!cfg.brand.name.trim().is_empty()).then(|| cfg.brand.name.clone());
        let end = (!cfg.brand.url.trim().is_empty()).then(|| cfg.brand.url.clone());
        let mut pl = cut::picks::plan_from_picks(&picks, f, pr, title.as_deref(), end.as_deref())?;
        pl.lut = true;
        (pl, preset_name.to_string())
    };
    // Every file the plan reads must be inside the allowed folders.
    for c in plan.clips.iter_mut() {
        c.src = ctx.inside(&cfg, &c.src.display().to_string(), flight.as_deref())?;
        if !c.src.is_file() {
            bail!("clip {} does not exist", c.src.display());
        }
    }
    if let Some(au) = plan.audio.as_mut() {
        au.src = ctx.inside(&cfg, &au.src.display().to_string(), flight.as_deref())?;
    }
    if a.get("plan").is_some()
        && let Some(n) = str_arg(a, "preset")
    {
        cut::plan::apply_preset(&mut plan, cut::plan::preset(n, flag(a, "four_k"))?);
    }
    let out = match str_arg(a, "out") {
        Some(o) => ctx.inside(&cfg, o, flight.as_deref())?,
        None => {
            let base = flight.clone().unwrap_or_else(|| cfg.destination.clone());
            ctx.inside(
                &cfg,
                &base
                    .join("Cuts")
                    .join(format!("{label}_{}.mp4", stamp()))
                    .display()
                    .to_string(),
                None,
            )?
        }
    };
    if !out
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        bail!("the output must be an .mp4 file");
    }
    if out.exists() {
        bail!("{} already exists; choose another `out`", out.display());
    }
    let secs = cut::plan::total_secs(&plan);
    let desc = format!(
        "{} clip(s), about {secs:.0} s, {}x{} at {} fps, preset {}",
        plan.clips.len(),
        plan.width,
        plan.height,
        plan.fps,
        plan.preset
    );
    if !flag(a, "confirm") {
        return Ok(vec![text(format!(
            "Would render {desc} to {}. Nothing was rendered. Call again with confirm: true to render it (it takes a while).",
            out.display()
        ))]);
    }
    let tools = cut::Tools::find()?;
    let lut = (!cfg.dlogm_lut.is_empty())
        .then(|| PathBuf::from(&cfg.dlogm_lut))
        .filter(|p| p.is_file());
    let r = p.working("Rendering", || {
        cut::render(plan, &out, lut.as_deref(), None, true, &tools)
    })?;
    let mut t = format!("Rendered {desc}\n{}", cut::summary(&r));
    for n in &r.notes {
        t += &format!("\nnote: {n}");
    }
    Ok(vec![text(t)])
}

// ---------- picks ----------

fn pick_shots(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let mode = str_arg(a, "mode").unwrap_or("auto");
    let confirm = flag(a, "confirm");
    let picks_file = ai::pick::picks_path(&env.dir);
    if picks_file.is_file() && !flag(a, "overwrite") && (mode == "heuristic" || confirm) {
        bail!(
            "{} already exists; pass overwrite: true to replace it",
            picks_file.display()
        );
    }
    let idx = p.working("Indexing shots", || ai::cmd::load_or_build_index(&env))?;
    let heuristic = |why: &str| -> Result<Vec<Value>> {
        if picks_file.is_file() && !flag(a, "overwrite") {
            bail!(
                "{} already exists; pass overwrite: true to replace it",
                picks_file.display()
            );
        }
        let f = ai::pick::heuristic_for_secs(
            &idx,
            &ai::pick::flight_name(&env.dir),
            crate::ai::pick::FILL_SECS,
        );
        let path = ai::pick::write(&env.dir, &f)?;
        let body = std::fs::read_to_string(&path)?;
        Ok(vec![text(format!(
            "{why}Wrote {} ({} shots, {} stills, by score, no AI):\n{body}",
            path.display(),
            f.picks.len(),
            f.stills.len()
        ))])
    };
    if mode == "heuristic" {
        return heuristic("");
    }
    let client = match ai::cmd::client_if_enabled(&cfg) {
        Ok(c) => c,
        Err(why) if mode == "ai" => bail!("cannot use the AI: {why}"),
        Err(why) => return heuristic(&format!("Not using AI ({why}). ")),
    };
    if picks_file.is_file() && !flag(a, "overwrite") {
        bail!(
            "{} already exists; pass overwrite: true to replace it",
            picks_file.display()
        );
    }
    let home = state_dir()?;
    let model = ai::resolve_model(&cfg, str_arg(a, "model").unwrap_or("smart"));
    let aim = env.aim();
    let written = p.working("Drawing contact sheets", || {
        see::run(
            &see::Opts {
                target: env.dir.clone(),
                out: None,
                index: env.opts(aim.as_ref(), false),
            },
            &|l| eprintln!("{l}"),
        )
    })?;
    let job = ai::cmd::PickJob {
        flight: &env.dir,
        idx: &idx,
        sheets: ai::cmd::sheet_labels(&written),
        cfg: &cfg,
        home: &home,
        taste: std::fs::read_to_string(ai::cmd::taste_path(&home)).ok(),
    };
    let lines = RefCell::new(Vec::<String>::new());
    let say = |l: &str| lines.borrow_mut().push(l.to_string());
    let r = p.working("Asking the model", || {
        ai::cmd::pick_ai(&job, &client, &model, !confirm, false, &say)
    })?;
    let log = lines.borrow().join("\n");
    match r {
        None => Ok(vec![text(format!(
            "{log}\nNothing was sent and nothing was spent. Call again with confirm: true to send this request to {model} (or mode: heuristic for a free pick)."
        ))]),
        Some((path, f)) => {
            let body = std::fs::read_to_string(&path)?;
            Ok(vec![text(format!(
                "{log}\nWrote {} ({} shots, {} stills, with {model}):\n{body}",
                path.display(),
                f.picks.len(),
                f.stills.len()
            ))])
        }
    }
}

// ---------- share ----------

fn share_set(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let flight = str_arg(a, "flight")
        .map(|f| ctx.flight(&cfg, f))
        .transpose()?;
    let mut targets = Vec::new();
    for t in strings(a, "targets") {
        targets.push(ctx.inside(&cfg, &t, flight.as_deref())?);
    }
    if targets.is_empty() {
        match &flight {
            Some(f) => targets.push(f.clone()),
            None => bail!("give a flight, or the pictures to share in targets"),
        }
    }
    let inp = share::resolve_inputs(&targets)?;
    let clips = flag(a, "clips");
    let detector = share::default_detector();
    let env = share::env_for_machine(detector.as_ref());
    let would = format!(
        "{} picture(s){} from {}",
        inp.stills.len(),
        if clips {
            format!(" and {} clip(s)", inp.videos.len())
        } else {
            String::new()
        },
        inp.flight.display()
    );
    if !flag(a, "confirm") {
        return Ok(vec![text(format!(
            "Would make the public-safe set from {would} in {}/Share/{}: 1600 and 2400 px JPEGs with all camera metadata removed, a manifest and CREDIT.txt. Pictures with people, faces or plates are marked needs_review. Nothing was written. Call again with confirm: true to write it.",
            inp.flight.display(),
            env.date
        ))]);
    }
    let o = share::Opts {
        clips,
        ..share::Opts::new(targets)
    };
    let notes = RefCell::new(Vec::<String>::new());
    let r = p.working("Making the share set", || {
        share::run(&o, &env, &|l| notes.borrow_mut().push(l.to_string()))
    })?;
    let m = &r.manifest;
    let mut t = format!(
        "Wrote the set for {would} to {}\n{} approved, {} need review (people and plate check: {})\n",
        r.out_dir.display(),
        m.auto_approved.len(),
        m.needs_review.len(),
        m.detector
    );
    for f in &m.needs_review {
        t += &format!("needs_review: {f}\n");
    }
    for n in notes.borrow().iter() {
        t += &format!("note: {n}\n");
    }
    t += "GPS position removed from every picture. Look at the needs_review ones before posting.";
    Ok(vec![text(t)])
}

// ---------- missions and firmware ----------

fn plan_mission(ctx: &Ctx, a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let raw = str_arg(a, "parcel").unwrap_or_default();
    let lower = raw.to_ascii_lowercase();
    let is_file = raw.contains('/')
        || raw.contains('\\')
        || [".kml", ".kmz", ".geojson", ".json"]
            .iter()
            .any(|e| lower.ends_with(e));
    let parcel = if is_file {
        let p = ctx.inside(&cfg, raw, None)?;
        if !p.is_file() {
            bail!("{raw} is not a file");
        }
        p.display().to_string()
    } else {
        raw.to_string()
    };
    let kind = str_arg(a, "kind").unwrap_or_default();
    let slug: String = raw
        .chars()
        .rev()
        .take(24)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let png = state_dir()?
        .join("mcp-previews")
        .join(format!("mission-{kind}-{slug}.png"));
    let r = mission::dry_run(
        &cfg,
        &parcel,
        kind,
        a.get("alt_ft").and_then(Value::as_f64),
        a.get("speed_mph").and_then(Value::as_f64),
        &png,
    )?;
    Ok(vec![text(r.summary), image_content(&r.png)?])
}

fn firmware_status(ctx: &Ctx, a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let refresh = flag(a, "refresh");
    Ok(vec![text(firmware::command_with(&cfg, refresh, refresh))])
}

fn morning_drafts(ctx: &Ctx, _a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let root = cfg.drafts_root();
    let state = state_dir()
        .map(|h| crate::nightly::State::load(&h))
        .unwrap_or_default();
    let state_json = json!({"last_success": state.last_success, "flights": state.flights.iter().map(|(k, f)| json!({"flight": k, "status": f.status, "at": f.at, "attempts": f.attempts, "error": f.error})).collect::<Vec<_>>()});
    let Some((dir, review)) = crate::nightly::review::latest(&root) else {
        return Ok(vec![text(serde_json::to_string_pretty(
            &json!({"drafts_folder": root.display().to_string(), "review": null, "note": "no morning review yet (run `dji-offload nightly`)", "nightly": state_json}),
        )?)]);
    };
    let at = |rel: &str| dir.join(rel).display().to_string();
    let flights: Vec<Value> = review
        .flights
        .iter()
        .map(|f| {
            json!({
                "flight": f.name, "source": f.source, "ai_cost_usd": f.ai_cost_usd,
                "overview": f.overview.as_deref().map(at),
                "drafts": f.drafts.iter().map(|d| json!({"preset": d.preset, "file": at(&d.file), "secs": d.secs, "picks": d.picks})).collect::<Vec<_>>(),
                "stills": f.stills.iter().map(|s| json!({"file": at(&s.file), "clip": s.clip, "t": s.t, "reason": s.reason})).collect::<Vec<_>>(),
                "captions": f.captions, "notes": f.notes,
            })
        })
        .collect();
    Ok(vec![text(serde_json::to_string_pretty(
        &json!({"drafts_folder": root.display().to_string(), "date": review.date, "generated": review.generated, "flights": flights, "nightly": state_json}),
    )?)])
}
