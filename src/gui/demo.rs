//! `dji-offload menubar --demo`: a made-up run played through the same
//! [`Ui`] the engine uses, so the panel, map and icon can be seen without a
//! drone. Every address, parcel number and position here is fictional.

use std::f64::consts::PI;
use std::thread::sleep;
use std::time::Duration;

use crate::events::{
    Destination, Event, FlightInfo, JobChoice, JobQuestion, Kind, Ui, WipeAnswer, WipeQuestion,
};

const PHOTO: u64 = 35_000_000;
const VIDEO: u64 = 1_100_000_000;
/// Pretend copy speed, bytes per second (all destinations together).
const SPEED: f64 = 1.4e9;

/// One file of the script: where it was taken and which way the camera faced.
struct Shot {
    flight: usize,
    kind: Kind,
    lat: f64,
    lon: f64,
    yaw: Option<f64>,
    alt: Option<f64>,
}

fn metres(lat0: f64, lon0: f64, east: f64, north: f64) -> (f64, f64) {
    (
        lat0 + north / 110_540.0,
        lon0 + east / (111_320.0 * (lat0 * PI / 180.0).cos()),
    )
}

/// A parcel outline as a ring of (lon, lat), `w` by `h` metres around a centre.
fn rect(lat0: f64, lon0: f64, w: f64, h: f64, skew: f64) -> Vec<(f64, f64)> {
    [
        (-w / 2.0, -h / 2.0),
        (w / 2.0, -h / 2.0 + skew),
        (w / 2.0, h / 2.0 + skew),
        (-w / 2.0, h / 2.0),
        (-w / 2.0, -h / 2.0),
    ]
    .iter()
    .map(|&(e, n)| {
        let (la, lo) = metres(lat0, lon0, e, n);
        (lo, la)
    })
    .collect()
}

/// A mapping grid: rows east-west, flown back and forth.
fn grid(
    flight: usize,
    c: (f64, f64),
    cols: usize,
    rows: usize,
    w: f64,
    h: f64,
    out: &mut Vec<Shot>,
) {
    for r in 0..rows {
        for k in 0..cols {
            let k = if r % 2 == 0 { k } else { cols - 1 - k };
            let e = -w / 2.0 + w * k as f64 / (cols - 1).max(1) as f64;
            let n = h / 2.0 - h * r as f64 / (rows - 1).max(1) as f64;
            let (lat, lon) = metres(c.0, c.1, e, n);
            let yaw = if r % 2 == 0 { 90.0 } else { 270.0 };
            out.push(Shot {
                flight,
                kind: Kind::Photo,
                lat,
                lon,
                yaw: Some(yaw),
                alt: Some(60.0),
            });
        }
    }
}

