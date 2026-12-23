//! The tools an agent can call: their definitions, and what each one does.
//!
//! A call that fails in a way the agent can fix gets a normal result with
//! `isError` set and a sentence saying what to do next.

use std::collections::HashMap;

use neon_kamio::Client;
use neon_vault::{
    Error as VaultError, Format, INBOX, Kind, Names, NewAsset, NotePath, Outgoing, Provenance,
    Resolution, Revision, Vault, document,
};
use serde_json::{Map, Value, json};

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;
/// The most lines one list shows before it says how many more there are.
const LIST_LIMIT: usize = 500;

pub(crate) type Arguments = Map<String, Value>;
pub(crate) type Outcome = Result<Vec<String>, Failed>;

/// A call that failed, with the text the agent should read.
#[derive(Debug)]
pub(crate) struct Failed(pub(crate) String);

impl From<VaultError> for Failed {
    fn from(error: VaultError) -> Self {
        Self(error.to_string())
    }
}

pub fn definitions() -> Value {
    let mut all = vec![
        tool(
            "search",
            "Search notes",
            "Finds notes whose name or text contains every word of the query, ignoring case. \
             Use it before writing to find notes to read and link to. Pages are searched by the \
             text a reader sees, and PDFs by name only. Each result is a path, with the line number and matching text \
             when the text matched.",
            json!({
                "query": {"type": "string", "description": "Words to look for; a note must contain all of them."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20, "description": "Most results to return."},
            }),
            &["query"],
            local_annotations(true, false, true),
        ),
        tool(
            "read",
            "Read a note",
            "Returns a note's path, revision and full text; a page comes back as its whole HTML \
             file. Read a note before you write about its subject, and again before you update one, \
             since its revision changes whenever it does. Links are written [[Note name]] or \
             [[Note name|shown text]].",
            json!({
                "note": {"type": "string", "description": "The note's name or path, such as [[Orbits]] or Work/Orbits/Notes.md."},
            }),
            &["note"],
            local_annotations(true, false, true),
        ),
        tool(
            "links",
            "Show a note's links",
            "Lists the links out of a note, those that do not reach exactly one note, and the notes \
             that link to it. Use it to see how a note fits into the vault before you link to it. \
             Links are written [[Note name]] or [[Note name|shown text]].",
            json!({
                "note": {"type": "string", "description": "The note's name or path."},
            }),
            &["note"],
            local_annotations(true, false, true),
        ),
        tool(
            "list",
            "List the vault",
            "Without a folder, lists the inbox, the folders at the top of the vault with how many \
             notes each holds at any depth, and how many notes lie at the top level. With a folder, \
             lists every note under it at any depth, then its subfolders with their counts. Empty \
             folders are listed too. Use it to see what is new and where things are kept.",
            json!({
                "folder": {"type": "string", "description": "A folder such as Inbox or Work/Orbits. Leave it out for the overview."},
            }),
            &[],
            local_annotations(true, false, true),
        ),
        tool(
            "publish",
            "Publish a document",
            "Publishes a finished document as a new note in the owner's inbox, where the owner decides \
             where it goes. If the owner is signed in to Kamio, a private copy that only they can open \
             is uploaded there too; nothing becomes public. The result says whether that worked, and \
             the note is saved either way. Publish finished work rather than drafts. Markdown is the normal choice. \
             Typst is for \
             papers with equations, figures or citations; it is shown as a PDF. It can use files \
             in the vault by path, and @preview packages with their version. HTML is for pages that need graphics, charts or interaction; a page must be one \
             self-contained document, because it opens without network access: inline styles and \
             scripts, images as data: URLs, no external files. Scripts do not run in the private copy, so put \
             what matters in static content. Write body as Markdown without front \
             matter, and do not repeat the title as a heading; a Typst document has its own title. For a page, write the whole HTML \
             document, starting with <!DOCTYPE html>. Link to existing notes as [[Note name]] or \
             [[Note name|shown text]], and name the notes it was based on in sources; in a page \
             or in Typst, only sources are links. Those are linked as [[Report.html]] and [[Report.typ]].",
            json!({
                "title": {"type": "string", "description": "The note's title; it becomes the file name and the link name."},
                "body": {"type": "string", "description": "The document without front matter or a title heading: Markdown; Typst source when format is typst; or a whole HTML document when format is html."},
                "agent": {"type": "string", "description": "Your name, shown to the owner, such as Claude."},
                "sources": {"type": "array", "items": {"type": "string"}, "description": "Names of the notes this was based on, such as [[Orbits]]."},
                "format": {"type": "string", "enum": ["markdown", "typst", "html"], "default": "markdown", "description": "markdown (the normal choice), typst for a paper, or html for a self-contained page."},
            }),
            &["title", "body", "agent"],
            annotations(false, false, false, true),
        ),
        tool(
            "update",
            "Update a document you published",
            "Replaces the body of a document you published, so the owner keeps one current version. \
             If the owner is signed in to Kamio, the new version replaces the private copy there, which \
             only they can open. \
             Pass the revision you last got from read, publish or update; if the note changed since, \
             the call fails and you must read it again. Write body as Markdown without front matter, \
             and do not repeat the title as a heading; links are [[Note name]] or [[Note name|shown text]]. \
             For a Typst document, send its whole new source. For a page, send its whole new HTML document instead, starting with <!DOCTYPE html>.",
            json!({
                "note": {"type": "string", "description": "The document's name or path, as publish returned it."},
                "revision": {"type": "string", "description": "The revision you last got for this note."},
                "body": {"type": "string", "description": "The whole new body, in the format it was published in, without front matter or a title heading."},
            }),
            &["note", "revision", "body"],
            annotations(false, true, false, true),
        ),
    ];
    all.extend(crate::kamio::definitions());
    all.extend(crate::factory::definitions());
    Value::Array(all)
}

