use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use loomd::client::Client;
use loomd::daemon::repo;
use loomd::note::Note;
use loomd::paths;
use loomd::plan::Plan;
use loomd::task::Task;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Parser)]
#[command(about = "The loom CLI")]
struct Cli {
    /// loomd's socket [default: $LOOM_SOCKET, or $XDG_RUNTIME_DIR/loom/loomd.sock]
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    /// Print loomd's result as JSON
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Work with notes
    #[command(subcommand)]
    Note(NoteCommand),
    /// Work with tasks
    #[command(subcommand)]
    Task(TaskCommand),
    /// Work with plans
    #[command(subcommand)]
    Plan(PlanCommand),
    /// Rebuild loomd's index from the note files
    Reindex,
    /// Serve MCP on stdio for a Claude session, bridging to loomd
    Mcp,
    /// Print shell code that sets loom's environment and completions: eval "$(loom init)"
    Init {
        /// zsh, bash or fish [default: from $SHELL]
        shell: Option<String>,
    },
}

#[derive(Subcommand)]
enum NoteCommand {
    /// Add a note on lines of a file in this worktree
    Add {
        /// `<path>:<start>-<end>` or `<path>:<line>`, the path relative to the current directory
        location: String,
        /// Pin the anchor to this commit, reading the lines from it
        #[arg(long)]
        rev: Option<String>,
        /// The note's body
        #[arg(short = 'm', long = "message")]
        body: String,
    },
    /// List the notes in this worktree, one per line
    List {
        /// List the notes in every worktree
        #[arg(long)]
        all: bool,
        /// Only notes on this repo-relative path
        #[arg(long)]
        path: Option<String>,
        #[arg(long)]
        status: Option<StatusArg>,
    },
    /// Print a note
    Show { id: String },
    /// Delete a note's file
    Rm { id: String },
    /// Relocate every anchor in this worktree and print the notes that moved
    Refresh,
    /// Print how loom parses note files, as JSON
    Inspect {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum TaskCommand {
    /// Print how loom parses task files, as JSON
    Inspect {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PlanCommand {
    /// Print how loom parses plan files, as JSON
    Inspect {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum StatusArg {
    Open,
    Addressed,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Note(NoteCommand::Inspect { paths }) => return inspect(&paths, Note::read),
        Command::Task(TaskCommand::Inspect { paths }) => return inspect(&paths, Task::read),
        Command::Plan(PlanCommand::Inspect { paths }) => return inspect(&paths, Plan::read),
        Command::Note(command) => note(cli.socket, cli.json, command),
        Command::Reindex => reindex(cli.socket, cli.json),
        Command::Mcp => loomd::mcp::run(cli.socket).map(|()| ExitCode::SUCCESS),
        Command::Init { shell } => init(cli.socket, shell),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("loom: {e}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn connect(socket: Option<PathBuf>) -> Result<Client> {
    Ok(Client::connect(&paths::socket(socket)?)?)
}

fn note(socket: Option<PathBuf>, json: bool, command: NoteCommand) -> Result<ExitCode> {
    let (method, params) = match command {
        NoteCommand::Add {
            location,
            rev,
            body,
        } => ("note.add", add_params(&location, rev.as_deref(), body)?),
        NoteCommand::List { all, path, status } => {
            let mut params = json!({"path": path, "status": status.map(status_name)});
            if !all {
                params["worktree"] = json!(worktree()?);
            }
            ("note.list", params)
        }
        NoteCommand::Show { id } => ("note.get", json!({"id": id})),
        NoteCommand::Rm { id } => ("note.rm", json!({"id": id})),
        NoteCommand::Refresh => ("note.refresh", json!({"worktree": worktree()?})),
        NoteCommand::Inspect { .. } => unreachable!("handled in main"),
    };
    let result = connect(socket)?.call(method, params)?;
    if json {
        print_json(&result);
        return Ok(ExitCode::SUCCESS);
    }
    let mut out = String::new();
    let mut failed = false;
    match method {
        "note.add" => out = note_line(&result),
        "note.list" => {
            for entry in result.as_array().into_iter().flatten() {
                out += &entry_line(entry);
            }
        }
        "note.get" => out = show(&result),
        "note.refresh" => {
            for note in result["changed"].as_array().into_iter().flatten() {
                out += &note_line(note);
            }
            for failure in result["failed"].as_array().into_iter().flatten() {
                eprintln!("loom: {}: {}", failure["file"], text(&failure["message"]));
                failed = true;
            }
        }
        _ => {}
    }
    print!("{out}");
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn reindex(socket: Option<PathBuf>, json: bool) -> Result<ExitCode> {
    let result = connect(socket)?.call("index.rebuild", json!({}))?;
    if json {
        print_json(&result);
    } else {
        println!(
            "indexed {}, skipped {}",
            result["indexed"], result["skipped"]
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints the `LOOM_SOCKET` and `LOOM_VAULT` exports and `loom`'s completions for `shell`.
/// Each variable keeps the value it already has, since that is where it resolves to.
fn init(socket: Option<PathBuf>, shell: Option<String>) -> Result<ExitCode> {
    let name = match shell {
        Some(shell) => shell,
        None => std::env::var_os("SHELL")
            .map(|path| {
                Path::new(&path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into()
            })
            .ok_or("SHELL is not set; name the shell, as in `loom init zsh`")?,
    };
    let shell = match name.as_str() {
        "zsh" => Shell::Zsh,
        "bash" => Shell::Bash,
        "fish" => Shell::Fish,
        _ => {
            return Err(
                format!("{name}: unsupported shell; loom init knows zsh, bash or fish").into(),
            );
        }
    };

    let mut out = String::new();
    let vars = [
        ("LOOM_SOCKET", paths::socket(socket)),
        ("LOOM_VAULT", paths::vault(None)),
    ];
    for (var, value) in vars {
        match value {
            Ok(value) => out += &export(shell, var, &value.to_string_lossy()),
            Err(e) => eprintln!("loom init: leaving {var} unset: {e}"),
        }
    }
    let mut completions = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "loom", &mut completions);
    let completions = String::from_utf8(completions)?;
    if shell == Shell::Zsh {
        // Through eval there is no fpath file to autoload, so register with compdef directly,
        // which exists only once compinit has run.
        out += &format!("if (( $+functions[compdef] )); then\n{completions}\nfi\n");
    } else {
        out += &completions;
    }
    print!("{out}");
    Ok(ExitCode::SUCCESS)
}

/// The line that exports `var` as `value`, quoted so the shell takes it literally.
fn export(shell: Shell, var: &str, value: &str) -> String {
    if shell == Shell::Fish {
        let quoted = value.replace('\\', "\\\\").replace('\'', "\\'");
        format!("set -gx {var} '{quoted}'\n")
    } else {
        let quoted = value.replace('\'', "'\\''");
        format!("export {var}='{quoted}'\n")
    }
}

/// The `note.add` params for a `range` anchor on `location`, with its snippet read from the
/// working tree, or from `rev` when given.
fn add_params(location: &str, rev: Option<&str>, mut body: String) -> Result<Value> {
    let (path, lines) = location
        .rsplit_once(':')
        .ok_or_else(|| format!("{location}: expected <path>:<start>-<end>"))?;
    let (start, end) = lines.split_once('-').unwrap_or((lines, lines));
    let parse = |n: &str| match n.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!("{location}: line numbers start at 1")),
    };
    let (start, end) = (parse(start)?, parse(end)?);
    if end < start {
        return Err(format!("{location}: the range ends before it starts").into());
    }

    let cwd = std::env::current_dir()?.canonicalize()?;
    let top = repo::info(&cwd)?.worktree;
    let absolute = cwd.join(path);
    let absolute = absolute.canonicalize().unwrap_or(absolute);
    let path = absolute
        .strip_prefix(&top)
        .map_err(|_| format!("{path}: not inside the worktree {}", top.display()))?
        .to_string_lossy()
        .into_owned();
    let (text, rev) = match rev {
        None => (std::fs::read_to_string(&absolute)?, None),
        Some(rev) => {
            let sha = repo::resolve(&top, rev)?;
            let text = loomd::anchor::show_file(&top, &sha, &path)?
                .ok_or_else(|| format!("{path}: no such file at {rev}"))?;
            (text, Some(sha))
        }
    };
    let snippet = loomd::anchor::lines(&text, start, end)
        .ok_or_else(|| format!("{path}: has no lines {start}-{end}"))?;

    if !body.ends_with('\n') {
        body.push('\n');
    }
    let mut anchor =
        json!({"type": "range", "path": path, "start": start, "end": end, "snippet": snippet});
    if let Some(rev) = rev {
        anchor["rev"] = json!(rev);
    }
    Ok(json!({"worktree": top, "anchor": anchor, "body": body}))
}

/// The top of the worktree holding the current directory.
fn worktree() -> Result<PathBuf> {
    Ok(repo::info(&std::env::current_dir()?)?.worktree)
}

fn status_name(status: StatusArg) -> &'static str {
    match status {
        StatusArg::Open => "open",
        StatusArg::Addressed => "addressed",
    }
}

/// `<id>  <status>  <state>  <path>:<start>-<end>`, for an Entry.
fn entry_line(entry: &Value) -> String {
    line(
        entry,
        &entry["state"],
        &entry["path"],
        &entry["start"],
        &entry["end"],
    )
}

/// The same line as [`entry_line`], for a Note.
fn note_line(note: &Value) -> String {
    let anchor = &note["anchor"];
    line(
        note,
        &anchor["state"],
        &anchor["path"],
        &anchor["start"],
        &anchor["end"],
    )
}

fn line(note: &Value, state: &Value, path: &Value, start: &Value, end: &Value) -> String {
    let mut location = match path.as_str() {
        Some(path) => path.to_owned(),
        None => "(commit message)".to_owned(),
    };
    if let (Some(start), Some(end)) = (start.as_u64(), end.as_u64()) {
        location += &format!(":{start}-{end}");
    }
    format!(
        "{}  {:<9}  {:<8}  {location}\n",
        text(&note["id"]),
        text(&note["status"]),
        text(state),
    )
}

/// A note as people read it: its line, the snippet quoted, the body, then the replies.
fn show(note: &Value) -> String {
    let mut out = note_line(note);
    if let Some(rev) = note["anchor"]["rev"].as_str() {
        out += &format!("at {rev} {}\n", text(&note["anchor"]["subject"]));
    }
    if let Some(snippet) = note["anchor"]["snippet"].as_str() {
        for line in snippet.lines() {
            out += &format!("> {line}\n");
        }
    }
    out += &format!("\n{}", text(&note["body"]));
    for reply in note["replies"].as_array().into_iter().flatten() {
        out += &format!(
            "\n{} at {}:\n{}\n",
            text(&reply["author"]),
            text(&reply["at"]),
            text(&reply["body"]).trim_end()
        );
    }
    out
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn print_json(value: &Value) {
    let json = serde_json::to_string_pretty(value).expect("a JSON value serializes");
    let _ = writeln!(std::io::stdout().lock(), "{json}");
}

fn inspect<T: Serialize, E: std::fmt::Display>(
    paths: &[PathBuf],
    read: impl Fn(&Path) -> std::result::Result<T, E>,
) -> ExitCode {
    let mut failed = false;
    let mut stdout = std::io::stdout().lock();
    for path in paths {
        match read(path) {
            Ok(file) => {
                let json = serde_json::to_string_pretty(&file).expect("a file serializes to JSON");
                let _ = writeln!(stdout, "{json}");
            }
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
