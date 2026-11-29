//! The contract between the engine (find, copy, check, clear, tag) and
//! whatever shows it: Terminal and notifications, or the macOS panel,
//! menu-bar icon and live map.
//!
//! The engine only ever talks to a [`Ui`]: it reports progress with
//! [`Ui::emit`] and asks its two questions (clear the drone? what were these
//! flights for?) with [`Ui::confirm_wipe`] and [`Ui::ask_jobs`]. A `Ui` is
//! called from the engine's thread and may block while it waits for an
//! answer. Events are plain data and serialise to JSON for the web views
//! (`{"type":"file_done", ...}`).
//!
//! Nothing here names the aircraft maker: `model` is shown only on the
//! operator's own Mac, never in client files.

use serde::{Deserialize, Serialize};

/// One copy destination: the main folder on the Mac or a marked backup drive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Destination {
    /// "Mac" for the main folder, else the drive's volume name.
    pub label: String,
    pub path: String,
    pub is_backup: bool,
}

/// A flight the new files belong to, and where it was flown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FlightInfo {
    /// Stable within a run: index into the `flights` list of [`Event::Flights`].
    pub index: usize,
    /// e.g. "2026-11-28"
    pub date: String,
    pub num: u32,
    /// Local times, "16:18".
    pub start: String,
    pub end: String,
    /// New files in this run, by kind.
    pub photos: usize,
    pub videos: usize,
    pub other: usize,
    pub bytes: u64,
    /// Folder under the destination, e.g. "2026-11-28/Flight-2_1651_APN-999-40-118B".
    pub folder: String,
    pub apn: Option<String>,
    /// Street address of the main parcel, if it has one.
    pub address: Option<String>,
    pub acres: Option<f64>,
    /// Incorporated city or town, only when the flight is inside its limits.
    pub city: Option<String>,
    /// Always set when parcels are on, e.g. "Cochise County".
    pub county: Option<String>,
    /// Mean position (lat, lon) of the geotagged files.
    pub centre: Option<(f64, f64)>,
    /// Outline of the main parcel as rings of (lon, lat), for the map.
    pub parcel_rings: Vec<Vec<(f64, f64)>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Photo,
    Video,
    Other,
}

/// What a [`Event::CopyProgress`] is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyPhase {
    /// Reading the drone and writing the copy.
    Copy,
    /// Reading the copy back to compare it.
    Check,
}

/// Everything the engine reports, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A drone or card was found and scanned.
    DroneFound {
        model: String,
        mount: String,
        files: usize,
        new_files: usize,
        new_bytes: u64,
    },
    /// Nothing new on it. The drone is left mounted.
    NothingNew {
        model: String,
        files_on_drone: usize,
    },
    /// New files sorted into flights and matched to parcels.
    Flights { flights: Vec<FlightInfo> },
    /// Copying starts. Totals cover every destination.
    CopyStart {
        destinations: Vec<Destination>,
        total_files: usize,
        total_bytes: u64,
    },
    /// One file copied to one destination and checked (hash matched).
    FileDone {
        dest: usize,
        flight: usize,
        name: String,
        kind: Kind,
        bytes: u64,
        /// Running totals across all destinations.
        done_files: usize,
        done_bytes: u64,
        lat: Option<f64>,
        lon: Option<f64>,
        /// Camera heading in degrees from north, height above take-off (m),
        /// when the file carries them.
        yaw: Option<f64>,
        alt_m: Option<f64>,
    },
    FileFailed {
        dest: usize,
        name: String,
        error: String,
    },
    /// Live progress inside one file (at most ~4 per second), so a large
    /// video does not look stuck. Sent between `CopyStart` and `FileDone`.
    CopyProgress {
        dest: usize,
        flight: usize,
        name: String,
        phase: CopyPhase,
        /// Bytes of this file done in this pass, and the pass's size.
        pass_done: u64,
        pass_total: u64,
        /// The file's size.
        file_bytes: u64,
        /// Running total of finished files across destinations (as in `FileDone`).
        done_bytes: u64,
    },
    /// All destinations done. `copied`/`bytes` count every copy (one per
    /// destination); the `unique_*` fields count each file once.
    CopyDone {
        copied: usize,
        bytes: u64,
        already_there: usize,
        failed: usize,
        seconds: f64,
        /// Different files saved (a file on two drives counts once); 0 from older senders.
        #[serde(default)]
        unique_files: usize,
        /// Size of those files, each counted once.
        #[serde(default)]
        unique_bytes: u64,
        /// Destinations the run copied to.
        #[serde(default)]
        drives: usize,
    },
    /// Clearing the drone (only files checked on every destination).
    WipeProgress { deleted: usize, total: usize },
    WipeDone {
        deleted: usize,
        bytes: u64,
        kept: usize,
        errors: Vec<String>,
    },
    /// The drone was ejected, or could not be (note says why).
    Ejected { ok: bool, note: Option<String> },
    /// Backup sweep of loose drone files on the Mac onto a marked drive.
    BackupDone {
        drive: String,
        copied: usize,
        bytes: u64,
        failed: usize,
    },
    /// Low space and other non-fatal notices.
    Warning { message: String },
    /// Something failed. When `keep_drone` is true the drone must not be cleared.
    Error { message: String, keep_drone: bool },
    /// The run is over. The panel switches to its final state and stays.
    Finished { safe_to_unplug: bool },
    /// Free-form line for the live log.
    Log { line: String },
}

