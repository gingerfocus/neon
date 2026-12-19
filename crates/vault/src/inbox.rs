use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    time::SystemTime,
};

use jiff::Timestamp;

use crate::{Entry, Error, NotePath, Result, Revision, Vault, front_matter};

/// The folder where agents' work arrives.
pub const INBOX: &str = "Inbox";
/// The folder whose subfolders are projects.
pub const PROJECTS: &str = "Projects";

/// Longest file stem, in bytes, that a title may become.
const MAX_NAME: usize = 120;
/// Characters that a title may not keep, because links or file systems reject them.
const FORBIDDEN: [char; 13] = [
    '/', '\\', ':', '*', '?', '"', '<', '>', '|', '#', '^', '[', ']',
];

/// Something an agent wants to publish.
#[derive(Clone, Debug)]
pub struct NewAsset {
    /// Becomes the file name, so it is also what links to the asset use.
    pub title: String,
    /// Markdown without front matter.
    pub body: String,
    /// Who made it, such as `Claude`.
    pub agent: String,
    /// Names of the notes it was made from, with or without `[[ ]]`.
    pub sources: Vec<String>,
}

/// Where an asset came from, read from its front matter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    pub agent: String,
    pub published: Option<SystemTime>,
    /// Link targets, without `[[ ]]`.
    pub sources: Vec<String>,
}

/// A note in the inbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxItem {
    pub path: NotePath,
    /// When it was published, or last modified if that is not known.
    pub arrived: SystemTime,
    /// `None` for a note that no agent published.
    pub provenance: Option<Provenance>,
}

/// A direct subfolder of `Projects/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    /// Every note in it, at any depth, sorted by path.
    pub notes: Vec<Entry>,
}

impl Provenance {
    /// Reads the front matter of a note. `None` unless it says `neon: asset`.
    pub fn of(text: &str) -> Option<Self> {
        let (block, _) = front_matter::split(text);
        let block = block?;
        if front_matter::scalar(block, "neon")? != "asset" {
            return None;
        }
        let agent = front_matter::scalar(block, "agent").unwrap_or_default();
        let published = front_matter::scalar(block, "published")
            .and_then(|text| text.parse::<Timestamp>().ok())
            .map(SystemTime::from);
        let sources = front_matter::list(block, "sources")
            .iter()
            .map(|source| link_target(source))
            .filter(|target| !target.is_empty())
            .collect();
        Some(Self {
            agent,
            published,
            sources,
        })
    }
}

impl Vault {
    /// Writes an asset to the inbox with its provenance in front matter.
    ///
    /// The file takes the title's name. If any note in the vault already has that
    /// name, ` 2`, ` 3` and so on is added, so a link by name stays unambiguous.
    pub fn publish(&self, asset: &NewAsset) -> Result<(NotePath, Revision)> {
        let title = file_title(&asset.title)?;
        let agent = asset.agent.trim().replace(['\n', '\r'], " ");
        if agent.is_empty() {
            return Err(Error::InvalidName(asset.agent.clone()));
        }
        let sources = asset
            .sources
            .iter()
            .map(|source| source_target(source))
            .collect::<Result<Vec<_>>>()?;
        let body = asset_body(&asset.body)?;
        // Whole seconds, so the file reads back as the same instant.
        let published = Timestamp::from_second(Timestamp::now().as_second())
            .expect("the current time is in range");
        let text = asset_text(&agent, published, &sources, &body);

        let taken: HashSet<String> = self
            .list()?
            .iter()
            .map(|entry| entry.path.name().to_lowercase())
            .collect();
        let mut number = 1;
        loop {
            let name = numbered(&title, number);
            number += 1;
            if taken.contains(&name.to_lowercase()) {
                continue;
            }
            let path = NotePath::new(format!("{INBOX}/{name}.md"))?;
            match self.create(&path, &text) {
                Ok(revision) => return Ok((path, revision)),
                // Another writer took the name since the listing; try the next.
                Err(Error::Exists(_)) => continue,
                Err(error) => return Err(error),
            }
        }
    }

