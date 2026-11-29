//! The stills grabbed and clips cut in one window session, with remove and
//! undo.
//!
//! Nothing is ever deleted: removing a still (⌫, or undoing its grab) moves
//! the file into a `.removed` folder beside it, and undo moves it back.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Grabs this close (in frames) to an earlier one in the same clip are the
/// same still.
pub const DUP_FRAMES: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Saving,
    Saved,
    Failed,
    Removed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Grab {
    pub gid: u64,
    pub clip: usize,
    pub n: u64,
    /// The last frame, for a clip; `None` for a still.
    pub to: Option<u64>,
    pub path: PathBuf,
    pub state: State,
    /// Removed while still saving: put away once the file exists.
    remove_when_saved: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Grabbed(u64),
    Removed(u64),
}

/// What changed, for the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The still is gone from the tray (its file in `.removed`).
    Removed(u64),
    /// The still is back.
    Restored(u64),
}

#[derive(Debug, Default)]
pub struct Session {
    pub grabs: Vec<Grab>,
    undo: Vec<Action>,
    next: u64,
}

/// Where a removed still goes: `<dir>/.removed/<name>`.
pub fn removed_path(p: &Path) -> PathBuf {
    let dir = p.parent().unwrap_or(Path::new("."));
    dir.join(".removed").join(p.file_name().unwrap_or_default())
}

fn put_away(p: &Path) -> Result<()> {
    if !p.exists() {
        return Ok(());
    }
    let to = removed_path(p);
    fs::create_dir_all(to.parent().unwrap_or(Path::new(".")))?;
    fs::rename(p, &to).with_context(|| format!("moving {} aside", p.display()))
}

fn bring_back(p: &Path) -> Result<()> {
    let from = removed_path(p);
    if from.exists() && !p.exists() {
        fs::rename(&from, p).with_context(|| format!("restoring {}", p.display()))?;
    }
    Ok(())
}

impl Session {
    fn get(&mut self, gid: u64) -> Option<&mut Grab> {
        self.grabs.iter_mut().find(|g| g.gid == gid)
    }

    /// The live still within [`DUP_FRAMES`] of frame `n` of `clip`, if any.
    pub fn dup_of(&self, clip: usize, n: u64) -> Option<u64> {
        self.grabs.iter().find(|g| g.clip == clip && g.to.is_none() && g.is_live() && g.n.abs_diff(n) <= DUP_FRAMES).map(|g| g.gid)
    }

    /// The live clip of `clip` whose ends are both within [`DUP_FRAMES`] of
    /// `a` and `b`, if any.
    pub fn dup_of_cut(&self, clip: usize, a: u64, b: u64) -> Option<u64> {
        self.grabs.iter().find(|g| g.clip == clip && g.is_live() && g.to.is_some_and(|t| t.abs_diff(b) <= DUP_FRAMES) && g.n.abs_diff(a) <= DUP_FRAMES).map(|g| g.gid)
    }

    /// A path no live or removed grab of this session uses.
    pub fn taken(&self, p: &Path) -> bool {
        self.grabs.iter().any(|g| g.path == p && g.state != State::Failed)
    }

    /// A new still being saved to `path`.
    pub fn begin(&mut self, clip: usize, n: u64, path: PathBuf) -> u64 {
        self.push(clip, n, None, path)
    }

    /// A new clip (frames `a..=b`) being cut to `path`.
    pub fn begin_cut(&mut self, clip: usize, a: u64, b: u64, path: PathBuf) -> u64 {
        self.push(clip, a, Some(b), path)
    }

    fn push(&mut self, clip: usize, n: u64, to: Option<u64>, path: PathBuf) -> u64 {
        self.next += 1;
        let gid = self.next;
        self.grabs.push(Grab { gid, clip, n, to, path, state: State::Saving, remove_when_saved: false });
        self.undo.push(Action::Grabbed(gid));
        gid
    }

