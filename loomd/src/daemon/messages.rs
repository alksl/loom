//! `message.*`: messages between sessions, each a file until every label set it reached has read
//! it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Value, json};

use super::labels::Holder;
use super::tasks::invalid;
use super::{
    ALREADY_EXISTS, DUPLICATE_ID, IdParams, NOT_A_RECEIVER, NOT_FOUND, RpcError, State, now,
};
use crate::index::{self, Kind, MessageRow};
use crate::labels::Labels;
use crate::message::{self, Answer, Frontmatter, Message, Receiver, Reference, Sender};

#[derive(Deserialize)]
pub(super) struct SendParams {
    by: String,
    /// The sender only says who it is, and none of the connection's labels are recorded.
    #[serde(default)]
    stated: bool,
    to: Vec<String>,
    body: String,
    #[serde(default)]
    refs: Vec<Reference>,
    #[serde(default)]
    expects_answer: bool,
}

pub(super) fn send(state: &mut State, conn: usize, params: SendParams) -> Result<Value, RpcError> {
    let mut message = Message {
        meta: Frontmatter {
            id: state.next_id(),
            created: now(),
            from: state.sender(conn, params.by, params.stated),
            to: Labels::parse(&params.to).map_err(invalid)?,
            refs: params.refs,
            reply_to: None,
            expects_answer: params.expects_answer,
            answered: None,
            receivers: Vec::new(),
            archived: None,
        },
        body: params.body,
    };
    message.check().map_err(invalid)?;
    state.check_refs(&message.meta.refs)?;
    message.meta.receivers = matching(&state.holders, &message.meta);
    let file = state.create_message(&message)?;
    state.deliver(&message, &file);
    let outcome = if message.meta.is_held() {
        "held"
    } else {
        "sent"
    };
    Ok(sent_json(&message.meta, &file, outcome))
}

#[derive(Deserialize)]
pub(super) struct ReplyParams {
    id: String,
    by: String,
    body: String,
    #[serde(default)]
    refs: Vec<Reference>,
    #[serde(default)]
    expects_answer: bool,
}

/// Answers a message, archived or not, from a session it reached. The reply goes to the set its
/// sender held, and to nobody when loomd knew of none.
pub(super) fn reply(
    state: &mut State,
    conn: usize,
    params: ReplyParams,
) -> Result<Value, RpcError> {
    let asked = state.find_message(&params.id)?;
    let replier = state.receiver(conn)?;
    check_received(&asked.meta, replier)?;
    let labels = replier.labels.clone();
    let to = reply_address(&asked.meta.from);
    let created = now();
    let reply = Message {
        meta: Frontmatter {
            id: state.next_id(),
            created: created.clone(),
            from: state.sender(conn, params.by, false),
            receivers: to.iter().cloned().map(Receiver::new).collect(),
            archived: to.is_none().then(|| created.clone()),
            to: to.unwrap_or_default(),
            refs: params.refs,
            reply_to: Some(asked.meta.id.clone()),
            expects_answer: params.expects_answer,
            answered: None,
        },
        body: params.body,
    };
    reply.check().map_err(invalid)?;
    state.check_refs(&reply.meta.refs)?;
    let file = state.create_message(&reply)?;
    let answered = state.write_message(&asked.file, |asked| {
        let answer = Answer {
            at: created.clone(),
            message: reply.meta.id.clone(),
        };
        asked.meta.answered.get_or_insert(answer);
        asked.meta.mark_read(&labels, created.clone());
    });
    if let Err(e) = answered {
        // A reply whose message does not say so would be sent twice when the session tries again.
        state.delete_message(&file)?;
        return Err(e);
    }
    let delivered = state.deliver(&reply, &file);
    let outcome = match (reply.meta.receivers.is_empty(), delivered) {
        (true, _) => "stored",
        (false, true) => "sent",
        (false, false) => "waiting",
    };
    Ok(sent_json(&reply.meta, &file, outcome))
}

