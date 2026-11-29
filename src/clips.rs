//! `dji-offload clips`: the website's own small files (web-sized video loops,
//! photos, small downloads) in a Cloudflare R2 bucket, with hard caps that
//! keep it inside the free tier. Cloudflare has no hard cap for R2, so the
//! app is the wall:
//!
//! - before every upload the bucket is LISTed and its total size checked; an
//!   upload that would take it past the size cap (9 GB, settable lower, never
//!   above 9.5 GB) is refused;
//! - every Class A request (PUT, LIST, CreateMultipartUpload, UploadPart,
//!   CompleteMultipartUpload) is counted on this Mac per calendar month (UTC)
//!   and refused past the ops cap (900,000, settable lower), counted before it
//!   is sent so a failed request still counts.
//!
//! Nothing here enables public access or touches bucket settings: sharing is by
//! time-limited presigned URLs. Objects are always written with the STANDARD
//! storage class. Settings: `r2-bucket`, `r2-cap-gb`, `r2-ops-cap` (the account
//! is `cloudflare-account`). The access key id and secret live in the macOS
//! Keychain (item `dji-offload-r2`, accounts `access-key-id` and
//! `secret-access-key`) or in `R2_ACCESS_KEY_ID` / `R2_SECRET_ACCESS_KEY`, and
//! are never printed, logged or written to the config.

pub mod sigv4;

