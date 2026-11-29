//! Splitting a day's media into flights.
//!
//! A new flight starts whenever there is a gap longer than `gap` between two
//! files (landing, battery swap, take-off), or when consecutive geotagged
//! files are more than `flight_split_meters` apart (the drone moved to another
//! property without a long pause). Flights already recorded in the
//! ledger are extended rather than duplicated, so plugging the drone in after
//! every flight still yields Flight-1, Flight-2, ... for the day.

use chrono::{Duration, NaiveDate, NaiveDateTime};

#[derive(Debug, Clone, PartialEq)]
pub struct Flight {
    pub date: NaiveDate,
    pub num: u32,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    /// Folder name once chosen (kept stable across downloads).
    pub folder: Option<String>,
}

impl Flight {
    pub fn default_folder(&self) -> String {
        format!("Flight-{}_{}", self.num, self.start.format("%H%M"))
    }
}

/// Great-circle distance in metres between two (lat, lon) points.
pub fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    const R: f64 = 6_371_008.8;
    let (p1, p2) = (a.0.to_radians(), b.0.to_radians());
    let dp = p2 - p1;
    let dl = (b.1 - a.1).to_radians();
    let h = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * R * h.sqrt().asin()
}

/// One new file to place: capture time and, when geotagged, its position.
#[derive(Debug, Clone, Copy)]
pub struct Item {
    pub time: NaiveDateTime,
    pub pos: Option<(f64, f64)>,
}

/// Time-only assignment (no positions). See [`assign_geo`].
#[cfg(test)]
pub fn assign(known: &mut Vec<Flight>, times: &[NaiveDateTime], gap: Duration) -> Vec<usize> {
    let items: Vec<Item> = times.iter().map(|&time| Item { time, pos: None }).collect();
    assign_geo(known, &mut Vec::new(), &items, gap, 0.0)
}

