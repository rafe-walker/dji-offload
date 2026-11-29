//! Land manager and legal location for flights that have no county parcel.
//!
//! The county layer holds taxable parcels only, so a flight over State Trust or
//! federal land would otherwise come out "no parcel". `parcels update` also
//! downloads, for the Cochise County area only:
//!
//! * Arizona State Land Department surface parcels (lease number, legal text),
//! * BLM Surface Management Agency polygons (who manages the land),
//! * BLM administrative units (field office names for BLM land),
//! * BLM PLSS first-division sections (township / range / section).
//!
//! Each layer lives in the same SQLite file as the parcels, with its own R-tree.
//! Lookups stay offline. An older database without these tables still works.

use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::geo::{Lookup, Ring, bbox, contains, decode, encode, fetch_all, title_case};

/// Arizona State Land Department, State Trust surface parcels. Lessee and
/// billing-address fields exist on this layer; they are deliberately never requested.
pub const TRUST_URL: &str = "https://gisdata.azland.gov/server/rest/services/ASLD/Arizona_State_Trust_Land_Parcels/FeatureServer/0";
/// BLM Surface Management Agency for Arizona.
pub const SMA_URL: &str =
    "https://gis.blm.gov/azarcgis/rest/services/lands/BLM_AZ_SMA/FeatureServer/0";
/// BLM administrative unit field-office boundaries (national).
pub const UNITS_URL: &str = "https://gis.blm.gov/arcgis/rest/services/admin_boundaries/BLM_Natl_AdminUnit_Generalized/FeatureServer/3";
/// BLM Arizona PLSS first-division (section) polygons.
pub const PLSS_URL: &str =
    "https://gis.blm.gov/azarcgis/rest/services/cadastral/BLM_AZ_PLSS/FeatureServer/2";

