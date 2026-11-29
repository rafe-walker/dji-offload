//! Tells you when the aircraft, the controller or the DJI Fly app is behind.
//!
//! Installed versions come from what we already have: the newest decoded
//! flight log (aircraft and controller firmware, DJI Fly version), or the
//! controller's own version string over USB. Latest versions come from DJI's
//! Mavic 4 Pro release-notes PDF, fetched at most once a week and cached.
//!
//! DJI does not offer a feed or a public JSON API (checked 2026-11, see
//! issue #31). Where the notes are found, in order:
//!
//! 1. `firmware-notes-url` setting: if set, it is always used and nothing
//!    else is tried.
//! 2. Release-notes PDF links in the downloads page (it is drawn by script and
//!    often region-gated, so usually none; escaped JSON links count too).
//! 3. A bounded probe of the old date-named pattern
//!    (`.../mavic-4-pro/20260430UM/DJI_Mavic_4_Pro_Release_Notes_en_20260430.pdf`):
//!    at most [`PROBE_MAX`] HEAD requests per check, never a crawl. Newer notes
//!    live under an unguessable folder on another host, so this can miss them.
//!
//! Whatever cannot be read is reported as "couldn't check"; nothing is ever
//! called up to date without evidence.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{Datelike, Duration as Days, Local, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::config::{Config, state_dir};

const DOWNLOADS_PAGE: &str = "https://www.dji.com/downloads/products/mavic-4-pro";
const NOTES_BASE: &str = "https://dl.djicdn.com/downloads/mavic-4-pro/";
/// Hosts whose release-notes links in the page are trusted.
const NOTES_HOSTS: [&str; 2] = ["djicdn.com", "dji.com"];
/// First release-notes date we know of; probing never goes earlier.
const PROBE_START: (i32, u32, u32) = (2026, 4, 30);
/// The most days probed (one HEAD each) in one check: a week plus a day ahead.
pub const PROBE_MAX: i64 = 8;
const WEEK: i64 = 7 * 24 * 3600;
const DAY: i64 = 24 * 3600;
/// Release notes older than this cannot prove anything is up to date.
const STALE_DAYS: i64 = 90;

// ---------------------------------------------------------------- versions

/// "v01.00.0900", "1.21.2", "10.0.9.0" -> numbers. Two to four parts.
pub fn parse_version(s: &str) -> Option<Vec<u32>> {
    let t = s.trim().trim_start_matches(['v', 'V']);
    let parts: Vec<u32> = t.split('.').map(|p| if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) { p.parse().ok() } else { None }).collect::<Option<_>>()?;
    (2..=4).contains(&parts.len()).then_some(parts)
}

/// DJI firmware: the release notes write `v01.00.0900` and the flight log
/// writes `1.0.9.0`. A last part of four digits is two numbers glued together,
/// so both become `[1, 0, 9, 0]`.
pub fn fw_version(s: &str) -> Option<Vec<u32>> {
    let t = s.trim().trim_start_matches(['v', 'V']);
    let mut v = parse_version(t)?;
    if v.len() == 3 {
        let last = t.rsplit('.').next().unwrap_or("");
        if last.len() == 4 {
            let n = v.pop()?;
            v.push(n / 100);
            v.push(n % 100);
        }
    }
    Some(v)
}

/// Missing trailing parts count as zero.
pub fn cmp_versions(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
    for i in 0..a.len().max(b.len()) {
        let o = a.get(i).copied().unwrap_or(0).cmp(&b.get(i).copied().unwrap_or(0));
        if o != std::cmp::Ordering::Equal {
            return o;
        }
    }
    std::cmp::Ordering::Equal
}

/// `[1, 0, 9, 0]` -> "v01.00.0900"; anything else is dotted as it is.
fn show_fw(v: &[u32]) -> String {
    match v {
        [a, b, c, d] => format!("v{a:02}.{b:02}.{c:02}{d:02}"),
        _ => format!("v{}", v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".")),
    }
}

fn show_plain(v: &[u32]) -> String {
    format!("v{}", v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("."))
}

// ---------------------------------------------------------- release notes

/// One dated block of DJI's release notes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Release {
    /// `YYYY-MM-DD`.
    pub date: String,
    #[serde(default)]
    pub aircraft: Option<String>,
    #[serde(default)]
    pub rc2: Option<String>,
    #[serde(default)]
    pub rc_pro2: Option<String>,
    #[serde(default)]
    pub fly: Option<String>,
}

/// Drop HTML tags and common entities so the same parser reads a page or a PDF.
pub fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ")
}

/// The version that follows `label` (matched with all spaces removed, so odd
/// line breaks or spacing in the source do not matter).
fn value_after(chunk: &str, label: &str) -> Option<String> {
    let at = chunk.find(label)? + label.len();
    let rest = &chunk[at..];
    let rest = rest.strip_prefix(['v', 'V']).unwrap_or(rest);
    let mut end = 0;
    let mut dots = 0;
    for (i, c) in rest.char_indices() {
        if c.is_ascii_digit() {
            end = i + 1;
        } else if c == '.' && end == i && i > 0 {
            dots += 1;
        } else {
            break;
        }
    }
    let v = rest[..end].trim_end_matches('.');
    (dots >= 1 && !v.is_empty()).then(|| format!("v{v}"))
}

/// Every dated block found in the text, in the order they appear.
pub fn parse_release_text(text: &str) -> Vec<Release> {
    let compact: String = strip_markup(text).chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = Vec::new();
    let marks: Vec<usize> = compact.match_indices("Date:").map(|(i, _)| i).collect();
    for (n, &at) in marks.iter().enumerate() {
        let end = marks.get(n + 1).copied().unwrap_or(compact.len());
        let chunk = &compact[at..end];
        let Some(date) = date_after(&chunk["Date:".len()..]) else { continue };
        let r = Release {
            date,
            aircraft: value_after(chunk, "AircraftFirmware:"),
            rc2: value_after(chunk, "DJIRC2RemoteControllerFirmware:"),
            rc_pro2: value_after(chunk, "DJIRCPro2RemoteControllerFirmware:"),
            fly: value_after(chunk, "DJIFlyApp:"),
        };
        if r.aircraft.is_some() || r.rc2.is_some() || r.rc_pro2.is_some() || r.fly.is_some() {
            out.push(r);
        }
    }
    out
}

/// `2026.04.30` or `2026-04-30` at the start of `s`.
fn date_after(s: &str) -> Option<String> {
    let b: Vec<char> = s.chars().take(10).collect();
    if b.len() < 10 {
        return None;
    }
    let t: String = b.iter().collect();
    let t = t.replace(['.', '/'], "-");
    NaiveDate::parse_from_str(&t, "%Y-%m-%d").ok().map(|d| d.to_string())
}

/// The newest block.
pub fn newest(releases: &[Release]) -> Option<&Release> {
    releases.iter().max_by(|a, b| a.date.cmp(&b.date))
}

/// The day a version first appears in the notes.
fn released_on(releases: &[Release], get: fn(&Release) -> Option<&String>, version: &str) -> Option<String> {
    let want = fw_version(version)?;
    releases
        .iter()
        .filter(|r| get(r).and_then(|v| fw_version(v)).is_some_and(|v| cmp_versions(&v, &want).is_eq()))
        .map(|r| r.date.clone())
        .min()
}

