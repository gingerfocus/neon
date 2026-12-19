use std::{borrow::Cow, collections::HashMap, ops::Range};

use crate::{Error, Kind, Link, Note, NotePath, Result, Revision, Vault, html, inbox::note_links};

/// Every note's text, read at one moment. It holds the whole vault, so it is for a
/// move, which needs that; [`search`] and [`Names::backlinks`] read a note at a time.
pub struct Index {
    /// Sorted by path.
    notes: Vec<Note>,
    names: Names,
}

/// The paths in a vault, for resolving links without reading any note.
pub struct Names {
    /// Sorted.
    paths: Vec<NotePath>,
    /// Each path without `.md`, lowercased, under each of its whole-component
    /// suffixes. Values are positions in `paths`, ascending.
    by_suffix: HashMap<String, Vec<usize>>,
}

/// What a link's target names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Found(NotePath),
    /// Several notes match equally well; sorted.
    Ambiguous(Vec<NotePath>),
    Missing,
}

/// A link out of a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub link: Link,
    /// 1-based.
    pub line: usize,
    pub resolution: Resolution,
}

/// A link into a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backlink {
    pub from: NotePath,
    /// 1-based.
    pub line: usize,
    /// The trimmed line holding the link.
    pub context: String,
}

/// A search match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: NotePath,
    /// 1-based; `None` when the note's name matched rather than its text.
    pub line: Option<usize>,
    /// The trimmed matching line, or the note's name.
    pub context: String,
}

/// Longest context shown for a backlink or a hit, in characters.
const LIMIT: usize = 200;
/// Characters of context kept before and after a match when a line is cut.
const BEFORE: usize = 60;
const AFTER: usize = 60;