use std::fs;
use std::io::{IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::ai::key;
use crate::config::Config;
use sigv4::Creds;

pub const SERVICE: &str = "dji-offload-r2";
pub const ACCOUNT_KEY_ID: &str = "access-key-id";
pub const ACCOUNT_SECRET: &str = "secret-access-key";
const ENV_KEY_ID: &str = "R2_ACCESS_KEY_ID";
const ENV_SECRET: &str = "R2_SECRET_ACCESS_KEY";

/// Sizes are decimal (1 GB = 10^9 bytes): smaller than a GiB, so on the safe side.
pub const GB: u64 = 1_000_000_000;
pub const DEFAULT_CAP_GB: f64 = 9.0;
pub const MAX_CAP_GB: f64 = 9.5;
pub const DEFAULT_OPS_CAP: u64 = 900_000;
/// Files up to this size go in one PUT; bigger ones in multipart parts.
pub const SINGLE_PUT_MAX: u64 = 100 * 1_000_000;
/// Multipart part size (R2 wants equal parts of at least 5 MiB, except the last).
pub const PART_SIZE: u64 = 100 * 1024 * 1024;
/// Longest web video copy edge and photo edge.
const VIDEO_LONG: u32 = 1920;
const VIDEO_SHORT: u32 = 1080;
const PHOTO_LONG: u32 = 2400;
const PHOTO_QUALITY: u8 = 82;
/// A presigned URL may last up to 7 days (SigV4 limit).
pub const MAX_URL_HOURS: u64 = 168;

// ---------- settings ----------

/// An R2 bucket name: 3-63 of a-z, 0-9 and `-`, not starting or ending with `-`.
pub fn valid_bucket(v: &str) -> Result<String> {
    let v = v.trim().to_string();
    let ok = (3..=63).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !v.starts_with('-') && !v.ends_with('-');
    if ok { Ok(v) } else { bail!("an R2 bucket name is 3 to 63 lower-case letters, digits and dashes (not starting or ending with a dash)") }
}

/// `set r2-cap-gb`: more than 0, at most 9.5.
pub fn parse_cap_gb(v: &str) -> Result<f64> {
    let gb: f64 = v.trim().parse().context("r2-cap-gb is a number of GB, e.g. 9")?;
    if !gb.is_finite() || gb <= 0.0 || gb > MAX_CAP_GB {
        bail!("r2-cap-gb must be more than 0 and at most {MAX_CAP_GB} (the free tier is 10 GB; the app keeps a margin)");
    }
    Ok(gb)
}

/// `set r2-ops-cap`: 1 to 900,000.
pub fn parse_ops_cap(v: &str) -> Result<u64> {
    let n: u64 = v.trim().replace([',', '_'], "").parse().context("r2-ops-cap is a whole number, e.g. 900000")?;
    if !(1..=DEFAULT_OPS_CAP).contains(&n) {
        bail!("r2-ops-cap must be between 1 and {DEFAULT_OPS_CAP} (the free tier is 1,000,000 a month; the app keeps a margin)");
    }
    Ok(n)
}

/// The size cap in bytes, never above 9.5 GB even if the config file was edited by hand.
pub fn cap_bytes(cfg: &Config) -> u64 {
    let gb = if cfg.r2_cap_gb.is_finite() && cfg.r2_cap_gb > 0.0 { cfg.r2_cap_gb.min(MAX_CAP_GB) } else { DEFAULT_CAP_GB };
    (gb * GB as f64) as u64
}

/// The monthly Class A cap, never above 900,000.
pub fn ops_cap(cfg: &Config) -> u64 {
    if cfg.r2_ops_cap == 0 { DEFAULT_OPS_CAP } else { cfg.r2_ops_cap.min(DEFAULT_OPS_CAP) }
}

pub fn gb_text(bytes: u64) -> String {
    format!("{:.2} GB", bytes as f64 / GB as f64)
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ---------- credentials ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredSource {
    Env,
    Keychain,
}

impl CredSource {
    fn label(self) -> &'static str {
        match self {
            CredSource::Env => "the R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY environment variables",
            CredSource::Keychain => "the macOS Keychain",
        }
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// The R2 credentials, if both halves are there. The environment wins.
pub fn find_creds() -> Option<(Creds, CredSource)> {
    if let (Some(id), Some(secret)) = (env_nonempty(ENV_KEY_ID), env_nonempty(ENV_SECRET)) {
        return Some((Creds { access_key_id: id, secret }, CredSource::Env));
    }
    let id = key::keychain_get_in(SERVICE, ACCOUNT_KEY_ID)?;
    let secret = key::keychain_get_in(SERVICE, ACCOUNT_SECRET)?;
    Some((Creds { access_key_id: id, secret }, CredSource::Keychain))
}

/// An R2 access key id is 32 hex characters and its secret 64; accept any
/// plain letters and digits of a sensible length (keeps the Keychain command clean).
pub fn valid_cred_part(v: &str) -> bool {
    (16..=128).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `dji-offload set r2-credentials [--remove]`.
pub fn set_credentials(remove: bool) -> Result<String> {
    if remove {
        let a = key::keychain_remove_in(SERVICE, ACCOUNT_KEY_ID)?;
        let b = key::keychain_remove_in(SERVICE, ACCOUNT_SECRET)?;
        return Ok(if a || b { "R2 credentials removed from the Keychain".into() } else { "No R2 credentials were in the Keychain".into() });
    }
    let id = key::read_secret_prompt("Paste the R2 Access Key ID (it will not show), then press Return: ")?;
    if !valid_cred_part(&id) {
        bail!("that does not look like an R2 Access Key ID (letters and digits only)");
    }
    let secret = key::read_secret_prompt("Paste the R2 Secret Access Key (it will not show), then press Return: ")?;
    if !valid_cred_part(&secret) {
        bail!("that does not look like an R2 Secret Access Key (letters and digits only)");
    }
    key::keychain_set_in(SERVICE, ACCOUNT_KEY_ID, &id, ENV_KEY_ID)?;
    key::keychain_set_in(SERVICE, ACCOUNT_SECRET, &secret, ENV_SECRET)?;
    Ok("R2 credentials saved in the macOS Keychain. Check them with `dji-offload clips status`.".into())
}

// ---------- names and kinds ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Image,
    /// Uploaded unchanged (`--as-is`).
    AsIs,
}

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

pub fn kind_of(p: &Path, as_is: bool) -> Result<Kind> {
    if as_is {
        return Ok(Kind::AsIs);
    }
    match ext_of(p).as_str() {
        "mp4" | "mov" | "m4v" => Ok(Kind::Video),
        "jpg" | "jpeg" | "png" => Ok(Kind::Image),
        e => bail!("`clips put` makes web copies of videos (mp4, mov) and photos (jpg, png); for a .{e} file add --as-is to upload it unchanged"),
    }
}

/// An object key: 1-512 characters of letters, digits, `-`, `_`, `.` and `/`,
/// no empty, `.` or `..` parts, and no aircraft maker or model word (keys end
/// up in website addresses).
pub fn valid_key(k: &str) -> Result<String> {
    let k = k.trim();
    let chars_ok = k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'));
    let parts_ok = k.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
    if k.is_empty() || k.len() > 512 || !chars_ok || !parts_ok {
        bail!("a clip name uses letters, digits, - _ . and / (for folders), like clips/hero-loop.mp4");
    }
    if crate::report_pdf::scrub(k) != k {
        bail!("the name `{k}` mentions the aircraft maker or model; pick another (it shows in web addresses)");
    }
    Ok(k.to_string())
}

/// `clips/<slug>.mp4`, `photos/<slug>.jpg` or `files/<slug>.<ext>`, from the
/// file name with any maker or model word taken out.
pub fn default_key(src: &Path, kind: Kind) -> String {
    let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let clean = crate::report_pdf::scrub(&stem);
    let mut slug = String::new();
    for c in clean.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-').to_string();
    let (dir, fallback, ext) = match kind {
        Kind::Video => ("clips", "clip", "mp4".to_string()),
        Kind::Image => ("photos", "photo", "jpg".to_string()),
        Kind::AsIs => ("files", "file", ext_of(src).chars().filter(|c| c.is_ascii_alphanumeric()).collect()),
    };
    let slug = if slug.is_empty() { fallback.to_string() } else { slug };
    if ext.is_empty() { format!("{dir}/{slug}") } else { format!("{dir}/{slug}.{ext}") }
}

pub fn content_type(key: &str) -> &'static str {
    match key.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).as_deref() {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("txt") => "text/plain; charset=utf-8",
        Some("csv") => "text/csv; charset=utf-8",
        Some("json") => "application/json",
        Some("kml") => "application/vnd.google-earth.kml+xml",
        _ => "application/octet-stream",
    }
}

// ---------- web copies ----------

/// ffmpeg arguments for a web copy: H.264 at most 1920x1080 (1080x1920 for
/// upright video; never upscaled), `veryfast`, CRF 26 with an 8 Mb/s ceiling,
/// AAC audio or none (`mute`), fast start, and every metadata tag, chapter,
/// subtitle and data stream (the telemetry) dropped.
pub fn video_args(src: &Path, out: &Path, mute: bool) -> Vec<String> {
    let s = |x: &str| x.to_string();
    let (l, sh) = (VIDEO_LONG, VIDEO_SHORT);
    let scale = format!(
        "scale=w=if(gte(iw\\,ih)\\,min({l}\\,iw)\\,min({sh}\\,iw)):h=if(gte(iw\\,ih)\\,min({sh}\\,ih)\\,min({l}\\,ih)):force_original_aspect_ratio=decrease:force_divisible_by=2"
    );
    let mut a = vec![s("-y"), s("-hide_banner"), s("-loglevel"), s("error"), s("-i"), src.display().to_string(), s("-map"), s("0:v:0")];
    if mute {
        a.push(s("-an"));
    } else {
        a.extend([s("-map"), s("0:a:0?"), s("-c:a"), s("aac"), s("-b:a"), s("128k"), s("-ac"), s("2")]);
    }
    a.extend([
        s("-sn"), s("-dn"), s("-vf"), scale,
        s("-c:v"), s("libx264"), s("-profile:v"), s("high"), s("-preset"), s("veryfast"), s("-crf"), s("26"),
        s("-maxrate"), s("8M"), s("-bufsize"), s("16M"), s("-pix_fmt"), s("yuv420p"),
        s("-movflags"), s("+faststart"),
        s("-map_metadata"), s("-1"), s("-map_metadata:s:v"), s("-1"), s("-map_metadata:s:a"), s("-1"), s("-map_chapters"), s("-1"),
        s("-fflags"), s("+bitexact"), s("-flags:v"), s("+bitexact"), s("-flags:a"), s("+bitexact"),
        s("-metadata:s:v:0"), s("handler_name=Video"),
    ]);
    if !mute {
        a.extend([s("-metadata:s:a:0"), s("handler_name=Audio")]);
    }
    a.push(out.display().to_string());
    a
}

/// Make the file that will be uploaded, inside `dir`. `AsIs` returns `src`.
pub fn web_copy(src: &Path, kind: Kind, mute: bool, dir: &Path) -> Result<PathBuf> {
    match kind {
        Kind::AsIs => Ok(src.to_path_buf()),
        Kind::Video => {
            let ff = crate::stills::find_tool("ffmpeg").context("ffmpeg is needed for video web copies (brew install ffmpeg)")?;
            let out = dir.join("web.mp4");
            let r = Command::new(ff).args(video_args(src, &out, mute)).output().context("running ffmpeg")?;
            if !r.status.success() || !out.is_file() {
                let err = String::from_utf8_lossy(&r.stderr);
                let tail: String = err.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" / ");
                bail!("ffmpeg could not make the web copy of {}: {tail}", src.display());
            }
            Ok(out)
        }
        Kind::Image => {
            let out = dir.join("web.jpg");
            if matches!(ext_of(src).as_str(), "png") {
                let img = image::open(src).with_context(|| format!("reading {}", src.display()))?.to_rgb8();
                let img = crate::imaging::fit_long_edge(img, PHOTO_LONG);
                crate::imaging::write_atomic(&out, &crate::imaging::encode_jpeg(&img, PHOTO_QUALITY)?)?;
            } else {
                crate::imaging::web_copy(src, &out, PHOTO_LONG, PHOTO_QUALITY)?;
            }
            let bad = crate::share::leak_check(&fs::read(&out)?, false);
            if !bad.is_empty() {
                bail!("refusing to upload a photo that is not clean: {}", bad.join("; "));
            }
            Ok(out)
        }
    }
}

