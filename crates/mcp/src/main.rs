//! `neon-mcp`: serves a Neon vault to an agent over stdio, or over HTTP
//! on this computer when asked to.
//!
//! On stdio, each line on stdin is one JSON-RPC message; each reply is one line on
//! stdout. Nothing else is written to stdout.

mod factory;
mod http;
mod kamio;
mod rpc;
mod token;
mod tools;

use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    process::ExitCode,
};

use neon_vault::Vault;

const USAGE: &str = "\
usage: neon-mcp
       neon-mcp --http PORT [--allow-host NAME]...

Serves the vault chosen in Neon to an agent over stdio.

  --http PORT        serve http://127.0.0.1:PORT/mcp instead, to clients that send
                     the token kept in the file mcp-token beside Neon's settings
  --allow-host NAME  also answer requests addressed to NAME, for a proxy on this
                     computer such as `tailscale serve`";

#[derive(Debug, PartialEq)]
enum Mode {
    Stdio,
    Http { port: u16, hosts: Vec<String> },
    Help,
    Version,
}

fn main() -> ExitCode {
    let served = match parse_args(std::env::args_os().skip(1)) {
        Ok(Mode::Help) => {
            let _ = writeln!(io::stdout(), "{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Mode::Version) => {
            let _ = writeln!(io::stdout(), "neon-mcp {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("neon-mcp: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
        Ok(Mode::Stdio) => run().map_err(|error| error.to_string()),
        Ok(Mode::Http { port, hosts }) => run_http(port, hosts),
    };
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("neon-mcp: {error}");
            ExitCode::from(1)
        }
    }
}

fn parse_args(args: impl Iterator<Item = OsString>) -> Result<Mode, String> {
    let mut args = args.map(|arg| arg.to_string_lossy().into_owned());
    let mut port = None;
    let mut hosts = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Mode::Help),
            "-V" | "--version" => return Ok(Mode::Version),
            "--vault" => return Err("--vault is gone; the vault is the one chosen in Neon".into()),
            "--http" => {
                let value = args.next().and_then(|value| value.parse().ok());
                port = Some(value.ok_or("--http needs a port number")?);
            }
            "--allow-host" => {
                let host = args.next().unwrap_or_default();
                if !is_host_name(&host) {
                    return Err("--allow-host needs a name such as mac.example.ts.net, \
                                without https:// or a port"
                        .into());
                }
                hosts.push(host);
            }
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    match port {
        Some(port) => Ok(Mode::Http { port, hosts }),
        None if hosts.is_empty() => Ok(Mode::Stdio),
        None => Err("--allow-host goes with --http".into()),
    }
}

fn is_host_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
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

fn run_http(port: u16, hosts: Vec<String>) -> Result<(), String> {
    let file = token::file().ok_or("there is no home folder to keep the token in")?;
    let server = http::Server {
        find: chosen,
        token: token::load_or_create(&file)?,
        hosts,
    };
    http::serve(server, port, |address| {
        eprintln!("neon-mcp: serving http://{address}/mcp");
        eprintln!(
            "neon-mcp: clients must send the token in {}",
            file.display()
        );
    })
    .map_err(|error| format!("could not serve on port {port}: {error}"))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Mode, String> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn http_is_off_unless_asked_for() {
        assert_eq!(parse(&[]), Ok(Mode::Stdio));
        assert_eq!(
            parse(&["--http", "8737", "--allow-host", "mac.example.ts.net"]),
            Ok(Mode::Http {
                port: 8737,
                hosts: vec!["mac.example.ts.net".into()]
            })
        );
    }

    #[test]
    fn bad_http_arguments_are_refused() {
        for args in [
            &["--http"][..],
            &["--http", "0.0.0.0:80"],
            &["--http", "65536"],
            &["--allow-host", "mac"],
            &["--http", "1", "--allow-host"],
            &["--http", "1", "--allow-host", "*"],
            &["--http", "1", "--allow-host", "https://mac"],
            &["--http", "1", "--allow-host", "mac:443"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
