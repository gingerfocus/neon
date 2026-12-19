//! Tests for the Vim engine. Each case types keys into a text, as an editor
//! would, and checks the result. The cursor is marked with `|` before the
//! character it covers.

use super::*;

/// Maps the names used in test keys to keys: `<Esc>`, `<C-r>`, `<CR>` and so on.
fn keys(s: &str) -> Vec<Key> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && let Some(end) = rest.find('>')
        {
            {
                let name = &rest[1..end];
                let key = match name {
                    "Esc" => Some(Key::Escape),
                    "CR" => Some(Key::Enter),
                    "BS" => Some(Key::Backspace),
                    "Tab" => Some(Key::Tab),
                    "Up" => Some(Key::Up),
                    "Down" => Some(Key::Down),
                    "Left" => Some(Key::Left),
                    "Right" => Some(Key::Right),
                    "Home" => Some(Key::Home),
                    "End" => Some(Key::End),
                    "Del" => Some(Key::Delete),
                    _ => name
                        .strip_prefix("C-")
                        .and_then(|k| k.chars().next())
                        .map(Key::Ctrl),
                };
                if let Some(k) = key {
                    out.push(k);
                    rest = &rest[end + 1..];
                    continue;
                }
            }
        }
        out.push(match c {
            '\n' => Key::Enter,
            c => Key::Char(c),
        });
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The editor the tests drive: a text, a cursor, a selection, and an undo stack.
struct Ed {
    text: String,
    cursor: usize,
    selection: Range<usize>,
    undo: Vec<(String, usize)>,
    clipboard: String,
    saved: bool,
    quit: bool,
    commands: Vec<String>,
}

impl Ed {
    fn new(text: &str, cursor: usize) -> Ed {
        Ed {
            text: text.to_string(),
            cursor,
            selection: cursor..cursor,
            undo: Vec::new(),
            clipboard: String::new(),
            saved: false,
            quit: false,
            commands: Vec::new(),
        }
    }

    fn key(&mut self, vim: &mut Vim, key: Key) {
        let clip = self.clipboard.clone();
        let read = move || Some(clip.clone());
        let view = View {
            text: &self.text,
            selection: self.selection.clone(),
            cursor: self.cursor,
            page: 10,
            clipboard: &read,
        };
        let out = vim.key(key, &view);
        if !out.handled {
            self.type_key(key);
            return;
        }
        if let Some(edit) = out.edit {
            self.undo.push((self.text.clone(), self.cursor));
            self.text.replace_range(edit.range.clone(), &edit.text);
        }
        if let Some(sel) = out.select {
            self.selection = sel.anchor.min(sel.head)..sel.anchor.max(sel.head);
            self.cursor = sel.head;
        }
        if let Some((command, times)) = out.command {
            for _ in 0..times {
                self.command(command.clone());
            }
        }
    }

    /// What the editor does with a key that the engine let through.
    fn type_key(&mut self, key: Key) {
        match key {
            Key::Char(c) => {
                self.text.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            Key::Enter => {
                self.text.insert(self.cursor, '\n');
                self.cursor += 1;
            }
            Key::Backspace if self.cursor > 0 => {
                let p = prev_char(&self.text, self.cursor);
                self.text.replace_range(p..self.cursor, "");
                self.cursor = p;
            }
            _ => {}
        }
        self.selection = self.cursor..self.cursor;
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Undo => {
                if let Some((text, cursor)) = self.undo.pop() {
                    self.text = text;
                    self.cursor = cursor;
                    self.selection = cursor..cursor;
                }
            }
            Command::Copy(text) => self.clipboard = text,
            Command::Save => self.saved = true,
            Command::Quit => {
                self.saved = true;
                self.quit = true;
            }
            other => self.commands.push(format!("{other:?}")),
        }
    }

    /// The text with `|` before the cursor's character, as the block cursor shows it.
    fn show(&self, vim: &Vim) -> String {
        let view = View {
            text: &self.text,
            selection: self.selection.clone(),
            cursor: self.cursor,
            page: 10,
            clipboard: &|| None,
        };
        let at = vim.block(&view).map_or(self.cursor, |r| r.start);
        let at = clamp(&self.text, at);
        format!("{}|{}", &self.text[..at], &self.text[at..])
    }
}

