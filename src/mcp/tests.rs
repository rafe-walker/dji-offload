//! Protocol and tool tests: the server is driven through in-memory pipes
//! (a byte buffer in, a shared buffer out), on fictional fixture flights.
//! No network.

use super::*;
use crate::config::Config;
use crate::testutil;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

/// Keep the ledger, previews and settings of these tests out of the real data folder.
fn home() {
    static H: OnceLock<PathBuf> = OnceLock::new();
    H.get_or_init(|| {
        let d = tempfile::tempdir().unwrap().keep();
        unsafe { std::env::set_var("DJI_OFFLOAD_HOME", &d) };
        d
    });
}

struct Buf(Arc<Mutex<Vec<u8>>>);

impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Send raw lines through the server; every line it printed, parsed. Panics
/// if any output line is not one valid JSON object (stdout is protocol only).
fn session(ctx: Ctx, lines: &[String]) -> Vec<Value> {
    home();
    let shared = Arc::new(Mutex::new(Vec::new()));
    let out: Out = Arc::new(Mutex::new(Box::new(Buf(shared.clone()))));
    let input = lines.join("\n") + "\n";
    serve(ctx, Cursor::new(input.into_bytes()), out).unwrap();
    let bytes = shared.lock().unwrap().clone();
    let text = String::from_utf8(bytes).unwrap();
    text.lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {l}"));
            assert_eq!(v["jsonrpc"], "2.0", "{l}");
            v
        })
        .collect()
}

fn j(v: Value) -> String {
    v.to_string()
}

fn init_lines() -> Vec<String> {
    vec![
        j(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": LATEST, "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}})),
        j(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})),
    ]
}

/// One tools/call after the handshake; the call's reply (and any notifications before it).
fn call_full(ctx: Ctx, name: &str, args: Value, meta: Option<Value>) -> Vec<Value> {
    let mut lines = init_lines();
    let mut params = json!({"name": name, "arguments": args});
    if let Some(m) = meta {
        params["_meta"] = m;
    }
    lines.push(j(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params})));
    let mut out = session(ctx, &lines);
    assert_eq!(out.remove(0)["id"], 1);
    out
}

fn call(ctx: Ctx, name: &str, args: Value) -> Value {
    call_full(ctx, name, args, None).pop().unwrap()
}

fn result_text(reply: &Value) -> String {
    reply["result"]["content"].as_array().unwrap().iter().filter(|c| c["type"] == "text").map(|c| c["text"].as_str().unwrap()).collect::<Vec<_>>().join("\n")
}

fn is_error(reply: &Value) -> bool {
    reply["result"]["isError"] == true
}

fn ok_text(reply: &Value) -> String {
    assert!(reply.get("error").is_none(), "{reply}");
    assert!(!is_error(reply), "{}", result_text(reply));
    result_text(reply)
}

// ---------- fixtures ----------

struct Fixture {
    dest: tempfile::TempDir,
    flight: PathBuf,
}

const DAY: &str = "2026-11-28";
const NAME: &str = "Flight-1_1541";

fn write_clip(dir: &Path, stem: &str, secs: usize) {
    std::fs::write(dir.join(format!("{stem}.MP4")), testutil::mp4(secs as f64, 1920, 1080, 30)).unwrap();
    let pts: Vec<(f64, f64)> = (0..secs).map(|k| (31.9100 + k as f64 * 2e-5, -110.0100 + k as f64 * 1e-5)).collect();
    std::fs::write(dir.join(format!("{stem}.SRT")), testutil::srt_flight(&pts, Some(90.0))).unwrap();
}

fn fixture() -> Fixture {
    home();
    let dest = tempfile::tempdir().unwrap();
    let flight = dest.path().join(DAY).join(NAME);
    std::fs::create_dir_all(&flight).unwrap();
    write_clip(&flight, "DJI_20261128154130_0001_D", 12);
    write_clip(&flight, "DJI_20261128154300_0002_D", 10);
    std::fs::write(flight.join("DJI_20261128154135_0003_D.JPG"), testutil::geo_photo(31.91, -110.01, 40.0, -20.0, 90.0, 1)).unwrap();
    Fixture { dest, flight }
}

fn ctx_for(f: &Fixture) -> Ctx {
    let cfg = Config { destination: f.dest.path().to_path_buf(), ai: "off".into(), ..Config::default() };
    Ctx { cfg: Some(cfg), extra_roots: vec![] }
}

fn ffmpeg_clip(path: &Path, secs: u32) -> bool {
    let Some(ff) = crate::stills::find_tool("ffmpeg") else { return false };
    let ok = Command::new(ff)
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size=320x180:rate=30:duration={secs}"))
        .args(["-pix_fmt", "yuv420p", "-c:v", "libx264", "-g", "15"])
        .arg(path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        let pts: Vec<(f64, f64)> = (0..secs).map(|k| (31.91 + k as f64 * 1e-5, -110.01)).collect();
        std::fs::write(path.with_extension("SRT"), testutil::srt_flight(&pts, Some(90.0))).unwrap();
    }
    ok
}

fn unb64(s: &str) -> Vec<u8> {
    let val = |c: u8| B64_TEST.iter().position(|b| *b == c).unwrap() as u32;
    let mut out = Vec::new();
    for ch in s.as_bytes().chunks(4) {
        let pad = ch.iter().filter(|c| **c == b'=').count();
        let n = ch.iter().take(4 - pad).fold(0u32, |a, c| a << 6 | val(*c)) << (6 * pad);
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    out
}
const B64_TEST: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

// ---------- protocol ----------

#[test]
fn initialize_handshake_negotiates_the_version() {
    let ctx = || Ctx { cfg: Some(Config::default()), extra_roots: vec![] };
    let out = session(ctx(), &init_lines());
    assert_eq!(out.len(), 1, "the initialized notification gets no reply");
    let r = &out[0]["result"];
    assert_eq!(out[0]["id"], 1);
    assert_eq!(r["protocolVersion"], LATEST);
    assert_eq!(r["serverInfo"]["name"], "dji-offload");
    assert!(r["capabilities"]["tools"].is_object());
    assert!(r["instructions"].as_str().unwrap().contains("list_flights"));

    let old = session(ctx(), &[j(json!({"jsonrpc": "2.0", "id": "a", "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}))]);
    assert_eq!(old[0]["id"], "a");
    assert_eq!(old[0]["result"]["protocolVersion"], "2025-03-26");
    let future = session(ctx(), &[j(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2099-01-01"}}))]);
    assert_eq!(future[0]["result"]["protocolVersion"], LATEST);
    let bad = session(ctx(), &[j(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}))]);
    assert_eq!(bad[0]["error"]["code"], INVALID_PARAMS);
}

#[test]
fn requests_before_initialize_are_refused_but_ping_works() {
    let ctx = Ctx { cfg: Some(Config::default()), extra_roots: vec![] };
    let out = session(
        ctx,
        &[j(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})), j(json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}))],
    );
    assert_eq!(out[0]["error"]["code"], NOT_INITIALIZED);
    assert_eq!(out[1]["result"], json!({}));
}

#[test]
fn notifications_are_ignored() {
    let ctx = Ctx { cfg: Some(Config::default()), extra_roots: vec![] };
    let mut lines = init_lines();
    lines.push(j(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 9}})));
    lines.push(j(json!({"jsonrpc": "2.0", "method": "notifications/whatever"})));
    lines.push(j(json!({"jsonrpc": "2.0", "method": "tools/list"}))); // a notification, even with a request method
    lines.push(String::new());
    lines.push(j(json!({"jsonrpc": "2.0", "id": 5, "result": {}}))); // a client reply to nothing
    let out = session(ctx, &lines);
    assert_eq!(out.len(), 1, "only the initialize reply: {out:?}");
}