/// Download area (lon/lat): Cochise County plus a margin.
pub const AREA: (f64, f64, f64, f64) = (-110.60, 31.25, -108.95, 32.60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LandKind {
    Private,
    StateTrust,
    Blm,
    Usfs,
    Nps,
    Dod,
    Bor,
    Fws,
    Tribal,
    Other,
}

impl LandKind {
    /// Short folder-name form.
    pub fn slug(self) -> &'static str {
        match self {
            LandKind::Private => "Private",
            LandKind::StateTrust => "State-Trust",
            LandKind::Blm => "BLM",
            LandKind::Usfs => "USFS",
            LandKind::Nps => "NPS",
            LandKind::Dod => "DoD",
            LandKind::Bor => "BOR",
            LandKind::Fws => "FWS",
            LandKind::Tribal => "Tribal",
            LandKind::Other => "Public-Land",
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LandInfo {
    pub kind: LandKind,
    /// e.g. "State Trust land" or "BLM (Tucson Field Office)".
    pub label: String,
    /// Lease or parcel number from the source data, if any.
    #[serde(default)]
    pub reference: Option<String>,
    /// How many geotagged files fell on this land (used when merging downloads).
    #[serde(default)]
    pub files: usize,
}

impl LandInfo {
    /// One line for reports: label plus the source number when there is one.
    pub fn line(&self) -> String {
        match &self.reference {
            Some(r) => format!("{} ({r})", self.label),
            None => self.label.clone(),
        }
    }
}

/// The land that most of a flight's un-parcelled files fell on.
pub fn dominant(found: Vec<LandInfo>) -> Option<LandInfo> {
    let mut tally: Vec<LandInfo> = Vec::new();
    for l in found {
        match tally
            .iter_mut()
            .find(|t| t.label == l.label && t.reference == l.reference)
        {
            Some(t) => t.files += 1,
            None => tally.push(LandInfo { files: 1, ..l }),
        }
    }
    tally
        .into_iter()
        .max_by(|a, b| a.files.cmp(&b.files).then_with(|| b.label.cmp(&a.label)))
}

/// Fold a later download's land into the stored one.
pub fn merge(old: Option<&LandInfo>, new: Option<&LandInfo>) -> Option<LandInfo> {
    match (old, new) {
        (Some(a), Some(b)) if a.label == b.label && a.reference == b.reference => Some(LandInfo {
            files: a.files + b.files,
            ..a.clone()
        }),
        (Some(a), Some(b)) => Some(if b.files > a.files {
            b.clone()
        } else {
            a.clone()
        }),
        (a, b) => a.or(b).cloned(),
    }
}

/// Folder-name suffix for a flight with no county parcel, e.g.
/// `State-Trust_T16S-R21E-S12`. `None` when we know nothing.
pub fn folder_suffix(land: Option<&LandInfo>, plss: Option<&str>) -> Option<String> {
    let parts: Vec<String> = land
        .map(|l| l.kind.slug().to_string())
        .into_iter()
        .chain(plss.map(plss_slug))
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("_"))
    }
}

// ---------- PLSS ----------

/// `AZ140170S0230E0` + section 12 -> `T17S R23E Sec 12`. The id is
/// state(2) meridian(2) town(3) frac(1) dir(1) range(3) frac(1) dir(1) dup(1).
pub fn plss_label(plssid: &str, section: u32) -> Option<String> {
    let b = plssid.as_bytes();
    if b.len() < 14 || !plssid.is_ascii() || section == 0 {
        return None;
    }
    let num = |s: &str| s.parse::<u32>().ok().filter(|n| *n > 0);
    let (t, r) = (num(&plssid[4..7])?, num(&plssid[9..12])?);
    let (td, rd) = (plssid[8..9].to_uppercase(), plssid[13..14].to_uppercase());
    if !(plssid[7..8].bytes().all(|c| c.is_ascii_digit())
        && plssid[12..13].bytes().all(|c| c.is_ascii_digit()))
        || !matches!(td.as_str(), "N" | "S")
        || !matches!(rd.as_str(), "E" | "W")
    {
        return None;
    }
    let half = |c: &str| if c == "2" { "½" } else { "" };
    Some(format!(
        "T{t}{}{td} R{r}{}{rd} Sec {section}",
        half(&plssid[7..8]),
        half(&plssid[12..13])
    ))
}

/// `T16S R21E Sec 12` -> `T16S-R21E-S12` (safe in a folder name).
pub fn plss_slug(label: &str) -> String {
    label
        .replace("Sec ", "S")
        .replace('½', "h")
        .replace(' ', "-")
}

// ---------- classification ----------

/// Map a BLM SMA record (plus the BLM field office, when known) to a manager.
pub fn classify(mgr: Option<&str>, owner: Option<&str>, unit: Option<&str>) -> LandInfo {
    let up = |s: Option<&str>| s.map(|x| x.trim().to_uppercase()).filter(|x| !x.is_empty());
    let (mgr, owner) = (up(mgr), up(owner));
    let (kind, label): (LandKind, String) = match mgr.as_deref() {
        Some("BLM") => (
            LandKind::Blm,
            match unit.map(|u| title_case(u.trim())).filter(|u| !u.is_empty()) {
                Some(u) => format!("BLM ({u})"),
                None => "BLM".into(),
            },
        ),
        Some("USFS") => (LandKind::Usfs, "US Forest Service".into()),
        Some("NPS") => (LandKind::Nps, "National Park Service".into()),
        Some("DOD") => (LandKind::Dod, "Department of Defense".into()),
        Some("USA") => (LandKind::Dod, "US Army".into()),
        Some("USACE") => (LandKind::Dod, "US Army Corps of Engineers".into()),
        Some("USAF") => (LandKind::Dod, "US Air Force".into()),
        Some("USMC") => (LandKind::Dod, "US Marine Corps".into()),
        Some("USN") => (LandKind::Dod, "US Navy".into()),
        Some("BOR") => (LandKind::Bor, "Bureau of Reclamation".into()),
        Some("USFWS") => (LandKind::Fws, "US Fish & Wildlife Service".into()),
        Some("BIA") => (LandKind::Tribal, "Tribal land (BIA trust)".into()),
        Some("BOP" | "FAA" | "OTHFE") => (LandKind::Other, "Other federal land".into()),
        Some("ST" | "STL") => (LandKind::StateTrust, "State Trust land".into()),
        Some("STP") => (LandKind::Other, "State park land".into()),
        Some("STW") => (LandKind::Other, "State wildlife area".into()),
        Some("LG") => (LandKind::Other, "Local government land".into()),
        Some("PVT") => (LandKind::Private, "Private land".into()),
        _ if owner.as_deref() == Some("PVT") => (LandKind::Private, "Private land".into()),
        _ => (LandKind::Other, "Unclassified land".into()),
    };
    LandInfo {
        kind,
        label,
        reference: None,
        files: 0,
    }
}

// ---------- database ----------

pub fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS trust(id INTEGER PRIMARY KEY, lease TEXT, parcel TEXT, legal TEXT, acres REAL, geom BLOB NOT NULL);
         CREATE VIRTUAL TABLE IF NOT EXISTS trust_rt USING rtree(id, minx, maxx, miny, maxy);
         CREATE TABLE IF NOT EXISTS sma(id INTEGER PRIMARY KEY, mgr TEXT, owner TEXT, fed_sts TEXT, geom BLOB NOT NULL);
         CREATE VIRTUAL TABLE IF NOT EXISTS sma_rt USING rtree(id, minx, maxx, miny, maxy);
         CREATE TABLE IF NOT EXISTS units(id INTEGER PRIMARY KEY, name TEXT NOT NULL, geom BLOB NOT NULL);
         CREATE VIRTUAL TABLE IF NOT EXISTS units_rt USING rtree(id, minx, maxx, miny, maxy);
         CREATE TABLE IF NOT EXISTS plss(id INTEGER PRIMARY KEY, plssid TEXT NOT NULL, sec INTEGER NOT NULL, geom BLOB NOT NULL);
         CREATE VIRTUAL TABLE IF NOT EXISTS plss_rt USING rtree(id, minx, maxx, miny, maxy);",
    )?;
    Ok(())
}