impl Index {
    /// Reads the whole vault. Notes that are not UTF-8 are left out. A PDF counts
    /// as a document without text, so it is found by its name and can be linked to.
    pub fn build(vault: &Vault) -> Result<Self> {
        let mut notes = Vec::new();
        for path in vault.list()? {
            if path.kind() == Kind::Pdf {
                notes.push(Note {
                    path,
                    text: String::new(),
                    revision: Revision::of(""),
                });
                continue;
            }
            match vault.read(&path) {
                Ok(note) => notes.push(note),
                // A file may vanish or be replaced between listing and reading.
                Err(Error::NotUtf8(_) | Error::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Self::from_notes(notes))
    }

    pub fn from_notes(mut notes: Vec<Note>) -> Self {
        notes.sort_by(|a, b| a.path.cmp(&b.path));
        let names = Names::new(notes.iter().map(|note| note.path.clone()).collect());
        Self { notes, names }
    }

    /// All notes, sorted by path.
    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    pub fn get(&self, path: &NotePath) -> Option<&Note> {
        let at = self
            .notes
            .binary_search_by(|note| note.path.cmp(path))
            .ok()?;
        self.notes.get(at)
    }

    /// See [`Names::resolve`].
    pub fn resolve(&self, target: &str) -> Resolution {
        self.names.resolve(target)
    }

    /// The note's links in order. Empty if the note is not in the index.
    pub fn outgoing(&self, path: &NotePath) -> Vec<Outgoing> {
        self.get(path)
            .map(|note| self.names.outgoing(path, &note.text))
            .unwrap_or_default()
    }

    /// Links from other notes that resolve to this one, by path then line.
    /// Ambiguous links count for none of their candidates.
    pub fn backlinks(&self, path: &NotePath) -> Vec<Backlink> {
        let mut found = Vec::new();
        for note in &self.notes {
            self.names
                .add_backlinks(path, &note.path, &note.text, &mut found);
        }
        found
    }

    /// [`search`] in the notes as they were read.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let query = lower(query);
        let words: Vec<&str> = query.split_whitespace().collect();
        let hits = self
            .notes
            .iter()
            .filter_map(|note| find(&note.path, &note.text, &words));
        ranked(hits.collect(), limit)
    }
}

/// Case-insensitive search for notes containing every word of `query`, in
/// their name or text. Notes whose name holds every word come first, then
/// by path. Each note gives one hit, at its first line with any of the
/// words. A blank query finds nothing. Only one note is in memory at a time.
pub fn search(vault: &Vault, query: &str, limit: usize) -> Result<Vec<Hit>> {
    let query = lower(query);
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let mut hits = Vec::new();
    for path in vault.list()? {
        if let Some(text) = readable(vault, &path)? {
            hits.extend(find(&path, &text, &words));
        }
    }
    Ok(ranked(hits, limit))
}

/// A note's text, empty for a PDF. `None` for one that is not UTF-8, or that
/// vanished after it was listed.
fn readable(vault: &Vault, path: &NotePath) -> Result<Option<String>> {
    if path.kind() == Kind::Pdf {
        return Ok(Some(String::new()));
    }
    match vault.text(path) {
        Ok(text) => Ok(Some(text)),
        Err(Error::NotUtf8(_) | Error::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The hit in one note if it holds every word, and whether its name does.
fn find(path: &NotePath, text: &str, words: &[&str]) -> Option<(bool, Hit)> {
    if words.is_empty() {
        return None;
    }
    let name = lower(path.name());
    let text = searchable(path, text);
    // Words hold no spaces, so one that is in the text is in one of its lines.
    let whole = lower(&text);
    if !words
        .iter()
        .all(|word| name.contains(word) || whole.contains(word))
    {
        return None;
    }
    // The first line with a word, and where its earliest word starts.
    let first = text.lines().enumerate().find_map(|(number, line)| {
        let (lower, origin) = fold(line);
        let (at, len) = words
            .iter()
            .filter_map(|word| Some((lower.find(word)?, word.len())))
            .min_by_key(|&(at, _)| at)?;
        Some((number + 1, line, span(line, &origin, at, len)))
    });
    let (line, context) = match first {
        Some((number, line, focus)) => (Some(number), trimmed_excerpt(line, focus)),
        None => (None, path.name().to_owned()),
    };
    let hit = Hit {
        path: path.clone(),
        line,
        context,
    };
    Some((words.iter().all(|word| name.contains(word)), hit))
}

fn ranked(mut hits: Vec<(bool, Hit)>, limit: usize) -> Vec<Hit> {
    hits.sort_by(|(a_name, a), (b_name, b)| b_name.cmp(a_name).then_with(|| a.path.cmp(&b.path)));
    hits.into_iter().take(limit).map(|(_, hit)| hit).collect()
}

impl Names {
    pub fn new(mut paths: Vec<NotePath>) -> Self {
        paths.sort();
        let mut by_suffix: HashMap<String, Vec<usize>> = HashMap::new();
        for (at, path) in paths.iter().enumerate() {
            let base = without_md(path);
            let starts =
                std::iter::once(0).chain(base.match_indices('/').map(|(slash, _)| slash + 1));
            for start in starts {
                by_suffix
                    .entry(base[start..].to_lowercase())
                    .or_default()
                    .push(at);
            }
        }
        Self { paths, by_suffix }
    }

    /// Every path, sorted.
    pub fn paths(&self) -> &[NotePath] {
        &self.paths
    }

    /// Finds the note a link target or a typed name refers to.
    ///
    /// Ignores case and an optional `.md`. An exact path from the root wins.
    /// Otherwise the target matches the end of a path by whole components, so
    /// `Kamio` and `Projects/Kamio` both find `Work/Projects/Kamio.md`.
    pub fn resolve(&self, target: &str) -> Resolution {
        let typed = drop_md(target.trim());
        if typed.is_empty() {
            return Resolution::Missing;
        }
        let key = typed.to_lowercase();
        let Some(found) = self.by_suffix.get(&key) else {
            return Resolution::Missing;
        };
        let whole: Vec<usize> = found
            .iter()
            .copied()
            .filter(|&at| without_md(&self.paths[at]).to_lowercase() == key)
            .collect();
        if whole.is_empty() {
            self.pick(found, |base| is_suffix(base, typed))
        } else {
            self.pick(&whole, |base| base == typed)
        }
    }

    /// The links in a note's `text`, in order.
    pub fn outgoing(&self, path: &NotePath, text: &str) -> Vec<Outgoing> {
        placed_links(path, text)
            .into_iter()
            .map(|found| {
                let resolution = if found.link.target.is_empty() {
                    Resolution::Found(path.clone())
                } else {
                    self.resolve(&found.link.target)
                };
                Outgoing {
                    link: found.link,
                    line: found.line,
                    resolution,
                }
            })
            .collect()
    }

    /// [`Index::backlinks`], reading one note of the vault at a time.
    pub fn backlinks(&self, vault: &Vault, to: &NotePath) -> Result<Vec<Backlink>> {
        let mut found = Vec::new();
        for from in &self.paths {
            if let Some(text) = readable(vault, from)? {
                self.add_backlinks(to, from, &text, &mut found);
            }
        }
        Ok(found)
    }

    /// Adds the links in one note that lead to `to`, one for each line.
    fn add_backlinks(&self, to: &NotePath, from: &NotePath, text: &str, all: &mut Vec<Backlink>) {
        if from == to || !text.contains("[[") {
            return;
        }
        let mut last = None;
        for found in placed_links(from, text) {
            if last == Some(found.line)
                || !matches!(self.resolve(&found.link.target), Resolution::Found(path) if path == *to)
            {
                continue;
            }
            last = Some(found.line);
            all.push(Backlink {
                from: from.clone(),
                line: found.line,
                context: excerpt(found.text, found.within),
            });
        }
    }

    /// Chooses among notes that match a target. Several matches are resolved
    /// only by a single one that matches the target's case exactly.
    fn pick(&self, found: &[usize], exact: impl Fn(&str) -> bool) -> Resolution {
        let path = |at: usize| self.paths[at].clone();
        match found {
            [] => Resolution::Missing,
            [only] => Resolution::Found(path(*only)),
            _ => {
                let mut exact_hits = found
                    .iter()
                    .filter(|&&at| exact(without_md(&self.paths[at])));
                match (exact_hits.next(), exact_hits.next()) {
                    (Some(&at), None) => Resolution::Found(path(at)),
                    _ => Resolution::Ambiguous(found.iter().map(|&at| path(at)).collect()),
                }
            }
        }
    }
}

/// A link with the 1-based line it starts on, and that line trimmed.
struct Placed<'a> {
    line: usize,
    text: &'a str,
    /// The link's range within `text`.
    within: Range<usize>,
    link: Link,
}

fn placed_links<'a>(path: &NotePath, text: &'a str) -> Vec<Placed<'a>> {
    let mut found = note_links(path, text).into_iter().peekable();
    let mut placed = Vec::new();
    let mut start = 0;
    for (number, line) in text.split('\n').enumerate() {
        let end = start + line.len();
        let trimmed = line.trim();
        // Links start on a non-space character, so they lie past `base`.
        let base = start + line.len() - line.trim_start().len();
        while let Some(link) = found.next_if(|link| link.range.start <= end) {
            let within = link.range.start - base..link.range.end - base;
            placed.push(Placed {
                line: number + 1,
                text: trimmed,
                within,
                link,
            });
        }
        start = end + 1;
    }
    placed
}

/// The text search looks at: a page's readable text, so markup and script are not
/// matched. Its line numbers are still those of the file.
fn searchable<'a>(path: &NotePath, text: &'a str) -> Cow<'a, str> {
    if path.is_html() {
        Cow::Owned(html::readable(text))
    } else {
        Cow::Borrowed(text)
    }
}

