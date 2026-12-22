//! The one way out of `loom mcp` to its session: every note, task and plan push goes through
//! [`send`], the only code that knows how a push is delivered.
//!
//! What a session needs in order to act is in a push's text, since text is all some ways of
//! delivering carry. Pushes that come close together are merged into one, because each costs the
//! session a turn and Claude Code drops messages that come too fast.

use std::collections::{BTreeSet, VecDeque};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use rmcp::model::{CustomNotification, RequestId, ServerNotification};
use rmcp::service::{Peer, RoleServer, ServiceError};
use serde_json::{Value, json};
use tokio::runtime::Handle;

/// How long a push waits, from its event, for others to join it.
const HOLD: Duration = Duration::from_millis(250);
/// The least time between two sends. Claude Code's inbox let through about one message every two
/// seconds once a sender was past its limit.
const INTERVAL: Duration = Duration::from_secs(2);
/// The most characters a merged push holds. Claude Code's inbox was seen to carry this many whole.
const MERGED_MAX: usize = 15_000;
/// For tests only: `<hold>,<interval>` in milliseconds, in place of [`HOLD`] and [`INTERVAL`].
const TEST_PACE: &str = "LOOM_TEST_PUSH_PACE";

/// Something to tell the session: the text it reads, and the same as fields in `meta`, whose keys
/// are snake_case and whose values are strings.
pub struct Push {
    pub content: String,
    pub meta: Value,
}

/// A push waiting to be sent, and when its event arrived.
struct Held {
    at: Instant,
    push: Push,
    receipt: Option<Receipt>,
}

/// Says that what loomd keeps until then was pushed to a session, for the label set it was for.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Receipt {
    pub id: String,
    pub labels: Vec<String>,
    pub what: Receipted,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Receipted {
    Message,
    /// A change the set missed, in a push that also said how many more were `dropped`. The `id` is
    /// empty when they all were.
    Missed {
        dropped: u64,
    },
}

/// The receipts of the pushes that went out together, and when.
pub struct Sent {
    pub at: SystemTime,
    pub receipts: Vec<Receipt>,
}

/// What the session has yet to be told, on its next push or tool result. Whoever takes it tells the
/// session, so it is told once.
#[derive(Clone, Default)]
pub struct Untold(Arc<Mutex<News>>);

/// From when to when.
type Span = (SystemTime, SystemTime);

/// A time without a connection to loomd.
#[derive(Clone, Copy)]
pub struct Gap {
    pub from: SystemTime,
    pub to: SystemTime,
    pub restart: Restart,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Restart {
    /// loomd ran on.
    No,
    /// loomd ended, and started again then.
    At(SystemTime),
    /// loomd is too old to say.
    Unknown,
}

/// How much of what a session missed in a gap loomd kept for it.
#[derive(Clone, Copy)]
pub enum Kept {
    All,
    /// What came from then on.
    From(SystemTime),
    Nothing,
}

impl Gap {
    /// The gap from when loomd ended, which the bridge may have noticed only after it started again.
    fn from(&self) -> SystemTime {
        match self.restart {
            Restart::At(started) => self.from.min(started),
            _ => self.from,
        }
    }
}

#[derive(Default)]
struct News {
    /// When changes went unheard, since loomd could not be reached.
    missed: Option<Span>,
    /// When changes went unheard by loomd itself, since it was not running.
    down: Option<Span>,
    labels: Option<LabelNews>,
    /// What labels already followed when the session took them, and which labels.
    restored: Option<(String, String)>,
    /// The label sets the session knows the follows of.
    restored_told: BTreeSet<String>,
    /// The labels call whose answer is on its way to the session.
    call: Option<LabelsCall>,
    /// Whether the session last heard that it holds none of the labels it asked for.
    knows_refused: bool,
    /// Whether a call it cancelled may have changed its labels since it last heard of them.
    unheard: bool,
}

/// How the last take or release of labels ended.
struct LabelNews {
    refused: bool,
    line: String,
}

struct LabelsCall {
    id: RequestId,
    refused: bool,
    /// Whether the labels were taken or refused again since, which the answer does not say.
    outdated: bool,
}

impl Untold {
    /// Adds a gap of which loomd kept only what `kept` says.
    pub fn gap(&self, gap: Gap, kept: Kept) {
        match kept {
            Kept::Nothing => self.missed(gap),
            Kept::From(from) if from > gap.from() => self.missed(Gap { to: from, ..gap }),
            Kept::From(_) | Kept::All => self.missed_with_labels(gap),
        }
    }

