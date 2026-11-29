//! No real network: a std TcpListener plays R2. SigV4 is checked against
//! AWS's published examples (the SigV4 test suite and the S3 API reference).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use super::sigv4::*;
use super::*;

// ---------- SigV4: AWS's published examples ----------

fn suite_creds() -> Creds {
    Creds { access_key_id: "AKIDEXAMPLE".into(), secret: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into() }
}

fn s3_creds() -> Creds {
    Creds { access_key_id: "AKIAIOSFODNN7EXAMPLE".into(), secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into() }
}

fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[test]
fn hmac_matches_rfc_4231() {
    let hx = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(hx(hmac_sha256(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    assert_eq!(hx(hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First")), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    assert_eq!(sha256_hex(b""), EMPTY_SHA256);
}

#[test]
fn sigv4_test_suite_get_vanilla() {
    let scope = Scope { region: "us-east-1", service: "service", amz_date: "20150830T123600Z" };
    let headers = h(&[("Host", "example.amazonaws.com"), ("X-Amz-Date", "20150830T123600Z")]);
    let r = Request { method: "GET", path: "/", query: &[], headers: &headers, payload_sha256: EMPTY_SHA256 };
    let (cr, _) = canonical_request(&r);
    assert_eq!(sha256_hex(cr.as_bytes()), "bb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63");
    assert_eq!(
        authorization(&suite_creds(), &scope, &r),
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );
    // get-vanilla-query-order-key-case: parameters are sorted.
    let q = h(&[("Param2", "value2"), ("Param1", "value1")]);
    let r = Request { method: "GET", path: "/", query: &q, headers: &headers, payload_sha256: EMPTY_SHA256 };
    assert_eq!(signature(&suite_creds(), &scope, &r).0, "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500");
}

fn s3_scope() -> Scope<'static> {
    Scope { region: "us-east-1", service: "s3", amz_date: "20130524T000000Z" }
}

#[test]
fn s3_reference_get_object_with_range() {
    let headers = h(&[("Host", "examplebucket.s3.amazonaws.com"), ("Range", "bytes=0-9"), ("x-amz-content-sha256", EMPTY_SHA256), ("x-amz-date", "20130524T000000Z")]);
    let r = Request { method: "GET", path: "/test.txt", query: &[], headers: &headers, payload_sha256: EMPTY_SHA256 };
    assert_eq!(
        authorization(&s3_creds(), &s3_scope(), &r),
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
    );
}

#[test]
fn s3_reference_put_object() {
    let body = b"Welcome to Amazon S3.";
    let payload = sha256_hex(body);
    assert_eq!(payload, "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072");
    let headers = h(&[
        ("Host", "examplebucket.s3.amazonaws.com"),
        ("Date", "Fri, 24 May 2013 00:00:00 GMT"),
        ("x-amz-date", "20130524T000000Z"),
        ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
        ("x-amz-content-sha256", &payload),
    ]);
    let path = format!("/{}", uri_encode("test$file.text", true));
    assert_eq!(path, "/test%24file.text");
    let r = Request { method: "PUT", path: &path, query: &[], headers: &headers, payload_sha256: &payload };
    let (sig, signed) = signature(&s3_creds(), &s3_scope(), &r);
    assert_eq!(signed, "date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class");
    assert_eq!(sig, "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd");
}

#[test]
fn s3_reference_bucket_queries() {
    let headers = h(&[("Host", "examplebucket.s3.amazonaws.com"), ("x-amz-content-sha256", EMPTY_SHA256), ("x-amz-date", "20130524T000000Z")]);
    let q = h(&[("lifecycle", "")]);
    let r = Request { method: "GET", path: "/", query: &q, headers: &headers, payload_sha256: EMPTY_SHA256 };
    assert_eq!(signature(&s3_creds(), &s3_scope(), &r).0, "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543");
    let q = h(&[("prefix", "J"), ("max-keys", "2")]);
    let r = Request { method: "GET", path: "/", query: &q, headers: &headers, payload_sha256: EMPTY_SHA256 };
    assert_eq!(signature(&s3_creds(), &s3_scope(), &r).0, "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7");
}

#[test]
fn s3_reference_presigned_url() {
    let q = presign_query(&s3_creds(), &s3_scope(), "GET", "/test.txt", "examplebucket.s3.amazonaws.com", &[], 86400);
    assert_eq!(
        q,
        "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
    );
}

#[test]
fn uri_encoding_and_debug_hide_the_secret() {
    assert_eq!(uri_encode("clips/a b+c~.mp4", true), "clips/a%20b%2Bc~.mp4");
    assert_eq!(uri_encode("a/b", false), "a%2Fb");
    assert_eq!(canonical_query(&h(&[("uploads", "")])), "uploads=");
    let c = s3_creds();
    assert!(!format!("{c:?}").contains("EXAMPLEKEY") && !format!("{c:?}").contains("AKIA"));
}

// ---------- settings, names, caps ----------

#[test]
fn settings_are_checked_and_capped() {
    assert_eq!(valid_bucket("site-clips").unwrap(), "site-clips");
    for bad in ["ab", "Site", "-x-y", "x-y-", "a.b.c", "has space"] {
        assert!(valid_bucket(bad).is_err(), "{bad}");
    }
    assert_eq!(parse_cap_gb("9").unwrap(), 9.0);
    assert_eq!(parse_cap_gb("9.5").unwrap(), 9.5);
    for bad in ["9.6", "10", "0", "-1", "nan", "inf", "x"] {
        assert!(parse_cap_gb(bad).is_err(), "{bad}");
    }
    assert_eq!(parse_ops_cap("900,000").unwrap(), 900_000);
    assert_eq!(parse_ops_cap("1000").unwrap(), 1000);
    assert!(parse_ops_cap("900001").is_err() && parse_ops_cap("0").is_err());

    let mut cfg = Config::default();
    assert_eq!(cap_bytes(&cfg), 9_000_000_000);
    assert_eq!(ops_cap(&cfg), 900_000);
    // A hand-edited config can never lift the walls.
    cfg.r2_cap_gb = 50.0;
    cfg.r2_ops_cap = 5_000_000;
    assert_eq!(cap_bytes(&cfg), 9_500_000_000);
    assert_eq!(ops_cap(&cfg), 900_000);
    cfg.r2_cap_gb = f64::NAN;
    assert_eq!(cap_bytes(&cfg), 9_000_000_000);
    cfg.r2_cap_gb = 2.0;
    cfg.r2_ops_cap = 500;
    assert_eq!((cap_bytes(&cfg), ops_cap(&cfg)), (2_000_000_000, 500));
}

#[test]
fn size_cap_refuses_past_the_line() {
    let cap = 9 * GB;
    assert!(check_size_cap(cap - 100, 100, cap).is_ok(), "exactly at the cap is fine");
    let e = check_size_cap(cap - 100, 101, cap).unwrap_err().to_string();
    assert!(e.contains("refused") && e.contains("9.00 GB cap") && e.contains("clips rm"), "{e}");
    assert!(check_size_cap(u64::MAX, 1, cap).is_err(), "no overflow");
    assert!(check_size_cap(0, cap + 1, cap).is_err());
}

#[test]
fn upload_op_counts() {
    assert_eq!(upload_ops(0, SINGLE_PUT_MAX, PART_SIZE), 1);
    assert_eq!(upload_ops(SINGLE_PUT_MAX, SINGLE_PUT_MAX, PART_SIZE), 1);
    assert_eq!(upload_ops(SINGLE_PUT_MAX + 1, SINGLE_PUT_MAX, PART_SIZE), 3);
    assert_eq!(upload_ops(3 * PART_SIZE + 1, SINGLE_PUT_MAX, PART_SIZE), 2 + 4);
}

#[test]
fn ops_counter_counts_refuses_and_resets_monthly() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("r2-ops.json");
    let ops = Ops::new(p.clone(), 3, "2026-11");
    assert_eq!(ops.used().unwrap(), 0);
    ops.spend().unwrap();
    ops.spend().unwrap();
    assert_eq!(ops.used().unwrap(), 2);
    assert!(ops.check(1).is_ok());
    assert!(ops.check(2).unwrap_err().to_string().contains("would pass the 3 cap"));
    ops.spend().unwrap();
    let e = ops.spend().unwrap_err().to_string();
    assert!(e.contains("refused") && e.contains("2026-11"), "{e}");
    assert_eq!(ops.used().unwrap(), 3, "a refused request is not counted");
    // A new month starts at 0.
    let dec = Ops::new(p.clone(), 3, "2026-12");
    assert_eq!(dec.used().unwrap(), 0);
    dec.spend().unwrap();
    assert_eq!(dec.used().unwrap(), 1);
    assert_eq!(Ops::new(p.clone(), 3, "2026-11").used().unwrap(), 0, "the file now holds December");
    // The cap itself can never go past 900,000.
    assert_eq!(Ops::new(p.clone(), 2_000_000, "2026-12").cap, 900_000);
    // A damaged counter stops uploads instead of guessing 0.
    fs::write(&p, "not json").unwrap();
    assert!(dec.used().unwrap_err().to_string().contains("damaged"));
    assert!(dec.spend().is_err());
}

#[test]
fn keys_never_name_the_aircraft() {
    assert_eq!(valid_key("clips/hero-loop.mp4").unwrap(), "clips/hero-loop.mp4");
    for bad in ["", "/abs.mp4", "a//b", "../x", "a/./b", "sp ace.mp4", "q?.mp4", "clips/dji-0001.mp4", "Mavic_pan.mp4"] {
        assert!(valid_key(bad).is_err(), "{bad}");
    }
    assert_eq!(default_key(Path::new("/x/DJI_20261128_0001_D.MP4"), Kind::Video), "clips/20261128-0001-d.mp4");
    assert_eq!(default_key(Path::new("/x/Sunset over 100 Example Rd.JPG"), Kind::Image), "photos/sunset-over-100-example-rd.jpg");
    assert_eq!(default_key(Path::new("/x/DJI.png"), Kind::Image), "photos/photo.jpg");
    assert_eq!(default_key(Path::new("/x/Rate Card.PDF"), Kind::AsIs), "files/rate-card.pdf");
    for k in ["clips/20261128-0001-d.mp4", "photos/photo.jpg", "files/rate-card.pdf"] {
        assert!(valid_key(k).is_ok());
    }
    assert_eq!(kind_of(Path::new("a.MOV"), false).unwrap(), Kind::Video);
    assert_eq!(kind_of(Path::new("a.jpeg"), false).unwrap(), Kind::Image);
    assert!(kind_of(Path::new("a.pdf"), false).unwrap_err().to_string().contains("--as-is"));
    assert_eq!(kind_of(Path::new("a.pdf"), true).unwrap(), Kind::AsIs);
    assert_eq!(content_type("clips/a.mp4"), "video/mp4");
    assert_eq!(content_type("photos/a.jpg"), "image/jpeg");
    assert_eq!(content_type("files/x"), "application/octet-stream");
}

#[test]
fn video_copy_is_small_and_stripped() {
    let a = video_args(Path::new("/in/DJI_0001.MP4"), Path::new("/t/web.mp4"), true);
    let j = a.join(" ");
    for want in ["-c:v libx264", "-preset veryfast", "-crf 26", "-map 0:v:0", "-an", "-sn", "-dn", "-map_metadata -1", "-map_chapters -1", "+faststart", "+bitexact", "handler_name=Video", "-maxrate 8M", "yuv420p"] {
        assert!(j.contains(want), "missing {want}: {j}");
    }
    assert!(!j.contains("-c:a") && !j.contains("0:a"), "muted copy has no audio");
    let vf = &a[a.iter().position(|x| x == "-vf").unwrap() + 1];
    assert!(vf.contains("1920") && vf.contains("1080") && vf.contains("force_original_aspect_ratio=decrease"), "{vf}");
    let b = video_args(Path::new("/in/a.mov"), Path::new("/t/web.mp4"), false).join(" ");
    assert!(b.contains("-map 0:a:0?") && b.contains("-c:a aac") && !b.contains(" -an "));
    assert_eq!(a.last().unwrap(), "/t/web.mp4");
}

/// Real ffmpeg, when installed: a 4K test pattern comes out at most 1920x1080
/// with no audio and no maker name in the file.
#[test]
fn video_copy_with_real_ffmpeg() {
    let Some(ff) = crate::stills::find_tool("ffmpeg") else { return };
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("DJI_0001.MP4");
    let ok = Command::new(&ff)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=3840x2160:rate=10:duration=1", "-f", "lavfi", "-i", "sine=duration=1", "-shortest", "-c:v", "libx264", "-preset", "ultrafast", "-metadata", "make=DJI", "-metadata", "comment=Mavic test"])
        .arg(&src)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return;
    }
    let out_dir = dir.path().join("out");
    fs::create_dir(&out_dir).unwrap();
    let out = web_copy(&src, Kind::Video, true, &out_dir).unwrap();
    let bytes = fs::read(&out).unwrap();
    let moov = bytes.windows(4).position(|w| w == b"moov").unwrap();
    let mdat = bytes.windows(4).position(|w| w == b"mdat").unwrap();
    assert!(moov < mdat, "fast start");
    let head = &bytes[..mdat];
    for w in [&b"DJI"[..], b"Mavic", b"comment"] {
        assert!(!head.windows(w.len()).any(|x| x.eq_ignore_ascii_case(w)), "{:?} in metadata", String::from_utf8_lossy(w));
    }
    if let Some(pr) = crate::stills::find_tool("ffprobe") {
        let o = Command::new(pr).args(["-v", "error", "-show_entries", "stream=codec_type,width,height", "-of", "csv=p=0"]).arg(&out).output().unwrap();
        let s = String::from_utf8_lossy(&o.stdout);
        assert_eq!(s.trim(), "video,1920,1080", "{s}");
    }
}

#[test]
fn photo_copy_is_a_small_clean_jpeg() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("pic.png");
    image::RgbImage::from_pixel(3000, 1000, image::Rgb([90, 120, 60])).save(&src).unwrap();
    let out = web_copy(&src, Kind::Image, false, dir.path()).unwrap();
    let bytes = fs::read(&out).unwrap();
    assert!(bytes.starts_with(&[0xff, 0xd8]), "a JPEG");
    let img = image::load_from_memory(&bytes).unwrap();
    assert_eq!((img.width(), img.height()), (2400, 800));
    assert!(crate::share::leak_check(&bytes, false).is_empty());
    assert_eq!(web_copy(&src, Kind::AsIs, false, dir.path()).unwrap(), src, "--as-is sends the file itself");
}

#[test]
fn listing_parses_pages_and_escapes() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>b</Name><IsTruncated>true</IsTruncated><Contents><Key>clips/a&amp;b.mp4</Key><LastModified>2026-11-28T10:00:00.000Z</LastModified><ETag>"x"</ETag><Size>1500</Size><StorageClass>STANDARD</StorageClass></Contents><Contents><Key>photos/c.jpg</Key><Size>20</Size></Contents><NextContinuationToken>tok/+=</NextContinuationToken></ListBucketResult>"#;
    let (objs, next) = parse_list(xml).unwrap();
    assert_eq!(objs.len(), 2);
    assert_eq!(objs[0], Obj { key: "clips/a&b.mp4".into(), size: 1500, modified: "2026-11-28T10:00:00.000Z".into() });
    assert_eq!(next.as_deref(), Some("tok/+="));
    let (objs, next) = parse_list("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>").unwrap();
    assert!(objs.is_empty() && next.is_none());
    assert!(parse_list("<Error><Code>AccessDenied</Code></Error>").is_err());
    assert_eq!(unescape("a&lt;&#65;&#x42;&bogus;"), "a<AB&bogus;");
    assert_eq!(complete_xml(&["\"e1\"".into(), "\"e2\"".into()]), "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>&quot;e1&quot;</ETag></Part><Part><PartNumber>2</PartNumber><ETag>&quot;e2&quot;</ETag></Part></CompleteMultipartUpload>");
}

