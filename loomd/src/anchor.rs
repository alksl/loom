//! Anchor refresh: find where a note's anchor points now, reading the worktree and its git history
//! but never the vault.
//!
//! The snippet is authoritative and the line range is a hint. A pinned `rev` that has left the
//! branch is re-pinned to the newest commit among the last [`SUBJECT_SEARCH_DEPTH`] on `HEAD` with
//! the same subject. Snippets match whole lines, ignoring trailing whitespace on each line.

use std::path::Path;

use crate::note::{Anchor, AnchorState};

/// How many commits back from `HEAD` the subject search looks.
pub const SUBJECT_SEARCH_DEPTH: usize = 1000;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("git: {0}")]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Returns `anchor` as it stands in `worktree` now. Only `state`, `rev`, `start` and `end` change.
pub fn refresh(anchor: &Anchor, worktree: &Path) -> Result<Anchor> {
    let mut git = Git {
        worktree,
        repo: None,
    };
    let mut anchor = anchor.clone();
    match &mut anchor {
        Anchor::Range {
            path,
            start,
            end,
            rev: None,
            state,
            snippet,
            ..
        } => {
            let text = match std::fs::read(worktree.join(&*path)) {
                Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.into()),
            };
            *state = relocate(text.as_deref(), snippet, start, end);
        }
        Anchor::Range {
            path,
            start,
            end,
            rev: Some(rev),
            subject,
            state,
            snippet,
        } => {
            *state = match git.repin(rev, subject.as_deref())? {
                None => AnchorState::Orphaned,
                Some(commit) => {
                    let text = git.show_file(&commit, path)?;
                    *rev = commit;
                    relocate(text.as_deref(), snippet, start, end)
                }
            };
        }
        Anchor::File {
            rev,
            subject,
            state,
            ..
        } => {
            *state = match git.repin(rev, subject.as_deref())? {
                None => AnchorState::Orphaned,
                Some(commit) => {
                    *rev = commit;
                    AnchorState::Ok
                }
            };
        }
        Anchor::Message {
            rev,
            subject,
            state,
            snippet,
        } => {
            *state = match git.repin(rev, subject.as_deref())? {
                None => AnchorState::Orphaned,
                Some(commit) => {
                    let found = normalize(&git.message(&commit)?).contains(&normalize(snippet));
                    *rev = commit;
                    if found {
                        AnchorState::Ok
                    } else {
                        AnchorState::Drifted
                    }
                }
            };
        }
    }
    Ok(anchor)
}

/// The contents of `path` at commit `rev` in `worktree`'s repo, or `None` if no file is there.
pub fn show_file(worktree: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    Git {
        worktree,
        repo: None,
    }
    .show_file(rev, path)
}

/// The message of commit `rev` in `worktree`'s repo.
pub fn message(worktree: &Path, rev: &str) -> Result<String> {
    Git {
        worktree,
        repo: None,
    }
    .message(rev)
}

/// Lines `start..=end` (1-based) of `text`, each with its newline, or `None` if `text` is shorter.
pub fn lines(text: &str, start: u32, end: u32) -> Option<String> {
    let count = (end.checked_sub(start)? + 1) as usize;
    let lines: Vec<&str> = text
        .split_inclusive('\n')
        .skip(start.checked_sub(1)? as usize)
        .take(count)
        .collect();
    (lines.len() == count).then(|| lines.concat())
}

/// Moves `start..=end` (1-based) to the single place `snippet` occurs in `text`. Leaves them alone
/// and returns `Drifted` when the text is missing or the snippet occurs zero or several times.
pub(crate) fn relocate(
    text: Option<&str>,
    snippet: &str,
    start: &mut u32,
    end: &mut u32,
) -> AnchorState {
    let Some(text) = text else {
        return AnchorState::Drifted;
    };
    let needle: Vec<&str> = snippet.lines().map(str::trim_end).collect();
    let haystack: Vec<&str> = text.lines().map(str::trim_end).collect();
    if needle.is_empty() {
        return AnchorState::Drifted;
    }
    let mut matches = haystack
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle.as_slice())
        .map(|(i, _)| i);
    match (matches.next(), matches.next()) {
        (Some(i), None) => {
            *start = i as u32 + 1;
            *end = (i + needle.len()) as u32;
            AnchorState::Ok
        }
        _ => AnchorState::Drifted,
    }
}

/// Trims trailing whitespace from every line, so that matching ignores it.
fn normalize(text: &str) -> String {
    text.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The repo behind a worktree, opened only when an anchor has a `rev` to look up.
struct Git<'a> {
    worktree: &'a Path,
    repo: Option<gix::Repository>,
}