pub(crate) fn tool(
    name: &str,
    title: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    annotations: Value,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": annotations,
    })
}

pub(crate) fn annotations(
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
) -> Value {
    json!({
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": open_world,
    })
}

fn local_annotations(read_only: bool, destructive: bool, idempotent: bool) -> Value {
    annotations(read_only, destructive, idempotent, false)
}

/// Runs a tool that does not require an open vault.
pub fn call_kamio_only(name: &str, arguments: &Arguments) -> Value {
    to_result(
        crate::kamio::default_client().and_then(|c| crate::kamio::call_only(&c, name, arguments)),
    )
}

/// Runs a tool. `None` when no tool has that name.
pub fn call(vault: &Vault, name: &str, arguments: &Arguments) -> Option<Value> {
    if crate::kamio::is_kamio_only(name) {
        return Some(call_kamio_only(name, arguments));
    }
    let outcome = match name {
        "search" => search(vault, arguments),
        "read" => read(vault, arguments),
        "links" => links(vault, arguments),
        "list" => list(vault, arguments),
        "publish" => publish(vault, crate::kamio::default_client(), arguments),
        "update" => update(vault, crate::kamio::default_client(), arguments),
        "kamio_publish_page" => crate::kamio::default_client()
            .and_then(|client| crate::kamio::publish_page(vault, &client, arguments)),
        _ => return None,
    };
    Some(to_result(outcome))
}

fn to_result(outcome: Outcome) -> Value {
    let (texts, is_error) = match outcome {
        Ok(texts) => (texts, false),
        Err(Failed(text)) => (vec![text], true),
    };
    let content: Vec<Value> = texts
        .into_iter()
        .map(|text| json!({"type": "text", "text": text}))
        .collect();
    json!({"content": content, "isError": is_error})
}

/// The result of a call that could not run.
pub fn failed(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

/// The arguments of one call, checked against what the tool takes.
pub(crate) struct Args<'a>(&'a Arguments);

impl<'a> Args<'a> {
    pub(crate) fn new(arguments: &'a Arguments, allowed: &[&str]) -> Result<Self, Failed> {
        match arguments
            .keys()
            .find(|key| !allowed.contains(&key.as_str()))
        {
            Some(key) => Err(Failed(format!(
                "unknown argument `{key}`; this tool takes {}",
                allowed.join(", ")
            ))),
            None => Ok(Self(arguments)),
        }
    }

    pub(crate) fn text(&self, key: &str) -> Result<&'a str, Failed> {
        match self.0.get(key) {
            Some(Value::String(text)) => Ok(text),
            Some(_) => Err(Failed(format!("`{key}` must be text"))),
            None => Err(Failed(format!("missing `{key}`; add it and call again"))),
        }
    }

    pub(crate) fn optional_text(&self, key: &str) -> Result<Option<&'a str>, Failed> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(_) => self.text(key).map(Some),
        }
    }

    fn limit(&self) -> Result<usize, Failed> {
        match self.0.get("limit") {
            None => Ok(DEFAULT_LIMIT),
            Some(value) => value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=MAX_LIMIT).contains(n))
                .ok_or_else(|| Failed("`limit` must be a whole number from 1 to 100".into())),
        }
    }

    pub(crate) fn strings(&self, key: &str) -> Result<Vec<String>, Failed> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| Failed(format!("every item in `{key}` must be text")))
                })
                .collect(),
            Some(_) => Err(Failed(format!("`{key}` must be a list of note names"))),
        }
    }
}

