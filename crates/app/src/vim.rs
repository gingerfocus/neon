//! Vim's modes, motions and operators, apart from any editor.
//!
//! [`Vim`] holds modes, pending keys, registers and the last change. For each key
//! it gets the text as it is and says what to do; it changes nothing itself. All
//! offsets are bytes and lie on character boundaries.
//!
//! A selection in visual mode covers the character under the cursor, as in Vim.

#[path = "vim/ex.rs"]
mod ex;
#[path = "vim/exec.rs"]
mod exec;
#[path = "vim/motion.rs"]
mod motion;
#[path = "vim/object.rs"]
mod object;
#[path = "vim/ops.rs"]
mod ops;
#[path = "vim/parse.rs"]
mod parse;
#[cfg(test)]
#[path = "vim/tests.rs"]
mod tests;
#[path = "vim/text.rs"]
mod text;

use std::collections::HashMap;
use std::ops::Range;

use parse::{Cmd, Parse};
use text::{clamp, line_end, line_end_full, line_start, next_char, prev_char};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    Visual,
    VisualLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A typed character, after shift: `G`, not shift-g.
    Char(char),
    /// A character held with control, in lowercase.
    Ctrl(char),
    Escape,
    Enter,
    Backspace,
    Delete,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

/// The editor as it is when a key is pressed.
pub struct View<'a> {
    pub text: &'a str,
    /// The editor's selection, half open. Empty when there is only a cursor.
    pub selection: Range<usize>,
    /// Where the editor's cursor is: one end of `selection`.
    pub cursor: usize,
    /// How many lines fit on screen.
    pub page: usize,
    /// Reads the system clipboard, for the `+` and `*` registers.
    pub clipboard: &'a dyn Fn() -> Option<String>,
}

/// Replace `range` with `text`, as one step to undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

/// Something that is not a change to the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Undo,
    Redo,
    Save,
    /// Save, then quit.
    Quit,
    /// Put this on the system clipboard.
    Copy(String),
    /// Move one line on screen, which differs from a line of text when it wraps.
    ScreenUp,
    ScreenDown,
    /// Follow the link under the cursor.
    Follow,
    Back,
    Forward,
}

/// What a key did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the key is used up. If not, the editor handles it as usual and
    /// the rest of the outcome is empty.
    pub handled: bool,
    pub edit: Option<Edit>,
    /// The editor's selection and cursor after `edit`. `None` leaves them alone.
    pub select: Option<Select>,
    /// Done after `edit` and `select`, this many times.
    pub command: Option<(Command, usize)>,
}

/// A selection for the editor. `head` is the cursor and may lie before `anchor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Select {
    pub anchor: usize,
    pub head: usize,
}

/// A register: the text, and whether it is whole lines (ending in `\n`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Reg {
    text: String,
    linewise: bool,
}

/// An insert in progress, from the key that starts it to Escape.
#[derive(Debug, Default)]
struct Insert {
    /// Where typing began.
    start: usize,
    /// The text length when typing began, to work out what was typed.
    base_len: usize,
    count: usize,
    /// For `o` and `O`: the line break that each repeat starts with.
    eol: Option<String>,
    /// The command that began the insert, for `.`.
    cmd: Option<Cmd>,
}

#[derive(Default)]
pub struct Vim {
    mode: Mode,
    /// Keys typed that do not yet make a command.
    keys: Vec<Key>,
    /// The cursor, one character in normal mode. In visual mode, the end that
    /// moves.
    cursor: usize,
    /// The fixed end of a visual selection: the first character of it.
    anchor: usize,
    /// The column that `j` and `k` keep.
    want: Option<usize>,
    /// The selection returned by the last key.
    last: Option<Select>,
    insert: Option<Insert>,
    unnamed: Reg,
    named: HashMap<char, Reg>,
    /// The last change, and the text typed in it, for `.`.
    change: Option<(Cmd, Option<String>)>,
    /// The last `f`, `F`, `t` or `T`: character, forward, till.
    find: Option<(char, bool, bool)>,
    /// The last search: pattern, forward, whole word.
    search: Option<(String, bool, bool)>,
    msg: Option<String>,
    edit: Option<Edit>,
    command: Option<(Command, usize)>,
    /// Set while `.` repeats an insert: the text typed then.
    replay: Option<String>,
    /// The lines of the last visual selection, for `:` in visual mode.
    ex_range: Option<Range<usize>>,
}

/// The positions of a selection, in order and inside the text.
fn bounds(text: &str, r: &Range<usize>) -> (usize, usize) {
    let a = clamp(text, r.start);
    let b = clamp(text, r.end);
    (a.min(b), a.max(b))
}

/// Keeps the cursor on a character, as normal mode does: never past the last
/// character of a line that has text.
fn clamp_normal(text: &str, pos: usize) -> usize {
    let p = clamp(text, pos);
    let ls = line_start(text, p);
    let le = line_end(text, ls);
    if p >= le && le > ls {
        prev_char(text, le)
    } else {
        p
    }
}

