use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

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
    /// Work with the named documents of tasks and plans
    #[command(subcommand)]
    Document(DocumentCommand),
    /// Print a directory's repo, worktree, whether it is the main worktree, and branch
    Repo {
        /// Any directory in a checkout, `./list` for one called list [default: the cwd]
        path: Option<PathBuf>,
        #[command(subcommand)]
        command: Option<RepoCommand>,
    },
    /// Print the tasks and plan steps that point at a directory's worktree, whatever their status
    Worktree {
        /// Any directory in the worktree [default: the cwd]
        path: Option<PathBuf>,
        /// Add the archived tasks
        #[arg(long)]
        archived: bool,
    },
    /// Print the sessions holding all the labels given, or any when none are, one per line
    Labels {
        #[arg(value_name = "KEY=VALUE")]
        labels: Vec<String>,
    },
    /// Send messages to sessions by their labels, and look at them
    #[command(subcommand)]
    Message(MessageCommand),
    /// Rebuild loomd's index from the note files
    Reindex,
    /// Serve MCP on stdio for a Claude session, bridging to loomd
    Mcp,
    /// Show the vault's plans, tasks and review notes in a browser, read-only, on this machine
    /// alone
    Web {
        /// The port to listen on; 0 lets the system choose one
        #[arg(long, default_value_t = loomd::web::PORT)]
        port: u16,
    },
    /// Print shell code that sets loom's environment and completions: eval "$(loom init)"
    Init {
        /// zsh, bash or fish [default: from $SHELL]
        shell: Option<String>,
    },
}

