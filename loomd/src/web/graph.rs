//! The graph: the board's tasks as boxes with an arrow from each blocker, plan by plan.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use askama::Template;

use super::address::Address;
use super::board::{
    Card, Cards, Filters, FiltersForm, active_plans, chosen_steps, is_active, plan_choices,
    repo_choices,
};
use super::layout::{self, Arrow, BOX_WIDTH, Picture, Rect, Step, layout};
use super::pages::{Panel, PlanEntry, words};
use super::text;
use super::vault::{State, TaskEntry, Vault, holder};

/// The lines a title and its parent's have in a box. The style sheet cuts what is past them.
const TITLE_LINES: usize = 6;
const PARENT_LINES: usize = 2;

/// How round an arrow's corners are.
const ROUND: i32 = 6;

#[derive(Template)]
#[template(path = "graph_page.html")]
pub(super) struct GraphPage<'a> {
    form: FiltersForm<'a>,
    graph: Graph<'a>,
    panel: Option<Panel>,
}

#[derive(Template)]
#[template(path = "graph.html")]
pub(super) struct Graph<'a> {
    bands: Vec<Band<'a>>,
    arrows: Vec<Line<'a>>,
    width: i32,
    height: i32,
    address: Address,
}

/// Rendering a [`Graph`] has escaped its text already.
impl askama::filters::HtmlSafe for Graph<'_> {}

/// A plan and those of its tasks that are drawn.
struct Band<'a> {
    /// None for the tasks in no plan.
    plan: Option<&'a PlanEntry>,
    place: layout::Band,
    /// Where arrows pass its title, from left to right. The title stays clear of them when the
    /// script keeps it in view.
    passed: Vec<i32>,
    boxes: Vec<TaskBox<'a>>,
}

struct TaskBox<'a> {
    card: Card<'a>,
    state: State,
    /// Whether it is drawn only for a task it blocks or waits for.
    outside: bool,
    /// Whether its title is too long to show whole.
    cut: bool,
    place: Rect,
}

impl Band<'_> {
    /// Whether the box at `index` is its first without a dependency.
    fn starts_loose(&self, index: &usize) -> bool {
        let below = |label: Rect| self.boxes.iter().position(|b| b.place.y > label.y);
        self.place.loose.and_then(below) == Some(*index)
    }
}

/// An arrow as it is drawn.
struct Line<'a> {
    from: &'a str,
    to: &'a str,
    /// Whether its tasks are in different plans.
    between: bool,
    /// Whether its blocker is done, and holds nothing up any more.
    met: bool,
    /// Where to say that it closes a cycle, if it does.
    closes: Option<(i32, i32)>,
    line: String,
    head: String,
}

impl<'a> GraphPage<'a> {
    pub(super) fn new(
        vault: &'a Vault,
        filters: &'a Filters,
        address: Address,
        panel: Option<Panel>,
    ) -> GraphPage<'a> {
        let plans = active_plans(vault);
        GraphPage {
            form: FiltersForm {
                path: "/graph",
                filters,
                repos: repo_choices(vault, filters, false),
                plans: plan_choices(&plans, filters),
                finished: None,
            },
            graph: Graph::new(vault, chosen_steps(vault, filters, &plans), address),
            panel,
        }
    }
}

impl<'a> Graph<'a> {
    /// The graph of one plan's steps, whatever the status of the plan.
    pub(super) fn of_plan(vault: &'a Vault, slug: &str, address: Address) -> Graph<'a> {
        let plan = vault.plan(slug).map(|plan| (plan, vault.steps(slug)));
        Graph::new(vault, plan.into_iter().collect(), address)
    }

    /// The graph of the `chosen` steps, and of the tasks that directly block them or wait for them.
    fn new(
        vault: &'a Vault,
        chosen: Vec<(&'a PlanEntry, Vec<&'a TaskEntry>)>,
        address: Address,
    ) -> Graph<'a> {
        let inside: HashSet<&str> = chosen
            .iter()
            .flat_map(|(_, steps)| steps.iter().map(|t| t.id.as_str()))
            .collect();
        let bands = with_neighbours(vault, &chosen, &inside);
        let cards = Cards::new(vault);
        let tasks: Vec<(usize, &TaskEntry)> = bands
            .iter()
            .enumerate()
            .flat_map(|(band, (_, tasks))| tasks.iter().map(move |task| (band, *task)))
            .collect();
        let picture = draw(&bands, &tasks, &cards);
        let task_box = |&at: &usize| {
            let (_, task) = tasks[at];
            TaskBox {
                card: cards.card(task),
                state: vault.state_of(task),
                outside: !inside.contains(task.id.as_str()),
                cut: title_lines(task) > TITLE_LINES,
                place: picture.boxes[at],
            }
        };
        let arrows = picture.arrows.iter();
        Graph {
            width: picture.width,
            height: picture.height,
            arrows: arrows
                .map(|arrow| line(arrow, &tasks, &picture.boxes))
                .collect(),
            bands: bands
                .iter()
                .zip(picture.bands)
                .map(|((plan, _), place)| Band {
                    plan: *plan,
                    passed: passing(&place.head, &picture.arrows),
                    boxes: place.steps.iter().map(task_box).collect(),
                    place,
                })
                .collect(),
            address,
        }
    }

    fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }

    fn has_between(&self) -> bool {
        self.arrows.iter().any(|a| a.between)
    }

    fn has_outside(&self) -> bool {
        self.bands.iter().flat_map(|b| &b.boxes).any(|b| b.outside)
    }

    fn has_cycle(&self) -> bool {
        self.arrows.iter().any(|a| a.closes.is_some())
    }
}

type Tasks<'a> = (Option<&'a PlanEntry>, Vec<&'a TaskEntry>);

/// The bands of the `chosen` plans, then those of other plans with a task that directly blocks one
/// `inside` or waits for one, then such tasks in no plan.
fn with_neighbours<'a>(
    vault: &'a Vault,
    chosen: &[(&'a PlanEntry, Vec<&'a TaskEntry>)],
    inside: &HashSet<&str>,
) -> Vec<Tasks<'a>> {
    let mut drawn = inside.clone();
    for task in &vault.tasks {
        let blockers = || task.blocked_by.iter().map(String::as_str);
        if inside.contains(task.id.as_str()) {
            drawn.extend(blockers());
        } else if blockers().any(|id| inside.contains(id)) {
            drawn.insert(&task.id);
        }
    }
    let of_plan = |plan: &'a PlanEntry| {
        let mut steps = vault.steps(&plan.slug);
        steps.retain(|t| drawn.contains(t.id.as_str()));
        (Some(plan), steps)
    };
    let mut others = active_plans(vault);
    let ended = vault.plans.iter();
    others.extend(ended.filter(|p| !is_active(p)));
    others.retain(|p| !chosen.iter().any(|(plan, _)| plan.slug == p.slug));
    let loose = vault.tasks.iter().filter(|t| {
        drawn.contains(t.id.as_str())
            && vault.plan_of(t).is_none()
            && vault.state_of(t) != State::Dropped
    });
    let outside = others
        .into_iter()
        .map(of_plan)
        .chain([(None, loose.collect())]);
    let mut bands: Vec<Tasks> = chosen.iter().map(|(plan, _)| of_plan(plan)).collect();
    bands.extend(outside.filter(|(_, tasks)| !tasks.is_empty()));
    bands
}

fn draw(bands: &[Tasks], tasks: &[(usize, &TaskEntry)], cards: &Cards) -> Picture {
    let titles: Vec<&str> = bands
        .iter()
        .map(|(plan, _)| plan.map_or("No plan", |p| p.title.as_str()))
        .collect();
    let index: HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(at, (_, task))| (task.id.as_str(), at))
        .collect();
    let steps: Vec<Step> = tasks
        .iter()
        .map(|(band, task)| Step {
            band: *band,
            height: height(&cards.card(task), cards.vault.state_of(task)),
            blockers: task
                .blocked_by
                .iter()
                .filter_map(|id| index.get(id.as_str()).copied())
                .collect(),
        })
        .collect();
    layout(&titles, &steps)
}

/// Where arrows run up or down past `head`, from left to right.
fn passing(head: &Rect, arrows: &[Arrow]) -> Vec<i32> {
    let parts = arrows.iter().flat_map(|a| a.points.windows(2));
    let passing: BTreeSet<i32> = parts
        .filter(|ends| {
            let (one, other) = (ends[0].1, ends[1].1);
            one.min(other) < head.y + head.height && one.max(other) > head.y
        })
        .map(|ends| ends[0].0)
        .collect();
    passing.into_iter().collect()
}

