//! The Terminal and notification front end: what `dji-offload run` shows.
//!
//! Interactive runs print progress and answer in the Terminal; automatic
//! runs (launchd) use notifications for progress and a dialog that stays
//! until it is clicked for the two things that must not be missed: the
//! drone was cleared, or something means "do not clear the drone".

use std::process::Child;
use std::sync::Mutex;

use crate::events::{Event, JobChoice, JobQuestion, Ui, WipeAnswer, WipeQuestion};
use crate::{jobs, macos, space, wipe};

#[derive(Default)]
struct State {
    mount: String,
    folders: Vec<String>,
    destinations: usize,
    /// Alert dialogs still open; waited for at the end of the run.
    alerts: Vec<Child>,
}

pub struct TermUi {
    auto: bool,
    dry_run: bool,
    state: Mutex<State>,
}

impl TermUi {
    pub fn new(auto: bool, dry_run: bool) -> Self {
        TermUi {
            auto,
            dry_run,
            state: Mutex::new(State::default()),
        }
    }

    /// Something the user must not miss: a dialog that stays until OK
    /// when running automatically, else printed (and notified) in Terminal.
    fn must_see(&self, title: &str, message: &str) {
        if self.auto {
            if let Some(child) = macos::alert(title, message) {
                self.state.lock().unwrap().alerts.push(child);
            }
        } else {
            macos::notify(title, message);
        }
    }

    fn wait_for_alerts(&self) {
        let alerts = std::mem::take(&mut self.state.lock().unwrap().alerts);
        for mut c in alerts {
            let _ = c.wait();
        }
    }
}

impl Ui for TermUi {
    fn emit(&self, event: Event) {
        match event {
            Event::DroneFound { model, mount, .. } => {
                self.state.lock().unwrap().mount = mount;
                if !self.dry_run {
                    macos::notify("Drone offload", &format!("{model} found, copying…"));
                }
            }
            Event::NothingNew { .. } => {
                if !self.dry_run {
                    macos::notify(
                        "Drone offload",
                        "Nothing new on the drone. It stays connected so you can look at it in Finder.",
                    );
                }
            }
            Event::Flights { flights } => {
                self.state.lock().unwrap().folders =
                    flights.iter().map(|f| f.folder.clone()).collect();
            }
            Event::CopyStart { destinations, .. } => {
                self.state.lock().unwrap().destinations = destinations.len();
            }
            Event::FileDone { .. } => {}
            Event::FileFailed { name, error, .. } => eprintln!("error: {name}: {error}"),
            Event::CopyProgress { .. } => {}
            Event::CopyDone {
                copied,
                bytes,
                failed,
                unique_files,
                unique_bytes,
                drives,
                ..
            } => {
                if failed == 0 && copied > 0 {
                    let st = self.state.lock().unwrap();
                    // Each file once, however many drives it is on (older senders: count copies).
                    let (files, gb_bytes) = if unique_files > 0 {
                        (unique_files, unique_bytes)
                    } else {
                        (copied, bytes)
                    };
                    let places = drives.max(st.destinations);
                    let where_to = if places > 1 {
                        format!(", each saved on {places} drives")
                    } else {
                        String::new()
                    };
                    let msg = format!(
                        "{files} files ({:.1} GB) copied and verified{where_to}. {}",
                        gb_bytes as f64 / 1e9,
                        st.folders.join(", ")
                    );
                    drop(st);
                    macos::notify("Drone offload: done", &msg);
                }
            }
            Event::WipeProgress { .. } => {}
            Event::WipeDone {
                deleted,
                bytes,
                kept,
                errors,
            } => {
                for e in &errors {
                    eprintln!("wipe error: {e}");
                }
                let mut msg = format!(
                    "Deleted {deleted} checked files ({}). Safe to unplug.",
                    space::gb(bytes)
                );
                if kept > 0 {
                    msg.push_str(&format!(" {kept} files stayed on the drone."));
                }
                self.must_see("Drone cleared", &msg);
            }
            Event::Ejected { ok: true, .. } => {
                let mount = self.state.lock().unwrap().mount.clone();
                println!("Ejected {mount}. Safe to unplug.");
            }
            Event::Ejected { ok: false, note } => {
                if let Some(n) = note {
                    eprintln!("could not eject: {n}");
                }
                self.must_see(
                    "Drone not ejected",
                    "Another app is using the drone. Eject it in Finder before unplugging.",
                );
            }
            Event::BackupDone {
                drive,
                copied,
                bytes,
                failed,
            } => {
                let errs = if failed > 0 {
                    format!(", {failed} errors (see log)")
                } else {
                    String::new()
                };
                macos::notify(
                    "Drone backup",
                    &format!(
                        "{copied} new files ({}) backed up to {drive}{errs}.",
                        space::gb(bytes)
                    ),
                );
            }
            Event::Warning { message } => macos::notify("Drone offload: heads up", &message),
            Event::Error {
                message,
                keep_drone,
            } => {
                eprintln!("error: {message}");
                if keep_drone {
                    self.must_see(
                        "Drone offload: problems",
                        &format!("{message}\n\nDo NOT clear or format the drone. See ~/Library/Logs/dji-offload.log"),
                    );
                } else {
                    macos::notify("Drone offload: problems", &message);
                }
            }
            Event::Finished { .. } => self.wait_for_alerts(),
            Event::Log { line } => println!("{line}"),
        }
    }

    fn confirm_wipe(&self, q: &WipeQuestion) -> WipeAnswer {
        if wipe::ask(q.files, q.bytes) {
            WipeAnswer::Clear { always: false }
        } else {
            WipeAnswer::Keep
        }
    }

    fn ask_jobs(&self, qs: &[JobQuestion]) -> Vec<Option<JobChoice>> {
        // The terminal dialog has no overlay choice: use the setting.
        let overlay = qs.first().is_some_and(|q| q.preset.overlay);
        let mut last = jobs::Job {
            overlay,
            ..jobs::Job::default()
        };
        qs.iter()
            .map(|q| {
                let f = &q.flight;
                let where_ = f
                    .apn
                    .as_ref()
                    .map(|a| format!("APN {a}"))
                    .unwrap_or_else(|| "no parcel".into());
                let label = format!("Flight {} on {} ({where_})", f.num, f.date);
                // Offer the previous answer as the starting pick, as before.
                let preset = if q.preset.is_later() {
                    last.clone()
                } else {
                    jobs::Job {
                        client: q.preset.client.clone(),
                        library: q.preset.library,
                        promo: q.preset.promo,
                        overlay,
                        package: None,
                    }
                };
                let mut job = jobs::ask(&label, &q.recent_clients, &preset)?;
                job.overlay = overlay;
                last = job.clone();
                Some(JobChoice {
                    client: job.client,
                    library: job.library,
                    promo: job.promo,
                    overlay: job.overlay,
                })
            })
            .collect()
    }
}