const KEY_ID: &str = "0123456789abcdef0123456789abcdef";
const SECRET: &str = "FAKESECRETfakesecret0123456789FAKESECRETfakesecret0123456789abcd";

fn creds() -> Creds {
    Creds { access_key_id: KEY_ID.into(), secret: SECRET.into() }
}

#[test]
fn errors_are_explained_without_credentials() {
    assert!(explain(403, "<Error><Code>AccessDenied</Code></Error>", &creds()).contains("set r2-credentials"));
    assert!(explain(404, "<Error><Code>NoSuchBucket</Code></Error>", &creds()).contains("set r2-bucket"));
    assert!(explain(404, "<Error><Code>NoSuchKey</Code></Error>", &creds()).contains("no such clip"));
    let body = format!("<Error><Code>InvalidArgument</Code><Message>bad {KEY_ID} {SECRET}</Message></Error>");
    let m = explain(400, &body, &creds());
    assert!(m.contains("InvalidArgument") && !m.contains(KEY_ID) && !m.contains(SECRET), "{m}");
    assert!(explain(503, "", &creds()).contains("503"));
}

// ---------- mock R2 ----------

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Seen {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap()
    }
    fn query(&self) -> &str {
        self.target.split_once('?').map(|x| x.1).unwrap_or("")
    }
}