// ---------- caps ----------

/// Refuse when `used + new` would pass `cap` (all bytes).
pub fn check_size_cap(used: u64, new: u64, cap: u64) -> Result<()> {
    if used.saturating_add(new) > cap {
        bail!(
            "refused: the bucket holds {} and this file is {}, which would pass the {} cap. Remove something with `dji-offload clips rm`, or make the file smaller",
            gb_text(used),
            gb_text(new),
            gb_text(cap)
        );
    }
    Ok(())
}

/// Class A requests an upload of `size` bytes takes (not counting the LIST).
pub fn upload_ops(size: u64, single_put_max: u64, part_size: u64) -> u64 {
    if size <= single_put_max { 1 } else { 2 + size.div_ceil(part_size.max(1)) }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct OpsFile {
    month: String,
    class_a: u64,
}

/// The local per-month Class A counter (`r2-ops.json` in the app's data folder).
#[derive(Debug, Clone)]
pub struct Ops {
    path: PathBuf,
    pub cap: u64,
    /// `YYYY-MM` (UTC) this counter is for.
    pub month: String,
}

pub fn this_month() -> String {
    chrono::Utc::now().format("%Y-%m").to_string()
}

impl Ops {
    pub fn new(path: PathBuf, cap: u64, month: &str) -> Ops {
        Ops { path, cap: cap.min(DEFAULT_OPS_CAP), month: month.to_string() }
    }

    /// Class A requests counted this month. A missing file is 0; an unreadable
    /// one is an error (guessing 0 could blow through the cap).
    pub fn used(&self) -> Result<u64> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e).with_context(|| format!("reading the R2 request counter {}", self.path.display())),
        };
        let f: OpsFile = serde_json::from_str(&text).map_err(|_| anyhow!("the R2 request counter {} is damaged; fix or delete it (deleting resets this month's count to 0)", self.path.display()))?;
        Ok(if f.month == self.month { f.class_a } else { 0 })
    }

    /// Refuse if `n` more requests would pass the cap.
    pub fn check(&self, n: u64) -> Result<()> {
        let used = self.used()?;
        if used.saturating_add(n) > self.cap {
            bail!(
                "refused: {} Class A requests counted this month ({}); {} more would pass the {} cap. It resets on the 1st (UTC)",
                thousands(used),
                self.month,
                thousands(n),
                thousands(self.cap)
            );
        }
        Ok(())
    }

    /// Check and count one request, before it is sent.
    pub fn spend(&self) -> Result<()> {
        self.check(1)?;
        let f = OpsFile { month: self.month.clone(), class_a: self.used()? + 1 };
        if let Some(d) = self.path.parent() {
            fs::create_dir_all(d)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec(&f)?)?;
        fs::rename(&tmp, &self.path).with_context(|| format!("saving the R2 request counter {}", self.path.display()))
    }
}

