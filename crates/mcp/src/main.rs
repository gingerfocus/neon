//! `neon-mcp`: serves a Neon vault to an agent over stdio.
//!
//! Each line on stdin is one JSON-RPC message; each reply is one line on stdout.
//! Nothing else is written to stdout.

mod factory;
mod kamio;
mod rpc;
mod tools;

use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    process::ExitCode,
};

use neon_vault::Vault;

const USAGE: &str = "usage: neon-mcp\n\nServes the vault chosen in Neon to an agent over stdio.";

enum Mode {
    Serve,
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
        Ok(Mode::Serve) => serve(),
        Err(message) => {
            eprintln!("neon-mcp: {message}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Mode, String> {
    let Some(arg) = args.next() else {
        return Ok(Mode::Serve);
    };
    match arg.to_str() {
        Some("-h" | "--help") => Ok(Mode::Help),
        Some("-V" | "--version") => Ok(Mode::Version),
        Some("--vault") => Err("--vault is gone; the vault is the one chosen in Neon".into()),
        _ => Err(format!("unknown argument {}", arg.to_string_lossy())),
    }
}

/// The vault chosen in the app. A folder that is gone is not made again, since it
/// may be on a disk that is not there now.
fn chosen() -> Result<Vault, String> {
    let folder = neon_vault::chosen_vault()
        .ok_or("No vault is chosen yet. Ask the user to open Neon and choose a folder.")?;
    if !folder.is_dir() {
        return Err(format!(
            "The vault {} is not there now. Ask the user to open Neon and choose a folder.",
            folder.display()
        ));
    }
    Vault::open(&folder).map_err(|error| error.to_string())
}

fn serve() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("neon-mcp: {error}");
            ExitCode::from(1)
        }
    }
}

/// Answers each line of stdin until its end. Bytes, not text, are read, so a
/// line that is not UTF-8 gets a parse error like any other bad line.
fn run() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if let Some(reply) = rpc::handle(&chosen, &line) {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
}
