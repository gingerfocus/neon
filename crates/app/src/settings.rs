//! What the app remembers between launches. It lies outside the vault, since it
//! belongs to this computer and not to the notes.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Map, Value};

/// The settings, read once at launch and written on each change. Keys that this
/// version does not know are kept.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// `None` when there is nowhere to keep them, as in tests.
    file: Option<PathBuf>,
    pub embedded_at_launch: bool,
    values: Map<String, Value>,
}

/// Which of Neon's two themes is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    /// The one that fits the computer's own appearance.
    #[default]
    System,
    Light,
    Dark,
}

impl Settings {
    /// Reads the user's settings. A missing or damaged file gives the defaults.
    pub fn load() -> Self {
        neon_vault::settings_file().map_or_else(Self::default, Self::read)
    }

    fn read(file: PathBuf) -> Self {
        let values: Map<String, Value> = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            embedded_at_launch: values
                .get("embedded_browser")
                .and_then(Value::as_bool)
                .unwrap_or_default(),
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

    pub fn embedded_browser(&self) -> bool {
        self.values
            .get("embedded_browser")
            .and_then(Value::as_bool)
            .unwrap_or_default()
    }
    pub fn set_embedded_browser(&mut self, on: bool) -> io::Result<()> {
        self.set("embedded_browser", on.into())
    }

    pub fn appearance(&self) -> Appearance {
        match self.values.get("appearance").and_then(Value::as_str) {
            Some("light") => Appearance::Light,
            Some("dark") => Appearance::Dark,
            _ => Appearance::System,
        }
    }

    pub fn set_appearance(&mut self, appearance: Appearance) -> io::Result<()> {
        let name = match appearance {
            Appearance::System => "system",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        };
        self.set("appearance", name.into())
    }

    /// Whether Neon looks for a newer version by itself. On until turned off.
    pub fn updates(&self) -> bool {
        self.values
            .get("updates")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    pub fn set_updates(&mut self, on: bool) -> io::Result<()> {
        self.set("updates", Value::Bool(on))
    }

    /// Whether a day has passed since Neon last found that it is the newest. A
    /// newer version that was found is looked up at each start, so it is offered again.
    pub fn check_is_due(&self, now: SystemTime) -> bool {
        let last = self.values.get("newest_at").and_then(Value::as_u64);
        last.is_none_or(|last| seconds(now).abs_diff(last) >= 24 * 60 * 60)
    }

    pub fn set_newest(&mut self, now: SystemTime) -> io::Result<()> {
        self.set("newest_at", seconds(now).into())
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

    pub fn skill_destinations(&self) -> Vec<String> {
        self.values
            .get("skill_destinations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn set_skill_destinations(&mut self, hosts: &[String]) -> io::Result<()> {
        self.set("skill_destinations", serde_json::json!(hosts))
    }

    pub fn agent_file(&self) -> Option<PathBuf> {
        self.values
            .get("agent_file")
            .and_then(Value::as_str)
            .map(PathBuf::from)
    }

    pub fn set_agent_file(&mut self, file: &Path) -> io::Result<()> {
        self.set(
            "agent_file",
            Value::String(
                file.to_str()
                    .ok_or(io::ErrorKind::InvalidFilename)?
                    .to_owned(),
            ),
        )
    }

    /// Configured Kamio server origin, if overridden (otherwise default `https://kamio.ink`).
    pub fn kamio_server(&self) -> Option<String> {
        self.values
            .get("kamio_server")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    pub fn set_kamio_server(&mut self, server: Option<&str>) -> io::Result<()> {
        match server.map(str::trim).filter(|s| !s.is_empty()) {
            Some(server) => self.set("kamio_server", Value::String(server.to_owned())),
            None => {
                self.values.remove("kamio_server");
                self.flush()
            }
        }
    }

    fn set(&mut self, key: &str, value: Value) -> io::Result<()> {
        self.values.insert(key.to_owned(), value);
        self.flush()
    }

    fn flush(&self) -> io::Result<()> {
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

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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
    fn browser_changes_wait_for_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut settings = Settings::read(file.clone());
        settings.set_embedded_browser(true).unwrap();
        assert!(settings.embedded_browser());
        assert!(!settings.clone().embedded_at_launch);
        assert!(Settings::read(file).embedded_at_launch);
    }

    #[test]
    fn the_appearance_is_remembered_and_follows_the_system_at_first() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut settings = Settings::read(file.clone());
        assert_eq!(settings.appearance(), Appearance::System);
        for choice in [Appearance::Dark, Appearance::Light, Appearance::System] {
            settings.set_appearance(choice).unwrap();
            assert_eq!(Settings::read(file.clone()).appearance(), choice);
        }
        fs::write(&file, r#"{"appearance": "sepia"}"#).unwrap();
        assert_eq!(Settings::read(file).appearance(), Appearance::System);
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
    fn a_newer_version_is_looked_for_once_a_day() {
        let day = Duration::from_secs(24 * 60 * 60);
        let now = SystemTime::now();
        let mut settings = Settings::default();
        assert!(settings.updates() && settings.check_is_due(now));
        settings.set_newest(now).unwrap();
        assert!(!settings.check_is_due(now + day / 2));
        assert!(settings.check_is_due(now + day));
        // A clock that was set back does not stop it.
        assert!(settings.check_is_due(now - day * 2));
    }

    #[test]
    fn deployment_sources_and_destinations_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let mut settings = Settings::read(file.clone());
        assert!(settings.skill_destinations().is_empty());
        assert!(settings.agent_file().is_none());
        let hosts = vec!["brickbook".to_owned(), "focus@vps".to_owned()];
        settings.set_skill_destinations(&hosts).unwrap();
        let instructions = dir.path().join("AGENT.md");
        settings.set_agent_file(&instructions).unwrap();
        let loaded = Settings::read(file);
        assert_eq!(loaded.skill_destinations(), hosts);
        assert_eq!(loaded.agent_file(), Some(instructions));
    }

    #[test]
    fn a_damaged_file_gives_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE), "{").unwrap();
        assert!(Settings::read(dir.path().join(FILE)).vim());
    }
}