    /// Replaces an asset's body if it is still at `base`, keeping its front
    /// matter byte for byte. Works wherever the asset has been moved to.
    pub fn update_asset(&self, path: &NotePath, body: &str, base: &Revision) -> Result<Revision> {
        let note = self.read(path)?;
        if Provenance::of(&note.text).is_none() {
            return Err(Error::NotAsset(path.clone()));
        }
        if note.revision != *base {
            return Err(Error::Conflict {
                path: path.clone(),
                current: note.revision,
            });
        }
        let body = asset_body(body)?;
        let (block, _) = front_matter::split(&note.text);
        let mut text = block.unwrap_or_default().to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
        text.push_str(&body);
        self.save(path, &text, base)
    }

    /// The notes directly or deeper in `Inbox/`, newest first.
    pub fn inbox(&self) -> Result<Vec<InboxItem>> {
        let prefix = format!("{INBOX}/");
        let mut items = Vec::new();
        for entry in self.list()? {
            if !entry.path.as_str().starts_with(&prefix) {
                continue;
            }
            let provenance = match self.read(&entry.path) {
                Ok(note) => Provenance::of(&note.text),
                Err(Error::NotUtf8(_)) => None,
                Err(Error::NotFound(_)) => continue,
                Err(error) => return Err(error),
            };
            let arrived = provenance
                .as_ref()
                .and_then(|known| known.published)
                .unwrap_or(entry.modified);
            items.push(InboxItem {
                path: entry.path,
                arrived,
                provenance,
            });
        }
        items.sort_by(|a, b| b.arrived.cmp(&a.arrived).then_with(|| a.path.cmp(&b.path)));
        Ok(items)
    }

    /// Every project, sorted by name ignoring case. Empty ones are included.
    pub fn projects(&self) -> Result<Vec<Project>> {
        let dir = self.projects_dir();
        if !plain_folder(&dir)? {
            return Ok(Vec::new());
        }
        let prefix = format!("{PROJECTS}/");
        let mut notes: HashMap<String, Vec<Entry>> = HashMap::new();
        for entry in self.list()? {
            let owner = entry
                .path
                .as_str()
                .strip_prefix(&prefix)
                .and_then(|rest| rest.split_once('/'))
                .map(|(project, _)| project.to_string());
            if let Some(project) = owner {
                notes.entry(project).or_default().push(entry);
            }
        }
        let mut projects = Vec::new();
        for item in fs::read_dir(&dir).map_err(io_at(&dir))? {
            let Some(item) = present(item, &dir)? else {
                continue;
            };
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Some(kind) = present(item.file_type(), &dir)? else {
                continue;
            };
            if kind.is_dir() {
                let notes = notes.remove(&name).unwrap_or_default();
                projects.push(Project { name, notes });
            }
        }
        projects.sort_by_key(|project| (project.name.to_lowercase(), project.name.clone()));
        Ok(projects)
    }

    /// Makes an empty project. Succeeds if it already exists.
    pub fn create_project(&self, name: &str) -> Result<()> {
        let name = project_name(name)?;
        let dir = self.projects_dir();
        ensure_folder(&dir)?;
        let folder = find_project(&dir, name)?.unwrap_or_else(|| name.to_string());
        ensure_folder(&dir.join(folder))
    }

    /// Moves a note into a project and returns its new path. Never replaces a file.
    pub fn place(&self, path: &NotePath, project: &str) -> Result<NotePath> {
        let name = project_name(project)?;
        let dir = self.projects_dir();
        let existing = if plain_folder(&dir)? {
            find_project(&dir, name)?
        } else {
            None
        };
        let Some(folder) = existing else {
            return Err(Error::InvalidName(project.to_string()));
        };
        if !plain_folder(&dir.join(&folder))? {
            return Err(Error::InvalidName(project.to_string()));
        }
        let dest = NotePath::new(format!("{PROJECTS}/{folder}/{}.md", path.name()))?;
        if dest != *path {
            self.rename(path, &dest)?;
        }
        Ok(dest)
    }

    fn projects_dir(&self) -> PathBuf {
        self.root().join(PROJECTS)
    }
}

/// The body as stored in an asset: no leading blank lines, and exactly one
/// trailing newline unless it is empty.
fn asset_body(body: &str) -> Result<String> {
    let body: String = body
        .split_inclusive('\n')
        .skip_while(|line| line.trim().is_empty())
        .collect();
    if front_matter::split(&body).0.is_some() {
        return Err(Error::HasFrontMatter);
    }
    let trimmed = body.trim_end();
    Ok(if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    })
}

