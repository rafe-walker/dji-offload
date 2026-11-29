//! The "Morning drafts" window: the latest review the overnight job wrote,
//! with a thumbs up/down and an optional note on every draft and still.
//!
//! Served from the `morning://` scheme like the Still Grabber's `stills://`:
//! the page, and files by number (only the files the review lists, never a
//! path from the page). The page has a strict CSP and builds no markup from
//! text (see [`crate::nightly::review`]). A vote becomes one plain-English
//! line in `taste.md`.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use tao::dpi::LogicalSize;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use wry::http::{Request, Response};
use wry::{RequestAsyncResponder, WebView, WebViewBuilder};

use super::UserEvent;
use crate::config::{Config, state_dir};
use crate::grab::range;
use crate::macos;
use crate::nightly::review::{self, Mode, Review, Route};
use crate::nightly::taste;

struct Shared {
    dir: PathBuf,
    review: Review,
    assets: Vec<String>,
    page: String,
}

pub struct Morning {
    shared: Arc<Shared>,
    window: Window,
    _view: WebView,
}

fn respond(
    r: RequestAsyncResponder,
    status: u16,
    ctype: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) {
    let mut b = Response::builder()
        .status(status)
        .header("Content-Type", ctype)
        .header("Cache-Control", "no-store");
    for (k, v) in headers {
        if *k != "Content-Length" {
            b = b.header(*k, v.as_str());
        }
    }
    match b.body(Cow::Owned(body)) {
        Ok(resp) => r.respond(resp),
        Err(_) => r.respond(
            Response::builder()
                .status(500)
                .body(Cow::Borrowed(&[][..]))
                .unwrap_or_default(),
        ),
    }
}

fn content_type(rel: &str) -> &'static str {
    match rel
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

fn serve(sh: &Arc<Shared>, req: Request<Vec<u8>>, r: RequestAsyncResponder) {
    match review::route(req.uri().path()) {
        Route::Page => respond(
            r,
            200,
            "text/html; charset=utf-8",
            &[],
            sh.page.clone().into_bytes(),
        ),
        Route::Asset(n) if n < sh.assets.len() => {
            let rel = sh.assets[n].clone();
            let path = sh.dir.join(&rel);
            let range_header = req
                .headers()
                .get("range")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            std::thread::spawn(move || {
                let total = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let plan = range::plan(total, range_header.as_deref(), range::MAX_SLICE);
                let (at, len) = plan.span();
                match range::read(&path, at, len) {
                    Ok(body) => {
                        respond(r, plan.status(), content_type(&rel), &plan.headers(), body)
                    }
                    Err(_) => respond(r, 404, "text/plain", &[], Vec::new()),
                }
            });
        }
        _ => respond(r, 404, "text/plain", &[], Vec::new()),
    }
}

impl Morning {
    /// Open the window on the newest review; `None` (with a notification)
    /// when the job has not made one yet.
    pub fn open(
        target: &EventLoopWindowTarget<UserEvent>,
        proxy: &EventLoopProxy<UserEvent>,
    ) -> Result<Option<Morning>> {
        let cfg = Config::load().unwrap_or_default();
        let Some((dir, review)) = review::latest(&cfg.drafts_root()) else {
            macos::notify(
                "Morning drafts",
                "No drafts yet. Run `dji-offload nightly`, or `dji-offload install --nightly` to make them overnight.",
            );
            return Ok(None);
        };
        let assets = review.assets();
        let page = review::render(&review, Mode::App);
        let shared = Arc::new(Shared {
            dir,
            review,
            assets,
            page,
        });
        let window = WindowBuilder::new()
            .with_title("Morning drafts")
            .with_inner_size(LogicalSize::new(1100.0, 820.0))
            .with_min_inner_size(LogicalSize::new(700.0, 500.0))
            .build(target)?;
        let p = proxy.clone();
        let sh = shared.clone();
        let view = WebViewBuilder::new()
            .with_asynchronous_custom_protocol(review::SCHEME.into(), move |_id, req, r| {
                serve(&sh, req, r)
            })
            .with_url(review::PAGE_URL)
            .with_devtools(cfg!(debug_assertions))
            .with_accept_first_mouse(true)
            .with_ipc_handler(move |req| {
                let _ = p.send_event(UserEvent::Morning(req.body().clone()));
            })
            .build(&window)
            .context("opening the Morning drafts window")?;
        window.set_visible(true);
        window.set_focus();
        Ok(Some(Morning {
            shared,
            window,
            _view: view,
        }))
    }

    pub fn is(&self, id: tao::window::WindowId) -> bool {
        self.window.id() == id
    }

    pub fn close(&mut self) {
        self.window.set_visible(false);
    }

    /// A vote from the page: one line into `taste.md`.
    pub fn on_ipc(&mut self, body: &str) {
        let result = taste::vote_line(&self.shared.review, body).and_then(|line| {
            let path = crate::ai::cmd::taste_path(&state_dir()?);
            taste::append(&path, &line)
        });
        if let Err(e) = result {
            macos::notify(
                "Morning drafts",
                &format!("Could not save that vote: {e:#}"),
            );
        }
    }
}