type Reply = (u16, Vec<(String, String)>, String);

fn reply(status: u16, body: &str) -> Reply {
    (status, vec![], body.to_string())
}

fn mock(script: Vec<Reply>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for (status, extra, body) in script {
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
                    want = head.lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))).unwrap_or(0);
                }
            }
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut lines = head.lines();
            let first: Vec<String> = lines.next().unwrap_or("").split(' ').map(String::from).collect();
            let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())).collect();
            log.lock().unwrap().push(Seen { method: first[0].clone(), target: first.get(1).cloned().unwrap_or_default(), headers, body: buf[head_end..].to_vec() });
            let extra: String = extra.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
            let out = format!("HTTP/1.1 {status} X\r\ncontent-type: application/xml\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            let _ = c.write_all(out.as_bytes());
        }
    });
    (base, seen)
}

fn r2(base: &str, dir: &Path, ops_cap: u64) -> R2 {
    let mut r = R2::new(base, "site-clips", creds(), Ops::new(dir.join("r2-ops.json"), ops_cap, "2026-11"));
    r.backoff_ms = 1;
    r
}

fn listing(objs: &[(&str, u64)], next: Option<&str>) -> Reply {
    let c: String = objs.iter().map(|(k, s)| format!("<Contents><Key>{k}</Key><LastModified>2026-11-28T10:00:00.000Z</LastModified><Size>{s}</Size></Contents>")).collect();
    let tail = match next {
        Some(t) => format!("<IsTruncated>true</IsTruncated><NextContinuationToken>{t}</NextContinuationToken>"),
        None => "<IsTruncated>false</IsTruncated>".into(),
    };
    reply(200, &format!("<?xml version=\"1.0\"?><ListBucketResult><Name>site-clips</Name>{tail}{c}</ListBucketResult>"))
}