    /// Adds a gap that nothing made up for.
    fn missed(&self, gap: Gap) {
        widen(&mut self.lock().missed, (gap.from(), gap.to));
    }

    /// Adds a gap in which loomd kept what the session's labels missed, but for the time loomd was
    /// not running itself.
    fn missed_with_labels(&self, gap: Gap) {
        match gap.restart {
            Restart::No => {}
            Restart::At(started) => widen(&mut self.lock().down, (gap.from(), started)),
            Restart::Unknown => self.missed(gap),
        }
    }

    /// Puts what the `labels` held follow, for a session that does not know it yet, in place of what
    /// is untold of any set. Without a `line` they follow nothing, and there is nothing to tell.
    pub fn restored(&self, labels: String, line: Option<String>) {
        let mut news = self.lock();
        news.restored = None;
        if news.restored_told.contains(&labels) {
            return;
        }
        match line {
            Some(line) => news.restored = Some((labels, line)),
            None => {
                news.restored_told.insert(labels);
            }
        }
    }

    /// Drops what is untold of the follows of labels, which the session no longer holds.
    pub fn restored_no_longer(&self) {
        self.lock().restored = None;
    }

    /// Puts `line`, on a take no tool call made, in place of one about labels not yet told. That
    /// they are held is told only to a session that would think otherwise.
    pub fn labels(&self, refused: bool, line: String) {
        let mut news = self.lock();
        news.labels = Some(LabelNews { refused, line });
        if let Some(call) = &mut news.call {
            call.outdated = true;
        }
    }

    /// As [`Untold::labels`], for the outcome of the tool call `id`. It waits for
    /// [`Untold::answered`], since the call's own answer tells it if that is delivered.
    pub fn labels_called(&self, id: &RequestId, refused: bool, line: String) {
        let mut news = self.lock();
        news.labels = Some(LabelNews { refused, line });
        news.call = Some(LabelsCall {
            id: id.clone(),
            refused,
            outdated: false,
        });
    }

    /// Settles what the tool call `id` did to the labels, if anything: told when its answer is
    /// `delivered`, and otherwise still to be told.
    pub fn answered(&self, id: &RequestId, delivered: bool) {
        let mut news = self.lock();
        let Some(call) = news.call.take_if(|call| call.id == *id) else {
            return;
        };
        news.unheard = !delivered;
        if delivered {
            news.knows_refused = call.refused;
            news.labels.take_if(|_| !call.outdated);
        }
    }

    /// The lines to tell the session, or `None` when there is nothing it does not know.
    pub fn take(&self) -> Option<String> {
        let mut news = self.lock();
        let missed = news.missed.take().map(missed_line);
        let down = news.down.take().map(down_line);
        let labels = news.take_labels();
        let restored = news.restored.take().map(|(labels, line)| {
            news.restored_told.insert(labels);
            line
        });
        let lines: Vec<String> = [missed, down, labels, restored]
            .into_iter()
            .flatten()
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    fn lock(&self) -> MutexGuard<'_, News> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl News {
    fn take_labels(&mut self) -> Option<String> {
        if self.call.is_some() {
            return None;
        }
        let labels = self.labels.take()?;
        if !(labels.refused || self.knows_refused || self.unheard) {
            return None;
        }
        self.knows_refused = labels.refused;
        self.unheard = false;
        Some(labels.line)
    }
}

/// Widens a span not yet told to take in another. They can come out of order.
fn widen(untold: &mut Option<Span>, (from, to): Span) {
    let (first, last) = untold.unwrap_or((from, to));
    *untold = Some((first.min(from), last.max(to)));
}

fn down_line((from, to): Span) -> String {
    format!(
        "loomd was not running from {} to {}: edits made to loom's files in between may have been \
         missed and are not pushed later. Look with tasks_list, plan_get and notes_list.",
        humantime::format_rfc3339_seconds(from),
        humantime::format_rfc3339_seconds(to),
    )
}

fn missed_line((from, to): Span) -> String {
    format!(
        "Loom could not reach loomd from {} to {}: changes and review notes in between may have \
         been missed, and are pushed only if they were kept for the loom labels this session \
         holds. Look with tasks_list, plan_get and notes_list. Unread messages are pushed later.",
        humantime::format_rfc3339_seconds(from),
        humantime::format_rfc3339_seconds(to),
    )
}

/// Where the bridge leaves the pushes for its session.
#[derive(Clone)]
pub struct Outbox(mpsc::Sender<Held>);

/// The other end of an [`Outbox`].
pub struct Queue(Receiver<Held>);

pub fn outbox() -> (Outbox, Queue) {
    let (tx, rx) = mpsc::channel();
    (Outbox(tx), Queue(rx))
}

impl Outbox {
    /// Leaves a push for an event that arrived `at`. It goes nowhere once the session is gone.
    pub fn leave(&self, at: Instant, push: Push) {
        let receipt = None;
        let _ = self.0.send(Held { at, push, receipt });
    }

