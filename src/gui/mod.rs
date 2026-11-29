//! `dji-offload menubar`: the macOS menu-bar app.
//!
//! The main thread runs the window event loop (AppKit requires it). A
//! watcher thread looks for the drone every 2 s; when one appears, the
//! engine ([`pipeline::run`]) runs on a worker thread and reports through
//! [`feed::GuiUi`]. What it reports drives three views:
//! - the floating panel (copying, "clear the drone?", done), shown while a
//!   run is active and kept until closed;
//! - the menu-bar icon: a progress ring while copying, amber while a
//!   question waits, a green check when it is safe to unplug;
//! - the live map, opened from the menu or the panel;
//! - the Still Grabber ([`grab`]), opened from the menu (⇧⌘G), the panel's
//!   done state or a video on the live map.
//!
//! The web views get the run as JSON messages; the whole history is kept
//! here and replayed to a window opened mid-run.

mod demo;
mod feed;
mod grab;
mod icon;
mod morning;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event as TaoEvent, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
use tao::window::{Window, WindowBuilder};
use tray_icon::menu::accelerator::{Accelerator, Code, Modifiers};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use wry::{WebView, WebViewBuilder};

use crate::config::{self, Brand, Config, state_dir};
use crate::events::{CopyPhase, Event, FlightInfo, JobChoice, Ui, WipeAnswer};
use crate::menu_ids::{self as mid, WIPE_MODES};
use crate::{backup, detect, editcopy, geo, help, ledger, logs, macos, pipeline, term_ui};
use feed::{Ask, GuiUi, Msg, Stamped};

const CSS: &str = include_str!("../../assets/ui/ui.css");
const UI_JS: &str = include_str!("../../assets/ui/ui.js");
const PANEL_HTML: &str = include_str!("../../assets/ui/panel.html");
const MAP_HTML: &str = include_str!("../../assets/ui/map.html");

const PANEL_SIZE: (f64, f64) = (400.0, 640.0);
const GREEN: icon::Rgb = [95, 165, 120];
const AMBER: icon::Rgb = [224, 163, 58];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Panel,
    Map,
    Help,
    About,
    Grab,
}

/// A mounted volume, as the watcher saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Volume {
    name: String,
    path: PathBuf,
    /// Drone media (an offload source).
    source: bool,
    /// Marked with `mark-drive`: every offload is also copied here.
    mirror: bool,
    /// Marked with `mark-backup`: backup sweeps go here.
    backup: bool,
}

enum UserEvent {
    Feed(Vec<Stamped>),
    Ask(Ask),
    Volumes(Vec<Volume>),
    TaskDone,
    /// One line of a flight-log pull: (is_warning, text).
    LogsLine(bool, String),
    LogsDone,
    /// One poll of the USB bus: (controller plugged in, auto-pull setting on).
    Controller(bool, bool),
    Menu(MenuEvent),
    Ipc(View, String),
    Grab(grab::GrabEvent),
    /// A vote from the Morning drafts window.
    Morning(String),
}

/// Messages from the web views.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Ipc {
    Ready,
    Close,
    Drag,
    Wipe {
        clear: bool,
        always: bool,
    },
    Jobs {
        choices: Vec<Option<JobChoice>>,
    },
    /// The panel's current, not yet saved picks (sent on every change), so
    /// closing the panel can save them instead of discarding them.
    Picks {
        choices: Vec<Option<JobChoice>>,
    },
    OpenFolder,
    ShowPanel,
    ShowMap,
    /// Open one of the fixed About-window links, by key.
    Link {
        which: String,
    },
    /// Open the Still Grabber on this run's flights (panel done state).
    GrabStills,
    /// A video on the live map: open the Still Grabber on that clip.
    GrabClip {
        flight: usize,
        name: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    Offload,
    Backup,
    Parcels,
}

struct Web {
    window: Window,
    view: WebView,
    ready: bool,
}

/// The few numbers the icon and menu need, kept as the events arrive.
#[derive(Default)]
struct Progress {
    flights: Vec<FlightInfo>,
    per_flight: Vec<usize>,
    dests: usize,
    total_files: usize,
    done_files: usize,
    total_bytes: u64,
    done_bytes: u64,
    /// Bytes of the file being copied right now (menu-bar ring moves inside big files).
    live_bytes: u64,
    copy_done: bool,
    found: bool,
    nothing_new: bool,
    safe: Option<bool>,
}

impl Progress {
    fn apply(&mut self, m: &Msg) {
        let Msg::Ev { e } = m else { return };
        match e {
            Event::DroneFound { .. } => self.found = true,
            Event::NothingNew { .. } => self.nothing_new = true,
            Event::Flights { flights } => {
                self.per_flight = vec![0; flights.len()];
                self.flights = flights.clone();
            }
            Event::CopyStart {
                destinations,
                total_files,
                total_bytes,
            } => {
                self.dests = destinations.len().max(1);
                self.total_files = *total_files;
                self.total_bytes = *total_bytes;
            }
            Event::FileDone {
                flight,
                done_files,
                done_bytes,
                ..
            } => {
                self.done_files = *done_files;
                self.done_bytes = *done_bytes;
                self.live_bytes = 0;
                if let Some(n) = self.per_flight.get_mut(*flight) {
                    *n += 1;
                }
            }
            Event::CopyProgress {
                phase,
                pass_done,
                file_bytes,
                ..
            } => {
                // The check pass reads the whole file again: the copy part is complete.
                self.live_bytes = if *phase == CopyPhase::Check {
                    *file_bytes
                } else {
                    *pass_done
                };
            }
            Event::CopyDone { .. } => {
                self.live_bytes = 0;
                self.copy_done = true;
            }
            Event::Finished { safe_to_unplug } => self.safe = Some(*safe_to_unplug),
            _ => {}
        }
    }

    fn frac(&self) -> f64 {
        if self.total_bytes == 0 {
            if self.copy_done { 1.0 } else { 0.0 }
        } else {
            ((self.done_bytes + self.live_bytes) as f64 / self.total_bytes as f64).min(1.0)
        }
    }

    fn flight_done(&self, i: usize) -> bool {
        let f = &self.flights[i];
        self.copy_done || self.per_flight[i] >= (f.photos + f.videos + f.other) * self.dests.max(1)
    }

    fn flight_line(&self, i: usize) -> String {
        let f = &self.flights[i];
        let n = f.photos + f.videos + f.other;
        let name = match (&f.address, &f.city) {
            (Some(a), Some(c)) => format!("{a}, {c}"),
            (Some(a), None) => a.clone(),
            _ if f.apn.is_some() => format!("{} parcel", f.county.as_deref().unwrap_or("County")),
            _ => format!("Flight {}", f.num),
        };
        let count = if self.flight_done(i) || self.per_flight[i] == 0 {
            n.to_string()
        } else {
            format!("{}/{n}", self.per_flight[i] / self.dests.max(1))
        };
        match &f.apn {
            Some(apn) => format!("{name} · {count} · {apn}"),
            None => format!("{name} · {count}"),
        }
    }
}

/// What the icon shows; redrawn only when this changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Glyph {
    Idle,
    Ring(u8),
    Waiting,
    Safe,
}

