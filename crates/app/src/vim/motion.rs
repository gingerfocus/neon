//! Motions: where a movement lands, and whether an operator takes the text
//! up to it, through it, or whole lines.

use super::text::*;

/// How an operator reads a motion's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The end is not part of the text taken.
    Exclusive,
    /// The end character is part of the text taken.
    Inclusive,
    /// Whole lines.
    Linewise,
}

/// A movement, with its arguments. Some are resolved by the engine first, such
/// as `n`, which becomes a [`M::Search`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum M {
    Left,
    Right,
    Down,
    Up,
    Home,
    FirstNonblank,
    End,
    WordNext(bool),
    WordBack(bool),
    WordEnd(bool),
    WordEndBack(bool),
    ParaNext,
    ParaPrev,
    /// `gg`, or the line given by a count.
    Top,
    /// `G`, or the line given by a count.
    Bottom,
    /// `+` and Enter.
    NextLine,
    /// `-`.
    PrevLine,
    Find {
        c: char,
        fwd: bool,
        till: bool,
        repeat: bool,
    },
    /// `;` (or `,` when reversed), resolved from the last find.
    RepeatFind {
        reverse: bool,
    },
    Match,
    /// `n` (or `N` when reversed), resolved from the last search.
    SearchRepeat {
        reverse: bool,
    },
    /// `*` and `#`, resolved from the word under the cursor.
    Star {
        fwd: bool,
    },
    Search {
        pat: String,
        fwd: bool,
        whole: bool,
    },
}

/// Where a motion lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Motion {
    pub pos: usize,
    pub kind: Kind,
    /// The column to keep for the next `j` or `k`. `None` clears it.
    pub want: Option<usize>,
}

fn exclusive(pos: usize) -> Option<Motion> {
    Some(Motion {
        pos,
        kind: Kind::Exclusive,
        want: None,
    })
}

/// Runs a motion from `pos`. `count` is `None` when the user typed none. The
/// result is `None` when the motion cannot move, which cancels an operator.
/// `want` is the column that `j` and `k` keep.
pub fn run(
    text: &str,
    pos: usize,
    m: &M,
    count: Option<usize>,
    want: Option<usize>,
) -> Option<Motion> {
    let n = count.unwrap_or(1);
    let motion = match m {
        M::Left => {
            let ls = line_start(text, pos);
            let mut p = pos;
            for _ in 0..n {
                if p == ls {
                    break;
                }
                p = prev_char(text, p);
            }
            return exclusive(p).filter(|_| p != pos);
        }
        M::Right => {
            let le = line_end(text, pos);
            let mut p = pos;
            for _ in 0..n {
                if p >= le {
                    break;
                }
                p = next_char(text, p).min(le);
            }
            return exclusive(p).filter(|_| p != pos);
        }
        M::Down => return vertical(text, pos, want, n, true),
        M::Up => return vertical(text, pos, want, n, false),
        M::Home => exclusive(line_start(text, pos))?,
        M::FirstNonblank => exclusive(first_nonblank(text, pos))?,
        M::End => {
            let mut ls = line_start(text, pos);
            for _ in 1..n {
                ls = next_line_start(text, ls)?;
            }
            return Some(Motion {
                pos: line_end(text, ls),
                kind: Kind::Exclusive,
                want: Some(usize::MAX),
            });
        }
        M::WordNext(big) => exclusive(repeat(pos, n, |p| word_next(text, p, *big))?)?,
        M::WordBack(big) => exclusive(repeat(pos, n, |p| word_back(text, p, *big))?)?,
        M::WordEnd(big) => {
            let p = repeat(pos, n, |p| word_end(text, p, *big))?;
            return Some(Motion {
                pos: p,
                kind: Kind::Inclusive,
                want: None,
            });
        }
        M::WordEndBack(big) => exclusive(repeat(pos, n, |p| word_end_back(text, p, *big))?)?,
        M::ParaNext => exclusive(repeat(pos, n, |p| paragraph(text, p, true))?)?,
        M::ParaPrev => exclusive(repeat(pos, n, |p| paragraph(text, p, false))?)?,
        M::Top => linewise(text, nth_line_start(text, n - 1))?,
        M::Bottom => {
            let ls = match count {
                Some(k) => nth_line_start(text, k.saturating_sub(1)),
                None => last_line_start(text),
            };
            linewise(text, ls)?
        }
        M::NextLine => return line_jump(text, pos, n, true),
        M::PrevLine => return line_jump(text, pos, n, false),
        M::Find {
            c,
            fwd,
            till,
            repeat,
        } => {
            let q = find_char(text, pos, *c, *fwd, *till && *repeat, n)?;
            return Some(find_target(text, q, *fwd, *till));
        }
        M::RepeatFind { .. } => return None,
        M::Match => {
            let p = match_bracket(text, pos)?;
            return Some(Motion {
                pos: p,
                kind: Kind::Inclusive,
                want: None,
            });
        }
        M::SearchRepeat { .. } | M::Star { .. } => return None,
        M::Search { pat, fwd, whole } => {
            let p = repeat_search(text, pos, n, pat, *fwd, *whole)?;
            return exclusive(p);
        }
    };
    Some(motion)
}

