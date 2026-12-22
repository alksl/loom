//! What a label set follows, as a file `follows/<ulid>.md`: YAML frontmatter and no body. loomd
//! keeps it for the sessions that hold the set, now or later.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::follow::Follows;
use crate::labels::Labels;
use crate::note::{self, Error, Result};

/// How long what a set follows is kept once nobody holds it.
const KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowSet {
    /// The set it belongs to. A file name could not hold every label.
    pub labels: Labels,
    #[serde(flatten)]
    pub follows: Follows,
    /// Where the sessions ran that held the set since it was last free. The notes of those
    /// worktrees are the set's own.
    #[serde(default)]
    pub dirs: BTreeSet<PathBuf>,
    /// Since when no session holds the set, or `None` while one does.
    #[serde(default)]
    pub free_since: Option<String>,
}

impl FollowSet {
    pub fn new(labels: Labels) -> FollowSet {
        FollowSet {
            labels,
            follows: Follows::default(),
            dirs: BTreeSet::new(),
            free_since: None,
        }
    }

    /// Whether nobody has held the set for 30 days by `now`. One whose time cannot be read never
    /// expires.
    pub fn is_expired(&self, now: SystemTime) -> bool {
        let free_since = self.free_since.as_deref().unwrap_or_default();
        humantime::parse_rfc3339(free_since)
            .is_ok_and(|freed| now.duration_since(freed).is_ok_and(|age| age > KEPT))
    }

    /// The set and what it follows, as a client is told.
    pub fn told(&self) -> Value {
        json!({"labels": self.labels, "worktrees": self.follows.worktrees,
               "tasks": self.follows.tasks})
    }

    pub fn read(path: &Path) -> Result<FollowSet> {
        let (set, _): (FollowSet, String) = note::parse_file(&std::fs::read_to_string(path)?)?;
        if set.labels.is_empty() {
            return Err(Error::Invalid("no labels to follow for".to_owned()));
        }
        Ok(set)
    }

    /// Writes the whole file, replacing any at `path`.
    pub fn write(&self, path: &Path) -> Result<()> {
        note::write_file(path, self, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_set_expires_30_days_after_it_was_last_held() {
        let day = Duration::from_secs(24 * 60 * 60);
        let freed = humantime::parse_rfc3339("2026-11-01T09:00:00Z").unwrap();
        let free_since = |time: Option<&str>| FollowSet {
            free_since: time.map(str::to_owned),
            ..FollowSet::new(Labels::default())
        };
        let free = free_since(Some("2026-11-01T09:00:00Z"));
        let held = free_since(None);
        let garbled = free_since(Some("a while ago"));

        assert!(!free.is_expired(freed + 30 * day));
        assert!(free.is_expired(freed + 31 * day));
        assert!(!held.is_expired(freed + 365 * day));
        assert!(!garbled.is_expired(freed + 365 * day));
    }
}
