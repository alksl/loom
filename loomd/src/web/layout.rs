//! Where everything in a graph goes: the boxes, the arrows between them and the plans' titles.
//! [`layout`] is a function of its input alone, so the same tasks always give the same picture.
//!
//! Tasks stand in columns, one to the right of their deepest blocker, and in a band for each plan.
//! All the arrows from one blocker make a net: they leave its box together and part where their
//! ways do. A net runs up and down only in the gaps between columns, on a track of its own, and
//! passes a column on a lane between the boxes. The arrow that closes a cycle has its own net.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;

use super::text;

/// A task to place.
#[derive(Clone, Debug)]
pub(super) struct Step {
    /// The band it stands in, as an index into the titles.
    pub(super) band: usize,
    /// How high its text makes its box.
    pub(super) height: i32,
    /// The tasks it waits for, as indexes into the steps.
    pub(super) blockers: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Rect {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: i32,
    pub(super) height: i32,
}

#[derive(Debug, PartialEq)]
pub(super) struct Picture {
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) bands: Vec<Band>,
    /// Each step's box.
    pub(super) boxes: Vec<Rect>,
    pub(super) arrows: Vec<Arrow>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Band {
    /// The room its title and progress have, which no arrow enters.
    pub(super) head: Rect,
    /// All that is below the head.
    pub(super) body: Rect,
    /// The label over its tasks without a dependency, when it has any.
    pub(super) loose: Option<Rect>,
    /// Its steps, column by column and each from the top, those without a dependency last.
    pub(super) steps: Vec<usize>,
}

/// An arrow from a blocker to a task that waits for it.
#[derive(Debug, PartialEq)]
pub(super) struct Arrow {
    pub(super) from: usize,
    pub(super) to: usize,
    /// Its corners. The first is on the right side of `from`, the last on the left side of `to`.
    pub(super) points: Vec<(i32, i32)>,
    /// Whether it closes a cycle, and so points back.
    pub(super) closes: bool,
}

/// How wide every box is.
pub(super) const BOX_WIDTH: i32 = 248;
/// The font size of a band's title.
const TITLE: f64 = 16.0;
/// How much wider bold text is than the text [`text::width`] measures.
const BOLD: f64 = 1.1;
/// The width of a plan's status and progress beside its title.
const SUMMARY: f64 = 340.0;
const HEAD_MAX: i32 = 900;
const HEAD_LINE: i32 = 25;
const SUMMARY_LINE: i32 = 21;
/// Between one band and the next.
const BAND_GAP: i32 = 22;
/// Between a band's edge and what is in it.
const PADDING: i32 = 14;
const LOOSE_LABEL: i32 = 22;
/// In how many columns the tasks without a dependency stand, at most.
const LOOSE_COLUMNS: usize = 5;

const GAP_MIN: i32 = 56;
/// From a column to the first track beside it.
const GAP_LEFT: i32 = 16;
/// From the last track to the next column, with room for an arrowhead.
const GAP_RIGHT: i32 = 24;
const TRACK: i32 = 9;
/// How far apart lines on the same track are, so that they do not look like one.
const ALIGNED: i32 = 30;

const BOX_APART: i32 = 20;
const LANE_APART: i32 = 11;
const LANE_FROM_BOX: i32 = 14;
/// Around the lane of an arrow that points back, which has a label.
const BACK_APART: i32 = 18;
/// How far below its top an arrow would meet a box: the middle of its first line.
const ANCHOR: i32 = 20;
/// How far from a box's corners its arrows stay.
const CORNER: i32 = 10;
/// How far apart arrows meet a box, and how far they stay from other lines there. The later pairs
/// are for a box where the first leave no room.
const PORTS: [(i32, i32); 4] = [(10, 5), (8, 3), (6, 2), (5, 0)];
/// What an arrow that meets a box out of line costs, beside how far out of line it is.
const JOG: i32 = 20;
/// How many times a band is put in a better order.
const SWEEPS: usize = 14;

struct Link {
    from: usize,
    to: usize,
    closes: bool,
    /// The lane it passes columns on, as an index into the items.
    lane: Option<usize>,
}

/// What takes room in a band: a box, or a lane through the columns from `first` to `last`.
struct Item {
    band: usize,
    first: usize,
    last: usize,
    height: i32,
    kind: Kind,
    /// Whose arrows meet: a net has the number of its blocker, and one that points back a number
    /// after those.
    net: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Box,
    Lane,
    Back,
}

impl Item {
    /// How far below its top the item's arrows are.
    fn anchor(&self) -> i32 {
        match self.kind {
            Kind::Box => ANCHOR,
            _ => 0,
        }
    }
}

/// A join of two items by a net, from left to right, or for an arrow that points back in the
/// direction of the arrow.
struct Join {
    from: usize,
    to: usize,
    back: bool,
}

pub(super) fn layout(titles: &[&str], steps: &[Step]) -> Picture {
    let (mut links, order) = links(steps);
    let mut column = columns(&order, &links);
    let mut items = boxes(steps, &links, &column);
    let joins = join(&mut links, &mut items);
    let is_linked = is_linked(steps.len(), &links);
    let arranged = arrange_bands(titles.len(), &items, &joins, &is_linked);

    let rooms = head_rooms(titles.len(), &items, &joins);
    let (mut bands, tops) = stack(titles, steps, &rooms, &arranged, &items, &mut column);
    let ports = Ports::new(&links, &items, &tops);
    let mut trunks = trunks(&links, &items, &tops, &ports);
    let across = Across::new(column.iter().max().map_or(0, |last| last + 1), &mut trunks);

    let boxes: Vec<Rect> = (0..steps.len())
        .map(|step| Rect {
            x: across.columns[column[step]],
            y: tops[step],
            width: BOX_WIDTH,
            height: items[step].height,
        })
        .collect();
    let left = across.columns.first().copied().unwrap_or(PADDING);
    for (at, band) in bands.iter_mut().enumerate() {
        band.head.x = left;
        band.body.width = across.width.max(left + band.head.width);
        if let Some(label) = &mut band.loose {
            label.x = left;
        }
        band.steps = in_order(at, steps, &boxes, &is_linked);
    }
    Picture {
        width: bands.iter().map(|b| b.body.width).max().unwrap_or(0),
        height: bands.last().map_or(0, |b| b.body.y + b.body.height),
        arrows: arrows(&links, &items, &tops, &ports, &trunks, &boxes),
        boxes,
        bands,
    }
}

/// Every dependency once, with those marked that close a cycle, and the steps in an order in which
/// the other arrows only lead forward.
fn links(steps: &[Step]) -> (Vec<Link>, Vec<usize>) {
    let mut links = Vec::new();
    for (to, step) in steps.iter().enumerate() {
        for &from in &step.blockers {
            links.push(Link {
                from,
                to,
                closes: false,
                lane: None,
            });
        }
    }
    links.sort_by_key(|l| (l.from, l.to));
    links.dedup_by_key(|l| (l.from, l.to));
    let order = mark_closing(steps.len(), &mut links);
    (links, order)
}

/// Follows the arrows from the tasks that wait for nothing, then from the rest, and marks each
/// arrow that leads back to a task on the way it came. Returns the tasks, each before those that
/// the other arrows lead to.
fn mark_closing(count: usize, links: &mut [Link]) -> Vec<usize> {
    #[derive(Clone, Copy, PartialEq)]
    enum Seen {
        No,
        OnTheWay,
        Done,
    }
    let mut waits = vec![false; count];
    for link in links.iter() {
        waits[link.to] = true;
    }
    let out = grouped(count, links, |l| l.from);
    let (free, held): (Vec<usize>, Vec<usize>) = (0..count).partition(|&step| !waits[step]);
    let mut seen = vec![Seen::No; count];
    let mut order = Vec::with_capacity(count);
    for start in free.into_iter().chain(held) {
        if seen[start] != Seen::No {
            continue;
        }
        seen[start] = Seen::OnTheWay;
        let mut way = vec![(start, 0)];
        while let Some((step, next)) = way.last_mut() {
            let Some(&link) = out[*step].get(*next) else {
                seen[*step] = Seen::Done;
                order.push(*step);
                way.pop();
                continue;
            };
            *next += 1;
            let to = links[link].to;
            match seen[to] {
                Seen::OnTheWay => links[link].closes = true,
                Seen::No => {
                    seen[to] = Seen::OnTheWay;
                    way.push((to, 0));
                }
                Seen::Done => {}
            }
        }
    }
    order.reverse();
    order
}

/// The indexes of the links for each step that `key` gives.
fn grouped(count: usize, links: &[Link], key: impl Fn(&Link) -> usize) -> Vec<Vec<usize>> {
    let mut groups = vec![Vec::new(); count];
    for (at, link) in links.iter().enumerate() {
        groups[key(link)].push(at);
    }
    groups
}

/// Each task's column: one to the right of its deepest blocker. `order` has every blocker before
/// the tasks that wait for it.
fn columns(order: &[usize], links: &[Link]) -> Vec<usize> {
    let out = grouped(order.len(), links, |l| l.from);
    let mut column = vec![0; order.len()];
    for &step in order {
        for link in out[step].iter().map(|&at| &links[at]).filter(|l| !l.closes) {
            column[link.to] = column[link.to].max(column[step] + 1);
        }
    }
    column
}

fn is_linked(count: usize, links: &[Link]) -> Vec<bool> {
    let mut linked = vec![false; count];
    for link in links {
        linked[link.from] = true;
        linked[link.to] = true;
    }
    linked
}

/// An item for each step, as high as its text and its arrows need.
fn boxes(steps: &[Step], links: &[Link], column: &[usize]) -> Vec<Item> {
    let into = grouped(steps.len(), links, |l| l.to);
    let height = |step: usize| {
        let arrows = into[step].len() as i32;
        steps[step]
            .height
            .max(2 * CORNER + PORTS[0].0 * (arrows + 1))
    };
    (0..steps.len())
        .map(|step| Item {
            band: steps[step].band,
            first: column[step],
            last: column[step],
            height: height(step),
            kind: Kind::Box,
            net: step,
        })
        .collect()
}

/// Adds a lane for every net that passes a column, one in each band it has such an arrow into,
/// and one for each arrow that points back. Returns how the nets join the items.
fn join(links: &mut [Link], items: &mut Vec<Item>) -> Vec<Join> {
    let steps = items.len();
    let mut lanes: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut joins = Vec::new();
    for (at, link) in links.iter_mut().enumerate() {
        let (from, to) = (items[link.from].first, items[link.to].first);
        let band = items[link.to].band;
        if !link.closes && to == from + 1 {
            joins.push(Join {
                from: link.from,
                to: link.to,
                back: false,
            });
            continue;
        }
        let new = items.len();
        let lane = if link.closes {
            new
        } else {
            *lanes.entry((link.from, band)).or_insert(new)
        };
        if lane == new {
            let (first, last, kind, net) = match link.closes {
                true => (to, from, Kind::Back, steps + at),
                false => (from + 1, to - 1, Kind::Lane, link.from),
            };
            items.push(Item {
                band,
                first,
                last,
                height: 0,
                kind,
                net,
            });
            joins.push(Join {
                from: link.from,
                to: lane,
                back: link.closes,
            });
        }
        if !link.closes {
            items[lane].last = items[lane].last.max(to - 1);
        }
        joins.push(Join {
            from: lane,
            to: link.to,
            back: link.closes,
        });
        link.lane = Some(lane);
    }
    joins
}

/// How a net pulls an item: towards another item of its band, or out of the band.
#[derive(Clone, Copy)]
enum Pull {
    Item(usize),
    Up,
    Down,
}

/// The pulls on each item, from the items left of it and from those right of it.
struct Pulls {
    left: Vec<Vec<Pull>>,
    right: Vec<Vec<Pull>>,
}

impl Pulls {
    fn new(items: &[Item], joins: &[Join]) -> Pulls {
        let mut pulls = Pulls {
            left: vec![Vec::new(); items.len()],
            right: vec![Vec::new(); items.len()],
        };
        let towards = |at: usize, other: usize| match items[other].band.cmp(&items[at].band) {
            Ordering::Less => Pull::Up,
            Ordering::Equal => Pull::Item(other),
            Ordering::Greater => Pull::Down,
        };
        for join in joins {
            pulls.right[join.from].push(towards(join.from, join.to));
            pulls.left[join.to].push(towards(join.to, join.from));
        }
        pulls
    }
}

/// The items of one band from its top, and how high they are together.
#[derive(Clone, Default)]
struct Arranged {
    tops: Vec<(usize, i32)>,
    height: i32,
}

fn arrange_bands(
    bands: usize,
    items: &[Item],
    joins: &[Join],
    is_linked: &[bool],
) -> Vec<Arranged> {
    let mut members = vec![Vec::new(); bands];
    for (at, item) in items.iter().enumerate() {
        if is_linked.get(at) != Some(&false) {
            members[item.band].push(at);
        }
    }
    let pulls = Pulls::new(items, joins);
    let mut tops = vec![0; items.len()];
    members
        .into_iter()
        .map(|members| arrange(members, items, joins, &pulls, &mut tops))
        .collect()
}

/// Orders a band's items towards what they are joined to, sweeping right and left in turn, and
/// keeps the order whose arrows cross least and then run straightest.
fn arrange(
    mut order: Vec<usize>,
    items: &[Item],
    joins: &[Join],
    pulls: &Pulls,
    tops: &mut [i32],
) -> Arranged {
    let Some(&any) = order.first() else {
        return Arranged::default();
    };
    let band = items[any].band;
    let component = components(&order, items, joins);
    let joins: Vec<&Join> = joins
        .iter()
        .filter(|j| !j.back && (items[j.from].band == band || items[j.to].band == band))
        .collect();
    order.sort_by_key(|at| (component[at], items[*at].first));
    let mut best = Arranged::default();
    let mut least = f64::INFINITY;
    for sweep in 0..SWEEPS {
        let height = settle(&order, items, pulls, tops);
        let cost = cost(&order, items, &joins, tops, band);
        if cost < least {
            least = cost;
            best = Arranged {
                tops: order.iter().map(|&at| (at, tops[at])).collect(),
                height,
            };
        }
        let side = if sweep % 2 == 0 {
            &pulls.left
        } else {
            &pulls.right
        };
        let key: BTreeMap<usize, f64> = order
            .iter()
            .map(|&at| (at, barycenter(at, &side[at], items, tops, height)))
            .collect();
        order.sort_by(|a, b| {
            let rank = component[a].cmp(&component[b]);
            rank.then(key[a].total_cmp(&key[b]))
        });
    }
    best
}

/// The first item of the group each item is in, where a group is joined within the band.
fn components(order: &[usize], items: &[Item], joins: &[Join]) -> BTreeMap<usize, usize> {
    let mut group: BTreeMap<usize, usize> = order.iter().map(|&at| (at, at)).collect();
    fn root(group: &BTreeMap<usize, usize>, mut at: usize) -> usize {
        while group[&at] != at {
            at = group[&at];
        }
        at
    }
    for join in joins {
        if group.contains_key(&join.from) && items[join.from].band == items[join.to].band {
            let (a, b) = (root(&group, join.from), root(&group, join.to));
            group.insert(a.max(b), a.min(b));
        }
    }
    order.iter().map(|&at| (at, root(&group, at))).collect()
}

fn barycenter(at: usize, pulls: &[Pull], items: &[Item], tops: &[i32], height: i32) -> f64 {
    if pulls.is_empty() {
        return f64::from(tops[at] + items[at].anchor());
    }
    let place = |pull: &Pull| match *pull {
        Pull::Item(other) => f64::from(tops[other] + items[other].anchor()),
        Pull::Up => -f64::from(BOX_APART),
        Pull::Down => f64::from(height + BOX_APART),
    };
    pulls.iter().map(place).sum::<f64>() / pulls.len() as f64
}

/// Sets the items down in `order`, each as high up as those before it let it, then moves each
/// towards what it is joined to while there is room. Returns the height they take.
fn settle(order: &[usize], items: &[Item], pulls: &Pulls, tops: &mut [i32]) -> i32 {
    let mut above: Vec<Vec<(usize, i32)>> = Vec::with_capacity(order.len());
    let mut below: BTreeMap<usize, Vec<(usize, i32)>> = BTreeMap::new();
    let mut in_column: BTreeMap<usize, usize> = BTreeMap::new();
    let mut in_gap: BTreeMap<usize, usize> = BTreeMap::new();
    for &at in order {
        let item = &items[at];
        let mut over: BTreeSet<usize> = (item.first..=item.last)
            .filter_map(|column| in_column.insert(column, at))
            .collect();
        if item.kind != Kind::Box {
            // Lanes that meet in a gap stay apart there too.
            over.extend((item.first..=item.last + 1).filter_map(|gap| in_gap.insert(gap, at)));
        }
        let over: Vec<(usize, i32)> = over
            .into_iter()
            .map(|other| (other, items[other].height + apart(&items[other], item)))
            .collect();
        tops[at] = over
            .iter()
            .map(|(other, by)| tops[*other] + by)
            .max()
            .unwrap_or(0);
        for &(other, by) in &over {
            below.entry(other).or_default().push((at, by));
        }
        above.push(over);
    }
    let height = order
        .iter()
        .map(|&at| tops[at] + items[at].height)
        .max()
        .unwrap_or(0);
    let mut move_one = |at: usize, over: &[(usize, i32)]| {
        let low = over
            .iter()
            .map(|(other, by)| tops[*other] + by)
            .max()
            .unwrap_or(0);
        let under = below.get(&at).into_iter().flatten();
        let high = under
            .map(|(other, by)| tops[*other] - by)
            .min()
            .unwrap_or(height - items[at].height);
        if let Some(wish) = wish(at, items, pulls, tops, low, high) {
            tops[at] = wish.clamp(low, high.max(low));
        }
    };
    for _ in 0..5 {
        for (&at, over) in order.iter().zip(&above) {
            move_one(at, over);
        }
        for (&at, over) in order.iter().zip(&above).rev() {
            move_one(at, over);
        }
    }
    height
}

/// Where an item would be level with the middle one of those it is joined to.
fn wish(
    at: usize,
    items: &[Item],
    pulls: &Pulls,
    tops: &[i32],
    low: i32,
    high: i32,
) -> Option<i32> {
    let pulls = || pulls.left[at].iter().chain(&pulls.right[at]);
    let mut level: Vec<i32> = pulls()
        .filter_map(|pull| match *pull {
            Pull::Item(other) => Some(tops[other] + items[other].anchor()),
            _ => None,
        })
        .collect();
    level.sort_unstable();
    if let Some(middle) = level.get(level.len().saturating_sub(1) / 2) {
        return Some(middle - items[at].anchor());
    }
    let down = pulls().filter(|p| matches!(p, Pull::Down)).count();
    let up = pulls().count() - down;
    Some(if down > up { high } else { low })
}

/// How far apart two items in the same column stay.
fn apart(one: &Item, other: &Item) -> i32 {
    match (one.kind, other.kind) {
        (Kind::Back, _) | (_, Kind::Back) => BACK_APART,
        (Kind::Box, Kind::Box) => BOX_APART,
        (Kind::Lane, Kind::Lane) => LANE_APART,
        _ => LANE_FROM_BOX,
    }
}

/// How hard a band is to read: how often its arrows cross, and a little for each step they climb.
fn cost(order: &[usize], items: &[Item], joins: &[&Join], tops: &[i32], band: usize) -> f64 {
    const FAR: i32 = 1_000_000;
    let level = |at: usize| match items[at].band.cmp(&band) {
        Ordering::Less => -FAR,
        Ordering::Equal => tops[at] + items[at].anchor(),
        Ordering::Greater => FAR,
    };
    let mut gaps: BTreeMap<usize, Vec<(i32, i32)>> = BTreeMap::new();
    let mut climbed = 0.0;
    for join in joins {
        let ends = (level(join.from), level(join.to));
        // An arrow can leave its net's lane before the lane's end.
        gaps.entry(items[join.to].first).or_default().push(ends);
        climbed += f64::from((ends.0 - ends.1).abs().min(1000));
    }
    for &at in order.iter().filter(|&&at| items[at].kind == Kind::Lane) {
        for gap in items[at].first + 1..=items[at].last {
            gaps.entry(gap).or_default().push((tops[at], tops[at]));
        }
    }
    let crossings: usize = gaps.values().map(|ends| crossings(ends)).sum();
    crossings as f64 * 60.0 + climbed
}

fn crossings(ends: &[(i32, i32)]) -> usize {
    let crosses =
        |a: &(i32, i32), b: &(i32, i32)| (a.0 < b.0 && a.1 > b.1) || (a.0 > b.0 && a.1 < b.1);
    let earlier =
        |(at, one): (usize, &(i32, i32))| ends[..at].iter().filter(|o| crosses(one, o)).count();
    ends.iter().enumerate().map(earlier).sum()
}

/// How much room each band's head has before the first gap in which an arrow passes it.
fn head_rooms(bands: usize, items: &[Item], joins: &[Join]) -> Vec<i32> {
    let mut rooms = vec![HEAD_MAX; bands];
    for join in joins {
        let (from, to) = (&items[join.from], &items[join.to]);
        let gap = match join.back {
            // Up or down on the right of its blocker, then level to the task.
            true if from.kind == Kind::Box => from.last + 1,
            true => continue,
            false => to.first,
        };
        let passed = match from.band <= to.band {
            true => from.band + 1..to.band + 1,
            false => to.band + 1..from.band + 1,
        };
        let gap = gap as i32;
        for band in passed {
            rooms[band] = rooms[band].min(gap * BOX_WIDTH + (gap - 1) * GAP_MIN);
        }
    }
    rooms
}

fn head_height(title: &str, room: i32) -> i32 {
    let size = TITLE * BOLD;
    if text::width(title, size) + SUMMARY <= f64::from(room) {
        return HEAD_LINE;
    }
    let summary = if SUMMARY <= f64::from(room) { 1 } else { 2 };
    HEAD_LINE * text::lines(title, size, f64::from(room)) as i32 + SUMMARY_LINE * summary
}

/// Puts the bands under each other, and the tasks without a dependency in the columns of their
/// grid. Returns the bands, without what depends on where the columns are, and every item's top.
fn stack(
    titles: &[&str],
    steps: &[Step],
    rooms: &[i32],
    arranged: &[Arranged],
    items: &[Item],
    column: &mut [usize],
) -> (Vec<Band>, Vec<i32>) {
    let mut tops = vec![0; items.len()];
    let mut bands = Vec::new();
    let mut y = 0;
    for (band, title) in titles.iter().enumerate() {
        let part = |y, width, height| Rect {
            x: 0,
            y,
            width,
            height,
        };
        let head = part(y, rooms[band], head_height(title, rooms[band]));
        let start = y + head.height + 6;
        y = start + PADDING;
        for &(at, top) in &arranged[band].tops {
            tops[at] = y + top;
        }
        if !arranged[band].tops.is_empty() {
            y += arranged[band].height + PADDING;
        }
        let linked: BTreeSet<usize> = arranged[band].tops.iter().map(|(at, _)| *at).collect();
        let loose = (0..steps.len()).filter(|at| steps[*at].band == band && !linked.contains(at));
        let loose: Vec<usize> = loose.collect();
        let label = (!loose.is_empty()).then(|| part(y, BOX_WIDTH, LOOSE_LABEL));
        if label.is_some() {
            y += LOOSE_LABEL + 6;
        }
        for row in loose.chunks(LOOSE_COLUMNS) {
            for (at, &step) in row.iter().enumerate() {
                column[step] = at;
                tops[step] = y;
            }
            y += row.iter().map(|&at| items[at].height).max().unwrap_or(0) + PADDING;
        }
        bands.push(Band {
            head,
            body: part(start, 0, y - start),
            loose: label,
            steps: Vec::new(),
        });
        y += BAND_GAP;
    }
    (bands, tops)
}

/// A band's steps as they are read.
fn in_order(band: usize, steps: &[Step], boxes: &[Rect], is_linked: &[bool]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..steps.len())
        .filter(|&at| steps[at].band == band)
        .collect();
    order.sort_by_key(|&at| match is_linked[at] {
        true => (false, boxes[at].x, boxes[at].y),
        false => (true, boxes[at].y, boxes[at].x),
    });
    order
}

