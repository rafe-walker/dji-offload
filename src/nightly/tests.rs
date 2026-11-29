use super::review::{self, Draft, FlightReview, Mode, Review, StillItem};
use super::*;
use crate::cut::picks::{Captions, Pick, Picks, StillPick};
use std::cell::{Cell, RefCell};
use std::process::Command;

fn d(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

fn at(s: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(s, TS).unwrap()
}

/// A flight folder with one (empty) clip.
fn flight(dest: &Path, date: &str, name: &str) -> FlightRef {
    let dir = dest.join(date).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("DJI_0001_D.MP4"), b"").unwrap();
    FlightRef {
        key: format!("{date}/{name}"),
        name: name.into(),
        dir,
        date: d(date),
    }
}

fn index_json(shots: &[(&str, &str, f64)]) -> String {
    let shots: Vec<String> = shots
        .iter()
        .map(|(id, mv, dur)| {
            format!(r#"{{"id":"{id}","clip":"DJI_0001_D.MP4","no":"0001","start_s":0.0,"end_s":{dur},"dur_s":{dur},"move":"{mv}","confidence":0.9,"speed_ms":2.0,"max_speed_ms":3.0,"light":"golden-hour"}}"#)
        })
        .collect();
    format!(
        r#"{{"schema":"{}","version":{},"flight":"f","generated":"x","utc_offset_min":-420,"target":null,"sharpness_from":"none","clips":[{{"clip":"DJI_0001_D.MP4","no":"0001","secs":90.0,"size":0,"has_gps":true,"from_log":false,"shots":[{}]}}]}}"#,
        crate::shots::SCHEMA,
        crate::shots::VERSION,
        shots.join(",")
    )
}

struct Fake {
    battery: Option<bool>,
    free: Option<u64>,
    steps: RefCell<Vec<Step>>,
    /// `cut:gbp30`, `pick`, `pick-h`, `still`, `shots`, `see`: fail these.
    fail: RefCell<Vec<String>>,
    notes: RefCell<Vec<String>>,
    spend: Cell<f64>,
    /// Shot durations the fake `shots` step writes.
    shots: Vec<(&'static str, &'static str, f64)>,
    ai: bool,
    /// Seconds the fake pick covers.
    pick_secs: f64,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            battery: Some(false),
            free: Some(500_000_000_000),
            steps: RefCell::new(Vec::new()),
            fail: RefCell::new(Vec::new()),
            notes: RefCell::new(Vec::new()),
            spend: Cell::new(0.0),
            shots: vec![("0001-01", "orbit", 40.0), ("0001-02", "reveal", 30.0)],
            pick_secs: 45.0,
            ai: false,
        }
    }
    fn count(&self, f: impl Fn(&Step) -> bool) -> usize {
        self.steps.borrow().iter().filter(|s| f(s)).count()
    }
}

impl Host for Fake {
    fn on_battery(&self) -> Option<bool> {
        self.battery
    }
    fn free_bytes(&self, _: &Path) -> Option<u64> {
        self.free
    }
    fn run_step(&self, step: &Step) -> Result<()> {
        self.steps.borrow_mut().push(step.clone());
        let key = match step {
            Step::Shots { .. } => "shots".to_string(),
            Step::See { .. } => "see".to_string(),
            Step::Pick {
                heuristic: false, ..
            } => "pick".to_string(),
            Step::Pick {
                heuristic: true, ..
            } => "pick-h".to_string(),
            Step::Cut { preset, .. } => format!("cut:{preset}"),
            Step::Still { .. } => "still".to_string(),
        };
        if self.fail.borrow().contains(&key) {
            bail!("{key} broke");
        }
        match step {
            Step::Shots { flight } => {
                std::fs::create_dir_all(flight.join(".dji-offload"))?;
                std::fs::write(ShotIndex::path(flight), index_json(&self.shots))?;
            }
            Step::See { flight } => {
                let p = crate::see::see_dir(flight);
                std::fs::create_dir_all(&p)?;
                std::fs::write(p.join("flight.see.jpg"), b"jpg")?;
            }
            Step::Pick { flight, heuristic } => {
                let ai = self.ai && !heuristic;
                if ai {
                    self.spend.set(self.spend.get() + 0.07);
                }
                let p = Picks {
                    version: 1,
                    flight: "f".into(),
                    source: if ai {
                        "ai:claude-test".into()
                    } else {
                        "heuristic".into()
                    },
                    picks: vec![Pick {
                        shot: "0001-01".into(),
                        clip: "DJI_0001_D".into(),
                        tin: 5.0,
                        out: 5.0 + self.pick_secs,
                        role: "orbit".into(),
                        reason: "nice".into(),
                    }],
                    stills: vec![
                        StillPick {
                            clip: "DJI_0001_D".into(),
                            t: 18.44,
                            reason: "golden light".into(),
                        },
                        StillPick {
                            clip: "DJI_9999".into(),
                            t: 1.0,
                            reason: "no such clip".into(),
                        },
                    ],
                    captions: Captions {
                        gbp_post: "Aerial view <b>today</b>".into(),
                        ..Default::default()
                    },
                };
                p.save(flight)?;
            }
            Step::Cut { out, .. } => {
                std::fs::create_dir_all(out.parent().unwrap())?;
                std::fs::write(out, b"mp4")?;
            }
            Step::Still { clip, t, out_dir } => {
                std::fs::write(out_dir.join(crate::stills::still_name(clip, *t)), b"jpg")?;
            }
        }
        Ok(())
    }
    fn ai_spend(&self) -> f64 {
        self.spend.get()
    }
    fn notify(&self, m: &str) {
        self.notes.borrow_mut().push(m.to_string());
    }
    fn log(&self, _: &str) {}
}

