//! Offsets into the text: characters, lines and word classes.
//!
//! Every function scans only as far as it needs, so a long text stays fast.
//! Callers pass offsets that lie on character boundaries; see [`clamp`].

/// Joins the next character to the one before it.
pub const ZWJ: char = '\u{200D}';

/// Whether `c` belongs to the character before it, such as an accent.
pub fn is_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0xFE0F | 0x200D | 0x1F3FB..=0x1F3FF)
}

/// The character at `pos`, if `pos` is a boundary inside the text.
pub fn char_at(text: &str, pos: usize) -> Option<char> {
    text.get(pos..)?.chars().next()
}

/// The nearest offset at or before `pos` that is a boundary inside the text.
pub fn clamp(text: &str, pos: usize) -> usize {
    let mut p = pos.min(text.len());
    while !text.is_char_boundary(p) {
        p -= 1;
    }
    p
}

/// Where the character before `pos` starts. `pos` must be above 0.
fn prev_start(text: &str, pos: usize) -> usize {
    let mut p = pos - 1;
    while !text.is_char_boundary(p) {
        p -= 1;
    }
    p
}

/// The offset after the character at `pos`, with its marks and joined parts.
/// Stays at the end of the text.
pub fn next_char(text: &str, pos: usize) -> usize {
    let Some(c) = char_at(text, pos) else {
        return text.len();
    };
    let mut end = pos + c.len_utf8();
    while let Some(d) = char_at(text, end) {
        if d == ZWJ {
            // The character after a joiner belongs to the same cluster.
            end += d.len_utf8();
            if let Some(e) = char_at(text, end) {
                end += e.len_utf8();
            }
        } else if is_mark(d) {
            end += d.len_utf8();
        } else {
            break;
        }
    }
    end
}

/// The start of the character before `pos`, with its marks. Stays at 0.
pub fn prev_char(text: &str, pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut q = prev_start(text, pos.min(text.len()));
    loop {
        while q > 0 && char_at(text, q).is_some_and(is_mark) {
            q = prev_start(text, q);
        }
        if q > 0 {
            let before = prev_start(text, q);
            if char_at(text, before) == Some(ZWJ) {
                q = before;
                continue;
            }
        }
        return q;
    }
}

/// The start of the line that holds `pos`.
pub fn line_start(text: &str, pos: usize) -> usize {
    text[..pos].rfind('\n').map_or(0, |i| i + 1)
}

/// The end of the line's text that holds `pos`: the `\n`, or the `\r` before
/// it in a CRLF file. Equals `pos` at the end of an empty line.
pub fn line_end(text: &str, pos: usize) -> usize {
    let nl = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
    if nl > pos && text.as_bytes()[nl - 1] == b'\r' {
        nl - 1
    } else {
        nl
    }
}

/// The start of the line after the one that holds `pos`, with its newline.
/// The end of the text counts as the end of the last line.
pub fn line_end_full(text: &str, pos: usize) -> usize {
    text[pos..].find('\n').map_or(text.len(), |i| pos + i + 1)
}

/// The start of the next line, or `None` on the last line.
pub fn next_line_start(text: &str, pos: usize) -> Option<usize> {
    let end = line_end_full(text, pos);
    (end < text.len()).then_some(end)
}

/// The start of the previous line, or `None` on the first line.
pub fn prev_line_start(text: &str, pos: usize) -> Option<usize> {
    let ls = line_start(text, pos);
    (ls > 0).then(|| line_start(text, ls - 1))
}

/// Whether the line that holds `pos` has no text at all.
pub fn is_empty_line(text: &str, pos: usize) -> bool {
    let ls = line_start(text, pos);
    line_end(text, ls) == ls
}

/// The start of the line `n` lines down from the first; stops at the last line.
pub fn nth_line_start(text: &str, n: usize) -> usize {
    let mut p = 0;
    for _ in 0..n {
        match next_line_start(text, p) {
            Some(q) => p = q,
            None => break,
        }
    }
    p
}

/// The start of the last line.
pub fn last_line_start(text: &str) -> usize {
    line_start(text, text.len())
}

/// The first character that is not a space or tab on the line of `pos`.
/// On a blank line this is the end of the text of the line.
pub fn first_nonblank(text: &str, pos: usize) -> usize {
    let ls = line_start(text, pos);
    let le = line_end(text, ls);
    let mut p = ls;
    for c in text[ls..le].chars() {
        if c != ' ' && c != '\t' {
            break;
        }
        p += c.len_utf8();
    }
    p
}

/// How many characters lie between the line start and `pos`.
pub fn column(text: &str, pos: usize) -> usize {
    let mut p = line_start(text, pos);
    let mut n = 0;
    while p < pos {
        p = next_char(text, p);
        n += 1;
    }
    n
}

/// The character at column `col` of the line of `pos`, but never past the
/// last character. An empty line gives its start.
pub fn at_column(text: &str, pos: usize, col: usize) -> usize {
    let ls = line_start(text, pos);
    let le = line_end(text, ls);
    let mut p = ls;
    for _ in 0..col {
        let q = next_char(text, p);
        if q >= le {
            break;
        }
        p = q;
    }
    p
}

/// The kind of a character, for word motions and text objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Blank,
    Newline,
    Punct,
    Word,
}

/// The class of `c`. With `big`, every non-blank is a word, as with `W`.
pub fn class(c: char, big: bool) -> Class {
    if c == '\n' {
        Class::Newline
    } else if c.is_whitespace() {
        Class::Blank
    } else if big || c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

/// The class of the character at `pos`. At the end of the text, blank.
pub fn class_at(text: &str, pos: usize, big: bool) -> Class {
    char_at(text, pos).map_or(Class::Blank, |c| class(c, big))
}

/// Whether `c` is a keyword character, as in `*` and `\<`.
pub fn is_keyword(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
