//! The morning review: `<drafts>/<date>/review.json` (what the job made) and
//! `index.html` (the same, as a page to open in a browser) plus the page the
//! "Morning drafts" window shows, which adds thumbs and notes.
//!
//! The page is built here, on the server side, with every piece of text
//! escaped. The script on the page only copies text and posts votes; it never
//! builds markup from text. No external addresses anywhere.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::cut::picks::Captions;

pub const REVIEW_FILE: &str = "review.json";
pub const INDEX_FILE: &str = "index.html";
/// The window's address scheme (like the Still Grabber's `stills`).
pub const SCHEME: &str = "morning";
pub const PAGE_URL: &str = "morning://localhost/";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub preset: String,
    /// Relative to the review folder.
    pub file: String,
    pub secs: Option<f64>,
    /// The shots it was cut from, in words (`orbit 0001-03 (golden hour, slow)`).
    pub picks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StillItem {
    pub file: String,
    pub clip: String,
    pub t: f64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlightReview {
    /// The flight folder's name.
    pub name: String,
    /// `heuristic` or `ai:<model>`.
    pub source: String,
    /// Estimated AI spend for this flight, US dollars.
    pub ai_cost_usd: f64,
    /// Relative to the review folder.
    pub overview: Option<String>,
    pub drafts: Vec<Draft>,
    pub stills: Vec<StillItem>,
    pub captions: Captions,
    /// What did not work (the flight is still listed).
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub version: u32,
    /// `YYYY-MM-DD`.
    pub date: String,
    pub generated: String,
    pub flights: Vec<FlightReview>,
}

impl Review {
    pub fn new(date: &str, generated: &str) -> Review {
        Review {
            version: 1,
            date: date.to_string(),
            generated: generated.to_string(),
            flights: Vec::new(),
        }
    }

    /// Replace the flight of the same name, or add it.
    pub fn upsert(&mut self, f: FlightReview) {
        match self.flights.iter_mut().find(|x| x.name == f.name) {
            Some(slot) => *slot = f,
            None => self.flights.push(f),
        }
    }

    pub fn load(dir: &Path) -> Result<Review> {
        let p = dir.join(REVIEW_FILE);
        let r: Review = serde_json::from_slice(
            &std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?,
        )
        .with_context(|| format!("{} is not a review", p.display()))?;
        if r.version != 1 {
            bail!(
                "{}: review version {} is not supported",
                p.display(),
                r.version
            );
        }
        r.validate()?;
        Ok(r)
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        crate::imaging::write_atomic(&dir.join(REVIEW_FILE), &serde_json::to_vec_pretty(self)?)?;
        crate::imaging::write_atomic(&dir.join(INDEX_FILE), render(self, Mode::Static).as_bytes())
    }

    /// Every file path must stay inside the review folder.
    pub fn validate(&self) -> Result<()> {
        for a in self.assets() {
            let p = Path::new(&a);
            if p.is_absolute() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
                bail!("review lists a file outside its folder: {a}");
            }
        }
        Ok(())
    }

    /// Every file the page shows, in a fixed order. The window serves a file
    /// by its position in this list and nothing else.
    pub fn assets(&self) -> Vec<String> {
        let mut v = Vec::new();
        for f in &self.flights {
            v.extend(f.overview.iter().cloned());
            v.extend(f.drafts.iter().map(|d| d.file.clone()));
            v.extend(f.stills.iter().map(|s| s.file.clone()));
        }
        v
    }
}

/// The newest `<root>/<YYYY-MM-DD>/review.json`.
pub fn latest(root: &Path) -> Option<(PathBuf, Review)> {
    let mut days: Vec<(chrono::NaiveDate, PathBuf)> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let d = e
                .file_name()
                .to_string_lossy()
                .parse::<chrono::NaiveDate>()
                .ok()?;
            e.path().join(REVIEW_FILE).is_file().then(|| (d, e.path()))
        })
        .collect();
    days.sort();
    days.into_iter()
        .rev()
        .find_map(|(_, p)| Review::load(&p).ok().map(|r| (p, r)))
}

// ---------- the window's scheme ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Page,
    /// File number `n` of [`Review::assets`].
    Asset(usize),
    Missing,
}

