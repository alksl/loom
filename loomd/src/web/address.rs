//! Where a link to a task leads: to its page, or to the board it is shown on.

use askama::filters::Safe;

use super::board::Filters;

/// The page that links are made for.
#[derive(Clone)]
pub(super) enum Address {
    /// A task's own page, whose tasks have pages too.
    Pages,
    /// A page with a board or a graph, where a task opens in the panel and the filters stay.
    Board { path: String, filters: Filters },
}

impl Address {
    /// The address that shows task `id`.
    pub(super) fn task(&self, id: &str) -> String {
        match self {
            Address::Pages => format!("/tasks/{}", segment(id)),
            Address::Board { path, filters } => with_query(path, filters, id),
        }
    }

    /// The attribute that makes htmx follow a link without leaving the page, for the links that
    /// lead back to it.
    pub(super) fn in_place(&self) -> Safe<&'static str> {
        match self {
            Address::Pages => Safe(""),
            Address::Board { .. } => Safe(" hx-boost=\"true\""),
        }
    }

    /// Whether task `id` is the one the page has open.
    pub(super) fn is_open(&self, id: &str) -> bool {
        matches!(self, Address::Board { filters, .. } if filters.task == id)
    }

    /// The address of the page with no task open.
    pub(super) fn closed(&self) -> String {
        self.task("")
    }
}

/// `path` with the filters and the open task as its query, without those that are empty.
pub(super) fn with_query(path: &str, filters: &Filters, task: &str) -> String {
    let fields = [
        ("repo", filters.repo.as_str()),
        ("plan", &filters.plan),
        ("finished", &filters.finished),
        ("task", task),
    ];
    with_fields(path, &fields)
}

/// `path` with `fields` as its query, without those that are empty.
pub(super) fn with_fields(path: &str, fields: &[(&str, &str)]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (name, value) in fields {
        if !value.is_empty() {
            query.append_pair(name, value);
        }
    }
    match query.finish() {
        query if query.is_empty() => path.to_owned(),
        query => format!("{path}?{query}"),
    }
}

/// `text` as one segment of a path.
pub(super) fn segment(text: &str) -> String {
    let encoded = askama::filters::urlencode_strict(text).expect("encoding text cannot fail");
    encoded.to_string()
}
