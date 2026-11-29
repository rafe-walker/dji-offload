//! `dji-offload share FLIGHT|FILES`: a public-safe "free set" of stills (and
//! optionally short clips) for the website's free-aerials page, the Google
//! Business Profile and social posts.
//!
//! Every still is decoded, converted to sRGB and re-encoded, which drops all
//! metadata; only then are the few allowed fields written (credit, licence,
//! caption, and GPS when `--keep-gps` is given). The finished bytes are read
//! back and refused if they still mention the maker, carry an unexpected EXIF
//! tag or hold GPS that was not asked for. Output file names never contain the
//! camera file name (the mapping stays in `.dji-offload/`).
//!
//! The people/plate check is a helper that points a human at pictures worth a
//! look. It is not a guarantee, and nothing is ever blurred automatically.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::state_dir;
use crate::geo::Place;
use crate::imaging;
use crate::jobs::Job;
use crate::stills::{FFMPEG_HINT, find_tool};
use crate::target::{Aim, Choices};

pub const CREDIT_NAME: &str = "Stronghold Precision Aerials";
pub const LICENCE_NAME: &str = "CC BY 4.0";
pub const LICENCE_URL: &str = "https://creativecommons.org/licenses/by/4.0/";
pub const PAGE_URL: &str = "https://strongholdprecisionaerials.com/free-aerials";
/// Long-edge sizes of the web and download copies.
pub const SIZES: [u32; 2] = [1600, 2400];
const QUALITY: u8 = 85;
pub const MAX_CLIP_SECS: f64 = 16.0;
const MAX_PICK_CLIPS: usize = 3;
const VISION_TIMEOUT: Duration = Duration::from_secs(180);

/// Brand gold and near-black for the credit strip.
const GOLD: [u8; 3] = [0xC9, 0xA2, 0x27];
const INK: [u8; 3] = [0x0B, 0x0B, 0x0C];
/// Social copies: name, width, height. Never upscaled beyond the source.
pub const SOCIAL: [(&str, u32, u32); 4] = [("square", 1080, 1080), ("portrait", 1080, 1350), ("story", 1080, 1920), ("card", 1200, 630)];

// ---------------------------------------------------------------------------
// Licence sets
// ---------------------------------------------------------------------------

/// Which terms a set is made under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SetKind {
    /// CC BY 4.0, for anyone.
    Open,
    /// Free to use with credit by one named partner; no redistribution.
    Partner,
    /// Free to use with credit to promote the local area only.
    Area,
}

impl SetKind {
    pub fn parse(s: &str) -> Result<SetKind> {
        match s.trim().to_lowercase().as_str() {
            "open" => Ok(SetKind::Open),
            "partner" => Ok(SetKind::Partner),
            "area" => Ok(SetKind::Area),
            other => bail!("--set must be open, partner or area (not \"{other}\")"),
        }
    }
}

/// The area an `area` set is for when `--to` is not given.
pub const DEFAULT_AREA: &str = "Cochise County, Arizona";

/// The terms a set carries, written into every picture's metadata and into
/// `LICENSE.txt`.
#[derive(Debug, Clone, PartialEq)]
pub struct Licence {
    pub kind: SetKind,
    /// Short name, as in the copyright line.
    pub name: String,
    /// A licence URL (CC BY only); empty for the other sets.
    pub url: String,
    /// The XMP UsageTerms sentence.
    pub terms: String,
    /// Partner name or area, when the set has one.
    pub to: Option<String>,
}

impl Licence {
    pub fn open() -> Licence {
        Licence {
            kind: SetKind::Open,
            name: LICENCE_NAME.into(),
            url: LICENCE_URL.into(),
            terms: format!("{LICENCE_NAME} ({LICENCE_URL}). Credit: {CREDIT_NAME}"),
            to: None,
        }
    }

    pub fn new(kind: SetKind, to: Option<&str>) -> Result<Licence> {
        let to = to.map(str::trim).filter(|t| !t.is_empty());
        if let Some(t) = to
            && (t.chars().count() > 80 || t.chars().any(char::is_control))
        {
            bail!("--to must be a short name (80 letters at most, one line)");
        }
        Ok(match kind {
            SetKind::Open => Licence::open(),
            SetKind::Partner => {
                let Some(p) = to else { bail!("--set partner needs --to \"Partner name\" (who the pictures are for)") };
                Licence {
                    kind,
                    name: format!("Licensed to {p} only, no redistribution"),
                    url: String::new(),
                    terms: format!("Free to use with credit by {p} only. No redistribution. Credit: {CREDIT_NAME}. Terms: {PAGE_URL}"),
                    to: Some(p.into()),
                }
            }
            SetKind::Area => {
                let a = to.unwrap_or(DEFAULT_AREA);
                Licence {
                    kind,
                    name: format!("Free local-area promotion use ({a}), credit required"),
                    url: String::new(),
                    terms: format!("Free to use with credit to promote {a} only. No resale or redistribution. Credit: {CREDIT_NAME}. Terms: {PAGE_URL}"),
                    to: Some(a.into()),
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

/// The only metadata a shared still may carry.
#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub artist: String,
    pub copyright: String,
    pub terms: String,
    pub web: String,
    pub licence_url: String,
    pub caption: Option<String>,
    pub gps: Option<(f64, f64)>,
}

impl Meta {
    #[cfg(test)]
    pub fn new(year: i32, caption: Option<&str>, gps: Option<(f64, f64)>) -> Meta {
        Meta::licensed(year, caption, gps, &Licence::open())
    }

    pub fn licensed(year: i32, caption: Option<&str>, gps: Option<(f64, f64)>, l: &Licence) -> Meta {
        Meta {
            artist: CREDIT_NAME.into(),
            copyright: format!("\u{a9} {year} {CREDIT_NAME}. {}", l.name),
            terms: l.terms.clone(),
            web: PAGE_URL.into(),
            licence_url: l.url.clone(),
            caption: caption.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()),
            gps,
        }
    }
}

pub(crate) enum Val {
    Ascii(String),
    Long(u32),
    Rationals(Vec<(u32, u32)>),
}

impl Val {
    fn parts(&self) -> (u16, u32, Vec<u8>) {
        match self {
            Val::Ascii(s) => {
                let mut b = s.as_bytes().to_vec();
                b.push(0);
                (2, b.len() as u32, b)
            }
            Val::Long(v) => (4, 1, v.to_be_bytes().to_vec()),
            Val::Rationals(r) => (5, r.len() as u32, r.iter().flat_map(|(n, d)| n.to_be_bytes().into_iter().chain(d.to_be_bytes())).collect()),
        }
    }
}

/// One TIFF IFD (big-endian) starting `start` bytes into the TIFF block.
fn ifd_bytes(entries: &[(u16, Val)], start: u32) -> Vec<u8> {
    let mut sorted: Vec<&(u16, Val)> = entries.iter().collect();
    sorted.sort_by_key(|e| e.0);
    let fixed = 2 + 12 * sorted.len() as u32 + 4;
    let mut head = (sorted.len() as u16).to_be_bytes().to_vec();
    let mut data: Vec<u8> = Vec::new();
    for (tag, val) in sorted {
        let (typ, count, bytes) = val.parts();
        head.extend(tag.to_be_bytes());
        head.extend(typ.to_be_bytes());
        head.extend(count.to_be_bytes());
        if bytes.len() <= 4 {
            let mut b = bytes;
            b.resize(4, 0);
            head.extend(b);
        } else {
            head.extend((start + fixed + data.len() as u32).to_be_bytes());
            data.extend(bytes);
            if data.len() % 2 == 1 {
                data.push(0);
            }
        }
    }
    head.extend(0u32.to_be_bytes());
    head.extend(data);
    head
}

fn dms(v: f64) -> Vec<(u32, u32)> {
    let v = v.abs();
    let d = v.floor();
    let m = ((v - d) * 60.0).floor();
    let s = ((v - d) * 60.0 - m) * 60.0;
    vec![(d as u32, 1), (m as u32, 1), ((s * 10000.0).round() as u32, 10000)]
}

/// A TIFF block: IFD0 with `entries`, plus a GPS IFD when `gps` is given.
pub(crate) fn tiff_block(mut entries: Vec<(u16, Val)>, gps: Option<(f64, f64)>) -> Vec<u8> {
    if gps.is_some() {
        entries.push((0x8825, Val::Long(0)));
    }
    let size0 = ifd_bytes(&entries, 8).len() as u32;
    let gps_off = 8 + size0;
    if let Some(e) = entries.iter_mut().find(|e| e.0 == 0x8825) {
        e.1 = Val::Long(gps_off);
    }
    let mut out = b"MM\x00\x2a\x00\x00\x00\x08".to_vec();
    out.extend(ifd_bytes(&entries, 8));
    if let Some((lat, lon)) = gps {
        let g = vec![
            (1, Val::Ascii(if lat < 0.0 { "S" } else { "N" }.into())),
            (2, Val::Rationals(dms(lat))),
            (3, Val::Ascii(if lon < 0.0 { "W" } else { "E" }.into())),
            (4, Val::Rationals(dms(lon))),
        ];
        out.extend(ifd_bytes(&g, gps_off));
    }
    out
}

fn exif_segment(meta: &Meta) -> Vec<u8> {
    let mut e = vec![(0x013b, Val::Ascii(meta.artist.clone())), (0x8298, Val::Ascii(meta.copyright.clone()))];
    if let Some(c) = &meta.caption {
        e.push((0x010e, Val::Ascii(c.clone())));
    }
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(tiff_block(e, meta.gps));
    app_segment(0xe1, &payload)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn xmp_packet(meta: &Meta) -> String {
    let alt = |tag: &str, v: &str| format!("   <{tag}><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></{tag}>\n", esc(v));
    let mut body = String::new();
    body.push_str(&format!("   <dc:creator><rdf:Seq><rdf:li>{}</rdf:li></rdf:Seq></dc:creator>\n", esc(&meta.artist)));
    body.push_str(&alt("dc:rights", &meta.copyright));
    if let Some(c) = &meta.caption {
        body.push_str(&alt("dc:title", c));
        body.push_str(&alt("dc:description", c));
    }
    body.push_str(&alt("xmpRights:UsageTerms", &meta.terms));
    body.push_str(&format!("   <xmpRights:WebStatement>{}</xmpRights:WebStatement>\n", esc(&meta.web)));
    body.push_str("   <xmpRights:Marked>True</xmpRights:Marked>\n");
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n  <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:xmpRights=\"http://ns.adobe.com/xap/1.0/rights/\" xmlns:cc=\"http://creativecommons.org/ns#\"{}>\n{body}  </rdf:Description>\n </rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>",
        if meta.licence_url.is_empty() { String::new() } else { format!(" cc:license=\"{}\"", esc(&meta.licence_url)) }
    )
}

fn app_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0xff, marker];
    v.extend(((payload.len() + 2) as u16).to_be_bytes());
    v.extend(payload);
    v
}

fn xmp_segment(meta: &Meta) -> Result<Vec<u8>> {
    let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    payload.extend(xmp_packet(meta).as_bytes());
    if payload.len() + 2 > 65535 {
        bail!("the caption is too long to store in the picture");
    }
    Ok(app_segment(0xe1, &payload))
}

/// Walk the JPEG's marker segments before the scan: `(marker, whole segment)`,
/// then the rest of the file from SOS on.
type Segments<'a> = (Vec<(u8, &'a [u8])>, &'a [u8]);

fn jpeg_segments(jpeg: &[u8]) -> Result<Segments<'_>> {
    if jpeg.len() < 4 || jpeg[0] != 0xff || jpeg[1] != 0xd8 {
        bail!("not a JPEG");
    }
    let mut segs = Vec::new();
    let mut pos = 2;
    loop {
        if pos + 4 > jpeg.len() || jpeg[pos] != 0xff {
            bail!("damaged JPEG");
        }
        let m = jpeg[pos + 1];
        if m == 0xda {
            return Ok((segs, &jpeg[pos..]));
        }
        if m == 0xff {
            pos += 1;
            continue;
        }
        let len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        if len < 2 || pos + 2 + len > jpeg.len() {
            bail!("damaged JPEG");
        }
        segs.push((m, &jpeg[pos..pos + 2 + len]));
        pos += 2 + len;
    }
}

/// Drop every APP segment (except the JFIF APP0) and comment, then put `extra`
/// right after SOI/APP0.
pub fn rewrite_metadata(jpeg: &[u8], extra: &[Vec<u8>]) -> Result<Vec<u8>> {
    let (segs, scan) = jpeg_segments(jpeg)?;
    let mut out = vec![0xff, 0xd8];
    let mut inserted = false;
    let put_extra = |out: &mut Vec<u8>| {
        for e in extra {
            out.extend(e);
        }
    };
    for (m, s) in segs {
        let dropped = (0xe1..=0xef).contains(&m) || m == 0xfe;
        if dropped {
            continue;
        }
        if !inserted && m != 0xe0 {
            put_extra(&mut out);
            inserted = true;
        }
        out.extend(s);
    }
    if !inserted {
        put_extra(&mut out);
    }
    out.extend(scan);
    Ok(out)
}

/// Pure-Rust path: strip everything, write EXIF (Artist, Copyright, caption,
/// GPS if given) and XMP.
pub fn embed_native(jpeg: &[u8], meta: &Meta) -> Result<Vec<u8>> {
    rewrite_metadata(jpeg, &[exif_segment(meta), xmp_segment(meta)?])
}

