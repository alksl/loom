//! A message file, `messages/<id>.md`: YAML frontmatter between `---` lines, then the message as a
//! markdown body.

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::labels::Labels;
use crate::note;

pub use crate::note::{Error, Result};

/// How long a message is kept once it is archived.
const KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Serializes as the frontmatter fields with `body` alongside them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    #[serde(flatten)]
    pub meta: Frontmatter,
    pub body: String,
}

/// A field that can change is written as `null` when unset, since an update writes only the fields
/// it finds in the new frontmatter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontmatter {
    pub id: String,
    pub created: String,
    pub from: Sender,
    /// The labels it was sent to. Empty only in an archived reply that reached nobody.
    pub to: Labels,
    #[serde(default)]
    pub refs: Vec<Reference>,
    /// The id of the message this one answers.
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub expects_answer: bool,
    /// The first reply.
    #[serde(default)]
    pub answered: Option<Answer>,
    /// The label sets it reached. None means it is held for the first set that matches.
    #[serde(default)]
    pub receivers: Vec<Receiver>,
    #[serde(default)]
    pub archived: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sender {
    pub by: String,
    /// The set the sender's connection held.
    #[serde(default)]
    pub labels: Labels,
    /// Whether the sender only said who it is, which a file that does not tell is taken to mean.
    #[serde(default = "stated")]
    pub stated: bool,
}

impl Sender {
    /// Whether the session named `by` sent it, which no message is delivered back to.
    pub fn is(&self, by: &str) -> bool {
        !self.stated && self.by == by
    }
}

fn stated() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Reference {
    /// A task, or a step of a plan.
    Task {
        id: String,
    },
    Plan {
        slug: String,
    },
    Note {
        id: String,
    },
    Message {
        id: String,
    },
    /// An absolute path.
    Path {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub at: String,
    /// The reply's id.
    pub message: String,
}

/// A label set a message reached, and when it was first pushed to and read by a session holding it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receiver {
    pub labels: Labels,
    #[serde(default)]
    pub pushed: Option<String>,
    #[serde(default)]
    pub read: Option<String>,
}

impl Receiver {
    pub fn new(labels: Labels) -> Receiver {
        Receiver {
            labels,
            pushed: None,
            read: None,
        }
    }
}

impl Frontmatter {
    /// Whether it waits for the first label set that matches.
    pub fn is_held(&self) -> bool {
        self.receivers.is_empty() && self.archived.is_none()
    }

    pub fn reached(&self, labels: &Labels) -> bool {
        self.receivers.iter().any(|r| r.labels == *labels)
    }

    /// Records that it was pushed `at` to a session holding `labels`, unless it was before.
    pub fn mark_pushed(&mut self, labels: &Labels, at: String) {
        let mut receivers = self.receivers.iter_mut();
        if let Some(receiver) = receivers.find(|r| r.labels == *labels) {
            receiver.pushed.get_or_insert(at);
        }
    }

    /// Marks it read `at` by `labels`, unless one holding them already did.
    pub fn mark_read(&mut self, labels: &Labels, at: String) {
        let mut receivers = self.receivers.iter_mut();
        if let Some(receiver) = receivers.find(|r| r.labels == *labels) {
            receiver.read.get_or_insert(at);
        }
    }

    /// Whether every set it reached has read it, so that it belongs in the archive.
    pub fn is_read_by_all(&self) -> bool {
        !self.receivers.is_empty() && self.receivers.iter().all(|r| r.read.is_some())
    }

    /// Whether its sender still waits for a reply.
    pub fn waits_for_answer(&self) -> bool {
        self.expects_answer && self.answered.is_none()
    }

    /// Whether an archived message has been kept for its 30 days by `now`. One whose time of
    /// archiving cannot be read, or that a set has yet to read, never expires, and neither does one
    /// that reached nobody unless it is a reply.
    pub fn is_expired(&self, now: SystemTime) -> bool {
        let archived = self.archived.as_deref().unwrap_or_default();
        let Ok(archived) = humantime::parse_rfc3339(archived) else {
            return false;
        };
        let settled = if self.receivers.is_empty() {
            self.reply_to.is_some()
        } else {
            self.is_read_by_all()
        };
        settled && now.duration_since(archived).is_ok_and(|age| age > KEPT)
    }

    /// Whether it reached `labels` and no session holding them has read it.
    pub fn is_unread_by(&self, labels: &Labels) -> bool {
        self.receivers
            .iter()
            .any(|receiver| receiver.labels == *labels && receiver.read.is_none())
    }
}

impl Message {
    pub fn parse(text: &str) -> Result<Message> {
        let (meta, body) = note::parse_file(text)?;
        let message = Message { meta, body };
        message.check()?;
        Ok(message)
    }

    pub fn read(path: &Path) -> Result<Message> {
        Message::parse(&std::fs::read_to_string(path)?)
    }

    /// Refuses what no message may be, whoever wrote it.
    pub fn check(&self) -> Result<()> {
        let invalid = |reason: &str| Err(Error::Invalid(reason.to_owned()));
        let meta = &self.meta;
        let reached_nobody = meta.reply_to.is_some() && meta.archived.is_some();
        if meta.to.is_empty() && !reached_nobody {
            return invalid("a message names at least one label it is sent to");
        }
        if meta.receivers.iter().any(|r| r.labels.is_empty()) {
            return invalid("a receiver of a message holds at least one label");
        }
        if meta.from.by.trim().is_empty() {
            return invalid("a message says who it is from");
        }
        if self.body.trim().is_empty() {
            return invalid("a message needs a body");
        }
        for reference in &meta.refs {
            if let Reference::Path { path } = reference
                && !Path::new(path).is_absolute()
            {
                return invalid(&format!(
                    "the path {path:?} a message refers to is relative"
                ));
            }
        }
        Ok(())
    }
}

