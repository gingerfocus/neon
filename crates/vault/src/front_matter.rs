//! The small part of YAML that Neon reads from a note's front matter.

use std::{
    fmt::Write as _,
    io::{self, BufRead},
};

/// Splits a note into its front matter block and its body.
///
/// The block is the text up to and including the closing `---` line, so that
/// `block` followed by `body` is the whole note. `None` when the note does not
/// start with a `---` line that a later `---` line closes.
pub(crate) fn split(text: &str) -> (Option<&str>, &str) {
    if text.starts_with('\u{feff}') {
        return (None, text);
    }
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|line| is_fence(line)) else {
        return (None, text);
    };
    let mut end = first.len();
    for line in lines {
        end += line.len();
        if is_fence(line) {
            return (Some(&text[..end]), &text[end..]);
        }
    }
    (None, text)
}

/// The lines that open and close front matter.
pub(crate) const FRONT: (&str, &str) = ("---", "---");
/// The lines that open and close a comment in HTML.
pub(crate) const HTML: (&str, &str) = ("<!--", "-->");
/// The lines that open and close a comment in Typst.
pub(crate) const TYPST: (&str, &str) = ("/*", "*/");

/// Splits the provenance comment from a page or a Typst document. The block runs
/// from a line that opens a comment through the first later line that closes it, so
/// `block` followed by `body` is the whole text. `None` when the text does not start
/// with such a comment or nothing closes it.
pub(crate) fn split_comment<'a>(
    text: &'a str,
    (open, close): (&str, &str),
) -> (Option<&'a str>, &'a str) {
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|line| is_marker(line, open)) else {
        return (None, text);
    };
    let mut end = first.len();
    for line in lines {
        end += line.len();
        if is_marker(line, close) {
            return (Some(&text[..end]), &text[end..]);
        }
    }
    (None, text)
}

/// The start of a document, through the line that closes the block at its top, or
/// only its first line when that opens none. Splitting it finds the same block as
/// splitting the whole document, but a long body is never read.
pub(crate) fn head(mut from: impl BufRead, (open, close): (&str, &str)) -> io::Result<Vec<u8>> {
    let is = |line: &[u8], marker: &str| {
        std::str::from_utf8(line).is_ok_and(|line| is_marker(line, marker))
    };
    let mut head = Vec::new();
    from.read_until(b'\n', &mut head)?;
    if !is(&head, open) {
        return Ok(head);
    }
    loop {
        let start = head.len();
        if from.read_until(b'\n', &mut head)? == 0 || is(&head[start..], close) {
            return Ok(head);
        }
    }
}

/// The value of a top-level `key: value`, unquoted.
pub(crate) fn scalar(block: &str, key: &str) -> Option<String> {
    let rest = block.lines().find_map(|line| after_key(line, key))?;
    let value = unquote(rest.trim());
    (!value.is_empty()).then_some(value)
}

/// The items of a top-level `key:` followed by `- item` lines, unquoted.
pub(crate) fn list(block: &str, key: &str) -> Vec<String> {
    let mut lines = block.lines();
    let Some(rest) = lines.by_ref().find_map(|line| after_key(line, key)) else {
        return Vec::new();
    };
    let rest = rest.trim();
    if let Some(flow) = rest
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
    {
        return flow_items(flow);
    }
    if !rest.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(item) = item_text(line) else {
            break;
        };
        let item = unquote(item);
        if !item.is_empty() {
            items.push(item);
        }
    }
    items
}

/// `value` as a double-quoted YAML scalar on one line.
pub(crate) fn quote(value: &str) -> String {
    format!("\"{}\"", escape(value))
}

/// Escaped text with `>` and `*` escaped too, so that it can never close a comment
/// in HTML, nor close or open one in Typst. Not for a note: its links are read without unescaping them.
pub(crate) fn for_comment(escaped: &str) -> String {
    escaped.replace('>', "\\u003e").replace('*', "\\u002a")
}

/// `value` escaped for the inside of a double-quoted scalar.
pub(crate) fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// The unquoted value of text written between the quotes of a scalar, such as
/// a link inside a page's comment.
pub(crate) fn unescape(raw: &str) -> String {
    double_quoted(raw)
}

/// A `---` line, allowing trailing spaces, tabs and a carriage return.
fn is_fence(line: &str) -> bool {
    is_marker(line, "---")
}

/// Whether `line` is `marker` alone, allowing trailing spaces, tabs and a
/// carriage return.
fn is_marker(line: &str, marker: &str) -> bool {
    line.trim_end_matches(['\r', '\n', ' ', '\t']) == marker
}

/// The text after `key:` when `line` is that key at the top level.
fn after_key<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(key)?.strip_prefix(':')?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(rest)
}

/// The text of a `- item` line, if it is one.
fn item_text(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('-')?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then(|| rest.trim())
}

