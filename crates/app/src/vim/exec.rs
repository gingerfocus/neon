//! Runs a parsed command: motions, operators, actions and visual mode.

use super::motion::{self, Kind, M, Motion};
use super::object;
use super::ops::{How, Span, span_between};
use super::parse::{Act, At, Cmd, Op, Scroll, Target, What};
use super::text::*;
use super::{Command, Edit, Mode, View, Vim};

impl Vim {
    /// Runs a command the user typed, and remembers it for `.` if it changes text.
    pub(super) fn exec(&mut self, view: &View, cmd: Cmd) {
        self.run(view, cmd, true);
    }

    fn run(&mut self, view: &View, cmd: Cmd, record: bool) {
        if record && is_repeatable(&cmd) {
            self.change = Some((cmd.clone(), None));
        }
        match &cmd.what {
            What::Action(act) => self.action(view, act, &cmd),
            What::Move(target) => self.move_to(view, target, cmd.count),
            What::Op { op, target } => self.operator(view, &cmd, *op, target),
            What::Visual { op, lines } => self.visual_op(view, &cmd, *op, *lines),
        }
    }

    /// Moves the cursor, or in visual mode selects a text object.
    fn move_to(&mut self, view: &View, target: &Target, count: Option<usize>) {
        let text = view.text;
        match target {
            Target::Motion(m) => {
                if let Some(mo) = self.run_motion(text, m, count) {
                    self.cursor = mo.pos;
                    self.want = mo.want;
                }
            }
            Target::Object { inner, ch } => {
                let Some(r) = object::object(text, self.cursor, *inner, *ch, count.unwrap_or(1))
                else {
                    return;
                };
                if r.end <= r.start {
                    return;
                }
                self.anchor = r.start;
                self.cursor = prev_char(text, r.end);
                if r.linewise {
                    self.mode = Mode::VisualLine;
                }
            }
            Target::Lines => {}
        }
    }

    /// Runs a motion from the cursor. Resolves `n`, `;` and `*` first. Sets the
    /// message when a search fails.
    fn run_motion(&mut self, text: &str, m: &M, count: Option<usize>) -> Option<Motion> {
        let (m, from) = self.resolve(text, m)?;
        let mo = motion::run(text, from, &m, count, self.want);
        if let (None, M::Search { pat, .. }) = (&mo, &m) {
            self.msg = Some(format!("Not found: {pat}"));
        }
        mo
    }

    /// Turns the motions that depend on earlier input into plain ones, and
    /// remembers the new `f`, `t` and search. Returns the position to start from.
    fn resolve(&mut self, text: &str, m: &M) -> Option<(M, usize)> {
        let cur = self.cursor;
        Some(match m {
            M::Find { c, fwd, till, .. } => {
                self.find = Some((*c, *fwd, *till));
                (m.clone(), cur)
            }
            M::RepeatFind { reverse } => {
                let (c, fwd, till) = self.find?;
                (
                    M::Find {
                        c,
                        fwd: fwd != *reverse,
                        till,
                        repeat: true,
                    },
                    cur,
                )
            }
            M::SearchRepeat { reverse } => {
                let (pat, fwd, whole) = self.search.clone()?;
                (
                    M::Search {
                        pat,
                        fwd: fwd != *reverse,
                        whole,
                    },
                    cur,
                )
            }
            M::Star { fwd } => {
                let (word, start) = word_under(text, cur)?;
                self.search = Some((word.clone(), *fwd, true));
                (
                    M::Search {
                        pat: word,
                        fwd: *fwd,
                        whole: true,
                    },
                    start,
                )
            }
            M::Search { pat, fwd, whole } => {
                self.search = Some((pat.clone(), *fwd, *whole));
                (m.clone(), cur)
            }
            _ => (m.clone(), cur),
        })
    }

    /// An operator on a motion, object or the doubled key.
    fn operator(&mut self, view: &View, cmd: &Cmd, op: Op, target: &Target) {
        let text = view.text;
        let n = cmd.count.unwrap_or(1);
        let cur = self.cursor;
        let span = match target {
            Target::Lines => {
                let ls = line_start(text, cur);
                let mut last = ls;
                for _ in 1..n {
                    match next_line_start(text, last) {
                        Some(q) => last = q,
                        None => break,
                    }
                }
                span_between(text, ls, last, Kind::Linewise)
            }
            Target::Object { inner, ch } => {
                let Some(r) = object::object(text, cur, *inner, *ch, n) else {
                    return;
                };
                if r.linewise {
                    Span {
                        start: r.start,
                        end: r.end,
                        linewise: true,
                    }
                } else {
                    span_between(text, r.start, r.end, Kind::Exclusive)
                }
            }
            Target::Motion(m) => {
                let Some(s) = self.motion_span(view, cmd, op, m) else {
                    return;
                };
                s
            }
        };
        let how = How {
            reg: cmd.reg,
            count: n,
            visual: false,
            cmd: matches!(op, Op::Change).then(|| cmd.clone()),
        };
        self.apply(view, op, span, how);
    }

