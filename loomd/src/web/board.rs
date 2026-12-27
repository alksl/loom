//! The board: a column for each state of a task, and a row for each plan.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};

use askama::Template;
use serde::Deserialize;

use super::address::{Address, with_query};
use super::pages::{Panel, PlanEntry, words};
use super::vault::{State, TaskEntry, Vault, holder};

const COLUMNS: [State; 4] = [State::Waiting, State::Ready, State::Doing, State::Done];

/// How many finished cards a cell shows before it folds the rest.
const FINISHED_SHOWN: usize = 4;

/// What the board's address asks for. A field left empty in the form is there but empty.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct Filters {
    pub(super) repo: String,
    pub(super) plan: String,
    /// Not empty to show the finished tasks that are in no plan.
    pub(super) finished: String,
    /// The task open in the panel.
    pub(super) task: String,
}

impl Filters {
    /// The address of a view with the same repo and plan, and no task open.
    pub(super) fn at(&self, path: &str) -> String {
        let kept = Filters {
            repo: self.repo.clone(),
            plan: self.plan.clone(),
            ..Filters::default()
        };
        with_query(path, &kept, "")
    }

    fn is_repo(&self, repo: Option<&str>) -> bool {
        self.repo.is_empty() || repo.is_some_and(|r| is_same_repo(r, &self.repo))
    }

    fn is_plan(&self, slug: &str) -> bool {
        self.plan.is_empty() || self.plan == slug
    }

    pub(super) fn any(&self) -> bool {
        !self.repo.is_empty() || !self.plan.is_empty()
    }
}

#[derive(Template)]
#[template(path = "home.html")]
pub(super) struct HomePage<'a> {
    form: FiltersForm<'a>,
    board: Board<'a>,
    panel: Option<Panel>,
}

/// The form that filters the page at `path`.
#[derive(Template)]
#[template(path = "filters.html")]
pub(super) struct FiltersForm<'a> {
    pub(super) path: &'static str,
    pub(super) filters: &'a Filters,
    /// The choices the two filters offer.
    pub(super) repos: Vec<&'a str>,
    pub(super) plans: Vec<(&'a str, &'a str)>,
    /// How many finished tasks in no plan there are to show, on a page that can show them.
    pub(super) finished: Option<usize>,
}

/// Rendering a [`FiltersForm`] has escaped its text already.
impl askama::filters::HtmlSafe for FiltersForm<'_> {}

#[derive(Template)]
#[template(path = "board.html")]
pub(super) struct Board<'a> {
    rows: Vec<Row<'a>>,
    /// Whether each row is headed by its plan, which a plan's own page need not repeat.
    headed: bool,
    address: Address,
}

/// Rendering a [`Board`] has escaped its text already.
impl askama::filters::HtmlSafe for Board<'_> {}

struct Row<'a> {
    /// None for the tasks in no plan.
    plan: Option<&'a PlanEntry>,
    cells: [Cell<'a>; 4],
}

struct Cell<'a> {
    state: State,
    cards: Vec<Card<'a>>,
    folded: Vec<Card<'a>>,
}

pub(super) struct Card<'a> {
    pub(super) task: &'a TaskEntry,
    pub(super) parent: Option<&'a str>,
    /// How many of its blockers are still open or doing.
    pub(super) open_blockers: usize,
    /// The tasks it blocks.
    pub(super) blocks: Vec<&'a str>,
}

impl<'a> HomePage<'a> {
    pub(super) fn new(
        vault: &'a Vault,
        filters: &'a Filters,
        address: Address,
        panel: Option<Panel>,
    ) -> HomePage<'a> {
        let plans = active_plans(vault);
        let finished = loose_tasks(vault, filters)
            .iter()
            .filter(|t| vault.state_of(t) == State::Done)
            .count();
        HomePage {
            form: FiltersForm {
                path: "/",
                filters,
                repos: repo_choices(vault, filters, true),
                plans: plan_choices(&plans, filters),
                finished: Some(finished),
            },
            board: Board {
                rows: rows(vault, filters, &plans),
                headed: true,
                address,
            },
            panel,
        }
    }
}