/// The set a reply to `from` goes to, or `None` when it can reach nobody.
fn reply_address(from: &Sender) -> Option<Labels> {
    let labels = from.labels.clone();
    (!from.stated && !labels.is_empty()).then_some(labels)
}

pub(super) fn get(state: &State, params: IdParams) -> Result<Value, RpcError> {
    let row = state.find_message(&params.id)?;
    Ok(message_json(&Message::read(&row.file)?, &row.file))
}

#[derive(Deserialize)]
pub(super) struct ListParams {
    #[serde(default)]
    held: bool,
    /// Only what waits for the connection's own labels.
    #[serde(default)]
    unread: bool,
    /// Only what the connection's own set sent and still waits on, or `by` when it holds none.
    #[serde(default)]
    unanswered: bool,
    by: Option<String>,
}

pub(super) fn list(state: &State, conn: usize, params: ListParams) -> Result<Value, RpcError> {
    let mut rows = state.index.messages()?;
    match (params.held, params.unread, params.unanswered) {
        (false, false, false) => rows.retain(|row| !row.archived),
        (true, false, false) => rows.retain(|row| !row.archived && row.meta.is_held()),
        (false, true, false) => {
            let holder = state.receiver(conn)?;
            rows.retain(|row| !row.archived && waits_for(&row.meta, holder));
        }
        (false, false, true) => {
            let is_mine = sent_by(state.holder(conn), params.by)?;
            rows.retain(|row| row.meta.waits_for_answer() && is_mine(&row.meta.from));
        }
        _ => {
            let several = "give at most one of `held`, `unread` and `unanswered`";
            return Err(invalid(several));
        }
    }
    let listed = rows.iter().map(|row| entry_json(&row.meta, &row.file));
    Ok(listed.collect())
}

/// Tells whether a sender is the set `holder` holds, or without a holder the session `by`.
fn sent_by(
    holder: Option<&Holder>,
    by: Option<String>,
) -> Result<impl Fn(&Sender) -> bool, RpcError> {
    let labels = holder.map(|holder| holder.labels.clone());
    if labels.is_none() && by.is_none() {
        return Err(invalid(
            "`unanswered` needs `by` from a connection without labels",
        ));
    }
    Ok(move |from: &Sender| match (&labels, &by) {
        (Some(labels), _) => !from.stated && from.labels == *labels,
        (None, Some(by)) => from.is(by),
        (None, None) => false,
    })
}

#[derive(Deserialize)]
pub(super) struct ReadParams {
    ids: Vec<String>,
}

/// Marks messages read for the set `conn` holds, or none of them when one is not its to read.
pub(super) fn read(state: &mut State, conn: usize, params: ReadParams) -> Result<Value, RpcError> {
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    for id in params.ids.iter().filter(|id| seen.insert(*id)) {
        let row = state.find_message(id)?;
        check_received(&row.meta, state.receiver(conn)?)?;
        rows.push(row);
    }
    let labels = state.receiver(conn)?.labels.clone();
    let mut entries = Vec::new();
    for row in rows {
        let (message, file) = state.write_message(&row.file, |message| {
            message.meta.mark_read(&labels, now());
        })?;
        entries.push(entry_json(&message.meta, &file));
    }
    Ok(Value::Array(entries))
}

#[derive(Deserialize)]
pub(super) struct PushedParams {
    receipts: Vec<Receipt>,
}

/// A push of a message to a session that held `labels`, which it may hold no longer.
#[derive(Deserialize)]
struct Receipt {
    id: String,
    labels: Labels,
    at: String,
}

/// Records when messages were pushed. One that is gone is skipped, since the push is over.
pub(super) fn pushed(state: &mut State, params: PushedParams) -> Result<Value, RpcError> {
    for receipt in &params.receipts {
        humantime::parse_rfc3339(&receipt.at).map_err(invalid)?;
    }
    for receipt in params.receipts {
        for row in state.index.messages_by_id(&receipt.id)? {
            state.write_message(&row.file, |message| {
                let at = receipt.at.clone();
                message.meta.mark_pushed(&receipt.labels, at);
            })?;
        }
    }
    Ok(Value::Null)
}

