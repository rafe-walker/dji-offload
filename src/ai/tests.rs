//! No real network: a std TcpListener plays the API.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::budget::{self, Usage};
use super::client::{Block, Client, Req};
use super::cmd::{self, PickJob};
use super::pick::{self, PicksFile};
use crate::config::Config;
use crate::shots::sun::{Light, Lit};
use crate::shots::{ClipShots, Move, OrbitFit, Shot, ShotIndex};

const KEY: &str = "sk-ant-api03-TESTKEYTESTKEYTESTKEY0123456789";

// ---------- mock server ----------

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    method: String,
    key: String,
    body: String,
}

type Script = Vec<(u16, Vec<(&'static str, &'static str)>, String)>;

/// Answers each request with the next scripted `(status, headers, body)`.
fn mock(script: Script) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for (status, headers, reply) in script {
            let Ok((mut c, _)) = l.accept() else { return };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            let mut head_end = 0;
            let mut want = 0;
            loop {
                if head_end > 0 && buf.len() >= head_end + want {
                    break;
                }
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if head_end == 0
                    && let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    head_end = i + 4;
                    let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                    want = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0);
                }
            }
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut first = head.lines().next().unwrap_or("").split(' ');
            let method = first.next().unwrap_or("").to_string();
            let path = first.next().unwrap_or("").to_string();
            let key = head
                .lines()
                .find(|l| l.to_lowercase().starts_with("x-api-key:"))
                .map(|l| l.split_once(':').unwrap().1.trim().to_string())
                .unwrap_or_default();
            let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
            log.lock().unwrap().push(Seen {
                path,
                method,
                key,
                body,
            });
            let mut out = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                reply.len()
            );
            for (k, v) in headers {
                out += &format!("{k}: {v}\r\n");
            }
            out += "\r\n";
            out += &reply;
            let _ = c.write_all(out.as_bytes());
        }
    });
    (base, seen)
}

fn client(base: &str) -> Client {
    let mut c = Client::with_base(KEY, base);
    c.backoff_ms = 1;
    c
}

fn message(input: Value, usage: Value) -> String {
    json!({"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-5-5", "stop_reason": "tool_use",
        "content": [{"type": "text", "text": "ok"}, {"type": "tool_use", "id": "tu_1", "name": "submit_picks", "input": input}], "usage": usage})
    .to_string()
}

fn usage(i: u64, o: u64) -> Value {
    json!({"input_tokens": i, "output_tokens": o, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0})
}

// ---------- synthetic data ----------

#[allow(clippy::too_many_arguments)]
fn shot(
    clip: &str,
    no: usize,
    start: f64,
    dur: f64,
    kind: Move,
    conf: f64,
    light: Light,
    target: Option<f64>,
) -> Shot {
    let id = format!("{}-{no:02}", clip.split('_').nth(2).unwrap());
    Shot {
        id,
        clip: clip.into(),
        no: format!("{no:02}"),
        start_s: start,
        end_s: start + dur,
        dur_s: dur,
        start_local: Some("2026-11-28 16:00:00".into()),
        kind,
        confidence: conf,
        height_m: Some(40.0),
        climb_m: Some(0.0),
        speed_ms: 3.0,
        max_speed_ms: 5.0,
        pitch_start: Some(-20.0),
        pitch_end: Some(-20.0),
        cam_heading: Some(90.0),
        turn_deg: Some(0.0),
        smoothness: Some(0.8),
        jitter_dps: Some(1.0),
        sun_elevation: Some(20.0),
        sun_azimuth: Some(250.0),
        light: Some(light),
        lit: Some(Lit::SideLit),
        on_target: target,
        on_parcel: target,
        sharpness: Some(100.0),
        orbit: (kind == Move::Orbit).then_some(OrbitFit {
            lat: 31.91,
            lon: -110.01,
            radius_m: 30.0,
            arc_deg: 300.0,
            aim_off_deg: Some(2.0),
        }),
        sun_in_frame: None,
    }
}