/// `/` is the page, `/f/<n>` a file by number. Nothing in a URL is ever a path.
pub fn route(path: &str) -> Route {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        [""] | ["index.html"] => Route::Page,
        ["f", n] if !n.is_empty() && n.len() <= 8 && n.bytes().all(|c| c.is_ascii_digit()) => {
            n.parse().map(Route::Asset).unwrap_or(Route::Missing)
        }
        _ => Route::Missing,
    }
}

// ---------- the page ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `index.html` on disk: relative links, copy buttons.
    Static,
    /// The window: files by number, plus thumbs and a note box.
    App,
}

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

fn url_path(rel: &str) -> String {
    rel.split('/')
        .map(|seg| {
            seg.bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn source_label(source: &str) -> String {
    match source.strip_prefix("ai:") {
        Some(m) => format!("AI ({m})"),
        None => "Heuristic (no AI)".to_string(),
    }
}

const CSS: &str = "body{margin:0;background:#0B0B0C;color:#e8e6df;font:15px/1.5 -apple-system,system-ui,sans-serif}main{max-width:1180px;margin:0 auto;padding:24px}h1{font-size:22px;margin:0 0 4px;color:#C9A227}h2{font-size:18px;margin:0}h3{font-size:12px;letter-spacing:.08em;text-transform:uppercase;color:#a9a597;margin:18px 0 8px}.sub{color:#a9a597;font-size:13px}section.flight{border:1px solid #2a2a2b;border-radius:10px;padding:18px;margin:20px 0;background:#121214}.row{display:flex;gap:10px;align-items:baseline;flex-wrap:wrap}.badge{font-size:12px;border:1px solid #5a4c26;color:#C9A227;border-radius:99px;padding:1px 9px}.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(260px,1fr));gap:14px}figure{margin:0}img,video{width:100%;display:block;border-radius:6px;background:#000}figcaption{font-size:13px;color:#cfcbbd;margin-top:4px}.cap{margin:0 0 10px}.cap b{display:block;font-size:12px;color:#a9a597}.cap pre{white-space:pre-wrap;word-wrap:break-word;margin:2px 0 4px;font:13px/1.45 ui-monospace,monospace;background:#0B0B0C;border:1px solid #2a2a2b;border-radius:6px;padding:8px}button{font:inherit;font-size:12px;background:#1d1d20;color:#e8e6df;border:1px solid #3a3a3d;border-radius:6px;padding:2px 10px;cursor:pointer}button.on{border-color:#C9A227;color:#C9A227}.vote{display:flex;gap:6px;margin-top:6px}.vote input{flex:1;min-width:0;font:inherit;font-size:12px;background:#0B0B0C;color:#e8e6df;border:1px solid #3a3a3d;border-radius:6px;padding:2px 6px}.warn{color:#e0a33a;font-size:13px}";

const JS: &str = r#"
function copyText(t){
  if(navigator.clipboard&&navigator.clipboard.writeText){return navigator.clipboard.writeText(t).catch(function(){return fallback(t)})}
  return fallback(t)
}
function fallback(t){
  return new Promise(function(ok,no){
    var a=document.createElement('textarea');a.value=t;a.style.position='fixed';a.style.opacity='0';document.body.appendChild(a);a.select();
    var r=false;try{r=document.execCommand('copy')}catch(e){}
    document.body.removeChild(a);r?ok():no()
  })
}
document.addEventListener('click',function(e){
  var b=e.target.closest('button');if(!b){return}
  if(b.hasAttribute('data-copy')){
    var src=b.previousElementSibling;
    copyText(src.textContent).then(function(){b.textContent='Copied';setTimeout(function(){b.textContent='Copy'},1200)},function(){b.textContent='Select and copy'});
    return
  }
  var v=b.getAttribute('data-vote');
  if(v&&window.ipc){
    var box=b.closest('[data-k]');
    var note=box.querySelector('input').value;
    window.ipc.postMessage(JSON.stringify({t:'vote',f:Number(box.getAttribute('data-f')),k:box.getAttribute('data-k'),i:Number(box.getAttribute('data-i')),v:v,note:note}));
    box.querySelectorAll('button[data-vote]').forEach(function(x){x.classList.remove('on')});
    b.classList.add('on')
  }
});
"#;

fn votes(out: &mut String, f: usize, kind: &str, i: usize) {
    let _ = write!(
        out,
        "<div class=\"vote\" data-f=\"{f}\" data-k=\"{kind}\" data-i=\"{i}\"><button data-vote=\"up\" title=\"Like\">&#128077;</button><button data-vote=\"down\" title=\"Dislike\">&#128078;</button><input type=\"text\" maxlength=\"200\" placeholder=\"Optional note\"></div>"
    );
}

/// The whole page as one string.
pub fn render(r: &Review, mode: Mode) -> String {
    let assets = r.assets();
    let url = |rel: &str| -> String {
        match mode {
            Mode::Static => url_path(rel),
            Mode::App => format!(
                "/f/{}",
                assets.iter().position(|a| a == rel).unwrap_or(usize::MAX)
            ),
        }
    };
    let csp = match mode {
        Mode::Static => {
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src file: data:; media-src file:"
        }
        Mode::App => {
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src morning:; media-src morning:"
        }
    };
    let total_cost: f64 = r.flights.iter().map(|f| f.ai_cost_usd).sum();
    let mut o = String::new();
    let _ = write!(
        o,
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\"><title>Morning drafts {d}</title><style>{CSS}</style></head><body><main>\n<h1>Morning drafts</h1><div class=\"sub\">{d} &middot; {n} flight{s} &middot; made {g} &middot; estimated AI cost ${c:.2}</div>\n",
        d = esc(&r.date),
        n = r.flights.len(),
        s = if r.flights.len() == 1 { "" } else { "s" },
        g = esc(&r.generated),
        c = total_cost
    );
    if r.flights.is_empty() {
        o.push_str("<p>No new flights.</p>\n");
    }
    for (fi, f) in r.flights.iter().enumerate() {
        let _ = writeln!(
            o,
            "<section class=\"flight\"><div class=\"row\"><h2>{}</h2><span class=\"badge\">{}</span><span class=\"sub\">est. AI cost ${:.2}</span></div>",
            esc(&f.name),
            esc(&source_label(&f.source)),
            f.ai_cost_usd
        );
        for n in &f.notes {
            let _ = writeln!(o, "<div class=\"warn\">{}</div>", esc(n));
        }
        if let Some(ov) = &f.overview {
            let _ = writeln!(
                o,
                "<h3>Overview</h3><img src=\"{}\" alt=\"Overview sheet for {}\">",
                esc(&url(ov)),
                esc(&f.name)
            );
        }
        if !f.drafts.is_empty() {
            o.push_str("<h3>Drafts</h3><div class=\"grid\">\n");
            for (i, d) in f.drafts.iter().enumerate() {
                let secs = d
                    .secs
                    .map(|s| format!(" &middot; {s:.0} s"))
                    .unwrap_or_default();
                let _ = write!(
                    o,
                    "<figure><video controls preload=\"metadata\" src=\"{}\"></video><figcaption>{}{}</figcaption>",
                    esc(&url(&d.file)),
                    esc(&d.preset),
                    secs
                );
                if mode == Mode::App {
                    votes(&mut o, fi, "draft", i);
                }
                o.push_str("</figure>\n");
            }
            o.push_str("</div>\n");
        }
        if !f.stills.is_empty() {
            o.push_str("<h3>Stills</h3><div class=\"grid\">\n");
            for (i, s) in f.stills.iter().enumerate() {
                let _ = write!(
                    o,
                    "<figure><img src=\"{}\" alt=\"{}\"><figcaption>{} at {:.1}s &middot; {}</figcaption>",
                    esc(&url(&s.file)),
                    esc(&s.reason),
                    esc(&s.clip),
                    s.t,
                    esc(&s.reason)
                );
                if mode == Mode::App {
                    votes(&mut o, fi, "still", i);
                }
                o.push_str("</figure>\n");
            }
            o.push_str("</div>\n");
        }
        let c = &f.captions;
        let caps = [
            ("Google Business Profile post", &c.gbp_post),
            ("YouTube title", &c.youtube_title),
            ("YouTube description", &c.youtube_description),
            ("X", &c.x),
            ("Bluesky", &c.bluesky),
            ("Alt text", &c.alt_text),
        ];
        if caps.iter().any(|(_, t)| !t.trim().is_empty()) {
            o.push_str("<h3>Captions</h3>\n");
            for (label, text) in caps.iter().filter(|(_, t)| !t.trim().is_empty()) {
                let _ = writeln!(
                    o,
                    "<div class=\"cap\"><b>{}</b><pre>{}</pre><button data-copy>Copy</button></div>",
                    esc(label),
                    esc(text)
                );
            }
        }
        o.push_str("</section>\n");
    }
    let _ = writeln!(o, "</main><script>{JS}</script></body></html>");
    o
}
