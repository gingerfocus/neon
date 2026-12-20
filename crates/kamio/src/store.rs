//! The session file, `client.json`, shared with the `kamio` command.
//!
//! `servers` maps each origin to its session token string. An optional sibling
//! `meta` object holds cached expiry and user info per origin. Unknown keys and
//! other servers are preserved.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process,
};

/// Account details returned by Kamio auth responses.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub paid: bool,
}

/// Cached session metadata stored alongside `servers` in `client.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
}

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
        match map.get("servers") {
            None => Ok(Self(map)),
            Some(Value::Object(servers)) if servers.values().all(Value::is_string) => Ok(Self(map)),
            Some(_) => Err("the file is damaged".into()),
        }
    }

    pub(crate) fn session(&self, server: &str) -> Option<&str> {
        self.0.get("servers")?.as_object()?.get(server)?.as_str()
    }

    pub(crate) fn meta(&self, server: &str) -> Option<SessionMeta> {
        let entry = self.0.get("meta")?.as_object()?.get(server)?;
        serde_json::from_value(entry.clone()).ok()
    }

    pub(crate) fn with_session(mut self, server: &str, session: &str, meta: &SessionMeta) -> Self {
        let servers = self
            .0
            .entry("servers")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(map) = servers.as_object_mut() {
            map.insert(server.into(), Value::String(session.into()));
        }
        if let Ok(entry) = serde_json::to_value(meta) {
            let metas = self
                .0
                .entry("meta")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(map) = metas.as_object_mut() {
                map.insert(server.into(), entry);
            }
        }
        self
    }

    pub(crate) fn without_session(mut self, server: &str) -> Self {
        for key in ["servers", "meta"] {
            if let Some(map) = self.0.get_mut(key).and_then(Value::as_object_mut) {
                map.remove(server);
            }
        }
        self
    }

    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        let mut bytes = serde_json::to_vec_pretty(&self.0).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        write_private(path, &bytes).map_err(|e| e.to_string())
    }
}

/// Replaces `path` atomically with `0o600` permissions from the first byte.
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
        let _ = fs::remove_file(&temporary);
    }
    result
}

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
        Document(Map::new())
            .with_session("https://kamio.ink", "tok", &meta)
            .save(&path)
            .unwrap();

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
        let target = dir.path().join("client.json");
        fs::create_dir(&target).unwrap();
        let doc =
            Document(Map::new()).with_session("https://kamio.ink", "s", &SessionMeta::default());

        assert!(doc.save(&target).is_err());
        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![OsString::from("client.json")]);
    }
}
