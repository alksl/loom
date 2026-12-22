//! A note file: YAML frontmatter between `---` lines, then a markdown body.
//!
//! The body and most frontmatter fields belong to whoever edits the file in nvim. loomd owns only
//! `status`, `replies` and `anchor`, and [`write_owned`] rewrites those three while leaving every
//! other byte of the file as it found it.

use std::io::Write as _;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no frontmatter: the file must open with a `---` line and close with another")]
    NoFrontmatter,
    #[error("bad frontmatter: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the file kept changing on disk while loomd tried to write it")]
    Contended,
    /// A file that parses and still says something it may not.
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Serializes as the frontmatter fields with `body` alongside them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    #[serde(flatten)]
    pub meta: Frontmatter,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontmatter {
    pub id: String,
    pub kind: String,
    pub created: String,
    pub repo: Repo,
    pub anchor: Anchor,
    pub status: Status,
    #[serde(default)]
    pub replies: Vec<Reply>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub remote: String,
    pub worktree: String,
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Anchor {
    /// Lines of a file, in the working tree when `rev` is absent or pinned to a commit otherwise.
    Range {
        path: String,
        start: u32,
        end: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rev: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        state: AnchorState,
        snippet: String,
    },
    /// A whole file at a commit.
    File {
        path: String,
        rev: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        state: AnchorState,
    },
    /// A commit message, located by its snippet.
    Message {
        rev: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        state: AnchorState,
        snippet: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnchorState {
    Ok,
    Drifted,
    Orphaned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Open,
    Addressed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub author: String,
    pub at: String,
    pub body: String,
}

/// The frontmatter fields loomd owns and may rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    pub status: Status,
    pub replies: Vec<Reply>,
    pub anchor: Anchor,
}

impl Note {
    pub fn parse(text: &str) -> Result<Note> {
        let parts = split(text)?;
        Ok(Note {
            meta: serde_yaml::from_str(parts.frontmatter)?,
            body: parts.body.to_owned(),
        })
    }

    pub fn render(&self) -> Result<String> {
        Ok(format!(
            "---\n{}---\n{}",
            serde_yaml::to_string(&self.meta)?,
            self.body
        ))
    }

    pub fn read(path: &Path) -> Result<Note> {
        Note::parse(&std::fs::read_to_string(path)?)
    }

    pub fn owned(&self) -> Owned {
        Owned {
            status: self.meta.status,
            replies: self.meta.replies.clone(),
            anchor: self.meta.anchor.clone(),
        }
    }
}

/// Writes a whole note, replacing any file at `path`.
pub fn write(path: &Path, note: &Note) -> Result<()> {
    replace_file(path, &note.render()?)
}

/// Rewrites the loomd-owned fields of the note at `path` as it is on disk now, leaving the body
/// and every other field byte-for-byte as they were. Returns the note as written.
///
/// A save that lands between the read and the rename is not lost: the splice is redone against
/// the new content, up to [`OWNED_WRITE_ATTEMPTS`] times, before failing with
/// [`Error::Contended`].
pub fn write_owned(path: &Path, owned: &Owned) -> Result<Note> {
    write_owned_racing(path, owned, || {})
}

const OWNED_WRITE_ATTEMPTS: usize = 3;

/// [`write_owned`], calling `before_rename` once the new content is staged, so a test can save
/// over the file at the worst moment.
fn write_owned_racing(path: &Path, owned: &Owned, mut before_rename: impl FnMut()) -> Result<Note> {
    for _ in 0..OWNED_WRITE_ATTEMPTS {
        // Stat before reading: a save in between makes this attempt retry, never get lost.
        let mtime = std::fs::metadata(path)?.modified()?;
        let text = std::fs::read_to_string(path)?;
        let new_text = splice_owned(&text, owned)?;
        let note = Note::parse(&new_text)?;
        let staged = stage(path, &new_text)?;
        before_rename();
        if std::fs::metadata(path)?.modified()? != mtime {
            continue;
        }
        staged.persist(path).map_err(|e| e.error)?;
        return Ok(note);
    }
    Err(Error::Contended)
}

/// A file rewritten by [`write_changes`]: its frontmatter and body as written, and the names of
/// the fields that changed, `body` included. Nothing is written when `changed` is empty.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Changes<M> {
    pub meta: M,
    pub body: String,
    pub changed: Vec<String>,
}

/// Rewrites the file at `path` to what `edit` makes of its current frontmatter and body, splicing
/// only the top-level fields whose value changed and leaving every other byte as it was.
///
/// `edit` runs again against the new content when a save lands before the rename, up to
/// [`OWNED_WRITE_ATTEMPTS`] times, so a merge that depends on the file is redone, not lost.
pub(crate) fn write_changes<M: Serialize + DeserializeOwned>(
    path: &Path,
    edit: impl FnMut(&M, &str) -> (M, String),
    before_rename: impl FnMut(),
) -> Result<Changes<M>> {
    write_changes_to(path, path, edit, before_rename)
}

/// [`write_changes`], renaming the result to `dest` and leaving the file at `path` as it was.
pub(crate) fn write_changes_to<M: Serialize + DeserializeOwned>(
    path: &Path,
    dest: &Path,
    mut edit: impl FnMut(&M, &str) -> (M, String),
    mut before_rename: impl FnMut(),
) -> Result<Changes<M>> {
    for _ in 0..OWNED_WRITE_ATTEMPTS {
        let mtime = std::fs::metadata(path)?.modified()?;
        let text = std::fs::read_to_string(path)?;
        let parts = split(&text)?;
        let old_meta: M = serde_yaml::from_str(parts.frontmatter)?;
        let (meta, body) = edit(&old_meta, parts.body);

        let old_fields = to_mapping(&old_meta)?;
        let mut frontmatter = parts.frontmatter.to_owned();
        let mut changed = Vec::new();
        for (key, value) in to_mapping(&meta)? {
            if old_fields.get(&key) != Some(&value) {
                let key = key.as_str().expect("frontmatter keys are strings");
                set_field(&mut frontmatter, key, &value)?;
                changed.push(key.to_owned());
            }
        }
        if body != parts.body {
            changed.push("body".to_owned());
        }
        if changed.is_empty() {
            return Ok(Changes {
                meta,
                body,
                changed,
            });
        }

        let close_line = &text[parts.close..text.len() - parts.body.len()];
        let new_text = format!("{}{frontmatter}{close_line}{body}", parts.head);
        let staged = stage(dest, &new_text)?;
        before_rename();
        if std::fs::metadata(path)?.modified()? != mtime {
            continue;
        }
        staged.persist(dest).map_err(|e| e.error)?;
        return Ok(Changes {
            meta,
            body,
            changed,
        });
    }
    Err(Error::Contended)
}

fn to_mapping<M: Serialize>(meta: &M) -> Result<serde_yaml::Mapping> {
    match serde_yaml::to_value(meta)? {
        serde_yaml::Value::Mapping(fields) => Ok(fields),
        _ => unreachable!("frontmatter serializes to a mapping"),
    }
}

/// Writes a whole frontmatter-and-body file, replacing any file at `path`.
pub(crate) fn write_file<M: Serialize>(path: &Path, meta: &M, body: &str) -> Result<()> {
    replace_file(path, &render_file(meta, body)?)
}

pub(crate) fn render_file<M: Serialize>(meta: &M, body: &str) -> Result<String> {
    Ok(format!("---\n{}---\n{body}", serde_yaml::to_string(meta)?))
}

/// Splits a frontmatter-and-body file and parses its frontmatter.
pub(crate) fn parse_file<M: DeserializeOwned>(text: &str) -> Result<(M, String)> {
    let parts = split(text)?;
    Ok((
        serde_yaml::from_str(parts.frontmatter)?,
        parts.body.to_owned(),
    ))
}

fn splice_owned(text: &str, owned: &Owned) -> Result<String> {
    let parts = split(text)?;
    let mut frontmatter = parts.frontmatter.to_owned();
    set_field(&mut frontmatter, "anchor", &owned.anchor)?;
    set_field(&mut frontmatter, "status", &owned.status)?;
    set_field(&mut frontmatter, "replies", &owned.replies)?;
    Ok(format!(
        "{}{frontmatter}{}",
        parts.head,
        &text[parts.close..]
    ))
}

struct Parts<'a> {
    /// The opening `---` line.
    head: &'a str,
    /// The YAML between the delimiters, ending in a newline unless empty.
    frontmatter: &'a str,
    /// Byte offset of the closing `---` line.
    close: usize,
    body: &'a str,
}

