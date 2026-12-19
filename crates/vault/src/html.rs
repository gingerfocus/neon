//! The readable text of a web page: what a reader sees, without its markup.
//!
//! Search reads pages through this, so a match is a word a reader sees. Every
//! line break is kept, so line numbers still match the file. Hostile input is
//! never a problem: each byte is passed over once, so the work is linear.

/// Elements whose contents a reader never sees. Each runs to its end tag.
const HIDDEN: [&str; 2] = ["script", "style"];
/// Inline elements, whose tags do not separate words. Other tags become a space.
const INLINE: [&str; 12] = [
    "b", "i", "em", "strong", "span", "a", "code", "sub", "sup", "small", "u", "mark",
];
const ENTITIES: [(&str, &str); 6] = [
    ("&amp;", "&"),
    ("&lt;", "<"),
    ("&gt;", ">"),
    ("&quot;", "\""),
    ("&#39;", "'"),
    ("&nbsp;", "\u{a0}"),
];

/// The readable text of `html`, with the same number of newlines as `html`.
pub fn readable(html: &str) -> String {
    let page = Page {
        html,
        last_close: html.rfind('>'),
    };
    let mut out = String::with_capacity(html.len());
    let mut at = 0;
    while let Some(found) = html[at..].find(['<', '&']) {
        let special = at + found;
        out.push_str(&html[at..special]);
        at = if html.as_bytes()[special] == b'&' {
            entity(html, special, &mut out)
        } else {
            page.markup(special, &mut out)
        };
    }
    out.push_str(&html[at..]);
    out
}

struct Page<'a> {
    html: &'a str,
    /// The byte of the last `>`, if any. A `<` after it has no tag to close.
    last_close: Option<usize>,
}

impl Page<'_> {
    /// Handles the `<` at `at`, which is a tag, a comment or plain text. Returns
    /// where reading goes on.
    fn markup(&self, at: usize, out: &mut String) -> usize {
        let html = self.html;
        let rest = &html[at + 1..];
        if let Some(after) = rest.strip_prefix("!--") {
            // A comment runs to its `-->`, or to the end when it has none.
            let end = after
                .find("-->")
                .map_or(html.len(), |close| at + 4 + close + 3);
            gap(out, &html[at..end], false);
            return end;
        }
        let opens = rest
            .as_bytes()
            .first()
            .is_some_and(|&b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'));
        let Some(close) = opens.then(|| self.close_after(at)).flatten() else {
            out.push('<');
            return at + 1;
        };
        let tag = &html[at..=close];
        let name = tag_name(tag);
        if HIDDEN
            .iter()
            .any(|hidden| name.eq_ignore_ascii_case(hidden))
            && !tag.starts_with("</")
        {
            let end = self.hidden_end(name, close + 1);
            gap(out, &html[at..end], true);
            return end;
        }
        let inline = INLINE.iter().any(|tag| name.eq_ignore_ascii_case(tag));
        gap(out, tag, !inline);
        close + 1
    }

    /// The byte of the first `>` after `at`, if there is one. Checked against the
    /// last `>` first, so a `<` with no tag after it costs nothing.
    fn close_after(&self, at: usize) -> Option<usize> {
        if self.last_close? <= at {
            return None;
        }
        self.html[at..].find('>').map(|found| at + found)
    }

    /// Where the hidden element whose contents start at `from` ends: after its
    /// end tag, or at the end of the page if it has none.
    fn hidden_end(&self, name: &str, from: usize) -> usize {
        let html = self.html;
        let end_tag = format!("</{name}");
        let Some(found) = find_ignore_case(&html[from..], &end_tag) else {
            return html.len();
        };
        let after = from + found;
        html[after..]
            .find('>')
            .map_or(html.len(), |close| after + close + 1)
    }
}

/// Handles the `&` at `at`. A known entity is decoded; any other `&` is text.
fn entity(html: &str, at: usize, out: &mut String) -> usize {
    for (name, text) in ENTITIES {
        if html[at..].starts_with(name) {
            out.push_str(text);
            return at + name.len();
        }
    }
    out.push('&');
    at + 1
}

/// The name of a tag such as `<a href>` or `</P>`: its letters and digits after
/// the `<` or `</`. Empty for a declaration such as `<!DOCTYPE html>`.
fn tag_name(tag: &str) -> &str {
    let inner = tag.strip_prefix("</").unwrap_or(&tag[1..]);
    let end = inner
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(inner.len());
    &inner[..end]
}