/// Fails unless a message reached the set `holder` holds, read or not, from another session.
fn check_received(meta: &Frontmatter, holder: &Holder) -> Result<(), RpcError> {
    let id = &meta.id;
    let refused = |reason: String| Err(RpcError::new(NOT_A_RECEIVER, reason));
    if meta.from.is(&holder.by) {
        return refused(format!("this session sent message {id} itself"));
    }
    if !meta.reached(&holder.labels) {
        let labels = &holder.labels;
        return refused(format!(
            "message {id} did not reach the labels this session holds, {labels}"
        ));
    }
    Ok(())
}

/// Whether a message reached the set `holder` holds, unread, and from another session.
fn waits_for(meta: &Frontmatter, holder: &Holder) -> bool {
    meta.is_unread_by(&holder.labels) && !meta.from.is(&holder.by)
}

impl State {
    /// The message with `id`, archived or not.
    fn find_message(&self, id: &str) -> Result<MessageRow, RpcError> {
        let mut rows = self.index.messages_by_id(id)?;
        match rows.len() {
            0 => Err(RpcError::new(NOT_FOUND, format!("no message has id {id}"))),
            1 => Ok(rows.remove(0)),
            _ => {
                let files: Vec<_> = rows.iter().map(|r| r.file.display().to_string()).collect();
                let files = files.join(", ");
                Err(RpcError::new(
                    DUPLICATE_ID,
                    format!("message id {id} is in more than one file: {files}"),
                ))
            }
        }
    }

    /// Who sends on `conn`: what loomd knows of it, or with `stated` only who it says it is.
    fn sender(&self, conn: usize, by: String, stated: bool) -> Sender {
        let holder = self.holder(conn).filter(|_| !stated);
        Sender {
            by: holder.map_or(by, |holder| holder.by.clone()),
            labels: holder.map_or_else(Labels::default, |holder| holder.labels.clone()),
            stated,
        }
    }

    /// The set `conn` holds, which is what it receives by.
    pub(super) fn receiver(&self, conn: usize) -> Result<&Holder, RpcError> {
        let none = "this session holds no labels, so nothing is sent to it or kept for it";
        self.holder(conn)
            .ok_or_else(|| RpcError::new(NOT_A_RECEIVER, none))
    }

    /// Fails on a reference to something that does not exist. A path is not looked at.
    fn check_refs(&self, refs: &[Reference]) -> Result<(), RpcError> {
        for reference in refs {
            let (what, exists) = match reference {
                Reference::Task { id } => (
                    format!("task {id}"),
                    !self.index.tasks_by_id(id)?.is_empty(),
                ),
                Reference::Plan { slug } => {
                    let plans = self.index.plans_by_slug(slug)?;
                    (format!("plan {slug}"), !plans.is_empty())
                }
                Reference::Note { id } => (format!("note {id}"), !self.index.by_id(id)?.is_empty()),
                Reference::Message { id } => {
                    let messages = self.index.messages_by_id(id)?;
                    (format!("message {id}"), !messages.is_empty())
                }
                Reference::Path { .. } => continue,
            };
            if !exists {
                let reason = format!("the message refers to {what}, which does not exist");
                return Err(RpcError::new(NOT_FOUND, reason));
            }
        }
        Ok(())
    }

    fn create_message(&mut self, message: &Message) -> Result<PathBuf, RpcError> {
        let dir = match message.meta.archived {
            Some(_) => "archive/messages",
            None => "messages",
        };
        let name = format!("{}.md", message.meta.id);
        let file = self.vault.join(dir).join(name);
        message::write(&file, message)?;
        self.message_written(&file, message)?;
        Ok(file)
    }

