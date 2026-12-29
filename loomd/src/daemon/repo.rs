//! What loomd reads from a worktree's git repo when a note is added.

use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {source}", path.display())]
    Open { path: PathBuf, source: gix::Error },
    #[error("{}: {source}", path.display())]
    Unreadable {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: not a worktree (bare repository)", .0.display())]
    Bare(PathBuf),
    #[error("{0}: give a repo's name or the absolute path of a checkout")]
    Relative(String),
    #[error("{}: it is not in repos.toml, and its default remote gives no name", .0.display())]
    Unnamed(PathBuf),
    #[error("git: {0}")]
    Git(#[from] gix::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// The top of the worktree, canonicalized.
    pub worktree: PathBuf,
    /// The fetch URL of the default remote, or empty when there is none.
    pub remote: String,
    /// The checked-out branch, or `HEAD` when detached.
    pub branch: String,
    /// The vault directory under `notes/` for this repo.
    pub slug: String,
    /// The repo's name from the remote, or `None` when there is no remote.
    pub repo: Option<String>,
    /// Whether this is the repository's main worktree rather than a linked one.
    pub main: bool,
}

/// A worktree and the git directory that all worktrees of its repo share, canonicalized.
pub struct Placed {
    pub info: Info,
    pub common_dir: PathBuf,
}

/// Reads the repo containing `path`, which may be any directory inside a worktree.
pub fn info(path: &Path) -> Result<Info> {
    Ok(placed(path)?.info)
}

/// As [`info`], with where the repo is.
pub fn placed(path: &Path) -> Result<Placed> {
    // Resolved first: discovery walks up the path as written, past `..` and missing directories.
    let resolved = path.canonicalize().map_err(|source| Error::Unreadable {
        path: path.to_owned(),
        source,
    })?;
    let repo = gix::discover(resolved).map_err(|e| Error::Open {
        path: path.to_owned(),
        source: e.into(),
    })?;
    let worktree = repo.workdir().ok_or_else(|| Error::Bare(path.to_owned()))?;
    let worktree = worktree
        .canonicalize()
        .unwrap_or_else(|_| worktree.to_owned());
    let remote = fetch_url(&repo)?;
    let branch = match repo.head_name()? {
        Some(name) => name.shorten().to_string(),
        None => "HEAD".to_owned(),
    };
    let common_dir = common_dir(&repo);
    let slug = slug(&remote, &common_dir);
    let main = repo.worktree().is_some_and(|w| w.is_main());
    let info = Info {
        worktree,
        repo: owner_name(&remote),
        remote,
        branch,
        slug,
        main,
    };
    Ok(Placed { info, common_dir })
}

/// The shared git directory of the repo whose checkout is `path`, as [`Placed`] has it, and the
/// name its default remote gives.
pub fn listed(path: &Path) -> Result<(PathBuf, Option<String>)> {
    let repo = gix::open(path).map_err(|e| Error::Open {
        path: path.to_owned(),
        source: e,
    })?;
    let remote = fetch_url(&repo).unwrap_or_default();
    Ok((common_dir(&repo), owner_name(&remote)))
}

/// The fetch URL of the default remote, or empty when there is none.
fn fetch_url(repo: &gix::Repository) -> Result<String> {
    let Some(remote) = repo.find_default_remote(gix::remote::Direction::Fetch) else {
        return Ok(String::new());
    };
    let remote = remote?;
    let url = remote.url(gix::remote::Direction::Fetch);
    Ok(url
        .map(|url| url.to_bstring().to_string())
        .unwrap_or_default())
}

fn common_dir(repo: &gix::Repository) -> PathBuf {
    let dir = repo.common_dir();
    dir.canonicalize().unwrap_or_else(|_| dir.to_owned())
}

/// Whether a repo is given as a path rather than by name. A relative path counts only
/// when it starts with a dot, since `a/b` is also a name.
pub fn is_path(given: &str) -> bool {
    Path::new(given).is_absolute()
        || matches!(given, "." | "..")
        || given.starts_with("./")
        || given.starts_with("../")
}

/// Every worktree of the repo whose main checkout is `path`, canonicalized: the main one first,
/// then the linked ones by path.
pub fn worktrees(path: &Path) -> Result<Vec<PathBuf>> {
    let repo = gix::open(path).map_err(|e| Error::Open {
        path: path.to_owned(),
        source: e,
    })?;
    let canonical = |p: PathBuf| p.canonicalize().unwrap_or(p);
    let mut linked = repo
        .worktrees()?
        .iter()
        .map(|proxy| Ok(canonical(proxy.base()?)))
        .collect::<Result<Vec<_>>>()?;
    linked.sort();
    let main = repo.workdir().map(|w| canonical(w.to_owned()));
    Ok(main.into_iter().chain(linked).collect())
}

/// The full SHA of commit `rev` in the repo containing `worktree`.
pub fn resolve(worktree: &Path, rev: &str) -> Result<String> {
    let repo = gix::open(worktree).map_err(|e| Error::Open {
        path: worktree.to_owned(),
        source: e.into(),
    })?;
    Ok(repo
        .rev_parse_single(format!("{rev}^{{commit}}").as_str())?
        .to_string())
}

/// The subject line of commit `rev` in the repo containing `worktree`.
pub fn subject(worktree: &Path, rev: &str) -> Result<String> {
    let repo = gix::open(worktree).map_err(|e| Error::Open {
        path: worktree.to_owned(),
        source: e.into(),
    })?;
    let id = repo.rev_parse_single(format!("{rev}^{{commit}}").as_str())?;
    let commit = repo.find_commit(id)?;
    Ok(commit.message()?.summary().to_string())
}

/// A directory name for a repo: the last two path segments of its remote URL, joined by `-`, or
/// `local-<dir>` after the main worktree's directory when it has no remote. Every worktree of a
/// repo shares it.
pub fn slug(remote: &str, common_dir: &Path) -> String {
    let name = match segments(remote)[..] {
        [] => {
            let main = common_dir.parent().and_then(Path::file_name);
            let main = main.map(|n| n.to_string_lossy()).unwrap_or_default();
            format!("local-{main}")
        }
        [only] => only.to_owned(),
        [.., owner, repo] => format!("{owner}-{repo}"),
    };
    name.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '_',
        })
        .collect()
}