struct Dirs {
    _t: tempfile::TempDir,
    home: PathBuf,
    drafts: PathBuf,
    dest: PathBuf,
}

fn dirs() -> Dirs {
    let t = tempfile::tempdir().unwrap();
    let (home, drafts, dest) = (
        t.path().join("home"),
        t.path().join("drafts"),
        t.path().join("dest"),
    );
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    Dirs {
        _t: t,
        home,
        drafts,
        dest,
    }
}

fn env<'a>(x: &'a Dirs, flights: Vec<FlightRef>, now: &str) -> Env<'a> {
    Env {
        home: &x.home,
        drafts_root: &x.drafts,
        destination: &x.dest,
        low_space_gb: 20.0,
        now: at(now),
        flights,
        only: None,
        dry_run: false,
        force: false,
    }
}

fn files_under(p: &Path) -> Vec<String> {
    fn walk(p: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            out.push(e.path().display().to_string());
            if e.path().is_dir() {
                walk(&e.path(), out);
            }
        }
    }
    let mut v = Vec::new();
    walk(p, &mut v);
    v.sort();
    v
}

const NOW: &str = "2026-11-29 02:30:00";

// ---------- selection ----------

#[test]
fn selects_new_flights_only_and_remembers() {
    let x = dirs();
    let a = flight(&x.dest, "2026-11-27", "Flight-1_0900");
    let b = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    let old = flight(&x.dest, "2026-10-01", "Flight-1_0800");
    let novideo = FlightRef {
        key: "2026-11-28/Flight-2_1900".into(),
        name: "Flight-2_1900".into(),
        dir: x.dest.join("2026-11-28/Flight-2_1900"),
        date: d("2026-11-28"),
    };
    let all = vec![old.clone(), a.clone(), b.clone(), novideo];

    // First run: the last week only.
    let mut st = State::default();
    let got = select(&all, &st, d("2026-11-29"), false, None);
    assert_eq!(
        got.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
        ["2026-11-27/Flight-1_0900", "2026-11-28/Flight-1_1827"]
    );

    // Drafted flights are skipped; --force brings them back.
    st.flights.insert(
        a.key.clone(),
        FlightState {
            status: "ok".into(),
            ..Default::default()
        },
    );
    assert_eq!(
        select(&all, &st, d("2026-11-29"), false, None),
        vec![b.clone()]
    );
    assert_eq!(select(&all, &st, d("2026-11-29"), true, None).len(), 2);

    // After a good run: newer than that run (a day of slack).
    st.last_success = Some("2026-11-28 02:30:00".into());
    st.flights.clear();
    assert_eq!(select(&all, &st, d("2026-11-29"), false, None).len(), 2); // 27th is within a day of slack
    st.last_success = Some("2026-11-29 02:30:00".into());
    assert_eq!(
        select(&all, &st, d("2026-11-30"), false, None),
        vec![b.clone()]
            .into_iter()
            .filter(|f| f.date >= d("2026-11-28"))
            .collect::<Vec<_>>()
    );

    // A failed flight is retried even outside the window, until it gives up.
    st.flights.insert(
        old.key.clone(),
        FlightState {
            status: "error".into(),
            attempts: 1,
            ..Default::default()
        },
    );
    assert!(select(&all, &st, d("2026-11-30"), false, None).contains(&old));
    st.flights.get_mut(&old.key).unwrap().attempts = MAX_ATTEMPTS;
    assert!(!select(&all, &st, d("2026-11-30"), false, None).contains(&old));

    // One named flight ignores the window but not "already done".
    let mut st = State::default();
    assert_eq!(
        select(&all, &st, d("2026-11-29"), false, Some(&old)),
        vec![old.clone()]
    );
    st.flights.insert(
        old.key.clone(),
        FlightState {
            status: "ok".into(),
            ..Default::default()
        },
    );
    assert!(select(&all, &st, d("2026-11-29"), false, Some(&old)).is_empty());
    assert_eq!(
        select(&all, &st, d("2026-11-29"), true, Some(&old)).len(),
        1
    );
}

