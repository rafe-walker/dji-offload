//! `dji-offload find FLIGHT "<query>"`: search the shot index. Options and
//! plain words both work: `--move reveal --light golden --smooth 0.7
//! --target --top 3`, or `"smoothest backlit reveal toward the house after
//! 4pm"`.

use anyhow::{Result, bail};
use chrono::{NaiveDateTime, NaiveTime};

use super::sun::{Light, Lit};
use super::{Move, Shot};

/// How results are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// Confidence × smoothness × target (the default).
    #[default]
    Best,
    Smooth,
    Target,
    Sharp,
    Long,
    Time,
}

impl Sort {
    pub fn parse(s: &str) -> Result<Sort> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "best" | "score" => Sort::Best,
            "smooth" | "smoothest" | "smoothness" => Sort::Smooth,
            "target" | "on-target" => Sort::Target,
            "sharp" | "sharpest" | "sharpness" => Sort::Sharp,
            "long" | "longest" | "duration" | "dur" => Sort::Long,
            "time" | "start" | "chronological" => Sort::Time,
            o => bail!("unknown sort `{o}`; use best, smooth, target, sharp, long or time"),
        })
    }
}

/// What to look for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub moves: Vec<Move>,
    pub light: Vec<Light>,
    pub lit: Vec<Lit>,
    /// Minimum smoothness 0–1.
    pub smooth: Option<f64>,
    /// Shows the target in at least half the shot.
    pub target: bool,
    /// Looks at the parcel in at least half the shot.
    pub parcel: bool,
    pub min_secs: Option<f64>,
    /// Shorter than this many seconds.
    pub max_secs: Option<f64>,
    /// `slow`, `steady` and/or `fast` (see [`super::speed_word`]).
    pub speeds: Vec<&'static str>,
    pub after: Option<NaiveTime>,
    pub before: Option<NaiveTime>,
    /// Include take-off/landing (left out unless asked for).
    pub include_ground: bool,
    pub sort: Sort,
    pub top: Option<usize>,
}

/// `4pm`, `4:30pm`, `16:00`, `16` -> a time of day.
pub fn parse_clock(s: &str) -> Option<NaiveTime> {
    let s = s.trim().to_ascii_lowercase().replace([' ', '.'], "");
    let (body, pm) = if let Some(b) = s.strip_suffix("pm") {
        (b.to_string(), Some(true))
    } else if let Some(b) = s.strip_suffix("am") {
        (b.to_string(), Some(false))
    } else {
        (s.clone(), None)
    };
    let (h, m) = match body.split_once(':') {
        Some((h, m)) => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
        None => (body.parse::<u32>().ok()?, 0),
    };
    let h = match pm {
        Some(true) if (1..=11).contains(&h) => h + 12,
        Some(false) if h == 12 => 0,
        Some(_) if !(1..=12).contains(&h) => return None,
        _ => h,
    };
    NaiveTime::from_hms_opt(h, m, 0)
}

const STOP: [&str; 21] = [
    "the", "a", "an", "of", "with", "and", "or", "shot", "shots", "clip", "clips", "toward", "towards", "over", "in", "at", "show", "me", "find", "best", "some",
];

fn push_speed(f: &mut Filter, w: &'static str) {
    if !f.speeds.contains(&w) {
        f.speeds.push(w);
    }
}

/// `4`, `4s`, `4.5sec` -> 4.0 / 4.5, and whether a unit was glued on.
fn secs_word(w: &str) -> Option<(f64, bool)> {
    let num: String = w.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let rest = &w[num.len()..];
    let v = num.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    match rest {
        "" => Some((v, false)),
        _ if is_secs_unit(rest) => Some((v, true)),
        _ => None,
    }
}

fn is_secs_unit(w: &str) -> bool {
    matches!(w, "s" | "sec" | "secs" | "second" | "seconds")
}