/// Where the arrows leave and meet the boxes, from top to bottom.
struct Ports {
    /// Each net's blocker, and where the net leaves it.
    out: BTreeMap<usize, (usize, i32)>,
    /// Where each link meets the task that waits.
    into: Vec<i32>,
}

impl Ports {
    fn new(links: &[Link], items: &[Item], tops: &[i32]) -> Ports {
        let lanes: Vec<usize> = (0..items.len())
            .filter(|&at| items[at].kind != Kind::Box)
            .collect();
        // The levels at which other lines run on each side of a gap.
        let mut left: BTreeMap<usize, Vec<(i32, usize)>> = BTreeMap::new();
        let mut right: BTreeMap<usize, Vec<(i32, usize)>> = BTreeMap::new();
        for &lane in &lanes {
            let level = (tops[lane], items[lane].net);
            for column in items[lane].first..=items[lane].last {
                right.entry(column).or_default().push(level);
                left.entry(column + 1).or_default().push(level);
            }
        }
        let mut out = BTreeMap::new();
        let mut back: Vec<(usize, &Link)> = Vec::new();
        for link in links {
            match link.lane {
                Some(lane) if link.closes => back.push((items[lane].net, link)),
                _ => {
                    let from = &items[link.from];
                    out.entry(link.from).or_insert_with(|| {
                        let near = right.get(&(from.last + 1)).map_or(&[][..], Vec::as_slice);
                        let port = out_port(link.from, from, tops[link.from], near, ANCHOR);
                        (link.from, port)
                    });
                }
            }
        }
        for (net, link) in back {
            let from = &items[link.from];
            let mut near = right.get(&(from.last + 1)).cloned().unwrap_or_default();
            let same = out.iter().filter(|(_, (blocker, _))| *blocker == link.from);
            near.extend(same.map(|(&net, &(_, y))| (y, net)));
            let port = out_port(net, from, tops[link.from], &near, from.height - ANCHOR);
            out.insert(net, (link.from, port));
        }
        for (&net, &(blocker, y)) in &out {
            let level = left.entry(items[blocker].last + 1).or_default();
            level.push((y, net));
        }
        let mut into = vec![0; links.len()];
        for (to, arrows) in grouped(tops.len(), links, |l| l.to).iter().enumerate() {
            let near = left.get(&items[to].first).map_or(&[][..], Vec::as_slice);
            let mut coming: Vec<(i32, usize, usize)> = arrows
                .iter()
                .map(|&at| match links[at].lane {
                    Some(lane) => (tops[lane], items[lane].net, at),
                    None => (out[&links[at].from].1, links[at].from, at),
                })
                .collect();
            coming.sort_unstable();
            for ((_, _, at), y) in coming
                .iter()
                .zip(in_ports(&items[to], tops[to], &coming, near))
            {
                into[*at] = y;
            }
        }
        Ports { out, into }
    }
}