const CLIP1: &str = "DJI_20261128154130_0001_D.MP4";
const CLIP2: &str = "DJI_20261128155000_0002_D.MP4";

fn index() -> ShotIndex {
    let c1 = vec![
        shot(
            CLIP1,
            1,
            0.0,
            6.0,
            Move::Takeoff,
            0.9,
            Light::GoldenHour,
            Some(0.0),
        ),
        shot(
            CLIP1,
            2,
            6.0,
            20.0,
            Move::Orbit,
            0.9,
            Light::GoldenHour,
            Some(0.9),
        ),
        shot(
            CLIP1,
            3,
            26.0,
            12.0,
            Move::Reveal,
            0.8,
            Light::GoldenHour,
            Some(0.8),
        ),
        shot(
            CLIP1,
            4,
            38.0,
            10.0,
            Move::Transit,
            0.9,
            Light::GoldenHour,
            Some(0.0),
        ),
        shot(
            CLIP1,
            5,
            48.0,
            8.0,
            Move::Orbit,
            0.9,
            Light::GoldenHour,
            Some(0.9),
        ),
    ];
    let c2 = vec![
        shot(
            CLIP2,
            1,
            0.0,
            15.0,
            Move::TopDown,
            0.7,
            Light::MiddayHarsh,
            Some(0.5),
        ),
        shot(
            CLIP2,
            2,
            15.0,
            12.0,
            Move::PullBack,
            0.8,
            Light::Daylight,
            Some(0.6),
        ),
        shot(
            CLIP2,
            3,
            27.0,
            5.0,
            Move::Landing,
            0.9,
            Light::Daylight,
            None,
        ),
    ];
    let clip = |name: &str, secs: f64, shots: Vec<Shot>| ClipShots {
        clip: name.into(),
        no: name.split('_').nth(2).unwrap().into(),
        secs,
        size: 1,
        has_gps: true,
        from_log: true,
        shots,
    };
    ShotIndex {
        schema: "dji-offload-shots".into(),
        version: 1,
        flight: "Flight-1_1541".into(),
        generated: "2026-11-28 16:30:00".into(),
        utc_offset_min: -420,
        target: Some("parcel centre".into()),
        sharpness_from: "ffmpeg".into(),
        clips: vec![clip(CLIP1, 56.0, c1), clip(CLIP2, 32.0, c2)],
    }
}

/// A flight folder whose NAME carries things that must never be sent.
fn flight_dir(root: &Path) -> std::path::PathBuf {
    let d = root.join("Flight-1_100 Example Rd 999-12-345A");
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn fake_sheets(d: &Path) -> Vec<(String, std::path::PathBuf)> {
    let mut v = Vec::new();
    for (i, name) in ["flight.see.jpg", "DJI_20261128154130_0001_D.see.jpg"]
        .iter()
        .enumerate()
    {
        let p = d.join(name);
        // bigger than the 1.5 MP cap for the second one, to check the downscale
        let (w, h) = if i == 0 { (1600, 500) } else { (1600, 1100) };
        image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, 90])
        })
        .save(&p)
        .unwrap();
        v.push((format!("sheet {i}:"), p));
    }
    v
}

fn good_answer() -> Value {
    json!({
        "picks": [
            {"shot": "0001-02", "in": 8.0, "out": 15.0, "role": "orbit", "reason": "clean orbit in golden light"},
            {"shot": "0001-03", "in": 25.0, "out": 30.0, "role": "reveal", "reason": "reveal, in starts before the shot so it is clamped"},
            {"shot": "9999-01", "in": 1.0, "out": 5.0, "role": "hero", "reason": "does not exist"},
            {"shot": "0002-02", "in": 17.0, "out": 17.4, "role": "closer", "reason": "too short"},
            {"shot": "0002-01", "in": 2.0, "out": 8.0, "role": "weird", "reason": "bad role becomes detail"}
        ],
        "stills": [{"clip": "DJI_20261128154130_0001_D", "t": 12.5, "reason": "orbit apex"}, {"clip": "nope", "t": 1.0, "reason": "x"}, {"clip": "DJI_20261128155000_0002_D", "t": 99.0, "reason": "outside"}],
        "captions": {"gbp_post": "A slow orbit over a Cochise County property at golden hour.", "youtube_title": "Golden hour orbit, Cochise County",
            "youtube_description": "Shot with a DJI Mavic.", "x": "Golden hour, Cochise County.", "bluesky": "", "alt_text": "Aerial view of a property at sunset."}
    })
}