fn split(text: &str) -> Result<Parts<'_>> {
    let rest = text.strip_prefix("---\n").ok_or(Error::NoFrontmatter)?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line == "---\n" || line == "---" {
            return Ok(Parts {
                head: &text[..4],
                frontmatter: &rest[..offset],
                close: 4 + offset,
                body: &rest[offset + line.len()..],
            });
        }
        offset += line.len();
    }
    Err(Error::NoFrontmatter)
}

/// Replaces the top-level `key` in `frontmatter` with `value`, or appends it if absent. Only the
/// lines of that key change; comments and blank lines after it stay with what follows.
fn set_field<T: Serialize>(frontmatter: &mut String, key: &str, value: &T) -> Result<()> {
    let mut field = serde_yaml::Mapping::new();
    field.insert(key.into(), serde_yaml::to_value(value)?);
    let rendered = serde_yaml::to_string(&field)?;

    let mut span: Option<(usize, usize)> = None;
    let mut offset = 0;
    for line in frontmatter.split_inclusive('\n') {
        let end = offset + line.len();
        match (top_level_key(line), &mut span) {
            (Some(k), None) if k == key => span = Some((offset, end)),
            (Some(_), Some(_)) => break,
            (None, Some((_, span_end))) if !is_trivia(line) => *span_end = end,
            _ => {}
        }
        offset = end;
    }

    match span {
        Some((start, end)) => frontmatter.replace_range(start..end, &rendered),
        None => frontmatter.push_str(&rendered),
    }
    Ok(())
}

