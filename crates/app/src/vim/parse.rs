//! Turns the keys typed so far into a command, or says that more keys are
//! needed. Pure: it reads only the keys, not the text or the engine state.

use super::motion::M;
use super::{Key, Mode};

/// What an operator does to its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Delete,
    Change,
    Yank,
    Indent,
    Dedent,
    Toggle,
    Upper,
    Lower,
    /// `r` in visual mode, or `r{char}` in normal mode.
    Replace(char),
    /// `J` in visual mode.
    Join,
    /// `p` or `P` in visual mode, replacing the selection.
    Put,
}

/// Where `i`, `a`, `I`, `A`, `o` and `O` leave the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    Cursor,
    After,
    FirstNonblank,
    LineEnd,
    /// `o`: a new line below.
    Below,
    /// `O`: a new line above.
    Above,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    HalfDown,
    HalfUp,
    PageDown,
    PageUp,
}

/// What an operator or a movement applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Motion(M),
    Object {
        inner: bool,
        ch: char,
    },
    /// The doubled operator, such as `dd`: the count's lines.
    Lines,
}

/// A command that is not an operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Insert(At),
    Tilde,
    Join {
        spaces: bool,
    },
    Put {
        after: bool,
    },
    Undo,
    Redo,
    Repeat,
    Visual(Mode),
    /// `o` and `O` in visual mode: swap the ends.
    Swap,
    Scroll(Scroll),
    Follow,
    Back,
    Forward,
    /// A command line, without the `:`. In visual mode it starts with `'<,'>`.
    Ex(String),
    /// Move one line on screen: `true` for down.
    Screen(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// An operator on a motion or object, or doubled.
    Op {
        op: Op,
        target: Target,
    },
    /// An operator on the selection in visual mode. `lines` forces whole lines.
    Visual {
        op: Op,
        lines: bool,
    },
    /// A movement, with no operator.
    Move(Target),
    Action(Act),
}

/// A complete command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cmd {
    pub reg: Option<char>,
    pub count: Option<usize>,
    pub what: What,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parse {
    /// Wait for more keys.
    Incomplete,
    /// Not a command: drop the keys.
    Invalid,
    /// A key this engine does not use: the editor gets it.
    Unhandled,
    Done(Cmd),
}

/// The largest count taken, so that a typo cannot make a loop run forever.
const MAX_COUNT: usize = 100_000;

/// The result of reading a motion or object from some keys.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Incomplete,
    Invalid,
    Got(Target, usize),
}

/// The lines of a command line: `:` or `/` text up to Enter.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Open,
    Done(String),
    Cancel,
}

/// Reads command line text. Backspace on an empty line cancels, as in Vim.
pub fn cmdline(keys: &[Key]) -> Line {
    let mut s = String::new();
    for k in keys {
        match k {
            Key::Char(c) => s.push(*c),
            Key::Backspace => {
                if s.pop().is_none() {
                    return Line::Cancel;
                }
            }
            Key::Enter => return Line::Done(s),
            Key::Escape => return Line::Cancel,
            _ => {}
        }
    }
    Line::Open
}

fn valid_register(c: char) -> bool {
    c.is_ascii_alphabetic() || "\"+*_".contains(c)
}

/// Multiplies two counts; a missing count counts as 1.
fn multiply(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some((a.unwrap_or(1) * b.unwrap_or(1)).min(MAX_COUNT)),
    }
}

/// Reads digits from `keys[i..]`. Returns the count and the next index. A `0`
/// right after no digits is not a count: it is the motion to the line start.
fn digits(keys: &[Key], mut i: usize) -> (Option<usize>, usize) {
    let mut count: Option<usize> = None;
    while let Some(Key::Char(d @ '0'..='9')) = keys.get(i) {
        if *d == '0' && count.is_none() {
            break;
        }
        let digit = *d as usize - '0' as usize;
        count = Some(
            count
                .unwrap_or(0)
                .saturating_mul(10)
                .saturating_add(digit)
                .min(MAX_COUNT),
        );
        i += 1;
    }
    (count, i)
}

