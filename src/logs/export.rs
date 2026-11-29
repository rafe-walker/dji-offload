//! `~/Drone/flights.csv`: one row per ledger flight with the summary of the
//! controller log(s) matched to it, plus one row per log that matched no
//! flight (a flight with no footage still belongs in the pilot's record).
//! Aircraft serial numbers are never written here.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::Result;
use chrono::NaiveDate;

use crate::config::Config;
use crate::geo::{Place, title_case};
use crate::jobs::Job;
use crate::ledger::Ledger;
use crate::records::csv;

use super::decode::LogSummary;
use super::store::{MatchRow, Store};

const HEADER: [&str; 37] = [
    "date",
    "flight",
    "start",
    "end",
    "log_start_local",
    "log_end_local",
    "log_start_utc",
    "log_end_utc",
    "minutes",
    "distance_m",
    "max_height_m",
    "max_speed_ms",
    "max_dist_home_m",
    "home_lat",
    "home_lon",
    "battery_start_pct",
    "battery_end_pct",
    "battery_serial",
    "app_version",
    "aircraft",
    "warnings",
    "rth_events",
    "log_photos",
    "log_videos",
    "apn",
    "address",
    "acres",
    "jurisdiction",
    "client",
    "library",
    "promo",
    "package",
    "match",
    "match_score_s",
    "logs",
    "folder",
    "log_part",
];

/// One or more logs folded into one record.
struct Agg {
    first: LogSummary,
    last_end: i64,
    minutes: f64,
    distance: f64,
    max_height: f64,
    max_speed: f64,
    max_home: f64,
    battery_end: Option<u8>,
    warnings: u32,
    rth: u32,
    photos: u32,
    videos: u32,
    n: usize,
}

fn aggregate(mut logs: Vec<&LogSummary>) -> Option<Agg> {
    logs.sort_by_key(|l| l.start_utc);
    let first = (*logs.first()?).clone();
    let mut a = Agg {
        last_end: first.end_utc,
        minutes: 0.0,
        distance: 0.0,
        max_height: 0.0,
        max_speed: 0.0,
        max_home: 0.0,
        battery_end: first.battery_end,
        warnings: 0,
        rth: 0,
        photos: 0,
        videos: 0,
        n: logs.len(),
        first,
    };
    for l in logs {
        a.last_end = a.last_end.max(l.end_utc);
        a.minutes += l.duration_s / 60.0;
        a.distance += l.distance_m;
        a.max_height = a.max_height.max(l.max_height_m);
        a.max_speed = a.max_speed.max(l.max_h_speed_ms);
        a.max_home = a.max_home.max(l.max_dist_home_m);
        a.battery_end = l.battery_end.or(a.battery_end);
        a.warnings += l.warnings;
        a.rth += l.rth_events;
        a.photos += l.photos;
        a.videos += l.videos;
    }
    Some(a)
}

fn place_cols(p: &Place) -> [String; 4] {
    match p.main() {
        Some(m) => [
            m.apn.clone(),
            m.situs.as_deref().map(title_case).unwrap_or_default(),
            m.acres.map(|a| format!("{a:.2}")).unwrap_or_default(),
            p.city_label(),
        ],
        None if p.centre.is_some() => [String::new(), String::new(), String::new(), p.city_label()],
        None => Default::default(),
    }
}