// ---------- a whole run ----------

#[test]
fn drafts_a_flight_then_is_idempotent_and_force_redoes_it() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    let host = Fake {
        ai: true,
        ..Fake::new()
    };
    let sum = run(&host, &env(&x, vec![f.clone()], NOW)).unwrap();
    assert_eq!(sum.status, "ok");
    assert_eq!(sum.flights.len(), 1);
    let r = &sum.flights[0];
    assert_eq!(
        (r.status.as_str(), r.source.as_str()),
        ("ok", "ai:claude-test")
    );
    assert!((r.ai_cost_usd - 0.07).abs() < 1e-9);
    // 70 s usable: all three presets; one still (the other names no clip).
    assert_eq!(r.drafts.len(), 3, "{r:?}");
    assert_eq!(r.stills, 1);
    let day = x.drafts.join("2026-11-29");
    for rel in [
        "Flight-1_1827/gbp30.mp4",
        "Flight-1_1827/vertical15.mp4",
        "Flight-1_1827/yt60.mp4",
        "Flight-1_1827/overview.jpg",
        "Flight-1_1827/stills/DJI_0001_D_t0018.4.jpg",
        "review.json",
        "index.html",
    ] {
        assert!(
            day.join(rel).is_file(),
            "missing {rel}: {:#?}",
            files_under(&day)
        );
    }
    assert!(!files_under(&day).iter().any(|p| p.contains("partial")));
    assert_eq!(
        host.notes.borrow().as_slice(),
        ["Morning drafts ready: 1 flight"]
    );
    let st = State::load(&x.home);
    assert!(st.flights[&f.key].status == "ok" && st.last_success.is_some());
    assert!(
        std::fs::read_dir(x.home.join("nightly-runs"))
            .unwrap()
            .count()
            == 1
    );
    let rv = Review::load(&day).unwrap();
    assert_eq!(
        rv.flights[0].drafts[0].picks,
        ["orbit 0001-01 (golden hour, slow)"]
    );

    // Again: nothing to do, no steps, no notification.
    let before = host.steps.borrow().len();
    let sum = run(&host, &env(&x, vec![f.clone()], NOW)).unwrap();
    assert_eq!(sum.status, "nothing-to-do");
    assert_eq!(host.steps.borrow().len(), before);
    assert_eq!(host.notes.borrow().len(), 1);

    // --force redoes everything, and the review keeps one entry for the flight.
    let mut e = env(&x, vec![f.clone()], NOW);
    e.force = true;
    let sum = run(&host, &e).unwrap();
    assert_eq!(sum.flights.len(), 1);
    assert!(host.steps.borrow().len() > before);
    assert_eq!(Review::load(&day).unwrap().flights.len(), 1);
}

#[test]
fn a_short_flight_gets_no_yt60() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    let host = Fake {
        shots: vec![("0001-01", "orbit", 20.0), ("0001-02", "takeoff", 100.0)],
        ..Fake::new()
    };
    let sum = run(&host, &env(&x, vec![f], NOW)).unwrap();
    assert_eq!(sum.flights[0].drafts.len(), 2);
    assert_eq!(
        host.count(|s| matches!(s, Step::Cut { preset, .. } if preset == "yt60")),
        0
    );
}

#[test]
fn yt60_is_skipped_when_the_picks_cannot_make_it_longer_than_gbp30() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    // plenty of footage, but the picks only add up to 12 s
    let host = Fake {
        shots: vec![("0001-01", "orbit", 70.0)],
        pick_secs: 12.0,
        ..Fake::new()
    };
    let sum = run(&host, &env(&x, vec![f], NOW)).unwrap();
    assert_eq!(
        host.count(|s| matches!(s, Step::Cut { preset, .. } if preset == "yt60")),
        0
    );
    assert!(
        sum.flights[0].notes.iter().any(|n| n.contains("no yt60")),
        "{:?}",
        sum.flights[0].notes
    );
    // long enough picks: yt60 is drafted
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    let host = Fake {
        shots: vec![("0001-01", "orbit", 70.0)],
        pick_secs: 45.0,
        ..Fake::new()
    };
    run(&host, &env(&x, vec![f], NOW)).unwrap();
    assert_eq!(
        host.count(|s| matches!(s, Step::Cut { preset, .. } if preset == "yt60")),
        1
    );
}

