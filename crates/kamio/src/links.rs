//! Kamio Links (bookmarks tables) types, API calls, and local cache.

use serde_json::{Map, Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    Client, Error, QUICK_TIMEOUT, Reply, Result, agent, bearer_header, failure, not_understood,
    offline, store,
};

const LINKS_REPLY_LIMIT: u64 = 16 * 1024 * 1024;
const CACHE_FILENAME: &str = "links-cache.json";

/// Summary metadata for a Kamio Links table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableSummary {
    pub id: String,
    pub count: usize,
    pub name: String,
    pub revision: i64,
    pub published: bool,
    pub tv_channel: Option<i64>,
    pub tv_color: Option<String>,
    pub search_mode: Option<String>,
    pub crawl_depth: Option<i64>,
    pub max_pages: Option<i64>,
}

/// One bookmark row inside a Kamio Links table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkRow {
    pub title: String,
    pub target: String,
    pub public_path: Option<String>,
    pub creator: Option<String>,
    /// Duration in seconds (`0` when unset).
    pub duration: i64,
    pub uploaded: Option<String>,
    pub tags: Vec<String>,
    pub notes: Option<String>,
    pub unavailable: bool,
    pub created: i64,
}

/// A Links table with its rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub meta: TableSummary,
    pub rows: Vec<LinkRow>,
}

/// Reply from `GET /api/v1/priv/links/all` with conditional `ETag`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchAll {
    NotModified,
    Updated {
        tables: Vec<Table>,
        etag: Option<String>,
    },
}

/// Reply from `GET /api/v1/priv/links/tables/{id}` with conditional `ETag`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchTable {
    NotModified,
    Updated {
        table: Box<Table>,
        etag: Option<String>,
    },
}

/// Cached Links snapshot kept beside `client.json` (outside any git vault).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CachedLinks {
    pub etag: Option<String>,
    pub tables: Vec<Table>,
}

impl Client {
    /// Where the local Links cache lives for this client.
    pub fn links_cache_path(&self) -> PathBuf {
        self.store.with_file_name(CACHE_FILENAME)
    }

    /// Loads the cached Links snapshot for this client's server, if any.
    pub fn load_links_cache(&self) -> Option<CachedLinks> {
        load_cache(&self.links_cache_path(), &self.server)
    }

    /// Saves the Links snapshot for this client's server.
    pub fn save_links_cache(&self, tables: &[Table], etag: Option<&str>) -> Result<()> {
        save_cache(&self.links_cache_path(), &self.server, tables, etag)
            .map_err(|e| Error::Store(format!("{}: {e}", self.links_cache_path().display())))
    }

