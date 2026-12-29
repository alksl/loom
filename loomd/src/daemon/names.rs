//! What each repo goes by. A listed one has its name from `repos.toml`, and is also found by its
//! aliases there and by the name its remote gives; any other repo has only that last one.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Value, json};

use super::RpcError;
use super::repo::{self, Placed, is_path};
use crate::repos::{self, Repo, Repos};

/// The names of the repos in one reading of `repos.toml` and of their checkouts.
#[derive(Clone, Default)]
pub struct Names {
    repos: Vec<Listed>,
    /// Whether `repos.toml` is refused and no good one was read before it, so that a repo may be
    /// listed under a name these do not have.
    unread: bool,
}

#[derive(Clone)]
struct Listed {
    repo: Repo,
    /// `None` while the path is missing or no git repo.
    checkout: Option<Checkout>,
}

/// What git says of a listed path, and the state of the files it was read from.
#[derive(Clone)]
struct Checkout {
    stamp: Stamp,
    /// The git directory that every worktree of the repo shares.
    common_dir: PathBuf,
    /// The name its remote gives.
    remote_name: Option<String>,
}

impl Names {
    /// The listed repo called `name`: by its own name, else by an alias, else by the name of a
    /// remote, where the first in the file has one that several share.
    fn find(&self, name: &str) -> Option<&Listed> {
        let is_name = |other: &str| other.eq_ignore_ascii_case(name);
        let find = |has: &dyn Fn(&Listed) -> bool| self.repos.iter().find(|listed| has(listed));
        find(&|listed| is_name(&listed.repo.name))
            .or_else(|| find(&|listed| listed.repo.aliases.iter().any(|alias| is_name(alias))))
            .or_else(|| find(&|listed| listed.remote_name().is_some_and(is_name)))
    }

    /// What the repo called `name` goes by, which is `name` itself unless it is listed.
    pub fn resolve(&self, name: &str) -> String {
        match self.find(name) {
            Some(listed) => listed.repo.name.clone(),
            None => name.to_owned(),
        }
    }

    /// What each of `repos` goes by, with a listed one only once.
    pub fn resolve_all(&self, repos: &[String]) -> Vec<String> {
        let mut resolved: Vec<String> = Vec::new();
        for repo in repos {
            let name = self.resolve(repo);
            if !resolved.contains(&name) || self.find(&name).is_none() {
                resolved.push(name);
            }
        }
        resolved
    }

    /// Whether `one` and `other` are names of one repo.
    pub fn is_same(&self, one: &str, other: &str) -> bool {
        self.resolve(one).eq_ignore_ascii_case(&self.resolve(other))
    }

    /// Has the `repo` of a task as JSON be what that goes by.
    pub fn name_in(&self, task: &mut Value) {
        if let Some(repo) = task["repo"].as_str() {
            task["repo"] = json!(self.resolve(repo));
        }
    }

    /// The other names the repo called `name` is found by, none for one that is not listed.
    pub fn others(&self, name: &str) -> Vec<&str> {
        let Some(listed) = self.find(name) else {
            return Vec::new();
        };
        let own = &listed.repo.name;
        let aliases = listed.repo.aliases.iter().map(String::as_str);
        let mut others: Vec<&str> = Vec::new();
        for other in aliases.chain(listed.remote_name()) {
            let is_known = |known: &str| known.eq_ignore_ascii_case(other);
            let is_its = self.find(other).is_some_and(|of| of.repo.name == *own);
            if is_its && !is_known(own) && !others.iter().any(|known| is_known(known)) {
                others.push(other);
            }
        }
        others
    }

    /// What the repo of a worktree goes by, or `None` when it is not listed and has no remote that
    /// names it.
    pub fn of(&self, placed: &Placed) -> Option<String> {
        let is_here = |checkout: &Checkout| checkout.common_dir == placed.common_dir;
        let mut repos = self.repos.iter();
        match repos.find(|listed| listed.checkout.as_ref().is_some_and(is_here)) {
            Some(listed) => Some(listed.repo.name.clone()),
            None => placed.info.repo.as_deref().map(|name| self.resolve(name)),
        }
    }

    /// What a repo goes by that is given by name, or as the absolute path of any directory in a
    /// checkout.
    pub fn name(&self, given: &str) -> repo::Result<String> {
        if !is_path(given) {
            return Ok(self.resolve(given));
        }
        let path = Path::new(given);
        if !path.is_absolute() {
            return Err(repo::Error::Relative(given.to_owned()));
        }
        self.of(&repo::placed(path)?)
            .ok_or_else(|| repo::Error::Unnamed(path.to_owned()))
    }

    /// The names of `repos`, reading git only for a checkout that these do not have as it is now.
    fn read(&self, repos: Repos, unread: bool) -> Names {
        let current = |path: &Path| {
            let known = self.repos.iter().find(|known| known.repo.path == path)?;
            let checkout = known.checkout.as_ref()?;
            checkout.is_current(path).then(|| checkout.clone())
        };
        let repos = repos.repos.into_iter().map(|repo| Listed {
            checkout: current(&repo.path).or_else(|| Checkout::read(&repo.path)),
            repo,
        });
        Names {
            repos: repos.collect(),
            unread,
        }
    }

    fn repos(&self) -> Repos {
        let repos = self.repos.iter().map(|listed| listed.repo.clone());
        Repos {
            repos: repos.collect(),
        }
    }
}