#[derive(Subcommand)]
enum RepoCommand {
    /// List the repos in repos.toml, one per line, with their main checkout
    List,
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
    /// Read one task.upsert params object as JSON on stdin and print the result as JSON
    Upsert,
    /// Add a task
    Add {
        title: String,
        /// The task's body
        #[arg(short = 'm', long = "message")]
        body: Option<String>,
        #[arg(long)]
        status: Option<TaskStatus>,
        #[command(flatten)]
        fields: TaskFields,
    },
    /// List tasks, open and doing unless --status says otherwise, one per line
    List {
        /// Only tasks with this status; repeat for several
        #[arg(long)]
        status: Vec<TaskStatus>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        source: Option<String>,
        /// A repo's name or a checkout's path, such as `.` or `../shop`
        #[arg(long, value_parser = repo_arg)]
        repo: Option<String>,
        #[arg(long)]
        worktree: Option<PathBuf>,
        #[arg(long)]
        claimed_by: Option<String>,
        /// Only tasks nobody has claimed
        #[arg(long)]
        unclaimed: bool,
        /// Only tasks that need triage
        #[arg(long)]
        needs_triage: bool,
        /// Only tasks with a pending request
        #[arg(long)]
        requested: bool,
        /// List archived tasks instead
        #[arg(long)]
        archived: bool,
        /// Only tasks that can be claimed now: open, unclaimed, unblocked, and in no plan or one
        /// in progress
        #[arg(long)]
        ready: bool,
    },
    /// Print a task
    Show { id: String },
    /// Change a task's fields; those not given keep their value
    Set {
        id: String,
        #[arg(long)]
        title: Option<String>,
        /// The task's body
        #[arg(short = 'm', long = "message")]
        body: Option<String>,
        #[arg(long)]
        status: Option<TaskStatus>,
        #[command(flatten)]
        fields: TaskFields,
    },
    /// Claim a task, which moves it to doing
    Claim {
        id: String,
        /// Who claims it [default: $USER@<worktree>]
        #[arg(long)]
        by: Option<String>,
        /// Claim it even while a task it waits on is open
        #[arg(long)]
        force: bool,
    },
    /// Release a task's claim, anyone's unless --by names the holder
    Release {
        id: String,
        #[arg(long)]
        by: Option<String>,
    },
    /// Mark a task done
    Done { id: String },
    /// Append a reply to a task
    Reply {
        id: String,
        #[arg(short = 'm', long = "message")]
        body: String,
        /// [default: $USER]
        #[arg(long)]
        author: Option<String>,
    },
    /// Mark a task dropped
    Drop { id: String },
    /// Ask a session to look into a task
    Request {
        id: String,
        /// What to look into
        text: Option<String>,
        /// [default: $USER]
        #[arg(long)]
        by: Option<String>,
    },
    /// Append a section to a task's research file, its body read from stdin
    Research {
        id: String,
        /// [default: $USER]
        #[arg(long)]
        author: Option<String>,
        /// The section's heading [default: the current time]
        #[arg(long)]
        heading: Option<String>,
    },
    /// Print how loom parses task files, as JSON
    Inspect {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

/// The task fields `task add` and `task set` share.
#[derive(clap::Args)]
struct TaskFields {
    #[arg(long)]
    url: Option<String>,
    /// A repo's name, or a checkout's path: absolute, `.`, `..`, or starting `./` or `../`
    #[arg(long, value_parser = repo_arg)]
    repo: Option<String>,
    /// Any directory in the task's git worktree
    #[arg(long)]
    worktree: Option<PathBuf>,
    #[arg(long)]
    category: Option<String>,
    #[arg(long)]
    priority: Option<Priority>,
    /// The slug of the plan the task is a step of
    #[arg(long)]
    plan: Option<String>,
    /// The id of the step this task is under
    #[arg(long)]
    parent: Option<String>,
    /// A tag; repeat for several. On `set` the tags given replace the list
    #[arg(long = "tag")]
    tags: Vec<String>,
    /// The id of a task this one waits on; repeat for several
    #[arg(long)]
    blocked_by: Vec<String>,
}

#[derive(Subcommand)]
enum PlanCommand {
    /// Add a proposed plan, with its top-level steps
    Add {
        slug: String,
        title: String,
        /// The plan's overview
        #[arg(short = 'm', long = "message")]
        body: Option<String>,
        /// One sentence saying when the plan is met
        #[arg(long)]
        goal: Option<String>,
        /// A repo the plan touches, by name or by a checkout's path, such as `.` or
        /// `../shop`; repeat for several
        #[arg(long = "repo", value_parser = repo_arg)]
        repos: Vec<String>,
        /// The absolute path its doc goes to when archived [default: the vault's docs/<slug>.md]
        #[arg(long)]
        doc: Option<PathBuf>,
        /// A top-level step's title; repeat for several, in order
        #[arg(long = "step")]
        steps: Vec<String>,
    },
    /// List plans, all but archived ones unless --status says otherwise, one per line
    List {
        /// Only plans with this status; repeat for several
        #[arg(long)]
        status: Vec<PlanStatus>,
        /// Only plans touching this repo, by name or by a checkout's path, such as `.` or `../shop`
        #[arg(long, value_parser = repo_arg)]
        repo: Option<String>,
    },
    /// Print a plan's overview and its tree of steps
    Show { slug: String },
    /// Print a `/goal` command that has a Claude session work the plan until its goal holds
    Goal { slug: String },
    /// Change a plan's fields; those not given keep their value
    Set {
        slug: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(short = 'm', long = "message")]
        body: Option<String>,
        #[arg(long)]
        goal: Option<String>,
        /// The repos the plan touches, replacing the list, each by name or by a checkout's
        /// path, such as `.` or `../shop`; repeat for several
        #[arg(long = "repo", value_parser = repo_arg)]
        repos: Vec<String>,
        #[arg(long)]
        doc: Option<PathBuf>,
    },
    /// Append a reply to a plan
    Reply {
        slug: String,
        #[arg(short = 'm', long = "message")]
        body: String,
        /// [default: $USER]
        #[arg(long)]
        author: Option<String>,
    },
    /// Add steps to a plan, under --parent or at the top level
    Expand {
        slug: String,
        #[arg(long)]
        parent: Option<String>,
        /// A step's title; repeat for several, in order
        #[arg(long = "step", required = true)]
        steps: Vec<String>,
    },
    /// Move a proposed plan to in_progress, which makes its tasks claimable
    Start { slug: String },
    /// Move an in-progress plan whose tasks are all done or dropped to completed
    Complete { slug: String },
    /// Write a completed plan's doc and move the plan and its tasks to the archive
    Archive {
        slug: String,
        /// The doc's markdown [default: read from stdin]
        #[arg(short = 'm', long = "message")]
        body: Option<String>,
    },
    /// Print how loom parses plan files, as JSON
    Inspect {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum DocumentCommand {
    /// Append a section to a document, its body read from stdin
    Append {
        /// A task's id or a plan's slug
        owner: String,
        name: String,
        /// [default: $USER]
        #[arg(long)]
        author: Option<String>,
        /// The section's heading [default: the current time]
        #[arg(long)]
        heading: Option<String>,
    },
    /// Replace text that occurs exactly once in a document
    Edit {
        /// A task's id or a plan's slug
        owner: String,
        name: String,
        /// The text to replace
        #[arg(long, allow_hyphen_values = true)]
        old: String,
        /// What replaces it
        #[arg(long, allow_hyphen_values = true)]
        new: String,
    },
    /// Comment on lines of a document
    Comment {
        /// A task's id or a plan's slug
        owner: String,
        name: String,
        /// `<start>-<end>` or `<line>`, counted from 1
        lines: String,
        /// The comment
        #[arg(short = 'm', long = "message")]
        body: String,
        /// [default: $USER]
        #[arg(long)]
        by: Option<String>,
    },
    /// Clear a comment on a document
    CommentDone {
        /// A task's id or a plan's slug
        owner: String,
        name: String,
        /// The comment's id, as `show` prints it
        comment: String,
    },
    /// Print a document and the comments on it
    Show {
        /// A task's id or a plan's slug
        owner: String,
        name: String,
    },
}

#[derive(Subcommand)]
enum MessageCommand {
    /// Send a message to the sessions holding all the labels given
    Send {
        #[arg(value_name = "KEY=VALUE", required = true)]
        to: Vec<String>,
        /// Who it is from, in any words. It is recorded as stated, since loomd knows no session
        /// behind it
        #[arg(long)]
        from: String,
        /// The message [default: read from stdin]
        #[arg(short = 'm', long = "message")]
        body: Option<String>,
        /// What it is about: `task:<id>`, `plan:<slug>`, `note:<id>`, `message:<id>` or
        /// `path:<path>`; repeat for several
        #[arg(long = "ref", value_name = "TYPE:NAME", value_parser = reference_arg)]
        refs: Vec<Value>,
        /// Record that it waits for a reply
        #[arg(long)]
        expects_answer: bool,
    },
    /// List the messages that are held or that a receiver has yet to read, one per line
    List {
        /// Only messages no session has matched yet
        #[arg(long)]
        held: bool,
    },
    /// Print a message, archived or not. It stays unread
    Show { id: String },
}

#[derive(Clone, Copy, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum TaskStatus {
    Open,
    Doing,
    Done,
    Dropped,
}

#[derive(Clone, Copy, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Priority {
    Low,
    Normal,
    High,
    Urgent,
}

#[derive(Clone, Copy, ValueEnum, Serialize)]
#[serde(rename_all = "snake_case")]
enum PlanStatus {
    Proposed,
    InProgress,
    Completed,
    Archived,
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
        Command::Task(TaskCommand::Upsert) => upsert(cli.socket),
        Command::Task(command) => task(cli.socket, cli.json, command),
        Command::Plan(command) => plan(cli.socket, cli.json, command),
        Command::Document(command) => document(cli.socket, cli.json, command),
        Command::Repo {
            path,
            command: None,
        } => {
            let path = path.as_deref().unwrap_or(Path::new("."));
            repo_info(cli.socket, path, cli.json)
        }
        Command::Repo {
            path: None,
            command: Some(RepoCommand::List),
        } => repo_list(cli.socket, cli.json),
        Command::Repo { path: Some(_), .. } => Err("loom repo list takes no path".into()),
        Command::Worktree { path, archived } => {
            worktree_info(cli.socket, cli.json, path.as_deref(), archived)
        }
        Command::Labels { labels } => label_holders(cli.socket, cli.json, &labels),
        Command::Message(command) => message(cli.socket, cli.json, command),
        Command::Reindex => reindex(cli.socket, cli.json),
        Command::Mcp => loomd::mcp::run(cli.socket).map(|()| ExitCode::SUCCESS),
        Command::Web { port } => loomd::web::run(cli.socket, port).map(|()| ExitCode::SUCCESS),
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

/// A `--repo` value as loomd takes it: a relative path made absolute, anything else as given.
fn repo_arg(given: &str) -> std::result::Result<String, String> {
    if !repo::is_path(given) {
        return Ok(given.to_owned());
    }
    let path = std::path::absolute(given).map_err(|e| e.to_string())?;
    path.into_os_string()
        .into_string()
        .map_err(|path| format!("{} is not UTF-8", path.display()))
}

/// How long `loom repo` waits for loomd, connecting included. Shell prompts call it.
const NAME_WAIT: Duration = Duration::from_millis(200);

/// What the repo of `worktree` goes by, or `None` when loomd does not say so in time.
fn repo_name(socket: Option<PathBuf>, worktree: &Path) -> Option<String> {
    let params = json!({"repo": worktree.to_str()?});
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let named = connect(socket).and_then(|client| Ok(client.call("repo.get", params)?));
        let _ = tx.send(named.ok());
    });
    let named = rx.recv_timeout(NAME_WAIT).ok()??;
    named["name"].as_str().map(str::to_owned)
}