/// The sizes of a card's text and of the room around it, as the style sheet has them, in pixels.
const TITLE: f64 = 15.0;
const SMALL: f64 = 13.0;
const LINE: f64 = 1.4;
const INNER_WIDTH: f64 = BOX_WIDTH as f64 - 24.4;
const AROUND: f64 = 19.6 + 4.0;
const META_GAP: f64 = 12.0;
/// The mark before a state.
const MARK: f64 = 15.0;
const BOLD: f64 = 1.1;

fn title_lines(task: &TaskEntry) -> usize {
    text::lines(&task.title, TITLE, INNER_WIDTH)
}

/// How high a card is at most, by an estimate of its lines.
fn height(card: &Card, state: State) -> i32 {
    let small = |text: &str| text::lines(text, SMALL, INNER_WIDTH);
    let mut small_lines = meta_lines(card, state);
    if let (Some(parent), true) = (card.parent, state != State::Done) {
        small_lines += small(parent).min(PARENT_LINES);
    }
    let title = title_lines(card.task).min(TITLE_LINES);
    (AROUND + LINE * (TITLE * title as f64 + SMALL * small_lines as f64)).ceil() as i32
}

/// How many lines the facts below a title take, as they wrap.
fn meta_lines(card: &Card, state: State) -> usize {
    let task = card.task;
    let mut facts = vec![MARK + text::width(&state.to_string(), SMALL)];
    if state != State::Done {
        let mut add = |text: &str| facts.push(text::width(text, SMALL));
        if card.open_blockers > 0 {
            add(&format!("blocked by {}", card.open_blockers));
        }
        task.claimed_by.iter().for_each(|claim| add(holder(claim)));
        task.repo.iter().for_each(|repo| add(repo));
        if task.priority != "normal" {
            facts.insert(1, text::width(&task.priority, SMALL) * BOLD);
        }
    }
    let (mut lines, mut used) = (1, 0.0);
    for fact in facts {
        if used > 0.0 && used + META_GAP + fact > INNER_WIDTH {
            lines += 1;
            used = 0.0;
        }
        if fact > INNER_WIDTH {
            // One that is wider than the box breaks where it can, so allow it a line more.
            lines += (fact / INNER_WIDTH) as usize + 1;
        }
        used += META_GAP + fact;
    }
    lines
}

fn line<'a>(arrow: &Arrow, tasks: &[(usize, &'a TaskEntry)], boxes: &[Rect]) -> Line<'a> {
    let ((from_band, from), (to_band, to)) = (tasks[arrow.from], tasks[arrow.to]);
    let (x, y) = arrow.points[arrow.points.len() - 1];
    Line {
        from: &from.id,
        to: &to.id,
        between: from_band != to_band,
        met: from.status == "done",
        // The third corner is where it turns onto the lane that takes it back.
        closes: arrow
            .closes
            .then(|| (boxes[arrow.to].x + BOX_WIDTH / 2, arrow.points[2].1)),
        line: path(&arrow.points),
        head: format!("M{} {}l-9 -5v10z", x, y),
    }
}

/// A line through `points` with round corners, that ends inside its arrowhead.
fn path(points: &[(i32, i32)]) -> String {
    let mut path = format!("M{} {}", points[0].0, points[0].1);
    for corner in points.windows(3) {
        let (before, at, after) = (corner[0], corner[1], corner[2]);
        let round = ROUND
            .min(distance(before, at) / 2)
            .min(distance(at, after) / 2);
        let (start, end) = (towards(at, before, round), towards(at, after, round));
        let _ = write!(
            path,
            "L{} {}Q{} {} {} {}",
            start.0, start.1, at.0, at.1, end.0, end.1
        );
    }
    let (x, y) = points[points.len() - 1];
    let _ = write!(path, "L{} {y}", x - 5);
    path
}

fn distance(a: (i32, i32), b: (i32, i32)) -> i32 {
    (a.0 - b.0).abs() + (a.1 - b.1).abs()
}

/// The point `by` away from `from` on the straight line to `to`.
fn towards(from: (i32, i32), to: (i32, i32), by: i32) -> (i32, i32) {
    (
        from.0 + (to.0 - from.0).signum() * by,
        from.1 + (to.1 - from.1).signum() * by,
    )
}