// ------------------------------------------------------------ PDF to text

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// The text of a simple PDF, pulled from its zlib-compressed page streams.
/// Only plain `Tj`/`TJ` strings are read (what Word-made PDFs use); anything
/// else yields nothing, and the caller then says it could not check.
pub fn pdf_text(pdf: &[u8]) -> Option<String> {
    let mut out = String::new();
    let mut at = 0;
    while let Some(s) = find(pdf, b"stream", at) {
        at = s + 6;
        if s >= 3 && &pdf[s - 3..s] == b"end" {
            continue;
        }
        let mut start = s + 6;
        if pdf.get(start) == Some(&b'\r') {
            start += 1;
        }
        if pdf.get(start) == Some(&b'\n') {
            start += 1;
        }
        let Some(end) = find(pdf, b"endstream", start) else { break };
        at = end + 9;
        let Ok(data) = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&pdf[start..end], 32 << 20) else { continue };
        // Page drawing commands are plain ASCII; fonts and images are binary.
        let ascii = data.iter().filter(|b| b.is_ascii()).count();
        if ascii * 100 >= data.len() * 97 && find(&data, b"BT", 0).is_some() && (find(&data, b"Tj", 0).is_some() || find(&data, b"TJ", 0).is_some()) {
            content_text(&data, &mut out);
        }
    }
    (!out.trim().is_empty()).then_some(out)
}

/// Strings from one page's drawing commands; a new line on every move down.
fn content_text(d: &[u8], out: &mut String) {
    let mut i = 0;
    let mut nums: Vec<f64> = Vec::new();
    while i < d.len() {
        match d[i] {
            b'(' => {
                i += 1;
                let mut depth = 1;
                while i < d.len() {
                    match d[i] {
                        b'\\' if i + 1 < d.len() => {
                            i += 1;
                            match d[i] {
                                b'n' | b'r' => out.push('\n'),
                                b't' => out.push(' '),
                                b'0'..=b'7' => {
                                    let mut v = 0u32;
                                    let mut k = 0;
                                    while k < 3 && i < d.len() && (b'0'..=b'7').contains(&d[i]) {
                                        v = v * 8 + (d[i] - b'0') as u32;
                                        i += 1;
                                        k += 1;
                                    }
                                    i -= 1;
                                    out.push(char::from_u32(v).unwrap_or(' '));
                                }
                                c => out.push(c as char),
                            }
                        }
                        b'(' => {
                            depth += 1;
                            out.push('(');
                        }
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                            out.push(')');
                        }
                        c => out.push(c as char),
                    }
                    i += 1;
                }
                i += 1;
                nums.clear();
            }
            b'0'..=b'9' | b'-' | b'+' | b'.' => {
                let s = i;
                while i < d.len() && matches!(d[i], b'0'..=b'9' | b'-' | b'+' | b'.') {
                    i += 1;
                }
                if let Ok(v) = std::str::from_utf8(&d[s..i]).unwrap_or("").parse::<f64>() {
                    nums.push(v);
                }
            }
            c if c.is_ascii_alphabetic() || c == b'*' || c == b'\'' => {
                let s = i;
                while i < d.len() && (d[i].is_ascii_alphanumeric() || d[i] == b'*' || d[i] == b'\'' || d[i] == b'"') {
                    i += 1;
                }
                match &d[s..i] {
                    b"Td" | b"TD" if nums.len() >= 2 => {
                        let (x, y) = (nums[nums.len() - 2], nums[nums.len() - 1]);
                        if y.abs() > 0.2 {
                            out.push('\n');
                        } else if x.abs() > 4.0 {
                            out.push(' ');
                        }
                    }
                    b"T*" | b"'" | b"ET" | b"BT" => out.push('\n'),
                    _ => {}
                }
                nums.clear();
            }
            _ => i += 1,
        }
    }
}

// ------------------------------------------------------------------ cache

/// Where the release notes came from, shown in the `firmware` answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// The `firmware-notes-url` setting.
    Setting,
    /// A link in DJI's downloads page.
    Page,
    /// The bounded probe of the date-named PDF address.
    Probe,
    /// Older caches, or nothing found yet.
    #[default]
    #[serde(other)]
    Unknown,
}

impl Source {
    fn phrase(self) -> Option<&'static str> {
        match self {
            Source::Unknown => None,
            Source::Setting => Some("the address in your firmware-notes-url setting"),
            Source::Page => Some("a link on DJI's downloads page"),
            Source::Probe => Some("checking DJI's download server for recent dates"),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Cache {
    /// Unix time of the last good check.
    #[serde(default)]
    pub checked_at: i64,
    /// Unix time of the last try, good or not (a failure waits a day).
    #[serde(default)]
    pub attempted_at: i64,
    /// Days up to here have been probed for new notes (`YYYY-MM-DD`).
    #[serde(default)]
    pub probed_through: String,
    #[serde(default)]
    pub notes_url: String,
    /// How `notes_url` was found.
    #[serde(default)]
    pub source: Source,
    #[serde(default)]
    pub releases: Vec<Release>,
    /// What we already told you about: component -> version.
    #[serde(default)]
    pub notified: BTreeMap<String, String>,
}

fn cache_path() -> Result<std::path::PathBuf> {
    Ok(state_dir()?.join("firmware.json"))
}

pub fn load_cache(p: &Path) -> Cache {
    fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_cache(p: &Path, c: &Cache) {
    if let Ok(t) = serde_json::to_string_pretty(c) {
        let tmp = p.with_extension("json.part");
        if fs::write(&tmp, t).is_ok() {
            let _ = fs::rename(&tmp, p);
        }
    }
}

/// A weekly check is due; a failed try waits a day; `force` always is.
pub fn due(c: &Cache, now: i64, force: bool) -> bool {
    force || c.releases.is_empty() && now - c.attempted_at >= DAY || now - c.checked_at >= WEEK && now - c.attempted_at >= DAY
}

/// `due`, and also right away when the `firmware-notes-url` setting was
/// set, changed or cleared since the notes were read.
pub fn due_with(c: &Cache, manual: &str, now: i64, force: bool) -> bool {
    let manual = manual.trim();
    let changed = if manual.is_empty() { c.source == Source::Setting } else { c.source != Source::Setting || c.notes_url != manual };
    due(c, now, force) || changed && now - c.attempted_at >= 60
}

/// Check a `firmware-notes-url` value: an https address, spaces encoded.
/// Empty means "not set".
pub fn valid_notes_url(v: &str) -> Result<String> {
    let v = v.trim().replace(' ', "%20");
    let Some(rest) = v.strip_prefix("https://") else { bail!("the release-notes address must start with https://") };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !host.contains('.') || host.starts_with('.') || rest.len() <= host.len() + 1 {
        bail!("that does not look like the full address of a PDF");
    }
    if v.chars().any(|c| c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '\\')) {
        bail!("the address has characters that cannot be in a web address");
    }
    Ok(v)
}

// ---------------------------------------------------------------- network

/// The three things the fetch needs, so tests never touch the network.
pub trait Net: Sync {
    /// Does this URL exist? A 403 or 404 is `Ok(false)`; anything else odd is an error.
    fn exists(&self, url: &str) -> Result<bool>;
    fn get(&self, url: &str) -> Result<Vec<u8>>;
}

pub struct Http {
    agent: ureq::Agent,
}

impl Http {
    pub fn new() -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(20)))
            .user_agent("dji-offload firmware check")
            .build()
            .into();
        Http { agent }
    }
}

impl Net for Http {
    fn exists(&self, url: &str) -> Result<bool> {
        match self.agent.head(url).call() {
            Ok(_) => Ok(true),
            Err(ureq::Error::StatusCode(403 | 404)) => Ok(false),
            Err(e) => bail!("{e}"),
        }
    }
    fn get(&self, url: &str) -> Result<Vec<u8>> {
        let mut r = self.agent.get(url).call().map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(r.body_mut().with_config().limit(16 << 20).read_to_vec()?)
    }
}

/// Where to look. Tests point these at a local server.
#[derive(Debug, Clone)]
pub struct Sources {
    pub page: String,
    pub notes_base: String,
    /// Page links are only followed to these hosts (or their subdomains).
    pub hosts: Vec<String>,
}

impl Default for Sources {
    fn default() -> Self {
        Sources { page: DOWNLOADS_PAGE.into(), notes_base: NOTES_BASE.into(), hosts: NOTES_HOSTS.iter().map(|h| h.to_string()).collect() }
    }
}