/// exiftool path: the file is already clean; write the same fields plus IPTC.
pub fn exiftool_args(meta: &Meta, file: &Path) -> Vec<String> {
    let mut a: Vec<String> = vec!["-overwrite_original".into(), "-q".into(), "-all=".into()];
    let mut t = |s: String| a.push(s);
    t(format!("-Artist={}", meta.artist));
    t(format!("-Copyright={}", meta.copyright));
    t(format!("-XMP-dc:Creator={}", meta.artist));
    t(format!("-XMP-dc:Rights={}", meta.copyright));
    t(format!("-XMP-xmpRights:UsageTerms={}", meta.terms));
    t(format!("-XMP-xmpRights:WebStatement={}", meta.web));
    t("-XMP-xmpRights:Marked=True".into());
    if !meta.licence_url.is_empty() {
        t(format!("-XMP-cc:License={}", meta.licence_url));
    }
    t(format!("-IPTC:By-line={}", meta.artist));
    t(format!("-IPTC:CopyrightNotice={}", meta.copyright));
    if let Some(c) = &meta.caption {
        t(format!("-ImageDescription={c}"));
        t(format!("-XMP-dc:Title={c}"));
        t(format!("-XMP-dc:Description={c}"));
        t(format!("-IPTC:Caption-Abstract={c}"));
    }
    if let Some((lat, lon)) = meta.gps {
        t(format!("-GPSLatitude={}", lat.abs()));
        t(format!("-GPSLatitudeRef={}", if lat < 0.0 { "S" } else { "N" }));
        t(format!("-GPSLongitude={}", lon.abs()));
        t(format!("-GPSLongitudeRef={}", if lon < 0.0 { "W" } else { "E" }));
    }
    a.push(file.display().to_string());
    a
}

fn embed_exiftool(exiftool: &Path, jpeg: &[u8], meta: &Meta, tmp_dir: &Path) -> Result<Vec<u8>> {
    let tmp = tmp_dir.join(format!(".share-{}.jpg", std::process::id()));
    fs::write(&tmp, jpeg)?;
    let res = Command::new(exiftool).args(exiftool_args(meta, &tmp)).output().context("running exiftool");
    let out = match res {
        Ok(o) if o.status.success() => fs::read(&tmp).context("reading the exiftool result"),
        Ok(o) => Err(anyhow::anyhow!("exiftool failed: {}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => Err(e),
    };
    let _ = fs::remove_file(&tmp);
    out
}

/// GPS of a source picture, if it has a valid fix.
pub fn read_gps(path: &Path) -> Option<(f64, f64)> {
    let f = fs::File::open(path).ok()?;
    let ex = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(f)).ok()?;
    let coord = |tag, reftag| -> Option<f64> {
        let f = ex.get_field(tag, exif::In::PRIMARY)?;
        let exif::Value::Rational(ref v) = f.value else { return None };
        if v.len() < 3 {
            return None;
        }
        let deg = v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0;
        let r = ex.get_field(reftag, exif::In::PRIMARY)?.display_value().to_string();
        Some(if r.contains('S') || r.contains('W') { -deg } else { deg })
    };
    let (lat, lon) = (coord(exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef)?, coord(exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef)?);
    (lat.abs() <= 90.0 && lon.abs() <= 180.0 && (lat != 0.0 || lon != 0.0)).then_some((lat, lon))
}

/// Layout tags exiftool adds whenever it writes an EXIF block. They say nothing
/// about the camera, the time or the place, so the check lets them through.
/// Everything else (Make, Model, serial, Software, lens, dates, GPS) is refused.
const STRUCTURAL_TAGS: [exif::Tag; 9] = [
    exif::Tag::XResolution,
    exif::Tag::YResolution,
    exif::Tag::ResolutionUnit,
    exif::Tag::YCbCrPositioning,
    exif::Tag::ExifVersion,
    exif::Tag::ComponentsConfiguration,
    exif::Tag::ColorSpace,
    exif::Tag::PixelXDimension,
    exif::Tag::PixelYDimension,
];

const MAKER_WORDS: [&str; 3] = ["dji", "mavic", "hasselblad"];

fn contains_ci(hay: &[u8], needle: &str) -> bool {
    let n = needle.as_bytes();
    hay.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// The parts of a file that can hold metadata: a JPEG's header segments, an
/// MP4's boxes except `mdat`. Compressed picture data is skipped on purpose:
/// it is random-looking and would match a short word by chance.
fn metadata_parts(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.starts_with(&[0xff, 0xd8]) {
        return match jpeg_segments(bytes) {
            Ok((_, scan)) => vec![&bytes[..bytes.len() - scan.len()]],
            Err(_) => vec![bytes],
        };
    }
    if bytes.len() > 8 && &bytes[4..8] == b"ftyp" {
        let mut parts = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= bytes.len() {
            let size = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
            let (hdr, total) = match size {
                0 => (8, bytes.len() - pos),
                1 if pos + 16 <= bytes.len() => (16, u64::from_be_bytes(bytes[pos + 8..pos + 16].try_into().unwrap()) as usize),
                _ => (8, size),
            };
            if total < hdr || pos + total > bytes.len() {
                return vec![bytes];
            }
            if &bytes[pos + 4..pos + 8] != b"mdat" {
                parts.push(&bytes[pos..pos + total]);
            }
            pos += total;
        }
        return parts;
    }
    vec![bytes]
}

/// Problems that make a file unsafe to publish (empty = clean).
pub fn leak_check(bytes: &[u8], keep_gps: bool) -> Vec<String> {
    let mut bad = Vec::new();
    let parts = metadata_parts(bytes);
    let any = |w: &str| parts.iter().any(|p| contains_ci(p, w));
    if MAKER_WORDS.iter().any(|w| any(w)) {
        bad.push("the file still mentions the aircraft maker".to_string());
    }
    if !keep_gps && (any("GPSLatitude") || any("exif:GPS")) {
        bad.push("XMP position data present".into());
    }
    if bytes.starts_with(&[0xff, 0xd8])
        && let Ok(ex) = exif::Reader::new().read_from_container(&mut Cursor::new(bytes))
    {
        use exif::Tag;
        for f in ex.fields() {
            let t = f.tag;
            let gps = t.0 == exif::Context::Gps;
            let allowed = [Tag::Artist, Tag::Copyright, Tag::ImageDescription].contains(&t) || STRUCTURAL_TAGS.contains(&t) || (gps && keep_gps) || t == Tag::GPSInfoIFDPointer && keep_gps;
            if !allowed {
                bad.push(if gps { "GPS present".to_string() } else { format!("unexpected EXIF tag {t}") });
            }
        }
    }
    bad
}

// ---------------------------------------------------------------------------
// People / plate detection (a helper, not a guarantee)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Detection {
    pub faces: usize,
    pub people: usize,
    pub plates: usize,
}

pub trait Detector {
    fn name(&self) -> String;
    /// Detections per file; a file missing from the map was not scanned.
    fn scan(&self, files: &[PathBuf]) -> Result<BTreeMap<PathBuf, Detection>>;
}

/// No detector available: every image needs review.
pub struct NoDetector(pub String);

impl Detector for NoDetector {
    fn name(&self) -> String {
        format!("none ({})", self.0)
    }
    fn scan(&self, _: &[PathBuf]) -> Result<BTreeMap<PathBuf, Detection>> {
        bail!("{}", self.0)
    }
}

/// Apple's Vision framework through a small Swift script (macOS only).
pub struct Vision;

const VISION_SWIFT: &str = include_str!("share/vision.swift");

/// `{"file":..,"faces":n,"people":n,"plates":n}` lines; lines with an
/// `error` are ignored (that file counts as not scanned).
pub fn parse_vision_output(out: &str) -> BTreeMap<PathBuf, Detection> {
    let mut m = BTreeMap::new();
    for line in out.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v.get("error").is_some() {
            continue;
        }
        let Some(file) = v.get("file").and_then(|f| f.as_str()) else { continue };
        let n = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0) as usize;
        m.insert(PathBuf::from(file), Detection { faces: n("faces"), people: n("people"), plates: n("plates") });
    }
    m
}

fn swift_command() -> Option<Command> {
    if Path::new("/usr/bin/swift").is_file() {
        return Some(Command::new("/usr/bin/swift"));
    }
    Path::new("/usr/bin/xcrun").is_file().then(|| {
        let mut c = Command::new("/usr/bin/xcrun");
        c.arg("swift");
        c
    })
}

impl Detector for Vision {
    fn name(&self) -> String {
        "apple-vision".into()
    }
    fn scan(&self, files: &[PathBuf]) -> Result<BTreeMap<PathBuf, Detection>> {
        if !cfg!(target_os = "macos") {
            bail!("Apple Vision is only available on macOS");
        }
        let mut cmd = swift_command().context("Swift is not installed (run `xcode-select --install`)")?;
        let dir = std::env::temp_dir().join(format!("dji-offload-vision-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let script = dir.join("vision.swift");
        fs::write(&script, VISION_SWIFT)?;
        let mut child = cmd
            .arg(&script)
            .args(files)
            .env("CLANG_MODULE_CACHE_PATH", dir.join("modcache"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting Swift")?;
        let mut stdout = child.stdout.take().context("no stdout")?;
        let mut stderr = child.stderr.take().context("no stderr")?;
        let t_out = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stdout.read_to_string(&mut s);
            s
        });
        let t_err = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });
        let start = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait()? {
                break Some(s);
            }
            if start.elapsed() > VISION_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let out = t_out.join().unwrap_or_default();
        let err = t_err.join().unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        match status {
            None => bail!("the Vision helper timed out"),
            Some(s) if !s.success() => bail!("the Vision helper failed: {}", err.lines().last().unwrap_or("").trim()),
            Some(_) => Ok(parse_vision_output(&out)),
        }
    }
}

/// The detector for this machine: Vision on macOS, else none.
pub fn default_detector() -> Box<dyn Detector> {
    if cfg!(target_os = "macos") { Box::new(Vision) } else { Box::new(NoDetector("Apple Vision is only available on macOS".into())) }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Review {
    pub approved: bool,
    pub reasons: Vec<String>,
}

/// The review decision for one picture. `None` = not scanned.
pub fn judge(d: Option<&Detection>, why_not_scanned: &str) -> Review {
    let Some(d) = d else {
        return Review { approved: false, reasons: vec![format!("not scanned: {why_not_scanned}")] };
    };
    let mut reasons = Vec::new();
    if d.faces > 0 {
        reasons.push(format!("face detected ({})", d.faces));
    }
    if d.people > 0 {
        reasons.push(format!("person detected ({})", d.people));
    }
    if d.plates > 0 {
        reasons.push(format!("possible number plate or text ({})", d.plates));
    }
    Review { approved: reasons.is_empty(), reasons }
}

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Inputs {
    pub flight: PathBuf,
    pub stills: Vec<PathBuf>,
    pub videos: Vec<PathBuf>,
    pub scanned_dirs: bool,
}

fn ext_lower(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn is_still(p: &Path) -> bool {
    matches!(ext_lower(p).as_str(), "jpg" | "jpeg")
}

fn is_video(p: &Path) -> bool {
    matches!(ext_lower(p).as_str(), "mp4" | "mov" | "m4v")
}

fn flight_of(p: &Path) -> PathBuf {
    let dir = if p.is_dir() { p.to_path_buf() } else { p.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")) };
    if dir.file_name().is_some_and(|n| n == "Stills") { dir.parent().map(Path::to_path_buf).unwrap_or(dir) } else { dir }
}

fn jpgs_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_still(p) && !p.file_name().unwrap_or_default().to_string_lossy().starts_with('.')).collect())
        .unwrap_or_default();
    v.sort();
    v
}

pub fn resolve_inputs(targets: &[PathBuf]) -> Result<Inputs> {
    let mut inp = Inputs::default();
    for t in targets {
        if inp.flight.as_os_str().is_empty() {
            inp.flight = flight_of(t);
        }
        if t.is_dir() {
            inp.scanned_dirs = true;
            let f = flight_of(t);
            inp.stills.extend(jpgs_in(&f));
            inp.stills.extend(jpgs_in(&f.join("Stills")));
        } else if t.is_file() && is_still(t) {
            inp.stills.push(t.clone());
        } else if t.is_file() && is_video(t) {
            inp.videos.push(t.clone());
        } else if !t.exists() {
            bail!("{} does not exist", t.display());
        } else {
            bail!("{} is not a flight folder, a JPEG or a video clip", t.display());
        }
    }
    inp.stills.dedup();
    if inp.stills.is_empty() && inp.videos.is_empty() && !inp.scanned_dirs {
        bail!("nothing to share");
    }
    Ok(inp)
}

/// Captions: `--caption-file` (file name or stem -> text) first, then the
/// flight's `picks.json` (a still's `reason` by clip stem, or the single
/// `alt_text`).
pub struct Captions {
    file: BTreeMap<String, String>,
    picks: Vec<(String, String)>,
    alt: Option<String>,
}

impl Captions {
    pub fn load(caption_file: Option<&Path>, flight: &Path) -> Result<Captions> {
        let mut file = BTreeMap::new();
        if let Some(p) = caption_file {
            let v: BTreeMap<String, String> = serde_json::from_slice(&fs::read(p).with_context(|| format!("reading {}", p.display()))?)
                .with_context(|| format!("{} must be a JSON object of file name -> caption", p.display()))?;
            file = v.into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect();
        }
        let mut picks = Vec::new();
        let mut alt = None;
        if let Ok(b) = fs::read(flight.join(".dji-offload").join("picks.json"))
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&b)
        {
            for s in v["stills"].as_array().into_iter().flatten() {
                if let (Some(c), Some(r)) = (s["clip"].as_str(), s["reason"].as_str())
                    && !r.trim().is_empty()
                {
                    picks.push((c.to_lowercase(), r.trim().to_string()));
                }
            }
            alt = v["captions"]["alt_text"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        }
        Ok(Captions { file, picks, alt })
    }