#[test]
fn malformed_json_and_bad_messages_get_json_rpc_errors() {
    let ctx = || Ctx { cfg: Some(Config::default()), extra_roots: vec![] };
    let out = session(
        ctx(),
        &[
            "{not json".into(),
            "[1,2]".into(),
            "42".into(),
            j(json!({"jsonrpc": "1.0", "id": 3, "method": "ping"})),
            j(json!({"id": 4, "method": "ping"})),
            j(json!({"jsonrpc": "2.0", "id": 5})),
            j(json!({"jsonrpc": "2.0", "id": {"x": 1}, "method": "ping"})),
            j(json!({"jsonrpc": "2.0", "id": 6, "method": "no/such/method"})),
        ],
    );
    let codes: Vec<_> = out.iter().map(|o| o["error"]["code"].as_i64().unwrap()).collect();
    assert_eq!(codes[0], PARSE_ERROR);
    assert_eq!(out[0]["id"], Value::Null);
    assert_eq!(&codes[1..7], &[INVALID_REQUEST; 6][..]);
    assert_eq!(out[3]["id"], 3);
    assert_eq!(out[4]["id"], 4);
    // not initialised, so even an unknown method is refused first; after the handshake it is "not found"
    let mut lines = init_lines();
    lines.push(j(json!({"jsonrpc": "2.0", "id": 6, "method": "no/such/method"})));
    let out = session(ctx(), &lines);
    assert_eq!(out[1]["error"]["code"], METHOD_NOT_FOUND);
    assert_eq!(out[1]["id"], 6);
}

#[test]
fn invalid_utf8_is_a_parse_error_not_the_end() {
    home();
    let shared = Arc::new(Mutex::new(Vec::new()));
    let out: Out = Arc::new(Mutex::new(Box::new(Buf(shared.clone()))));
    let mut input = vec![0xFF, 0xFE, b'\n'];
    input.extend(j(json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).bytes());
    input.push(b'\n');
    serve(Ctx { cfg: Some(Config::default()), extra_roots: vec![] }, Cursor::new(input), out).unwrap();
    let text = String::from_utf8(shared.lock().unwrap().clone()).unwrap();
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines[0]["error"]["code"], PARSE_ERROR);
    assert_eq!(lines[1]["id"], 1);
}

#[test]
fn tools_list_has_valid_schemas() {
    let ctx = Ctx { cfg: Some(Config::default()), extra_roots: vec![] };
    let mut lines = init_lines();
    lines.push(j(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})));
    let out = session(ctx, &lines);
    let tools = out[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for want in ["list_flights", "index_flight", "find_shots", "see", "grab_still", "render_cut", "pick_shots", "share_set", "plan_mission", "morning_drafts", "get_picks"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len(), "duplicate tool names");
    let known = ["string", "number", "integer", "boolean", "array", "object"];
    for t in tools {
        let n = t["name"].as_str().unwrap();
        assert!(t["description"].as_str().unwrap().len() > 40, "{n}");
        assert!(t["title"].as_str().is_some(), "{n}");
        let s = &t["inputSchema"];
        assert_eq!(s["type"], "object", "{n}");
        assert_eq!(s["additionalProperties"], false, "{n}");
        let props = s["properties"].as_object().unwrap_or_else(|| panic!("{n}: properties"));
        for r in s["required"].as_array().unwrap() {
            assert!(props.contains_key(r.as_str().unwrap()), "{n}: required {r} is not a property");
        }
        for (k, spec) in props {
            let types: Vec<&str> = match &spec["type"] {
                Value::String(x) => vec![x.as_str()],
                Value::Array(a) => a.iter().map(|x| x.as_str().unwrap()).collect(),
                other => panic!("{n}.{k}: type is {other}"),
            };
            assert!(types.iter().all(|x| known.contains(x)), "{n}.{k}: {types:?}");
            if types == ["array"] {
                assert!(spec["items"].is_object(), "{n}.{k}: array without items");
            }
            if let Some(e) = spec.get("enum") {
                assert!(e.as_array().is_some_and(|a| !a.is_empty()), "{n}.{k}");
            }
        }
        // the schema is itself plain JSON text that round-trips
        let again: Value = serde_json::from_str(&s.to_string()).unwrap();
        assert_eq!(&again, s);
    }
    // destructive or costly tools say so in plain words, and take confirm
    for n in ["render_cut", "share_set", "pick_shots"] {
        let t = tools.iter().find(|t| t["name"] == n).unwrap();
        assert!(t["inputSchema"]["properties"]["confirm"].is_object(), "{n}");
        assert!(t["description"].as_str().unwrap().contains("confirm"), "{n}");
    }
    let plan = tools.iter().find(|t| t["name"] == "plan_mission").unwrap();
    assert!(plan["inputSchema"]["properties"].get("confirm").is_none(), "plan_mission is dry-run only");
    assert_eq!(plan["annotations"]["readOnlyHint"], true);
}

