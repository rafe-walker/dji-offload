//! `dji-offload cloud`: keep the running flight log (`flights.csv`) mirrored
//! in a Cloudflare D1 database over the Cloudflare REST API.
//!
//! Settings: `cloudflare-account` and `cloudflare-d1` (ids, not secrets) live
//! in the config; the API token is in the macOS Keychain (item
//! `dji-offload-cloudflare`, account `api-token`) or `CLOUDFLARE_API_TOKEN`.
//! The token is never printed, logged or written to the config.
//!
//! The sync is a mirror: rows are keyed by a stable `pk`, only rows whose
//! content hash differs are written (D1's free plan counts every written row),
//! and remote rows that are no longer in `flights.csv` are deleted.
//! Every value travels as a bound parameter; no CSV text is put into SQL.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::ai::key;
use crate::config::Config;

pub const SERVICE: &str = "dji-offload-cloudflare";
pub const ACCOUNT: &str = "api-token";
const API_BASE: &str = "https://api.cloudflare.com";
/// Rows per HTTP request (each row is one statement with 40 bound values; D1 allows 100 per statement).
const ROWS_PER_REQUEST: usize = 25;
/// Ids per `DELETE ... IN (...)` (D1 allows 100 bound values per statement).
const DELETE_CHUNK: usize = 90;

/// `flights.csv` columns and their D1 types. `folder` is stored as the folder
/// name only (the full path on this Mac means nothing in the cloud).
/// `log_part` ("part 1 of 2") marks a flight that shares one log with others:
/// each part carries the whole flight's log numbers, so parts must not be summed.
const COLUMNS: [(&str, &str); 37] = [
    ("date", "TEXT"),
    ("flight", "INTEGER"),
    ("start", "TEXT"),
    ("end", "TEXT"),
    ("log_start_local", "TEXT"),
    ("log_end_local", "TEXT"),
    ("log_start_utc", "TEXT"),
    ("log_end_utc", "TEXT"),
    ("minutes", "REAL"),
    ("distance_m", "REAL"),
    ("max_height_m", "REAL"),
    ("max_speed_ms", "REAL"),
    ("max_dist_home_m", "REAL"),
    ("home_lat", "REAL"),
    ("home_lon", "REAL"),
    ("battery_start_pct", "INTEGER"),
    ("battery_end_pct", "INTEGER"),
    ("battery_serial", "TEXT"),
    ("app_version", "TEXT"),
    ("aircraft", "TEXT"),
    ("warnings", "INTEGER"),
    ("rth_events", "INTEGER"),
    ("log_photos", "INTEGER"),
    ("log_videos", "INTEGER"),
    ("apn", "TEXT"),
    ("address", "TEXT"),
    ("acres", "REAL"),
    ("jurisdiction", "TEXT"),
    ("client", "TEXT"),
    ("library", "TEXT"),
    ("promo", "TEXT"),
    ("package", "TEXT"),
    ("match", "TEXT"),
    ("match_score_s", "REAL"),
    ("logs", "INTEGER"),
    ("folder", "TEXT"),
    ("log_part", "TEXT"),
];

/// Columns added at the end of [`COLUMNS`] after the first release. An older
/// `flights.csv` without one still syncs (the value is empty), and an older
/// D1 table gets it by `ALTER TABLE` (see [`D1::add_missing_columns`]).
const LATER_COLUMNS: [&str; 1] = ["log_part"];

// ---------- settings ----------

/// A Cloudflare account id: 32 hex characters. Returned lower-case.
pub fn valid_account(v: &str) -> Result<String> {
    let v = v.trim().to_ascii_lowercase();
    if v.len() == 32 && v.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(v)
    } else {
        bail!(
            "a Cloudflare account id is 32 letters and digits (0-9, a-f), as shown in the dashboard URL"
        )
    }
}

