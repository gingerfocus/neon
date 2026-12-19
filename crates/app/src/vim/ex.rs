//! The `:` command line: quit and save, a line number, and `:s` with plain text.

use std::ops::Range;

use super::motion::match_at;
use super::text::*;
use super::{Command, View, Vim};

/// Splits `pat/repl/flags` (the text after `s/`). `\/` is a slash in the text.
/// Returns `None` when there is no pattern.
fn parse_sub(body: &str) -> Option<(String, String, String)> {
    let mut parts: Vec<String> = vec![String::new()];
    let mut it = body.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            let next = it.next();
            let last = parts.last_mut()?;
            match next {
                Some('/') => last.push('/'),
                Some(n) => {
                    last.push('\\');
                    last.push(n);
                }
                None => last.push('\\'),
            }
        } else if c == '/' && parts.len() < 3 {
            parts.push(String::new());
        } else {
            parts.last_mut()?.push(c);
        }
    }
    let pat = parts.first()?.clone();
    if pat.is_empty() {
        return None;
    }
    let repl = parts.get(1).cloned().unwrap_or_default();
    let flags = parts.get(2).cloned().unwrap_or_default();
    Some((pat, repl, flags))
}

/// Replaces `pat` in one line with `repl`. Returns the new line and how many
/// replacements were made.
fn replace_plain(line: &str, pat: &str, repl: &str, global: bool, icase: bool) -> (String, usize) {
    let mut out = String::with_capacity(line.len());
    let mut count = 0;
    let mut i = 0;
    while i < line.len() {
        if let Some(end) = match_at(line, i, pat, icase) {
            out.push_str(repl);
            count += 1;
            i = end;
            if !global {
                break;
            }
        } else {
            let c = line[i..].chars().next().unwrap_or_default();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out.push_str(&line[i..]);
    (out, count)
}

impl Vim {
    /// Runs one command line, typed after `:`.
    pub(super) fn ex(&mut self, view: &View, line: &str) {
        let text = view.text;
        let s = line.trim();
        let (range, rest) = self.ex_span(text, s);
        let rest = rest.trim();
        if rest.is_empty() {
            return;
        }
        if rest.chars().all(|c| c.is_ascii_digit()) {
            let n = rest.parse::<usize>().unwrap_or(1).max(1);
            let ls = nth_line_start(text, n - 1);
            self.cursor = first_nonblank(text, ls);
            self.want = None;
            return;
        }
        if rest == "$" {
            let ls = last_line_start(text);
            self.cursor = first_nonblank(text, ls);
            self.want = None;
            return;
        }
        match rest {
            "w" | "w!" => self.command = Some((Command::Save, 1)),
            "q" | "q!" | "x" | "x!" | "wq" | "wq!" | "qa" | "qa!" | "xa" | "wqa" | "wqa!" => {
                self.command = Some((Command::Quit, 1));
            }
            "noh" | "nohlsearch" => {}
            _ => match rest.strip_prefix("s/") {
                Some(body) => self.substitute(view, range, body),
                None => self.msg = Some(format!("Not a command: {rest}")),
            },
        }
    }

    /// The lines a command line names, and the text after them.
    fn ex_span<'a>(&self, text: &str, s: &'a str) -> (Option<Range<usize>>, &'a str) {
        if let Some(rest) = s.strip_prefix("'<,'>") {
            let r = self.ex_range.clone().unwrap_or_else(|| {
                let ls = line_start(text, self.cursor);
                ls..line_end_full(text, self.cursor)
            });
            return (Some(r), rest);
        }
        if let Some(rest) = s.strip_prefix('%') {
            return (Some(0..text.len()), rest);
        }
        let digits = |t: &str| t.len() - t.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let first = digits(s);
        if first > 0 && s[first..].starts_with(',') {
            let after = &s[first + 1..];
            let second = digits(after);
            if second > 0 {
                let a = s[..first].parse::<usize>().unwrap_or(1).max(1);
                let b = after[..second].parse::<usize>().unwrap_or(1).max(1);
                let start = nth_line_start(text, a - 1);
                let end = line_end_full(text, nth_line_start(text, b - 1));
                return (Some(start..end), &after[second..]);
            }
        }
        (None, s)
    }

    /// `:s/pat/repl/flags` over `range`, or the current line. Plain text; the
    /// `i` flag ignores case and `g` replaces every match in a line.
    fn substitute(&mut self, view: &View, range: Option<Range<usize>>, body: &str) {
        let text = view.text;
        let Some((pat, repl, flags)) = parse_sub(body) else {
            self.msg = Some(format!("Not a command: s/{body}"));
            return;
        };
        let range = range.unwrap_or_else(|| {
            let ls = line_start(text, self.cursor);
            ls..line_end_full(text, self.cursor)
        });
        let global = flags.contains('g');
        let icase = flags.contains('i');
        let mut out = String::with_capacity(range.len());
        let mut cursor_off = None;
        for piece in text[range.clone()].split_inclusive('\n') {
            let content = piece.strip_suffix('\n').unwrap_or(piece);
            let nl = &piece[content.len()..];
            let (new, n) = replace_plain(content, &pat, &repl, global, icase);
            if n > 0 {
                cursor_off = Some(out.len());
            }
            out.push_str(&new);
            out.push_str(nl);
        }
        let Some(off) = cursor_off else {
            self.msg = Some(format!("Pattern not found: {pat}"));
            return;
        };
        self.cursor = range.start + off;
        self.want = None;
        self.set_edit(range, out);
    }
}
