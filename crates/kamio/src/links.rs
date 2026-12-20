//! Kamio Links (bookmarks tables) types and API calls.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{Client, Error, QUICK_TIMEOUT, Result, not_understood};

const LINKS_REPLY_LIMIT: u64 = 16 * 1024 * 1024;

/// One bookmark row inside a Kamio Links table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRow {
    #[serde(default)]
    pub title: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub created: i64,
}

/// A Links table with its rows. Single-table replies omit `id`, so callers fill it in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Table {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub revision: i64,
    #[serde(default)]
    pub rows: Vec<LinkRow>,
}

impl Client {
    /// Fetches all Links tables and rows in one round trip.
    pub fn links_all(&self) -> Result<Vec<Table>> {
        let reply = self.authed(
            "GET",
            "/api/v1/priv/links/all",
            None,
            QUICK_TIMEOUT,
            LINKS_REPLY_LIMIT,
        )?;
        serde_json::from_slice(&reply.body).map_err(|_| not_understood(reply.status))
    }

    /// Creates a new Links table.
    pub fn links_create_table(&self, name: &str) -> Result<Table> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid("table name is empty"));
        }
        let body = json!({ "name": trimmed }).to_string();
        let reply = self.authed_json("POST", "/api/v1/priv/links/tables", &body)?;
        serde_json::from_slice(&reply.body).map_err(|_| not_understood(reply.status))
    }

    /// Deletes a Links table at `revision`.
    pub fn links_delete_table(&self, id: &str, revision: i64) -> Result<()> {
        check_id(id)?;
        let body = json!({ "revision": revision }).to_string();
        let path = format!("/api/v1/priv/links/tables/{id}");
        match self.authed_json("DELETE", &path, &body) {
            Ok(_) | Err(Error::NotFound(_)) => Ok(()),
            Err(err) => Err(err),
        }
    }

    /// Appends (or prepends) one row via `POST /api/v1/priv/links/tables/{id}/rows`.
    pub fn links_add_row(&self, table_id: &str, row: &LinkRow, prepend: bool) -> Result<Table> {
        check_id(table_id)?;
        let mut payload = json!({ "row": row });
        if prepend {
            payload["prepend"] = json!(true);
        }
        let path = format!("/api/v1/priv/links/tables/{table_id}/rows");
        let reply = self.authed_json("POST", &path, &payload.to_string())?;
        parse_table(&reply.body, reply.status, table_id)
    }

    /// Deletes one row via `DELETE /api/v1/priv/links/tables/{id}/rows`.
    pub fn links_delete_row(
        &self,
        table_id: &str,
        target: &str,
        created: Option<i64>,
    ) -> Result<Table> {
        check_id(table_id)?;
        let mut payload = json!({ "target": target });
        if let Some(created) = created {
            payload["created"] = json!(created);
        }
        let path = format!("/api/v1/priv/links/tables/{table_id}/rows");
        let reply = self.authed_json("DELETE", &path, &payload.to_string())?;
        parse_table(&reply.body, reply.status, table_id)
    }
}

fn check_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then_some(())
        .ok_or(Error::Invalid("the table id is not valid"))
}

fn parse_table(body: &[u8], status: u16, fallback_id: &str) -> Result<Table> {
    let mut table: Table = serde_json::from_slice(body).map_err(|_| not_understood(status))?;
    if table.id.is_empty() {
        table.id = fallback_id.to_string();
    }
    Ok(table)
}