/// Prints where `path` is. Without loomd the repo has the name its remote gives.
fn repo_info(socket: Option<PathBuf>, path: &Path, json: bool) -> Result<ExitCode> {
    let info = repo::info(path)?;
    let name = repo_name(socket, &info.worktree).or(info.repo);
    let branch = (info.branch != "HEAD").then_some(info.branch);
    if json {
        print_json(&json!({
            "repo": name,
            "worktree": info.worktree,
            "main": info.main,
            "branch": branch,
        }));
    } else {
        let none = || "-".to_owned();
        println!("repo: {}", name.unwrap_or_else(none));
        println!("worktree: {}", info.worktree.display());
        println!("main: {}", info.main);
        println!("branch: {}", branch.unwrap_or_else(none));
    }
    Ok(ExitCode::SUCCESS)
}

fn worktree_info(
    socket: Option<PathBuf>,
    json: bool,
    path: Option<&Path>,
    archived: bool,
) -> Result<ExitCode> {
    let path = std::path::absolute(path.unwrap_or(Path::new(".")))?;
    let params = json!({"worktree": path, "archived": archived});
    let result = connect(socket)?.call("worktree.get", params)?;
    if json {
        print_json(&result);
        return Ok(ExitCode::SUCCESS);
    }
    let tasks = result["tasks"].as_array().map_or(&[][..], Vec::as_slice);
    if tasks.is_empty() {
        let worktree = text(&result["worktree"]);
        let live = if archived { "" } else { "live " };
        println!("no {live}task or plan step points at {worktree}");
    }
    for task in tasks {
        print!("{}{}", task_line(task), step_line(&task["step_of"]));
    }
    Ok(ExitCode::SUCCESS)
}