    /// The text a motion covers, with Vim's rules for exclusive motions and `w`.
    fn motion_span(&mut self, view: &View, cmd: &Cmd, op: Op, m: &M) -> Option<Span> {
        let text = view.text;
        let cur = self.cursor;
        let (m2, from) = self.resolve(text, m)?;
        let Some(mut mo_) = motion::run(text, from, &m2, cmd.count, self.want) else {
            if let M::Search { pat, .. } = &m2 {
                self.msg = Some(format!("Not found: {pat}"));
            }
            return None;
        };
        if let M::WordNext(big) = m2 {
            if op == Op::Change
                && class_at(text, cur, big) != Class::Blank
                && class_at(text, cur, big) != Class::Newline
            {
                // `cw` works like `ce`, and on the last letter of a word it changes that letter only.
                let at_end = class_at(text, next_char(text, cur), big) != class_at(text, cur, big)
                    || char_at(text, next_char(text, cur)).is_none_or(char::is_whitespace);
                if at_end && cmd.count.unwrap_or(1) == 1 {
                    mo_ = Motion {
                        pos: cur,
                        kind: Kind::Inclusive,
                        want: None,
                    };
                } else {
                    let e = motion::run(text, cur, &M::WordEnd(big), cmd.count, None)?;
                    mo_ = Motion {
                        pos: e.pos,
                        kind: Kind::Inclusive,
                        want: None,
                    };
                }
            } else if mo_.pos > cur
                && line_start(text, mo_.pos) != line_start(text, cur)
                && mo_.pos <= first_nonblank(text, mo_.pos)
            {
                // A word motion that ends at the start of a later line stops at the end of the line before.
                let le = line_end(text, line_start(text, prev_char(text, mo_.pos)));
                mo_ = Motion {
                    pos: le,
                    kind: Kind::Exclusive,
                    want: None,
                };
            }
        }
        let (a, b) = (cur.min(mo_.pos), cur.max(mo_.pos));
        if mo_.kind == Kind::Exclusive && b > a && b == line_start(text, b) {
            // An exclusive motion that ends at column 0 stops at the end of the line before.
            if a <= first_nonblank(text, a) {
                return Some(span_between(text, a, prev_char(text, b), Kind::Linewise));
            }
            let le = line_end(text, line_start(text, prev_char(text, b)));
            return Some(span_between(text, a, le, Kind::Exclusive));
        }
        Some(span_between(text, cur, mo_.pos, mo_.kind))
    }

    /// An operator on the selection in visual mode.
    fn visual_op(&mut self, view: &View, cmd: &Cmd, op: Op, lines: bool) {
        let text = view.text;
        let (lo, hi) = (self.anchor.min(self.cursor), self.anchor.max(self.cursor));
        let linewise = lines || self.mode == Mode::VisualLine;
        let span = span_between(
            text,
            lo,
            hi,
            if linewise {
                Kind::Linewise
            } else {
                Kind::Inclusive
            },
        );
        self.mode = Mode::Normal;
        let count = cmd.count.unwrap_or(1);
        match op {
            Op::Join => self.join(view, span.start, span_lines(text, &span).max(2) - 1, true),
            Op::Put => self.put_over(view, cmd.reg, span),
            Op::Replace(x) => self.replace(view, span, x, true, count),
            _ => {
                let how = How {
                    reg: cmd.reg,
                    count,
                    visual: true,
                    cmd: None,
                };
                self.apply(view, op, span, how);
            }
        }
    }

    /// Acts on a command that is not an operator.
    fn action(&mut self, view: &View, act: &Act, cmd: &Cmd) {
        let text = view.text;
        let n = cmd.count.unwrap_or(1);
        match act {
            Act::Insert(at) => self.insert_at(view, *at, cmd),
            Act::Tilde => {
                let end = (0..n).fold(self.cursor, |p, _| {
                    if p < line_end(text, p) {
                        next_char(text, p)
                    } else {
                        p
                    }
                });
                let span = span_between(text, self.cursor, end, Kind::Exclusive);
                if span.end > span.start {
                    let len = self.case(view, span, Op::Toggle);
                    self.cursor = span.start + len;
                    self.want = None;
                }
            }
            Act::Join { spaces } => {
                let joins = n.max(2) - 1;
                let ls = line_start(text, self.cursor);
                self.join(view, ls, joins, *spaces);
            }
            Act::Put { after } => {
                if let Some(reg) = self.read_reg(view, cmd.reg) {
                    self.put(view, reg, *after, n);
                }
            }
            Act::Undo => self.command = Some((Command::Undo, n)),
            Act::Redo => self.command = Some((Command::Redo, n)),
            Act::Repeat => self.repeat_last(view, cmd.count),
            Act::Visual(mode) => {
                if self.mode == *mode {
                    self.mode = Mode::Normal;
                } else {
                    if self.mode == Mode::Normal {
                        self.anchor = self.cursor;
                    }
                    self.mode = *mode;
                }
            }
            Act::Swap => std::mem::swap(&mut self.anchor, &mut self.cursor),
            Act::Scroll(s) => self.scroll(view, *s, n),
            Act::Follow => self.command = Some((Command::Follow, 1)),
            Act::Back => self.command = Some((Command::Back, 1)),
            Act::Forward => self.command = Some((Command::Forward, 1)),
            Act::Ex(line) => {
                if self.mode != Mode::Normal {
                    let (lo, hi) = (self.anchor.min(self.cursor), self.anchor.max(self.cursor));
                    let ls = line_start(text, lo);
                    self.ex_range = Some(ls..line_end_full(text, hi));
                }
                self.mode = Mode::Normal;
                self.ex(view, line);
            }
            Act::Screen(down) => {
                let c = if *down {
                    Command::ScreenDown
                } else {
                    Command::ScreenUp
                };
                self.command = Some((c, n));
            }
        }
    }