    /// Rewrites the message at `file` to what `edit` makes of it, and archives it once every
    /// receiver has read it. Returns it with the file it is in now.
    fn write_message(
        &mut self,
        file: &Path,
        mut edit: impl FnMut(&mut Message),
    ) -> Result<(Message, PathBuf), RpcError> {
        let message = message::update(file, |message| {
            edit(message);
            if message.meta.is_read_by_all() {
                message.meta.archived.get_or_insert_with(now);
            }
        })?;
        self.message_written(file, &message)?;
        let is_live = self.index.kind(file) == Some(Kind::Message { archived: false });
        if !(is_live && message.meta.is_read_by_all()) {
            return Ok((message, file.to_owned()));
        }
        // What `edit` did is kept already, so a failed move is no failure of the request.
        let file = self.move_to_archive(file, &message).unwrap_or_else(|e| {
            let reason = &e.message;
            eprintln!(
                "loomd: {}: not archived until the next start: {reason}",
                file.display()
            );
            file.to_owned()
        });
        Ok((message, file))
    }

    /// Moves a message's file to the archive under its own name, where it replaces no other.
    fn move_to_archive(&mut self, file: &Path, message: &Message) -> Result<PathBuf, RpcError> {
        let name = file.file_name().expect("a message file has a name");
        let dest = self.vault.join("archive/messages").join(name);
        if dest.exists() {
            let taken = format!("{} already exists", dest.display());
            return Err(RpcError::new(ALREADY_EXISTS, taken));
        }
        std::fs::rename(file, &dest)?;
        self.seen_messages.remove(file);
        self.index.remove(file)?;
        self.message_written(&dest, message)?;
        Ok(dest)
    }

    /// Archives what every receiver had read when loomd last stopped, or was edited to say so
    /// since.
    pub(super) fn finish_archiving(&mut self) -> Result<(), index::Error> {
        for row in self.index.messages()? {
            if row.archived || !row.meta.is_read_by_all() {
                continue;
            }
            if let Err(e) = self.write_message(&row.file, |_| {}) {
                eprintln!("loomd: {}: not archived: {}", row.file.display(), e.message);
            }
        }
        Ok(())
    }

    fn message_written(&mut self, file: &Path, message: &Message) -> Result<(), RpcError> {
        self.seen_messages.insert(file.to_owned(), message.clone());
        Ok(self.index.upsert(file)?)
    }

    /// Sends a message to every session holding a set that has yet to read it, except its sender,
    /// and says whether there was one.
    fn deliver(&mut self, message: &Message, file: &Path) -> bool {
        let mut delivered = false;
        for receiver in &message.meta.receivers {
            let holders = self.holders.iter();
            let conns: Vec<usize> = holders
                .filter(|holder| holder.labels == receiver.labels)
                .filter(|holder| waits_for(&message.meta, holder))
                .map(|holder| holder.conn)
                .collect();
            delivered |= !conns.is_empty();
            self.emit_unread(&conns, message, file, &receiver.labels);
        }
        delivered
    }

    fn emit_unread(&mut self, conns: &[usize], message: &Message, file: &Path, labels: &Labels) {
        let mut params = message_json(message, file);
        params["receiver"] = json!(labels);
        self.emit_to(conns, "message.unread", params);
    }

    /// Sends `conn` every message that waits for the set it just took, held ones that match first
    /// becoming its. A message this fails on is logged, and waits for the next take.
    pub(super) fn hand_over_messages(&mut self, conn: usize) {
        let rows = self.index.messages().unwrap_or_else(|e| {
            eprintln!("loomd: messages not handed over: {e}");
            Vec::new()
        });
        for row in rows.iter().filter(|row| !row.archived) {
            if let Err(e) = self.hand_over(conn, row) {
                eprintln!(
                    "loomd: {}: not handed over: {}",
                    row.file.display(),
                    e.message
                );
            }
        }
    }

    fn hand_over(&mut self, conn: usize, row: &MessageRow) -> Result<(), RpcError> {
        let Some(holder) = self.holder(conn) else {
            return Ok(());
        };
        let labels = holder.labels.clone();
        if row.meta.is_held() && matches(&row.meta, holder) {
            return self.route_held(&row.file);
        }
        if !waits_for(&row.meta, holder) {
            return Ok(());
        }
        let message = Message::read(&row.file)?;
        if message.meta.is_unread_by(&labels) {
            self.emit_unread(&[conn], &message, &row.file, &labels);
        }
        Ok(())
    }