fn asset_text(agent: &str, published: Timestamp, sources: &[String], body: &str) -> String {
    let mut text = format!(
        "---\nneon: asset\nagent: {}\npublished: {published}\n",
        front_matter::quote(agent)
    );
    if !sources.is_empty() {
        text.push_str("sources:\n");
        for source in sources {
            let link = front_matter::quote(&format!("[[{source}]]"));
            text.push_str(&format!("  - {link}\n"));
        }
    }
    text.push_str("---\n\n");
    text.push_str(body);
    text
}

/// The note name a title becomes: no forbidden or control characters, single
/// spaces, no leading or trailing dots, no `.md`, at most [`MAX_NAME`] bytes.
fn file_title(title: &str) -> Result<String> {
    let spaced: String = title
        .chars()
        .map(|c| {
            if FORBIDDEN.contains(&c) || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut name = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    loop {
        let trimmed = strip_md(&name).trim_matches(|c: char| c == '.' || c.is_whitespace());
        if trimmed.len() == name.len() {
            break;
        }
        name = trimmed.to_string();
    }
    let name = cut(&name, MAX_NAME).trim_end();
    if name.is_empty() {
        return Err(Error::InvalidName(title.to_string()));
    }
    Ok(name.to_string())
}

/// The stem for the `number`th note with this title. The first is the title
/// itself; later ones get a ` N` suffix within the length limit.
fn numbered(title: &str, number: usize) -> String {
    if number == 1 {
        return title.to_string();
    }
    let suffix = format!(" {number}");
    format!("{}{suffix}", cut(title, MAX_NAME - suffix.len()).trim_end())
}

/// A source as written, reduced to the name a link would use.
fn source_target(source: &str) -> Result<String> {
    let target = link_target(source);
    if target.is_empty()
        || target.contains("[[")
        || target.contains("]]")
        || target.contains(['\n', '\r'])
    {
        return Err(Error::InvalidName(source.to_string()));
    }
    Ok(target)
}

/// A link's target without surrounding `[[ ]]` or an `|alias`.
fn link_target(text: &str) -> String {
    let text = text.trim();
    let inner = text
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .unwrap_or(text);
    inner.split('|').next().unwrap_or("").trim().to_string()
}

/// `text` without a trailing `.md`, ignoring case.
fn strip_md(text: &str) -> &str {
    let Some(at) = text.len().checked_sub(3) else {
        return text;
    };
    match text.get(at..) {
        Some(tail) if tail.eq_ignore_ascii_case(".md") => &text[..at],
        _ => text,
    }
}

/// The longest prefix of `text` that is at most `max` bytes and ends on a character.
fn cut(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A project name as given, trimmed, if it is one visible folder name.
fn project_name(name: &str) -> Result<&str> {
    let trimmed = name.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= MAX_NAME
        && !trimmed.starts_with('.')
        && !trimmed.contains(['/', '\\'])
        && !trimmed.chars().any(char::is_control);
    if valid {
        Ok(trimmed)
    } else {
        Err(Error::InvalidName(name.to_string()))
    }
}

/// The name on disk of the project called `name`, ignoring case. An exact
/// match wins over one that differs only in case.
fn find_project(dir: &Path, name: &str) -> Result<Option<String>> {
    let wanted = name.to_lowercase();
    let mut matches = Vec::new();
    for item in fs::read_dir(dir).map_err(io_at(dir))? {
        let Some(item) = present(item, dir)? else {
            continue;
        };
        if let Ok(found) = item.file_name().into_string()
            && found.to_lowercase() == wanted
        {
            matches.push(found);
        }
    }
    matches.sort();
    Ok(matches
        .iter()
        .find(|found| found.as_str() == name)
        .or(matches.first())
        .cloned())
}

/// Whether `path` is a real folder. `false` when nothing is there. A symbolic
/// link or any other kind of file is an error, so it is never followed.
fn plain_folder(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(Error::Io(
            path.to_path_buf(),
            io::Error::new(ErrorKind::InvalidInput, "not a plain folder"),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_at(path)(error)),
    }
}

/// Makes `path` a real folder if nothing is there, and checks that it is one.
fn ensure_folder(path: &Path) -> Result<()> {
    if plain_folder(path)? {
        return Ok(());
    }
    match fs::create_dir(path) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(io_at(path)(error)),
        _ => plain_folder(path).map(|_| ()),
    }
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |error| Error::Io(path.to_path_buf(), error)
}

/// Treats an entry that vanished during a walk as absent rather than as an error.
fn present<T>(result: io::Result<T>, path: &Path) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::Io(path.to_path_buf(), error)),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;

    fn note(path: &str) -> NotePath {
        NotePath::new(path).expect("test path is valid")
    }

    fn open() -> (TempDir, Vault) {
        let dir = tempfile::tempdir().expect("temp dir");
        let vault = Vault::open(dir.path()).expect("open vault");
        (dir, vault)
    }

    fn asset(title: &str, body: &str) -> NewAsset {
        NewAsset {
            title: title.to_string(),
            body: body.to_string(),
            agent: "Claude".to_string(),
            sources: Vec::new(),
        }
    }

    fn publish(vault: &Vault, title: &str) -> NotePath {
        vault.publish(&asset(title, "Body\n")).expect("publish").0
    }

    fn file(dir: &TempDir, path: &str) -> String {
        fs::read_to_string(dir.path().join(path)).expect("read file")
    }

    fn write(dir: &TempDir, path: &str, text: &str) {
        let full = dir.path().join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("make folders");
        fs::write(full, text).expect("write file");
    }

    #[test]
    fn publish_writes_the_asset_format_exactly() {
        let (dir, vault) = open();
        let (path, revision) = vault
            .publish(&NewAsset {
                title: "Orbit notes".to_string(),
                body: "\n\nHello\n\n\n".to_string(),
                agent: "Claude".to_string(),
                sources: vec!["[[Some note]]".to_string()],
            })
            .expect("publish");
        assert_eq!(path, note("Inbox/Orbit notes.md"));
        let text = file(&dir, "Inbox/Orbit notes.md");
        let published = text
            .lines()
            .find_map(|line| line.strip_prefix("published: "))
            .expect("published line");
        assert!(published.ends_with('Z') && !published.contains('.'));
        assert_eq!(
            text,
            format!(
                "---\nneon: asset\nagent: \"Claude\"\npublished: {published}\nsources:\n  - \"[[Some note]]\"\n---\n\nHello\n"
            )
        );
        assert_eq!(revision, Revision::of(&text));
    }

    #[test]
    fn publish_leaves_out_sources_when_there_are_none() {
        let (dir, vault) = open();
        publish(&vault, "Plain");
        let text = file(&dir, "Inbox/Plain.md");
        assert!(!text.contains("sources"));
    }

    #[test]
    fn provenance_reads_back_what_publish_wrote() {
        let (_dir, vault) = open();
        let (path, _) = vault
            .publish(&NewAsset {
                title: "Read back".to_string(),
                body: "Body".to_string(),
                agent: "Claude".to_string(),
                sources: vec![
                    "Plain".to_string(),
                    "[[Linked|alias]]".to_string(),
                    "  [[ Spaced ]]  ".to_string(),
                ],
            })
            .expect("publish");
        let text = vault.read(&path).expect("read").text;
        let provenance = Provenance::of(&text).expect("asset");
        assert_eq!(provenance.agent, "Claude");
        assert_eq!(provenance.sources, ["Plain", "Linked", "Spaced"]);
        let when = provenance.published.expect("published");
        let whole = when
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("after epoch");
        assert_eq!(whole.subsec_nanos(), 0);
    }

    #[test]
    fn agent_names_with_quotes_and_backslashes_round_trip() {
        let (_dir, vault) = open();
        let agent = "Ann \"the\" \\ agent\nsecond line\t";
        let (path, _) = vault
            .publish(&NewAsset {
                agent: agent.to_string(),
                ..asset("Quoted", "Body")
            })
            .expect("publish");
        let text = vault.read(&path).expect("read").text;
        let provenance = Provenance::of(&text).expect("asset");
        assert_eq!(provenance.agent, "Ann \"the\" \\ agent second line");
    }

    #[test]
    fn publish_rejects_an_empty_or_blank_agent() {
        let (_dir, vault) = open();
        for agent in ["", "  \n "] {
            let error = vault
                .publish(&NewAsset {
                    agent: agent.to_string(),
                    ..asset("Anon", "Body")
                })
                .expect_err("agent");
            assert!(matches!(error, Error::InvalidName(_)));
        }
    }

    #[test]
    fn publish_rejects_bad_sources() {
        let (_dir, vault) = open();
        for source in [
            "",
            "[[]]",
            "[[a]]]]",
            "a[[b",
            "line\nbreak",
            " | only alias",
        ] {
            let error = vault
                .publish(&NewAsset {
                    sources: vec![source.to_string()],
                    ..asset("Bad source", "Body")
                })
                .expect_err(source);
            assert!(matches!(error, Error::InvalidName(ref name) if name.as_str() == source));
        }
    }

    #[test]
    fn publish_refuses_a_body_with_front_matter() {
        let (_dir, vault) = open();
        let error = vault
            .publish(&asset("Nested", "\n---\nneon: asset\n---\nText"))
            .expect_err("front matter");
        assert!(matches!(error, Error::HasFrontMatter));
    }

    #[test]
    fn publish_accepts_a_horizontal_rule_in_the_body() {
        let (dir, vault) = open();
        let body = "Intro\n\n---\n\nMore\n";
        let (path, _) = vault.publish(&asset("Rule", body)).expect("publish");
        let text = file(&dir, path.as_str());
        assert!(text.ends_with(&format!("---\n\n{body}")));
    }

    #[test]
    fn body_drops_leading_blank_lines_and_keeps_one_final_newline() {
        let (dir, vault) = open();
        vault
            .publish(&asset("Spacing", "  \n\t\nFirst\n\nLast\n\n\n"))
            .expect("publish");
        assert!(file(&dir, "Inbox/Spacing.md").ends_with("---\n\nFirst\n\nLast\n"));
    }

    #[test]
    fn titles_become_file_names_without_forbidden_characters() {
        let (dir, vault) = open();
        let (path, _) = vault
            .publish(&asset("  a/b:c*d?\"e<f>g|h#i^j[k]l\u{7}m\tn  ", "Body"))
            .expect("publish");
        assert_eq!(path, note("Inbox/a b c d e f g h i j k l m n.md"));
        assert!(dir.path().join(path.as_str()).is_file());
    }

    #[test]
    fn a_trailing_md_and_edge_dots_are_removed_from_titles() {
        let (_dir, vault) = open();
        assert_eq!(publish(&vault, "Notes.MD"), note("Inbox/Notes.md"));
        assert_eq!(publish(&vault, "...Dots..."), note("Inbox/Dots.md"));
        assert_eq!(publish(&vault, "Notes.md.md"), note("Inbox/Notes 2.md"));
    }

    #[test]
    fn a_title_with_nothing_left_is_refused() {
        let (_dir, vault) = open();
        for title in ["", "   ", "...", ".md", "/\\:", "\n"] {
            let error = vault.publish(&asset(title, "Body")).expect_err(title);
            assert!(matches!(error, Error::InvalidName(_)), "{title:?}");
        }
    }

    #[test]
    fn unicode_titles_are_cut_on_a_character_boundary() {
        let (_dir, vault) = open();
        let title = "é".repeat(100);
        let path = publish(&vault, &title);
        let name = path.name();
        assert!(name.len() <= MAX_NAME);
        assert!(name.chars().all(|c| c == 'é'));
        assert_eq!(name.len(), 120);

        let title = format!("{}日本語", "a".repeat(118));
        let path = publish(&vault, &title);
        assert_eq!(path.name(), "a".repeat(118));
    }

    #[test]
    fn a_suffix_keeps_the_name_within_the_limit() {
        let (_dir, vault) = open();
        let title = "é".repeat(100);
        publish(&vault, &title);
        let second = publish(&vault, &title);
        assert_eq!(second.name(), format!("{} 2", "é".repeat(59)));
        assert!(second.name().len() <= MAX_NAME);
    }

    #[test]
    fn names_clash_case_insensitively_across_folders() {
        let (dir, vault) = open();
        write(&dir, "Projects/Orbits/Notes.md", "x");
        assert_eq!(publish(&vault, "notes"), note("Inbox/notes 2.md"));
        assert_eq!(publish(&vault, "NOTES"), note("Inbox/NOTES 3.md"));
        assert_eq!(publish(&vault, "Other"), note("Inbox/Other.md"));
    }

    #[test]
    fn a_name_taken_by_a_non_asset_note_is_numbered_too() {
        let (dir, vault) = open();
        write(&dir, "Plain.md", "not an asset");
        assert_eq!(publish(&vault, "Plain"), note("Inbox/Plain 2.md"));
    }

    #[test]
    fn publish_refuses_to_write_through_a_symlinked_inbox() {
        let (dir, outside) = (
            tempfile::tempdir().expect("dir"),
            tempfile::tempdir().expect("out"),
        );
        let vault = Vault::open(dir.path()).expect("open");
        symlink(outside.path(), dir.path().join(INBOX)).expect("symlink");
        let error = vault
            .publish(&asset("Escape", "Body"))
            .expect_err("symlink");
        assert!(matches!(error, Error::InvalidPath(_)));
        assert!(fs::read_dir(outside.path()).expect("read").next().is_none());
    }

    #[test]
    fn update_keeps_user_front_matter_after_the_asset_is_moved() {
        let (dir, vault) = open();
        let (path, _) = vault
            .publish(&NewAsset {
                sources: vec!["One".to_string()],
                ..asset("Draft", "First version\n")
            })
            .expect("publish");
        // A person adds a key to the front matter by hand.
        let edited =
            file(&dir, "Inbox/Draft.md").replacen("neon: asset\n", "neon: asset\ntags: kept\n", 1);
        fs::write(dir.path().join("Inbox/Draft.md"), &edited).expect("write");

        vault.create_project("Orbits").expect("project");
        let moved = vault.place(&path, "Orbits").expect("place");
        let base = vault.read(&moved).expect("read").revision;
        let revision = vault
            .update_asset(&moved, "Second version", &base)
            .expect("update");

        let after = file(&dir, moved.as_str());
        let block_end = edited.find("\n---\n").expect("closing fence") + "\n---\n".len();
        assert!(after.starts_with(&edited[..block_end]));
        assert!(after.contains("tags: kept\n"));
        assert!(after.ends_with("---\n\nSecond version\n"));
        assert_eq!(revision, Revision::of(&after));
        assert_eq!(Provenance::of(&after).expect("asset").agent, "Claude");
    }

    #[test]
    fn update_keeps_the_front_matter_bytes_exactly() {
        let (dir, vault) = open();
        let block = "---\r\nneon: asset\r\nagent: \"Claude\"\r\npublished: 2026-12-18T09:30:00Z\r\nowner: \"keep  # this\"\r\n---\r\n";
        write(&dir, "Inbox/Crlf.md", &format!("{block}\r\nOld\r\n"));
        let path = note("Inbox/Crlf.md");
        let base = vault.read(&path).expect("read").revision;
        vault.update_asset(&path, "New", &base).expect("update");
        assert_eq!(file(&dir, "Inbox/Crlf.md"), format!("{block}\nNew\n"));
    }

    #[test]
    fn update_refuses_a_stale_base_and_leaves_the_note_alone() {
        let (dir, vault) = open();
        let (path, first) = vault.publish(&asset("Stale", "One\n")).expect("publish");
        vault.update_asset(&path, "Two", &first).expect("update");
        let error = vault
            .update_asset(&path, "Three", &first)
            .expect_err("stale");
        assert!(matches!(error, Error::Conflict { path: ref at, .. } if *at == path));
        assert!(file(&dir, "Inbox/Stale.md").ends_with("\nTwo\n"));
    }

    #[test]
    fn update_refuses_a_note_that_no_agent_published() {
        let (dir, vault) = open();
        write(&dir, "Plain.md", "text");
        let path = note("Plain.md");
        let base = vault.read(&path).expect("read").revision;
        let error = vault
            .update_asset(&path, "New", &base)
            .expect_err("not asset");
        assert!(matches!(error, Error::NotAsset(_)));
    }

    #[test]
    fn update_checks_asset_then_conflict_then_front_matter() {
        let (dir, vault) = open();
        write(&dir, "Plain.md", "text");
        let plain = note("Plain.md");
        let stale = Revision::from_hex("nope");
        let error = vault
            .update_asset(&plain, "---\na: b\n---\n", &stale)
            .expect_err("order");
        assert!(matches!(error, Error::NotAsset(_)));

        let (path, base) = vault.publish(&asset("Order", "Body")).expect("publish");
        let error = vault
            .update_asset(&path, "---\na: b\n---\n", &stale)
            .expect_err("order");
        assert!(matches!(error, Error::Conflict { .. }));
        let error = vault
            .update_asset(&path, "---\na: b\n---\n", &base)
            .expect_err("front matter");
        assert!(matches!(error, Error::HasFrontMatter));
    }

    #[test]
    fn inbox_lists_newest_first_and_ties_by_path() {
        let (dir, vault) = open();
        let stamp = |second: i64| {
            format!(
                "---\nneon: asset\nagent: a\npublished: {}\n---\n\nx\n",
                Timestamp::from_second(second).expect("time")
            )
        };
        write(&dir, "Inbox/old.md", &stamp(1_000));
        write(&dir, "Inbox/new.md", &stamp(2_000));
        write(&dir, "Inbox/Sub/tie-b.md", &stamp(1_500));
        write(&dir, "Inbox/Sub/tie-a.md", &stamp(1_500));
        let paths: Vec<String> = vault
            .inbox()
            .expect("inbox")
            .iter()
            .map(|item| item.path.to_string())
            .collect();
        assert_eq!(
            paths,
            [
                "Inbox/new.md",
                "Inbox/Sub/tie-a.md",
                "Inbox/Sub/tie-b.md",
                "Inbox/old.md"
            ]
        );
    }

    #[test]
    fn inbox_uses_modified_time_when_the_note_is_not_an_asset() {
        let (dir, vault) = open();
        write(&dir, "Inbox/hand.md", "just typed");
        let items = vault.inbox().expect("inbox");
        assert_eq!(items.len(), 1);
        assert!(items[0].provenance.is_none());
        let modified = vault.list().expect("list")[0].modified;
        assert_eq!(items[0].arrived, modified);
    }

    #[test]
    fn inbox_lists_a_non_utf8_note_without_provenance() {
        let (dir, vault) = open();
        fs::create_dir_all(dir.path().join("Inbox")).expect("inbox");
        fs::write(dir.path().join("Inbox/binary.md"), [0xff, 0xfe, b'\n']).expect("write");
        let items = vault.inbox().expect("inbox");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, note("Inbox/binary.md"));
        assert!(items[0].provenance.is_none());
    }

    #[test]
    fn inbox_ignores_notes_outside_it() {
        let (dir, vault) = open();
        write(&dir, "Elsewhere.md", "---\nneon: asset\n---\n");
        assert!(vault.inbox().expect("inbox").is_empty());
    }

    #[test]
    fn projects_are_sorted_ignoring_case_and_include_empty_ones() {
        let (dir, vault) = open();
        write(&dir, "Projects/beta/one.md", "x");
        write(&dir, "Projects/Alpha/deep/er/two.md", "x");
        fs::create_dir_all(dir.path().join("Projects/empty")).expect("empty");
        fs::create_dir_all(dir.path().join("Projects/.hidden")).expect("hidden");
        write(&dir, "Projects/loose.md", "not in a project");
        let projects = vault.projects().expect("projects");
        let names: Vec<&str> = projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta", "empty"]);
        assert_eq!(projects[0].notes.len(), 1);
        assert_eq!(
            projects[0].notes[0].path,
            note("Projects/Alpha/deep/er/two.md")
        );
        assert!(projects[2].notes.is_empty());
    }

    #[test]
    fn a_missing_projects_folder_gives_no_projects() {
        let (_dir, vault) = open();
        assert!(vault.projects().expect("projects").is_empty());
    }

    #[test]
    fn projects_skip_symlinks_and_refuse_a_linked_projects_folder() {
        let (dir, outside) = (
            tempfile::tempdir().expect("dir"),
            tempfile::tempdir().expect("out"),
        );
        let vault = Vault::open(dir.path()).expect("open");
        fs::create_dir_all(outside.path().join("Real")).expect("real");
        fs::create_dir_all(dir.path().join("Projects")).expect("projects");
        symlink(
            outside.path().join("Real"),
            dir.path().join("Projects/Link"),
        )
        .expect("link");
        let names: Vec<String> = vault
            .projects()
            .expect("projects")
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert!(names.is_empty());

        fs::remove_dir_all(dir.path().join("Projects")).expect("remove");
        symlink(outside.path(), dir.path().join("Projects")).expect("link projects");
        assert!(vault.projects().is_err());
    }

    #[test]
    fn create_project_makes_the_folder_and_is_idempotent() {
        let (dir, vault) = open();
        vault.create_project("  Orbits  ").expect("create");
        vault.create_project("Orbits").expect("again");
        assert!(dir.path().join("Projects/Orbits").is_dir());
        let names: Vec<String> = vault
            .projects()
            .expect("projects")
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["Orbits"]);
    }

    #[test]
    fn a_case_variant_of_an_existing_project_is_that_project() {
        let (dir, vault) = open();
        vault.create_project("Orbits").expect("create");
        vault.create_project("ORBITS").expect("variant");
        let names: Vec<String> = vault
            .projects()
            .expect("projects")
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["Orbits"]);
        let (path, _) = vault.publish(&asset("Moon", "Body")).expect("publish");
        let moved = vault.place(&path, "orbits").expect("place");
        assert_eq!(moved, note("Projects/Orbits/Moon.md"));
        assert!(dir.path().join("Projects/Orbits/Moon.md").is_file());
    }

    #[test]
    fn project_names_must_be_one_visible_component() {
        let (_dir, vault) = open();
        let long = "x".repeat(121);
        for name in [
            "",
            "   ",
            ".hidden",
            "a/b",
            "a\\b",
            "tab\tname",
            "new\nline",
            long.as_str(),
        ] {
            let error = vault.create_project(name).expect_err(name);
            assert!(matches!(error, Error::InvalidName(_)), "{name:?}");
        }
        vault
            .create_project(&"x".repeat(120))
            .expect("120 bytes is fine");
    }

    #[test]
    fn place_moves_a_note_into_an_existing_project() {
        let (dir, vault) = open();
        vault.create_project("Orbits").expect("create");
        let (path, _) = vault.publish(&asset("Moon", "Body")).expect("publish");
        let moved = vault.place(&path, "Orbits").expect("place");
        assert_eq!(moved, note("Projects/Orbits/Moon.md"));
        assert!(!dir.path().join("Inbox/Moon.md").exists());
        assert_eq!(vault.place(&moved, "Orbits").expect("again"), moved);
    }

    #[test]
    fn place_needs_an_existing_project() {
        let (_dir, vault) = open();
        let (path, _) = vault.publish(&asset("Moon", "Body")).expect("publish");
        let error = vault.place(&path, "Missing").expect_err("missing");
        assert!(matches!(error, Error::InvalidName(ref name) if name == "Missing"));
        let error = vault.place(&path, "../Up").expect_err("invalid");
        assert!(matches!(error, Error::InvalidName(_)));
    }

    #[test]
    fn place_never_replaces_a_different_note() {
        let (dir, vault) = open();
        vault.create_project("Orbits").expect("create");
        let (path, _) = vault.publish(&asset("Moon", "Body")).expect("publish");
        // Written behind the vault's back, after the name was checked.
        write(&dir, "Projects/Orbits/Moon.md", "already here");
        let error = vault.place(&path, "Orbits").expect_err("exists");
        assert!(matches!(error, Error::Exists(_)));
        assert_eq!(file(&dir, "Projects/Orbits/Moon.md"), "already here");
        assert!(dir.path().join(path.as_str()).is_file());
    }

    #[test]
    fn a_symlinked_project_is_refused_and_nothing_is_written_outside() {
        let (dir, outside) = (
            tempfile::tempdir().expect("dir"),
            tempfile::tempdir().expect("out"),
        );
        let vault = Vault::open(dir.path()).expect("open");
        fs::create_dir_all(dir.path().join("Projects")).expect("projects");
        symlink(outside.path(), dir.path().join("Projects/Evil")).expect("link");
        let (path, _) = vault.publish(&asset("Escape", "Body")).expect("publish");

        assert!(vault.create_project("Evil").is_err());
        assert!(vault.place(&path, "Evil").is_err());
        assert!(vault.place(&path, "evil").is_err());
        assert!(fs::read_dir(outside.path()).expect("read").next().is_none());
        assert!(dir.path().join(path.as_str()).is_file());
    }

    #[test]
    fn a_project_that_is_a_file_is_an_error() {
        let (dir, vault) = open();
        write(&dir, "Projects/Notes", "a file");
        assert!(vault.create_project("Notes").is_err());
        let (path, _) = vault.publish(&asset("Plan", "Body")).expect("publish");
        assert!(vault.place(&path, "Notes").is_err());
        assert_eq!(file(&dir, "Projects/Notes"), "a file");
    }

    #[test]
    fn a_linked_projects_folder_is_refused_for_writing() {
        let (dir, outside) = (
            tempfile::tempdir().expect("dir"),
            tempfile::tempdir().expect("out"),
        );
        let vault = Vault::open(dir.path()).expect("open");
        symlink(outside.path(), dir.path().join("Projects")).expect("link");
        assert!(vault.create_project("Orbits").is_err());
        assert!(fs::read_dir(outside.path()).expect("read").next().is_none());
    }
}