/// Reads a motion or an object (when `obj`) that starts at `keys[i]`.
fn target(keys: &[Key], i: usize, obj: bool) -> Step {
    let Some(&key) = keys.get(i) else {
        return Step::Incomplete;
    };
    let motion = |m: M| Step::Got(Target::Motion(m), i + 1);
    match key {
        Key::Char(c @ ('i' | 'a')) if obj => match keys.get(i + 1) {
            None => Step::Incomplete,
            Some(Key::Char(o)) if "wW\"'`*_()b[]{}B<>p".contains(*o) => Step::Got(
                Target::Object {
                    inner: c == 'i',
                    ch: *o,
                },
                i + 2,
            ),
            Some(_) => Step::Invalid,
        },
        Key::Char('g') => match keys.get(i + 1) {
            None => Step::Incomplete,
            Some(Key::Char('g')) => Step::Got(Target::Motion(M::Top), i + 2),
            Some(Key::Char('e')) => Step::Got(Target::Motion(M::WordEndBack(false)), i + 2),
            Some(Key::Char('E')) => Step::Got(Target::Motion(M::WordEndBack(true)), i + 2),
            Some(_) => Step::Invalid,
        },
        Key::Char(c @ ('f' | 'F' | 't' | 'T')) => match keys.get(i + 1) {
            None => Step::Incomplete,
            Some(Key::Char(x)) => Step::Got(
                Target::Motion(M::Find {
                    c: *x,
                    fwd: c.is_lowercase(),
                    till: c == 't' || c == 'T',
                    repeat: false,
                }),
                i + 2,
            ),
            Some(_) => Step::Invalid,
        },
        Key::Char(c @ ('/' | '?')) => match cmdline(&keys[i + 1..]) {
            Line::Open => Step::Incomplete,
            Line::Cancel => Step::Invalid,
            Line::Done(s) if s.is_empty() => Step::Invalid,
            Line::Done(pat) => Step::Got(
                Target::Motion(M::Search {
                    pat,
                    fwd: c == '/',
                    whole: false,
                }),
                keys.len(),
            ),
        },
        Key::Char(c) => match c {
            'h' => motion(M::Left),
            'l' | ' ' => motion(M::Right),
            'j' => motion(M::Down),
            'k' => motion(M::Up),
            '0' => motion(M::Home),
            '^' => motion(M::FirstNonblank),
            '$' => motion(M::End),
            'w' => motion(M::WordNext(false)),
            'W' => motion(M::WordNext(true)),
            'b' => motion(M::WordBack(false)),
            'B' => motion(M::WordBack(true)),
            'e' => motion(M::WordEnd(false)),
            'E' => motion(M::WordEnd(true)),
            '{' => motion(M::ParaPrev),
            '}' => motion(M::ParaNext),
            'G' => motion(M::Bottom),
            '+' => motion(M::NextLine),
            '-' => motion(M::PrevLine),
            '%' => motion(M::Match),
            'n' => motion(M::SearchRepeat { reverse: false }),
            'N' => motion(M::SearchRepeat { reverse: true }),
            '*' => motion(M::Star { fwd: true }),
            '#' => motion(M::Star { fwd: false }),
            ';' => motion(M::RepeatFind { reverse: false }),
            ',' => motion(M::RepeatFind { reverse: true }),
            _ => Step::Invalid,
        },
        Key::Backspace | Key::Left => motion(M::Left),
        Key::Right => motion(M::Right),
        Key::Home => motion(M::Home),
        Key::End => motion(M::End),
        Key::Enter => motion(M::NextLine),
        _ => Step::Invalid,
    }
}

