//! A client for loomd's socket, shared by the `loom` CLI and `loom mcp`.
//!
//! One connection carries both responses and, after `subscribe`, events. A reader thread hands
//! each response to the call waiting on its id and queues events for [`Client::events`].

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

use serde_json::{Value, json};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Paths(#[from] crate::paths::Error),
    #[error("cannot connect to loomd at {}: {source}", socket.display())]
    Connect {
        socket: PathBuf,
        source: std::io::Error,
    },
    #[error("talking to loomd: {0}")]
    Io(#[from] std::io::Error),
    #[error("loomd closed the connection")]
    Closed,
    /// The JSON-RPC error loomd answered with; `PROTOCOL.md` lists the codes.
    #[error("{message}")]
    Rpc { code: i64, message: String },
}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Client {
    writer: Mutex<UnixStream>,
    /// The same connection outside the writer's lock, so `close` works while a write is stuck.
    socket: UnixStream,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    events: Mutex<Option<Receiver<Value>>>,
}

/// What the reader thread shares with the client.
#[derive(Default)]
struct Shared {
    pending: Mutex<Pending>,
    /// Notified when the connection closes.
    closed: Condvar,
    queued: AtomicU64,
}

/// The calls waiting for a response. `closed` is when the reader stopped, so a new call fails
/// instead of waiting forever.
#[derive(Default)]
struct Pending {
    waiting: HashMap<u64, Sender<Result<Value>>>,
    closed: Option<SystemTime>,
}

impl Client {
    pub fn connect(socket: &Path) -> Result<Client> {
        let writer = UnixStream::connect(socket).map_err(|source| Error::Connect {
            socket: socket.to_owned(),
            source,
        })?;
        let reader = BufReader::new(writer.try_clone()?);
        let stream = writer.try_clone()?;
        let shared = Arc::new(Shared::default());
        let (events_tx, events) = mpsc::channel();
        let reading = Arc::clone(&shared);
        std::thread::spawn(move || read(reader, &reading, &events_tx));
        Ok(Client {
            writer: Mutex::new(writer),
            socket: stream,
            shared,
            next_id: AtomicU64::new(0),
            events: Mutex::new(Some(events)),
        })
    }

    /// Sends one request and waits for its result.
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        {
            let mut pending = lock(&self.shared.pending);
            if pending.closed.is_some() {
                return Err(Error::Closed);
            }
            pending.waiting.insert(id, tx);
        }
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(e) = lock(&self.writer).write_all(format!("{request}\n").as_bytes()) {
            lock(&self.shared.pending).waiting.remove(&id);
            return Err(e.into());
        }
        rx.recv().unwrap_or(Err(Error::Closed))
    }

    /// The events loomd sends this connection, in order. The receiver can be taken once; it
    /// disconnects when the connection closes.
    pub fn events(&self) -> Option<Receiver<Value>> {
        lock(&self.events).take()
    }

    /// How many events have been queued for [`Client::events`]. Once a call has returned, that
    /// counts every event loomd sent before its response.
    pub fn queued(&self) -> u64 {
        self.shared.queued.load(Ordering::Acquire)
    }

    /// Whether the connection has closed, so every further call fails.
    pub fn is_closed(&self) -> bool {
        self.closed_at().is_some()
    }

    /// When the connection closed, or `None` while it is open.
    pub fn closed_at(&self) -> Option<SystemTime> {
        lock(&self.shared.pending).closed
    }

    /// Waits until the connection closes.
    pub fn wait_closed(&self) {
        let pending = lock(&self.shared.pending);
        let closed = &self.shared.closed;
        drop(closed.wait_while(pending, |pending| pending.closed.is_none()));
    }

    /// Ends the connection, which fails every waiting call. Dropping a client leaves its reader
    /// thread, and so the connection, waiting on loomd.
    pub fn close(&self) {
        // It fails only when the connection is already gone.
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// Routes each line loomd sends until the connection closes, then fails every waiting call.
fn read(reader: BufReader<UnixStream>, shared: &Shared, events: &Sender<Value>) {
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            break;
        };
        let Some(id) = message.get("id").and_then(Value::as_u64) else {
            shared.queued.fetch_add(1, Ordering::Release);
            let _ = events.send(message);
            continue;
        };
        let Some(tx) = lock(&shared.pending).waiting.remove(&id) else {
            continue;
        };
        let result = match message.get("error") {
            Some(error) => Err(Error::Rpc {
                code: error["code"].as_i64().unwrap_or_default(),
                message: error["message"].as_str().unwrap_or_default().to_owned(),
            }),
            None => Ok(message["result"].take()),
        };
        let _ = tx.send(result);
    }
    let mut pending = lock(&shared.pending);
    pending.closed = Some(SystemTime::now());
    pending.waiting.clear();
    shared.closed.notify_all();
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    use super::*;

    #[test]
    fn close_fails_the_waiting_call_and_ends_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("loomd.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let client = Arc::new(Client::connect(&socket).unwrap());
        let mut server = BufReader::new(listener.accept().unwrap().0);
        let caller = Arc::clone(&client);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(caller.call("plan.list", json!({}))));
        let mut line = String::new();
        server.read_line(&mut line).unwrap();

        client.close();

        let result = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(result, Err(Error::Closed)), "{result:?}");
        assert!(client.is_closed());
        line.clear();
        assert_eq!(server.read_line(&mut line).unwrap(), 0);
    }
}
