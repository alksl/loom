use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use loomd::daemon::{self, Config};

/// The loom daemon: serves the vault over a unix socket. Under systemd it takes the socket it is
/// passed instead of binding one.
#[derive(Parser)]
struct Args {
    /// Socket to bind [default: $XDG_RUNTIME_DIR/loom/loomd.sock]
    #[arg(long, env = "LOOM_SOCKET")]
    socket: Option<PathBuf>,
    /// Directory holding notes/ [default: $XDG_DATA_HOME/loom, or ~/.local/share/loom]
    #[arg(long, env = "LOOM_VAULT")]
    vault: Option<PathBuf>,
    /// Index database [default: <vault>/index.db]
    #[arg(long, env = "LOOM_DB")]
    db: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("loomd: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let vault = match args.vault {
        Some(vault) => vault,
        None => default_vault()?,
    };
    let db = args.db.unwrap_or_else(|| vault.join("index.db"));
    let listener = match listenfd::ListenFd::from_env().take_unix_listener(0)? {
        Some(listener) => listener,
        None => bind(&match args.socket {
            Some(socket) => socket,
            None => default_socket()?,
        })?,
    };
    daemon::serve(listener, &Config { vault, db })?;
    Ok(())
}

/// Binds `socket`, replacing a stale socket file but not a running loomd.
fn bind(socket: &Path) -> Result<UnixListener, Box<dyn std::error::Error>> {
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if socket.exists() {
        if UnixStream::connect(socket).is_ok() {
            return Err(format!("{}: loomd is already running", socket.display()).into());
        }
        std::fs::remove_file(socket)?;
    }
    Ok(UnixListener::bind(socket)?)
}

fn default_socket() -> Result<PathBuf, &'static str> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    Ok(PathBuf::from(runtime).join("loom/loomd.sock"))
}

fn default_vault() -> Result<PathBuf, &'static str> {
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(data).join("loom"));
    }
    let home = std::env::var_os("HOME").ok_or("neither XDG_DATA_HOME nor HOME is set")?;
    Ok(PathBuf::from(home).join(".local/share/loom"))
}
