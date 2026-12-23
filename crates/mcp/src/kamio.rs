//! Kamio MCP tools: account status, Links bookmarks, and publishing HTML pages. Also
//! the private copy that goes with what an agent puts in the inbox.

use std::{
    fs::File,
    time::{SystemTime, UNIX_EPOCH},
};

use neon_kamio::{Client, LinkRow, Table};
use neon_vault::{Address, NotePath, PrivateCopy, Revision, Vault, document, page};
use serde_json::{Map, Value, json};

use crate::tools::{Args, Failed, Outcome, annotations, resolve, tool};

pub fn is_kamio_only(name: &str) -> bool {
    matches!(
        name,
        "kamio_status" | "kamio_links_list" | "kamio_links_add" | "kamio_links_delete"
    ) || crate::factory::is_factory(name)
}

pub fn definitions() -> Vec<Value> {
    vec![
        tool(
            "kamio_status",
            "Check Kamio status",
            "Reports the configured Kamio server, whether Neon is signed in, cached session expiry, and account details from whoami when online.",
            json!({}),
            &[],
            annotations(true, false, true, true),
        ),
        tool(
            "kamio_links_list",
            "List Kamio bookmarks",
            "Lists Kamio Links bookmark tables and their rows. Pass `table` (table id or name) to show only one table.",
            json!({
                "table": {"type": "string", "description": "Optional table id or name."},
            }),
            &[],
            annotations(true, false, true, true),
        ),
        tool(
            "kamio_links_add",
            "Add a Kamio bookmark",
            "Adds a bookmark row to a Kamio Links table (matching table id or name).",
            json!({
                "table": {"type": "string", "description": "Table id or name."},
                "url": {"type": "string", "description": "Bookmark target URL."},
                "title": {"type": "string", "description": "Display title (defaults to the URL)."},
                "tags": {"type": "array", "items": {"type": "string"}, "description": "Optional tags."},
                "notes": {"type": "string", "description": "Optional notes."},
                "prepend": {"type": "boolean", "default": false, "description": "Insert at the top of the table."},
            }),
            &["table", "url"],
            annotations(false, false, false, true),
        ),
        tool(
            "kamio_links_delete",
            "Delete a Kamio bookmark",
            "Deletes a bookmark row from a Kamio Links table by URL (and optional created timestamp).",
            json!({
                "table": {"type": "string", "description": "Table id or name."},
                "url": {"type": "string", "description": "Bookmark target URL to remove."},
                "created": {"type": "integer", "description": "Optional row created timestamp (epoch ms) to disambiguate duplicates."},
            }),
            &["table", "url"],
            annotations(false, true, false, true),
        ),
        tool(
            "kamio_publish_page",
            "Publish an HTML note to Kamio",
            "Publishes a vault HTML page to Kamio, records its URL in .neon/published.json, and optionally adds it to a Kamio Links bookmark table.",
            json!({
                "note": {"type": "string", "description": "The HTML note's name or path in the vault."},
                "table": {"type": "string", "description": "Optional Kamio Links table id or name to bookmark the published URL in."},
            }),
            &["note"],
            annotations(false, false, false, true),
        ),
    ]
}

pub fn default_client() -> Result<Client, Failed> {
    // Tests must not find the user's account.
    if cfg!(test) {
        return Err(Failed("there is no Kamio account in tests".into()));
    }
    let server = neon_vault::chosen_kamio_server();
    Client::for_server(server.as_deref())
        .ok_or_else(|| Failed("Kamio session storage is unavailable (no home directory).".into()))
}

pub fn call_only(client: &Client, name: &str, arguments: &Map<String, Value>) -> Outcome {
    match name {
        "kamio_status" => status(client, arguments),
        "kamio_links_list" => links_list(client, arguments),
        "kamio_links_add" => links_add(client, arguments),
        "kamio_links_delete" => links_delete(client, arguments),
        _ => crate::factory::call(client, name, arguments),
    }
}