impl Listed {
    fn remote_name(&self) -> Option<&str> {
        self.checkout.as_ref()?.remote_name.as_deref()
    }
}

impl Checkout {
    fn read(path: &Path) -> Option<Checkout> {
        let (common_dir, _) = repo::listed(path).ok()?;
        // Taken before the remote is read, so that a change in between shows the next time.
        let stamp = Stamp::of(path, &common_dir)?;
        let (common_dir, remote_name) = repo::listed(path).ok()?;
        Some(Checkout {
            stamp,
            common_dir,
            remote_name,
        })
    }

    fn is_current(&self, path: &Path) -> bool {
        Stamp::of(path, &self.common_dir).as_ref() == Some(&self.stamp)
    }
}

/// Tells whether a listed path still leads to the same git repo with the same config.
#[derive(Clone, PartialEq)]
struct Stamp {
    path: PathBuf,
    /// The inode of `.git`, which a bare repo has none of.
    git: Option<u64>,
    config: FileStamp,
}

impl Stamp {
    fn of(path: &Path, common_dir: &Path) -> Option<Stamp> {
        Some(Stamp {
            path: path.canonicalize().ok()?,
            git: path.join(".git").metadata().ok().map(|git| git.ino()),
            config: FileStamp::of(&common_dir.join("config"))?,
        })
    }
}

/// Tells one state of a file from another. An edit within one step of the clock keeps the time, so
/// that alone does not.
#[derive(Clone, PartialEq)]
struct FileStamp {
    modified: SystemTime,
    size: u64,
    inode: u64,
}

impl FileStamp {
    fn of(file: &Path) -> Option<FileStamp> {
        let meta = file.metadata().ok()?;
        Some(FileStamp {
            modified: meta.modified().ok()?,
            size: meta.size(),
            inode: meta.ino(),
        })
    }
}

/// The names as last read, which every request reads again. Files and git are read outside the
/// lock, so that a slow path holds up only the requests that wait on it themselves.
pub(super) struct Reader {
    file: PathBuf,
    last: Mutex<Last>,
}

struct Last {
    /// How many readings were begun.
    begun: u64,
    /// Which of them `names` is from.
    from: u64,
    names: Arc<Names>,
    /// The state of a refused `repos.toml` that is logged already.
    logged: Option<Option<FileStamp>>,
}

impl Reader {
    pub(super) fn new(vault: &Path) -> Reader {
        Reader {
            file: vault.join("repos.toml"),
            last: Mutex::new(Last {
                begun: 0,
                from: 0,
                names: Arc::new(Names {
                    repos: Vec::new(),
                    unread: true,
                }),
                logged: None,
            }),
        }
    }

    pub(super) fn current(&self) -> Arc<Names> {
        Arc::clone(&self.lock().names)
    }

    /// Reads the names again. A refused `repos.toml` is an error, and leaves the repos of the last
    /// good one.
    pub(super) fn refresh(&self) -> repos::Result<()> {
        let (number, before) = self.begin();
        let stamp = FileStamp::of(&self.file);
        let loaded = Repos::load(&self.file);
        let (names, refused) = match loaded {
            Ok(repos) => (before.read(repos, false), None),
            Err(e) => (before.read(before.repos(), before.unread), Some(e)),
        };
        self.end(number, names, refused.as_ref().map(|e| (stamp, e)));
        refused.map_or(Ok(()), Err)
    }

    fn begin(&self) -> (u64, Arc<Names>) {
        let mut last = self.lock();
        last.begun += 1;
        (last.begun, Arc::clone(&last.names))
    }

    /// Keeps `names`, unless a reading that was begun later has ended already.
    fn end(&self, number: u64, names: Names, refused: Option<(Option<FileStamp>, &repos::Error)>) {
        let mut last = self.lock();
        if number < last.from {
            return;
        }
        last.from = number;
        last.names = Arc::new(names);
        let Some((stamp, error)) = refused else {
            last.logged = None;
            return;
        };
        if last.logged.as_ref() != Some(&stamp) {
            eprintln!("loomd: {error}");
            last.logged = Some(stamp);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Last> {
        self.last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Deserialize)]
pub(super) struct GetParams {
    repo: String,
}

/// `repo.get`: what a repo goes by and is found by. It answers also when `repos.toml` could not be
/// `read`, unless that may be why a checkout has no name.
pub(super) fn get(
    names: &Names,
    read: repos::Result<()>,
    params: GetParams,
) -> Result<Value, RpcError> {
    let name = match names.name(&params.repo) {
        Err(repo::Error::Unnamed(_)) if names.unread && read.is_err() => {
            return Err(read.unwrap_err().into());
        }
        named => named?,
    };
    Ok(json!({
        "name": name,
        "names": names.others(&name),
        "listed": names.find(&name).is_some(),
        "unread": names.unread,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_an_older_reading_never_replace_those_of_a_newer_one() {
        let dir = tempfile::tempdir().unwrap();
        let reader = Reader::new(dir.path());
        let listing = |name: &str| {
            let text = format!("[[repo]]\nname = \"{name}\"\npath = \"/gone\"\naliases = [\"a\"]");
            Names::default().read(Repos::parse(&text).unwrap(), false)
        };

        let (older, _) = reader.begin();
        let (newer, _) = reader.begin();
        reader.end(newer, listing("new"), None);
        reader.end(older, listing("old"), None);

        assert_eq!(reader.current().resolve("a"), "new");
    }
}