struct Menus {
    menu: Menu,
    status: MenuItem,
    flights: Vec<CheckMenuItem>,
    backup_now: MenuItem,
    wipe: [CheckMenuItem; 3],
    eject: CheckMenuItem,
    drives: Submenu,
    drive_items: Vec<Submenu>,
    parcels: MenuItem,
    logs_pull: MenuItem,
    login: CheckMenuItem,
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    demo: bool,
    brand: Brand,
    history: Vec<Stamped>,
    prog: Progress,
    pending_wipe: Option<Sender<WipeAnswer>>,
    pending_jobs: Option<(usize, Sender<Vec<Option<JobChoice>>>)>,
    /// Picks made in the panel but not yet saved (see `Ipc::Picks`).
    draft_jobs: Option<Vec<Option<JobChoice>>>,
    panel: Option<Web>,
    map: Option<Web>,
    help: Option<Web>,
    about: Option<Web>,
    grab: Option<grab::Grabber>,
    morning: Option<morning::Morning>,
    busy: Option<Busy>,
    /// A flight-log pull is running (it runs beside an offload, so not in `busy`).
    logs_busy: bool,
    /// Plug-in tracking for the controller's auto-pull (at most one pull per connect).
    plug: logs::usb::Plug,
    /// Drone mounts already offloaded; not again until they go away.
    handled: BTreeSet<PathBuf>,
    /// Backup drives seen mounted (a sweep runs when a new one appears).
    seen_backups: Option<BTreeSet<PathBuf>>,
    volumes: Vec<Volume>,
    tray: Option<TrayIcon>,
    menus: Option<Menus>,
    glyph: Option<Glyph>,
    /// Main menu, so Copy / Paste work in the text field.
    _app_menu: Option<Menu>,
    instance: Option<fs::File>,
    quit: bool,
}

/// Run the menu-bar app until Quit. With `demo`, play a made-up run and
/// never start the engine.
pub fn run(demo: bool) -> Result<()> {
    let instance = if demo {
        None
    } else {
        Some(take_instance_lock()?.context("the menu-bar app is already running")?)
    };
    let cfg = Config::load()?;
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    // DJI_OFFLOAD_DOCK=1 shows a Dock icon (a regular app), which makes the
    // windows reachable for accessibility and screen tools while debugging.
    if std::env::var_os("DJI_OFFLOAD_DOCK").is_some_and(|v| v == "1") {
        event_loop.set_activation_policy(ActivationPolicy::Regular);
    } else {
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
        event_loop.set_dock_visibility(false);
    }
    let proxy = event_loop.create_proxy();

    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e| {
        let _ = p.send_event(UserEvent::Menu(e));
    })));
    let p = proxy.clone();
    let root = cfg.volumes_root.clone();
    std::thread::Builder::new()
        .name("drive-watcher".into())
        .spawn(move || watch(root, p))?;
    if !demo {
        let p = proxy.clone();
        std::thread::Builder::new()
            .name("controller-watcher".into())
            .spawn(move || watch_controller(p))?;
    }

    let mut app = App {
        proxy,
        demo,
        brand: cfg.brand.clone(),
        history: Vec::new(),
        prog: Progress::default(),
        pending_wipe: None,
        pending_jobs: None,
        draft_jobs: None,
        panel: None,
        map: None,
        help: None,
        about: None,
        grab: None,
        morning: None,
        busy: None,
        logs_busy: false,
        plug: logs::usb::Plug::default(),
        handled: BTreeSet::new(),
        seen_backups: None,
        volumes: Vec::new(),
        tray: None,
        menus: None,
        glyph: None,
        _app_menu: None,
        instance,
        quit: false,
    };

    event_loop.run(move |event, target, flow| {
        *flow = ControlFlow::Wait;
        match event {
            TaoEvent::NewEvents(StartCause::Init) => app.init(target),
            TaoEvent::UserEvent(u) => app.on_user(u, target),
            TaoEvent::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if app.map.as_ref().is_some_and(|w| w.window.id() == window_id) {
                    app.map = None;
                } else if app.grab.as_ref().is_some_and(|g| g.is(window_id)) {
                    if let Some(mut g) = app.grab.take() {
                        g.close();
                    }
                } else if app.morning.as_ref().is_some_and(|m| m.is(window_id)) {
                    if let Some(mut m) = app.morning.take() {
                        m.close();
                    }
                } else if app
                    .panel
                    .as_ref()
                    .is_some_and(|w| w.window.id() == window_id)
                {
                    app.close_panel();
                } else if app
                    .help
                    .as_ref()
                    .is_some_and(|w| w.window.id() == window_id)
                {
                    app.help = None;
                } else if app
                    .about
                    .as_ref()
                    .is_some_and(|w| w.window.id() == window_id)
                {
                    app.about = None;
                }
            }
            _ => {}
        }
        if app.quit {
            *flow = ControlFlow::Exit;
        }
    })
}

