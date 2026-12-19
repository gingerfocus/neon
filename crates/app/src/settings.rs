//! What the app remembers between launches. It lies outside the vault, since it
//! belongs to this computer and not to the notes.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value};

/// The settings, read once at launch and written on each change. Keys that this
/// version does not know are kept.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// `None` when there is nowhere to keep them, as in tests.
    file: Option<PathBuf>,
    values: Map<String, Value>,
}

impl Settings {
    /// Reads the user's settings. A missing or damaged file gives the defaults.
    pub fn load() -> Self {
        neon_vault::settings_file().map_or_else(Self::default, Self::read)
    }

    fn read(file: PathBuf) -> Self {
        let values = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            file: Some(file),
            values,
        }
    }

    /// Whether the text takes Vim keys. They are on until turned off.
    pub fn vim(&self) -> bool {
        self.values
            .get("vim")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    pub fn set_vim(&mut self, on: bool) -> io::Result<()> {
        self.set("vim", Value::Bool(on))
    }

    /// The vault the user opened last, if it is still a folder.
    pub fn vault(&self) -> Option<PathBuf> {
        self.remembered().filter(|folder| folder.is_dir())
    }

    /// The vault the user opened last, if it is gone, as when a disk is not mounted.
    pub fn missing_vault(&self) -> Option<PathBuf> {
        self.remembered().filter(|folder| !folder.is_dir())
    }

    fn remembered(&self) -> Option<PathBuf> {
        Some(PathBuf::from(self.values.get("vault")?.as_str()?))
    }

    pub fn set_vault(&mut self, folder: &Path) -> io::Result<()> {
        let folder = folder.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
        self.set("vault", Value::String(folder.to_owned()))
    }

    /// The folder that holds the agents' skills, whether or not it is there now.
    pub fn skills(&self) -> Option<PathBuf> {
        Some(PathBuf::from(self.values.get("skills")?.as_str()?))
    }

    pub fn set_skills(&mut self, folder: &Path) -> io::Result<()> {
        let folder = folder.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
        self.set("skills", Value::String(folder.to_owned()))
    }

    fn set(&mut self, key: &str, value: Value) -> io::Result<()> {
        self.values.insert(key.to_owned(), value);
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        // Written aside and renamed, so a crash cannot leave half a file.
        let new = file.with_extension("json.new");
        fs::write(&new, serde_json::to_vec_pretty(&self.values)?)?;
        fs::rename(new, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "settings.json";

    #[test]
    fn a_change_is_there_at_the_next_launch_and_unknown_keys_stay() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Neon");
        let mut settings = Settings::read(folder.join(FILE));
        assert!(settings.vim());
        settings.set_vim(false).unwrap();
        assert!(!Settings::read(folder.join(FILE)).vim());

        fs::write(folder.join(FILE), r#"{"later": 1}"#).unwrap();
        Settings::read(folder.join(FILE)).set_vim(true).unwrap();
        let text = fs::read_to_string(folder.join(FILE)).unwrap();
        assert!(text.contains("later") && text.contains("vim"), "{text}");
    }

    #[test]
    fn a_vault_that_is_gone_is_not_opened_again() {
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("Notes");
        fs::create_dir(&vault).unwrap();
        let mut settings = Settings::read(dir.path().join(FILE));
        assert_eq!(settings.vault(), None);
        settings.set_vault(&vault).unwrap();
        assert_eq!(
            Settings::read(dir.path().join(FILE)).vault(),
            Some(vault.clone())
        );
        fs::remove_dir(&vault).unwrap();
        let settings = Settings::read(dir.path().join(FILE));
        assert_eq!(settings.vault(), None);
        assert_eq!(settings.missing_vault(), Some(vault));
    }

    #[test]
    fn a_damaged_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE), "{").unwrap();
        assert!(Settings::read(dir.path().join(FILE)).vim());
    }
}
