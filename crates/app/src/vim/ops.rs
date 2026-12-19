//! Applies operators and puts to spans of text: delete, yank, change, case,
//! indent, replace, join and put. Each makes at most one edit.

use std::ops::Range;

use super::motion::Kind;
use super::parse::{Cmd, Op};
use super::text::*;
use super::{Command, Edit, Reg, View, Vim, last_char_len};

/// A piece of text an operator takes. Whole lines when `linewise`: then `start`
/// is a line start and `end` is after the last newline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub start: usize,
    pub end: usize,
    pub linewise: bool,
}

/// The span between two positions, read as Vim reads a motion of `kind`.
pub(super) fn span_between(text: &str, a: usize, b: usize, kind: Kind) -> Span {
    let (lo, hi) = (a.min(b), a.max(b));
    match kind {
        Kind::Linewise => Span {
            start: line_start(text, lo),
            end: line_end_full(text, hi),
            linewise: true,
        },
        Kind::Inclusive => Span {
            start: lo,
            end: next_char(text, hi),
            linewise: false,
        },
        Kind::Exclusive => Span {
            start: lo,
            end: hi,
            linewise: false,
        },
    }
}

/// How an operator was asked: the register, the count, whether it works on a
/// visual selection, and the command, for `.` when it starts an insert.
pub(super) struct How {
    pub reg: Option<char>,
    pub count: usize,
    pub visual: bool,
    pub cmd: Option<Cmd>,
}