    /// As [`Outbox::leave`], for a push whose `receipt` is wanted once it is sent.
    pub fn leave_for_receipt(&self, at: Instant, push: Push, receipt: Receipt) {
        let receipt = Some(receipt);
        let _ = self.0.send(Held { at, push, receipt });
    }
}

impl Queue {
    /// Sends the session what is left in the outbox, merged and paced, until either is gone. A push
    /// also tells what is `untold`, and the receipts of those that went out go to `sent`.
    pub fn send_all(
        &self,
        untold: &Untold,
        peer: &Peer<RoleServer>,
        runtime: &Handle,
        sent: &mpsc::Sender<Sent>,
    ) {
        let (hold, interval) = pace();
        let mut held = VecDeque::new();
        let mut free_at = Instant::now();
        loop {
            if held.is_empty() {
                let Ok(first) = self.0.recv() else { return };
                held.push_back(first);
            }
            let due = free_at.max(held[0].at + hold);
            self.gather(&mut held, due);
            let (push, receipts) = next(&mut held, untold.take());
            if send(peer, runtime, push).is_err() {
                return;
            }
            if !receipts.is_empty() {
                let at = SystemTime::now();
                let _ = sent.send(Sent { at, receipts });
            }
            free_at = Instant::now() + interval;
        }
    }

