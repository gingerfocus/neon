//! Vim keys in the open note: feeds [`Vim`] the keys meant for the text, and
//! does what it says.

use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash as _, Hasher as _},
};

use gpui_kit::{
    Action, App, ClipboardItem, Context, Div, Focusable as _, HighlightStyle, Keystroke,
    ParentElement as _, Styled as _, Window,
    base::actions::{SelectDown, SelectUp},
    component::{
        ActiveTheme as _,
        input::{MoveDown, MoveUp, Redo, TextDecoration, Undo},
    },
    div, px,
};

use super::{Pane, PaneEvent};
use crate::vim::{Command, Key, Mode, Outcome, Select, Vim};

/// Lines to move by for a page, before the text was ever laid out.
const DEFAULT_PAGE: usize = 20;

#[derive(Default)]
pub(super) struct Modal {
    vim: Vim,
    /// The text after the first half of a change that takes two edits, such as
    /// `cw`: the word is gone and nothing is typed yet. Undo does not stop there.
    halfway: HashSet<u64>,
    /// The half of the insert under way.
    half: Option<u64>,
}

impl Modal {
    /// For another note: its text has nothing in common with the last one.
    pub(super) fn reset(&mut self) {
        self.vim.reset();
        self.halfway.clear();
        self.half = None;
    }

    /// The mode, and the keys or the message after it, for the status line.
    pub(super) fn status(&self) -> (&'static str, String) {
        let mode = match self.vim.mode() {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Visual => "VISUAL",
            Mode::VisualLine => "VISUAL LINE",
        };
        let detail = self
            .vim
            .message()
            .map_or_else(|| self.vim.pending(), str::to_owned);
        (mode, detail)
    }
}

impl Pane {
    /// Turns Vim keys on, in normal mode, or off.
    pub fn set_vim(&mut self, on: bool, cx: &mut Context<Self>) {
        if on != self.modal.is_some() {
            self.modal = on.then(Modal::default);
            self.redraw_block(cx);
            cx.notify();
        }
    }

    pub fn has_vim(&self) -> bool {
        self.modal.is_some()
    }

    /// Offers a key to Vim, before any shortcut or the editor sees it. Returns
    /// whether it is used up.
    pub(super) fn vim_key(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = self.editor.read(cx);
        // Keys that build a character belong to the input method.
        if self.modal.is_none()
            || self.document.is_none()
            || state.is_composing()
            || !state.focus_handle(cx).is_focused(window)
        {
            return false;
        }
        let Some(key) = key_of(keystroke) else {
            return false;
        };
        let text = self.text(cx);
        let was = self.mode();
        let Some(outcome) = self.ask_vim(&text, cx, |vim, view| vim.key(key, view)) else {
            return false;
        };
        if !outcome.handled {
            return false;
        }
        self.apply(outcome, was, window, cx);
        self.redraw_block(cx);
        cx.notify();
        true
    }

    fn mode(&self) -> Mode {
        self.modal
            .as_ref()
            .map_or(Mode::Insert, |modal| modal.vim.mode())
    }

    /// Runs `ask` with the editor as it is now.
    fn ask_vim<T>(
        &mut self,
        text: &str,
        cx: &App,
        ask: impl FnOnce(&mut Vim, &crate::vim::View) -> T,
    ) -> Option<T> {
        let state = self.editor.read(cx);
        let page = state
            .visible_row_range()
            .map_or(DEFAULT_PAGE, |rows| rows.len().max(2));
        let clipboard = || cx.read_from_clipboard().and_then(|item| item.text());
        let view = crate::vim::View {
            text,
            selection: state.selected_range(),
            cursor: state.cursor(),
            page,
            clipboard: &clipboard,
        };
        self.modal.as_mut().map(|modal| ask(&mut modal.vim, &view))
    }