/// A D1 database id: a UUID (8-4-4-4-12 hex). Returned lower-case.
pub fn valid_database(v: &str) -> Result<String> {
    let v = v.trim().to_ascii_lowercase();
    let parts: Vec<&str> = v.split('-').collect();
    let ok = parts.len() == 5
        && [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()));
    if ok {
        Ok(v)
    } else {
        bail!(
            "a D1 database id looks like 00000000-0000-0000-0000-000000000000 (see `wrangler d1 list` or the dashboard)"
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSource {
    Env,
    Keychain,
}

impl TokenSource {
    fn label(self) -> &'static str {
        match self {
            TokenSource::Env => "the CLOUDFLARE_API_TOKEN environment variable",
            TokenSource::Keychain => "the macOS Keychain",
        }
    }
}

/// The API token, if there is one. The environment wins.
pub fn find_token() -> Option<(String, TokenSource)> {
    if let Ok(k) = std::env::var("CLOUDFLARE_API_TOKEN") {
        let k = k.trim().to_string();
        if !k.is_empty() {
            return Some((k, TokenSource::Env));
        }
    }
    key::keychain_get_in(SERVICE, ACCOUNT).map(|k| (k, TokenSource::Keychain))
}

/// Where a token is, without carrying its value.
fn token_source() -> Option<TokenSource> {
    find_token().map(|(_, s)| s)
}

/// `dji-offload set cloudflare-token [--remove]`.
pub fn set_token(remove: bool) -> Result<String> {
    if remove {
        let had = key::keychain_remove_in(SERVICE, ACCOUNT)?;
        return Ok(if had {
            "Cloudflare token removed from the Keychain".into()
        } else {
            "No Cloudflare token was in the Keychain".into()
        });
    }
    let k = key::read_secret_prompt(
        "Paste your Cloudflare API token (it will not show), then press Return: ",
    )?;
    if k.is_empty() {
        bail!("no token was entered");
    }
    key::keychain_set_in(SERVICE, ACCOUNT, &k, "CLOUDFLARE_API_TOKEN")?;
    Ok(
        "Cloudflare token saved in the macOS Keychain. Check it with `dji-offload cloud status`."
            .into(),
    )
}

// ---------- CSV -> rows ----------

/// RFC 4180 parser: quoted fields, doubled quotes, newlines inside quotes.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// One flight-log row ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub pk: String,
    /// Hash of every column value; a changed row has a changed hash.
    pub hash: String,
    /// One entry per [`COLUMNS`] column; empty text is sent as NULL.
    pub values: Vec<String>,
}