    /// Adds to `held` what arrives until `due`.
    fn gather(&self, held: &mut VecDeque<Held>, due: Instant) {
        let left = || due.saturating_duration_since(Instant::now());
        while let Ok(push) = self.0.recv_timeout(left()) {
            held.push_back(push);
        }
    }
}

/// Delivers one push. A delivered push is not acknowledged, so an `Ok` does not mean it was read.
fn send(peer: &Peer<RoleServer>, runtime: &Handle, push: Push) -> Result<(), ServiceError> {
    let notification = CustomNotification::new(
        "notifications/claude/channel",
        Some(json!({"content": push.content, "meta": push.meta})),
    );
    runtime.block_on(peer.send_notification(ServerNotification::CustomNotification(notification)))
}

/// The hold and the interval to send at.
fn pace() -> (Duration, Duration) {
    std::env::var(TEST_PACE)
        .ok()
        .and_then(|pace| {
            let (hold, interval) = pace.split_once(',')?;
            let millis = |text: &str| text.parse().ok().map(Duration::from_millis);
            Some((millis(hold)?, millis(interval)?))
        })
        .unwrap_or((HOLD, INTERVAL))
}

/// Takes from the front of `held`, which is not empty, what goes in the next push, with the
/// receipts for it, and ends it with what is `untold`, if anything. Its last line is an id of its
/// own, so two pushes that say the same are never dropped as one.
fn next(held: &mut VecDeque<Held>, untold: Option<String>) -> (Push, Vec<Receipt>) {
    let id = ulid::Ulid::generate().to_string();
    let untold = untold.map_or(String::new(), |lines| format!("\n{lines}\n"));
    let ending = format!("{untold}\n(loom push {id})\n");
    let room = MERGED_MAX.saturating_sub(ending.chars().count());
    let count = fitting(held, &id, room);
    let (mut taken, receipts): (Vec<Push>, Vec<Option<Receipt>>) = held
        .drain(..count)
        .map(|held| (held.push, held.receipt))
        .unzip();
    let mut push = if count == 1 {
        taken.remove(0)
    } else {
        merged(&taken, &id)
    };
    push.content = ended(&push.content) + &ending;
    (push, receipts.into_iter().flatten().collect())
}

/// How many of the first `held` pushes fit in a merged push of `room` characters, and at least one.
fn fitting(held: &VecDeque<Held>, id: &str, room: usize) -> usize {
    let most = held.len();
    let mut size = intro(most, id).chars().count();
    let fit = held.iter().enumerate().take_while(|(i, held)| {
        size += part(&held.push, id, i + 1, most).chars().count();
        size <= room
    });
    fit.count().max(1)
}

/// One push that says everything `pushes` say, in order.
fn merged(pushes: &[Push], id: &str) -> Push {
    let count = pushes.len();
    let parts = pushes.iter().enumerate();
    let parts: String = parts
        .map(|(i, push)| part(push, id, i + 1, count))
        .collect();
    Push {
        content: intro(count, id) + &parts,
        meta: json!({"kind": "batch", "count": count.to_string()}),
    }
}

fn intro(count: usize, id: &str) -> String {
    format!(
        "{count} loom pushes in one, oldest first. Each starts at a line with {id}, its number \
         and its attributes.\n"
    )
}

/// One push of a merged one, under a header with its `meta`. The header carries the merged push's
/// `id`, which text somebody else wrote cannot hold, so no text can pose as another part.
fn part(push: &Push, id: &str, number: usize, count: usize) -> String {
    let content = ended(&push.content);
    format!("\n--- {id} {number}/{count} {}\n{content}", push.meta)
}

/// `text` ending in a newline.
fn ended(text: &str) -> String {
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!("{text}{newline}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(contents: &[String]) -> VecDeque<Held> {
        let hold = |(i, content): (usize, &String)| Held {
            at: Instant::now(),
            push: Push {
                content: content.clone(),
                meta: json!({"id": i.to_string()}),
            },
            receipt: Some(Receipt {
                id: i.to_string(),
                labels: vec!["colour=green".to_owned()],
                what: Receipted::Message,
            }),
        };
        contents.iter().enumerate().map(hold).collect()
    }

    fn gap(from: SystemTime, to: SystemTime) -> Gap {
        let restart = Restart::No;
        Gap { from, to, restart }
    }

    #[test]
    fn untold_gap_is_the_time_nothing_was_kept_for() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let ran_on = gap(at(10), at(30));
        let restarted = |started| Gap {
            restart: Restart::At(at(started)),
            ..ran_on
        };
        let told = |gap, kept| {
            let untold = Untold::default();
            untold.gap(gap, kept);
            untold.take().unwrap_or_default()
        };

        let held = told(restarted(20), Kept::All);
        let noticed_late = told(restarted(5), Kept::Nothing);
        let old_loomd = Gap {
            restart: Restart::Unknown,
            ..ran_on
        };
        let kept_late = told(restarted(20), Kept::From(at(25)));
        let kept_before = told(restarted(20), Kept::From(at(9)));

        assert_eq!(told(ran_on, Kept::All), "");
        assert!(
            held.starts_with(
                "loomd was not running from 1970-01-01T00:00:10Z to 1970-01-01T00:00:20Z"
            ),
            "{held}"
        );
        assert!(
            noticed_late.contains("from 1970-01-01T00:00:05Z to 1970-01-01T00:00:30Z"),
            "{noticed_late}"
        );
        assert_eq!(told(old_loomd, Kept::All), told(old_loomd, Kept::Nothing));
        assert!(
            kept_late.contains("from 1970-01-01T00:00:10Z to 1970-01-01T00:00:25Z"),
            "{kept_late}"
        );
        assert_eq!(kept_before, held);
    }

    #[test]
    fn push_merged_holds_each_text_whole_under_its_meta() {
        let mut held = held(&["One\n\nmore".to_owned(), "Two\n".to_owned()]);

        let (push, _) = next(&mut held, None);

        let (_, id) = push.content.trim_end().rsplit_once(' ').unwrap();
        let id = id.trim_end_matches(')');
        assert_eq!(
            push.content,
            format!(
                "2 loom pushes in one, oldest first. Each starts at a line with {id}, its number \
                 and its attributes.\n\
                 \n--- {id} 1/2 {{\"id\":\"0\"}}\nOne\n\nmore\n\
                 \n--- {id} 2/2 {{\"id\":\"1\"}}\nTwo\n\
                 \n(loom push {id})\n"
            )
        );
        assert_eq!(push.meta, json!({"kind": "batch", "count": "2"}));
    }

    #[test]
    fn push_merged_stops_at_the_most_it_may_hold_and_leaves_the_rest() {
        let mut held = held(&["é".repeat(6_000), "b".repeat(6_000), "c".repeat(6_000)]);

        let (first, first_receipts) = next(&mut held, None);
        let (second, second_receipts) = next(&mut held, None);
        let ids = |receipts: Vec<Receipt>| -> Vec<String> {
            receipts.into_iter().map(|receipt| receipt.id).collect()
        };

        assert_eq!(first.meta["count"], "2");
        assert!(first.content.contains(&"b".repeat(6_000)));
        assert!(first.content.chars().count() <= MERGED_MAX);
        assert_eq!(second.meta["id"], "2");
        assert!(second.content.contains(&"c".repeat(6_000)));
        assert_eq!(ids(first_receipts), ["0", "1"]);
        assert_eq!(ids(second_receipts), ["2"]);
    }