fn job<'a>(
    flight: &'a Path,
    idx: &'a ShotIndex,
    cfg: &'a Config,
    home: &'a Path,
    sheets: Vec<(String, std::path::PathBuf)>,
) -> PickJob<'a> {
    PickJob {
        flight,
        idx,
        sheets,
        cfg,
        home,
        taste: Some("I like slow orbits. Never use harsh midday.".into()),
    }
}

// ---------- tests ----------

#[test]
fn success_parses_structured_output_and_logs_usage() {
    let (base, seen) = mock(vec![(
        200,
        vec![],
        message(good_answer(), usage(20_000, 1_500)),
    )]);
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let flight = flight_dir(root.path());
    let idx = index();
    let cfg = Config::default();
    let out = Arc::new(Mutex::new(String::new()));
    let o2 = out.clone();
    let say = move |l: &str| {
        o2.lock().unwrap().push_str(l);
        o2.lock().unwrap().push('\n');
    };
    let sheets = fake_sheets(root.path());
    let j = job(&flight, &idx, &cfg, home.path(), sheets);
    let (path, f) = cmd::pick_ai(&j, &client(&base), "claude-sonnet-5-5", false, false, &say)
        .unwrap()
        .unwrap();

    // picks.json, exactly the contract
    assert!(path.ends_with(".dji-offload/picks.json"));
    let on_disk: PicksFile = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(on_disk, f);
    let raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        (raw["version"].as_u64(), raw["source"].as_str()),
        (Some(1), Some("ai:claude-sonnet-5-5"))
    );
    assert!(
        raw["picks"][0].get("in").is_some()
            && raw["picks"][0].get("out").is_some()
            && raw["captions"].get("gbp_post").is_some()
    );
    assert_eq!(
        f.picks.len(),
        3,
        "unknown shot and too-short pick dropped: {:?}",
        f.picks
    );
    assert_eq!(f.picks[0].clip, "DJI_20261128154130_0001_D");
    assert_eq!(
        (f.picks[1].tin, f.picks[1].out),
        (26.0, 30.0),
        "clamped into the shot"
    );
    assert_eq!(f.picks[2].role, "detail");
    assert_eq!(f.stills.len(), 1);
    assert_eq!(
        f.captions.youtube_description, "",
        "caption naming the drone is dropped"
    );
    assert!(f.captions.gbp_post.contains("Cochise"));
    let o = out.lock().unwrap().clone();
    assert!(
        o.contains("unknown shot 9999-01") && o.contains("named the drone"),
        "{o}"
    );

    // the request: image blocks, cached system prompt, forced tool, key header
    let s = seen.lock().unwrap();
    assert_eq!(
        (s[0].method.as_str(), s[0].path.as_str(), s[0].key.as_str()),
        ("POST", "/v1/messages", KEY)
    );
    let req: Value = serde_json::from_str(&s[0].body).unwrap();
    assert_eq!(req["model"], "claude-sonnet-5-5");
    assert_eq!(req["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(req["tool_choice"]["name"], "submit_picks");
    assert_eq!(req["tools"][0]["input_schema"]["required"][0], "picks");
    let content = req["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content.iter().filter(|b| b["type"] == "image").count(), 2);
    assert_eq!(content[1]["source"]["media_type"], "image/jpeg");
    let text = req["messages"][0]["content"].to_string();
    assert!(text.contains("slow orbits") && text.contains("0001-02 | DJI_20261128154130_0001_D"));

    // privacy: none of these are in anything sent
    for bad in [
        "31.91",
        "-110.01",
        "999-12-345A",
        "100 Example Rd",
        "Example",
        "Flight-1_",
    ] {
        assert!(!s[0].body.contains(bad), "{bad} was sent");
    }

    // usage logged and priced: 20000 in + 1500 out on sonnet
    let (spent, n) = budget::month_spend(home.path(), &budget::month_now());
    assert_eq!(n, 1);
    assert!(
        (spent - (20_000.0 * 2.0 + 1_500.0 * 10.0) / 1e6).abs() < 1e-6,
        "{spent}"
    );

    // the key is in no output, file or log
    let mut all = o;
    all += &std::fs::read_to_string(budget::csv_path(home.path())).unwrap();
    all += &std::fs::read_to_string(&path).unwrap();
    assert!(!all.contains(KEY) && !all.contains("sk-ant"));
}

#[test]
fn big_sheets_are_scaled_down() {
    let root = tempfile::tempdir().unwrap();
    let sheets = fake_sheets(root.path());
    let Block::Image { w, h, jpeg } = super::client::prepare_image(&sheets[1].1).unwrap() else {
        panic!()
    };
    assert!(
        (w as f64 * h as f64) <= 1_500_000.0 * 1.01 && w.max(h) <= 1568,
        "{w}x{h}"
    );
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    let Block::Image { w, h, .. } = super::client::prepare_image(&sheets[0].1).unwrap() else {
        panic!()
    };
    assert_eq!((w, h), (1568, 490), "a long edge over 1568 is shrunk too");
}

#[test]
fn rate_limit_is_retried() {
    let limited =
        json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}})
            .to_string();
    let (base, seen) = mock(vec![
        (429, vec![("retry-after", "0")], limited.clone()),
        (529, vec![], limited),
        (200, vec![], message(good_answer(), usage(10, 10))),
    ]);
    let c = client(&base);
    let r = Req {
        model: "claude-haiku-5-5".into(),
        max_tokens: 10,
        system: "s".into(),
        blocks: vec![Block::Text("hi".into())],
        tool: None,
    };
    let reply = c.send(&r).unwrap();
    assert_eq!(reply.usage.input, 10);
    assert!(reply.json.is_some());
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn gives_up_after_the_last_retry_with_a_plain_message() {
    let limited = json!({"error": {"message": "slow down"}}).to_string();
    let (base, seen) = mock(vec![(429, vec![], limited.clone()), (429, vec![], limited)]);
    let mut c = client(&base);
    c.max_attempts = 2;
    let r = Req {
        model: "m".into(),
        max_tokens: 10,
        system: "s".into(),
        blocks: vec![],
        tool: None,
    };
    let e = c.send(&r).unwrap_err().to_string();
    assert!(e.contains("rate limited"), "{e}");
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn rejected_key_and_used_up_credits_are_explained() {
    let body = json!({"type": "error", "error": {"type": "authentication_error", "message": format!("invalid x-api-key {KEY}")}}).to_string();
    let (base, _) = mock(vec![(401, vec![], body)]);
    let r = Req {
        model: "m".into(),
        max_tokens: 10,
        system: "s".into(),
        blocks: vec![],
        tool: None,
    };
    let e = client(&base).send(&r).unwrap_err().to_string();
    assert!(e.contains("API key rejected"), "{e}");
    assert!(!e.contains(KEY));

    let body = json!({"type": "error", "error": {"type": "invalid_request_error", "message": "Your credit balance is too low to access the Anthropic API."}}).to_string();
    let (base, seen) = mock(vec![(400, vec![], body)]);
    let e = client(&base).send(&r).unwrap_err().to_string();
    assert!(e.contains("monthly API credits used up"), "{e}");
    assert_eq!(seen.lock().unwrap().len(), 1, "a 400 is not retried");

    // the key is hidden even if an error message echoes it
    let echoed = json!({"error": {"message": format!("bad {KEY}")}}).to_string();
    assert!(!super::client::explain(403, &echoed, KEY).contains(KEY));
    assert!(!format!("{:?}", client("http://x")).contains(KEY));
}

#[test]
fn budget_refuses_before_any_request() {
    let (base, seen) = mock(vec![]);
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    // already spent $149.99 this month
    budget::log(
        home.path(),
        "claude-opus-5-5",
        "pick",
        &Usage {
            input: 37_497_500,
            output: 0,
            ..Default::default()
        },
        false,
    )
    .unwrap();
    let flight = flight_dir(root.path());
    let idx = index();
    let cfg = Config::default();
    let j = job(&flight, &idx, &cfg, home.path(), fake_sheets(root.path()));
    let e = cmd::pick_ai(
        &j,
        &client(&base),
        "claude-sonnet-5-5",
        false,
        false,
        &|_| {},
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("budget") && e.contains("not sent"), "{e}");
    assert!(seen.lock().unwrap().is_empty());
    assert!(!pick::picks_path(&flight).exists());

    // a tiny per-run limit refuses too
    let home2 = tempfile::tempdir().unwrap();
    let cfg2 = Config {
        ai_per_run_budget: 0.001,
        ..Config::default()
    };
    let j = job(&flight, &idx, &cfg2, home2.path(), fake_sheets(root.path()));
    let e = cmd::pick_ai(
        &j,
        &client(&base),
        "claude-sonnet-5-5",
        false,
        false,
        &|_| {},
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("per-run"), "{e}");
}

#[test]
fn dry_run_prints_size_and_cost_and_sends_nothing() {
    let (base, seen) = mock(vec![]);
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let flight = flight_dir(root.path());
    let idx = index();
    let cfg = Config::default();
    let out = Arc::new(Mutex::new(String::new()));
    let o2 = out.clone();
    let j = job(&flight, &idx, &cfg, home.path(), fake_sheets(root.path()));
    let r = cmd::pick_ai(
        &j,
        &client(&base),
        "claude-haiku-5-5",
        true,
        false,
        &move |l| o2.lock().unwrap().push_str(l),
    )
    .unwrap();
    assert!(r.is_none());
    let o = out.lock().unwrap().clone();
    assert!(
        o.contains("2 pictures")
            && o.contains("input tokens")
            && o.contains("estimated $")
            && o.contains("nothing was sent"),
        "{o}"
    );
    assert!(seen.lock().unwrap().is_empty());
    assert!(!budget::csv_path(home.path()).exists());
}

#[test]
fn a_bad_answer_is_an_error_not_a_file() {
    let (base, _) = mock(vec![(
        200,
        vec![],
        message(
            json!({"picks": [{"shot": "9999-01", "in": 1, "out": 5, "role": "hero", "reason": ""}], "stills": [], "captions": {}}),
            usage(10, 10),
        ),
    )]);
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let flight = flight_dir(root.path());
    let idx = index();
    let cfg = Config::default();
    let j = job(&flight, &idx, &cfg, home.path(), fake_sheets(root.path()));
    let e = cmd::pick_ai(
        &j,
        &client(&base),
        "claude-haiku-5-5",
        false,
        false,
        &|_| {},
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("no usable picks"), "{e}");
    assert!(!pick::picks_path(&flight).exists());
    // the call was still billed and logged
    assert_eq!(budget::month_spend(home.path(), &budget::month_now()).1, 1);
}

#[test]
fn batch_submit_status_collect() {
    let created = json!({"id": "msgbatch_01ABC", "type": "message_batch", "processing_status": "in_progress", "request_counts": {"processing": 1, "succeeded": 0, "errored": 0, "canceled": 0, "expired": 0}}).to_string();
    let working = created.clone();
    let ended = json!({"id": "msgbatch_01ABC", "processing_status": "ended", "request_counts": {"processing": 0, "succeeded": 1, "errored": 0, "canceled": 0, "expired": 0}}).to_string();
    let line = json!({"custom_id": "pick", "result": {"type": "succeeded", "message": serde_json::from_str::<Value>(&message(good_answer(), usage(20_000, 1_500))).unwrap()}}).to_string();
    let (base, seen) = mock(vec![
        (200, vec![], created),
        (200, vec![], working),
        (200, vec![], working_clone(&ended)),
        (200, vec![], ended.clone()),
        (200, vec![], line),
    ]);
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let flight = flight_dir(root.path());
    let idx = index();
    let cfg = Config::default();
    let c = client(&base);
    let j = job(&flight, &idx, &cfg, home.path(), fake_sheets(root.path()));
    assert!(
        cmd::pick_ai(&j, &c, "claude-sonnet-5-5", false, true, &|_| {})
            .unwrap()
            .is_none()
    );
    let pending = std::fs::read_to_string(flight.join(".dji-offload/ai-batch.json")).unwrap();
    assert!(pending.contains("msgbatch_01ABC") && !pending.contains(KEY));
    let out = Arc::new(Mutex::new(String::new()));
    let o2 = out.clone();
    cmd::batch_status(&flight, &c, &move |l| o2.lock().unwrap().push_str(l)).unwrap();
    assert!(out.lock().unwrap().contains("in_progress"));
    // second status poll consumed `ended`; collect polls status again, then results
    cmd::batch_status(&flight, &c, &|_| {}).unwrap();
    assert!(cmd::batch_collect(&flight, &idx, home.path(), &c, &|_| {}).unwrap());
    let f: PicksFile =
        serde_json::from_slice(&std::fs::read(pick::picks_path(&flight)).unwrap()).unwrap();
    assert_eq!(f.source, "ai:claude-sonnet-5-5");
    assert_eq!(f.picks.len(), 3);
    assert!(!flight.join(".dji-offload/ai-batch.json").exists());
    // batch price: half of 20000 in + 1500 out on sonnet
    let (spent, _) = budget::month_spend(home.path(), &budget::month_now());
    assert!(
        (spent - (20_000.0 * 2.0 + 1_500.0 * 10.0) / 2e6).abs() < 1e-6,
        "{spent}"
    );
    let s = seen.lock().unwrap();
    assert_eq!(s[0].path, "/v1/messages/batches");
    let b: Value = serde_json::from_str(&s[0].body).unwrap();
    assert_eq!(b["requests"][0]["custom_id"], "pick");
    assert_eq!(
        b["requests"][0]["params"]["tool_choice"]["name"],
        "submit_picks"
    );
    assert_eq!(s[4].path, "/v1/messages/batches/msgbatch_01ABC/results");
    assert!(s.iter().all(|x| x.key == KEY));
}

fn working_clone(s: &str) -> String {
    s.to_string()
}

#[test]
fn ask_returns_text() {
    let reply = json!({"id": "m", "type": "message", "role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": "Frame 7 is soft."}], "usage": usage(3000, 40)}).to_string();
    let (base, seen) = mock(vec![(200, vec![], reply)]);
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let cfg = Config::default();
    let a = cmd::ask(
        &cfg,
        home.path(),
        &client(&base),
        "claude-haiku-5-5",
        &fake_sheets(root.path()),
        "Which frame is soft?",
        &|_| {},
    )
    .unwrap();
    assert_eq!(a, "Frame 7 is soft.");
    let b: Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
    assert!(b.get("tools").is_none());
    assert!(
        b["messages"][0]["content"]
            .to_string()
            .contains("Which frame is soft?")
    );
    assert!(
        std::fs::read_to_string(budget::csv_path(home.path()))
            .unwrap()
            .contains(",ask,")
    );
}