/// The line under a task naming the `plan` it is a step of, or nothing when it is in none.
fn step_line(plan: &Value) -> String {
    if plan.is_null() {
        return String::new();
    }
    format!(
        "  step of {} ({}): {}\n",
        text(&plan["slug"]),
        text(&plan["status"]),
        text(&plan["title"]),
    )
}

fn label_holders(socket: Option<PathBuf>, json: bool, labels: &[String]) -> Result<ExitCode> {
    let result = connect(socket)?.call("labels.list", json!({"labels": labels}))?;
    if json {
        print_json(&result);
        return Ok(ExitCode::SUCCESS);
    }
    let holders = result.as_array().map_or(&[][..], Vec::as_slice);
    if holders.is_empty() && labels.is_empty() {
        println!("no session holds labels");
    } else if holders.is_empty() {
        println!("no session holds {}", labels.join(" "));
    }
    for holder in holders {
        print!("{}", holder_line(holder));
    }
    Ok(ExitCode::SUCCESS)
}

/// `<since>  <exclusive or shared>  <who>  <labels>`, for a Holder.
fn holder_line(holder: &Value) -> String {
    let how = if holder["exclusive"] == true {
        "exclusive"
    } else {
        "shared"
    };
    format!(
        "{}  {how:<9}  {}  {}\n",
        text(&holder["since"]),
        text(&holder["by"]),
        words(&holder["labels"]),
    )
}

fn message(socket: Option<PathBuf>, json: bool, command: MessageCommand) -> Result<ExitCode> {
    let (method, params, print): (_, _, fn(&Value) -> String) = match command {
        MessageCommand::Send {
            to,
            from,
            body,
            refs,
            expects_answer,
        } => {
            let body = markdown(body_or_stdin(body)?);
            let params = json!({"by": from, "stated": true, "to": to, "body": body, "refs": refs,
                                "expects_answer": expects_answer});
            ("message.send", params, sent_line)
        }
        MessageCommand::List { held } => ("message.list", json!({"held": held}), message_lines),
        MessageCommand::Show { id } => ("message.get", json!({"id": id}), show_message),
    };
    let result = connect(socket)?.call(method, params)?;
    if json {
        print_json(&result);
    } else {
        print!("{}", print(&result));
    }
    Ok(ExitCode::SUCCESS)
}

/// `body`, or what stdin holds when none is given.
fn body_or_stdin(body: Option<String>) -> Result<String> {
    if let Some(body) = body {
        return Ok(body);
    }
    let mut body = String::new();
    std::io::stdin().read_to_string(&mut body)?;
    Ok(body)
}

/// Reads a `--ref`, making a path absolute.
fn reference_arg(given: &str) -> std::result::Result<Value, String> {
    let (kind, name) = given
        .split_once(':')
        .ok_or("expected <type>:<name>, such as task:<id>")?;
    match kind {
        "task" | "note" | "message" => Ok(json!({"type": kind, "id": name})),
        "plan" => Ok(json!({"type": kind, "slug": name})),
        "path" => {
            let path = std::path::absolute(name).map_err(|e| e.to_string())?;
            Ok(json!({"type": kind, "path": path}))
        }
        _ => Err(format!(
            "{kind} is not one of task, plan, note, message and path"
        )),
    }
}

