//! One complete offload run, driven through a [`Ui`]: find the drone, copy
//! and check, ask before clearing, eject, label the flights, sweep backups.
//! Both front ends call this: `dji-offload run` (Terminal and
//! notifications) and `dji-offload menubar` (panel, menu-bar icon, map).

use std::path::PathBuf;

use anyhow::Result;

use crate::events::Ui;

#[derive(Clone, Debug, Default)]
pub struct RunOpts {
    /// A specific mount point instead of looking under the volumes root.
    pub source: Option<PathBuf>,
    pub dry_run: bool,
    pub no_eject: bool,
    /// Started automatically (launchd or the menu-bar watcher), not by hand.
    pub auto: bool,
}

/// Placeholder until the engine is wired to the [`Ui`] contract.
pub fn run(opts: &RunOpts, ui: &dyn Ui) -> Result<()> {
    let _ = (opts, ui);
    anyhow::bail!("pipeline::run is not wired up yet")
}