#[test]
fn unknown_tool_and_bad_arguments_are_errors() {
    let f = fixture();
    let unknown = call(ctx_for(&f), "make_coffee", json!({}));
    assert_eq!(unknown["error"]["code"], INVALID_PARAMS);
    assert!(unknown["error"]["message"].as_str().unwrap().contains("Unknown tool"));

    for (args, needle) in [
        (json!({}), "missing required argument `flight`"),
        (json!({"flight": NAME, "bogus": 1}), "unknown argument `bogus`"),
        (json!({"flight": 12}), "must be string"),
        (json!({"flight": NAME, "rebuild": "yes"}), "must be boolean"),
    ] {
        let r = call(ctx_for(&f), "index_flight", args);
        assert!(is_error(&r), "{r}");
        assert!(result_text(&r).contains(needle), "{}", result_text(&r));
    }
    let r = call(ctx_for(&f), "list_flights", json!({"limit": 0}));
    assert!(is_error(&r) && result_text(&r).contains("below the minimum"));
    let r = call(ctx_for(&f), "find_shots", json!({"flight": NAME, "sort": "loudest"}));
    assert!(is_error(&r) && result_text(&r).contains("one of"));

    let missing_name = session(ctx_for(&f), &[init_lines().remove(0), j(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {}}))]);
    assert_eq!(missing_name[1]["error"]["code"], INVALID_PARAMS);
    let bad_args = session(ctx_for(&f), &[init_lines().remove(0), j(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_flights", "arguments": [1]}}))]);
    assert_eq!(bad_args[1]["error"]["code"], INVALID_PARAMS);
}

// ---------- tools ----------

#[test]
fn list_flights_shows_counts_and_no_coordinates() {
    let f = fixture();
    let second = f.dest.path().join("2026-11-20").join("Flight-1_0900");
    std::fs::create_dir_all(&second).unwrap();
    let t = ok_text(&call(ctx_for(&f), "list_flights", json!({})));
    let v: Value = serde_json::from_str(&t).unwrap();
    let flights = v["flights"].as_array().unwrap();
    assert_eq!(flights.len(), 2);
    assert_eq!(flights[0]["flight"], format!("{DAY}/{NAME}"), "newest first");
    assert_eq!(flights[0]["clips"], 2);
    assert_eq!(flights[0]["photos"], 1);
    assert_eq!(flights[0]["has_shot_index"], false);
    assert_eq!(flights[1]["clips"], 0);
    for bad in ["lat", "lon", "centre", "31.9", "110.0"] {
        assert!(!t.contains(bad), "{bad} leaked: {t}");
    }
    let one = ok_text(&call(ctx_for(&f), "list_flights", json!({"limit": 1})));
    assert_eq!(serde_json::from_str::<Value>(&one).unwrap()["flights"].as_array().unwrap().len(), 1);
}

#[test]
fn index_and_find_shots_work_on_a_fixture_flight() {
    let f = fixture();
    let t = ok_text(&call(ctx_for(&f), "index_flight", json!({"flight": NAME, "no_frames": true})));
    assert!(t.contains("shot") && t.contains("Saved"), "{t}");
    assert!(f.flight.join(".dji-offload/shots.json").is_file());
    // by date/name too, and the listing now sees the index
    let t2 = ok_text(&call(ctx_for(&f), "index_flight", json!({"flight": format!("{DAY}/{NAME}")})));
    // the saved index is reused, and the reply says so (and that it has no sharpness numbers)
    assert!(t2.contains("Reused the saved index") && t2.contains("no sharpness numbers") && t2.contains("rebuild: true"), "{t2}");
    let l = ok_text(&call(ctx_for(&f), "list_flights", json!({})));
    assert!(l.contains("\"has_shot_index\": true"), "{l}");

    let all = ok_text(&call(ctx_for(&f), "find_shots", json!({"flight": NAME, "query": "", "moves": ["transit", "hover", "pan", "orbit", "reveal", "climb", "descend", "pull-back", "top-down"]})));
    assert!(all.contains("DJI_2026"), "{all}");
    // the table has a clip column with the clip's stem
    assert!(all.lines().next().unwrap().trim_end().ends_with("clip"), "{all}");
    assert!(all.contains("DJI_20261128154130_0001_D\n") || all.contains("DJI_20261128154300_0002_D\n"), "{all}");
    let none = ok_text(&call(ctx_for(&f), "find_shots", json!({"flight": NAME, "light": ["night"], "min_secs": 500})));
    assert!(none.starts_with("No shots match"), "{none}");
    assert!(none.contains("no shot at least 500 s long") && none.contains("no shot light night"), "says which filter emptied it: {none}");
    let slow = call(ctx_for(&f), "find_shots", json!({"flight": NAME, "query": "smooth slow reveal or orbit, backlit, longer than 4 seconds"}));
    assert!(!is_error(&slow), "slow, or and a length are understood: {}", result_text(&slow));
    let fast = call(ctx_for(&f), "find_shots", json!({"flight": NAME, "speed": ["fast"], "max_secs": 3}));
    assert!(!is_error(&fast), "{}", result_text(&fast));
    let window = call(ctx_for(&f), "find_shots", json!({"flight": NAME, "after": "15:45", "before": "3:40pm"}));
    assert!(is_error(&window) && result_text(&window).contains("earlier than"), "an empty time window is refused: {}", result_text(&window));
    let words = call(ctx_for(&f), "find_shots", json!({"flight": NAME, "query": "smoothest reveal after 4pm"}));
    assert!(!words["result"]["content"].as_array().unwrap().is_empty());
    let typo = call(ctx_for(&f), "find_shots", json!({"flight": NAME, "query": "gnarliest"}));
    assert!(is_error(&typo), "unknown words are an error, as in `find`");
    let mv = call(ctx_for(&f), "find_shots", json!({"flight": NAME, "moves": ["somersault"]}));
    assert!(is_error(&mv) && result_text(&mv).contains("unknown move"));
    assert!(result_text(&mv).contains("orbit, reveal, pull-back"), "lists the valid moves: {}", result_text(&mv));
}

#[test]
fn see_and_grab_still_take_a_clip_number_or_a_shot_id() {
    let f = fixture();
    ok_text(&call(ctx_for(&f), "index_flight", json!({"flight": NAME, "no_frames": true})));
    let idx = crate::shots::ShotIndex::load(&f.flight).unwrap();
    let shot = idx.shots().find(|s| s.clip.contains("_0002_")).unwrap().clone();
    let by_no = call(ctx_for(&f), "see", json!({"flight": NAME, "clip": "0002", "no_frames": true}));
    assert!(!is_error(&by_no), "{}", result_text(&by_no));
    assert!(result_text(&by_no).contains("0002"), "{}", result_text(&by_no));
    let by_shot = ok_text(&call(ctx_for(&f), "see", json!({"flight": NAME, "clip": shot.id, "no_frames": true})));
    assert!(by_shot.contains(&format!("Shot {}", shot.id)), "{by_shot}");
    for (clip, needle) in [("0009", "no clip number 0009"), ("0002-99", "no shot 0002-99"), ("nope", "shot id like 0005-03")] {
        let r = call(ctx_for(&f), "see", json!({"flight": NAME, "clip": clip, "no_frames": true}));
        assert!(is_error(&r) && result_text(&r).contains(needle), "{clip}: {}", result_text(&r));
    }
    // past the end: a clear message, checked before ffmpeg is needed
    let late = call(ctx_for(&f), "grab_still", json!({"flight": NAME, "clip": "0001", "time": 500}));
    assert!(is_error(&late) && result_text(&late).contains("500 s is past the end of the clip (12.0 s long)"), "{}", result_text(&late));
    let no_time = call(ctx_for(&f), "grab_still", json!({"flight": NAME, "clip": "0001"}));
    assert!(is_error(&no_time) && result_text(&no_time).contains("give `time`"), "{}", result_text(&no_time));
}

#[test]
fn flight_names_must_exist_and_be_unambiguous() {
    let f = fixture();
    let r = call(ctx_for(&f), "index_flight", json!({"flight": "Flight-9_9999"}));
    assert!(is_error(&r) && result_text(&r).contains("no flight named"), "{}", result_text(&r));
    let other = f.dest.path().join("2026-11-27").join(NAME);
    std::fs::create_dir_all(&other).unwrap();
    let r = call(ctx_for(&f), "index_flight", json!({"flight": NAME}));
    assert!(is_error(&r) && result_text(&r).contains("several dates"), "{}", result_text(&r));
    let r = call(ctx_for(&f), "index_flight", json!({"flight": format!("{DAY}/{NAME}"), "no_frames": true}));
    assert!(!is_error(&r), "{}", result_text(&r));
}

#[test]
fn see_returns_a_size_capped_jpeg() {
    let f = fixture();
    let r = call(ctx_for(&f), "see", json!({"flight": NAME, "no_frames": true}));
    assert!(!is_error(&r), "{}", result_text(&r));
    let content = r["result"]["content"].as_array().unwrap();
    let img = content.iter().find(|c| c["type"] == "image").expect("image content");
    assert_eq!(img["mimeType"], "image/jpeg");
    let bytes = unb64(img["data"].as_str().unwrap());
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "JPEG magic");
    assert!(bytes.len() <= IMAGE_CAP_FOR_TEST, "{} bytes", bytes.len());
    let decoded = image::load_from_memory(&bytes).unwrap();
    assert!(decoded.width().max(decoded.height()) <= 1568);
    // a single clip's sheet
    let one = call(ctx_for(&f), "see", json!({"flight": NAME, "clip": "DJI_20261128154130_0001_D", "no_frames": true}));
    assert!(!is_error(&one), "{}", result_text(&one));
    assert!(one["result"]["content"].as_array().unwrap().iter().any(|c| c["type"] == "image"));
    let bad = call(ctx_for(&f), "see", json!({"flight": NAME, "clip": "nope"}));
    assert!(is_error(&bad));
}
const IMAGE_CAP_FOR_TEST: usize = 900_000;

#[test]
fn capping_shrinks_big_pictures_and_base64_round_trips() {
    use super::tools::{base64, capped_jpeg};
    let d = tempfile::tempdir().unwrap();
    let big = image::RgbImage::from_fn(4000, 3000, |x, y| image::Rgb([((x * 7) ^ (y * 13)) as u8, (x ^ y) as u8, (x.wrapping_mul(y) >> 3) as u8]));
    let p = d.path().join("big.png");
    big.save(&p).unwrap();
    let out = capped_jpeg(&p).unwrap();
    assert!(out.len() <= IMAGE_CAP_FOR_TEST);
    let im = image::load_from_memory(&out).unwrap();
    assert!(im.width().max(im.height()) <= 1568);
    for s in [&b""[..], b"a", b"ab", b"abc", b"abcd", b"abcde", b"abcdef"] {
        assert_eq!(unb64(&base64(s)), s);
    }
    assert_eq!(base64(b"abcdef"), "YWJjZGVm");
}

#[test]
fn grab_still_exports_a_frame_and_shows_it() {
    let f = fixture();
    let clip = f.flight.join("DJI_20261128154400_0004_D.MP4");
    if !ffmpeg_clip(&clip, 3) {
        return;
    }
    let r = call(ctx_for(&f), "grab_still", json!({"flight": NAME, "clip": "DJI_20261128154400_0004_D", "time": 1.5}));
    assert!(!is_error(&r), "{}", result_text(&r));
    let t = result_text(&r);
    let path = t.split_whitespace().next().unwrap();
    assert!(Path::new(path).is_file() && path.contains("Stills"), "{t}");
    assert!(r["result"]["content"].as_array().unwrap().iter().any(|c| c["type"] == "image"));
    let again = call(ctx_for(&f), "grab_still", json!({"flight": NAME, "clip": "DJI_20261128154400_0004_D", "time": "0:01"}));
    assert!(!is_error(&again), "{}", result_text(&again));
    // the same moment again: a new name, and the first still is kept
    let first = std::fs::read(path).unwrap();
    let twice = call(ctx_for(&f), "grab_still", json!({"flight": NAME, "clip": "0004", "time": 1.5}));
    let t2 = ok_text(&twice);
    let p2 = t2.split_whitespace().next().unwrap();
    assert!(p2.ends_with("_t0001.5-2.jpg") && t2.contains("nothing was replaced"), "{t2}");
    assert_eq!(std::fs::read(path).unwrap(), first);
    assert!(!f.flight.join(".dji-offload").read_dir().map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with("grab-"))).unwrap_or(false), "scratch folder removed");
    let bad = call(ctx_for(&f), "grab_still", json!({"flight": NAME, "clip": "DJI_20261128154400_0004_D", "time": "soon"}));
    assert!(is_error(&bad));
}

