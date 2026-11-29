//! Votes from the "Morning drafts" window, written as plain English lines
//! into `taste.md` (the file `ai pick` reads to learn what the user likes).
//!
//! Privacy: `taste.md` is sent to the AI with every pick request, so a line
//! names the flight by its short label (`Flight-1`) only, never the folder
//! name (which can carry a parcel number).

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::review::Review;

/// What a vote is about.
#[derive(Debug, Clone, PartialEq)]
pub enum Subject {
    /// A rendered draft: the preset and the shots it was cut from.
    Draft { preset: String, picks: Vec<String> },
    /// A picked still: the clip, time and the reason it was picked.
    Still {
        clip: String,
        t: f64,
        reason: String,
    },
}

/// `Flight-1_1827_APN-999-12-345A` -> `Flight-1`; anything else -> `flight`.
pub fn short_label(folder: &str) -> String {
    let head = folder.split('_').next().unwrap_or("");
    let ok = head
        .strip_prefix("Flight-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if ok {
        head.to_string()
    } else {
        "flight".to_string()
    }
}

/// One line of free text made safe for a one-line file: no control
/// characters, collapsed spaces, at most 200 characters.
pub fn clean_note(s: &str) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let words: Vec<&str> = flat.split_whitespace().collect();
    words.join(" ").chars().take(200).collect()
}

/// `2026-11-29 flight Flight-1: liked orbit 0001-03 (golden hour, slow)`.
pub fn line(date: &str, flight_folder: &str, liked: bool, subject: &Subject, note: &str) -> String {
    let verb = if liked { "liked" } else { "disliked" };
    let what = match subject {
        Subject::Draft { preset, picks } if picks.is_empty() => format!("the {preset} draft"),
        Subject::Draft { preset, picks } => format!("the {preset} draft ({})", picks.join(", ")),
        Subject::Still { clip, t, reason } if reason.trim().is_empty() => {
            format!("the still from {clip} at {t:.1}s")
        }
        Subject::Still { clip, t, reason } => {
            format!("the still from {clip} at {t:.1}s ({})", clean_note(reason))
        }
    };
    let note = clean_note(note);
    let tail = if note.is_empty() {
        String::new()
    } else {
        format!(" - note: {note}")
    };
    format!(
        "{date} flight {}: {verb} {what}{tail}",
        short_label(flight_folder)
    )
}

/// Append one line (adding a newline first if the file does not end in one).
pub fn append(path: &Path, line: &str) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let needs_nl = std::fs::read(path)
        .map(|b| !b.is_empty() && !b.ends_with(b"\n"))
        .unwrap_or(false);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    if needs_nl {
        f.write_all(b"\n")?;
    }
    f.write_all(line.as_bytes())?;
    f.write_all(b"\n")?;
    Ok(())
}

/// What the page sends: which flight, draft or still (by position in the
/// review the window was opened on), up or down, and an optional note.
#[derive(Debug, Deserialize)]
struct VoteMsg {
    t: String,
    f: usize,
    k: String,
    i: usize,
    v: String,
    #[serde(default)]
    note: String,
}

/// Turn a page message into a taste line. Everything but the verdict and the
/// note comes from the review itself, never from the page.
pub fn vote_line(review: &Review, body: &str) -> Result<String> {
    if body.len() > 4096 {
        bail!("vote message too long");
    }
    let m: VoteMsg = serde_json::from_str(body).context("not a vote message")?;
    if m.t != "vote" {
        bail!("not a vote");
    }
    let liked = match m.v.as_str() {
        "up" => true,
        "down" => false,
        _ => bail!("vote must be up or down"),
    };
    let fl = review.flights.get(m.f).context("no such flight")?;
    let subject = match m.k.as_str() {
        "draft" => {
            let d = fl.drafts.get(m.i).context("no such draft")?;
            Subject::Draft {
                preset: d.preset.clone(),
                picks: d.picks.clone(),
            }
        }
        "still" => {
            let s = fl.stills.get(m.i).context("no such still")?;
            Subject::Still {
                clip: s.clip.clone(),
                t: s.t,
                reason: s.reason.clone(),
            }
        }
        _ => bail!("unknown item kind"),
    };
    Ok(line(&review.date, &fl.name, liked, &subject, &m.note))
}
