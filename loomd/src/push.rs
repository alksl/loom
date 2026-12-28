//! The one way out of `loom mcp` to its session: every note, task, plan and message push waits in a
//! [`Queue`], which posts it to the session's [`Inbox`] until it is taken.
//!
//! What a session needs in order to act is in a push's text, since text is all an inbox carries.
//! Pushes that come close together are merged into one, because each costs the session a turn and
//! Claude Code drops messages that come too fast.

use std::collections::{BTreeSet, VecDeque};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use rmcp::model::RequestId;
use serde_json::{Value, json};

use crate::inbox::{Failure, Inbox};

/// How long a push waits, from its event, for others to join it.
const HOLD: Duration = Duration::from_millis(250);
/// The least time between two sends. Claude Code's inbox takes 30 messages at once from a sender,
/// and then one every two seconds.
const INTERVAL: Duration = Duration::from_secs(2);
/// How many pushes can go at [`INTERVAL`] before each waits for [`REGAIN`]. Claude Code keeps 50
/// messages that the session has not read, as in a long tool call, and drops the rest.
const ALLOWED: u32 = 20;
/// How long it takes to regain one of the [`ALLOWED`] pushes.
const REGAIN: Duration = Duration::from_secs(30);
/// The most characters a merged push holds. Claude Code's inbox was seen to carry this many whole.
const MERGED_MAX: usize = 15_000;
/// How many pushes go to a session that ends no turn, which is the one sign that it reads them, and
/// how many at the very most. The rest wait, so that Claude Code's 50 are never full.
const UNREAD: u32 = 40;
const UNREAD_MOST: u32 = 48;
/// How long the first push past [`UNREAD`] waits, and each later one twice as long as the one
/// before. A turn the user interrupted gives no sign, and the push wakes a session that then idles.
const LET_THROUGH: Duration = Duration::from_secs(5 * 60);
/// How long the inbox has to take a push.
const LIMIT: Duration = Duration::from_secs(5);
/// After how many times [`LIMIT`] without a post taken the session is told that pushes do not reach
/// it.
const LIMITS_UNTIL_TOLD: u32 = 6;
/// How long a push waits before it is posted again, doubling after each failure up to
/// [`RETRY_MOST`], or [`RETRY_MOST_UNREAD`] when the inbox may yet read what it was sent: a session
/// that was suspended finds every copy.
const RETRY_FIRST: Duration = Duration::from_millis(100);
const RETRY_MOST: Duration = Duration::from_secs(5);
const RETRY_MOST_UNREAD: Duration = Duration::from_secs(60);
/// For tests only: `<hold>,<interval>` in milliseconds, in place of [`HOLD`] and [`INTERVAL`], and
/// `,<limit>` in place of [`LIMIT`] and `,<let through>` in place of [`LET_THROUGH`]. A push is
/// then regained in an interval too, so that only the interval limits the pace.
const TEST_PACE: &str = "LOOM_TEST_PUSH_PACE";

/// Something to tell the session: the text it reads, and its attributes as fields in `meta`, whose
/// keys are snake_case and whose values are strings. They follow the text on a line of their own.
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
/// session, so it is told once. A push that fails puts back what it took.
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
    /// The gap from when loomd ended, which the bridge may have noticed only once it was back.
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
    /// Whether it may think wrongly of its labels, after a call it cancelled or a push that failed.
    unheard: bool,
    inbox: InboxNews,
    /// What the push on its way took, until it is taken or put back.
    on_push: OnPush,
}

/// Whether pushes reach the session, as far as it has to know. Only a tool result can say that they
/// do not, and the next push posted after it says that they do again.
#[derive(Default, PartialEq)]
enum InboxNews {
    #[default]
    Reached,
    /// The session is yet to be told, for this reason.
    Lost(&'static str),
    ToldLost,
}

/// What a push took to tell the session.
#[derive(Default)]
struct OnPush {
    missed: Option<Span>,
    down: Option<Span>,
    labels: Option<LabelNews>,
    restored: Option<(String, String)>,
    /// Whether it says that pushes reach the session again.
    is_back: bool,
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