fn take_instance_lock() -> Result<Option<fs::File>> {
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_dir()?.join("menubar.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Every 2 s: what is mounted under the volumes root.
fn watch(root: PathBuf, proxy: EventLoopProxy<UserEvent>) {
    loop {
        if proxy
            .send_event(UserEvent::Volumes(volumes(&root)))
            .is_err()
        {
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Every 5 s: is the controller plugged in? Reads the USB device list with
/// `ioreg` (cheap, and it never opens the controller, so it cannot disturb a
/// transfer). While the setting is off nothing is read at all.
fn watch_controller(proxy: EventLoopProxy<UserEvent>) {
    loop {
        let enabled = Config::load()
            .map(|c| c.controller_auto_pull)
            .unwrap_or(false);
        let present = enabled && logs::usb::controller_present();
        if proxy
            .send_event(UserEvent::Controller(present, enabled))
            .is_err()
        {
            return;
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn volumes(root: &Path) -> Vec<Volume> {
    let Ok(rd) = fs::read_dir(root) else {
        return vec![];
    };
    let mut v: Vec<Volume> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) // the startup disk is a symlink
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                return None;
            }
            let path = e.path();
            Some(Volume {
                source: detect::inspect(&path).is_some(),
                mirror: path.join(detect::DEST_MARKER).exists(),
                backup: path.join(detect::BACKUP_MARKER).exists(),
                name,
                path,
            })
        })
        .collect();
    v.sort_by(|a, b| a.path.cmp(&b.path));
    v
}

fn open(path: &Path) {
    let _ = Command::new("open").arg(path).spawn();
}

/// One answer per flight: client names trimmed and capped, empty picks are
/// "decide later" (`None`), missing answers too.
fn clean_choices(mut choices: Vec<Option<JobChoice>>, n: usize) -> Vec<Option<JobChoice>> {
    for c in choices.iter_mut().flatten() {
        c.client = c
            .client
            .take()
            .map(|s| s.trim().chars().take(120).collect::<String>())
            .filter(|s| !s.is_empty());
    }
    for c in &mut choices {
        if c.as_ref().is_some_and(JobChoice::is_later) {
            *c = None;
        }
    }
    choices.resize(n, None);
    choices
}

/// A path derived from the settings (empty if they cannot be read).
fn logs_paths(f: impl FnOnce(&Config) -> PathBuf) -> PathBuf {
    Config::load().map(|c| f(&c)).unwrap_or_default()
}

fn open_if_there(path: &Path, what: &str, hint: &str) {
    if path.exists() {
        open(path);
    } else {
        macos::notify("Flight logs", &format!("{what} does not exist yet. {hint}"));
    }
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// `a` moved towards `b` by `t`.
fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

/// CSS variables from the brand colours. Only parsed hex values are
/// written, so the settings file cannot inject CSS.
fn brand_css(b: &Brand) -> String {
    let dark = config::hex_rgb(&b.dark).unwrap_or([0x0C, 0x0F, 0x0A]);
    let acc = config::hex_rgb(&b.accent).unwrap_or([0xC9, 0xA8, 0x4C]);
    let w = [255, 255, 255];
    format!(
        ":root{{--bg:{};--card:{};--card2:{};--card3:{};--line:{};--line2:{};--track:{};--accent:{};--accent-line:{}}}",
        hex(dark),
        hex(mix(dark, w, 0.04)),
        hex(mix(mix(dark, acc, 0.06), w, 0.04)),
        hex(mix(dark, w, 0.02)),
        hex(mix(dark, w, 0.09)),
        hex(mix(dark, w, 0.18)),
        hex(mix(dark, w, 0.11)),
        hex(acc),
        hex(mix(dark, acc, 0.33)),
    )
}

fn page(view: View, brand: &Brand) -> String {
    let tpl = match view {
        View::Panel => PANEL_HTML,
        View::Map | View::Grab => MAP_HTML,
        View::Help => return help::help_page(&brand_css(brand)),
        View::About => return help::about_page(&brand_css(brand)),
    };
    tpl.replace("/*CSS*/", CSS)
        .replace("/*BRAND*/", &brand_css(brand))
        .replace("/*UIJS*/", UI_JS)
}

fn icon_of(g: Glyph) -> (Vec<u8>, bool) {
    match g {
        Glyph::Idle => (icon::idle(), true),
        Glyph::Ring(p) => (icon::ring(p as f64 / 100.0, [201, 168, 76]), false),
        Glyph::Waiting => (icon::waiting(AMBER), false),
        Glyph::Safe => (icon::check(GREEN), false),
    }
}

impl App {
    fn init(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        // An app menu with Edit, so the usual keys work in the client field.
        let app_menu = Menu::new();
        // ⇧⌘G works here whenever one of the app's windows is in front.
        let grab_item = MenuItem::with_id(mid::GRAB_APP, "Grab stills…", true, Some(grab_key()));
        let help_app = MenuItem::with_id(mid::HELP, "Drone Offload Help\u{2026}", true, None);
        let about_app = MenuItem::with_id(mid::ABOUT, "About Drone Offload", true, None);
        let about = Submenu::with_items(
            "Drone offload",
            true,
            &[
                &grab_item,
                &help_app,
                &about_app,
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::quit(None),
            ],
        );
        let edit = Submenu::with_items(
            "Edit",
            true,
            &[
                &PredefinedMenuItem::undo(None),
                &PredefinedMenuItem::redo(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::cut(None),
                &PredefinedMenuItem::copy(None),
                &PredefinedMenuItem::paste(None),
                &PredefinedMenuItem::select_all(None),
            ],
        );
        if let (Ok(a), Ok(e)) = (about, edit) {
            let _ = app_menu.append_items(&[&a, &e]);
            app_menu.init_for_nsapp();
            self._app_menu = Some(app_menu);
        }

        match self.build_menu() {
            Ok(m) => {
                let (px, _) = icon_of(Glyph::Idle);
                let tray = Icon::from_rgba_with_scale(px, icon::SIZE, icon::SIZE, 2.0)
                    .ok()
                    .and_then(|ic| {
                        TrayIconBuilder::new()
                            .with_menu(Box::new(m.menu.clone()))
                            .with_icon_templated(ic)
                            .with_tooltip("Drone offload")
                            .build()
                            .ok()
                    });
                self.tray = tray;
                self.glyph = Some(Glyph::Idle);
                self.menus = Some(m);
            }
            Err(e) => eprintln!("menu-bar: building the menu: {e:#}"),
        }
        self.refresh_menu();
        self.refresh_settings();
        if self.demo {
            self.start_offload(target);
        }
    }

    fn build_menu(&self) -> Result<Menus> {
        let cfg = Config::load().unwrap_or_default();
        let menu = Menu::new();
        let status = MenuItem::with_id(mid::STATUS, "Watching for the drone", false, None);
        let show_panel = MenuItem::with_id(mid::SHOW_PANEL, "Show panel", true, None);
        let show_map = MenuItem::with_id(mid::SHOW_MAP, "Show live map…", true, None);
        let grab_stills = MenuItem::with_id(mid::GRAB, "Grab stills…", true, Some(grab_key()));
        let morning_item = MenuItem::with_id(mid::MORNING, "Morning drafts\u{2026}", true, None);
        let open_folder = MenuItem::with_id(mid::OPEN_FOLDER, "Open Drone folder", true, None);
        let backup_now = MenuItem::with_id(mid::BACKUP_NOW, "Back up now", true, None);
        let wipe_menu = Submenu::new("Clear drone after copy", true);
        let mode = cfg.wipe_after_offload.to_lowercase();
        let wipe = [("Never", 0), ("Ask", 1), ("Always", 2)].map(|(label, i)| {
            CheckMenuItem::with_id(
                format!("{}{}", mid::WIPE_PREFIX, WIPE_MODES[i]),
                label,
                true,
                mode == WIPE_MODES[i],
                None,
            )
        });
        wipe_menu.append_items(&[&wipe[0], &wipe[1], &wipe[2]])?;
        let eject = CheckMenuItem::with_id(
            mid::EJECT,
            "Eject when done",
            true,
            cfg.eject_when_done,
            None,
        );
        let drives = Submenu::new("Backup drive", true);
        let parcels = MenuItem::with_id(mid::PARCELS, "Update parcel data", true, None);
        let logs_menu = Submenu::new("Flight logs", true);
        let logs_pull = MenuItem::with_id(mid::LOGS_PULL, "Pull from controller", true, None);
        logs_menu.append_items(&[
            &logs_pull,
            &MenuItem::with_id(mid::LOGS_CSV, "Open flights.csv", true, None),
            &MenuItem::with_id(mid::LOGS_DIR, "Open log folder", true, None),
        ])?;
        let settings = MenuItem::with_id(mid::SETTINGS, "Open settings file", true, None);
        let login = CheckMenuItem::with_id(
            mid::LOGIN,
            "Start at login",
            true,
            macos::menubar_installed(),
            None,
        );
        let help_item = MenuItem::with_id(mid::HELP, "Help\u{2026}", true, None);
        let about_item = MenuItem::with_id(mid::ABOUT, "About Drone Offload", true, None);
        let quit = MenuItem::with_id(mid::QUIT, "Quit", true, None);
        let sep = PredefinedMenuItem::separator;
        menu.append_items(&[
            &status,
            &sep(),
            &show_panel,
            &show_map,
            &grab_stills,
            &morning_item,
            &open_folder,
            &backup_now,
            &logs_menu,
            &sep(),
            &wipe_menu,
            &eject,
            &drives,
            &sep(),
            &parcels,
            &settings,
            &login,
        ])?;
        if self.demo {
            menu.append_items(&[
                &sep(),
                &MenuItem::with_id(mid::DEMO, "Play the demo again", true, None),
            ])?;
        }
        menu.append_items(&[&sep(), &help_item, &about_item, &sep(), &quit])?;
        Ok(Menus {
            menu,
            status,
            flights: Vec::new(),
            backup_now,
            wipe,
            eject,
            drives,
            drive_items: Vec::new(),
            parcels,
            logs_pull,
            login,
        })
    }

    fn on_user(&mut self, u: UserEvent, target: &EventLoopWindowTarget<UserEvent>) {
        match u {
            UserEvent::Feed(batch) => self.on_feed(batch),
            UserEvent::Ask(a) => self.on_ask(a, target),
            UserEvent::Volumes(v) => self.on_volumes(v, target),
            UserEvent::TaskDone => {
                self.busy = None;
                self.refresh_menu();
            }
            UserEvent::LogsLine(warn, line) => {
                // Only while a panel run is on screen; otherwise the lines
                // went to the log and the notification already.
                if self.busy == Some(Busy::Offload) {
                    let e = if warn {
                        Event::Warning { message: line }
                    } else {
                        Event::Log { line }
                    };
                    self.record(vec![Stamped::now(Msg::Ev { e })]);
                }
            }
            UserEvent::LogsDone => {
                self.logs_busy = false;
                self.refresh_menu();
            }
            UserEvent::Controller(present, enabled) => {
                let idle = !self.logs_busy && self.busy.is_none();
                if self.plug.poll(present, idle, enabled) {
                    self.pull_logs(true);
                }
            }
            UserEvent::Menu(e) => self.on_menu(e.id.0.as_str(), target),
            UserEvent::Ipc(View::Grab, body) => grab::ipc(&mut self.grab, &body),
            UserEvent::Ipc(view, body) => self.on_ipc(view, &body, target),
            UserEvent::Grab(e) => {
                if let Some(g) = &mut self.grab {
                    g.on_event(e);
                }
            }
            UserEvent::Morning(body) => {
                if let Some(m) = &mut self.morning {
                    m.on_ipc(&body);
                }
            }
        }
    }

    // ---- the run ----

    fn record(&mut self, batch: Vec<Stamped>) {
        let flights_before = self.prog.flights.len();
        for s in &batch {
            self.prog.apply(&s.msg);
            // The panel may be behind other windows: always say when the
            // drone has been cleared (or could not be fully cleared).
            if let Msg::Ev {
                e:
                    Event::WipeDone {
                        deleted,
                        bytes,
                        kept,
                        errors,
                    },
            } = &s.msg
            {
                let text = wipe_done_text(*deleted, *bytes, *kept, errors.len());
                std::thread::spawn(move || macos::notify("Drone cleared", &text));
            }
        }
        self.broadcast(&batch);
        // Only the latest in-file progress is worth replaying to a new window.
        let is_progress = |s: &Stamped| {
            matches!(
                s.msg,
                Msg::Ev {
                    e: Event::CopyProgress { .. }
                }
            )
        };
        if batch.iter().any(is_progress) {
            self.history.retain(|s| !is_progress(s));
        }
        let last_progress = batch.iter().rposition(is_progress);
        self.history.extend(
            batch
                .into_iter()
                .enumerate()
                .filter(|(i, s)| !is_progress(s) || Some(*i) == last_progress)
                .map(|(_, s)| s),
        );
        if self.prog.flights.len() != flights_before {
            self.rebuild_flight_items();
        }
        self.refresh_menu();
    }

    fn on_feed(&mut self, batch: Vec<Stamped>) {
        self.record(batch);
    }

    fn on_ask(&mut self, a: Ask, target: &EventLoopWindowTarget<UserEvent>) {
        match a {
            Ask::Wipe(q, tx) => {
                self.pending_wipe = Some(tx);
                self.record(vec![Stamped::now(Msg::Wipe { q })]);
                self.focus_panel(target);
            }
            Ask::Jobs(qs, tx) => {
                self.pending_jobs = Some((qs.len(), tx));
                self.draft_jobs = None;
                self.record(vec![Stamped::now(Msg::Jobs { qs })]);
                self.focus_panel(target);
            }
            Ask::End(error) => {
                self.busy = None;
                // Another run held the lock, or there was no drone after all:
                // nothing to show.
                let nothing = error.is_none() && !self.prog.found;
                self.record(vec![Stamped::now(Msg::RunEnd { error })]);
                self.refresh_settings(); // "always clear" may have been ticked
                if nothing {
                    if let Some(p) = &self.panel {
                        p.window.set_visible(false);
                    }
                    self.history.clear();
                    self.prog = Progress::default();
                    self.rebuild_flight_items();
                    self.refresh_menu();
                }
            }
        }
    }

    fn start_offload(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        self.busy = Some(Busy::Offload);
        self.history.clear();
        self.prog = Progress::default();
        self.pending_wipe = None;
        self.pending_jobs = None;
        self.draft_jobs = None;
        self.rebuild_flight_items();
        let start = Stamped::now(Msg::RunStart);
        self.broadcast(std::slice::from_ref(&start));
        self.history.push(start);
        self.show(View::Panel, target, false);
        self.refresh_menu();

        let (p1, p2) = (self.proxy.clone(), self.proxy.clone());
        let demo = self.demo;
        let started = std::time::SystemTime::now();
        let spawned = std::thread::Builder::new()
            .name("offload".into())
            .spawn(move || {
                let ui = GuiUi::new(
                    move |b| {
                        let _ = p1.send_event(UserEvent::Feed(b));
                    },
                    move |a| {
                        let _ = p2.send_event(UserEvent::Ask(a));
                    },
                );
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if demo {
                        demo::run(&ui);
                        Ok(())
                    } else {
                        pipeline::run(
                            &pipeline::RunOpts {
                                auto: true,
                                ..Default::default()
                            },
                            &ui,
                        )
                    }
                }));
                let error = match r {
                    Ok(Ok(())) => None,
                    Ok(Err(e)) => Some(format!("{e:#}")),
                    Err(_) => Some(
                        "the offload stopped unexpectedly (see ~/Library/Logs/dji-offload.log)"
                            .into(),
                    ),
                };
                if let Some(e) = &error {
                    eprintln!("offload: {e}");
                }
                ui.end(error.clone());
                // The run is over, the drone is ejected: ready-to-edit copies
                // run after, on this same thread, one at a time under `nice`.
                if error.is_none()
                    && !demo
                    && let Ok(cfg) = Config::load()
                {
                    let rep = editcopy::after_run(&cfg, started, &|l| {
                        ui.emit(Event::Log {
                            line: l.to_string(),
                        })
                    });
                    for l in rep.lines() {
                        ui.emit(Event::Log { line: l.clone() });
                        macos::notify("Ready to edit", &l);
                    }
                } // Weekly firmware look (a no-op between weeks or when switched off):
                // one notification and one panel line per new update.
                if error.is_none()
                    && !demo
                    && let Ok(cfg) = Config::load()
                {
                    let lines = crate::firmware::after_offload(&cfg);
                    for l in lines
                        .iter()
                        .filter(|l| l.starts_with("Firmware update available"))
                    {
                        ui.emit(Event::Log { line: l.clone() });
                        macos::notify(
                            "Firmware update",
                            l.trim_start_matches("Firmware update available. "),
                        );
                    }
                }
            });
        if let Err(e) = spawned {
            self.busy = None;
            macos::notify(
                "Drone offload",
                &format!("Could not start the offload: {e}"),
            );
        }
    }

    // ---- questions and the panel ----

    fn answer_wipe(&mut self, a: WipeAnswer) {
        if let Some(tx) = self.pending_wipe.take() {
            let _ = tx.send(a);
            self.record(vec![Stamped::now(Msg::Answered {
                which: "wipe".into(),
                jobs: None,
            })]);
        }
    }

    fn answer_jobs(&mut self, choices: Vec<Option<JobChoice>>) {
        if let Some((n, tx)) = self.pending_jobs.take() {
            self.draft_jobs = None;
            let choices = clean_choices(choices, n);
            let _ = tx.send(choices.clone());
            self.record(vec![Stamped::now(Msg::Answered {
                which: "jobs".into(),
                jobs: Some(choices),
            })]);
        }
    }

    /// Closing the panel answers a waiting question: keep the files on the
    /// drone; flights with a pick are saved as picked (choices made are
    /// choices meant), flights with none stay "decide later".
    fn close_panel(&mut self) {
        self.answer_wipe(WipeAnswer::Keep);
        if self.pending_jobs.is_some() {
            let draft = self.draft_jobs.take().unwrap_or_default();
            self.answer_jobs(draft);
        }
        if let Some(p) = &self.panel {
            p.window.set_visible(false);
        }
        if self.busy != Some(Busy::Offload) && self.prog.safe.is_some() {
            self.prog.safe = None; // the green check has been seen
        }
        self.refresh_menu();
    }

    /// Bring the panel up for a question. Without a panel nobody can
    /// answer, so the engine gets the safe default instead of waiting.
    fn focus_panel(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        self.show(View::Panel, target, true);
        if self.panel.is_none() {
            self.answer_wipe(WipeAnswer::Keep);
            self.answer_jobs(Vec::new());
        }
    }

    fn show(&mut self, view: View, target: &EventLoopWindowTarget<UserEvent>, focus: bool) {
        let slot = match view {
            View::Panel => &mut self.panel,
            View::Map => &mut self.map,
            View::Help => &mut self.help,
            View::About => &mut self.about,
            // The grabber has its own window and IPC (see `grab`).
            View::Grab => return,
        };
        if slot.is_none() {
            match make_web(view, target, &self.brand, &self.proxy) {
                Ok(w) => *slot = Some(w),
                Err(e) => {
                    eprintln!("menu-bar: opening a window: {e:#}");
                    return;
                }
            }
        }
        if let Some(w) = slot {
            w.window.set_visible(true);
            if focus || view != View::Panel {
                w.window.set_focus();
            }
        }
    }

    fn slot(&mut self, view: View) -> &mut Option<Web> {
        match view {
            View::Panel => &mut self.panel,
            View::Map => &mut self.map,
            View::Help => &mut self.help,
            View::About => &mut self.about,
            // Never asked for: the grabber is not a `Web` (see `grab`).
            View::Grab => &mut self.map,
        }
    }

    /// Send messages to every window that has loaded.
    fn broadcast(&self, batch: &[Stamped]) {
        if batch.is_empty() {
            return;
        }
        let Ok(json) = serde_json::to_string(batch) else {
            return;
        };
        for w in [&self.panel, &self.map].into_iter().flatten() {
            if w.ready {
                let _ = w.view.evaluate_script(&format!("dj.recv({json})"));
            }
        }
    }

    fn on_ipc(&mut self, view: View, body: &str, target: &EventLoopWindowTarget<UserEvent>) {
        let Ok(msg) = serde_json::from_str::<Ipc>(body) else {
            return;
        };
        match msg {
            Ipc::Ready => {
                let opts = serde_json::json!({ "brand": self.brand.name });
                let history = serde_json::to_string(&self.history).unwrap_or_else(|_| "[]".into());
                if let Some(w) = self.slot(view) {
                    w.ready = true;
                    // Help and About are static pages: nothing to replay.
                    if matches!(view, View::Panel | View::Map) {
                        let _ = w
                            .view
                            .evaluate_script(&format!("dj.init({opts}, {history})"));
                    }
                }
            }
            Ipc::Close => match view {
                View::Panel => self.close_panel(),
                View::Map | View::Help | View::About => *self.slot(view) = None,
                View::Grab => {}
            },
            Ipc::Drag => {
                if let Some(w) = self.slot(view).as_ref() {
                    let _ = w.window.drag_window();
                }
            }
            Ipc::Wipe { clear, always } => self.answer_wipe(if clear {
                WipeAnswer::Clear { always }
            } else {
                WipeAnswer::Keep
            }),
            Ipc::Jobs { choices } => self.answer_jobs(choices),
            Ipc::Picks { choices } => {
                if self.pending_jobs.is_some() {
                    self.draft_jobs = Some(choices);
                }
            }
            Ipc::OpenFolder => open(&self.run_folder()),
            Ipc::ShowPanel => self.show(View::Panel, target, true),
            Ipc::ShowMap => self.show(View::Map, target, true),
            // Only the fixed addresses of the About window, never one the page supplies.
            Ipc::Link { which } => {
                if view == View::About
                    && let Some(url) = help::link_url(&which)
                {
                    open(Path::new(url));
                }
            }
            Ipc::GrabStills => {
                self.open_grabber(self.run_flights(), grab::Start::default(), target)
            }
            Ipc::GrabClip { flight, name } => {
                let flights = self.run_flights();
                // `flight` is the run's flight index; only flights with video are listed.
                let num = self.prog.flights.get(flight).map(|f| f.num);
                let at = flights.iter().position(|f| Some(f.num) == num);
                self.open_grabber(
                    flights,
                    grab::Start {
                        flight: at,
                        name: Some(name),
                        n: 0,
                    },
                    target,
                );
            }
        }
    }

    /// This run's flights that have video, as folders on the Mac.
    fn run_flights(&self) -> Vec<grab::FlightSrc> {
        let root = Config::load().map(|c| c.destination).unwrap_or_default();
        self.prog
            .flights
            .iter()
            .filter(|f| f.videos > 0 && !f.folder.contains(".."))
            .map(|f| grab::FlightSrc {
                dir: root.join(&f.folder),
                num: f.num,
                date: f.date.clone(),
                apn: f.apn.clone(),
                address: f.address.clone(),
            })
            .collect()
    }

    /// Open (or bring forward) the Still Grabber.
    fn open_grabber(
        &mut self,
        flights: Vec<grab::FlightSrc>,
        start: grab::Start,
        target: &EventLoopWindowTarget<UserEvent>,
    ) {
        if let Some(g) = &mut self.grab
            && g.same(&flights)
        {
            g.focus(start);
            return;
        }
        if let Some(mut g) = self.grab.take() {
            g.close();
        }
        if flights.is_empty() {
            macos::notify(
                "Grab stills",
                "No videos found yet. Offload a flight with video first.",
            );
            return;
        }
        match grab::Grabber::open(flights, start, target, &self.brand, &self.proxy) {
            Ok(g) => self.grab = Some(g),
            Err(e) => macos::notify("Grab stills", &format!("{e:#}")),
        }
    }

    /// Today's folder of this run on the Mac, else the Drone folder.
    fn run_folder(&self) -> PathBuf {
        let root = Config::load().map(|c| c.destination).unwrap_or_default();
        let day = self
            .prog
            .flights
            .first()
            .and_then(|f| f.folder.split('/').next().map(str::to_string));
        match day {
            Some(d) if !d.is_empty() && !d.contains("..") && root.join(&d).is_dir() => root.join(d),
            _ => root,
        }
    }

    // ---- the drive watcher ----

    fn auto_runs(&self) -> bool {
        // When the mount agent is installed it runs the offload itself.
        !self.demo && !macos::installed()
    }

    fn on_volumes(&mut self, v: Vec<Volume>, target: &EventLoopWindowTarget<UserEvent>) {
        let sources: BTreeSet<PathBuf> = v
            .iter()
            .filter(|x| x.source)
            .map(|x| x.path.clone())
            .collect();
        let backups: BTreeSet<PathBuf> = v
            .iter()
            .filter(|x| x.backup)
            .map(|x| x.path.clone())
            .collect();
        self.handled.retain(|m| sources.contains(m));
        let first = self.seen_backups.is_none();
        let new_backup = !first
            && backups
                .iter()
                .any(|b| !self.seen_backups.as_ref().unwrap().contains(b));
        self.seen_backups = Some(backups);
        if v != self.volumes {
            self.volumes = v;
            self.rebuild_drive_items();
        }
        if !self.auto_runs() || self.busy.is_some() {
            return;
        }
        if sources.iter().any(|s| !self.handled.contains(s)) {
            self.handled.extend(sources);
            self.start_offload(target);
        } else if new_backup {
            self.backup_now();
        }
    }

    // ---- menu ----

    fn on_menu(&mut self, id: &str, target: &EventLoopWindowTarget<UserEvent>) {
        let notify_err = |what: &str, r: Result<()>| {
            if let Err(e) = r {
                macos::notify("Drone offload", &format!("{what}: {e:#}"));
            }
        };
        match id {
            mid::SHOW_PANEL => self.show(View::Panel, target, true),
            mid::SHOW_MAP => self.show(View::Map, target, true),
            mid::HELP => self.show(View::Help, target, true),
            mid::ABOUT => self.show(View::About, target, true),
            mid::GRAB | mid::GRAB_APP => {
                // The run's flights if this run had video, else the newest day with video.
                let mut flights = self.run_flights();
                if flights.is_empty() {
                    flights = grab::recent_flights(&Config::load().unwrap_or_default());
                }
                self.open_grabber(flights, grab::Start::default(), target);
            }
            mid::MORNING => {
                // Always reopen, so the newest review is what shows.
                if let Some(mut m) = self.morning.take() {
                    m.close();
                }
                match morning::Morning::open(target, &self.proxy) {
                    Ok(m) => self.morning = m,
                    Err(e) => macos::notify("Morning drafts", &format!("{e:#}")),
                }
            }
            mid::OPEN_FOLDER => {
                let root = Config::load().map(|c| c.destination).unwrap_or_default();
                if root.is_dir() {
                    open(&root);
                } else {
                    macos::notify(
                        "Drone offload",
                        &format!(
                            "{} does not exist yet; it is made at the first offload.",
                            root.display()
                        ),
                    );
                }
            }
            mid::BACKUP_NOW => self.backup_now(),
            mid::LOGS_PULL => self.pull_logs(false),
            mid::LOGS_CSV => open_if_there(
                &logs_paths(|c| c.destination.join("flights.csv")),
                "flights.csv",
                "It is made once flight logs are decoded (Pull from controller).",
            ),
            mid::LOGS_DIR => open_if_there(
                &logs_paths(|c| logs::Paths::from_config(c).root),
                "The log folder",
                "It is made at the first pull.",
            ),
            mid::EJECT => notify_err(
                "Eject when done",
                Config::load().and_then(|mut c| {
                    let on = !c.eject_when_done;
                    c.set("eject", if on { "on" } else { "off" }).map(drop)
                }),
            ),
            mid::PARCELS => self.update_parcels(),
            mid::SETTINGS => {
                if let Ok(p) = config::config_path() {
                    let _ = Config::load(); // writes the file if it is missing
                    let _ = Command::new("open").arg("-t").arg(p).spawn();
                }
            }
            mid::LOGIN => self.toggle_login(),
            mid::DEMO => {
                if self.busy.is_none() {
                    self.start_offload(target);
                }
            }
            mid::QUIT => {
                self.answer_wipe(WipeAnswer::Keep);
                self.answer_jobs(Vec::new());
                self.quit = true;
            }
            _ => {
                if let Some(mode) = id.strip_prefix(mid::WIPE_PREFIX) {
                    notify_err(
                        "Clear drone after copy",
                        Config::load().and_then(|mut c| c.set("wipe", mode).map(drop)),
                    );
                } else if let Some((action, path)) = id.split_once('\t') {
                    self.drive_action(action, Path::new(path));
                }
            }
        }
        self.refresh_menu();
        self.refresh_settings();
    }

    /// Mark or unmark an external drive. Only drives the watcher listed.
    fn drive_action(&mut self, action: &str, path: &Path) {
        let Some(v) = self
            .volumes
            .iter()
            .find(|v| v.path == path && !v.source)
            .cloned()
        else {
            return;
        };
        let r = match action {
            mid::MIRROR if v.mirror => detect::unmark_destination(&v.path).map(|_| format!("Offloads are no longer copied to {}.", v.name)),
            mid::MIRROR => detect::mark_destination(&v.path).map(|_| format!("Every offload is now also copied to {} and checked there before the drone is cleared.", v.name)),
            mid::SWEEP if v.backup => backup::unmark(&v.path).map(|_| format!("Backup sweeps no longer go to {}.", v.name)),
            mid::SWEEP => backup::mark(&v.path).map(|_| {
                // Marking is not plugging in: no sweep starts by itself now.
                if let Some(s) = &mut self.seen_backups {
                    s.insert(v.path.clone());
                }
                format!("{} will get a copy of every drone file on this Mac each time it is plugged in. Use Back up now to start.", v.name)
            }),
            _ => return,
        };
        match r {
            Ok(m) => macos::notify("Drone offload", &m),
            Err(e) => macos::notify("Drone offload", &format!("{e:#}")),
        }
        let root = Config::load()
            .map(|c| c.volumes_root)
            .unwrap_or_else(|_| PathBuf::from("/Volumes"));
        self.volumes = volumes(&root);
        self.rebuild_drive_items();
    }

    fn start_task(
        &mut self,
        kind: Busy,
        title: &'static str,
        job: impl FnOnce() -> Result<Option<String>> + Send + 'static,
    ) {
        if self.busy.is_some() {
            macos::notify(title, "Busy with another job; try again when it finishes.");
            return;
        }
        self.busy = Some(kind);
        self.refresh_menu();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("task".into())
            .spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("stopped unexpectedly")));
                match r {
                    Ok(Some(msg)) => macos::notify(title, &msg),
                    Ok(None) => {}
                    Err(e) => macos::notify(title, &format!("{e:#}")),
                }
                let _ = proxy.send_event(UserEvent::TaskDone);
            });
        if spawned.is_err() {
            self.busy = None;
        }
    }

    /// The backup sweep onto every marked backup drive, as `dji-offload backup`.
    fn backup_now(&mut self) {
        self.start_task(Busy::Backup, "Drone backup", || {
            let cfg = Config::load()?;
            let state = state_dir()?;
            if detect::marked_backups(&cfg.volumes_root).is_empty() {
                anyhow::bail!("No backup drive is plugged in and marked. Pick one under Backup drive in the menu first.");
            }
            let Some(_lock) = pipeline::Lock::take(&state)? else {
                anyhow::bail!("An offload is running; the backup runs at its end.");
            };
            let ledger = ledger::Ledger::open(&state.join("ledger.db"))?;
            // Notifications as with `dji-offload backup`.
            pipeline::run_backups(&cfg, &ledger, &term_ui::TermUi::new(false, false), None, false)?;
            Ok(None)
        });
    }

    /// `dji-offload logs run` on a background thread: pull from the controller,
    /// decode (the login Keychain is reachable from this GUI process), match,
    /// rebuild flights.csv. Always says how it went in a one-line notification
    /// ("Controller: ..."); the full lines go to the panel if an offload is
    /// showing. `auto` is a pull started by plugging the controller in.
    fn pull_logs(&mut self, auto: bool) {
        if self.logs_busy {
            if !auto {
                macos::notify("Flight logs", "A pull is already running.");
            }
            return;
        }
        self.logs_busy = true;
        self.refresh_menu();
        let proxy = self.proxy.clone();
        let spawned = std::thread::Builder::new()
            .name("flight-logs".into())
            .spawn(move || {
                // Nobody at the screen (DJI_OFFLOAD_NONINTERACTIVE): no start banner or sound, the result still shows.
                if !crate::jobs::noninteractive() {
                    macos::notify(
                        "Controller",
                        if auto {
                            "Controller found. Reading it…"
                        } else {
                            "Reading controller…"
                        },
                    );
                }
                let p = proxy.clone();
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    logs::run_with(move |warn, line| {
                        let _ = p.send_event(UserEvent::LogsLine(warn, line.to_string()));
                    })
                }))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("stopped unexpectedly")));
                match r {
                    Ok(out) => {
                        macos::notify("Controller", &logs::controller_summary(&out.lines));
                        let warn_gb = Config::load().map(|c| c.rc_cache_warn_gb).unwrap_or(0.0);
                        if let Some(tip) = out
                            .usage
                            .as_ref()
                            .and_then(|u| logs::mtp::cache_tip(u, warn_gb))
                        {
                            macos::notify("Controller cache", &tip);
                        }
                    }
                    Err(e) => macos::notify("Controller", &logs::problem_summary(&e)),
                }
                let _ = proxy.send_event(UserEvent::LogsDone);
            });
        if spawned.is_err() {
            self.logs_busy = false;
        }
    }

    fn update_parcels(&mut self) {
        self.start_task(Busy::Parcels, "Parcel data", || {
            let state = state_dir()?;
            let Some(_lock) = pipeline::Lock::take(&state)? else {
                anyhow::bail!("An offload is running; try again when it finishes.");
            };
            let (p, c) = geo::update(&pipeline::parcel_db(&state), &mut |_, _| {})?;
            Ok(Some(format!("Updated: {p} parcels, {c} cities and towns.")))
        });
    }

    /// Start at login on: the menu-bar agent replaces the mount agent. Off:
    /// back to the mount agent (`dji-offload install`).
    fn toggle_login(&mut self) {
        let r = (|| -> Result<()> {
            let state = state_dir()?;
            if macos::menubar_installed() {
                macos::install(&state)?;
                macos::notify(
                    "Drone offload",
                    "The menu-bar app no longer starts at login. Offloads still run on their own whenever the drone is plugged in.",
                );
                return Ok(());
            }
            if macos::running_as(macos::MENUBAR_LABEL) {
                // launchd already runs this copy; just keep it at login.
                macos::install_menubar(&state, false)?;
                return Ok(());
            }
            // Hand over to the copy launchd starts now.
            let lock = self.instance.take();
            drop(lock);
            if let Err(e) = macos::install_menubar(&state, true) {
                self.instance = take_instance_lock().ok().flatten();
                return Err(e);
            }
            self.quit = true;
            Ok(())
        })();
        if let Err(e) = r {
            macos::notify("Drone offload", &format!("Start at login: {e:#}"));
        }
    }

    fn rebuild_flight_items(&mut self) {
        let Some(m) = &mut self.menus else { return };
        for it in m.flights.drain(..) {
            let _ = m.menu.remove(&it);
        }
        for i in 0..self.prog.flights.len() {
            let it = CheckMenuItem::new(self.prog.flight_line(i), false, false, None);
            let _ = m.menu.insert(&it, 1 + i);
            m.flights.push(it);
        }
    }

    fn rebuild_drive_items(&mut self) {
        let Some(m) = &mut self.menus else { return };
        while m.drives.remove_at(0).is_some() {}
        m.drive_items.clear();
        let drives: Vec<&Volume> = self.volumes.iter().filter(|v| !v.source).collect();
        if drives.is_empty() {
            let _ = m
                .drives
                .append(&MenuItem::new("No drives plugged in", false, None));
            return;
        }
        for v in drives {
            let p = v.path.display();
            let sub = Submenu::new(&v.name, true);
            let mirror = CheckMenuItem::with_id(
                format!("{}\t{p}", mid::MIRROR),
                "Copy every offload here",
                true,
                v.mirror,
                None,
            );
            let sweep = CheckMenuItem::with_id(
                format!("{}\t{p}", mid::SWEEP),
                "Back up all drone files here",
                !v.mirror,
                v.backup,
                None,
            );
            let _ = sub.append_items(&[&mirror, &sweep]);
            let _ = m.drives.append(&sub);
            m.drive_items.push(sub);
        }
    }

    /// Icon, status line and item states from the current state.
    fn refresh_menu(&mut self) {
        let waiting = self.pending_wipe.is_some() || self.pending_jobs.is_some();
        let pr = &self.prog;
        let glyph = if waiting {
            Glyph::Waiting
        } else if pr.safe == Some(true) {
            Glyph::Safe
        } else if self.busy == Some(Busy::Offload)
            && pr.found
            && !pr.nothing_new
            && pr.safe.is_none()
        {
            Glyph::Ring((pr.frac() * 100.0).floor().clamp(0.0, 100.0) as u8)
        } else {
            Glyph::Idle
        };
        let status = if waiting {
            "Waiting for your answer in the panel".to_string()
        } else {
            match self.busy {
                Some(Busy::Offload) if pr.nothing_new => "Nothing new on the drone".into(),
                Some(Busy::Offload) if pr.copy_done => "Finishing up".into(),
                Some(Busy::Offload) if pr.total_files > 0 => format!(
                    "Copying · {}% · {} of {} copies",
                    (pr.frac() * 100.0).floor(),
                    pr.done_files,
                    pr.total_files
                ),
                Some(Busy::Offload) => "Reading the drone".into(),
                Some(Busy::Backup) => "Backing up".into(),
                Some(Busy::Parcels) => "Updating parcel data".into(),
                None if self.logs_busy => "Reading the controller".into(),
                None if pr.safe == Some(true) => "Safe to unplug".into(),
                None if !self.auto_runs() && !self.demo => {
                    "Offloads run in the background (notifications)".into()
                }
                None => "Watching for the drone".into(),
            }
        };
        if let Some(tray) = &self.tray
            && self.glyph != Some(glyph)
        {
            let (px, template) = icon_of(glyph);
            if let Ok(ic) = Icon::from_rgba_with_scale(px, icon::SIZE, icon::SIZE, 2.0) {
                let _ = if template {
                    tray.set_icon_templated(Some(ic))
                } else {
                    tray.set_icon(Some(ic))
                };
            }
            tray.set_title(match glyph {
                Glyph::Ring(p) => Some(format!("{p}%")),
                _ => None,
            });
            self.glyph = Some(glyph);
        }
        let Some(m) = &self.menus else { return };
        m.status.set_text(status);
        for (i, it) in m.flights.iter().enumerate() {
            it.set_text(pr.flight_line(i));
            it.set_checked(pr.flight_done(i));
        }
        let idle = self.busy.is_none();
        m.backup_now.set_enabled(idle);
        m.parcels.set_enabled(idle);
        m.logs_pull.set_enabled(!self.logs_busy);
        m.login.set_enabled(idle && !self.demo);
    }

    /// The items that mirror the settings file and the login agent; read
    /// at start and after each menu action, not on every progress update.
    fn refresh_settings(&mut self) {
        let Some(m) = &self.menus else { return };
        let cfg = Config::load().unwrap_or_default();
        let mode = cfg.wipe_after_offload.to_lowercase();
        for (i, it) in m.wipe.iter().enumerate() {
            it.set_checked(mode == WIPE_MODES[i]);
        }
        m.eject.set_checked(cfg.eject_when_done);
        m.login.set_checked(macos::menubar_installed());
    }
}

