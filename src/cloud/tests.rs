//! No real network: a std TcpListener plays Cloudflare.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::*;

const ACCT: &str = "00000000000000000000000000000000";
const DB: &str = "00000000-0000-0000-0000-000000000000";
const TOKEN: &str = "FAKE_TOKEN_FAKE_TOKEN_0123456789_abcdef";

fn header_line() -> String {
    COLUMNS.iter().map(|c| c.0).collect::<Vec<_>>().join(",")
}

/// One CSV line from named values; everything else empty.
fn line(set: &[(&str, &str)]) -> String {
    let v: Vec<String> = COLUMNS
        .iter()
        .map(|c| {
            let f = set.iter().find(|s| s.0 == c.0).map(|s| s.1).unwrap_or("");
            if f.contains([',', '"', '\n']) {
                format!("\"{}\"", f.replace('"', "\"\""))
            } else {
                f.to_string()
            }
        })
        .collect();
    v.join(",")
}

fn sample_csv() -> String {
    format!(
        "{}\n{}\n{}\n",
        header_line(),
        line(&[
            ("date", "2026-11-28"),
            ("flight", "1"),
            ("minutes", "12.5"),
            ("address", "100 Example Rd, Unit \"A\""),
            ("folder", "/Users/x/Drone/2026-11-28/Flight-1_1541")
        ]),
        line(&[
            ("date", "2026-11-28"),
            ("log_start_utc", "2026-11-28 23:00:00"),
            ("match", "log-only")
        ]),
    )
}

#[test]
fn csv_parser_handles_quotes_and_newlines() {
    let r = parse_csv("a,b,c\r\n1,\"x, \"\"y\"\"\",3\n\"multi\nline\",,\n");
    assert_eq!(
        r,
        vec![
            vec!["a", "b", "c"],
            vec!["1", "x, \"y\"", "3"],
            vec!["multi\nline", "", ""]
        ]
    );
}

#[test]
fn rows_get_stable_keys_and_clean_folder() {
    let rows = rows_from_csv(&sample_csv()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].pk, "2026-11-28-1");
    assert_eq!(rows[1].pk, "log-2026-11-28 23:00:00");
    assert_eq!(
        rows[0].values[35], "Flight-1_1541",
        "only the folder name, not the path on this Mac"
    );
    assert_eq!(rows[0].values[25], "100 Example Rd, Unit \"A\"");
    // duplicates get a suffix; same content gives the same hash
    let dup = format!(
        "{}{}\n",
        sample_csv(),
        line(&[("date", "2026-11-28"), ("flight", "1")])
    );
    let rows2 = rows_from_csv(&dup).unwrap();
    assert_eq!(rows2[2].pk, "2026-11-28-1~2");
    assert_eq!(rows2[0].hash, rows[0].hash);
    assert_ne!(rows2[0].hash, rows2[2].hash);
}