#[test]
fn a_forced_rerun_removes_drafts_it_no_longer_makes() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    // First run: long picks, so a yt60 is drafted.
    let host = Fake {
        shots: vec![("0001-01", "orbit", 70.0)],
        pick_secs: 45.0,
        ..Fake::new()
    };
    run(&host, &env(&x, vec![f.clone()], NOW)).unwrap();
    let yt = x.drafts.join("2026-11-29/Flight-1_1827/yt60.mp4");
    assert!(yt.is_file());
    // Forced rerun with short picks: no yt60, and the old one must go.
    let host = Fake {
        shots: vec![("0001-01", "orbit", 70.0)],
        pick_secs: 12.0,
        ..Fake::new()
    };
    let mut e = env(&x, vec![f], NOW);
    e.force = true;
    run(&host, &e).unwrap();
    assert!(!yt.exists(), "stale yt60 left behind");
    assert!(
        x.drafts
            .join("2026-11-29/Flight-1_1827/gbp30.mp4")
            .is_file()
    );
}

#[test]
fn errors_stay_inside_their_flight_and_the_run_resumes() {
    let x = dirs();
    let good = flight(&x.dest, "2026-11-28", "Flight-1_1000");
    let bad = flight(&x.dest, "2026-11-28", "Flight-2_1100");
    // The first flight cannot get a shot index; the second loses one draft.
    struct Picky(Fake, PathBuf);
    impl Host for Picky {
        fn on_battery(&self) -> Option<bool> {
            self.0.on_battery()
        }
        fn free_bytes(&self, p: &Path) -> Option<u64> {
            self.0.free_bytes(p)
        }
        fn run_step(&self, s: &Step) -> Result<()> {
            if let Step::Shots { flight } = s
                && flight == &self.1
            {
                bail!("ffprobe exploded");
            }
            self.0.run_step(s)
        }
        fn ai_spend(&self) -> f64 {
            0.0
        }
        fn notify(&self, m: &str) {
            self.0.notify(m)
        }
        fn log(&self, _: &str) {}
    }
    let host = Picky(Fake::new(), good.dir.clone());
    host.0.fail.borrow_mut().push("cut:gbp30".into());
    let sum = run(&host, &env(&x, vec![good.clone(), bad.clone()], NOW)).unwrap();
    assert_eq!(sum.status, "ok");
    let by = |k: &str| sum.flights.iter().find(|f| f.key == k).unwrap().clone();
    assert_eq!(by(&good.key).status, "error");
    assert!(by(&good.key).error.unwrap().contains("ffprobe exploded"));
    assert_eq!(by(&bad.key).status, "ok");
    assert_eq!(
        by(&bad.key).drafts.len(),
        2,
        "gbp30 failed, the others rendered"
    );
    assert!(by(&bad.key).notes.iter().any(|n| n.contains("gbp30")));
    assert_eq!(
        host.0.notes.borrow().as_slice(),
        ["Morning drafts ready: 1 flight"]
    );
    let st = State::load(&x.home);
    assert_eq!(
        (
            st.flights[&good.key].status.as_str(),
            st.flights[&good.key].attempts
        ),
        ("error", 1)
    );

    // Next night everything works: the failed flight is retried, the done one is not touched.
    let host2 = Fake::new();
    let later = "2026-11-30 02:30:00";
    let sum = run(&host2, &env(&x, vec![good.clone(), bad.clone()], later)).unwrap();
    assert_eq!(sum.flights.len(), 1);
    assert_eq!(sum.flights[0].key, good.key);
    assert_eq!(State::load(&x.home).flights[&good.key].attempts, 2);
    assert_eq!(State::load(&x.home).flights[&good.key].status, "ok");
}

#[test]
fn an_interrupted_flight_keeps_finished_files() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    // First night: every cut fails (ffmpeg missing), so the flight is an error but picks stay.
    let host = Fake::new();
    for p in ["gbp30", "vertical15", "yt60"] {
        host.fail.borrow_mut().push(format!("cut:{p}"));
    }
    let sum = run(&host, &env(&x, vec![f.clone()], NOW)).unwrap();
    assert_eq!(sum.flights[0].status, "error");
    assert!(
        !files_under(&x.drafts).iter().any(|p| p.ends_with(".mp4")),
        "{:?}",
        files_under(&x.drafts)
    );
    // Second night: a stale partial file is replaced, and picks.json is reused (no second pick).
    let day = x.drafts.join("2026-11-30/Flight-1_1827");
    std::fs::create_dir_all(&day).unwrap();
    std::fs::write(day.join("gbp30.partial.mp4"), b"half").unwrap();
    let host2 = Fake::new();
    let sum = run(&host2, &env(&x, vec![f.clone()], "2026-11-30 02:30:00")).unwrap();
    assert_eq!(sum.flights[0].status, "ok");
    assert_eq!(
        host2.count(|s| matches!(s, Step::Pick { .. } | Step::Shots { .. })),
        0
    );
    assert!(day.join("gbp30.mp4").is_file() && !day.join("gbp30.partial.mp4").exists());
    // Same flight again with a finished draft in place: not rendered twice.
    let mut e = env(&x, vec![f.clone()], "2026-11-30 03:30:00");
    e.only = Some(f.clone());
    e.force = false;
    // (already ok, so nothing happens)
    assert_eq!(run(&host2, &e).unwrap().flights.len(), 0);
}