// ---------- XML ----------

/// Inner text of every `<name>...</name>`.
fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        rest = &rest[i + open.len()..];
        let Some(j) = rest.find(&close) else { break };
        out.push(&rest[..j]);
        rest = &rest[j + close.len()..];
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';') else { break };
        let ent = &rest[1..j];
        let c = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn tag(xml: &str, name: &str) -> Option<String> {
    tags(xml, name).first().map(|t| unescape(t))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// One object in the bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct Obj {
    pub key: String,
    pub size: u64,
    pub modified: String,
}

/// `(objects, next continuation token)` from a ListObjectsV2 page.
pub fn parse_list(xml: &str) -> Result<(Vec<Obj>, Option<String>)> {
    if !xml.contains("<ListBucketResult") {
        bail!("R2 sent a bucket listing it could not read");
    }
    let objs = tags(xml, "Contents")
        .iter()
        .map(|c| {
            Ok(Obj {
                key: tag(c, "Key").context("a listed file has no name")?,
                size: tag(c, "Size").and_then(|s| s.trim().parse().ok()).context("a listed file has no size")?,
                modified: tag(c, "LastModified").unwrap_or_default(),
            })
        })
        .collect::<Result<_>>()?;
    let more = tag(xml, "IsTruncated").is_some_and(|t| t.trim() == "true");
    let next = if more { Some(tag(xml, "NextContinuationToken").context("R2 said there is more but gave no next-page token")?) } else { None };
    Ok((objs, next))
}

