//! The secret an HTTP client must send. It is kept beside the app's settings, in a
//! file only the user can read, and is never printed.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

/// Shorter ones were not made here, and could be guessed.
const MIN_LENGTH: usize = 32;

pub fn file() -> Option<PathBuf> {
    Some(neon_vault::settings_file()?.with_file_name("mcp-token"))
}

/// The token in `path`, made on first use.
pub fn load_or_create(path: &Path) -> Result<String, String> {
    let failed = |error: io::Error| format!("{}: {error}", path.display());
    match File::open(path) {
        Ok(file) => read(file, path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => create(path).map_err(failed),
        Err(error) => Err(failed(error)),
    }
}

fn read(mut file: File, path: &Path) -> Result<String, String> {
    let failed = |error: io::Error| format!("{}: {error}", path.display());
    if file.metadata().map_err(failed)?.mode() & 0o077 != 0 {
        return Err(format!(
            "other users can open {}. Delete it to get a new token",
            path.display()
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(failed)?;
    let token = text.trim();
    if token.len() < MIN_LENGTH || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(format!(
            "{} does not hold a token. Delete it to get a new one",
            path.display()
        ));
    }
    Ok(token.to_owned())
}

fn create(path: &Path) -> io::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{token}")?;
    Ok(token)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn a_token_is_made_once_and_only_the_user_can_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("neon/mcp-token");
        let token = load_or_create(&path).unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(load_or_create(&path).unwrap(), token);
        let other = load_or_create(&dir.path().join("other")).unwrap();
        assert_ne!(other, token);
    }

    #[test]
    fn a_token_others_can_read_or_guess_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp-token");
        let token = load_or_create(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let error = load_or_create(&path).unwrap_err();
        assert!(error.contains("other users"), "{error}");
        assert!(!error.contains(&token));

        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        for text in ["", "\n", "hunter2"] {
            fs::write(&path, text).unwrap();
            assert!(load_or_create(&path).is_err(), "{text:?}");
        }
    }
}