/// FNV-1a 64 over the values (not a security hash; only change detection).
/// Empty trailing [`LATER_COLUMNS`] values are left out, so a row that leaves
/// a newly added column empty keeps the hash it already has in the cloud
/// (no needless rewrite of every row after an upgrade).
fn hash_values(values: &[String]) -> String {
    let first_later = values.len().saturating_sub(LATER_COLUMNS.len());
    let mut used = values.len();
    while used > first_later && values[used - 1].is_empty() {
        used -= 1;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for v in &values[..used] {
        for b in v.bytes().chain(std::iter::once(0x1f)) {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    format!("{h:016x}")
}

fn folder_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_string()
}

/// Map `flights.csv` text to rows. The key is `<date>-<flight>` for a flight,
/// `log-<log_start_utc>` for a log that matched no flight; a repeat gets `~2`, `~3`...
pub fn rows_from_csv(text: &str) -> Result<Vec<Row>> {
    let all = parse_csv(text);
    let Some((head, body)) = all.split_first() else {
        bail!("flights.csv is empty")
    };
    let names: Vec<&str> = COLUMNS.iter().map(|c| c.0).collect();
    // `None`: a later column that this older file does not have; sent as empty.
    let idx: Vec<Option<usize>> = names
        .iter()
        .map(|n| match head.iter().position(|h| h == n) {
            Some(i) => Ok(Some(i)),
            None if LATER_COLUMNS.contains(n) => Ok(None),
            None => Err(anyhow!(
                "flights.csv has no `{n}` column (is it from a newer or older version?)"
            )),
        })
        .collect::<Result<_>>()?;
    let folder = names.iter().position(|n| *n == "folder").unwrap_or(0);
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    let mut out = Vec::new();
    for r in body.iter().filter(|r| r.iter().any(|f| !f.is_empty())) {
        let mut values: Vec<String> = idx
            .iter()
            .map(|i| i.and_then(|i| r.get(i).cloned()).unwrap_or_default())
            .collect();
        values[folder] = folder_name(&values[folder]);
        let (date, flight, log_start) = (&values[0], &values[1], &values[6]);
        let base = if !flight.is_empty() && !date.is_empty() {
            format!("{date}-{flight}")
        } else if !log_start.is_empty() {
            format!("log-{log_start}")
        } else {
            format!("row-{}", hash_values(&values))
        };
        let n = seen.entry(base.clone()).or_insert(0);
        *n += 1;
        let pk = if *n == 1 { base } else { format!("{base}~{n}") };
        out.push(Row {
            pk,
            hash: hash_values(&values),
            values,
        });
    }
    Ok(out)
}

// ---------- SQL ----------

fn q(ident: &str) -> String {
    format!("\"{ident}\"")
}

/// `CREATE TABLE IF NOT EXISTS flights (...)`.
pub fn create_table_sql() -> String {
    let cols: Vec<String> = COLUMNS
        .iter()
        .map(|(n, t)| format!("{} {t}", q(n)))
        .collect();
    format!(
        "CREATE TABLE IF NOT EXISTS flights (pk TEXT PRIMARY KEY NOT NULL, {}, row_hash TEXT NOT NULL, synced_at TEXT NOT NULL)",
        cols.join(", ")
    )
}

/// One statement for the batch body: SQL with `?N` placeholders plus its values.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub sql: String,
    pub params: Vec<String>,
}

impl Stmt {
    fn json(&self) -> Value {
        json!({"sql": self.sql, "params": self.params})
    }
}

/// Insert or update one row by `pk`. Values are sent as text; D1 converts them
/// to the column's type, and `NULLIF(?,'')` turns empty text into NULL.
pub fn upsert_stmt(row: &Row, synced_at: &str) -> Stmt {
    let names: Vec<String> = COLUMNS.iter().map(|c| q(c.0)).collect();
    let n = COLUMNS.len();
    let vals: Vec<String> = (0..n).map(|i| format!("NULLIF(?{},'')", i + 2)).collect();
    let sets: Vec<String> = names.iter().map(|c| format!("{c}=excluded.{c}")).collect();
    let sql = format!(
        "INSERT INTO flights (pk, {}, row_hash, synced_at) VALUES (?1, {}, ?{}, ?{}) ON CONFLICT(pk) DO UPDATE SET {}, row_hash=excluded.row_hash, synced_at=excluded.synced_at",
        names.join(", "),
        vals.join(", "),
        n + 2,
        n + 3,
        sets.join(", ")
    );
    let mut params = vec![row.pk.clone()];
    params.extend(row.values.iter().cloned());
    params.push(row.hash.clone());
    params.push(synced_at.to_string());
    Stmt { sql, params }
}

/// `DELETE ... WHERE pk IN (?1, ?2, ...)`, in chunks.
pub fn delete_stmts(pks: &[String]) -> Vec<Stmt> {
    pks.chunks(DELETE_CHUNK)
        .map(|c| {
            let marks: Vec<String> = (1..=c.len()).map(|i| format!("?{i}")).collect();
            Stmt {
                sql: format!("DELETE FROM flights WHERE pk IN ({})", marks.join(", ")),
                params: c.to_vec(),
            }
        })
        .collect()
}

/// Split statements into request-sized groups.
pub fn batches(stmts: Vec<Stmt>, per: usize) -> Vec<Vec<Stmt>> {
    stmts.chunks(per.max(1)).map(|c| c.to_vec()).collect()
}

/// What a sync would do.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub add: usize,
    pub update: usize,
    pub unchanged: usize,
    pub write: Vec<Row>,
    pub delete: Vec<String>,
}

