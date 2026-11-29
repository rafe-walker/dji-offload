//! Settings, stored as TOML next to the ledger and parcel database.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Your business details, used on client reports. Empty fields are left off.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Brand {
    pub name: String,
    pub tagline: String,
    pub url: String,
    pub phone: String,
    pub email: String,
    /// PNG or JPEG logo (square works best).
    pub logo: String,
    /// Cover/background colour, e.g. "#1B1F24".
    pub dark: String,
    /// Accent colour for rules, badges and the parcel outline, e.g. "#B08D57".
    pub accent: String,
}

impl Default for Brand {
    fn default() -> Self {
        Brand {
            name: String::new(),
            tagline: String::new(),
            url: String::new(),
            phone: String::new(),
            email: String::new(),
            logo: String::new(),
            dark: "#1B1F24".into(),
            accent: "#B08D57".into(),
        }
    }
}

/// "#C9A84C" -> [201, 168, 76].
pub fn hex_rgb(s: &str) -> Option<[u8; 3]> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Main copy, always written. Dated folders go inside.
    pub destination: PathBuf,
    /// Folder name used on marked external drives (`<drive>/<this>/<date>/...`).
    pub external_folder: String,
    /// A gap longer than this between files starts a new flight.
    pub flight_gap_minutes: i64,
    /// Consecutive geotagged files further apart than this (metres) start a
    /// new flight, so moving between properties splits the folder. 0 = off.
    pub flight_split_meters: u32,
    /// Eject the drone after a clean offload so it is safe to unplug.
    pub eject_when_done: bool,
    /// Extensions not worth copying. LRF files are DJI's low-res previews.
    pub skip_extensions: Vec<String>,
    /// Tag flights with parcel/APN, address and city from the offline database.
    pub parcels: bool,
    /// Refresh the parcel database when it is older than this (needs internet).
    pub parcel_refresh_days: i64,
    /// Where drives mount.
    pub volumes_root: PathBuf,
    /// Clear the drone after a clean offload: "never", "ask" (dialog) or "always".
    /// Files are deleted only when every connected destination has a verified copy.
    pub wipe_after_offload: String,
    /// Warn when a destination drops below this much free space.
    pub low_space_warn_gb: f64,
    /// Where backup mode looks for DJI files on this Mac.
    pub backup_scan_roots: Vec<PathBuf>,
    /// Folder created on backup drives.
    pub backup_folder: String,
    /// After an offload, ask who each new flight is for (client, library,
    /// promo): "ask" or "never". Tag later with `dji-offload tag`.
    pub ask_job: String,
    /// Long edge in pixels of the web-sized JPEGs in a client Delivery folder.
    pub delivery_long_edge: u32,
    /// Text stamped on library samples sent to prospective buyers.
    pub watermark_text: String,
    /// How many watermarked samples to make per library flight.
    pub library_sample_count: usize,
    /// Run the blur/exposure and coverage checks after each offload.
    pub field_checks: bool,
    /// Rename delivered photos by what they show (no camera file names).
    pub rename_delivery: bool,
    /// Offer parcel-boundary overlay copies of client photos (the default for
    /// each flight; the panel's "Parcel lines" toggle can change it per flight).
    pub overlay: bool,
    /// Most photos featured full-size in the client report (all are in its index).
    pub report_photos: usize,
    /// Your business, for client reports.
    pub brand: Brand,
    /// Minutes east of UTC used to show controller-log times as local time.
    /// DJI logs carry UTC only; Arizona has no daylight saving, so -420.
    pub log_utc_offset_minutes: i32,
    /// Remind to clear DJI Fly's preview cache on the controller at this many
    /// GB or more (0 turns the reminder off).
    pub rc_cache_warn_gb: f64,
    /// DJI's official D-Log M to Rec.709 `.cube` LUT, applied by `stills` to
    /// D-Log M clips. Empty = not set.
    pub dlogm_lut: String,
    /// After an offload, make a colour-corrected "Ready to edit" copy of each
    /// D-Log M clip (needs `dlogm_lut` and ffmpeg).
    pub edit_copies: bool,
    /// Let Claude (Anthropic API) pick shots and write captions: "on", "off",
    /// or "auto" (on only when an API key is set).
    pub ai: String,
    /// Model for quick questions (`see --ask`).
    pub ai_model_fast: String,
    /// Model for picking shots and writing captions.
    pub ai_model_smart: String,
    /// Stop calling the API when this month's estimated spend (USD) would pass this.
    pub ai_monthly_budget: f64,
    /// Refuse a single request estimated above this many USD.
    pub ai_per_run_budget: f64,
    /// Where `nightly` writes the morning review and its drafts. Empty = a
    /// `Drafts` folder inside `destination` (`~/Drone/Drafts` by default).
    pub drafts_dir: String,
    /// Pull flight logs automatically when the controller is plugged in
    /// (menu-bar app only).
    pub controller_auto_pull: bool,
    /// Cloudflare account id (32 hex characters; not a secret). Empty = cloud sync off.
    pub cloudflare_account: String,
    /// Cloudflare D1 database id (a UUID; not a secret).
    pub cloudflare_d1: String,
    /// R2 bucket for the website's clips (`dji-offload clips`). Empty = off.
    pub r2_bucket: String,
    /// Refuse an upload that would take the bucket past this many GB (at most 9.5).
    pub r2_cap_gb: f64,
    /// Refuse R2 Class A requests past this many a month (at most 900,000).
    pub r2_ops_cap: u64,
    /// A grid over a parcel of several separate pieces is one flight only when
    /// every piece is at most this many acres (and the gaps are small enough).
    pub mission_merge_max_acres: f64,
    /// ... and no gap between neighbouring pieces is over this many metres.
    pub mission_merge_max_gap_m: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            destination: dirs::home_dir().unwrap_or_default().join("Drone"),
            external_folder: "Drone".into(),
            flight_gap_minutes: 10,
            flight_split_meters: 500,
            eject_when_done: true,
            skip_extensions: vec!["LRF".into()],
            parcels: true,
            parcel_refresh_days: 30,
            volumes_root: PathBuf::from("/Volumes"),
            wipe_after_offload: "never".into(),
            low_space_warn_gb: 20.0,
            backup_scan_roots: vec![dirs::home_dir().unwrap_or_default()],
            backup_folder: "Drone Backup".into(),
            ask_job: "ask".into(),
            delivery_long_edge: 2560,
            watermark_text: "SAMPLE".into(),
            library_sample_count: 6,
            field_checks: true,
            rename_delivery: true,
            overlay: false,
            report_photos: 24,
            brand: Brand::default(),
            log_utc_offset_minutes: -420,
            rc_cache_warn_gb: 1.5,
            dlogm_lut: String::new(),
            edit_copies: true,
            ai: "auto".into(),
            ai_model_fast: crate::ai::DEFAULT_FAST.into(),
            ai_model_smart: crate::ai::DEFAULT_SMART.into(),
            ai_monthly_budget: 150.0,
            ai_per_run_budget: 2.0,
            drafts_dir: String::new(),
            cloudflare_account: String::new(),
            cloudflare_d1: String::new(),
            controller_auto_pull: true,
            r2_bucket: String::new(),
            r2_cap_gb: crate::clips::DEFAULT_CAP_GB,
            r2_ops_cap: crate::clips::DEFAULT_OPS_CAP,
            mission_merge_max_acres: 5.0,
            mission_merge_max_gap_m: 100.0,
        }
    }
}