/// The key of a line that opens a top-level mapping entry, such as `status: open`.
fn top_level_key(line: &str) -> Option<&str> {
    if line.starts_with(|c: char| c.is_whitespace() || c == '#' || c == '-') {
        return None;
    }
    line.split_once(':').map(|(key, _)| key.trim())
}

/// A blank line or a comment at column 0, which belongs to whatever comes next.
fn is_trivia(line: &str) -> bool {
    line.trim().is_empty() || line.starts_with('#')
}

/// Writes to a temp file beside `path` and renames it into place, so a reader never sees a
/// partial note.
pub(crate) fn replace_file(path: &Path, contents: &str) -> Result<()> {
    stage(path, contents)?.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Writes `contents` to a synced temp file beside `path`, ready to be renamed over it.
fn stage(path: &Path, contents: &str) -> Result<tempfile::NamedTempFile> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(contents.as_bytes())?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"---
id: 01JCXA7Q3M2V9KX4T8E6RZ0B1N
kind: review
created: 2026-11-14T10:02:00Z
repo: { remote: git@example.com:acme/shop.git, worktree: /src/shop-feat, branch: feat }
anchor:
  type: range            # range | file | message
  path: lib/cart.rb
  start: 39
  end: 40
  rev: 4f2a9c1e07d3b5a8f6e2c1d0b9a87654321fedcb
  subject: Apply discounts before tax
  state: ok              # ok | drifted | orphaned
  snippet: |
    items.sum(&:price).
    then { |total| total - discount }
status: open             # open | addressed
replies:
  - { author: claude, at: 2026-11-14T10:20:00Z, body: "Staged a fixup on 4f2a…" }
---
This drops the discount when the cart is empty.
"#;

    fn example() -> Note {
        Note::parse(EXAMPLE).unwrap()
    }

    #[test]
    fn note_parses_every_field_of_the_example() {
        let note = example();
        assert_eq!(note.meta.id, "01JCXA7Q3M2V9KX4T8E6RZ0B1N");
        assert_eq!(note.meta.kind, "review");
        assert_eq!(note.meta.created, "2026-11-14T10:02:00Z");
        assert_eq!(
            note.meta.repo,
            Repo {
                remote: "git@example.com:acme/shop.git".into(),
                worktree: "/src/shop-feat".into(),
                branch: "feat".into(),
            }
        );
        assert_eq!(
            note.meta.anchor,
            Anchor::Range {
                path: "lib/cart.rb".into(),
                start: 39,
                end: 40,
                rev: Some("4f2a9c1e07d3b5a8f6e2c1d0b9a87654321fedcb".into()),
                subject: Some("Apply discounts before tax".into()),
                state: AnchorState::Ok,
                snippet: "items.sum(&:price).\nthen { |total| total - discount }\n".into(),
            }
        );
        assert_eq!(note.meta.status, Status::Open);
        assert_eq!(
            note.meta.replies,
            vec![Reply {
                author: "claude".into(),
                at: "2026-11-14T10:20:00Z".into(),
                body: "Staged a fixup on 4f2a…".into(),
            }]
        );
        assert_eq!(
            note.body,
            "This drops the discount when the cart is empty.\n"
        );
    }

    #[test]
    fn note_survives_a_round_trip_through_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        let note = example();

        write(&path, &note).unwrap();

        assert_eq!(Note::read(&path).unwrap(), note);
    }

    #[test]
    fn note_round_trips_every_anchor_type_and_state() {
        let anchors = [
            Anchor::Range {
                path: "lib/cart.rb".into(),
                start: 1,
                end: 1,
                rev: None,
                subject: None,
                state: AnchorState::Drifted,
                snippet: "total = 0\n".into(),
            },
            Anchor::File {
                path: "lib/cart.rb".into(),
                rev: "4f2a9c1".into(),
                subject: Some("Apply discounts before tax".into()),
                state: AnchorState::Orphaned,
            },
            Anchor::Message {
                rev: "4f2a9c1".into(),
                subject: Some("Apply discounts before tax".into()),
                state: AnchorState::Ok,
                snippet: "before tax".into(),
            },
        ];
        for anchor in anchors {
            let mut note = example();
            note.meta.anchor = anchor;
            note.meta.status = Status::Addressed;
            note.meta.replies.clear();

            assert_eq!(Note::parse(&note.render().unwrap()).unwrap(), note);
        }
    }

    #[test]
    fn note_status_write_keeps_an_edited_body_and_the_other_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        let edited_body = "This drops the discount when the cart is empty.\n\n\
                           ---\n\nAlso: `status: open` here is prose, not a field.  \n";
        let on_disk = EXAMPLE.replace(
            "This drops the discount when the cart is empty.\n",
            edited_body,
        );
        std::fs::write(&path, &on_disk).unwrap();

        let mut owned = example().owned();
        owned.status = Status::Addressed;
        owned.replies.push(Reply {
            author: "claude".into(),
            at: "2026-11-14T10:30:00Z".into(),
            body: "Fixed: the empty cart now keeps its discount.".into(),
        });
        let written = write_owned(&path, &owned).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let (before_owned, _) = on_disk.split_once("anchor:").unwrap();
        assert!(
            text.starts_with(before_owned),
            "fields before anchor changed:\n{text}"
        );
        assert!(
            text.ends_with(&format!("\n---\n{edited_body}")),
            "body changed:\n{text}"
        );
        let reread = Note::read(&path).unwrap();
        assert_eq!(reread, written);
        assert_eq!(reread.owned(), owned);
        assert_eq!(reread.body, edited_body);
    }

    #[test]
    fn note_owned_write_keeps_fields_after_the_owned_ones_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        let on_disk = "---\nstatus: open\nid: x\nkind: review\n# a comment nvim left\n\
                       created: 2026-11-14T10:02:00Z\n\
                       repo: {remote: r, worktree: /w, branch: b}\n\
                       anchor: {type: message, rev: abc, state: ok, snippet: hi}\n\
                       trailing:   'kept verbatim'\n---\nbody\n";
        std::fs::write(&path, on_disk).unwrap();

        let mut owned = Note::read(&path).unwrap().owned();
        owned.status = Status::Addressed;
        write_owned(&path, &owned).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        for line in [
            "id: x\nkind: review\n# a comment nvim left\ncreated: 2026-11-14T10:02:00Z\n",
            "repo: {remote: r, worktree: /w, branch: b}\n",
            "trailing:   'kept verbatim'\n",
        ] {
            assert!(text.contains(line), "lost {line:?} in:\n{text}");
        }
        assert_eq!(Note::read(&path).unwrap().meta.status, Status::Addressed);
    }

    #[test]
    fn note_owned_write_adds_replies_when_the_file_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        let (head, _) = EXAMPLE.split_once("replies:").unwrap();
        std::fs::write(&path, format!("{head}---\nbody\n")).unwrap();

        let mut owned = Note::read(&path).unwrap().owned();
        assert!(owned.replies.is_empty());
        owned.replies.push(Reply {
            author: "claude".into(),
            at: "t".into(),
            body: "b".into(),
        });
        write_owned(&path, &owned).unwrap();

        assert_eq!(Note::read(&path).unwrap().owned(), owned);
    }

    #[test]
    fn note_writes_leave_no_temp_files_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        write(&path, &example()).unwrap();
        write_owned(&path, &example().owned()).unwrap();

        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["note.md"]);
    }

    /// Gives `path` a later mtime than any write so far, as a racing save on a coarse clock would.
    fn touch_later(path: &Path, seconds: u64) {
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(seconds);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    #[test]
    fn note_owned_write_redoes_its_splice_when_a_save_lands_before_the_rename() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        std::fs::write(&path, EXAMPLE).unwrap();
        let saved = EXAMPLE.replace("cart is empty.", "cart is empty, saved mid-write.");
        let mut saves = 0;

        let mut owned = example().owned();
        owned.status = Status::Addressed;
        let written = write_owned_racing(&path, &owned, || {
            if saves == 0 {
                std::fs::write(&path, &saved).unwrap();
                touch_later(&path, 5);
            }
            saves += 1;
        })
        .unwrap();

        assert_eq!(saves, 2);
        let reread = Note::read(&path).unwrap();
        assert_eq!(reread, written);
        assert_eq!(reread.meta.status, Status::Addressed);
        assert!(reread.body.contains("saved mid-write"), "{}", reread.body);
    }

    #[test]
    fn note_owned_write_gives_up_when_every_attempt_loses_the_race() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("note.md");
        std::fs::write(&path, EXAMPLE).unwrap();
        let mut saves = 0;

        let mut owned = example().owned();
        owned.status = Status::Addressed;
        let result = write_owned_racing(&path, &owned, || {
            saves += 1;
            touch_later(&path, saves as u64);
        });

        assert!(matches!(result, Err(Error::Contended)), "{result:?}");
        assert_eq!(saves, OWNED_WRITE_ATTEMPTS);
        assert_eq!(Note::read(&path).unwrap().meta.status, Status::Open);
    }

    #[test]
    fn note_without_frontmatter_is_an_error() {
        assert!(matches!(
            Note::parse("just a body\n"),
            Err(Error::NoFrontmatter)
        ));
        assert!(matches!(
            Note::parse("---\nid: x\n"),
            Err(Error::NoFrontmatter)
        ));
    }
}