#[test]
fn pick_falls_back_to_the_scoring_rule_and_never_fails_the_run() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    let host = Fake {
        ai: true,
        ..Fake::new()
    };
    host.fail.borrow_mut().push("pick".into());
    let sum = run(&host, &env(&x, vec![f], NOW)).unwrap();
    assert_eq!(sum.flights[0].status, "ok");
    assert_eq!(sum.flights[0].source, "heuristic");
    assert_eq!(sum.flights[0].ai_cost_usd, 0.0);
    assert_eq!(
        host.count(|s| matches!(
            s,
            Step::Pick {
                heuristic: true,
                ..
            }
        )),
        1
    );
}

// ---------- skip rules ----------

#[test]
fn skips_on_battery_and_on_low_disk_but_not_for_a_named_flight() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");

    let host = Fake {
        battery: Some(true),
        ..Fake::new()
    };
    let sum = run(&host, &env(&x, vec![f.clone()], NOW)).unwrap();
    assert_eq!(
        (sum.status.as_str(), sum.skip_reason.as_deref()),
        ("skipped", Some("on battery power"))
    );
    assert!(host.steps.borrow().is_empty());
    assert!(
        State::load(&x.home).last_success.is_none(),
        "a skipped run is not a success"
    );
    assert!(
        x.home.join("nightly-runs").is_dir(),
        "the skip is still logged"
    );

    let host = Fake {
        free: Some(5_000_000_000),
        ..Fake::new()
    };
    let sum = run(&host, &env(&x, vec![f.clone()], NOW)).unwrap();
    assert_eq!(sum.status, "skipped");
    assert!(sum.skip_reason.unwrap().contains("low disk space"));
    assert!(host.steps.borrow().is_empty());

    // Unknown battery state and unknown free space do not block.
    let host = Fake {
        battery: None,
        free: None,
        ..Fake::new()
    };
    assert_eq!(
        run(&host, &env(&x, vec![f.clone()], NOW)).unwrap().status,
        "ok"
    );

    // A flight named on the command line runs anyway.
    let x2 = dirs();
    let f2 = flight(&x2.dest, "2026-11-28", "Flight-1_1827");
    let host = Fake {
        battery: Some(true),
        ..Fake::new()
    };
    let mut e = env(&x2, vec![f2.clone()], NOW);
    e.only = Some(f2);
    assert_eq!(run(&host, &e).unwrap().status, "ok");
}

#[test]
fn stops_when_the_disk_fills_during_the_run() {
    struct Filling(Fake, Cell<u64>);
    impl Host for Filling {
        fn on_battery(&self) -> Option<bool> {
            Some(false)
        }
        fn free_bytes(&self, _: &Path) -> Option<u64> {
            // Plenty for the first check of each path, then almost none.
            let n = self.1.get();
            self.1.set(n + 1);
            Some(if n < 4 {
                500_000_000_000
            } else {
                1_000_000_000
            })
        }
        fn run_step(&self, s: &Step) -> Result<()> {
            self.0.run_step(s)
        }
        fn ai_spend(&self) -> f64 {
            0.0
        }
        fn notify(&self, m: &str) {
            self.0.notify(m)
        }
        fn log(&self, _: &str) {}
    }
    let x = dirs();
    let a = flight(&x.dest, "2026-11-27", "Flight-1_0900");
    let b = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    let host = Filling(Fake::new(), Cell::new(0));
    let sum = run(&host, &env(&x, vec![a, b], NOW)).unwrap();
    assert_eq!(sum.flights.len(), 1, "the second flight waits for tomorrow");
}

#[test]
fn dry_run_writes_nothing() {
    let x = dirs();
    let f = flight(&x.dest, "2026-11-28", "Flight-1_1827");
    let before = (
        files_under(&x.home),
        files_under(&x.drafts),
        files_under(&x.dest),
    );
    let host = Fake::new();
    let mut e = env(&x, vec![f.clone()], NOW);
    e.dry_run = true;
    let sum = run(&host, &e).unwrap();
    assert_eq!(
        (
            sum.status.as_str(),
            sum.flights.len(),
            sum.flights[0].status.as_str()
        ),
        ("dry-run", 1, "planned")
    );
    assert!(host.steps.borrow().is_empty() && host.notes.borrow().is_empty());
    assert_eq!(
        before,
        (
            files_under(&x.home),
            files_under(&x.drafts),
            files_under(&x.dest)
        )
    );
    // Also when it would skip.
    let host = Fake {
        battery: Some(true),
        ..Fake::new()
    };
    let mut e = env(&x, vec![f], NOW);
    e.dry_run = true;
    assert_eq!(run(&host, &e).unwrap().status, "skipped");
    assert_eq!(
        before,
        (
            files_under(&x.home),
            files_under(&x.drafts),
            files_under(&x.dest)
        )
    );
}