    /// `i`, `a`, `I`, `A`, `o` and `O`.
    fn insert_at(&mut self, view: &View, at: At, cmd: &Cmd) {
        let text = view.text;
        let c = self.cursor;
        let le = line_end(text, c);
        let n = cmd.count.unwrap_or(1);
        let record = Some(cmd.clone());
        match at {
            At::Cursor => self.enter_insert(view, None, c, n, None, record),
            At::After => {
                let p = if c < le { next_char(text, c) } else { c };
                self.enter_insert(view, None, p, n, None, record);
            }
            At::FirstNonblank => {
                let p = first_nonblank(text, c);
                self.enter_insert(view, None, p, n, None, record);
            }
            At::LineEnd => self.enter_insert(view, None, le, n, None, record),
            At::Below | At::Above => {
                let full = line_end_full(text, c);
                let has_nl = full > le && text.as_bytes()[full - 1] == b'\n';
                let eol = if text[le..full].starts_with("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                };
                let (pos, at_pos) = if at == At::Above {
                    let ls = line_start(text, c);
                    (ls, ls)
                } else if has_nl {
                    (full, full)
                } else {
                    (text.len(), text.len() + eol.len())
                };
                let entry = Edit {
                    range: pos..pos,
                    text: eol.to_string(),
                };
                self.enter_insert(view, Some(entry), at_pos, n, Some(eol.to_string()), record);
            }
        }
    }

    /// `.`: runs the last change again, with a new count if one is given.
    fn repeat_last(&mut self, view: &View, count: Option<usize>) {
        let Some((mut cmd, typed)) = self.change.clone() else {
            return;
        };
        if count.is_some() {
            cmd.count = count;
        }
        self.replay = typed;
        self.run(view, cmd, false);
        self.replay = None;
    }

    /// Scrolls by half a page or a page, moving the cursor the same number of lines.
    fn scroll(&mut self, view: &View, s: Scroll, n: usize) {
        let page = view.page.max(1);
        let per = match s {
            Scroll::HalfDown | Scroll::HalfUp => (page / 2).max(1),
            Scroll::PageDown | Scroll::PageUp => page.saturating_sub(2).max(1),
        };
        let down = matches!(s, Scroll::HalfDown | Scroll::PageDown);
        let m = if down { M::Down } else { M::Up };
        if let Some(mo) = motion::run(view.text, self.cursor, &m, Some(per * n), self.want) {
            self.cursor = mo.pos;
            self.want = mo.want;
        }
    }
}

/// Whether `.` should repeat a command: an operator that changes text, or a put.
fn is_repeatable(cmd: &Cmd) -> bool {
    match &cmd.what {
        What::Op { op, .. } => !matches!(op, Op::Yank),
        What::Action(Act::Tilde | Act::Join { .. } | Act::Put { .. }) => true,
        _ => false,
    }
}

/// The number of lines a span covers.
pub(super) fn span_lines(text: &str, span: &Span) -> usize {
    text[span.start..span.end].matches('\n').count().max(1)
}

/// The keyword under the cursor, or the first one after it on the line, with
/// the offset where it starts.
fn word_under(text: &str, cur: usize) -> Option<(String, usize)> {
    let ls = line_start(text, cur);
    let le = line_end(text, ls);
    let mut p = cur;
    if !char_at(text, p).is_some_and(is_keyword) {
        let rel = text
            .get(p..le)?
            .char_indices()
            .find(|(_, c)| is_keyword(*c))?
            .0;
        p += rel;
    }
    let mut start = p;
    while start > ls {
        let before = prev_char(text, start);
        if !char_at(text, before).is_some_and(is_keyword) {
            break;
        }
        start = before;
    }
    let mut end = p;
    while end < le && char_at(text, end).is_some_and(is_keyword) {
        end = next_char(text, end);
    }
    Some((text[start..end].to_string(), start))
}