#[cfg(test)]
pub fn notes_url(d: NaiveDate) -> String {
    notes_url_in(NOTES_BASE, d)
}

fn notes_url_in(base: &str, d: NaiveDate) -> String {
    let s = d.format("%Y%m%d");
    format!("{base}{s}UM/DJI_Mavic_4_Pro_Release_Notes_en_{s}.pdf")
}

/// The last `YYYYMMDD` in a URL (`..._en_20260430.pdf`, `.../Notes%2020261113.pdf`).
fn url_date(url: &str) -> Option<NaiveDate> {
    let u = url.replace("%20", " ");
    let b = u.as_bytes();
    let (mut i, mut best) = (0, None);
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let s = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i - s == 8
            && let Ok(d) = NaiveDate::parse_from_str(&u[s..i], "%Y%m%d")
            && (2025..2100).contains(&d.year())
        {
            best = Some(d);
        }
    }
    best
}

/// A dated release-notes PDF for this aircraft on a trusted host.
fn notes_link(u: &str, hosts: &[String]) -> bool {
    let Some(rest) = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")) else { return false };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    if !hosts.iter().any(|h| host == *h || host.ends_with(&format!(".{h}"))) {
        return false;
    }
    let p = path.split(['?', '#']).next().unwrap_or("").replace("%20", " ").replace(['_', '-', '+'], " ").to_ascii_lowercase();
    p.ends_with(".pdf") && p.contains("release note") && p.contains("mavic 4 pro") && url_date(u).is_some()
}

/// Release-notes PDF links in a page, if the page happens to list any. Links
/// inside script data (`https:\/\/...`) count too.
pub fn links_in_page(html: &str, hosts: &[String]) -> Vec<String> {
    let text = html.replace("\\/", "/").replace("\\u002F", "/").replace("\\u002f", "/").replace("&amp;", "&");
    let mut out: Vec<String> = Vec::new();
    // Quoted values may hold raw spaces ("Mavic 4 Pro/..."); in loose text a
    // link ends at the first space after ".pdf".
    for tok in text.split(['"', '\'', '<', '>', '\\', '\n', '\r', '\t']) {
        let mut rest = tok;
        while let Some(at) = rest.find("http") {
            let cand = &rest[at..];
            let end = cand.to_ascii_lowercase().find(".pdf").map(|p| p + 4 + cand[p + 4..].find(' ').unwrap_or(cand.len() - p - 4)).unwrap_or(cand.len());
            let u = cand[..end].trim_end_matches([',', '.', ';', ')']).replace(' ', "%20");
            if notes_link(&u, hosts) && !out.contains(&u) {
                out.push(u);
            }
            rest = &cand[4..];
        }
    }
    out
}

/// Download and read one release-notes PDF into the cache.
fn read_notes(c: &mut Cache, net: &dyn Net, url: &str) -> Result<()> {
    let bytes = net.get(url).context("downloading the release notes")?;
    let text = pdf_text(&bytes).context("the release notes PDF is not in a form I can read")?;
    let rel = parse_release_text(&text);
    if newest(&rel).is_none() {
        bail!("the release notes had no versions I could read");
    }
    c.releases = rel;
    c.notes_url = url.to_string();
    Ok(())
}

/// The days to probe: those since the last look, but never more than the
/// newest [`PROBE_MAX`] (ending one day ahead of today, for a release
/// published in a time zone east of here), newest first.
pub fn probe_days(probed_through: &str, today: NaiveDate) -> Vec<NaiveDate> {
    let start = NaiveDate::from_ymd_opt(PROBE_START.0, PROBE_START.1, PROBE_START.2).unwrap();
    let last = today + Days::days(1);
    let from = NaiveDate::parse_from_str(probed_through, "%Y-%m-%d")
        .map(|d| d + Days::days(1))
        .unwrap_or(start)
        .max(start)
        .max(last - Days::days(PROBE_MAX - 1));
    let mut days = Vec::new();
    let mut d = last;
    while d >= from {
        days.push(d);
        d -= Days::days(1);
    }
    days
}

/// Look for newer release notes and read them. `manual` is the
/// `firmware-notes-url` setting: when set it is the only source. On any
/// trouble the cache keeps what it had and the error says why.
pub fn refresh(c: &mut Cache, net: &dyn Net, src: &Sources, manual: &str, today: NaiveDate, now: i64) -> Result<()> {
    c.attempted_at = now;
    let manual = manual.trim();
    if !manual.is_empty() {
        read_notes(c, net, manual).context("reading the release notes at your firmware-notes-url setting")?;
        c.source = Source::Setting;
        c.checked_at = now;
        return Ok(());
    }

    let mut found: Vec<(NaiveDate, String, Source)> = Vec::new();
    if c.source != Source::Setting
        && let Some(d) = url_date(&c.notes_url)
    {
        found.push((d, c.notes_url.clone(), c.source));
    }
    // 1. Links in the page (drawn by script and region-gated, so usually none).
    if let Ok(bytes) = net.get(&src.page) {
        for u in links_in_page(&String::from_utf8_lossy(&bytes), &src.hosts) {
            if let Some(d) = url_date(&u) {
                found.push((d, u, Source::Page));
            }
        }
    }
    // 2. A few HEAD requests on the date-named address, newest day first; the
    // first hit is the newest there is.
    for d in probe_days(&c.probed_through, today) {
        let u = notes_url_in(&src.notes_base, d);
        if net.exists(&u).context("could not reach DJI's download server")? {
            found.push((d, u, Source::Probe));
            break;
        }
    }
    let Some((_, best_url, best_source)) = found.into_iter().max_by_key(|(d, _, _)| *d) else {
        bail!("found no release notes; if you know where DJI's newest ones are, use `dji-offload set firmware-notes-url <address>`");
    };
    // These addresses carry their date, so the same address is the same notes.
    if c.releases.is_empty() || c.notes_url != best_url {
        read_notes(c, net, &best_url)?;
    }
    c.source = best_source;
    c.probed_through = (today - Days::days(1)).to_string();
    c.checked_at = now;
    Ok(())
}

// --------------------------------------------------------- installed side

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Installed {
    pub aircraft: Option<String>,
    pub rc: Option<String>,
    pub fly: Option<String>,
    /// The `Software` tag in photos. DJI does not publish this one.
    pub camera_tag: Option<String>,
}

fn installed_from_logs(cfg: &Config, inst: &mut Installed) {
    use crate::ledger::Ledger;
    use crate::logs::{Paths, decode, parser, store::Store};
    let Ok(dir) = state_dir() else { return };
    if !dir.join("ledger.db").exists() {
        return;
    }
    let Ok(ledger) = Ledger::open(&dir.join("ledger.db")) else { return };
    let Ok(store) = Store::new(&ledger) else { return };
    let Ok(mut sums) = store.summaries() else { return };
    sums.reverse();
    inst.fly = sums.iter().map(|s| s.app_version.trim().to_string()).find(|v| !v.is_empty());
    let Ok(rows) = store.logs() else { return };
    let paths = Paths::from_config(cfg);
    for s in sums.iter().take(3) {
        if inst.aircraft.is_some() && inst.rc.is_some() {
            break;
        }
        let Some(row) = rows.iter().find(|r| r.hash == s.hash) else { continue };
        let Ok(bytes) = fs::read(paths.root.join(&row.archived)) else { continue };
        let Ok(log) = decode::LogParser::open(&parser::DjiParser, bytes) else { continue };
        let keys = if log.meta().log_version >= 13 {
            match fs::read_to_string(decode::keychain_path(&paths, &row.hash)) {
                Ok(k) => Some(k),
                Err(_) => continue, // no key cached: cannot read this one
            }
        } else {
            None
        };
        if let Ok(d) = log.decode(keys.as_deref()) {
            inst.aircraft = inst.aircraft.take().or(d.aircraft_firmware);
            inst.rc = inst.rc.take().or(d.rc_firmware);
        }
    }
}