/// The length of the last character of `s`.
fn last_char_len(s: &str) -> usize {
    s.chars().last().map_or(0, char::len_utf8)
}

impl Vim {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Handles one key.
    pub fn key(&mut self, key: Key, view: &View) -> Outcome {
        self.edit = None;
        self.command = None;
        self.msg = None;
        let key = if key == Key::Ctrl('[') {
            Key::Escape
        } else {
            key
        };
        if self.mode == Mode::Insert {
            return self.insert_key(key, view);
        }
        self.sync(view);
        self.clamp_cursor(view.text);
        if key == Key::Escape {
            self.keys.clear();
            self.mode = Mode::Normal;
            return self.outcome(view.text);
        }
        self.keys.push(key);
        let visual = self.mode != Mode::Normal;
        match parse::parse(&self.keys, visual) {
            Parse::Incomplete => {}
            Parse::Invalid => self.keys.clear(),
            Parse::Unhandled => {
                self.keys.clear();
                return Outcome::default();
            }
            Parse::Done(cmd) => {
                self.keys.clear();
                self.exec(view, cmd);
            }
        }
        self.outcome(view.text)
    }

    /// The character the block cursor covers, or `None` in insert mode. Empty at
    /// the end of a line or of the text.
    pub fn block(&self, view: &View) -> Option<Range<usize>> {
        if self.mode == Mode::Insert {
            return None;
        }
        let text = view.text;
        let cursor = if self.synced(view) {
            self.cursor
        } else {
            view.cursor
        };
        let c = clamp_normal(text, clamp(text, cursor));
        if c < line_end(text, line_start(text, c)) {
            Some(c..next_char(text, c))
        } else {
            Some(c..c)
        }
    }

    /// Keys typed so far that do nothing yet, such as `2d`, or the command line,
    /// such as `:w` or `/word`.
    pub fn pending(&self) -> String {
        let mut s = String::new();
        for k in &self.keys {
            match k {
                Key::Char(c) => s.push(*c),
                Key::Ctrl(c) => s.push_str(&format!("^{c}")),
                Key::Backspace => {
                    s.pop();
                }
                Key::Enter => s.push_str("<CR>"),
                Key::Tab => s.push_str("<Tab>"),
                other => s.push_str(&format!("<{other:?}>")),
            }
        }
        s
    }

    /// What the last key has to report, such as `Not found: word`.
    pub fn message(&self) -> Option<&str> {
        self.msg.as_deref()
    }

    /// Back to normal mode with nothing pending, for another note. Registers, the
    /// last search and the last change stay.
    pub fn reset(&mut self) {
        self.mode = Mode::Normal;
        self.keys.clear();
        self.insert = None;
        self.cursor = 0;
        self.anchor = 0;
        self.want = None;
        self.last = None;
        self.msg = None;
        self.edit = None;
        self.command = None;
        self.replay = None;
        self.ex_range = None;
    }

    /// Whether the view shows what we last returned: no click or drag since.
    fn synced(&self, view: &View) -> bool {
        let text = view.text;
        let Some(last) = self.last else {
            return false;
        };
        let (lo, hi) = bounds(text, &view.selection);
        let cur = clamp(text, view.cursor);
        (last.anchor.min(last.head), last.anchor.max(last.head)) == (lo, hi) && last.head == cur
    }

    /// Takes over a click or drag in the editor, if there was one.
    fn sync(&mut self, view: &View) {
        if self.synced(view) {
            return;
        }
        let text = view.text;
        let (lo, hi) = bounds(text, &view.selection);
        let cur = clamp(text, view.cursor);
        self.want = None;
        if lo == hi {
            self.mode = Mode::Normal;
            self.cursor = cur;
            return;
        }
        let end = prev_char(text, hi);
        if self.mode == Mode::Normal {
            self.mode = Mode::Visual;
        }
        if cur == lo {
            self.anchor = end;
            self.cursor = lo;
        } else {
            self.anchor = lo;
            self.cursor = end;
        }
    }

    /// Keeps the cursor and anchor on characters of the text.
    fn clamp_cursor(&mut self, text: &str) {
        self.anchor = clamp(text, self.anchor);
        self.cursor = clamp(text, self.cursor);
        if self.mode != Mode::Insert {
            self.cursor = clamp_normal(text, self.cursor);
            self.anchor = clamp_normal(text, self.anchor);
        }
    }