/// Compare local rows with the remote `pk -> row_hash` map.
pub fn plan(local: &[Row], remote: &BTreeMap<String, String>) -> Plan {
    let mut p = Plan::default();
    let keep: BTreeSet<&str> = local.iter().map(|r| r.pk.as_str()).collect();
    for r in local {
        match remote.get(&r.pk) {
            None => {
                p.add += 1;
                p.write.push(r.clone());
            }
            Some(h) if *h != r.hash => {
                p.update += 1;
                p.write.push(r.clone());
            }
            Some(_) => p.unchanged += 1,
        }
    }
    p.delete = remote
        .keys()
        .filter(|k| !keep.contains(k.as_str()))
        .cloned()
        .collect();
    p
}

// ---------- HTTP ----------

/// A plain-words reason for a failed call. Never includes the token.
pub fn explain(status: u16, body: &str, token: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/errors/0/message")
                .and_then(|m| m.as_str())
                .map(String::from)
        })
        .unwrap_or_default();
    let msg: String = key::redact(&msg, token).chars().take(200).collect();
    match status {
        401 | 403 => {
            "Cloudflare token rejected — make a new one and run `dji-offload set cloudflare-token`"
                .into()
        }
        404 => "database not found — check `set cloudflare-d1`".into(),
        429 => {
            "Cloudflare is rate limiting this (429) even after retrying; try again in a few minutes"
                .into()
        }
        500..=599 => format!("Cloudflare had a server problem ({status}) even after retrying"),
        _ => format!("Cloudflare rejected the request ({status}): {msg}"),
    }
}

pub struct D1 {
    base: String,
    account: String,
    database: String,
    token: String,
    agent: ureq::Agent,
    pub backoff_ms: u64,
    pub max_attempts: u32,
}

impl std::fmt::Debug for D1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "D1 {{ base: {}, token: [hidden] }}", self.base)
    }
}

impl D1 {
    pub fn new(account: &str, database: &str, token: &str) -> D1 {
        D1::with_base(API_BASE, account, database, token)
    }

    pub fn with_base(base: &str, account: &str, database: &str, token: &str) -> D1 {
        let mut b = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .timeout_connect(Some(Duration::from_secs(20)))
            .http_status_as_error(false);
        if base.starts_with("http://") {
            b = b.proxy(None); // a local test server
        }
        D1 {
            base: base.trim_end_matches('/').to_string(),
            account: account.into(),
            database: database.into(),
            token: token.into(),
            agent: b.build().into(),
            backoff_ms: 1000,
            max_attempts: 3,
        }
    }

    fn url(&self) -> String {
        format!(
            "{}/client/v4/accounts/{}/d1/database/{}/query",
            self.base, self.account, self.database
        )
    }