    /// The file is written. Returns a change when it was removed meanwhile.
    pub fn saved(&mut self, gid: u64) -> Result<Option<Change>> {
        let Some(g) = self.get(gid) else { return Ok(None) };
        if g.remove_when_saved {
            g.remove_when_saved = false;
            g.state = State::Removed;
            put_away(&g.path)?;
            return Ok(Some(Change::Removed(gid)));
        }
        if g.state == State::Saving {
            g.state = State::Saved;
        }
        Ok(None)
    }

    pub fn failed(&mut self, gid: u64) {
        if let Some(g) = self.get(gid) {
            g.state = State::Failed;
        }
        self.undo.retain(|a| *a != Action::Grabbed(gid));
    }

    fn take_out(&mut self, gid: u64) -> Result<Option<Change>> {
        let Some(g) = self.get(gid) else { return Ok(None) };
        match g.state {
            State::Saved => {
                put_away(&g.path)?;
                g.state = State::Removed;
            }
            State::Saving => {
                g.remove_when_saved = true;
                g.state = State::Removed;
            }
            State::Failed | State::Removed => return Ok(None),
        }
        Ok(Some(Change::Removed(gid)))
    }

    /// The newest still in the tray.
    pub fn last_live(&self) -> Option<u64> {
        self.grabs.iter().rev().find(|g| matches!(g.state, State::Saving | State::Saved)).map(|g| g.gid)
    }

    /// ⌫ on `gid` (or the newest still).
    pub fn remove(&mut self, gid: Option<u64>) -> Result<Option<Change>> {
        let Some(gid) = gid.or_else(|| self.last_live()) else { return Ok(None) };
        let c = self.take_out(gid)?;
        if c.is_some() {
            self.undo.push(Action::Removed(gid));
        }
        Ok(c)
    }

    /// ⌘Z: take back the last grab or removal.
    pub fn undo(&mut self) -> Result<Option<Change>> {
        while let Some(a) = self.undo.pop() {
            match a {
                Action::Grabbed(gid) => {
                    if let Some(c) = self.take_out(gid)? {
                        return Ok(Some(c));
                    }
                }
                Action::Removed(gid) => {
                    let Some(g) = self.get(gid) else { continue };
                    if g.state != State::Removed {
                        continue;
                    }
                    if g.remove_when_saved {
                        // still saving: just keep it
                        g.remove_when_saved = false;
                        g.state = State::Saving;
                    } else {
                        bring_back(&g.path)?;
                        g.state = State::Saved;
                    }
                    return Ok(Some(Change::Restored(gid)));
                }
            }
        }
        Ok(None)
    }

    /// Stills and clips in the tray.
    pub fn live(&self) -> usize {
        self.grabs.iter().filter(|g| g.is_live()).count()
    }
}

