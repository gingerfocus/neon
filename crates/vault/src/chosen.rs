//! Which folder is the vault. The app saves one, and everything else uses that one.

use std::path::PathBuf;

/// The file where the app keeps its settings, `vault` among them.
pub fn settings_file() -> Option<PathBuf> {
    let home = std::env::home_dir()?;
    let folder = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Neon")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
            .join("neon")
    };
    Some(folder.join("settings.json"))
}

/// The vault the user chose in the app, whether or not it is there now. `None`
/// until they choose one.
pub fn chosen_vault() -> Option<PathBuf> {
    let text = std::fs::read(settings_file()?).ok()?;
    let settings: serde_json::Value = serde_json::from_slice(&text).ok()?;
    Some(PathBuf::from(settings.get("vault")?.as_str()?))
}

/// The Kamio server configured in Neon's settings, if any.
pub fn chosen_kamio_server() -> Option<String> {
    let text = std::fs::read(settings_file()?).ok()?;
    let settings: serde_json::Value = serde_json::from_slice(&text).ok()?;
    settings
        .get("kamio_server")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
