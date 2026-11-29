//! The Still Grabber window (stills and clips): one more window of the
//! menu-bar app.
//!
//! The page is served from the `stills://` scheme (so the preview video is
//! same-origin): the page itself, the proxy video with Range support, the
//! filmstrip, exact frames of the original and thumbnails of saved stills.
//! Everything slow runs off the main thread:
//! - a prep thread makes the proxy, filmstrip and sharpness of the clip on
//!   screen first, then its neighbours, then the rest;
//! - a frame thread decodes the newest exact-frame request only;
//! - two save threads write full-resolution stills, and a cut thread cuts
//!   clips (so a long clip never holds up a still); all keep going after
//!   the window is closed.
//!
//! The engine behind all of it is [`crate::grab`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Value, json};
use tao::dpi::LogicalSize;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use wry::http::{Request, Response};
use wry::{RequestAsyncResponder, WebView, WebViewBuilder};

use crate::config::{Brand, Config, state_dir};
use crate::geo::{self, Ring};
use crate::grab::ffmpeg::{self as ff, Encoder};
use crate::grab::score::{self, PathPt};
use crate::grab::serve::{self, LatestSlot, Route};
use crate::grab::session::{Change, Session};
use crate::grab::{self, CacheMeta, Clip, range};
use crate::pointing::LogLookup;
use crate::{imaging, logs, naming, pipeline, stills};

use super::{UserEvent, View};

const HTML: &str = include_str!("../../assets/ui/grab.html");

/// A flight to list, as the caller knows it.
#[derive(Debug, Clone)]
pub struct FlightSrc {
    pub dir: PathBuf,
    pub num: u32,
    pub date: String,
    pub apn: Option<String>,
    pub address: Option<String>,
}

/// Where to start: a clip by file name, at a frame.
#[derive(Debug, Clone, Default)]
pub struct Start {
    pub flight: Option<usize>,
    pub name: Option<String>,
    pub n: u64,
}

/// What the page is told about a flight.
#[derive(Debug, Clone, Serialize)]
struct FlightView {
    num: u32,
    date: String,
    title: String,
    apn: Option<String>,
    /// Where stills go, e.g. `Flight-3_1651 › Delivery - … › Stills`.
    out: String,
    /// Where clips go, e.g. `Flight-3_1651 › Clips`.
    clips_out: String,
    client: bool,
    rings: Vec<Ring>,
    #[serde(skip)]
    stills: PathBuf,
    #[serde(skip)]
    clips: PathBuf,
    #[serde(skip)]
    prefix: String,
    #[serde(skip)]
    thumbs: PathBuf,
}

/// Background results for the main thread.
pub enum GrabEvent {
    /// A message for the page.
    Out(u64, Value),
    /// The snap decision for a grab.
    Snapped { session: u64, clip: usize, pressed: u64, n: u64, exact: bool, why: Option<String> },
    /// A still finished saving.
    Saved { session: u64, gid: u64, result: std::result::Result<Value, String> },
}

#[derive(Default, Clone)]
struct Ready {
    proxy: bool,
    strip: Option<ff::StripPlan>,
    /// Score of every frame (sharp x steady x over the parcel).
    scores: Option<Arc<Vec<f64>>>,
    /// Nothing more to make (or it failed).
    done: bool,
}

struct Telemetry {
    path: Vec<PathPt>,
    spans: Vec<(f64, f64)>,
}

struct FrameJob {
    clip: usize,
    n: u64,
    w: u32,
    responder: RequestAsyncResponder,
}

struct SaveJob {
    gid: u64,
    clip: usize,
    n: u64,
    /// The last frame of a clip; `None` for a still.
    to: Option<u64>,
    out: PathBuf,
}

/// What the background threads share.
struct Shared {
    id: u64,
    clips: Vec<Clip>,
    flights: Vec<FlightView>,
    page: String,
    ffmpeg: Option<PathBuf>,
    exiftool: Option<PathBuf>,
    encoder: OnceLock<Encoder>,
    closed: AtomicBool,
    current: AtomicUsize,
    ready: Mutex<Vec<Ready>>,
    wake: Condvar,
    telemetry: Mutex<Vec<Option<Arc<Telemetry>>>>,
    frames: LatestSlot<FrameJob>,
    thumbs: Mutex<HashMap<u64, PathBuf>>,
    logs: OnceLock<Mutex<LogLookup>>,
    lookup: Mutex<Option<geo::Lookup>>,
    logs_dir: PathBuf,
    utc_offset: i32,
    proxy: EventLoopProxy<UserEvent>,
}

