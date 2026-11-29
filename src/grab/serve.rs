//! What the Still Grabber window asks its `stills://` scheme for, and the
//! one-deep queue for exact preview frames.
//!
//! Paths name clips and stills by number only; nothing in a URL is ever used
//! as a file path, so the page can only read what this session listed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// The scheme the window is served from.
pub const SCHEME: &str = "stills";
/// The page's address.
pub const PAGE_URL: &str = "stills://localhost/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The page itself.
    Page,
    /// The preview video of clip `n` (Range requests).
    Proxy(usize),
    /// The filmstrip sprite of clip `n`.
    Strip(usize),
    /// Exact frame `n` of clip `clip`'s original, `w` pixels wide.
    Frame {
        clip: usize,
        n: u64,
        w: u32,
    },
    /// The thumbnail of grabbed still `gid`.
    Thumb(u64),
    Missing,
}

fn query_num(query: Option<&str>, key: &str) -> Option<u64> {
    query?.split('&').find_map(|kv| {
        kv.split_once('=')
            .filter(|(k, _)| *k == key)
            .and_then(|(_, v)| v.parse().ok())
    })
}

/// Route a request by its URL path (`/proxy/3`) and query (`w=1280&s=7`).
pub fn route(path: &str, query: Option<&str>) -> Route {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let num = |s: &str| -> Option<u64> {
        (!s.is_empty() && s.len() <= 12 && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    match parts.as_slice() {
        [""] | ["index.html"] => Route::Page,
        ["proxy", i] => num(i)
            .map(|i| Route::Proxy(i as usize))
            .unwrap_or(Route::Missing),
        ["strip", i] => num(i)
            .map(|i| Route::Strip(i as usize))
            .unwrap_or(Route::Missing),
        ["thumb", g] => num(g).map(Route::Thumb).unwrap_or(Route::Missing),
        ["frame", c, n] => match (num(c), num(n)) {
            (Some(c), Some(n)) => {
                let w = query_num(query, "w").unwrap_or(1280).clamp(320, 2560) as u32;
                Route::Frame {
                    clip: c as usize,
                    n,
                    w,
                }
            }
            _ => Route::Missing,
        },
        _ => Route::Missing,
    }
}

/// Holds at most one waiting job: a newer one replaces it. Holding the arrow
/// key asks for many frames; only the last one is worth decoding.
pub struct LatestSlot<T> {
    slot: Mutex<Option<T>>,
    cv: Condvar,
}

impl<T> Default for LatestSlot<T> {
    fn default() -> Self {
        LatestSlot {
            slot: Mutex::new(None),
            cv: Condvar::new(),
        }
    }
}

impl<T> LatestSlot<T> {
    /// Queue `v`; returns the job it replaced, which will never run.
    pub fn put(&self, v: T) -> Option<T> {
        let old = self
            .slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(v);
        self.cv.notify_one();
        old
    }

    /// The next job, waiting for one; `None` once `stop` is set.
    pub fn take(&self, stop: &AtomicBool) -> Option<T> {
        let mut g = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(v) = g.take() {
                return Some(v);
            }
            g = self
                .cv
                .wait_timeout(g, Duration::from_millis(250))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Wake waiters (after setting their stop flag).
    pub fn wake(&self) {
        self.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn routes() {
        assert_eq!(route("/", None), Route::Page);
        assert_eq!(route("", None), Route::Page);
        assert_eq!(route("/index.html", None), Route::Page);
        assert_eq!(route("/proxy/3", None), Route::Proxy(3));
        assert_eq!(route("/strip/0", Some("v=2")), Route::Strip(0));
        assert_eq!(route("/thumb/17", None), Route::Thumb(17));
        assert_eq!(
            route("/frame/2/4346", Some("w=1600&s=9")),
            Route::Frame {
                clip: 2,
                n: 4346,
                w: 1600
            }
        );
        assert_eq!(
            route("/frame/2/4346", None),
            Route::Frame {
                clip: 2,
                n: 4346,
                w: 1280
            }
        );
        assert_eq!(
            route("/frame/2/4346", Some("w=99999")),
            Route::Frame {
                clip: 2,
                n: 4346,
                w: 2560
            }
        );
        assert_eq!(
            route("/frame/2/4346", Some("w=1")),
            Route::Frame {
                clip: 2,
                n: 4346,
                w: 320
            }
        );
        for bad in [
            "/proxy/",
            "/proxy/-1",
            "/proxy/../../etc/passwd",
            "/proxy/1/2",
            "/strip/x",
            "/frame/1",
            "/frame/a/1",
            "/thumb/9999999999999",
            "/Users/me/x.MP4",
            "/proxy/%2e%2e",
        ] {
            assert_eq!(route(bad, None), Route::Missing, "{bad}");
        }
    }

    #[test]
    fn newest_job_wins() {
        let s = LatestSlot::default();
        assert_eq!(s.put(1), None);
        assert_eq!(s.put(2), Some(1));
        assert_eq!(s.put(3), Some(2));
        let stop = AtomicBool::new(false);
        assert_eq!(s.take(&stop), Some(3));
        // a waiting worker gets the next one, and stops when told
        let s = Arc::new(LatestSlot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (s2, st2) = (s.clone(), stop.clone());
        let h = std::thread::spawn(move || {
            let mut got = Vec::new();
            while let Some(v) = s2.take(&st2) {
                got.push(v);
            }
            got
        });
        std::thread::sleep(Duration::from_millis(50));
        s.put(7);
        std::thread::sleep(Duration::from_millis(100));
        stop.store(true, Ordering::Relaxed);
        s.wake();
        assert_eq!(h.join().unwrap(), vec![7]);
    }
}