/// Reads an operator's target, with its own count, after the operator key.
fn operator(
    keys: &[Key],
    i: usize,
    op: Op,
    doubled: char,
    count: Option<usize>,
    reg: Option<char>,
) -> Parse {
    let (count2, j) = digits(keys, i);
    let Some(&key) = keys.get(j) else {
        return Parse::Incomplete;
    };
    let count = multiply(count, count2);
    if key == Key::Char(doubled) {
        return Parse::Done(Cmd {
            reg,
            count,
            what: What::Op {
                op,
                target: Target::Lines,
            },
        });
    }
    match target(keys, j, true) {
        Step::Incomplete => Parse::Incomplete,
        Step::Invalid => Parse::Invalid,
        Step::Got(target, _) => Parse::Done(Cmd {
            reg,
            count,
            what: What::Op { op, target },
        }),
    }
}

/// The operator for a key in normal mode: the doubled key, and the operator.
fn operator_key(c: char) -> Option<(Op, char)> {
    match c {
        'd' => Some((Op::Delete, 'd')),
        'c' => Some((Op::Change, 'c')),
        'y' => Some((Op::Yank, 'y')),
        '<' => Some((Op::Dedent, '<')),
        '>' => Some((Op::Indent, '>')),
        _ => None,
    }
}

/// Parses the keys typed so far. `visual` is true in visual and visual line
/// mode, where operators act on the selection at once.
pub fn parse(keys: &[Key], visual: bool) -> Parse {
    let mut i = 0;
    let mut reg = None;
    if keys.first() == Some(&Key::Char('"')) {
        match keys.get(1) {
            None => return Parse::Incomplete,
            Some(Key::Char(c)) if valid_register(*c) => {
                reg = Some(*c);
                i = 2;
            }
            Some(_) => return Parse::Invalid,
        }
    }
    let (count, i) = digits(keys, i);
    let Some(&key) = keys.get(i) else {
        return Parse::Incomplete;
    };
    let done = |what: What| Parse::Done(Cmd { reg, count, what });
    let act = |a: Act| done(What::Action(a));
    match key {
        Key::Ctrl(c) => match c {
            'd' => act(Act::Scroll(Scroll::HalfDown)),
            'u' => act(Act::Scroll(Scroll::HalfUp)),
            'f' => act(Act::Scroll(Scroll::PageDown)),
            'b' => act(Act::Scroll(Scroll::PageUp)),
            'r' if !visual => act(Act::Redo),
            ']' => act(Act::Follow),
            'o' => act(Act::Back),
            'i' => act(Act::Forward),
            _ => Parse::Unhandled,
        },
        Key::Tab => act(Act::Forward),
        Key::Up => act(Act::Screen(false)),
        Key::Down => act(Act::Screen(true)),
        Key::Char(c) => parse_char(keys, i, c, visual, count, reg),
        _ => match target(keys, i, visual) {
            Step::Incomplete => Parse::Incomplete,
            Step::Invalid => Parse::Invalid,
            Step::Got(t, _) => done(What::Move(t)),
        },
    }
}

