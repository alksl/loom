//! `categories.toml`: the task categories and the triage threshold. loomd reads it and never
//! writes it, and a missing file means no categories and the default threshold.

use std::path::Path;

use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("bad categories.toml: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("categories.toml names the category {0:?} more than once")]
    Duplicate(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

pub const DEFAULT_THRESHOLD: f64 = 0.7;

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct Categories {
    #[serde(default)]
    pub triage: Triage,
    #[serde(default, rename = "category")]
    pub categories: Vec<Category>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Triage {
    /// A confidence below this needs triage.
    #[serde(default = "default_threshold")]
    pub threshold: f64,
}

impl Default for Triage {
    fn default() -> Triage {
        Triage {
            threshold: DEFAULT_THRESHOLD,
        }
    }
}

fn default_threshold() -> f64 {
    DEFAULT_THRESHOLD
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Category {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub examples: Vec<String>,
}

impl Categories {
    pub fn parse(text: &str) -> Result<Categories> {
        let file: Categories = toml::from_str(text)?;
        for (i, category) in file.categories.iter().enumerate() {
            if file.categories[..i].iter().any(|c| c.name == category.name) {
                return Err(Error::Duplicate(category.name.clone()));
            }
        }
        Ok(file)
    }

    /// Reads the file at `path`, or no categories when there is none.
    pub fn load(path: &Path) -> Result<Categories> {
        match std::fs::read_to_string(path) {
            Ok(text) => Categories::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Categories::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether `name` is one of the categories.
    pub fn contains(&self, name: &str) -> bool {
        self.categories.iter().any(|c| c.name == name)
    }

    /// Whether a write may set `category` to `name`: any name when the file defines none.
    pub fn accepts(&self, name: &str) -> bool {
        self.categories.is_empty() || self.contains(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
[triage]
threshold = 0.7          # confidence below this needs triage; 0.7 when absent

[[category]]
name = "review"
description = "Someone asked me to review a pull request."
examples = ["Review requested: acme/shop#412"]

[[category]]
name = "ci"
description = "A build of mine failed."
"#;

    #[test]
    fn categories_parse_every_field_of_the_example() {
        let file = Categories::parse(&EXAMPLE.replace("0.7 ", "0.6 ")).unwrap();
        assert_eq!(
            file,
            Categories {
                triage: Triage { threshold: 0.6 },
                categories: vec![
                    Category {
                        name: "review".into(),
                        description: "Someone asked me to review a pull request.".into(),
                        examples: vec!["Review requested: acme/shop#412".into()],
                    },
                    Category {
                        name: "ci".into(),
                        description: "A build of mine failed.".into(),
                        examples: vec![],
                    },
                ],
            }
        );
    }

    #[test]
    fn categories_threshold_defaults_to_0_7() {
        let without_table = EXAMPLE.replace("[triage]\nthreshold = 0.7", "");
        assert_eq!(
            Categories::parse(&without_table).unwrap().triage.threshold,
            0.7
        );
        let empty_table = EXAMPLE.replace("threshold = 0.7", "");
        assert_eq!(
            Categories::parse(&empty_table).unwrap().triage.threshold,
            0.7
        );
    }

    #[test]
    fn categories_require_a_name_and_a_description() {
        for missing in [
            "name = \"ci\"\n",
            "description = \"A build of mine failed.\"\n",
        ] {
            let text = EXAMPLE.replace(missing, "");
            assert!(
                matches!(Categories::parse(&text), Err(Error::Toml(_))),
                "accepted without {missing}"
            );
        }
    }

    #[test]
    fn categories_reject_a_name_used_twice() {
        let text = EXAMPLE.replace("name = \"ci\"", "name = \"review\"");
        assert!(matches!(
            Categories::parse(&text),
            Err(Error::Duplicate(name)) if name == "review"
        ));
    }

    #[test]
    fn categories_missing_file_is_no_categories_and_the_default_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let file = Categories::load(&dir.path().join("categories.toml")).unwrap();
        assert_eq!(file, Categories::default());
        assert_eq!(file.triage.threshold, DEFAULT_THRESHOLD);
        assert!(file.accepts("anything"));
        assert!(!file.contains("anything"));
    }

    #[test]
    fn categories_load_reads_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("categories.toml");
        std::fs::write(&path, EXAMPLE).unwrap();
        let file = Categories::load(&path).unwrap();
        assert!(file.contains("ci") && file.accepts("ci"));
        assert!(!file.contains("chores") && !file.accepts("chores"));
    }
}