    pub fn for_file(&self, src: &Path, only_one_still: bool) -> Option<String> {
        let name = src.file_name()?.to_string_lossy().to_lowercase();
        let stem = src.file_stem()?.to_string_lossy().to_lowercase();
        if let Some(c) = self.file.get(&name).or_else(|| self.file.get(&stem)) {
            return Some(c.clone());
        }
        if let Some((_, r)) = self.picks.iter().find(|(clip, _)| stem.starts_with(clip.as_str())) {
            return Some(r.clone());
        }
        if only_one_still { self.alt.clone() } else { None }
    }

    fn picks_json(flight: &Path) -> Vec<(String, f64, f64)> {
        let Ok(b) = fs::read(flight.join(".dji-offload").join("picks.json")) else { return Vec::new() };
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&b) else { return Vec::new() };
        v["picks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["clip"].as_str()?.to_string(), p["in"].as_f64()?, p["out"].as_f64()?)))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Clips
// ---------------------------------------------------------------------------

pub fn clip_args(src: &Path, start: f64, secs: f64, out: &Path) -> Vec<String> {
    let s = |x: &str| x.to_string();
    vec![
        s("-y"), s("-hide_banner"), s("-loglevel"), s("error"),
        s("-ss"), format!("{start:.3}"), s("-i"), src.display().to_string(), s("-t"), format!("{:.3}", secs.min(MAX_CLIP_SECS)),
        s("-map"), s("0:v:0"), s("-an"), s("-sn"), s("-dn"),
        s("-vf"), s("scale=-2:min(1080\\,ih)"),
        s("-c:v"), s("libx264"), s("-profile:v"), s("high"), s("-preset"), s("medium"), s("-crf"), s("23"),
        s("-maxrate"), s("6M"), s("-bufsize"), s("12M"), s("-pix_fmt"), s("yuv420p"),
        s("-movflags"), s("+faststart"),
        s("-map_metadata"), s("-1"), s("-map_metadata:s:v"), s("-1"), s("-map_chapters"), s("-1"),
        s("-fflags"), s("+bitexact"), s("-flags:v"), s("+bitexact"),
        s("-metadata:s:v:0"), s("handler_name=Video"),
        out.display().to_string(),
    ]
}

struct ClipJob {
    src: PathBuf,
    start: f64,
    secs: f64,
}

fn clip_jobs(o: &Opts, inp: &Inputs, note: &dyn Fn(&str)) -> Vec<ClipJob> {
    let mut jobs: Vec<ClipJob> = inp.videos.iter().map(|v| ClipJob { src: v.clone(), start: o.clip_start.unwrap_or(0.0), secs: o.clip_secs.clamp(1.0, MAX_CLIP_SECS) }).collect();
    if inp.scanned_dirs && jobs.is_empty() {
        let clips = crate::editcopy::clips_in(&inp.flight);
        let picks = Captions::picks_json(&inp.flight);
        for (stem, tin, tout) in picks.into_iter().take(MAX_PICK_CLIPS) {
            let Some(clip) = clips.iter().find(|c| c.file_stem().is_some_and(|s| s.to_string_lossy() == stem)) else { continue };
            let fixed = crate::editcopy::out_path(&inp.flight, clip);
            let src = if fixed.is_file() { fixed } else { clip.clone() };
            jobs.push(ClipJob { src, start: tin.max(0.0), secs: (tout - tin).clamp(1.0, MAX_CLIP_SECS) });
        }
        if jobs.is_empty() {
            note("no clips: the flight has no picks.json; pass a clip file to cut from it (--clip-start, --clip-secs)");
        }
    }
    jobs
}

// ---------------------------------------------------------------------------
// The command
// ---------------------------------------------------------------------------

pub struct Opts {
    pub targets: Vec<PathBuf>,
    pub out: Option<PathBuf>,
    pub clips: bool,
    pub clip_start: Option<f64>,
    pub clip_secs: f64,
    pub caption_file: Option<PathBuf>,
    pub keep_gps: bool,
    /// Licence variant of the set.
    pub set: SetKind,
    /// Partner name (`partner`) or area (`area`).
    pub to: Option<String>,
    /// Build a set from a client's flight anyway.
    pub client_ok: bool,
    /// Build a set from a flight kept for the paid library (catalog) anyway.
    pub library_ok: bool,
    /// Town or area name for `public.json` instead of the one from the parcel data.
    pub place: Option<String>,
    /// Short title for every picture in `public.json` instead of one from the caption.
    pub title: Option<String>,
}

impl Opts {
    pub fn new(targets: Vec<PathBuf>) -> Opts {
        Opts {
            targets,
            out: None,
            clips: false,
            clip_start: None,
            clip_secs: 12.0,
            caption_file: None,
            keep_gps: false,
            set: SetKind::Open,
            to: None,
            client_ok: false,
            library_ok: false,
            place: None,
            title: None,
        }
    }
}

pub struct Env<'a> {
    pub year: i32,
    pub date: String,
    pub exiftool: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub detector: &'a dyn Detector,
    /// The flight's job when already known (tests); `None` looks the job and
    /// the place up in the ledger.
    pub job: Option<Job>,
    /// The flight's place when already known (used only when `job` is given).
    pub place: Option<Place>,
    /// The give-away log (CSV) to append to; `None` = no log.
    pub log: Option<PathBuf>,
}

/// The job and place the ledger has for a flight folder (`<date>/<Flight-N_HHMM>`).
pub fn flight_record(flight: &Path) -> Option<(Option<Job>, Place)> {
    let ledger = crate::ledger::Ledger::open(&state_dir().ok()?.join("ledger.db")).ok()?;
    let want = flight.file_name()?.to_string_lossy().to_string();
    let date_hint = flight.parent().and_then(|p| p.file_name()).and_then(|n| n.to_string_lossy().parse::<chrono::NaiveDate>().ok());
    let (f, place) = ledger.all_flights().ok()?.into_iter().find(|(f, _)| f.folder.as_deref() == Some(want.as_str()) && date_hint.is_none_or(|d| d == f.date))?;
    Some((ledger.job(f.date, f.num).ok().flatten(), place))
}

// ---------------------------------------------------------------------------
// Place and title for public.json
// ---------------------------------------------------------------------------

const MAX_PLACE: usize = 60;
const MAX_TITLE: usize = 70;

/// The public place name of a flight: the town if it was inside one, else the
/// county when the flight fell on a county parcel. Never a street address,
/// parcel number or position.
pub fn public_place(p: &Place) -> Option<String> {
    if p.geotagged == 0 && p.centre.is_none() {
        return None;
    }
    match &p.city {
        Some(c) if !c.trim().is_empty() => Some(format!("{}, Arizona", c.trim())),
        _ if !p.parcels.is_empty() => Some(DEFAULT_AREA.to_string()),
        _ => None,
    }
}

fn mentions_maker(s: &str) -> bool {
    MAKER_WORDS.iter().any(|w| contains_ci(s.as_bytes(), w))
}

/// Check a `--place`: a town or area name only (no house numbers or parcel numbers).
pub fn valid_place(s: &str) -> Result<String> {
    let raw_control = s.chars().any(char::is_control);
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() || s.chars().count() > MAX_PLACE || raw_control {
        bail!("--place must be a short town or area name ({MAX_PLACE} letters at most, one line)");
    }
    if s.chars().any(|c| c.is_ascii_digit()) {
        bail!("--place must be a town or area name only, like \"Sierra Vista, Arizona\", never a street address or parcel number (it has a digit)");
    }
    if mentions_maker(&s) {
        bail!("--place must not name the aircraft maker");
    }
    Ok(s)
}

/// Check a `--title`: one short line.
pub fn valid_title(s: &str) -> Result<String> {
    let raw_control = s.chars().any(char::is_control);
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() || s.chars().count() > MAX_TITLE || raw_control {
        bail!("--title must be one short line ({MAX_TITLE} letters at most)");
    }
    if mentions_maker(&s) {
        bail!("--title must not name the aircraft maker");
    }
    Ok(s)
}

/// A short title from a caption: its first sentence, cut at a word to fit.
pub fn title_from_caption(caption: &str) -> Option<String> {
    let one = caption.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = one.split_inclusive(". ").next().unwrap_or(&one).trim().trim_end_matches('.').trim();
    if first.is_empty() || mentions_maker(first) {
        return None;
    }
    if first.chars().count() <= MAX_TITLE {
        return Some(first.to_string());
    }
    let mut out = String::new();
    for w in first.split(' ') {
        if out.chars().count() + w.chars().count() + 1 > MAX_TITLE {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    let out = out.trim_end_matches([',', ';', ':', '-']).trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// The title of one picture: `--title`, else from its caption, else a plain
/// "Aerial view" (with the place when known).
fn picture_title(given: Option<&str>, caption: Option<&str>, place: Option<&str>) -> String {
    if let Some(t) = given {
        return t.to_string();
    }
    if let Some(t) = caption.and_then(title_from_caption) {
        return t;
    }
    match place {
        Some(p) => format!("Aerial view near {p}"),
        None => "Aerial view".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Give-away log
// ---------------------------------------------------------------------------

pub const LOG_FILE: &str = "share-log.csv";
const LOG_HEADER: &str = "date,flight,set,recipient,files,output";

fn csv_field(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if s.contains([',', '"']) || s.starts_with(' ') || s.ends_with(' ') { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

/// One CSV line for the give-away log (no line ending).
pub fn log_line(date: &str, flight: &str, set: SetKind, recipient: Option<&str>, files: usize, out_dir: &Path) -> String {
    let set = match set {
        SetKind::Open => "open",
        SetKind::Partner => "partner",
        SetKind::Area => "area",
    };
    [date, flight, set, recipient.unwrap_or("anyone"), &files.to_string(), &out_dir.display().to_string()].iter().map(|f| csv_field(f)).collect::<Vec<_>>().join(",")
}

/// Append a line to the log, writing the header first when the log is new.
pub fn append_log(path: &Path, line: &str) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let new = fs::metadata(path).map(|m| m.len() == 0).unwrap_or(true);
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut text = String::new();
    if new {
        text.push_str(LOG_HEADER);
        text.push('\n');
    }
    text.push_str(line);
    text.push('\n');
    f.write_all(text.as_bytes()).with_context(|| format!("writing {}", path.display()))
}

/// The log's text for `share --log`.
pub fn log_text(path: &Path) -> Result<String> {
    match fs::read_to_string(path) {
        Ok(s) if !s.trim().is_empty() => Ok(s),
        Ok(_) => Ok(format!("No free sets given away yet (log: {}).\n", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(format!("No free sets given away yet (log: {}).\n", path.display())),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn log_path() -> Result<PathBuf> {
    Ok(state_dir()?.join(LOG_FILE))
}

// ---------------------------------------------------------------------------
// Live credit check
// ---------------------------------------------------------------------------

pub const LIVE_TIMEOUT: Duration = Duration::from_secs(20);
const LIVE_MAX_BYTES: u64 = 5 << 20;

/// What `share --check-live` found on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveCheck {
    pub url: String,
    /// The credit name is shown in the page text.
    pub credit: bool,
    /// The page links (or at least points) to the free-aerials page.
    pub link: bool,
}

impl LiveCheck {
    pub fn ok(&self) -> bool {
        self.credit && self.link
    }
}

/// `example.com/post` -> `https://example.com/post`; only http and https.
pub fn live_url(s: &str) -> Result<String> {
    let s = s.trim();
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("--check-live needs one web address, like example.com/news/our-post");
    }
    let lower = s.to_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Ok(s.to_string());
    }
    if s.contains("://") {
        bail!("--check-live only fetches http and https pages");
    }
    Ok(format!("https://{s}"))
}

/// The free-aerials page without its scheme, lower case, as it appears in a link.
fn page_needle() -> String {
    PAGE_URL.split_once("://").map_or(PAGE_URL, |(_, r)| r).trim_end_matches('/').to_lowercase()
}

/// Does a page's HTML show the credit name, and link to the free-aerials page?
pub fn page_shows_credit(html: &str) -> (bool, bool) {
    let lower = html.to_lowercase();
    let unescaped = lower.replace("\\/", "/").replace("&#x2f;", "/").replace("&#47;", "/").replace("&amp;", "&");
    let link = unescaped.contains(&page_needle());
    // Page text: tags dropped, common entities decoded, white space collapsed.
    let mut text = String::with_capacity(unescaped.len());
    let mut in_tag = false;
    for c in unescaped.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let text = text.replace("&nbsp;", " ").replace("&#160;", " ");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let credit = text.contains(&CREDIT_NAME.to_lowercase()) || unescaped.contains(&CREDIT_NAME.to_lowercase());
    (credit, link)
}

/// Fetch `url` once (no retries) and look for the credit and the link back.
pub fn check_live(url: &str, timeout: Duration) -> Result<LiveCheck> {
    let url = live_url(url)?;
    let host = url.split_once("://").map_or("", |(_, r)| r).split(['/', '?', '#']).next().unwrap_or("").to_lowercase();
    let local = host.starts_with("127.0.0.1") || host.starts_with("localhost") || host.starts_with("[::1]");
    let mut b = ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).max_redirects(5);
    if local {
        b = b.proxy(None);
    }
    let agent: ureq::Agent = b.build().into();
    let mut resp = agent
        .get(&url)
        .header("user-agent", &format!("dji-offload credit check (+{PAGE_URL})"))
        .header("accept", "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5")
        .call()
        .map_err(|e| anyhow::anyhow!("could not fetch {url}: {e}"))?;
    let status = resp.status().as_u16();
    if status / 100 != 2 {
        bail!("{url} answered HTTP {status}, so the credit could not be checked");
    }
    let mut bytes = Vec::new();
    resp.body_mut().as_reader().take(LIVE_MAX_BYTES).read_to_end(&mut bytes).with_context(|| format!("reading {url}"))?;
    let (credit, link) = page_shows_credit(&String::from_utf8_lossy(&bytes));
    Ok(LiveCheck { url, credit, link })
}

#[derive(Debug, Serialize)]
pub struct Item {
    pub file: String,
    pub slug: String,
    pub variant: String,
    pub alt: Option<String>,
    /// Short human title (from `--title` or the caption).
    pub title: String,
    pub kind: &'static str,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bytes: u64,
    pub sha256: String,
    pub caption: Option<String>,
    pub credit: String,
    pub licence: String,
    pub review: &'static str,
    pub reasons: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Manifest {
    pub schema: &'static str,
    pub version: u32,
    pub date: String,
    pub credit: String,
    pub licence: String,
    pub licence_url: String,
    pub set: SetKind,
    pub to: Option<String>,
    /// Town or area name (never an address or parcel number), when known.
    pub place: Option<String>,
    pub page: String,
    pub gps_kept: bool,
    pub detector: String,
    pub note: &'static str,
    pub auto_approved: Vec<String>,
    pub needs_review: Vec<String>,
    pub items: Vec<Item>,
}

#[derive(Debug)]
pub struct Report {
    pub out_dir: PathBuf,
    pub manifest: Manifest,
}

pub fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn finish_still(jpeg: Vec<u8>, meta: &Meta, env: &Env, out_dir: &Path, opts_keep_gps: bool) -> Result<Vec<u8>> {
    let bytes = match &env.exiftool {
        Some(et) => embed_exiftool(et, &jpeg, meta, out_dir).or_else(|_| embed_native(&jpeg, meta))?,
        None => embed_native(&jpeg, meta)?,
    };
    let bad = leak_check(&bytes, opts_keep_gps);
    if !bad.is_empty() {
        bail!("refusing to write a picture that is not clean: {}", bad.join("; "));
    }
    Ok(bytes)
}

fn dims_of(img: &image::RgbImage) -> (u32, u32) {
    img.dimensions()
}

fn rel(out_dir: &Path, p: &Path) -> String {
    p.strip_prefix(out_dir).unwrap_or(p).to_string_lossy().replace('\\', "/")
}

fn credit_text(date: &str, l: &Licence) -> String {
    match l.kind {
        SetKind::Open => format!(
            "Photo credit: {CREDIT_NAME}\nLicence: {LICENCE_NAME} ({LICENCE_URL})\nMore free aerials: {PAGE_URL}\n\nYou may share and adapt these pictures and clips, including for business use,\nas long as you credit {CREDIT_NAME}, link to the licence and say if you made changes.\n\nSuggested line: Aerial photo by {CREDIT_NAME} ({PAGE_URL}), {LICENCE_NAME}.\n\nSet made {date}.\n"
        ),
        _ => format!(
            "Photo credit: {CREDIT_NAME}\nTerms: {}\nSee LICENSE.txt for the plain-English terms.\nMore free aerials: {PAGE_URL}\n\nSuggested line: Aerial photo by {CREDIT_NAME} ({PAGE_URL}).\n\nSet made {date}.\n",
            l.name
        ),
    }
}

/// `LICENSE.txt`: short plain-English terms. Stronghold Precision Aerials' own
/// terms, not legal advice.
pub fn licence_text(l: &Licence, date: &str) -> String {
    let head = format!("{CREDIT_NAME} - picture licence\nSet made {date}\n\n");
    let foot = format!(
        "\nThese are {CREDIT_NAME}' own plain-English terms for this set. They are not legal advice.\nQuestions, or want more: {PAGE_URL}\n"
    );
    let body = match l.kind {
        SetKind::Open => format!(
            "Open licence: {LICENCE_NAME} ({LICENCE_URL}).\nYou may share and adapt these pictures and clips, including for business use, as long as you credit\n{CREDIT_NAME}, link to the licence and say if you made changes.\n"
        ),
        SetKind::Partner => {
            let p = l.to.as_deref().unwrap_or_default();
            format!(
                "Partner licence for: {p}\n\n- {p} may use these pictures and clips for free, on its own website, social media and marketing.\n- Always show the credit: \"Photo: {CREDIT_NAME}\".\n- Do not give, sell or share the files with anyone else (no redistribution, no stock sites).\n- Do not use them to advertise any other drone or aerial-photo operator.\n- All other rights stay with {CREDIT_NAME}.\n"
            )
        }
        SetKind::Area => {
            let a = l.to.as_deref().unwrap_or(DEFAULT_AREA);
            format!(
                "Local-area promotion licence for: {a}\n\n- Anyone may use these pictures and clips for free to promote a business, event, group or place in {a}.\n- Always show the credit: \"Photo: {CREDIT_NAME}\".\n- Do not resell the files or hand them out as pictures on their own (no redistribution, no stock sites).\n- Do not use them to advertise any other drone or aerial-photo operator.\n- All other rights stay with {CREDIT_NAME}.\n"
            )
        }
    };
    format!("{head}{body}{foot}")
}

pub fn run(o: &Opts, env: &Env, note: &dyn Fn(&str)) -> Result<Report> {
    let inp = resolve_inputs(&o.targets)?;
    let licence = Licence::new(o.set, o.to.as_deref())?;
    let given_place = o.place.as_deref().map(valid_place).transpose()?;
    let given_title = o.title.as_deref().map(valid_title).transpose()?;
    let (job, ledger_place) = match &env.job {
        Some(j) => (Some(j.clone()), env.place.clone()),
        None => flight_record(&inp.flight).map(|(j, p)| (j, Some(p))).unwrap_or((None, None)),
    };
    if !o.client_ok && job.as_ref().is_some_and(|j| j.client.is_some()) {
        bail!("this flight is a client job, and client deliverables belong to the client, so it is not turned into a free set. If the client agreed, run it again with --client-ok");
    }
    if !o.library_ok && job.as_ref().is_some_and(|j| j.library) {
        bail!("this flight is kept for the paid library (the catalog of already-flown footage), so it is not turned into a free set. If you mean to give it away anyway, run it again with --library-ok");
    }
    let place = given_place.or_else(|| ledger_place.as_ref().and_then(public_place));
    let out_dir = o.out.clone().unwrap_or_else(|| inp.flight.join("Share").join(&env.date));
    let captions = Captions::load(o.caption_file.as_deref(), &inp.flight)?;
    if o.clips && env.ffmpeg.is_none() {
        bail!("{FFMPEG_HINT}");
    }
    if env.exiftool.is_none() {
        note("exiftool not found: using the built-in metadata writer (IPTC is not written)");
    }
    let stills_dir = out_dir.join("stills");
    let only_one = inp.stills.len() == 1;

    let mut items: Vec<Item> = Vec::new();
    // per item: the file whose scan decides its review (clips: none)
    let mut item_scan: Vec<Option<PathBuf>> = Vec::new();
    let mut scan_files: Vec<PathBuf> = Vec::new();
    let mut private: Vec<(String, String)> = Vec::new();
    let choices = Choices::load(&inp.flight).unwrap_or_default();
    let aim = choices.target.as_ref().map(|t| Aim::new(t.lat, t.lon, true, None));
    let strip_text = match &licence.to {
        Some(t) if licence.kind == SetKind::Partner => format!("Photo: {CREDIT_NAME} - for {t}"),
        _ => format!("Photo: {CREDIT_NAME}"),
    };

    for (i, src) in inp.stills.iter().enumerate() {
        let slug = format!("aerial-{:02}", i + 1);
        let caption = captions.for_file(src, only_one);
        let gps = if o.keep_gps { read_gps(src) } else { None };
        let meta = Meta::licensed(env.year, caption.as_deref(), gps, &licence);
        let alt = Some(caption.clone().unwrap_or_else(|| format!("Aerial photograph by {CREDIT_NAME}")));
        let title = picture_title(given_title.as_deref(), caption.as_deref(), place.as_deref());
        let full = imaging::load_rgb(src, *SIZES.last().unwrap()).with_context(|| format!("reading {}", src.display()))?;
        let long = full.width().max(full.height());
        let mut sizes: Vec<u32> = SIZES.iter().copied().filter(|s| *s <= long).collect();
        if sizes.is_empty() {
            sizes.push(long);
        }
        private.push((slug.clone(), src.file_name().unwrap_or_default().to_string_lossy().to_string()));
        let mut first_file: Option<PathBuf> = None;
        for (k, size) in sizes.iter().enumerate() {
            let img = imaging::fit_long_edge(full.clone(), *size);
            let (w, h) = dims_of(&img);
            let jpeg = imaging::encode_jpeg(&img, QUALITY)?;
            let bytes = finish_still(jpeg, &meta, env, &out_dir, o.keep_gps)?;
            let dst = stills_dir.join(format!("{slug}-{}.jpg", w.max(h)));
            imaging::write_atomic(&dst, &bytes)?;
            if k == 0 {
                scan_files.push(dst.clone());
                first_file = Some(dst.clone());
            }
            items.push(Item {
                file: rel(&out_dir, &dst),
                slug: slug.clone(),
                variant: w.max(h).to_string(),
                alt: alt.clone(),
                title: title.clone(),
                kind: "still",
                width: Some(w),
                height: Some(h),
                bytes: bytes.len() as u64,
                sha256: sha256_hex(&bytes),
                caption: caption.clone(),
                credit: CREDIT_NAME.into(),
                licence: licence.name.clone(),
                review: "needs_review",
                reasons: Vec::new(),
            });
            item_scan.push(first_file.clone());
        }
        // Social sizes, cropped around the target (or the middle).
        let focus = aim.as_ref().and_then(|a| crate::coverage::read_shot(src).and_then(|sh| a.frame_position(&sh))).unwrap_or((0.5, 0.5));
        for (name, tw, th) in SOCIAL {
            let img = social_image(&full, tw, th, focus, &strip_text);
            let (w, h) = dims_of(&img);
            let bytes = finish_still(imaging::encode_jpeg(&img, QUALITY)?, &meta, env, &out_dir, o.keep_gps)?;
            let dst = out_dir.join("social").join(format!("{slug}-{name}.jpg"));
            imaging::write_atomic(&dst, &bytes)?;
            items.push(Item {
                file: rel(&out_dir, &dst),
                slug: slug.clone(),
                variant: name.to_string(),
                alt: alt.clone(),
                title: title.clone(),
                kind: "social",
                width: Some(w),
                height: Some(h),
                bytes: bytes.len() as u64,
                sha256: sha256_hex(&bytes),
                caption: caption.clone(),
                credit: CREDIT_NAME.into(),
                licence: licence.name.clone(),
                review: "needs_review",
                reasons: Vec::new(),
            });
            item_scan.push(first_file.clone());
        }
    }

    // Clips (+ poster stills, scanned like any picture).
    let mut posters: Vec<(usize, PathBuf)> = Vec::new(); // item index of the clip, poster path
    if o.clips {
        let ffmpeg = env.ffmpeg.clone().context(FFMPEG_HINT)?;
        let clips_dir = out_dir.join("clips");
        fs::create_dir_all(&clips_dir)?;
        let clip_title = picture_title(given_title.as_deref(), None, place.as_deref());
        for (n, job) in clip_jobs(o, &inp, note).iter().enumerate() {
            let slug = format!("clip-{:02}", n + 1);
            let dst = clips_dir.join(format!("{slug}.mp4"));
            let tmp = clips_dir.join(format!(".{slug}.partial.mp4"));
            let res = Command::new(&ffmpeg).args(clip_args(&job.src, job.start, job.secs, &tmp)).output().context("running ffmpeg")?;
            if !res.status.success() {
                let _ = fs::remove_file(&tmp);
                bail!("ffmpeg could not cut {slug}: {}", String::from_utf8_lossy(&res.stderr).lines().last().unwrap_or("").trim());
            }
            let bytes = fs::read(&tmp)?;
            let bad = leak_check(&bytes, false);
            if !bad.is_empty() {
                let _ = fs::remove_file(&tmp);
                bail!("refusing to write {slug}: {}", bad.join("; "));
            }
            fs::rename(&tmp, &dst)?;
            // poster: one frame from the middle, cleaned like a still
            let raw = clips_dir.join(format!(".{slug}.poster.jpg"));
            let mid = (job.secs.min(MAX_CLIP_SECS) / 2.0).max(0.0);
            let pr = Command::new(&ffmpeg)
                .args(["-y", "-hide_banner", "-loglevel", "error", "-ss", &format!("{mid:.3}"), "-i", &dst.display().to_string(), "-frames:v", "1", "-q:v", "2", "-map_metadata", "-1"])
                .arg(&raw)
                .output()
                .context("running ffmpeg")?;
            let probe = crate::video::probe(&dst);
            let item_idx = items.len();
            items.push(Item {
                file: rel(&out_dir, &dst),
                slug: slug.clone(),
                variant: "clip".into(),
                alt: None,
                title: clip_title.clone(),
                kind: "clip",
                width: probe.width,
                height: probe.height,
                bytes: bytes.len() as u64,
                sha256: sha256_hex(&bytes),
                caption: None,
                credit: CREDIT_NAME.into(),
                licence: licence.name.clone(),
                review: "needs_review",
                reasons: vec!["video: only the poster frame is scanned; watch the whole clip before publishing".into()],
            });
            item_scan.push(None);
            private.push((slug.clone(), job.src.file_name().unwrap_or_default().to_string_lossy().to_string()));
            if pr.status.success() && raw.is_file() {
                let img = imaging::load_rgb(&raw, 1600)?;
                let img = imaging::fit_long_edge(img, SIZES[0]);
                let (w, h) = dims_of(&img);
                let meta = Meta::licensed(env.year, None, None, &licence);
                let jb = finish_still(imaging::encode_jpeg(&img, QUALITY)?, &meta, env, &out_dir, false)?;
                let pdst = clips_dir.join(format!("{slug}-poster.jpg"));
                imaging::write_atomic(&pdst, &jb)?;
                scan_files.push(pdst.clone());
                items.push(Item {
                    file: rel(&out_dir, &pdst),
                    slug: slug.clone(),
                    variant: "poster".into(),
                    alt: None,
                    title: clip_title.clone(),
                    kind: "poster",
                    width: Some(w),
                    height: Some(h),
                    bytes: jb.len() as u64,
                    sha256: sha256_hex(&jb),
                    caption: None,
                    credit: CREDIT_NAME.into(),
                    licence: licence.name.clone(),
                    review: "needs_review",
                    reasons: Vec::new(),
                });
                item_scan.push(Some(pdst.clone()));
                posters.push((item_idx, pdst));
            }
            let _ = fs::remove_file(&raw);
        }
    }

    // Faces / people / plates.
    let (scan, why) = match env.detector.scan(&scan_files) {
        Ok(m) => (Some(m), String::new()),
        Err(e) => (None, e.to_string()),
    };
    let verdict = |f: &Path| -> Review {
        match &scan {
            Some(m) => judge(m.get(f), "the detector skipped this file"),
            None => judge(None, &why),
        }
    };
    for (idx, it) in items.iter_mut().enumerate() {
        if let Some(f) = &item_scan[idx] {
            let r = verdict(f);
            it.review = if r.approved { "approved" } else { "needs_review" };
            it.reasons = r.reasons;
        }
    }
    // a clip is never auto-approved; add its poster's findings
    for (clip_idx, p) in &posters {
        let r = verdict(p);
        items[*clip_idx].reasons.extend(r.reasons);
    }

    let auto_approved: Vec<String> = items.iter().filter(|i| i.review == "approved").map(|i| i.file.clone()).collect();
    let needs_review: Vec<String> = items.iter().filter(|i| i.review != "approved").map(|i| i.file.clone()).collect();
    let manifest = Manifest {
        schema: "free-set/1",
        version: 1,
        date: env.date.clone(),
        credit: CREDIT_NAME.into(),
        licence: licence.name.clone(),
        licence_url: licence.url.clone(),
        set: licence.kind,
        to: licence.to.clone(),
        place,
        page: PAGE_URL.into(),
        gps_kept: o.keep_gps,
        detector: env.detector.name(),
        note: "The people and plate check is a helper, not a guarantee. A person must look at every picture before it is published.",
        auto_approved,
        needs_review,
        items,
    };
    fs::create_dir_all(&out_dir)?;
    imaging::write_atomic(&out_dir.join("manifest.json"), &serde_json::to_vec_pretty(&manifest)?)?;
    imaging::write_atomic(&out_dir.join("CREDIT.txt"), credit_text(&env.date, &licence).as_bytes())?;
    imaging::write_atomic(&out_dir.join("LICENSE.txt"), licence_text(&licence, &env.date).as_bytes())?;
    imaging::write_atomic(&out_dir.join("public.json"), &serde_json::to_vec_pretty(&public_index(&manifest))?)?;
    // Which camera file each shared picture came from stays out of the public folder.
    let priv_dir = inp.flight.join(".dji-offload");
    if fs::create_dir_all(&priv_dir).is_ok() {
        let map: BTreeMap<String, String> = private.into_iter().collect();
        let _ = fs::write(priv_dir.join(format!("share-{}.json", env.date)), serde_json::to_vec_pretty(&map)?);
    }
    if let Some(log) = &env.log {
        let flight = inp.flight.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let line = log_line(&env.date, &flight, licence.kind, licence.to.as_deref(), manifest.items.len(), &out_dir);
        if let Err(e) = append_log(log, &line) {
            note(&format!("the set is made, but the give-away log could not be written: {e:#}"));
        }
    }
    Ok(Report { out_dir, manifest })
}

// ---------------------------------------------------------------------------
// Social crops, public.json, credit check
// ---------------------------------------------------------------------------

/// The crop window `(x, y, w, h)` for a `tw`:`th` picture out of a `sw` x `sh`
/// source: the biggest window of that shape, centred on `focus` (0-1 from the
/// top-left) but kept inside the source.
pub fn crop_window(sw: u32, sh: u32, tw: u32, th: u32, focus: (f64, f64)) -> (u32, u32, u32, u32) {
    let (w, h) = if (sw as u64) * (th as u64) >= (sh as u64) * (tw as u64) {
        ((((sh as f64) * tw as f64 / th as f64).round() as u32).clamp(1, sw), sh)
    } else {
        (sw, (((sw as f64) * th as f64 / tw as f64).round() as u32).clamp(1, sh))
    };
    let place = |f: f64, total: u32, win: u32| ((f.clamp(0.0, 1.0) * total as f64 - win as f64 / 2.0).round().max(0.0) as u32).min(total - win);
    (place(focus.0, sw, w), place(focus.1, sh, h), w, h)
}

/// A `tw` x `th` social picture (smaller when the source is, never upscaled)
/// with a thin brand-gold credit strip along the bottom.
pub fn social_image(src: &image::RgbImage, tw: u32, th: u32, focus: (f64, f64), credit: &str) -> image::RgbImage {
    let (x, y, w, h) = crop_window(src.width(), src.height(), tw, th, focus);
    let crop = image::imageops::crop_imm(src, x, y, w, h).to_image();
    let mut img = if w > tw { image::imageops::resize(&crop, tw, th, image::imageops::FilterType::Lanczos3) } else { crop };
    let (iw, ih) = img.dimensions();
    let strip = (ih / 22).max(16).min(ih);
    for yy in ih - strip..ih {
        for xx in 0..iw {
            img.put_pixel(xx, yy, image::Rgb(GOLD));
        }
    }
    let px = strip as f32 * 0.6;
    imaging::draw_text(&mut img, (strip / 2) as i32, (ih - strip) as i32 + ((strip as f32 - px) / 2.0) as i32, credit, px, INK);
    img
}

#[derive(Debug, Serialize)]
pub struct PublicFile {
    pub file: String,
    pub variant: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
pub struct PublicImage {
    pub slug: String,
    /// Short human title.
    pub title: String,
    /// Town or area name only (never a street address or parcel number).
    pub place: Option<String>,
    pub caption: Option<String>,
    pub alt: String,
    pub credit: String,
    pub licence: String,
    pub files: Vec<PublicFile>,
}

#[derive(Debug, Serialize)]
pub struct PublicIndex {
    pub schema: &'static str,
    pub version: u32,
    pub date: String,
    pub set: SetKind,
    pub to: Option<String>,
    pub credit: String,
    pub licence: String,
    pub licence_url: String,
    pub page: String,
    pub images: Vec<PublicImage>,
}

/// `public.json`: only the auto-approved pictures, grouped by picture, for the
/// website to read.
pub fn public_index(m: &Manifest) -> PublicIndex {
    let mut images: Vec<PublicImage> = Vec::new();
    for it in m.items.iter().filter(|i| i.review == "approved" && matches!(i.kind, "still" | "social")) {
        let f = PublicFile { file: it.file.clone(), variant: it.variant.clone(), width: it.width, height: it.height, bytes: it.bytes, sha256: it.sha256.clone() };
        match images.iter_mut().find(|p| p.slug == it.slug) {
            Some(p) => p.files.push(f),
            None => images.push(PublicImage {
                slug: it.slug.clone(),
                title: it.title.clone(),
                place: m.place.clone(),
                caption: it.caption.clone(),
                alt: it.alt.clone().unwrap_or_else(|| format!("Aerial photograph by {CREDIT_NAME}")),
                credit: it.credit.clone(),
                licence: it.licence.clone(),
                files: vec![f],
            }),
        }
    }
    PublicIndex {
        schema: "free-set-public/1",
        version: 1,
        date: m.date.clone(),
        set: m.set,
        to: m.to.clone(),
        credit: m.credit.clone(),
        licence: m.licence.clone(),
        licence_url: m.licence_url.clone(),
        page: m.page.clone(),
        images,
    }
}

fn jpgs_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    v.sort();
    for p in v {
        if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
            continue;
        }
        if p.is_dir() {
            jpgs_under(&p, out);
        } else if is_still(&p) {
            out.push(p);
        }
    }
}

/// Check an existing set: every picture still has the credit, a copyright
/// line with its licence, usage terms, and no maker or GPS data. Returns the
/// problems (empty = fine).
pub fn check_credits(dir: &Path) -> Result<Vec<String>> {
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    let mut files = Vec::new();
    jpgs_under(dir, &mut files);
    let mut bad = Vec::new();
    if files.is_empty() {
        bad.push("no pictures found".to_string());
    }
    for name in ["LICENSE.txt", "CREDIT.txt"] {
        if !dir.join(name).is_file() {
            bad.push(format!("{name} is missing"));
        }
    }
    for f in files {
        let r = rel(dir, &f);
        let b = fs::read(&f).with_context(|| format!("reading {}", f.display()))?;
        let mut say = |m: &str| bad.push(format!("{r}: {m}"));
        for m in leak_check(&b, false) {
            say(&m);
        }
        match exif::Reader::new().read_from_container(&mut Cursor::new(&b[..])) {
            Ok(ex) => {
                let get = |t| ex.get_field(t, exif::In::PRIMARY).map(|f| f.display_value().to_string()).unwrap_or_default();
                if !get(exif::Tag::Artist).contains(CREDIT_NAME) {
                    say("the credit (Artist) is missing");
                }
                let c = get(exif::Tag::Copyright);
                if !c.contains(CREDIT_NAME) || c.len() < CREDIT_NAME.len() + 10 {
                    say("the copyright line with the licence is missing");
                }
            }
            Err(_) => say("the credit and copyright are missing"),
        }
        let parts = metadata_parts(&b);
        let has = |w: &str| parts.iter().any(|p| contains_ci(p, w));
        if !has("xmpRights:UsageTerms") {
            say("the licence terms (XMP UsageTerms) are missing");
        }
        if !has("xmpRights:WebStatement") {
            say("the licence link (XMP WebStatement) is missing");
        }
    }
    Ok(bad)
}

pub fn env_for_machine(detector: &dyn Detector) -> Env<'_> {
    let now = chrono::Local::now();
    Env { year: chrono::Datelike::year(&now), date: now.format("%Y-%m-%d").to_string(), exiftool: find_tool("exiftool"), ffmpeg: find_tool("ffmpeg"), detector, job: None, place: None, log: log_path().ok() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbImage;

    struct Fake(BTreeMap<String, Detection>, bool);
    impl Detector for Fake {
        fn name(&self) -> String {
            "fake".into()
        }
        fn scan(&self, files: &[PathBuf]) -> Result<BTreeMap<PathBuf, Detection>> {
            if self.1 {
                bail!("no detector");
            }
            // detections are keyed by output file name
            Ok(files.iter().filter_map(|f| Some((f.clone(), self.0.get(f.file_name()?.to_str()?)?.clone()))).collect())
        }
    }

    /// A source JPEG that looks like it came off the aircraft: Make, Model,
    /// Software, GPS, and XMP naming the maker.
    fn leaky_source(path: &Path, w: u32, h: u32) {
        let img = RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 128]));
        let jpeg = imaging::encode_jpeg(&img, 90).unwrap();
        let tiff = tiff_block(
            vec![(0x010f, Val::Ascii("DJI".into())), (0x0110, Val::Ascii("FC9999".into())), (0x0131, Val::Ascii("v01.00".into()))],
            Some((31.91, -110.01)),
        );
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend(tiff);
        let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        xmp.extend(b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" xmlns:drone-dji=\"http://www.dji.com/drone-dji/1.0/\" drone-dji:GpsLatitude=\"31.91\"/>");
        let out = rewrite_inject(&jpeg, &[app_segment(0xe1, &exif), app_segment(0xe1, &xmp)]);
        fs::write(path, out).unwrap();
    }

    /// Insert segments without stripping (to make the leaky test source).
    fn rewrite_inject(jpeg: &[u8], extra: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        for e in extra {
            out.extend(e);
        }
        out.extend(&jpeg[2..]);
        out
    }

    fn fields(bytes: &[u8]) -> Vec<(exif::Tag, String)> {
        let ex = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)).unwrap();
        ex.fields().map(|f| (f.tag, f.display_value().to_string())).collect()
    }

    fn env<'a>(d: &'a dyn Detector, exiftool: Option<PathBuf>, ffmpeg: Option<PathBuf>) -> Env<'a> {
        Env { year: 2026, date: "2026-11-28".into(), exiftool, ffmpeg, detector: d, job: Some(Job::default()), place: None, log: None }
    }

