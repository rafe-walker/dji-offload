//! Matching a decoded log to a ledger flight. Flights are in local wall-clock
//! time (the camera clock), logs in UTC, so the configured offset converts.
//!
//! A log matches a flight if their time ranges overlap, allowing a couple of
//! minutes of slack on either side. If several flights qualify, the one whose
//! centre is nearest the log's home point wins; failing that, the largest overlap.
//!
//! One physical flight can be split into several flights in the ledger (a
//! battery swap, a time gap). Every flight whose whole time range sits inside
//! the log's window (same slack) shares the log: each gets its own row, tagged
//! `part i of n` (ordered by date and number) so the sheet can say so.

use chrono::{Duration, NaiveDateTime};

use crate::flights::Flight;
use crate::geo::Place;

use super::decode::{LogSummary, haversine_m};
use super::store::MatchRow;

pub const SLACK_SECONDS: i64 = 120;

fn overlap_s(a: (NaiveDateTime, NaiveDateTime), b: (NaiveDateTime, NaiveDateTime)) -> i64 {
    (a.1.min(b.1) - a.0.max(b.0)).num_seconds().max(0)
}

pub fn match_logs(
    logs: &[LogSummary],
    flights: &[(Flight, Place)],
    offset_min: i32,
) -> Vec<MatchRow> {
    let slack = Duration::seconds(SLACK_SECONDS);
    let mut out = Vec::new();
    for log in logs {
        let span = (log.local_start(offset_min), log.local_end(offset_min));
        struct Cand {
            key: (chrono::NaiveDate, u32),
            overlap: i64,
            dist: Option<f64>,
        }
        let mut cands: Vec<Cand> = flights
            .iter()
            .filter(|(f, _)| span.0 - slack <= f.end && f.start - slack <= span.1)
            .map(|(f, p)| Cand {
                key: (f.date, f.num),
                overlap: overlap_s(span, (f.start, f.end)),
                dist: match (log.home, p.centre) {
                    (Some(h), Some(c)) => Some(haversine_m(h, c)),
                    _ => None,
                },
            })
            .collect();
        if cands.is_empty() {
            out.push(MatchRow {
                hash: log.hash.clone(),
                flight: None,
                method: "place".into(),
                score: 0.0,
                dist_m: None,
                place: None,
                part: None,
            });
            continue;
        }
        let contained: Vec<(chrono::NaiveDate, u32)> = flights
            .iter()
            .filter(|(f, _)| span.0 - slack <= f.start && f.end <= span.1 + slack)
            .map(|(f, _)| (f.date, f.num))
            .collect();
        let (method, pick) = if cands.len() == 1 {
            ("time", cands.remove(0))
        } else if cands.iter().all(|c| c.dist.is_some()) {
            cands.sort_by(|a, b| {
                a.dist
                    .partial_cmp(&b.dist)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(b.overlap.cmp(&a.overlap))
                    .then(a.key.cmp(&b.key))
            });
            ("time+home", cands.remove(0))
        } else {
            cands.sort_by(|a, b| b.overlap.cmp(&a.overlap).then(a.key.cmp(&b.key)));
            ("time+overlap", cands.remove(0))
        };
        // the pick plus every other flight inside the log's window are parts of one flight
        let mut group = contained;
        if !group.contains(&pick.key) {
            group.push(pick.key);
        }
        group.sort();
        group.dedup();
        let n = group.len() as u32;
        let part_of = |k: (chrono::NaiveDate, u32)| {
            (n > 1).then(|| {
                (
                    group.iter().position(|g| *g == k).unwrap_or(0) as u32 + 1,
                    n,
                )
            })
        };
        out.push(MatchRow {
            hash: log.hash.clone(),
            flight: Some(pick.key),
            method: method.into(),
            score: pick.overlap as f64,
            dist_m: pick.dist,
            place: None,
            part: part_of(pick.key),
        });
        for k in group.iter().filter(|k| **k != pick.key) {
            let Some((f, p)) = flights.iter().find(|(f, _)| (f.date, f.num) == *k) else {
                continue;
            };
            out.push(MatchRow {
                hash: log.hash.clone(),
                flight: Some(*k),
                method: format!("{method}+part"),
                score: overlap_s(span, (f.start, f.end)) as f64,
                dist_m: match (log.home, p.centre) {
                    (Some(h), Some(c)) => Some(haversine_m(h, c)),
                    _ => None,
                },
                place: None,
                part: part_of(*k),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn t(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    fn flight(num: u32, start: &str, end: &str, centre: Option<(f64, f64)>) -> (Flight, Place) {
        let s = t(start);
        (
            Flight {
                date: s.date(),
                num,
                start: s,
                end: t(end),
                folder: None,
            },
            Place {
                centre,
                geotagged: centre.is_some() as usize,
                ..Default::default()
            },
        )
    }

    /// A log that starts at the given local time (UTC-7) and lasts `secs`.
    fn log(hash: &str, local_start: &str, secs: i64, home: Option<(f64, f64)>) -> LogSummary {
        let utc = t(local_start) + Duration::hours(7);
        LogSummary {
            hash: hash.into(),
            name: format!("{hash}.txt"),
            product: "FakeCopter".into(),
            log_version: 14,
            start_utc: utc.and_utc().timestamp(),
            end_utc: utc.and_utc().timestamp() + secs,
            duration_s: secs as f64,
            distance_m: 0.0,
            max_height_m: 0.0,
            max_h_speed_ms: 0.0,
            max_dist_home_m: 0.0,
            home,
            centre: home,
            battery_start: None,
            battery_end: None,
            battery_serial: String::new(),
            aircraft_serial: String::new(),
            app_version: String::new(),
            warnings: 0,
            rth_events: 0,
            photos: 0,
            videos: 0,
            samples: 0,
        }
    }

    #[test]
    fn overlap_matches_with_slack() {
        let flights = vec![flight(
            1,
            "2026-04-28 18:27:06",
            "2026-04-28 18:37:54",
            None,
        )];
        // log starts 90 s after the last file: inside the 2 min slack
        let r = match_logs(
            &[log("a", "2026-04-28 18:39:24", 300, None)],
            &flights,
            -420,
        );
        assert_eq!(
            r[0].flight,
            Some((NaiveDate::from_ymd_opt(2026, 4, 28).unwrap(), 1))
        );
        assert_eq!(r[0].method, "time");
        // 3 minutes after: no match
        let r = match_logs(
            &[log("b", "2026-04-28 18:40:54", 300, None)],
            &flights,
            -420,
        );
        assert_eq!(r[0].flight, None);
        assert_eq!(r[0].method, "place");
        // log covering the whole flight scores the flight's own length
        let r = match_logs(
            &[log("c", "2026-04-28 18:20:00", 1800, None)],
            &flights,
            -420,
        );
        assert_eq!(r[0].score, 648.0);
    }

    #[test]
    fn offset_matters() {
        let flights = vec![flight(
            1,
            "2026-04-28 18:27:06",
            "2026-04-28 18:37:54",
            None,
        )];
        let l = log("a", "2026-04-28 18:30:00", 300, None);
        assert!(
            match_logs(std::slice::from_ref(&l), &flights, -420)[0]
                .flight
                .is_some()
        );
        assert!(
            match_logs(std::slice::from_ref(&l), &flights, 0)[0]
                .flight
                .is_none()
        );
    }

    #[test]
    fn tie_goes_to_the_nearer_flight_centre() {
        let near = (31.9100, -110.0100);
        let far = (31.9500, -110.0100);
        let flights = vec![
            flight(1, "2026-04-28 18:00:00", "2026-04-28 18:20:00", Some(far)),
            flight(2, "2026-04-28 18:21:00", "2026-04-28 18:40:00", Some(near)),
        ];
        // one log spanning both flights, home next to flight 2
        let r = match_logs(
            &[log(
                "a",
                "2026-04-28 18:05:00",
                2000,
                Some((31.9101, -110.0101)),
            )],
            &flights,
            -420,
        );
        assert_eq!(r[0].flight.map(|f| f.1), Some(2));
        assert_eq!(r[0].method, "time+home");
        assert!(r[0].dist_m.unwrap() < 20.0);
    }

    #[test]
    fn without_centres_the_larger_overlap_wins() {
        let flights = vec![
            flight(1, "2026-04-28 18:00:00", "2026-04-28 18:10:00", None),
            flight(2, "2026-04-28 18:11:00", "2026-04-28 18:40:00", None),
        ];
        let r = match_logs(
            &[log("a", "2026-04-28 18:05:00", 2000, None)],
            &flights,
            -420,
        );
        assert_eq!(r[0].flight.map(|f| f.1), Some(2));
        assert_eq!(r[0].method, "time+overlap");
    }

    #[test]
    fn midnight_utc_rollover_uses_the_local_date() {
        // 20:00 local on the 28th is 03:00 UTC on the 29th
        let flights = vec![flight(
            1,
            "2026-04-28 20:00:00",
            "2026-04-28 20:10:00",
            None,
        )];
        let r = match_logs(
            &[log("a", "2026-04-28 20:01:00", 240, None)],
            &flights,
            -420,
        );
        assert!(r[0].flight.is_some());
    }

    #[test]
    fn split_flight_parts_all_get_the_log() {
        // a battery swap split one flight into parts 1 and 2; part 3 is a later, separate flight
        let flights = vec![
            flight(1, "2026-04-28 18:00:00", "2026-04-28 18:10:00", None),
            flight(2, "2026-04-28 18:11:00", "2026-04-28 18:25:00", None),
            flight(3, "2026-04-28 19:30:00", "2026-04-28 19:40:00", None),
        ];
        let r = match_logs(
            &[log("a", "2026-04-28 17:59:30", 1600, None)],
            &flights,
            -420,
        );
        assert_eq!(r.len(), 2);
        let mut got: Vec<_> = r.iter().map(|m| (m.flight.unwrap().1, m.part)).collect();
        got.sort();
        assert_eq!(got, vec![(1, Some((1, 2))), (2, Some((2, 2)))]);
        assert!(r.iter().all(|m| m.hash == "a"));
    }

    #[test]
    fn single_flight_has_no_part_marker() {
        let flights = vec![flight(
            1,
            "2026-04-28 18:00:00",
            "2026-04-28 18:10:00",
            None,
        )];
        let r = match_logs(
            &[log("a", "2026-04-28 18:00:00", 600, None)],
            &flights,
            -420,
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].part, None);
    }
}
