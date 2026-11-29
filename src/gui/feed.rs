//! From the engine to the windows: [`GuiUi`] takes events and questions on
//! the engine's thread and hands them to the event loop in order, in
//! batches, about 20 times a second at most while files are landing.
//! `emit` never blocks; the two questions block until the user answers.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::events::{Event, JobChoice, JobQuestion, Ui, WipeAnswer, WipeQuestion};

/// Longest a batch of `file_done` events waits before it is sent (~20/s).
pub const BATCH: Duration = Duration::from_millis(50);

/// What the web views get: one step of the run, with the time it happened.
/// The same list is replayed to a window opened mid-run.
#[derive(Clone, Debug, Serialize)]
pub struct Stamped {
    /// Milliseconds since 1970.
    pub at: u64,
    #[serde(flatten)]
    pub msg: Msg,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Msg {
    /// A run began (the history starts over).
    RunStart,
    Ev {
        e: Event,
    },
    /// The engine asks before clearing the drone.
    Wipe {
        q: WipeQuestion,
    },
    /// The engine asks what the flights were for.
    Jobs {
        qs: Vec<JobQuestion>,
    },
    /// The question was answered (or the panel closed): "wipe" or "jobs".
    /// For "jobs", what was picked per flight (same order as the question).
    Answered {
        which: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        jobs: Option<Vec<Option<JobChoice>>>,
    },
    /// The run is over; `error` when it stopped early.
    RunEnd {
        error: Option<String>,
    },
}

impl Stamped {
    pub fn now(msg: Msg) -> Self {
        Stamped { at: now_ms(), msg }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// What travels from the engine's side to the forwarding thread.
pub enum Item<T> {
    Ev(Stamped),
    /// Anything else for the event loop (questions, end of run); sent after
    /// every event before it.
    Other(T),
}

/// Forward items until every sender is gone: the frequent events
/// (`file_done`, `copy_progress`, `log`, `wipe_progress`) are held for up to `every` and sent
/// together; anything else flushes the batch and goes straight through, so
/// order is kept.
pub fn pump<T>(
    rx: Receiver<Item<T>>,
    every: Duration,
    mut batch_out: impl FnMut(Vec<Stamped>),
    mut other_out: impl FnMut(T),
) {
    let mut batch: Vec<Stamped> = Vec::new();
    let mut since = Instant::now();
    let mut flush = |batch: &mut Vec<Stamped>, since: &mut Instant| {
        if !batch.is_empty() {
            batch_out(std::mem::take(batch));
        }
        *since = Instant::now();
    };
    loop {
        let got = if batch.is_empty() {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(every.saturating_sub(since.elapsed()))
        };
        match got {
            Ok(Item::Ev(s)) => {
                let file = matches!(
                    s.msg,
                    Msg::Ev {
                        e: Event::FileDone { .. }
                            | Event::CopyProgress { .. }
                            | Event::Log { .. }
                            | Event::WipeProgress { .. }
                    }
                );
                if batch.is_empty() {
                    since = Instant::now();
                }
                batch.push(s);
                if !file || since.elapsed() >= every {
                    flush(&mut batch, &mut since);
                }
            }
            Ok(Item::Other(t)) => {
                flush(&mut batch, &mut since);
                other_out(t);
            }
            Err(RecvTimeoutError::Timeout) => flush(&mut batch, &mut since),
            Err(RecvTimeoutError::Disconnected) => {
                flush(&mut batch, &mut since);
                return;
            }
        }
    }
}

/// The questions, as the event loop receives them.
pub enum Ask {
    Wipe(WipeQuestion, Sender<WipeAnswer>),
    Jobs(Vec<JobQuestion>, Sender<Vec<Option<JobChoice>>>),
    /// The run is over (after its last event).
    End(Option<String>),
}

/// The engine's [`Ui`] for the menu-bar app.
pub struct GuiUi {
    tx: Sender<Item<Ask>>,
}

impl GuiUi {
    /// `batch_out` and `ask_out` run on a forwarding thread of their own.
    pub fn new(
        batch_out: impl FnMut(Vec<Stamped>) + Send + 'static,
        ask_out: impl FnMut(Ask) + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("ui-feed".into())
            .spawn(move || pump(rx, BATCH, batch_out, ask_out))
            .expect("spawning the ui-feed thread");
        GuiUi { tx }
    }

    /// Report the end of the run, after everything emitted before it.
    pub fn end(&self, error: Option<String>) {
        let _ = self.tx.send(Item::Other(Ask::End(error)));
    }
}

impl Ui for GuiUi {
    fn emit(&self, event: Event) {
        let _ = self.tx.send(Item::Ev(Stamped::now(Msg::Ev { e: event })));
    }

    fn confirm_wipe(&self, q: &WipeQuestion) -> WipeAnswer {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Item::Other(Ask::Wipe(q.clone(), tx))).is_err() {
            return WipeAnswer::Keep;
        }
        rx.recv().unwrap_or(WipeAnswer::Keep)
    }

    fn ask_jobs(&self, qs: &[JobQuestion]) -> Vec<Option<JobChoice>> {
        let (tx, rx) = mpsc::channel();
        if qs.is_empty()
            || self
                .tx
                .send(Item::Other(Ask::Jobs(qs.to_vec(), tx)))
                .is_err()
        {
            return vec![None; qs.len()];
        }
        let mut v = rx.recv().unwrap_or_default();
        v.resize(qs.len(), None);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Kind;
    use std::sync::{Arc, Mutex};

    fn file(n: usize) -> Event {
        Event::FileDone {
            dest: 0,
            flight: 0,
            name: format!("F_{n:04}.JPG"),
            kind: Kind::Photo,
            bytes: 1,
            done_files: n,
            done_bytes: n as u64,
            lat: None,
            lon: None,
            yaw: None,
            alt_m: None,
        }
    }

    #[test]
    fn file_events_are_batched_in_order() {
        let batches = Arc::new(Mutex::new(Vec::<Vec<Stamped>>::new()));
        let others = Arc::new(Mutex::new(Vec::<(usize, u8)>::new()));
        let (b, o) = (batches.clone(), others.clone());
        let (tx, rx) = mpsc::channel::<Item<u8>>();
        let seen = batches.clone();
        let t = std::thread::spawn(move || {
            pump(
                rx,
                Duration::from_millis(40),
                move |v| b.lock().unwrap().push(v),
                move |x| {
                    let n = seen.lock().unwrap().iter().map(Vec::len).sum();
                    o.lock().unwrap().push((n, x));
                },
            )
        });
        for n in 1..=500 {
            tx.send(Item::Ev(Stamped::now(Msg::Ev { e: file(n) })))
                .unwrap();
        }
        tx.send(Item::Other(7)).unwrap(); // must arrive after all 500
        for n in 501..=510 {
            tx.send(Item::Ev(Stamped::now(Msg::Ev { e: file(n) })))
                .unwrap();
        }
        // The tail goes out on its own (after 40 ms); wait for it, however slow the machine.
        let total = || batches.lock().unwrap().iter().map(Vec::len).sum::<usize>();
        let give_up = Instant::now() + Duration::from_secs(10);
        while total() < 510 && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(total(), 510);
        tx.send(Item::Ev(Stamped::now(Msg::Ev {
            e: Event::Finished {
                safe_to_unplug: true,
            },
        })))
        .unwrap();
        drop(tx);
        t.join().unwrap();

        let batches = batches.lock().unwrap();
        let all: Vec<usize> = batches
            .iter()
            .flatten()
            .filter_map(|s| match &s.msg {
                Msg::Ev {
                    e: Event::FileDone { done_files, .. },
                } => Some(*done_files),
                _ => None,
            })
            .collect();
        assert_eq!(all, (1..=510).collect::<Vec<_>>());
        assert!(
            batches.len() < 50,
            "{} batches for 511 events",
            batches.len()
        );
        assert_eq!(*others.lock().unwrap(), vec![(500, 7)]);
        assert!(matches!(
            batches.last().unwrap()[0].msg,
            Msg::Ev {
                e: Event::Finished { .. }
            }
        ));
    }

    #[test]
    fn questions_block_until_answered_and_default_when_dropped() {
        let ui = GuiUi::new(
            |_| {},
            |a| match a {
                Ask::Wipe(_, tx) => tx.send(WipeAnswer::Clear { always: true }).unwrap(),
                Ask::Jobs(qs, tx) => tx
                    .send(vec![
                        Some(JobChoice {
                            library: true,
                            ..Default::default()
                        });
                        qs.len() + 1
                    ])
                    .unwrap(),
                Ask::End(_) => {}
            },
        );
        let q = WipeQuestion {
            files: 1,
            bytes: 1,
            photos: 1,
            videos: 0,
            flights: 1,
            checked: vec![],
            kept: vec![],
        };
        assert_eq!(ui.confirm_wipe(&q), WipeAnswer::Clear { always: true });
        let jq = JobQuestion {
            flight: Default::default(),
            preset: Default::default(),
            recent_clients: vec![],
        };
        assert_eq!(ui.ask_jobs(&[jq.clone(), jq.clone()]).len(), 2);

        // A window that goes away without answering means Keep / later.
        let ui = GuiUi::new(|_| {}, drop);
        assert_eq!(ui.confirm_wipe(&q), WipeAnswer::Keep);
        assert_eq!(ui.ask_jobs(&[jq]), vec![None]);
    }

    #[test]
    fn messages_serialise_flat() {
        let s = Stamped {
            at: 5,
            msg: Msg::Ev {
                e: Event::Finished {
                    safe_to_unplug: true,
                },
            },
        };
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(
            j,
            r#"{"at":5,"t":"ev","e":{"type":"finished","safe_to_unplug":true}}"#
        );
    }
}
