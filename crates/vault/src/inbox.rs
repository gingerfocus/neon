use std::{
    collections::HashSet,
    fs::File,
    io::{BufReader, ErrorKind},
    time::SystemTime,
};

use jiff::Timestamp;

use crate::{
    Error, Kind, Link, Note, NotePath, Result, Revision, Vault, front_matter, links, vault::io_at,
};

/// The folder where agents' work arrives.
pub const INBOX: &str = "Inbox";
const INBOX_PREFIX: &str = "Inbox/";

/// Longest file stem, in bytes, that a title may become.
const MAX_NAME: usize = 120;
/// Characters that a title may not keep, because links or file systems reject them.
const FORBIDDEN: [char; 13] = [
    '/', '\\', ':', '*', '?', '"', '<', '>', '|', '#', '^', '[', ']',
];

/// What an asset is written in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Markdown,
    Html,
    Typst,
}

/// Something an agent wants to publish.
#[derive(Clone, Debug)]
pub struct NewAsset {
    pub format: Format,
    /// Becomes the file name, so it is also what links to the asset use.
    pub title: String,
    /// Markdown without front matter, a whole HTML document, or Typst.
    pub body: String,
    /// Who made it, such as `Claude`.
    pub agent: String,
    /// Names of the notes it was made from, with or without `[[ ]]`.
    pub sources: Vec<String>,
}

/// Where an asset came from, read from its front matter or, for a page or a Typst
/// document, from the comment at its top.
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

impl Provenance {
    /// Reads the provenance at the top of a text, whichever form it has.
    #[cfg(test)]
    fn of(text: &str) -> Option<Self> {
        let block = front_matter::split(text)
            .0
            .or(front_matter::split_comment(text, front_matter::HTML).0)
            .or(front_matter::split_comment(text, front_matter::TYPST).0)?;
        Self::parse(block)
    }

    /// Reads the provenance of a note. A Markdown note is read from its front
    /// matter only, and any other from its comment only, so no form passes for another.
    pub fn of_note(note: &Note) -> Option<Self> {
        Self::parse(provenance_block(&note.path, &note.text)?)
    }

