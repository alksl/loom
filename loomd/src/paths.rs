//! Where loom's socket and vault are, resolved the same way by loomd, the CLI, `loom mcp` and
//! `loom init`: an explicit flag, then the `LOOM_*` variable, then the XDG default.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("XDG_RUNTIME_DIR is not set, so there is no default socket; pass --socket")]
    NoRuntimeDir,
    #[error("neither XDG_DATA_HOME nor HOME is set, so there is no default vault; pass --vault")]
    NoHome,
}

pub type Result<T> = std::result::Result<T, Error>;

/// `flag` if given, then `LOOM_SOCKET`, then [`default_socket`].
pub fn socket(flag: Option<PathBuf>) -> Result<PathBuf> {
    match flag.or_else(|| std::env::var_os("LOOM_SOCKET").map(PathBuf::from)) {
        Some(socket) => Ok(socket),
        None => default_socket(),
    }
}

/// `$XDG_RUNTIME_DIR/loom/loomd.sock`.
pub fn default_socket() -> Result<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or(Error::NoRuntimeDir)?;
    Ok(PathBuf::from(runtime).join("loom/loomd.sock"))
}

/// `flag` if given, then `LOOM_VAULT`, then [`default_vault`].
pub fn vault(flag: Option<PathBuf>) -> Result<PathBuf> {
    match flag.or_else(|| std::env::var_os("LOOM_VAULT").map(PathBuf::from)) {
        Some(vault) => Ok(vault),
        None => default_vault(),
    }
}

/// `$XDG_DATA_HOME/loom`, or `~/.local/share/loom`.
pub fn default_vault() -> Result<PathBuf> {
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(data).join("loom"));
    }
    let home = std::env::var_os("HOME").ok_or(Error::NoHome)?;
    Ok(PathBuf::from(home).join(".local/share/loom"))
}