/// Nothing ever asks R2 to change who can read the bucket.
fn assert_never_public(s: &[Seen]) {
    for r in s {
        let t = r.target.to_lowercase();
        assert!(!t.contains("acl") && !t.contains("policy") && !t.contains("cors") && !t.contains("website"), "{}", r.target);
        assert!(!r.headers.keys().any(|k| k.starts_with("x-amz-acl") || k.starts_with("x-amz-grant")), "{:?}", r.headers);
        assert!(r.path().starts_with("/site-clips"), "{}", r.target);
    }
}

#[test]
fn upload_lists_every_page_then_puts_standard_signed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("web.mp4");
    fs::write(&file, b"tiny web video").unwrap();
    let (base, seen) = mock(vec![listing(&[("clips/old.mp4", 1000)], Some("next/tok")), listing(&[("photos/a.jpg", 500)], None), reply(200, "")]);
    let c = r2(&base, dir.path(), 900_000);
    let rep = upload(&c, &file, "clips/hero loop.mp4", 9 * GB, false).unwrap();
    assert_eq!((rep.bytes, rep.used_before, rep.replaced, rep.dry_run), (14, 1500, false, false));
    assert!(rep.line().starts_with("Uploaded clips/hero loop.mp4"));
    let s = seen.lock().unwrap();
    assert_eq!(s.len(), 3);
    assert_eq!((s[0].method.as_str(), s[0].path(), s[0].query()), ("GET", "/site-clips", "list-type=2"));
    assert_eq!(s[1].query(), "continuation-token=next%2Ftok&list-type=2");
    let put = &s[2];
    assert_eq!((put.method.as_str(), put.path()), ("PUT", "/site-clips/clips/hero%20loop.mp4"));
    assert_eq!(put.body, b"tiny web video");
    assert_eq!(put.headers["x-amz-storage-class"], "STANDARD");
    assert_eq!(put.headers["content-type"], "video/mp4");
    assert_eq!(put.headers["x-amz-content-sha256"], sha256_hex(b"tiny web video"));
    let auth = &put.headers["authorization"];
    assert!(auth.starts_with(&format!("AWS4-HMAC-SHA256 Credential={KEY_ID}/")) && auth.contains("/auto/s3/aws4_request"), "{auth}");
    assert!(auth.contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class"), "{auth}");
    for r in s.iter() {
        assert!(!format!("{r:?}").contains(SECRET), "the secret never travels");
    }
    assert_never_public(&s);
    assert_eq!(c.ops.used().unwrap(), 3, "two LIST pages and one PUT");
}

