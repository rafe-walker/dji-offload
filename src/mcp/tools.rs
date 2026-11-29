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
        std::iter::once(cfg.destination.clone()).chain(std::iter::once(cfg.drafts_root())).chain(self.extra_roots.iter().cloned()).filter_map(|p| p.canonicalize().ok()).collect()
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
        let abs = if p.is_absolute() { p.to_path_buf() } else { base.unwrap_or(&cfg.destination).join(p) };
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
        let mut canon = existing.canonicalize().with_context(|| format!("resolving {raw}"))?;
        for t in tail.into_iter().rev() {
            canon.push(t);
        }
        let roots = self.roots(cfg);
        if !roots.iter().any(|r| canon.starts_with(r)) {
            bail!("{raw} is outside the allowed folders (the destination {}{})", cfg.destination.display(), if self.extra_roots.is_empty() { "" } else { " and the --root folders" });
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
        let found: Vec<_> = scan_flights(cfg).into_iter().filter(|(_, n, _)| n == arg).collect();
        match found.len() {
            0 => bail!("no flight named {arg} under {}; call list_flights", cfg.destination.display()),
            1 => Ok(found.into_iter().next().map(|f| f.2).unwrap_or_default()),
            _ => bail!("{arg} exists on several dates ({}); pass the date too, like {}/{arg}", found.iter().map(|f| f.0.to_string()).collect::<Vec<_>>().join(", "), found[0].0),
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

fn clip_prop(extra: &str) -> Value {
    json!({"type": "string", "description": format!("A clip: its file name or stem (DJI_20261128154130_0005_D), its 4-digit number (0005), or a shot id from find_shots (0005-03).{extra}")})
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
            description: "Cut a flight's clips into shots from the telemetry (orbit, reveal, pull-back, top-down, pan, hover, transit, climb, descend, take-off, landing) and return the shot table as text. Saved in the flight's .dji-offload/shots.json; reused unless the clips changed or rebuild is true (the reply says when the saved index was reused).",
            props: || json!({"flight": flight_prop(), "rebuild": {"type": "boolean", "description": "Index again even if the saved index is current."}, "no_frames": {"type": "boolean", "description": "Do not read video frames (no sharpness numbers; faster). Only applies when indexing: a saved index is reused as it is unless rebuild is true."}}),
            required: &["flight"],
            read_only: false,
            run: index_flight,
        },
        Tool {
            name: "find_shots",
            title: "Find shots",
            description: "Search a flight's shots. `query` takes plain words (\"smoothest backlit reveal toward the house after 4pm\", \"slow orbit longer than 4 s\"); the other fields are the same filters as the `find` command. Indexes the flight first if needed. Returns a table, best first, with each shot's clip; when nothing matches it says which condition no shot meets.",
            props: || {
                json!({
                    "flight": flight_prop(),
                    "query": {"type": "string", "description": "What to look for, in plain words: moves, light (golden hour, daylight), backlit/side-lit/front-lit, smooth/smoothest, slow/fast, house/target, parcel, after 4pm, before 10:30, longer than 4 s, shorter than 10 s."},
                    "moves": {"type": "array", "items": {"type": "string"}, "description": "orbit, reveal, pull-back, top-down, pan, hover, transit, climb, descend, takeoff, landing."},
                    "speed": {"type": "array", "items": {"type": "string", "enum": ["slow", "steady", "fast"]}, "description": "Average speed: slow (under about 7 mph), steady, fast (over about 20 mph)."},
                    "max_secs": {"type": "number", "exclusiveMinimum": 0, "description": "Shorter than this many seconds."},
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
            props: || json!({"flight": flight_prop(), "clip": clip_prop(" Omit for the flight overview."), "no_frames": {"type": "boolean", "description": "Telemetry strips only; no video frames."}}),
            required: &["flight"],
            read_only: false,
            run: see_tool,
        },
        Tool {
            name: "grab_still",
            title: "Grab a still",
            description: "Export one full-quality frame from a clip as a JPEG with GPS, time and heading written in, into the flight's Stills folder. Never replaces an existing still: a second grab of the same moment gets a -2, -3... name. Returns its path and the picture. Needs ffmpeg.",
            props: || json!({"flight": flight_prop(), "clip": clip_prop(""), "time": {"type": ["string", "number"], "description": "Seconds (12.4) or M:SS (1:03) into the clip (not into the shot). Needed unless clip is a shot id; then the middle of that shot is used."}}),
            required: &["flight", "clip"],
            read_only: false,
            run: grab_still,
        },
        Tool {
            name: "render_cut",
            title: "Render a video cut",
            description: "Render a video with ffmpeg from a plan (an edit list object, see the plan.json format) or from a flight's picks.json with a preset (gbp30, yt60, vertical15). Costs minutes of CPU, so it needs confirm: true; without it, it runs the same checks as a real render and returns the clips with the in/out times it would use (and which picks were dropped to fit the preset). Output stays inside the flight folder unless `out` says otherwise (still inside the allowed folders).",
            props: || {
                json!({
                    "flight": {"type": "string", "description": "The flight whose picks.json to use (not needed with a plan that has full paths)."},
                    "preset": {"type": "string", "enum": ["gbp30", "yt60", "vertical15"], "description": "With picks: the shape of the video (default gbp30). With a plan: replaces the plan's size and frame rate."},
                    "plan": {
                        "type": "object",
                        "description": "An edit list: {version: 1, preset, width, height, fps, lut: bool, title, end_card, clips: [{src, in, out, speed (default 1, 0.25-8), xfade (default 0.5, 0-3), crop}], audio: {src, start, gain_db, fade_out} or null}. width, height and fps may be left out when preset is gbp30, yt60 or vertical15. title and end_card are each null or a card object {\"text\": \"1 to 80 characters\", \"secs\": 0.5 to 10}, for example {\"text\": \"Example Aerials\", \"secs\": 2}. crop (vertical sizes only) is null or {x_start, x_end} between 0 and 1. in and out are seconds into the clip; in must be less than out and out no later than the clip's end. Clip sources must be inside the allowed folders."
                    },
                    "four_k": {"type": "boolean", "description": "With yt60: 3840x2160. Ignored (and said so) with other presets."},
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
            description: "Choose shots, stills and captions for a flight and write .dji-offload/picks.json (returned). mode `heuristic` picks by score and costs nothing; `ai` asks a Claude model (costs money: needs confirm: true, otherwise returns the request size and estimated cost); `auto` (default) uses the AI when the ai setting and an API key allow it, else the heuristic. An existing picks.json is only replaced with overwrite: true (the free cost estimate works without it). Read the current picks with get_picks.",
            props: || {
                json!({
                    "flight": flight_prop(),
                    "mode": {"type": "string", "enum": ["auto", "heuristic", "ai"]},
                    "model": {"type": "string", "description": "fast, smart, haiku, sonnet, opus or a Claude model id starting with claude- (default smart). Anything else is refused."},
                    "overwrite": {"type": "boolean", "description": "Replace an existing picks.json."},
                    "confirm": {"type": "boolean", "description": "true to send the request to the model and spend the money."},
                })
            },
            required: &["flight"],
            read_only: false,
            run: pick_shots,
        },
        Tool {
            name: "get_picks",
            title: "Read a flight's picks",
            description: "Read-only: the flight's current .dji-offload/picks.json (the shots, stills and captions that render_cut and the morning drafts use), with a short summary of who picked them. Says so when there are no picks yet.",
            props: || json!({"flight": flight_prop()}),
            required: &["flight"],
            read_only: true,
            run: get_picks,
        },
        Tool {
            name: "share_set",
            title: "Make a public-safe picture set",
            description: "Make the free set for the website and social posts: 1600 and 2400 px JPEGs with all camera metadata removed, optional short clips, a manifest and CREDIT.txt in <flight>/Share/<date>/. Pictures with people, faces or plates are marked needs_review. Writes files, so it needs confirm: true; without it, lists the files it would use. Having no picture to share is an error.",
            props: || {
                json!({
                    "flight": {"type": "string", "description": "A flight; used for relative targets and, with no targets, shares every JPEG in the flight folder (the camera's photos) and in its Stills folder."},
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
            description: "Read-only: the newest morning review made by the overnight `nightly` job (per flight: overview picture, draft videos, stills, how the shots were picked, captions, notes) with the full paths of the files and each draft's length, plus the overnight job's state (newest success, per-flight ok/error). Checked against what is on disk now: missing files, drafts or stills made after the review, and a picks.json that changed since are listed under `stale`. Use see or grab_still to look closer; render_cut to make more.",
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
        return Err(format!("`{name}` must be one of {}", e.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
    }
    if let Some(x) = v.as_f64() {
        if spec.get("minimum").and_then(Value::as_f64).is_some_and(|m| x < m) {
            return Err(format!("`{name}` is below the minimum {}", spec["minimum"]));
        }
        if spec.get("maximum").and_then(Value::as_f64).is_some_and(|m| x > m) {
            return Err(format!("`{name}` is above the maximum {}", spec["maximum"]));
        }
        if spec.get("exclusiveMinimum").and_then(Value::as_f64).is_some_and(|m| x <= m) {
            return Err(format!("`{name}` must be greater than {}", spec["exclusiveMinimum"]));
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
    for r in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if !given.contains_key(r) {
            return Err(format!("missing required argument `{r}`"));
        }
    }
    for (k, v) in given {
        match props.get(k) {
            None => return Err(format!("unknown argument `{k}` (this tool takes: {})", props.keys().cloned().collect::<Vec<_>>().join(", "))),
            Some(spec) => check_value(k, spec, v)?,
        }
    }
    Ok(())
}

fn text(s: impl Into<String>) -> Value {
    json!({"type": "text", "text": s.into()})
}

fn str_arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

fn flag(a: &Value, k: &str) -> bool {
    a.get(k).and_then(Value::as_bool).unwrap_or(false)
}

fn strings(a: &Value, k: &str) -> Vec<String> {
    a.get(k).and_then(Value::as_array).map(|v| v.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default()
}

// ---------- images ----------

/// Longest edge and byte size of a picture sent back to the model.
const IMAGE_MAX_EDGE: u32 = 1568;
const IMAGE_MAX_BYTES: usize = 900_000;

/// The picture as a JPEG no bigger than the caps (scaled and recompressed as needed).
pub fn capped_jpeg(path: &Path) -> Result<Vec<u8>> {
    let img = image::open(path).with_context(|| format!("{} is not a picture", path.display()))?.to_rgb8();
    let (w, h) = (img.width(), img.height());
    let mut scale = (IMAGE_MAX_EDGE as f64 / w.max(h) as f64).min(1.0);
    let mut quality = 82u8;
    loop {
        let (nw, nh) = (((w as f64 * scale).round() as u32).max(1), ((h as f64 * scale).round() as u32).max(1));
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
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(B64[(n >> 18) as usize & 63] as char);
        s.push(B64[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { B64[n as usize & 63] as char } else { '=' });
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
    let Ok(days) = std::fs::read_dir(&cfg.destination) else { return v };
    for day in days.flatten() {
        let Some(date) = day.file_name().to_string_lossy().parse::<NaiveDate>().ok() else { continue };
        if !day.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for f in std::fs::read_dir(day.path()).into_iter().flatten().flatten() {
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
            !n.starts_with('.') && (n.ends_with(".jpg") || n.ends_with(".jpeg") || n.ends_with(".dng")) && e.path().is_file()
        })
        .count()
}

fn list_flights(ctx: &Ctx, a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
    let known = state_dir().ok().and_then(|d| ledger::Ledger::open(&d.join("ledger.db")).ok()).and_then(|l| l.all_flights().ok()).unwrap_or_default();
    let flights: Vec<Value> = scan_flights(&cfg)
        .into_iter()
        .take(limit)
        .map(|(date, name, path)| {
            let parcel = known
                .iter()
                .find(|(f, _)| f.date == date && f.folder.as_deref() == Some(name.as_str()))
                .and_then(|(_, place)| place.main().map(|p| json!({"apn": p.apn, "address": p.situs, "acres": p.acres})));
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
        return Ok(vec![text(format!("No flights found under {}.", cfg.destination.display()))]);
    }
    Ok(vec![text(serde_json::to_string_pretty(&json!({"destination": cfg.destination.display().to_string(), "flights": flights}))?)])
}

// ---------- shots ----------

/// The flight's shot index: the saved one when it is current (and `rebuild`
/// is false), else a new one. The flag says whether the saved one was reused.
fn ensure_index(env: &crate::ShotEnv, rebuild: bool, no_frames: bool) -> Result<(shots::ShotIndex, bool)> {
    let clips = grab::find_clips(&env.dir);
    if clips.is_empty() {
        bail!("no video clips in {}", env.dir.display());
    }
    if !rebuild && let Some(i) = shots::ShotIndex::load(&env.dir).filter(|i| i.is_current(&clips)) {
        return Ok((i, true));
    }
    env.notes();
    let aim = env.aim();
    let i = shots::index_flight(&env.dir, &env.opts(aim.as_ref(), no_frames), &|n| eprintln!("  {n}"));
    i.save(&env.dir)?;
    Ok((i, false))
}

fn index_flight(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let no_frames = flag(a, "no_frames");
    let (idx, reused) = p.working("Indexing shots", || ensure_index(&env, flag(a, "rebuild"), no_frames))?;
    let mut t = shots::summary(&idx);
    t.push('\n');
    t += &shots::table(&idx.shots().collect::<Vec<_>>());
    let path = shots::ShotIndex::path(&env.dir);
    if reused {
        t += &format!("Reused the saved index from {} ({}); the clips have not changed. Pass rebuild: true to index again.\n", idx.generated, path.display());
        let has_sharp = idx.shots().any(|s| s.sharpness.is_some());
        if no_frames && has_sharp {
            t += "Note: no_frames was not applied: the saved index already has sharpness numbers from the video frames. Pass rebuild: true with no_frames: true to index without frames.\n";
        } else if !no_frames && !has_sharp {
            t += "Note: the saved index has no sharpness numbers (it was made without video frames). Pass rebuild: true to read the frames.\n";
        }
    } else {
        t += &format!("Saved {}{}\n", path.display(), if no_frames { " (no video frames read, so no sharpness numbers)" } else { "" });
    }
    Ok(vec![text(t)])
}

/// A clip from a file name or stem, a 4-digit clip number (`0005`) or a shot
/// id from the shot index (`0005-03`). With a shot id the shot comes back too.
fn clip_arg(dir: &Path, raw: &str) -> Result<(PathBuf, Option<shots::Shot>)> {
    let raw = raw.trim();
    if let Ok(p) = cut::picks::resolve_clip(dir, raw) {
        return Ok((p, None));
    }
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    let (no, shot_part) = match raw.split_once('-') {
        Some((n, s)) if n.len() == 4 && digits(n) && digits(s) => (n, Some(s)),
        None if raw.len() == 4 && digits(raw) => (raw, None),
        _ => bail!(
            "no clip called {raw} in {}. Give a clip file name or stem, a clip number like 0005, or a shot id like 0005-03 from find_shots",
            dir.display()
        ),
    };
    let clips = grab::find_clips(dir);
    let by_no: Vec<&PathBuf> = clips.iter().filter(|p| grab::clip_no(p) == no).collect();
    let clip = match by_no.as_slice() {
        [one] => (*one).clone(),
        [] => bail!("no clip number {no} in {} (clips: {})", dir.display(), clips.iter().map(|p| grab::clip_no(p)).collect::<Vec<_>>().join(", ")),
        many => bail!("several clips are number {no} ({}); give the file name", many.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy()).collect::<Vec<_>>().join(", ")),
    };
    if shot_part.is_none() {
        return Ok((clip, None));
    }
    let name = clip.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let idx = shots::ShotIndex::load(dir).with_context(|| format!("{raw} looks like a shot id, but the flight has no shot index yet; call index_flight first (or give the clip number {no})"))?;
    let shot = idx.shots().find(|s| s.id == raw && s.clip == name).cloned().with_context(|| format!("no shot {raw} in the saved index; call find_shots or index_flight to see the shot ids"))?;
    Ok((clip, Some(shot)))
}

fn find_shots(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    use shots::find::{Filter, Sort, parse_clock, parse_query};
    let mut f = Filter {
        smooth: a.get("smooth").and_then(Value::as_f64),
        target: flag(a, "target"),
        parcel: flag(a, "parcel"),
        min_secs: a.get("min_secs").and_then(Value::as_f64),
        max_secs: a.get("max_secs").and_then(Value::as_f64),
        top: Some(a.get("top").and_then(Value::as_u64).unwrap_or(20) as usize),
        ..Default::default()
    };
    for m in strings(a, "moves") {
        let mv = shots::Move::parse_or_list(&m)?;
        f.include_ground |= mv.is_ground();
        f.moves.push(mv);
    }
    for s in strings(a, "speed") {
        // the schema's enum already limited these to the three words
        for w in ["slow", "steady", "fast"] {
            if s == w && !f.speeds.contains(&w) {
                f.speeds.push(w);
            }
        }
    }
    for l in strings(a, "light") {
        f.light.push(shots::sun::Light::parse(&l).with_context(|| format!("unknown light `{l}`; use golden, blue, daylight, harsh or night"))?);
    }
    for l in strings(a, "lit") {
        f.lit.push(shots::sun::Lit::parse(&l).with_context(|| format!("unknown sun direction `{l}`; use backlit, side-lit or front-lit"))?);
    }
    let clock = |s: &str| parse_clock(s).with_context(|| format!("`{s}` is not a time of day; use 4pm or 16:30"));
    f.after = str_arg(a, "after").map(clock).transpose()?;
    f.before = str_arg(a, "before").map(clock).transpose()?;
    if let Some(s) = str_arg(a, "sort") {
        f.sort = Sort::parse(s)?;
    }
    parse_query(str_arg(a, "query").unwrap_or(""), &mut f)?;
    f.check()?;
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let (idx, _) = p.working("Indexing shots", || ensure_index(&env, flag(a, "rebuild"), false))?;
    let hits = f.apply(idx.shots());
    if hits.is_empty() {
        return Ok(vec![text(format!("No shots match: {}\n{}", f.explain_empty(idx.shots()), shots::summary(&idx)))]);
    }
    let mut t = shots::table_with_clip(&hits);
    t += &format!("Look closer with see or grab_still (flight {}, clip {}, the shot id or the clip number).\n", env.dir.file_name().unwrap_or_default().to_string_lossy(), hits[0].id);
    Ok(vec![text(t)])
}

fn see_tool(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let (target, shot) = match str_arg(a, "clip") {
        Some(c) => clip_arg(&env.dir, c)?,
        None => (env.dir.clone(), None),
    };
    let aim = env.aim();
    let o = see::Opts { target: target.clone(), out: None, index: env.opts(aim.as_ref(), flag(a, "no_frames")) };
    let written = p.working("Drawing the contact sheet", || see::run(&o, &|l| eprintln!("{l}")))?;
    let shown = if target.is_file() {
        written.first()
    } else {
        written.iter().find(|w| w.file_name().is_some_and(|n| n == "flight.see.jpg")).or(written.first())
    };
    let Some(shown) = shown else { bail!("nothing was drawn") };
    let img = image_content(shown)?;
    let mut t = shown.display().to_string();
    if let Some(s) = &shot {
        t += &format!("\nShot {} ({}) runs {} to {} in this clip.", s.id, s.kind.label(), shots::clock(s.start_s), shots::clock(s.end_s));
    }
    let others = written.len().saturating_sub(1);
    if others > 0 {
        t += &format!("\nAlso saved {others} other picture(s) (one contact sheet per clip) in {}.", see::see_dir(&env.dir).display());
    }
    Ok(vec![text(t), img])
}

/// `<dir>/<name>`, or `<stem>-2.jpg`, `-3`... when that is taken.
pub fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| dir.join(format!("{stem}-{n}{ext}"))).find(|c| !c.exists()).unwrap_or(first)
}

fn grab_still(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let (clip, shot) = clip_arg(&dir, str_arg(a, "clip").unwrap_or_default())?;
    let secs = match a.get("time") {
        Some(Value::String(s)) => stills::parse_time(s)?,
        Some(Value::Number(n)) => n.as_f64().context("`time` must be seconds or M:SS")?,
        Some(_) => bail!("`time` must be seconds or M:SS"),
        None => match &shot {
            Some(s) => ((s.start_s + s.end_s) / 2.0 * 10.0).round() / 10.0,
            None => bail!("give `time` (seconds or M:SS into the clip), or a shot id like 0005-03 as the clip to take the middle of that shot"),
        },
    };
    if secs < 0.0 {
        bail!("`time` cannot be negative");
    }
    let name = clip.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let len = crate::video::probe(&clip).secs.or_else(|| shots::ShotIndex::load(&dir).and_then(|i| i.clips.iter().find(|c| c.clip == name).map(|c| c.secs)));
    if let Some(len) = len
        && secs > len + 0.1
    {
        bail!("{secs} s is past the end of the clip ({len:.1} s long); pick a time from 0 to {len:.1}");
    }
    // Export into a scratch folder, then move to a name that is not taken, so
    // an earlier still of the same moment is never replaced.
    let stills_dir = dir.join("Stills");
    let scratch = dir.join(".dji-offload").join(format!("grab-{}-{}", std::process::id(), chrono::Utc::now().timestamp_millis()));
    let o = stills::Opts { clip: clip.clone(), at: vec![format!("{secs}")], out: Some(scratch.clone()), lut: None };
    let notes = RefCell::new(String::new());
    let res = p.working("Exporting the frame", || stills::run_with(&o, &cfg, &mut |_, extra| notes.borrow_mut().push_str(extra)));
    let moved = res.and_then(|written| {
        let tmp = written.first().context("no still was written")?;
        std::fs::create_dir_all(&stills_dir)?;
        let fname = tmp.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let dest = free_name(&stills_dir, &fname);
        std::fs::rename(tmp, &dest).with_context(|| format!("moving the still to {}", dest.display()))?;
        Ok((dest, fname))
    });
    let _ = std::fs::remove_dir_all(&scratch);
    let (path, fname) = moved?;
    let mut t = format!("{}{}", path.display(), notes.borrow());
    if path.file_name().is_some_and(|n| n.to_string_lossy() != fname) {
        t += &format!("\n{fname} already existed, so this one was saved under a new name; nothing was replaced.");
    }
    if let Some(s) = &shot {
        t += &format!("\nFrom shot {} ({}) at {secs:.1} s into the clip.", s.id, s.kind.label());
    }
    Ok(vec![text(t), image_content(&path)?])
}

// ---------- cuts ----------

fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

/// A media file's length and size for checking a plan: the MP4 header first
/// (no ffmpeg needed), then ffprobe.
fn probe_media(p: &Path) -> Result<cut::plan::Probe> {
    if !p.is_file() {
        bail!("file not found: {}", p.display());
    }
    let m = crate::video::probe(p);
    if let Some(duration) = m.secs {
        return Ok(cut::plan::Probe { duration, width: m.width, height: m.height });
    }
    let ff = stills::find_tool("ffprobe").with_context(|| format!("cannot read the length of {} (install ffmpeg, which brings ffprobe)", p.display()))?;
    cut::probe_file(&ff, p)
}

/// A plan object as sent: width, height and fps may be left out when the
/// preset (in the plan or as the `preset` argument) says them; version defaults to 1.
fn plan_from_value(pv: &Value, preset_arg: Option<&str>, four_k: bool) -> Result<cut::plan::Plan> {
    let mut pv = pv.clone();
    if let Some(o) = pv.as_object_mut() {
        o.entry("version").or_insert(json!(cut::plan::PLAN_VERSION));
        let name = preset_arg.map(String::from).or_else(|| o.get("preset").and_then(Value::as_str).map(String::from));
        if let Some(pr) = name.as_deref().and_then(|n| cut::plan::preset(n, four_k).ok()) {
            o.entry("preset").or_insert(json!(pr.name));
            o.entry("width").or_insert(json!(pr.width));
            o.entry("height").or_insert(json!(pr.height));
            o.entry("fps").or_insert(json!(pr.fps));
        }
    }
    serde_json::from_value(pv).map_err(|e| {
        anyhow::anyhow!(
            "the plan is not a valid edit list: {e}. Shape: {{version: 1, preset, width, height, fps, title: null or {{\"text\": \"...\", \"secs\": 2}}, end_card: same, clips: [{{src, in, out}}]}}; width, height and fps may be left out with preset gbp30, yt60 or vertical15"
        )
    })
}

fn render_cut(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let flight = str_arg(a, "flight").map(|f| ctx.flight(&cfg, f)).transpose()?;
    let preset_name = str_arg(a, "preset").unwrap_or("gbp30");
    let mut notes: Vec<String> = Vec::new();
    if flag(a, "four_k") && !preset_name.eq_ignore_ascii_case("yt60") && !a.get("plan").and_then(|v| v.get("preset")).and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("yt60")) {
        notes.push("four_k only applies to yt60; ignored".into());
    }
    // With picks: the picks the plan left out, in words.
    let mut dropped: Vec<String> = Vec::new();
    let (mut plan, label) = if let Some(pv) = a.get("plan") {
        let plan = plan_from_value(pv, str_arg(a, "preset"), flag(a, "four_k"))?;
        (plan, if flight.is_some() && str_arg(a, "preset").is_some() { preset_name.to_string() } else { "plan".to_string() })
    } else {
        let Some(f) = &flight else { bail!("give a flight (to cut from its picks.json) or a plan") };
        let pf = cut::picks::Picks::path(f);
        if !pf.is_file() {
            bail!("{} has no picks.json yet; call pick_shots first", f.display());
        }
        let picks = cut::picks::Picks::load(&pf)?;
        let pr = cut::plan::preset(preset_name, flag(a, "four_k"))?;
        let title = (!cfg.brand.name.trim().is_empty()).then(|| cfg.brand.name.clone());
        let end = (!cfg.brand.url.trim().is_empty()).then(|| cfg.brand.url.clone());
        let mut pl = cut::picks::plan_from_picks(&picks, f, pr, title.as_deref(), end.as_deref())?;
        pl.lut = true;
        // A pick is kept when a plan clip is cut from the same clip around it
        // (the filler may have stretched its in and out).
        for pk in &picks.picks {
            let kept = pl.clips.iter().any(|c| {
                let same = cut::picks::resolve_clip(f, &pk.clip).is_ok_and(|src| src == c.src);
                same && c.tin < pk.out && c.out > pk.tin
            });
            if !kept {
                dropped.push(format!("{} ({}, {:.1}-{:.1} s of {})", pk.shot, pk.role, pk.tin, pk.out, pk.clip));
            }
        }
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
            ctx.inside(&cfg, &base.join("Cuts").join(format!("{label}_{}.mp4", stamp())).display().to_string(), None)?
        }
    };
    if !out.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")) {
        bail!("the output must be an .mp4 file");
    }
    if out.exists() {
        bail!("{} already exists; choose another `out`", out.display());
    }
    if !flag(a, "confirm") {
        // The same checks a real render runs first, so a dry run never says yes to a plan that would fail.
        cut::plan::validate(&plan, &probe_media).map_err(|e| anyhow::anyhow!("the plan has problems:\n  - {}", e.join("\n  - ")))?;
    }
    let mut secs = cut::plan::total_secs(&plan);
    let max = cut::plan::limits_of(&plan).map(|l| l.max_secs);
    let desc = format!("{} clip(s), about {secs:.0} s, {}x{} at {} fps, preset {}", plan.clips.len(), plan.width, plan.height, plan.fps, plan.preset);
    if !flag(a, "confirm") {
        let mut t = format!("Would render {desc} to {}.\n", out.display());
        if let Some(m) = max.filter(|m| secs > m + 0.05) {
            let mut fitted = plan.clone();
            cut::plan::fit_to_max(&mut fitted, m);
            secs = cut::plan::total_secs(&fitted);
            t += &format!("That is longer than the {} limit of {m:.0} s, so every clip is trimmed by the same share to about {secs:.0} s.\n", plan.preset);
            plan = fitted;
        }
        if let Some(c) = &plan.title {
            t += &format!("title card: \"{}\" for {:.1} s\n", c.text, c.secs);
        }
        for (i, c) in plan.clips.iter().enumerate() {
            let speed = if (c.speed - 1.0).abs() > 1e-9 { format!(", speed {}", c.speed) } else { String::new() };
            t += &format!(
                "{}. {}  in {:.1} s  out {:.1} s  ({:.1} s{speed})\n",
                i + 1,
                c.src.file_stem().unwrap_or_default().to_string_lossy(),
                c.tin,
                c.out,
                cut::plan::clip_out_secs(c)
            );
        }
        if let Some(c) = &plan.end_card {
            t += &format!("end card: \"{}\" for {:.1} s\n", c.text, c.secs);
        }
        if !dropped.is_empty() {
            t += &format!("Left out to fit {}: {}\n", plan.preset, dropped.join("; "));
        }
        for n in &notes {
            t += &format!("note: {n}\n");
        }
        t += "The plan passed the render checks. Nothing was rendered. Call again with confirm: true to render it (it takes a while).";
        return Ok(vec![text(t)]);
    }
    let tools = cut::Tools::find()?;
    let lut = (!cfg.dlogm_lut.is_empty()).then(|| PathBuf::from(&cfg.dlogm_lut)).filter(|p| p.is_file());
    let r = p.working("Rendering", || cut::render(plan, &out, lut.as_deref(), None, true, &tools))?;
    let mut t = format!("Rendered {desc}\n{}", cut::summary(&r));
    for n in notes.iter().chain(&r.notes) {
        t += &format!("\nnote: {n}");
    }
    Ok(vec![text(t)])
}

// ---------- picks ----------

fn get_picks(ctx: &Ctx, a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let pf = cut::picks::Picks::path(&dir);
    if !pf.is_file() {
        return Ok(vec![text(format!("{} has no picks yet. Call pick_shots to choose them (mode heuristic is free).", dir.file_name().unwrap_or_default().to_string_lossy()))]);
    }
    let picks = cut::picks::Picks::load(&pf)?;
    let modified = std::fs::metadata(&pf).and_then(|m| m.modified()).ok().map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
    let by = match picks.source.strip_prefix("ai:") {
        Some(m) => format!("by the AI ({m})"),
        None => "by score (heuristic, no AI)".into(),
    };
    let secs: f64 = picks.picks.iter().map(|p| p.out - p.tin).sum();
    let head = format!("{}: {} shots ({secs:.0} s of footage) and {} stills, picked {by}, saved {modified}.", pf.display(), picks.picks.len(), picks.stills.len());
    Ok(vec![text(format!("{head}\n{}", serde_json::to_string_pretty(&picks)?))])
}

fn pick_shots(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    // A bad model name is refused before anything else, never after the user agreed to pay.
    let model = ai::resolve_model_checked(&cfg, str_arg(a, "model").unwrap_or("smart"))?;
    let dir = ctx.flight(&cfg, str_arg(a, "flight").unwrap_or_default())?;
    let env = crate::ShotEnv::new(&cfg, &dir)?;
    let mode = str_arg(a, "mode").unwrap_or("auto");
    let confirm = flag(a, "confirm");
    let picks_file = ai::pick::picks_path(&env.dir);
    if picks_file.is_file() && !flag(a, "overwrite") && (mode == "heuristic" || confirm) {
        bail!("{} already exists; pass overwrite: true to replace it", picks_file.display());
    }
    let idx = p.working("Indexing shots", || ai::cmd::load_or_build_index(&env))?;
    let heuristic = |why: &str| -> Result<Vec<Value>> {
        if picks_file.is_file() && !flag(a, "overwrite") {
            bail!("{} already exists; pass overwrite: true to replace it", picks_file.display());
        }
        let f = ai::pick::heuristic_for_secs(&idx, &ai::pick::flight_name(&env.dir), crate::ai::pick::FILL_SECS);
        let path = ai::pick::write(&env.dir, &f)?;
        let body = std::fs::read_to_string(&path)?;
        Ok(vec![text(format!("{why}Wrote {} ({} shots, {} stills, by score, no AI):\n{body}", path.display(), f.picks.len(), f.stills.len()))])
    };
    if mode == "heuristic" {
        return heuristic("");
    }
    let client = match ai::cmd::client_if_enabled(&cfg) {
        Ok(c) => c,
        Err(why) if mode == "ai" => bail!("cannot use the AI: {why}"),
        Err(why) => return heuristic(&format!("Not using AI ({why}). ")),
    };
    // Without confirm this is only the free cost estimate, which writes nothing.
    let kept = picks_file.is_file() && !flag(a, "overwrite");
    if kept && confirm {
        bail!("{} already exists; pass overwrite: true to replace it", picks_file.display());
    }
    let home = state_dir()?;
    let aim = env.aim();
    let written = p.working("Drawing contact sheets", || see::run(&see::Opts { target: env.dir.clone(), out: None, index: env.opts(aim.as_ref(), false) }, &|l| eprintln!("{l}")))?;
    let job = ai::cmd::PickJob { flight: &env.dir, idx: &idx, sheets: ai::cmd::sheet_labels(&written), cfg: &cfg, home: &home, taste: std::fs::read_to_string(ai::cmd::taste_path(&home)).ok() };
    let lines = RefCell::new(Vec::<String>::new());
    let say = |l: &str| lines.borrow_mut().push(l.to_string());
    let r = p.working("Asking the model", || ai::cmd::pick_ai(&job, &client, &model, !confirm, false, &say))?;
    let log = lines.borrow().join("\n");
    match r {
        None => {
            let over = if kept { format!(" {} already exists, so add overwrite: true as well (get_picks shows what is in it).", picks_file.display()) } else { String::new() };
            Ok(vec![text(format!("{log}\nNothing was sent and nothing was spent. Call again with confirm: true to send this request to {model} (or mode: heuristic for a free pick).{over}"))])
        }
        Some((path, f)) => {
            let body = std::fs::read_to_string(&path)?;
            Ok(vec![text(format!("{log}\nWrote {} ({} shots, {} stills, with {model}):\n{body}", path.display(), f.picks.len(), f.stills.len()))])
        }
    }
}

// ---------- share ----------

fn share_set(ctx: &Ctx, a: &Value, p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let flight = str_arg(a, "flight").map(|f| ctx.flight(&cfg, f)).transpose()?;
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
    if inp.stills.is_empty() && (!clips || inp.videos.is_empty()) {
        if !inp.videos.is_empty() {
            bail!("there are no pictures to share, only clips; pass clips: true to make short clips from them");
        }
        bail!(
            "there are no pictures to share in {}: no JPEGs in the flight folder or its Stills folder. Make some with grab_still first, or name them in targets",
            inp.flight.display()
        );
    }
    let detector = share::default_detector();
    let env = share::env_for_machine(detector.as_ref());
    let would = format!(
        "{} picture(s){} from {}",
        inp.stills.len(),
        if clips { format!(" and {} clip(s)", inp.videos.len()) } else { String::new() },
        inp.flight.display()
    );
    if !flag(a, "confirm") {
        let rel = |p: &PathBuf| p.strip_prefix(&inp.flight).unwrap_or(p).display().to_string();
        let mut t = format!(
            "Would make the public-safe set from {would} in {}/Share/{}: 1600 and 2400 px JPEGs with all camera metadata removed, a manifest and CREDIT.txt. Pictures with people, faces or plates are marked needs_review.\n",
            inp.flight.display(),
            env.date
        );
        for s in &inp.stills {
            let from = if s.parent().is_some_and(|d| d.file_name().is_some_and(|n| n == "Stills")) { "grabbed still" } else { "camera photo" };
            t += &format!("picture: {} ({from})\n", rel(s));
        }
        if clips {
            for v in &inp.videos {
                t += &format!("clip: {}\n", rel(v));
            }
        }
        t += "Nothing was written. Call again with confirm: true to write it.";
        return Ok(vec![text(t)]);
    }
    let o = share::Opts { clips, ..share::Opts::new(targets) };
    let notes = RefCell::new(Vec::<String>::new());
    let r = p.working("Making the share set", || share::run(&o, &env, &|l| notes.borrow_mut().push(l.to_string())))?;
    let m = &r.manifest;
    let mut t = format!("Wrote the set for {would} to {}\n{} approved, {} need review (people and plate check: {})\n", r.out_dir.display(), m.auto_approved.len(), m.needs_review.len(), m.detector);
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
    let is_file = raw.contains('/') || raw.contains('\\') || [".kml", ".kmz", ".geojson", ".json"].iter().any(|e| lower.ends_with(e));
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
    let slug: String = raw.chars().rev().take(24).collect::<Vec<_>>().into_iter().rev().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let png = state_dir()?.join("mcp-previews").join(format!("mission-{kind}-{slug}.png"));
    let r = mission::dry_run(&cfg, &parcel, kind, a.get("alt_ft").and_then(Value::as_f64), a.get("speed_mph").and_then(Value::as_f64), &png)?;
    Ok(vec![text(r.summary), image_content(&r.png)?])
}

fn firmware_status(ctx: &Ctx, a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let refresh = flag(a, "refresh");
    Ok(vec![text(firmware::command_with(&cfg, refresh, refresh))])
}

/// The newest time the overnight job finished a flight or a whole run.
/// Timestamps are `YYYY-MM-DD HH:MM:SS`, so text order is time order.
fn newest_success(state: &crate::nightly::State) -> Option<String> {
    state.flights.values().filter(|f| f.status == "ok" && !f.at.is_empty()).map(|f| f.at.clone()).chain(state.last_success.clone()).max()
}

/// Seconds, to a tenth.
fn tenth(s: f64) -> f64 {
    (s * 10.0).round() / 10.0
}

/// Caption fields with the empty ones spelled out.
fn caption_json(c: &cut::picks::Captions, source: &str) -> Value {
    let none = if source.starts_with("ai:") { "none generated" } else { "none generated (heuristic)" };
    let f = |s: &str| if s.trim().is_empty() { none.to_string() } else { s.to_string() };
    json!({
        "gbp_post": f(&c.gbp_post), "youtube_title": f(&c.youtube_title), "youtube_description": f(&c.youtube_description),
        "x": f(&c.x), "bluesky": f(&c.bluesky), "alt_text": f(&c.alt_text),
    })
}

fn morning_drafts(ctx: &Ctx, _a: &Value, _p: &Progress) -> Result<Vec<Value>> {
    let cfg = ctx.config()?;
    let state = state_dir().map(|h| crate::nightly::State::load(&h)).unwrap_or_default();
    Ok(vec![text(serde_json::to_string_pretty(&drafts_report(&cfg, &state))?)])
}

/// The morning_drafts reply: the newest review, checked against the disk and
/// the flights' picks.json, plus the overnight job's state.
pub fn drafts_report(cfg: &Config, state: &crate::nightly::State) -> Value {
    use crate::nightly::review::FlightReview;
    let root = cfg.drafts_root();
    let state_json = json!({
        "last_success": newest_success(state),
        "last_full_run": state.last_success,
        "flights": state.flights.iter().map(|(k, f)| json!({"flight": k, "status": f.status, "at": f.at, "attempts": f.attempts, "error": f.error})).collect::<Vec<_>>(),
    });
    let Some((dir, review)) = crate::nightly::review::latest(&root) else {
        return json!({"drafts_folder": root.display().to_string(), "review": null, "note": "no morning review yet (run `dji-offload nightly`)", "nightly": state_json});
    };
    let at = |rel: &str| dir.join(rel);
    // The flight folder behind a review entry: the nightly state knows its
    // date; otherwise the name alone when it is unique.
    let flights_on_disk = scan_flights(cfg);
    let flight_of = |f: &FlightReview| -> Option<(String, PathBuf)> {
        let from_state = state.flights.iter().find(|(k, s)| k.rsplit('/').next() == Some(f.name.as_str()) && s.review_date == review.date).map(|(k, _)| k.clone());
        let found: Vec<_> = flights_on_disk.iter().filter(|(d, n, _)| *n == f.name && from_state.as_ref().is_none_or(|k| *k == format!("{d}/{n}"))).collect();
        match found.as_slice() {
            [(d, n, p)] => Some((format!("{d}/{n}"), p.clone())),
            _ => None,
        }
    };
    let mut any_stale = false;
    let flights: Vec<Value> = review
        .flights
        .iter()
        .map(|f| {
            let mut stale: Vec<String> = Vec::new();
            let fdir = dir.join(&f.name);
            let drafts: Vec<Value> = f
                .drafts
                .iter()
                .map(|d| {
                    let p = at(&d.file);
                    let on_disk = p.is_file();
                    if !on_disk {
                        stale.push(format!("{} draft is listed but {} is gone", d.preset, p.display()));
                    }
                    let secs = crate::video::probe(&p).secs.map(tenth).or(d.secs);
                    json!({"preset": d.preset, "file": p.display().to_string(), "secs": secs, "on_disk": on_disk, "picks": d.picks})
                })
                .collect();
            // Drafts and stills in the folder that the review does not list.
            let listed: Vec<PathBuf> = f.drafts.iter().map(|d| at(&d.file)).chain(f.stills.iter().map(|s| at(&s.file))).collect();
            let unlisted = |sub: &Path, ext: &str| -> Vec<PathBuf> {
                let mut v: Vec<PathBuf> = std::fs::read_dir(sub)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                        p.is_file() && n.ends_with(ext) && !n.starts_with('.') && !n.contains(".partial.") && !listed.contains(p)
                    })
                    .collect();
                v.sort();
                v
            };
            let extra_drafts: Vec<Value> = unlisted(&fdir, ".mp4")
                .into_iter()
                .map(|p| {
                    stale.push(format!("{} is on disk but not in the review (made or changed after it was written)", p.display()));
                    json!({"preset": p.file_stem().unwrap_or_default().to_string_lossy(), "file": p.display().to_string(), "secs": crate::video::probe(&p).secs.map(tenth), "on_disk": true, "listed": false})
                })
                .collect();
            let extra_stills: Vec<String> = unlisted(&fdir.join("stills"), ".jpg").into_iter().map(|p| p.display().to_string()).collect();
            if !extra_stills.is_empty() {
                stale.push(format!("{} still(s) on disk are not in the review (see unlisted_stills)", extra_stills.len()));
            }
            for s in &f.stills {
                if !at(&s.file).is_file() {
                    stale.push(format!("still {} is listed but gone", at(&s.file).display()));
                }
            }
            // picks.json may have been redone since the drafts were cut.
            let flight = flight_of(f);
            let mut picks_now = Value::Null;
            if let Some((_, fp)) = &flight
                && let Ok(pk) = cut::picks::Picks::load(&cut::picks::Picks::path(fp))
            {
                let listed_picks = f.drafts.first().map(|d| d.picks.len());
                if pk.source != f.source || listed_picks.is_some_and(|n| n != pk.picks.len()) {
                    stale.push(format!(
                        "picks.json changed since the drafts were cut: it now has {} picks by {} (the drafts used {} by {}). Render again with render_cut, or run `dji-offload nightly --force`",
                        pk.picks.len(),
                        pk.source,
                        listed_picks.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                        f.source
                    ));
                    picks_now = json!({"source": pk.source, "picks": pk.picks.len(), "stills": pk.stills.len(), "captions": caption_json(&pk.captions, &pk.source)});
                }
            }
            any_stale |= !stale.is_empty();
            let mut all_drafts = drafts;
            all_drafts.extend(extra_drafts);
            json!({
                "flight": flight.as_ref().map(|(k, _)| k.clone()).unwrap_or_else(|| f.name.clone()),
                "source": f.source, "ai_cost_usd": f.ai_cost_usd,
                "overview": f.overview.as_deref().map(|o| at(o).display().to_string()),
                "drafts": all_drafts,
                "stills": f.stills.iter().map(|s| json!({"file": at(&s.file).display().to_string(), "clip": s.clip, "t": s.t, "reason": s.reason})).collect::<Vec<_>>(),
                "unlisted_stills": extra_stills,
                "captions": caption_json(&f.captions, &f.source), "notes": f.notes,
                "stale": stale,
                "picks_now": picks_now,
            })
        })
        .collect();
    let mut out = json!({"drafts_folder": root.display().to_string(), "date": review.date, "generated": review.generated, "flights": flights, "nightly": state_json});
    if any_stale {
        out["note"] = json!("Some files changed after this review was written; see each flight's `stale` list. The paths and lengths shown are what is on disk now.");
    }
    out
}