// ---------- heuristic ----------

#[test]
fn heuristic_penalises_shots_that_face_the_sun() {
    let mut idx = index();
    let clean = idx
        .shots()
        .filter(|s| {
            s.kind != Move::Takeoff
                && s.kind != Move::Landing
                && s.kind != Move::Transit
                && s.dur_s >= 3.0
        })
        .map(|s| s.id.clone())
        .collect::<Vec<_>>();
    assert!(clean.len() >= 2);
    let best = pick::heuristic(&idx, "f", 1).picks[0].shot.clone();
    // the best shot now stares into the sun: something else wins, and the score drops
    let before = idx
        .shots()
        .find(|s| s.id == best)
        .map(|s| pick::score(s, 100.0))
        .unwrap();
    for c in idx.clips.iter_mut() {
        for s in c.shots.iter_mut().filter(|s| s.id == best) {
            s.sun_in_frame = Some(1.0);
        }
    }
    let after = idx
        .shots()
        .find(|s| s.id == best)
        .map(|s| pick::score(s, 100.0))
        .unwrap();
    assert!(after < before * 0.3, "{before} -> {after}");
    let now = pick::heuristic(&idx, "f", 1).picks[0].shot.clone();
    assert_ne!(now, best);
}

#[test]
fn heuristic_avoids_ground_and_transit_and_prefers_good_light() {
    let idx = index();
    let f = pick::heuristic(&idx, "Flight-1_1541", 6);
    assert_eq!(f.source, "heuristic");
    assert_eq!(f.version, 1);
    let ids: Vec<&str> = f.picks.iter().map(|p| p.shot.as_str()).collect();
    for banned in ["0001-01", "0001-04", "0002-03"] {
        assert!(!ids.contains(&banned), "{banned} in {ids:?}");
    }
    assert!(ids.contains(&"0001-02"), "{ids:?}");
    // golden-hour reveal beats the harsh midday top-down when only 2 are wanted
    let two = pick::heuristic(&idx, "f", 2);
    assert!(
        two.picks.iter().all(|p| p.shot != "0002-01"),
        "{:?}",
        two.picks
    );
    // exactly one hero when 3+ picks, roles in play order, windows inside the shot
    assert_eq!(f.picks.iter().filter(|p| p.role == "hero").count(), 1);
    let order: Vec<usize> = f
        .picks
        .iter()
        .map(|p| pick::ROLES.iter().position(|r| *r == p.role).unwrap())
        .collect();
    assert!(order.windows(2).all(|w| w[0] <= w[1]), "{order:?}");
    for p in &f.picks {
        let s = idx.shots().find(|s| s.id == p.shot).unwrap();
        assert!(
            p.tin >= s.start_s - 0.05 && p.out <= s.end_s + 0.05 && p.out > p.tin,
            "{p:?}"
        );
        assert!(p.out - p.tin <= 6.1);
    }
    assert!(!f.stills.is_empty() && f.stills.len() <= 4);
    assert!(
        f.stills
            .iter()
            .all(|s| s.clip.starts_with("DJI_") && !s.clip.ends_with(".MP4"))
    );
    assert!(f.captions.gbp_post.is_empty());
}