#[test]
fn upload_past_the_size_cap_is_refused_after_one_list() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("web.jpg");
    fs::write(&file, vec![0u8; 101]).unwrap();
    let (base, seen) = mock(vec![listing(&[("clips/big.mp4", 900)], None)]);
    let c = r2(&base, dir.path(), 900_000);
    let e = upload(&c, &file, "photos/a.jpg", 1000, false).unwrap_err().to_string();
    assert!(e.contains("refused"), "{e}");
    assert_eq!(seen.lock().unwrap().len(), 1, "no PUT");
    assert_eq!(c.ops.used().unwrap(), 1);
    // 100 bytes fits exactly.
    fs::write(&file, vec![0u8; 100]).unwrap();
    let (base, seen) = mock(vec![listing(&[("clips/big.mp4", 900)], None), reply(200, "")]);
    upload(&r2(&base, dir.path(), 900_000), &file, "photos/a.jpg", 1000, false).unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn upload_past_the_ops_cap_sends_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("web.jpg");
    fs::write(&file, b"x").unwrap();
    let (base, seen) = mock(vec![]);
    let c = r2(&base, dir.path(), 1);
    let e = upload(&c, &file, "photos/a.jpg", 9 * GB, false).unwrap_err().to_string();
    assert!(e.contains("Class A") && e.contains("cap"), "{e}");
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(c.ops.used().unwrap(), 0);
}