/// Types `keys` into `start`, where `|` marks the cursor, and returns the text
/// with the cursor marked.
fn run(start: &str, typed: &str) -> String {
    run_with(start, typed).0
}

fn run_with(start: &str, typed: &str) -> (String, Ed) {
    let cursor = start.find('|').unwrap_or(0);
    let text: String = start.replacen('|', "", 1);
    let mut ed = Ed::new(&text, cursor);
    let mut vim = Vim::default();
    for k in keys(typed) {
        ed.key(&mut vim, k);
    }
    (ed.show(&vim), ed)
}

/// Checks that typing `typed` into `start` gives `expected`, with `|` at the
/// cursor. Panics with all the details when it does not.
fn check(start: &str, typed: &str, expected: &str) {
    let got = run(start, typed);
    assert_eq!(got, expected, "start {start:?} keys {typed:?}");
}

#[test]
fn motions_within_a_line() {
    check("|foo bar", "w", "foo |bar");
    check("|foo bar", "e", "fo|o bar");
    check("foo bar|", "b", "foo |bar");
    check("foo bar|", "ge", "fo|o bar");
    check("|foo.bar", "W", "foo.ba|r");
    check("|foo.bar baz", "2w", "foo.|bar baz");
    check("|foo.bar", "E", "foo.ba|r");
    check("|abc", "$", "ab|c");
    check("  |abc", "0", "|  abc");
    check("  |abc", "^", "  |abc");
    check("|abc", "l", "a|bc");
    check("ab|c", "h", "a|bc");
    check("|abc", "3l", "ab|c");
    check("|a,b,c", "f,", "a|,b,c");
    check("|a,b,c", "2t,", "a,|b,c");
    check("|a,b,c", "f,;", "a,b|,c");
    check("a,b,|c", "F,", "a,b|,c");
    check("|(a(b)c)", "%", "(a(b)c|)");
    check("|a(b)", "%", "a(b|)");
}

#[test]
fn motions_across_lines() {
    check("|one\ntwo\nthree", "j", "one\n|two\nthree");
    check("one\n|two\nthree", "k", "|one\ntwo\nthree");
    check("abc|def\nx\nabcdef", "jj", "abcdef\nx\nabc|def");
    check("|one\ntwo", "$j", "one\ntw|o");
    check("a\nb\n|c", "gg", "|a\nb\nc");
    check("|a\nb\nc", "G", "a\nb\n|c");
    check("|a\nb\nc", "2G", "a\n|b\nc");
    check("|a\n  b", "+", "a\n  |b");
    check("a\n  |b", "-", "|a\n  b");
    check("|a\nb\n\nc", "}", "a\nb\n|\nc");
    check("a\nb\n\nc|", "{", "a\nb\n|\nc");
    check("foo bar|\nbaz", "w", "foo bar\n|baz");
    check("|a\n\nb", "w", "a\n|\nb");
}

#[test]
fn search_and_star() {
    check("|foo bar foo", "/foo<CR>", "foo bar |foo");
    check("|foo bar foo", "/bar<CR>n", "foo |bar foo");
    check("|foo bar foo", "*", "foo bar |foo");
    check("foo bar |foo", "#", "|foo bar foo");
    check("|Foo foo", "/Foo<CR>", "|Foo foo");
    check("|foo Foo", "/Foo<CR>", "foo |Foo");
    check("|foo bar", "/zzz<CR>", "|foo bar");
    check("|a\nfoo", "?foo<CR>", "a\n|foo");
}

#[test]
fn scrolling_by_half_and_full_page() {
    let text = "a\nb\nc\nd\ne\nf\ng\nh";
    check(&format!("|{text}"), "<C-d>", "a\nb\nc\nd\ne\n|f\ng\nh");
    check(
        "a\nb\nc\nd\ne\nf\n|g\nh",
        "<C-u>",
        "a\n|b\nc\nd\ne\nf\ng\nh",
    );
}