/// The levels at which arrows can meet a box.
fn reach(item: &Item, top: i32) -> RangeInclusive<i32> {
    top + CORNER..=top + item.height - CORNER
}

/// The level nearest to its own lane, or to `wanted` below the top, that other nets leave free.
fn out_port(net: usize, item: &Item, top: i32, near: &[(i32, usize)], wanted: i32) -> i32 {
    let mut reachable = near.iter().filter(|(y, _)| reach(item, top).contains(y));
    let own = reachable.find(|(_, other)| *other == net);
    let wanted = own.map_or(top + wanted, |(y, _)| *y);
    let free = |y: &i32, room: i32| {
        near.iter()
            .all(|(l, other)| *other == net || (l - y).abs() >= room)
    };
    PORTS
        .iter()
        .find_map(|&(_, room)| {
            reach(item, top)
                .filter(|y| free(y, room))
                .min_by_key(|y| (y - wanted).abs())
        })
        .unwrap_or(top + ANCHOR)
}

/// A level for each of the arrows `coming`, given in their order from the top: as near as can be
/// to where each comes from, with room between them and to the other nets `near`.
fn in_ports(
    item: &Item,
    top: i32,
    coming: &[(i32, usize, usize)],
    near: &[(i32, usize)],
) -> Vec<i32> {
    let levels: Vec<i32> = reach(item, top).collect();
    let near: Vec<&(i32, usize)> = near
        .iter()
        .filter(|(y, _)| (top..=top + item.height).contains(y))
        .collect();
    PORTS
        .iter()
        .find_map(|&(pitch, room)| {
            let wanted = coming.iter().map(|&(from, net, _)| {
                let wanted = if levels.contains(&from) {
                    from
                } else {
                    top + ANCHOR
                };
                let price = |y: &i32| {
                    let taken = near
                        .iter()
                        .any(|(l, other)| *other != net && (l - y).abs() < room);
                    // One arrow with a long jog beside straight ones is easier to follow than many
                    // with short jogs.
                    let jog = (y - wanted).abs();
                    (!taken).then_some(if jog == 0 { 0 } else { JOG + jog })
                };
                levels.iter().map(price).collect::<Vec<_>>()
            });
            cheapest(&wanted.collect::<Vec<_>>(), pitch as usize)
        })
        .map(|chosen| chosen.into_iter().map(|at| levels[at]).collect())
        .unwrap_or_else(|| vec![top + ANCHOR; coming.len()])
}