pub fn status(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let _args = Args::new(arguments, &[])?;
    let mut lines = vec![format!("server: {}", client.server())];
    if !client.signed_in() {
        lines.push("signed_in: false".into());
        return Ok(vec![lines.join("\n")]);
    }
    lines.push("signed_in: true".into());
    let meta = client.session_meta();
    if let Some(expires_at) = meta.as_ref().and_then(|m| m.expires_at) {
        lines.push(format!("expires_at: {expires_at}"));
    }
    match client.whoami() {
        Ok(user) => {
            lines.push(format!("user_id: {}", user.id));
            if let Some(name) = user
                .name
                .or_else(|| meta.as_ref()?.user.as_ref()?.name.clone())
            {
                lines.push(format!("name: {name}"));
            }
            if let Some(email) = user
                .email
                .or_else(|| meta.as_ref()?.user.as_ref()?.email.clone())
            {
                lines.push(format!("email: {email}"));
            }
            lines.push(format!("admin: {}", user.admin));
            lines.push(format!("paid: {}", user.paid));
        }
        Err(err) => {
            if let Some(user) = meta.and_then(|m| m.user) {
                lines.push(format!("cached_user_id: {}", user.id));
            }
            lines.push(format!("whoami_error: {err}"));
        }
    }
    Ok(vec![lines.join("\n")])
}

pub fn links_list(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(arguments, &["table"])?;
    let tables = client.links_all().map_err(|e| Failed(e.to_string()))?;
    let selected: Vec<&Table> = match args.optional_text("table")? {
        None => tables.iter().collect(),
        Some(needle) => vec![find_table(&tables, needle)?],
    };
    if selected.is_empty() {
        return Ok(vec!["No Kamio bookmark tables yet.".into()]);
    }
    let out: Vec<String> = selected
        .into_iter()
        .map(|table| {
            let mut lines = vec![format!(
                "{} (id: {}, {} links, rev {})",
                table.name,
                table.id,
                table.rows.len(),
                table.revision
            )];
            for row in &table.rows {
                let title = if row.title.is_empty() {
                    &row.target
                } else {
                    &row.title
                };
                let mut line = format!("- {title} — {}", row.target);
                if !row.tags.is_empty() {
                    line.push_str(&format!(" [{}]", row.tags.join(", ")));
                }
                if row.created > 0 {
                    line.push_str(&format!(" (created: {})", row.created));
                }
                lines.push(line);
            }
            lines.join("\n")
        })
        .collect();
    Ok(vec![out.join("\n\n")])
}

pub fn links_add(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(
        arguments,
        &["table", "url", "title", "tags", "notes", "prepend"],
    )?;
    let url = args.text("url")?.trim();
    if url.is_empty() {
        return Err(Failed("`url` is blank.".into()));
    }
    let title = args
        .optional_text("title")?
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(url);
    let prepend = match arguments.get("prepend") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(Failed("`prepend` must be true or false".into())),
    };
    let tables = client.links_all().map_err(|e| Failed(e.to_string()))?;
    let table = find_table(&tables, args.text("table")?)?;
    let row = LinkRow {
        title: title.to_string(),
        target: url.to_string(),
        tags: args.strings("tags")?,
        notes: args
            .optional_text("notes")?
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        created: now_ms(),
        ..LinkRow::default()
    };
    let updated = client
        .links_add_row(&table.id, &row, prepend)
        .map_err(|e| Failed(e.to_string()))?;
    Ok(vec![format!(
        "Added {} to {} (id: {}, {} links, rev {}).",
        row.target,
        updated.name,
        updated.id,
        updated.rows.len(),
        updated.revision
    )])
}

pub fn links_delete(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(arguments, &["table", "url", "created"])?;
    let url = args.text("url")?.trim();
    let created = match arguments.get("created") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| Failed("`created` must be an integer epoch ms".into()))
            .map(Some)?,
        Some(_) => return Err(Failed("`created` must be an integer epoch ms".into())),
    };
    let tables = client.links_all().map_err(|e| Failed(e.to_string()))?;
    let table = find_table(&tables, args.text("table")?)?;
    let updated = client
        .links_delete_row(&table.id, url, created)
        .map_err(|e| Failed(e.to_string()))?;
    Ok(vec![format!(
        "Removed {url} from {} (id: {}, {} links, rev {}).",
        updated.name,
        updated.id,
        updated.rows.len(),
        updated.revision
    )])
}