/// The `Software` tag of the newest photo in the main copy.
fn camera_tag(dest: &Path) -> Option<String> {
    fn newest_first(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = fs::read_dir(dir).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        v.sort();
        v.reverse();
        v
    }
    fn walk(dir: &Path, depth: u8, tried: &mut u8) -> Option<String> {
        for p in newest_first(dir) {
            if *tried >= 6 {
                return None;
            }
            if p.is_dir() && depth < 3 {
                if let Some(t) = walk(&p, depth + 1, tried) {
                    return Some(t);
                }
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")) {
                *tried += 1;
                let f = fs::File::open(&p).ok()?;
                if let Ok(ex) = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f))
                    && let Some(fld) = ex.get_field(exif::Tag::Software, exif::In::PRIMARY)
                {
                    let t = fld.display_value().to_string().trim_matches('"').trim().to_string();
                    if !t.is_empty() {
                        return Some(t);
                    }
                }
            }
        }
        None
    }
    walk(dest, 0, &mut 0)
}

pub fn read_installed(cfg: &Config, with_usb: bool) -> Installed {
    let mut i = Installed::default();
    installed_from_logs(cfg, &mut i);
    if i.rc.is_none()
        && with_usb
        && let Some(v) = crate::logs::mtp::device_version(&crate::logs::mtp::Tools::default())
        && fw_version(&v).is_some_and(|n| n.len() >= 3)
    {
        i.rc = Some(v);
    }
    i.camera_tag = camera_tag(&cfg.destination);
    i
}

// ------------------------------------------------------------- comparing

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Current,
    Behind,
    /// Newer than the newest notes we could read (a beta, or old notes).
    Newer,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Key used to remember what we already announced.
    pub key: &'static str,
    /// Spoken name: "drone", "controller", "DJI Fly app".
    pub what: &'static str,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub released: Option<String>,
    pub status: Status,
}

#[allow(clippy::too_many_arguments)]
fn judge(
    key: &'static str,
    what: &'static str,
    installed: Option<&str>,
    latest: Option<&str>,
    released: Option<String>,
    fw: bool,
    no_install_why: &str,
    no_latest_why: &str,
) -> Row {
    let p = |s: &str| if fw { fw_version(s) } else { parse_version(s) };
    let show = |s: &str| p(s).map(|v| if fw { show_fw(&v) } else { show_plain(&v) });
    let inst = installed.and_then(show);
    let lat = latest.and_then(show);
    let status = match (installed.and_then(p), latest.and_then(p)) {
        (Some(i), Some(l)) => match cmp_versions(&i, &l) {
            std::cmp::Ordering::Less => Status::Behind,
            std::cmp::Ordering::Equal => Status::Current,
            std::cmp::Ordering::Greater => Status::Newer,
        },
        (None, _) => Status::Unknown(no_install_why.to_string()),
        (_, None) => Status::Unknown(no_latest_why.to_string()),
    };
    Row { key, what, installed: inst, latest: lat, released, status }
}

pub fn compare(inst: &Installed, c: &Cache, today: NaiveDate) -> Vec<Row> {
    let newest_rel = newest(&c.releases);
    let stale = newest_rel.and_then(|r| NaiveDate::parse_from_str(&r.date, "%Y-%m-%d").ok()).map(|d| (today - d).num_days() > STALE_DAYS).unwrap_or(false);
    let none_latest = "I could not read DJI's release notes";
    let log_hint = "no flight log with it yet; pull the logs from the controller (dji-offload logs)";
    let a_latest = newest_rel.and_then(|r| r.aircraft.clone());
    let r_latest = newest_rel.and_then(|r| r.rc2.clone());
    let f_latest = newest_rel.and_then(|r| r.fly.clone());
    let rel_a = a_latest.as_deref().and_then(|v| released_on(&c.releases, |r| r.aircraft.as_ref(), v));
    let rel_r = r_latest.as_deref().and_then(|v| released_on(&c.releases, |r| r.rc2.as_ref(), v));
    let rel_f = f_latest.as_deref().and_then(|v| {
        let want = parse_version(v)?;
        c.releases.iter().filter(|r| r.fly.as_deref().and_then(parse_version).is_some_and(|x| cmp_versions(&x, &want).is_eq())).map(|r| r.date.clone()).min()
    });
    let mut rows = vec![
        judge("aircraft", "drone", inst.aircraft.as_deref(), a_latest.as_deref(), rel_a, true, log_hint, none_latest),
        judge("controller", "controller", inst.rc.as_deref(), r_latest.as_deref(), rel_r, true, log_hint, none_latest),
        judge("fly", "DJI Fly app", inst.fly.as_deref(), f_latest.as_deref(), rel_f, false, log_hint, none_latest),
    ];
    // Old notes can show you are behind, never that you are current: DJI may
    // have published newer ones that could not be found.
    if stale && let Some(r) = newest_rel {
        for row in rows.iter_mut().filter(|x| x.status == Status::Current) {
            row.status = Status::Unknown(format!("the newest DJI release notes I can find are dated {}, too old to rule out a newer update", r.date));
        }
    }
    rows
}

fn title(what: &str) -> String {
    let mut c = what.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The sentence for an update that is out.
pub fn update_line(r: &Row) -> String {
    let when = r.released.as_deref().map(|d| format!(", released {d}")).unwrap_or_default();
    let where_ = if r.key == "fly" { "Update the app on the controller" } else { "Update it in DJI Fly" };
    format!(
        "An update is out for the {}: {} (you have {}{when}). {where_} before your next flight.",
        r.what,
        r.latest.as_deref().unwrap_or("?"),
        r.installed.as_deref().unwrap_or("?"),
    )
}

fn noun(r: &Row) -> String {
    if r.key == "fly" { r.what.to_string() } else { format!("{} firmware", r.what) }
}

pub fn row_line(r: &Row) -> String {
    match &r.status {
        Status::Current => format!("{} is up to date ({}).", title(&noun(r)), r.installed.as_deref().unwrap_or("?")),
        Status::Behind => update_line(r),
        Status::Newer => format!(
            "The {} is {}, newer than the newest release notes I found ({}). Nothing to do.",
            noun(r),
            r.installed.as_deref().unwrap_or("?"),
            r.latest.as_deref().unwrap_or("?")
        ),
        Status::Unknown(why) => format!("Couldn't check the {}: {why}.", noun(r)),
    }
}

const RESET_NOTE: &str = "DJI says camera settings reset after an update, so re-check colour mode and exposure before your next job.";

/// The whole answer, ready to print.
pub fn report(rows: &[Row], c: &Cache, inst: &Installed, today: NaiveDate) -> String {
    let mut s = String::new();
    for r in rows {
        s.push_str(&row_line(r));
        s.push('\n');
    }
    if rows.iter().any(|r| r.status == Status::Behind) {
        s.push_str(RESET_NOTE);
        s.push('\n');
    }
    if let Some(r) = newest(&c.releases) {
        let age = NaiveDate::parse_from_str(&r.date, "%Y-%m-%d").map(|d| (today - d).num_days()).unwrap_or(0);
        s.push_str(&format!("Checked against DJI's release notes dated {}.", r.date));
        if let Some(how) = c.source.phrase() {
            s.push_str(&format!(" Found through {how}."));
        }
        if age > STALE_DAYS {
            s.push_str(" That is old: DJI may have published newer ones that I could not find, so I can't say you are up to date.");
            if c.source != Source::Setting {
                s.push_str(" If you know the address of DJI's newest release notes PDF: dji-offload set firmware-notes-url <address>");
            }
        }
        s.push('\n');
    }
    if let Some(t) = &inst.camera_tag {
        s.push_str(&format!("Your photos carry the camera software tag {t}. DJI does not publish that number, so it is not checked.\n"));
    }
    s
}

// ------------------------------------------------------------- entry points

/// `dji-offload firmware [--refresh]`.
pub fn command(cfg: &Config, force: bool) -> String {
    command_with(cfg, force, true)
}

/// `command`, but with `network` false it only reads what was saved last time
/// and never contacts DJI (used by the MCP server's default).
pub fn command_with(cfg: &Config, force: bool, network: bool) -> String {
    let (path, mut cache) = match cache_path() {
        Ok(p) => {
            let c = load_cache(&p);
            (Some(p), c)
        }
        Err(_) => (None, Cache::default()),
    };
    let now = chrono::Utc::now().timestamp();
    let today = Local::now().date_naive();
    let mut out = String::new();
    if network && due_with(&cache, &cfg.firmware_notes_url, now, force) {
        match refresh(&mut cache, &Http::new(), &Sources::default(), &cfg.firmware_notes_url, today, now) {
            Ok(()) => {}
            Err(e) => out.push_str(&format!("Couldn't reach or read DJI's release notes ({e:#}).\n")),
        }
        if let Some(p) = &path {
            save_cache(p, &cache);
        }
    }
    let inst = read_installed(cfg, true);
    out.push_str(&report(&compare(&inst, &cache, today), &cache, &inst, today));
    out
}

/// After an offload: at most a weekly look, and only a line for an update we
/// have not already told you about. Empty when nothing is new or the setting is off.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn after_offload(cfg: &Config) -> Vec<String> {
    if cfg.firmware_check.eq_ignore_ascii_case("off") {
        return Vec::new();
    }
    let Ok(path) = cache_path() else { return Vec::new() };
    let mut cache = load_cache(&path);
    let now = chrono::Utc::now().timestamp();
    let today = Local::now().date_naive();
    if due_with(&cache, &cfg.firmware_notes_url, now, false) {
        if let Err(e) = refresh(&mut cache, &Http::new(), &Sources::default(), &cfg.firmware_notes_url, today, now) {
            eprintln!("firmware check: {e:#}");
        }
        save_cache(&path, &cache);
    }
    let rows = compare(&read_installed(cfg, false), &cache, today);
    let lines = new_updates(&mut cache, &rows);
    save_cache(&path, &cache);
    lines
}