/// Chooses one place in each row of `prices`, each at least `pitch` after the one before it, for
/// the lowest sum. None when there is no such choice.
fn cheapest(prices: &[Vec<Option<i32>>], pitch: usize) -> Option<Vec<usize>> {
    // For each row, the lowest sum with that row's choice at or before a place, and the choice.
    let mut sums: Vec<Vec<Option<(i32, usize)>>> = Vec::new();
    for row in prices {
        let mut best: Option<(i32, usize)> = None;
        let mut sum = Vec::with_capacity(row.len());
        for (at, price) in row.iter().enumerate() {
            let before = match sums.last() {
                None => Some(0),
                Some(last) => at
                    .checked_sub(pitch)
                    .and_then(|p| last[p])
                    .map(|(sum, _)| sum),
            };
            if let (Some(price), Some(before)) = (price, before)
                && best.is_none_or(|(least, _)| before + price < least)
            {
                best = Some((before + price, at));
            }
            sum.push(best);
        }
        sums.push(sum);
    }
    let mut chosen = Vec::new();
    let mut end = prices.first().map_or(0, Vec::len);
    for sum in sums.iter().rev() {
        let (_, at) = sum[end.checked_sub(1)?]?;
        chosen.push(at);
        end = (at + 1).saturating_sub(pitch);
    }
    chosen.reverse();
    Some(chosen)
}

