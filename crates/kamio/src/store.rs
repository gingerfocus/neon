//! The session file, `client.json`, shared with the `kamio` command.
//!
//! It holds an object whose `servers` object maps each server to its session.
//! Anything else in the file belongs to other programs, so it is written back.

use serde_json::{Map, Value};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process,
};

/// The whole file as it was read.
pub(crate) struct Document(Map<String, Value>);

impl Document {
    /// A missing file is an empty document. A damaged one is an error, so that
    /// it is never overwritten.
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self(Map::new())),
            Err(e) => return Err(e.to_string()),
        };
        let Ok(Value::Object(map)) = serde_json::from_str(&text) else {
            return Err("the file is damaged".into());
        };
        check_servers(&map)?;
        Ok(Self(map))
    }

    /// The session kept for `server`, if any.
    pub(crate) fn session(&self, server: &str) -> Option<&str> {
        self.servers()?.get(server)?.as_str()
    }

    /// This document with `session` kept for `server`.
    pub(crate) fn with_session(mut self, server: &str, session: &str) -> Self {
        let servers = self
            .0
            .entry("servers")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(map) = servers.as_object_mut() {
            map.insert(server.into(), Value::String(session.into()));
        }
        self
    }

    /// Replaces the file at `path` with this document.
    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        let mut bytes = serde_json::to_vec_pretty(&self.0).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        write_private(path, &bytes).map_err(|e| e.to_string())
    }

    fn servers(&self) -> Option<&Map<String, Value>> {
        self.0.get("servers")?.as_object()
    }
}

/// `servers` may be missing, but if present every entry must be a session.
fn check_servers(map: &Map<String, Value>) -> Result<(), String> {
    match map.get("servers") {
        None => Ok(()),
        Some(Value::Object(servers)) if servers.values().all(Value::is_string) => Ok(()),
        Some(_) => Err("the file is damaged".into()),
    }
}

/// Replaces `path` in one step, so a reader never sees half a file. The
/// temporary file is private from its first byte, because it holds a session.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = temporary_path(path);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, path));
    if result.is_err() {
        // Never leave a copy of the session behind.
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Unique per process, so two programs writing at once do not share a file.
fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(format!(".{}.tmp", process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn damaged_file_shapes_are_refused() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("client.json");
        for text in [
            "not json",
            "[]",
            r#"{"servers": []}"#,
            r#"{"servers": {"https://kamio.ink": 7}}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert!(Document::load(&path).is_err(), "accepted {text}");
        }
    }

    #[test]
    fn missing_file_is_an_empty_document() {
        let dir = tempdir().unwrap();
        let document = Document::load(&dir.path().join("none.json")).unwrap();
        assert_eq!(document.session("https://kamio.ink"), None);
    }

    #[test]
    fn failed_save_leaves_no_temporary_file() {
        let dir = tempdir().unwrap();
        // Renaming a file over a folder fails, after the temporary file exists.
        let target = dir.path().join("client.json");
        fs::create_dir(&target).unwrap();
        let document = Document(Map::new()).with_session("https://kamio.ink", "s");

        assert!(document.save(&target).is_err());
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![OsString::from("client.json")]);
    }
}