#[test]
fn missing_column_or_empty_file_is_an_error() {
    assert!(rows_from_csv("").is_err());
    assert!(
        rows_from_csv("date,flight\n2026-11-28,1\n")
            .unwrap_err()
            .to_string()
            .contains("no `start` column")
    );
    assert!(
        rows_from_csv(&format!("{}\n", header_line()))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn upsert_is_parameterized_only() {
    let evil = "x'); DROP TABLE flights; --";
    let csv = format!(
        "{}\n{}\n",
        header_line(),
        line(&[("date", "2026-11-28"), ("flight", "2"), ("client", evil)])
    );
    let row = &rows_from_csv(&csv).unwrap()[0];
    let s = upsert_stmt(row, "2026-11-29T00:00:00Z");
    assert!(
        !s.sql.contains("DROP") && !s.sql.contains("2026-11-28"),
        "{}",
        s.sql
    );
    assert_eq!(s.params.len(), 1 + COLUMNS.len() + 2);
    assert!(s.params.len() <= 100);
    assert!(s.params.iter().any(|p| p == evil));
    assert_eq!(
        s.sql.matches('?').count(),
        1 + COLUMNS.len() + 2,
        "every value has one placeholder"
    );
    assert!(s.sql.contains("ON CONFLICT(pk) DO UPDATE SET"));
    assert!(
        s.sql.contains("\"end\"") && s.sql.contains("\"match\""),
        "keywords are quoted"
    );
}

#[test]
fn create_table_sql_has_key_and_stamp() {
    let sql = create_table_sql();
    assert!(sql.starts_with("CREATE TABLE IF NOT EXISTS flights (pk TEXT PRIMARY KEY NOT NULL"));
    assert!(
        sql.contains("\"minutes\" REAL")
            && sql.contains("\"flight\" INTEGER")
            && sql.ends_with("synced_at TEXT NOT NULL)")
    );
}

#[test]
fn batching_and_deletes_respect_limits() {
    let pks: Vec<String> = (0..200).map(|i| format!("k{i}")).collect();
    let d = delete_stmts(&pks);
    assert_eq!(d.len(), 3);
    assert!(
        d.iter()
            .all(|s| s.params.len() <= 100 && s.sql.matches('?').count() == s.params.len())
    );
    let b = batches(d, 2);
    assert_eq!((b.len(), b[0].len(), b[1].len()), (2, 2, 1));
    assert!(delete_stmts(&[]).is_empty());
}

#[test]
fn plan_finds_adds_updates_and_stale_rows() {
    let rows = rows_from_csv(&sample_csv()).unwrap();
    let mut remote = BTreeMap::new();
    remote.insert(rows[0].pk.clone(), "stale-hash".to_string());
    remote.insert("2020-01-01-9".to_string(), "x".to_string());
    let p = plan(&rows, &remote);
    assert_eq!((p.add, p.update, p.unchanged), (1, 1, 0));
    assert_eq!(p.delete, vec!["2020-01-01-9".to_string()]);
    remote.insert(rows[0].pk.clone(), rows[0].hash.clone());
    remote.insert(rows[1].pk.clone(), rows[1].hash.clone());
    remote.remove("2020-01-01-9");
    let p = plan(&rows, &remote);
    assert_eq!(
        (p.add, p.update, p.unchanged, p.write.len(), p.delete.len()),
        (0, 0, 2, 0, 0)
    );
}

#[test]
fn errors_are_explained_without_the_token() {
    assert!(
        explain(401, "", TOKEN).contains("token rejected")
            && explain(403, "", TOKEN).contains("dji-offload set cloudflare-token")
    );
    assert!(
        explain(404, "", TOKEN).contains("database not found")
            && explain(404, "", TOKEN).contains("set cloudflare-d1")
    );
    let body = format!("{{\"errors\":[{{\"message\":\"bad {TOKEN} here\"}}]}}");
    let m = explain(400, &body, TOKEN);
    assert!(m.contains("[key]") && !m.contains(TOKEN), "{m}");
    assert!(explain(503, "", TOKEN).contains("503"));
}

#[test]
fn ids_are_checked() {
    assert_eq!(valid_account(ACCT).unwrap(), ACCT);
    assert_eq!(
        valid_account("ABCDEF00000000000000000000000000").unwrap(),
        "abcdef00000000000000000000000000"
    );
    assert!(
        valid_account("short").is_err()
            && valid_account("../../x0000000000000000000000000").is_err()
    );
    assert_eq!(valid_database(DB).unwrap(), DB);
    assert!(
        valid_database("0000").is_err()
            && valid_database("0000000g-0000-0000-0000-000000000000").is_err()
    );
}

// ---------- mock server ----------

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    auth: String,
    body: Value,
}

fn mock(script: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for (status, reply) in script {
            let Ok((mut c, _)) = l.accept() else { return };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            let (mut head_end, mut want) = (0, 0);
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
            let path = head
                .lines()
                .next()
                .unwrap_or("")
                .split(' ')
                .nth(1)
                .unwrap_or("")
                .to_string();
            let auth = head
                .lines()
                .find(|l| l.to_lowercase().starts_with("authorization:"))
                .map(|l| l.split_once(':').unwrap().1.trim().to_string())
                .unwrap_or_default();
            let body = serde_json::from_slice(&buf[head_end..]).unwrap_or(Value::Null);
            log.lock().unwrap().push(Seen { path, auth, body });
            let out = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = c.write_all(out.as_bytes());
        }
    });
    (base, seen)
}

fn d1(base: &str) -> D1 {
    let mut d = D1::with_base(base, ACCT, DB, TOKEN);
    d.backoff_ms = 1;
    d
}

fn ok(results: Value) -> (u16, String) {
    (200, json!({"success": true, "errors": [], "messages": [], "result": [{"success": true, "results": results, "meta": {"changes": 1}}]}).to_string())
}