fn search(vault: &Vault, arguments: &Arguments) -> Outcome {
    let args = Args::new(arguments, &["query", "limit"])?;
    let query = args.text("query")?;
    if query.trim().is_empty() {
        return Err(Failed(
            "`query` is blank; give one or more words to search for".into(),
        ));
    }
    let hits = neon_vault::search(vault, query, args.limit()?)?;
    if hits.is_empty() {
        return Ok(vec!["No notes match.".into()]);
    }
    let lines: Vec<String> = hits
        .iter()
        .map(|hit| match hit.line {
            Some(line) => format!("{}:{line}: {}", hit.path, hit.context),
            None => format!("{}: {}", hit.path, hit.context),
        })
        .collect();
    Ok(vec![lines.join("\n")])
}

fn read(vault: &Vault, arguments: &Arguments) -> Outcome {
    let args = Args::new(arguments, &["note"])?;
    let path = resolve(vault, args.text("note")?)?;
    if path.kind() == Kind::Pdf {
        return Err(Failed(format!(
            "{path} is a PDF, and Neon does not read its text. If you can open files, it is at {}.",
            vault.root().join(path.as_str()).display()
        )));
    }
    let note = vault.read(&path)?;
    let mut head = vec![
        format!("path: {}", note.path),
        format!("revision: {}", note.revision),
    ];
    if let Some(provenance) = Provenance::of_note(&note) {
        head.push(format!("agent: {}", provenance.agent));
    }
    Ok(vec![head.join("\n"), note.text])
}

fn links(vault: &Vault, arguments: &Arguments) -> Outcome {
    let args = Args::new(arguments, &["note"])?;
    let names = Names::new(vault.list()?);
    let path = resolve_in(&names, args.text("note")?)?;
    let text = match vault.read(&path) {
        Ok(note) => note.text,
        // It can be linked to, and has no links of its own.
        Err(_) if path.kind() == Kind::Pdf => String::new(),
        Err(VaultError::NotUtf8(_)) => {
            return Err(Failed(format!("{path} is not readable text")));
        }
        Err(error) => return Err(error.into()),
    };
    let (linked, unresolved) = sort_links(&text, &names.outgoing(&path, &text));
    let linked_from: Vec<String> = names
        .backlinks(vault, &path)?
        .iter()
        .map(|back| format!("{}:{}: {}", back.from, back.line, back.context))
        .collect();
    let sections = [
        section("Links to:", linked),
        section("Unresolved:", unresolved),
        section("Linked from:", linked_from),
    ];
    Ok(vec![sections.join("\n\n")])
}

fn list(vault: &Vault, arguments: &Arguments) -> Outcome {
    let args = Args::new(arguments, &["folder"])?;
    let folder = args
        .optional_text("folder")?
        .unwrap_or("")
        .trim_matches('/');
    if folder.is_empty() {
        return overview(vault);
    }
    let (paths, folders) = vault.scan()?;
    let prefix = format!("{folder}/");
    let notes: Vec<String> = paths
        .iter()
        .filter(|path| path.as_str().starts_with(&prefix))
        .map(ToString::to_string)
        .collect();
    let counts = note_counts(&paths);
    // Direct subfolders only, so each note is counted once, under its own folder.
    let subfolders: Vec<String> = folders
        .iter()
        .filter(|sub| sub.parent().is_some_and(|parent| parent.as_str() == folder))
        .map(|sub| folder_line(sub.as_str(), &counts))
        .collect();
    if notes.is_empty() && subfolders.is_empty() {
        return Ok(vec!["No notes in that folder.".into()]);
    }
    let mut sections = Vec::new();
    if !notes.is_empty() {
        sections.push(capped(notes).join("\n"));
    }
    if !subfolders.is_empty() {
        sections.push(section("Folders:", subfolders));
    }
    Ok(vec![sections.join("\n\n")])
}

fn overview(vault: &Vault) -> Outcome {
    // Empty folders come from the scan too, so they are listed with zero notes.
    let (paths, folders) = vault.scan()?;
    let inbox: Vec<String> = vault
        .inbox_among(&paths)?
        .iter()
        .map(|item| match &item.provenance {
            Some(provenance) => format!("{} (by {})", item.path, provenance.agent),
            None => item.path.to_string(),
        })
        .collect();
    let counts = note_counts(&paths);
    let top: Vec<String> = folders
        .iter()
        .filter(|folder| !folder.as_str().contains('/') && folder.as_str() != INBOX)
        .map(|folder| folder_line(folder.as_str(), &counts))
        .collect();
    let top_level = paths
        .iter()
        .filter(|path| !path.as_str().contains('/'))
        .count();
    let sections = [
        section("Inbox:", inbox),
        section("Folders:", top),
        format!("Notes at the top level: {top_level}"),
    ];
    Ok(vec![sections.join("\n\n")])
}