/// The plans that have a row, those with work left first.
pub(super) fn active_plans(vault: &Vault) -> Vec<&PlanEntry> {
    let mut plans: Vec<&PlanEntry> = vault.plans.iter().filter(|p| is_active(p)).collect();
    plans.sort_by_key(|p| p.is_finished());
    plans
}

pub(super) fn is_active(plan: &PlanEntry) -> bool {
    ["proposed", "in_progress"].contains(&plan.status.as_str())
}

fn rows<'a>(vault: &'a Vault, filters: &Filters, plans: &[&'a PlanEntry]) -> Vec<Row<'a>> {
    let cards = Cards::new(vault);
    let mut rows: Vec<Row> = chosen_steps(vault, filters, plans)
        .into_iter()
        .map(|(plan, steps)| cards.row(Some(plan), steps))
        .collect();
    let mut loose = loose_tasks(vault, filters);
    loose.retain(|t| !filters.finished.is_empty() || vault.state_of(t) != State::Done);
    if !loose.is_empty() {
        rows.push(cards.row(None, loose));
    }
    rows
}

/// The plans that the filters let through, each with those of its steps that they do.
pub(super) fn chosen_steps<'a>(
    vault: &'a Vault,
    filters: &Filters,
    plans: &[&'a PlanEntry],
) -> Vec<(&'a PlanEntry, Vec<&'a TaskEntry>)> {
    let steps = |plan: &&'a PlanEntry| {
        let mut steps = vault.steps(&plan.slug);
        steps.retain(|t| filters.is_repo(t.repo.as_deref()));
        (*plan, steps)
    };
    let plans = plans.iter().filter(|p| filters.is_plan(&p.slug));
    plans
        .map(steps)
        .filter(|(_, steps)| !steps.is_empty() || filters.repo.is_empty())
        .collect()
}

/// The tasks in no plan that the filters let through, finished ones included.
fn loose_tasks<'a>(vault: &'a Vault, filters: &Filters) -> Vec<&'a TaskEntry> {
    if !filters.plan.is_empty() {
        return Vec::new();
    }
    let tasks = vault.tasks.iter();
    tasks
        .filter(|t| vault.plan_of(t).is_none() && !t.archived)
        .filter(|t| vault.state_of(t) != State::Dropped)
        .filter(|t| filters.is_repo(t.repo.as_deref()))
        .collect()
}

/// The repos that the steps of plans with a row name, and with `loose` tasks in no plan, each once
/// whatever its capitals. The one chosen is there even when no task has it.
pub(super) fn repo_choices<'a>(
    vault: &'a Vault,
    filters: &'a Filters,
    loose: bool,
) -> Vec<&'a str> {
    let on_board = |t: &&TaskEntry| {
        !t.archived
            && vault.state_of(t) != State::Dropped
            && vault.plan_of(t).map_or(loose, is_active)
    };
    let tasks = vault.tasks.iter().filter(on_board);
    distinct_repos(tasks.filter_map(|t| t.repo.as_deref()), &filters.repo)
}

/// Each repo of `names` once, in order, and the one `chosen` even when it is not among them.
pub(super) fn distinct_repos<'a>(
    names: impl Iterator<Item = &'a str>,
    chosen: &'a str,
) -> Vec<&'a str> {
    let names: BTreeSet<&str> = names.collect();
    let mut repos: Vec<&str> = names.into_iter().collect();
    repos.sort_by_key(|repo| repo.to_ascii_lowercase());
    repos.dedup_by(|a, b| is_same_repo(a, b));
    if !chosen.is_empty() && !repos.iter().any(|r| is_same_repo(r, chosen)) {
        repos.push(chosen);
    }
    repos
}

/// Whether two names are of one repo. Capitals do not tell names apart, but they do the paths that
/// stand for repos without one.
pub(super) fn is_same_repo(one: &str, other: &str) -> bool {
    one == other || !one.starts_with('/') && one.eq_ignore_ascii_case(other)
}

