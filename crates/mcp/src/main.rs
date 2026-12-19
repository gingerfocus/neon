//! `neon-mcp`: serves a Neon vault to an agent over stdio.
//!
//! Each line on stdin is one JSON-RPC message; each reply is one line on stdout.
//! Nothing else is written to stdout.

mod rpc;
mod tools;

use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    path::PathBuf,
    process::ExitCode,
};

use neon_vault::Vault;

const USAGE: &str = "usage: neon-mcp [--vault <folder>]";

enum Mode {
    Serve(Option<PathBuf>),
    Help,
    Version,
}

fn main() -> ExitCode {
    match parse_args(std::env::args_os().skip(1)) {
        Ok(Mode::Help) => {
            let _ = writeln!(io::stdout(), "{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Mode::Version) => {
            let _ = writeln!(io::stdout(), "neon-mcp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Mode::Serve(folder)) => serve(folder),
        Err(message) => {
            eprintln!("neon-mcp: {message}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn parse_args(args: impl Iterator<Item = OsString>) -> Result<Mode, String> {
    let mut args = args;
    let mut folder = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(Mode::Help),
            Some("-V" | "--version") => return Ok(Mode::Version),
            Some("--vault") => {
                let value = args.next().ok_or("--vault needs a folder")?;
                folder = Some(PathBuf::from(value));
            }
            _ => return Err(format!("unknown argument {}", arg.to_string_lossy())),
        }
    }
    Ok(Mode::Serve(folder))
}

fn serve(folder: Option<PathBuf>) -> ExitCode {
    let Some(folder) = folder.or_else(default_folder) else {
        eprintln!("neon-mcp: no vault: pass --vault, set NEON_VAULT, or set HOME");
        return ExitCode::from(1);
    };
    let vault = match Vault::open(&folder) {
        Ok(vault) => vault,
        Err(error) => {
            eprintln!("neon-mcp: {}: {error}", folder.display());
            return ExitCode::from(1);
        }
    };
    match run(&vault) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("neon-mcp: {error}");
            ExitCode::from(1)
        }
    }
}

/// The vault named by `NEON_VAULT`, else `Neon` in the home folder.
fn default_folder() -> Option<PathBuf> {
    std::env::var_os("NEON_VAULT")
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join("Neon")))
}

/// Answers each line of stdin until its end. Bytes, not text, are read, so a
/// line that is not UTF-8 gets a parse error like any other bad line.
fn run(vault: &Vault) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if let Some(reply) = rpc::handle(vault, &line) {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
}