#[test]
fn a_still_of_the_same_moment_gets_a_new_name() {
    let d = tempfile::tempdir().unwrap();
    let n = "DJI_20261128154400_0004_D_t0001.5.jpg";
    assert_eq!(super::tools::free_name(d.path(), n), d.path().join(n));
    std::fs::write(d.path().join(n), b"1").unwrap();
    assert_eq!(super::tools::free_name(d.path(), n), d.path().join("DJI_20261128154400_0004_D_t0001.5-2.jpg"));
    std::fs::write(d.path().join("DJI_20261128154400_0004_D_t0001.5-2.jpg"), b"2").unwrap();
    assert_eq!(super::tools::free_name(d.path(), n), d.path().join("DJI_20261128154400_0004_D_t0001.5-3.jpg"));
}

#[test]
fn pick_shots_heuristic_writes_picks_and_protects_an_existing_file() {
    let f = fixture();
    let r = call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "heuristic"}));
    let t = ok_text(&r);
    assert!(t.contains("picks.json") && t.contains("\"picks\""), "{t}");
    let file = f.flight.join(".dji-offload/picks.json");
    let v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["source"], "heuristic");
    // a second run does not replace it unless asked
    let again = call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "heuristic"}));
    assert!(is_error(&again) && result_text(&again).contains("overwrite"), "{}", result_text(&again));
    std::fs::write(&file, b"keep me").unwrap();
    let still = call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "auto"}));
    assert!(is_error(&still), "auto must not clobber either");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
    let over = call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "heuristic", "overwrite": true}));
    assert!(!is_error(&over), "{}", result_text(&over));
    // the AI is off in these tests: auto falls back to the heuristic, ai says why
    std::fs::remove_file(&file).unwrap();
    let auto = ok_text(&call(ctx_for(&f), "pick_shots", json!({"flight": NAME})));
    assert!(auto.contains("Not using AI") && auto.contains("off"), "{auto}");
    std::fs::remove_file(&file).unwrap();
    let ai = call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "ai", "confirm": true}));
    assert!(is_error(&ai) && result_text(&ai).contains("cannot use the AI"), "{}", result_text(&ai));
    assert!(!file.exists(), "a refused AI request writes nothing");
    // a model that is not a Claude model is refused up front, in every mode
    for mode in ["ai", "auto", "heuristic"] {
        let bad = call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": mode, "model": "gpt-4", "confirm": true}));
        assert!(is_error(&bad) && result_text(&bad).contains("unknown model `gpt-4`"), "{mode}: {}", result_text(&bad));
    }
    assert!(!file.exists());
    // with a picks.json, the free AI cost estimate is not blocked by "already exists"
    // (here it stops only because the AI is off in the tests)
    ok_text(&call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "heuristic"})));
    let est = call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "ai"}));
    assert!(!result_text(&est).contains("already exists"), "{}", result_text(&est));
}