pub fn complete_xml(etags: &[String]) -> String {
    let parts: String = etags.iter().enumerate().map(|(i, e)| format!("<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>", i + 1, escape(e))).collect();
    format!("<CompleteMultipartUpload>{parts}</CompleteMultipartUpload>")
}

// ---------- HTTP ----------

/// A plain-words reason for a failed request. Never includes the credentials.
pub fn explain(status: u16, body: &str, creds: &Creds) -> String {
    let code = tag(body, "Code").unwrap_or_default();
    let msg = tag(body, "Message").unwrap_or_default();
    let msg: String = key::redact(&key::redact(&msg, &creds.secret), &creds.access_key_id).chars().take(200).collect();
    match (status, code.as_str()) {
        (401 | 403, _) => "R2 refused the credentials — they need Object Read & Write on this bucket; make a new R2 API token and run `dji-offload set r2-credentials`".into(),
        (404, "NoSuchBucket") => "bucket not found — check `dji-offload set r2-bucket` and `set cloudflare-account`".into(),
        (404, "NoSuchKey") => "no such clip (see `dji-offload clips ls`)".into(),
        (429, _) => "R2 is rate limiting this (429) even after retrying; try again in a few minutes".into(),
        (500..=599, _) => format!("R2 had a server problem ({status}) even after retrying"),
        _ => format!("R2 rejected the request ({status} {code}): {msg}"),
    }
}

struct Resp {
    status: u16,
    body: String,
    etag: Option<String>,
}

pub struct R2 {
    base: String,
    host: String,
    bucket: String,
    creds: Creds,
    agent: ureq::Agent,
    pub ops: Ops,
    pub backoff_ms: u64,
    pub max_attempts: u32,
    pub single_put_max: u64,
    pub part_size: u64,
}

impl std::fmt::Debug for R2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "R2 {{ base: {}, bucket: {}, credentials: [hidden] }}", self.base, self.bucket)
    }
}

fn with_headers<B>(mut rb: ureq::RequestBuilder<B>, headers: &[(String, String)]) -> ureq::RequestBuilder<B> {
    for (k, v) in headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    rb
}

pub fn endpoint(account: &str) -> String {
    format!("https://{account}.r2.cloudflarestorage.com")
}