pub fn publish_page(vault: &Vault, client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(arguments, &["note", "table"])?;
    let path: NotePath = resolve(vault, args.text("note")?)?;
    if !path.is_html() {
        return Err(Failed(format!(
            "{path} is not an HTML page; only .html notes can be published to Kamio."
        )));
    }
    // Resolve the bookmark table BEFORE publishing so a bad table name never uploads blindly.
    let target_table = match args.optional_text("table")? {
        Some(table_ref) => {
            let tables = client.links_all().map_err(|e| Failed(e.to_string()))?;
            let found = find_table(&tables, table_ref)?;
            Some((found.id.clone(), found.name.clone()))
        }
        None => None,
    };
    let file = vault.read(&path)?;
    let html = page(&file.text);
    let rev = Revision::of(html);
    let published = client.publish(html).map_err(|e| Failed(e.to_string()))?;
    vault
        .keep_address(
            &path,
            Address {
                name: published.filename.clone(),
                url: published.url.clone(),
                text: rev,
            },
        )
        .map_err(|e| {
            Failed(format!(
                "Published to {}, but saving the address failed: {e}",
                published.url
            ))
        })?;
    let mut lines = vec![
        format!("path: {path}"),
        format!("filename: {}", published.filename),
        format!("url: {}", published.url),
    ];
    if let Some((table_id, _)) = target_table {
        let row = LinkRow {
            title: path.name().to_string(),
            target: published.url.clone(),
            created: now_ms(),
            ..LinkRow::default()
        };
        let updated = client.links_add_row(&table_id, &row, true).map_err(|e| {
            Failed(format!(
                "Published to {}, but bookmarking failed: {e}",
                published.url
            ))
        })?;
        lines.push(format!(
            "bookmarked_in: {} (id: {}, rev {})",
            updated.name, updated.id, updated.revision
        ));
    }
    Ok(vec![lines.join("\n")])
}

/// Keeps other calls from replacing private copies until the result drops. It is taken
/// before the document is saved, so the last one saved is also the last one uploaded.
/// Signed out there is no upload, and nothing to wait for.
pub fn turn(vault: &Vault, client: &Result<Client, Failed>) -> Result<Option<File>, Failed> {
    match client {
        Ok(client) if client.signed_in() => Ok(Some(vault.lock_private()?)),
        _ => Ok(None),
    }
}

/// Puts a document that is in the vault already on Kamio, for its owner only, and says
/// how that went. The caller must hold the [`turn`]. `before` is the text an update replaced; a new document has none.
///
/// This never makes anything public, and never fails the tool call: the document is
/// saved, so an agent that was told of a failure would only publish it again.
pub fn copy_privately(
    vault: &Vault,
    client: Result<Client, Failed>,
    path: &NotePath,
    before: Option<&Revision>,
) -> String {
    let uploaded = client.and_then(|client| upload(vault, &client, path, before));
    uploaded.unwrap_or_else(|Failed(why)| {
        format!(
            "kamio: NOT copied to Kamio; this version is saved only on this computer. \
             Reason: {why}. Tell the owner, and do not publish it again."
        )
    })
}