/// `longer than 4 seconds`, `shorter than 10s`, `over 5 s`, `under 8 seconds`
/// starting at `words[i]`: (is it a minimum, seconds, words used).
fn duration_phrase(words: &[String], i: usize) -> Option<(bool, f64, usize)> {
    let min = match words[i].as_str() {
        "longer" | "over" => true,
        "shorter" | "under" => false,
        _ => return None,
    };
    let mut j = i + 1;
    if words.get(j).is_some_and(|w| w == "than") {
        j += 1;
    }
    let (v, glued) = secs_word(words.get(j)?)?;
    j += 1;
    if !glued && words.get(j).is_some_and(|w| is_secs_unit(w)) {
        j += 1;
    } else if !glued {
        // a bare number must be followed by a unit: `over 4` could mean anything
        return None;
    }
    Some((min, v, j - i))
}

/// Read a free-text query into a filter (merged into `f`). Unknown words are
/// an error, so a typo is never silently ignored.
pub fn parse_query(q: &str, f: &mut Filter) -> Result<()> {
    let words: Vec<String> = q.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()).map(|w| w.to_ascii_lowercase()).collect();
    let mut i = 0;
    let mut unknown = Vec::new();
    while i < words.len() {
        let w = words[i].as_str();
        let next = words.get(i + 1).map(String::as_str);
        if let Some((min, v, used)) = duration_phrase(&words, i) {
            if min {
                f.min_secs = Some(v);
            } else {
                f.max_secs = Some(v);
            }
            i += used;
            continue;
        }
        // two-word forms first
        if let Some(n) = next {
            let pair = format!("{w} {n}");
            match pair.as_str() {
                "golden hour" | "blue hour" | "midday harsh" => {
                    f.light.push(Light::parse(&pair).unwrap());
                    i += 2;
                    continue;
                }
                "top down" | "pull back" | "take off" => {
                    f.moves.push(Move::parse(&pair).unwrap());
                    i += 2;
                    continue;
                }
                _ => {}
            }
            if w == "after" || w == "before" {
                // `after 4pm`, `after 4 pm`
                let (txt, used) = match words.get(i + 2).map(String::as_str) {
                    Some(ap @ ("pm" | "am")) => (format!("{n}{ap}"), 3),
                    _ => (n.to_string(), 2),
                };
                let t = parse_clock(&txt).ok_or_else(|| anyhow::anyhow!("`{w} {txt}`: give a time like 4pm or 16:30"))?;
                if w == "after" {
                    f.after = Some(t);
                } else {
                    f.before = Some(t);
                }
                i += used;
                continue;
            }
        }
        match w {
            "smoothest" => {
                f.sort = Sort::Smooth;
                f.smooth = f.smooth.or(Some(0.5));
            }
            "smooth" | "steady" => f.smooth = f.smooth.or(Some(0.6)),
            "sharpest" => f.sort = Sort::Sharp,
            "longest" => f.sort = Sort::Long,
            "slow" | "slowest" | "slowly" => push_speed(f, "slow"),
            "fast" | "fastest" | "quick" | "speedy" => push_speed(f, "fast"),
            "target" | "house" | "home" | "building" | "subject" | "on-target" => f.target = true,
            "parcel" | "lot" | "property" | "land" => f.parcel = true,
            "morning" => f.before = Some(NaiveTime::from_hms_opt(12, 0, 0).unwrap()),
            "afternoon" | "evening" => f.after = Some(NaiveTime::from_hms_opt(12, 0, 0).unwrap()),
            _ if STOP.contains(&w) => {}
            _ => {
                if let Some(m) = Move::parse(w) {
                    if m.is_ground() {
                        f.include_ground = true;
                    }
                    f.moves.push(m);
                } else if let Some(l) = Lit::parse(w) {
                    f.lit.push(l);
                } else if let Some(l) = Light::parse(w) {
                    f.light.push(l);
                } else if let Some(n) = w.strip_prefix("top").and_then(|n| n.parse::<usize>().ok()) {
                    f.top = Some(n);
                } else {
                    unknown.push(w.to_string());
                }
            }
        }
        i += 1;
    }
    if !unknown.is_empty() {
        bail!(
            "did not understand {} in the query. Words that work: a move ({}), a light (golden hour, blue hour, daylight, harsh), \
             backlit/side-lit/front-lit, smooth/smoothest, slow/fast, target/house, parcel, after 4pm, before 10:30, morning, afternoon, \
             longer than 4 s, shorter than 10 s",
            unknown.iter().map(|w| format!("`{w}`")).collect::<Vec<_>>().join(", "),
            super::ALL_MOVES.iter().map(|m| m.label()).collect::<Vec<_>>().join(", ")
        );
    }
    Ok(())
}