/// `~/Library/Application Support/dji-offload` on macOS.
pub fn state_dir() -> Result<PathBuf> {
    let d = std::env::var_os("DJI_OFFLOAD_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::data_dir().map(|d| d.join("dji-offload")))
        .context("no data directory")?;
    fs::create_dir_all(&d)?;
    Ok(d)
}

pub fn config_path() -> Result<PathBuf> {
    Ok(state_dir()?.join("config.toml"))
}

/// `~/x` -> `<home>/x`.
fn expand_home(v: &str) -> PathBuf {
    match v.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(v),
    }
}

impl Config {
    /// The folder for morning reviews (`drafts-dir`, else `<destination>/Drafts`).
    pub fn drafts_root(&self) -> PathBuf {
        if self.drafts_dir.trim().is_empty() { self.destination.join("Drafts") } else { expand_home(self.drafts_dir.trim()) }
    }

    pub fn save(&self) -> Result<()> {
        fs::write(config_path()?, toml::to_string_pretty(self)?)?;
        Ok(())
    }

    /// Change one setting by a friendly name. Returns a confirmation line.
    pub fn set(&mut self, key: &str, value: &str) -> Result<String> {
        let yes = |v: &str| -> Result<bool> {
            match v.to_lowercase().as_str() {
                "on" | "yes" | "true" => Ok(true),
                "off" | "no" | "false" => Ok(false),
                _ => anyhow::bail!("use on or off"),
            }
        };
        let msg = match key {
            "wipe" => {
                let v = value.to_lowercase();
                if !matches!(v.as_str(), "never" | "ask" | "always") {
                    anyhow::bail!("wipe must be never, ask or always");
                }
                self.wipe_after_offload = v.clone();
                format!("Drone wipe after offload: {v}")
            }
            "gap" => {
                self.flight_gap_minutes = value.parse().context("gap is a number of minutes")?;
                format!("New flight after a gap of {} min", self.flight_gap_minutes)
            }
            "split-distance" => {
                self.flight_split_meters = value.parse().context("split-distance is a number of metres (0 turns it off)")?;
                if self.flight_split_meters == 0 {
                    "Splitting flights by distance: off".to_string()
                } else {
                    format!("New flight when files are more than {} m apart", self.flight_split_meters)
                }
            }
            "low-space" => {
                let gb: f64 = value.parse().context("low-space is a number of GB")?;
                if !gb.is_finite() || gb < 0.0 {
                    anyhow::bail!("low-space must be 0 or more GB");
                }
                self.low_space_warn_gb = gb;
                format!("Low-space warning under {} GB", self.low_space_warn_gb)
            }
            "controller-auto-pull" => {
                self.controller_auto_pull = yes(value)?;
                format!("Pull flight logs when the controller is plugged in: {}", if self.controller_auto_pull { "on" } else { "off" })
            }
            "eject" => {
                self.eject_when_done = yes(value)?;
                format!("Eject after offload: {}", if self.eject_when_done { "on" } else { "off" })
            }
            "parcels" => {
                self.parcels = yes(value)?;
                format!("Parcel tagging: {}", if self.parcels { "on" } else { "off" })
            }
            "ask-job" => {
                let v = value.to_lowercase();
                if !matches!(v.as_str(), "ask" | "never") {
                    anyhow::bail!("ask-job must be ask or never");
                }
                self.ask_job = v.clone();
                format!("Ask who each flight is for: {v}")
            }
            "watermark" => {
                self.watermark_text = value.to_string();
                format!("Library sample watermark: {value}")
            }
            "checks" => {
                self.field_checks = yes(value)?;
                format!("Blur/exposure and coverage checks: {}", if self.field_checks { "on" } else { "off" })
            }
            "rename" => {
                self.rename_delivery = yes(value)?;
                format!("Rename delivered photos by content: {}", if self.rename_delivery { "on" } else { "off" })
            }
            "overlay" => {
                self.overlay = yes(value)?;
                format!("Parcel lines on client photos: {}", if self.overlay { "on" } else { "off" })
            }
            "report-photos" => {
                self.report_photos = value.parse().context("report-photos is a number")?;
                format!("Report features up to {} photos", self.report_photos)
            }
            k if k.starts_with("brand-") => {
                let field = &k[6..];
                let v = value.to_string();
                match field {
                    "name" => self.brand.name = v,
                    "tagline" => self.brand.tagline = v,
                    "url" => self.brand.url = v,
                    "phone" => self.brand.phone = v,
                    "email" => self.brand.email = v,
                    "dark" | "accent" => {
                        if hex_rgb(&v).is_none() {
                            anyhow::bail!("colours look like #C9A84C");
                        }
                        if field == "dark" { self.brand.dark = v } else { self.brand.accent = v }
                    }
                    "logo" => {
                        let src = PathBuf::from(&v);
                        if !src.is_file() {
                            anyhow::bail!("{} is not a file", src.display());
                        }
                        let ext = src.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                        if !matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
                            anyhow::bail!("the logo must be a PNG or JPEG");
                        }
                        let dst = state_dir()?.join(format!("brand-logo.{ext}"));
                        fs::copy(&src, &dst)?;
                        self.brand.logo = dst.display().to_string();
                    }
                    _ => anyhow::bail!("brand settings: name, tagline, url, phone, email, logo, dark, accent"),
                }
                format!("Brand {field} set")
            }
            "log-utc-offset" => {
                self.log_utc_offset_minutes = value.parse().context("log-utc-offset is minutes east of UTC, e.g. -420")?;
                if !(-840..=840).contains(&self.log_utc_offset_minutes) {
                    anyhow::bail!("log-utc-offset must be between -840 and 840 minutes");
                }
                format!("Flight-log local time is UTC{:+} min", self.log_utc_offset_minutes)
            }
            "rc-cache-warn" => {
                let gb: f64 = value.parse().context("rc-cache-warn is a number of GB, e.g. 1.5 (0 = off)")?;
                if !gb.is_finite() || gb < 0.0 {
                    anyhow::bail!("rc-cache-warn must be 0 or more GB");
                }
                self.rc_cache_warn_gb = gb;
                if gb == 0.0 {
                    "Controller cache reminder is off".to_string()
                } else {
                    format!("Remind to clear the controller's DJI Fly cache at {gb} GB or more")
                }
            }
            "dlogm-lut" => {
                if value.eq_ignore_ascii_case("off") || value.eq_ignore_ascii_case("none") {
                    self.dlogm_lut.clear();
                    "D-Log M LUT cleared".to_string()
                } else {
                    let p = PathBuf::from(value);
                    if !p.is_file() || !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cube")) {
                        anyhow::bail!("{} is not a .cube file", p.display());
                    }
                    self.dlogm_lut = p.display().to_string();
                    format!("Stills from D-Log M clips use {}", self.dlogm_lut)
                }
            }
            "edit-copies" => {
                self.edit_copies = yes(value)?;
                if self.edit_copies {
                    "Ready-to-edit copies of D-Log M clips are made after each offload".to_string()
                } else {
                    "Ready-to-edit copies are off".to_string()
                }
            }
            "destination" => {
                self.destination = PathBuf::from(value);
                format!("Main copy goes to {}", self.destination.display())
            }
            "ai" => {
                let v = value.to_lowercase();
                if !matches!(v.as_str(), "on" | "off" | "auto") {
                    anyhow::bail!("ai must be on, off or auto (auto = on when an API key is set)");
                }
                self.ai = v.clone();
                format!("AI helper: {v}")
            }
            "ai-model-fast" => {
                self.ai_model_fast = crate::ai::normalise_model_setting(value)?;
                format!("Fast AI model: {}", self.ai_model_fast)
            }
            "ai-model-smart" => {
                self.ai_model_smart = crate::ai::normalise_model_setting(value)?;
                format!("Smart AI model: {}", self.ai_model_smart)
            }
            "ai-monthly-budget" => {
                let v: f64 = value.parse().context("ai-monthly-budget is a number of US dollars, e.g. 150")?;
                if !v.is_finite() || v < 0.0 {
                    anyhow::bail!("ai-monthly-budget must be 0 or more dollars");
                }
                self.ai_monthly_budget = v;
                format!("AI monthly budget: ${v:.2}")
            }
            "ai-per-run-budget" => {
                let v: f64 = value.parse().context("ai-per-run-budget is a number of US dollars, e.g. 2")?;
                if !v.is_finite() || v <= 0.0 {
                    anyhow::bail!("ai-per-run-budget must be more than 0 dollars");
                }
                self.ai_per_run_budget = v;
                format!("AI per-run limit: ${v:.2}")
            }
            "drafts-dir" => {
                let v = value.trim();
                if v.is_empty() || v.eq_ignore_ascii_case("default") {
                    self.drafts_dir = String::new();
                    format!("Drafts go to {}", self.drafts_root().display())
                } else {
                    self.drafts_dir = expand_home(v).display().to_string();
                    format!("Drafts go to {}", self.drafts_dir)
                }
            }
            "cloudflare-account" => {
                let v = value.trim();
                if v.is_empty() || v.eq_ignore_ascii_case("off") {
                    self.cloudflare_account = String::new();
                    "Cloudflare account cleared; cloud sync is off".to_string()
                } else {
                    self.cloudflare_account = crate::cloud::valid_account(v)?;
                    "Cloudflare account saved (see `dji-offload cloud status`)".to_string()
                }
            }
            "cloudflare-d1" => {
                let v = value.trim();
                if v.is_empty() || v.eq_ignore_ascii_case("off") {
                    self.cloudflare_d1 = String::new();
                    "Cloudflare D1 database cleared; cloud sync is off".to_string()
                } else {
                    self.cloudflare_d1 = crate::cloud::valid_database(v)?;
                    "Cloudflare D1 database saved (see `dji-offload cloud status`)".to_string()
                }
            }
            "r2-bucket" => {
                let v = value.trim();
                if v.is_empty() || v.eq_ignore_ascii_case("off") {
                    self.r2_bucket = String::new();
                    "R2 bucket cleared; clips are off".to_string()
                } else {
                    self.r2_bucket = crate::clips::valid_bucket(v)?;
                    format!("Clips go to the R2 bucket {} (see `dji-offload clips status`)", self.r2_bucket)
                }
            }
            "r2-cap-gb" => {
                self.r2_cap_gb = crate::clips::parse_cap_gb(value)?;
                format!("Clip uploads stop before the bucket passes {} GB", self.r2_cap_gb)
            }
            "r2-ops-cap" => {
                self.r2_ops_cap = crate::clips::parse_ops_cap(value)?;
                format!("R2 Class A requests stop at {} a month", self.r2_ops_cap)
            }
            "mission-merge-max-acres" => {
                let v: f64 = value.trim().parse().context("mission-merge-max-acres is a number of acres, e.g. 5")?;
                if !v.is_finite() || !(0.0..=640.0).contains(&v) {
                    anyhow::bail!("mission-merge-max-acres must be from 0 to 640 acres (0 = always one flight per piece)");
                }
                self.mission_merge_max_acres = v;
                format!("Grid over separate pieces: one flight when every piece is {v} acres or less (and the gaps are {} m or less)", self.mission_merge_max_gap_m)
            }
            "mission-merge-max-gap-m" => {
                let v: f64 = value.trim().parse().context("mission-merge-max-gap-m is a number of metres, e.g. 100")?;
                if !v.is_finite() || !(0.0..=1000.0).contains(&v) {
                    anyhow::bail!("mission-merge-max-gap-m must be from 0 to 1000 metres");
                }
                self.mission_merge_max_gap_m = v;
                format!("Grid over separate pieces: one flight when no gap is over {v} m (and every piece is {} acres or less)", self.mission_merge_max_acres)
            }
            _ => anyhow::bail!("unknown setting `{key}`; try wipe, ask-job, watermark, checks, rename, overlay, report-photos, brand-*, gap, split-distance, low-space, eject, parcels, log-utc-offset, rc-cache-warn, dlogm-lut, edit-copies, destination, ai, ai-model-fast, ai-model-smart, ai-monthly-budget, ai-per-run-budget, drafts-dir, cloudflare-account, cloudflare-d1, cloudflare-token, r2-bucket, r2-cap-gb, r2-ops-cap, r2-credentials, mission-merge-max-acres, mission-merge-max-gap-m or controller-auto-pull"),
        };
        self.save()?;
        Ok(msg)
    }

    pub fn load() -> Result<Self> {
        let p = config_path()?;
        if !p.exists() {
            let c = Config::default();
            fs::write(&p, toml::to_string_pretty(&c)?)?;
            return Ok(c);
        }
        let text = fs::read_to_string(&p)?;
        let c: Config = toml::from_str(&text).with_context(|| format!("reading {}", p.display()))?;
        // After an upgrade, write any new settings into the file (with their
        // defaults) so they are visible and editable.
        let full = toml::to_string_pretty(&c)?;
        let missing = full
            .lines()
            .filter_map(|l| l.split_once(" = ").map(|(k, _)| k.trim()))
            .any(|k| !text.lines().any(|l| l.trim_start().starts_with(&format!("{k} ")) || l.trim_start().starts_with(&format!("{k}="))));
        if missing {
            let _ = fs::write(&p, full);
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_fills_in_new_settings() {
        let _guard = crate::testutil::HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("DJI_OFFLOAD_HOME", d.path()) };
        fs::write(d.path().join("config.toml"), "destination = \"/tmp/x\"\nflight_gap_minutes = 12\n").unwrap();
        let c = Config::load().unwrap();
        assert_eq!((c.flight_gap_minutes, c.wipe_after_offload.as_str(), c.flight_split_meters), (12, "never", 500));
        let text = fs::read_to_string(d.path().join("config.toml")).unwrap();
        assert!(text.contains("wipe_after_offload") && text.contains("flight_gap_minutes = 12") && text.contains("flight_split_meters = 500"), "{text}");

        let mut c = Config::load().unwrap();
        c.set("wipe", "Ask").unwrap();
        assert!(c.set("wipe", "sometimes").is_err());
        c.set("eject", "off").unwrap();
        c.set("split-distance", "750").unwrap();
        assert!(c.set("split-distance", "-1").is_err());
        let mut c = Config::load().unwrap();
        assert_eq!((c.wipe_after_offload.as_str(), c.eject_when_done), ("ask", false));
        assert_eq!(c.flight_split_meters, 750);
        assert_eq!(c.rc_cache_warn_gb, 1.5);
        assert!(c.controller_auto_pull);
        c.set("controller-auto-pull", "off").unwrap();
        assert!(!c.controller_auto_pull);
        assert!(c.set("controller-auto-pull", "maybe").is_err());
        assert!(!c.overlay, "parcel lines are off by default");
        c.set("overlay", "on").unwrap();
        assert!(c.set("overlay", "maybe").is_err());
        assert!(Config::load().unwrap().overlay);
        c.set("overlay", "off").unwrap();
        assert!(!Config::load().unwrap().overlay);
        c.set("rc-cache-warn", "0").unwrap();
        assert!(c.set("rc-cache-warn", "-2").is_err());
        assert!(c.set("rc-cache-warn", "lots").is_err());
        assert_eq!(Config::load().unwrap().rc_cache_warn_gb, 0.0);

        assert_eq!((c.mission_merge_max_acres, c.mission_merge_max_gap_m), (5.0, 100.0));
        c.set("mission-merge-max-acres", "2.5").unwrap();
        c.set("mission-merge-max-gap-m", "60").unwrap();
        for (k, v) in [("mission-merge-max-acres", "-1"), ("mission-merge-max-acres", "NaN"), ("mission-merge-max-acres", "5000"), ("mission-merge-max-gap-m", "inf"), ("mission-merge-max-gap-m", "far")] {
            assert!(c.set(k, v).is_err(), "{k} {v}");
        }
        let c = Config::load().unwrap();
        assert_eq!((c.mission_merge_max_acres, c.mission_merge_max_gap_m), (2.5, 60.0));
    }
}