#[test]
fn dry_run_only_lists() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("web.jpg");
    fs::write(&file, b"x").unwrap();
    let (base, seen) = mock(vec![listing(&[("photos/a.jpg", 5)], None)]);
    let rep = upload(&r2(&base, dir.path(), 900_000), &file, "photos/a.jpg", 9 * GB, true).unwrap();
    assert!(rep.dry_run && rep.replaced && rep.line().starts_with("Dry run") && rep.line().contains("replaces"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn big_files_go_in_parts_and_complete() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("web.mp4");
    fs::write(&file, b"0123456789A").unwrap();
    let etag = |e: &str| (200, vec![("ETag".to_string(), format!("\"{e}\""))], String::new());
    let (base, seen) = mock(vec![
        listing(&[], None),
        reply(200, "<InitiateMultipartUploadResult><Bucket>site-clips</Bucket><Key>clips/a.mp4</Key><UploadId>up/1</UploadId></InitiateMultipartUploadResult>"),
        etag("p1"),
        etag("p2"),
        etag("p3"),
        reply(200, "<CompleteMultipartUploadResult><Key>clips/a.mp4</Key></CompleteMultipartUploadResult>"),
    ]);
    let mut c = r2(&base, dir.path(), 900_000);
    c.single_put_max = 10;
    c.part_size = 4;
    upload(&c, &file, "clips/a.mp4", 9 * GB, false).unwrap();
    let s = seen.lock().unwrap();
    assert_eq!(s.len(), 6);
    assert_eq!((s[1].method.as_str(), s[1].query()), ("POST", "uploads="));
    assert_eq!(s[1].headers["x-amz-storage-class"], "STANDARD");
    let parts: Vec<(&str, &[u8])> = s[2..5].iter().map(|r| (r.query(), &r.body[..])).collect();
    assert_eq!(parts, vec![("partNumber=1&uploadId=up%2F1", &b"0123"[..]), ("partNumber=2&uploadId=up%2F1", b"4567"), ("partNumber=3&uploadId=up%2F1", b"89A")]);
    assert_eq!((s[5].method.as_str(), s[5].query()), ("POST", "uploadId=up%2F1"));
    let done = String::from_utf8_lossy(&s[5].body);
    assert!(done.contains("<PartNumber>1</PartNumber><ETag>&quot;p1&quot;</ETag>") && done.contains("<PartNumber>3</PartNumber><ETag>&quot;p3&quot;</ETag>"), "{done}");
    assert_never_public(&s);
    assert_eq!(c.ops.used().unwrap(), 1 + 1 + 3 + 1);
}

#[test]
fn a_failed_part_aborts_the_upload() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("web.mp4");
    fs::write(&file, b"0123456789A").unwrap();
    let (base, seen) = mock(vec![
        listing(&[], None),
        reply(200, "<InitiateMultipartUploadResult><UploadId>u1</UploadId></InitiateMultipartUploadResult>"),
        (200, vec![("ETag".into(), "\"p1\"".into())], String::new()),
        reply(403, "<Error><Code>AccessDenied</Code></Error>"),
        reply(204, ""),
    ]);
    let mut c = r2(&base, dir.path(), 900_000);
    c.single_put_max = 10;
    c.part_size = 4;
    let e = upload(&c, &file, "clips/a.mp4", 9 * GB, false).unwrap_err().to_string();
    assert!(e.contains("set r2-credentials"), "{e}");
    let s = seen.lock().unwrap();
    assert_eq!((s[4].method.as_str(), s[4].query()), ("DELETE", "uploadId=u1"));
    assert_eq!(c.ops.used().unwrap(), 4, "the abort is free");
}