    /// Fetches all Links tables and rows in one round trip.
    pub fn links_all(&self, if_none_match: Option<&str>) -> Result<FetchAll> {
        let session = self.signed_in_session()?;
        let mut req = agent(QUICK_TIMEOUT)
            .get(self.url("/api/v1/priv/links/all"))
            .header("Authorization", bearer_header(&session));
        if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("If-None-Match", etag);
        }
        let response = req.call().map_err(offline)?;
        let reply = Reply::limited(response, LINKS_REPLY_LIMIT)?;
        if reply.status == 304 {
            return Ok(FetchAll::NotModified);
        }
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        let fail = || not_understood(reply.status);
        let value: Value = serde_json::from_slice(&reply.body).map_err(|_| fail())?;
        let arr = value.as_array().ok_or_else(fail)?;
        let tables = arr
            .iter()
            .map(|v| table_from_value(v, None))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(fail)?;
        Ok(FetchAll::Updated {
            tables,
            etag: reply.etag,
        })
    }

    /// Fetches one Links table by ID with optional `If-None-Match`.
    pub fn links_table(&self, id: &str, if_none_match: Option<&str>) -> Result<FetchTable> {
        check_id(id)?;
        let session = self.signed_in_session()?;
        let mut req = agent(QUICK_TIMEOUT)
            .get(self.url(&format!("/api/v1/priv/links/tables/{id}")))
            .header("Authorization", bearer_header(&session));
        if let Some(etag) = if_none_match.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("If-None-Match", etag);
        }
        let response = req.call().map_err(offline)?;
        let reply = Reply::limited(response, LINKS_REPLY_LIMIT)?;
        if reply.status == 304 {
            return Ok(FetchTable::NotModified);
        }
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        let table = parse_table(&reply, Some(id))?;
        Ok(FetchTable::Updated {
            table: Box::new(table),
            etag: reply.etag,
        })
    }

    /// Creates a new Links table.
    pub fn links_create_table(&self, name: &str) -> Result<TableSummary> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(Error::Server {
                status: 400,
                message: "table name is empty".into(),
            });
        }
        let session = self.signed_in_session()?;
        let body = json!({ "name": trimmed }).to_string();
        let response = agent(QUICK_TIMEOUT)
            .post(self.url("/api/v1/priv/links/tables"))
            .header("Authorization", bearer_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(offline)?;
        let reply = Reply::read(response)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        let fail = || not_understood(reply.status);
        let value: Value = serde_json::from_slice(&reply.body).map_err(|_| fail())?;
        summary_from_value(&value, None).ok_or_else(fail)
    }

    /// Replaces a Links table using optimistic concurrency (`table.meta.revision`).
    pub fn links_put_table(&self, table: &Table) -> Result<Table> {
        check_id(&table.meta.id)?;
        let session = self.signed_in_session()?;
        let body = table_to_value(table).to_string();
        let response = agent(QUICK_TIMEOUT)
            .put(self.url(&format!("/api/v1/priv/links/tables/{}", table.meta.id)))
            .header("Authorization", bearer_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(offline)?;
        let reply = Reply::limited(response, LINKS_REPLY_LIMIT)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        parse_table(&reply, Some(&table.meta.id))
    }

    /// Deletes a Links table at `revision`.
    pub fn links_delete_table(&self, id: &str, revision: i64) -> Result<()> {
        check_id(id)?;
        let session = self.signed_in_session()?;
        let body = json!({ "revision": revision }).to_string();
        let response = agent(QUICK_TIMEOUT)
            .delete(self.url(&format!("/api/v1/priv/links/tables/{id}")))
            .header("Authorization", bearer_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .force_send_body()
            .send(body)
            .map_err(offline)?;
        let reply = Reply::read(response)?;
        if reply.is_success() || reply.status == 404 {
            Ok(())
        } else {
            Err(failure(&reply, &[session.0.as_str()]))
        }
    }

    /// Appends (or prepends) one row via `POST /api/v1/priv/links/tables/{id}/rows`.
    /// Falls back to `GET` + `PUT` only if the server answers `405 Method Not Allowed`.
    pub fn links_add_row(
        &self,
        table_id: &str,
        row: &LinkRow,
        expected_revision: Option<i64>,
        prepend: bool,
    ) -> Result<Table> {
        check_id(table_id)?;
        let session = self.signed_in_session()?;
        let mut payload = Map::new();
        payload.insert("row".into(), row_to_value(row));
        if let Some(rev) = expected_revision {
            payload.insert("expected_revision".into(), Value::from(rev));
        }
        if prepend {
            payload.insert("prepend".into(), Value::Bool(true));
        }
        let body = Value::Object(payload).to_string();
        let response = agent(QUICK_TIMEOUT)
            .post(self.url(&format!("/api/v1/priv/links/tables/{table_id}/rows")))
            .header("Authorization", bearer_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(offline)?;
        let reply = Reply::limited(response, LINKS_REPLY_LIMIT)?;
        if reply.status == 405 {
            return self.links_add_row_fallback(table_id, row, expected_revision, prepend);
        }
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        parse_table(&reply, Some(table_id))
    }

    fn links_add_row_fallback(
        &self,
        table_id: &str,
        row: &LinkRow,
        expected_revision: Option<i64>,
        prepend: bool,
    ) -> Result<Table> {
        let FetchTable::Updated { mut table, .. } = self.links_table(table_id, None)? else {
            return Err(not_understood(304));
        };
        if let Some(expected) = expected_revision
            && table.meta.revision != expected
        {
            return Err(Error::Conflict("table changed on Kamio".into()));
        }
        if prepend {
            table.rows.insert(0, row.clone());
        } else {
            table.rows.push(row.clone());
        }
        self.links_put_table(&table)
    }

    /// Updates one row via `PATCH /api/v1/priv/links/tables/{id}/rows`.
    pub fn links_patch_row(
        &self,
        table_id: &str,
        match_target: &str,
        match_created: Option<i64>,
        row: &LinkRow,
        expected_revision: Option<i64>,
    ) -> Result<Table> {
        check_id(table_id)?;
        let session = self.signed_in_session()?;
        let mut payload = Map::new();
        payload.insert("match_target".into(), Value::String(match_target.into()));
        if let Some(created) = match_created {
            payload.insert("match_created".into(), Value::from(created));
        }
        payload.insert("row".into(), row_to_value(row));
        if let Some(rev) = expected_revision {
            payload.insert("expected_revision".into(), Value::from(rev));
        }
        let body = Value::Object(payload).to_string();
        let response = agent(QUICK_TIMEOUT)
            .patch(self.url(&format!("/api/v1/priv/links/tables/{table_id}/rows")))
            .header("Authorization", bearer_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(offline)?;
        let reply = Reply::limited(response, LINKS_REPLY_LIMIT)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        parse_table(&reply, Some(table_id))
    }

    /// Deletes one row via `DELETE /api/v1/priv/links/tables/{id}/rows`.
    pub fn links_delete_row(
        &self,
        table_id: &str,
        target: &str,
        created: Option<i64>,
        expected_revision: Option<i64>,
    ) -> Result<Table> {
        check_id(table_id)?;
        let session = self.signed_in_session()?;
        let mut payload = Map::new();
        payload.insert("target".into(), Value::String(target.into()));
        if let Some(created) = created {
            payload.insert("created".into(), Value::from(created));
        }
        if let Some(rev) = expected_revision {
            payload.insert("expected_revision".into(), Value::from(rev));
        }
        let body = Value::Object(payload).to_string();
        let response = agent(QUICK_TIMEOUT)
            .delete(self.url(&format!("/api/v1/priv/links/tables/{table_id}/rows")))
            .header("Authorization", bearer_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .force_send_body()
            .send(body)
            .map_err(offline)?;
        let reply = Reply::limited(response, LINKS_REPLY_LIMIT)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        parse_table(&reply, Some(table_id))
    }

    /// Imports 1..=20 URLs into a Links table.
    pub fn links_import_urls(&self, table_id: &str, urls: &[String]) -> Result<Value> {
        check_id(table_id)?;
        if urls.is_empty() || urls.len() > 20 {
            return Err(Error::Server {
                status: 400,
                message: "provide between 1 and 20 URLs to import".into(),
            });
        }
        let session = self.signed_in_session()?;
        let body = json!({ "urls": urls }).to_string();
        let response = agent(QUICK_TIMEOUT)
            .post(self.url(&format!("/api/v1/priv/links/tables/{table_id}/import")))
            .header("Authorization", bearer_header(&session))
            .header("Origin", self.server.as_str())
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(offline)?;
        let reply = Reply::limited(response, LINKS_REPLY_LIMIT)?;
        if !reply.is_success() {
            return Err(failure(&reply, &[session.0.as_str()]));
        }
        serde_json::from_slice(&reply.body).map_err(|_| not_understood(reply.status))
    }
}

fn check_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(Error::Server {
            status: 0,
            message: "the table id is not valid".into(),
        })
    }
}

fn parse_table(reply: &Reply, fallback_id: Option<&str>) -> Result<Table> {
    let fail = || not_understood(reply.status);
    let value: Value = serde_json::from_slice(&reply.body).map_err(|_| fail())?;
    table_from_value(&value, fallback_id).ok_or_else(fail)
}

fn opt_string(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn summary_from_value(value: &Value, fallback_id: Option<&str>) -> Option<TableSummary> {
    let map = value.as_object()?;
    let id = map
        .get("id")
        .and_then(Value::as_str)
        .or(fallback_id)?
        .to_string();
    let name = map.get("name").and_then(Value::as_str)?.to_string();
    let count = map
        .get("count")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    Some(TableSummary {
        id,
        count,
        name,
        revision: map.get("revision").and_then(Value::as_i64).unwrap_or(0),
        published: map
            .get("published")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tv_channel: map.get("tv_channel").and_then(Value::as_i64),
        tv_color: opt_string(map, "tv_color"),
        search_mode: opt_string(map, "search_mode"),
        crawl_depth: map.get("crawl_depth").and_then(Value::as_i64),
        max_pages: map.get("max_pages").and_then(Value::as_i64),
    })
}

fn row_from_value(value: &Value) -> Option<LinkRow> {
    let map = value.as_object()?;
    let target = map.get("target").and_then(Value::as_str)?.to_string();
    let title = map
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let tags = match map.get("tags") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    Some(LinkRow {
        title,
        target,
        public_path: opt_string(map, "public_path"),
        creator: opt_string(map, "creator"),
        duration: map.get("duration").and_then(Value::as_i64).unwrap_or(0),
        uploaded: opt_string(map, "uploaded"),
        tags,
        notes: opt_string(map, "notes"),
        unavailable: map
            .get("unavailable")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        created: map.get("created").and_then(Value::as_i64).unwrap_or(0),
    })
}

fn table_from_value(value: &Value, fallback_id: Option<&str>) -> Option<Table> {
    let map = value.as_object()?;
    let meta_source = map.get("meta").filter(|v| v.is_object()).unwrap_or(value);
    let mut meta = summary_from_value(meta_source, fallback_id)?;
    let rows = match map.get("rows") {
        Some(Value::Array(items)) => items.iter().filter_map(row_from_value).collect::<Vec<_>>(),
        None => Vec::new(),
        Some(_) => return None,
    };
    if meta.count == 0 && !rows.is_empty() {
        meta.count = rows.len();
    }
    Some(Table { meta, rows })
}

fn row_to_value(row: &LinkRow) -> Value {
    let mut map = Map::new();
    map.insert("title".into(), Value::String(row.title.clone()));
    map.insert("target".into(), Value::String(row.target.clone()));
    if let Some(p) = &row.public_path {
        map.insert("public_path".into(), Value::String(p.clone()));
    }
    if let Some(c) = &row.creator {
        map.insert("creator".into(), Value::String(c.clone()));
    }
    map.insert("duration".into(), Value::from(row.duration));
    if let Some(u) = &row.uploaded {
        map.insert("uploaded".into(), Value::String(u.clone()));
    }
    map.insert(
        "tags".into(),
        Value::Array(row.tags.iter().cloned().map(Value::String).collect()),
    );
    if let Some(n) = &row.notes {
        map.insert("notes".into(), Value::String(n.clone()));
    }
    map.insert("unavailable".into(), Value::Bool(row.unavailable));
    map.insert("created".into(), Value::from(row.created));
    Value::Object(map)
}

fn table_to_value(table: &Table) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), Value::String(table.meta.id.clone()));
    map.insert("count".into(), Value::from(table.rows.len()));
    map.insert("name".into(), Value::String(table.meta.name.clone()));
    map.insert("revision".into(), Value::from(table.meta.revision));
    map.insert("published".into(), Value::Bool(table.meta.published));
    if let Some(v) = table.meta.tv_channel {
        map.insert("tv_channel".into(), Value::from(v));
    }
    if let Some(v) = &table.meta.tv_color {
        map.insert("tv_color".into(), Value::String(v.clone()));
    }
    if let Some(v) = &table.meta.search_mode {
        map.insert("search_mode".into(), Value::String(v.clone()));
    }
    if let Some(v) = table.meta.crawl_depth {
        map.insert("crawl_depth".into(), Value::from(v));
    }
    if let Some(v) = table.meta.max_pages {
        map.insert("max_pages".into(), Value::from(v));
    }
    map.insert(
        "rows".into(),
        Value::Array(table.rows.iter().map(row_to_value).collect()),
    );
    Value::Object(map)
}