    fn apply(&mut self, outcome: Outcome, was: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let split = outcome.edit.is_some() && was != Mode::Insert && self.mode() == Mode::Insert;
        self.editor.update(cx, |state, cx| {
            if let Some(edit) = outcome.edit {
                state.set_selected_range(edit.range, cx);
                state.replace(edit.text, window, cx);
            }
            if let Some(Select { anchor, head }) = outcome.select {
                let range = anchor.min(head)..anchor.max(head);
                state.set_selected_range_with_direction(range, head < anchor, cx);
            }
        });
        self.mark_halves(split, was, cx);
        if let Some((command, times)) = outcome.command {
            self.command(command, times, window, cx);
        }
    }

    /// Remembers the text that lies between the two edits of one change.
    fn mark_halves(&mut self, split: bool, was: Mode, cx: &App) {
        let left = was == Mode::Insert && self.mode() != Mode::Insert;
        if !split && !left {
            return;
        }
        let now = hash(&self.text(cx));
        let Some(modal) = &mut self.modal else { return };
        if split {
            modal.half = Some(now);
        } else if let Some(half) = modal.half.take()
            && half != now
        {
            modal.halfway.insert(half);
        }
    }

    fn command(
        &mut self,
        command: Command,
        times: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visual = matches!(self.mode(), Mode::Visual | Mode::VisualLine);
        match command {
            Command::Undo => self.replay(&Undo, times, window, cx),
            Command::Redo => self.replay(&Redo, times, window, cx),
            Command::ScreenUp if visual => self.press(&SelectUp, times, window, cx),
            Command::ScreenUp => self.press(&MoveUp, times, window, cx),
            Command::ScreenDown if visual => self.press(&SelectDown, times, window, cx),
            Command::ScreenDown => self.press(&MoveDown, times, window, cx),
            Command::Save => {
                self.save(cx);
            }
            Command::Quit => cx.emit(PaneEvent::Quit),
            Command::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Command::Follow => self.follow_at_cursor(cx),
            Command::Back => cx.emit(PaneEvent::Back),
            Command::Forward => cx.emit(PaneEvent::Forward),
        }
    }

    /// Runs one of the editor's own actions.
    fn press(&self, action: &dyn Action, times: usize, window: &mut Window, cx: &mut App) {
        let focus = self.editor.read(cx).focus_handle(cx);
        for _ in 0..times {
            focus.dispatch_action(action, window, cx);
        }
    }

    /// Undoes or redoes whole changes.
    fn replay(
        &mut self,
        action: &dyn Action,
        times: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.text(cx);
        for _ in 0..times {
            self.press(action, 1, window, cx);
            let now = hash(&self.text(cx));
            let halfway = self
                .modal
                .as_ref()
                .is_some_and(|modal| modal.halfway.contains(&now));
            if halfway {
                self.press(action, 1, window, cx);
            }
        }
        // The editor selects what came back; Vim goes to where the text changed.
        let after = self.text(cx);
        self.editor.update(cx, |state, cx| {
            let at = first_change(&before, &after).unwrap_or(state.selected_range().start);
            state.set_selected_range(at..at, cx);
        });
    }

    /// Draws the block again after the text changed, which may have moved it.
    pub(super) fn redraw_block(&mut self, cx: &mut Context<Self>) {
        self.block.clear(cx);
        self.drawn_block = None;
        self.block_for = None;
        self.draw_block(cx);
    }

    /// Draws the cursor as a block, or takes the block away.
    pub(super) fn draw_block(&mut self, cx: &mut Context<Self>) {
        let state = self.editor.read(cx);
        let place = (state.selected_range(), state.cursor());
        if self.block_for.as_ref() == Some(&place) {
            return;
        }
        self.block_for = Some(place);
        let range = if self.modal.is_some() && self.document.is_some() {
            let text = self.text(cx);
            self.ask_vim(&text, cx, |vim, view| vim.block(view))
                .flatten()
        } else {
            None
        };
        let theme = cx.theme();
        let style = HighlightStyle {
            color: Some(theme.background),
            background_color: Some(theme.caret),
            ..HighlightStyle::default()
        };
        let block = range
            .filter(|range| !range.is_empty())
            .map(|range| TextDecoration::new(range, style));
        // Setting it redraws the editor, which asks for the block again.
        if block == self.drawn_block {
            return;
        }
        self.drawn_block.clone_from(&block);
        self.block.set(block.into_iter().collect(), cx);
    }