#[test]
fn delete_and_yank_with_motions() {
    check("|foo bar", "dw", "|bar");
    check("|foo bar", "2dw", "|");
    check("|foo bar baz", "2dw", "|baz");
    check("foo |bar\nbaz", "dw", "foo| \nbaz");
    check("|foo\nbar", "dw", "|\nbar");
    check("|foo bar", "d$", "|");
    check("foo |bar baz", "d0", "|bar baz");
    check("|abc", "x", "|bc");
    check("ab|c", "X", "a|c");
    check("ab|c", "D", "a|b");
    check("|abc", "2x", "|c");
    check("abc|", "dl", "a|b");
    check("|foo bar", "de", "| bar");
    check("|foo bar", "dt ", "| bar");
    check("|foo bar", "df ", "|bar");
    check("|a\nb\nc", "dd", "|b\nc");
    check("a\n|b\nc", "dj", "|a");
    check("|a\nb\nc\nd", "3dd", "|d");
    check("a\n|b\nc", "dk", "|c");
    check("|a\nb\nc\nd", "d2j", "|d");
    check("|a\nb\nc", "dG", "|");
    check("a\n|b\nc\nd", "dgg", "|c\nd");
    check("|a\nb\n\nc", "d}", "|\nc");
    check("|a\n\nb", "y}P", "|a\na\n\nb");
    check("one |two\nthree", "d/three<CR>", "one| \nthree");
    check("one |two three", "dw", "one |three");
    check("|foo\nbar", "yyP", "|foo\nfoo\nbar");
}

#[test]
fn doubled_and_linewise_counts() {
    check("a\n|b\nc", "yyjp", "a\nb\nc\n|b");
    check("|a\nb", "yyp", "a\n|a\nb");
    check("|a\nb", "2yyGp", "a\nb\n|a\nb");
    check("|a\nb", "yyGP", "a\n|a\nb");
}

#[test]
fn change_and_insert() {
    check("|foo bar", "cwx<Esc>", "|x bar");
    check("|foo bar", "cex<Esc>", "|x bar");
    check("|foo bar", "c$x<Esc>", "|x");
    check("|foo bar", "Cx<Esc>", "|x");
    check("|a\nb\nc", "ccx<Esc>", "|x\nb\nc");
    check("|a\nb\nc", "Sx<Esc>", "|x\nb\nc");
    check("|abc", "sX<Esc>", "|Xbc");
    check("|abc", "3sX<Esc>", "|X");
    check("|foo bar", "cwx<Esc>u", "|foo bar");
    check("|hello", "ihi <Esc>", "hi| hello");
    check("|hello", "ahi<Esc>", "hh|iello");
    check("|hello", "Ahi<Esc>", "helloh|i");
    check("  |hello", "Ihi<Esc>", "  h|ihello");
    check("|abc", "3ihi<Esc>", "hihih|iabc");
    check("|abc", "2ohi<Esc>", "abc\nhi\nh|i");
    check("|abc\ndef", "ox<Esc>", "abc\n|x\ndef");
    check("abc\n|def", "Oxy<Esc>", "abc\nx|y\ndef");
    check("|abc", "ix<BS>y<Esc>", "|yabc");
    check("|abc", "i<Esc>", "|abc");
    check("|abc", "a<Esc>", "|abc");
    check("ab|", "a<Esc>", "a|b");
    check("|abc", "ix<CR>y<Esc>", "x\n|yabc");
    check("|one", "cwtwo<Esc>.", "twtw|o");
    check("|a b c", "cwx<Esc>w.", "x |x c");
    check("|one", "A!<Esc>", "one|!");
}

#[test]
fn case_indent_replace_join() {
    check("|abc", "~", "A|bc");
    check("|abc", "3~", "AB|C");
    check("|ABC", "gu$", "|abc");
    check("|abc", "gUU", "|ABC");
    check("|abc def", "g~w", "|ABC def");
    check("|abc", "guu", "|abc");
    check("|abc", "rx", "|xbc");
    check("|abc", "2rx", "x|xc");
    check("|ab", "3rx", "|ab");
    check("|a\nb", "Jx", "a|b");
    check("|a\nb", "J", "a| b");
    check("|a\n  b", "J", "a| b");
    check("|a \nb", "J", "a |b");
    check("|a\n)b", "J", "a|)b");
    check("|a\nb\nc\nd", "3J", "a b| c\nd");
    check("|a\nb\nc", "gJ", "a|b\nc");
    check("|a\nb", ">>", "  |a\nb");
    check("|a\nb", "2>>", "  |a\n  b");
    check("  |a\n b", "<<", "|a\n b");
    check("|a\nb", "Vj>", "  |a\n  b");
    check("|a b", "vlU", "|A b");
}