#[test]
fn heuristic_gives_variety_of_moves() {
    // five orbits and one reveal, all about equally good: the reveal still makes a short list
    let mut idx = index();
    for c in &mut idx.clips {
        c.shots.clear();
    }
    for i in 1..=5 {
        idx.clips[0].shots.push(shot(
            CLIP1,
            i,
            i as f64 * 10.0,
            8.0,
            Move::Orbit,
            0.9,
            Light::GoldenHour,
            Some(0.9),
        ));
    }
    idx.clips[0].shots.push(shot(
        CLIP1,
        6,
        80.0,
        8.0,
        Move::Reveal,
        0.8,
        Light::GoldenHour,
        Some(0.9),
    ));
    let f = pick::heuristic(&idx, "f", 3);
    assert!(f.picks.iter().any(|p| p.shot == "0001-06"), "{:?}", f.picks);
    assert!(f.picks.iter().filter(|p| p.role == "orbit").count() <= 2);
    // an empty index gives an empty, valid file
    idx.clips.clear();
    let e = pick::heuristic(&idx, "f", 6);
    assert!(e.picks.is_empty() && e.stills.is_empty());
}

#[test]
fn shot_text_has_no_coordinates_or_names() {
    let t = pick::shot_text(&index());
    assert!(
        t.contains("0001-02")
            && t.contains("orbit")
            && t.contains("golden hour")
            && t.contains("90%")
    );
    assert!(!t.contains("31.9") && !t.contains("110.0") && !t.to_lowercase().contains("parcel"));
}