/// A scalar as written after `key:` or `- `: quoted, or plain with any comment
/// removed. Malformed quoting is read as far as it goes.
fn unquote(raw: &str) -> String {
    if let Some(body) = raw.strip_prefix('"') {
        double_quoted(body)
    } else if let Some(body) = raw.strip_prefix('\'') {
        single_quoted(body)
    } else {
        let end = raw
            .match_indices('#')
            .find(|(at, _)| raw[..*at].is_empty() || raw[..*at].ends_with([' ', '\t']))
            .map_or(raw.len(), |(at, _)| at);
        raw[..end].trim_end().to_string()
    }
}

/// The body of a double-quoted scalar, after its opening quote.
fn double_quoted(body: &str) -> String {
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('u') => {
                    let hex: String = chars.clone().take(4).collect();
                    let code = u32::from_str_radix(&hex, 16)
                        .ok()
                        .filter(|_| hex.len() == 4 && hex.chars().all(|c| c.is_ascii_hexdigit()))
                        .and_then(char::from_u32);
                    match code {
                        Some(ch) => {
                            out.push(ch);
                            chars.nth(3);
                        }
                        None => out.push_str("\\u"),
                    }
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            _ => out.push(c),
        }
    }
    out
}

/// The body of a single-quoted scalar, after its opening quote.
fn single_quoted(body: &str) -> String {
    let mut out = String::new();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if chars.peek() == Some(&'\'') => {
                chars.next();
                out.push('\'');
            }
            '\'' => break,
            _ => out.push(c),
        }
    }
    out
}