#[test]
fn text_objects() {
    check("foo |bar baz", "diw", "foo | baz");
    check("foo |bar baz", "daw", "foo |baz");
    check("foo bar| ", "daw", "foo bar| ");
    check("|foo bar", "daw", "|bar");
    check("a \"b |c\" d", "di\"", "a \"|\" d");
    check("a \"b |c\" d", "da\"", "a |d");
    check("x (a, |b) y", "di(", "x (|) y");
    check("x (a, |b) y", "dab", "x | y");
    check("x (a, |b) y", "ci(z<Esc>", "x (|z) y");
    check("x [a |b] y", "di[", "x [|] y");
    check("x {a |b} y", "diB", "x {|} y");
    check("x <a |b> y", "di<", "x <|> y");
    check("a *b |c* d", "di*", "a *|* d");
    check("a **b |c** d", "da*", "a | d");
    check("a _b |c_ d", "di_", "a _|_ d");
    check("|a\nb\n\nc", "dap", "|c");
    check("|a\nb\n\nc", "dip", "|\nc");
    check("a\n|b\n\nc", "yipGp", "a\nb\n\nc\n|a\nb");
}

#[test]
fn visual_mode() {
    check("|abc def", "vlld", "| def");
    check("|abc def", "vwd", "|ef");
    check("|abc def", "vey", "|abc def");
    check("|abc def", "wvbd", "|ef");
    check("|abc\ndef", "Vd", "|def");
    check("abc\n|def\nghi", "Vjd", "|abc");
    check("|abc def", "vlc1<Esc>", "|1c def");
    check("|abc", "vU", "|Abc");
    check("|abc\ndef", "vjd", "|ef");
    check("|abc def", "vw<Esc>x", "abc |ef");
    check("|abc", "vl<Esc>", "a|bc");
    check("|one two", "viwd", "| two");
    check("|one two", "vawd", "|two");
    check("|a\nb", "Vjy", "|a\nb");
    check("|a\nb", "vj~", "|A\nB");
    check("|foo", "v$d", "|");
    check("|a\nb\nc", "VjJ", "a| b\nc");
    check("ab|cd", "vhd", "a|d");
    check("ab|cd", "vo", "ab|cd");
}

#[test]
fn registers_and_clipboard() {
    check("|one two", "\"ayiw\"ap", "oon|ene two");
    check("|one two", "\"_dwP", "|two");
    check("|one two", "\"+yw", "|one two");
    check("|one two", "dwP", "one| two");
    check("a|bc", "\"adl\"aP", "a|bc");
    check("|a\nb", "\"add\"aP", "|a\nb");
    let (_, ed) = run_with("|one", "\"+yiw");
    assert_eq!(ed.clipboard, "one");
    let (_, ed) = run_with("|one", "\"*yiw");
    assert_eq!(ed.clipboard, "one");
    let (_, ed) = run_with("|one", "yiw");
    assert_eq!(ed.clipboard, "");
    check("|x", "\"ap", "|x");
    check("|one", "\"ayiw\"Ayiw\"ap", "ooneon|ene");
}

#[test]
fn dot_repeat_and_undo() {
    check("|a b c d", "dw..", "|d");
    check("|a b c d", "2dw.", "|");
    check("|a b c d e f", "2dw.", "|e f");
    check("|abc\nabc", "x.j.", "c\n|bc");
    check("|a b", "xu", "|a b");
    check("|a b", "xuu", "|a b");
    check("|abc", "x<C-r>", "|bc");
    check("|a\nb\nc", "ddu", "|a\nb\nc");
    check("|foo foo foo", "cwbar<Esc>w.", "bar ba|r foo");
}