    /// Deletes the archived messages that have expired by `now`, going by what each file says then.
    pub(super) fn delete_expired(&mut self, now: SystemTime) {
        let rows = self.index.messages().unwrap_or_else(|e| {
            eprintln!("loomd: archived messages not looked through: {e}");
            Vec::new()
        });
        for row in rows.iter().filter(|row| row.archived) {
            if row.meta.is_expired(now)
                && let Err(e) = self.delete_if_expired(&row.file, now)
            {
                eprintln!("loomd: {}: not deleted: {}", row.file.display(), e.message);
            }
        }
    }

    fn delete_if_expired(&mut self, file: &Path, now: SystemTime) -> Result<(), RpcError> {
        if !Message::read(file)?.meta.is_expired(now) {
            return Ok(());
        }
        self.delete_message(file)
    }

    fn delete_message(&mut self, file: &Path) -> Result<(), RpcError> {
        std::fs::remove_file(file)?;
        self.seen_messages.remove(file);
        Ok(self.index.remove(file)?)
    }

    /// Gives a held message to the sets that match it now, if any. They are matched against the file
    /// as it is written, since a save by hand may have changed the address or broken the message.
    fn route_held(&mut self, file: &Path) -> Result<(), RpcError> {
        let holders = self.holders.clone();
        let (message, file) = self.write_message(file, |message| {
            if message.meta.is_held() && message.check().is_ok() {
                message.meta.receivers = matching(&holders, &message.meta);
            }
        })?;
        self.deliver(&message, &file);
        Ok(())
    }

    /// Takes in a message saved or deleted outside loomd. A new or held one is sent like any other;
    /// an edit to one that has receivers reaches nobody.
    pub(super) fn message_saved(&mut self, file: &Path) -> Result<(), RpcError> {
        if !file.exists() {
            self.index.remove(file)?;
            self.seen_messages.remove(file);
            return Ok(());
        }
        let message = match Message::read(file) {
            Ok(message) => message,
            Err(e) => {
                self.seen_messages.remove(file);
                self.index.remove(file)?;
                eprintln!("loomd: skipped {}: {e}", file.display());
                return Ok(());
            }
        };
        if self.seen_messages.get(file) == Some(&message) {
            return Ok(());
        }
        let is_new = !self.seen_messages.contains_key(file);
        self.message_written(file, &message)?;
        if self.index.kind(file) == Some(Kind::Message { archived: true }) {
            return Ok(());
        }
        if message.meta.is_read_by_all() {
            return self.write_message(file, |_| {}).map(drop);
        }
        if message.meta.is_held() {
            return self.route_held(file);
        }
        if is_new {
            self.deliver(&message, file);
        }
        Ok(())
    }
}

/// Whether `holder` has all the labels a message is sent to and is not its sender.
fn matches(meta: &Frontmatter, holder: &Holder) -> bool {
    holder.labels.holds_all(&meta.to) && !meta.from.is(&holder.by)
}

/// The distinct sets among `holders` that have all the labels a message is sent to, held by a
/// session other than its sender.
fn matching(holders: &[Holder], meta: &Frontmatter) -> Vec<Receiver> {
    let mut receivers: Vec<Receiver> = Vec::new();
    for holder in holders {
        if matches(meta, holder) && receivers.iter().all(|r| r.labels != holder.labels) {
            receivers.push(Receiver::new(holder.labels.clone()));
        }
    }
    receivers
}

/// What a send answers with: the message without its body, and what became of it.
fn sent_json(meta: &Frontmatter, file: &Path, outcome: &str) -> Value {
    let mut value = entry_json(meta, file);
    value["outcome"] = json!(outcome);
    value
}

/// A message as JSON: its front matter, its `body` and its `file`.
fn message_json(message: &Message, file: &Path) -> Value {
    let mut value = json!(message);
    value["file"] = json!(file);
    value
}

/// As [`message_json`], without the body.
fn entry_json(meta: &Frontmatter, file: &Path) -> Value {
    let mut value = json!(meta);
    value["file"] = json!(file);
    value
}
