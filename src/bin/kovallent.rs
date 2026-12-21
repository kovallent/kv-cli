//! `kovallent`: the package name as a command. It runs the `kov` installed
//! beside it with the same arguments, so `uvx kovallent mcp` and
//! `pipx run kovallent audit` work. It holds none of kov's code.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

/// The `kov` next to this executable, else `kov` on PATH.
fn kov() -> PathBuf {
    let name = format!("kov{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|me| me.parent().map(|dir| dir.join(&name)))
        .filter(|beside| beside.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let kov = kov();
    let mut command = Command::new(&kov);
    command.args(&args);

    // On Unix, become kov: stdin, stdout and signals are its own, as the
    // MCP server over stdio needs. exec returns only on failure.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = command.exec();
        eprintln!("kovallent: could not run {}: {err}", kov.display());
        ExitCode::from(2)
    }

    // Elsewhere, run kov as a child with the same stdio and pass its exit
    // code through.
    #[cfg(not(unix))]
    {
        match command.status() {
            Ok(status) => ExitCode::from(status.code().unwrap_or(2).clamp(0, 255) as u8),
            Err(err) => {
                eprintln!("kovallent: could not run {}: {err}", kov.display());
                ExitCode::from(2)
            }
        }
    }
}