/// An orbit, camera facing the middle.
fn orbit(
    flight: usize,
    c: (f64, f64),
    n: usize,
    radius: f64,
    kind_at: impl Fn(usize) -> Kind,
    out: &mut Vec<Shot>,
) {
    for i in 0..n {
        let a = 2.0 * PI * i as f64 / n as f64 * 1.5; // one and a half laps
        let r = radius * (1.0 - 0.15 * (i as f64 / n as f64));
        let (lat, lon) = metres(c.0, c.1, r * a.sin(), r * a.cos());
        let kind = kind_at(i);
        let toward = (a.to_degrees() + 180.0) % 360.0;
        let (yaw, alt) = if kind == Kind::Video {
            (None, None)
        } else {
            (Some(toward), Some(48.0))
        };
        out.push(Shot {
            flight,
            kind,
            lat,
            lon,
            yaw,
            alt,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn flight(
    index: usize,
    date: &str,
    num: u32,
    times: (&str, &str),
    shots: &[Shot],
    place: (&str, Option<&str>, Option<&str>, f64),
    c: (f64, f64),
    ring: Vec<(f64, f64)>,
) -> FlightInfo {
    let photos = shots
        .iter()
        .filter(|s| s.flight == index && s.kind == Kind::Photo)
        .count();
    let videos = shots
        .iter()
        .filter(|s| s.flight == index && s.kind == Kind::Video)
        .count();
    let (apn, address, city, acres) = place;
    FlightInfo {
        index,
        date: date.into(),
        num,
        start: times.0.into(),
        end: times.1.into(),
        photos,
        videos,
        other: 0,
        bytes: photos as u64 * PHOTO + videos as u64 * VIDEO,
        folder: format!("{date}/Flight-{num}_{}_APN-{apn}", times.0.replace(':', "")),
        apn: Some(apn.into()),
        address: address.map(Into::into),
        acres: Some(acres),
        city: city.map(Into::into),
        county: Some("Cochise County".into()),
        centre: Some(c),
        parcel_rings: vec![ring],
    }
}

/// The scripted day: three flights, two destinations.
fn script(date: &str) -> (Vec<FlightInfo>, Vec<Shot>) {
    let c1 = (31.9125, -110.0160);
    let c2 = (31.9108, -110.0131);
    let c3 = (31.9131, -110.0118);
    let mut shots = Vec::new();
    grid(0, c1, 9, 24, 150.0, 130.0, &mut shots); // 216
    orbit(1, c2, 40, 95.0, |_| Kind::Photo, &mut shots);
    grid(1, c2, 9, 29, 170.0, 120.0, &mut shots); // 40 + 261 = 301
    orbit(
        2,
        c3,
        147,
        75.0,
        |i| {
            if i % 25 == 12 {
                Kind::Video
            } else {
                Kind::Photo
            }
        },
        &mut shots,
    ); // 141 + 6
    let flights = vec![
        flight(
            0,
            date,
            1,
            ("16:18", "16:31"),
            &shots,
            ("999-12-345A", Some("100 Example Rd"), None, 4.2),
            c1,
            rect(c1.0, c1.1, 175.0, 150.0, 8.0),
        ),
        flight(
            1,
            date,
            2,
            ("16:51", "17:08"),
            &shots,
            ("999-40-118B", Some("212 Mesquite Ln"), Some("Benson"), 2.6),
            c2,
            rect(c2.0, c2.1, 200.0, 140.0, -6.0),
        ),
        flight(
            2,
            date,
            3,
            ("17:20", "17:34"),
            &shots,
            ("999-07-022C", None, None, 11.8),
            c3,
            rect(c3.0, c3.1, 150.0, 175.0, 0.0),
        ),
    ];
    (flights, shots)
}

fn pause(ms: u64) {
    sleep(Duration::from_millis(ms));
}

fn log(ui: &dyn Ui, line: &str) {
    ui.emit(Event::Log { line: line.into() });
}

/// Play the run. Blocks for about a minute plus however long the two
/// questions stay open; prints the answers.
pub fn run(ui: &dyn Ui) {
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let (flights, shots) = script(&date);
    let new_bytes: u64 = flights.iter().map(|f| f.bytes).sum();
    let files = shots.len();
    let home = dirs::home_dir()
        .map(|h| h.join("Drone").display().to_string())
        .unwrap_or_else(|| "~/Drone".into());
    let dests = vec![
        Destination {
            label: "Mac".into(),
            path: home,
            is_backup: false,
        },
        Destination {
            label: "T7 Mirror".into(),
            path: "/Volumes/T7 Mirror/Drone".into(),
            is_backup: true,
        },
    ];

    pause(400);
    ui.emit(Event::DroneFound {
        model: "Drone".into(),
        mount: "/Volumes/Untitled".into(),
        files: files + 212,
        new_files: files,
        new_bytes,
    });
    log(ui, "Reading capture times and positions…");
    pause(1500);
    ui.emit(Event::Flights {
        flights: flights.clone(),
    });
    pause(700);
    ui.emit(Event::CopyStart {
        destinations: dests.clone(),
        total_files: files * dests.len(),
        total_bytes: new_bytes * dests.len() as u64,
    });

    let (mut done_files, mut done_bytes) = (0usize, 0u64);
    for (i, s) in shots.iter().enumerate() {
        let (ext, bytes) = if s.kind == Kind::Video {
            ("MP4", VIDEO)
        } else {
            ("JPG", PHOTO)
        };
        let name = format!("DJI_{date}_{:04}_D.{ext}", i + 1).replace('-', "");
        for d in 0..dests.len() {
            pause((bytes as f64 / SPEED * 1000.0) as u64);
            done_files += 1;
            done_bytes += bytes;
            ui.emit(Event::FileDone {
                dest: d,
                flight: s.flight,
                name: name.clone(),
                kind: s.kind,
                bytes,
                done_files,
                done_bytes,
                lat: Some(s.lat),
                lon: Some(s.lon),
                yaw: s.yaw,
                alt_m: s.alt,
            });
        }
        if i == 400 {
            ui.emit(Event::Warning {
                message: "T7 Mirror will have 41 GB free after this copy.".into(),
            });
        }
    }
    ui.emit(Event::CopyDone {
        copied: files,
        bytes: new_bytes,
        already_there: 0,
        failed: 0,
        seconds: 42.0,
        unique_files: files,
        unique_bytes: new_bytes,
        drives: 1,
    });
    pause(600);

    let photos = shots.iter().filter(|s| s.kind == Kind::Photo).count();
    let q = WipeQuestion {
        files,
        bytes: new_bytes,
        photos,
        videos: files - photos,
        flights: flights.len(),
        checked: dests
            .iter()
            .map(|d| (d.label.clone(), files, files))
            .collect(),
        kept: vec![],
    };
    let answer = ui.confirm_wipe(&q);
    println!("demo: clear the drone? {answer:?}");
    if let WipeAnswer::Clear { .. } = answer {
        for k in (0..=files).step_by(16).chain([files]) {
            ui.emit(Event::WipeProgress {
                deleted: k,
                total: files,
            });
            pause(60);
        }
        ui.emit(Event::WipeDone {
            deleted: files,
            bytes: new_bytes,
            kept: 0,
            errors: vec![],
        });
    } else {
        log(ui, "Drone not cleared (kept).");
    }
    pause(400);
    ui.emit(Event::Ejected {
        ok: true,
        note: None,
    });
    log(ui, "Flight 1: 216 photos sharp, parcel 100% covered.");
    log(
        ui,
        "Flight 2: 2 soft photos (0213, 0240); parcel 96% covered.",
    );
    log(ui, "Flight 3: orbit; all sides shot.");

    let qs: Vec<JobQuestion> = flights
        .iter()
        .map(|f| JobQuestion {
            flight: f.clone(),
            preset: if f.num == 1 {
                JobChoice {
                    client: Some("Example Realty".into()),
                    ..Default::default()
                }
            } else {
                JobChoice::default()
            },
            recent_clients: vec!["Example Realty".into(), "Sample Land Co.".into()],
        })
        .collect();
    let answers = ui.ask_jobs(&qs);
    for (f, a) in flights.iter().zip(&answers) {
        println!("demo: flight {} -> {a:?}", f.num);
        if let Some(a) = a {
            if let Some(c) = &a.client {
                log(
                    ui,
                    &format!("Flight {}: building the delivery for {c}…", f.num),
                );
                pause(500);
            }
            if a.library {
                log(
                    ui,
                    &format!(
                        "Flight {}: added to the library with watermarked samples.",
                        f.num
                    ),
                );
            }
        }
    }
    log(ui, "Spreadsheets updated.");
    ui.emit(Event::BackupDone {
        drive: "T7 Mirror".into(),
        copied: 0,
        bytes: 0,
        failed: 0,
    });
    ui.emit(Event::Finished {
        safe_to_unplug: true,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_matches_the_mockups() {
        let (flights, shots) = script("2026-11-28");
        let n: Vec<usize> = flights.iter().map(|f| f.photos + f.videos).collect();
        assert_eq!(n, vec![216, 301, 147]);
        assert_eq!(flights[2].videos, 6);
        assert_eq!(shots.len(), 664);
        // Fictional parcels only (the 999- book does not exist).
        assert!(
            flights
                .iter()
                .all(|f| f.apn.as_deref().is_some_and(|a| a.starts_with("999-")))
        );
        // Every position is near the made-up site.
        assert!(
            shots
                .iter()
                .all(|s| (s.lat - 31.91).abs() < 0.02 && (s.lon + 110.01).abs() < 0.03)
        );
    }
}