#[test]
fn pmset_output_is_read() {
    assert_eq!(
        parse_pmset(
            "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t80%; discharging"
        ),
        Some(true)
    );
    assert_eq!(
        parse_pmset("Now drawing from 'AC Power'\n -InternalBattery-0\t80%; charging"),
        Some(false)
    );
    assert_eq!(parse_pmset("Now drawing from 'UPS Power'"), Some(false));
    assert_eq!(parse_pmset("nothing useful"), None);
}

#[test]
fn steps_are_this_program_with_arguments() {
    let f = PathBuf::from("/d/Flight-1");
    assert_eq!(
        Step::Shots { flight: f.clone() }.argv(),
        ["shots", "/d/Flight-1"]
    );
    assert_eq!(
        Step::Pick {
            flight: f.clone(),
            heuristic: true
        }
        .argv(),
        ["ai", "pick", "/d/Flight-1", "--heuristic"]
    );
    assert_eq!(
        Step::Cut {
            flight: f.clone(),
            preset: "gbp30".into(),
            out: "/o/g.mp4".into()
        }
        .argv(),
        [
            "cut",
            "--picks",
            "/d/Flight-1/.dji-offload/picks.json",
            "--preset",
            "gbp30",
            "-o",
            "/o/g.mp4"
        ]
    );
    assert_eq!(
        Step::Still {
            clip: "/d/c.MP4".into(),
            t: 18.44,
            out_dir: "/o/s".into()
        }
        .argv(),
        ["stills", "/d/c.MP4", "--at", "18.4", "--out", "/o/s"]
    );
}

#[test]
fn usable_footage_ignores_takeoff_landing_transit_and_short_shots() {
    let idx: ShotIndex = serde_json::from_str(&index_json(&[
        ("a", "orbit", 40.0),
        ("b", "takeoff", 30.0),
        ("c", "pan", 2.0),
        ("d", "transit", 50.0),
        ("e", "reveal", 25.0),
    ]))
    .unwrap();
    assert_eq!(usable_secs(&idx), 65.0);
}

// ---------- the review ----------

fn fixture() -> Review {
    let mut r = Review::new("2026-11-29", "2026-11-29 02:41:07");
    r.upsert(FlightReview {
        name: "Flight-1_1827".into(),
        source: "ai:claude-test".into(),
        ai_cost_usd: 0.07,
        overview: Some("Flight-1_1827/overview.jpg".into()),
        drafts: vec![Draft {
            preset: "gbp30".into(),
            file: "Flight-1_1827/gbp30.mp4".into(),
            secs: None,
            picks: vec!["orbit 0001-03 (golden hour, slow)".into()],
        }],
        stills: vec![StillItem {
            file: "Flight-1_1827/stills/a b.jpg".into(),
            clip: "DJI_0001".into(),
            t: 18.4,
            reason: "golden <light>".into(),
        }],
        captions: Captions {
            gbp_post: "<script>alert(1)</script> & more".into(),
            x: "short one".into(),
            ..Default::default()
        },
        notes: vec!["yt60 draft: it \"broke\"".into()],
    });
    r.upsert(FlightReview {
        name: "Flight-2_1900".into(),
        source: "heuristic".into(),
        ai_cost_usd: 0.0,
        overview: None,
        drafts: vec![],
        stills: vec![],
        captions: Captions::default(),
        notes: vec![],
    });
    r
}

#[test]
fn the_review_page_is_offline_escaped_and_complete() {
    let r = fixture();
    for mode in [Mode::Static, Mode::App] {
        let html = review::render(&r, mode);
        for bad in [
            "http://",
            "https://",
            "innerHTML",
            "outerHTML",
            "document.write",
            "eval(",
            "<link",
            "<iframe",
        ] {
            assert!(!html.contains(bad), "{mode:?} page has {bad}");
        }
        assert_eq!(html.matches("<script>").count(), 1, "only our own script");
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp; more"));
        assert!(html.contains("golden &lt;light&gt;") && html.contains("it &quot;broke&quot;"));
        assert!(html.contains("AI (claude-test)") && html.contains("Heuristic (no AI)"));
        assert!(html.contains("estimated AI cost $0.07") && html.contains("est. AI cost $0.07"));
        assert_eq!(
            html.matches("data-copy").count() - 1, /* the script's check */
            2,
            "one copy button per caption"
        );
        assert!(html.contains("Content-Security-Policy") && html.contains("default-src 'none'"));
        assert!(!html.contains("Alt text"), "empty captions are not listed");
    }
    let s = review::render(&r, Mode::Static);
    assert!(
        s.contains("src=\"Flight-1_1827/overview.jpg\"")
            && s.contains("src=\"Flight-1_1827/stills/a%20b.jpg\"")
    );
    assert!(
        !s.contains("data-vote=\"up\" title"),
        "no vote buttons on the file page"
    );
    let a = review::render(&r, Mode::App);
    assert!(a.contains("src=\"/f/0\"") && a.contains("src=\"/f/1\"") && a.contains("src=\"/f/2\""));
    assert!(
        a.contains("data-k=\"draft\"")
            && a.contains("data-k=\"still\"")
            && a.contains("media-src morning:")
    );
}