    fn parse(block: &str) -> Option<Self> {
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

/// A page's document without Neon's provenance comment, so the agent's name and
/// sources are not shown or uploaded. Text that is not an asset page is returned whole.
pub fn page(text: &str) -> &str {
    match front_matter::split_comment(text, front_matter::HTML) {
        (Some(block), body) if is_asset_block(block) => body,
        _ => text,
    }
}

impl Vault {
    /// Writes an asset to the inbox with its provenance at the top.
    ///
    /// The file takes the title's name. If any document in the vault already has
    /// that name, ` 2`, ` 3` and so on is added, so a link by name stays unambiguous.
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
        let body = asset_body(asset.format, &asset.body)?;
        // Whole seconds, so the file reads back as the same instant.
        let published = Timestamp::from_second(Timestamp::now().as_second())
            .expect("the current time is in range");
        let text = asset_text(asset.format, &agent, published, &sources, &body);

        let taken: HashSet<String> = self
            .list()?
            .iter()
            .map(|path| path.name().to_lowercase())
            .collect();
        let mut number = 1;
        loop {
            let stem = numbered(&title, number);
            number += 1;
            // Any but a note keeps its ending in its name, as in `Report.html`.
            let (name, file) = match asset.format {
                Format::Markdown => (stem.clone(), format!("{stem}.md")),
                Format::Html => (format!("{stem}.html"), format!("{stem}.html")),
                Format::Typst => (format!("{stem}.typ"), format!("{stem}.typ")),
            };
            if taken.contains(&name.to_lowercase()) {
                continue;
            }
            let path = NotePath::new(format!("{INBOX}/{file}"))?;
            match self.create(&path, &text) {
                Ok(revision) => return Ok((path, revision)),
                // Another writer took the name since the listing; try the next.
                Err(Error::Exists(_)) => continue,
                Err(error) => return Err(error),
            }
        }
    }

    /// Replaces an asset's body if it is still at `base`, keeping its provenance
    /// byte for byte. Works wherever the asset has been moved to.
    pub fn update_asset(&self, path: &NotePath, body: &str, base: &Revision) -> Result<Revision> {
        let note = self.read(path)?;
        if Provenance::of_note(&note).is_none() {
            return Err(Error::NotAsset(path.clone()));
        }
        if note.revision != *base {
            return Err(Error::Conflict {
                path: path.clone(),
                current: note.revision,
            });
        }
        let format = match path.kind() {
            Kind::Markdown => Format::Markdown,
            Kind::Html => Format::Html,
            Kind::Typst => Format::Typst,
            Kind::Latex => return Err(Error::NotAsset(path.clone())),
            Kind::Pdf => return Err(Error::NotUtf8(path.clone())),
        };
        let body = asset_body(format, body)?;
        let block = provenance_block(&note.path, &note.text).unwrap_or_default();
        let mut text = block.to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        // A note keeps a blank line between its front matter and its body.
        if format == Format::Markdown {
            text.push('\n');
        }
        text.push_str(&body);
        self.save(path, &text, base)
    }

    /// The notes directly or deeper in `Inbox/`, newest first.
    pub fn inbox(&self) -> Result<Vec<InboxItem>> {
        self.inbox_among(&self.list()?)
    }

    /// [`Vault::inbox`] for a caller that has listed the notes already.
    pub fn inbox_among(&self, notes: &[NotePath]) -> Result<Vec<InboxItem>> {
        let mut items = Vec::new();
        for path in notes {
            if !path.as_str().starts_with(INBOX_PREFIX) {
                continue;
            }
            // One that vanished since the listing is left out.
            items.extend(self.inbox_item(path)?);
        }
        items.sort_by(|a, b| b.arrived.cmp(&a.arrived).then_with(|| a.path.cmp(&b.path)));
        Ok(items)
    }
}

impl Vault {
    /// Reads only the top of the file: a page in the inbox can be megabytes long.
    fn inbox_item(&self, path: &NotePath) -> Result<Option<InboxItem>> {
        let (file, Some(meta)) = self.checked(path)? else {
            return Ok(None);
        };
        let markers = match path.kind() {
            Kind::Markdown => Some(front_matter::FRONT),
            Kind::Html => Some(front_matter::HTML),
            Kind::Typst => Some(front_matter::TYPST),
            // Agents do not publish LaTeX.
            Kind::Latex | Kind::Pdf => None,
        };
        let provenance = match markers {
            None => None,
            Some(markers) => {
                let head = File::open(&file)
                    .and_then(|open| front_matter::head(BufReader::new(open), markers));
                match head {
                    Ok(head) => String::from_utf8(head)
                        .ok()
                        .and_then(|head| Provenance::parse(provenance_block(path, &head)?)),
                    Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                    Err(error) => return Err(io_at(&file)(error)),
                }
            }
        };
        let arrived = match provenance.as_ref().and_then(|known| known.published) {
            Some(published) => published,
            None => meta.modified().map_err(io_at(&file))?,
        };
        Ok(Some(InboxItem {
            path: path.clone(),
            arrived,
            provenance,
        }))
    }
}

/// The links a note makes, with ranges into its whole text.
///
/// Pages and Typst are code as much as text, where `[[1,2]]` is not a link, so
/// only the links in an asset's comment count: its sources. Their targets
/// are unescaped, but their ranges stay in the raw text, which is what an edit splices.
pub(crate) fn note_links(path: &NotePath, text: &str) -> Vec<Link> {
    if path.kind() == Kind::Markdown {
        return links(text);
    }
    let Some(block) = provenance_block(path, text) else {
        return Vec::new();
    };
    links(block)
        .into_iter()
        .map(|link| Link {
            target: front_matter::unescape(&link.target),
            heading: link.heading.map(|heading| front_matter::unescape(&heading)),
            alias: link.alias.map(|alias| front_matter::unescape(&alias)),
            ..link
        })
        .collect()
}

/// The provenance block at the top of a note, if it has one of the form its path implies.
fn provenance_block<'a>(path: &NotePath, text: &'a str) -> Option<&'a str> {
    match path.kind() {
        Kind::Markdown => front_matter::split(text).0,
        Kind::Html => front_matter::split_comment(text, front_matter::HTML).0,
        Kind::Typst => front_matter::split_comment(text, front_matter::TYPST).0,
        Kind::Latex | Kind::Pdf => None,
    }
}