/// Lines for updates not announced yet; remembers them so they come once.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn new_updates(c: &mut Cache, rows: &[Row]) -> Vec<String> {
    let mut out = Vec::new();
    for r in rows.iter().filter(|r| r.status == Status::Behind) {
        let latest = r.latest.clone().unwrap_or_default();
        if c.notified.get(r.key) != Some(&latest) {
            c.notified.insert(r.key.to_string(), latest);
            out.push(format!("Firmware update available. {}", update_line(r)));
        }
    }
    if !out.is_empty() {
        out.push(RESET_NOTE.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering::*;

    const NOTES: &str = "Example Release Notes\n Date: 2026.10.22\n Aircraft Firmware: v01.00.0900\n \
        Pro Remote Controller Firmware: v01.00.0900\n DJI RC 2 Remote Controller Firmware: v10.00.0900\n DJI Fly App: v1.21.16\n\
        What's New\n Date: 2026.04.30\n Aircraft Firmware: v01.00.0700\n DJI RC Pro 2 Remote Controller Firmware: v01.00.0700\n \
        DJI RC 2 Remote Controller Firmware: v10.00.0400\n DJI Fly App: v1.21.2\n";

    fn d(y: i32, m: u32, dd: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, dd).unwrap()
    }

    #[test]
    fn versions_parse_and_compare() {
        assert_eq!(parse_version("v1.21.2"), Some(vec![1, 21, 2]));
        assert_eq!(parse_version("1.2"), Some(vec![1, 2]));
        assert_eq!(parse_version("10.00.12.21"), Some(vec![10, 0, 12, 21]));
        assert_eq!(parse_version("1"), None);
        assert_eq!(parse_version("1.2.3.4.5"), None);
        assert_eq!(parse_version("1.x.3"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(fw_version("v01.00.0900"), Some(vec![1, 0, 9, 0]));
        assert_eq!(fw_version("1.0.9.0"), Some(vec![1, 0, 9, 0]));
        assert_eq!(fw_version("v10.00.0405"), Some(vec![10, 0, 4, 5]));
        assert_eq!(cmp_versions(&[1, 21, 2], &[1, 21, 16]), Less);
        assert_eq!(cmp_versions(&[1, 21], &[1, 21, 0]), Equal);
        assert_eq!(cmp_versions(&[1, 0, 10, 0], &[1, 0, 9, 0]), Greater);
        assert_eq!(cmp_versions(&fw_version("v01.00.0700").unwrap(), &fw_version("1.0.9.0").unwrap()), Less);
        assert_eq!(show_fw(&[1, 0, 9, 0]), "v01.00.0900");
    }

    #[test]
    fn notes_text_parses_every_block() {
        let r = parse_release_text(NOTES);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].date, "2026-10-22");
        assert_eq!(r[0].aircraft.as_deref(), Some("v01.00.0900"));
        assert_eq!(r[0].rc2.as_deref(), Some("v10.00.0900"));
        assert_eq!(r[0].fly.as_deref(), Some("v1.21.16"));
        assert_eq!(r[1].rc_pro2.as_deref(), Some("v01.00.0700"));
        assert_eq!(newest(&r).unwrap().date, "2026-10-22");
    }

    #[test]
    fn notes_parse_survives_html_and_odd_spacing() {
        let html = "<tr><td>Date:</td><td>2026.05.01</td></tr><tr><td>Aircraft Fir<b>mware</b>:</td><td>v01.00.0800&nbsp;</td></tr>\
                    <p>DJI Fly App:</p><p>v1.22.0</p>";
        let r = parse_release_text(html);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].aircraft.as_deref(), Some("v01.00.0800"));
        assert_eq!(r[0].fly.as_deref(), Some("v1.22.0"));
        assert_eq!(r[0].rc2, None);
    }

    #[test]
    fn notes_parse_rejects_junk() {
        assert!(parse_release_text("").is_empty());
        assert!(parse_release_text("Date: 2026.05.01 nothing else").is_empty());
        assert!(parse_release_text("Date: someday Aircraft Firmware: v01.00.0800").is_empty());
        assert!(parse_release_text("Aircraft Firmware: v01.00.0800").is_empty());
    }

    fn tiny_pdf(content: &str) -> Vec<u8> {
        let z = miniz_oxide::deflate::compress_to_vec_zlib(content.as_bytes(), 6);
        let mut v = b"%PDF-1.6\n1 0 obj\n<< /Filter /FlateDecode >>\nstream\n".to_vec();
        v.extend(z);
        v.extend(b"\nendstream\nendobj\n%%EOF\n");
        v
    }

    #[test]
    fn pdf_text_reads_runs_kerning_and_escapes() {
        let pdf = tiny_pdf(
            "BT /F1 12 Tf 10 700 Td [(Da)3 (te:)]TJ 80 0 Td (2026.10.22)Tj 0 -14 Td [(Air)-2 (craft Fi)]TJ (rmware:)Tj 90 0 Td (v01.00.)Tj (0900)Tj ET\n\
             BT 0 -14 Td (DJI Fly App: \\(x\\) v1.21.16)Tj ET",
        );
        let t = pdf_text(&pdf).unwrap();
        let r = parse_release_text(&t);
        assert_eq!(r.len(), 1, "{t:?}");
        assert_eq!(r[0].date, "2026-10-22");
        assert_eq!(r[0].aircraft.as_deref(), Some("v01.00.0900"));
        assert_eq!(pdf_text(b"%PDF-1.6 nothing here"), None);
        assert_eq!(pdf_text(&tiny_pdf("q 1 0 0 1 0 0 cm Q")), None);
    }

    #[test]
    fn pdf_text_skips_binary_streams() {
        let mut junk: Vec<u8> = (0..400u32).map(|i| if i % 7 == 0 { b'(' } else { (128 + i % 100) as u8 }).collect();
        junk.extend(b"BT TJ (Date:");
        let mut pdf = tiny_pdf("BT (Date: 2026.01.02 Aircraft Firmware: v01.00.0500)Tj ET");
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&junk, 6);
        pdf.extend(b"2 0 obj\nstream\n");
        pdf.extend(z);
        pdf.extend(b"\nendstream\n");
        let r = parse_release_text(&pdf_text(&pdf).unwrap());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].aircraft.as_deref(), Some("v01.00.0500"));
    }

    #[test]
    fn links_found_in_pages() {
        let h = Sources::default().hosts;
        let html = format!("<a href=\"{}\">Release Notes</a> <a href=\"{NOTES_BASE}x/Manual.pdf\">m</a>", notes_url(d(2026, 11, 3)));
        assert_eq!(links_in_page(&html, &h), vec![notes_url(d(2026, 11, 3))]);
        assert!(links_in_page("<html>script only</html>", &h).is_empty());
        assert_eq!(url_date(&notes_url(d(2026, 4, 30))), Some(d(2026, 4, 30)));
        assert!(notes_url(d(2026, 4, 30)).ends_with("20260430UM/DJI_Mavic_4_Pro_Release_Notes_en_20260430.pdf"));
    }

    #[test]
    fn links_in_script_data_and_other_cdn_hosts() {
        let h = Sources::default().hosts;
        // Next.js-style JSON with escaped slashes, a space-encoded name and a
        // date only in the folder; plus things that must be ignored.
        let page = r#"{"props":{"files":[
            {"url":"https:\/\/terra-1-g.djicdn.com\/0abc\/Mavic 4 Pro 20261113\/Release%20Notes%20Mavic%204%20Pro.pdf"},
            {"url":"https:\/\/terra-1-g.djicdn.com\/0abc\/Mavic%204%20Pro\/Release%20Notes%2020261020.pdf?v=2"},
            {"url":"https:\/\/terra-1-g.djicdn.com\/0abc\/Other%20App\/Release%20Notes%2020261101.pdf"},
            {"url":"https:\/\/terra-1-g.djicdn.com\/0abc\/Cookie%20List%2020260519.pdf"},
            {"url":"https:\/\/example.com\/Mavic_4_Pro_Release_Notes_en_20261201.pdf"},
            {"url":"https:\/\/dl.djicdn.com\/downloads\/mavic-4-pro\/DJI_Mavic_4_Pro_Release_Notes_en.pdf"}
        ]}}"#;
        let got = links_in_page(page, &h);
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(url_date(&got[0]), Some(d(2026, 11, 13)));
        assert_eq!(url_date(&got[1]), Some(d(2026, 10, 20)));
        assert!(got[1].ends_with(".pdf?v=2"));
        // a hex hash with digits is not a date; the last real date wins
        assert_eq!(url_date("https://x.djicdn.com/12345678/Notes_20260730.pdf"), Some(d(2026, 7, 30)));
        assert_eq!(url_date("https://x.djicdn.com/a/Notes.pdf"), None);
    }

    #[test]
    fn probing_is_bounded() {
        // first look ever: only the newest PROBE_MAX days, not since April
        let days = probe_days("", d(2026, 11, 28));
        assert_eq!(days.len() as i64, PROBE_MAX);
        assert_eq!((days[0], *days.last().unwrap()), (d(2026, 11, 29), d(2026, 11, 22)));
        // a week after the last look: the days since then
        assert_eq!(probe_days("2026-11-27", d(2026, 12, 5)).len(), 8);
        // the next day: two days (today and tomorrow)
        assert_eq!(probe_days("2026-11-27", d(2026, 11, 28)), vec![d(2026, 11, 29), d(2026, 11, 28)]);
        // months away: still capped
        assert_eq!(probe_days("2026-05-01", d(2027, 2, 1)).len() as i64, PROBE_MAX);
    }

    #[test]
    fn notes_url_setting_is_checked() {
        assert_eq!(valid_notes_url(" https://terra-1-g.djicdn.com/0abc/Release Notes.pdf ").unwrap(), "https://terra-1-g.djicdn.com/0abc/Release%20Notes.pdf");
        assert!(valid_notes_url("http://example.com/a.pdf").is_err());
        assert!(valid_notes_url("https://localhost/a.pdf").is_err());
        assert!(valid_notes_url("https://example.com").is_err());
        assert!(valid_notes_url("https://example.com/a\".pdf").is_err());
        assert!(valid_notes_url("ftp://example.com/a.pdf").is_err());
    }

    #[test]
    fn notes_url_setting_is_saved_and_cleared() {
        let _guard = crate::testutil::HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("DJI_OFFLOAD_HOME", dir.path()) };
        let mut c = Config::load().unwrap();
        assert!(c.firmware_notes_url.is_empty());
        c.set("firmware-notes-url", "https://terra-1-g.djicdn.com/0abc/Release Notes.pdf").unwrap();
        assert!(c.set("firmware-notes-url", "http://example.com/a.pdf").is_err());
        let mut c = Config::load().unwrap();
        assert_eq!(c.firmware_notes_url, "https://terra-1-g.djicdn.com/0abc/Release%20Notes.pdf");
        c.set("firmware-notes-url", "off").unwrap();
        assert!(Config::load().unwrap().firmware_notes_url.is_empty());
    }

    #[test]
    fn a_changed_setting_makes_the_check_due() {
        let c = Cache { checked_at: 1000, attempted_at: 1000, releases: parse_release_text(NOTES), source: Source::Probe, ..Default::default() };
        assert!(!due_with(&c, "", 2000, false));
        assert!(due_with(&c, "https://example.com/a.pdf", 2000, false), "newly set");
        let s = Cache { source: Source::Setting, notes_url: "https://example.com/a.pdf".into(), ..c.clone() };
        assert!(!due_with(&s, "https://example.com/a.pdf", 2000, false));
        assert!(due_with(&s, "https://example.com/b.pdf", 2000, false), "changed");
        assert!(due_with(&s, "", 2000, false), "cleared");
        assert!(!due_with(&s, "", 1010, false), "not twice a minute");
    }

    #[test]
    fn cache_expiry() {
        let mut c = Cache::default();
        assert!(due(&c, 1_000_000, false), "never checked");
        c.checked_at = 1_000_000;
        c.attempted_at = 1_000_000;
        c.releases = parse_release_text(NOTES);
        assert!(!due(&c, 1_000_000 + WEEK - 1, false));
        assert!(due(&c, 1_000_000 + WEEK, false));
        assert!(due(&c, 1_000_001, true), "--refresh forces");
        // a failed try waits a day, not a week and not zero
        c.attempted_at = 1_000_000 + WEEK;
        assert!(!due(&c, 1_000_000 + WEEK + 100, false));
        assert!(due(&c, 1_000_000 + WEEK + DAY, false));
        // nothing cached and the last try failed: retry after a day
        let e = Cache { attempted_at: 500, ..Default::default() };
        assert!(!due(&e, 500 + DAY - 1, false));
        assert!(due(&e, 500 + DAY, false));
    }

    #[test]
    fn cache_round_trips_and_survives_garbage() {
        let d_ = tempfile::tempdir().unwrap();
        let p = d_.path().join("firmware.json");
        assert_eq!(load_cache(&p), Cache::default());
        let mut c = Cache { checked_at: 5, ..Default::default() };
        c.releases = parse_release_text(NOTES);
        save_cache(&p, &c);
        assert_eq!(load_cache(&p), c);
        fs::write(&p, "not json").unwrap();
        assert_eq!(load_cache(&p), Cache::default());
    }

    struct Fake {
        have: Vec<NaiveDate>,
        pdf: Vec<u8>,
        down: bool,
        gets: std::sync::atomic::AtomicUsize,
        heads: std::sync::atomic::AtomicUsize,
    }
    fn fake(have: Vec<NaiveDate>, pdf: Vec<u8>, down: bool) -> Fake {
        Fake { have, pdf, down, gets: 0.into(), heads: 0.into() }
    }
    impl Net for Fake {
        fn exists(&self, url: &str) -> Result<bool> {
            self.heads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.down {
                bail!("offline");
            }
            Ok(self.have.iter().any(|d| notes_url(*d) == url))
        }
        fn get(&self, url: &str) -> Result<Vec<u8>> {
            self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.down {
                bail!("offline");
            }
            if url == DOWNLOADS_PAGE {
                return Ok(b"<html>drawn by script</html>".to_vec());
            }
            Ok(self.pdf.clone())
        }
    }

    fn notes_pdf() -> Vec<u8> {
        let body: String = NOTES.lines().map(|l| format!("({l})Tj 0 -14 Td ")).collect();
        tiny_pdf(&format!("BT {body} ET"))
    }

    fn src() -> Sources {
        Sources::default()
    }

    #[test]
    fn refresh_finds_newest_notes_and_remembers_the_days() {
        use std::sync::atomic::Ordering::SeqCst;
        let net = fake(vec![d(2026, 11, 24), d(2026, 11, 26)], notes_pdf(), false);
        let mut c = Cache::default();
        refresh(&mut c, &net, &src(), "", d(2026, 11, 28), 1000).unwrap();
        assert_eq!(c.notes_url, notes_url(d(2026, 11, 26)));
        assert_eq!(c.source, Source::Probe);
        assert_eq!(newest(&c.releases).unwrap().aircraft.as_deref(), Some("v01.00.0900"));
        assert_eq!((c.checked_at, c.probed_through.as_str()), (1000, "2026-11-27"));
        // newest first and stop at the first hit: 29th, 28th, 27th, 26th
        assert_eq!(net.heads.load(SeqCst), 4);
        // a week later with nothing new: no second download of the PDF (only the page)
        let before = net.gets.load(SeqCst);
        refresh(&mut c, &net, &src(), "", d(2026, 12, 5), 2000).unwrap();
        assert_eq!(net.gets.load(SeqCst) - before, 1);
        assert_eq!(net.heads.load(SeqCst), 4 + 8, "a week of days plus one, no more");
        assert_eq!((c.checked_at, c.source), (2000, Source::Probe));
    }

    #[test]
    fn refresh_on_a_fresh_cache_sends_a_few_requests_not_a_crawl() {
        let net = fake(vec![d(2026, 4, 30)], notes_pdf(), false);
        let mut c = Cache::default();
        let e = refresh(&mut c, &net, &src(), "", d(2026, 11, 28), 1000).unwrap_err();
        assert!(format!("{e:#}").contains("firmware-notes-url"), "{e:#}");
        assert_eq!(net.heads.load(std::sync::atomic::Ordering::SeqCst) as i64, PROBE_MAX);
        assert_eq!(net.gets.load(std::sync::atomic::Ordering::SeqCst), 1, "the page only");
    }

    #[test]
    fn the_setting_always_wins() {
        use std::sync::atomic::Ordering::SeqCst;
        let net = fake(vec![d(2026, 11, 27)], notes_pdf(), false);
        let mut c = Cache { notes_url: notes_url(d(2026, 11, 27)), source: Source::Probe, ..Default::default() };
        let url = "https://terra-1-g.djicdn.com/0abc/Release%20Notes.pdf";
        refresh(&mut c, &net, &src(), url, d(2026, 11, 28), 1000).unwrap();
        assert_eq!((c.notes_url.as_str(), c.source), (url, Source::Setting));
        assert_eq!((net.heads.load(SeqCst), net.gets.load(SeqCst)), (0, 1), "no page, no probing");
        // cleared: back to looking, and the old manual address is not kept
        refresh(&mut c, &net, &src(), "", d(2026, 11, 28), 2000).unwrap();
        assert_eq!((c.notes_url.clone(), c.source), (notes_url(d(2026, 11, 27)), Source::Probe));
        // a setting that cannot be read is an error that names the setting
        let bad = fake(vec![], b"%PDF garbage".to_vec(), false);
        let e = refresh(&mut c, &bad, &src(), url, d(2026, 11, 28), 3000).unwrap_err();
        assert!(format!("{e:#}").contains("firmware-notes-url"), "{e:#}");
        assert_eq!(c.source, Source::Probe, "cache kept");
    }

    #[test]
    fn refresh_failures_keep_the_cache_and_say_so() {
        let mut c = Cache { checked_at: 1, releases: parse_release_text(NOTES), notes_url: notes_url(d(2026, 10, 22)), ..Default::default() };
        let before = c.releases.clone();
        let net = fake(vec![], vec![], true);
        assert!(refresh(&mut c, &net, &src(), "", d(2026, 11, 28), 5000).is_err());
        assert_eq!((c.attempted_at, c.checked_at, c.releases == before), (5000, 1, true));
        // a PDF we cannot read is an error too, not an "up to date"
        let net = fake(vec![d(2026, 11, 27)], b"%PDF garbage".to_vec(), false);
        let e = refresh(&mut c, &net, &src(), "", d(2026, 11, 28), 6000).unwrap_err();
        assert!(format!("{e:#}").contains("not in a form I can read"), "{e:#}");
        assert_eq!(c.releases, before);
        // nothing found at all
        let mut fresh = Cache::default();
        let net = fake(vec![], vec![], false);
        assert!(refresh(&mut fresh, &net, &src(), "", d(2026, 11, 28), 7000).is_err());
        assert_eq!(fresh.checked_at, 0);
    }

    #[test]
    fn the_answer_says_where_the_notes_came_from() {
        let inst = Installed::default();
        for (s, want) in [(Source::Setting, "firmware-notes-url setting"), (Source::Page, "downloads page"), (Source::Probe, "download server")] {
            let c = Cache { source: s, ..cache() };
            let t = report(&compare(&inst, &c, d(2026, 11, 28)), &c, &inst, d(2026, 11, 28));
            assert!(t.contains(want), "{t}");
        }
        let t = report(&[], &cache(), &inst, d(2026, 11, 28));
        assert!(!t.contains("Found through"), "older caches say nothing");
        // old notes from looking suggest the setting; from the setting they don't
        let c = Cache { source: Source::Probe, ..cache() };
        assert!(report(&[], &c, &inst, d(2027, 9, 1)).contains("set firmware-notes-url"));
        let c = Cache { source: Source::Setting, ..cache() };
        assert!(!report(&[], &c, &inst, d(2027, 9, 1)).contains("set firmware-notes-url <"));
        // a cache written by an older or newer version still loads
        let old: Cache = serde_json::from_str(r#"{"notes_url":"x","source":"something-new"}"#).unwrap();
        assert_eq!(old.source, Source::Unknown);
    }

    // ---------- the real HTTP client against a local server ----------

    /// Serves `route(base, method, path) -> (status, body)` until the test
    /// ends; returns the base URL and every "METHOD /path" seen.
    fn mock(route: fn(&str, &str, &str) -> (u16, Vec<u8>)) ->(String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let b = base.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let Ok(mut c) = c else { return };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = c.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let mut first = head.lines().next().unwrap_or("").split(' ');
                let (method, path) = (first.next().unwrap_or("").to_string(), first.next().unwrap_or("").to_string());
                log.lock().unwrap().push(format!("{method} {path}"));
                let (status, body) = route(&b, &method, &path);
                let mut out = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
                if method != "HEAD" {
                    out.extend(body);
                }
                let _ = c.write_all(&out);
            }
        });
        (base, seen)
    }

    fn local(base: &str) -> Sources {
        Sources { page: format!("{base}/downloads"), notes_base: format!("{base}/dl/"), hosts: vec!["127.0.0.1".into()] }
    }

    #[test]
    fn http_probe_against_a_local_server() {
        let (base, seen) = mock(|_, m, p| match (m, p) {
            (_, "/downloads") => (404, b"<html>not here</html>".to_vec()),
            (_, "/dl/20261126UM/DJI_Mavic_4_Pro_Release_Notes_en_20261126.pdf") => (200, notes_pdf()),
            _ => (403, Vec::new()),
        });
        let mut c = Cache::default();
        refresh(&mut c, &Http::new(), &local(&base), "", d(2026, 11, 28), 1000).unwrap();
        assert_eq!(c.source, Source::Probe);
        assert_eq!(newest(&c.releases).unwrap().date, "2026-10-22");
        let seen = seen.lock().unwrap().clone();
        let heads = seen.iter().filter(|s| s.starts_with("HEAD ")).count();
        assert_eq!(heads, 4, "{seen:?}");
        assert_eq!(seen.len(), 1 + 4 + 1, "page, four probes, one download: {seen:?}");
    }

    #[test]
    fn http_page_links_against_a_local_server() {
        let (base, seen) = mock(|base, m, p| match (m, p) {
            // script data with escaped slashes, the way a script-drawn page carries it
            ("GET", "/downloads") => {
                let b = base.replace('/', "\\/");
                (200, format!(r#"<script>{{"u":"{b}\/cdn\/0abc\/Mavic%204%20Pro\/Release%20Notes%2020261113.pdf"}}</script>"#).into_bytes())
            }
            ("GET", "/cdn/0abc/Mavic%204%20Pro/Release%20Notes%2020261113.pdf") => (200, notes_pdf()),
            _ => (403, Vec::new()),
        });
        let mut c = Cache { probed_through: "2026-11-27".into(), ..Default::default() };
        refresh(&mut c, &Http::new(), &local(&base), "", d(2026, 11, 28), 1000).unwrap();
        assert_eq!((c.source, c.notes_url.clone()), (Source::Page, format!("{base}/cdn/0abc/Mavic%204%20Pro/Release%20Notes%2020261113.pdf")));
        assert_eq!(newest(&c.releases).unwrap().aircraft.as_deref(), Some("v01.00.0900"));
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.iter().filter(|s| s.starts_with("HEAD ")).count(), 2, "{seen:?}");
    }

    #[test]
    fn http_setting_against_a_local_server() {
        let (base, seen) = mock(|_, _, p| match p {
            "/terra/0abc/Release%20Notes.pdf" => (200, notes_pdf()),
            _ => (500, Vec::new()),
        });
        let mut c = Cache::default();
        let url = format!("{base}/terra/0abc/Release%20Notes.pdf");
        refresh(&mut c, &Http::new(), &local(&base), &url, d(2026, 11, 28), 1000).unwrap();
        assert_eq!((c.source, c.notes_url.as_str()), (Source::Setting, url.as_str()));
        assert_eq!(*seen.lock().unwrap(), vec!["GET /terra/0abc/Release%20Notes.pdf".to_string()]);
    }

    fn cache() -> Cache {
        Cache { releases: parse_release_text(NOTES), ..Default::default() }
    }

    #[test]
    fn verdicts() {
        let c = cache();
        let behind = Installed { aircraft: Some("1.0.7.0".into()), rc: Some("10.0.9.0".into()), fly: Some("1.21.2".into()), camera_tag: Some("10.00.12.21".into()) };
        let rows = compare(&behind, &c, d(2026, 11, 28));
        assert_eq!(rows[0].status, Status::Behind);
        assert_eq!(rows[1].status, Status::Current);
        assert_eq!(rows[2].status, Status::Behind);
        assert_eq!(
            row_line(&rows[0]),
            "An update is out for the drone: v01.00.0900 (you have v01.00.0700, released 2026-10-22). Update it in DJI Fly before your next flight."
        );
        assert_eq!(row_line(&rows[1]), "Controller firmware is up to date (v10.00.0900).");
        let text = report(&rows, &c, &behind, d(2026, 11, 28));
        assert!(text.contains("camera settings reset"));
        assert!(text.contains("dated 2026-10-22."));
        assert!(!text.contains("is old"));
        assert!(text.contains("10.00.12.21") && text.contains("not checked"));
        // very old notes carry a caveat
        assert!(report(&rows, &c, &behind, d(2027, 9, 1)).contains("can't say you are up to date"));
    }

    #[test]
    fn old_notes_cannot_prove_up_to_date() {
        let c = cache();
        let inst = Installed { aircraft: Some("1.0.9.0".into()), rc: Some("10.0.1.0".into()), ..Default::default() };
        let rows = compare(&inst, &c, d(2027, 3, 1));
        assert!(matches!(&rows[0].status, Status::Unknown(w) if w.contains("too old")), "{:?}", rows[0]);
        assert_eq!(rows[1].status, Status::Behind, "behind is still behind");
        assert_eq!(compare(&inst, &c, d(2026, 11, 28))[0].status, Status::Current);
    }

    #[test]
    fn unknowns_are_never_up_to_date() {
        let rows = compare(&Installed::default(), &cache(), d(2026, 11, 28));
        assert!(rows.iter().all(|r| matches!(r.status, Status::Unknown(_))));
        assert!(row_line(&rows[0]).starts_with("Couldn't check the drone firmware"));
        let none = compare(&Installed { aircraft: Some("1.0.9.0".into()), ..Default::default() }, &Cache::default(), d(2026, 11, 28));
        assert_eq!(none[0].status, Status::Unknown("I could not read DJI's release notes".into()));
        let ahead = compare(&Installed { aircraft: Some("1.0.10.0".into()), ..Default::default() }, &cache(), d(2026, 11, 28));
        assert_eq!(ahead[0].status, Status::Newer);
        assert!(row_line(&ahead[0]).contains("Nothing to do"));
        // an installed string we cannot parse is unknown, not current
        let odd = compare(&Installed { aircraft: Some("banana".into()), ..Default::default() }, &cache(), d(2026, 11, 28));
        assert!(matches!(odd[0].status, Status::Unknown(_)));
    }

    #[test]
    fn each_update_is_announced_once() {
        let mut c = cache();
        let rows = compare(&Installed { aircraft: Some("1.0.7.0".into()), rc: Some("10.0.9.0".into()), fly: None, camera_tag: None }, &c, d(2026, 11, 28));
        let first = new_updates(&mut c, &rows);
        assert_eq!(first.len(), 2, "{first:?}");
        assert!(first[0].starts_with("Firmware update available. An update is out for the drone: v01.00.0900"));
        assert!(first[1].contains("camera settings reset"));
        assert!(new_updates(&mut c, &rows).is_empty(), "no nagging");
        // a newer release is announced again
        c.releases.push(Release { date: "2026-12-01".into(), aircraft: Some("v01.00.1000".into()), ..Default::default() });
        let rows = compare(&Installed { aircraft: Some("1.0.7.0".into()), ..Default::default() }, &c, d(2026, 11, 28));
        assert_eq!(new_updates(&mut c, &rows).len(), 2);
    }

    #[test]
    fn app_update_wording() {
        let c = cache();
        let rows = compare(&Installed { fly: Some("1.21.2".into()), ..Default::default() }, &c, d(2026, 11, 28));
        let l = row_line(&rows[2]);
        assert!(l.starts_with("An update is out for the DJI Fly app: v1.21.16 (you have v1.21.2"), "{l}");
    }

    #[test]
    fn off_setting_does_nothing() {
        let cfg = Config { firmware_check: "off".into(), ..Config::default() };
        assert!(after_offload(&cfg).is_empty());
        assert_eq!(Config::default().firmware_check, "weekly");
    }
}