impl Shared {
    fn out(&self, v: Value) {
        let _ = self.proxy.send_event(UserEvent::Grab(GrabEvent::Out(self.id, v)));
    }

    fn logs(&self) -> &Mutex<LogLookup> {
        self.logs.get_or_init(|| Mutex::new(LogLookup::open(&self.logs_dir, self.utc_offset)))
    }

    fn ready(&self, i: usize) -> Ready {
        self.ready.lock().map(|r| r.get(i).cloned().unwrap_or_default()).unwrap_or_default()
    }

    fn set_ready(&self, i: usize, f: impl FnOnce(&mut Ready)) {
        if let Ok(mut r) = self.ready.lock()
            && let Some(x) = r.get_mut(i)
        {
            f(x);
        }
    }

    /// The clip's flight path and over-parcel spans, made once.
    fn telemetry(&self, i: usize) -> Arc<Telemetry> {
        if let Some(t) = self.telemetry.lock().ok().and_then(|t| t.get(i).cloned().flatten()) {
            return t;
        }
        let clip = &self.clips[i];
        let path = {
            let logs = self.logs().lock();
            let l = logs.as_ref().ok().filter(|l| !l.is_empty()).map(|g| &**g);
            score::path(&clip.srt, l, 0.2)
        };
        let rings = &self.flights[clip.info.flight].rings;
        let spans = score::over_spans(&path, rings);
        let t = Arc::new(Telemetry { path, spans });
        if let Ok(mut all) = self.telemetry.lock()
            && let Some(slot) = all.get_mut(i)
        {
            *slot = Some(t.clone());
        }
        t
    }

    /// Scores of every frame from the raw sharpness.
    fn scores(&self, i: usize, raw: &[f32]) -> Vec<f64> {
        let clip = &self.clips[i];
        let tel = self.telemetry(i);
        let raw: Vec<f64> = raw.iter().map(|v| *v as f64).collect();
        let sharp = score::normalize(&raw);
        let have_parcel = !self.flights[clip.info.flight].rings.is_empty();
        score::frame_scores(&sharp, clip.info.fps, &tel.path, &tel.spans, have_parcel)
    }
}

/// The open window and its session.
pub struct Grabber {
    shared: Arc<Shared>,
    window: Window,
    view: WebView,
    ready: bool,
    session: Session,
    save_tx: Option<Sender<SaveJob>>,
    cut_tx: Option<Sender<SaveJob>>,
    start: Start,
    /// Same flight folders as this (to reuse the window).
    key: Vec<PathBuf>,
}

static SESSIONS: AtomicUsize = AtomicUsize::new(0);

fn respond(r: RequestAsyncResponder, status: u16, ctype: &str, headers: &[(&str, String)], body: Vec<u8>) {
    let mut b = Response::builder().status(status).header("Content-Type", ctype).header("Cache-Control", "no-store");
    for (k, v) in headers {
        if *k != "Content-Length" {
            b = b.header(*k, v.as_str());
        }
    }
    match b.body(Cow::Owned(body)) {
        Ok(resp) => r.respond(resp),
        Err(_) => r.respond(Response::builder().status(500).body(Cow::Borrowed(&[][..])).unwrap_or_default()),
    }
}

fn empty(r: RequestAsyncResponder, status: u16) {
    respond(r, status, "text/plain", &[], Vec::new());
}

/// Serve one `stills://` request.
fn serve(sh: &Arc<Shared>, req: Request<Vec<u8>>, r: RequestAsyncResponder) {
    let route = serve::route(req.uri().path(), req.uri().query());
    match route {
        Route::Page => respond(r, 200, "text/html; charset=utf-8", &[], sh.page.clone().into_bytes()),
        Route::Proxy(i) if sh.ready(i).proxy => {
            let path = sh.clips[i].cache.proxy.clone();
            let range = req.headers().get("range").and_then(|v| v.to_str().ok()).map(str::to_string);
            std::thread::spawn(move || {
                let total = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let plan = range::plan(total, range.as_deref(), range::MAX_SLICE);
                let (at, len) = plan.span();
                match range::read(&path, at, len) {
                    Ok(body) => respond(r, plan.status(), "video/mp4", &plan.headers(), body),
                    Err(_) => empty(r, 404),
                }
            });
        }
        Route::Strip(i) if sh.ready(i).strip.is_some() => {
            let path = sh.clips[i].cache.strip.clone();
            std::thread::spawn(move || match fs::read(&path) {
                Ok(b) => respond(r, 200, "image/jpeg", &[], b),
                Err(_) => empty(r, 404),
            });
        }
        Route::Frame { clip, n, w } if clip < sh.clips.len() && sh.ffmpeg.is_some() => {
            if let Some(old) = sh.frames.put(FrameJob { clip, n, w, responder: r }) {
                empty(old.responder, 204);
            }
        }
        Route::Thumb(g) => match sh.thumbs.lock().ok().and_then(|t| t.get(&g).cloned()) {
            Some(p) => {
                std::thread::spawn(move || match fs::read(&p) {
                    Ok(b) => respond(r, 200, "image/jpeg", &[], b),
                    Err(_) => empty(r, 404),
                });
            }
            None => empty(r, 404),
        },
        _ => empty(r, 404),
    }
}

