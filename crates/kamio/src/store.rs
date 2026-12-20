//! The session file, `client.json`, shared with the `kamio` command.
//!
//! It holds an object whose `servers` object maps each server to its session
//! token string (for full compatibility with `kamio-cli`), plus an optional
//! sibling `meta` object holding cached expiry and user info per server.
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

use crate::{SessionMeta, User};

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
        check_meta(&map)?;
        Ok(Self(map))
    }

    /// The session kept for `server`, if any.
    pub(crate) fn session(&self, server: &str) -> Option<&str> {
        self.servers()?.get(server)?.as_str()
    }

    /// Cached metadata for `server`, if any.
    pub(crate) fn meta(&self, server: &str) -> Option<SessionMeta> {
        let entry = self.meta_map()?.get(server)?.as_object()?;
        Some(SessionMeta {
            expires_at: entry.get("expires_at").and_then(Value::as_u64),
            user: entry.get("user").and_then(user_from_value),
        })
    }

    /// This document with `session` (and optional `meta`) kept for `server`.
    pub(crate) fn with_session(
        mut self,
        server: &str,
        session: &str,
        meta: Option<&SessionMeta>,
    ) -> Self {
        let servers = self
            .0
            .entry("servers")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(map) = servers.as_object_mut() {
            map.insert(server.into(), Value::String(session.into()));
        }
        if let Some(meta) = meta {
            self = self.with_meta(server, meta);
        }
        self
    }

    /// Updates only the cached metadata for `server`, leaving `servers` intact.
    pub(crate) fn with_meta(mut self, server: &str, meta: &SessionMeta) -> Self {
        let entry = meta_to_value(meta);
        let metas = self
            .0
            .entry("meta")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(map) = metas.as_object_mut() {
            map.insert(server.into(), entry);
        }
        self
    }

    /// Removes both the session and cached metadata for `server`.
    pub(crate) fn without_session(mut self, server: &str) -> Self {
        if let Some(map) = self.0.get_mut("servers").and_then(Value::as_object_mut) {
            map.remove(server);
        }
        if let Some(map) = self.0.get_mut("meta").and_then(Value::as_object_mut) {
            map.remove(server);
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

    fn meta_map(&self) -> Option<&Map<String, Value>> {
        self.0.get("meta")?.as_object()
    }
}

pub(crate) fn user_from_value(value: &Value) -> Option<User> {
    let map = value.as_object()?;
    let id = map.get("id")?.as_str()?.to_string();
    let opt_str = |key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some(User {
        id,
        name: opt_str("name"),
        email: opt_str("email"),
        admin: map
            .get("admin")
            .or_else(|| map.get("is_admin"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        paid: map.get("paid").and_then(Value::as_bool).unwrap_or(false),
    })
}

pub(crate) fn user_to_value(user: &User) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), Value::String(user.id.clone()));
    if let Some(name) = &user.name {
        map.insert("name".into(), Value::String(name.clone()));
    }
    if let Some(email) = &user.email {
        map.insert("email".into(), Value::String(email.clone()));
    }
    map.insert("admin".into(), Value::Bool(user.admin));
    map.insert("paid".into(), Value::Bool(user.paid));
    Value::Object(map)
}

fn meta_to_value(meta: &SessionMeta) -> Value {
    let mut map = Map::new();
    if let Some(expires_at) = meta.expires_at {
        map.insert("expires_at".into(), Value::from(expires_at));
    }
    if let Some(user) = &meta.user {
        map.insert("user".into(), user_to_value(user));
    }
    Value::Object(map)
}

/// `servers` may be missing, but if present every entry must be a session string.
fn check_servers(map: &Map<String, Value>) -> Result<(), String> {
    match map.get("servers") {
        None => Ok(()),
        Some(Value::Object(servers)) if servers.values().all(Value::is_string) => Ok(()),
        Some(_) => Err("the file is damaged".into()),
    }
}

/// `meta` may be missing, but if present it must be an object of objects.
fn check_meta(map: &Map<String, Value>) -> Result<(), String> {
    match map.get("meta") {
        None => Ok(()),
        Some(Value::Object(metas)) if metas.values().all(Value::is_object) => Ok(()),
        Some(_) => Err("the file is damaged".into()),
    }
}

/// Replaces `path` in one step, so a reader never sees half a file. The
/// temporary file is private from its first byte, because it holds a session.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
            r#"{"meta": []}"#,
            r#"{"meta": {"https://kamio.ink": "bad"}}"#,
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
        assert_eq!(document.meta("https://kamio.ink"), None);
    }

    #[test]
    fn meta_round_trips_alongside_string_server_token() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("client.json");
        let meta = SessionMeta {
            expires_at: Some(1_768_794_000),
            user: Some(User {
                id: "u1".into(),
                name: Some("Ada".into()),
                email: Some("ada@example.com".into()),
                admin: false,
                paid: true,
            }),
        };
        let doc = Document(Map::new()).with_session("https://kamio.ink", "tok", Some(&meta));
        doc.save(&path).unwrap();

        let reloaded = Document::load(&path).unwrap();
        assert_eq!(reloaded.session("https://kamio.ink"), Some("tok"));
        assert_eq!(reloaded.meta("https://kamio.ink"), Some(meta));

        let removed = reloaded.without_session("https://kamio.ink");
        assert_eq!(removed.session("https://kamio.ink"), None);
        assert_eq!(removed.meta("https://kamio.ink"), None);
    }

    #[test]
    fn failed_save_leaves_no_temporary_file() {
        let dir = tempdir().unwrap();
        // Renaming a file over a folder fails, after the temporary file exists.
        let target = dir.path().join("client.json");
        fs::create_dir(&target).unwrap();
        let document = Document(Map::new()).with_session("https://kamio.ink", "s", None);

        assert!(document.save(&target).is_err());
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![OsString::from("client.json")]);
    }
}