/// Applies `step` `n` times, stopping early when it stops moving.
fn repeat(pos: usize, n: usize, step: impl Fn(usize) -> usize) -> Option<usize> {
    let mut p = pos;
    for _ in 0..n {
        let q = step(p);
        if q == p {
            break;
        }
        p = q;
    }
    (p != pos).then_some(p)
}

/// A linewise jump to `ls`, landing on its first non-blank.
fn linewise(text: &str, ls: usize) -> Option<Motion> {
    Some(Motion {
        pos: first_nonblank(text, ls),
        kind: Kind::Linewise,
        want: None,
    })
}

/// `j` and `k`: `n` lines up or down, keeping the wanted column.
fn vertical(text: &str, pos: usize, want: Option<usize>, n: usize, down: bool) -> Option<Motion> {
    let col = want.unwrap_or_else(|| column(text, pos));
    let mut ls = line_start(text, pos);
    let mut moved = false;
    for _ in 0..n {
        let next = if down {
            next_line_start(text, ls)
        } else {
            prev_line_start(text, ls)
        };
        match next {
            Some(q) => {
                ls = q;
                moved = true;
            }
            None => break,
        }
    }
    moved.then(|| Motion {
        pos: at_column(text, ls, col),
        kind: Kind::Linewise,
        want: Some(col),
    })
}

/// `+` and `-`: `n` lines, landing on the first non-blank.
fn line_jump(text: &str, pos: usize, n: usize, down: bool) -> Option<Motion> {
    let mut ls = line_start(text, pos);
    let mut moved = false;
    for _ in 0..n {
        let next = if down {
            next_line_start(text, ls)
        } else {
            prev_line_start(text, ls)
        };
        match next {
            Some(q) => {
                ls = q;
                moved = true;
            }
            None => break,
        }
    }
    moved.then(|| Motion {
        pos: first_nonblank(text, ls),
        kind: Kind::Linewise,
        want: None,
    })
}

/// One `w`, `W` step. Stops at the first word start, or at an empty line.
pub fn word_next(text: &str, pos: usize, big: bool) -> usize {
    let len = text.len();
    let mut p = pos;
    let start = class_at(text, p, big);
    if start != Class::Blank && start != Class::Newline {
        while p < len && class_at(text, p, big) == start {
            p = next_char(text, p);
        }
    }
    loop {
        match char_at(text, p) {
            None => return len,
            Some('\n') if p > pos && is_empty_line(text, p) => return p,
            Some(c) if c.is_whitespace() => p = next_char(text, p),
            Some(_) => return p,
        }
    }
}

/// One `b`, `B` step.
pub fn word_back(text: &str, pos: usize, big: bool) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut q = prev_char(text, pos);
    loop {
        match char_at(text, q) {
            Some(c) if c.is_whitespace() => {
                if c == '\n' && is_empty_line(text, q) {
                    return q;
                }
                if q == 0 {
                    return 0;
                }
                q = prev_char(text, q);
            }
            _ => break,
        }
    }
    let cls = class_at(text, q, big);
    while q > 0 {
        let before = prev_char(text, q);
        if class_at(text, before, big) != cls {
            break;
        }
        q = before;
    }
    q
}

/// One `e`, `E` step: the last character of the next word.
pub fn word_end(text: &str, pos: usize, big: bool) -> usize {
    let len = text.len();
    let mut q = next_char(text, pos);
    loop {
        match char_at(text, q) {
            None => return prev_char(text, len),
            Some(c) if c.is_whitespace() => q = next_char(text, q),
            Some(_) => break,
        }
    }
    let cls = class_at(text, q, big);
    loop {
        let n = next_char(text, q);
        if n >= len || class_at(text, n, big) != cls {
            return q;
        }
        q = n;
    }
}

/// One `ge`, `gE` step: the last character of the previous word.
pub fn word_end_back(text: &str, pos: usize, big: bool) -> usize {
    if pos == 0 {
        return 0;
    }
    let cls = class_at(text, pos, big);
    let mut q = pos;
    if cls != Class::Blank && cls != Class::Newline {
        while q > 0 {
            let before = prev_char(text, q);
            if class_at(text, before, big) != cls {
                break;
            }
            q = before;
        }
    }
    if q == 0 {
        return 0;
    }
    let mut r = prev_char(text, q);
    loop {
        match char_at(text, r) {
            Some(c) if c.is_whitespace() => {
                if c == '\n' && is_empty_line(text, r) {
                    return r;
                }
                if r == 0 {
                    return 0;
                }
                r = prev_char(text, r);
            }
            _ => return r,
        }
    }
}

