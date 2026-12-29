//! `repos.toml`: the repos loom knows and where each is checked out. loomd reads it and never
//! writes it, and a missing file means no repos, so any repo name is accepted.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::daemon::repo::is_path;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("bad repos.toml: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("repos.toml names the repo {0:?} more than once")]
    Duplicate(String),
    #[error("repos.toml has {0:?} for a repo's name: it cannot be blank or read as a path")]
    Name(String),
    #[error("repos.toml gives the name {name:?} to both {one:?} and {other:?}")]
    Shared {
        name: String,
        one: String,
        other: String,
    },
    #[error("repos.toml gives {one:?} and {other:?} the same path {path:?}")]
    SamePath {
        one: String,
        other: String,
        path: PathBuf,
    },
    #[error("repos.toml gives {name:?} the relative path {path:?}")]
    Relative { name: String, path: PathBuf },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Repos {
    #[serde(default, rename = "repo")]
    pub repos: Vec<Repo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Repo {
    /// What the repo goes by, whatever its remote says. Unique ignoring case.
    pub name: String,
    /// The main checkout.
    pub path: PathBuf,
    pub description: Option<String>,
    /// Other names the repo is found by. None is another repo's name or alias.
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl Repo {
    /// Its name, then its aliases.
    fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.name)
            .chain(&self.aliases)
            .map(String::as_str)
    }

    fn is_called(&self, name: &str) -> bool {
        self.names().any(|own| own.eq_ignore_ascii_case(name))
    }

    /// Fails on what is wrong with the entry by itself.
    fn check(&self) -> Result<()> {
        let is_name = |name: &str| !name.trim().is_empty() && !is_path(name);
        if let Some(name) = self.names().find(|name| !is_name(name)) {
            return Err(Error::Name(name.to_owned()));
        }
        if !self.path.is_absolute() {
            return Err(Error::Relative {
                name: self.name.clone(),
                path: self.path.clone(),
            });
        }
        Ok(())
    }

    /// Fails when the entry cannot be told from an `earlier` one.
    fn check_beside(&self, earlier: &Repo) -> Result<()> {
        if self.name.eq_ignore_ascii_case(&earlier.name) {
            return Err(Error::Duplicate(self.name.clone()));
        }
        if let Some(name) = self.names().find(|name| earlier.is_called(name)) {
            return Err(Error::Shared {
                name: name.to_owned(),
                one: earlier.name.clone(),
                other: self.name.clone(),
            });
        }
        if self.path == earlier.path {
            return Err(Error::SamePath {
                one: earlier.name.clone(),
                other: self.name.clone(),
                path: self.path.clone(),
            });
        }
        Ok(())
    }
}

impl Repos {
    pub fn parse(text: &str) -> Result<Repos> {
        let file: Repos = toml::from_str(text)?;
        for (i, repo) in file.repos.iter().enumerate() {
            repo.check()?;
            for earlier in &file.repos[..i] {
                repo.check_beside(earlier)?;
            }
        }
        Ok(file)
    }

    /// Reads the file at `path`, or no repos when there is none.
    pub fn load(path: &Path) -> Result<Repos> {
        match std::fs::read_to_string(path) {
            Ok(text) => Repos::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Repos::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether a write may name the repo `name`: any name when the file defines none.
    pub fn accepts(&self, name: &str) -> bool {
        self.repos.is_empty() || self.find(name).is_some()
    }

    /// The repo called `name`, ignoring case.
    pub fn find(&self, name: &str) -> Option<&Repo> {
        self.repos
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
[[repo]]
name = "acme/shop"
path = "/src/shop"
description = "The storefront."
aliases = ["acme/store"]

[[repo]]
name = "acme/infra"
path = "/src/infra"
"#;

    #[test]
    fn repos_parse_every_field_of_the_example() {
        assert_eq!(
            Repos::parse(EXAMPLE).unwrap(),
            Repos {
                repos: vec![
                    Repo {
                        name: "acme/shop".into(),
                        path: "/src/shop".into(),
                        description: Some("The storefront.".into()),
                        aliases: vec!["acme/store".into()],
                    },
                    Repo {
                        name: "acme/infra".into(),
                        path: "/src/infra".into(),
                        description: None,
                        aliases: vec![],
                    },
                ],
            }
        );
    }

    #[test]
    fn repos_reject_a_name_used_twice_in_any_case() {
        let text = EXAMPLE.replace("acme/infra", "Acme/Shop");
        assert!(matches!(
            Repos::parse(&text),
            Err(Error::Duplicate(name)) if name == "Acme/Shop"
        ));
    }

    #[test]
    fn repos_reject_a_relative_path() {
        let text = EXAMPLE.replace("/src/infra", "src/infra");
        assert!(matches!(Repos::parse(&text), Err(Error::Relative { .. })));
    }
    #[test]
    fn repos_reject_a_name_that_is_blank_or_reads_as_a_path() {
        for name in ["", "  ", "/src/infra", "./infra", "..", "../infra"] {
            let text = EXAMPLE.replace("acme/infra", name);

            let parsed = Repos::parse(&text);

            assert!(matches!(parsed, Err(Error::Name(_))), "{name:?}");
        }
    }

    #[test]
    fn repos_reject_a_path_used_twice() {
        let text = EXAMPLE.replace("/src/infra", "/src/shop/");

        let parsed = Repos::parse(&text);

        assert!(matches!(parsed, Err(Error::SamePath { .. })));
    }
    #[test]
    fn repos_reject_an_alias_that_is_another_repos_name_or_alias_in_any_case() {
        for alias in ["Acme/Shop", "ACME/store"] {
            let text = format!("{EXAMPLE}aliases = [\"{alias}\"]\n");

            let parsed = Repos::parse(&text);

            assert!(matches!(parsed, Err(Error::Shared { .. })), "{alias}");
        }
    }

    #[test]
    fn repos_reject_a_name_that_is_another_repos_alias() {
        let text = EXAMPLE.replace("acme/infra", "Acme/Store");

        let parsed = Repos::parse(&text);

        assert!(matches!(parsed, Err(Error::Shared { .. })));
    }

    #[test]
    fn repos_reject_an_alias_that_is_blank_or_reads_as_a_path() {
        for alias in ["", "../store"] {
            let text = EXAMPLE.replace("acme/store", alias);

            let parsed = Repos::parse(&text);

            assert!(matches!(parsed, Err(Error::Name(_))), "{alias:?}");
        }
    }
}
