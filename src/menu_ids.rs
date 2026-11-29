//! The ids of the menu-bar app's tray menu items.
//!
//! Kept out of `gui` (macOS only) so a test on every platform can check that
//! each menu item is described by a help page (see `help::tests`). Add the id
//! of any new item here and write its help page in `docs/help`.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

pub const SHOW_PANEL: &str = "show_panel";
pub const SHOW_MAP: &str = "show_map";
/// Grab stills… in the tray menu, and the same item in the app menu.
pub const GRAB: &str = "grab";
pub const GRAB_APP: &str = "grab_app";
/// Morning drafts… in the tray menu: the review of the overnight job.
pub const MORNING: &str = "morning";
pub const OPEN_FOLDER: &str = "open_folder";
pub const BACKUP_NOW: &str = "backup_now";
pub const LOGS_PULL: &str = "logs_pull";
pub const LOGS_CSV: &str = "logs_csv";
pub const LOGS_DIR: &str = "logs_dir";
pub const EJECT: &str = "eject";
pub const PARCELS: &str = "parcels";
pub const SETTINGS: &str = "settings";
pub const LOGIN: &str = "login";
pub const DEMO: &str = "demo";
pub const HELP: &str = "help";
pub const ABOUT: &str = "about";
pub const QUIT: &str = "quit";
/// A disabled line at the top showing what the app is doing.
pub const STATUS: &str = "status";

/// "Clear drone after copy" choices; the item ids are `wipe:<mode>`.
pub const WIPE_MODES: [&str; 3] = ["never", "ask", "always"];
pub const WIPE_PREFIX: &str = "wipe:";
/// Per-drive items are `<action>\t<path>`; these are the actions.
pub const MIRROR: &str = "mirror";
pub const SWEEP: &str = "sweep";

/// Every kind of actionable tray menu item. A per-drive item is listed by its
/// action name alone (`mirror`, `sweep`).
#[cfg_attr(not(test), allow(dead_code))] // read by the help tests
pub const MENU_IDS: &[&str] = &[
    STATUS,
    SHOW_PANEL,
    SHOW_MAP,
    GRAB,
    GRAB_APP,
    MORNING,
    OPEN_FOLDER,
    BACKUP_NOW,
    LOGS_PULL,
    LOGS_CSV,
    LOGS_DIR,
    "wipe:never",
    "wipe:ask",
    "wipe:always",
    EJECT,
    MIRROR,
    SWEEP,
    PARCELS,
    SETTINGS,
    LOGIN,
    DEMO,
    HELP,
    ABOUT,
    QUIT,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wipe_ids_follow_the_modes() {
        for m in WIPE_MODES {
            assert!(
                MENU_IDS.contains(&format!("{WIPE_PREFIX}{m}").as_str()),
                "wipe:{m} missing from MENU_IDS"
            );
        }
        assert_eq!(
            MENU_IDS
                .iter()
                .filter(|i| i.starts_with(WIPE_PREFIX))
                .count(),
            WIPE_MODES.len()
        );
    }

    #[test]
    fn ids_are_unique() {
        let mut v = MENU_IDS.to_vec();
        v.sort();
        v.dedup();
        assert_eq!(v.len(), MENU_IDS.len());
    }
}