impl Git<'_> {
    fn repo(&mut self) -> Result<&gix::Repository> {
        if self.repo.is_none() {
            self.repo = Some(gix::open(self.worktree)?);
        }
        Ok(self.repo.as_ref().expect("opened above"))
    }

    /// The commit `rev` should be pinned to: `rev` itself, unchanged, while it is an ancestor of
    /// `HEAD`, otherwise the newest recent commit on `HEAD` whose subject is `subject`.
    fn repin(&mut self, rev: &str, subject: Option<&str>) -> Result<Option<String>> {
        let repo = self.repo()?;
        let head = repo.head_id()?.detach();
        let on_branch = match repo.rev_parse_single(format!("{rev}^{{commit}}").as_str()) {
            Ok(commit) => repo.merge_base(commit, head)? == Some(commit),
            Err(_) => false,
        };
        if on_branch {
            return Ok(Some(rev.to_owned()));
        }
        let Some(subject) = subject else {
            return Ok(None);
        };
        for info in repo.rev_walk([head]).all()?.take(SUBJECT_SEARCH_DEPTH) {
            let commit = info?.object()?;
            if commit.message()?.summary().as_ref() == subject.as_bytes() {
                return Ok(Some(commit.id.to_string()));
            }
        }
        Ok(None)
    }

    /// The contents of `path` at `rev`, or `None` if no file is there.
    fn show_file(&mut self, rev: &str, path: &str) -> Result<Option<String>> {
        let tree = self.commit(rev)?.tree()?;
        let Some(entry) = tree.lookup_entry_by_path(path)? else {
            return Ok(None);
        };
        if !entry.mode().is_blob() {
            return Ok(None);
        }
        Ok(Some(
            String::from_utf8_lossy(&entry.object()?.data).into_owned(),
        ))
    }

    fn message(&mut self, rev: &str) -> Result<String> {
        Ok(self.commit(rev)?.message_raw()?.to_string())
    }

    fn commit(&mut self, rev: &str) -> Result<gix::Commit<'_>> {
        let repo = self.repo()?;
        let id = repo.rev_parse_single(format!("{rev}^{{commit}}").as_str())?;
        Ok(repo.find_commit(id)?)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;

    use super::*;
    use crate::note::AnchorState;

    /// A git repo in a temp directory, isolated from the user's git config.
    struct Repo {
        dir: tempfile::TempDir,
    }

    impl Repo {
        fn new() -> Repo {
            let repo = Repo {
                dir: tempfile::tempdir().unwrap(),
            };
            repo.git(&["init", "-q", "-b", "main"]);
            repo
        }

        fn path(&self) -> PathBuf {
            self.dir.path().to_owned()
        }

        fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git")
                .arg("-C")
                .arg(self.dir.path())
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        }

        fn write(&self, path: &str, contents: &str) {
            let path = self.dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }

        /// Writes `path`, commits everything with `message`, and returns the new SHA.
        fn commit(&self, path: &str, contents: &str, message: &str) -> String {
            self.write(path, contents);
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", message]);
            self.git(&["rev-parse", "HEAD"])
        }
    }

    const CART: &str = "class Cart\n  def total\n    items.sum(&:price).\n    \
                        then { |total| total - discount }\n  end\nend\n";
    const SNIPPET: &str = "    items.sum(&:price).\n    then { |total| total - discount }\n";
    const SUBJECT: &str = "Apply discounts before tax";

    fn range(rev: Option<&str>, start: u32, end: u32) -> Anchor {
        Anchor::Range {
            path: "lib/cart.rb".into(),
            start,
            end,
            rev: rev.map(Into::into),
            subject: rev.map(|_| SUBJECT.into()),
            state: AnchorState::Ok,
            snippet: SNIPPET.into(),
        }
    }

    fn file(rev: &str, subject: &str) -> Anchor {
        Anchor::File {
            path: "lib/cart.rb".into(),
            rev: rev.into(),
            subject: Some(subject.into()),
            state: AnchorState::Ok,
        }
    }

    fn message(rev: &str, snippet: &str) -> Anchor {
        Anchor::Message {
            rev: rev.into(),
            subject: Some(SUBJECT.into()),
            state: AnchorState::Ok,
            snippet: snippet.into(),
        }
    }

    fn with_state(anchor: Anchor, new: AnchorState) -> Anchor {
        let mut anchor = anchor;
        match &mut anchor {
            Anchor::Range { state, .. }
            | Anchor::File { state, .. }
            | Anchor::Message { state, .. } => *state = new,
        }
        anchor
    }

    /// `main` gains a commit that inserts two lines above the snippet, and `feat`, which added the
    /// snippet in a commit titled [`SUBJECT`], is rebased onto it. Returns the repo, the SHA the
    /// rebase rewrote away, and the SHA that replaced it.
    fn rebased() -> (Repo, String, String) {
        let repo = Repo::new();
        repo.commit("lib/cart.rb", "class Cart\nend\n", "Add an empty cart");
        repo.git(&["checkout", "-q", "-b", "feat"]);
        let old = repo.commit(
            "lib/cart.rb",
            CART,
            &format!("{SUBJECT}\n\nThe discount comes off the subtotal, not the taxed total."),
        );
        repo.git(&["checkout", "-q", "main"]);
        repo.commit(
            "lib/cart.rb",
            "# frozen_string_literal: true\n\nclass Cart\nend\n",
            "Freeze string literals",
        );
        repo.git(&["checkout", "-q", "feat"]);
        repo.git(&["rebase", "-q", "main"]);
        let new = repo.git(&["rev-parse", "HEAD"]);
        assert_ne!(old, new);
        (repo, old, new)
    }

    #[test]
    fn working_tree_range_follows_its_snippet_when_lines_move() {
        let repo = Repo::new();
        repo.write("lib/cart.rb", &format!("# a header\n\n{CART}"));

        let refreshed = refresh(
            &with_state(range(None, 3, 4), AnchorState::Drifted),
            &repo.path(),
        );

        assert_eq!(refreshed.unwrap(), range(None, 5, 6));
    }

    #[test]
    fn working_tree_range_drifts_when_its_snippet_is_gone() {
        let repo = Repo::new();
        repo.write("lib/cart.rb", &CART.replace("discount", "rebate"));

        let refreshed = refresh(&range(None, 3, 4), &repo.path()).unwrap();

        assert_eq!(
            refreshed,
            with_state(range(None, 3, 4), AnchorState::Drifted)
        );
    }

    #[test]
    fn working_tree_range_drifts_when_its_snippet_matches_twice() {
        let repo = Repo::new();
        repo.write("lib/cart.rb", &format!("{CART}{CART}"));

        let refreshed = refresh(&range(None, 3, 4), &repo.path()).unwrap();

        assert_eq!(
            refreshed,
            with_state(range(None, 3, 4), AnchorState::Drifted)
        );
    }

    #[test]
    fn working_tree_range_drifts_when_its_file_is_missing() {
        let repo = Repo::new();

        let refreshed = refresh(&range(None, 3, 4), &repo.path()).unwrap();

        assert_eq!(
            refreshed,
            with_state(range(None, 3, 4), AnchorState::Drifted)
        );
    }

    #[test]
    fn working_tree_range_ignores_trailing_whitespace_differences() {
        let repo = Repo::new();
        repo.write("lib/cart.rb", &CART.replace(".\n", ".  \r\n"));

        let refreshed = refresh(&range(None, 1, 1), &repo.path()).unwrap();

        assert_eq!(refreshed, range(None, 3, 4));
    }

    #[test]
    fn working_tree_range_does_not_ignore_indentation_differences() {
        let repo = Repo::new();
        repo.write("lib/cart.rb", &CART.replace("    items", "  items"));

        let refreshed = refresh(&range(None, 3, 4), &repo.path()).unwrap();

        assert_eq!(
            refreshed,
            with_state(range(None, 3, 4), AnchorState::Drifted)
        );
    }

    #[test]
    fn pinned_range_reads_the_commit_not_the_working_tree() {
        let repo = Repo::new();
        let rev = repo.commit("lib/cart.rb", CART, SUBJECT);
        repo.commit("README", "later\n", "Add a readme");
        repo.write(
            "lib/cart.rb",
            &format!("# moved in the working tree\n{CART}"),
        );

        let refreshed = refresh(&range(Some(&rev), 9, 9), &repo.path()).unwrap();

        assert_eq!(refreshed, range(Some(&rev), 3, 4));
    }

    #[test]
    fn pinned_range_drifts_when_its_file_is_missing_at_the_commit() {
        let repo = Repo::new();
        let rev = repo.commit("README", "hi\n", SUBJECT);

        let refreshed = refresh(&range(Some(&rev), 3, 4), &repo.path()).unwrap();

        assert_eq!(
            refreshed,
            with_state(range(Some(&rev), 3, 4), AnchorState::Drifted)
        );
    }

    #[test]
    fn pinned_range_repins_by_subject_after_a_rebase_and_relocates() {
        let (repo, old, new) = rebased();

        let refreshed = refresh(&range(Some(&old), 3, 4), &repo.path()).unwrap();

        assert_eq!(refreshed, range(Some(&new), 5, 6));
    }

    #[test]
    fn pinned_range_is_orphaned_when_no_commit_shares_its_subject() {
        let (repo, old, _) = rebased();
        repo.git(&["commit", "-q", "--amend", "-m", "Discount the subtotal"]);
        let anchor = range(Some(&old), 3, 4);

        let refreshed = refresh(&anchor, &repo.path()).unwrap();

        assert_eq!(refreshed, with_state(anchor, AnchorState::Orphaned));
    }

    #[test]
    fn pinned_range_without_a_subject_is_orphaned_off_the_branch() {
        let (repo, old, _) = rebased();
        let mut anchor = range(Some(&old), 3, 4);
        if let Anchor::Range { subject, .. } = &mut anchor {
            *subject = None;
        }

        let refreshed = refresh(&anchor, &repo.path()).unwrap();

        assert_eq!(refreshed, with_state(anchor, AnchorState::Orphaned));
    }

    #[test]
    fn unknown_rev_repins_by_subject() {
        let (repo, _, new) = rebased();
        let gone = "0123456789abcdef0123456789abcdef01234567";

        let refreshed = refresh(&range(Some(gone), 3, 4), &repo.path()).unwrap();

        assert_eq!(refreshed, range(Some(&new), 5, 6));
    }

    #[test]
    fn subject_match_prefers_the_newest_commit() {
        let (repo, old, _) = rebased();
        repo.commit("lib/cart.rb", &format!("{CART}\n"), SUBJECT);
        let newest = repo.git(&["rev-parse", "HEAD"]);

        let refreshed = refresh(&file(&old, SUBJECT), &repo.path()).unwrap();

        assert_eq!(refreshed, file(&newest, SUBJECT));
    }

    #[test]
    fn file_anchor_stays_pinned_while_its_commit_is_on_the_branch() {
        let repo = Repo::new();
        let rev = repo.commit("lib/cart.rb", CART, SUBJECT);
        repo.commit("lib/cart.rb", "class Cart\nend\n", "Empty the cart");
        let anchor = with_state(file(&rev, SUBJECT), AnchorState::Orphaned);

        let refreshed = refresh(&anchor, &repo.path()).unwrap();

        assert_eq!(refreshed, file(&rev, SUBJECT));
    }

    #[test]
    fn file_anchor_keeps_an_abbreviated_rev_that_is_on_the_branch() {
        let repo = Repo::new();
        let rev = repo.commit("lib/cart.rb", CART, SUBJECT);

        let refreshed = refresh(&file(&rev[..7], SUBJECT), &repo.path()).unwrap();

        assert_eq!(refreshed, file(&rev[..7], SUBJECT));
    }

    #[test]
    fn file_anchor_repins_by_subject_after_a_rebase() {
        let (repo, old, new) = rebased();

        let refreshed = refresh(&file(&old, SUBJECT), &repo.path()).unwrap();

        assert_eq!(refreshed, file(&new, SUBJECT));
    }

    #[test]
    fn file_anchor_is_orphaned_when_no_commit_shares_its_subject() {
        let (repo, old, _) = rebased();
        let anchor = file(&old, "Something nobody committed");

        let refreshed = refresh(&anchor, &repo.path()).unwrap();

        assert_eq!(refreshed, with_state(anchor, AnchorState::Orphaned));
    }

    #[test]
    fn message_anchor_finds_its_snippet_in_the_commit_message() {
        let repo = Repo::new();
        let rev = repo.commit(
            "lib/cart.rb",
            CART,
            &format!("{SUBJECT}\n\nNot the taxed total."),
        );
        let anchor = message(&rev, "Not the taxed");

        let refreshed = refresh(
            &with_state(anchor.clone(), AnchorState::Drifted),
            &repo.path(),
        );

        assert_eq!(refreshed.unwrap(), anchor);
    }

    #[test]
    fn message_anchor_drifts_when_its_snippet_is_not_in_the_message() {
        let repo = Repo::new();
        let rev = repo.commit("lib/cart.rb", CART, SUBJECT);
        let anchor = message(&rev, "taxed total");

        let refreshed = refresh(&anchor, &repo.path()).unwrap();

        assert_eq!(refreshed, with_state(anchor, AnchorState::Drifted));
    }

    #[test]
    fn message_anchor_repins_by_subject_after_a_rebase() {
        let (repo, old, new) = rebased();

        let refreshed = refresh(&message(&old, "not the taxed total"), &repo.path()).unwrap();

        assert_eq!(refreshed, message(&new, "not the taxed total"));
    }

    #[test]
    fn message_anchor_is_orphaned_when_no_commit_shares_its_subject() {
        let (repo, old, _) = rebased();
        repo.git(&["commit", "-q", "--amend", "-m", "Discount the subtotal"]);
        let anchor = message(&old, "not the taxed total");

        let refreshed = refresh(&anchor, &repo.path()).unwrap();

        assert_eq!(refreshed, with_state(anchor, AnchorState::Orphaned));
    }

    #[test]
    fn pinned_anchor_outside_a_git_repo_is_an_error() {
        let dir = tempfile::tempdir().unwrap();

        assert!(matches!(
            refresh(&file("abc1234", SUBJECT), dir.path()),
            Err(Error::Git(_))
        ));
    }
}
