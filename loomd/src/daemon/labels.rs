//! `labels.*`: which connection holds which set of labels. A set is held in memory, for as long as
//! its connection lasts.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{LABELS_HELD, RpcError, State, now, tasks::invalid};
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
}

/// Replaces the set `conn` holds, and hands it what waits for the new one. One that is refused
/// leaves it holding none.
pub(super) fn take(state: &mut State, conn: usize, params: TakeParams) -> Result<Value, RpcError> {
    let labels = Labels::parse_to_take(&params.labels).map_err(invalid)?;
    state.free_labels(conn);
    if let Some(refusal) = refusal(&state.holders, &labels, params.exclusive) {
        return Err(RpcError::new(LABELS_HELD, refusal));
    }
    let holder = Holder {
        conn,
        by: params.by,
        labels,
        exclusive: params.exclusive,
        since: now(),
    };
    let taken = json!(holder);
    state.holders.push(holder);
    state.hand_over_messages(conn);
    Ok(taken)
}

pub(super) fn release(state: &mut State, conn: usize) -> Value {
    state.free_labels(conn);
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
fn refusal(holders: &[Holder], labels: &Labels, exclusive: bool) -> Option<String> {
    let mut same = holders.iter().filter(|holder| holder.labels == *labels);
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

    pub(super) fn free_labels(&mut self, conn: usize) {
        self.holders.retain(|holder| holder.conn != conn);
    }
}