#[test]
fn ex_commands() {
    let (_, ed) = run_with("|a", ":w<CR>");
    assert!(ed.saved && !ed.quit);
    let (_, ed) = run_with("|a", ":wq<CR>");
    assert!(ed.quit);
    let (_, ed) = run_with("|a", ":q!<CR>");
    assert!(ed.quit);
    check("|a\nb\nc", ":2<CR>", "a\n|b\nc");
    check("|a\nb\nc", ":$<CR>", "a\nb\n|c");
    check("|foo foo", ":s/foo/bar/<CR>", "|bar foo");
    check("|foo foo", ":s/foo/bar/g<CR>", "|bar bar");
    check("|foo\nfoo", ":%s/foo/x/<CR>", "x\n|x");
    check("a\n|foo\nfoo", ":2,3s/foo/x/g<CR>", "a\nx\n|x");
    check("|Foo foo", ":s/foo/x/gi<CR>", "|x x");
    check("|a/b", ":s/\\//-/<CR>", "|a-b");
    check("|a.b", ":s/./x/<CR>", "|axb");
    check("|foo", ":s/zzz/x/<CR>", "|foo");
    check("|abc", ":noh<CR>", "|abc");
    let (_, ed) = run_with("|abc", ":bogus<CR>");
    assert!(ed.commands.is_empty());
    check("|a\nfoo\nb", "Vj:s/foo/x/<CR>", "a\n|x\nb");
    let mut vim = Vim::default();
    let mut ed = Ed::new("abc", 0);
    for k in keys(":bogus<CR>") {
        ed.key(&mut vim, k);
    }
    assert_eq!(vim.message(), Some("Not a command: bogus"));
    let mut ed = Ed::new("abc", 0);
    let mut vim = Vim::default();
    for k in keys("/zzz<CR>") {
        ed.key(&mut vim, k);
    }
    assert_eq!(vim.message(), Some("Not found: zzz"));
}

#[test]
fn commands_for_the_editor() {
    let (_, ed) = run_with("|a", "<C-]>");
    assert_eq!(ed.commands, vec!["Follow".to_string()]);
}

#[test]
fn pending_and_escape() {
    let mut vim = Vim::default();
    let mut ed = Ed::new("abc", 0);
    for k in keys("2d") {
        ed.key(&mut vim, k);
    }
    assert_eq!(vim.pending(), "2d");
    ed.key(&mut vim, Key::Escape);
    assert_eq!(vim.pending(), "");
    assert_eq!(vim.mode(), Mode::Normal);
    for k in keys("v") {
        ed.key(&mut vim, k);
    }
    assert_eq!(vim.mode(), Mode::Visual);
    ed.key(&mut vim, Key::Escape);
    assert_eq!(vim.mode(), Mode::Normal);
}

#[test]
fn unknown_keys_are_passed_on() {
    let mut vim = Vim::default();
    let view = View {
        text: "abc",
        selection: 0..0,
        cursor: 0,
        page: 10,
        clipboard: &|| None,
    };
    let out = vim.key(Key::Ctrl('z'), &view);
    assert!(!out.handled);
    let out = vim.key(Key::Char('q'), &view);
    assert!(out.handled);
    let out = vim.key(Key::Char('Q'), &view);
    assert!(out.handled);
}

#[test]
fn insert_mode_is_left_to_the_editor() {
    let mut vim = Vim::default();
    let view = View {
        text: "abc",
        selection: 0..0,
        cursor: 0,
        page: 10,
        clipboard: &|| None,
    };
    vim.key(Key::Char('i'), &view);
    assert_eq!(vim.mode(), Mode::Insert);
    let out = vim.key(Key::Char('x'), &view);
    assert!(!out.handled);
    assert_eq!(vim.block(&view), None);
}

#[test]
fn editor_selection_becomes_visual() {
    let mut vim = Vim::default();
    let view = View {
        text: "abcdef",
        selection: 1..4,
        cursor: 4,
        page: 10,
        clipboard: &|| None,
    };
    let out = vim.key(Key::Char('d'), &view);
    assert!(out.handled);
    assert_eq!(
        out.edit,
        Some(Edit {
            range: 1..4,
            text: String::new()
        })
    );
    assert_eq!(vim.mode(), Mode::Normal);
}

#[test]
fn offsets_are_clamped_not_trusted() {
    let mut vim = Vim::default();
    let view = View {
        text: "ab",
        selection: 50..90,
        cursor: 99,
        page: 10,
        clipboard: &|| None,
    };
    let out = vim.key(Key::Char('x'), &view);
    assert!(out.handled);
    assert!(out.edit.is_none() || out.edit.as_ref().is_some_and(|e| e.range.end <= 2));
}