fn without_md(path: &NotePath) -> &str {
    let path = path.as_str();
    path.strip_suffix(".md").unwrap_or(path)
}

/// `text` without one trailing `.md`, ignoring case.
fn drop_md(text: &str) -> &str {
    match text.len().checked_sub(3) {
        Some(at)
            if text
                .get(at..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(".md")) =>
        {
            &text[..at]
        }
        _ => text,
    }
}

/// Whether `typed` names all of `base` or its end by whole components.
fn is_suffix(base: &str, typed: &str) -> bool {
    base.strip_suffix(typed)
        .is_some_and(|head| head.is_empty() || head.ends_with('/'))
}

/// `text` lowercased one character at a time, as [`fold`] does.
fn lower(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.chars().flat_map(char::to_lowercase).collect()
}

/// `text` lowercased, and for each byte of the result, the byte where the
/// character it came from starts in `text`. Offsets in the lowercase copy are
/// mapped back through this, never used to slice `text`.
fn fold(text: &str) -> (String, Vec<usize>) {
    let mut lower = String::with_capacity(text.len());
    let mut origin = Vec::with_capacity(text.len());
    for (at, ch) in text.char_indices() {
        lower.extend(ch.to_lowercase());
        origin.resize(lower.len(), at);
    }
    (lower, origin)
}