/// A document as it is sent to Kamio: without the provenance Neon wrote at its top, so
/// its agent and sources are not uploaded. One that is not an asset is returned whole.
pub fn document<'a>(path: &NotePath, text: &'a str) -> &'a str {
    let Some(block) = provenance_block(path, text).filter(|block| is_asset_block(block)) else {
        return text;
    };
    let body = &text[block.len()..];
    match path.kind() {
        Kind::Markdown => body.strip_prefix('\n').unwrap_or(body),
        _ => body,
    }
}

/// Whether a provenance block says `neon: asset`.
fn is_asset_block(block: &str) -> bool {
    front_matter::scalar(block, "neon").as_deref() == Some("asset")
}

/// The body as stored in an asset. A note keeps no leading blank lines and
/// exactly one trailing newline unless it is empty. A page must be a whole HTML
/// document, and keeps its bytes except for leading space and one trailing newline.
fn asset_body(format: Format, body: &str) -> Result<String> {
    match format {
        Format::Markdown => markdown_body(body),
        Format::Html => page_body(body),
        Format::Typst => Ok(format!("{}\n", body.trim())),
    }
}

fn markdown_body(body: &str) -> Result<String> {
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

fn page_body(body: &str) -> Result<String> {
    let body = body.trim_start();
    if !starts_with_ignore_case(body, "<!doctype html") && !starts_with_ignore_case(body, "<html") {
        return Err(Error::NotHtml);
    }
    Ok(format!("{}\n", body.trim_end()))
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// The asset's text: its provenance, then its body. A note's provenance is
/// front matter; any other's is a comment, so the document stays whole after it.
fn asset_text(
    format: Format,
    agent: &str,
    published: Timestamp,
    sources: &[String],
    body: &str,
) -> String {
    let mut lines = format!(
        "neon: asset\nagent: {}\npublished: {published}\n",
        front_matter::quote(agent)
    );
    if !sources.is_empty() {
        lines.push_str("sources:\n");
        for source in sources {
            let link = front_matter::quote(&format!("[[{source}]]"));
            lines.push_str(&format!("  - {link}\n"));
        }
    }
    let (open, close) = match format {
        Format::Markdown => return format!("---\n{lines}---\n\n{body}"),
        Format::Html => front_matter::HTML,
        Format::Typst => front_matter::TYPST,
    };
    format!(
        "{open}\n{}{close}\n{body}",
        front_matter::for_comment(&lines)
    )
}

/// The note name a title becomes: no forbidden or control characters, single
/// spaces, no leading or trailing dots, no document's ending, at most [`MAX_NAME`] bytes.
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
        let trimmed = strip_ending(&name).trim_matches(|c: char| c == '.' || c.is_whitespace());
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

/// `text` without a trailing `.md`, `.html`, `.typ` or `.tex`, ignoring case.
fn strip_ending(text: &str) -> &str {
    for ending in [".md", ".html", ".typ", ".tex"] {
        let Some(at) = text.len().checked_sub(ending.len()) else {
            continue;
        };
        if text
            .get(at..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(ending))
        {
            return &text[..at];
        }
    }
    text
}

/// The longest prefix of `text` that is at most `max` bytes and ends on a character.
fn cut(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use std::fs;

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
            format: Format::Markdown,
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
                format: Format::Markdown,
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
                format: Format::Markdown,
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
                format: Format::Markdown,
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
                    format: Format::Markdown,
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
                    format: Format::Markdown,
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
                format: Format::Markdown,
                sources: vec!["One".to_string()],
                ..asset("Draft", "First version\n")
            })
            .expect("publish");
        // A person adds a key to the front matter by hand.
        let edited =
            file(&dir, "Inbox/Draft.md").replacen("neon: asset\n", "neon: asset\ntags: kept\n", 1);
        fs::write(dir.path().join("Inbox/Draft.md"), &edited).expect("write");

        let moved = NotePath::new(format!("Orbits/{}.md", path.name())).expect("path");
        vault.rename(&path, &moved).expect("move");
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
        let meta = fs::metadata(dir.path().join("Inbox/hand.md")).expect("metadata");
        assert_eq!(items[0].arrived, meta.modified().expect("modified"));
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
    fn inbox_reads_the_top_of_a_page_and_not_its_body() {
        let (dir, vault) = open();
        let top = "neon: asset\nagent: Claude\npublished: 2026-01-02T03:04:05Z\n";
        // Bytes that are not text would fail a read of the whole file.
        let mut page = format!("<!--\n{top}-->\n<html>").into_bytes();
        page.extend([0xff; 64]);
        fs::create_dir_all(dir.path().join("Inbox")).expect("inbox");
        fs::write(dir.path().join("Inbox/page.html"), page).expect("write");
        // Nothing closes this block, so it is not provenance.
        write(&dir, "Inbox/open.md", &format!("---\n{top}"));
        let items = vault.inbox().expect("inbox");
        let agent = |path: &str| {
            let item = items.iter().find(|item| item.path == note(path));
            let known = item.expect("listed").provenance.as_ref();
            known.map(|known| known.agent.clone())
        };
        assert_eq!(agent("Inbox/page.html").as_deref(), Some("Claude"));
        assert_eq!(agent("Inbox/open.md"), None);
    }

    #[test]
    fn inbox_ignores_notes_outside_it() {
        let (dir, vault) = open();
        write(&dir, "Elsewhere.md", "---\nneon: asset\n---\n");
        assert!(vault.inbox().expect("inbox").is_empty());
    }

    fn html_asset(title: &str, body: &str) -> NewAsset {
        NewAsset {
            format: Format::Html,
            title: title.to_string(),
            body: body.to_string(),
            agent: "Claude".to_string(),
            sources: vec!["Orbits".to_string()],
        }
    }

    const DOCUMENT: &str = "<!DOCTYPE html>\n<html><script>var a = [[1,2]];</script></html>\n";

    #[test]
    fn a_page_is_written_with_its_provenance_comment_above_the_document() {
        let (dir, vault) = open();
        let (path, revision) = vault
            .publish(&html_asset("Report", DOCUMENT))
            .expect("publish");
        assert_eq!(path, note("Inbox/Report.html"));
        let text = file(&dir, "Inbox/Report.html");
        assert!(text.starts_with("<!--\nneon: asset\nagent: \"Claude\"\npublished: "));
        assert!(text.contains("\nsources:\n  - \"[[Orbits]]\"\n-->\n<!DOCTYPE html>"));
        assert!(text.ends_with(DOCUMENT));
        assert_eq!(revision, Revision::of(&text));
    }

    #[test]
    fn a_typst_document_keeps_its_provenance_in_a_comment_that_nothing_closes_early() {
        let (_dir, vault) = open();
        let asset = NewAsset {
            format: Format::Typst,
            title: "Orbits.typ".into(),
            body: "\n= Orbits\n#grid([[x]])\n\n".into(),
            agent: "Cla*/ude".into(),
            sources: vec!["Two */ bodies".into()],
        };
        let (path, revision) = vault.publish(&asset).expect("publish");
        assert_eq!(path.as_str(), "Inbox/Orbits.typ");
        let note = vault.read(&path).expect("read");
        assert!(note.text.starts_with("/*\nneon: asset\n"));
        assert_eq!(note.text.matches("*/").count(), 1, "{}", note.text);
        assert!(note.text.ends_with("*/\n= Orbits\n#grid([[x]])\n"));
        let known = Provenance::of_note(&note).expect("provenance");
        assert_eq!(known.agent, "Cla*/ude");
        assert_eq!(known.sources, ["Two */ bodies"]);
        let targets: Vec<_> = note_links(&note.path, &note.text)
            .into_iter()
            .map(|l| l.target)
            .collect();
        assert_eq!(targets, ["Two */ bodies"]);

        vault.update_asset(&path, "new", &revision).expect("update");
        let updated = vault.read(&path).expect("read").text;
        assert_eq!(
            updated,
            note.text.replace("= Orbits\n#grid([[x]])\n", "new\n")
        );
    }

    #[test]
    fn a_page_title_keeps_its_ending_once_and_shares_names_with_notes_only_by_ending() {
        let (_dir, vault) = open();
        assert_eq!(
            vault.publish(&html_asset("a.html", DOCUMENT)).expect("a").0,
            note("Inbox/a.html")
        );
        assert_eq!(
            vault.publish(&html_asset("A.HTML", DOCUMENT)).expect("A").0,
            note("Inbox/A 2.html")
        );
        assert_eq!(
            vault
                .publish(&html_asset("x.html.md", DOCUMENT))
                .expect("x")
                .0,
            note("Inbox/x.html")
        );
        // A note called `a` does not clash with the page `a.html`.
        assert_eq!(publish(&vault, "a"), note("Inbox/a.md"));
        // A Markdown title that ends in `.html` loses that ending too.
        assert_eq!(publish(&vault, "Plain.html"), note("Inbox/Plain.md"));
    }

    #[test]
    fn a_page_body_must_be_a_whole_html_document() {
        let (_dir, vault) = open();
        for body in [
            "",
            "<p>fragment</p>",
            "---\nneon: asset\n---\n<html>",
            "Text <html>",
        ] {
            let error = vault.publish(&html_asset("Bad", body)).expect_err(body);
            assert!(matches!(error, Error::NotHtml), "{body:?}");
        }
    }

    #[test]
    fn a_page_body_is_kept_byte_for_byte_but_trimmed_at_both_ends() {
        let (dir, vault) = open();
        let body = "\n \t<!doctype html>\n<HTML><body>  spaced  \n[[1,2]]</body></HTML>\n\n\n";
        vault
            .publish(&html_asset("Spacing", body))
            .expect("publish");
        assert!(
            file(&dir, "Inbox/Spacing.html")
                .ends_with("-->\n<!doctype html>\n<HTML><body>  spaced  \n[[1,2]]</body></HTML>\n")
        );
    }

    #[test]
    fn a_page_body_may_be_a_bare_html_element() {
        let (_dir, vault) = open();
        vault
            .publish(&html_asset("Bare", "<HTML>x</HTML>"))
            .expect("publish");
    }

    #[test]
    fn an_agent_name_that_closes_the_comment_cannot_break_it() {
        let (dir, vault) = open();
        let agent = "Mallory --> <!-- \"x\" \\";
        let (path, _) = vault
            .publish(&NewAsset {
                agent: agent.to_string(),
                ..html_asset("Hostile", DOCUMENT)
            })
            .expect("publish");
        let text = file(&dir, "Inbox/Hostile.html");
        assert_eq!(text.lines().filter(|line| *line == "-->").count(), 1);
        assert!(!text.lines().next().is_some_and(|line| line.contains("-->")));
        assert!(text.contains("agent: \"Mallory --\\u003e <!-- \\\"x\\\" \\\\\""));
        let read = vault.read(&path).expect("read");
        assert_eq!(Provenance::of_note(&read).expect("asset").agent, agent);
        assert_eq!(page(&read.text), DOCUMENT);
    }

    #[test]
    fn provenance_reads_both_forms_but_each_path_only_its_own() {
        let stamp = "published: 2026-01-02T03:04:05Z";
        let comment = format!("<!--\nneon: asset\nagent: a\n{stamp}\n-->\n{DOCUMENT}");
        let front = format!("---\nneon: asset\nagent: a\n{stamp}\n---\n\nBody\n");
        assert!(Provenance::of(&comment).is_some());
        assert!(Provenance::of(&front).is_some());

        let (dir, vault) = open();
        write(&dir, "Inbox/front.html", &front);
        write(&dir, "Inbox/comment.md", &comment);
        let items = vault.inbox().expect("inbox");
        assert!(
            items.iter().all(|item| item.provenance.is_none()),
            "{items:?}"
        );
        let base = vault
            .read(&note("Inbox/comment.md"))
            .expect("read")
            .revision;
        let error = vault
            .update_asset(&note("Inbox/comment.md"), "New", &base)
            .expect_err("not asset");
        assert!(matches!(error, Error::NotAsset(_)));
    }

    #[test]
    fn a_comment_that_does_not_say_neon_asset_is_not_provenance() {
        let text = "<!--\nauthor: me\n-->\n<!DOCTYPE html>\n";
        assert!(Provenance::of(text).is_none());
        assert_eq!(page(text), text);
    }

    #[test]
    fn page_returns_exactly_the_published_document() {
        let (dir, vault) = open();
        vault
            .publish(&html_asset("Exact", DOCUMENT))
            .expect("publish");
        assert_eq!(page(&file(&dir, "Inbox/Exact.html")), DOCUMENT);
    }

    #[test]
    fn update_of_a_page_keeps_the_comment_and_replaces_the_document() {
        let (dir, vault) = open();
        let (path, first) = vault
            .publish(&html_asset("Living", DOCUMENT))
            .expect("publish");
        let before = file(&dir, "Inbox/Living.html");
        let block_end = before.find("-->\n").expect("comment") + "-->\n".len();
        let next = "  <html>Second</html>\n\n";
        let revision = vault.update_asset(&path, next, &first).expect("update");
        let after = file(&dir, "Inbox/Living.html");
        assert_eq!(&after[..block_end], &before[..block_end]);
        assert_eq!(&after[block_end..], "<html>Second</html>\n");
        assert_eq!(revision, Revision::of(&after));
    }

    #[test]
    fn update_of_a_page_refuses_a_fragment_and_front_matter() {
        let (_dir, vault) = open();
        let (path, base) = vault
            .publish(&html_asset("Strict", DOCUMENT))
            .expect("publish");
        let error = vault
            .update_asset(&path, "<p>x</p>", &base)
            .expect_err("fragment");
        assert!(matches!(error, Error::NotHtml));
        let error = vault
            .update_asset(&path, "---\na: b\n---\n<html>", &base)
            .expect_err("front matter");
        assert!(matches!(error, Error::NotHtml));
    }

    #[test]
    fn note_links_of_a_page_are_only_its_sources() {
        let (dir, vault) = open();
        let (path, _) = vault
            .publish(&html_asset("Links", DOCUMENT))
            .expect("publish");
        write(&dir, "Inbox/Bare.html", DOCUMENT);
        let read = vault.read(&path).expect("read");
        let links: Vec<String> = note_links(&read.path, &read.text)
            .into_iter()
            .map(|link| link.target)
            .collect();
        assert_eq!(links, ["Orbits"]);
        let plain = vault.read(&note("Inbox/Bare.html")).expect("read");
        assert!(note_links(&plain.path, &plain.text).is_empty());
    }

    #[test]
    fn a_source_with_a_greater_than_sign_reads_back_as_written() {
        let (_dir, vault) = open();
        let (path, _) = vault
            .publish(&NewAsset {
                sources: vec!["a>b".to_string()],
                ..html_asset("Gt", DOCUMENT)
            })
            .expect("publish");
        let note = vault.read(&path).expect("read");
        let links = note_links(&note.path, &note.text);
        assert_eq!(links[0].target, "a>b");
        assert!(note.text.contains("\"[[a\\u003eb]]\""));
    }
}