/// Which land tables the opened database actually has (old copies have none).
#[derive(Debug, Clone, Copy, Default)]
pub struct Tables {
    pub trust: bool,
    pub sma: bool,
    pub units: bool,
    pub plss: bool,
}

impl Tables {
    pub fn detect(db: &Connection) -> Self {
        let has = |t: &str| {
            db.query_row("SELECT 1 FROM sqlite_master WHERE name=?1", [t], |_| Ok(()))
                .is_ok()
                && db
                    .query_row(&format!("SELECT 1 FROM {t} LIMIT 1"), [], |_| Ok(()))
                    .is_ok()
        };
        Self {
            trust: has("trust"),
            sma: has("sma"),
            units: has("units"),
            plss: has("plss"),
        }
    }
}

/// Rings of an Esri-JSON geometry (`{"rings": [[[x, y], ...]]}`), lon/lat.
pub fn esri_rings(geom: &Value) -> Vec<Ring> {
    geom["rings"]
        .as_array()
        .map(|rs| {
            rs.iter()
                .map(|r| {
                    r.as_array()
                        .map(|pts| {
                            pts.iter()
                                .filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn text(v: &Value) -> Option<String> {
    let t = match v {
        Value::String(s) => s.split_whitespace().collect::<Vec<_>>().join(" "),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if t.is_empty() { None } else { Some(t) }
}

/// Insert features of one Esri-JSON page into `table` (+ its R-tree). `row`
/// turns a feature's attributes into the column values; `None` skips it.
fn insert_with(
    db: &Connection,
    page: &Value,
    table: &str,
    cols: &str,
    row: impl Fn(&Value) -> Option<Vec<rusqlite::types::Value>>,
) -> Result<usize> {
    use rusqlite::types::Value as V;
    let marks = (1..=cols.split(',').count() + 1)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let mut n = 0;
    let tx = db.unchecked_transaction()?;
    for f in page["features"].as_array().into_iter().flatten() {
        let rings = esri_rings(&f["geometry"]);
        let Some((minx, maxx, miny, maxy)) = bbox(&rings) else {
            continue;
        };
        let Some(mut vals) = row(&f["attributes"]) else {
            continue;
        };
        vals.push(V::Blob(encode(&rings)));
        tx.execute(
            &format!("INSERT INTO {table}({cols},geom) VALUES ({marks})"),
            rusqlite::params_from_iter(vals),
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            &format!("INSERT INTO {table}_rt VALUES (?1,?2,?3,?4,?5)"),
            params![id, minx, maxx, miny, maxy],
        )?;
        n += 1;
    }
    tx.commit()?;
    Ok(n)
}

fn sql_text(t: Option<String>) -> rusqlite::types::Value {
    t.map(rusqlite::types::Value::Text)
        .unwrap_or(rusqlite::types::Value::Null)
}

pub fn insert_trust(db: &Connection, page: &Value) -> Result<usize> {
    use rusqlite::types::Value as V;
    insert_with(db, page, "trust", "lease,parcel,legal,acres", |a| {
        let acres = a["gisacres"].as_f64().or_else(|| a["acres"].as_f64());
        Some(vec![
            sql_text(text(&a["name"])),
            sql_text(text(&a["parcelnumber"])),
            sql_text(text(&a["legaldescription"])),
            acres.map(V::Real).unwrap_or(V::Null),
        ])
    })
}

pub fn insert_sma(db: &Connection, page: &Value) -> Result<usize> {
    insert_with(db, page, "sma", "mgr,owner,fed_sts", |a| {
        Some(vec![
            sql_text(text(&a["LAND_MNGR"])),
            sql_text(text(&a["LAND_OWNER"])),
            sql_text(text(&a["FED_STS"])),
        ])
    })
}

pub fn insert_units(db: &Connection, page: &Value) -> Result<usize> {
    insert_with(db, page, "units", "name", |a| {
        let n = text(&a["ADMU_NAME"])?;
        n.to_uppercase()
            .contains("FIELD OFFICE")
            .then(|| vec![sql_text(Some(n))])
    })
}

pub fn insert_plss(db: &Connection, page: &Value) -> Result<usize> {
    use rusqlite::types::Value as V;
    insert_with(db, page, "plss", "plssid,sec", |a| {
        let id = text(&a["PLSSID"])?;
        let sec: i64 = text(&a["FRSTDIVNO"])?.parse().ok().filter(|s| *s > 0)?;
        plss_label(&id, sec as u32)?; // skip ids we cannot format
        Some(vec![V::Text(id), V::Integer(sec)])
    })
}

type Inserter = fn(&Connection, &Value) -> Result<usize>;

struct Layer {
    table: &'static str,
    url: &'static str,
    fields: &'static str,
    /// Server-side generalisation in degrees (about 3 m for 0.00003).
    offset: f64,
    insert: Inserter,
}

const LAYERS: [Layer; 4] = [
    Layer {
        table: "trust",
        url: TRUST_URL,
        fields: "name,parcelnumber,legaldescription,acres,gisacres",
        offset: 0.00003,
        insert: insert_trust,
    },
    Layer {
        table: "sma",
        url: SMA_URL,
        fields: "LAND_MNGR,LAND_OWNER,FED_STS",
        offset: 0.00003,
        insert: insert_sma,
    },
    Layer {
        table: "units",
        url: UNITS_URL,
        fields: "ADMU_NAME",
        offset: 0.0001,
        insert: insert_units,
    },
    Layer {
        table: "plss",
        url: PLSS_URL,
        fields: "PLSSID,FRSTDIVNO",
        offset: 0.00003,
        insert: insert_plss,
    },
];

fn area_query(offset: f64) -> String {
    let (x0, y0, x1, y1) = AREA;
    format!(
        "&geometry={x0},{y0},{x1},{y1}&geometryType=esriGeometryEnvelope&inSR=4326\
         &spatialRel=esriSpatialRelIntersects&maxAllowableOffset={offset}"
    )
}

/// Replace `table` in `db` with the rows of the same table in the previous copy.
fn carry_forward(db: &Connection, old: &Path, table: &str) -> Result<usize> {
    db.execute("ATTACH DATABASE ?1 AS old", [old.to_string_lossy()])?;
    let res = (|| -> Result<usize> {
        let exists: bool = db.query_row(
            "SELECT count(*) FROM old.sqlite_master WHERE name=?1",
            [table],
            |r| r.get::<_, i64>(0),
        )? > 0;
        db.execute(&format!("DELETE FROM {table}"), [])?;
        db.execute(&format!("DELETE FROM {table}_rt"), [])?;
        if !exists {
            return Ok(0);
        }
        let n = db.execute(
            &format!("INSERT INTO {table} SELECT * FROM old.{table}"),
            [],
        )?;
        db.execute(
            &format!("INSERT INTO {table}_rt SELECT * FROM old.{table}_rt"),
            [],
        )?;
        Ok(n)
    })();
    let _ = db.execute("DETACH DATABASE old", []);
    res
}

/// Download every land layer for [`AREA`]. A layer that fails (service down,
/// too few rows) is replaced by its rows from the previous database, so one bad
/// service never costs the data we already had. Returns the failed layers.
pub fn download(
    agent: &ureq::Agent,
    db: &Connection,
    old: Option<&Path>,
    progress: &mut dyn FnMut(&str, usize),
) -> Vec<String> {
    let mut failed = Vec::new();
    for l in &LAYERS {
        let extra = area_query(l.offset);
        let res = fetch_all(
            agent,
            l.url,
            l.fields,
            &extra,
            "json",
            |p| (l.insert)(db, p),
            &mut |n| progress(l.table, n),
        )
        .and_then(|n| {
            if n == 0 {
                anyhow::bail!("no features returned")
            } else {
                Ok(n)
            }
        });
        let stored = match res {
            Ok(n) => n,
            Err(e) => {
                eprintln!(
                    "Land layer `{}` failed ({e:#}); keeping the previous copy of it.",
                    l.table
                );
                failed.push(l.table.to_string());
                match old {
                    Some(o) => carry_forward(db, o, l.table).unwrap_or(0),
                    None => {
                        let _ = db.execute(&format!("DELETE FROM {}", l.table), []);
                        let _ = db.execute(&format!("DELETE FROM {}_rt", l.table), []);
                        0
                    }
                }
            }
        };
        let _ = db.execute(
            "INSERT OR REPLACE INTO meta VALUES (?1, ?2)",
            params![format!("land_{}", l.table), stored.to_string()],
        );
    }
    let _ = db.execute(
        "INSERT OR REPLACE INTO meta VALUES ('land_failed', ?1)",
        [failed.join(",")],
    );
    failed
}

impl Lookup {
    fn find<T>(
        &self,
        table: &str,
        cols: &str,
        lat: f64,
        lon: f64,
        map: impl Fn(&rusqlite::Row) -> rusqlite::Result<T>,
    ) -> Result<Option<T>> {
        let sql = format!(
            "SELECT {cols}, t.geom FROM {table}_rt r JOIN {table} t ON t.id = r.id
             WHERE r.minx <= ?1 AND r.maxx >= ?1 AND r.miny <= ?2 AND r.maxy >= ?2"
        );
        let mut st = self.db.prepare_cached(&sql)?;
        let mut rows = st.query(params![lon, lat])?;
        while let Some(r) = rows.next()? {
            let geom: Vec<u8> = r.get(r.as_ref().column_count() - 1)?;
            if contains(&decode(&geom), lon, lat) {
                return Ok(Some(map(r)?));
            }
        }
        Ok(None)
    }

    /// State Trust parcel at a point, with its lease (or parcel) number.
    pub fn trust_at(&self, lat: f64, lon: f64) -> Result<Option<LandInfo>> {
        if !self.land.trust {
            return Ok(None);
        }
        Ok(self
            .find("trust", "t.lease, t.parcel", lat, lon, |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            })?
            .map(|(lease, parcel)| LandInfo {
                kind: LandKind::StateTrust,
                label: "State Trust land".into(),
                reference: lease
                    .map(|l| format!("Lease {l}"))
                    .or(parcel.map(|p| format!("Parcel {p}"))),
                files: 0,
            }))
    }

    /// Managing agency (BLM, USFS, ...) at a point from the SMA layer.
    pub fn sma_at(&self, lat: f64, lon: f64) -> Result<Option<LandInfo>> {
        if !self.land.sma {
            return Ok(None);
        }
        let hit = self.find("sma", "t.mgr, t.owner", lat, lon, |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
            ))
        })?;
        let Some((mgr, owner)) = hit else {
            return Ok(None);
        };
        let unit = if mgr.as_deref() == Some("BLM") {
            self.unit_at(lat, lon)?
        } else {
            None
        };
        Ok(Some(classify(
            mgr.as_deref(),
            owner.as_deref(),
            unit.as_deref(),
        )))
    }

    /// BLM field office whose area contains the point.
    pub fn unit_at(&self, lat: f64, lon: f64) -> Result<Option<String>> {
        if !self.land.units {
            return Ok(None);
        }
        self.find("units", "t.name", lat, lon, |r| r.get::<_, String>(0))
    }

    /// Fallback for a point with no county parcel: State Trust first, then SMA.
    pub fn land_at(&self, lat: f64, lon: f64) -> Result<Option<LandInfo>> {
        match self.trust_at(lat, lon)? {
            Some(l) => Ok(Some(l)),
            None => self.sma_at(lat, lon),
        }
    }

    /// `T16S R21E Sec 12` for a point, when the PLSS layer is installed.
    pub fn plss_at(&self, lat: f64, lon: f64) -> Result<Option<String>> {
        if !self.land.plss {
            return Ok(None);
        }
        Ok(self
            .find("plss", "t.plssid, t.sec", lat, lon, |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .and_then(|(id, sec)| plss_label(&id, sec as u32)))
    }

    /// One-line summary of the land layers for `parcels update` / status.
    pub fn land_summary(&self) -> String {
        let n = |k: &str| -> String {
            self.db
                .query_row(
                    "SELECT v FROM meta WHERE k=?1",
                    [format!("land_{k}")],
                    |r| r.get::<_, String>(0),
                )
                .unwrap_or_else(|_| "0".into())
        };
        format!(
            "{} state trust parcels, {} land manager areas, {} PLSS sections",
            n("trust"),
            n("sma"),
            n("plss")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_query_is_a_clean_url_fragment() {
        let q = area_query(0.00003);
        assert!(!q.contains(char::is_whitespace) && !q.contains('\\'), "{q}");
        assert!(q.contains("inSR=4326&spatialRel="));
    }
    use crate::flights::Flight;
    use crate::geo::{Parcel, Place, insert_parcels};
    use chrono::NaiveDateTime;
    use serde_json::json;

    /// Esri-JSON square feature (fictional geometry near 31.91, -110.01).
    fn feat(x0: f64, y0: f64, d: f64, attrs: Value) -> Value {
        json!({"attributes": attrs,
               "geometry": {"rings": [[[x0, y0], [x0, y0 + d], [x0 + d, y0 + d], [x0 + d, y0], [x0, y0]]]}})
    }

    /// Layout (lon, lat):
    ///   county parcel  -110.013..-110.010 x 31.911..31.914
    ///   trust parcel   -110.010..-110.007 x 31.911..31.914 (lease 999-000001-00)
    ///   SMA ST (no trust parcel needed)  -110.007..-110.004, BLM -110.004..-110.001
    ///   USFS           -110.001..-109.998
    ///   BLM field office -110.02..-109.99 x 31.90..31.93; section 12 of T16S R21E covers it all
    fn fixture() -> (tempfile::TempDir, Lookup) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.db");
        let db = Connection::open(&path).unwrap();
        crate::geo::schema_for_tests(&db);
        let parcels = json!({"features": [{"properties": {"apn": "99912345A", "situs_address": "100 EXAMPLE RD", "acres": 4.0},
            "geometry": {"type": "Polygon", "coordinates": [[[-110.013, 31.911], [-110.010, 31.911], [-110.010, 31.914], [-110.013, 31.914], [-110.013, 31.911]]]}}]});
        insert_parcels(&db, &parcels).unwrap();
        let trust = json!({"features": [
            feat(-110.010, 31.911, 0.003, json!({"name": "999-000001-00 ", "parcelnumber": 1000, "legaldescription": "ALL", "gisacres": 640.0})),
            // overlaps the SMA ST square; no lease -> falls back to the parcel number
            feat(-110.007, 31.920, 0.003, json!({"name": null, "parcelnumber": 2002, "gisacres": 10.0}))]});
        assert_eq!(insert_trust(&db, &trust).unwrap(), 2);
        let sma = json!({"features": [
            feat(-110.013, 31.911, 0.003, json!({"LAND_MNGR": "PVT", "LAND_OWNER": "PVT", "FED_STS": "NA"})),
            feat(-110.007, 31.911, 0.003, json!({"LAND_MNGR": "ST", "LAND_OWNER": null, "FED_STS": null})),
            feat(-110.004, 31.911, 0.003, json!({"LAND_MNGR": "BLM", "LAND_OWNER": "BLM", "FED_STS": "AQ"})),
            feat(-110.001, 31.911, 0.003, json!({"LAND_MNGR": "USFS"})),
            // the trust layer should win over this at the trust parcel
            feat(-110.010, 31.911, 0.003, json!({"LAND_MNGR": "BLM"}))]});
        assert_eq!(insert_sma(&db, &sma).unwrap(), 5);
        let units = json!({"features": [
            feat(-110.02, 31.90, 0.03, json!({"ADMU_NAME": "TUCSON FIELD OFFICE", "ADMIN_ST": "AZ"})),
            feat(-111.0, 31.0, 0.1, json!({"ADMU_NAME": "SOME DISTRICT OFFICE"}))]});
        assert_eq!(insert_units(&db, &units).unwrap(), 1);
        let plss = json!({"features": [
            feat(-110.02, 31.90, 0.03, json!({"PLSSID": "AZ140160S0210E0", "FRSTDIVNO": "12"})),
            feat(-110.05, 31.90, 0.03, json!({"PLSSID": "garbage", "FRSTDIVNO": "12"}))]});
        assert_eq!(insert_plss(&db, &plss).unwrap(), 1);
        drop(db);
        let l = Lookup::open(&path).unwrap();
        (dir, l)
    }

    #[test]
    fn classify_managers() {
        let c = |m: &str, o: Option<&str>, u: Option<&str>| classify(Some(m), o, u);
        assert_eq!(
            c("BLM", Some("BLM"), Some("TUCSON FIELD OFFICE")).label,
            "BLM (Tucson Field Office)"
        );
        assert_eq!(c("BLM", None, None).label, "BLM");
        assert_eq!(c("BLM", None, None).kind, LandKind::Blm);
        assert_eq!(c("STL", None, None).kind, LandKind::StateTrust);
        assert_eq!(c("STL", None, None).label, "State Trust land");
        assert_eq!(c("STP", None, None).kind, LandKind::Other);
        assert_eq!(c("USFS", None, None).kind, LandKind::Usfs);
        assert_eq!(c("NPS", None, None).kind, LandKind::Nps);
        assert_eq!(c("USAF", None, None).kind, LandKind::Dod);
        assert_eq!(c("USACE", None, None).kind, LandKind::Dod);
        assert_eq!(c("BOR", None, None).kind, LandKind::Bor);
        assert_eq!(c("USFWS", None, None).kind, LandKind::Fws);
        assert_eq!(c("BIA", Some("BIA"), None).kind, LandKind::Tribal);
        assert_eq!(c("LG", None, None).kind, LandKind::Other);
        assert_eq!(c("pvt", None, None).kind, LandKind::Private);
        assert_eq!(classify(None, Some("PVT"), None).kind, LandKind::Private);
        assert_eq!(classify(None, None, None).kind, LandKind::Other);
    }

    #[test]
    fn plss_formatting() {
        assert_eq!(
            plss_label("AZ140160S0210E0", 12).as_deref(),
            Some("T16S R21E Sec 12")
        );
        assert_eq!(
            plss_label("AZ140050N0020W0", 3).as_deref(),
            Some("T5N R2W Sec 3")
        );
        assert_eq!(
            plss_label("AZ140162S0210E0", 36).as_deref(),
            Some("T16½S R21E Sec 36")
        );
        assert_eq!(plss_label("AZ140160S0210E0", 0), None);
        assert_eq!(plss_label("AZ14", 1), None);
        assert_eq!(plss_label("AZ14A160S0210E0", 1), None);
        assert_eq!(plss_slug("T16S R21E Sec 12"), "T16S-R21E-S12");
    }

    #[test]
    fn lookup_order_parcel_then_trust_then_sma() {
        let (_d, l) = fixture();
        // County parcel point: no land fallback.
        let p = l
            .place(&[(31.9123, -110.0123), (31.9121, -110.0122)])
            .unwrap();
        assert_eq!(p.main().unwrap().apn, "999-12-345A");
        assert_eq!(p.land, None);
        assert_eq!(p.plss.as_deref(), Some("T16S R21E Sec 12"));
        // Trust beats the overlapping SMA polygon and carries the lease.
        let t = l.land_at(31.9123, -110.0083).unwrap().unwrap();
        assert_eq!(
            (t.kind, t.label.as_str()),
            (LandKind::StateTrust, "State Trust land")
        );
        assert_eq!(t.reference.as_deref(), Some("Lease 999-000001-00"));
        // Trust parcel with no lease falls back to its parcel number.
        let t2 = l.trust_at(31.9215, -110.0055).unwrap().unwrap();
        assert_eq!(t2.reference.as_deref(), Some("Parcel 2002"));
        // SMA state trust (no trust parcel here), BLM with field office, USFS.
        let st = l.land_at(31.9123, -110.0053).unwrap().unwrap();
        assert_eq!((st.kind, st.reference), (LandKind::StateTrust, None));
        let blm = l.land_at(31.9123, -110.0023).unwrap().unwrap();
        assert_eq!(blm.label, "BLM (Tucson Field Office)");
        let usfs = l.land_at(31.9123, -109.9993).unwrap().unwrap();
        assert_eq!(usfs.kind, LandKind::Usfs);
        // Nothing anywhere.
        assert_eq!(l.land_at(31.0, -109.0).unwrap(), None);
        assert_eq!(l.plss_at(31.0, -109.0).unwrap(), None);
        // Mixed flight: two trust points + one BLM point -> trust is the main land.
        let m = l
            .place(&[
                (31.9123, -110.0083),
                (31.9124, -110.0082),
                (31.9123, -110.0023),
            ])
            .unwrap();
        assert!(m.parcels.is_empty());
        let land = m.land.unwrap();
        assert_eq!((land.kind, land.files), (LandKind::StateTrust, 2));
    }

    #[test]
    fn folder_names() {
        let t = |s| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        let f = Flight {
            date: t("2026-04-28 15:36:00").date(),
            num: 1,
            start: t("2026-04-28 15:36:00"),
            end: t("2026-04-28 15:50:00"),
            folder: None,
        };
        let land = |kind, label: &str| {
            Some(LandInfo {
                kind,
                label: label.into(),
                reference: None,
                files: 3,
            })
        };
        let plss = Some("T16S R21E Sec 12".to_string());
        let mut p = Place {
            land: land(LandKind::StateTrust, "State Trust land"),
            plss: plss.clone(),
            ..Place::default()
        };
        assert_eq!(
            crate::report::folder_name(&f, &p),
            "Flight-1_1536_State-Trust_T16S-R21E-S12"
        );
        p.land = land(LandKind::Blm, "BLM (Tucson Field Office)");
        assert_eq!(
            crate::report::folder_name(&f, &p),
            "Flight-1_1536_BLM_T16S-R21E-S12"
        );
        p.plss = None;
        assert_eq!(crate::report::folder_name(&f, &p), "Flight-1_1536_BLM");
        p.land = None;
        p.plss = plss;
        assert_eq!(
            crate::report::folder_name(&f, &p),
            "Flight-1_1536_T16S-R21E-S12"
        );
        // A county parcel keeps today's name, whatever else we know.
        p.land = land(LandKind::Private, "Private land");
        p.parcels = vec![(
            Parcel {
                apn: "999-12-345A".into(),
                situs: None,
                acres: None,
            },
            1,
        )];
        assert_eq!(
            crate::report::folder_name(&f, &p),
            "Flight-1_1536_APN-999-12-345A"
        );
        assert_eq!(
            crate::report::folder_name(&f, &Place::default()),
            "Flight-1_1536"
        );
    }

    #[test]
    fn stored_places_still_load() {
        // A place saved before `land` and `plss` existed.
        let old = r#"{"parcels":[[{"apn":"999-12-345A","situs":null,"acres":4.0},3]],"city":null,"centre":[31.9,-110.0],"geotagged":3}"#;
        let p: Place = serde_json::from_str(old).unwrap();
        assert_eq!((p.land.clone(), p.plss.clone()), (None, None));
        assert_eq!(p.main().unwrap().apn, "999-12-345A");
        // A land record without `reference`/`files` also loads.
        let mid = r#"{"parcels":[],"city":null,"centre":null,"geotagged":0,"land":{"kind":"Blm","label":"BLM"},"plss":"T1S R1E Sec 1"}"#;
        let p: Place = serde_json::from_str(mid).unwrap();
        assert_eq!(p.land.unwrap().files, 0);
        // Round trip.
        let p = Place {
            land: Some(classify(Some("USFS"), None, None)),
            plss: Some("T1S R1E Sec 1".into()),
            ..Place::default()
        };
        assert_eq!(
            serde_json::from_str::<Place>(&serde_json::to_string(&p).unwrap()).unwrap(),
            p
        );
    }

    #[test]
    fn merging_downloads() {
        let a = LandInfo {
            kind: LandKind::Blm,
            label: "BLM".into(),
            reference: None,
            files: 2,
        };
        let b = LandInfo {
            files: 3,
            ..a.clone()
        };
        assert_eq!(merge(Some(&a), Some(&b)).unwrap().files, 5);
        let st = LandInfo {
            kind: LandKind::StateTrust,
            label: "State Trust land".into(),
            reference: None,
            files: 9,
        };
        assert_eq!(
            merge(Some(&a), Some(&st)).unwrap().kind,
            LandKind::StateTrust
        );
        assert_eq!(merge(None, Some(&a)), Some(a.clone()));
        assert_eq!(merge(None, None), None);
        let p1 = Place {
            land: Some(a),
            plss: Some("T1S R1E Sec 1".into()),
            geotagged: 2,
            ..Place::default()
        };
        let m = p1.merge(&Place {
            geotagged: 1,
            ..Place::default()
        });
        assert_eq!(m.plss.as_deref(), Some("T1S R1E Sec 1"));
        assert_eq!(m.land.unwrap().kind, LandKind::Blm);
    }

    #[test]
    fn old_database_without_land_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
             CREATE TABLE parcels(id INTEGER PRIMARY KEY, apn TEXT NOT NULL, situs TEXT, acres REAL, geom BLOB NOT NULL);
             CREATE VIRTUAL TABLE parcels_rt USING rtree(id, minx, maxx, miny, maxy);
             CREATE TABLE cities(id INTEGER PRIMARY KEY, name TEXT NOT NULL, geom BLOB NOT NULL);
             CREATE VIRTUAL TABLE cities_rt USING rtree(id, minx, maxx, miny, maxy);",
        )
        .unwrap();
        drop(db);
        let l = Lookup::open(&path).unwrap();
        let p = l.place(&[(31.9, -110.0)]).unwrap();
        assert_eq!((p.land, p.plss, p.geotagged), (None, None, 1));
    }

    #[test]
    fn failed_layer_keeps_previous_rows() {
        let (d, l) = fixture();
        drop(l);
        let old = d.path().join("p.db");
        let new = Connection::open(d.path().join("new.db")).unwrap();
        crate::geo::schema_for_tests(&new);
        // Half-written rows from a failed download are discarded, old rows come back.
        insert_sma(
            &new,
            &json!({"features": [feat(-110.0, 31.9, 0.001, json!({"LAND_MNGR": "NPS"}))]}),
        )
        .unwrap();
        assert_eq!(carry_forward(&new, &old, "sma").unwrap(), 5);
        let n: i64 = new
            .query_row("SELECT count(*) FROM sma_rt", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 5);
        let none: i64 = new
            .query_row("SELECT count(*) FROM sma WHERE mgr='NPS'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(none, 0);
        // No previous table: the layer ends up empty rather than broken.
        let bare = d.path().join("bare.db");
        Connection::open(&bare)
            .unwrap()
            .execute_batch("CREATE TABLE x(a)")
            .unwrap();
        assert_eq!(carry_forward(&new, &bare, "plss").unwrap(), 0);
    }

    #[test]
    fn area_query_is_bounded() {
        let q = area_query(0.00003);
        assert!(q.contains("geometry=-110.6,31.25,-108.95,32.6"));
        assert!(q.contains("maxAllowableOffset=0.00003"));
    }
}