fn upload(
    vault: &Vault,
    client: &Client,
    path: &NotePath,
    before: Option<&Revision>,
) -> Result<String, Failed> {
    let note = vault.read(path)?;
    let text = document(path, &note.text);
    let name = path.as_str().rsplit('/').next().unwrap_or_default();
    let file = client
        .put_private(name, text)
        .map_err(|e| Failed(e.to_string()))?;
    let copy = PrivateCopy {
        server: client.server().to_owned(),
        id: file.id,
        name: name.to_owned(),
        text: Revision::of(text),
    };
    let kept = match before {
        None => vault
            .keep_first_private(path, copy.clone())
            .map(|()| Vec::new()),
        Some(before) => vault.keep_next_private(path, copy.clone(), before),
    };
    // Neon could not find it again, so it does not stay there. Older copies do.
    let older = kept.map_err(|error| {
        Failed(match client.remove_private(&copy.id) {
            Ok(()) => format!("remembering the copy failed: {error}"),
            Err(left) => format!(
                "remembering the copy failed: {error}; the private file {} is still on Kamio: {left}",
                copy.id
            ),
        })
    })?;
    let mut said = format!(
        "kamio: private copy saved; only the owner can open it, signed in to Kamio\nkamio_url: {}",
        client
            .private_url(&copy.id)
            .map_err(|e| Failed(e.to_string()))?
    );
    for old in older {
        let dropped = client
            .remove_private(&old.id)
            .map_err(|e| e.to_string())
            .and_then(|()| vault.drop_private(&old).map_err(|e| e.to_string()));
        if let Err(why) = dropped {
            said.push_str(&format!(
                "\nkamio_older_copy: an older copy, {}, could not be deleted and is still there; the next update tries again. Reason: {why}",
                old.id
            ));
        }
    }
    Ok(said)
}