/// How many notes lie in each folder at any depth, by the folder's path. A
/// note counts for every folder above it, so a folder's count includes its
/// subfolders.
fn note_counts(paths: &[NotePath]) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for path in paths {
        let mut folder = path.folder();
        while !folder.is_empty() {
            *counts.entry(folder).or_insert(0) += 1;
            folder = folder.rsplit_once('/').map_or("", |(up, _)| up);
        }
    }
    counts
}

/// A folder's path with its note count, such as `Work (12 notes)`. A folder
/// with no notes gets `0 notes`.
fn folder_line(path: &str, counts: &HashMap<&str, usize>) -> String {
    let n = counts.get(path).copied().unwrap_or(0);
    format!("{path} ({})", count(n, "note"))
}

pub(crate) fn publish(
    vault: &Vault,
    kamio: Result<Client, Failed>,
    arguments: &Arguments,
) -> Outcome {
    let args = Args::new(arguments, &["title", "body", "agent", "sources", "format"])?;
    let asset = NewAsset {
        format: format_of(&args)?,
        title: args.text("title")?.to_owned(),
        body: args.text("body")?.to_owned(),
        agent: args.text("agent")?.to_owned(),
        sources: args.strings("sources")?,
    };
    let _turn = crate::kamio::turn(vault, &kamio)?;
    let (path, revision) = vault.publish(&asset)?;
    // Before the upload, since the owner may file the note during it.
    let unresolved = unresolved_in(vault, &path)?;
    let mut lines = vec![
        format!("path: {path}"),
        format!("link: [[{}]]", path.name()),
        format!("revision: {revision}"),
        crate::kamio::copy_privately(vault, kamio, &path, None),
    ];
    if !unresolved.is_empty() {
        lines.push("Unresolved:".into());
        lines.extend(capped(unresolved));
    }
    Ok(vec![lines.join("\n")])
}

/// The format a publish asked for. Markdown unless the agent said `html`.
fn format_of(args: &Args<'_>) -> Result<Format, Failed> {
    match args.optional_text("format")? {
        None | Some("markdown") => Ok(Format::Markdown),
        Some("html") => Ok(Format::Html),
        Some("typst") => Ok(Format::Typst),
        Some(other) => Err(Failed(format!(
            "`format` is {other:?}; use \"markdown\", \"typst\" or \"html\", or leave it out for markdown"
        ))),
    }
}

pub(crate) fn update(
    vault: &Vault,
    kamio: Result<Client, Failed>,
    arguments: &Arguments,
) -> Outcome {
    let args = Args::new(arguments, &["note", "revision", "body"])?;
    let path = resolve(vault, args.text("note")?)?;
    let base = parse_revision(args.text("revision")?)?;
    let body = args.text("body")?;
    let _turn = crate::kamio::turn(vault, &kamio)?;
    // Finds the private copy of a note that was moved outside Neon.
    let before = Revision::of(document(&path, &vault.read(&path)?.text));
    let revision = vault
        .update_asset(&path, body, &base)
        .map_err(|error| match error {
            VaultError::Conflict { .. } => Failed(format!(
                "{path} changed since you read it, probably because its owner edited it. \
                 Read it again and redo your change on the new text."
            )),
            VaultError::NotAsset(_) => Failed(format!(
                "{path} is one of the owner's own notes, and agents cannot change those. \
                 Publish a new asset with publish instead."
            )),
            other => other.into(),
        })?;
    let unresolved = unresolved_in(vault, &path)?;
    let mut lines = vec![
        format!("path: {path}"),
        format!("revision: {revision}"),
        crate::kamio::copy_privately(vault, kamio, &path, Some(&before)),
    ];
    if !unresolved.is_empty() {
        lines.push("Unresolved:".into());
        lines.extend(capped(unresolved));
    }
    Ok(vec![lines.join("\n")])
}

/// The note a name, path or `[[link]]` refers to, or a message for the agent when
/// it is missing or ambiguous.
pub(crate) fn resolve(vault: &Vault, given: &str) -> Result<NotePath, Failed> {
    resolve_in(&Names::new(vault.list()?), given)
}

fn resolve_in(names: &Names, given: &str) -> Result<NotePath, Failed> {
    let link = neon_vault::links(given).into_iter().next();
    let target = link.as_ref().map_or(given, |link| link.target.as_str());
    match names.resolve(target) {
        Resolution::Found(path) => Ok(path),
        Resolution::Ambiguous(paths) => Err(Failed(format!(
            "{target} matches several notes: {}. Pass the path of the one you mean.",
            join(&paths)
        ))),
        Resolution::Missing => Err(Failed(format!(
            "no note named {target}; use search to find its name or path"
        ))),
    }
}

