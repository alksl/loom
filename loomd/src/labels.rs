//! Sets of `key=value` labels a session can be addressed by. Loom stores and compares them and
//! never reads a meaning into one.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The most labels in a set, and the most bytes in a key and in a value.
const MOST: usize = 16;
const KEY_MAX: usize = 64;
const VALUE_MAX: usize = 128;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("no labels given: a session gives up its labels with a release")]
    Empty,
    #[error("a set holds at most {MOST} labels, not {0}")]
    TooMany(usize),
    #[error("{0:?} is not a label: one is written key=value")]
    NoValue(String),
    #[error(
        "the label {0:?} needs a key of at most {KEY_MAX} characters from a-z, 0-9, -, _ and ."
    )]
    Key(String),
    #[error("the label {0:?} needs a value of at most {VALUE_MAX} bytes, without whitespace")]
    Value(String),
    #[error("the key {0} is given twice")]
    Repeated(String),
}

/// A set of labels, each key once. Two sets are equal whatever order they were given in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Labels(BTreeMap<String, String>);

impl Labels {
    /// Reads labels written as `key=value`, split at the first `=`.
    pub fn parse<S: AsRef<str>>(given: &[S]) -> Result<Labels, Error> {
        if given.len() > MOST {
            return Err(Error::TooMany(given.len()));
        }
        let mut labels = BTreeMap::new();
        for label in given {
            let (key, value) = split(label.as_ref())?;
            if labels.insert(key.to_owned(), value.to_owned()).is_some() {
                return Err(Error::Repeated(key.to_owned()));
            }
        }
        Ok(Labels(labels))
    }

    /// As [`Labels::parse`], for a set to take, which cannot be empty.
    pub fn parse_to_take<S: AsRef<str>>(given: &[S]) -> Result<Labels, Error> {
        if given.is_empty() {
            return Err(Error::Empty);
        }
        Labels::parse(given)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether every label of `others` is in this set. Every set holds all of an empty one.
    pub fn holds_all(&self, others: &Labels) -> bool {
        others
            .0
            .iter()
            .all(|(key, value)| self.0.get(key) == Some(value))
    }
}

fn split(label: &str) -> Result<(&str, &str), Error> {
    let (key, value) = label
        .split_once('=')
        .ok_or_else(|| Error::NoValue(label.to_owned()))?;
    let in_key = |c: char| matches!(c, 'a'..='z' | '0'..='9' | '-' | '_' | '.');
    if key.is_empty() || key.len() > KEY_MAX || !key.chars().all(in_key) {
        return Err(Error::Key(label.to_owned()));
    }
    let not_in_value = |c: char| c.is_whitespace() || c.is_control();
    if value.is_empty() || value.len() > VALUE_MAX || value.contains(not_in_value) {
        return Err(Error::Value(label.to_owned()));
    }
    Ok((key, value))
}

/// Each label as `key=value`, by key, with a space between them.
impl fmt::Display for Labels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (key, value)) in self.0.iter().enumerate() {
            let space = if i == 0 { "" } else { " " };
            write!(f, "{space}{key}={value}")?;
        }
        Ok(())
    }
}

/// A list of `key=value` strings, by key.
impl Serialize for Labels {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(|(key, value)| format!("{key}={value}")))
    }
}

/// From a list of `key=value` strings, which it fails on as [`Labels::parse`] does.
impl<'de> Deserialize<'de> for Labels {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Labels, D::Error> {
        let given = Vec::<String>::deserialize(deserializer)?;
        Labels::parse(&given).map_err(serde::de::Error::custom)
    }
}