    fn opts(targets: Vec<PathBuf>) -> Opts {
        Opts::new(targets)
    }

    #[test]
    fn source_fixture_really_is_leaky() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("DJI_0001.jpg");
        leaky_source(&p, 64, 48);
        let b = fs::read(&p).unwrap();
        assert!(!leak_check(&b, false).is_empty());
        assert_eq!(read_gps(&p).map(|(a, b)| ((a * 100.0).round(), (b * 100.0).round())), Some((3191.0, -11001.0)));
        let f = fields(&b);
        assert!(f.iter().any(|(t, v)| *t == exif::Tag::Make && v.contains("DJI")));
    }

    #[test]
    fn native_embed_writes_only_the_allowed_fields() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("DJI_0001.jpg");
        leaky_source(&p, 64, 48);
        let img = imaging::load_rgb(&p, 64).unwrap();
        let jpeg = imaging::encode_jpeg(&img, 85).unwrap();
        let out = embed_native(&jpeg, &Meta::new(2026, Some("Barn at dusk & dust"), None)).unwrap();
        assert!(leak_check(&out, false).is_empty(), "{:?}", leak_check(&out, false));
        let f = fields(&out);
        let tags: Vec<_> = f.iter().map(|(t, _)| *t).collect();
        assert!(tags.contains(&exif::Tag::Artist) && tags.contains(&exif::Tag::Copyright) && tags.contains(&exif::Tag::ImageDescription));
        assert_eq!(tags.len(), 3);
        let get = |t| f.iter().find(|(x, _)| *x == t).unwrap().1.clone();
        assert!(get(exif::Tag::Artist).contains(CREDIT_NAME));
        assert!(get(exif::Tag::Copyright).contains("2026") && get(exif::Tag::Copyright).contains("CC BY 4.0"));
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("xmpRights:UsageTerms") && s.contains(PAGE_URL) && s.contains("<dc:title>"));
        assert!(s.contains("Barn at dusk &amp; dust"));
        // still a valid JPEG
        assert!(image::load_from_memory(&out).is_ok());
    }

    #[test]
    fn picture_data_is_not_scanned_for_words() {
        let jpeg = imaging::encode_jpeg(&RgbImage::new(16, 16), 85).unwrap();
        let mut noisy = jpeg[..jpeg.len() - 2].to_vec();
        noisy.extend(b"DJIdjiMavic");
        noisy.extend([0xff, 0xd9]);
        assert!(leak_check(&noisy, false).is_empty());
        let mut head = vec![0xff, 0xd8];
        head.extend(app_segment(0xe1, b"Exif\0\0DJI"));
        head.extend(&jpeg[2..]);
        assert!(!leak_check(&head, false).is_empty());
    }

    #[test]
    fn gps_only_when_asked() {
        let jpeg = imaging::encode_jpeg(&RgbImage::new(16, 16), 85).unwrap();
        let with = embed_native(&jpeg, &Meta::new(2026, None, Some((31.91, -110.01)))).unwrap();
        let f = fields(&with);
        assert!(f.iter().any(|(t, _)| *t == exif::Tag::GPSLatitude));
        assert!(f.iter().any(|(t, v)| *t == exif::Tag::GPSLongitudeRef && v.contains('W')));
        assert!(!leak_check(&with, false).is_empty());
        assert!(leak_check(&with, true).is_empty());
    }

    #[test]
    fn strips_everything_and_names_do_not_leak() {
        let d = tempfile::tempdir().unwrap();
        let flight = d.path().join("Flight-1_1541");
        fs::create_dir_all(flight.join("Stills")).unwrap();
        leaky_source(&flight.join("DJI_0001.jpg"), 2600, 1800);
        leaky_source(&flight.join("Stills").join("DJI_0002_t12.jpg"), 1000, 700);
        let det = Fake(BTreeMap::new(), false);
        let r = run(&opts(vec![flight.clone()]), &env(&det, None, None), &|_| {}).unwrap();
        assert_eq!(r.out_dir, flight.join("Share").join("2026-11-28"));
        let names: Vec<_> = r.manifest.items.iter().filter(|i| i.kind == "still").map(|i| i.file.clone()).collect();
        // big image: 1600 + 2400; small image: native size only
        assert_eq!(names, ["stills/aerial-01-1600.jpg", "stills/aerial-01-2400.jpg", "stills/aerial-02-1000.jpg"]);
        for it in &r.manifest.items {
            let b = fs::read(r.out_dir.join(&it.file)).unwrap();
            assert!(leak_check(&b, false).is_empty());
            assert!(!contains_ci(&b, "FC9999"));
            assert_eq!(it.sha256, sha256_hex(&b));
            assert_eq!(it.bytes, b.len() as u64);
            assert!(!it.file.to_lowercase().contains("dji"));
            let f = fields(&b);
            assert!(!f.iter().any(|(t, _)| matches!(*t, exif::Tag::Make | exif::Tag::Model | exif::Tag::Software)));
            assert!(!f.iter().any(|(t, _)| t.0 == exif::Context::Gps));
        }
        let it: Vec<&Item> = r.manifest.items.iter().filter(|i| i.kind == "still").collect();
        assert_eq!((it[0].width.unwrap().max(it[0].height.unwrap())), 1600);
        assert_eq!((it[1].width.unwrap().max(it[1].height.unwrap())), 2400);
        assert_eq!(it[0].height.unwrap(), 1108); // 26:18 kept
        // manifest and credit files
        let m: serde_json::Value = serde_json::from_slice(&fs::read(r.out_dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(m["licence"], "CC BY 4.0");
        assert!(!m.to_string().to_lowercase().contains("dji"));
        let c = fs::read_to_string(r.out_dir.join("CREDIT.txt")).unwrap();
        assert!(c.contains(CREDIT_NAME) && c.contains(LICENCE_URL));
        // the source mapping is private
        let map = fs::read_to_string(flight.join(".dji-offload").join("share-2026-11-28.json")).unwrap();
        assert!(map.contains("DJI_0001.jpg"));
    }

    #[test]
    fn keep_gps_flag_keeps_position() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("DJI_0001.jpg");
        leaky_source(&src, 800, 600);
        let det = Fake(BTreeMap::new(), false);
        let mut o = opts(vec![src]);
        o.keep_gps = true;
        o.out = Some(d.path().join("out"));
        let r = run(&o, &env(&det, None, None), &|_| {}).unwrap();
        let b = fs::read(r.out_dir.join(&r.manifest.items[0].file)).unwrap();
        assert!(leak_check(&b, true).is_empty());
        let p = d.path().join("check.jpg");
        fs::write(&p, &b).unwrap();
        let (lat, lon) = read_gps(&p).unwrap();
        assert!((lat - 31.91).abs() < 0.001 && (lon + 110.01).abs() < 0.001);
        assert!(r.manifest.gps_kept);
    }

    #[test]
    fn review_logic() {
        assert!(judge(Some(&Detection::default()), "").approved);
        let r = judge(Some(&Detection { faces: 1, people: 2, plates: 1 }), "");
        assert!(!r.approved);
        assert_eq!(r.reasons.len(), 3);
        let r = judge(None, "Apple Vision is only available on macOS");
        assert!(!r.approved && r.reasons[0].starts_with("not scanned"));
    }

    #[test]
    fn detections_decide_the_approved_list() {
        let d = tempfile::tempdir().unwrap();
        let flight = d.path().join("F");
        fs::create_dir_all(&flight).unwrap();
        for n in 1..=3 {
            leaky_source(&flight.join(format!("DJI_000{n}.jpg")), 1700, 1000);
        }
        let mut m = BTreeMap::new();
        m.insert("aerial-01-1600.jpg".to_string(), Detection::default());
        m.insert("aerial-02-1600.jpg".to_string(), Detection { faces: 1, ..Default::default() });
        // aerial-03 is missing from the scan: not scanned
        let det = Fake(m, false);
        let r = run(&opts(vec![flight.clone()]), &env(&det, None, None), &|_| {}).unwrap();
        let only_stills = |v: &Vec<String>| v.iter().filter(|f| f.starts_with("stills/")).cloned().collect::<Vec<_>>();
        assert_eq!(only_stills(&r.manifest.auto_approved), ["stills/aerial-01-1600.jpg"]);
        assert_eq!(only_stills(&r.manifest.needs_review), ["stills/aerial-02-1600.jpg", "stills/aerial-03-1600.jpg"]);
        // social crops follow the picture they came from
        assert!(r.manifest.auto_approved.contains(&"social/aerial-01-card.jpg".to_string()));
        assert!(r.manifest.needs_review.contains(&"social/aerial-02-card.jpg".to_string()));
        let by = |f: &str| r.manifest.items.iter().find(|i| i.file == f).unwrap();
        assert_eq!(by("stills/aerial-02-1600.jpg").reasons, ["face detected (1)"]);
        assert!(by("stills/aerial-03-1600.jpg").reasons[0].starts_with("not scanned"));
    }

    #[test]
    fn no_detector_means_everything_needs_review() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.jpg");
        leaky_source(&src, 900, 600);
        let det = NoDetector("Apple Vision is only available on macOS".into());
        let mut o = opts(vec![src]);
        o.out = Some(d.path().join("o"));
        let r = run(&o, &env(&det, None, None), &|_| {}).unwrap();
        assert!(r.manifest.auto_approved.is_empty());
        assert_eq!(r.manifest.needs_review.len(), 1 + SOCIAL.len());
        assert!(r.manifest.detector.starts_with("none"));
    }

    #[test]
    fn captions_from_file_and_picks() {
        let d = tempfile::tempdir().unwrap();
        let flight = d.path().join("F");
        fs::create_dir_all(flight.join(".dji-offload")).unwrap();
        leaky_source(&flight.join("DJI_0001.jpg"), 900, 600);
        leaky_source(&flight.join("DJI_0002_t4.jpg"), 900, 600);
        leaky_source(&flight.join("DJI_0003.jpg"), 900, 600);
        fs::write(flight.join(".dji-offload/picks.json"), r#"{"version":1,"stills":[{"clip":"DJI_0002","t":4.0,"reason":"Wide view of the ridge"}],"captions":{"alt_text":"x"}}"#).unwrap();
        let cf = d.path().join("c.json");
        fs::write(&cf, r#"{"DJI_0001.jpg":"Barn at dusk"}"#).unwrap();
        let mut o = opts(vec![flight.clone()]);
        o.caption_file = Some(cf);
        let det = Fake(BTreeMap::new(), false);
        let r = run(&o, &env(&det, None, None), &|_| {}).unwrap();
        let cap = |n: &str| r.manifest.items.iter().find(|i| i.file.contains(n)).unwrap().caption.clone();
        assert_eq!(cap("aerial-01-").as_deref(), Some("Barn at dusk"));
        assert_eq!(cap("aerial-02-").as_deref(), Some("Wide view of the ridge"));
        assert_eq!(cap("aerial-03-"), None);
        let b = fs::read(r.out_dir.join("stills/aerial-01-900.jpg")).unwrap();
        assert!(String::from_utf8_lossy(&b).contains("Barn at dusk"));
    }

    #[test]
    fn rejects_unusable_input() {
        assert!(resolve_inputs(&[PathBuf::from("/nonexistent/a.jpg")]).is_err());
    }

    #[test]
    fn vision_output_parses() {
        let m = parse_vision_output("{\"file\":\"/a.jpg\",\"faces\":1,\"people\":0,\"plates\":2}\n{\"file\":\"/b.jpg\",\"error\":\"unreadable\",\"faces\":0}\nnoise\n");
        assert_eq!(m.len(), 1);
        assert_eq!(m[&PathBuf::from("/a.jpg")], Detection { faces: 1, people: 0, plates: 2 });
    }

    #[test]
    fn clip_command_line_is_safe() {
        let a = clip_args(Path::new("/x/in.mp4"), 3.0, 40.0, Path::new("/o/out.mp4")).join(" ");
        assert!(a.contains("-an") && a.contains("-map_metadata -1") && a.contains("-maxrate 6M") && a.contains("-t 16.000"));
        assert!(a.contains("-map 0:v:0") && a.contains("handler_name=Video"));
    }

    #[test]
    fn exiftool_command_names_only_allowed_fields() {
        let a = exiftool_args(&Meta::new(2026, Some("Cap"), None), Path::new("/o/x.jpg")).join(" ");
        assert!(a.contains("-all=") && a.contains("-XMP-xmpRights:WebStatement=") && a.contains("-IPTC:By-line="));
        assert!(!a.contains("GPS") && !a.to_lowercase().contains("make"));
        assert!(exiftool_args(&Meta::new(2026, None, Some((1.0, -2.0))), Path::new("x")).join(" ").contains("-GPSLongitudeRef=W"));
    }

    #[test]
    fn exiftool_path_when_installed() {
        let Some(et) = find_tool("exiftool") else {
            eprintln!("skipped: exiftool not installed");
            return;
        };
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("DJI_0001.jpg");
        leaky_source(&src, 900, 600);
        let det = Fake(BTreeMap::new(), false);
        let mut o = opts(vec![src]);
        o.out = Some(d.path().join("o"));
        let r = run(&o, &env(&det, Some(et), None), &|_| {}).unwrap();
        let b = fs::read(r.out_dir.join(&r.manifest.items[0].file)).unwrap();
        assert!(leak_check(&b, false).is_empty());
        let s = String::from_utf8_lossy(&b);
        assert!(s.contains(CREDIT_NAME) && s.contains(PAGE_URL));
    }

    #[test]
    fn checker_allows_only_structural_extras() {
        let jpeg = imaging::encode_jpeg(&RgbImage::new(16, 16), 85).unwrap();
        let ok = tiff_block(vec![(0x013b, Val::Ascii("A".into())), (0x011a, Val::Rationals(vec![(72, 1)])), (0x0213, Val::Long(1))], None);
        let mut p = b"Exif\0\0".to_vec();
        p.extend(ok);
        let good = rewrite_metadata(&jpeg, &[app_segment(0xe1, &p)]).unwrap();
        assert!(leak_check(&good, false).is_empty(), "{:?}", leak_check(&good, false));
        for (tag, v) in [(0x0110u16, "FC9999"), (0x0131, "v1.0"), (0x9003, "2026:11:28 10:00:00"), (0xa431, "SN123")] {
            let t = tiff_block(vec![(tag, Val::Ascii(v.into()))], None);
            let mut p = b"Exif\0\0".to_vec();
            p.extend(t);
            let bad = rewrite_metadata(&jpeg, &[app_segment(0xe1, &p)]).unwrap();
            assert!(!leak_check(&bad, false).is_empty(), "tag {tag:x} must be refused");
        }
    }

    #[test]
    fn clip_is_short_silent_and_clean() {
        let (Some(ff), true) = (find_tool("ffmpeg"), true) else {
            eprintln!("skipped: ffmpeg not installed");
            return;
        };
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("DJI_0042.MP4");
        let st = Command::new(&ff)
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=1280x720:rate=24:duration=20", "-f", "lavfi", "-i", "sine=duration=20", "-c:v", "libx264", "-c:a", "aac", "-shortest", "-metadata", "make=DJI", "-metadata:s:v:0", "handler_name=DJI.Video"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        let det = Fake(BTreeMap::new(), false);
        let mut o = opts(vec![src]);
        o.clips = true;
        o.clip_secs = 30.0;
        o.out = Some(d.path().join("o"));
        let r = run(&o, &env(&det, None, Some(ff.clone())), &|_| {}).unwrap();
        let clip = r.manifest.items.iter().find(|i| i.kind == "clip").unwrap();
        assert!(r.manifest.items.iter().any(|i| i.kind == "poster"));
        assert_eq!(clip.review, "needs_review");
        let path = r.out_dir.join(&clip.file);
        let b = fs::read(&path).unwrap();
        assert!(leak_check(&b, false).is_empty());
        let secs = crate::video::probe(&path).secs.unwrap();
        assert!(secs <= 16.5 && secs > 10.0, "{secs}");
        let info = Command::new(&ff).args(["-hide_banner", "-i"]).arg(&path).output().unwrap();
        let text = String::from_utf8_lossy(&info.stderr);
        assert!(!text.contains("Audio:"), "{text}");
        assert!(text.contains("Video:"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn vision_helper_runs_when_available() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("blank.jpg");
        fs::write(&p, imaging::encode_jpeg(&RgbImage::new(64, 64), 85).unwrap()).unwrap();
        match Vision.scan(std::slice::from_ref(&p)) {
            Ok(m) => {
                if let Some(det) = m.get(&p) {
                    assert_eq!(det.faces, 0);
                } else {
                    eprintln!("skipped: Vision could not read the picture on this machine");
                }
            }
            Err(e) => eprintln!("skipped: Vision unavailable here: {e}"),
        }
    }

    fn big_flight(d: &Path) -> PathBuf {
        let flight = d.join("Flight-1_1541");
        fs::create_dir_all(&flight).unwrap();
        leaky_source(&flight.join("DJI_0001.jpg"), 2600, 1800);
        flight
    }

    fn dims(p: &Path) -> (u32, u32) {
        image::open(p).unwrap().to_rgb8().dimensions()
    }

    #[test]
    fn set_kind_and_licence_terms() {
        assert_eq!(SetKind::parse(" Partner ").unwrap(), SetKind::Partner);
        assert!(SetKind::parse("free").is_err());
        assert!(Licence::new(SetKind::Partner, None).is_err());
        assert!(Licence::new(SetKind::Partner, Some("  ")).is_err());
        let p = Licence::new(SetKind::Partner, Some("Example Ranch Co")).unwrap();
        assert!(p.url.is_empty() && p.terms.contains("Example Ranch Co") && p.terms.contains("No redistribution"));
        let a = Licence::new(SetKind::Area, None).unwrap();
        assert!(a.name.contains(DEFAULT_AREA));
        for l in [Licence::open(), p, a] {
            let t = licence_text(&l, "2026-11-28");
            assert!(t.contains(CREDIT_NAME) && t.contains("not legal advice"), "{t}");
        }
    }

    #[test]
    fn partner_set_writes_its_terms_everywhere() {
        let d = tempfile::tempdir().unwrap();
        let flight = big_flight(d.path());
        let det = Fake(BTreeMap::new(), false);
        let mut o = opts(vec![flight]);
        o.set = SetKind::Partner;
        o.to = Some("Example Ranch Co".into());
        let r = run(&o, &env(&det, None, None), &|_| {}).unwrap();
        let lic = fs::read_to_string(r.out_dir.join("LICENSE.txt")).unwrap();
        assert!(lic.contains("Partner licence for: Example Ranch Co") && lic.contains("no redistribution"));
        assert!(!lic.contains("CC BY"));
        let credit = fs::read_to_string(r.out_dir.join("CREDIT.txt")).unwrap();
        assert!(credit.contains("Example Ranch Co") && !credit.contains(LICENCE_URL));
        let b = fs::read(r.out_dir.join("stills/aerial-01-1600.jpg")).unwrap();
        let s = String::from_utf8_lossy(&b);
        assert!(s.contains("Example Ranch Co") && s.contains("xmpRights:UsageTerms") && s.contains("xmpRights:WebStatement"));
        assert!(!s.contains("cc:license=") && !s.contains("licenses/by"));
        assert!(fields(&b).iter().any(|(t, v)| *t == exif::Tag::Copyright && v.contains("Example Ranch Co")));
        assert_eq!(r.manifest.set, SetKind::Partner);
        assert!(r.manifest.licence_url.is_empty());
    }

    #[test]
    fn area_set_defaults_to_the_local_area() {
        let d = tempfile::tempdir().unwrap();
        let flight = big_flight(d.path());
        let det = Fake(BTreeMap::new(), false);
        let mut o = opts(vec![flight]);
        o.set = SetKind::Area;
        let r = run(&o, &env(&det, None, None), &|_| {}).unwrap();
        let lic = fs::read_to_string(r.out_dir.join("LICENSE.txt")).unwrap();
        assert!(lic.contains(DEFAULT_AREA) && lic.contains("promote"));
        let b = fs::read(r.out_dir.join("stills/aerial-01-1600.jpg")).unwrap();
        assert!(String::from_utf8_lossy(&b).contains("promote Cochise County"));
    }

    #[test]
    fn open_set_still_names_cc_by() {
        let d = tempfile::tempdir().unwrap();
        let det = Fake(BTreeMap::new(), false);
        let r = run(&opts(vec![big_flight(d.path())]), &env(&det, None, None), &|_| {}).unwrap();
        let lic = fs::read_to_string(r.out_dir.join("LICENSE.txt")).unwrap();
        assert!(lic.contains(LICENCE_URL));
        let b = fs::read(r.out_dir.join("stills/aerial-01-1600.jpg")).unwrap();
        assert!(String::from_utf8_lossy(&b).contains("cc:license"));
    }

    #[test]
    fn crop_window_keeps_focus_and_stays_inside() {
        // wide source, square window
        assert_eq!(crop_window(2600, 1800, 1080, 1080, (0.5, 0.5)), (400, 0, 1800, 1800));
        assert_eq!(crop_window(2600, 1800, 1080, 1080, (0.0, 0.5)), (0, 0, 1800, 1800));
        assert_eq!(crop_window(2600, 1800, 1080, 1080, (1.0, 0.5)), (800, 0, 1800, 1800));
        let (x, ..) = crop_window(2600, 1800, 1080, 1080, (0.8, 0.5));
        assert_eq!(x, 800.min((0.8f64 * 2600.0 - 900.0) as u32));
        // tall window out of a wide source
        let (x, y, w, h) = crop_window(2600, 1800, 1080, 1920, (0.5, 0.5));
        assert_eq!((y, h), (0, 1800));
        assert!((w as f64 / h as f64 - 1080.0 / 1920.0).abs() < 0.01 && x + w <= 2600);
        // portrait source, wide card
        let (_, y, w, h) = crop_window(1000, 1500, 1200, 630, (0.5, 0.2));
        assert_eq!((w, h), (1000, 525));
        assert_eq!(y, 38);
    }

    #[test]
    fn social_sizes_never_upscale() {
        let img = RgbImage::from_pixel(600, 400, image::Rgb([10, 120, 200]));
        let sq = social_image(&img, 1080, 1080, (0.5, 0.5), "Photo: X");
        assert_eq!(sq.dimensions(), (400, 400));
        let big = RgbImage::from_pixel(3000, 2000, image::Rgb([10, 120, 200]));
        assert_eq!(social_image(&big, 1200, 630, (0.5, 0.5), "Photo: X").dimensions(), (1200, 630));
        // gold strip along the bottom
        let (w, h) = sq.dimensions();
        assert_eq!(sq.get_pixel(w - 1, h - 1).0, GOLD);
        assert_eq!(sq.get_pixel(w / 2, 5).0, [10, 120, 200]);
        assert!((0..w).any(|x| (h - 16..h).any(|y| sq.get_pixel(x, y).0 == INK)), "credit text drawn");
    }

    #[test]
    fn social_files_are_written_and_clean() {
        let d = tempfile::tempdir().unwrap();
        let det = Fake(BTreeMap::new(), false);
        let r = run(&opts(vec![big_flight(d.path())]), &env(&det, None, None), &|_| {}).unwrap();
        for (name, tw, th) in SOCIAL {
            let p = r.out_dir.join(format!("social/aerial-01-{name}.jpg"));
            // the story window of a 2600x1800 source is only 1013x1800: never upscaled
            let want = if name == "story" { (1013, 1800) } else { (tw, th) };
            assert_eq!(dims(&p), want, "{name}");
            let b = fs::read(&p).unwrap();
            assert!(leak_check(&b, false).is_empty());
        }
        let card = r.manifest.items.iter().find(|i| i.variant == "card").unwrap();
        assert_eq!((card.width, card.height), (Some(1200), Some(630)));
        assert_eq!(card.kind, "social");
    }

    #[test]
    fn public_json_lists_only_approved_pictures() {
        let d = tempfile::tempdir().unwrap();
        let flight = d.path().join("Flight-1_1541");
        fs::create_dir_all(&flight).unwrap();
        leaky_source(&flight.join("DJI_0001.jpg"), 2600, 1800);
        leaky_source(&flight.join("DJI_0002.jpg"), 2600, 1800);
        let mut det = BTreeMap::new();
        det.insert("aerial-01-1600.jpg".to_string(), Detection::default());
        // the second picture's first-size copy has a face
        det.insert("aerial-02-1600.jpg".to_string(), Detection { faces: 1, ..Default::default() });
        let det = Fake(det, false);
        fs::create_dir_all(flight.join(".dji-offload")).unwrap();
        fs::write(flight.join("cap.json"), r#"{"DJI_0001.jpg": "Barn at dusk"}"#).unwrap();
        let mut o = opts(vec![flight.clone()]);
        o.caption_file = Some(flight.join("cap.json"));
        let r = run(&o, &env(&det, None, None), &|_| {}).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&fs::read(r.out_dir.join("public.json")).unwrap()).unwrap();
        assert_eq!(v["schema"], "free-set-public/1");
        let imgs = v["images"].as_array().unwrap();
        assert_eq!(imgs.len(), 1);
        let i = &imgs[0];
        assert_eq!(i["slug"], "aerial-01");
        assert_eq!(i["caption"], "Barn at dusk");
        assert_eq!(i["alt"], "Barn at dusk");
        assert_eq!(i["credit"], CREDIT_NAME);
        assert_eq!(i["licence"], "CC BY 4.0");
        let files = i["files"].as_array().unwrap();
        assert_eq!(files.len(), 2 + SOCIAL.len());
        for f in files {
            let b = fs::read(r.out_dir.join(f["file"].as_str().unwrap())).unwrap();
            assert_eq!(f["sha256"], sha256_hex(&b));
            assert_eq!(f["bytes"], b.len() as u64);
        }
        let all = v.to_string();
        assert!(!all.contains("aerial-02") && !all.to_lowercase().contains("dji"));
    }

    #[test]
    fn client_flights_are_refused_without_client_ok() {
        let d = tempfile::tempdir().unwrap();
        let flight = big_flight(d.path());
        let det = Fake(BTreeMap::new(), false);
        let mut e = env(&det, None, None);
        e.job = Some(Job { client: Some("Example Client".into()), ..Job::default() });
        let err = run(&opts(vec![flight.clone()]), &e, &|_| {}).unwrap_err().to_string();
        assert!(err.contains("client") && err.contains("--client-ok"), "{err}");
        assert!(!flight.join("Share").exists());
        let mut o = opts(vec![flight.clone()]);
        o.client_ok = true;
        assert!(run(&o, &e, &|_| {}).is_ok());
        // promo flights are fine
        e.job = Some(Job { promo: true, ..Job::default() });
        assert!(run(&opts(vec![flight]), &e, &|_| {}).is_ok());
    }

    #[test]
    fn library_flights_are_refused_without_library_ok() {
        let d = tempfile::tempdir().unwrap();
        let flight = big_flight(d.path());
        let det = Fake(BTreeMap::new(), false);
        let mut e = env(&det, None, None);
        e.job = Some(Job { library: true, promo: true, ..Job::default() });
        let err = run(&opts(vec![flight.clone()]), &e, &|_| {}).unwrap_err().to_string();
        assert!(err.contains("library") && err.contains("--library-ok"), "{err}");
        assert!(!flight.join("Share").exists());
        // --client-ok does not unlock a library flight
        let mut o = opts(vec![flight.clone()]);
        o.client_ok = true;
        assert!(run(&o, &e, &|_| {}).is_err());
        o.library_ok = true;
        assert!(run(&o, &e, &|_| {}).is_ok());
        // a library flight for a client needs both
        e.job = Some(Job { library: true, client: Some("Example Client".into()), ..Job::default() });
        let mut o = opts(vec![flight]);
        o.library_ok = true;
        assert!(run(&o, &e, &|_| {}).unwrap_err().to_string().contains("--client-ok"));
        o.client_ok = true;
        assert!(run(&o, &e, &|_| {}).is_ok());
    }

    fn place_in(city: Option<&str>) -> Place {
        Place {
            parcels: vec![(crate::geo::Parcel { apn: "999-12-345A".into(), situs: Some("100 Example Rd".into()), acres: Some(4.0) }, 3)],
            city: city.map(String::from),
            centre: Some((31.91, -110.01)),
            geotagged: 3,
            ..Place::default()
        }
    }

    #[test]
    fn public_place_is_a_town_or_county_only() {
        assert_eq!(public_place(&place_in(Some("Sierra Vista"))).as_deref(), Some("Sierra Vista, Arizona"));
        assert_eq!(public_place(&place_in(None)).as_deref(), Some(DEFAULT_AREA));
        assert_eq!(public_place(&Place::default()), None);
        // no parcel and no town: nothing is claimed
        assert_eq!(public_place(&Place { centre: Some((31.91, -110.01)), geotagged: 1, ..Place::default() }), None);
        assert_eq!(valid_place("  Bisbee,   Arizona ").unwrap(), "Bisbee, Arizona");
        for bad in ["100 Example Rd", "999-12-345A", "", "a\nb", "DJI country"] {
            assert!(valid_place(bad).is_err(), "{bad:?}");
        }
        assert!(valid_place(&"x".repeat(MAX_PLACE + 1)).is_err());
    }

    #[test]
    fn titles_come_from_the_caption_or_title() {
        assert_eq!(title_from_caption("Barn at dusk. Dust over the field.").as_deref(), Some("Barn at dusk"));
        assert_eq!(title_from_caption("  Barn at dusk  ").as_deref(), Some("Barn at dusk"));
        let long = "A very long caption about the old red barn, the windmill, the dry wash and the hills beyond it all";
        let t = title_from_caption(long).unwrap();
        assert!(t.chars().count() <= MAX_TITLE && long.starts_with(&t) && !t.ends_with(','), "{t}");
        assert_eq!(title_from_caption("   "), None);
        assert_eq!(picture_title(Some("Given"), Some("Barn"), Some("Bisbee, Arizona")), "Given");
        assert_eq!(picture_title(None, None, Some("Bisbee, Arizona")), "Aerial view near Bisbee, Arizona");
        assert_eq!(picture_title(None, None, None), "Aerial view");
        assert!(valid_title("one\ntwo").is_err() && valid_title(&"x".repeat(MAX_TITLE + 1)).is_err() && valid_title("Mavic view").is_err());
    }

    #[test]
    fn public_json_has_place_and_title_but_no_address() {
        let d = tempfile::tempdir().unwrap();
        let flight = big_flight(d.path());
        leaky_source(&flight.join("DJI_0002.jpg"), 2600, 1800);
        fs::write(flight.join("cap.json"), r#"{"DJI_0001.jpg": "Barn at dusk. Taken from the east."}"#).unwrap();
        let mut det = BTreeMap::new();
        det.insert("aerial-01-1600.jpg".to_string(), Detection::default());
        det.insert("aerial-02-1600.jpg".to_string(), Detection::default());
        let det = Fake(det, false);
        let mut e = env(&det, None, None);
        e.place = Some(place_in(Some("Sierra Vista")));
        let mut o = opts(vec![flight.clone()]);
        o.caption_file = Some(flight.join("cap.json"));
        let r = run(&o, &e, &|_| {}).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&fs::read(r.out_dir.join("public.json")).unwrap()).unwrap();
        // the old fields are all still there
        assert_eq!(v["schema"], "free-set-public/1");
        let imgs = v["images"].as_array().unwrap();
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0]["title"], "Barn at dusk");
        assert_eq!(imgs[0]["caption"], "Barn at dusk. Taken from the east.");
        assert_eq!(imgs[1]["title"], "Aerial view near Sierra Vista, Arizona");
        for i in imgs {
            assert_eq!(i["place"], "Sierra Vista, Arizona");
            for k in ["slug", "alt", "credit", "licence", "files"] {
                assert!(!i[k].is_null(), "{k}");
            }
        }
        let all = fs::read_to_string(r.out_dir.join("public.json")).unwrap() + &fs::read_to_string(r.out_dir.join("manifest.json")).unwrap();
        assert!(!all.contains("999-12-345A") && !all.contains("Example Rd") && !all.contains("31.91"), "{all}");
        // --place and --title win
        o.place = Some("Bisbee, Arizona".into());
        o.title = Some("Old barn from above".into());
        o.out = Some(d.path().join("out2"));
        let r = run(&o, &e, &|_| {}).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&fs::read(r.out_dir.join("public.json")).unwrap()).unwrap();
        assert!(v["images"].as_array().unwrap().iter().all(|i| i["place"] == "Bisbee, Arizona" && i["title"] == "Old barn from above"));
        // a bad --place stops before anything is written
        o.place = Some("100 Example Rd".into());
        o.out = Some(d.path().join("out3"));
        assert!(run(&o, &e, &|_| {}).is_err());
        assert!(!d.path().join("out3").exists());
        // no place known: null, and the title falls back to plain words
        e.place = None;
        let mut o = opts(vec![flight]);
        o.out = Some(d.path().join("out4"));
        let r = run(&o, &e, &|_| {}).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&fs::read(r.out_dir.join("public.json")).unwrap()).unwrap();
        assert!(v["images"][0]["place"].is_null());
        assert_eq!(v["images"][0]["title"], "Aerial view");
    }

    #[test]
    fn every_set_is_logged() {
        let d = tempfile::tempdir().unwrap();
        let flight = big_flight(d.path());
        let det = Fake(BTreeMap::new(), false);
        let log = d.path().join("state").join(LOG_FILE);
        assert!(log_text(&log).unwrap().contains("No free sets"));
        let mut e = env(&det, None, None);
        e.log = Some(log.clone());
        let r1 = run(&opts(vec![flight.clone()]), &e, &|_| {}).unwrap();
        let mut o = opts(vec![flight.clone()]);
        o.set = SetKind::Partner;
        o.to = Some("Example Ranch, Co \"East\"".into());
        o.out = Some(d.path().join("partner"));
        let r2 = run(&o, &e, &|_| {}).unwrap();
        // a refused set is not logged
        e.job = Some(Job { library: true, ..Job::default() });
        assert!(run(&opts(vec![flight]), &e, &|_| {}).is_err());
        let text = log_text(&log).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert_eq!(lines[0], LOG_HEADER);
        assert_eq!(lines[1], format!("2026-11-28,Flight-1_1541,open,anyone,{},{}", r1.manifest.items.len(), r1.out_dir.display()));
        assert!(lines[2].starts_with("2026-11-28,Flight-1_1541,partner,\"Example Ranch, Co \"\"East\"\"\","), "{}", lines[2]);
        assert!(lines[2].ends_with(&format!(",{},{}", r2.manifest.items.len(), r2.out_dir.display())));
        // an unwritable log is a note, not a failure
        let blocker = d.path().join("file");
        fs::write(&blocker, "x").unwrap();
        e.job = Some(Job::default());
        e.log = Some(blocker.join("share-log.csv"));
        let notes = std::cell::RefCell::new(Vec::new());
        let mut o = opts(vec![big_flight(&d.path().join("again"))]);
        o.out = Some(d.path().join("again-out"));
        assert!(run(&o, &e, &|n| notes.borrow_mut().push(n.to_string())).is_ok());
        assert!(notes.borrow().iter().any(|n| n.contains("give-away log")));
    }

    /// A one-shot local web server; returns its base URL and the request it saw.
    fn page_server(status: u16, body: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::Write;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut c, _)) = l.accept() else { return };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
            let out = format!("HTTP/1.1 {status} X\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            let _ = c.write_all(out.as_bytes());
        });
        (base, rx)
    }

    #[test]
    fn credit_is_found_in_page_html() {
        let good = "<p>Aerial photo by <a href=\"https://www.strongholdprecisionaerials.com/free-aerials/\"><b>Stronghold</b>\n Precision&nbsp;Aerials</a>, CC BY 4.0</p>";
        assert_eq!(page_shows_credit(good), (true, true));
        assert_eq!(page_shows_credit("<p>Photo: Stronghold Precision Aerials</p>"), (true, false));
        assert_eq!(page_shows_credit("{\"u\":\"https:\\/\\/strongholdprecisionaerials.com\\/free-aerials\"}"), (false, true));
        assert_eq!(page_shows_credit("<p>Nice barn</p><a href=\"https://strongholdprecisionaerials.com/\">us</a>"), (false, false));
        assert_eq!(live_url("example.com/news/barn").unwrap(), "https://example.com/news/barn");
        assert_eq!(live_url("http://example.com").unwrap(), "http://example.com");
        assert!(live_url("ftp://example.com").is_err() && live_url("").is_err() && live_url("a b").is_err());
    }

    #[test]
    fn check_live_fetches_once_and_says_yes_or_no() {
        let (base, seen) = page_server(200, "<html><body><img src=\"a.jpg\"><p>Photo: Stronghold Precision Aerials (<a href=\"https://strongholdprecisionaerials.com/free-aerials\">free aerials</a>)</p></body></html>");
        let c = check_live(&format!("{base}/news/barn"), Duration::from_secs(5)).unwrap();
        assert!(c.ok() && c.credit && c.link);
        let req = seen.recv().unwrap();
        assert!(req.starts_with("GET /news/barn "), "{req}");
        assert!(req.to_lowercase().contains("user-agent: dji-offload credit check"), "{req}");

        let (base, _) = page_server(200, "<p>Great barn photo!</p>");
        let c = check_live(&base, Duration::from_secs(5)).unwrap();
        assert!(!c.ok() && !c.credit && !c.link);

        let (base, _) = page_server(404, "gone");
        assert!(check_live(&base, Duration::from_secs(5)).unwrap_err().to_string().contains("404"));

        // a server that never answers times out
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let hold = std::thread::spawn(move || {
            let c = l.accept();
            std::thread::sleep(Duration::from_secs(2));
            drop(c);
        });
        let t = Instant::now();
        assert!(check_live(&format!("http://{addr}/"), Duration::from_millis(300)).is_err());
        assert!(t.elapsed() < Duration::from_secs(2));
        let _ = hold.join();
    }

    #[test]
    fn check_credits_passes_a_good_set_and_names_problems() {
        let d = tempfile::tempdir().unwrap();
        let det = Fake(BTreeMap::new(), false);
        let r = run(&opts(vec![big_flight(d.path())]), &env(&det, None, None), &|_| {}).unwrap();
        assert_eq!(check_credits(&r.out_dir).unwrap(), Vec::<String>::new());
        // a picture whose credit was stripped (plain re-encode), one with GPS, one naming the maker
        let plain = imaging::encode_jpeg(&RgbImage::new(32, 32), 80).unwrap();
        fs::write(r.out_dir.join("stills/aerial-09-bare.jpg"), &plain).unwrap();
        let gps = embed_native(&plain, &Meta::new(2026, None, Some((31.91, -110.01)))).unwrap();
        fs::write(r.out_dir.join("social/aerial-09-gps.jpg"), gps).unwrap();
        let mut leaky = vec![0xff, 0xd8];
        leaky.extend(app_segment(0xe1, b"Exif\0\0Mavic"));
        leaky.extend(&plain[2..]);
        fs::write(r.out_dir.join("stills/aerial-09-maker.jpg"), leaky).unwrap();
        fs::remove_file(r.out_dir.join("LICENSE.txt")).unwrap();
        let bad = check_credits(&r.out_dir).unwrap();
        let all = bad.join("\n");
        assert!(all.contains("LICENSE.txt is missing"), "{all}");
        assert!(all.contains("stills/aerial-09-bare.jpg: the credit"), "{all}");
        assert!(all.contains("social/aerial-09-gps.jpg: GPS present"), "{all}");
        assert!(all.contains("stills/aerial-09-maker.jpg: the file still mentions the aircraft maker"), "{all}");
        assert!(!all.contains("aerial-01"), "{all}");
        assert!(check_credits(&d.path().join("nope")).is_err());
        let empty = d.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(check_credits(&empty).unwrap().iter().any(|b| b.contains("no pictures")));
    }
}