fn parse_revision(text: &str) -> Result<Revision, Failed> {
    let hex = text.trim();
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(Revision::from_hex(hex.to_ascii_lowercase()))
    } else {
        Err(Failed(
            "`revision` must be the 64-character revision that read, publish or update returned"
                .into(),
        ))
    }
}

/// Splits a note's links into lines for those that reach one note, and lines
/// for those that do not.
fn sort_links(text: &str, outgoing: &[Outgoing]) -> (Vec<String>, Vec<String>) {
    let mut linked = Vec::new();
    let mut unresolved = Vec::new();
    for link in outgoing {
        let written = text.get(link.link.range.clone()).unwrap_or_default();
        match &link.resolution {
            Resolution::Found(to) => linked.push(format!("{}: {written} -> {to}", link.line)),
            Resolution::Missing => {
                unresolved.push(format!("{}: {written} -> no such note", link.line));
            }
            Resolution::Ambiguous(paths) => unresolved.push(format!(
                "{}: {written} -> ambiguous: {}",
                link.line,
                join(paths)
            )),
        }
    }
    (linked, unresolved)
}

/// Lines for the links in `path` that do not reach exactly one note.
fn unresolved_in(vault: &Vault, path: &NotePath) -> Result<Vec<String>, Failed> {
    let names = Names::new(vault.list()?);
    let text = vault.read(path)?.text;
    Ok(sort_links(&text, &names.outgoing(path, &text)).1)
}

/// A titled block of lines, or `(none)` when there are none.
fn section(title: &str, lines: Vec<String>) -> String {
    let body = if lines.is_empty() {
        "(none)".to_owned()
    } else {
        capped(lines).join("\n")
    };
    format!("{title}\n{body}")
}

fn capped(mut lines: Vec<String>) -> Vec<String> {
    if lines.len() > LIST_LIMIT {
        let more = lines.len() - LIST_LIMIT;
        lines.truncate(LIST_LIMIT);
        lines.push(format!("... and {more} more"));
    }
    lines
}

fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