#[test]
fn review_round_trips_and_merges_by_flight_and_finds_the_latest_day() {
    let x = dirs();
    let r = fixture();
    let day = x.drafts.join("2026-11-29");
    r.save(&day).unwrap();
    assert!(day.join("index.html").is_file());
    assert_eq!(Review::load(&day).unwrap(), r);
    let mut older = Review::new("2026-11-20", "x");
    older.upsert(r.flights[1].clone());
    older.save(&x.drafts.join("2026-11-20")).unwrap();
    std::fs::create_dir_all(x.drafts.join("not-a-date")).unwrap();
    let (dir, got) = review::latest(&x.drafts).unwrap();
    assert_eq!((dir, got.date.as_str()), (day, "2026-11-29"));
    assert!(review::latest(&x.drafts.join("missing")).is_none());
    // A review that points outside its folder is refused.
    let mut evil = fixture();
    evil.flights[0].drafts[0].file = "../../etc/passwd".into();
    assert!(evil.validate().is_err());
    evil.flights[0].drafts[0].file = "/etc/passwd".into();
    assert!(evil.validate().is_err());
}

#[test]
fn window_routes_never_use_paths_from_the_url() {
    use review::{Route, route};
    assert_eq!(route("/"), Route::Page);
    assert_eq!(route("/index.html"), Route::Page);
    assert_eq!(route("/f/12"), Route::Asset(12));
    for bad in [
        "/f/",
        "/f/-1",
        "/f/../x",
        "/f/1/2",
        "/Users/me/x.mp4",
        "/f/%2e%2e",
        "/f/123456789",
        "/g/1",
    ] {
        assert_eq!(route(bad), Route::Missing, "{bad}");
    }
}

// ---------- votes and taste.md ----------

#[test]
fn votes_become_plain_english_lines() {
    use taste::{Subject, line, short_label};
    assert_eq!(short_label("Flight-1_1827_APN-999-12-345A"), "Flight-1");
    assert_eq!(short_label("100 Example Rd"), "flight");
    assert_eq!(short_label("Flight-x_1"), "flight");
    let draft = Subject::Draft {
        preset: "gbp30".into(),
        picks: vec![
            "orbit 0001-03 (golden hour, slow)".into(),
            "reveal 0001-05 (daylight, steady)".into(),
        ],
    };
    assert_eq!(
        line(
            "2026-11-29",
            "Flight-1_1827_APN-999-12-345A",
            true,
            &draft,
            ""
        ),
        "2026-11-29 flight Flight-1: liked the gbp30 draft (orbit 0001-03 (golden hour, slow), reveal 0001-05 (daylight, steady))"
    );
    let still = Subject::Still {
        clip: "DJI_0001".into(),
        t: 18.44,
        reason: "golden light".into(),
    };
    assert_eq!(
        line(
            "2026-11-29",
            "Flight-2_1",
            false,
            &still,
            "too  soft\nand\tdark"
        ),
        "2026-11-29 flight Flight-2: disliked the still from DJI_0001 at 18.4s (golden light) - note: too soft and dark"
    );
    // One line only, whatever the note says.
    assert!(!line("d", "f", true, &draft, "a\r\nb\u{0}c").contains(['\n', '\r', '\0']));
    assert!(taste::clean_note(&"x".repeat(500)).len() == 200);
}

#[test]
fn page_messages_are_checked_against_the_review() {
    let r = fixture();
    let ok = r#"{"t":"vote","f":0,"k":"draft","i":0,"v":"down","note":"too fast"}"#;
    assert_eq!(
        taste::vote_line(&r, ok).unwrap(),
        "2026-11-29 flight Flight-1: disliked the gbp30 draft (orbit 0001-03 (golden hour, slow)) - note: too fast"
    );
    let still = r#"{"t":"vote","f":0,"k":"still","i":0,"v":"up"}"#;
    assert!(
        taste::vote_line(&r, still)
            .unwrap()
            .contains("liked the still from DJI_0001 at 18.4s (golden <light>)")
    );
    for bad in [
        r#"{"t":"vote","f":5,"k":"draft","i":0,"v":"up"}"#,
        r#"{"t":"vote","f":0,"k":"draft","i":9,"v":"up"}"#,
        r#"{"t":"vote","f":0,"k":"video","i":0,"v":"up"}"#,
        r#"{"t":"vote","f":0,"k":"draft","i":0,"v":"meh"}"#,
        r#"{"t":"other","f":0,"k":"draft","i":0,"v":"up"}"#,
        r#"{"t":"vote","f":-1,"k":"draft","i":0,"v":"up"}"#,
        "not json",
    ] {
        assert!(taste::vote_line(&r, bad).is_err(), "{bad}");
    }
    assert!(
        taste::vote_line(
            &r,
            &format!(
                r#"{{"t":"vote","f":0,"k":"draft","i":0,"v":"up","note":"{}"}}"#,
                "x".repeat(5000)
            )
        )
        .is_err()
    );
}