/// The slug and title of each plan with a row, and of the one chosen even when it has none.
pub(super) fn plan_choices<'a>(
    plans: &[&'a PlanEntry],
    filters: &'a Filters,
) -> Vec<(&'a str, &'a str)> {
    let mut choices: Vec<_> = plans
        .iter()
        .map(|p| (p.slug.as_str(), p.title.as_str()))
        .collect();
    if !filters.plan.is_empty() && !plans.iter().any(|p| filters.is_plan(&p.slug)) {
        choices.push((&filters.plan, &filters.plan));
    }
    choices
}

impl<'a> Board<'a> {
    /// The board of one plan's steps, whatever the status of the plan.
    pub(super) fn of_plan(vault: &'a Vault, slug: &str, address: Address) -> Board<'a> {
        let row = Cards::new(vault).row(vault.plan(slug), vault.steps(slug));
        Board {
            rows: vec![row],
            headed: false,
            address,
        }
    }

    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// How many cards a column holds over all rows.
    fn count(&self, column: &usize) -> usize {
        let cells = self.rows.iter().map(|r| &r.cells[*column]);
        cells.map(|c| c.cards.len() + c.folded.len()).sum()
    }
}

impl Row<'_> {
    fn is_empty(&self) -> bool {
        self.cells.iter().all(|c| c.cards.is_empty())
    }

    /// Whether an empty row is empty because its plan dropped every step.
    fn is_dropped(&self) -> bool {
        self.plan.is_some_and(|p| p.progress.dropped > 0)
    }
}

/// Makes cards, knowing what each task blocks.
pub(super) struct Cards<'a> {
    pub(super) vault: &'a Vault,
    blocks: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Cards<'a> {
    pub(super) fn new(vault: &'a Vault) -> Cards<'a> {
        let mut blocks: HashMap<&str, Vec<&str>> = HashMap::new();
        for task in &vault.tasks {
            for blocker in &task.blocked_by {
                blocks.entry(blocker).or_default().push(&task.id);
            }
        }
        Cards { vault, blocks }
    }

    fn row(&self, plan: Option<&'a PlanEntry>, tasks: Vec<&'a TaskEntry>) -> Row<'a> {
        let in_state = |state| {
            let tasks = tasks.iter().copied();
            tasks
                .filter(|t| self.vault.state_of(t) == state)
                .collect::<Vec<_>>()
        };
        let cells = COLUMNS.map(|state| self.cell(state, in_state(state)));
        Row { plan, cells }
    }

    /// The tasks in a state, most urgent first, or for finished ones the latest first.
    fn cell(&self, state: State, mut tasks: Vec<&'a TaskEntry>) -> Cell<'a> {
        if state == State::Done {
            tasks.sort_by_key(|t| Reverse(&t.id));
        } else {
            tasks.sort_by_key(|t| (urgency(&t.priority), &t.id));
        }
        let mut cards: Vec<Card> = tasks.into_iter().map(|t| self.card(t)).collect();
        let shown = match state {
            State::Done => cards.len().min(FINISHED_SHOWN),
            _ => cards.len(),
        };
        let folded = cards.split_off(shown);
        Cell {
            state,
            cards,
            folded,
        }
    }

    pub(super) fn card(&self, task: &'a TaskEntry) -> Card<'a> {
        let is_open = |t: &&TaskEntry| ["open", "doing"].contains(&t.status.as_str());
        let blockers = task.blocked_by.iter().filter_map(|id| self.vault.task(id));
        let parent = task.parent.as_deref().and_then(|id| self.vault.task(id));
        Card {
            task,
            parent: parent.map(|p| p.title.as_str()),
            open_blockers: blockers.filter(is_open).count(),
            blocks: self
                .blocks
                .get(task.id.as_str())
                .cloned()
                .unwrap_or_default(),
        }
    }
}

/// Where a priority sorts, the most urgent first.
fn urgency(priority: &str) -> u8 {
    match priority {
        "urgent" => 0,
        "high" => 1,
        "low" => 3,
        _ => 2,
    }
}