    #[test]
    fn push_over_the_most_goes_alone_and_whole() {
        let long = "a".repeat(MERGED_MAX + 1);
        let mut held = held(&[long.clone(), "b".to_owned()]);

        let (first, _) = next(&mut held, None);

        assert!(first.content.starts_with(&long));
        assert_eq!(first.meta["id"], "0");
        assert_eq!(held.len(), 1);
    }

    #[test]
    fn push_ends_with_what_was_missed_from_the_first_gap_to_the_last() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let untold = Untold::default();
        untold.missed(gap(at(60), at(65)));
        untold.missed(gap(at(0), at(5)));

        let (push, _) = next(&mut held(&["Review note".to_owned()]), untold.take());

        let (_, ending) = push.content.split_once("Review note\n\n").unwrap();
        assert!(ending.starts_with(
            "Loom could not reach loomd from 1970-01-01T00:00:00Z to 1970-01-01T00:01:05Z: \
             changes and review notes in between may have been missed, and are pushed only if they \
             were kept for the loom labels this session holds."
        ));
        assert_eq!(untold.take(), None);
    }

    #[test]
    fn untold_labels_and_a_gap_are_told_together_and_once() {
        let untold = Untold::default();
        untold.missed(gap(SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH));
        untold.labels(true, "refused by one".to_owned());
        untold.labels(true, "refused by two".to_owned());

        let told = untold.take().unwrap();

        let lines: Vec<&str> = told.lines().collect();
        assert_eq!(lines.len(), 2, "{told}");
        assert!(lines[0].starts_with("Loom could not reach loomd"), "{told}");
        assert_eq!(lines[1], "refused by two");
        assert_eq!(untold.take(), None);
    }

    #[test]
    fn untold_labels_held_are_told_only_to_a_session_that_heard_of_a_refusal() {
        let untold = Untold::default();
        let held = || untold.labels(false, "held".to_owned());

        held();
        let never_refused = untold.take();
        untold.labels(true, "refused".to_owned());
        held();
        let never_heard = untold.take();
        untold.labels(true, "refused".to_owned());
        untold.take();
        held();
        let heard = untold.take();
        held();
        let heard_since = untold.take();

        assert_eq!(never_refused, None);
        assert_eq!(never_heard, None);
        assert_eq!(heard.as_deref(), Some("held"));
        assert_eq!(heard_since, None);
    }

    #[test]
    fn untold_outcome_of_a_call_waits_for_its_answer() {
        let untold = Untold::default();
        let (first, second) = (RequestId::Number(1), RequestId::Number(2));
        untold.labels(true, "refused before".to_owned());

        untold.labels_called(&first, false, "held by a call".to_owned());
        let answering = untold.take();
        untold.answered(&second, true);
        untold.answered(&first, true);
        let answered = untold.take();
        untold.labels_called(&second, false, "released by a call".to_owned());
        untold.answered(&second, false);
        let cancelled = untold.take();

        assert_eq!(answering, None);
        assert_eq!(answered, None);
        assert_eq!(cancelled.as_deref(), Some("released by a call"));
        assert_eq!(untold.take(), None);
    }

    #[test]
    fn untold_labels_replaced_while_their_call_is_answered_are_told_if_they_differ() {
        let untold = Untold::default();
        let call = RequestId::Number(1);
        let held = || untold.labels(false, "held".to_owned());

        untold.labels_called(&call, true, "refused".to_owned());
        held();
        untold.answered(&call, true);
        let after_refusal = untold.take();
        untold.labels_called(&call, false, "held by a call".to_owned());
        held();
        untold.answered(&call, true);
        let after_hold = untold.take();
        untold.labels_called(&call, false, "held by a call".to_owned());
        untold.answered(&call, false);
        held();
        let after_cancel = untold.take();

        assert_eq!(after_refusal.as_deref(), Some("held"));
        assert_eq!(after_hold, None);
        assert_eq!(after_cancel.as_deref(), Some("held"));
    }

    #[test]
    fn push_ends_with_all_that_is_untold_however_long() {
        let line = "x".repeat(MERGED_MAX);

        let (push, _) = next(&mut held(&["Review note".to_owned()]), Some(line.clone()));

        assert!(push.content.starts_with("Review note\n"));
        assert!(push.content.contains(&line));
    }
}