#[test]
fn first_sync_creates_table_and_upserts_in_a_batch() {
    let (base, seen) = mock(vec![ok(json!([])), ok(json!([])), ok(json!([]))]);
    let rep = sync_csv(&d1(&base), &sample_csv(), false, "2026-11-29T00:00:00Z").unwrap();
    assert_eq!(
        (rep.plan.add, rep.plan.update, rep.plan.delete.len()),
        (2, 0, 0)
    );
    assert!(rep.line().starts_with("Cloud: 2 added"));
    let s = seen.lock().unwrap();
    assert_eq!(s.len(), 3);
    assert!(s.iter().all(|r| r.path
        == format!("/client/v4/accounts/{ACCT}/d1/database/{DB}/query")
        && r.auth == format!("Bearer {TOKEN}")));
    assert!(
        s[0].body["sql"]
            .as_str()
            .unwrap()
            .starts_with("CREATE TABLE IF NOT EXISTS flights")
    );
    assert!(
        s[1].body["sql"]
            .as_str()
            .unwrap()
            .starts_with("SELECT pk, row_hash")
    );
    let batch = s[2].body["batch"].as_array().unwrap();
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0]["params"][0], "2026-11-28-1");
    assert_eq!(batch[0]["params"].as_array().unwrap().len(), 39);
}

#[test]
fn repeat_sync_writes_nothing_and_stale_rows_are_deleted() {
    let rows = rows_from_csv(&sample_csv()).unwrap();
    let remote = json!([
        {"pk": rows[0].pk, "row_hash": rows[0].hash},
        {"pk": rows[1].pk, "row_hash": rows[1].hash},
    ]);
    let (base, seen) = mock(vec![ok(json!([])), ok(remote.clone())]);
    let rep = sync_csv(&d1(&base), &sample_csv(), false, "t").unwrap();
    assert_eq!(
        (rep.plan.add, rep.plan.update, rep.plan.unchanged),
        (0, 0, 2)
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "no write request when nothing changed"
    );

    let mut with_old = remote.as_array().unwrap().clone();
    with_old.push(json!({"pk": "2020-01-01-9", "row_hash": "x"}));
    let (base, seen) = mock(vec![
        ok(json!([])),
        ok(Value::Array(with_old)),
        ok(json!([])),
    ]);
    let rep = sync_csv(&d1(&base), &sample_csv(), false, "t").unwrap();
    assert_eq!(rep.plan.delete, vec!["2020-01-01-9".to_string()]);
    let s = seen.lock().unwrap();
    assert!(
        s[2].body["batch"][0]["sql"]
            .as_str()
            .unwrap()
            .starts_with("DELETE FROM flights WHERE pk IN")
    );
    assert_eq!(s[2].body["batch"][0]["params"][0], "2020-01-01-9");
}

#[test]
fn dry_run_only_reads() {
    let (base, seen) = mock(vec![(200, json!({"success": false, "errors": [{"code": 7500, "message": "no such table: flights"}], "result": []}).to_string())]);
    let rep = sync_csv(&d1(&base), &sample_csv(), true, "t").unwrap();
    assert!(rep.dry_run && rep.plan.add == 2 && rep.line().starts_with("Dry run"));
    let s = seen.lock().unwrap();
    assert_eq!(s.len(), 1);
    assert!(s[0].body["sql"].as_str().unwrap().starts_with("SELECT"));
}

#[test]
fn http_errors_are_mapped() {
    for (status, want) in [
        (401, "token rejected"),
        (403, "token rejected"),
        (404, "database not found"),
    ] {
        let (base, _) = mock(vec![(status, "{}".into())]);
        let e = d1(&base).create_table().unwrap_err().to_string();
        assert!(e.contains(want), "{status}: {e}");
    }
}

#[test]
fn server_errors_are_retried() {
    let (base, seen) = mock(vec![(503, "{}".into()), ok(json!([]))]);
    d1(&base).create_table().unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn empty_csv_never_wipes_the_cloud() {
    let (base, seen) = mock(vec![]);
    let e = sync_csv(&d1(&base), &format!("{}\n", header_line()), false, "t")
        .unwrap_err()
        .to_string();
    assert!(e.contains("no flights yet"), "{e}");
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn auto_sync_is_silent_until_set_up() {
    let cfg = Config::default();
    assert!(auto_sync(&cfg).is_none());
}

#[test]
fn settings_are_saved_and_validated() {
    let _guard = crate::testutil::HOME_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let d = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("DJI_OFFLOAD_HOME", d.path()) };
    let mut c = Config::load().unwrap();
    c.set("cloudflare-account", ACCT).unwrap();
    c.set("cloudflare-d1", DB).unwrap();
    assert!(c.set("cloudflare-d1", "nope").is_err());
    let c = Config::load().unwrap();
    assert_eq!(
        (c.cloudflare_account.as_str(), c.cloudflare_d1.as_str()),
        (ACCT, DB)
    );
    let mut c = c;
    c.set("cloudflare-d1", "off").unwrap();
    assert!(Config::load().unwrap().cloudflare_d1.is_empty());
}