/// The part of a net in one gap: a vertical line that the levels on its left and right meet.
#[derive(Default)]
struct Trunk {
    left: Vec<i32>,
    right: Vec<i32>,
    x: i32,
}

/// The gap, the net, and the lane the trunk is on, or none where the net leaves its blocker.
type TrunkKey = (usize, usize, Option<usize>);
type Trunks = BTreeMap<TrunkKey, Trunk>;

impl Trunk {
    fn span(&self) -> (i32, i32) {
        let levels = || self.left.iter().chain(&self.right).copied();
        (levels().min().unwrap_or(0), levels().max().unwrap_or(0))
    }

    fn is_level(&self) -> bool {
        let (low, high) = self.span();
        low == high
    }

    fn meets(&self, other: &Trunk) -> bool {
        let ((low, high), (from, to)) = (self.span(), other.span());
        low <= to + ALIGNED && from <= high + ALIGNED
    }

    /// How often the two cross when this one is on the left, and much more if their lines would
    /// run into each other.
    fn cost_left_of(&self, other: &Trunk) -> usize {
        let within = |levels: &[i32], (low, high): (i32, i32)| {
            levels.iter().filter(|y| (low..=high).contains(*y)).count()
        };
        let meeting = |y: &&i32| other.left.iter().any(|l| (l - **y).abs() < 3);
        within(&self.right, other.span())
            + within(&other.left, self.span())
            + 1000 * self.right.iter().filter(meeting).count()
    }
}

