//! What tells open pages that the vault may have changed.
//!
//! loomd's events have no ids and cannot be sent again, so nothing here passes one on. Whatever
//! arrives, and every new connection, raises a version instead. Each page carries the version it
//! was made from, and fetches itself again when it hears of another.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::stream::{self, Stream};
use serde::Serialize;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::watch;

use super::connection::Connection;

/// How long without another event ends a burst of them.
const QUIET: Duration = Duration::from_millis(200);
/// How long a burst is gathered at most, for a change shows within two seconds.
const BURST: Duration = Duration::from_secs(1);
/// The first pause before connecting again, which doubles up to the longest.
const PAUSE: Duration = Duration::from_millis(100);
const LONGEST_PAUSE: Duration = Duration::from_secs(2);

/// What an open page is told.
#[derive(Clone, Serialize)]
struct News {
    version: String,
    /// Whether loomd is there.
    loomd: bool,
}

/// The version of the vault, and whether loomd is there to be asked for it.
pub(super) struct Live {
    /// This run of the server, so that a version from another one is never taken for current.
    run: String,
    count: watch::Sender<(u64, bool)>,
}

impl Live {
    pub(super) fn new() -> Live {
        Live {
            run: ulid::Ulid::generate().to_string(),
            count: watch::Sender::new((0, false)),
        }
    }

    /// The version a page that is made now has, read before the page asks loomd for anything.
    pub(super) fn version(&self) -> String {
        self.name(self.count.borrow().0)
    }

    fn name(&self, count: u64) -> String {
        format!("{}-{count}", self.run)
    }

    /// The news of now, and then of each change. A listener that is slow misses all but the last.
    pub(super) fn listen(
        self: Arc<Self>,
    ) -> Sse<impl Stream<Item = Result<Event, Infallible>> + use<>> {
        let mut changes = self.count.subscribe();
        changes.mark_changed();
        let news = stream::unfold((self, changes), async |(live, mut changes)| {
            changes.changed().await.ok()?;
            let (count, loomd) = *changes.borrow_and_update();
            let version = live.name(count);
            let news = serde_json::to_string(&News { version, loomd }).ok()?;
            Some((Ok(Event::default().data(news)), (live, changes)))
        });
        Sse::new(news).keep_alive(KeepAlive::default())
    }

    fn raise(&self) {
        self.count.send_modify(|(count, loomd)| {
            *count += 1;
            *loomd = true;
        });
    }

    fn lose_loomd(&self) {
        self.count
            .send_if_modified(|(_, loomd)| std::mem::replace(loomd, false));
    }

    /// Follows loomd's events over a `connection` of its own for as long as the process runs. It
    /// blocks, so it has a thread to itself.
    pub(super) fn follow(&self, connection: &Arc<Connection>, runtime: &Handle) {
        let mut pause = PAUSE;
        loop {
            if let Ok(events) = runtime.block_on(connection.subscribe()) {
                pause = PAUSE;
                self.raise();
                while gather(&events) {
                    self.raise();
                }
            }
            self.lose_loomd();
            std::thread::sleep(pause);
            pause = LONGEST_PAUSE.min(pause * 2);
        }
    }
}

/// Waits for an event and the ones that follow it closely. False when the connection has closed.
fn gather(events: &Receiver<Value>) -> bool {
    if events.recv().is_err() {
        return false;
    }
    let end = Instant::now() + BURST;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match events.recv_timeout(QUIET.min(left)) {
            Ok(_) if !left.is_zero() => {}
            Err(RecvTimeoutError::Disconnected) => return false,
            _ => return true,
        }
    }
}