#[test]
fn multibyte_and_combining_text() {
    check("|é a", "x", "|  a".replace("  ", " ").as_str());
    check("|e\u{301}x", "l", "e\u{301}|x");
    check("|é", "$", "|é");
    check("|日本語", "l", "日|本語");
    check("日本|語", "dh", "日|語");
}

/// A small deterministic generator for the fuzz test.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn random_keys_never_break_the_text() {
    let texts = [
        "",
        "one two\nthree (four) \"five\"\n\nsix",
        "héllo wörld\n日本語 テキスト\n\te\u{301}x 👨\u{200D}👩 end",
        "crlf line\r\nsecond\r\n\r\nlast",
        "no final newline\nfoo bar",
    ];
    let alphabet: Vec<Key> = {
        let mut v: Vec<Key> = "hjklwbeWBEx0$^Gg{}()%fFtT;,ndDcyvVuiaoOAIJrpP.~<>:/*#+-_\"'"
            .chars()
            .map(Key::Char)
            .collect();
        v.extend([
            Key::Escape,
            Key::Enter,
            Key::Backspace,
            Key::Tab,
            Key::Left,
            Key::Right,
            Key::Up,
            Key::Down,
            Key::Home,
            Key::End,
            Key::Ctrl('d'),
            Key::Ctrl('u'),
            Key::Ctrl('f'),
            Key::Ctrl('b'),
            Key::Ctrl('r'),
            Key::Ctrl('o'),
            Key::Ctrl('z'),
            Key::Char('a'),
        ]);
        v
    };
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for (t, text) in texts.iter().enumerate() {
        for run in 0..40 {
            let mut ed = Ed::new(text, (run * 7 + t) % (text.len() + 1));
            ed.cursor = clamp(text, ed.cursor);
            let mut vim = Vim::default();
            for _ in 0..400 {
                let k = alphabet[(rng.next() % alphabet.len() as u64) as usize];
                ed.key(&mut vim, k);
                assert!(ed.cursor <= ed.text.len() && ed.text.is_char_boundary(ed.cursor));
                assert!(ed.selection.end <= ed.text.len());
                assert!(ed.text.is_char_boundary(ed.selection.start));
                assert!(ed.text.is_char_boundary(ed.selection.end));
                let view = View {
                    text: &ed.text,
                    selection: ed.selection.clone(),
                    cursor: ed.cursor,
                    page: 10,
                    clipboard: &|| Some("clip".to_string()),
                };
                if let Some(r) = vim.block(&view) {
                    assert!(r.start <= r.end && r.end <= ed.text.len());
                    assert!(ed.text.is_char_boundary(r.start) && ed.text.is_char_boundary(r.end));
                }
            }
        }
    }
}

#[test]
fn more_motions_and_objects() {
    check("ab|c", "<BS>", "a|bc");
    check("|ab", " ", "a|b");
    check("|ab\ncd", "<CR>", "ab\n|cd");
    check("|ab\ncd", "l<CR>x", "ab\n|d");
    check("a\n|b", "dd", "|a");
    check("|a\nb", "2yyp", "a\n|a\nb\nb");
    check("|x", "2p", "|x");
    check("|a\nb", "3cc<Esc>", "|");
    check("|a\n\nb", "x", "|\n\nb");
    check("|a\n\nb", "jx", "a\n|\nb");
    check("|a\nb", "3J", "a| b");
    check("x [a |b] y", "da[", "x | y");
    check("x {a |b} y", "da{", "x | y");
    check("x <a |b> y", "da<", "x | y");
    check("a 'b |c' d", "ci'z<Esc>", "a '|z' d");
    check("a `b |c` d", "da`", "a |d");
    check("|one two", "3.", "|one two");
    check("|a b c d", "dw3.", "|");
    check("|ab", "~~", "A|B");
    check("|é", "~", "|É");
    check("|a\nb", "vjr-", "|-\n-");
    check("|ab\ncd", "vjJ", "ab| cd");
    check("|abc", "vlyP", "a|babc");
}