impl R2 {
    pub fn new(base: &str, bucket: &str, creds: Creds, ops: Ops) -> R2 {
        let mut b = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(600))).timeout_connect(Some(Duration::from_secs(20))).http_status_as_error(false);
        if base.starts_with("http://") {
            b = b.proxy(None); // a local test server
        }
        let base = base.trim_end_matches('/').to_string();
        let host = base.split_once("://").map(|(_, h)| h).unwrap_or(&base).split('/').next().unwrap_or("").to_string();
        R2 { base, host, bucket: bucket.into(), creds, agent: b.build().into(), ops, backoff_ms: 1000, max_attempts: 3, single_put_max: SINGLE_PUT_MAX, part_size: PART_SIZE }
    }

    fn path(&self, key: Option<&str>) -> String {
        match key {
            Some(k) => format!("/{}/{}", self.bucket, sigv4::uri_encode(k, true)),
            None => format!("/{}", self.bucket),
        }
    }

    fn redact(&self, s: &str) -> String {
        key::redact(&key::redact(s, &self.creds.secret), &self.creds.access_key_id)
    }

    /// Send one signed request, retrying 429 and 5xx. Every attempt of a
    /// Class A request is counted (and refused past the cap) before it goes.
    /// Returns any non-retried answer; the caller decides what is OK.
    fn send(&self, method: &str, key: Option<&str>, query: &[(String, String)], extra: &[(String, String)], body: &[u8], class_a: bool) -> Result<Resp> {
        let path = self.path(key);
        let qs = sigv4::canonical_query(query);
        let url = if qs.is_empty() { format!("{}{path}", self.base) } else { format!("{}{path}?{qs}", self.base) };
        let payload = if body.is_empty() { sigv4::EMPTY_SHA256.to_string() } else { sigv4::sha256_hex(body) };
        let mut last = String::new();
        for attempt in 0..self.max_attempts {
            if class_a {
                self.ops.spend()?;
            }
            let amz_date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
            let mut headers = vec![("host".to_string(), self.host.clone()), ("x-amz-date".to_string(), amz_date.clone()), ("x-amz-content-sha256".to_string(), payload.clone())];
            headers.extend(extra.iter().cloned());
            let scope = sigv4::Scope { region: "auto", service: "s3", amz_date: &amz_date };
            let auth = sigv4::authorization(&self.creds, &scope, &sigv4::Request { method, path: &path, query, headers: &headers, payload_sha256: &payload });
            // ureq writes the Host header itself, from the same URL.
            let mut send_headers: Vec<(String, String)> = headers.into_iter().filter(|(k, _)| k != "host").collect();
            send_headers.push(("authorization".into(), auth));
            let sent = match method {
                "GET" => with_headers(self.agent.get(&url), &send_headers).call(),
                "HEAD" => with_headers(self.agent.head(&url), &send_headers).call(),
                "DELETE" => with_headers(self.agent.delete(&url), &send_headers).call(),
                "PUT" => with_headers(self.agent.put(&url), &send_headers).send(body),
                "POST" => with_headers(self.agent.post(&url), &send_headers).send(body),
                m => bail!("unsupported method {m}"),
            };
            match sent {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(String::from);
                    let mut text = String::new();
                    if method != "HEAD" {
                        resp.body_mut().as_reader().take(32 << 20).read_to_string(&mut text).context("reading the R2 answer")?;
                    }
                    if !matches!(status, 429 | 500..=599) {
                        return Ok(Resp { status, body: text, etag });
                    }
                    last = explain(status, &text, &self.creds);
                }
                Err(e) => last = format!("network problem: {}", self.redact(&e.to_string())),
            }
            if attempt + 1 < self.max_attempts {
                std::thread::sleep(Duration::from_millis(self.backoff_ms << attempt));
            }
        }
        bail!("{last}")
    }

    fn ok(&self, r: Resp) -> Result<Resp> {
        if r.status / 100 == 2 { Ok(r) } else { bail!("{}", explain(r.status, &r.body, &self.creds)) }
    }

    /// Every object (one Class A LIST per 1,000).
    pub fn list(&self) -> Result<Vec<Obj>> {
        let mut all = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut q = vec![("list-type".to_string(), "2".to_string())];
            if let Some(t) = &token {
                q.push(("continuation-token".into(), t.clone()));
            }
            let r = self.send("GET", None, &q, &[], &[], true)?;
            let r = self.ok(r)?;
            let (objs, next) = parse_list(&r.body)?;
            all.extend(objs);
            match next {
                Some(t) => token = Some(t),
                None => return Ok(all),
            }
        }
    }

    /// Is the object there? (A Class B HEAD.)
    pub fn exists(&self, key: &str) -> Result<bool> {
        let r = self.send("HEAD", Some(key), &[], &[], &[], false)?;
        if r.status == 404 {
            return Ok(false);
        }
        self.ok(r).map(|_| true)
    }

    /// Delete (free in R2; not a Class A request).
    pub fn delete(&self, key: &str) -> Result<()> {
        let r = self.send("DELETE", Some(key), &[], &[], &[], false)?;
        self.ok(r).map(drop)
    }

    fn put_headers(content_type: &str) -> Vec<(String, String)> {
        vec![("content-type".into(), content_type.into()), ("x-amz-storage-class".into(), "STANDARD".into())]
    }

    /// One PUT (Class A).
    pub fn put(&self, key: &str, body: &[u8], content_type: &str) -> Result<()> {
        let r = self.send("PUT", Some(key), &[], &Self::put_headers(content_type), body, true)?;
        self.ok(r).map(drop)
    }

    /// Multipart upload of a file (Class A: create, each part, complete). An
    /// unfinished upload is aborted (free) so it does not sit in the bucket.
    pub fn put_multipart(&self, key: &str, file: &Path, content_type: &str) -> Result<()> {
        let r = self.send("POST", Some(key), &[("uploads".into(), String::new())], &Self::put_headers(content_type), &[], true)?;
        let r = self.ok(r)?;
        let id = tag(&r.body, "UploadId").context("R2 started an upload but gave no upload id")?;
        let done = self.upload_parts(key, file, &id);
        if done.is_err() {
            let _ = self.send("DELETE", Some(key), &[("uploadId".into(), id.clone())], &[], &[], false);
        }
        done
    }

    fn upload_parts(&self, key: &str, file: &Path, id: &str) -> Result<()> {
        let mut f = fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
        let size = f.metadata()?.len();
        let parts = size.div_ceil(self.part_size.max(1));
        let mut etags = Vec::new();
        for n in 1..=parts {
            f.seek(SeekFrom::Start((n - 1) * self.part_size))?;
            let mut buf = Vec::new();
            (&mut f).take(self.part_size).read_to_end(&mut buf)?;
            let q = [("partNumber".to_string(), n.to_string()), ("uploadId".to_string(), id.to_string())];
            let r = self.send("PUT", Some(key), &q, &[], &buf, true)?;
            let r = self.ok(r)?;
            etags.push(r.etag.context("R2 accepted a part but sent no ETag")?);
            eprintln!("  part {n} of {parts} sent");
        }
        let xml = complete_xml(&etags);
        let r = self.send("POST", Some(key), &[("uploadId".into(), id.to_string())], &[("content-type".into(), "application/xml".into())], xml.as_bytes(), true)?;
        let r = self.ok(r)?;
        if r.body.contains("<Error>") {
            bail!("{}", explain(400, &r.body, &self.creds));
        }
        Ok(())
    }

    /// A presigned GET URL valid for `secs` (made here; no request is sent).
    pub fn presign(&self, key: &str, secs: u64, amz_date: &str) -> String {
        let path = self.path(Some(key));
        let scope = sigv4::Scope { region: "auto", service: "s3", amz_date };
        let q = sigv4::presign_query(&self.creds, &scope, "GET", &path, &self.host, &[], secs);
        format!("{}{path}?{q}", self.base)
    }
}