/// Flights from the ledger: the newest day that has video.
pub fn recent_flights(cfg: &Config) -> Vec<FlightSrc> {
    let Ok(state) = state_dir() else { return Vec::new() };
    let Ok(ledger) = crate::ledger::Ledger::open(&state.join("ledger.db")) else { return Vec::new() };
    let all = ledger.all_flights().unwrap_or_default();
    let mut out: Vec<FlightSrc> = Vec::new();
    for (f, place) in all.iter().rev() {
        let date = f.date.to_string();
        if out.first().is_some_and(|o| o.date != date) {
            break;
        }
        let dir = cfg.destination.join(&date).join(f.folder.clone().unwrap_or_else(|| f.default_folder()));
        if grab::find_clips(&dir).is_empty() {
            continue;
        }
        let main = place.main();
        out.push(FlightSrc { dir, num: f.num, date, apn: main.map(|p| p.apn.clone()), address: main.and_then(|p| p.situs.clone()) });
    }
    out.reverse();
    out
}

/// Short date: `28 Nov`.
fn short_date(d: &str) -> String {
    chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").map(|d| d.format("%-d %b").to_string()).unwrap_or_else(|_| d.to_string())
}

fn brand_page(brand: &Brand) -> String {
    HTML.replace("/*CSS*/", super::CSS).replace("/*BRAND*/", &super::brand_css(brand)).replace("/*UIJS*/", super::UI_JS)
}

impl Grabber {
    pub fn is(&self, id: tao::window::WindowId) -> bool {
        self.window.id() == id
    }

    pub fn same(&self, flights: &[FlightSrc]) -> bool {
        self.key == flights.iter().map(|f| f.dir.clone()).collect::<Vec<_>>()
    }

    pub fn focus(&mut self, start: Start) {
        self.window.set_visible(true);
        self.window.set_focus();
        if self.ready {
            let n = self.find_start(&start);
            self.send(&json!({ "t": "goto", "clip": n.0, "n": n.1 }));
        }
        self.start = start;
    }