/// The range in `line` of the characters behind `lower[at..at + len]`.
fn span(line: &str, origin: &[usize], at: usize, len: usize) -> Range<usize> {
    let start = origin[at];
    let last = origin[at + len - 1];
    start..last + line[last..].chars().next().map_or(0, char::len_utf8)
}

/// At most `LIMIT` characters of `line` around `focus`, with `…` where the
/// text was cut. `line` is already trimmed.
fn excerpt(line: &str, focus: Range<usize>) -> String {
    if line.char_indices().nth(LIMIT).is_none() {
        return line.to_owned();
    }
    let lo = line[..focus.start]
        .char_indices()
        .rev()
        .nth(BEFORE - 1)
        .map_or(0, |(at, _)| at);
    let room = line[lo..]
        .char_indices()
        .nth(LIMIT - 2)
        .map_or(line.len(), |(at, _)| lo + at);
    let hi = if focus.end >= room {
        room
    } else {
        line[focus.end..room]
            .char_indices()
            .nth(AFTER)
            .map_or(room, |(at, _)| focus.end + at)
    };
    let mut out = String::new();
    if lo > 0 {
        out.push('…');
    }
    out.push_str(&line[lo..hi]);
    if hi < line.len() {
        out.push('…');
    }
    out
}

/// `excerpt` for an untrimmed `line`, with `focus` a range within it.
fn trimmed_excerpt(line: &str, focus: Range<usize>) -> String {
    let lead = line.len() - line.trim_start().len();
    excerpt(line.trim(), focus.start - lead..focus.end - lead)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Revision;

    fn index(notes: &[(&str, &str)]) -> Index {
        Index::from_notes(
            notes
                .iter()
                .map(|(path, text)| Note {
                    path: NotePath::new(*path).unwrap(),
                    text: (*text).into(),
                    revision: Revision::from_hex(""),
                })
                .collect(),
        )
    }

    fn path(path: &str) -> NotePath {
        NotePath::new(path).unwrap()
    }

    fn found(path_text: &str) -> Resolution {
        Resolution::Found(path(path_text))
    }

    #[test]
    fn from_notes_sorts_notes_by_path() {
        let index = index(&[("b.md", ""), ("A/z.md", ""), ("a.md", "")]);
        let paths: Vec<&str> = index.notes().iter().map(|n| n.path.as_str()).collect();
        assert_eq!(paths, ["A/z.md", "a.md", "b.md"]);
    }

    #[test]
    fn get_finds_a_note_by_exact_path() {
        let index = index(&[("a.md", "one"), ("b.md", "two")]);
        assert_eq!(
            index.get(&path("b.md")).map(|n| n.text.as_str()),
            Some("two")
        );
    }

    #[test]
    fn get_returns_none_for_an_unknown_path() {
        let index = index(&[("a.md", "one")]);
        assert!(index.get(&path("c.md")).is_none());
    }

    #[test]
    fn resolve_blank_target_is_missing() {
        let index = index(&[("a.md", "")]);
        for target in ["", "   ", ".md", " .MD "] {
            assert_eq!(index.resolve(target), Resolution::Missing, "{target:?}");
        }
    }

    #[test]
    fn resolve_drops_one_trailing_md_ignoring_case() {
        let index = index(&[("Kamio.md", "")]);
        assert_eq!(index.resolve("Kamio.MD"), found("Kamio.md"));
    }

    #[test]
    fn resolve_drops_only_one_trailing_md() {
        let index = index(&[("Kamio.md", "")]);
        assert_eq!(index.resolve("Kamio.md.md"), Resolution::Missing);
    }

    #[test]
    fn resolve_matches_an_exact_path_without_md() {
        let index = index(&[("Work/Projects/Kamio.md", "")]);
        assert_eq!(
            index.resolve("Work/Projects/Kamio"),
            found("Work/Projects/Kamio.md")
        );
    }

    #[test]
    fn resolve_matches_a_name_as_a_whole_component_suffix() {
        let index = index(&[("Work/Projects/Kamio.md", "")]);
        assert_eq!(index.resolve("Kamio"), found("Work/Projects/Kamio.md"));
        assert_eq!(
            index.resolve("Projects/Kamio"),
            found("Work/Projects/Kamio.md")
        );
    }

    #[test]
    fn resolve_does_not_match_part_of_a_component() {
        let index = index(&[("Work/Projects/Kamio.md", "")]);
        assert_eq!(index.resolve("amio"), Resolution::Missing);
        assert_eq!(index.resolve("jects/Kamio"), Resolution::Missing);
    }

    #[test]
    fn resolve_ignores_case() {
        let index = index(&[("Work/Kamio.md", "")]);
        assert_eq!(index.resolve("kAMIO"), found("Work/Kamio.md"));
    }

    #[test]
    fn resolve_lists_several_suffix_matches_sorted() {
        let index = index(&[("b/Kamio.md", ""), ("a/Kamio.md", "")]);
        assert_eq!(
            index.resolve("Kamio"),
            Resolution::Ambiguous(vec![path("a/Kamio.md"), path("b/Kamio.md")])
        );
    }

    #[test]
    fn resolve_takes_the_only_suffix_match_with_exact_case() {
        let index = index(&[("a/Kamio.md", ""), ("b/kamio.md", "")]);
        assert_eq!(index.resolve("Kamio"), found("a/Kamio.md"));
    }

    #[test]
    fn resolve_exact_whole_path_wins_over_a_suffix_match() {
        let index = index(&[("Kamio.md", ""), ("Work/Kamio.md", "")]);
        assert_eq!(index.resolve("Kamio"), found("Kamio.md"));
    }

    #[test]
    fn resolve_case_only_twin_paths_pick_the_exact_case() {
        let index = index(&[("Notes.md", ""), ("notes.md", "")]);
        assert_eq!(index.resolve("Notes"), found("Notes.md"));
        assert_eq!(index.resolve("notes"), found("notes.md"));
    }

    #[test]
    fn resolve_case_only_twin_paths_without_exact_case_are_ambiguous() {
        let index = index(&[("notes.md", ""), ("Notes.md", "")]);
        assert_eq!(
            index.resolve("NOTES"),
            Resolution::Ambiguous(vec![path("Notes.md"), path("notes.md")])
        );
    }

    #[test]
    fn resolve_unknown_target_is_missing() {
        let index = index(&[("a.md", "")]);
        assert_eq!(index.resolve("zzz"), Resolution::Missing);
    }

    #[test]
    fn outgoing_lists_links_in_order_with_resolution() {
        let index = index(&[("a.md", "[[b]] [[zzz]]"), ("b.md", "")]);
        let outgoing = index.outgoing(&path("a.md"));
        let resolutions: Vec<Resolution> = outgoing.into_iter().map(|o| o.resolution).collect();
        assert_eq!(resolutions, [found("b.md"), Resolution::Missing]);
    }

    #[test]
    fn outgoing_empty_target_resolves_to_the_note_itself() {
        let index = index(&[("a.md", "[[#Top]]")]);
        let outgoing = index.outgoing(&path("a.md"));
        assert_eq!(outgoing[0].resolution, found("a.md"));
        assert_eq!(outgoing[0].link.heading.as_deref(), Some("Top"));
    }

    #[test]
    fn outgoing_reports_one_based_lines() {
        let index = index(&[("a.md", "x\n\n[[b]]\n[[c]]"), ("b.md", ""), ("c.md", "")]);
        let lines: Vec<usize> = index
            .outgoing(&path("a.md"))
            .iter()
            .map(|o| o.line)
            .collect();
        assert_eq!(lines, [3, 4]);
    }

    #[test]
    fn outgoing_reports_ambiguous_targets() {
        let index = index(&[("a.md", "[[x]]"), ("p/x.md", ""), ("q/x.md", "")]);
        assert_eq!(
            index.outgoing(&path("a.md"))[0].resolution,
            Resolution::Ambiguous(vec![path("p/x.md"), path("q/x.md")])
        );
    }

    #[test]
    fn outgoing_of_an_unknown_note_is_empty() {
        let index = index(&[("a.md", "[[b]]")]);
        assert!(index.outgoing(&path("zzz.md")).is_empty());
    }

    #[test]
    fn backlinks_come_from_other_notes_by_path_then_line() {
        let index = index(&[
            ("t.md", ""),
            ("b.md", "x\n[[t]]"),
            ("a.md", "[[t]]\n\n[[t]]"),
        ]);
        let backlinks = index.backlinks(&path("t.md"));
        let places: Vec<(&str, usize)> = backlinks
            .iter()
            .map(|b| (b.from.as_str(), b.line))
            .collect();
        assert_eq!(places, [("a.md", 1), ("a.md", 3), ("b.md", 2)]);
    }

    #[test]
    fn backlinks_exclude_links_from_the_note_itself() {
        let index = index(&[("t.md", "[[t]]")]);
        assert!(index.backlinks(&path("t.md")).is_empty());
    }

    #[test]
    fn backlinks_report_a_link_repeated_on_one_line_once() {
        let index = index(&[("t.md", ""), ("a.md", "[[t]] and [[t|again]]")]);
        let backlinks = index.backlinks(&path("t.md"));
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0].line, 1);
    }

    #[test]
    fn backlinks_skip_ambiguous_links() {
        let index = index(&[("x/t.md", ""), ("y/t.md", ""), ("a.md", "[[t]]")]);
        assert!(index.backlinks(&path("x/t.md")).is_empty());
        assert!(index.backlinks(&path("y/t.md")).is_empty());
    }

    #[test]
    fn backlinks_ignore_heading_only_links() {
        let index = index(&[("t.md", ""), ("a.md", "[[#Top]]")]);
        assert!(index.backlinks(&path("t.md")).is_empty());
    }

    #[test]
    fn backlinks_ignore_links_inside_code() {
        let index = index(&[("t.md", ""), ("a.md", "`[[t]]`")]);
        assert!(index.backlinks(&path("t.md")).is_empty());
    }

    #[test]
    fn backlink_context_is_the_trimmed_line() {
        let index = index(&[("t.md", ""), ("a.md", "   see [[t]]  ")]);
        assert_eq!(index.backlinks(&path("t.md"))[0].context, "see [[t]]");
    }

    #[test]
    fn backlink_context_is_limited_to_200_chars_around_the_link() {
        let line = format!("{} [[t]] {}", "x".repeat(300), "y".repeat(300));
        let index = index(&[("t.md", ""), ("a.md", &line)]);
        let context = &index.backlinks(&path("t.md"))[0].context;
        assert!(
            context.chars().count() <= LIMIT,
            "{} chars",
            context.chars().count()
        );
        assert!(context.contains("[[t]]"));
        assert!(context.starts_with('…') && context.ends_with('…'));
    }

    #[test]
    fn backlinks_of_an_unknown_note_are_empty() {
        let index = index(&[("a.md", "[[b]]")]);
        assert!(index.backlinks(&path("zzz.md")).is_empty());
    }

    #[test]
    fn backlinks_of_a_note_linked_from_many_notes_are_all_found() {
        let notes: Vec<(String, String)> = (0..300)
            .map(|i| (format!("n{i:03}.md"), "[[t]]".to_owned()))
            .collect();
        let mut all: Vec<(&str, &str)> = notes
            .iter()
            .map(|(p, t)| (p.as_str(), t.as_str()))
            .collect();
        all.push(("t.md", ""));
        let index = index(&all);
        assert_eq!(index.backlinks(&path("t.md")).len(), 300);
    }

    #[test]
    fn search_blank_query_finds_nothing() {
        let index = index(&[("a.md", "moon")]);
        assert!(index.search("  ", 10).is_empty());
    }

    #[test]
    fn search_ignores_case() {
        let index = index(&[("Kamio.md", "The Moon")]);
        let hits = index.search("MOON", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, Some(1));
        assert_eq!(hits[0].context, "The Moon");
    }

    #[test]
    fn search_needs_every_word_in_the_name_or_the_text() {
        let index = index(&[("orbits.md", "sun")]);
        assert_eq!(index.search("orbits sun", 10).len(), 1);
        assert!(index.search("orbits moon", 10).is_empty());
    }

    #[test]
    fn search_name_match_counts_for_its_word() {
        let index = index(&[("Kamio.md", "moon")]);
        let hits = index.search("kamio moon", 10);
        assert_eq!(hits[0].line, Some(1));
        assert_eq!(hits[0].context, "moon");
    }

    #[test]
    fn search_puts_notes_whose_name_holds_every_word_first() {
        let index = index(&[("a.md", "alpha beta"), ("alpha beta.md", "x")]);
        let hits = index.search("alpha beta", 10);
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, ["alpha beta.md", "a.md"]);
    }

    #[test]
    fn search_orders_other_hits_by_path() {
        let index = index(&[("b.md", "sun"), ("a.md", "sun")]);
        let hits = index.search("sun", 10);
        let paths: Vec<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths, ["a.md", "b.md"]);
    }

    #[test]
    fn search_hit_line_is_the_first_line_with_any_word() {
        let index = index(&[("n.md", "intro\nbeta here\nalpha")]);
        let hit = &index.search("alpha beta", 10)[0];
        assert_eq!(hit.line, Some(2));
        assert_eq!(hit.context, "beta here");
    }

    #[test]
    fn search_name_only_hit_has_no_line_and_names_the_note() {
        let index = index(&[("Kamio.md", "nothing")]);
        let hit = &index.search("kamio", 10)[0];
        assert_eq!(hit.line, None);
        assert_eq!(hit.context, "Kamio");
    }

    #[test]
    fn search_context_is_the_trimmed_matching_line() {
        let index = index(&[("n.md", "  x\n   the sun  ")]);
        let hit = &index.search("sun", 10)[0];
        assert_eq!(hit.line, Some(2));
        assert_eq!(hit.context, "the sun");
    }

    #[test]
    fn search_respects_the_limit() {
        let index = index(&[("a.md", "sun"), ("b.md", "sun"), ("c.md", "sun")]);
        assert_eq!(index.search("sun", 2).len(), 2);
        assert!(index.search("sun", 0).is_empty());
    }

    #[test]
    fn search_handles_characters_whose_lowercase_differs_in_length() {
        let index = index(&[("n.md", "İstanbul ÉCOLE")]);
        let hit = &index.search("école", 10)[0];
        assert_eq!(hit.line, Some(1));
        assert_eq!(hit.context, "İstanbul ÉCOLE");
        assert_eq!(index.search("stanbul", 10)[0].line, Some(1));
    }

    #[test]
    fn search_keeps_a_match_beyond_the_limit_visible() {
        let index = index(&[("n.md", &format!("{} needle", "x".repeat(300)))]);
        let context = index.search("needle", 10)[0].context.clone();
        assert!(context.chars().count() <= LIMIT);
        assert!(context.starts_with('…'));
        assert!(context.ends_with("needle"));
    }

    #[test]
    fn search_cuts_multibyte_context_on_char_boundaries() {
        let text = format!("{} Needle {}", "é".repeat(300), "日".repeat(300));
        let index = index(&[("n.md", &text)]);
        let context = index.search("needle", 10)[0].context.clone();
        assert!(context.chars().count() <= LIMIT);
        assert!(context.contains("Needle"));
    }

    #[test]
    fn search_reads_a_page_as_the_text_a_reader_sees() {
        let index = index(&[(
            "Inbox/p.html",
            "<!--\nneon: asset\nagent: \"Zed\"\n-->\n<!DOCTYPE html>\n<h1 class=\"sun\">Orbit</h1>\n<script>var moon = 1;</script>\n<p>the sun</p>",
        )]);
        assert!(index.search("moon", 10).is_empty());
        assert!(index.search("zed", 10).is_empty());
        assert!(index.search("class", 10).is_empty());
        let hit = &index.search("sun", 10)[0];
        assert_eq!(hit.line, Some(8));
        assert_eq!(hit.context, "the sun");
        let hit = &index.search("orbit", 10)[0];
        assert_eq!(hit.line, Some(6));
        assert_eq!(hit.context, "Orbit");
    }

    #[test]
    fn a_page_is_linked_to_by_its_name_and_links_only_from_its_sources() {
        let index = index(&[
            ("t.md", ""),
            ("Rep.html", "<!DOCTYPE html>\n"),
            ("a.md", "[[Rep.html]]"),
            (
                "Inbox/p.html",
                "<!--\nneon: asset\nagent: a\nsources:\n  - \"[[t]]\"\n-->\n<!DOCTYPE html>\n<script>[[Rep.html]]</script>",
            ),
        ]);
        let backlinks = index.backlinks(&path("Rep.html"));
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0].from, path("a.md"));
        let from_page = index.backlinks(&path("t.md"));
        assert_eq!(
            (from_page[0].from.as_str(), from_page[0].line),
            ("Inbox/p.html", 5)
        );
        assert!(
            index
                .backlinks(&path("Rep.html"))
                .iter()
                .all(|b| b.from != path("Inbox/p.html"))
        );
    }
}