/// Whom a message just sent reached, or that it is held.
fn sent_line(message: &Value) -> String {
    let id = text(&message["id"]);
    if message["outcome"] == "held" {
        let to = words(&message["to"]);
        return format!("{id}  held: no session holds {to}\n");
    }
    let receivers = message["receivers"].as_array().into_iter().flatten();
    let reached: Vec<String> = receivers.map(|r| words(&r["labels"])).collect();
    format!("{id}  sent to {}\n", reached.join(", "))
}

fn message_lines(messages: &Value) -> String {
    let messages = messages.as_array().into_iter().flatten();
    messages.map(message_line).collect()
}

/// `<id>  <created>  <held, unread or archived>  <sender>  <the labels it was sent to>`.
fn message_line(message: &Value) -> String {
    let state = if message["archived"].is_string() {
        "archived"
    } else if message["receivers"] == json!([]) {
        "held"
    } else {
        "unread"
    };
    let from = &message["from"];
    let stated = if from["stated"] == true {
        " (stated)"
    } else {
        ""
    };
    format!(
        "{}  {}  {state:<6}  {}{stated}  {}\n",
        text(&message["id"]),
        text(&message["created"]),
        text(&from["by"]),
        words(&message["to"]),
    )
}

/// A message as people read it: its line, whom it reached, what it is about, then the body.
fn show_message(message: &Value) -> String {
    let mut out = message_line(message);
    for receiver in message["receivers"].as_array().into_iter().flatten() {
        let when = |what: &str| match receiver[what].as_str() {
            Some(at) => format!("{what} {at}"),
            None => format!("not {what}"),
        };
        let labels = words(&receiver["labels"]);
        out += &format!("reached: {labels}, {}, {}\n", when("pushed"), when("read"));
    }
    for reference in message["refs"].as_array().into_iter().flatten() {
        let name = ["id", "slug", "path"].map(|key| text(&reference[key]));
        out += &format!("ref: {}:{}\n", text(&reference["type"]), name.concat());
    }
    if let Some(id) = message["reply_to"].as_str() {
        out += &format!("reply to: {id}\n");
    }
    if let Some(id) = message["answered"]["message"].as_str() {
        out += &format!("answered: {id} at {}\n", text(&message["answered"]["at"]));
    } else if message["expects_answer"] == true {
        out += "answered: not yet\n";
    }
    out + &format!("\n{}\n", text(&message["body"]).trim_end())
}

/// A JSON list of strings, with a space between them.
fn words(list: &Value) -> String {
    let words = list.as_array().into_iter().flatten();
    words.map(text).collect::<Vec<_>>().join(" ")
}

fn repo_list(socket: Option<PathBuf>, json: bool) -> Result<ExitCode> {
    let result = connect(socket)?.call("repo.list", json!({}))?;
    if json {
        print_json(&result);
        return Ok(ExitCode::SUCCESS);
    }
    for repo in result.as_array().into_iter().flatten() {
        let about = match (repo["missing"].as_bool(), repo["description"].as_str()) {
            (Some(true), _) => "(missing)",
            (_, Some(description)) => description,
            _ => "-",
        };
        println!("{}  {}  {about}", text(&repo["name"]), text(&repo["path"]));
    }
    Ok(ExitCode::SUCCESS)
}

fn upsert(socket: Option<PathBuf>) -> Result<ExitCode> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let params: Value =
        serde_json::from_str(&input).map_err(|e| format!("stdin is not a JSON object: {e}"))?;
    if !params.is_object() {
        return Err("stdin is not a JSON object".into());
    }
    print_json(&connect(socket)?.call("task.upsert", params)?);
    Ok(ExitCode::SUCCESS)
}

