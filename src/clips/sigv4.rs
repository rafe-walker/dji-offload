//! AWS Signature Version 4, just enough for S3-style requests to R2
//! (header-signed requests and presigned GET URLs). Checked against AWS's
//! published examples in `tests.rs`.

use sha2::{Digest, Sha256};

/// SHA-256 of an empty body.
pub const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

pub fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// HMAC-SHA256 (RFC 2104), block size 64.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

/// RFC 3986 percent-encoding: unreserved characters stay, everything else is
/// `%XX` (upper-case). With `keep_slash`, `/` stays too (object key paths).
pub fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `k=v&k=v`, encoded and sorted the way SigV4 wants it (also used as the
/// real query string, so what is signed is what is sent).
pub fn canonical_query(params: &[(String, String)]) -> String {
    let mut enc: Vec<(String, String)> = params.iter().map(|(k, v)| (uri_encode(k, false), uri_encode(v, false))).collect();
    enc.sort();
    enc.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

/// The key and where it is used. `Debug` never shows the secret.
#[derive(Clone)]
pub struct Creds {
    pub access_key_id: String,
    pub secret: String,
}

impl std::fmt::Debug for Creds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Creds {{ [hidden] }}")
    }
}

pub struct Scope<'a> {
    pub region: &'a str,
    pub service: &'a str,
    /// `YYYYMMDDTHHMMSSZ`.
    pub amz_date: &'a str,
}

impl Scope<'_> {
    fn date(&self) -> &str {
        &self.amz_date[..8]
    }
    fn string(&self) -> String {
        format!("{}/{}/{}/aws4_request", self.date(), self.region, self.service)
    }
}

/// One request to sign. `path` is already URI-encoded; `query` is raw pairs;
/// `headers` must include `host` (and `x-amz-date` / `x-amz-content-sha256`
/// for header signing). Names may be any case.
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a [(String, String)],
    pub headers: &'a [(String, String)],
    pub payload_sha256: &'a str,
}

/// `(canonical headers, signed header list)`.
fn canonical_headers(headers: &[(String, String)]) -> (String, String) {
    let mut h: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.split_whitespace().collect::<Vec<_>>().join(" "))).collect();
    h.sort();
    let mut merged: Vec<(String, String)> = Vec::new();
    for (k, v) in h {
        match merged.last_mut() {
            Some((lk, lv)) if *lk == k => {
                lv.push(',');
                lv.push_str(&v);
            }
            _ => merged.push((k, v)),
        }
    }
    let canon = merged.iter().map(|(k, v)| format!("{k}:{v}\n")).collect::<String>();
    let signed = merged.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    (canon, signed)
}

pub fn canonical_request(r: &Request) -> (String, String) {
    let (canon, signed) = canonical_headers(r.headers);
    (format!("{}\n{}\n{}\n{}\n{}\n{}", r.method, r.path, canonical_query(r.query), canon, signed, r.payload_sha256), signed)
}

pub fn string_to_sign(scope: &Scope, canonical_request: &str) -> String {
    format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", scope.amz_date, scope.string(), sha256_hex(canonical_request.as_bytes()))
}

pub fn signing_key(secret: &str, scope: &Scope) -> [u8; 32] {
    let k = hmac_sha256(format!("AWS4{secret}").as_bytes(), scope.date().as_bytes());
    let k = hmac_sha256(&k, scope.region.as_bytes());
    let k = hmac_sha256(&k, scope.service.as_bytes());
    hmac_sha256(&k, b"aws4_request")
}

pub fn signature(creds: &Creds, scope: &Scope, r: &Request) -> (String, String) {
    let (cr, signed) = canonical_request(r);
    let sts = string_to_sign(scope, &cr);
    (hex(&hmac_sha256(&signing_key(&creds.secret, scope), sts.as_bytes())), signed)
}

/// The `Authorization` header value.
pub fn authorization(creds: &Creds, scope: &Scope, r: &Request) -> String {
    let (sig, signed) = signature(creds, scope, r);
    format!("AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={signed}, Signature={sig}", creds.access_key_id, scope.string())
}

/// A presigned URL's query string (everything after `?`): only `host` is
/// signed and the payload is `UNSIGNED-PAYLOAD`.
pub fn presign_query(creds: &Creds, scope: &Scope, method: &str, path: &str, host: &str, extra: &[(String, String)], expires_secs: u64) -> String {
    let mut q: Vec<(String, String)> = extra.to_vec();
    q.push(("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()));
    q.push(("X-Amz-Credential".into(), format!("{}/{}", creds.access_key_id, scope.string())));
    q.push(("X-Amz-Date".into(), scope.amz_date.into()));
    q.push(("X-Amz-Expires".into(), expires_secs.to_string()));
    q.push(("X-Amz-SignedHeaders".into(), "host".into()));
    let headers = [("host".to_string(), host.to_string())];
    let (sig, _) = signature(creds, scope, &Request { method, path, query: &q, headers: &headers, payload_sha256: "UNSIGNED-PAYLOAD" });
    format!("{}&X-Amz-Signature={sig}", canonical_query(&q))
}
