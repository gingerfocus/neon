//! Text objects, such as `iw`, `a(` and `ip`: a region around the cursor.

use super::text::*;

/// A piece of text that an operator takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub start: usize,
    /// Exclusive.
    pub end: usize,
    /// Whole lines, from the start of the first line to after the last newline.
    pub linewise: bool,
}

fn region(start: usize, end: usize) -> Option<Region> {
    Some(Region {
        start,
        end,
        linewise: false,
    })
}

/// The object `ch` around `pos`. `inner` is `i`, otherwise `a`. `count` picks
/// an enclosing level for brackets and more words or paragraphs for `w`, `p`.
pub fn object(text: &str, pos: usize, inner: bool, ch: char, count: usize) -> Option<Region> {
    match ch {
        'w' => words(text, pos, inner, count, false),
        'W' => words(text, pos, inner, count, true),
        '"' | '\'' | '`' | '*' | '_' => delimited(text, pos, inner, ch),
        '(' | ')' | 'b' => brackets(text, pos, inner, ('(', ')'), count),
        '[' | ']' => brackets(text, pos, inner, ('[', ']'), count),
        '{' | '}' | 'B' => brackets(text, pos, inner, ('{', '}'), count),
        '<' | '>' => brackets(text, pos, inner, ('<', '>'), count),
        'p' => paragraph(text, pos, inner, count),
        _ => None,
    }
}

/// The run of one class that holds `p`, from its start to its end. A newline
/// is a run of its own.
fn run_bounds(text: &str, p: usize, big: bool) -> (usize, usize) {
    let cls = class_at(text, p, big);
    if cls == Class::Newline {
        return (p, next_char(text, p));
    }
    let mut s = p;
    while s > 0 {
        let before = prev_char(text, s);
        if class_at(text, before, big) != cls {
            break;
        }
        s = before;
    }
    let mut e = p;
    while e < text.len() && class_at(text, e, big) == cls {
        e = next_char(text, e);
    }
    (s, e)
}

/// `iw` and `aw`. `aw` adds the blanks after the word, or before it when none
/// follow.
fn words(text: &str, pos: usize, inner: bool, count: usize, big: bool) -> Option<Region> {
    if pos >= text.len() {
        return None;
    }
    let (mut start, mut end) = run_bounds(text, pos, big);
    if !inner && class_at(text, pos, big) == Class::Blank {
        // Blanks with no word after them select nothing, as in Vim.
        let after = run_bounds(text, pos, big).1;
        if !char_at(text, after).is_some_and(|c| !c.is_whitespace()) {
            return None;
        }
    }
    for _ in 1..count {
        if end >= text.len() {
            break;
        }
        end = run_bounds(text, end, big).1;
    }
    if !inner {
        let blank_after = class_at(text, end, false) == Class::Blank;
        if blank_after {
            end = run_bounds(text, end, big).1;
        } else if start > 0 && class_at(text, prev_char(text, start), false) == Class::Blank {
            start = run_bounds(text, prev_char(text, start), big).0;
        }
    }
    region(start, end)
}

/// The start and end of the quote-like pairs on the line of `pos`. Runs of one
/// delimiter character are read whole, so `**` pairs with `**`.
fn delimiter_pairs(text: &str, pos: usize, ch: char) -> Vec<((usize, usize), (usize, usize))> {
    let ls = line_start(text, pos);
    let le = line_end(text, ls);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, c) in text[ls..le].char_indices() {
        if c != ch {
            continue;
        }
        let at = ls + i;
        match runs.last_mut() {
            Some(last) if last.1 == at => last.1 = at + c.len_utf8(),
            _ => runs.push((at, at + c.len_utf8())),
        }
    }
    runs.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (pair[0], pair[1]))
        .collect()
}

/// `i"`, `a"` and the other quote-like objects, and the Markdown `*` and `_`.
fn delimited(text: &str, pos: usize, inner: bool, ch: char) -> Option<Region> {
    let pairs = delimiter_pairs(text, pos, ch);
    let (open, close) = pairs
        .iter()
        .find(|(o, c)| o.0 <= pos && pos < c.1)
        .or_else(|| pairs.iter().find(|(o, _)| o.0 > pos))
        .copied()?;
    if inner {
        return region(open.1, close.0);
    }
    let (mut start, mut end) = (open.0, close.1);
    // Take trailing blanks, or leading ones when nothing follows.
    let trailing = text[end..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .count();
    if ch == '"' || ch == '\'' || ch == '`' {
        if trailing > 0 {
            end += trailing;
        } else {
            let lead = text[..start]
                .chars()
                .rev()
                .take_while(|c| *c == ' ' || *c == '\t')
                .count();
            start -= lead;
        }
    }
    region(start, end)
}

/// The position of the bracket that encloses `before`, searching back from it.
fn enclosing(text: &str, before: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in text[..before].char_indices().rev() {
        if ch == close {
            depth += 1;
        } else if ch == open {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
    }
    None
}

/// The bracket that closes the one at `open`.
fn closing(text: &str, open: usize, o: char, c: char) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in text[open..].char_indices() {
        if ch == o {
            depth += 1;
        } else if ch == c {
            depth -= 1;
            if depth == 0 {
                return Some(open + i);
            }
        }
    }
    None
}

/// `i(`, `a(` and the other bracket objects.
fn brackets(
    text: &str,
    pos: usize,
    inner: bool,
    pair: (char, char),
    count: usize,
) -> Option<Region> {
    let (o, c) = pair;
    let here = char_at(text, pos);
    let mut open = if here == Some(o) {
        pos
    } else if here == Some(c) {
        let q = pos + 1;
        let mut depth = 0usize;
        let mut found = None;
        for (i, ch) in text[..q].char_indices().rev() {
            if ch == c {
                depth += 1;
            } else if ch == o {
                depth -= 1;
                if depth == 0 {
                    found = Some(i);
                    break;
                }
            }
        }
        found?
    } else {
        enclosing(text, pos, o, c)?
    };
    for _ in 1..count {
        open = enclosing(text, open, o, c)?;
    }
    let close = closing(text, open, o, c)?;
    if inner {
        region(open + 1, close)
    } else {
        region(open, close + 1)
    }
}

/// Whether the line at `s` has no text, or only blanks.
fn blank_line(text: &str, s: usize) -> bool {
    text[s..line_end(text, s)].chars().all(char::is_whitespace)
}

/// `ip` and `ap`: a run of lines that are all blank or all text.
fn paragraph(text: &str, pos: usize, inner: bool, count: usize) -> Option<Region> {
    let b = blank_line(text, line_start(text, pos));
    let mut s = line_start(text, pos);
    while let Some(q) = prev_line_start(text, s) {
        if blank_line(text, q) != b {
            break;
        }
        s = q;
    }
    let mut e = line_end_full(text, s);
    let extend = |e: &mut usize, want: bool| {
        while *e < text.len() && blank_line(text, *e) == want {
            *e = line_end_full(text, *e);
        }
    };
    extend(&mut e, b);
    for _ in 1..count {
        if e >= text.len() {
            break;
        }
        extend(&mut e, !b);
        extend(&mut e, b);
    }
    if !inner {
        let before = e;
        extend(&mut e, !b);
        if e == before {
            while let Some(q) = prev_line_start(text, s) {
                if blank_line(text, q) == b {
                    break;
                }
                s = q;
            }
        }
    }
    Some(Region {
        start: s,
        end: e,
        linewise: true,
    })
}