fn task(socket: Option<PathBuf>, json: bool, command: TaskCommand) -> Result<ExitCode> {
    let (method, params) = match command {
        TaskCommand::Add {
            title,
            body,
            status,
            fields,
        } => {
            let mut params = fields.params()?;
            params.insert("title".into(), json!(title));
            if let Some(body) = body {
                params.insert("body".into(), json!(markdown(body)));
            }
            if let Some(status) = status {
                params.insert("status".into(), json!(status));
            }
            ("task.add", Value::Object(params))
        }
        TaskCommand::List {
            status,
            category,
            plan,
            source,
            repo,
            worktree,
            claimed_by,
            unclaimed,
            needs_triage,
            requested,
            archived,
            ready,
        } => {
            let mut params = json!({"category": category, "plan": plan, "source": source,
                                    "repo": repo, "claimed_by": claimed_by,
                                    "archived": archived});
            if !status.is_empty() {
                params["status"] = json!(status);
            }
            if let Some(worktree) = worktree {
                params["worktree"] = json!(std::path::absolute(worktree)?);
            }
            if unclaimed {
                params["claimed"] = json!(false);
            }
            if needs_triage {
                params["needs_triage"] = json!(true);
            }
            if requested {
                params["requested"] = json!(true);
            }
            if ready {
                params["ready"] = json!(true);
            }
            ("task.list", without_nulls(params))
        }
        TaskCommand::Show { id } => ("task.get", json!({"id": id})),
        TaskCommand::Set {
            id,
            title,
            body,
            status,
            fields,
        } => {
            let mut params = fields.params()?;
            params.insert("id".into(), json!(id));
            if let Some(title) = title {
                params.insert("title".into(), json!(title));
            }
            if let Some(body) = body {
                params.insert("body".into(), json!(markdown(body)));
            }
            if let Some(status) = status {
                params.insert("status".into(), json!(status));
            }
            ("task.set", Value::Object(params))
        }
        TaskCommand::Claim { id, by, force } => {
            let by = match by {
                Some(by) => by,
                None => {
                    let cwd = std::env::current_dir()?;
                    let place = repo::info(&cwd).map(|info| info.worktree).unwrap_or(cwd);
                    format!("{}@{}", user(), place.display())
                }
            };
            let mut params = json!({"id": id, "by": by});
            if force {
                params["force"] = json!(true);
            }
            ("task.claim", params)
        }
        TaskCommand::Release { id, by } => {
            ("task.release", without_nulls(json!({"id": id, "by": by})))
        }
        TaskCommand::Done { id } => ("task.set", json!({"id": id, "status": "done"})),
        TaskCommand::Reply { id, body, author } => {
            let author = author.unwrap_or_else(user);
            (
                "task.reply",
                json!({"id": id, "author": author, "body": body}),
            )
        }
        TaskCommand::Drop { id } => ("task.set", json!({"id": id, "status": "dropped"})),
        TaskCommand::Request { id, text, by } => {
            let by = by.unwrap_or_else(user);
            (
                "task.request",
                without_nulls(json!({"id": id, "by": by, "body": text})),
            )
        }
        TaskCommand::Research {
            id,
            author,
            heading,
        } => {
            let author = author.unwrap_or_else(user);
            let mut body = String::new();
            std::io::stdin().read_to_string(&mut body)?;
            (
                "task.research",
                without_nulls(
                    json!({"id": id, "author": author, "body": body, "heading": heading}),
                ),
            )
        }
        TaskCommand::Upsert | TaskCommand::Inspect { .. } => unreachable!("handled in main"),
    };
    let result = connect(socket)?.call(method, params)?;
    if json {
        print_json(&result);
    } else if method == "task.list" {
        let lines: String = result
            .as_array()
            .into_iter()
            .flatten()
            .map(task_line)
            .collect();
        print!("{lines}");
    } else if method == "task.get" {
        print!("{}", show_task(&result));
    } else {
        print!("{}", task_line(&result));
    }
    Ok(ExitCode::SUCCESS)
}

impl TaskFields {
    /// The fields given, as `task.add` or `task.set` params.
    fn params(self) -> Result<serde_json::Map<String, Value>> {
        let mut params = json!({"url": self.url, "repo": self.repo, "category": self.category,
                                "priority": self.priority, "plan": self.plan,
                                "parent": self.parent});
        if let Some(worktree) = self.worktree {
            params["worktree"] = json!(std::path::absolute(worktree)?);
        }
        if !self.tags.is_empty() {
            params["tags"] = json!(self.tags);
        }
        if !self.blocked_by.is_empty() {
            params["blocked_by"] = json!(self.blocked_by);
        }
        match without_nulls(params) {
            Value::Object(map) => Ok(map),
            _ => unreachable!("an object stays an object"),
        }
    }
}