/// What the engine asks before clearing the drone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WipeQuestion {
    pub files: usize,
    pub bytes: u64,
    pub photos: usize,
    pub videos: usize,
    pub flights: usize,
    /// Per destination: (label, files checked there, files planned).
    pub checked: Vec<(String, usize, usize)>,
    /// Files that will stay on the drone, with the reason.
    pub kept: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum WipeAnswer {
    Keep,
    /// `always`: also switch the setting to always clear after a fully checked copy.
    Clear {
        always: bool,
    },
}

/// One flight to label after the copy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobQuestion {
    pub flight: FlightInfo,
    /// What the flight is already tagged as, if anything.
    pub preset: JobChoice,
    /// Recent client names, newest first, for quick picks.
    pub recent_clients: Vec<String>,
}

/// Client, library and promo can be combined; all empty means "decide later".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobChoice {
    pub client: Option<String>,
    pub library: bool,
    pub promo: bool,
    /// Also write parcel-boundary copies of the client photos.
    #[serde(default)]
    pub overlay: bool,
}

impl JobChoice {
    pub fn is_later(&self) -> bool {
        self.client.is_none() && !self.library && !self.promo
    }
}

/// Whoever shows the engine's progress. Implementations must be cheap in
/// `emit` (the engine calls it for every file) and may block in the two
/// questions.
pub trait Ui: Send + Sync {
    fn emit(&self, event: Event);
    fn confirm_wipe(&self, q: &WipeQuestion) -> WipeAnswer;
    /// One answer per question, same order. `None` = no answer (later).
    fn ask_jobs(&self, qs: &[JobQuestion]) -> Vec<Option<JobChoice>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_serialise_with_a_type_tag() {
        let e = Event::WipeDone {
            deleted: 217,
            bytes: 3_100_000_000,
            kept: 0,
            errors: vec![],
        };
        let j = serde_json::to_string(&e).unwrap();
        assert!(j.starts_with(r#"{"type":"wipe_done""#), "{j}");
        let back: Event = serde_json::from_str(&j).unwrap();
        assert_eq!(back, e);
        let a = serde_json::to_string(&WipeAnswer::Clear { always: false }).unwrap();
        assert_eq!(a, r#"{"answer":"clear","always":false}"#);
    }

    #[test]
    fn job_choice_overlay_is_optional_in_json() {
        // Answers from older panels carry no `overlay`.
        let c: JobChoice =
            serde_json::from_str(r#"{"client":"Example Realty","library":false,"promo":false}"#)
                .unwrap();
        assert!(!c.overlay && !c.is_later());
        let c: JobChoice =
            serde_json::from_str(r#"{"client":null,"library":false,"promo":false,"overlay":true}"#)
                .unwrap();
        assert!(c.overlay && c.is_later(), "overlay alone is not a tag");
    }
}