/// Resolves a table reference: exact id, then exact name, then case-insensitive name.
/// Fails cleanly if multiple tables match.
fn find_table<'a>(tables: &'a [Table], needle: &str) -> Result<&'a Table, Failed> {
    if let Some(t) = tables.iter().find(|t| t.id == needle) {
        return Ok(t);
    }
    let exact: Vec<&Table> = tables.iter().filter(|t| t.name == needle).collect();
    match exact.as_slice() {
        [only] => return Ok(only),
        many if many.len() > 1 => {
            let ids = many
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(Failed(format!(
                "multiple Kamio tables named {needle:?} (ids: {ids}); pass the table id"
            )));
        }
        _ => {}
    }
    let folded: Vec<&Table> = tables
        .iter()
        .filter(|t| t.name.eq_ignore_ascii_case(needle))
        .collect();
    match folded.as_slice() {
        [only] => Ok(only),
        many if many.len() > 1 => {
            let ids = many
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(Failed(format!(
                "multiple Kamio tables match {needle:?} (ids: {ids}); pass the table id"
            )))
        }
        _ => Err(Failed(format!(
            "no Kamio bookmark table named or with id {needle:?}; call kamio_links_list first"
        ))),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    fn serve(replies: Vec<(&'static str, String)>) -> (String, thread::JoinHandle<Vec<String>>) {
        serve_with(replies, |_| ())
    }

    /// Calls `during` when the first request is in and not yet answered.
    fn serve_with(
        replies: Vec<(&'static str, String)>,
        during: impl FnOnce(&TcpListener) + Send + 'static,
    ) -> (String, thread::JoinHandle<Vec<String>>) {
        let mut during = Some(during);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            replies
                .into_iter()
                .map(|(status, body)| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut head = String::new();
                    let mut len = 0;
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line == "\r\n" || line.is_empty() {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap();
                        }
                        head.push_str(&line);
                    }
                    let mut req_body = vec![0; len];
                    std::io::Read::read_exact(&mut reader, &mut req_body).unwrap();
                    if let Some(during) = during.take() {
                        during(&listener);
                    }
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                    format!("{head}\r\n{}", String::from_utf8_lossy(&req_body))
                })
                .collect()
        });
        (url, handle)
    }

    use crate::tools::{publish, update};

    const FILES: &str = "/api/v1/priv/links/blobs";

    fn stored(id: &str) -> (&'static str, String) {
        let body = json!({"id": format!("file:{id}"), "name": "Report.md", "size": 5,
            "content_type": "text/plain", "share": null, "public_path": null});
        ("200 OK", body.to_string())
    }

    fn signed_in(dir: &tempfile::TempDir, server: &str) -> Result<Client, Failed> {
        let store = dir.path().join("client.json");
        std::fs::write(&store, format!(r#"{{"servers":{{"{server}":"sess"}}}}"#)).unwrap();
        Ok(Client::new(server, store))
    }

    /// Publishes `Report` and returns what the tool said.
    fn inbox(vault: &Vault, client: Result<Client, Failed>, body: &str) -> String {
        let arguments = json!({"title": "Report", "body": body, "agent": "Claude",
            "sources": ["Secret plan"]});
        publish(vault, client, arguments.as_object().unwrap())
            .unwrap()
            .join("\n")
    }

    fn change(vault: &Vault, client: Result<Client, Failed>, path: &str, body: &str) -> String {
        let revision = vault.read(&NotePath::new(path).unwrap()).unwrap().revision;
        let arguments = json!({"note": path, "revision": revision.to_string(), "body": body});
        update(vault, client, arguments.as_object().unwrap())
            .unwrap()
            .join("\n")
    }

    fn ids(vault: &Vault) -> Vec<String> {
        let records = vault.private_records().unwrap();
        records.into_iter().map(|record| record.copy.id).collect()
    }

    /// The method and path of each request. None may be able to make anything public.
    fn asked(requests: &[String]) -> Vec<String> {
        let asked: Vec<String> = requests
            .iter()
            .map(|request| request.split(" HTTP/").next().unwrap().to_owned())
            .collect();
        for line in &asked {
            assert!(line.contains(FILES), "{line}");
            assert!(!line.contains("/priv/blobs"), "{line}");
            assert!(
                !line.starts_with("PATCH") && !line.starts_with("POST"),
                "{line}"
            );
        }
        asked
    }

    #[test]
    fn inboxing_uploads_privately_and_update_leaves_one_copy() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path().join("Notes")).unwrap();
        let (server, handle) = serve(vec![
            stored("one-1"),
            stored("two-2"),
            ("204 No Content", String::new()),
        ]);
        let said = inbox(&vault, signed_in(&dir, &server), "First.");
        assert!(said.contains("kamio: private copy saved"), "{said}");
        assert!(said.contains(&format!("kamio_url: {server}{FILES}/file%3Aone-1")));
        assert_eq!(ids(&vault), ["file:one-1"]);
        // Filing it does not lose the copy.
        let (from, to) = ("Inbox/Report.md", "Work/Results.md");
        vault
            .move_note(&NotePath::new(from).unwrap(), &NotePath::new(to).unwrap())
            .unwrap();
        let said = change(&vault, signed_in(&dir, &server), to, "Second.");
        assert!(!said.contains("kamio_older_copy"), "{said}");
        assert_eq!(ids(&vault), ["file:two-2"]);
        assert!(vault.publications().unwrap().is_empty());

        let requests = handle.join().unwrap();
        assert_eq!(
            asked(&requests),
            [
                format!("PUT {FILES}?name=Report%2Emd"),
                format!("PUT {FILES}?name=Results%2Emd"),
                format!("DELETE {FILES}/file%3Aone-1"),
            ]
        );
        // The agent and the sources stay in the vault.
        assert!(requests[0].ends_with("\r\n\r\nFirst.\n"), "{}", requests[0]);
        assert!(
            requests[1].ends_with("\r\n\r\nSecond.\n"),
            "{}",
            requests[1]
        );
    }

    #[test]
    fn a_kamio_failure_keeps_the_note_and_says_why() {
        for (status, why) in [
            ("401 Unauthorized", "not signed in to Kamio"),
            ("413 Payload Too Large", "too large"),
            ("507 Insufficient Storage", "account is full"),
            ("500 Internal Server Error", "error 500"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let vault = Vault::open(dir.path().join("Notes")).unwrap();
            let (server, handle) = serve(vec![(status, String::new())]);
            let said = inbox(&vault, signed_in(&dir, &server), "First.");
            assert!(said.starts_with("path: Inbox/Report.md\n"), "{said}");
            assert!(said.contains("kamio: NOT copied to Kamio"), "{said}");
            assert!(said.contains(why), "{status}: {said}");
            let note = vault.read(&NotePath::new("Inbox/Report.md").unwrap());
            assert!(note.unwrap().text.ends_with("First.\n"));
            assert!(ids(&vault).is_empty());
            asked(&handle.join().unwrap());
        }
    }

    #[test]
    fn inboxing_works_signed_out_offline_and_over_the_limit_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path().join("Notes")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let nobody = Client::new(&server, dir.path().join("none.json"));
        let said = inbox(&vault, Ok(nobody), "First.");
        assert!(said.contains("not signed in to Kamio"), "{said}");
        let said = inbox(&vault, signed_in(&dir, &server), &"x".repeat(1 << 20));
        assert!(said.contains("limit of 1 MiB"), "{said}");
        assert!(listener.accept().is_err(), "nothing was asked of Kamio");
        drop(listener);
        let said = inbox(&vault, signed_in(&dir, &server), "First.");
        assert!(said.contains("could not reach Kamio"), "{said}");
        assert_eq!(vault.inbox().unwrap().len(), 3);
    }

    #[test]
    fn an_update_that_fails_partway_keeps_a_copy_and_the_next_one_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path().join("Notes")).unwrap();
        let (server, handle) = serve(vec![
            stored("1"),
            // The upload fails, so the old copy is not touched.
            ("507 Insufficient Storage", String::new()),
            // The old copy is in a Links table, so it cannot be deleted yet.
            stored("2"),
            (
                "409 Conflict",
                r#"{"error":"Remove this file from your tables first"}"#.into(),
            ),
            // Both older copies go.
            stored("3"),
            ("204 No Content", String::new()),
            ("404 Not Found", String::new()),
        ]);
        let path = "Inbox/Report.md";
        inbox(&vault, signed_in(&dir, &server), "First.");
        let said = change(&vault, signed_in(&dir, &server), path, "Second.");
        assert!(said.contains("account is full"), "{said}");
        assert_eq!(ids(&vault), ["file:1"]);
        let said = change(&vault, signed_in(&dir, &server), path, "Third.");
        assert!(said.contains("kamio: private copy saved"), "{said}");
        assert!(said.contains("Remove this file from your tables"), "{said}");
        assert_eq!(ids(&vault), ["file:1", "file:2"]);
        let said = change(&vault, signed_in(&dir, &server), path, "Fourth.");
        assert!(!said.contains("kamio_older_copy"), "{said}");
        assert_eq!(ids(&vault), ["file:3"]);
        asked(&handle.join().unwrap());
    }

    #[test]
    fn an_update_during_a_slow_upload_waits_and_its_copy_is_the_one_kept() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path().join("Notes")).unwrap();
        let (uploading, wait) = std::sync::mpsc::channel();
        let (server, handle) = serve_with(
            vec![stored("1"), stored("2"), ("204 No Content", String::new())],
            move |listener| {
                uploading.send(()).unwrap();
                // Long enough for an update that does not wait to get here.
                thread::sleep(std::time::Duration::from_millis(500));
                listener.set_nonblocking(true).unwrap();
                assert!(listener.accept().is_err(), "two uploads at once");
                listener.set_nonblocking(false).unwrap();
            },
        );
        let (first, second) = (signed_in(&dir, &server), signed_in(&dir, &server));
        thread::scope(|scope| {
            scope.spawn(|| inbox(&vault, first, "First."));
            wait.recv().unwrap();
            // The document is saved already, so another agent can read and change it.
            let said = change(&vault, second, "Inbox/Report.md", "Second.");
            assert!(said.contains("file%3A2"), "{said}");
        });
        assert_eq!(ids(&vault), ["file:2"]);
        let requests = handle.join().unwrap();
        assert!(requests[1].ends_with("Second.\n"), "{}", requests[1]);
        assert_eq!(asked(&requests)[2], format!("DELETE {FILES}/file%3A1"));
    }

    #[test]
    fn a_copy_that_cannot_be_remembered_is_not_left_on_kamio() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path().join("Notes")).unwrap();
        let (server, handle) = serve(vec![stored("1"), ("204 No Content", String::new())]);
        std::fs::create_dir_all(vault.root().join(".neon")).unwrap();
        std::fs::write(vault.root().join(".neon/private.json"), "[{").unwrap();
        let said = inbox(&vault, signed_in(&dir, &server), "First.");
        assert!(said.contains("remembering the copy failed"), "{said}");
        let requests = handle.join().unwrap();
        assert_eq!(asked(&requests)[1], format!("DELETE {FILES}/file%3A1"));
    }

    #[test]
    fn find_table_prefers_id_then_exact_name_and_rejects_ambiguity() {
        let tables = vec![
            Table {
                id: "a".into(),
                name: "reading".into(),
                ..Table::default()
            },
            Table {
                id: "b".into(),
                name: "Reading".into(),
                ..Table::default()
            },
            Table {
                id: "c".into(),
                name: "Dup".into(),
                ..Table::default()
            },
            Table {
                id: "d".into(),
                name: "Dup".into(),
                ..Table::default()
            },
        ];
        assert_eq!(find_table(&tables, "a").unwrap().id, "a");
        assert_eq!(find_table(&tables, "Reading").unwrap().id, "b");
        assert!(find_table(&tables, "Dup").unwrap_err().0.contains("c, d"));
        assert!(
            find_table(&tables, "READING")
                .unwrap_err()
                .0
                .contains("a, b")
        );
        assert!(find_table(&tables, "missing").is_err());
    }

    #[test]
    fn kamio_tools_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        vault
            .create(&NotePath::new("Report.html").unwrap(), "<h1>Hi</h1>")
            .unwrap();
        let store = dir.path().join("client.json");
        let table_all = r#"[{"id":"t1","name":"Reading","revision":1,"rows":[]}]"#;
        let table_single = r#"{"name":"Reading","revision":1,"rows":[]}"#;
        let table_all_with_one = r#"[{"id":"t1","name":"Reading","revision":2,"rows":[{"title":"Docs","target":"https://example.com","tags":["ref"],"created":55}]}]"#;
        let table_single_with_one = r#"{"name":"Reading","revision":2,"rows":[{"title":"Docs","target":"https://example.com","tags":["ref"],"created":55}]}"#;
        let (server, handle) = serve(vec![
            (
                "200 OK",
                r#"{"id":"u1","name":"Ada","email":"a@b.c","admin":false,"paid":true}"#.into(),
            ),
            ("200 OK", table_all.into()),
            ("200 OK", table_single_with_one.into()),
            ("200 OK", table_all_with_one.into()),
            ("200 OK", table_single.into()),
            ("200 OK", table_all.into()), // bad table lookup aborts before publish!
            (
                "201 Created",
                r#"{"filename":"abc.html","url":"https://kamio.ink/blob/abc.html"}"#.into(),
            ),
        ]);
        std::fs::write(&store, format!(r#"{{"servers":{{"{server}":"sess"}}}}"#)).unwrap();
        let client = Client::new(&server, store);

        let st = status(&client, &Map::new()).unwrap().join("\n");
        assert!(st.contains("signed_in: true") && st.contains("Ada"));
        assert!(links_add(&client, json!({"table":"Reading","url":"https://example.com","title":"Docs","tags":["ref"]}).as_object().unwrap()).unwrap().join("\n").contains("Added"));
        assert!(
            links_delete(
                &client,
                json!({"table":"t1","url":"https://example.com","created":55})
                    .as_object()
                    .unwrap()
            )
            .unwrap()
            .join("\n")
            .contains("Removed")
        );
        assert!(
            publish_page(
                &vault,
                &client,
                json!({"note":"Report.html","table":"Missing"})
                    .as_object()
                    .unwrap()
            )
            .is_err()
        );
        assert!(
            publish_page(
                &vault,
                &client,
                json!({"note":"Report.html"}).as_object().unwrap()
            )
            .unwrap()
            .join("\n")
            .contains("https://kamio.ink/blob/abc.html")
        );
        assert_eq!(vault.publications().unwrap().len(), 1);
        handle.join().unwrap();
    }
}