    pub(super) fn status_line(&self, cx: &App) -> Option<Div> {
        let (mode, detail) = self.modal.as_ref()?.status();
        let theme = cx.theme();
        Some(
            div()
                .h(px(26.))
                .flex_none()
                .flex()
                .items_center()
                .gap_3()
                .px(px(24.))
                .text_size(px(11.))
                .font_family(theme.mono_font_family.clone())
                .text_color(theme.muted_foreground)
                .child(mode)
                .child(div().flex_1().min_w_0().truncate().child(detail)),
        )
    }
}

/// Where two texts begin to differ, on a character of `after`.
fn first_change(before: &str, after: &str) -> Option<usize> {
    let mut same = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !after.is_char_boundary(same) {
        same -= 1;
    }
    (before != after).then_some(same)
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The key for Vim, or `None` if it is not one, such as a ⌘ shortcut.
fn key_of(keystroke: &Keystroke) -> Option<Key> {
    let held = keystroke.modifiers;
    if held.platform {
        return None;
    }
    let mut letters = keystroke.key.chars();
    let letter = letters.next().filter(|_| letters.next().is_none());
    if held.control {
        return letter
            .filter(|_| !held.alt && !held.shift)
            .map(|letter| Key::Ctrl(letter.to_ascii_lowercase()));
    }
    let named = match keystroke.key.as_str() {
        "escape" => Key::Escape,
        "enter" => Key::Enter,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "tab" => Key::Tab,
        "left" => Key::Left,
        "right" => Key::Right,
        "up" => Key::Up,
        "down" => Key::Down,
        "home" => Key::Home,
        "end" => Key::End,
        "space" => Key::Char(' '),
        _ => {
            // What the layout types, so that option-5 can be `[`.
            let typed = keystroke.key_char.as_deref().and_then(|typed| {
                let mut chars = typed.chars();
                chars.next().filter(|_| chars.next().is_none())
            });
            return typed
                .or(letter.map(|letter| {
                    if held.shift {
                        letter.to_ascii_uppercase()
                    } else {
                        letter
                    }
                }))
                .filter(|typed| !typed.is_control())
                .map(Key::Char);
        }
    };
    // Shift with these selects text, option moves by words: the editor's own keys.
    let plain = !held.alt && !held.shift || matches!(named, Key::Escape | Key::Char(_));
    plain.then_some(named)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(keys: &'static str) -> Option<Key> {
        key_of(&Keystroke::parse(keys).unwrap())
    }

    #[test]
    fn keystrokes_become_vim_keys() {
        assert_eq!(key("d"), Some(Key::Char('d')));
        assert_eq!(key("shift-g"), Some(Key::Char('G')));
        assert_eq!(key("space"), Some(Key::Char(' ')));
        assert_eq!(key("ctrl-r"), Some(Key::Ctrl('r')));
        assert_eq!(key("ctrl-["), Some(Key::Ctrl('[')));
        assert_eq!(key("escape"), Some(Key::Escape));
        assert_eq!(key("down"), Some(Key::Down));
    }

    #[test]
    fn other_shortcuts_stay_with_the_app_and_the_editor() {
        for keys in ["cmd-s", "cmd-left", "shift-left", "alt-right", "f5"] {
            assert_eq!(key(keys), None, "{keys}");
        }
    }

    #[test]
    fn a_change_is_found_on_a_character() {
        assert_eq!(first_change("one", "one"), None);
        assert_eq!(first_change("one two", "one 2"), Some(4));
        assert_eq!(first_change("one", "one two"), Some(3));
        // é and è share their first byte.
        assert_eq!(first_change("a\u{e9}", "a\u{e8}"), Some(1));
    }

    #[test]
    fn what_the_layout_types_wins() {
        let mut keystroke = Keystroke::parse("alt-5").unwrap();
        keystroke.key_char = Some("[".into());
        assert_eq!(key_of(&keystroke), Some(Key::Char('[')));
    }
}
