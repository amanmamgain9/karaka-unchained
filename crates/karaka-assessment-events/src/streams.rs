//! The open event streams: each worker's, and each player's browsers'.
//! (Play This Life: `index.mjs`, `workers`, `browsers`, `send`, `sendTo`,
//! `wake` and `stream`.)

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONTENT_TYPE, HeaderValue};
use karaka_webserver::{Response, body};
use tokio::sync::mpsc;
use tokio::time::Instant;

/// How often an open stream gets a comment, so proxies keep it.
/// (`HEARTBEAT_MS`.)
pub const HEARTBEAT: Duration = Duration::from_secs(25);

/// The most streams one player may hold open. (`STREAMS_PER_PLAYER`.)
pub const STREAMS_PER_PLAYER: usize = 10;

/// What a worker is woken with.
pub const WORK: &str = r#"{"work":true}"#;

type Stream = (u64, mpsc::UnboundedSender<String>);

/// Every open stream, and whether the doorbell is listening.
#[derive(Default)]
pub struct Streams {
    workers: Mutex<Vec<Stream>>,
    browsers: Mutex<HashMap<String, Vec<Stream>>>,
    /// Set by the doorbell's first `LISTEN`, and kept: workers get the
    /// doorbell only while it holds, and are refused (503) before.
    listening: AtomicBool,
    ids: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `data: <data>`, one SSE event. (`send`.)
fn event(data: &str) -> String {
    format!("data: {data}\n\n")
}

impl Streams {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Wakes every worker. (`wake`.)
    pub fn wake(&self) {
        for (_, stream) in lock(&self.workers).iter() {
            let _ = stream.send(event(WORK));
        }
    }

    /// Sends `data` to every stream of `player`. (`sendTo`.)
    pub fn send_to(&self, player: &str, data: &str) {
        if let Some(streams) = lock(&self.browsers).get(player) {
            for (_, stream) in streams {
                let _ = stream.send(event(data));
            }
        }
    }

    pub fn is_listening(&self) -> bool {
        self.listening.load(Ordering::SeqCst)
    }

    /// Marks the doorbell listening, and says whether it was before: what
    /// the doorbell calls at each `LISTEN`.
    pub fn listened(&self) -> bool {
        self.listening.swap(true, Ordering::SeqCst)
    }

    /// How many workers, and how many of `player`'s browsers, are open.
    pub fn open(&self, player: &str) -> (usize, usize) {
        (
            lock(&self.workers).len(),
            lock(&self.browsers).get(player).map_or(0, Vec::len),
        )
    }

    /// A worker's stream.
    pub(crate) fn open_worker(self: &Arc<Self>) -> Response {
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = mpsc::unbounded_channel();
        lock(&self.workers).push((id, send));
        let me = Arc::downgrade(self);
        self.stream(receive, move || {
            if let Some(streams) = me.upgrade() {
                lock(&streams.workers).retain(|(known, _)| *known != id);
            }
        })
    }

    /// A stream for one of `player`'s browsers, or `None` when the player
    /// holds [`STREAMS_PER_PLAYER`] already.
    pub(crate) fn open_browser(self: &Arc<Self>, player: &str) -> Option<Response> {
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = mpsc::unbounded_channel();
        {
            let mut browsers = lock(&self.browsers);
            let streams = browsers.entry(player.to_owned()).or_default();
            if streams.len() >= STREAMS_PER_PLAYER {
                if streams.is_empty() {
                    browsers.remove(player);
                }
                return None;
            }
            streams.push((id, send));
        }
        let me: Weak<Self> = Arc::downgrade(self);
        let player = player.to_owned();
        Some(self.stream(receive, move || {
            if let Some(streams) = me.upgrade() {
                let mut browsers = lock(&streams.browsers);
                if let Some(open) = browsers.get_mut(&player) {
                    open.retain(|(known, _)| *known != id);
                    if open.is_empty() {
                        browsers.remove(&player);
                    }
                }
            }
        }))
    }

    /// An SSE response: `: open`, then each event sent to it and a `: `
    /// comment every [`HEARTBEAT`], until the client leaves, which runs
    /// `closed`. (`stream`.)
    fn stream(
        &self,
        mut receive: mpsc::UnboundedReceiver<String>,
        closed: impl FnOnce() + Send + 'static,
    ) -> Response {
        let (sender, stream_body) = body::channel(16);
        tokio::spawn(async move {
            let mut heartbeat = tokio::time::interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
            if sender.send(Bytes::from_static(b": open\n\n")).await.is_ok() {
                loop {
                    let chunk = tokio::select! {
                        chunk = receive.recv() => match chunk {
                            Some(chunk) => Bytes::from(chunk),
                            None => break,
                        },
                        _ = heartbeat.tick() => Bytes::from_static(b": \n\n"),
                        () = sender.closed() => break,
                    };
                    if sender.send(chunk).await.is_err() {
                        break;
                    }
                }
            }
            closed();
        });
        let mut response = Response::new(stream_body);
        let headers = response.headers_mut();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        response
    }
}

impl std::fmt::Debug for Streams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Streams")
            .field("workers", &lock(&self.workers).len())
            .field("players", &lock(&self.browsers).len())
            .field("listening", &self.is_listening())
            .finish()
    }
}