/// Parses a command that starts with a character.
fn parse_char(
    keys: &[Key],
    i: usize,
    c: char,
    visual: bool,
    count: Option<usize>,
    reg: Option<char>,
) -> Parse {
    let done = |what: What| Parse::Done(Cmd { reg, count, what });
    let act = |a: Act| done(What::Action(a));
    let op = |op: Op, target: Target| done(What::Op { op, target });
    if c == ':' {
        // In visual mode the command line starts with the selected lines.
        let prefix = if visual { "'<,'>" } else { "" };
        return match cmdline(&keys[i + 1..]) {
            Line::Open => Parse::Incomplete,
            Line::Cancel => Parse::Invalid,
            Line::Done(s) => act(Act::Ex(format!("{prefix}{s}"))),
        };
    }
    if visual {
        let vop = |o: Op, lines: bool| done(What::Visual { op: o, lines });
        match c {
            'd' | 'x' => return vop(Op::Delete, false),
            'X' | 'D' => return vop(Op::Delete, true),
            'y' => return vop(Op::Yank, false),
            'Y' => return vop(Op::Yank, true),
            'c' | 's' => return vop(Op::Change, false),
            'C' | 'S' | 'R' => return vop(Op::Change, true),
            '<' => return vop(Op::Dedent, true),
            '>' => return vop(Op::Indent, true),
            '~' => return vop(Op::Toggle, false),
            'u' => return vop(Op::Lower, false),
            'U' => return vop(Op::Upper, false),
            'J' => return vop(Op::Join, true),
            'p' | 'P' => return vop(Op::Put, false),
            'o' | 'O' => return act(Act::Swap),
            'v' => return act(Act::Visual(Mode::Visual)),
            'V' => return act(Act::Visual(Mode::VisualLine)),
            'r' => {
                return match keys.get(i + 1) {
                    None => Parse::Incomplete,
                    Some(Key::Char(x)) => vop(Op::Replace(*x), false),
                    Some(_) => Parse::Invalid,
                };
            }
            _ => {}
        }
    } else {
        match c {
            'x' => return op(Op::Delete, Target::Motion(M::Right)),
            'X' => return op(Op::Delete, Target::Motion(M::Left)),
            'D' => return op(Op::Delete, Target::Motion(M::End)),
            'C' => return op(Op::Change, Target::Motion(M::End)),
            's' => return op(Op::Change, Target::Motion(M::Right)),
            'S' => return op(Op::Change, Target::Lines),
            'Y' => return op(Op::Yank, Target::Lines),
            'J' => return act(Act::Join { spaces: true }),
            'p' | 'P' => return act(Act::Put { after: c == 'p' }),
            'i' => return act(Act::Insert(At::Cursor)),
            'a' => return act(Act::Insert(At::After)),
            'I' => return act(Act::Insert(At::FirstNonblank)),
            'A' => return act(Act::Insert(At::LineEnd)),
            'o' => return act(Act::Insert(At::Below)),
            'O' => return act(Act::Insert(At::Above)),
            'v' => return act(Act::Visual(Mode::Visual)),
            'V' => return act(Act::Visual(Mode::VisualLine)),
            'u' => return act(Act::Undo),
            '.' => return act(Act::Repeat),
            '~' => return act(Act::Tilde),
            'r' => {
                return match keys.get(i + 1) {
                    None => Parse::Incomplete,
                    Some(Key::Char(x)) => op(Op::Replace(*x), Target::Motion(M::Right)),
                    Some(_) => Parse::Invalid,
                };
            }
            _ => {}
        }
    }
    if let Some((o, doubled)) = operator_key(c) {
        return operator(keys, i + 1, o, doubled, count, reg);
    }
    if c == 'g' {
        return parse_g(keys, i, visual, count, reg);
    }
    match target(keys, i, visual) {
        Step::Incomplete => Parse::Incomplete,
        Step::Invalid => Parse::Invalid,
        Step::Got(t, _) => done(What::Move(t)),
    }
}

/// Parses the `g` commands: `gJ`, `gd`, `gj`, `gu{motion}` and friends.
fn parse_g(keys: &[Key], i: usize, visual: bool, count: Option<usize>, reg: Option<char>) -> Parse {
    let done = |what: What| Parse::Done(Cmd { reg, count, what });
    let Some(&next) = keys.get(i + 1) else {
        return Parse::Incomplete;
    };
    let case = match next {
        Key::Char('u') => Some((Op::Lower, 'u')),
        Key::Char('U') => Some((Op::Upper, 'U')),
        Key::Char('~') => Some((Op::Toggle, '~')),
        _ => None,
    };
    if let Some((op, doubled)) = case {
        if visual {
            return done(What::Visual { op, lines: false });
        }
        return operator(keys, i + 2, op, doubled, count, reg);
    }
    match next {
        Key::Char('J') if visual => done(What::Visual {
            op: Op::Join,
            lines: true,
        }),
        Key::Char('J') => done(What::Action(Act::Join { spaces: false })),
        Key::Char('d') => done(What::Action(Act::Follow)),
        Key::Char('j') => done(What::Action(Act::Screen(true))),
        Key::Char('k') => done(What::Action(Act::Screen(false))),
        _ => match target(keys, i, visual) {
            Step::Incomplete => Parse::Incomplete,
            Step::Invalid => Parse::Invalid,
            Step::Got(t, _) => done(What::Move(t)),
        },
    }
}
