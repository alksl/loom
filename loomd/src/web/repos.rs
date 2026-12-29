//! What repos go by, for names and paths that did not come from loomd just now.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;

use super::Failure;
use super::connection::{Connection, deadline};

/// A repo as `repo.get` gives it.
#[derive(Deserialize)]
struct Named {
    name: String,
    listed: bool,
}

/// The name in `repos.toml` of the repo that `given` names or is a checkout of, if it is listed.
/// Only a loomd that cannot be reached is a failure of the page.
async fn listed_name(
    loomd: &Arc<Connection>,
    given: &str,
    deadline: Instant,
) -> Result<Option<String>, Failure> {
    let named = loomd.call_by::<Named>(deadline, "repo.get", json!({"repo": given}));
    match named.await {
        Ok(named) => Ok(named.listed.then_some(named.name)),
        Err(Failure::Unreachable(message)) => Err(Failure::Unreachable(message)),
        Err(_) => Ok(None),
    }
}

/// Those of `given` whose repo is listed, each with the name it has there.
pub(super) async fn listed_names(
    loomd: &Arc<Connection>,
    given: BTreeSet<String>,
    deadline: Instant,
) -> Result<HashMap<String, String>, Failure> {
    let mut names = HashMap::new();
    for given in given {
        if let Some(name) = listed_name(loomd, &given, deadline).await? {
            names.insert(given, name);
        }
    }
    Ok(names)
}

/// The repo that a page's address asks for, by its listed name when it has one.
pub(super) async fn chosen(loomd: &Arc<Connection>, repo: String) -> Result<String, Failure> {
    if repo.is_empty() {
        return Ok(repo);
    }
    let named = listed_name(loomd, &repo, deadline()).await?;
    Ok(named.unwrap_or(repo))
}