fn load_cache(path: &Path, server: &str) -> Option<CachedLinks> {
    let text = fs::read_to_string(path).ok()?;
    let Value::Object(root) = serde_json::from_str(&text).ok()? else {
        return None;
    };
    let entry = root.get("servers")?.get(server)?.as_object()?;
    let etag = entry
        .get("etag")
        .and_then(Value::as_str)
        .map(str::to_string);
    let tables = entry
        .get("tables")?
        .as_array()?
        .iter()
        .map(|v| table_from_value(v, None))
        .collect::<Option<Vec<_>>>()?;
    Some(CachedLinks { etag, tables })
}

fn save_cache(path: &Path, server: &str, tables: &[Table], etag: Option<&str>) -> io::Result<()> {
    let mut root: Map<String, Value> = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let servers = root
        .entry("servers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(map) = servers.as_object_mut() else {
        *servers = Value::Object(Map::new());
        return save_cache(path, server, tables, etag);
    };
    let mut entry = Map::new();
    if let Some(etag) = etag {
        entry.insert("etag".into(), Value::String(etag.to_string()));
    }
    entry.insert(
        "tables".into(),
        Value::Array(tables.iter().map(table_to_value).collect()),
    );
    map.insert(server.to_string(), Value::Object(entry));
    let mut bytes = serde_json::to_vec_pretty(&root).map_err(io::Error::other)?;
    bytes.push(b'\n');
    store::write_private(path, &bytes)
}