    /// Open the window over these flights.
    pub fn open(flights: Vec<FlightSrc>, start: Start, target: &EventLoopWindowTarget<UserEvent>, brand: &Brand, proxy: &EventLoopProxy<UserEvent>) -> Result<Grabber> {
        let cfg = Config::load().unwrap_or_default();
        let state = state_dir().ok();
        let lookup = state.as_ref().and_then(|s| pipeline::open_lookup(&cfg, s));
        let lut = (!cfg.dlogm_lut.is_empty()).then(|| PathBuf::from(&cfg.dlogm_lut)).filter(|p| p.is_file());
        let key: Vec<PathBuf> = flights.iter().map(|f| f.dir.clone()).collect();

        let mut views = Vec::new();
        let mut clips = Vec::new();
        for (fi, f) in flights.iter().enumerate() {
            let (stills_dir, client) = grab::stills_dir(&f.dir);
            let clips_dir = grab::clips_dir(&stills_dir);
            let rings = match (&lookup, &f.apn) {
                (Some(l), Some(apn)) => l.geometry(apn).ok().flatten().unwrap_or_default(),
                _ => Vec::new(),
            };
            let address = f.address.as_deref().map(geo::title_case);
            let title = address.clone().or_else(|| f.apn.as_ref().map(|a| format!("APN {a}"))).unwrap_or_else(|| format!("Flight {}", f.num));
            // The flight folder may be read-only (a backup drive): cache in the app's folder then.
            let mut cache = grab::cache_dir(&f.dir);
            if fs::create_dir_all(&cache).is_err()
                && let Some(s) = &state
            {
                cache = s.join("proxy").join(&blake3::hash(f.dir.to_string_lossy().as_bytes()).to_hex()[..16]);
                let _ = fs::create_dir_all(&cache);
            }
            for src in grab::find_clips(&f.dir) {
                clips.push(grab::load_clip(clips.len(), fi, &src, &cache, lut.as_deref(), &stills_dir, &clips_dir));
            }
            views.push(FlightView {
                num: f.num,
                date: short_date(&f.date),
                title,
                apn: f.apn.clone(),
                out: grab::place_label(&f.dir, &stills_dir),
                clips_out: grab::place_label(&f.dir, &clips_dir),
                client,
                rings,
                prefix: naming::slug(address.as_deref(), f.apn.as_deref()),
                thumbs: cache.parent().unwrap_or(&cache).join("thumbs"),
                stills: stills_dir,
                clips: clips_dir,
            });
        }

        let id = SESSIONS.fetch_add(1, Ordering::Relaxed) as u64 + 1;
        let n = clips.len();
        let shared = Arc::new(Shared {
            id,
            clips,
            flights: views,
            page: brand_page(brand),
            ffmpeg: stills::find_tool("ffmpeg"),
            exiftool: stills::find_tool("exiftool"),
            encoder: OnceLock::new(),
            closed: AtomicBool::new(false),
            current: AtomicUsize::new(0),
            ready: Mutex::new(vec![Ready::default(); n]),
            wake: Condvar::new(),
            telemetry: Mutex::new(vec![None; n]),
            frames: LatestSlot::default(),
            thumbs: Mutex::new(HashMap::new()),
            logs: OnceLock::new(),
            lookup: Mutex::new(lookup),
            logs_dir: logs::Paths::from_config(&cfg).decoded_dir(),
            utc_offset: cfg.log_utc_offset_minutes,
            proxy: proxy.clone(),
        });

        let window = WindowBuilder::new()
            .with_visible(false)
            .with_title("Grab stills & clips")
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_min_inner_size(LogicalSize::new(1040.0, 700.0))
            .build(target)?;
        let p = proxy.clone();
        let sh = shared.clone();
        let view = WebViewBuilder::new()
            .with_asynchronous_custom_protocol(serve::SCHEME.into(), move |_id, req, r| serve(&sh, req, r))
            .with_url(serve::PAGE_URL)
            .with_devtools(cfg!(debug_assertions))
            .with_accept_first_mouse(true)
            .with_ipc_handler(move |req| {
                let _ = p.send_event(UserEvent::Ipc(View::Grab, req.body().clone()));
            })
            .build(&window)
            .context("opening the Grab stills & clips window")?;
        window.set_visible(true);
        window.set_focus();

        let (save_tx, save_rx) = channel::<SaveJob>();
        let (cut_tx, cut_rx) = channel::<SaveJob>();
        if shared.ffmpeg.is_some() {
            let s = shared.clone();
            let _ = std::thread::Builder::new().name("grab-prep".into()).spawn(move || prep_loop(&s));
            let s = shared.clone();
            let _ = std::thread::Builder::new().name("grab-frames".into()).spawn(move || frame_loop(&s));
            let rx = Arc::new(Mutex::new(save_rx));
            for k in 0..2 {
                let (s, rx) = (shared.clone(), rx.clone());
                let _ = std::thread::Builder::new().name(format!("grab-save-{k}")).spawn(move || save_loop(&s, &rx));
            }
            let (s, rx) = (shared.clone(), Arc::new(Mutex::new(cut_rx)));
            let _ = std::thread::Builder::new().name("grab-cut".into()).spawn(move || save_loop(&s, &rx));
        }
        Ok(Grabber { shared, window, view, ready: false, session: Session::default(), save_tx: Some(save_tx), cut_tx: Some(cut_tx), start, key })
    }

    fn send(&self, v: &Value) {
        if self.ready {
            let _ = self.view.evaluate_script(&format!("gb.recv([{v}])"));
        }
    }

    fn find_start(&self, s: &Start) -> (usize, u64) {
        let clips = &self.shared.clips;
        let i = clips
            .iter()
            .position(|c| s.name.as_deref().is_some_and(|n| n == c.info.name) && s.flight.is_none_or(|f| f == c.info.flight))
            .or_else(|| s.flight.and_then(|f| clips.iter().position(|c| c.info.flight == f)))
            .unwrap_or(0);
        (i, s.n)
    }

    /// Stop the prep and frame threads; saves keep going.
    pub fn close(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
        self.shared.frames.wake();
        self.save_tx = None;
        self.cut_tx = None;
        self.window.set_visible(false);
    }