// ---------- upload with caps ----------

#[derive(Debug, PartialEq)]
pub struct PutReport {
    pub key: String,
    pub bytes: u64,
    pub used_before: u64,
    pub cap: u64,
    pub replaced: bool,
    pub dry_run: bool,
}

impl PutReport {
    pub fn line(&self) -> String {
        let after = self.used_before + self.bytes;
        let verb = if self.dry_run { "Dry run, nothing uploaded: would upload" } else { "Uploaded" };
        let replace = if self.replaced { " (replaces the file of that name)" } else { "" };
        format!("{verb} {} ({}){replace}. Bucket: {} of {} cap", self.key, gb_text(self.bytes), gb_text(after), gb_text(self.cap))
    }
}

/// Check both caps, then upload `file` as `key`. The bucket is listed first
/// (its total size is the truth, not anything remembered here).
pub fn upload(r2: &R2, file: &Path, key: &str, cap: u64, dry_run: bool) -> Result<PutReport> {
    let bytes = fs::metadata(file).with_context(|| format!("reading {}", file.display()))?.len();
    let ops = upload_ops(bytes, r2.single_put_max, r2.part_size);
    r2.ops.check(1 + if dry_run { 0 } else { ops })?;
    let objs = r2.list()?;
    let used: u64 = objs.iter().map(|o| o.size).sum();
    check_size_cap(used, bytes, cap)?;
    let replaced = objs.iter().any(|o| o.key == key);
    if !dry_run {
        r2.ops.check(ops)?;
        let ct = content_type(key);
        if bytes <= r2.single_put_max {
            r2.put(key, &fs::read(file)?, ct)?;
        } else {
            r2.put_multipart(key, file, ct)?;
        }
    }
    Ok(PutReport { key: key.to_string(), bytes, used_before: used, cap, replaced, dry_run })
}

// ---------- commands ----------

fn ops_path() -> Result<PathBuf> {
    Ok(crate::config::state_dir()?.join("r2-ops.json"))
}

fn configured(cfg: &Config) -> bool {
    !cfg.cloudflare_account.is_empty() && !cfg.r2_bucket.is_empty()
}

fn client(cfg: &Config) -> Result<R2> {
    if !configured(cfg) {
        bail!("clips are not set up: run `dji-offload set cloudflare-account ID`, `dji-offload set r2-bucket NAME` and `dji-offload set r2-credentials`");
    }
    let (creds, _) = find_creds().context("no R2 credentials: run `dji-offload set r2-credentials`")?;
    let ops = Ops::new(ops_path()?, ops_cap(cfg), &this_month());
    Ok(R2::new(&endpoint(&cfg.cloudflare_account), &cfg.r2_bucket, creds, ops))
}

pub struct PutArgs {
    pub file: PathBuf,
    pub name: Option<String>,
    pub mute: bool,
    pub as_is: bool,
    pub dry_run: bool,
}

pub fn run_put(a: &PutArgs) -> Result<()> {
    let cfg = Config::load()?;
    if !a.file.is_file() {
        bail!("{} is not a file", a.file.display());
    }
    let kind = kind_of(&a.file, a.as_is)?;
    let key = match &a.name {
        Some(n) => valid_key(n)?,
        None => valid_key(&default_key(&a.file, kind))?,
    };
    if a.mute && kind != Kind::Video {
        eprintln!("note: --mute only changes video web copies");
    }
    // Set-up problems show before a long video encode.
    let r2 = if a.dry_run && (!configured(&cfg) || find_creds().is_none()) { None } else { Some(client(&cfg)?) };
    let tmp = tempfile_dir()?;
    if kind != Kind::AsIs {
        eprintln!("Making the web copy of {}...", a.file.display());
    }
    let up = web_copy(&a.file, kind, a.mute, tmp.path())?;
    let result = match &r2 {
        Some(r2) => upload(r2, &up, &key, cap_bytes(&cfg), a.dry_run).map(|r| r.line()),
        None => Ok(format!(
            "Dry run: the web copy would be uploaded as {key} ({}). Clips are not set up, so the bucket size was not checked (see `dji-offload clips status`)",
            gb_text(fs::metadata(&up)?.len())
        )),
    };
    drop(tmp);
    println!("{}", result?);
    if !a.dry_run {
        println!("Share it: dji-offload clips url {key}");
    }
    Ok(())
}

