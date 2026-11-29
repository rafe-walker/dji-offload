//! Test helpers: a fake drone on disk, a tiny parcel database and a
//! [`RecordingUi`] that records every event and gives scripted answers.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use crate::detect::Source;
use crate::events::{Event, JobChoice, JobQuestion, Ui, WipeAnswer, WipeQuestion};
use crate::geo::Lookup;

/// Tests that point `DJI_OFFLOAD_HOME` at their own folder hold this, so they
/// do not trample each other's setting.
pub static HOME_LOCK: Mutex<()> = Mutex::new(());

/// Records events; answers the wipe question with `wipe_answer` and every
/// job question with `job_answer`.
pub struct RecordingUi {
    pub events: Mutex<Vec<Event>>,
    pub wipe_answer: Mutex<WipeAnswer>,
    pub job_answer: Mutex<Option<JobChoice>>,
    pub wipe_questions: Mutex<Vec<WipeQuestion>>,
    pub job_questions: Mutex<Vec<JobQuestion>>,
}

impl Default for RecordingUi {
    fn default() -> Self {
        RecordingUi {
            events: Mutex::new(Vec::new()),
            wipe_answer: Mutex::new(WipeAnswer::Keep),
            job_answer: Mutex::new(None),
            wipe_questions: Mutex::new(Vec::new()),
            job_questions: Mutex::new(Vec::new()),
        }
    }
}

impl RecordingUi {
    pub fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }
    /// The serde tag of each event, e.g. `["drone_found", "flights", ...]`.
    pub fn kinds(&self) -> Vec<String> {
        self.events()
            .iter()
            .map(|e| {
                serde_json::to_value(e).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }
}

impl Ui for RecordingUi {
    fn emit(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
    fn confirm_wipe(&self, q: &WipeQuestion) -> WipeAnswer {
        self.wipe_questions.lock().unwrap().push(q.clone());
        *self.wipe_answer.lock().unwrap()
    }
    fn ask_jobs(&self, qs: &[JobQuestion]) -> Vec<Option<JobChoice>> {
        self.job_questions
            .lock()
            .unwrap()
            .extend(qs.iter().cloned());
        let a = self.job_answer.lock().unwrap().clone();
        qs.iter().map(|_| a.clone()).collect()
    }
}

/// A drone volume `root/Untitled` holding the given files under `DCIM/DJI_001`.
pub fn drone(root: &Path, files: &[(&str, &[u8])]) -> Source {
    let v = root.join("Untitled");
    fs::create_dir_all(v.join("DCIM/DJI_001")).unwrap();
    fs::create_dir_all(v.join("MISC")).unwrap();
    fs::write(v.join("MISC/mavic4_edcf.db"), b"").unwrap();
    for (n, b) in files {
        fs::write(v.join("DCIM/DJI_001").join(n), b).unwrap();
    }
    crate::detect::inspect(&v).unwrap()
}

/// A video telemetry sidecar with one fix.
pub fn srt(lat: f64, lon: f64) -> Vec<u8> {
    format!("1\n00:00:00,000 --> 00:00:00,033\n[latitude: {lat}] [longitude: {lon}]\n").into_bytes()
}

/// A parcel database with one fictional parcel (APN 999-12-345A, "100 Example Rd")
/// around 31.91, -110.01, written to `dir/p.db`.
pub fn parcel_db(dir: &Path) -> Lookup {
    let path = dir.join("p.db");
    write_parcel_db(&path);
    Lookup::open(&path).unwrap()
}

pub fn write_parcel_db(path: &Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT);
         CREATE TABLE parcels(id INTEGER PRIMARY KEY, apn TEXT NOT NULL, situs TEXT, acres REAL, geom BLOB NOT NULL);
         CREATE VIRTUAL TABLE parcels_rt USING rtree(id, minx, maxx, miny, maxy);
         CREATE TABLE cities(id INTEGER PRIMARY KEY, name TEXT NOT NULL, geom BLOB NOT NULL);
         CREATE VIRTUAL TABLE cities_rt USING rtree(id, minx, maxx, miny, maxy);",
    )
    .unwrap();
    let page = serde_json::json!({"features": [{"properties": {"apn": "99912345A", "situs_address": "100 EXAMPLE RD", "acres": 4.0},
        "geometry": {"type": "Polygon", "coordinates": [[[-110.02, 31.90], [-110.00, 31.90], [-110.00, 31.92], [-110.02, 31.92], [-110.02, 31.90]]]}}]});
    crate::geo::insert_parcels(&db, &page).unwrap();
    db.execute(
        "INSERT INTO meta VALUES ('updated', '2026-11-24T00:00:00-07:00')",
        [],
    )
    .unwrap();
}

