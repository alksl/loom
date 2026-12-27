//! A connection to loomd: the one that every page shares, and the one that hears its events.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::{Duration, Instant, timeout_at};

use super::Failure;
use crate::client::{Client, Error, Result};

/// How long a call may take. systemd accepts connections on loomd's socket while loomd is stopped
/// or still indexing, so without a limit a page would wait for as long as that lasts.
const LIMIT: Duration = Duration::from_secs(5);

/// When a page that starts to load now gives up.
pub(super) fn deadline() -> Instant {
    Instant::now() + LIMIT
}

/// loomd's code for an id or slug that names nothing; `PROTOCOL.md` lists the codes.
const NOT_FOUND: i64 = -32001;

pub(super) struct Connection {
    socket: PathBuf,
    open: Mutex<Option<Arc<Client>>>,
}

impl Connection {
    /// Connects to nothing yet, so the server starts while loomd is away.
    pub(super) fn new(socket: PathBuf) -> Connection {
        Connection {
            socket,
            open: Mutex::new(None),
        }
    }

    /// Calls `method` and reads its result as a `T`.
    pub(super) async fn call<T: DeserializeOwned>(
        self: &Arc<Self>,
        method: &'static str,
        params: Value,
    ) -> std::result::Result<T, Failure> {
        self.call_by(deadline(), method, params).await
    }

    /// As [`call`](Self::call), for one of several calls after each other that share a `deadline`.
    pub(super) async fn call_by<T: DeserializeOwned>(
        self: &Arc<Self>,
        deadline: Instant,
        method: &'static str,
        params: Value,
    ) -> std::result::Result<T, Failure> {
        let mut result = self.attempt(method, &params, deadline).await?;
        if let Err(Error::Io(_) | Error::Closed) = result {
            // The connection had died, as when loomd restarted since the last page.
            result = self.attempt(method, &params, deadline).await?;
        }
        serde_json::from_value(result.map_err(|e| self.failure(e))?)
            .map_err(|e| Failure::Loomd(format!("{method} returned something unexpected: {e}")))
    }

    /// Asks for loomd's events, which arrive until the connection closes.
    pub(super) async fn subscribe(
        self: &Arc<Self>,
    ) -> std::result::Result<Receiver<Value>, Failure> {
        let subscribed = self.attempt("subscribe", &json!({}), deadline()).await?;
        subscribed.map_err(|e| self.failure(e))?;
        let events = self.lock().as_ref().and_then(|client| client.events());
        events.ok_or_else(|| self.failure(Error::Closed))
    }

    /// Makes the call once. A client whose connection failed, or that ran past `deadline`, is
    /// discarded, so the next call connects again.
    async fn attempt(
        self: &Arc<Self>,
        method: &'static str,
        params: &Value,
        deadline: Instant,
    ) -> std::result::Result<Result<Value>, Failure> {
        let connection = Arc::clone(self);
        let connecting = blocking(move || connection.client());
        let client = match timeout_at(deadline, connecting).await {
            Ok(Ok(client)) => client,
            Ok(Err(e)) => return Ok(Err(e)),
            Err(_) => return Err(self.too_slow()),
        };
        let caller = Arc::clone(&client);
        let params = params.clone();
        let calling = blocking(move || caller.call(method, params));
        let result = timeout_at(deadline, calling).await;
        if matches!(result, Err(_) | Ok(Err(Error::Io(_) | Error::Closed))) {
            self.discard(&client);
        }
        result.map_err(|_| self.too_slow())
    }

    /// Closes `client`, which also frees the thread of a call still waiting on it.
    fn discard(&self, client: &Arc<Client>) {
        client.close();
        let mut open = self.lock();
        if open.as_ref().is_some_and(|c| Arc::ptr_eq(c, client)) {
            *open = None;
        }
    }

    /// The open client, or a new one when there is none or its connection has closed.
    fn client(&self) -> Result<Arc<Client>> {
        if let Some(client) = Self::live(&self.lock()) {
            return Ok(client);
        }
        // Connecting can block, so it happens outside the lock.
        let fresh = Arc::new(Client::connect(&self.socket)?);
        let mut open = self.lock();
        if let Some(client) = Self::live(&open) {
            fresh.close();
            return Ok(client);
        }
        *open = Some(Arc::clone(&fresh));
        Ok(fresh)
    }

    fn live(open: &Option<Arc<Client>>) -> Option<Arc<Client>> {
        open.as_ref().filter(|c| !c.is_closed()).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, Option<Arc<Client>>> {
        self.open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn too_slow(&self) -> Failure {
        let seconds = LIMIT.as_secs();
        let socket = self.socket.display();
        Failure::Unreachable(format!("no answer within {seconds} seconds at {socket}"))
    }

    fn failure(&self, error: Error) -> Failure {
        match error {
            Error::Rpc { code, message } if code == NOT_FOUND => Failure::NotFound(message),
            Error::Rpc { message, .. } => Failure::Loomd(message),
            Error::Connect { .. } => Failure::Unreachable(error.to_string()),
            _ => Failure::Unreachable(format!("{error} at {}", self.socket.display())),
        }
    }
}

/// Runs `f`, which blocks, off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e).into()))
}