/// The items of a one-line flow list such as `a, "b, c"`, without the brackets.
fn flow_items(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (at, c) in inner.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if c == '\\' => escaped = true,
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == ',' => {
                parts.push(&inner[start..at]);
                start = at + 1;
            }
            None => {}
        }
    }
    parts.push(&inner[start..]);
    parts
        .into_iter()
        .map(|part| unquote(part.trim()))
        .filter(|item| !item.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_returns_the_block_through_the_closing_fence() {
        let text = "---\ntitle: a\n---\nBody\n";
        let (block, body) = split(text);
        assert_eq!(block, Some("---\ntitle: a\n---\n"));
        assert_eq!(body, "Body\n");
    }

    #[test]
    fn split_block_and_body_always_make_the_whole_note() {
        for text in [
            "---\n---\n",
            "---\na: 1\n---",
            "---\r\na: 1\r\n---\r\nBody",
            "---  \t\na: 1\n---\t\n",
            "no front matter\n---\n",
            "---\nunclosed\n",
            "",
            "---",
        ] {
            let (block, body) = split(text);
            assert_eq!(format!("{}{body}", block.unwrap_or("")), text);
        }
    }

    #[test]
    fn split_needs_a_fence_on_the_first_line() {
        assert_eq!(split(" ---\na: 1\n---\n").0, None);
        assert_eq!(split("\n---\na: 1\n---\n").0, None);
        assert_eq!(split("---x\na: 1\n---\n").0, None);
        assert_eq!(split("---\na: 1\n----\n").0, None);
    }

    #[test]
    fn split_treats_a_byte_order_mark_as_no_front_matter() {
        let text = "\u{feff}---\na: 1\n---\nBody";
        assert_eq!(split(text), (None, text));
    }

    #[test]
    fn split_accepts_crlf_and_trailing_blanks_on_fences() {
        let (block, body) = split("---\r\na: 1\r\n---  \r\nBody");
        assert_eq!(block, Some("---\r\na: 1\r\n---  \r\n"));
        assert_eq!(body, "Body");
    }

    #[test]
    fn split_ignores_a_horizontal_rule_after_the_block() {
        let (_, body) = split("---\na: 1\n---\nIntro\n\n---\n\nMore\n");
        assert_eq!(body, "Intro\n\n---\n\nMore\n");
    }

    #[test]
    fn scalar_reads_plain_values_and_drops_comments() {
        let block = "---\nname: Claude # the agent\nempty:\nnone: # nothing\nurl: a#b\n---\n";
        assert_eq!(scalar(block, "name").as_deref(), Some("Claude"));
        assert_eq!(scalar(block, "empty"), None);
        assert_eq!(scalar(block, "none"), None);
        assert_eq!(scalar(block, "url").as_deref(), Some("a#b"));
        assert_eq!(scalar(block, "missing"), None);
    }

    #[test]
    fn scalar_ignores_indented_lines_and_partial_keys() {
        let block = "---\nsources:\n  name: nested\nnames: plural\n---\n";
        assert_eq!(scalar(block, "name"), None);
        assert_eq!(scalar(block, "sources"), None);
    }

    #[test]
    fn scalar_takes_the_first_matching_key() {
        let block = "---\nk: first\nk: second\n---\n";
        assert_eq!(scalar(block, "k").as_deref(), Some("first"));
    }

    #[test]
    fn scalar_undoes_double_quoted_escapes() {
        let block = "---\na: \"x\\\"y\\\\z\\n\\t\\r\\u0041\\u00e9\\q\" # note\n---\n";
        assert_eq!(scalar(block, "a").as_deref(), Some("x\"y\\z\n\t\rAé\\q"));
    }

    #[test]
    fn scalar_undoes_single_quoted_doubled_quotes() {
        let block = "---\na: 'it''s \\n # kept'\n---\n";
        assert_eq!(scalar(block, "a").as_deref(), Some("it's \\n # kept"));
    }

    #[test]
    fn scalar_reads_malformed_quoting_without_panicking() {
        for block in [
            "---\na: \"open\n---\n",
            "---\na: 'open\n---\n",
            "---\na: \"bad \\u12\n---\n",
            "---\na: \"\\uD800\"\n---\n",
            "---\na: \"\\u+041\"\n---\n",
            "---\na: \"\\",
            "---\na: \"",
            "---\na: '",
            "---\na:",
        ] {
            let _ = scalar(block, "a");
        }
        assert_eq!(scalar("---\na: \"open\n", "a").as_deref(), Some("open"));
    }

    #[test]
    fn list_reads_indented_and_flush_items() {
        let block = "---\nsources:\n  - \"[[One]]\"\n- Two\n\n  - 'Three'\n---\n";
        assert_eq!(list(block, "sources"), ["[[One]]", "Two", "Three"]);
    }

    #[test]
    fn list_stops_at_the_first_line_that_is_not_an_item() {
        let block = "---\nsources:\n  - a\nother: x\n  - b\n---\n";
        assert_eq!(list(block, "sources"), ["a"]);
    }

    #[test]
    fn list_is_empty_when_the_key_has_a_value_or_is_missing() {
        let block = "---\nsources: none\n  - a\n---\n";
        assert!(list(block, "sources").is_empty());
        assert!(list(block, "missing").is_empty());
    }

    #[test]
    fn list_reads_a_flow_list_with_quotes_and_commas() {
        let block = "---\nsources: [a, \"b, c\", '[[X]]', \"[[Y]]\"]\n---\n";
        assert_eq!(list(block, "sources"), ["a", "b, c", "[[X]]", "[[Y]]"]);
        assert!(list("---\nsources: []\n---\n", "sources").is_empty());
    }

    #[test]
    fn flow_list_keeps_an_escaped_quote_inside_a_double_quoted_item() {
        let block = "---\nsources: [\"say \\\"hi, there\\\"\", b]\n---\n";
        assert_eq!(list(block, "sources"), ["say \"hi, there\"", "b"]);
    }

    #[test]
    fn quote_round_trips_through_scalar() {
        for value in [
            "Claude",
            "Ann \"Quoted\" \\ back\\slash",
            "line one\nline two\r\n\ttabbed",
            "bell \u{7} and del \u{7f} and nul \0",
            "# not a comment: [ok] ' and \"",
            "unicode é 日本 \u{2028}",
            "trailing  ",
        ] {
            let block = format!("---\nkey: {}\n---\n", quote(value));
            assert_eq!(scalar(&block, "key").as_deref(), Some(value), "{value:?}");
        }
    }

    #[test]
    fn quote_escapes_control_characters_on_one_line() {
        let quoted = quote("a\nb\u{1}");
        assert_eq!(quoted, "\"a\\nb\\u0001\"");
        assert!(!quoted.contains(['\n', '\r', '\t']));
    }

    #[test]
    fn only_a_comment_escapes_a_greater_than_sign() {
        assert_eq!(quote("x --> y"), "\"x --> y\"");
        assert_eq!(for_comment(&quote("x --> y")), "\"x --\\u003e y\"");
        assert_eq!(for_comment("/* */"), "/\\u002a \\u002a/");
        assert_eq!(unescape(&for_comment(&escape("a>*b"))), "a>*b");
    }

    #[test]
    fn split_comment_takes_the_block_through_its_closing_line() {
        let text = "<!--\nneon: asset\n-->\n<!DOCTYPE html>\n";
        let (block, body) = split_comment(text, HTML);
        assert_eq!(block, Some("<!--\nneon: asset\n-->\n"));
        assert_eq!(body, "<!DOCTYPE html>\n");
    }

    #[test]
    fn split_comment_needs_exact_marker_lines() {
        assert_eq!(split_comment("<!-- one line -->\nx", HTML).0, None);
        assert_eq!(split_comment(" <!--\na\n-->\n", HTML).0, None);
        assert_eq!(split_comment("<!--\nunclosed\n", HTML).0, None);
        assert!(split_comment("<!--  \na\n--> \n", HTML).0.is_some());
    }
}