fn plan(socket: Option<PathBuf>, json: bool, command: PlanCommand) -> Result<ExitCode> {
    let steps = |titles: Vec<String>| -> Vec<Value> {
        titles
            .into_iter()
            .map(|title| json!({"title": title}))
            .collect()
    };
    let (method, params) = match command {
        PlanCommand::Add {
            slug,
            title,
            body,
            goal,
            repos,
            doc,
            steps: titles,
        } => {
            let params = json!({"slug": slug, "title": title, "body": body.map(markdown),
                                "goal": goal, "repos": repos, "doc": doc,
                                "steps": steps(titles)});
            ("plan.add", without_nulls(params))
        }
        PlanCommand::List { status, repo } => {
            let mut params = json!({"repo": repo});
            if !status.is_empty() {
                params["status"] = json!(status);
            }
            ("plan.list", without_nulls(params))
        }
        PlanCommand::Show { slug } => ("plan.get", json!({"slug": slug})),
        PlanCommand::Goal { slug } => return plan_goal(socket, &slug),
        PlanCommand::Set {
            slug,
            title,
            body,
            goal,
            repos,
            doc,
        } => {
            let mut params = without_nulls(
                json!({"slug": slug, "title": title, "body": body.map(markdown),
                                     "goal": goal, "doc": doc}),
            );
            if !repos.is_empty() {
                params["repos"] = json!(repos);
            }
            ("plan.set", params)
        }
        PlanCommand::Reply { slug, body, author } => {
            let author = author.unwrap_or_else(user);
            (
                "plan.reply",
                json!({"slug": slug, "author": author, "body": body}),
            )
        }
        PlanCommand::Expand {
            slug,
            parent,
            steps: titles,
        } => {
            let params = json!({"slug": slug, "parent": parent, "steps": steps(titles)});
            ("plan.expand", without_nulls(params))
        }
        PlanCommand::Start { slug } => ("plan.start", json!({"slug": slug})),
        PlanCommand::Complete { slug } => ("plan.complete", json!({"slug": slug})),
        PlanCommand::Archive { slug, body } => {
            let body = body_or_stdin(body)?;
            ("plan.archive", json!({"slug": slug, "body": body}))
        }
        PlanCommand::Inspect { .. } => unreachable!("handled in main"),
    };
    let result = connect(socket)?.call(method, params)?;
    if json {
        print_json(&result);
    } else if method == "plan.list" {
        let lines: String = result
            .as_array()
            .into_iter()
            .flatten()
            .map(plan_line)
            .collect();
        print!("{lines}");
    } else if method == "plan.get" {
        print!("{}", show_plan(&result));
    } else {
        print!("{}", plan_line(&result));
    }
    Ok(ExitCode::SUCCESS)
}