fn join(paths: &[NotePath]) -> String {
    paths
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use neon_vault::FolderPath;
    use tempfile::TempDir;

    fn vault() -> (TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        (dir, vault)
    }

    fn make(vault: &Vault, path: &str, text: &str) {
        vault.create(&NotePath::new(path).unwrap(), text).unwrap();
    }

    fn run(vault: &Vault, name: &str, arguments: Value) -> Value {
        let arguments = arguments.as_object().unwrap().clone();
        call(vault, name, &arguments).expect("a known tool")
    }

    fn text(result: &Value) -> String {
        result["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn is_error(result: &Value) -> bool {
        result["isError"].as_bool().unwrap()
    }

    #[test]
    fn a_note_can_be_given_as_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        let path = NotePath::new("Work/X/Two bodies.md").unwrap();
        vault.create(&path, "text").unwrap();
        for given in [
            "Two bodies",
            "[[Two bodies]]",
            "[[X/Two bodies#Setup|setup]]",
            "Work/X/Two bodies.md",
        ] {
            let found = resolve(&vault, given).unwrap_or_else(|failed| panic!("{}", failed.0));
            assert_eq!(found, path, "{given}");
        }
    }

    #[test]
    fn every_tool_is_described_with_annotations_and_a_closed_schema() {
        let definitions = definitions();
        let names: Vec<&str> = definitions
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "search",
                "read",
                "links",
                "list",
                "publish",
                "update",
                "kamio_status",
                "kamio_links_list",
                "kamio_links_add",
                "kamio_links_delete",
                "kamio_publish_page",
                "kamio_factory_list",
                "kamio_factory_read",
                "kamio_factory_create",
                "kamio_factory_message",
            ]
        );
        for tool in definitions.as_array().unwrap() {
            let schema = &tool["inputSchema"];
            assert_eq!(schema["additionalProperties"], false, "{}", tool["name"]);
            for required in schema["required"].as_array().unwrap() {
                assert!(
                    schema["properties"]
                        .get(required.as_str().unwrap())
                        .is_some(),
                    "{} requires an undeclared property",
                    tool["name"]
                );
            }
            // The inbox tools also put a private copy on Kamio.
            let name = tool["name"].as_str().unwrap();
            let expected_open_world =
                name.starts_with("kamio_") || matches!(name, "publish" | "update");
            assert_eq!(
                tool["annotations"]["openWorldHint"], expected_open_world,
                "{}",
                tool["name"]
            );
            assert!(tool["description"].as_str().unwrap().len() > 40);
        }
    }

    #[test]
    fn unknown_tool_is_not_called() {
        let (_dir, vault) = vault();
        assert!(call(&vault, "delete", &Arguments::new()).is_none());
    }

    #[test]
    fn a_pdf_is_found_by_name_and_read_points_to_its_file() {
        let (dir, vault) = vault();
        std::fs::write(dir.path().join("Split burns.pdf"), b"%PDF-1.7\n\xff").unwrap();
        make(&vault, "Notes.md", "From [[Split burns.pdf]].");
        let found = run(&vault, "search", json!({"query": "burns.pdf"}));
        assert!(text(&found).contains("Split burns.pdf: Split burns.pdf"));
        let links = run(&vault, "links", json!({"note": "Split burns.pdf"}));
        assert!(text(&links).contains("Notes.md:1"), "{}", text(&links));
        let read = run(&vault, "read", json!({"note": "Split burns.pdf"}));
        assert!(is_error(&read));
        let file = vault.root().join("Split burns.pdf");
        assert!(text(&read).contains(file.to_str().unwrap()));
    }

    #[test]
    fn search_lists_path_line_and_context() {
        let (_dir, vault) = vault();
        make(&vault, "Orbits/Two bodies.md", "intro\nthe moon rises\n");
        let result = run(&vault, "search", json!({"query": "moon"}));
        assert!(!is_error(&result));
        assert_eq!(text(&result), "Orbits/Two bodies.md:2: the moon rises");
    }

    #[test]
    fn search_hit_on_the_name_alone_has_no_line_number() {
        let (_dir, vault) = vault();
        make(&vault, "Kamio.md", "nothing here");
        let result = run(&vault, "search", json!({"query": "kamio"}));
        assert_eq!(text(&result), "Kamio.md: Kamio");
    }

    #[test]
    fn search_says_when_nothing_matches() {
        let (_dir, vault) = vault();
        let result = run(&vault, "search", json!({"query": "moon"}));
        assert_eq!(text(&result), "No notes match.");
    }

    #[test]
    fn search_refuses_bad_arguments_with_a_message() {
        let (_dir, vault) = vault();
        for (arguments, expect) in [
            (json!({}), "missing `query`"),
            (json!({"query": "  "}), "blank"),
            (json!({"query": "moon", "limit": 0}), "from 1 to 100"),
            (json!({"query": "moon", "limit": 101}), "from 1 to 100"),
            (json!({"query": "moon", "limit": "5"}), "from 1 to 100"),
            (json!({"query": 4}), "must be text"),
            (
                json!({"query": "moon", "sort": "date"}),
                "unknown argument `sort`",
            ),
        ] {
            let result = run(&vault, "search", arguments.clone());
            assert!(is_error(&result), "{arguments}");
            assert!(
                text(&result).contains(expect),
                "{arguments}: {}",
                text(&result)
            );
        }
    }

    #[test]
    fn a_name_that_matches_two_notes_lists_both_paths() {
        let (_dir, vault) = vault();
        make(&vault, "a/Kamio.md", "");
        make(&vault, "b/Kamio.md", "");
        let result = run(&vault, "links", json!({"note": "Kamio"}));
        assert!(is_error(&result));
        assert!(
            text(&result).contains("a/Kamio.md, b/Kamio.md"),
            "{}",
            text(&result)
        );
    }

    #[test]
    fn a_missing_note_suggests_search() {
        let (_dir, vault) = vault();
        let result = run(&vault, "read", json!({"note": "Nowhere"}));
        assert!(is_error(&result));
        assert!(text(&result).contains("use search"), "{}", text(&result));
    }

    #[test]
    fn read_returns_path_and_revision_then_the_text_unchanged() {
        let (_dir, vault) = vault();
        make(&vault, "Orbits/Notes.md", "# Notes\n\nText.\n");
        let result = run(&vault, "read", json!({"note": "Orbits/Notes"}));
        let blocks = result["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        let head = blocks[0]["text"].as_str().unwrap();
        assert!(
            head.starts_with("path: Orbits/Notes.md\nrevision: "),
            "{head}"
        );
        assert_eq!(blocks[1]["text"], "# Notes\n\nText.\n");
    }

    #[test]
    fn read_names_the_agent_of_a_published_asset() {
        let (_dir, vault) = vault();
        let asset = NewAsset {
            format: Format::Markdown,
            title: "Report".into(),
            body: "Done.".into(),
            agent: "Claude".into(),
            sources: Vec::new(),
        };
        vault.publish(&asset).unwrap();
        let result = run(&vault, "read", json!({"note": "Report"}));
        assert!(text(&result).contains("agent: Claude"), "{}", text(&result));
    }

    #[test]
    fn links_shows_three_sections_with_the_written_link_text() {
        let (_dir, vault) = vault();
        make(&vault, "a.md", "[[b]]\n[[zzz]]");
        make(&vault, "b.md", "");
        make(&vault, "Inbox/c.md", "see [[a]]");
        let result = run(&vault, "links", json!({"note": "a"}));
        assert!(!is_error(&result));
        assert_eq!(
            text(&result),
            "Links to:\n1: [[b]] -> b.md\n\nUnresolved:\n2: [[zzz]] -> no such note\n\n\
             Linked from:\nInbox/c.md:1: see [[a]]"
        );
    }

    #[test]
    fn links_writes_none_under_each_empty_heading() {
        let (_dir, vault) = vault();
        make(&vault, "solo.md", "just text");
        let result = run(&vault, "links", json!({"note": "solo"}));
        assert_eq!(
            text(&result),
            "Links to:\n(none)\n\nUnresolved:\n(none)\n\nLinked from:\n(none)"
        );
    }

    #[test]
    fn links_reports_an_ambiguous_target_with_its_candidates() {
        let (_dir, vault) = vault();
        make(&vault, "x.md", "[[Kamio]]");
        make(&vault, "p/Kamio.md", "");
        make(&vault, "q/Kamio.md", "");
        let result = run(&vault, "links", json!({"note": "x"}));
        assert!(
            text(&result).contains("1: [[Kamio]] -> ambiguous: p/Kamio.md, q/Kamio.md"),
            "{}",
            text(&result)
        );
    }

    #[test]
    fn list_of_a_folder_shows_its_notes_at_any_depth_then_its_subfolders() {
        let (_dir, vault) = vault();
        make(&vault, "Work/Orbits/a.md", "");
        make(&vault, "Work/Orbits/deep/b.md", "");
        make(&vault, "Work/Other/c.md", "");
        let result = run(&vault, "list", json!({"folder": "Work/Orbits/"}));
        assert_eq!(
            text(&result),
            "Work/Orbits/a.md\nWork/Orbits/deep/b.md\n\nFolders:\nWork/Orbits/deep (1 note)"
        );
    }

    #[test]
    fn list_of_a_folder_counts_subfolders_and_shows_empty_ones() {
        let (_dir, vault) = vault();
        make(&vault, "Work/Orbits/a.md", "");
        make(&vault, "Work/Orbits/deep/b.md", "");
        make(&vault, "Work/Orbits/deep/c.md", "");
        make(&vault, "Work/Orbits/deep/deeper/d.md", "");
        vault
            .create_folder(&FolderPath::new("Work/Orbits/Empty").unwrap())
            .unwrap();
        let result = run(&vault, "list", json!({"folder": "Work/Orbits"}));
        assert_eq!(
            text(&result),
            "Work/Orbits/a.md\nWork/Orbits/deep/b.md\nWork/Orbits/deep/c.md\nWork/Orbits/deep/deeper/d.md\n\n\
             Folders:\nWork/Orbits/Empty (0 notes)\nWork/Orbits/deep (3 notes)"
        );
    }

    #[test]
    fn list_of_a_folder_with_only_empty_subfolders_shows_them() {
        let (_dir, vault) = vault();
        vault
            .create_folder(&FolderPath::new("Bare/Empty").unwrap())
            .unwrap();
        let result = run(&vault, "list", json!({"folder": "Bare"}));
        assert_eq!(text(&result), "Folders:\nBare/Empty (0 notes)");
    }

    #[test]
    fn overview_lists_top_folders_with_counts_and_top_level_notes() {
        let (_dir, vault) = vault();
        make(&vault, "Work/Orbits/a.md", "");
        make(&vault, "Work/b.md", "");
        make(&vault, "Ideas/x.md", "");
        make(&vault, "Inbox/Report.md", "");
        make(&vault, "loose.md", "");
        vault
            .create_folder(&FolderPath::new("Empty").unwrap())
            .unwrap();
        let result = run(&vault, "list", json!({}));
        let output = text(&result);
        assert!(
            output.ends_with(
                "Folders:\nEmpty (0 notes)\nIdeas (1 note)\nWork (2 notes)\n\n\
                 Notes at the top level: 1"
            ),
            "{output}"
        );
        assert!(output.contains("Inbox/Report.md"), "{output}");
        assert!(!output.contains("Inbox (1 note)"), "{output}");
    }

    #[test]
    fn list_of_an_unknown_or_differently_cased_folder_finds_nothing() {
        let (_dir, vault) = vault();
        make(&vault, "Work/Orbits/a.md", "");
        for folder in ["Nope", "work/Orbits", "Work/Orb"] {
            let result = run(&vault, "list", json!({"folder": folder}));
            assert_eq!(text(&result), "No notes in that folder.", "{folder}");
        }
    }

    #[test]
    fn list_caps_a_long_folder_and_says_how_many_more() {
        let (_dir, vault) = vault();
        for n in 0..=LIST_LIMIT {
            make(&vault, &format!("Big/n{n:04}.md"), "");
        }
        let result = run(&vault, "list", json!({"folder": "Big"}));
        let output = text(&result);
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), LIST_LIMIT + 1);
        assert_eq!(lines[LIST_LIMIT], "... and 1 more");
    }

    #[test]
    fn publish_reports_path_link_revision_and_unresolved_links() {
        let (_dir, vault) = vault();
        let result = run(
            &vault,
            "publish",
            json!({"title": "Report", "body": "About [[Kamio]].", "agent": "Claude"}),
        );
        assert!(!is_error(&result), "{}", text(&result));
        let text = text(&result);
        assert!(
            text.starts_with("path: Inbox/Report.md\nlink: [[Report]]\nrevision: "),
            "{text}"
        );
        assert!(text.contains("Unresolved:\n"), "{text}");
        assert!(text.contains("-> no such note"), "{text}");
    }

    #[test]
    fn update_refuses_a_revision_that_is_not_hex_text() {
        let (_dir, vault) = vault();
        make(&vault, "Mine.md", "text");
        let result = run(
            &vault,
            "update",
            json!({"note": "Mine", "revision": "not-a-revision", "body": "x"}),
        );
        assert!(is_error(&result));
        assert!(
            text(&result).contains("`revision` must be"),
            "{}",
            text(&result)
        );
    }

    #[test]
    fn update_refuses_to_change_a_note_the_owner_wrote() {
        let (_dir, vault) = vault();
        make(&vault, "Mine.md", "text");
        let revision = Revision::of("text").to_string();
        let result = run(
            &vault,
            "update",
            json!({"note": "Mine", "revision": revision, "body": "changed"}),
        );
        assert!(is_error(&result));
        assert!(
            text(&result).contains("agents cannot change"),
            "{}",
            text(&result)
        );
    }

    #[test]
    fn update_with_a_stale_revision_asks_the_agent_to_read_again() {
        let (_dir, vault) = vault();
        let (path, stale) = vault
            .publish(&NewAsset {
                format: Format::Markdown,
                title: "Draft".into(),
                body: "first".into(),
                agent: "Claude".into(),
                sources: Vec::new(),
            })
            .unwrap();
        vault.update_asset(&path, "second", &stale).unwrap();
        let result = run(
            &vault,
            "update",
            json!({"note": path.as_str(), "revision": stale.to_string(), "body": "third"}),
        );
        assert!(is_error(&result));
        assert!(text(&result).contains("Read it again"), "{}", text(&result));
    }

    #[test]
    fn publish_html_writes_a_page_linked_by_its_name() {
        let (_dir, vault) = vault();
        let result = run(
            &vault,
            "publish",
            json!({
                "title": "Report",
                "body": "<!DOCTYPE html>\n<html><body>Chart</body></html>",
                "agent": "Claude",
                "format": "html"
            }),
        );
        assert!(!is_error(&result), "{}", text(&result));
        assert!(
            text(&result).starts_with("path: Inbox/Report.html\nlink: [[Report.html]]\n"),
            "{}",
            text(&result)
        );
    }

    #[test]
    fn publish_refuses_an_unknown_format_and_a_fragment_page() {
        let (_dir, vault) = vault();
        let result = run(
            &vault,
            "publish",
            json!({"title": "X", "body": "x", "agent": "C", "format": "pdf"}),
        );
        assert!(is_error(&result));
        assert!(
            text(&result).contains("\"markdown\", \"typst\" or \"html\""),
            "{}",
            text(&result)
        );
        let result = run(
            &vault,
            "publish",
            json!({"title": "X", "body": "<p>x</p>", "agent": "C", "format": "html"}),
        );
        assert!(is_error(&result));
        assert!(
            text(&result).contains("<!DOCTYPE html>"),
            "{}",
            text(&result)
        );
    }

    #[test]
    fn read_names_the_agent_of_a_published_page() {
        let (_dir, vault) = vault();
        run(
            &vault,
            "publish",
            json!({"title": "Report", "body": "<!DOCTYPE html>\n<p>Hi</p>", "agent": "Claude", "format": "html"}),
        );
        let result = run(&vault, "read", json!({"note": "[[Report.html]]"}));
        assert!(text(&result).contains("agent: Claude"), "{}", text(&result));
        assert!(text(&result).contains("<p>Hi</p>"), "{}", text(&result));
    }
}