    /// A result from a background thread.
    pub fn on_event(&mut self, e: GrabEvent) {
        match e {
            GrabEvent::Out(id, v) if id == self.shared.id => self.send(&v),
            GrabEvent::Snapped { session, clip, pressed, n, exact, why } if session == self.shared.id => self.begin_grab(clip, pressed, n, exact, why),
            GrabEvent::Saved { session, gid, result } if session == self.shared.id => match result {
                Ok(mut v) => {
                    let change = self.session.saved(gid);
                    v["t"] = json!("grab_done");
                    v["gid"] = json!(gid);
                    self.send(&v);
                    if let Ok(Some(c)) = change {
                        self.send_change(c);
                    }
                }
                Err(e) => {
                    self.session.failed(gid);
                    self.send(&json!({ "t": "grab_failed", "gid": gid, "error": e }));
                }
            },
            _ => {}
        }
    }

    fn send_change(&self, c: Change) {
        let v = match c {
            Change::Removed(g) => json!({ "t": "removed", "gid": g, "live": self.session.live() }),
            Change::Restored(g) => json!({ "t": "restored", "gid": g, "live": self.session.live() }),
        };
        self.send(&v);
    }

    fn init(&mut self) {
        self.ready = true;
        let sh = &self.shared;
        let infos: Vec<&grab::ClipInfo> = sh.clips.iter().map(|c| &c.info).collect();
        let (clip, n) = self.find_start(&self.start);
        let v = json!({
            "t": "init",
            "ffmpeg": sh.ffmpeg.is_some(),
            "hint": sh.ffmpeg.is_none().then_some(stills::FFMPEG_HINT),
            "exiftool": sh.exiftool.is_some(),
            "flights": sh.flights,
            "clips": infos,
            "start": { "clip": clip, "n": n },
        });
        self.send(&v);
    }

    /// The page shows clip `i`: send what is known, and make the rest first.
    fn select(&mut self, i: usize) {
        if i >= self.shared.clips.len() {
            return;
        }
        self.shared.current.store(i, Ordering::Relaxed);
        self.shared.wake.notify_all();
        let sh = self.shared.clone();
        std::thread::spawn(move || {
            send_clip_data(&sh, i);
            let r = sh.ready(i);
            if r.proxy {
                sh.out(json!({ "t": "ready", "clip": i }));
            }
            if let Some(p) = r.strip {
                sh.out(json!({ "t": "strip", "clip": i, "plan": p }));
            }
            if let Some(s) = r.scores {
                send_scores(&sh, i, &s);
            }
        });
    }

    fn grab(&mut self, clip: usize, n: u64, snap: bool) {
        let sh = self.shared.clone();
        let Some(c) = sh.clips.get(clip) else { return };
        let n = n.min(c.info.frames.saturating_sub(1));
        if sh.ffmpeg.is_none() {
            self.send(&json!({ "t": "toast", "text": stills::FFMPEG_HINT, "bad": true }));
            return;
        }
        if !snap {
            self.begin_grab(clip, n, n, true, None);
            return;
        }
        std::thread::spawn(move || {
            let (m, why) = snap_frame(&sh, clip, n);
            let _ = sh.proxy.send_event(UserEvent::Grab(GrabEvent::Snapped { session: sh.id, clip, pressed: n, n: m, exact: false, why }));
        });
    }

    fn begin_grab(&mut self, clip: usize, pressed: u64, n: u64, exact: bool, why: Option<String>) {
        let sh = &self.shared;
        let c = &sh.clips[clip];
        if let Some(g) = self.session.dup_of(clip, n) {
            self.send(&json!({ "t": "dup", "gid": g }));
            return;
        }
        let fv = &sh.flights[c.info.flight];
        let name = grab::still_name(&fv.prefix, &c.info.no, n);
        let out = grab::free_name(&fv.stills, &name, |p| self.session.taken(p));
        let gid = self.session.begin(clip, n, out.clone());
        let moved = n as i64 - pressed as i64;
        self.send(&json!({
            "t": "grab_started", "gid": gid, "clip": clip, "n": n, "pressed": pressed, "moved": moved, "exact": exact, "why": why,
            "name": out.file_name().map(|s| s.to_string_lossy().into_owned()), "live": self.session.live(),
        }));
        let job = SaveJob { gid, clip, n, to: None, out };
        if let Some(tx) = &self.save_tx {
            let _ = tx.send(job);
        }
    }