/// Writes a whole message, replacing any file at `path`.
pub fn write(path: &Path, message: &Message) -> Result<()> {
    note::write_file(path, &message.meta, &message.body)
}

/// Rewrites the message at `path` to what `edit` makes of it as it is on disk now, splicing only
/// the fields that changed, as [`crate::task::update`] does. `edit` runs again when a save lands
/// first.
pub fn update(path: &Path, mut edit: impl FnMut(&mut Message)) -> Result<Message> {
    let changes = note::write_changes(
        path,
        |meta: &Frontmatter, body: &str| {
            let mut message = Message {
                meta: meta.clone(),
                body: body.to_owned(),
            };
            edit(&mut message);
            (message.meta, message.body)
        },
        || {},
    )?;
    let message = Message {
        meta: changes.meta,
        body: changes.body,
    };
    message.check()?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"---
id: 01MADBDY8GBSHF9ZN92B1SX740
created: 2026-12-22T09:00:00Z
from: { by: "claude-01MA@/src/shop", labels: [colour=green], stated: false }
to: [fruit=pear]
refs: [{ type: task, id: 01MA1 }, { type: path, path: /src/shop/a.rb }]
reply_to: null
expects_answer: true
answered: null        # {at, message}
receivers:
  - { labels: [fruit=pear, colour=red], pushed: null, read: null }
archived: null
---
Which tax applies here?
"#;

    fn labels(given: &[&str]) -> Labels {
        Labels::parse(given).unwrap()
    }

    #[test]
    fn message_parses_every_field_of_the_example() {
        let message = Message::parse(EXAMPLE).unwrap();

        let expected = Message {
            meta: Frontmatter {
                id: "01MADBDY8GBSHF9ZN92B1SX740".into(),
                created: "2026-12-22T09:00:00Z".into(),
                from: Sender {
                    by: "claude-01MA@/src/shop".into(),
                    labels: labels(&["colour=green"]),
                    stated: false,
                },
                to: labels(&["fruit=pear"]),
                refs: vec![
                    Reference::Task { id: "01MA1".into() },
                    Reference::Path {
                        path: "/src/shop/a.rb".into(),
                    },
                ],
                reply_to: None,
                expects_answer: true,
                answered: None,
                receivers: vec![Receiver {
                    labels: labels(&["colour=red", "fruit=pear"]),
                    pushed: None,
                    read: None,
                }],
                archived: None,
            },
            body: "Which tax applies here?\n".into(),
        };
        assert_eq!(message, expected);
    }

    #[test]
    fn message_expires_30_days_after_it_was_archived_and_read_by_all() {
        let now = humantime::parse_rfc3339("2026-12-31T12:00:00Z").unwrap();
        let expires = |archived: &str, read: &str, reply_to: &str| {
            let text = EXAMPLE
                .replace("archived: null", &format!("archived: {archived}"))
                .replace("read: null", &format!("read: {read}"))
                .replace("reply_to: null", &format!("reply_to: {reply_to}"));
            Message::parse(&text).unwrap().meta.is_expired(now)
        };
        let unreceived = |reply_to: &str| {
            let mut message = Message::parse(EXAMPLE).unwrap();
            message.meta.receivers.clear();
            message.meta.archived = Some("2026-01-01T00:00:00Z".into());
            message.meta.reply_to = Some(reply_to.to_owned()).filter(|id| !id.is_empty());
            message.meta.is_expired(now)
        };
        let read = "2026-01-01T00:00:00Z";

        assert!(expires("2026-12-01T11:59:59Z", read, "null"));
        assert!(!expires("2026-12-01T12:00:01Z", read, "null"));
        assert!(!expires("2027-12-01T12:00:00Z", read, "null"));
        assert!(!expires("null", read, "null"));
        assert!(!expires("last year", read, "null"));
        assert!(!expires("2026-01-01T00:00:00Z", "null", "null"));
        assert!(unreceived("01MA2"));
        assert!(!unreceived(""));
    }

    #[test]
    fn message_malformed_is_an_error() {
        let malformed = [
            ("to: [fruit=pear]", "to: []"),
            ("to: [fruit=pear]", "to: [fruit]"),
            ("to: [fruit=pear]\n", ""),
            ("labels: [fruit=pear, colour=red]", "labels: []"),
            ("claude-01MA@/src/shop", " "),
            ("path: /src/shop/a.rb", "path: shop/a.rb"),
            ("type: task", "type: chore"),
            ("Which tax applies here?", ""),
        ];

        for (good, bad) in malformed {
            let text = EXAMPLE.replacen(good, bad, 1);
            assert_ne!(text, EXAMPLE, "{good}");
            assert!(Message::parse(&text).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn message_to_no_labels_is_only_an_archived_reply() {
        let nobody = EXAMPLE.replace("to: [fruit=pear]", "to: []");
        let archived = nobody.replace("archived: null", "archived: 2026-12-22T09:00:00Z");
        let reply = archived.replace("reply_to: null", "reply_to: 01MA2");

        assert!(Message::parse(&archived).is_err());
        assert!(Message::parse(&reply).is_ok());
    }
}