fn time_of(s: &Shot) -> Option<NaiveTime> {
    NaiveDateTime::parse_from_str(s.start_local.as_deref()?, "%Y-%m-%d %H:%M:%S").ok().map(|t| t.time())
}

/// One condition of a filter, so an empty result can say which one emptied it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cond {
    NotGround,
    Moves,
    Light,
    Lit,
    Smooth(f64),
    Target,
    Parcel,
    MinSecs(f64),
    MaxSecs(f64),
    Speed,
    Time,
}

fn hm(t: NaiveTime) -> String {
    t.format("%H:%M").to_string()
}

impl Filter {
    fn conds(&self) -> Vec<Cond> {
        let mut v = vec![Cond::NotGround];
        if !self.moves.is_empty() {
            v.push(Cond::Moves);
        }
        if !self.light.is_empty() {
            v.push(Cond::Light);
        }
        if !self.lit.is_empty() {
            v.push(Cond::Lit);
        }
        v.extend(self.smooth.map(Cond::Smooth));
        if self.target {
            v.push(Cond::Target);
        }
        if self.parcel {
            v.push(Cond::Parcel);
        }
        v.extend(self.min_secs.map(Cond::MinSecs));
        v.extend(self.max_secs.map(Cond::MaxSecs));
        if !self.speeds.is_empty() {
            v.push(Cond::Speed);
        }
        if self.after.is_some() || self.before.is_some() {
            v.push(Cond::Time);
        }
        v
    }

    fn passes(&self, c: Cond, s: &Shot) -> bool {
        match c {
            Cond::NotGround => !s.kind.is_ground() || self.include_ground || self.moves.contains(&s.kind),
            Cond::Moves => self.moves.contains(&s.kind),
            Cond::Light => s.light.is_some_and(|l| self.light.contains(&l)),
            Cond::Lit => s.lit.is_some_and(|l| self.lit.contains(&l)),
            Cond::Smooth(m) => s.smoothness.is_some_and(|x| x >= m),
            Cond::Target => s.on_target.is_some_and(|x| x >= 0.5),
            Cond::Parcel => s.on_parcel.is_some_and(|x| x >= 0.5),
            Cond::MinSecs(m) => s.dur_s >= m,
            Cond::MaxSecs(m) => s.dur_s < m,
            Cond::Speed => self.speeds.contains(&super::speed_word(s.speed_ms)),
            Cond::Time => time_of(s).is_some_and(|t| self.after.is_none_or(|a| t >= a) && self.before.is_none_or(|b| t < b)),
        }
    }

    pub fn matches(&self, s: &Shot) -> bool {
        self.conds().into_iter().all(|c| self.passes(c, s))
    }

    /// Refuse a filter nothing could ever match (an empty time window, a
    /// minimum length over the maximum).
    pub fn check(&self) -> Result<()> {
        if let (Some(a), Some(b)) = (self.after, self.before)
            && a >= b
        {
            bail!("after {} and before {} leave no time at all: `after` must be earlier than `before`", hm(a), hm(b));
        }
        if let (Some(lo), Some(hi)) = (self.min_secs, self.max_secs)
            && lo >= hi
        {
            bail!("longer than {lo} s and shorter than {hi} s cannot both be true");
        }
        Ok(())
    }

    fn describe(&self, c: Cond) -> String {
        let list = |v: Vec<&str>| v.join(" or ");
        match c {
            Cond::NotGround => "not take-off or landing".into(),
            Cond::Moves => format!("move {}", list(self.moves.iter().map(|m| m.label()).collect())),
            Cond::Light => format!("light {}", list(self.light.iter().map(|l| l.label()).collect())),
            Cond::Lit => list(self.lit.iter().map(|l| l.label()).collect()),
            Cond::Smooth(m) => format!("smoothness {m:.2} or more"),
            Cond::Target => "shows the target".into(),
            Cond::Parcel => "looks at the parcel".into(),
            Cond::MinSecs(m) => format!("at least {m} s long"),
            Cond::MaxSecs(m) => format!("shorter than {m} s"),
            Cond::Speed => list(self.speeds.clone()),
            Cond::Time => match (self.after, self.before) {
                (Some(a), Some(b)) => format!("starts between {} and {}", hm(a), hm(b)),
                (Some(a), None) => format!("starts after {}", hm(a)),
                (None, Some(b)) => format!("starts before {}", hm(b)),
                (None, None) => "time of day".into(),
            },
        }
    }