/// One `}` or `{` step: the next empty line, or the end of the text.
fn paragraph(text: &str, pos: usize, down: bool) -> usize {
    let mut ls = line_start(text, pos);
    if down {
        let mut n = next_line_start(text, ls);
        while let Some(q) = n {
            if is_empty_line(text, q) {
                return q;
            }
            ls = q;
            n = next_line_start(text, ls);
        }
        text.len()
    } else {
        let mut n = prev_line_start(text, ls);
        while let Some(q) = n {
            if is_empty_line(text, q) {
                return q;
            }
            ls = q;
            n = prev_line_start(text, ls);
        }
        0
    }
}

/// Finds `c` on the line, `n` times. With `skip`, a `t` search ignores the
/// character next to the cursor, so `;` moves on.
fn find_char(text: &str, pos: usize, c: char, fwd: bool, skip: bool, n: usize) -> Option<usize> {
    let ls = line_start(text, pos);
    let le = line_end(text, pos);
    let mut p = pos;
    for i in 0..n {
        let q = if fwd {
            let mut start = next_char(text, p);
            if i == 0 && skip {
                start = next_char(text, start);
            }
            let hay = text.get(start..le)?;
            start + hay.char_indices().find(|(_, ch)| *ch == c)?.0
        } else {
            let mut end = p;
            if i == 0 && skip {
                end = prev_char(text, end);
            }
            let hay = text.get(ls..end)?;
            ls + hay.char_indices().rev().find(|(_, ch)| *ch == c)?.0
        };
        p = q;
    }
    Some(p)
}

/// Where a find lands: `t` stops next to the found character.
fn find_target(text: &str, q: usize, fwd: bool, till: bool) -> Motion {
    let (pos, kind) = match (fwd, till) {
        (true, false) => (q, Kind::Inclusive),
        (true, true) => (prev_char(text, q), Kind::Inclusive),
        (false, false) => (q, Kind::Exclusive),
        (false, true) => (next_char(text, q), Kind::Exclusive),
    };
    Motion {
        pos,
        kind,
        want: None,
    }
}

/// `%`: the bracket that pairs with the first bracket on the line.
fn match_bracket(text: &str, pos: usize) -> Option<usize> {
    let le = line_end(text, pos);
    let start = pos
        + text[pos..le]
            .char_indices()
            .find(|(_, c)| "()[]{}".contains(*c))?
            .0;
    let c = char_at(text, start)?;
    let (open, close) = match c {
        '(' | ')' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        _ => ('{', '}'),
    };
    let mut depth = 0usize;
    if c == open {
        for (i, ch) in text[start..].char_indices() {
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    return Some(start + i);
                }
            }
        }
    } else {
        let end = start + 1;
        for (i, ch) in text[..end].char_indices().rev() {
            if ch == close {
                depth += 1;
            } else if ch == open {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
    }
    None
}

/// Whether `pat` matches at `p`, and where the match ends.
pub(super) fn match_at(text: &str, p: usize, pat: &str, icase: bool) -> Option<usize> {
    let mut t = text[p..].chars();
    let mut end = p;
    for pc in pat.chars() {
        let tc = t.next()?;
        let same = if icase {
            tc.to_lowercase().eq(pc.to_lowercase())
        } else {
            tc == pc
        };
        if !same {
            return None;
        }
        end += tc.len_utf8();
    }
    Some(end)
}

/// Whether a match from `p` to `end` stands as a whole word.
fn whole_word(text: &str, p: usize, end: usize) -> bool {
    let before_ok = p == 0 || !char_at(text, prev_char(text, p)).is_some_and(is_keyword);
    let after_ok = !char_at(text, end).is_some_and(is_keyword);
    before_ok && after_ok
}

/// Finds the next (or previous) match of `pat` after `from`, wrapping round the
/// text. The pattern is plain text. It ignores case unless it has a capital.
pub fn find_text(text: &str, from: usize, pat: &str, fwd: bool, whole: bool) -> Option<usize> {
    if pat.is_empty() {
        return None;
    }
    let icase = !pat.chars().any(char::is_uppercase);
    let hit = |p: usize| -> bool {
        match match_at(text, p, pat, icase) {
            Some(end) => !whole || whole_word(text, p, end),
            None => false,
        }
    };
    if fwd {
        let after = text[from..].char_indices().skip(1).map(|(i, _)| from + i);
        let wrapped = text
            .char_indices()
            .map(|(i, _)| i)
            .take_while(|&i| i <= from);
        after.chain(wrapped).find(|&p| hit(p))
    } else {
        let before = text[..from].char_indices().rev().map(|(i, _)| i);
        let wrapped = text[from..].char_indices().rev().map(|(i, _)| from + i);
        before.chain(wrapped).find(|&p| hit(p))
    }
}

/// `n` searches in a row. `None` when one of them finds nothing.
fn repeat_search(
    text: &str,
    pos: usize,
    n: usize,
    pat: &str,
    fwd: bool,
    whole: bool,
) -> Option<usize> {
    let mut p = pos;
    for _ in 0..n {
        p = find_text(text, p, pat, fwd, whole)?;
    }
    Some(p)
}
