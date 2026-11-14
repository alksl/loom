use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use loomd::note::Note;

#[derive(Parser)]
#[command(about = "The loom CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Work with notes
    #[command(subcommand)]
    Note(NoteCommand),
    #[command(external_subcommand)]
    Unbuilt(Vec<String>),
}

#[derive(Subcommand)]
enum NoteCommand {
    /// Print how loom parses note files, as JSON
    Inspect {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    #[command(external_subcommand)]
    Unbuilt(Vec<String>),
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Command::Note(NoteCommand::Inspect { paths }) => inspect(&paths),
        Command::Note(NoteCommand::Unbuilt(args)) => unbuilt(&format!("note {}", args[0])),
        Command::Unbuilt(args) => unbuilt(&args[0]),
    }
}

fn inspect(paths: &[PathBuf]) -> ExitCode {
    let mut failed = false;
    let mut stdout = std::io::stdout().lock();
    for path in paths {
        match Note::read(path) {
            Ok(note) => {
                let json = serde_json::to_string_pretty(&note).expect("a note serializes to JSON");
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

fn unbuilt(command: &str) -> ExitCode {
    eprintln!("loom {command}: not built yet");
    ExitCode::FAILURE
}