    /// Cut frames `a..=b` of `clip` to the clips folder.
    fn cut(&mut self, clip: usize, a: u64, b: u64) {
        let sh = self.shared.clone();
        let Some(c) = sh.clips.get(clip) else { return };
        if sh.ffmpeg.is_none() {
            self.send(&json!({ "t": "toast", "text": stills::FFMPEG_HINT, "bad": true }));
            return;
        }
        let Some((a, b)) = grab::clip_range(a, b, c.info.frames, c.info.fps) else {
            self.send(&json!({ "t": "toast", "text": format!("A clip needs at least {} s", grab::MIN_CLIP_SECS), "bad": true }));
            return;
        };
        if let Some(g) = self.session.dup_of_cut(clip, a, b) {
            self.send(&json!({ "t": "dup", "gid": g }));
            return;
        }
        let fv = &sh.flights[c.info.flight];
        let name = grab::clip_name(&fv.prefix, &c.info.no, a, b);
        let out = grab::free_name(&fv.clips, &name, |p| self.session.taken(p));
        let gid = self.session.begin_cut(clip, a, b, out.clone());
        self.send(&json!({
            "t": "cut_started", "gid": gid, "clip": clip, "n": a, "to": b,
            "name": out.file_name().map(|s| s.to_string_lossy().into_owned()), "live": self.session.live(),
        }));
        if let Some(tx) = &self.cut_tx {
            let _ = tx.send(SaveJob { gid, clip, n: a, to: Some(b), out });
        }
    }

    fn reveal(&self, gid: Option<u64>) {
        let g = gid.and_then(|g| self.session.grabs.iter().find(|x| x.gid == g)).or_else(|| self.session.grabs.iter().rev().find(|g| g.path.exists()));
        match g {
            Some(g) if g.path.exists() => {
                let _ = std::process::Command::new("open").arg("-R").arg(&g.path).spawn();
            }
            _ => {
                let i = self.shared.current.load(Ordering::Relaxed);
                if let Some(c) = self.shared.clips.get(i) {
                    let fv = &self.shared.flights[c.info.flight];
                    let d = if fv.clips.is_dir() && !fv.stills.is_dir() { &fv.clips } else { &fv.stills };
                    let d = if d.is_dir() { d.clone() } else { d.parent().map(Path::to_path_buf).unwrap_or_default() };
                    super::open(&d);
                }
            }
        }
    }

    /// A message from the page. Returns true when the window should close.
    pub fn on_ipc(&mut self, body: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(body) else { return false };
        let num = |k: &str| v.get(k).and_then(Value::as_u64);
        match v.get("t").and_then(Value::as_str).unwrap_or("") {
            "ready" => self.init(),
            "select" => {
                if let Some(i) = num("clip") {
                    self.select(i as usize);
                }
            }
            "grab" => {
                if let (Some(c), Some(n)) = (num("clip"), num("n")) {
                    self.grab(c as usize, n, v.get("snap").and_then(Value::as_bool).unwrap_or(true));
                }
            }
            "cut" => {
                if let (Some(c), Some(a), Some(b)) = (num("clip"), num("a"), num("b")) {
                    self.cut(c as usize, a, b);
                }
            }
            "remove" => {
                if let Ok(Some(c)) = self.session.remove(num("gid")) {
                    self.send_change(c);
                }
            }
            "undo" => match self.session.undo() {
                Ok(Some(c)) => self.send_change(c),
                Ok(None) => self.send(&json!({ "t": "toast", "text": "Nothing to undo" })),
                Err(e) => self.send(&json!({ "t": "toast", "text": format!("{e:#}"), "bad": true })),
            },
            "reveal" => self.reveal(num("gid")),
            "drag" => {
                let _ = self.window.drag_window();
            }
            "close" => return true,
            _ => {}
        }
        false
    }
}

// ---------- background work ----------

fn send_clip_data(sh: &Shared, i: usize) {
    let t = sh.telemetry(i);
    sh.out(json!({ "t": "clip_data", "clip": i, "path": t.path, "spans": t.spans }));
}

fn send_scores(sh: &Shared, i: usize, scores: &[f64]) {
    let clip = &sh.clips[i];
    let best = score::best_moments(scores, score::BEST_COUNT, score::best_gap(clip.info.frames, clip.info.fps));
    let per: Vec<u8> = scores.iter().map(|s| (s * 80.0).round().clamp(0.0, 100.0) as u8).collect();
    let bins: Vec<u8> = score::bins(scores, score::BINS).into_iter().map(|b| ((b as f64) * 0.8).round().min(100.0) as u8).collect();
    sh.out(json!({ "t": "scores", "clip": i, "score": per, "bins": bins, "best": best }));
}

/// The next clip to prepare: the one on screen, then its neighbours, then
/// the rest in order.
fn next_clip(sh: &Shared) -> Option<usize> {
    let n = sh.clips.len();
    let cur = sh.current.load(Ordering::Relaxed).min(n.saturating_sub(1));
    let ready = sh.ready.lock().ok()?;
    let order = [Some(cur), Some(cur + 1), cur.checked_sub(1)].into_iter().flatten().chain(0..n);
    order.filter(|&i| i < n).find(|&i| !ready[i].done)
}