#[test]
fn settings_and_status() {
    let mut c = Config::default();
    assert_eq!(
        (c.ai.as_str(), c.ai_monthly_budget, c.ai_per_run_budget),
        ("auto", 150.0, 2.0)
    );
    assert!(!super::enabled(&c, false) && super::enabled(&c, true));
    c.set_for_test();
    assert_eq!(super::resolve_model(&c, "fast"), "claude-haiku-5-5");
    assert_eq!(super::resolve_model(&c, "opus"), "claude-opus-5-5");
    assert_eq!(super::resolve_model(&c, "claude-x-1"), "claude-x-1");
    let home = tempfile::tempdir().unwrap();
    budget::log(
        home.path(),
        "claude-sonnet-5-5",
        "pick",
        &Usage {
            input: 250_000,
            ..Default::default()
        },
        false,
    )
    .unwrap();
    let s = cmd::status_text(&c, home.path());
    assert!(
        s.contains("$0.50 of $150.00")
            && s.contains("claude-haiku-5-5")
            && s.contains("claude-sonnet-5-5")
            && s.contains("$2.00"),
        "{s}"
    );
    assert!(!s.contains("sk-ant"));
}

impl Config {
    /// Exercise the `ai` settings without touching the real config file.
    fn set_for_test(&mut self) {
        assert!(super::normalise_model_setting("haiku").is_ok());
        assert!(super::normalise_model_setting("gpt-4").is_err());
        assert!(super::normalise_model_setting("claude-sonnet-5-5; rm").is_err());
    }
}