/// Assign each new file to a flight. `known` holds flights from earlier
/// downloads and is extended in place; new flights are appended. Returns, for
/// each input item (same order), the index into `known`.
///
/// A file joins a flight when it is within `gap` of the flight's time span
/// and, if `split_m > 0` and both are geotagged, no more than `split_m` from
/// the flight's position. `anchors` is that position, parallel to `known`
/// (a stored flight's centre; padded with `None`). For a flight started here
/// it follows the flight's latest geotagged file, so the rule is "a jump of
/// more than `split_m` between consecutive geotagged files starts a new
/// flight". Files that are not geotagged join the flight of the nearest
/// geotagged neighbour in time (or a stored flight's span) within `gap`.
pub fn assign_geo(
    known: &mut Vec<Flight>,
    anchors: &mut Vec<Option<(f64, f64)>>,
    items: &[Item],
    gap: Duration,
    split_m: f64,
) -> Vec<usize> {
    anchors.resize(known.len(), None);
    let stored: Vec<(NaiveDate, NaiveDateTime, NaiveDateTime)> =
        known.iter().map(|f| (f.date, f.start, f.end)).collect();
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| items[i].time);
    let mut out = vec![usize::MAX; items.len()];
    let any_geo = split_m > 0.0 && items.iter().any(|x| x.pos.is_some());

    let extend = |known: &mut Vec<Flight>, idx: usize, t: NaiveDateTime| {
        let f = &mut known[idx];
        f.start = f.start.min(t);
        f.end = f.end.max(t);
    };
    let new_flight = |known: &mut Vec<Flight>,
                      anchors: &mut Vec<Option<(f64, f64)>>,
                      t: NaiveDateTime,
                      pos: Option<(f64, f64)>| {
        let date = t.date();
        let num = known
            .iter()
            .filter(|f| f.date == date)
            .map(|f| f.num)
            .max()
            .unwrap_or(0)
            + 1;
        known.push(Flight {
            date,
            num,
            start: t,
            end: t,
            folder: None,
        });
        anchors.push(pos);
        known.len() - 1
    };

    // Pass 1: geotagged files (and everything, when positions are not used).
    for &i in &order {
        let Item { time: t, pos } = items[i];
        if pos.is_none() && any_geo {
            continue; // placed in pass 2, next to its nearest neighbour
        }
        let date = t.date();
        let hit = known
            .iter()
            .enumerate()
            .filter(|(_, f)| f.date == date && t >= f.start - gap && t <= f.end + gap)
            .filter(|(k, _)| match (split_m > 0.0, pos, anchors[*k]) {
                (true, Some(p), Some(a)) => distance_m(p, a) <= split_m,
                _ => true,
            })
            .min_by_key(|(_, f)| {
                if t < f.start {
                    f.start - t
                } else if t > f.end {
                    t - f.end
                } else {
                    Duration::zero()
                }
            })
            .map(|(idx, _)| idx);
        let idx = match hit {
            Some(idx) => {
                if let Some(p) = pos
                    && t >= known[idx].end
                {
                    anchors[idx] = Some(p);
                }
                extend(known, idx, t);
                idx
            }
            None => new_flight(known, anchors, t, pos),
        };
        out[i] = idx;
    }

    // Pass 2: files without a position follow the nearest file in time.
    let placed: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&i| out[i] != usize::MAX)
        .collect();
    for &i in &order {
        if out[i] != usize::MAX {
            continue;
        }
        let t = items[i].time;
        let date = t.date();
        let secs = |d: Duration| d.num_seconds().abs();
        let mut best: Option<(i64, usize)> = None;
        let mut consider = |dist: i64, idx: usize| {
            if best.is_none_or(|(d, b)| (dist, idx) < (d, b)) {
                best = Some((dist, idx));
            }
        };
        for &j in &placed {
            if items[j].time.date() == date {
                consider(secs(items[j].time - t), out[j]);
            }
        }
        for (k, &(d, s, e)) in stored.iter().enumerate() {
            if d == date {
                let dist = if t < s {
                    s - t
                } else if t > e {
                    t - e
                } else {
                    Duration::zero()
                };
                consider(secs(dist), k);
            }
        }
        let idx = match best {
            Some((d, idx)) if d <= gap.num_seconds() => idx,
            _ => new_flight(known, anchors, t, None),
        };
        extend(known, idx, t);
        out[i] = idx;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn splits_on_gaps_and_days() {
        let mut known = vec![];
        let times = [
            t("2026-04-28 18:27:06"),
            t("2026-04-28 18:32:30"),
            t("2026-04-28 18:37:54"),
            t("2026-04-28 19:05:00"), // 27 min later -> flight 2
            t("2026-04-28 19:09:00"),
            t("2026-04-29 08:00:00"), // next day -> flight 1 of that day
        ];
        let a = assign(&mut known, &times, Duration::minutes(10));
        assert_eq!(a, vec![0, 0, 0, 1, 1, 2]);
        assert_eq!(known[1].num, 2);
        assert_eq!(known[1].default_folder(), "Flight-2_1905");
        assert_eq!(known[2].num, 1);
    }

    #[test]
    fn continues_across_downloads() {
        let mut known = vec![];
        assign(
            &mut known,
            &[
                t("2026-04-28 18:27:06"),
                t("2026-04-28 18:32:30"),
                t("2026-04-28 18:37:54"),
            ],
            Duration::minutes(10),
        );
        known[0].folder = Some("Flight-1_1827_APN-999-12-345A".into());
        // Second plug-in: tail of flight 1 that was still recording, then flight 2.
        let a = assign(
            &mut known,
            &[t("2026-04-28 18:39:00"), t("2026-04-28 19:30:00")],
            Duration::minutes(10),
        );
        assert_eq!(a, vec![0, 1]);
        assert_eq!(known[0].end, t("2026-04-28 18:39:00"));
        assert_eq!(
            known[0].folder.as_deref(),
            Some("Flight-1_1827_APN-999-12-345A")
        );
        assert_eq!(known[1].num, 2);
    }

    // Fictional spots near 31.91, -110.01; 0.001 deg of latitude is ~111 m.
    const A: (f64, f64) = (31.9100, -110.0100);
    const B: (f64, f64) = (31.9235, -110.0100); // ~1.5 km north of A

    fn it(s: &str, pos: Option<(f64, f64)>) -> Item {
        Item { time: t(s), pos }
    }

    #[test]
    fn distance_is_about_right() {
        let d = distance_m(A, B);
        assert!((1450.0..1550.0).contains(&d), "{d}");
        assert_eq!(distance_m(A, A), 0.0);
    }

    #[test]
    fn splits_when_moving_between_properties() {
        let mut known = vec![];
        let items = [
            it("2026-04-28 18:00:00", Some(A)),
            it("2026-04-28 18:01:00", Some((31.9102, -110.0101))),
            it("2026-04-28 18:03:00", Some(B)), // 1.5 km away, only 2 min later
            it("2026-04-28 18:04:00", Some((31.9236, -110.0101))),
        ];
        let a = assign_geo(
            &mut known,
            &mut vec![],
            &items,
            Duration::minutes(10),
            500.0,
        );
        assert_eq!(a, vec![0, 0, 1, 1]);
        assert_eq!(known.len(), 2);
        assert_eq!(known[1].num, 2);
        // Disabled: one flight, as before.
        let mut known = vec![];
        let a = assign_geo(&mut known, &mut vec![], &items, Duration::minutes(10), 0.0);
        assert_eq!(a, vec![0, 0, 0, 0]);
    }

    #[test]
    fn small_moves_stay_in_one_flight() {
        let mut known = vec![];
        let items: Vec<Item> = (0..6)
            .map(|k| Item {
                time: t("2026-04-28 18:00:00") + Duration::minutes(k),
                pos: Some((31.91 + 0.002 * k as f64, -110.01)),
            })
            .collect(); // 220 m hops, 1.1 km in total: never more than 500 m between neighbours
        let a = assign_geo(
            &mut known,
            &mut vec![],
            &items,
            Duration::minutes(10),
            500.0,
        );
        assert_eq!(a, vec![0; 6]);
    }

    #[test]
    fn ungeotagged_files_follow_nearest_neighbour() {
        let mut known = vec![];
        let items = [
            it("2026-04-28 18:00:00", Some(A)),
            it("2026-04-28 18:01:00", None), // 60 s after A, 130 s before B
            it("2026-04-28 18:03:10", Some(B)),
            it("2026-04-28 18:03:40", None), // nearer B
            it("2026-04-28 20:00:00", None), // nothing near: its own flight
        ];
        let a = assign_geo(
            &mut known,
            &mut vec![],
            &items,
            Duration::minutes(10),
            500.0,
        );
        assert_eq!(a, vec![0, 0, 1, 1, 2]);
        assert_eq!(known[0].end, t("2026-04-28 18:01:00"));
    }

    #[test]
    fn later_download_keeps_flights_and_respects_position() {
        let mut known = vec![];
        let mut anchors = vec![];
        let first = [
            it("2026-04-28 18:00:00", Some(A)),
            it("2026-04-28 18:03:00", Some(B)),
        ];
        assign_geo(
            &mut known,
            &mut anchors,
            &first,
            Duration::minutes(10),
            500.0,
        );
        known[0].folder = Some("Flight-1_1800".into());
        known[1].folder = Some("Flight-2_1803".into());
        // Next plug-in: the callers pass the stored centres as anchors.
        let mut anchors = vec![Some(A), Some(B)];
        let more = [
            it("2026-04-28 18:05:00", Some((31.9236, -110.0102))), // still at B
            it("2026-04-28 18:05:30", None),
            it("2026-04-28 18:07:00", Some((31.9101, -110.0100))), // back at A within the gap
        ];
        let a = assign_geo(
            &mut known,
            &mut anchors,
            &more,
            Duration::minutes(10),
            500.0,
        );
        assert_eq!(a, vec![1, 1, 0]);
        assert_eq!(known.len(), 2);
        assert_eq!(known[1].folder.as_deref(), Some("Flight-2_1803"));
    }
}