    /// Why nothing matched: which conditions no shot meets on its own, with a
    /// hint at what the flight does have. Empty when every condition alone
    /// matches something (then it is the combination).
    pub fn explain_empty<'a>(&self, shots: impl Iterator<Item = &'a Shot>) -> String {
        let all: Vec<&Shot> = shots.collect();
        let shots = all.iter().copied();
        let mut why = Vec::new();
        for c in self.conds() {
            if c == Cond::NotGround {
                continue;
            }
            let n = shots.clone().filter(|s| self.passes(c, s)).count();
            if n > 0 {
                continue;
            }
            let hint = match c {
                Cond::Target if shots.clone().all(|s| s.on_target.is_none()) => " (this flight has no target set; pick one with `dji-offload target`)".to_string(),
                Cond::Parcel if shots.clone().all(|s| s.on_parcel.is_none()) => " (this flight has no parcel)".to_string(),
                Cond::Time => {
                    let times: Vec<NaiveTime> = shots.clone().filter_map(time_of).collect();
                    match (times.iter().min(), times.iter().max()) {
                        (Some(a), Some(b)) => format!(" (the shots start between {} and {})", hm(*a), hm(*b)),
                        _ => " (no shot has a time of day)".into(),
                    }
                }
                Cond::Moves | Cond::Light | Cond::Lit | Cond::Speed => {
                    let mut seen: Vec<&str> = shots
                        .clone()
                        .filter_map(|s| match c {
                            Cond::Moves => Some(s.kind.label()),
                            Cond::Light => s.light.map(|l| l.label()),
                            Cond::Lit => s.lit.map(|l| l.label()),
                            _ => Some(super::speed_word(s.speed_ms)),
                        })
                        .collect();
                    seen.sort();
                    seen.dedup();
                    if seen.is_empty() { " (not known for any shot)".into() } else { format!(" (this flight has: {})", seen.join(", ")) }
                }
                Cond::MinSecs(_) | Cond::MaxSecs(_) => {
                    let d: Vec<f64> = shots.clone().map(|s| s.dur_s).collect();
                    let lo = d.iter().cloned().fold(f64::INFINITY, f64::min);
                    let hi = d.iter().cloned().fold(0.0, f64::max);
                    if d.is_empty() { String::new() } else { format!(" (shots run {lo:.1} to {hi:.1} s)") }
                }
                _ => String::new(),
            };
            why.push(format!("no shot {}{hint}", self.describe(c)));
        }
        if why.is_empty() {
            let active: Vec<String> = self.conds().into_iter().filter(|c| *c != Cond::NotGround).map(|c| self.describe(c)).collect();
            if active.is_empty() {
                return "Only take-off and landing shots are left; ask for them by name.".into();
            }
            return format!("Each condition matches some shots, but no shot meets all of them together: {}. Drop one.", active.join("; "));
        }
        format!("{}.", why.join("; "))
    }

    fn key(&self, s: &Shot) -> f64 {
        match self.sort {
            Sort::Best => s.confidence * s.smoothness.unwrap_or(0.7) * (0.5 + 0.5 * s.on_target.unwrap_or(0.5)) * (s.dur_s.min(10.0) / 10.0).sqrt(),
            Sort::Smooth => s.smoothness.unwrap_or(-1.0),
            Sort::Target => s.on_target.unwrap_or(-1.0),
            Sort::Sharp => s.sharpness.unwrap_or(-1.0),
            Sort::Long => s.dur_s,
            Sort::Time => 0.0,
        }
    }

    /// The matching shots, best first (or in time order), at most `top`.
    pub fn apply<'a>(&self, shots: impl Iterator<Item = &'a Shot>) -> Vec<&'a Shot> {
        let mut v: Vec<&Shot> = shots.filter(|s| self.matches(s)).collect();
        if self.sort != Sort::Time {
            v.sort_by(|a, b| self.key(b).total_cmp(&self.key(a)).then(a.id.cmp(&b.id)));
        }
        if let Some(n) = self.top {
            v.truncate(n);
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn shot(id: &str, kind: Move, smooth: f64, light: Light, lit: Lit, target: f64, time: &str, dur: f64) -> Shot {
        Shot {
            id: id.into(),
            clip: "c.MP4".into(),
            no: id[..4].into(),
            start_s: 0.0,
            end_s: dur,
            dur_s: dur,
            start_local: Some(format!("2026-11-28 {time}")),
            kind,
            confidence: 0.9,
            height_m: Some(40.0),
            climb_m: Some(0.0),
            speed_ms: 3.0,
            max_speed_ms: 4.0,
            pitch_start: Some(-30.0),
            pitch_end: Some(-10.0),
            cam_heading: Some(200.0),
            turn_deg: Some(0.0),
            smoothness: Some(smooth),
            jitter_dps: Some(1.0),
            sun_elevation: Some(5.0),
            sun_azimuth: Some(240.0),
            light: Some(light),
            lit: Some(lit),
            on_target: Some(target),
            on_parcel: Some(target),
            sharpness: Some(300.0),
            orbit: None,
            sun_in_frame: None,
            wins: Vec::new(),
        }
    }

    fn shots() -> Vec<Shot> {
        vec![
            shot("0001-01", Move::Takeoff, 0.9, Light::Daylight, Lit::SideLit, 0.0, "15:00:00", 6.0),
            shot("0001-02", Move::Reveal, 0.8, Light::GoldenHour, Lit::Backlit, 0.9, "16:41:00", 12.0),
            shot("0001-03", Move::Reveal, 0.95, Light::GoldenHour, Lit::Backlit, 0.7, "16:43:00", 9.0),
            shot("0002-01", Move::Reveal, 0.6, Light::Daylight, Lit::Backlit, 0.9, "15:10:00", 8.0),
            shot("0002-02", Move::Orbit, 0.9, Light::GoldenHour, Lit::SideLit, 1.0, "16:50:00", 20.0),
            shot("0002-03", Move::Transit, 0.99, Light::GoldenHour, Lit::FrontLit, 0.1, "16:55:00", 15.0),
        ]
    }

    fn ids(v: &[&Shot]) -> Vec<String> {
        v.iter().map(|s| s.id.clone()).collect()
    }

    #[test]
    fn options_filter_and_sort() {
        let all = shots();
        let f = Filter { moves: vec![Move::Reveal], light: vec![Light::GoldenHour], smooth: Some(0.7), target: true, ..Default::default() };
        assert_eq!(ids(&f.apply(all.iter())), vec!["0001-03", "0001-02"]);
        let f = Filter { moves: vec![Move::Reveal], sort: Sort::Target, ..Default::default() };
        assert_eq!(ids(&f.apply(all.iter())), vec!["0001-02", "0002-01", "0001-03"]);
        let f = Filter { sort: Sort::Time, top: Some(2), ..Default::default() };
        // take-off left out unless asked for
        assert_eq!(ids(&f.apply(all.iter())), vec!["0001-02", "0001-03"]);
        let f = Filter { moves: vec![Move::Takeoff], ..Default::default() };
        assert_eq!(ids(&f.apply(all.iter())), vec!["0001-01"]);
        let f = Filter { min_secs: Some(15.0), sort: Sort::Long, ..Default::default() };
        assert_eq!(ids(&f.apply(all.iter())), vec!["0002-02", "0002-03"]);
    }

    #[test]
    fn plain_words_become_filters() {
        let mut f = Filter::default();
        parse_query("the smoothest backlit reveal toward the house, after 4 pm", &mut f).unwrap();
        assert_eq!(f.moves, vec![Move::Reveal]);
        assert_eq!(f.lit, vec![Lit::Backlit]);
        assert!(f.target);
        assert_eq!(f.sort, Sort::Smooth);
        assert_eq!(f.after, NaiveTime::from_hms_opt(16, 0, 0));
        assert_eq!(ids(&f.apply(shots().iter())), vec!["0001-03", "0001-02"]);

        let mut f = Filter::default();
        parse_query("golden hour orbit top1", &mut f).unwrap();
        assert_eq!((f.light.clone(), f.moves.clone(), f.top), (vec![Light::GoldenHour], vec![Move::Orbit], Some(1)));
        let mut f = Filter::default();
        parse_query("top down before 10:30am", &mut f).unwrap();
        assert_eq!(f.moves, vec![Move::TopDown]);
        assert_eq!(f.before, NaiveTime::from_hms_opt(10, 30, 0));
        let mut f = Filter::default();
        assert!(parse_query("reveal with zoomies", &mut f).unwrap_err().to_string().contains("`zoomies`"));
        assert!(parse_query("after teatime", &mut Filter::default()).is_err());
    }

    #[test]
    fn speed_and_length_words() {
        let mut f = Filter::default();
        parse_query("smooth slow reveal or orbit, backlit, longer than 4 seconds", &mut f).unwrap();
        assert_eq!(f.speeds, vec!["slow"]);
        assert_eq!(f.moves, vec![Move::Reveal, Move::Orbit]);
        assert_eq!(f.min_secs, Some(4.0));
        let mut f = Filter::default();
        parse_query("fast transit shorter than 10s", &mut f).unwrap();
        assert_eq!((f.speeds.clone(), f.max_secs), (vec!["fast"], Some(10.0)));
        let mut f = Filter::default();
        parse_query("orbit over 5 s", &mut f).unwrap();
        assert_eq!(f.min_secs, Some(5.0));
        // `over` is still a filler word when no length follows
        let mut f = Filter::default();
        parse_query("reveal over the house", &mut f).unwrap();
        assert!(f.target && f.min_secs.is_none());
        assert!(parse_query("longer than lunch", &mut Filter::default()).is_err());
        // every test shot moves at 3 m/s: "steady", so slow matches nothing and fast nothing
        let all = shots();
        let f = Filter { speeds: vec!["steady"], max_secs: Some(10.0), ..Default::default() };
        assert_eq!(ids(&f.apply(all.iter())), vec!["0001-03", "0002-01"]);
    }

    #[test]
    fn impossible_filters_are_refused_and_empty_results_say_why() {
        let mut f = Filter::default();
        parse_query("after 15:45 before 3:40pm", &mut f).unwrap();
        assert!(f.check().unwrap_err().to_string().contains("earlier than"));
        let f = Filter { min_secs: Some(10.0), max_secs: Some(5.0), ..Default::default() };
        assert!(f.check().is_err());
        assert!(Filter::default().check().is_ok());

        let all = shots();
        let mut f = Filter::default();
        parse_query("smoothest backlit reveal toward the house after 5pm", &mut f).unwrap();
        assert!(f.apply(all.iter()).is_empty());
        let why = f.explain_empty(all.iter());
        assert!(why.contains("starts after 17:00") && why.contains("between 15:00 and 16:55"), "{why}");
        assert!(!why.contains("reveal"), "reveals exist, so the move is not blamed: {why}");

        let f = Filter { speeds: vec!["slow"], ..Default::default() };
        let why = f.explain_empty(all.iter());
        assert!(why.contains("no shot slow") && why.contains("steady"), "{why}");

        let mut no_target = shots();
        for s in &mut no_target {
            s.on_target = None;
        }
        let f = Filter { target: true, ..Default::default() };
        assert!(f.explain_empty(no_target.iter()).contains("no target set"));

        let f = Filter { moves: vec![Move::Orbit], lit: vec![Lit::Backlit], ..Default::default() };
        assert!(f.apply(all.iter()).is_empty());
        assert!(f.explain_empty(all.iter()).contains("all of them together"));
    }

    #[test]
    fn clock_and_sort_parsing() {
        assert_eq!(parse_clock("4pm"), NaiveTime::from_hms_opt(16, 0, 0));
        assert_eq!(parse_clock("4:30 PM"), NaiveTime::from_hms_opt(16, 30, 0));
        assert_eq!(parse_clock("12am"), NaiveTime::from_hms_opt(0, 0, 0));
        assert_eq!(parse_clock("12pm"), NaiveTime::from_hms_opt(12, 0, 0));
        assert_eq!(parse_clock("16:05"), NaiveTime::from_hms_opt(16, 5, 0));
        assert_eq!(parse_clock("13pm"), None);
        assert_eq!(parse_clock("x"), None);
        assert_eq!(Sort::parse("sharpest").unwrap(), Sort::Sharp);
        assert!(Sort::parse("random").is_err());
    }
}
