use std::{collections::HashMap, ops::Range};

/// One `[[target#heading|alias]]`, or `![[target]]` when it is an embed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The note it names, trimmed. Empty for `[[#heading]]`, a link to its own note.
    pub target: String,
    /// What follows the first `#`, including `^block` references.
    pub heading: Option<String>,
    /// The text shown in place of the target.
    pub alias: Option<String>,
    pub embed: bool,
    /// Byte range of the whole link in the source, including a leading `!`.
    pub range: Range<usize>,
}

/// Finds every wikilink in Markdown source, in order.
///
/// Front matter is included, because Obsidian properties can hold links. Fenced
/// code blocks and inline code are skipped. A link does not span lines.
pub fn links(text: &str) -> Vec<Link> {
    let mut found = Vec::new();
    for block in text_blocks(text) {
        for part in outside_code(text, block) {
            scan(text, part, &mut found);
        }
    }
    found
}

/// The runs of lines that are neither blank nor part of a fenced code block.
fn text_blocks(text: &str) -> Vec<Range<usize>> {
    let mut blocks = Vec::new();
    let mut current: Option<Range<usize>> = None;
    let mut fence = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let range = offset..offset + line.len();
        offset = range.end;
        let is_text = match fence {
            Some((ch, len)) => {
                if closes_fence(line, ch, len) {
                    fence = None;
                }
                false
            }
            None => match opens_fence(line) {
                Some(open) => {
                    fence = Some(open);
                    false
                }
                None => !line.trim().is_empty(),
            },
        };
        if is_text {
            current = Some(match current {
                Some(block) => block.start..range.end,
                None => range,
            });
        } else if let Some(block) = current.take() {
            blocks.push(block);
        }
    }
    blocks.extend(current);
    blocks
}

/// The fence character and run length if `line` opens a fenced code block.
fn opens_fence(line: &str) -> Option<(u8, usize)> {
    let rest = unindent(line)?;
    let ch = *rest.as_bytes().first()?;
    if !matches!(ch, b'`' | b'~') {
        return None;
    }
    let len = rest.bytes().take_while(|&b| b == ch).count();
    let info = &rest[len..];
    (len >= 3 && !(ch == b'`' && info.contains('`'))).then_some((ch, len))
}

fn closes_fence(line: &str, ch: u8, len: usize) -> bool {
    let Some(rest) = unindent(line) else {
        return false;
    };
    let run = rest.bytes().take_while(|&b| b == ch).count();
    run >= len && rest[run..].trim().is_empty()
}

/// `line` without its up to three leading spaces, or `None` if it has more.
fn unindent(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    (line.len() - rest.len() <= 3).then_some(rest)
}

/// The parts of `block` that are not inline code. A backtick run opens a span
/// that closes at the next run of the same length, if there is one.
fn outside_code(text: &str, block: Range<usize>) -> Vec<Range<usize>> {
    let runs = backtick_runs(&text.as_bytes()[block.clone()], block.start);
    let mut closer = vec![None; runs.len()];
    let mut next_with_len = HashMap::new();
    for (i, &(_, len)) in runs.iter().enumerate().rev() {
        closer[i] = next_with_len.insert(len, i);
    }

    let mut parts = Vec::new();
    let mut from = block.start;
    let mut i = 0;
    while i < runs.len() {
        match closer[i] {
            Some(j) => {
                parts.push(from..runs[i].0);
                from = runs[j].0 + runs[j].1;
                i = j + 1;
            }
            None => i += 1,
        }
    }
    parts.push(from..block.end);
    parts
}

/// `(offset, length)` of each run of backticks in `bytes`, which starts at `base`.
fn backtick_runs(bytes: &[u8], base: usize) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let len = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            runs.push((base + i, len));
            i += len;
        } else {
            i += 1;
        }
    }
    runs
}

/// Appends the links that lie wholly inside `part`.
///
/// The innermost `[[` before a `]]` starts the link, so an earlier `[[` is
/// dropped. A newline forgets the open `[[`.
fn scan(text: &str, part: Range<usize>, found: &mut Vec<Link>) {
    let bytes = text.as_bytes();
    let pair = |at: usize, ch: u8| at + 1 < part.end && bytes[at] == ch && bytes[at + 1] == ch;
    let mut open = None;
    let mut at = part.start;
    while at < part.end {
        if bytes[at] == b'\n' {
            open = None;
        } else if pair(at, b'[') {
            if !escaped(bytes, at) {
                open = Some(at);
            }
        } else if pair(at, b']')
            && let Some(start) = open.take()
        {
            found.extend(parse(text, start, at));
            at += 2;
            continue;
        }
        at += 1;
    }
}