/// ⇧⌘G.
fn grab_key() -> Accelerator {
    Accelerator::new(Modifiers::META | Modifiers::SHIFT, Code::KeyG)
}

fn make_web(
    view: View,
    target: &EventLoopWindowTarget<UserEvent>,
    brand: &Brand,
    proxy: &EventLoopProxy<UserEvent>,
) -> Result<Web> {
    let mut wb = WindowBuilder::new().with_visible(false);
    wb = match view {
        View::Panel => {
            // Top right of the main screen, just under the menu bar.
            let (w, h) = PANEL_SIZE;
            let pos = target
                .primary_monitor()
                .map(|m| {
                    let s = m.scale_factor();
                    let size: LogicalSize<f64> = m.size().to_logical(s);
                    let at: LogicalPosition<f64> = m.position().to_logical(s);
                    LogicalPosition::new(at.x + size.width - w - 12.0, at.y + 40.0)
                })
                .unwrap_or(LogicalPosition::new(40.0, 40.0));
            wb.with_title("Drone offload")
                .with_inner_size(LogicalSize::new(w, h))
                .with_position(pos)
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(false)
                .with_always_on_top(true)
                .with_visible_on_all_workspaces(true)
        }
        View::Help => wb
            .with_title("Drone Offload Help")
            .with_inner_size(LogicalSize::new(980.0, 700.0))
            .with_min_inner_size(LogicalSize::new(720.0, 480.0)),
        View::About => wb
            .with_title("About Drone Offload")
            .with_inner_size(LogicalSize::new(440.0, 640.0))
            .with_resizable(false),
        View::Map | View::Grab => wb
            .with_title("Live map")
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_min_inner_size(LogicalSize::new(900.0, 600.0)),
    };
    let window = wb.build(target)?;
    let p = proxy.clone();
    let view_wv = WebViewBuilder::new()
        .with_html(page(view, brand))
        .with_transparent(view == View::Panel)
        .with_devtools(cfg!(debug_assertions))
        .with_accept_first_mouse(true)
        .with_ipc_handler(move |req| {
            let _ = p.send_event(UserEvent::Ipc(view, req.body().clone()));
        })
        .build(&window)?;
    Ok(Web {
        window,
        view: view_wv,
        ready: false,
    })
}