/// Ends `s` with a newline, unless it has one.
fn with_nl(mut s: String) -> String {
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// Toggles the case of one character. Some characters grow when changed.
fn toggle_case(c: char) -> Vec<char> {
    if c.is_uppercase() {
        c.to_lowercase().collect()
    } else {
        c.to_uppercase().collect()
    }
}

/// The range an `d` takes out, and where the cursor goes after it. A deleted
/// last line also takes the newline before it.
fn delete_bounds(text: &str, span: Span) -> (usize, usize, usize) {
    if !span.linewise {
        return (span.start, span.end, span.start);
    }
    let len = text.len();
    if span.end == len && span.start > 0 {
        let mut st = span.start - 1;
        if st > 0 && text.as_bytes()[st - 1] == b'\r' {
            st -= 1;
        }
        // The cursor goes to the first non-blank of the line that is now last.
        return (st, len, first_nonblank(text, line_start(text, st)));
    }
    if span.end >= len {
        return (span.start, span.end, span.start);
    }
    let fnb = first_nonblank(text, span.end);
    (span.start, span.end, span.start + (fnb - span.end))
}

impl Vim {
    /// Applies `op` to `span`, as one edit where the text changes.
    pub(super) fn apply(&mut self, view: &View, op: Op, span: Span, how: How) {
        let text = view.text;
        let How {
            reg,
            count,
            visual,
            cmd,
        } = how;
        self.want = None;
        match op {
            Op::Yank => {
                let body = text[span.start..span.end].to_string();
                let body = if span.linewise { with_nl(body) } else { body };
                self.store(
                    reg,
                    Reg {
                        text: body,
                        linewise: span.linewise,
                    },
                );
                if visual || !span.linewise {
                    self.cursor = span.start;
                }
            }
            Op::Delete => {
                let body = text[span.start..span.end].to_string();
                let body = if span.linewise { with_nl(body) } else { body };
                self.store(
                    reg,
                    Reg {
                        text: body,
                        linewise: span.linewise,
                    },
                );
                let (start, end, cursor) = delete_bounds(text, span);
                self.set_edit(start..end, String::new());
                self.cursor = cursor;
            }
            Op::Change => {
                let region: Range<usize> = if span.linewise {
                    let last = line_start(text, span.end.saturating_sub(1).max(span.start));
                    span.start..line_end(text, last).max(span.start)
                } else {
                    span.start..span.end
                };
                let body = text[span.start..span.end].to_string();
                let body = if span.linewise { with_nl(body) } else { body };
                self.store(
                    reg,
                    Reg {
                        text: body,
                        linewise: span.linewise,
                    },
                );
                let entry = (!region.is_empty()).then(|| Edit {
                    range: region.clone(),
                    text: String::new(),
                });
                self.enter_insert(view, entry, region.start, 1, None, cmd);
            }
            Op::Indent | Op::Dedent => {
                let levels = if visual { count } else { 1 };
                self.shift(view, span, op == Op::Indent, levels);
            }
            Op::Toggle | Op::Upper | Op::Lower => {
                self.case(view, span, op);
            }
            Op::Replace(x) => self.replace(view, span, x, visual, count),
            Op::Join | Op::Put => {}
        }
    }

    /// Stores text in the register the user named, and the unnamed one. `"+` and
    /// `"*` also copy to the system clipboard.
    fn store(&mut self, reg: Option<char>, r: Reg) {
        match reg {
            Some('_') => {}
            Some('+' | '*') => {
                self.command = Some((Command::Copy(r.text.clone()), 1));
                self.unnamed = r;
            }
            Some(c) if c.is_ascii_uppercase() => {
                let slot = self.named.entry(c.to_ascii_lowercase()).or_default();
                slot.text.push_str(&r.text);
                slot.linewise |= r.linewise;
                self.unnamed = slot.clone();
            }
            Some(c) if c.is_ascii_lowercase() => {
                self.named.insert(c, r.clone());
                self.unnamed = r;
            }
            _ => self.unnamed = r,
        }
    }

    /// Changes the case of `span` and leaves the cursor at its start. Returns the
    /// byte length of the new text.
    pub(super) fn case(&mut self, view: &View, span: Span, op: Op) -> usize {
        let old = &view.text[span.start..span.end];
        let new: String = match op {
            Op::Upper => old.to_uppercase(),
            Op::Lower => old.to_lowercase(),
            _ => old.chars().flat_map(toggle_case).collect(),
        };
        let len = new.len();
        if new != old {
            self.set_edit(span.start..span.end, new);
        }
        self.cursor = span.start;
        len
    }

    /// `>` and `<`: indents or outdents whole lines, `levels` times.
    fn shift(&mut self, view: &View, span: Span, indent: bool, levels: usize) {
        let mut out = String::new();
        for line in view.text[span.start..span.end].split_inclusive('\n') {
            if indent {
                if line.trim().is_empty() {
                    out.push_str(line);
                } else {
                    out.push_str(&"  ".repeat(levels));
                    out.push_str(line);
                }
            } else {
                let mut cols = 2 * levels;
                let mut cut = 0;
                for c in line.chars() {
                    if cols == 0 {
                        break;
                    }
                    if c == ' ' {
                        cut += 1;
                        cols -= 1;
                    } else if c == '\t' {
                        cut += 1;
                        break;
                    } else {
                        break;
                    }
                }
                out.push_str(&line[cut..]);
            }
        }
        let cursor = span.start + first_nonblank(&out, 0);
        self.set_edit(span.start..span.end, out);
        self.cursor = cursor;
    }

    /// `r{char}` and visual `r`: each character of `span` becomes `x`. Line
    /// breaks stay. A normal `r` needs `count` characters.
    pub(super) fn replace(&mut self, view: &View, span: Span, x: char, visual: bool, count: usize) {
        let old = &view.text[span.start..span.end];
        if !visual && old.chars().count() < count {
            return;
        }
        let out: String = old
            .chars()
            .map(|c| if c == '\n' || c == '\r' { c } else { x })
            .collect();
        if out.is_empty() {
            return;
        }
        self.cursor = if visual {
            span.start
        } else {
            span.start + out.len() - x.len_utf8()
        };
        self.set_edit(span.start..span.end, out);
    }

    /// Joins `joins + 1` lines from the one at `start_ls`. A space goes between
    /// them, except before a `)`, after a space, or next to an empty line.
    pub(super) fn join(&mut self, view: &View, start_ls: usize, joins: usize, spaces: bool) {
        let text = view.text;
        let mut acc = String::from(&text[start_ls..line_end(text, start_ls)]);
        let mut cursor_off = acc.len();
        let mut next = line_end_full(text, start_ls);
        let mut joined = false;
        for _ in 0..joins {
            if next >= text.len() {
                break;
            }
            let body = text[next..line_end(text, next)].trim_start_matches([' ', '\t']);
            cursor_off = acc.len();
            if spaces
                && !body.is_empty()
                && !acc.is_empty()
                && !acc.ends_with([' ', '\t'])
                && !body.starts_with(')')
            {
                acc.push(' ');
            }
            acc.push_str(body);
            next = line_end_full(text, next);
            joined = true;
        }
        if !joined {
            return;
        }
        let trailing = if text[..next].ends_with("\r\n") {
            "\r\n"
        } else if text[..next].ends_with('\n') {
            "\n"
        } else {
            ""
        };
        acc.push_str(trailing);
        self.set_edit(start_ls..next, acc);
        self.cursor = start_ls + cursor_off;
    }

    /// `p` and `P`: puts `reg` `n` times, after or before the cursor.
    pub(super) fn put(&mut self, view: &View, reg: Reg, after: bool, n: usize) {
        let text = view.text;
        let c = self.cursor;
        if reg.linewise {
            let block = reg.text.repeat(n);
            let (pos, insert, first) = if after {
                let full = line_end_full(text, c);
                if full == text.len() && !text.ends_with('\n') {
                    let lines = &block[..block.len() - 1];
                    (text.len(), format!("\n{lines}"), text.len() + 1)
                } else {
                    (full, block, full)
                }
            } else {
                let ls = line_start(text, c);
                (ls, block, ls)
            };
            let lead = reg
                .text
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .map(char::len_utf8)
                .sum::<usize>();
            self.set_edit(pos..pos, insert);
            self.cursor = first + lead;
        } else {
            let t = reg.text.repeat(n);
            let pos = if after && c < line_end(text, c) {
                next_char(text, c)
            } else {
                c
            };
            self.cursor = pos + t.len() - last_char_len(&t);
            self.set_edit(pos..pos, t);
        }
        self.want = None;
    }

    /// Visual `p`: replaces the selection with the register. The text taken
    /// goes to the unnamed register.
    pub(super) fn put_over(&mut self, view: &View, reg: Option<char>, span: Span) {
        let text = view.text;
        let Some(r) = self.read_reg(view, reg) else {
            return;
        };
        let removed = text[span.start..span.end].to_string();
        let removed = if span.linewise {
            with_nl(removed)
        } else {
            removed
        };
        self.unnamed = Reg {
            text: removed,
            linewise: span.linewise,
        };
        let insert = match (span.linewise, r.linewise) {
            (true, false) => with_nl(r.text.clone()),
            (false, true) => format!("\n{}\n", r.text.trim_end_matches('\n')),
            _ => r.text.clone(),
        };
        self.cursor = span.start;
        self.set_edit(span.start..span.end, insert);
    }

    /// Sets the one edit of this key. An empty change makes no edit.
    pub(super) fn set_edit(&mut self, range: Range<usize>, text: String) {
        if range.is_empty() && text.is_empty() {
            return;
        }
        self.edit = Some(Edit { range, text });
    }
}