#[test]
fn per_flight_cost_estimate_for_a_six_clip_flight() {
    // 6 clips, ~8 shots each, one overview + six sheets of about 1600 x 950
    let mut idx = index();
    idx.clips.clear();
    for n in 1..=6 {
        let name = format!("DJI_20261128154130_{n:04}_D.MP4");
        let shots = (1..=8)
            .map(|i| {
                shot(
                    &name,
                    i,
                    i as f64 * 8.0,
                    8.0,
                    Move::Orbit,
                    0.9,
                    Light::Daylight,
                    Some(0.5),
                )
            })
            .collect();
        idx.clips.push(ClipShots {
            clip: name.clone(),
            no: format!("{n:04}"),
            secs: 70.0,
            size: 1,
            has_gps: true,
            from_log: true,
            shots,
        });
    }
    let root = tempfile::tempdir().unwrap();
    let mut sheets = Vec::new();
    for i in 0..7 {
        let p = root.path().join(format!("s{i}.jpg"));
        image::RgbImage::from_fn(1600, 950, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, 90])
        })
        .save(&p)
        .unwrap();
        sheets.push((
            format!("sheet {i}:"),
            super::client::prepare_image(&p).unwrap(),
        ));
    }
    let req = pick::request("claude-sonnet-5-5", &idx, sheets, Some("short taste notes"));
    let tokens = req.estimate_input_tokens();
    eprintln!("estimated input tokens for a 6-clip flight: {tokens}");
    assert!((10_000..30_000).contains(&tokens), "{tokens}");
    for m in ["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"] {
        let c = budget::cost(
            m,
            &Usage {
                input: tokens,
                output: 1500,
                ..Default::default()
            },
            false,
        );
        eprintln!("{m}: ${c:.4} (batch ${:.4})", c / 2.0);
        assert!(c < 0.25);
    }
}