/// Notification text after clearing the drone.
fn wipe_done_text(deleted: usize, bytes: u64, kept: usize, errors: usize) -> String {
    let gb = bytes as f64 / 1e9;
    let mut t = format!(
        "Deleted {deleted} checked file{} ({gb:.1} GB) from the drone.",
        if deleted == 1 { "" } else { "s" }
    );
    if kept > 0 {
        t += &format!(" {kept} not yet checked everywhere stay on it.");
    }
    if errors > 0 {
        t += &format!(" {errors} could not be deleted.");
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_colours_become_css_variables() {
        let b = Brand {
            dark: "#0C0F0A".into(),
            accent: "#C9A84C".into(),
            ..Default::default()
        };
        let css = brand_css(&b);
        assert!(css.starts_with(":root{--bg:#0C0F0A;"), "{css}");
        assert!(css.contains("--accent:#C9A84C;"));
        // Anything that is not a colour falls back, never reaches the page.
        let bad = Brand {
            dark: "red;}body{display:none".into(),
            accent: "x".into(),
            ..Default::default()
        };
        let css = brand_css(&bad);
        assert!(
            !css.contains("display") && css.contains("--bg:#0C0F0A"),
            "{css}"
        );
    }

    #[test]
    fn pages_are_complete_and_offline() {
        for v in [View::Panel, View::Map] {
            let html = page(v, &Brand::default());
            assert!(
                !html.contains("/*CSS*/")
                    && !html.contains("/*UIJS*/")
                    && !html.contains("/*BRAND*/")
            );
            assert!(html.contains("const dj = "));
            for bad in ["http://", "https://", "innerHTML", "<link", "src=\""] {
                let hits: Vec<_> = html
                    .lines()
                    .filter(|l| l.contains(bad) && !l.contains("www.w3.org"))
                    .collect();
                assert!(hits.is_empty(), "{v:?} has {bad}: {hits:?}");
            }
        }
    }

    #[test]
    fn clean_choices_keeps_picks_and_defaults_the_rest_to_later() {
        let promo = JobChoice {
            promo: true,
            ..Default::default()
        };
        let blank = JobChoice {
            client: Some("   ".into()),
            ..Default::default()
        };
        let named = JobChoice {
            client: Some("  Example Realty ".into()),
            ..Default::default()
        };
        let out = clean_choices(vec![Some(promo.clone()), Some(blank), Some(named)], 4);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0], Some(promo));
        assert_eq!(out[1], None, "a blank client alone is no pick");
        assert_eq!(
            out[2].as_ref().unwrap().client.as_deref(),
            Some("Example Realty")
        );
        assert_eq!(out[3], None);
        // A panel closed with no picks at all: everything is "decide later".
        assert_eq!(clean_choices(Vec::new(), 2), vec![None, None]);
    }

    #[test]
    fn progress_moves_inside_a_big_file() {
        let mut p = Progress::default();
        p.apply(&Msg::Ev {
            e: Event::CopyStart {
                destinations: vec![],
                total_files: 1,
                total_bytes: 1000,
            },
        });
        let prog = |phase, done| Msg::Ev {
            e: Event::CopyProgress {
                dest: 0,
                flight: 0,
                name: "a".into(),
                phase,
                pass_done: done,
                pass_total: 1000,
                file_bytes: 1000,
                done_bytes: 0,
            },
        };
        p.apply(&prog(CopyPhase::Copy, 250));
        assert_eq!(p.frac(), 0.25);
        p.apply(&prog(CopyPhase::Check, 10));
        assert_eq!(p.frac(), 1.0, "the copy pass is complete while checking");
    }

    #[test]
    fn progress_follows_events() {
        let mut p = Progress::default();
        let f = FlightInfo {
            photos: 2,
            address: Some("100 Example Rd".into()),
            apn: Some("999-12-345A".into()),
            ..Default::default()
        };
        p.apply(&Msg::Ev {
            e: Event::Flights { flights: vec![f] },
        });
        p.apply(&Msg::Ev {
            e: Event::CopyStart {
                destinations: vec![],
                total_files: 2,
                total_bytes: 200,
            },
        });
        assert_eq!(p.flight_line(0), "100 Example Rd · 2 · 999-12-345A");
        let done = |n| Msg::Ev {
            e: Event::FileDone {
                dest: 0,
                flight: 0,
                name: "a".into(),
                kind: crate::events::Kind::Photo,
                bytes: 100,
                done_files: n,
                done_bytes: 100 * n as u64,
                lat: None,
                lon: None,
                yaw: None,
                alt_m: None,
            },
        };
        p.apply(&done(1));
        assert_eq!((p.frac(), p.flight_done(0)), (0.5, false));
        assert_eq!(p.flight_line(0), "100 Example Rd · 1/2 · 999-12-345A");
        p.apply(&done(2));
        assert!(p.flight_done(0));
    }

    #[test]
    fn watcher_lists_drives_and_skips_links() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("Untitled/DCIM/DJI_001")).unwrap();
        fs::create_dir_all(d.path().join("T7")).unwrap();
        fs::write(d.path().join("T7").join(detect::DEST_MARKER), "").unwrap();
        std::os::unix::fs::symlink("/", d.path().join("Macintosh HD")).unwrap();
        let v = volumes(d.path());
        let names: Vec<(&str, bool, bool)> = v
            .iter()
            .map(|v| (v.name.as_str(), v.source, v.mirror))
            .collect();
        assert_eq!(names, vec![("T7", false, true), ("Untitled", true, false)]);
    }
}