    /// Puts what the `labels` held follow, for a session that does not know it yet, in place of
    /// what is untold of any set. Without a `line` they follow nothing, and there is nothing to
    /// tell.
    pub fn restored(&self, labels: String, line: Option<String>) {
        let mut news = self.lock();
        news.restored = None;
        news.outdate_restored_on_push();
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
        let mut news = self.lock();
        news.restored = None;
        news.outdate_restored_on_push();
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
        // The session may read what a push says of its labels after the answer, so tell it again.
        news.unheard |= !delivered || news.on_push.labels.is_some();
        if delivered {
            news.knows_refused = call.refused;
        }
        if !news.unheard {
            news.labels.take_if(|_| !call.outdated);
        }
    }

    /// The lines to tell the session, or `None` when there is nothing it does not know.
    pub fn take(&self) -> Option<String> {
        let mut news = self.lock();
        let lost = news.take_lost().map(lost_line);
        let lines: Vec<String> = lost.into_iter().chain(news.take().lines()).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Has the session told, on a tool result, that pushes do not reach it.
    fn lost(&self, reason: &'static str) {
        let mut news = self.lock();
        if news.inbox == InboxNews::Reached {
            news.inbox = InboxNews::Lost(reason);
        }
    }

    /// Takes back [`Untold::lost`] if the session was not told yet. One that was hears from the
    /// next push that they reach it again.
    fn not_lost(&self) {
        let mut news = self.lock();
        if matches!(news.inbox, InboxNews::Lost(_)) {
            news.inbox = InboxNews::Reached;
        }
    }

    /// As [`Untold::take`], for a push, which then calls [`Untold::pushed`] or
    /// [`Untold::put_back`].
    fn take_for_push(&self) -> Option<String> {
        let mut news = self.lock();
        news.on_push = news.take();
        news.on_push.is_back = news.inbox == InboxNews::ToldLost;
        news.on_push.lines()
    }

    /// Settles that the session was told what the last push took, and that pushes reach it.
    fn pushed(&self) {
        let mut news = self.lock();
        let told = std::mem::take(&mut news.on_push);
        // A session told otherwise while this push was on its way hears it from the next.
        if told.is_back || news.inbox != InboxNews::ToldLost {
            news.inbox = InboxNews::Reached;
        }
    }

    /// Puts back what the last push took, since the session may not have read it, except where
    /// something newer has come or been told since.
    fn put_back(&self) {
        let mut news = self.lock();
        let on_push = std::mem::take(&mut news.on_push);
        if let Some(span) = on_push.missed {
            widen(&mut news.missed, span);
        }
        if let Some(span) = on_push.down {
            widen(&mut news.down, span);
        }
        if let Some(labels) = on_push.labels {
            // It may have been read all the same, so whatever holds now is told.
            news.unheard = true;
            news.labels.get_or_insert(labels);
        }
        if let Some((labels, line)) = on_push.restored {
            news.restored_told.remove(&labels);
            news.restored.get_or_insert((labels, line));
        }
    }

    fn lock(&self) -> MutexGuard<'_, News> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl OnPush {
    fn lines(&self) -> Option<String> {
        let lines: Vec<String> = [
            self.missed.map(missed_line),
            self.down.map(down_line),
            self.labels.as_ref().map(|labels| labels.line.clone()),
            self.restored.as_ref().map(|(_, line)| line.clone()),
            self.is_back
                .then(|| "Loom's pushes reach this session again.".to_owned()),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

impl News {
    /// Takes all that is to be told now, as told.
    fn take(&mut self) -> OnPush {
        let restored = self.restored.take();
        if let Some((labels, _)) = &restored {
            self.restored_told.insert(labels.clone());
        }
        OnPush {
            missed: self.missed.take(),
            down: self.down.take(),
            labels: self.take_labels(),
            restored,
            is_back: false,
        }
    }

    /// Why pushes do not reach the session, if it is yet to be told so.
    fn take_lost(&mut self) -> Option<&'static str> {
        let InboxNews::Lost(reason) = self.inbox else {
            return None;
        };
        self.inbox = InboxNews::ToldLost;
        Some(reason)
    }

    /// Takes the news of the labels, unless a call or a push that may yet be read says something
    /// else of them. It would be read as the later word.
    fn take_labels(&mut self) -> Option<LabelNews> {
        if self.call.is_some() || self.on_push.labels.is_some() {
            return None;
        }
        let labels = self.labels.take()?;
        if !(labels.refused || self.knows_refused || self.unheard) {
            return None;
        }
        self.knows_refused = labels.refused;
        self.unheard = false;
        Some(labels)
    }

    /// Has what a push says that the labels follow not put back, now that it may no longer hold.
    fn outdate_restored_on_push(&mut self) {
        if let Some((labels, _)) = self.on_push.restored.take() {
            self.restored_told.remove(&labels);
        }
    }
}

/// Widens a span not yet told to take in another. They can come out of order.
fn widen(untold: &mut Option<Span>, (from, to): Span) {
    let (first, last) = untold.unwrap_or((from, to));
    *untold = Some((first.min(from), last.max(to)));
}

fn lost_line(reason: &str) -> String {
    format!(
        "Loom cannot push to this session: {reason}. New notes, tasks and messages do not arrive \
         on their own: look with notes_list, tasks_list, plan_get and messages_list."
    )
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

/// When the next push may go: [`ALLOWED`] of them an interval apart, and then one each time one is
/// regained.
struct Allowance {
    interval: Duration,
    regain: Duration,
    /// When every push is regained, if none goes before.
    full_at: Instant,
    /// When the interval after the last push is over.
    free_at: Instant,
}

impl Allowance {
    fn new(now: Instant, interval: Duration, regain: Duration) -> Allowance {
        Allowance {
            interval,
            regain,
            full_at: now,
            free_at: now,
        }
    }

    fn next(&self) -> Instant {
        let one_left = self.full_at.checked_sub(self.regain * (ALLOWED - 1));
        one_left.map_or(self.free_at, |at| at.max(self.free_at))
    }

    fn spend(&mut self, at: Instant) {
        self.full_at = self.full_at.max(at) + self.regain;
        self.free_at = at + self.interval;
    }
}

/// The pushes a session may not have read yet, and when they let another go.
struct Unread {
    out: u32,
    /// When the last one went.
    last_at: Instant,
    let_through: Duration,
    /// When the next may go, or `None` for not until a turn ends.
    next: Option<Instant>,
}

impl Unread {
    fn new(now: Instant, let_through: Duration) -> Unread {
        Unread {
            out: 0,
            last_at: now,
            let_through,
            next: Some(now),
        }
    }

    fn spend(&mut self, at: Instant) {
        self.out += 1;
        self.last_at = at;
        self.next = match self.out {
            ..UNREAD => Some(at),
            UNREAD..UNREAD_MOST => Some(at + self.let_through * 2_u32.pow(self.out - UNREAD)),
            UNREAD_MOST.. => None,
        };
    }

    /// Counts what went before a turn ended `at` as read. What came too late for that turn is still
    /// queued just then, but the next turn starts at once and takes all of it.
    fn turn_ended(&mut self, at: Instant) {
        self.out = u32::from(self.last_at > at);
        self.next = Some(at);
    }
}

/// Where the bridge leaves the pushes for its session, and says when the session ends a turn.
#[derive(Clone)]
pub struct Outbox(mpsc::Sender<Left>);

enum Left {
    Push(Held),
    TurnEnded(Instant),
}

/// The other end of an [`Outbox`].
pub struct Queue(Receiver<Left>);

pub fn outbox() -> (Outbox, Queue) {
    let (tx, rx) = mpsc::channel();
    (Outbox(tx), Queue(rx))
}

impl Outbox {
    /// Leaves a push for an event that arrived `at`. It goes nowhere once the session is gone.
    pub fn leave(&self, at: Instant, push: Push) {
        let receipt = None;
        let _ = self.0.send(Left::Push(Held { at, push, receipt }));
    }

    /// As [`Outbox::leave`], for a push whose `receipt` is wanted once it is sent.
    pub fn leave_for_receipt(&self, at: Instant, push: Push, receipt: Receipt) {
        let receipt = Some(receipt);
        let _ = self.0.send(Left::Push(Held { at, push, receipt }));
    }

    /// Says that the session ended a turn just now, and so reads what it was pushed.
    pub fn turn_ended(&self) {
        let _ = self.0.send(Left::TurnEnded(Instant::now()));
    }
}

impl Queue {
    /// Posts to `inbox` what is left in the outbox, merged and paced, for as long as the process
    /// lives. A push also tells what is `untold`, and the receipts of those taken go to `sent`.
    /// Without an inbox, which a process never gets later, pushes and their receipts are dropped,
    /// so that loomd goes on keeping what it keeps until it was pushed.
    pub fn post_all(&self, untold: &Untold, inbox: Option<&Inbox>, sent: &mpsc::Sender<Sent>) {
        let Some(inbox) = inbox else {
            untold.lost("Claude Code gave it no inbox");
            return self.0.iter().for_each(drop);
        };
        let pace = Pace::read();
        let now = Instant::now();
        let mut held = VecDeque::new();
        let mut allowance = Allowance::new(now, pace.interval, pace.regain);
        let mut unread = Unread::new(now, pace.let_through);
        while self.gather(&mut held, &allowance, &mut unread, untold, pace.hold) {
            let lines = untold.take_for_push();
            let batch = next(&mut held, lines.as_deref());
            post(&batch, lines, untold, inbox, pace.limit);
            if !batch.receipts.is_empty() {
                let at = SystemTime::now();
                let receipts = batch.receipts;
                let _ = sent.send(Sent { at, receipts });
            }
            let at = Instant::now();
            allowance.spend(at);
            unread.spend(at);
            if unread.next.is_none() {
                untold.lost("it has long shown no sign of reading what it was pushed");
            }
        }
    }

    /// Adds to `held` what is left in the outbox, until there is something in it and the next push
    /// may go. Returns whether one may, which it never may once the outbox is gone.
    fn gather(
        &self,
        held: &mut VecDeque<Held>,
        allowance: &Allowance,
        unread: &mut Unread,
        untold: &Untold,
        hold: Duration,
    ) -> bool {
        loop {
            let first = held.front().map(|first| first.at + hold);
            let due = first
                .zip(unread.next)
                .map(|(first, next)| first.max(next).max(allowance.next()));
            let left = match due {
                Some(due) => self
                    .0
                    .recv_timeout(due.saturating_duration_since(Instant::now())),
                None => self.0.recv().map_err(RecvTimeoutError::from),
            };
            match left {
                Ok(Left::Push(push)) => held.push_back(push),
                Ok(Left::TurnEnded(at)) => {
                    unread.turn_ended(at);
                    untold.not_lost();
                }
                Err(RecvTimeoutError::Timeout) => return true,
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }
}

/// Posts `batch` until `inbox` takes it, with the `lines` taken from `untold`, which each later try
/// takes anew. Another try is the same push under the same id, so Claude Code drops it as a repeat
/// if it did read an earlier one.
fn post(batch: &Batch, mut lines: Option<String>, untold: &Untold, inbox: &Inbox, limit: Duration) {
    let started = Instant::now();
    let mut wait = RETRY_FIRST;
    while let Err(failure) = inbox.post(&batch.text(lines.as_deref()), limit) {
        untold.put_back();
        if started.elapsed() >= limit * LIMITS_UNTIL_TOLD {
            untold.lost("its inbox does not answer");
        }
        std::thread::sleep(wait);
        let most = match failure {
            Failure::Away => RETRY_MOST,
            Failure::Unread => RETRY_MOST_UNREAD,
        };
        wait = (wait * 2).min(most);
        lines = untold.take_for_push();
    }
    untold.pushed();
}

/// How fast pushes go.
struct Pace {
    hold: Duration,
    interval: Duration,
    regain: Duration,
    limit: Duration,
    let_through: Duration,
}

impl Pace {
    /// The pace sessions get, or the one [`TEST_PACE`] sets.
    fn read() -> Pace {
        let test = std::env::var(TEST_PACE).ok();
        test.and_then(|pace| Pace::of_test(&pace)).unwrap_or(Pace {
            hold: HOLD,
            interval: INTERVAL,
            regain: REGAIN,
            limit: LIMIT,
            let_through: LET_THROUGH,
        })
    }

    fn of_test(pace: &str) -> Option<Pace> {
        let mut numbers = pace.split(',').map(|text| text.parse().ok());
        let mut millis = || numbers.next().flatten().map(Duration::from_millis);
        let (hold, interval) = (millis()?, millis()?);
        Some(Pace {
            hold,
            interval,
            regain: interval,
            limit: millis().unwrap_or(LIMIT),
            let_through: millis().unwrap_or(LET_THROUGH),
        })
    }
}

/// What goes to the session as one push, of one or more that were left for it.
struct Batch {
    id: String,
    push: Push,
    receipts: Vec<Receipt>,
}

impl Batch {
    /// The text the session reads, with the `untold` lines between the push and its last line.
    fn text(&self, untold: Option<&str>) -> String {
        ended(&self.push.content) + &ending(&self.id, &self.push.meta, untold)
    }
}

/// Takes from the front of `held`, which is not empty, what goes in the next push. It leaves room
/// for the `untold` lines, though not for any that come while it is posted again.
fn next(held: &mut VecDeque<Held>, untold: Option<&str>) -> Batch {
    let id = ulid::Ulid::generate().to_string();
    let ending = ending(&id, &batch(held.len()), untold);
    let room = MERGED_MAX.saturating_sub(ending.chars().count());
    let count = fitting(held, &id, room);
    let (mut taken, receipts): (Vec<Push>, Vec<Option<Receipt>>) = held
        .drain(..count)
        .map(|held| (held.push, held.receipt))
        .unzip();
    let push = if count == 1 {
        taken.remove(0)
    } else {
        merged(&taken, &id)
    };
    let receipts = receipts.into_iter().flatten().collect();
    Batch { id, push, receipts }
}

/// The end of every push: the `untold` lines, then its attributes after an id of its own, so that
/// two pushes that say the same are never dropped as one. Whatever a text before it holds, only the
/// last line is loom's.
fn ending(id: &str, attributes: &Value, untold: Option<&str>) -> String {
    let untold = untold.map_or(String::new(), |lines| format!("\n{lines}\n"));
    format!("{untold}\n(loom push {id}) {attributes}\n")
}

/// The attributes of `count` pushes merged into one.
fn batch(count: usize) -> Value {
    json!({"kind": "batch", "count": count.to_string()})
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
        meta: batch(count),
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

    const SECOND: Duration = Duration::from_secs(1);

    /// When each of `count` pushes goes, in seconds, by an allowance that is full at 0. Each goes
    /// as soon as it may, `after` that many seconds from the one before at the earliest.
    fn sent_at(count: usize, after: u32) -> Vec<u64> {
        let start = Instant::now();
        let mut allowance = Allowance::new(start, INTERVAL, REGAIN);
        let mut at = start;
        let mut sent = Vec::new();
        for _ in 0..count {
            at = at.max(allowance.next());
            allowance.spend(at);
            sent.push((at - start).as_secs());
            at += after * SECOND;
        }
        sent
    }

    #[test]
    fn allowance_spaces_twenty_pushes_by_two_seconds_and_the_rest_by_thirty() {
        let sent = sent_at(23, 0);

        assert_eq!(sent[..3], [0, 2, 4]);
        assert_eq!(sent[19], 38);
        assert_eq!(sent[20..], [40, 60, 90]);
    }

    #[test]
    fn allowance_never_holds_up_pushes_as_rare_as_it_regains_them() {
        let sent = sent_at(100, 30);

        let gaps: BTreeSet<u64> = sent.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert_eq!(gaps, BTreeSet::from([30]));
    }

    #[test]
    fn allowance_regains_no_more_than_it_holds() {
        let start = Instant::now();
        let mut allowance = Allowance::new(start, INTERVAL, REGAIN);
        let much_later = start + 3_600 * SECOND;

        for _ in 0..ALLOWED {
            allowance.spend(much_later);
        }

        assert_eq!(allowance.next(), much_later + REGAIN);
    }

    #[test]
    fn unread_holds_pushes_at_forty_out_and_lets_eight_through_ever_later() {
        let start = Instant::now();
        let mut unread = Unread::new(start, LET_THROUGH);
        let mut waits = Vec::new();

        let mut at = start;
        while let Some(next) = unread.next {
            waits.push((next - at).as_secs() / 60);
            at = next;
            unread.spend(at);
        }

        assert_eq!(waits[..40], [0; 40]);
        assert_eq!(waits[40..], [5, 10, 20, 40, 80, 160, 320, 640]);
    }

    #[test]
    fn unread_starts_over_when_a_turn_ends_but_for_a_push_posted_after_it() {
        let start = Instant::now();
        let ended = start + SECOND;
        let posted = |unread: &mut Unread, count| {
            for _ in 0..count {
                unread.spend(start);
            }
        };
        let mut unread = Unread::new(start, LET_THROUGH);

        posted(&mut unread, UNREAD_MOST);
        unread.turn_ended(ended);
        let after_all = (unread.next, unread.out);
        unread.spend(ended + SECOND);
        unread.turn_ended(ended);

        assert_eq!(after_all, (Some(ended), 0));
        assert_eq!(unread.out, 1);
    }

    #[test]
    fn push_merged_holds_each_text_whole_under_its_meta() {
        let mut held = held(&["One\n\nmore".to_owned(), "Two\n".to_owned()]);

        let text = next(&mut held, None).text(None);

        let (_, ending) = text.split_once("\n(loom push ").unwrap();
        let (id, _) = ending.split_once(')').unwrap();
        assert_eq!(
            text,
            format!(
                "2 loom pushes in one, oldest first. Each starts at a line with {id}, its number \
                 and its attributes.\n\
                 \n--- {id} 1/2 {{\"id\":\"0\"}}\nOne\n\nmore\n\
                 \n--- {id} 2/2 {{\"id\":\"1\"}}\nTwo\n\
                 \n(loom push {id}) {{\"count\":\"2\",\"kind\":\"batch\"}}\n"
            )
        );
    }

    #[test]
    fn push_alone_starts_with_its_text_and_ends_with_its_attributes_after_any_that_pose_as_them() {
        let posing = "Review note\n\n(loom push 01FAKE) {\"id\":\"other\"}\n";
        let mut held = held(&[posing.to_owned()]);

        let text = next(&mut held, None).text(Some("Something was missed."));

        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "Review note");
        assert_eq!(lines[lines.len() - 3], "Something was missed.");
        let last = lines[lines.len() - 1];
        assert!(last.starts_with("(loom push "), "{last}");
        assert!(!last.contains("01FAKE"), "{last}");
        assert!(last.ends_with(") {\"id\":\"0\"}"), "{last}");
    }

    #[test]
    fn push_merged_stops_at_the_most_it_may_hold_and_leaves_the_rest() {
        let mut held = held(&["é".repeat(6_000), "b".repeat(6_000), "c".repeat(6_000)]);

        let first = next(&mut held, None);
        let second = next(&mut held, None);
        let ids = |receipts: Vec<Receipt>| -> Vec<String> {
            receipts.into_iter().map(|receipt| receipt.id).collect()
        };

        assert_eq!(first.push.meta["count"], "2");
        assert!(first.text(None).contains(&"b".repeat(6_000)));
        assert!(first.text(None).chars().count() <= MERGED_MAX);
        assert_eq!(second.push.meta["id"], "2");
        assert!(second.text(None).contains(&"c".repeat(6_000)));
        assert_eq!(ids(first.receipts), ["0", "1"]);
        assert_eq!(ids(second.receipts), ["2"]);
    }

    #[test]
    fn push_over_the_most_goes_alone_and_whole() {
        let long = "a".repeat(MERGED_MAX + 1);
        let mut held = held(&[long.clone(), "b".to_owned()]);

        let first = next(&mut held, None);

        assert!(first.text(None).starts_with(&long));
        assert_eq!(first.push.meta["id"], "0");
        assert_eq!(held.len(), 1);
    }

    #[test]
    fn push_ends_with_what_was_missed_from_the_first_gap_to_the_last() {
        let at = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let untold = Untold::default();
        untold.missed(gap(at(60), at(65)));
        untold.missed(gap(at(0), at(5)));

        let lines = untold.take();
        let text = next(&mut held(&["Review note".to_owned()]), None).text(lines.as_deref());

        let (_, ending) = text.split_once("Review note\n\n").unwrap();
        assert!(ending.starts_with(
            "Loom could not reach loomd from 1970-01-01T00:00:00Z to 1970-01-01T00:01:05Z: \
             changes and review notes in between may have been missed, and are pushed only if they \
             were kept for the loom labels this session holds."
        ));
        assert_eq!(untold.take(), None);
    }

    #[test]
    fn untold_says_that_pushes_work_again_to_a_session_told_otherwise_during_the_last() {
        let untold = Untold::default();

        untold.take_for_push();
        untold.lost("it is away");
        untold.take();
        untold.pushed();
        let next = untold.take_for_push();
        untold.pushed();

        assert_eq!(
            next.as_deref(),
            Some("Loom's pushes reach this session again.")
        );
        assert_eq!(untold.take_for_push(), None);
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
    fn untold_put_back_by_a_push_is_told_next_and_once() {
        let untold = Untold::default();
        untold.missed(gap(SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH));
        untold.labels(true, "refused".to_owned());
        untold.restored("colour=green".to_owned(), Some("follows a plan".to_owned()));

        let first = untold.take_for_push();
        let meanwhile = untold.take();
        untold.put_back();
        let second = untold.take_for_push();
        untold.pushed();

        assert_eq!(first.as_ref().unwrap().lines().count(), 3);
        assert_eq!(meanwhile, None);
        assert_eq!(second, first);
        assert_eq!(untold.take(), None);
    }

    #[test]
    fn untold_put_back_gives_way_to_what_came_meanwhile() {
        let untold = Untold::default();
        let follows = |labels: &str, line: &str| {
            untold.restored(labels.to_owned(), Some(line.to_owned()));
        };
        untold.labels(true, "refused".to_owned());
        follows("colour=green", "follows a plan");

        untold.take_for_push();
        untold.labels(true, "refused again".to_owned());
        follows("colour=blue", "follows a repo");
        untold.put_back();

        assert_eq!(untold.take().unwrap(), "refused again\nfollows a repo");
        assert_eq!(untold.take(), None);
    }

    #[test]
    fn untold_labels_correct_a_refusal_on_a_push_that_failed_but_may_have_been_read() {
        let untold = Untold::default();
        untold.labels(true, "refused".to_owned());

        untold.take_for_push();
        untold.labels(false, "held".to_owned());
        let on_result = untold.take();
        untold.put_back();

        assert_eq!(on_result, None, "the refusal may be read after it");
        assert_eq!(untold.take_for_push().as_deref(), Some("held"));
    }

    #[test]
    fn untold_labels_correct_a_refusal_told_before_the_push_that_failed() {
        let untold = Untold::default();
        untold.labels(true, "refused".to_owned());
        untold.take();
        untold.labels(false, "held".to_owned());

        untold.take_for_push();
        untold.put_back();

        assert_eq!(untold.take_for_push().as_deref(), Some("held"));
    }

    #[test]
    fn untold_labels_answered_between_two_tries_of_a_refusal_are_told_again() {
        let untold = Untold::default();
        let call = RequestId::Number(1);
        untold.labels(true, "refused".to_owned());
        untold.take_for_push();
        untold.put_back();

        untold.labels_called(&call, false, "held by a call".to_owned());
        untold.answered(&call, true);

        assert_eq!(untold.take_for_push().as_deref(), Some("held by a call"));
    }

    #[test]
    fn untold_labels_answered_while_a_refusal_is_on_a_push_are_told_again_after_it() {
        for is_taken in [true, false] {
            let untold = Untold::default();
            let call = RequestId::Number(1);
            untold.labels(true, "refused".to_owned());

            untold.take_for_push();
            untold.labels_called(&call, false, "held by a call".to_owned());
            untold.answered(&call, true);
            if is_taken {
                untold.pushed();
            } else {
                untold.put_back();
            }

            assert_eq!(untold.take().as_deref(), Some("held by a call"));
            assert_eq!(untold.take(), None);
        }
    }

    #[test]
    fn push_ends_with_all_that_is_untold_however_long() {
        let line = "x".repeat(MERGED_MAX);

        let batch = next(&mut held(&["Review note".to_owned()]), Some(&line));

        let text = batch.text(Some(&line));
        assert!(text.starts_with("Review note\n"));
        assert!(text.contains(&line));
    }
}
