use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use neon::settings::Settings;
use neon_vault::Vault;

const USAGE: &str = "usage: neon [--vault <folder>]

Opens your vault, a folder of Markdown notes. The first start asks which folder it is.
--vault chooses another one from now on, like File > Open Vault. Agents that use
neon-mcp get the same vault.";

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
    let mut settings = Settings::load();
    if let Some(folder) = given
        && let Err(message) = choose(&folder, &mut settings)
    {
        eprintln!("neon: {message}");
        return ExitCode::FAILURE;
    }
    match neon::run(settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("neon: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Makes `folder` the vault, so that agents and later starts use it too.
fn choose(folder: &Path, settings: &mut Settings) -> Result<(), String> {
    let vault = Vault::open(folder).map_err(|error| error.to_string())?;
    settings
        .set_vault(vault.root())
        .map_err(|error| format!("could not remember the vault: {error}"))
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("neon: {message}\n\n{USAGE}");
    ExitCode::from(2)
}