fn document(socket: Option<PathBuf>, json: bool, command: DocumentCommand) -> Result<ExitCode> {
    let client = connect(socket)?;
    let (method, params) = match command {
        DocumentCommand::Append {
            owner,
            name,
            author,
            heading,
        } => {
            let author = author.unwrap_or_else(user);
            let mut body = String::new();
            std::io::stdin().read_to_string(&mut body)?;
            let params = json!({"owner": owner, "name": name, "author": author, "body": body,
                                "heading": heading});
            ("document.append", without_nulls(params))
        }
        DocumentCommand::Edit {
            owner,
            name,
            old,
            new,
        } => (
            "document.edit",
            json!({"owner": owner, "name": name, "old": old, "new": new}),
        ),
        DocumentCommand::Comment {
            owner,
            name,
            lines,
            body,
            by,
        } => {
            let (start, end) = line_range(&lines, &lines)?;
            let document = client.call("document.get", json!({"owner": owner, "name": name}))?;
            let snippet = loomd::anchor::lines(text(&document["text"]), start, end)
                .ok_or_else(|| format!("{name}: has no lines {start}-{end}"))?;
            let params = json!({"owner": owner, "name": name, "by": by.unwrap_or_else(user),
                                "body": body, "start": start, "end": end, "snippet": snippet});
            ("document.comment", params)
        }
        DocumentCommand::CommentDone {
            owner,
            name,
            comment,
        } => (
            "document.comment_done",
            json!({"owner": owner, "name": name, "comment": comment}),
        ),
        DocumentCommand::Show { owner, name } => {
            ("document.get", json!({"owner": owner, "name": name}))
        }
    };
    let result = client.call(method, params)?;
    if json {
        print_json(&result);
    } else if method == "document.get" {
        print!("{}{}", text(&result["text"]), comments(&result));
    } else {
        println!("{}  {}", text(&result["owner"]), text(&result["name"]));
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints the `/goal` command for the plan `slug`, failing when the plan has no goal.
fn plan_goal(socket: Option<PathBuf>, slug: &str) -> Result<ExitCode> {
    let plan = connect(socket)?.call("plan.get", json!({"slug": slug}))?;
    let Some(goal) = plan["goal"].as_str().filter(|g| !g.trim().is_empty()) else {
        eprintln!("loom: plan {slug} has no goal");
        return Ok(ExitCode::FAILURE);
    };
    println!(
        "/goal Work the loom plan {slug} for this repo with the loom:plan and loom:tasks skills \
         until this holds: {}",
        goal.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    Ok(ExitCode::SUCCESS)
}

/// `value` without its null fields, so loomd sees them as left out rather than cleared.
fn without_nulls(mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    value
}

/// A body as a markdown file holds it, ending in a newline.
fn markdown(mut body: String) -> String {
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body
}

fn user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "person".to_owned())
}

/// `<id>  <status>  <category>  <title>`, for a Task or TaskEntry.
fn task_line(task: &Value) -> String {
    format!(
        "{}  {:<7}  {:<10}  {}\n",
        text(&task["id"]),
        text(&task["status"]),
        task["category"].as_str().unwrap_or("-"),
        text(&task["title"]),
    )
}

/// A task as people read it: its line, where it belongs and who holds it, the body, the replies.
fn show_task(task: &Value) -> String {
    let mut out = task_line(task);
    for field in ["url", "repo", "worktree", "plan", "parent", "claimed_by"] {
        if let Some(value) = task[field].as_str() {
            out += &format!("{field}: {value}\n");
        }
    }
    for field in ["tags", "blocked_by"] {
        let values: Vec<&str> = task[field]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        if !values.is_empty() {
            out += &format!("{field}: {}\n", values.join(", "));
        }
    }
    out += &documents(task);
    out += &format!("\n{}", text(&task["body"]));
    out + &replies(task)
}

/// `<slug>  <status>  <done>/<total>  <title>`, for a Plan or PlanEntry.
fn plan_line(plan: &Value) -> String {
    let progress = &plan["progress"];
    let count = |status: &str| progress[status].as_u64().unwrap_or_default();
    let finished = count("done") + count("dropped");
    let total = finished + count("open") + count("doing");
    format!(
        "{}  {:<11}  {finished}/{total}  {}\n",
        text(&plan["slug"]),
        text(&plan["status"]),
        text(&plan["title"]),
    )
}

/// A plan as people read it: its line, the overview, the tree of steps, then the replies.
fn show_plan(plan: &Value) -> String {
    fn steps(out: &mut String, list: &Value, depth: usize) {
        for step in list.as_array().into_iter().flatten() {
            *out += &format!("{}- {}", "  ".repeat(depth), task_line(step));
            steps(out, &step["children"], depth + 1);
        }
    }
    let mut out = plan_line(plan);
    if let Some(doc) = plan["doc"].as_str() {
        out += &format!("doc: {doc}\n");
    }
    out += &documents(plan);
    out += &format!("\n{}\n", text(&plan["body"]).trim_end());
    steps(&mut out, &plan["tree"], 0);
    out + &replies(plan)
}

/// The comments on a Document as people read them: each one's id, who wrote it and where, the
/// lines quoted, then its body.
fn comments(document: &Value) -> String {
    let mut out = String::new();
    for comment in document["comments"].as_array().into_iter().flatten() {
        out += &format!(
            "\n{}  {} at {} on lines {}-{} ({}):\n",
            text(&comment["id"]),
            text(&comment["by"]),
            text(&comment["at"]),
            comment["start"],
            comment["end"],
            text(&comment["state"]),
        );
        for line in text(&comment["snippet"]).lines() {
            out += &format!("> {line}\n");
        }
        out += &format!("{}\n", text(&comment["body"]).trim_end());
    }
    out
}

/// The line naming the documents of a Task or Plan, or nothing when it has none.
fn documents(owner: &Value) -> String {
    let documents = owner["documents"].as_array().into_iter().flatten();
    let names: Vec<String> = documents
        .map(|document| {
            let name = text(&document["name"]);
            match document["comments"].as_u64().unwrap_or_default() {
                0 => name.to_owned(),
                1 => format!("{name} (1 comment)"),
                count => format!("{name} ({count} comments)"),
            }
        })
        .collect();
    if names.is_empty() {
        return String::new();
    }
    format!("documents: {}\n", names.join(", "))
}

fn replies(value: &Value) -> String {
    let mut out = String::new();
    for reply in value["replies"].as_array().into_iter().flatten() {
        out += &format!(
            "\n{} at {}:\n{}\n",
            text(&reply["author"]),
            text(&reply["at"]),
            text(&reply["body"]).trim_end()
        );
    }
    out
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
fn add_params(location: &str, rev: Option<&str>, body: String) -> Result<Value> {
    let (path, lines) = location
        .rsplit_once(':')
        .ok_or_else(|| format!("{location}: expected <path>:<start>-<end>"))?;
    let (start, end) = line_range(lines, location)?;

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

    let mut anchor =
        json!({"type": "range", "path": path, "start": start, "end": end, "snippet": snippet});
    if let Some(rev) = rev {
        anchor["rev"] = json!(rev);
    }
    Ok(json!({"worktree": top, "anchor": anchor, "body": markdown(body)}))
}

/// The first and last line of `<start>-<end>` or `<line>`, naming `location` when it is neither.
fn line_range(lines: &str, location: &str) -> Result<(u32, u32)> {
    let (start, end) = lines.split_once('-').unwrap_or((lines, lines));
    let parse = |n: &str| match n.parse::<u32>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!("{location}: line numbers start at 1")),
    };
    let (start, end) = (parse(start)?, parse(end)?);
    if end < start {
        return Err(format!("{location}: the range ends before it starts").into());
    }
    Ok((start, end))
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
    out + &replies(note)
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