impl Grab {
    fn is_live(&self) -> bool {
        matches!(self.state, State::Saving | State::Saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(d: &Path, name: &str) -> PathBuf {
        let p = d.join(name);
        fs::write(&p, b"jpeg").unwrap();
        p
    }

    #[test]
    fn grab_remove_undo() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        let a = s.begin(0, 100, d.path().join("a.jpg"));
        let b = s.begin(0, 300, d.path().join("b.jpg"));
        file(d.path(), "a.jpg");
        file(d.path(), "b.jpg");
        assert_eq!(s.saved(a).unwrap(), None);
        assert_eq!(s.saved(b).unwrap(), None);
        assert_eq!(s.live(), 2);
        // duplicates: same clip within 2 frames
        assert_eq!(s.dup_of(0, 102), Some(a));
        assert_eq!(s.dup_of(0, 103), None);
        assert_eq!(s.dup_of(1, 100), None);

        // ⌫ with nothing selected takes the newest
        assert_eq!(s.remove(None).unwrap(), Some(Change::Removed(b)));
        assert!(!d.path().join("b.jpg").exists());
        assert!(d.path().join(".removed/b.jpg").exists());
        assert_eq!(s.dup_of(0, 300), None);
        // ⌘Z brings it back
        assert_eq!(s.undo().unwrap(), Some(Change::Restored(b)));
        assert!(d.path().join("b.jpg").exists() && !d.path().join(".removed/b.jpg").exists());
        // ⌘Z again: undoes the grab of b (moved aside, not deleted), then a
        assert_eq!(s.undo().unwrap(), Some(Change::Removed(b)));
        assert!(d.path().join(".removed/b.jpg").exists());
        assert_eq!(s.undo().unwrap(), Some(Change::Removed(a)));
        assert_eq!(s.undo().unwrap(), None);
        assert_eq!(s.live(), 0);
        assert_eq!(s.remove(None).unwrap(), None);
    }

    #[test]
    fn removed_while_saving() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        let a = s.begin(2, 10, d.path().join("a.jpg"));
        assert_eq!(s.remove(Some(a)).unwrap(), Some(Change::Removed(a)));
        assert_eq!(s.live(), 0);
        // the file lands afterwards and is put away at once
        file(d.path(), "a.jpg");
        assert_eq!(s.saved(a).unwrap(), Some(Change::Removed(a)));
        assert!(d.path().join(".removed/a.jpg").exists() && !d.path().join("a.jpg").exists());
        // undo restores it
        assert_eq!(s.undo().unwrap(), Some(Change::Restored(a)));
        assert!(d.path().join("a.jpg").exists());

        // undo before the save finishes keeps it
        let b = s.begin(2, 50, d.path().join("b.jpg"));
        s.remove(Some(b)).unwrap();
        assert_eq!(s.undo().unwrap(), Some(Change::Restored(b)));
        file(d.path(), "b.jpg");
        assert_eq!(s.saved(b).unwrap(), None);
        assert!(d.path().join("b.jpg").exists());
    }

    #[test]
    fn failed_grabs_drop_out_of_undo() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        let a = s.begin(0, 1, d.path().join("a.jpg"));
        file(d.path(), "a.jpg");
        s.saved(a).unwrap();
        let b = s.begin(0, 9, d.path().join("b.jpg"));
        s.failed(b);
        assert_eq!(s.dup_of(0, 9), None);
        assert!(!s.taken(&d.path().join("b.jpg")));
        assert!(s.taken(&d.path().join("a.jpg")));
        // undo skips the failed one and takes back a
        assert_eq!(s.undo().unwrap(), Some(Change::Removed(a)));
        assert_eq!(removed_path(Path::new("/x/Stills/a.jpg")), Path::new("/x/Stills/.removed/a.jpg"));
    }

    #[test]
    fn clips_share_the_tray_and_undo() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Session::default();
        let st = s.begin(0, 100, d.path().join("s.jpg"));
        let c = s.begin_cut(0, 90, 400, d.path().join("c.mp4"));
        file(d.path(), "s.jpg");
        file(d.path(), "c.mp4");
        s.saved(st).unwrap();
        s.saved(c).unwrap();
        assert_eq!(s.live(), 2);
        // a still and a clip never count as each other's duplicate
        assert_eq!(s.dup_of(0, 90), None);
        assert_eq!(s.dup_of(0, 100), Some(st));
        assert_eq!(s.dup_of_cut(0, 91, 402), Some(c));
        assert_eq!(s.dup_of_cut(0, 91, 410), None);
        assert_eq!(s.dup_of_cut(1, 90, 400), None);
        assert_eq!(s.dup_of_cut(0, 100, 100), None);
        // ⌫ takes the newest (the clip) aside; ⌘Z brings it back
        assert_eq!(s.remove(None).unwrap(), Some(Change::Removed(c)));
        assert!(d.path().join(".removed/c.mp4").exists());
        assert_eq!(s.dup_of_cut(0, 90, 400), None);
        assert_eq!(s.undo().unwrap(), Some(Change::Restored(c)));
        assert!(d.path().join("c.mp4").exists());
    }
}