#[test]
fn delete_and_exists_are_not_class_a() {
    let dir = tempfile::tempdir().unwrap();
    let (base, seen) = mock(vec![reply(200, ""), reply(404, ""), reply(204, "")]);
    let c = r2(&base, dir.path(), 900_000);
    assert!(c.exists("clips/a.mp4").unwrap());
    assert!(!c.exists("clips/b.mp4").unwrap());
    c.delete("clips/a.mp4").unwrap();
    let s = seen.lock().unwrap();
    assert_eq!(s.iter().map(|r| r.method.as_str()).collect::<Vec<_>>(), ["HEAD", "HEAD", "DELETE"]);
    assert_eq!(s[2].path(), "/site-clips/clips/a.mp4");
    assert_never_public(&s);
    assert_eq!(c.ops.used().unwrap(), 0);
}

#[test]
fn retries_count_as_requests_and_errors_are_mapped() {
    let dir = tempfile::tempdir().unwrap();
    let (base, seen) = mock(vec![reply(503, ""), listing(&[], None)]);
    let c = r2(&base, dir.path(), 900_000);
    assert!(c.list().unwrap().is_empty());
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(c.ops.used().unwrap(), 2, "a retried LIST is two requests");
    let (base, _) = mock(vec![reply(404, "<Error><Code>NoSuchBucket</Code></Error>")]);
    let e = r2(&base, dir.path(), 900_000).list().unwrap_err().to_string();
    assert!(e.contains("bucket not found"), "{e}");
}

#[test]
fn presigned_url_is_private_and_time_limited() {
    let dir = tempfile::tempdir().unwrap();
    let c = R2::new("https://00000000000000000000000000000000.r2.cloudflarestorage.com", "site-clips", creds(), Ops::new(dir.path().join("o.json"), 10, "2026-11"));
    let url = c.presign("clips/hero loop.mp4", 24 * 3600, "20261129T120000Z");
    assert!(url.starts_with("https://00000000000000000000000000000000.r2.cloudflarestorage.com/site-clips/clips/hero%20loop.mp4?X-Amz-Algorithm=AWS4-HMAC-SHA256&"), "{url}");
    assert!(url.contains("%2F20261129%2Fauto%2Fs3%2Faws4_request") && url.contains("X-Amz-Expires=86400") && url.contains("X-Amz-SignedHeaders=host"));
    let sig = url.rsplit_once("X-Amz-Signature=").unwrap().1;
    assert!(sig.len() == 64 && sig.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(!url.contains(SECRET));
    assert_eq!(c.ops.used().unwrap(), 0, "a link is made here; nothing is sent");
    assert!(!format!("{c:?}").contains(SECRET) && !format!("{c:?}").contains(KEY_ID));
}