#[test]
fn get_picks_reads_the_current_picks() {
    let f = fixture();
    let none = ok_text(&call(ctx_for(&f), "get_picks", json!({"flight": NAME})));
    assert!(none.contains("no picks yet") && none.contains("pick_shots"), "{none}");
    ok_text(&call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "heuristic"})));
    let t = ok_text(&call(ctx_for(&f), "get_picks", json!({"flight": NAME})));
    assert!(t.contains("picked by score (heuristic, no AI)") && t.contains("\"picks\"") && t.contains("\"source\": \"heuristic\""), "{t}");
    let before = std::fs::read(f.flight.join(".dji-offload/picks.json")).unwrap();
    ok_text(&call(ctx_for(&f), "get_picks", json!({"flight": NAME})));
    assert_eq!(std::fs::read(f.flight.join(".dji-offload/picks.json")).unwrap(), before, "read only");
}

fn small_plan(flight: &Path, clip: &str) -> Value {
    json!({
        "version": 1, "preset": "custom", "width": 320, "height": 180, "fps": 30, "lut": false,
        "title": {"text": "Example Aerials", "secs": 1.0},
        "end_card": null,
        "clips": [{"src": flight.join(clip).display().to_string(), "in": 0.0, "out": 2.0, "speed": 1.0, "xfade": 0.5, "crop": null}],
        "audio": null
    })
}

#[test]
fn render_cut_needs_confirm_and_then_renders() {
    let f = fixture();
    let clip = f.flight.join("DJI_20261128154400_0004_D.MP4");
    let real = ffmpeg_clip(&clip, 3);
    if !real {
        // the dry run only checks the file exists; no real video is needed
        write_clip(&f.flight, "DJI_20261128154400_0004_D", 3);
    }
    let plan = small_plan(&f.flight, "DJI_20261128154400_0004_D.MP4");
    let out_rel = "Cuts/test.mp4";
    let dry = call(ctx_for(&f), "render_cut", json!({"flight": NAME, "plan": plan, "out": out_rel}));
    let t = ok_text(&dry);
    assert!(t.contains("Would render") && t.contains("confirm: true"), "{t}");
    // it lists the clips with the in and out it will use, and the title card
    assert!(t.contains("1. DJI_20261128154400_0004_D  in 0.0 s  out 2.0 s") && t.contains("title card: \"Example Aerials\""), "{t}");
    assert!(!f.flight.join("Cuts").exists(), "no confirm, nothing rendered or created");
    if !real {
        return;
    }
    let done = call(ctx_for(&f), "render_cut", json!({"flight": NAME, "plan": plan, "out": out_rel, "confirm": true}));
    let t = ok_text(&done);
    assert!(t.contains("Rendered") && t.contains("test.mp4"), "{t}");
    assert!(f.flight.join("Cuts/test.mp4").is_file());
    // it will not overwrite
    let twice = call(ctx_for(&f), "render_cut", json!({"flight": NAME, "plan": plan, "out": out_rel, "confirm": true}));
    assert!(is_error(&twice) && result_text(&twice).contains("already exists"));
}

#[test]
fn render_cut_dry_run_runs_the_render_checks() {
    let f = fixture();
    let clip = f.flight.join("DJI_20261128154130_0001_D.MP4").display().to_string();
    let other = f.flight.join("DJI_20261128154300_0002_D.MP4").display().to_string();
    let mut bad = small_plan(&f.flight, "DJI_20261128154130_0001_D.MP4");
    bad["clips"] = json!([{"src": clip, "in": 8.0, "out": 4.0}, {"src": other, "in": 0.0, "out": 90.0}]);
    let r = call(ctx_for(&f), "render_cut", json!({"flight": NAME, "plan": bad, "out": "Cuts/bad.mp4"}));
    let t = result_text(&r);
    assert!(is_error(&r) && t.contains("the plan has problems") && t.contains("in (8) must be") && t.contains("past the end of the clip (10.00 s)"), "{t}");
    let mut empty = small_plan(&f.flight, "DJI_20261128154130_0001_D.MP4");
    empty["clips"] = json!([]);
    let r = call(ctx_for(&f), "render_cut", json!({"flight": NAME, "plan": empty, "out": "Cuts/empty.mp4"}));
    assert!(is_error(&r) && result_text(&r).contains("no clips"), "{}", result_text(&r));
    // a title in the wrong shape says what shape it should be
    let mut wrong = small_plan(&f.flight, "DJI_20261128154130_0001_D.MP4");
    wrong["title"] = json!("Example Aerials");
    let r = call(ctx_for(&f), "render_cut", json!({"flight": NAME, "plan": wrong}));
    assert!(is_error(&r) && result_text(&r).contains("\"text\""), "{}", result_text(&r));
    // width, height and fps come from the preset when left out; four_k with gbp30 is called out
    let short = json!({"preset": "gbp30", "title": null, "clips": [{"src": clip, "in": 1.0, "out": 5.0}]});
    let t = ok_text(&call(ctx_for(&f), "render_cut", json!({"flight": NAME, "plan": short, "four_k": true, "out": "Cuts/short.mp4"})));
    assert!(t.contains("1920x1080 at 30 fps") && t.contains("four_k only applies to yt60"), "{t}");
    assert!(!f.flight.join("Cuts").exists());
    // the schema documents the card shape
    let tools = super::tools::definitions();
    let rc = tools.iter().find(|t| t["name"] == "render_cut").unwrap();
    assert!(rc["inputSchema"]["properties"]["plan"]["description"].as_str().unwrap().contains("{\"text\""));
}