fn utc_str(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn log_cols(a: &Agg, offset: i32) -> Vec<String> {
    let l = &a.first;
    let end_local = chrono::DateTime::from_timestamp(a.last_end, 0)
        .map(|d| d.naive_utc() + chrono::Duration::minutes(offset as i64));
    vec![
        l.local_start(offset)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        end_local
            .map(|e| e.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default(),
        utc_str(l.start_utc),
        utc_str(a.last_end),
        format!("{:.1}", a.minutes),
        format!("{:.0}", a.distance),
        format!("{:.1}", a.max_height),
        format!("{:.1}", a.max_speed),
        format!("{:.0}", a.max_home),
        l.home.map(|h| format!("{:.6}", h.0)).unwrap_or_default(),
        l.home.map(|h| format!("{:.6}", h.1)).unwrap_or_default(),
        a.first
            .battery_start
            .map(|b| b.to_string())
            .unwrap_or_default(),
        a.battery_end.map(|b| b.to_string()).unwrap_or_default(),
        l.battery_serial.clone(),
        l.app_version.clone(),
        l.product.clone(),
        a.warnings.to_string(),
        a.rth.to_string(),
        a.photos.to_string(),
        a.videos.to_string(),
    ]
}

pub struct FlightRow {
    pub date: NaiveDate,
    pub num: Option<u32>,
    pub start: String,
    pub end: String,
    pub place: Place,
    pub job: Job,
    pub folder: String,
}

/// Build the CSV text.
pub fn build(
    flights: &[FlightRow],
    logs: &[LogSummary],
    matches: &[MatchRow],
    offset: i32,
) -> String {
    let by_hash: BTreeMap<&str, &LogSummary> = logs.iter().map(|l| (l.hash.as_str(), l)).collect();
    let mut per_flight: BTreeMap<(NaiveDate, u32), Vec<(&LogSummary, &MatchRow)>> = BTreeMap::new();
    let mut loose: Vec<(&LogSummary, Option<&MatchRow>)> = Vec::new();
    let mut matched: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for m in matches {
        let Some(l) = by_hash.get(m.hash.as_str()) else {
            continue;
        };
        matched.insert(m.hash.as_str());
        match m.flight {
            Some(k) => per_flight.entry(k).or_default().push((l, m)),
            None => loose.push((l, Some(m))),
        }
    }
    // decoded but not yet matched: still listed
    for l in logs {
        if !matched.contains(l.hash.as_str()) {
            loose.push((l, None));
        }
    }

    let mut out = csv(&HEADER.map(String::from));
    let blank_log = vec![String::new(); 20];
    let mut rows: Vec<FlightRow> = Vec::new();
    rows.extend(flights.iter().map(|f| FlightRow {
        date: f.date,
        num: f.num,
        start: f.start.clone(),
        end: f.end.clone(),
        place: f.place.clone(),
        job: f.job.clone(),
        folder: f.folder.clone(),
    }));
    rows.sort_by_key(|r| (r.date, r.num));
    for f in &rows {
        let ms = f.num.and_then(|n| per_flight.get(&(f.date, n)));
        let (logcols, method, score, n, part) =
            match ms.and_then(|v| aggregate(v.iter().map(|(l, _)| *l).collect()).map(|a| (a, v))) {
                Some((a, v)) => {
                    let best = v
                        .iter()
                        .max_by(|x, y| {
                            x.1.score
                                .partial_cmp(&y.1.score)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .map(|x| x.1);
                    (
                        log_cols(&a, offset),
                        best.map(|m| m.method.clone()).unwrap_or_default(),
                        best.map(|m| format!("{:.0}", m.score)).unwrap_or_default(),
                        a.n,
                        v.iter().find_map(|(_, m)| m.part),
                    )
                }
                None => (blank_log.clone(), String::new(), String::new(), 0, None),
            };
        out.push_str(&flight_row(f, logcols, method, score, n, part));
    }
    loose.sort_by_key(|(l, _)| (l.start_utc, l.hash.clone()));
    for (l, m) in loose {
        let a = aggregate(vec![l]).expect("one log");
        let place = m.and_then(|m| m.place.clone()).unwrap_or_default();
        let date = l.local_start(offset).date();
        let f = FlightRow {
            date,
            num: None,
            start: String::new(),
            end: String::new(),
            place,
            job: Job::default(),
            folder: String::new(),
        };
        out.push_str(&flight_row(
            &f,
            log_cols(&a, offset),
            "log-only".into(),
            String::new(),
            1,
            None,
        ));
    }
    out
}

fn flight_row(
    f: &FlightRow,
    logcols: Vec<String>,
    method: String,
    score: String,
    n: usize,
    part: Option<(u32, u32)>,
) -> String {
    let [apn, addr, acres, city] = place_cols(&f.place);
    let mut v = vec![
        f.date.to_string(),
        f.num.map(|n| n.to_string()).unwrap_or_default(),
        f.start.clone(),
        f.end.clone(),
    ];
    v.extend(logcols);
    v.extend([
        apn,
        addr,
        acres,
        city,
        f.job.client.clone().unwrap_or_default(),
        if f.job.library { "yes" } else { "" }.into(),
        if f.job.promo { "yes" } else { "" }.into(),
        f.job.package.clone().unwrap_or_default(),
        method,
        score,
        if n > 0 { n.to_string() } else { String::new() },
        f.folder.clone(),
        part.map(|(i, n)| format!("part {i} of {n}"))
            .unwrap_or_default(),
    ]);
    csv(&v)
}

fn write_if_changed(path: &Path, text: &str) -> Result<bool> {
    if fs::read_to_string(path)
        .map(|old| old == text)
        .unwrap_or(false)
    {
        return Ok(false);
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension("csv.partial");
    fs::write(&tmp, text)?;
    fs::rename(tmp, path)?;
    Ok(true)
}

/// Rebuild `flights.csv` under the main destination. Returns true if the file changed.
pub fn rebuild(cfg: &Config, ledger: &Ledger) -> Result<bool> {
    let store = Store::new(ledger)?;
    let logs = store.summaries()?;
    let mut flights = Vec::new();
    for (f, place) in ledger.all_flights()? {
        let folder = cfg
            .destination
            .join(f.date.to_string())
            .join(f.folder.clone().unwrap_or_default())
            .display()
            .to_string();
        let job = ledger.job(f.date, f.num)?.unwrap_or_default();
        flights.push(FlightRow {
            date: f.date,
            num: Some(f.num),
            start: f.start.format("%H:%M").to_string(),
            end: f.end.format("%H:%M").to_string(),
            place,
            job,
            folder,
        });
    }
    let text = build(
        &flights,
        &logs,
        &store.matches()?,
        cfg.log_utc_offset_minutes,
    );
    write_if_changed(&cfg.destination.join("flights.csv"), &text)
}

/// Cheap hook for after an offload: does nothing until a log has been decoded.
pub fn refresh(cfg: &Config, ledger: &Ledger) -> Result<()> {
    let store = Store::new(ledger)?;
    if store.summaries()?.is_empty() {
        return Ok(());
    }
    rebuild(cfg, ledger).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::Parcel;

    fn log(hash: &str, start_local: &str, mins: i64, photos: u32) -> LogSummary {
        let utc = chrono::NaiveDateTime::parse_from_str(start_local, "%Y-%m-%d %H:%M:%S").unwrap()
            + chrono::Duration::hours(7);
        LogSummary {
            hash: hash.into(),
            name: format!("{hash}.txt"),
            product: "FakeCopter".into(),
            log_version: 14,
            start_utc: utc.and_utc().timestamp(),
            end_utc: utc.and_utc().timestamp() + mins * 60,
            duration_s: mins as f64 * 60.0,
            distance_m: 1500.0,
            max_height_m: 80.0,
            max_h_speed_ms: 12.5,
            max_dist_home_m: 400.0,
            home: Some((31.91, -110.01)),
            centre: Some((31.91, -110.01)),
            battery_start: Some(95),
            battery_end: Some(40),
            battery_serial: "FAKE-BATT-1".into(),
            aircraft_serial: "FAKE-AIRCRAFT-SERIAL".into(),
            app_version: "1.2.3".into(),
            warnings: 1,
            rth_events: 0,
            photos,
            videos: 1,
            samples: 100,
        }
    }

    fn flight_row_for(num: u32, start: &str, end: &str) -> FlightRow {
        FlightRow {
            date: NaiveDate::from_ymd_opt(2026, 4, 28).unwrap(),
            num: Some(num),
            start: start.into(),
            end: end.into(),
            place: Place {
                parcels: vec![(
                    Parcel {
                        apn: "999-12-345A".into(),
                        situs: Some("100 EXAMPLE RD".into()),
                        acres: Some(4.0),
                    },
                    3,
                )],
                city: None,
                centre: Some((31.91, -110.01)),
                geotagged: 3,
                land: None,
                plss: None,
            },
            job: Job {
                client: Some("Example Realty, LLC".into()),
                library: true,
                promo: false,
                overlay: false,
                package: None,
            },
            folder: "/Users/x/Drone/2026-04-28/Flight-1_1827".into(),
        }
    }

    fn mrow(hash: &str, flight: Option<u32>, method: &str, score: f64) -> MatchRow {
        MatchRow {
            hash: hash.into(),
            flight: flight.map(|n| (NaiveDate::from_ymd_opt(2026, 4, 28).unwrap(), n)),
            method: method.into(),
            score,
            dist_m: None,
            place: None,
            part: None,
        }
    }

    #[test]
    fn builds_flight_and_log_only_rows_without_serials() {
        let flights = vec![
            flight_row_for(1, "18:27", "18:37"),
            flight_row_for(2, "19:10", "19:20"),
        ];
        let logs = vec![
            log("aaa", "2026-04-28 18:26:00", 12, 4),
            log("bbb", "2026-05-02 09:00:00", 8, 0),
        ];
        let matches = vec![
            mrow("aaa", Some(1), "time", 648.0),
            mrow("bbb", None, "place", 0.0),
        ];
        let text = build(&flights, &logs, &matches, -420);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].starts_with("date,flight,start,end,log_start_local,"));
        assert!(lines[1].starts_with("2026-04-28,1,18:27,18:37,2026-04-28 18:26:00,2026-04-28 18:38:00,2026-04-29 01:26:00,2026-04-29 01:38:00,12.0,1500,80.0,12.5,400,31.910000,-110.010000,95,40,FAKE-BATT-1,1.2.3,FakeCopter,1,0,4,1,999-12-345A,100 Example Rd,4.00,Unincorporated Cochise County,\"Example Realty, LLC\",yes,,,time,648,1,"), "{}", lines[1]);
        // flight 2 has footage but no log
        assert!(lines[2].starts_with("2026-04-28,2,19:10,19:20,,,"));
        // the unmatched log is its own row dated by local start, with no flight number
        assert!(
            lines[3].starts_with("2026-05-02,,,,2026-05-02 09:00:00,"),
            "{}",
            lines[3]
        );
        assert!(lines[3].contains(",log-only,"));
        assert!(!text.contains("FAKE-AIRCRAFT-SERIAL"));
        // every row has as many cells as the header (quoted commas aside)
        assert_eq!(HEADER.len(), 37);
    }

    #[test]
    fn several_logs_on_one_flight_are_combined() {
        let flights = vec![flight_row_for(1, "18:27", "18:37")];
        let logs = vec![
            log("a", "2026-04-28 18:20:00", 5, 1),
            log("b", "2026-04-28 18:30:00", 5, 2),
        ];
        let matches = vec![
            mrow("a", Some(1), "time", 60.0),
            mrow("b", Some(1), "time", 420.0),
        ];
        let text = build(&flights, &logs, &matches, -420);
        let row = text.lines().nth(1).unwrap();
        assert!(row.contains(",10.0,3000,80.0,12.5,400,"), "{row}");
        assert!(
            row.contains(",2,0,3,2,"),
            "warnings, rth, photos, videos summed: {row}"
        );
    }

    #[test]
    fn decoded_but_unmatched_logs_are_listed() {
        let text = build(&[], &[log("a", "2026-04-28 18:20:00", 5, 1)], &[], -420);
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("log-only"));
    }

    #[test]
    fn writes_only_when_the_content_changes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("flights.csv");
        assert!(write_if_changed(&p, "a\n").unwrap());
        assert!(!write_if_changed(&p, "a\n").unwrap());
        assert!(write_if_changed(&p, "b\n").unwrap());
    }

    #[test]
    fn split_flight_parts_share_the_whole_flight_stats_with_a_marker() {
        let flights = vec![
            flight_row_for(1, "18:27", "18:37"),
            flight_row_for(2, "18:38", "18:48"),
        ];
        let logs = vec![log("a", "2026-04-28 18:26:00", 12, 4)];
        let mut m1 = mrow("a", Some(1), "time", 600.0);
        m1.part = Some((1, 2));
        let mut m2 = mrow("a", Some(2), "time+part", 500.0);
        m2.part = Some((2, 2));
        let text = build(&flights, &logs, &[m1, m2], -420);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[1].ends_with(",part 1 of 2"), "{}", lines[1]);
        assert!(lines[2].ends_with(",part 2 of 2"), "{}", lines[2]);
        // both parts carry the same whole-flight numbers
        assert!(
            lines[2].starts_with("2026-04-28,2,18:38,18:48,2026-04-28 18:26:00,"),
            "{}",
            lines[2]
        );
        assert!(lines[2].contains(",12.0,1500,80.0,"), "{}", lines[2]);
        // an unsplit flight has an empty marker
        let single = build(
            &flights[..1],
            &logs,
            &[mrow("a", Some(1), "time", 600.0)],
            -420,
        );
        assert!(single.lines().nth(1).unwrap().ends_with(','));
    }
}