#[test]
fn screen_motions_and_commands() {
    let (_, ed) = run_with("|a\nb", "<Down>");
    assert_eq!(ed.commands, vec!["ScreenDown".to_string()]);
    let (_, ed) = run_with("a\n|b", "gk");
    assert_eq!(ed.commands, vec!["ScreenUp".to_string()]);
    let (_, ed) = run_with("|a", "gd");
    assert_eq!(ed.commands, vec!["Follow".to_string()]);
    let (_, ed) = run_with("|a", "<C-o>");
    assert_eq!(ed.commands, vec!["Back".to_string()]);
    let (_, ed) = run_with("|a", "<Tab>");
    assert_eq!(ed.commands, vec!["Forward".to_string()]);
    let (_, ed) = run_with("|a", "<C-i>");
    assert_eq!(ed.commands, vec!["Forward".to_string()]);
    let (_, ed) = run_with("|a", "<C-]>");
    assert_eq!(ed.commands, vec!["Follow".to_string()]);
}

#[test]
fn clipboard_put_uses_the_view() {
    let mut vim = Vim::default();
    let view = View {
        text: "x",
        selection: 0..0,
        cursor: 0,
        page: 10,
        clipboard: &|| Some("clip".to_string()),
    };
    let mut ed = Ed::new("x", 0);
    let typed = keys("\"+p");
    let mut out = None;
    for k in typed {
        out = Some(vim.key(k, &view));
    }
    let edit = out.and_then(|o| o.edit);
    assert_eq!(
        edit,
        Some(Edit {
            range: 1..1,
            text: "clip".to_string()
        })
    );
    ed.clipboard.clear();
}

#[test]
fn visual_extras() {
    check("|abc", "vlo<Esc>", "|abc");
    check("|a b", "vlrx", "|xxb");
    check("|a b", "vlr", "a| b");
    check("|abc\ndef", "vjJ", "abc| def");
    check("|a b", "yw", "|a b");
}

#[test]
fn large_text_motions_stay_quick() {
    let mut text = String::new();
    while text.len() < 1_000_000 {
        text.push_str("word with some words, and (brackets) here\n");
    }
    let mut ed = Ed::new(&text, 0);
    let mut vim = Vim::default();
    let typed = keys("wwwjjGgg/brackets<CR>nN%{}*#$0wwegggdGu");
    for k in typed {
        ed.key(&mut vim, k);
    }
    assert!(ed.text.len() <= text.len());
    let mut ed = Ed::new(&text, text.len() - 2);
    let mut vim = Vim::default();
    for k in keys("kkgeb<C-d>0W") {
        ed.key(&mut vim, k);
    }
}

#[test]
fn crlf_lines_and_search_cancel() {
    check("|a\r\nbc", "j", "a\r\n|bc");
    check("a\r\nb|c", "k", "|a\r\nbc");
    check("|a\r\nb", "J", "a| b");
    check("|a\r\nb", "$", "|a\r\nb");
    check("|one\r\ntwo", "dd", "|two");
    check("|foo", "/foo<Esc>", "|foo");
    check("|foo", "/<BS>x", "|oo");
    check("|foo bar", "daW", "|bar");
    check("a |b c", "diW", "a | c");
    check("|foo bar", "gUw", "|FOO bar");
    check("|foo bar", "g~~", "|FOO BAR");
}

#[test]
fn visual_selection_values() {
    let mut vim = Vim::default();
    let text = "abc\ndef";
    let view = |sel: Range<usize>, cur: usize| View {
        text,
        selection: sel,
        cursor: cur,
        page: 10,
        clipboard: &|| None,
    };
    let out = vim.key(Key::Char('v'), &view(0..0, 0));
    assert_eq!(out.select, Some(Select { anchor: 0, head: 1 }));
    let out = vim.key(Key::Char('l'), &view(0..1, 0));
    assert_eq!(out.select, Some(Select { anchor: 0, head: 2 }));
    let out = vim.key(Key::Char('V'), &view(0..2, 1));
    assert_eq!(out.select, Some(Select { anchor: 0, head: 4 }));
    let out = vim.key(Key::Escape, &view(0..4, 4));
    assert_eq!(out.select, Some(Select { anchor: 1, head: 1 }));
}

#[test]
fn ex_ranges_and_quit_forms() {
    let (_, ed) = run_with("|a", ":qa<CR>");
    assert!(ed.quit);
    let (_, ed) = run_with("|a", ":wqa<CR>");
    assert!(ed.quit);
    check("|a\nb\nc", ":2,3s/c/y/<CR>", "a\nb\n|y");
    check("|a\nb", ":%s/b/c/gi<CR>", "a\n|c");
}
