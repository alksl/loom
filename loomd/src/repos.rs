//! `repos.toml`: the repos loom knows and where each is checked out. loomd reads it and never
//! writes it, and a missing file means no repos, so any repo name is accepted.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("bad repos.toml: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("repos.toml names the repo {0:?} more than once")]
    Duplicate(String),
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
    /// Unique ignoring case.
    pub name: String,
    /// The main checkout.
    pub path: PathBuf,
    pub description: Option<String>,
}

impl Repos {
    pub fn parse(text: &str) -> Result<Repos> {
        let file: Repos = toml::from_str(text)?;
        for (i, repo) in file.repos.iter().enumerate() {
            if file.repos[..i]
                .iter()
                .any(|r| r.name.eq_ignore_ascii_case(&repo.name))
            {
                return Err(Error::Duplicate(repo.name.clone()));
            }
            if !repo.path.is_absolute() {
                return Err(Error::Relative {
                    name: repo.name.clone(),
                    path: repo.path.clone(),
                });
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
                    },
                    Repo {
                        name: "acme/infra".into(),
                        path: "/src/infra".into(),
                        description: None,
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
}