    /// POST one body; returns the `result` array.
    fn post(&self, body: &Value) -> Result<Vec<Value>> {
        let payload = serde_json::to_vec(body)?;
        let mut last = String::new();
        for attempt in 0..self.max_attempts {
            let sent = self
                .agent
                .post(&self.url())
                .header("authorization", &format!("Bearer {}", self.token))
                .header("content-type", "application/json")
                .send(&payload[..]);
            match sent {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    let mut text = String::new();
                    resp.body_mut()
                        .as_reader()
                        .take(64 << 20)
                        .read_to_string(&mut text)
                        .context("reading the Cloudflare answer")?;
                    if status / 100 == 2 {
                        let v: Value = serde_json::from_str(&text)
                            .map_err(|_| anyhow!("Cloudflare sent something that is not JSON"))?;
                        if v.get("success").and_then(|s| s.as_bool()) != Some(true) {
                            bail!("{}", explain(400, &text, &self.token));
                        }
                        let result = v
                            .get("result")
                            .and_then(|r| r.as_array())
                            .cloned()
                            .unwrap_or_default();
                        if let Some(bad) = result
                            .iter()
                            .find(|r| r.get("success").and_then(|s| s.as_bool()) == Some(false))
                        {
                            bail!(
                                "D1 refused a statement: {}",
                                key::redact(&bad.to_string(), &self.token)
                                    .chars()
                                    .take(200)
                                    .collect::<String>()
                            );
                        }
                        return Ok(result);
                    }
                    last = explain(status, &text, &self.token);
                    if !matches!(status, 429 | 500..=599) {
                        bail!("{last}");
                    }
                }
                Err(e) => {
                    last = format!(
                        "network problem: {}",
                        key::redact(&e.to_string(), &self.token)
                    )
                }
            }
            if attempt + 1 < self.max_attempts {
                std::thread::sleep(Duration::from_millis(self.backoff_ms << attempt));
            }
        }
        bail!("{last}")
    }

    fn run(&self, sql: &str) -> Result<Vec<Value>> {
        let r = self.post(&json!({"sql": sql, "params": []}))?;
        Ok(r.first()
            .and_then(|x| x.get("results"))
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default())
    }

    fn run_batch(&self, stmts: &[Stmt]) -> Result<()> {
        self.post(&json!({"batch": stmts.iter().map(Stmt::json).collect::<Vec<_>>()}))
            .map(drop)
    }

    pub fn create_table(&self) -> Result<()> {
        self.run(&create_table_sql()).map(drop)
    }

    /// Add columns that a table made by an older version lacks (`log_part`).
    /// Reads `PRAGMA table_info` first, so an up-to-date table costs no write;
    /// safe to run on every sync. Returns the columns it added.
    pub fn add_missing_columns(&self) -> Result<Vec<&'static str>> {
        let have: BTreeSet<String> = self
            .run("PRAGMA table_info(flights)")?
            .iter()
            .filter_map(|r| r.get("name")?.as_str().map(String::from))
            .collect();
        if have.is_empty() {
            return Ok(Vec::new()); // no table to fix; create_table makes it whole
        }
        let mut added = Vec::new();
        for (n, t) in COLUMNS.iter().filter(|(n, _)| !have.contains(*n)) {
            match self.run(&format!("ALTER TABLE flights ADD COLUMN {} {t}", q(n))) {
                Ok(_) => added.push(*n),
                // another sync added it in the meantime: already done
                Err(e) if e.to_string().contains("duplicate column") => {}
                Err(e) => return Err(e),
            }
        }
        Ok(added)
    }

    /// `None` when the table does not exist yet.
    pub fn remote_hashes(&self) -> Result<Option<BTreeMap<String, String>>> {
        match self.run("SELECT pk, row_hash FROM flights") {
            Ok(rows) => Ok(Some(
                rows.iter()
                    .filter_map(|r| {
                        Some((
                            r.get("pk")?.as_str()?.to_string(),
                            r.get("row_hash")?.as_str()?.to_string(),
                        ))
                    })
                    .collect(),
            )),
            Err(e) if e.to_string().contains("no such table") => Ok(None),
            Err(e) => Err(e),
        }
    }
}

// ---------- sync ----------

#[derive(Debug, PartialEq)]
pub struct Report {
    pub local: usize,
    pub plan: Plan,
    pub dry_run: bool,
}

impl Report {
    pub fn line(&self) -> String {
        let p = &self.plan;
        format!(
            "{}{} added, {} updated, {} deleted, {} unchanged ({} flights in flights.csv)",
            if self.dry_run {
                "Dry run, nothing sent: would sync: "
            } else {
                "Cloud: "
            },
            p.add,
            p.update,
            p.delete.len(),
            p.unchanged,
            self.local
        )
    }
}