fn trunks(links: &[Link], items: &[Item], tops: &[i32], ports: &Ports) -> Trunks {
    let mut trunks = Trunks::new();
    for (at, link) in links.iter().enumerate() {
        let into = ports.into[at];
        let (start, end) = ends(link, items);
        let (_, out) = ports.out[&start.1];
        let first = trunks.entry(start).or_default();
        if first.left.is_empty() {
            first.left.push(out);
        }
        match link.lane {
            None => first.right.push(into),
            Some(lane) if link.closes => {
                first.left.push(tops[lane]);
                trunks
                    .entry(end)
                    .or_default()
                    .right
                    .extend([tops[lane], into]);
            }
            Some(lane) => {
                if !first.right.contains(&tops[lane]) {
                    first.right.push(tops[lane]);
                }
                let last = trunks.entry(end).or_insert_with(|| Trunk {
                    left: vec![tops[lane]],
                    // The lane goes on where the net has a task further right.
                    right: if end.0 <= items[lane].last {
                        vec![tops[lane]]
                    } else {
                        vec![]
                    },
                    x: 0,
                });
                last.right.push(into);
            }
        }
    }
    trunks
}

/// The trunks a link is on, first and last.
fn ends(link: &Link, items: &[Item]) -> (TrunkKey, TrunkKey) {
    let net = link.lane.map_or(link.from, |lane| items[lane].net);
    let start = (items[link.from].last + 1, net, None);
    let end = (items[link.to].first, net, link.lane);
    (start, end)
}

/// Where the columns are from left to right.
struct Across {
    columns: Vec<i32>,
    width: i32,
}

impl Across {
    /// Gives every trunk its place, and every gap the width its trunks need.
    fn new(columns: usize, trunks: &mut Trunks) -> Across {
        let mut gaps: BTreeMap<usize, Vec<&mut Trunk>> = BTreeMap::new();
        for (key, trunk) in trunks.iter_mut() {
            gaps.entry(key.0).or_default().push(trunk);
        }
        let mut across = Across {
            columns: Vec::new(),
            width: 0,
        };
        let mut x = PADDING;
        for gap in 0..=columns {
            let mut within = gaps.remove(&gap).unwrap_or_default();
            within.retain(|t| !t.is_level());
            let tracks = tracks(&mut within);
            let outer = gap == 0 || gap == columns;
            let needed = GAP_LEFT + (tracks as i32 - 1) * TRACK + GAP_RIGHT;
            let width = match (outer, tracks) {
                (true, 0) => 0,
                (true, _) => needed,
                (false, _) => needed.max(GAP_MIN),
            };
            // A few tracks stand in the middle of a gap, rather than close to its left column.
            let slack = (width - needed) / 2;
            for trunk in within {
                trunk.x = x + slack + GAP_LEFT + trunk.x * TRACK;
            }
            x += width;
            if gap < columns {
                across.columns.push(x);
                x += BOX_WIDTH;
            }
        }
        across.width = x + PADDING;
        across
    }
}