#[test]
fn render_cut_from_picks_asks_for_picks_first() {
    let f = fixture();
    let r = call(ctx_for(&f), "render_cut", json!({"flight": NAME}));
    assert!(is_error(&r) && result_text(&r).contains("pick_shots"), "{}", result_text(&r));
    let none = call(ctx_for(&f), "render_cut", json!({}));
    assert!(is_error(&none));
    // with picks the plan is built, but without confirm still nothing renders
    ok_text(&call(ctx_for(&f), "pick_shots", json!({"flight": NAME, "mode": "heuristic"})));
    let r = call(ctx_for(&f), "render_cut", json!({"flight": NAME, "preset": "vertical15"}));
    if !is_error(&r) {
        let t = result_text(&r);
        assert!(t.contains("Would render") && t.contains("1080x1920"), "{t}");
        assert!(t.contains("1. DJI_2026") && t.contains(" in ") && t.contains(" out "), "lists the clips: {t}");
        assert!(!f.flight.join("Cuts").exists());
    }
}

#[test]
fn share_set_needs_confirm_and_then_writes_a_clean_set() {
    let f = fixture();
    let dry = ok_text(&call(ctx_for(&f), "share_set", json!({"flight": NAME})));
    assert!(dry.contains("Would make") && dry.contains("confirm: true") && dry.contains("1 picture"), "{dry}");
    assert!(dry.contains("picture: DJI_20261128154135_0003_D.JPG (camera photo)"), "the dry run lists the files: {dry}");
    let missing = call(ctx_for(&f), "share_set", json!({"flight": NAME, "targets": ["nope.jpg"]}));
    assert!(is_error(&missing) && result_text(&missing).contains("does not exist"), "{}", result_text(&missing));
    // a flight with no pictures at all is an error, not an offer to confirm
    let bare = f.dest.path().join(DAY).join("Flight-2_1200");
    std::fs::create_dir_all(&bare).unwrap();
    write_clip(&bare, "DJI_20261128120000_0001_D", 3);
    let none = call(ctx_for(&f), "share_set", json!({"flight": "Flight-2_1200"}));
    assert!(is_error(&none) && result_text(&none).contains("no pictures to share"), "{}", result_text(&none));
    assert!(!bare.join("Share").exists());
    assert!(!f.flight.join("Share").exists(), "nothing written without confirm");
    let done = call(ctx_for(&f), "share_set", json!({"flight": NAME, "targets": ["DJI_20261128154135_0003_D.JPG"], "confirm": true}));
    let t = ok_text(&done);
    assert!(t.contains("approved") && t.contains("need review"), "{t}");
    let share = std::fs::read_dir(f.flight.join("Share")).unwrap().next().unwrap().unwrap().path();
    assert!(share.join("CREDIT.txt").is_file());
    let manifest: Value = serde_json::from_slice(&std::fs::read(share.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["gps_kept"], false);
    let decided = manifest["auto_approved"].as_array().unwrap().len() + manifest["needs_review"].as_array().unwrap().len();
    // the one picture and its social crops are each either approved or held for review
    assert_eq!(decided, manifest["items"].as_array().unwrap().len());
    assert!(decided > 4);
    if !cfg!(target_os = "macos") {
        assert!(!manifest["needs_review"].as_array().unwrap().is_empty(), "no people check on this machine, so it is held for review");
    }
    // nothing to share
    let empty = call(ctx_for(&f), "share_set", json!({}));
    assert!(is_error(&empty));
}

#[test]
fn plan_mission_is_a_dry_run_with_a_picture() {
    let f = fixture();
    let gj = f.dest.path().join("parcel.geojson");
    std::fs::write(
        &gj,
        r#"{"type":"Feature","properties":{},"geometry":{"type":"Polygon","coordinates":[[[-110.0150,31.9050],[-110.0050,31.9050],[-110.0050,31.9150],[-110.0150,31.9150],[-110.0150,31.9050]]]}}"#,
    )
    .unwrap();
    let before: Vec<_> = std::fs::read_dir(f.dest.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    let r = call(ctx_for(&f), "plan_mission", json!({"parcel": gj.display().to_string(), "kind": "orbit", "alt_ft": 150}));
    assert!(!is_error(&r), "{}", result_text(&r));
    let t = result_text(&r);
    assert!(t.contains("Orbit mission over parcel") && t.contains("Dry run") && t.contains("nothing was sent to a controller"), "{t}");
    let content = r["result"]["content"].as_array().unwrap();
    let img = content.iter().find(|c| c["type"] == "image").unwrap();
    assert_eq!(&unb64(img["data"].as_str().unwrap())[..2], &[0xFF, 0xD8]);
    let after: Vec<_> = std::fs::read_dir(f.dest.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(before, after, "no .kmz or any other file next to the parcel");
    let bad = call(ctx_for(&f), "plan_mission", json!({"parcel": "999-12-345A", "kind": "spiral"}));
    assert!(is_error(&bad));
    let split = call(ctx_for(&f), "plan_mission", json!({"parcel": gj.display().to_string(), "kind": "grid", "pieces": "split"}));
    assert!(!is_error(&split), "one piece: split changes nothing: {}", result_text(&split));
    let bad = call(ctx_for(&f), "plan_mission", json!({"parcel": gj.display().to_string(), "kind": "grid", "pieces": "both"}));
    assert!(is_error(&bad), "pieces is auto, merge or split");
    let apn = call(ctx_for(&f), "plan_mission", json!({"parcel": "999-12-345A", "kind": "orbit"}));
    assert!(is_error(&apn), "no parcel database in the fixture");
}

// ---------- safety ----------

#[test]
fn paths_outside_the_allowed_folders_are_rejected() {
    let f = fixture();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.MP4"), b"x").unwrap();
    std::fs::write(outside.path().join("x.jpg"), testutil::geo_photo(31.91, -110.01, 40.0, -20.0, 90.0, 2)).unwrap();
    let out_path = outside.path().display().to_string();
    let cases: Vec<(&str, Value)> = vec![
        ("index_flight", json!({"flight": "../outside"})),
        ("index_flight", json!({"flight": format!("{DAY}/../../..")})),
        ("index_flight", json!({"flight": out_path})),
        ("index_flight", json!({"flight": "/etc"})),
        ("see", json!({"flight": format!("{out_path}/..")})),
        ("find_shots", json!({"flight": "..", "query": ""})),
        ("render_cut", json!({"flight": NAME, "plan": small_plan(outside.path(), "x.MP4")})),
        ("render_cut", json!({"flight": NAME, "plan": small_plan(&f.flight, "../../../etc/passwd")})),
        ("render_cut", json!({"flight": NAME, "plan": small_plan(&f.flight, "DJI_20261128154130_0001_D.MP4"), "out": "../escape.mp4"})),
        ("render_cut", json!({"flight": NAME, "plan": small_plan(&f.flight, "DJI_20261128154130_0001_D.MP4"), "out": format!("{out_path}/escape.mp4")})),
        ("share_set", json!({"flight": NAME, "targets": [format!("{out_path}/x.jpg")]})),
        ("share_set", json!({"flight": NAME, "targets": ["../../x.jpg"]})),
        ("plan_mission", json!({"parcel": "../../etc/hosts.geojson", "kind": "orbit"})),
        ("plan_mission", json!({"parcel": format!("{out_path}/p.kml"), "kind": "orbit"})),
        ("grab_still", json!({"flight": "/", "clip": "a", "time": 1})),
    ];
    for (tool, args) in cases {
        let r = call(ctx_for(&f), tool, args.clone());
        assert!(is_error(&r), "{tool} {args} was not refused: {}", result_text(&r));
        let t = result_text(&r);
        assert!(t.contains("outside the allowed") || t.contains("traversal") || t.contains("not a flight") || t.contains("no flight named") || t.contains("not a flight name"), "{tool} {args}: {t}");
    }
    assert!(!f.dest.path().join("escape.mp4").exists() && !outside.path().join("escape.mp4").exists());
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_destination_is_not_a_way_out() {
    let f = fixture();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("Flight-9_0000")).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.dest.path().join("2026-11-29")).unwrap();
    std::os::unix::fs::symlink(outside.path(), f.flight.join("link")).unwrap();
    let r = call(ctx_for(&f), "index_flight", json!({"flight": format!("{DAY}/{NAME}/link/Flight-9_0000")}));
    assert!(is_error(&r) && result_text(&r).contains("outside the allowed"), "{}", result_text(&r));
    let l = ok_text(&call(ctx_for(&f), "list_flights", json!({})));
    assert!(!l.contains("Flight-9_0000"), "a linked folder is not listed: {l}");
}

#[test]
fn a_root_flag_widens_the_allowed_folders() {
    let f = fixture();
    let extra = tempfile::tempdir().unwrap();
    let gj = extra.path().join("p.geojson");
    std::fs::write(&gj, r#"{"type":"Polygon","coordinates":[[[-110.015,31.905],[-110.005,31.905],[-110.005,31.915],[-110.015,31.915],[-110.015,31.905]]]}"#).unwrap();
    let args = json!({"parcel": gj.display().to_string(), "kind": "perimeter"});
    assert!(is_error(&call(ctx_for(&f), "plan_mission", args.clone())));
    let mut ctx = ctx_for(&f);
    ctx.extra_roots.push(extra.path().to_path_buf());
    assert!(!is_error(&call(ctx, "plan_mission", args)));
}

#[test]
fn long_tools_send_increasing_progress_notifications_when_asked() {
    let f = fixture();
    let out = call_full(ctx_for(&f), "index_flight", json!({"flight": NAME, "no_frames": true}), Some(json!({"progressToken": "tok-1"})));
    let notes: Vec<&Value> = out.iter().filter(|m| m["method"] == "notifications/progress").collect();
    assert!(notes.len() >= 2, "{out:?}");
    let mut last = 0.0;
    for n in &notes {
        assert_eq!(n["params"]["progressToken"], "tok-1");
        let p = n["params"]["progress"].as_f64().unwrap();
        assert!(p > last, "progress must increase");
        last = p;
        assert!(n.get("id").is_none(), "notifications carry no id");
    }
    assert_eq!(out.last().unwrap()["id"], 2, "the reply comes after the progress notes");
    // no token, no notifications
    let quiet = call_full(ctx_for(&f), "index_flight", json!({"flight": NAME, "no_frames": true}), None);
    assert_eq!(quiet.len(), 1);
}

// ---------- setup text ----------

#[test]
fn print_config_gives_pasteable_json_and_command() {
    let t = config_text("/usr/local/bin/dji-offload", &[]);
    let start = t.find('{').unwrap();
    let end = t.rfind('}').unwrap();
    let v: Value = serde_json::from_str(&t[start..=end]).unwrap();
    assert_eq!(v["mcpServers"]["dji-offload"]["command"], "/usr/local/bin/dji-offload");
    assert_eq!(v["mcpServers"]["dji-offload"]["args"], json!(["mcp"]));
    assert!(t.contains("claude mcp add dji-offload -- '/usr/local/bin/dji-offload' mcp"), "{t}");
    assert!(t.contains("claude_desktop_config.json"));
    let with_root = config_text("/opt/it's/dji-offload", &[PathBuf::from("/Volumes/T7/Drone")]);
    assert!(with_root.contains("--root '/Volumes/T7/Drone'"), "{with_root}");
    assert!(with_root.contains(r"'/opt/it'\''s/dji-offload'"), "{with_root}");
    assert!(with_root.contains(r#""--root""#));
}

#[test]
fn morning_drafts_reports_the_latest_review_read_only() {
    let f = fixture();
    let none = ok_text(&call(ctx_for(&f), "morning_drafts", json!({})));
    assert!(none.contains("no morning review yet"), "{none}");
    let day = f.dest.path().join("Drafts").join("2026-11-29");
    std::fs::create_dir_all(&day).unwrap();
    let mut r = crate::nightly::review::Review::new("2026-11-29", "2026-11-29 02:40:00");
    r.upsert(crate::nightly::review::FlightReview {
        name: NAME.into(),
        source: "heuristic".into(),
        ai_cost_usd: 0.0,
        overview: None,
        drafts: vec![crate::nightly::review::Draft { preset: "gbp30".into(), file: "a/gbp30.mp4".into(), secs: Some(28.0), picks: vec!["orbit 0001-03".into()] }],
        stills: vec![],
        captions: Default::default(),
        notes: vec![],
    });
    r.save(&day).unwrap();
    let t = ok_text(&call(ctx_for(&f), "morning_drafts", json!({})));
    let v: Value = serde_json::from_str(&t).unwrap();
    assert_eq!(v["date"], "2026-11-29");
    assert_eq!(v["flights"][0]["drafts"][0]["preset"], "gbp30");
    assert!(v["flights"][0]["drafts"][0]["file"].as_str().unwrap().ends_with("2026-11-29/a/gbp30.mp4"));
}

#[test]
fn morning_drafts_follow_the_disk_and_picks_json() {
    use crate::nightly::review::{Draft, FlightReview, Review, StillItem};
    use crate::nightly::{FlightState, State};
    let f = fixture();
    let cfg = Config { destination: f.dest.path().to_path_buf(), ai: "off".into(), ..Config::default() };
    let day = f.dest.path().join("Drafts").join("2026-11-29");
    let fdir = day.join(NAME);
    std::fs::create_dir_all(fdir.join("stills")).unwrap();
    // the listed gbp30 draft (its length is read from the file), a yt60 made later, an extra still
    std::fs::write(fdir.join("gbp30.mp4"), testutil::mp4(28.4, 1920, 1080, 30)).unwrap();
    std::fs::write(fdir.join("yt60.mp4"), testutil::mp4(59.6, 1920, 1080, 30)).unwrap();
    std::fs::write(fdir.join("stills").join("DJI_20261128154130_0001_D_t0002.0.jpg"), b"jpg").unwrap();
    std::fs::write(fdir.join("stills").join("DJI_20261128154130_0001_D_t0009.5.jpg"), b"jpg").unwrap();
    let mut r = Review::new("2026-11-29", "2026-11-29 02:40:00");
    r.upsert(FlightReview {
        name: NAME.into(),
        source: "heuristic".into(),
        ai_cost_usd: 0.0,
        overview: None,
        drafts: vec![Draft { preset: "gbp30".into(), file: format!("{NAME}/gbp30.mp4"), secs: None, picks: vec!["orbit 0001-01".into(), "hover 0002-01".into(), "pan 0002-02".into()] }],
        stills: vec![StillItem { file: format!("{NAME}/stills/DJI_20261128154130_0001_D_t0002.0.jpg"), clip: "DJI_20261128154130_0001_D".into(), t: 2.0, reason: "wide".into() }],
        captions: Default::default(),
        notes: vec!["no yt60 draft: the picks add up to only 12 s".into()],
    });
    r.save(&day).unwrap();
    // since then picks.json was redone by the AI with 2 picks
    let picks = crate::cut::picks::Picks {
        version: 1,
        flight: NAME.into(),
        source: "ai:claude-opus-5-5".into(),
        picks: vec![
            crate::cut::picks::Pick { shot: "0001-01".into(), clip: "DJI_20261128154130_0001_D".into(), tin: 1.0, out: 6.0, role: "establish".into(), reason: String::new() },
            crate::cut::picks::Pick { shot: "0002-01".into(), clip: "DJI_20261128154300_0002_D".into(), tin: 1.0, out: 6.0, role: "closer".into(), reason: String::new() },
        ],
        stills: vec![],
        captions: crate::cut::picks::Captions { youtube_title: "Example Aerials over 100 Example Rd".into(), ..Default::default() },
    };
    picks.save(&f.flight).unwrap();
    let mut st = State { last_success: Some("2026-11-29 01:57:17".into()), ..Default::default() };
    for (k, at) in [("2026-11-28/Flight-9_0900", "2026-11-29 01:57:17"), (&*format!("{DAY}/{NAME}"), "2026-11-29 02:02:27"), ("2026-11-27/Flight-8_0800", "2026-11-29 02:01:18")] {
        st.flights.insert(k.to_string(), FlightState { status: "ok".into(), at: at.into(), attempts: 1, review_date: "2026-11-29".into(), error: None });
    }
    st.flights.insert("2026-11-26/Flight-7_0700".into(), FlightState { status: "error".into(), at: "2026-11-29 02:09:00".into(), attempts: 1, review_date: "2026-11-29".into(), error: Some("x".into()) });

    let v = super::tools::drafts_report(&cfg, &st);
    assert_eq!(v["nightly"]["last_success"], "2026-11-29 02:02:27", "the newest success, not the first; a failure does not count");
    assert_eq!(v["nightly"]["last_full_run"], "2026-11-29 01:57:17");
    let fl = &v["flights"][0];
    assert_eq!(fl["flight"], format!("{DAY}/{NAME}"), "the flight is named with its date");
    let drafts = fl["drafts"].as_array().unwrap();
    assert_eq!(drafts[0]["secs"], 28.4, "length from the file");
    assert_eq!(drafts[0]["on_disk"], true);
    assert!(drafts.iter().any(|d| d["preset"] == "yt60" && d["listed"] == false && d["secs"] == 59.6), "{drafts:?}");
    let unlisted = fl["unlisted_stills"].as_array().unwrap();
    assert_eq!(unlisted.len(), 1);
    assert!(unlisted[0].as_str().unwrap().ends_with("t0009.5.jpg"));
    let stale = fl["stale"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect::<Vec<_>>().join("\n");
    assert!(stale.contains("yt60.mp4 is on disk but not in the review"), "{stale}");
    assert!(stale.contains("picks.json changed") && stale.contains("2 picks by ai:claude-opus-5-5") && stale.contains("3 by heuristic"), "{stale}");
    assert_eq!(fl["picks_now"]["source"], "ai:claude-opus-5-5");
    assert_eq!(fl["captions"]["gbp_post"], "none generated (heuristic)", "empty captions are spelled out");
    assert_eq!(fl["picks_now"]["captions"]["youtube_title"], "Example Aerials over 100 Example Rd");
    assert_eq!(fl["picks_now"]["captions"]["x"], "none generated");
    assert!(v["note"].as_str().unwrap().contains("stale"));

    // a deleted draft is reported, and nothing is stale once the disk matches again
    std::fs::remove_file(fdir.join("gbp30.mp4")).unwrap();
    let v = super::tools::drafts_report(&cfg, &st);
    assert!(v["flights"][0]["stale"].as_array().unwrap().iter().any(|s| s.as_str().unwrap().contains("gbp30 draft is listed but")), "{v}");
}