/// Writes what stands in for skipped markup: a space when it separates words,
/// and one newline for each newline it held, so line numbers do not move.
fn gap(out: &mut String, skipped: &str, separates: bool) {
    if separates {
        out.push(' ');
    }
    for _ in skipped.matches('\n') {
        out.push('\n');
    }
}

/// The byte where `needle` first occurs in `text`, ignoring ASCII case.
fn find_ignore_case(text: &str, needle: &str) -> Option<usize> {
    text.as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_removed_and_text_kept() {
        assert_eq!(
            readable("<p>Hello <em>big</em> world</p>"),
            " Hello big world "
        );
    }

    #[test]
    fn inline_tags_join_words_and_block_tags_separate_them() {
        assert_eq!(readable("moon<b>light</b>"), "moonlight");
        assert_eq!(readable("moon<br>light"), "moon light");
        assert_eq!(readable("one<div>two</div>three"), "one two three");
    }

    #[test]
    fn attributes_and_doctype_are_not_text() {
        let html = "<!DOCTYPE html><a href=\"x.html\" title=\"secret\">link</a>";
        assert_eq!(readable(html).trim(), "link");
    }

    #[test]
    fn comments_are_dropped() {
        assert_eq!(readable("a<!-- hidden -->b"), "ab");
        assert_eq!(readable("<!-- one\ntwo -->x"), "\nx");
    }

    #[test]
    fn an_unclosed_comment_runs_to_the_end() {
        assert_eq!(readable("shown <!-- never closed"), "shown ");
    }

    #[test]
    fn script_and_style_contents_are_dropped_but_labels_in_a_drawing_stay() {
        let html =
            "a<script>var x = '<b>no</b>';</script>b<style>p{}</style>c<svg><text>d</text></svg>e";
        assert_eq!(readable(html).replace(char::is_whitespace, ""), "abcde");
    }

    #[test]
    fn an_unclosed_script_hides_the_rest() {
        assert_eq!(readable("shown<script>var a;").trim(), "shown");
    }

    #[test]
    fn newlines_are_kept_wherever_markup_or_script_held_them() {
        for html in [
            "one\n<script>\nx\n\n</script>\ntwo",
            "<!--\n\n-->\nthree",
            "<p\nclass=\"x\">\nfour</p\n>",
            "five\n<style>\n</style>",
            "a < b\nc",
        ] {
            assert_eq!(
                readable(html).matches('\n').count(),
                html.matches('\n').count(),
                "{html:?}"
            );
        }
    }

    #[test]
    fn a_less_than_sign_that_opens_no_tag_is_text() {
        assert_eq!(readable("a < b"), "a < b");
        assert_eq!(readable("1<2 and 3 > 2"), "1<2 and 3 > 2");
        assert_eq!(readable("x <"), "x <");
    }

    #[test]
    fn a_tag_without_a_closing_angle_bracket_is_text() {
        assert_eq!(readable("<b unclosed"), "<b unclosed");
        assert_eq!(readable("<a <b>x"), "x");
    }

    #[test]
    fn known_entities_are_decoded_once_and_others_kept() {
        assert_eq!(
            readable("&amp;lt; &lt;tag&gt; &quot;q&quot; &#39;s&#39; a&nbsp;b &copy; &"),
            "&lt; <tag> \"q\" 's' a\u{a0}b &copy; &"
        );
    }

    #[test]
    fn multi_byte_text_is_kept_whole() {
        assert_eq!(readable("<p>日本語 é</p>é"), " 日本語 é é");
        assert_eq!(readable("é<é>日"), "é<é>日");
    }

    #[test]
    fn unicode_in_a_tag_name_position_is_text() {
        assert_eq!(readable("<é>x"), "<é>x");
    }

    #[test]
    fn a_big_hostile_page_is_read_in_linear_time() {
        // Each piece opens something that never closes, many times over.
        for piece in ["<a", "<!--", "<script>", "&", "< ", "é<b"] {
            let html = piece.repeat(1_000_000 / piece.len());
            let text = readable(&html);
            assert_eq!(text.matches('\n').count(), 0);
        }
        let mut html = "<a ".repeat(300_000);
        html.push('>');
        let _ = readable(&html);
    }
}