    /// The selection the editor should show.
    fn select(&self, text: &str) -> Select {
        let (lo, hi) = (self.anchor.min(self.cursor), self.anchor.max(self.cursor));
        let forward = self.cursor >= self.anchor;
        match self.mode {
            Mode::Visual => {
                let e = next_char(text, hi);
                if forward {
                    Select {
                        anchor: lo,
                        head: e,
                    }
                } else {
                    Select {
                        anchor: e,
                        head: lo,
                    }
                }
            }
            Mode::VisualLine => {
                let s = line_start(text, lo);
                let e = line_end_full(text, hi);
                if forward {
                    Select { anchor: s, head: e }
                } else {
                    Select { anchor: e, head: s }
                }
            }
            _ => Select {
                anchor: self.cursor,
                head: self.cursor,
            },
        }
    }

    /// The outcome of the key just handled.
    fn outcome(&mut self, text: &str) -> Outcome {
        let select = self.select(text);
        self.last = Some(select);
        Outcome {
            handled: true,
            edit: self.edit.take(),
            select: Some(select),
            command: self.command.take(),
        }
    }

    /// Insert mode: only Escape is ours; every other key the editor types.
    fn insert_key(&mut self, key: Key, view: &View) -> Outcome {
        if key == Key::Escape || key == Key::Ctrl('c') {
            self.leave_insert(view);
            return self.outcome(view.text);
        }
        Outcome::default()
    }

    /// Ends an insert: works out the typed text, repeats it for a count, and
    /// moves the cursor one left as Vim does.
    fn leave_insert(&mut self, view: &View) {
        let text = view.text;
        let Some(ins) = self.insert.take() else {
            self.mode = Mode::Normal;
            return;
        };
        let grown = text.len() as i64 - ins.base_len as i64;
        let typed: Option<String> = usize::try_from(grown)
            .ok()
            .and_then(|g| text.get(ins.start..ins.start + g))
            .map(str::to_string);
        let end_typed = ins.start + typed.as_ref().map_or(0, String::len);
        let mut extra = String::new();
        if let (true, Some(t)) = (ins.count > 1, &typed) {
            let unit = match &ins.eol {
                Some(eol) => format!("{eol}{t}"),
                None => t.clone(),
            };
            extra = unit.repeat(ins.count - 1);
        }
        let cursor = if extra.is_empty() {
            let c = clamp(text, view.cursor);
            if c > line_start(text, c) {
                prev_char(text, c)
            } else {
                c
            }
        } else {
            self.edit = Some(Edit {
                range: end_typed..end_typed,
                text: extra.clone(),
            });
            end_typed + extra.len() - last_char_len(&extra)
        };
        self.cursor = cursor;
        self.mode = Mode::Normal;
        self.want = None;
        if let Some(t) = typed {
            self.change = ins.cmd.map(|cmd| (cmd, Some(t)));
        }
    }

    /// Starts insert mode. `entry` is the edit made first, such as the line
    /// that `o` opens. `at` is where typing begins once it is applied. During a
    /// `.` repeat the typed text is known, so the insert finishes at once.
    fn enter_insert(
        &mut self,
        view: &View,
        entry: Option<Edit>,
        at: usize,
        count: usize,
        eol: Option<String>,
        cmd: Option<Cmd>,
    ) {
        let (range, entry_text) = match &entry {
            Some(e) => (e.range.clone(), e.text.clone()),
            None => (at..at, String::new()),
        };
        let base_len = view.text.len() - range.len() + entry_text.len();
        if let Some(typed) = self.replay.take() {
            let unit = match &eol {
                Some(e) => format!("{e}{typed}"),
                None => typed.clone(),
            };
            let repeats = if count > 1 {
                unit.repeat(count - 1)
            } else {
                String::new()
            };
            let full = format!("{entry_text}{typed}{repeats}");
            let typed_end = entry_text.len() + typed.len();
            let cursor = if !repeats.is_empty() {
                range.start + full.len() - last_char_len(&full)
            } else if typed.is_empty() {
                range.start + entry_text.len()
            } else {
                range.start + typed_end - last_char_len(&typed)
            };
            if !full.is_empty() || !range.is_empty() {
                self.edit = Some(Edit { range, text: full });
            }
            self.cursor = cursor;
            self.mode = Mode::Normal;
            self.want = None;
            return;
        }
        self.edit = entry;
        self.cursor = at;
        self.mode = Mode::Insert;
        self.want = None;
        self.insert = Some(Insert {
            start: at,
            base_len,
            count,
            eol,
            cmd,
        });
    }

    /// The text a register holds, or `None` when it is empty or unreadable.
    fn read_reg(&self, view: &View, reg: Option<char>) -> Option<Reg> {
        let r = match reg {
            None | Some('"') => self.unnamed.clone(),
            Some('_') => return None,
            Some('+' | '*') => {
                let text = (view.clipboard)()?;
                let linewise = text.ends_with('\n');
                Reg { text, linewise }
            }
            Some(c) if c.is_ascii_uppercase() => self.named.get(&c.to_ascii_lowercase())?.clone(),
            Some(c) => self.named.get(&c)?.clone(),
        };
        (!r.text.is_empty()).then_some(r)
    }
}