/// Mirror `csv_text` into D1. With `dry_run` nothing is written (not even the table).
pub fn sync_csv(d1: &D1, csv_text: &str, dry_run: bool, now: &str) -> Result<Report> {
    let rows = rows_from_csv(csv_text)?;
    if rows.is_empty() {
        bail!("flights.csv has no flights yet; nothing to sync (and the cloud copy is left alone)");
    }
    if !dry_run {
        d1.create_table()?;
        d1.add_missing_columns()?;
    }
    let remote = d1.remote_hashes()?.unwrap_or_default();
    let plan = plan(&rows, &remote);
    if !dry_run {
        let stmts: Vec<Stmt> = plan.write.iter().map(|r| upsert_stmt(r, now)).collect();
        for b in batches(stmts, ROWS_PER_REQUEST) {
            d1.run_batch(&b)?;
        }
        for b in batches(delete_stmts(&plan.delete), 10) {
            d1.run_batch(&b)?;
        }
    }
    Ok(Report {
        local: rows.len(),
        plan,
        dry_run,
    })
}

fn now_stamp() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn configured(cfg: &Config) -> bool {
    !cfg.cloudflare_account.is_empty() && !cfg.cloudflare_d1.is_empty()
}

fn client(cfg: &Config) -> Result<D1> {
    if !configured(cfg) {
        bail!(
            "cloud sync is not set up: run `dji-offload set cloudflare-account ID`, `dji-offload set cloudflare-d1 UUID` and `dji-offload set cloudflare-token`"
        );
    }
    let (token, _) =
        find_token().context("no Cloudflare token: run `dji-offload set cloudflare-token`")?;
    Ok(D1::new(&cfg.cloudflare_account, &cfg.cloudflare_d1, &token))
}

fn read_local_csv(cfg: &Config) -> Result<String> {
    let p = cfg.destination.join("flights.csv");
    std::fs::read_to_string(&p)
        .with_context(|| format!("reading {} (run `dji-offload logs run` first)", p.display()))
}

pub fn run_sync(dry_run: bool) -> Result<()> {
    let cfg = Config::load()?;
    let d1 = client(&cfg)?;
    let report = sync_csv(&d1, &read_local_csv(&cfg)?, dry_run, &now_stamp())?;
    println!("{}", report.line());
    Ok(())
}

pub fn run_status() -> Result<()> {
    let cfg = Config::load()?;
    // Only "set" / "not set" is shown: no id and no token value reaches any output.
    let set = |s: &str| if s.is_empty() { "not set" } else { "set" };
    println!("Account:       {}", set(&cfg.cloudflare_account));
    println!("D1 database:   {}", set(&cfg.cloudflare_d1));
    let source = token_source();
    println!("Token:         {}", if source.is_some() { "yes" } else { "no" });
    if let Some(s) = source {
        println!("Token from:    {}", s.label());
    }
    let local = read_local_csv(&cfg)
        .ok()
        .and_then(|t| rows_from_csv(&t).ok())
        .map(|r| r.len());
    println!(
        "Rows here:     {}",
        local
            .map(|n| n.to_string())
            .unwrap_or_else(|| "no flights.csv yet".into())
    );
    if !configured(&cfg) || source.is_none() {
        println!(
            "Cloud:         not set up (dji-offload set cloudflare-account / cloudflare-d1 / cloudflare-token)"
        );
        return Ok(());
    }
    let d1 = client(&cfg)?;
    match d1.remote_hashes() {
        Ok(Some(m)) => println!("Cloud:         reachable, {} rows", m.len()),
        Ok(None) => println!(
            "Cloud:         reachable, no flights table yet (the first `cloud sync` makes it)"
        ),
        Err(e) => println!("Cloud:         not reachable: {e}"),
    }
    Ok(())
}

/// After a log pull or a nightly run. `None` when cloud sync is not set up
/// (all three settings are needed). Never prompts; the caller turns an `Err`
/// into a one-line warning and carries on.
pub fn auto_sync(cfg: &Config) -> Option<Result<String>> {
    if !configured(cfg) {
        return None;
    }
    let (token, _) = find_token()?;
    let d1 = D1::new(&cfg.cloudflare_account, &cfg.cloudflare_d1, &token);
    Some(
        read_local_csv(cfg)
            .and_then(|t| sync_csv(&d1, &t, false, &now_stamp()))
            .map(|r| r.line()),
    )
}

#[cfg(test)]
mod tests;