/// Whether the `[` at `at` is escaped by an odd run of backslashes.
fn escaped(bytes: &[u8], at: usize) -> bool {
    bytes[..at]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 1
}

/// The link whose `[[` is at `open` and whose `]]` is at `close`.
fn parse(text: &str, open: usize, close: usize) -> Option<Link> {
    let inner = &text[open + 2..close];
    let (before_alias, alias) = match inner.find('|') {
        Some(bar) => {
            let end = if inner[..bar].ends_with('\\') {
                bar - 1
            } else {
                bar
            };
            (&inner[..end], Some(&inner[bar + 1..]))
        }
        None => (inner, None),
    };
    let (target, heading) = match before_alias.split_once('#') {
        Some((target, heading)) => (target.trim(), Some(heading.trim())),
        None => (before_alias.trim(), None),
    };
    let heading = heading.filter(|h| !h.is_empty()).map(str::to_owned);
    if target.is_empty() && heading.is_none() {
        return None;
    }
    let alias = alias
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_owned);
    let embed = open > 0 && text.as_bytes()[open - 1] == b'!';
    let start = if embed { open - 1 } else { open };
    Some(Link {
        target: target.to_owned(),
        heading,
        alias,
        embed,
        range: start..close + 2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(text: &str) -> Link {
        let mut found = links(text);
        assert_eq!(found.len(), 1, "links in {text:?}: {found:?}");
        found.remove(0)
    }

    fn targets(text: &str) -> Vec<String> {
        links(text).into_iter().map(|link| link.target).collect()
    }

    #[test]
    fn plain_link_has_target_and_range() {
        let link = one("see [[Kamio]] now");
        assert_eq!(link.target, "Kamio");
        assert_eq!((link.heading, link.alias, link.embed), (None, None, false));
        assert_eq!(&"see [[Kamio]] now"[link.range], "[[Kamio]]");
    }

    #[test]
    fn heading_and_alias_are_split_out() {
        let link = one("[[Kamio#Orbits|the moon]]");
        assert_eq!(link.target, "Kamio");
        assert_eq!(link.heading.as_deref(), Some("Orbits"));
        assert_eq!(link.alias.as_deref(), Some("the moon"));
    }

    #[test]
    fn target_heading_and_alias_are_trimmed() {
        let link = one("[[ Kamio # Orbits | the moon ]]");
        assert_eq!(link.target, "Kamio");
        assert_eq!(link.heading.as_deref(), Some("Orbits"));
        assert_eq!(link.alias.as_deref(), Some("the moon"));
    }

    #[test]
    fn empty_heading_and_alias_become_none() {
        let link = one("[[Kamio#  |  ]]");
        assert_eq!(link.target, "Kamio");
        assert_eq!((link.heading, link.alias), (None, None));
    }

    #[test]
    fn block_reference_is_kept_as_heading() {
        assert_eq!(one("[[Kamio#^abc12]]").heading.as_deref(), Some("^abc12"));
    }

    #[test]
    fn heading_only_link_has_empty_target() {
        let link = one("[[#Orbits]]");
        assert_eq!(link.target, "");
        assert_eq!(link.heading.as_deref(), Some("Orbits"));
    }

    #[test]
    fn alias_is_split_at_first_pipe_only() {
        assert_eq!(one("[[a|b|c]]").alias.as_deref(), Some("b|c"));
    }

    #[test]
    fn escaped_pipe_in_table_separates_alias_and_drops_backslash() {
        let link = one(r"| [[Kamio\|the moon]] |");
        assert_eq!(link.target, "Kamio");
        assert_eq!(link.alias.as_deref(), Some("the moon"));
    }

    #[test]
    fn escaped_pipe_after_heading_separates_alias() {
        let link = one(r"[[Kamio#Orbits\|moon]]");
        assert_eq!(link.heading.as_deref(), Some("Orbits"));
        assert_eq!(link.alias.as_deref(), Some("moon"));
    }

    #[test]
    fn empty_and_blank_brackets_are_not_links() {
        for text in ["[[]]", "[[ ]]", "[[|alias]]", "[[#]]", "[[ # ]]"] {
            assert!(links(text).is_empty(), "{text:?} was a link");
        }
    }

    #[test]
    fn link_spanning_a_newline_is_not_a_link() {
        assert!(links("[[Kamio\nOrbits]]").is_empty());
    }

    #[test]
    fn innermost_open_bracket_starts_the_link() {
        let text = "[[outer [[inner]]";
        let link = one(text);
        assert_eq!(link.target, "inner");
        assert_eq!(&text[link.range], "[[inner]]");
    }

    #[test]
    fn embed_includes_the_bang_in_range() {
        let text = "x ![[Plot.png]]";
        let link = one(text);
        assert!(link.embed);
        assert_eq!(link.target, "Plot.png");
        assert_eq!(&text[link.range], "![[Plot.png]]");
    }

    #[test]
    fn bang_after_a_link_does_not_make_an_embed() {
        let link = one("[[Kamio]]!");
        assert!(!link.embed);
        assert_eq!(link.range, 0..9);
    }

    #[test]
    fn backslash_escapes_the_opening_bracket() {
        assert!(links(r"\[[x]]").is_empty());
    }

    #[test]
    fn even_backslashes_do_not_escape_the_opening_bracket() {
        assert_eq!(targets(r"\\[[x]]"), ["x"]);
    }

    #[test]
    fn backtick_fence_hides_links() {
        assert!(links("```\n[[a]]\n```\n").is_empty());
    }

    #[test]
    fn tilde_fence_hides_links() {
        assert!(links("~~~\n[[a]]\n~~~\n").is_empty());
    }

    #[test]
    fn links_after_a_closed_fence_are_found() {
        assert_eq!(targets("```\n[[a]]\n```\n[[b]]"), ["b"]);
    }

    #[test]
    fn fence_closes_only_with_at_least_the_opening_length() {
        assert!(links("````\n[[a]]\n```\n[[b]]\n````\n").is_empty());
        assert_eq!(targets("````\n[[a]]\n`````\n[[b]]"), ["b"]);
    }

    #[test]
    fn fence_closes_only_with_the_same_character() {
        assert!(links("```\n[[a]]\n~~~\n[[b]]\n```\n").is_empty());
    }

    #[test]
    fn fence_closing_line_allows_trailing_spaces_only() {
        assert!(links("```\n[[a]]\n``` x\n[[b]]\n```  \n").is_empty());
    }

    #[test]
    fn backtick_in_fence_info_string_is_not_a_fence() {
        assert_eq!(targets("``` a`b\n[[a]]\n"), ["a"]);
    }

    #[test]
    fn unclosed_fence_runs_to_the_end() {
        assert!(links("```\n[[a]]\n\n[[b]]").is_empty());
    }

    #[test]
    fn fence_may_be_indented_up_to_three_spaces() {
        assert!(links("   ```\n[[a]]\n```\n").is_empty());
    }

    #[test]
    fn fence_indented_four_spaces_is_not_a_fence() {
        assert_eq!(targets("    ```\n[[a]]\n"), ["a"]);
    }

    #[test]
    fn inline_code_span_hides_links() {
        assert_eq!(targets("`[[a]]` [[b]]"), ["b"]);
    }

    #[test]
    fn unmatched_backtick_is_ordinary_text() {
        assert_eq!(targets("a ` [[b]]"), ["b"]);
    }

    #[test]
    fn backtick_run_closes_only_at_the_same_length() {
        assert_eq!(targets("``a ` b`` [[c]] ` [[d]]"), ["c", "d"]);
    }

    #[test]
    fn code_span_may_cross_lines_within_a_paragraph() {
        assert!(links("`a\n[[b]]`").is_empty());
    }

    #[test]
    fn code_span_does_not_cross_a_blank_line() {
        assert_eq!(targets("`a\n\n[[b]]`"), ["b"]);
    }

    #[test]
    fn link_containing_a_code_span_is_not_a_link() {
        assert!(links("[[a`x`b]]").is_empty());
    }

    #[test]
    fn multibyte_ranges_slice_to_exactly_the_link() {
        let text = "héllo ✓ [[Ünïcode|ß]] 日本 ![[图.png]]";
        let found = links(text);
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].range.clone()], "[[Ünïcode|ß]]");
        assert_eq!(found[0].alias.as_deref(), Some("ß"));
        assert_eq!(&text[found[1].range.clone()], "![[图.png]]");
    }

    #[test]
    fn front_matter_links_are_found() {
        assert_eq!(targets("---\nparent: [[Kamio]]\n---\n"), ["Kamio"]);
    }

    #[test]
    fn many_repeated_open_brackets_are_linear() {
        let text = "[[".repeat(200_000) + "a]]";
        assert_eq!(targets(&text), ["a"]);
    }

    #[test]
    fn many_unclosed_backticks_are_linear() {
        assert!(links(&"`a".repeat(200_000)).is_empty());
    }
}