fn prep_loop(sh: &Arc<Shared>) {
    let Some(ffm) = sh.ffmpeg.clone() else { return };
    let enc = *sh.encoder.get_or_init(|| ff::detect_encoder(&ffm));
    loop {
        if sh.closed.load(Ordering::Relaxed) {
            return;
        }
        let Some(i) = next_clip(sh) else {
            let g = sh.ready.lock();
            if let Ok(g) = g {
                let _ = sh.wake.wait_timeout(g, Duration::from_millis(500));
            }
            continue;
        };
        if let Err(e) = prep_clip(sh, &ffm, enc, i) {
            if sh.closed.load(Ordering::Relaxed) {
                return;
            }
            sh.out(json!({ "t": "prep_failed", "clip": i, "error": format!("{e:#}") }));
        }
        sh.set_ready(i, |r| r.done = true);
    }
}

fn prep_clip(sh: &Shared, ffm: &Path, enc: Encoder, i: usize) -> Result<()> {
    let clip = &sh.clips[i];
    let key = grab::source_key(&clip.src, clip.lut.as_deref());
    let mut meta: CacheMeta = grab::load_meta(&clip.cache, &key);
    let mut last = Instant::now();
    let mut progress = |stage: &str, f: f64| {
        if last.elapsed() > Duration::from_millis(250) || f >= 1.0 {
            last = Instant::now();
            sh.out(json!({ "t": "prep", "clip": i, "stage": stage, "frac": f }));
        }
    };
    if !meta.proxy {
        progress("proxy", 0.0);
        grab::make_proxy(ffm, enc, clip, &sh.closed, |f| progress("proxy", f))?;
        meta.proxy = true;
        let _ = grab::save_meta(&clip.cache, &meta);
    }
    sh.set_ready(i, |r| r.proxy = true);
    sh.out(json!({ "t": "ready", "clip": i }));

    let plan = match meta.strip {
        Some(p) => p,
        None => {
            progress("strip", 0.0);
            let p = grab::make_strip(ffm, clip)?;
            meta.strip = Some(p);
            let _ = grab::save_meta(&clip.cache, &meta);
            p
        }
    };
    sh.set_ready(i, |r| r.strip = Some(plan));
    sh.out(json!({ "t": "strip", "clip": i, "plan": plan }));

    if meta.sharp.is_empty() {
        progress("scores", 0.0);
        meta.sharp = grab::make_sharpness(ffm, clip, &sh.closed, |f| progress("scores", f))?;
        let _ = grab::save_meta(&clip.cache, &meta);
    }
    let scores = Arc::new(sh.scores(i, &meta.sharp));
    sh.set_ready(i, |r| r.scores = Some(scores.clone()));
    send_scores(sh, i, &scores);
    Ok(())
}

fn frame_loop(sh: &Arc<Shared>) {
    let Some(ffm) = sh.ffmpeg.clone() else { return };
    while let Some(job) = sh.frames.take(&sh.closed) {
        match grab::preview_jpeg(&ffm, &sh.clips[job.clip], job.n, job.w) {
            Ok(b) => respond(job.responder, 200, "image/jpeg", &[], b),
            Err(_) => empty(job.responder, 500),
        }
    }
}

/// Snap: scores of the whole clip if ready, else score the frames around
/// the press from the proxy now. Returns the frame and, when not snapped,
/// why.
fn snap_frame(sh: &Shared, i: usize, n: u64) -> (u64, Option<String>) {
    let clip = &sh.clips[i];
    if let Some(s) = sh.ready(i).scores {
        return (score::snap(&s, n, clip.info.fps), None);
    }
    let Some(ffm) = &sh.ffmpeg else { return (n, None) };
    if !sh.ready(i).proxy {
        return (n, Some("preview still being made: exact frame".into()));
    }
    let reach = ((score::SNAP_SECS * clip.info.fps).round() as u64).max(1);
    let lo = n.saturating_sub(reach);
    let count = (n + reach).min(clip.info.frames.saturating_sub(1)) - lo + 1;
    match grab::window_sharpness(ffm, clip, lo, count) {
        Ok(raw) if !raw.is_empty() => {
            let tel = sh.telemetry(i);
            let scores: Vec<f64> = raw
                .iter()
                .enumerate()
                .map(|(k, s)| s * score::at(&tel.path, score::frame_secs(lo + k as u64, clip.info.fps)).map(score::steadiness).unwrap_or(1.0))
                .collect();
            (lo + score::snap(&scores, n - lo, clip.info.fps), None)
        }
        _ => (n, Some("could not score nearby frames: exact frame".into())),
    }
}