/// Orders the trunks of a gap so that they cross little, and gives each the number of its track
/// as its `x`. Trunks that are not beside each other can share one. Returns how many there are.
fn tracks(trunks: &mut [&mut Trunk]) -> usize {
    trunks.sort_by_key(|t| t.span());
    for _ in 0..trunks.len() {
        let mut moved = false;
        for at in 1..trunks.len() {
            let (one, other) = (&trunks[at - 1], &trunks[at]);
            if one.meets(other) && other.cost_left_of(one) < one.cost_left_of(other) {
                trunks.swap(at - 1, at);
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    let mut count = 0;
    for at in 0..trunks.len() {
        let before = trunks[..at].iter().filter(|t| t.meets(trunks[at]));
        let track = before.map(|t| t.x + 1).max().unwrap_or(0);
        trunks[at].x = track;
        count = count.max(track as usize + 1);
    }
    count
}

fn arrows(
    links: &[Link],
    items: &[Item],
    tops: &[i32],
    ports: &Ports,
    trunks: &Trunks,
    boxes: &[Rect],
) -> Vec<Arrow> {
    let arrow = |(at, link): (usize, &Link)| {
        let (start, end) = ends(link, items);
        let ((_, out), into) = (ports.out[&start.1], ports.into[at]);
        let from = boxes[link.from].x + BOX_WIDTH;
        let x = |key: &TrunkKey| match &trunks[key] {
            // A level trunk has no track, and the line passes through.
            trunk if trunk.is_level() => from,
            trunk => trunk.x,
        };
        let mut points = vec![(from, out), (x(&start), out)];
        if let Some(lane) = link.lane {
            points.extend([
                (x(&start), tops[lane]),
                (x(&end), tops[lane]),
                (x(&end), into),
            ]);
        } else {
            points.push((x(&start), into));
        }
        points.push((boxes[link.to].x, into));
        Arrow {
            from: link.from,
            to: link.to,
            points: corners(points),
            closes: link.closes,
        }
    };
    links.iter().enumerate().map(arrow).collect()
}

/// The points without those in the middle of a straight part.
fn corners(points: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
    let mut corners: Vec<(i32, i32)> = Vec::new();
    for point in points {
        if corners.last() == Some(&point) {
            continue;
        }
        if let [.., a, b] = corners[..]
            && ((a.0 == b.0 && b.0 == point.0) || (a.1 == b.1 && b.1 == point.1))
        {
            corners.pop();
        }
        corners.push(point);
    }
    corners
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// Steps of one band, each given by the steps it waits for.
    fn steps(blockers: &[&[usize]]) -> Vec<Step> {
        let step = |blockers: &&[usize]| Step {
            band: 0,
            height: 64,
            blockers: blockers.to_vec(),
        };
        blockers.iter().map(step).collect()
    }

    fn arrow(picture: &Picture, from: usize, to: usize) -> &Arrow {
        let mut arrows = picture.arrows.iter();
        arrows
            .find(|a| (a.from, a.to) == (from, to))
            .unwrap_or_else(|| panic!("no arrow from {from} to {to}"))
    }

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
    }

    /// The straight parts of an arrow, each as a rectangle one pixel thick.
    fn parts(arrow: &Arrow) -> Vec<Rect> {
        let part = |ends: &[(i32, i32)]| {
            let ((x1, y1), (x2, y2)) = (ends[0], ends[1]);
            assert!(x1 == x2 || y1 == y2, "{arrow:?} has a slanting part");
            Rect {
                x: x1.min(x2),
                y: y1.min(y2),
                width: (x1 - x2).abs().max(1),
                height: (y1 - y2).abs().max(1),
            }
        };
        arrow.points.windows(2).map(part).collect()
    }

    /// Whether the parts run along each other so closely that they look like one line.
    fn merge(a: &Rect, b: &Rect) -> bool {
        let near = |a: &Rect| Rect {
            x: a.x - i32::from(a.width == 1),
            y: a.y - i32::from(a.height == 1),
            width: a.width.max(3),
            height: a.height.max(3),
        };
        let along = (a.width > 1 && b.width > 1) || (a.height > 1 && b.height > 1);
        along && overlap(&near(a), &near(b))
    }

    /// Fails unless the picture shows every step and dependency as the page promises.
    fn check(steps: &[Step], picture: &Picture) {
        let frame = Rect {
            width: picture.width,
            height: picture.height,
            ..Rect::default()
        };
        assert_eq!(picture.boxes.len(), steps.len());
        let mut shown: Vec<usize> = picture.bands.iter().flat_map(|b| b.steps.clone()).collect();
        shown.sort_unstable();
        assert!(shown.into_iter().eq(0..steps.len()));
        let heads = picture.bands.iter().flat_map(|b| [Some(b.head), b.loose]);
        let solid: Vec<Rect> = heads
            .flatten()
            .chain(picture.boxes.iter().copied())
            .collect();
        for (at, one) in solid.iter().enumerate() {
            assert!(overlap(one, &frame) && one.x >= 0 && one.x + one.width <= frame.width);
            for other in &solid[..at] {
                assert!(!overlap(one, other), "{one:?} overlaps {other:?}");
            }
        }
        for (step, place) in steps.iter().zip(&picture.boxes) {
            let body = &picture.bands[step.band].body;
            assert!(place.height >= step.height);
            assert!(place.y >= body.y && place.y + place.height <= body.y + body.height);
        }
        check_arrows(steps, picture, &solid);
    }

    fn check_arrows(steps: &[Step], picture: &Picture, solid: &[Rect]) {
        let wanted: HashSet<(usize, usize)> = steps
            .iter()
            .enumerate()
            .flat_map(|(to, step)| step.blockers.iter().map(move |&from| (from, to)))
            .collect();
        let drawn: HashSet<(usize, usize)> =
            picture.arrows.iter().map(|a| (a.from, a.to)).collect();
        assert_eq!(drawn, wanted);
        assert_eq!(picture.arrows.len(), wanted.len());
        for arrow in &picture.arrows {
            let (from, to) = (&picture.boxes[arrow.from], &picture.boxes[arrow.to]);
            let (first, last) = (arrow.points[0], *arrow.points.last().unwrap());
            assert_eq!(first.0, from.x + from.width);
            assert!((from.y..from.y + from.height).contains(&first.1));
            assert_eq!(last.0, to.x);
            assert!((to.y..to.y + to.height).contains(&last.1));
            assert_eq!(arrow.closes, first.0 > last.0, "{arrow:?}");
            for part in parts(arrow) {
                assert!(part.x >= 0 && part.x + part.width <= picture.width);
                let within = Rect {
                    x: part.x + i32::from(part.width > 1),
                    width: (part.width - 1).max(1),
                    ..part
                };
                let hit = solid.iter().find(|place| overlap(&within, place));
                assert!(hit.is_none(), "{arrow:?} runs through {hit:?}");
            }
        }
        check_apart(picture);
    }

    /// Arrows from different blockers never look like one line.
    fn check_apart(picture: &Picture) {
        let parts: Vec<(usize, Rect)> = picture
            .arrows
            .iter()
            .flat_map(|a| parts(a).into_iter().map(|part| (a.from, part)))
            .collect();
        for (at, (from, part)) in parts.iter().enumerate() {
            for (other, along) in &parts[..at] {
                assert!(
                    from == other || !merge(part, along),
                    "arrows from {from} and {other} share {part:?} and {along:?}"
                );
            }
        }
    }

    #[test]
    fn a_chain_runs_straight_from_left_to_right() {
        let steps = steps(&[&[], &[0], &[1], &[2]]);

        let picture = layout(&["Plan"], &steps);

        check(&steps, &picture);
        assert!(picture.boxes.is_sorted_by(|a, b| a.x < b.x));
        assert!(picture.arrows.iter().all(|a| a.points.len() == 2));
    }

    #[test]
    fn a_second_blocker_leaves_the_arrow_from_the_first_straight() {
        let steps = steps(&[&[], &[], &[0, 1]]);

        let picture = layout(&["Plan"], &steps);

        check(&steps, &picture);
        let straight = picture.arrows.iter().filter(|a| a.points.len() == 2);
        assert_eq!(straight.count(), 1);
    }

    #[test]
    fn a_task_stands_one_column_right_of_its_deepest_blocker() {
        let steps = steps(&[&[], &[0], &[0], &[1, 2], &[0, 3]]);

        let picture = layout(&["Plan"], &steps);

        check(&steps, &picture);
        let x: Vec<i32> = picture.boxes.iter().map(|b| b.x).collect();
        assert!(x[0] < x[1] && x[1] == x[2] && x[2] < x[3] && x[3] < x[4]);
    }

    #[test]
    fn an_arrow_past_several_columns_goes_around_their_boxes() {
        let steps = steps(&[&[], &[0], &[1], &[2], &[3], &[0, 1, 4]]);

        let picture = layout(&["Plan"], &steps);

        check(&steps, &picture);
        assert!(arrow(&picture, 0, 5).points.len() > 2);
    }

    #[test]
    fn a_task_right_of_a_blocker_in_another_plan_shares_its_columns() {
        let mut steps = steps(&[&[], &[0], &[1], &[], &[3, 5], &[]]);
        for step in &mut steps[1..] {
            step.band = 2;
        }
        steps[5].band = 1;

        let picture = layout(&["One", "Two", "Three"], &steps);

        check(&steps, &picture);
        assert_eq!(picture.boxes[1].x, picture.boxes[4].x);
        assert!(picture.bands[0].body.y < picture.bands[1].head.y);
        assert!(picture.bands[1].body.y < picture.bands[2].head.y);
    }

    #[test]
    fn a_title_keeps_clear_of_the_arrows_that_pass_it() {
        let title = "A plan whose title is a good deal wider than any one of the boxes under it";
        let mut steps = steps(&[&[], &[0]]);
        let apart = layout(&[title, title], &steps);
        steps[1].band = 1;

        let picture = layout(&[title, title], &steps);

        check(&steps, &picture);
        assert!(picture.bands[1].head.width < apart.bands[1].head.width);
        assert!(picture.bands[1].head.height > apart.bands[1].head.height);
    }

    #[test]
    fn a_cycle_is_drawn_whole_with_one_arrow_pointing_back() {
        for blockers in [
            &[&[1][..], &[0]][..],
            &[&[2], &[0], &[1]],
            &[&[], &[0, 3], &[1], &[2]],
        ] {
            let steps = steps(blockers);

            let picture = layout(&["Plan"], &steps);

            check(&steps, &picture);
            assert_eq!(picture.arrows.iter().filter(|a| a.closes).count(), 1);
        }
    }

    #[test]
    fn a_task_that_blocks_itself_has_an_arrow_back_to_it() {
        let steps = steps(&[&[0], &[]]);

        let picture = layout(&["Plan"], &steps);

        check(&steps, &picture);
        assert!(arrow(&picture, 0, 0).closes);
    }

    #[test]
    fn tasks_without_a_dependency_fill_a_grid_after_the_others() {
        let steps = steps(&[&[], &[], &[0], &[], &[], &[], &[], &[]]);

        let picture = layout(&["Plan"], &steps);

        check(&steps, &picture);
        assert_eq!(picture.bands[0].steps, [0, 2, 1, 3, 4, 5, 6, 7]);
        let label = picture.bands[0].loose.unwrap();
        assert!(picture.boxes[0].y < label.y && label.y < picture.boxes[1].y);
        assert_eq!(picture.boxes[1].y, picture.boxes[6].y);
        assert!(picture.boxes[6].y < picture.boxes[7].y);
    }

    #[test]
    fn a_box_is_as_high_as_its_text_and_its_arrows_need() {
        let mut steps = steps(&[&[], &[], &[], &[], &[], &[], &[], &[0, 1, 2, 3, 4, 5, 6]]);
        steps[0].height = 300;

        let picture = layout(&["Plan"], &steps);

        check(&steps, &picture);
        assert_eq!(picture.boxes[0].height, 300);
        assert_eq!(picture.boxes[1].height, 64);
        assert!(picture.boxes[7].height > 64);
    }

    #[test]
    fn nothing_gives_an_empty_picture_and_a_plan_without_steps_its_title() {
        assert_eq!(layout(&[], &[]).height, 0);

        let picture = layout(&["Plan"], &[]);

        check(&[], &picture);
        assert!(picture.bands[0].head.height > 0);
    }

    /// The numbers of a linear congruential generator, so that every run makes the same graphs.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, end: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as usize % end
        }
    }

    /// Plans of tasks that mostly wait for earlier ones, and now and then for a later one.
    fn random(numbers: &mut Numbers) -> (usize, Vec<Step>) {
        let bands = 1 + numbers.below(5);
        let count = 1 + numbers.below(40);
        let across = numbers.below(4);
        let mut steps: Vec<Step> = Vec::new();
        for at in 0..count {
            let band = at * bands / count;
            let mut blockers = HashSet::new();
            for _ in 0..numbers.below(4) {
                let other = numbers.below(at + 1);
                let near = steps.get(other).is_some_and(|s| s.band == band);
                if other < at && (near || numbers.below(4) < across) {
                    blockers.insert(other);
                }
            }
            if numbers.below(25) == 0 {
                blockers.insert(numbers.below(count));
            }
            let mut blockers: Vec<usize> = blockers.into_iter().collect();
            blockers.sort_unstable();
            steps.push(Step {
                band,
                height: 40 + numbers.below(100) as i32,
                blockers,
            });
        }
        (bands, steps)
    }

    #[test]
    fn whatever_the_graph_boxes_stay_apart_and_arrows_clear_of_them() {
        let titles = ["One", "A longer title that wraps", "Three", "Four", "Five"];
        let mut numbers = Numbers(7);
        for _ in 0..600 {
            let (bands, steps) = random(&mut numbers);

            let picture = layout(&titles[..bands], &steps);

            check(&steps, &picture);
            assert_eq!(picture, layout(&titles[..bands], &steps));
        }
    }
}