/// A repo's name from a remote URL in ssh, scp or https form, with or without `.git`: its last two
/// path segments. A remote such as `../shop` gives none, since that would read as a path.
pub fn owner_name(remote: &str) -> Option<String> {
    let name = match segments(remote)[..] {
        [.., owner, name] => format!("{owner}/{name}"),
        _ => return None,
    };
    (!is_path(&name)).then_some(name)
}

fn segments(remote: &str) -> Vec<&str> {
    remote
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .split(['/', ':'])
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::process::Command;

    use super::*;

    /// Runs git in `dir`, isolated from the user's git config, and returns trimmed stdout.
    pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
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

    fn repo(name: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        git(&path, &["init", "-q", "-b", "main"]);
        std::fs::create_dir(path.join("lib")).unwrap();
        std::fs::write(path.join("lib/cart.rb"), "class Cart\nend\n").unwrap();
        git(&path, &["add", "-A"]);
        git(
            &path,
            &["commit", "-q", "-m", "Add the cart\n\nWith a body."],
        );
        (dir, path.canonicalize().unwrap())
    }

    #[test]
    fn slug_takes_owner_and_name_from_scp_and_url_remotes() {
        let none = Path::new("/src/x/.git");
        assert_eq!(slug("git@example.com:acme/shop.git", none), "acme-shop");
        assert_eq!(slug("https://example.com/acme/shop", none), "acme-shop");
        assert_eq!(
            slug("ssh://git@example.com/acme/shop.git/", none),
            "acme-shop"
        );
        assert_eq!(slug("https://example.com/a/b/c/shop.git", none), "c-shop");
        assert_eq!(slug("/srv/git/shop.git", none), "git-shop");
    }

    #[test]
    fn owner_name_reads_ssh_and_https_remotes_with_or_without_git() {
        for remote in [
            "git@example.com:acme/shop.git",
            "git@example.com:acme/shop",
            "ssh://git@example.com/acme/shop.git/",
            "https://example.com/acme/shop.git",
            "https://example.com/acme/shop",
        ] {
            assert_eq!(owner_name(remote).as_deref(), Some("acme/shop"), "{remote}");
        }
        assert_eq!(owner_name(""), None);
        assert_eq!(owner_name("shop"), None);
    }

    #[test]
    fn owner_name_of_a_relative_remote_is_never_a_path() {
        assert_eq!(owner_name("../shop"), None);
        assert_eq!(owner_name("./shop.git"), None);
        assert_eq!(owner_name("../acme/shop").as_deref(), Some("acme/shop"));
    }

    #[test]
    fn slug_keeps_only_safe_characters() {
        let none = Path::new("/src/x/.git");
        assert_eq!(slug("git@example.com:Ac me/sh@p.git", none), "Ac_me-sh_p");
    }

    #[test]
    fn slug_without_a_remote_names_the_main_worktree() {
        assert_eq!(slug("", Path::new("/src/shop/.git")), "local-shop");
    }

    #[test]
    fn info_reads_remote_branch_and_top_of_the_worktree() {
        let (_dir, path) = repo("shop");
        git(
            &path,
            &["remote", "add", "origin", "git@example.com:acme/shop.git"],
        );
        git(&path, &["switch", "-q", "-c", "feat"]);

        assert_eq!(
            info(&path.join("lib")).unwrap(),
            Info {
                worktree: path.clone(),
                remote: "git@example.com:acme/shop.git".into(),
                branch: "feat".into(),
                slug: "acme-shop".into(),
                repo: Some("acme/shop".into()),
                main: true,
            }
        );
    }

    #[test]
    fn info_without_a_remote_shares_a_slug_across_worktrees() {
        let (dir, path) = repo("shop");
        let linked = dir.path().join("shop-feat");
        git(
            &path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat",
                linked.to_str().unwrap(),
            ],
        );

        let main = info(&path).unwrap();
        let feat = info(&linked).unwrap();

        assert_eq!(main.remote, "");
        assert_eq!(main.slug, "local-shop");
        assert_eq!(feat.slug, "local-shop");
        assert_eq!(feat.branch, "feat");
        assert_eq!(feat.worktree, linked.canonicalize().unwrap());
        assert!(!feat.main);
    }

    #[test]
    fn info_of_a_directory_outside_git_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(info(dir.path()), Err(Error::Open { .. })));
    }

    #[test]
    fn info_resolves_dots_before_it_looks_for_the_repo() {
        let (dir, path) = repo("shop");

        let within = info(&path.join("lib/..")).unwrap();
        let above = info(&path.join(".."));

        assert_eq!(within.worktree, path);
        assert!(above.is_err(), "{above:?} for {}", dir.path().display());
    }

    #[test]
    fn info_of_a_missing_directory_is_an_error_even_inside_a_repo() {
        let (_dir, path) = repo("shop");

        assert!(info(&path.join("lib/gone")).is_err());
    }

    #[test]
    fn subject_is_the_first_line_of_the_commit_message() {
        let (_dir, path) = repo("shop");
        let head = git(&path, &["rev-parse", "HEAD"]);
        assert_eq!(subject(&path, &head).unwrap(), "Add the cart");
        assert_eq!(subject(&path, &head[..7]).unwrap(), "Add the cart");
        assert!(subject(&path, "0000000000000000000000000000000000000000").is_err());
    }
}