fn save_loop(sh: &Arc<Shared>, rx: &Arc<Mutex<Receiver<SaveJob>>>) {
    let Some(ffm) = sh.ffmpeg.clone() else { return };
    loop {
        let job = match rx.lock() {
            Ok(r) => r.recv(),
            Err(_) => return,
        };
        let Ok(job) = job else { return };
        let result = save_one(sh, &ffm, &job).map_err(|e| format!("{e:#}"));
        let _ = sh.proxy.send_event(UserEvent::Grab(GrabEvent::Saved { session: sh.id, gid: job.gid, result }));
    }
}

/// Never set: a cut keeps going after the window closes.
static NO_CANCEL: AtomicBool = AtomicBool::new(false);

fn save_one(sh: &Shared, ffm: &Path, job: &SaveJob) -> Result<Value> {
    let clip = &sh.clips[job.clip];
    let fv = &sh.flights[clip.info.flight];
    // A clip's chips describe its middle frame.
    let at = job.to.map(|b| (job.n + b) / 2).unwrap_or(job.n);
    let meta = {
        let logs = sh.logs().lock();
        let l = logs.as_ref().ok().filter(|l| !l.is_empty()).map(|g| &**g);
        grab::still_meta(clip, at, l, sh.utc_offset)
    };
    let thumb = fv.thumbs.join(job.out.file_name().unwrap_or_default()).with_extension("jpg");
    let _ = fs::create_dir_all(&fv.thumbs);
    let notes = match job.to {
        None => {
            let notes = grab::save_still(ffm, sh.exiftool.as_deref(), &grab::StillJob { clip, n: job.n, out: &job.out, meta: &meta, neutral: fv.client })?;
            // The tray card shows the real file.
            if imaging::web_copy(&job.out, &thumb, 480, 82).is_ok()
                && let Ok(mut t) = sh.thumbs.lock()
            {
                t.insert(job.gid, thumb);
            }
            notes
        }
        Some(b) => {
            let enc = *sh.encoder.get_or_init(|| ff::detect_encoder(ffm));
            let mut last = Instant::now();
            grab::save_clip(ffm, enc, &grab::CutJob { clip, a: job.n, b, out: &job.out }, &NO_CANCEL, |f| {
                if last.elapsed() > Duration::from_millis(300) {
                    last = Instant::now();
                    sh.out(json!({ "t": "cut_progress", "gid": job.gid, "frac": f }));
                }
            })?;
            if let Ok(jpeg) = grab::preview_jpeg(ffm, clip, at, 480)
                && fs::write(&thumb, jpeg).is_ok()
                && let Ok(mut t) = sh.thumbs.lock()
            {
                t.insert(job.gid, thumb);
            }
            Vec::new()
        }
    };
    let apn = match (meta.lat, meta.lon, sh.lookup.lock()) {
        (Some(lat), Some(lon), Ok(l)) => l.as_ref().and_then(|l| l.parcel(lat, lon).ok().flatten()).map(|p| p.apn),
        _ => None,
    };
    Ok(json!({
        "file": job.out.to_string_lossy(),
        "bytes": fs::metadata(&job.out).map(|m| m.len()).unwrap_or(0),
        "gps": meta.lat.is_some(),
        "apn": apn,
        "ft": meta.rel_alt_m.map(|m| (m * 3.28084).round()),
        "head": meta.camera_heading.map(|h| h.rem_euclid(360.0).round()),
        "pitch": meta.gimbal_pitch.map(|p| p.round()),
        "notes": notes,
    }))
}

/// For the app: handle a grabber IPC message or event.
pub fn ipc(slot: &mut Option<Grabber>, body: &str) {
    let close = slot.as_mut().is_some_and(|g| g.on_ipc(body));
    if close && let Some(mut g) = slot.take() {
        g.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_is_complete_and_offline() {
        let html = brand_page(&Brand::default());
        assert!(!html.contains("/*CSS*/") && !html.contains("/*UIJS*/") && !html.contains("/*BRAND*/"));
        assert!(html.contains("const gb = "));
        assert!(html.contains("media-src stills:") && html.contains("img-src data: stills:"));
        for bad in ["http://", "https://", "innerHTML", "<link", "src=\""] {
            let hits: Vec<_> = html.lines().filter(|l| l.contains(bad) && !l.contains("www.w3.org")).collect();
            assert!(hits.is_empty(), "grab page has {bad}: {hits:?}");
        }
        assert_eq!(short_date("2026-11-28"), "28 Nov");
    }
}