/// A video telemetry sidecar with one block per second along `points`. With a
/// `yaw`, each block also carries altitude and gimbal angles.
pub fn srt_flight(points: &[(f64, f64)], yaw: Option<f64>) -> Vec<u8> {
    let mut out = String::new();
    for (k, (lat, lon)) in points.iter().enumerate() {
        out += &format!(
            "{}\n00:00:{:02},000 --> 00:00:{:02},000\n[latitude: {lat}] [longitude: {lon}]",
            k + 1,
            k % 60,
            (k + 1) % 60
        );
        if let Some(y) = yaw {
            out += &format!(" [rel_alt: 40.0 abs_alt: 1440.0] [gb_yaw: {y} gb_pitch: -20.0]");
        }
        out += "\n\n";
    }
    out.into_bytes()
}

fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(body);
    v
}

/// A minimal MP4: `ftyp`, a small `mdat`, then a `moov` with one video track of
/// the given length, size and frame rate (no actual picture data).
pub fn mp4(secs: f64, width: u32, height: u32, fps: u32) -> Vec<u8> {
    let ts = fps * 1000;
    let dur = (secs * ts as f64).round() as u32;
    let mut mvhd = vec![0u8; 4 + 4 + 4];
    mvhd.extend(ts.to_be_bytes());
    mvhd.extend(dur.to_be_bytes());
    mvhd.extend(vec![0u8; 80]);
    let mut hdlr = vec![0u8; 8];
    hdlr.extend(b"vide");
    hdlr.extend(vec![0u8; 13]);
    let mut tkhd = vec![0u8; 76];
    tkhd.extend((width << 16).to_be_bytes());
    tkhd.extend((height << 16).to_be_bytes());
    let mut mdhd = vec![0u8; 12];
    mdhd.extend(ts.to_be_bytes());
    mdhd.extend(dur.to_be_bytes());
    mdhd.extend(vec![0u8; 4]);
    let frames = (secs * fps as f64).round() as u32;
    let mut stts = vec![0u8; 4];
    stts.extend(1u32.to_be_bytes());
    stts.extend(frames.to_be_bytes());
    stts.extend(1000u32.to_be_bytes());
    let stbl = mp4_box(b"stbl", &mp4_box(b"stts", &stts));
    let minf = mp4_box(b"minf", &stbl);
    let mdia = mp4_box(
        b"mdia",
        &[mp4_box(b"mdhd", &mdhd), mp4_box(b"hdlr", &hdlr), minf].concat(),
    );
    let trak = mp4_box(b"trak", &[mp4_box(b"tkhd", &tkhd), mdia].concat());
    let moov = mp4_box(b"moov", &[mp4_box(b"mvhd", &mvhd), trak].concat());
    [
        mp4_box(b"ftyp", b"isom\0\0\0\0isom"),
        mp4_box(b"mdat", &[7u8; 64]),
        moov,
    ]
    .concat()
}

/// A small real JPEG (decodable, textured) carrying DJI-style XMP: position,
/// height above take-off, gimbal pitch and yaw. `seed` varies the picture.
pub fn geo_photo(lat: f64, lon: f64, alt: f64, pitch: f64, yaw: f64, seed: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(96, 64, |x, y| {
        let n = ((x * 7 + y * 13 + seed * 31) % 23) as u8;
        let check = if (x / 6 + y / 6 + seed).is_multiple_of(2) {
            40
        } else {
            0
        };
        image::Rgb([
            (70 + (x * 120 / 96) as u8).saturating_add(n + check),
            90 + (y * 100 / 64) as u8,
            ((60 + seed * 9) % 255) as u8,
        ])
    });
    let jpeg = crate::imaging::encode_jpeg(&img, 90).unwrap();
    let xmp = format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:drone-dji="http://www.dji.com/drone-dji/1.0/" drone-dji:GpsLatitude="{lat:.7}" drone-dji:GpsLongtitude="{lon:.7}" drone-dji:RelativeAltitude="+{alt:.1}" drone-dji:GimbalPitchDegree="{pitch:.1}" drone-dji:GimbalYawDegree="{yaw:.1}"/></rdf:RDF></x:xmpmeta>"#
    );
    let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    payload.extend_from_slice(xmp.as_bytes());
    let mut out = jpeg[..2].to_vec();
    out.extend([0xFF, 0xE1]);
    out.extend(((payload.len() + 2) as u16).to_be_bytes());
    out.extend(payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}
