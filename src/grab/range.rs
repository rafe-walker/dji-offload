//! HTTP `Range` for the preview video: WebKit asks for `bytes=0-` and then
//! for pieces as it plays and seeks. wry hands the whole response body over
//! in one go, so each reply is capped at [`MAX_SLICE`]; a shorter range than
//! asked for is normal HTTP and the player simply asks again.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Largest body sent for one request (4 MiB).
pub const MAX_SLICE: u64 = 4 * 1024 * 1024;
/// A file this small is sent whole when no range is asked for.
const WHOLE_UP_TO: u64 = 16 * 1024 * 1024;

/// What to send back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// 200: the whole file.
    Full { total: u64 },
    /// 206: bytes `start..=end` of `total`.
    Partial { start: u64, end: u64, total: u64 },
    /// 416: the range is past the end.
    Unsatisfiable { total: u64 },
}

/// The first range of a `Range: bytes=...` header, as inclusive offsets into a
/// file of `total` bytes. `None` when the header is not a byte range we
/// understand (it is then ignored, as HTTP allows); `Some(Err)` when it asks
/// for nothing that exists.
pub fn parse(header: &str, total: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header
        .trim()
        .strip_prefix("bytes=")?
        .split(',')
        .next()?
        .trim();
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    let num = |s: &str| -> Option<u64> {
        (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    if a.is_empty() {
        // bytes=-N: the last N bytes.
        let n = num(b)?;
        if n == 0 || total == 0 {
            return Some(Err(()));
        }
        return Some(Ok((total.saturating_sub(n), total - 1)));
    }
    let start = num(a)?;
    let end = if b.is_empty() { None } else { Some(num(b)?) };
    if end.is_some_and(|e| e < start) {
        return None;
    }
    if start >= total {
        return Some(Err(()));
    }
    let end = end.unwrap_or(total - 1);
    Some(Ok((start, end.min(total - 1))))
}

/// The reply for a request with this `Range` header (if any), at most `cap`
/// bytes long.
pub fn plan(total: u64, header: Option<&str>, cap: u64) -> Reply {
    let cap = cap.max(1);
    match header.and_then(|h| parse(h, total)) {
        Some(Ok((start, end))) => Reply::Partial {
            start,
            end: end.min(start + cap - 1),
            total,
        },
        Some(Err(())) => Reply::Unsatisfiable { total },
        None if total <= WHOLE_UP_TO.max(cap) => Reply::Full { total },
        // No range on a big file: start it off; the player asks for the rest.
        None => Reply::Partial {
            start: 0,
            end: cap - 1,
            total,
        },
    }
}

impl Reply {
    pub fn status(&self) -> u16 {
        match self {
            Reply::Full { .. } => 200,
            Reply::Partial { .. } => 206,
            Reply::Unsatisfiable { .. } => 416,
        }
    }

    /// (offset, length) of the body.
    pub fn span(&self) -> (u64, u64) {
        match *self {
            Reply::Full { total } => (0, total),
            Reply::Partial { start, end, .. } => (start, end - start + 1),
            Reply::Unsatisfiable { .. } => (0, 0),
        }
    }

    /// Headers besides Content-Type (Content-Length is set by the web view
    /// from the body, but is included for completeness).
    pub fn headers(&self) -> Vec<(&'static str, String)> {
        let mut h = vec![("Accept-Ranges", "bytes".to_string())];
        match *self {
            Reply::Full { total } => h.push(("Content-Length", total.to_string())),
            Reply::Partial { start, end, total } => {
                h.push(("Content-Range", format!("bytes {start}-{end}/{total}")));
                h.push(("Content-Length", (end - start + 1).to_string()));
            }
            Reply::Unsatisfiable { total } => h.push(("Content-Range", format!("bytes */{total}"))),
        }
        h
    }
}

/// `len` bytes of `path` from `start`.
pub fn read(path: &Path, start: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(len as usize);
    f.take(len).read_to_end(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_forms() {
        assert_eq!(parse("bytes=0-", 1000), Some(Ok((0, 999))));
        assert_eq!(parse("bytes=0-1", 1000), Some(Ok((0, 1))));
        assert_eq!(parse("bytes=500-2000", 1000), Some(Ok((500, 999))));
        assert_eq!(parse(" bytes=10-20, 30-40 ", 1000), Some(Ok((10, 20))));
        assert_eq!(parse("bytes=-100", 1000), Some(Ok((900, 999))));
        assert_eq!(parse("bytes=-5000", 1000), Some(Ok((0, 999))));
        assert_eq!(parse("bytes=1000-", 1000), Some(Err(())));
        assert_eq!(parse("bytes=-0", 1000), Some(Err(())));
        assert_eq!(parse("bytes=0-", 0), Some(Err(())));
        for bad in [
            "items=0-1",
            "bytes=a-b",
            "bytes=5-2",
            "bytes=",
            "bytes=+1-2",
            "bytes=1",
        ] {
            assert_eq!(parse(bad, 1000), None, "{bad}");
        }
    }

    #[test]
    fn replies_are_capped() {
        let total = 100 * 1024 * 1024;
        let r = plan(total, Some("bytes=0-"), MAX_SLICE);
        assert_eq!(
            r,
            Reply::Partial {
                start: 0,
                end: MAX_SLICE - 1,
                total
            }
        );
        assert_eq!(r.status(), 206);
        assert_eq!(r.span(), (0, MAX_SLICE));
        assert!(r.headers().contains(&(
            "Content-Range",
            format!("bytes 0-{}/{total}", MAX_SLICE - 1)
        )));
        // a small range inside the cap is served as asked
        assert_eq!(plan(total, Some("bytes=10-19"), MAX_SLICE).span(), (10, 10));
        // the tail
        let r = plan(total, Some("bytes=-10"), MAX_SLICE);
        assert_eq!(
            r,
            Reply::Partial {
                start: total - 10,
                end: total - 1,
                total
            }
        );
        // past the end
        let r = plan(total, Some("bytes=999999999999-"), MAX_SLICE);
        assert_eq!((r.status(), r.span()), (416, (0, 0)));
        assert!(
            r.headers()
                .contains(&("Content-Range", format!("bytes */{total}")))
        );
        // no range: small files whole, big ones start off with a slice
        assert_eq!(plan(5000, None, MAX_SLICE), Reply::Full { total: 5000 });
        assert_eq!(
            plan(5000, Some("lines=1-2"), MAX_SLICE),
            Reply::Full { total: 5000 }
        );
        assert_eq!(plan(total, None, MAX_SLICE).status(), 206);
        assert!(
            plan(5000, None, MAX_SLICE)
                .headers()
                .contains(&("Accept-Ranges", "bytes".into()))
        );
    }

    #[test]
    fn slices_read_the_right_bytes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v.mp4");
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let r = plan(data.len() as u64, Some("bytes=1000-"), 4096);
        let (at, len) = r.span();
        let got = read(&p, at, len).unwrap();
        assert_eq!(got, data[1000..1000 + 4096]);
        // the end of the file is short
        let got = read(&p, 9990, 4096).unwrap();
        assert_eq!(got, data[9990..]);
    }
}
