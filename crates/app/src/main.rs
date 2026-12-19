use std::{path::PathBuf, process::ExitCode};

use neon::settings::Settings;

const USAGE: &str = "usage: neon [--vault <folder>]

Opens a folder of Markdown notes. Without --vault, it is $NEON_VAULT or the vault
opened last. The first start asks for one.";

fn main() -> ExitCode {
    let mut given = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some("-V" | "--version") => {
                println!("neon {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some("--vault") => match args.next() {
                Some(folder) => given = Some(PathBuf::from(folder)),
                None => return usage_error("--vault needs a folder"),
            },
            _ => return usage_error(&format!("unknown argument {}", arg.to_string_lossy())),
        }
    }
    let settings = Settings::load();
    let folder = given
        .or_else(neon_vault::folder_from_environment)
        .or_else(|| settings.vault());
    match neon::run(folder.as_deref(), settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("neon: {error}");
            ExitCode::FAILURE
        }
    }
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("neon: {message}\n\n{USAGE}");
    ExitCode::from(2)
}