/// A private temporary folder for the web copy, removed afterwards.
struct TmpDir(PathBuf);

impl TmpDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tempfile_dir() -> Result<TmpDir> {
    let base = std::env::temp_dir();
    for i in 0..100u32 {
        let p = base.join(format!("dji-offload-clips-{}-{i}", std::process::id()));
        if fs::create_dir(&p).is_ok() {
            return Ok(TmpDir(p));
        }
    }
    bail!("could not make a temporary folder in {}", base.display())
}

pub fn run_ls() -> Result<()> {
    let cfg = Config::load()?;
    let r2 = client(&cfg)?;
    let mut objs = r2.list()?;
    objs.sort_by(|a, b| a.key.cmp(&b.key));
    for o in &objs {
        let day = o.modified.get(..10).unwrap_or("");
        println!("{:>10}  {day}  {}", gb_text(o.size), o.key);
    }
    let used: u64 = objs.iter().map(|o| o.size).sum();
    println!("{} files, {} of {} cap", objs.len(), gb_text(used), gb_text(cap_bytes(&cfg)));
    Ok(())
}

fn confirm(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("not asking without a terminal; add --yes to delete");
    }
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

pub fn run_rm(name: &str, yes: bool) -> Result<()> {
    let cfg = Config::load()?;
    let key = name.trim();
    if key.is_empty() {
        bail!("which clip? (see `dji-offload clips ls`)");
    }
    let r2 = client(&cfg)?;
    if !r2.exists(key)? {
        bail!("no clip called {key} (see `dji-offload clips ls`)");
    }
    if !yes && !confirm(&format!("Delete {key} from the bucket? Any page using it will break."))? {
        println!("Nothing deleted");
        return Ok(());
    }
    r2.delete(key)?;
    println!("Deleted {key}");
    Ok(())
}

pub fn run_url(name: &str, hours: u64) -> Result<()> {
    if !(1..=MAX_URL_HOURS).contains(&hours) {
        bail!("--hours is 1 to {MAX_URL_HOURS} (7 days, the longest a signed link can last)");
    }
    let cfg = Config::load()?;
    let key = name.trim();
    let r2 = client(&cfg)?;
    if !r2.exists(key)? {
        bail!("no clip called {key} (see `dji-offload clips ls`)");
    }
    let now = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    println!("{}", r2.presign(key, hours * 3600, &now));
    eprintln!("This link works for {hours} h; anyone who has it can download the file until then.");
    Ok(())
}

pub fn run_status() -> Result<()> {
    let cfg = Config::load()?;
    let set = |s: &str| if s.is_empty() { "not set" } else { "set" };
    println!("Account:       {}", set(&cfg.cloudflare_account));
    println!("Bucket:        {}", if cfg.r2_bucket.is_empty() { "not set" } else { cfg.r2_bucket.as_str() });
    let source = find_creds().map(|(_, s)| s);
    println!("Credentials:   {}", if source.is_some() { "yes" } else { "no" });
    if let Some(s) = source {
        println!("Credentials from: {}", s.label());
    }
    let cap = cap_bytes(&cfg);
    println!("Size cap:      {}", gb_text(cap));
    let ops = Ops::new(ops_path()?, ops_cap(&cfg), &this_month());
    match ops.used() {
        Ok(n) => println!("Class A:       {} of {} this month ({}, counted on this Mac)", thousands(n), thousands(ops.cap), ops.month),
        Err(e) => println!("Class A:       {e}"),
    }
    if !configured(&cfg) || source.is_none() {
        println!("Bucket used:   not set up (dji-offload set cloudflare-account / r2-bucket / r2-credentials)");
        return Ok(());
    }
    let r2 = client(&cfg)?;
    match r2.list() {
        Ok(objs) => {
            let used: u64 = objs.iter().map(|o| o.size).sum();
            println!("Bucket used:   {} of {} ({} files; this check counts as Class A requests)", gb_text(used), gb_text(cap), objs.len());
        }
        Err(e) => println!("Bucket used:   could not check: {e}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
