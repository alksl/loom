//! `labels.*`: which connection holds which set of labels. A set is held in memory, for as long as
//! its connection lasts.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{LABELS_HELD, RpcError, State, now, now_to_the_millisecond, tasks::invalid};
use crate::labels::Labels;

/// A connection's hold on a set of labels.
#[derive(Clone, Serialize)]
pub(super) struct Holder {
    #[serde(skip)]
    pub(super) conn: usize,
    pub(super) by: String,
    pub(super) labels: Labels,
    exclusive: bool,
    since: String,
}

#[derive(Deserialize)]
pub(super) struct TakeParams {
    labels: Vec<String>,
    #[serde(default)]
    exclusive: bool,
    by: String,
    /// Where the session runs.
    dir: Option<PathBuf>,
}

/// Replaces the set `conn` holds, and hands it what the new one follows and what waits for it. One
/// that is refused leaves it holding none.
pub(super) fn take(state: &mut State, conn: usize, params: TakeParams) -> Result<Value, RpcError> {
    let labels = Labels::parse_to_take(&params.labels).map_err(invalid)?;
    let held = state.holder(conn).map(|holder| holder.labels.clone());
    if held.as_ref().is_some_and(|held| *held != labels) {
        state.free_labels(conn);
    }
    let others = state.holders.iter().filter(|holder| holder.conn != conn);
    if let Some(refusal) = refusal(others, &labels, params.exclusive) {
        state.free_labels(conn);
        if held.is_some() {
            state.end_follows(conn);
        }
        return Err(RpcError::new(LABELS_HELD, refusal));
    }
    let unkept_until = state.unkept_until(&labels, conn, &params.by);
    state.holders.retain(|holder| holder.conn != conn);
    state.mark_held(&labels, params.dir.as_deref());
    let holder = Holder {
        conn,
        by: params.by,
        labels,
        exclusive: params.exclusive,
        since: now(),
    };
    let mut taken = json!(holder);
    if let Some(until) = unkept_until {
        taken["unkept_until"] = json!(until);
    }
    state.holders.push(holder);
    state.hand_over_follows(conn);
    state.hand_over_messages(conn);
    state.hand_over_missed(conn);
    Ok(taken)
}

pub(super) fn release(state: &mut State, conn: usize) -> Value {
    if state.holder(conn).is_some() {
        state.free_labels(conn);
        state.end_follows(conn);
    }
    Value::Null
}

#[derive(Deserialize)]
pub(super) struct ListParams {
    labels: Option<Vec<String>>,
}

pub(super) fn list(state: &State, params: ListParams) -> Result<Value, RpcError> {
    let labels = Labels::parse(&params.labels.unwrap_or_default()).map_err(invalid)?;
    let holding: Vec<&Holder> = state
        .holders
        .iter()
        .filter(|holder| holder.labels.holds_all(&labels))
        .collect();
    Ok(json!(holding))
}

/// Why `labels` cannot be taken while `holders` hold what they do, naming who is in the way, or
/// `None` when they can. Only holders of the identical set count.
fn refusal<'a>(
    holders: impl Iterator<Item = &'a Holder>,
    labels: &Labels,
    exclusive: bool,
) -> Option<String> {
    let mut same = holders.filter(|holder| holder.labels == *labels);
    let first = same.next()?;
    let by = &first.by;
    if first.exclusive {
        return Some(format!("{by} holds {labels} exclusively"));
    }
    if !exclusive {
        return None;
    }
    let who = match same.count() {
        0 => format!("{by} holds"),
        more => format!("{by} and {more} more hold"),
    };
    Some(format!(
        "{who} {labels}, so they cannot be taken exclusively"
    ))
}

impl State {
    pub(super) fn holder(&self, conn: usize) -> Option<&Holder> {
        self.holders.iter().find(|holder| holder.conn == conn)
    }

    /// Until when nothing was kept of what `labels` missed since `by`, about to take them on `conn`,
    /// last held them: until now while another session holds them, or until the last one left.
    /// `None` when loomd kept it all, for as long as it runs.
    fn unkept_until(&self, labels: &Labels, conn: usize, by: &str) -> Option<String> {
        // An old connection of the session's own may not have been seen to close yet.
        let (own, others): (Vec<&Holder>, Vec<&Holder>) = self
            .holders
            .iter()
            .filter(|holder| holder.labels == *labels)
            .partition(|holder| holder.conn == conn || holder.by == by);
        match (own.is_empty(), others.is_empty()) {
            (_, false) => Some(now_to_the_millisecond()),
            (false, true) => None,
            (true, true) => self.left_by_another(labels, by),
        }
    }

    /// Whether a session holds exactly `labels`.
    pub(super) fn is_held(&self, labels: &Labels) -> bool {
        self.holders.iter().any(|holder| holder.labels == *labels)
    }

    /// Frees the set `conn` holds, if any.
    pub(super) fn free_labels(&mut self, conn: usize) {
        if let Some(at) = self.holders.iter().position(|h| h.conn == conn) {
            let freed = self.holders.remove(at);
            self.mark_free(&freed);
            self.hand_on_missed(conn, &freed.labels);
        }
    }
}