#[test]
fn votes_append_to_taste_md_without_clobbering_it() {
    let x = dirs();
    let p = crate::ai::cmd::taste_path(&x.home);
    taste::append(&p, "2026-11-28 flight Flight-1: liked orbit 0001-03 (golden hour, slow); disliked fast pan 0002-01").unwrap();
    // A hand-written file with no final newline stays intact.
    std::fs::write(&p, "I like slow orbits").unwrap();
    taste::append(&p, "2026-11-29 flight Flight-1: liked the gbp30 draft").unwrap();
    taste::append(
        &p,
        "2026-11-29 flight Flight-1: disliked the vertical15 draft",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        "I like slow orbits\n2026-11-29 flight Flight-1: liked the gbp30 draft\n2026-11-29 flight Flight-1: disliked the vertical15 draft\n"
    );
}

// ---------- the optional Mac runner scripts ----------

fn runner_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("ops/mac-runner")
}

fn bash(script: &str) -> std::process::Output {
    Command::new("bash")
        .arg("-c")
        .arg(script)
        .output()
        .expect("bash")
}

#[test]
fn runner_scripts_parse_and_pass_shellcheck_when_available() {
    for name in ["install-runner.sh", "uninstall-runner.sh"] {
        let p = runner_dir().join(name);
        let out = Command::new("bash").arg("-n").arg(&p).output().unwrap();
        assert!(
            out.status.success(),
            "bash -n {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if let Ok(sc) = Command::new("shellcheck").arg(&p).output() {
            assert!(
                sc.status.success(),
                "shellcheck {name}: {}",
                String::from_utf8_lossy(&sc.stdout)
            );
        }
    }
}

#[test]
fn the_runner_installer_refuses_public_repositories() {
    let script = runner_dir().join("install-runner.sh");
    let check = |code: &str, body: &str| -> (bool, String) {
        let out = bash(&format!(
            "source '{}'; check_private_repo '{code}' '{body}'",
            script.display()
        ));
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    // A public repo: 200 and "private": false (any spacing or layout).
    let (ok, why) = check("200", r#"{"id":1,"private": false,"name":"x"}"#);
    assert!(
        !ok && why.contains("PUBLIC") && why.contains("stranger"),
        "{why}"
    );
    assert!(!check("200", "{\n  \"private\":false\n}").0);
    // Private (unseen without a login), or said so: allowed.
    assert!(check("404", r#"{"message":"Not Found"}"#).0);
    assert!(check("200", r#"{"private": true}"#).0);
    // Anything we cannot judge is a refusal (rate limit, outage).
    assert!(!check("403", "{}").0);
    assert!(!check("500", "").0);
    assert!(!check("000", "").0);
}

#[test]
fn the_runner_installer_reads_the_published_checksum() {
    let script = runner_dir().join("install-runner.sh");
    let sha = "a".repeat(63) + "B";
    let notes = format!(
        "{{\"tag_name\": \"v2.329.0\", \"body\": \"- osx-arm64 | [x](u) <!-- BEGIN SHA osx-arm64 -->{sha}<!-- END SHA osx-arm64 -->\\r\\n- linux\"}}"
    );
    let out = bash(&format!(
        "source '{}'; runner_version '{notes}'; echo; runner_sha '{notes}'",
        script.display()
    ));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        ["2.329.0", &sha.to_lowercase()],
        "{text}"
    );
    // No checksum published: empty, so the installer stops.
    let out = bash(&format!(
        "source '{}'; runner_sha '{{\"body\":\"nothing\"}}'",
        script.display()
    ));
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
}

#[test]
fn the_runner_template_stays_out_of_workflows_and_is_private_only() {
    assert!(
        !Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".github/workflows/nightly-drafts.yml")
            .exists()
    );
    let y = std::fs::read_to_string(runner_dir().join("nightly-drafts.yml")).unwrap();
    assert!(
        y.contains("runs-on: [self-hosted, macOS, ARM64, dji-offload-mac]")
            && y.contains("workflow_dispatch:")
            && y.contains("schedule:")
    );
    for bad in [
        "pull_request",
        "push:",
        "upload-artifact",
        "secrets.",
        "actions/checkout",
    ] {
        assert!(!y.contains(bad), "template has {bad}");
    }
    assert!(y.contains("dji-offload nightly"));
}
