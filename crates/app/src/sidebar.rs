//! The list on the left: the inbox, then the files as a tree of folders and notes.
//!
//! The sidebar changes nothing in the vault. It emits what the user asked for,
//! because placing a note that is open must first save it.
//!
//! Element ids, for the glue and the tests:
//! - `section:inbox` and `section:files` on the section labels,
//! - `note:<path>` on every note row, in the inbox or in the tree,
//! - `folder:<path>` on a folder row (a click toggles it),
//! - `move:<path>` on the "Move to" button of an inbox row,
//! - `new-note` and `new-folder` on the Files buttons,
//! - `name-field` on the inline name field, `inbox-empty` and `files-empty` on
//!   the empty lines,
//! - `sidebar` on the list, which takes the keyboard.
//!
//! Keys, while the list has the keyboard: up and down (or k and j) move the
//! cursor; right (or l) opens a folder or goes to its first child; left (or h)
//! closes a folder or goes to its parent; enter opens a note or toggles a
//! folder; F2 or r renames; cmd-backspace deletes; n makes a note and shift-n a
//! folder in the cursor's folder.

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_virtual_list,
};
use gpui_kit::{
    AnyElement, App, AppContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Render,
    ScrollStrategy, SharedString, Size, StatefulInteractiveElement, Styled, Subscription,
    TestSupportExt as _, Window, div, prelude::FluentBuilder as _, px, size,
};
use neon_vault::{FolderPath, INBOX, InboxItem, Kind, NotePath};

use crate::{brand, library::Library};

/// A row of the tree that can be moved, renamed or deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Note(NotePath),
    Folder(FolderPath),
}

impl Item {
    /// The last part of the path. A note's name has no `.md`.
    fn name(&self) -> &str {
        match self {
            Item::Note(path) => path.name(),
            Item::Folder(path) => path.name(),
        }
    }
}

/// Names are as typed, trimmed and not empty. Who carries them out checks them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    Publications,
    Bookmarks,
    Skills,
    Factory,
    Settings,
    Open(NotePath),
    /// File a Factory card from a note.
    FileCard(NotePath),
    /// Attach a note to a Factory card.
    AttachToCard(NotePath),
    /// Make a note in a folder and open it.
    CreateNote {
        folder: FolderPath,
        name: String,
    },
    /// Make a folder in a folder, then move `place` into it if given.
    CreateFolder {
        folder: FolderPath,
        name: String,
        place: Option<Item>,
    },
    /// Move into another folder, keeping the name.
    Move {
        item: Item,
        to: FolderPath,
    },
    /// Rename in the same folder. A note's name has no `.md`.
    Rename {
        item: Item,
        name: String,
    },
    /// Move to the Trash.
    Delete(Item),
    /// Show in the Finder.
    Reveal(Item),
}

pub struct Sidebar {
    library: Entity<Library>,
    selected: Option<NotePath>,
    /// Folders the user opened. Folders that are gone are dropped on rebuild.
    open: BTreeSet<FolderPath>,
    /// The row the keyboard is on. Kept apart from the open note.
    cursor: Option<Item>,
    /// Whether the list had the keyboard at the last frame.
    focused: bool,
    /// Everything on screen, flattened. Rebuilt only by `rebuild`.
    rows: Vec<Row>,
    /// The height of each row, for the virtual list.
    sizes: Rc<Vec<Size<Pixels>>>,
    scroll: VirtualListScrollHandle,
    /// The inline name field, while one is open.
    field: Option<Field>,
    focus: FocusHandle,
    /// Redraws the list when it gains or loses the keyboard. Made on first draw.
    _focus_watch: Vec<Subscription>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    /// Redraws whenever `library` notifies. Relative times are refreshed once a
    /// minute.
    pub fn new(library: Entity<Library>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&library, |this, _, cx| this.rebuild(cx))
            .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MINUTE).await;
                if this.update(cx, |this, cx| this.rebuild(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        let mut sidebar = Self {
            library,
            selected: None,
            open: BTreeSet::new(),
            cursor: None,
            focused: false,
            rows: Vec::new(),
            sizes: Rc::new(Vec::new()),
            scroll: VirtualListScrollHandle::new(),
            field: None,
            focus: cx.focus_handle(),
            _focus_watch: Vec::new(),
        };
        sidebar.rebuild(cx);
        sidebar
    }

    /// Marks the open note, opens its folders, and scrolls to its row only if it
    /// is out of sight.
    pub fn select(&mut self, note: Option<NotePath>, cx: &mut Context<Self>) {
        let mut opened = false;
        if let Some(path) = &note {
            let folders = self.library.read(cx).folders();
            let mut folder = folder_of(path);
            while !folder.is_root() {
                if folders.binary_search(&folder).is_ok() {
                    opened |= self.open.insert(folder.clone());
                }
                folder = folder.parent().unwrap_or_default();
            }
        }
        self.selected = note;
        if opened {
            self.rebuild(cx);
        } else {
            cx.notify();
        }
        self.reveal_selected();
    }

    /// Shows the field that asks for a new note's name, and focuses it. The
    /// note goes in the cursor's folder, else the open note's, else the root.
    pub fn ask_note_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.target_folder(cx);
        self.open_field(Ask::Note(folder), window, cx);
    }

    /// Gives the list the keyboard, with the cursor on the open note if it was
    /// nowhere.
    pub fn take_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cursor_index().is_none() {
            self.cursor = self.selected.clone().map(Item::Note);
        }
        self.focus.focus(window, cx);
        self.reveal_cursor();
        cx.notify();
    }

    pub fn has_keyboard(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Puts the cursor on an item that was just made. The library may not list
    /// it yet.
    pub fn point_at(&mut self, item: Item, cx: &mut Context<Self>) {
        self.cursor = Some(item);
        cx.notify();
    }

    /// Keeps open folders open and the cursor in place after a move. Call it
    /// before the library is read again, which forgets folders that are gone.
    pub fn moved(&mut self, from: &Item, to: &Item, cx: &mut Context<Self>) {
        if let (Item::Folder(from), Item::Folder(to)) = (from, to) {
            self.open = std::mem::take(&mut self.open)
                .into_iter()
                .map(|folder| moved_path(&folder, from, to).unwrap_or(folder))
                .collect();
        }
        if self.cursor.as_ref() == Some(from) {
            self.cursor = Some(to.clone());
        }
        cx.notify();
    }

    /// The folder a new note or folder goes in: the cursor's folder, else the
    /// open note's, else the root. Never the Inbox, and never a folder that is
    /// gone, since its field would not be drawn.
    fn target_folder(&self, cx: &App) -> FolderPath {
        let item = self
            .cursor
            .clone()
            .or_else(|| self.selected.clone().map(Item::Note));
        let folder = match item {
            Some(Item::Folder(folder)) => folder,
            Some(Item::Note(path)) if !in_inbox(&path) => folder_of(&path),
            _ => return FolderPath::root(),
        };
        let folders = self.library.read(cx).folders();
        if folder.is_root() || folders.binary_search(&folder).is_ok() {
            folder
        } else {
            FolderPath::root()
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let library = self.library.read(cx);
        let folders = library.folders();
        self.open
            .retain(|folder| folder.is_root() || folders.binary_search(folder).is_ok());
        let ask = self.field.as_ref().map(|field| &field.ask);
        self.rows = build_rows(library, &self.open, ask, SystemTime::now());
        // What was being named is gone, or its folder is closed.
        if self.field.is_some() && !self.rows.iter().any(|row| matches!(row, Row::Field { .. })) {
            self.field = None;
        }
        self.sizes = Rc::new(
            self.rows
                .iter()
                .map(|row| size(px(0.), row.height()))
                .collect(),
        );
        cx.notify();
    }

    /// Opens or closes a folder.
    fn toggle(&mut self, folder: &FolderPath, cx: &mut Context<Self>) {
        if !self.open.remove(folder) {
            self.open.insert(folder.clone());
        }
        self.rebuild(cx);
    }

    fn reveal_selected(&self) {
        let Some(path) = &self.selected else { return };
        if let Some(index) = self
            .rows
            .iter()
            .position(|row| row.note_path() == Some(path))
        {
            self.reveal_index(index);
        }
    }

    /// Scrolls so the row at `index` is in view, if it is out of sight.
    fn reveal_index(&self, index: usize) {
        let Some(row) = self.sizes.get(index) else {
            return;
        };
        let scroll = self.scroll.base_handle();
        let top = self
            .sizes
            .iter()
            .take(index)
            .fold(px(0.), |sum, size| sum + size.height);
        let bottom = top + row.height;
        let shown_top = -scroll.offset().y;
        let shown_bottom = shown_top + scroll.bounds().size.height;
        if top < shown_top || bottom > shown_bottom {
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn reveal_cursor(&self) {
        if let Some(index) = self.cursor_index() {
            self.reveal_index(index);
        }
    }

    fn is_selected(&self, path: &NotePath) -> bool {
        self.selected.as_ref() == Some(path)
    }

    /// Whether the cursor is on `item` and the list has the keyboard.
    fn on_cursor(&self, item: &Item) -> bool {
        self.focused && self.cursor.as_ref() == Some(item)
    }

    /// Shows the inline field for `ask` in its place in the list, opening its
    /// folder, and focuses it.
    fn open_field(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(folder) = ask.folder().cloned()
            && !folder.is_root()
        {
            self.open.insert(folder);
        }
        let prefill = match &ask {
            Ask::Rename(item) => item.name().to_owned(),
            _ => String::new(),
        };
        let placeholder = ask.placeholder();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(prefill)
        });
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                this.on_field_event(input, event, window, cx);
            },
        );
        input.update(cx, |state, cx| {
            state.select_all(window, cx);
            state.focus(window, cx);
        });
        self.field = Some(Field {
            ask,
            input,
            _events: events,
        });
        self.rebuild(cx);
        if let Some(index) = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Field { .. }))
        {
            self.reveal_index(index);
        }
    }

    fn on_field_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Events from an input that has been closed are old news.
        if !self
            .field
            .as_ref()
            .is_some_and(|field| field.input == *input)
        {
            return;
        }
        match event {
            InputEvent::PressEnter { .. } => self.end_field(true, true, window, cx),
            InputEvent::Blur => self.end_field(true, false, window, cx),
            _ => {}
        }
    }

    /// Takes the field away. With `commit`, what it asks for is emitted, unless
    /// the name is blank or unchanged. `refocus` gives the keyboard back to the
    /// list, except after a note is made: the pane takes it then.
    fn end_field(
        &mut self,
        commit: bool,
        refocus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.field.take() else {
            return;
        };
        let name = text_of(&field.input, cx);
        let event = (commit && !name.is_empty() && !field.ask.unchanged(&name))
            .then(|| field.ask.event(name));
        let refocus = refocus && !matches!(event, Some(SidebarEvent::CreateNote { .. }));
        self.rebuild(cx);
        if refocus {
            self.focus.focus(window, cx);
        }
        if let Some(event) = event {
            cx.emit(event);
        }
    }

    /// Asks for `item` to move into `to`, unless it is there already or `to` is
    /// the item itself or inside it.
    fn move_into(&self, item: &Item, to: &FolderPath, cx: &mut Context<Self>) {
        if can_move(item, to) {
            cx.emit(SidebarEvent::Move {
                item: item.clone(),
                to: to.clone(),
            });
        }
    }

    /// Handles a key press while the list itself has the keyboard. Returns
    /// whether the key was used.
    fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.field.is_some() || !self.focus.is_focused(window) {
            return false;
        }
        let keys = event.keystroke.modifiers;
        let plain = !(keys.control || keys.alt || keys.platform || keys.shift || keys.function);
        let shift = keys.shift && !(keys.control || keys.alt || keys.platform || keys.function);
        match event.keystroke.key.as_str() {
            "up" | "k" if plain => self.step(false, cx),
            "down" | "j" if plain => self.step(true, cx),
            "right" | "l" if plain => self.expand(cx),
            "left" | "h" if plain => self.collapse(cx),
            "enter" if plain => self.activate(cx),
            "f2" | "r" if plain => self.rename_cursor(window, cx),
            "backspace"
                if if cfg!(target_os = "macos") {
                    keys.platform && !(keys.control || keys.alt || keys.shift)
                } else {
                    keys.control && !(keys.platform || keys.alt || keys.shift)
                } =>
            {
                self.delete_cursor(cx)
            }
            "delete" if plain => self.delete_cursor(cx),
            "n" if plain => self.ask_note_name(window, cx),
            "n" if shift => {
                let folder = self.target_folder(cx);
                self.open_field(
                    Ask::Folder {
                        folder,
                        place: None,
                    },
                    window,
                    cx,
                );
            }
            _ => return false,
        }
        true
    }

    /// Moves the cursor to the next (`down`) or previous row that can hold it.
    /// With no cursor, it starts at the top or the bottom.
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let len = self.rows.len();
        let found = match (self.cursor_index(), down) {
            (Some(at), true) => (at + 1..len).find(|&i| self.rows[i].selectable()),
            (Some(at), false) => (0..at).rev().find(|&i| self.rows[i].selectable()),
            (None, true) => (0..len).find(|&i| self.rows[i].selectable()),
            (None, false) => (0..len).rev().find(|&i| self.rows[i].selectable()),
        };
        if let Some(index) = found {
            self.move_cursor(index, cx);
        }
    }

    fn move_cursor(&mut self, index: usize, cx: &mut Context<Self>) {
        self.cursor = self.rows[index].item();
        self.reveal_index(index);
        cx.notify();
    }

    fn cursor_index(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        self.rows.iter().position(|row| row.is_item(cursor))
    }

    /// Right: opens a closed folder, or goes to the first child of an open one.
    fn expand(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.cursor_index() else {
            return;
        };
        let (path, depth, open) = match &self.rows[at] {
            Row::Folder { path, depth, open } => (path.clone(), *depth, *open),
            _ => return,
        };
        if !open {
            self.open.insert(path);
            self.rebuild(cx);
            self.reveal_cursor();
        } else if self
            .rows
            .get(at + 1)
            .is_some_and(|row| row.selectable() && row.depth() == Some(depth + 1))
        {
            self.move_cursor(at + 1, cx);
        }
    }

    /// Left: closes an open folder, or else goes to the folder above the cursor.
    fn collapse(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.cursor_index() else {
            return;
        };
        if let Row::Folder {
            path, open: true, ..
        } = &self.rows[at]
        {
            let path = path.clone();
            self.open.remove(&path);
            self.rebuild(cx);
            self.reveal_cursor();
            return;
        }
        let Some(depth) = self.rows[at].depth() else {
            return;
        };
        // The nearest row above with less depth is the folder that holds this one.
        let parent = (0..at)
            .rev()
            .find(|&i| self.rows[i].depth().is_some_and(|above| above < depth));
        if let Some(parent) = parent {
            self.move_cursor(parent, cx);
        }
    }

    /// Enter: opens a note, or toggles a folder.
    fn activate(&mut self, cx: &mut Context<Self>) {
        let Some(at) = self.cursor_index() else {
            return;
        };
        match &self.rows[at] {
            Row::Folder { path, .. } => {
                let path = path.clone();
                self.toggle(&path, cx);
            }
            Row::Inbox { path, .. } | Row::Note { path, .. } => {
                cx.emit(SidebarEvent::Open(path.clone()));
            }
            _ => {}
        }
    }

    fn rename_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.cursor.clone() {
            self.open_field(Ask::Rename(item), window, cx);
        }
    }

    fn delete_cursor(&self, cx: &mut Context<Self>) {
        if let Some(item) = self.cursor.clone() {
            cx.emit(SidebarEvent::Delete(item));
        }
    }

    /// A click on a folder row: the list takes the keyboard and the cursor, and
    /// the folder opens or closes.
    fn click_folder(&mut self, folder: &FolderPath, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.cursor = Some(Item::Folder(folder.clone()));
        self.toggle(folder, cx);
    }

    /// A click on a note row: the cursor moves to it and the pane opens it.
    fn click_note(&mut self, path: &NotePath, cx: &mut Context<Self>) {
        self.cursor = Some(Item::Note(path.clone()));
        cx.emit(SidebarEvent::Open(path.clone()));
        cx.notify();
    }

    fn rows_in(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        range
            .filter_map(|ix| self.rows.get(ix))
            .map(|row| {
                // The list sizes rows by their content, so each is told to fill it.
                let content = self.row(row, cx);
                div().w_full().px(px(6.)).child(content).into_any_element()
            })
            .collect()
    }

    fn row(&self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        match row {
            Row::Section {
                id,
                title,
                count,
                files,
            } => self.section(id, title, *count, *files, cx),
            Row::Empty { id, text } => empty_line(id, text, cx),
            Row::Inbox { path, meta } => self.inbox_row(path, meta, cx),
            Row::Folder { path, depth, open } => self.folder_row(path, *depth, *open, cx),
            Row::Note { path, depth } => self.note_row(path, *depth, cx),
            Row::Field { depth, tree } => self.field_row(*depth, *tree, cx),
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = self
            .library
            .read(cx)
            .vault()
            .root()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        div()
            .h(px(40.))
            .window_control_area(gpui_kit::WindowControlArea::Drag)
            .px(px(12.))
            .when(cfg!(target_os = "macos"), |row| row.pl(px(80.)))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .child(gpui_kit::img("neon.svg").size(px(24.)).flex_none())
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(folder),
            )
    }

    /// A section label. The Files one has the buttons that make notes and
    /// folders, and takes drops into the root.
    fn section(
        &self,
        id: &'static str,
        title: &'static str,
        count: Option<usize>,
        files: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, drop) = (theme.muted_foreground, theme.drop_target);
        let (pill, pill_text) = (theme.sidebar_accent, theme.sidebar_accent_foreground);
        let label = div().flex().child(title).items_center().gap_2().when_some(
            count.filter(|&count| count > 0),
            |row, count| {
                row.child(
                    div()
                        .px(px(6.))
                        .rounded_full()
                        .bg(pill)
                        .text_color(pill_text)
                        .child(count.to_string()),
                )
            },
        );
        let buttons = div()
            .flex()
            .gap_1()
            .child(
                Button::new("new-note")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::FilePlus)
                    .tooltip(if cfg!(target_os = "macos") {
                        "New note (⌘N)"
                    } else {
                        "New note (Ctrl+N)"
                    })
                    .accessibility_label("New note")
                    .text_color(muted)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.ask_note_name(window, cx);
                    })),
            )
            .child(
                Button::new("new-folder")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::FolderPlus)
                    .tooltip("New folder")
                    .accessibility_label("New folder")
                    .text_color(muted)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let folder = this.target_folder(cx);
                        this.open_field(
                            Ask::Folder {
                                folder,
                                place: None,
                            },
                            window,
                            cx,
                        );
                    })),
            );
        div()
            .id(id)
            .test_support()
            .h(px(SECTION_HEIGHT))
            .w_full()
            .px(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(muted)
            .child(label)
            .when(!files, |row| {
                row.cursor_pointer()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::Publications)))
            })
            .when(files, |row| {
                row.child(buttons)
                    .drag_over::<DraggedItem>(move |style, dragged, _, _| {
                        if can_move(&dragged.item, &FolderPath::root()) {
                            style.bg(drop)
                        } else {
                            style
                        }
                    })
                    .on_drop(cx.listener(|this, dragged: &DraggedItem, _, cx| {
                        this.move_into(&dragged.item, &FolderPath::root(), cx);
                    }))
            })
            .into_any_element()
    }

    /// The part shared by every row: id, colours, the cursor ring, a click that
    /// is added by the caller, and the indent for its depth in the tree.
    #[allow(clippy::too_many_arguments)]
    fn frame(
        &self,
        id: String,
        aria: String,
        height: f32,
        depth: usize,
        selected: bool,
        cursor: bool,
        cx: &mut Context<Self>,
    ) -> impl Styled + StatefulInteractiveElement + ParentElement + IntoElement + use<> {
        let theme = cx.theme();
        let (hover, selected_bg, accent_text, ring) = (
            theme.muted,
            theme.sidebar_accent,
            theme.sidebar_accent_foreground,
            theme.ring,
        );
        // A border is always there, so the ring does not move the text.
        let edge = if cursor { ring } else { ring.opacity(0.) };
        div()
            .id(id)
            .test_support()
            .aria_label(aria)
            .group(GROUP)
            .w_full()
            .h(px(height))
            .pl(px(8. + INDENT * depth as f32))
            .pr(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(edge)
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .when(!selected, |row| row.hover(move |style| style.bg(hover)))
            .when(selected, |row| row.bg(selected_bg).text_color(accent_text))
    }

    fn folder_row(
        &self,
        path: &FolderPath,
        depth: usize,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item = Item::Folder(path.clone());
        let cursor = self.on_cursor(&item);
        let drop = cx.theme().drop_target;
        let (click, target, dropped) = (path.clone(), path.clone(), path.clone());
        let payload = DraggedItem {
            item: item.clone(),
            name: SharedString::from(path.name().to_owned()),
        };
        let menu = self.row_menu(item, false, cx);
        let chevron = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let icon = if open {
            IconName::FolderOpen
        } else {
            IconName::Folder
        };
        self.frame(
            format!("folder:{path}"),
            format!("Folder {path}"),
            ROW_HEIGHT,
            depth,
            false,
            cursor,
            cx,
        )
        .drag_over::<DraggedItem>(move |style, dragged, _, _| {
            if can_move(&dragged.item, &target) {
                style.bg(drop)
            } else {
                style
            }
        })
        .on_drop(cx.listener(move |this, dragged: &DraggedItem, _, cx| {
            this.move_into(&dragged.item, &dropped, cx);
        }))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.click_folder(&click, window, cx);
        }))
        .on_drag(payload, |payload: &DraggedItem, _, _, cx| {
            cx.new(|_| DragPreview(payload.name.clone()))
        })
        .child(glyph_slot(Some(chevron)))
        .child(glyph_slot(Some(icon)))
        .child(name_text(path.name()))
        .context_menu(menu)
        .into_any_element()
    }

    /// A note in the tree. A drop on it puts the dropped item in its folder.
    fn note_row(&self, path: &NotePath, depth: usize, cx: &mut Context<Self>) -> AnyElement {
        let item = Item::Note(path.clone());
        let selected = self.is_selected(path);
        let cursor = self.on_cursor(&item);
        let drop = cx.theme().drop_target;
        let folder = folder_of(path);
        let (target, dropped) = (folder.clone(), folder);
        let (click, payload) = (
            path.clone(),
            DraggedItem {
                item: item.clone(),
                name: SharedString::from(path.name().to_owned()),
            },
        );
        let menu = self.row_menu(item, false, cx);
        self.frame(
            format!("note:{path}"),
            path.as_str().to_owned(),
            ROW_HEIGHT,
            depth,
            selected,
            cursor,
            cx,
        )
        .drag_over::<DraggedItem>(move |style, dragged, _, _| {
            if can_move(&dragged.item, &target) {
                style.bg(drop)
            } else {
                style
            }
        })
        .on_drop(cx.listener(move |this, dragged: &DraggedItem, _, cx| {
            this.move_into(&dragged.item, &dropped, cx);
        }))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.click_note(&click, cx);
        }))
        .on_drag(payload, |payload: &DraggedItem, _, _, cx| {
            cx.new(|_| DragPreview(payload.name.clone()))
        })
        .child(glyph_slot(None))
        // It opens in a window of its own, so it does not look like a note.
        .child(glyph_slot(kind_icon(path)))
        .child(name_text(path.name()))
        .context_menu(menu)
        .into_any_element()
    }

    /// A note in the inbox: its name, who published it and when, and a button
    /// that opens the "Move to" choice.
    fn inbox_row(&self, path: &NotePath, meta: &str, cx: &mut Context<Self>) -> AnyElement {
        let item = Item::Note(path.clone());
        let selected = self.is_selected(path);
        let cursor = self.on_cursor(&item);
        let muted = cx.theme().muted_foreground;
        let payload = DraggedItem {
            item: item.clone(),
            name: SharedString::from(path.name().to_owned()),
        };
        let click = path.clone();
        let menu = self.row_menu(item, true, cx);
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(path.name().to_owned()),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(muted)
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(meta.to_owned()),
            );
        let slot = div().flex_none().child(self.move_button(path, cx));
        let slot = if selected {
            slot
        } else {
            slot.invisible().group_hover(GROUP, |style| style.visible())
        };
        self.frame(
            format!("note:{path}"),
            path.as_str().to_owned(),
            INBOX_HEIGHT,
            0,
            selected,
            cursor,
            cx,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.click_note(&click, cx);
        }))
        .on_drag(payload, |payload: &DraggedItem, _, _, cx| {
            cx.new(|_| DragPreview(payload.name.clone()))
        })
        .child(text)
        .child(slot)
        .context_menu(menu)
        .into_any_element()
    }

    /// The field that names something, in the list where that thing goes.
    /// The field sits where a name would, so its text lines up with the names.
    fn field_row(&self, depth: usize, tree: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(field) = self.field.as_ref() else {
            return div().into_any_element();
        };
        let columns = if tree { 2. * (GLYPH + GAP) } else { 0. };
        div()
            .h(px(FIELD_HEIGHT))
            .w_full()
            .pl(px(8. + INDENT * depth as f32 + columns))
            .pr(px(8.))
            .flex()
            .items_center()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.end_field(false, true, window, cx);
                }
            }))
            .child(
                Input::new(&field.input)
                    .id("name-field")
                    .aria_label(field.ask.placeholder()),
            )
            .into_any_element()
    }

    fn move_button(&self, path: &NotePath, cx: &Context<Self>) -> impl IntoElement {
        Button::new(format!("move:{path}"))
            .ghost()
            .xsmall()
            .icon(IconName::Ellipsis)
            .tooltip("Move to")
            .accessibility_label("Move to")
            .dropdown_menu(self.move_menu(Item::Note(path.clone()), cx))
    }

    /// The menu of a row: what the item can do, with "Move to" among it.
    fn row_menu(
        &self,
        item: Item,
        inbox: bool,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let (sidebar, library) = (cx.entity(), self.library.clone());
        move |menu, window, cx| row_items(menu, &sidebar, &library, &item, inbox, window, cx)
    }

    /// The menu of the inbox button: only the "Move to" choices.
    fn move_menu(
        &self,
        item: Item,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let (sidebar, library) = (cx.entity(), self.library.clone());
        move |menu, _, cx| {
            let menu = menu.scrollable(true).max_h(px(MENU_HEIGHT));
            move_items(menu, &sidebar, &library, &item, cx)
        }
    }
}

/// A button below the files that opens a page.
fn page_button(id: &'static str, label: &'static str, icon: impl Into<Icon>) -> Button {
    // The label takes the rest of the row, so the buttons start at the left.
    Button::new(id)
        .ghost()
        .small()
        .w_full()
        .icon(icon.into())
        .accessibility_label(label)
        .child(div().flex_1().child(label))
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self._focus_watch.is_empty() {
            self.watch_focus(window, cx);
        }
        self.focused = self.focus.is_focused(window);
        let theme = cx.theme();
        let (background, foreground) = (theme.sidebar, theme.sidebar_foreground);
        let list = v_virtual_list(
            cx.entity(),
            "sidebar-rows",
            self.sizes.clone(),
            |this, range, _, cx| this.rows_in(range, cx),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0();
        div()
            .id("sidebar")
            .test_support()
            .track_focus(&self.focus)
            .key_context("Sidebar")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.on_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(background)
            .text_color(foreground)
            .text_size(px(13.))
            .child(self.header(cx))
            .child(list)
            .child(
                div()
                    .p_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        page_button("publications", "Publications", IconName::Globe).on_click(
                            cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::Publications)),
                        ),
                    )
                    .child(
                        page_button(
                            "factory",
                            "Factory",
                            brand::product(brand::FACTORY, 14., cx),
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::Factory))),
                    )
                    .child(
                        page_button(
                            "bookmarks",
                            "Bookmarks",
                            brand::product(brand::LINKS, 14., cx),
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::Bookmarks))),
                    )
                    .child(
                        page_button("skills", "Skills", IconName::FileText)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::Skills))),
                    )
                    .child(
                        page_button("settings", "Settings", IconName::Settings)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::Settings))),
                    ),
            )
    }
}

impl Sidebar {
    /// Redraws the list when the keyboard moves into or out of it, so the cursor
    /// ring follows.
    fn watch_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (gained, lost) = (cx.entity().downgrade(), cx.entity().downgrade());
        let gained = window.on_focus_in(&self.focus, cx, move |_, cx| {
            gained.update(cx, |_, cx| cx.notify()).ok();
        });
        let lost = window.on_focus_out(&self.focus, cx, move |_, _, cx| {
            lost.update(cx, |_, cx| cx.notify()).ok();
        });
        self._focus_watch = vec![gained, lost];
    }
}

/// What the inline field is for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ask {
    /// A note's name, in this folder.
    Note(FolderPath),
    /// A folder's name, in this folder. `place` moves an item into it once it is
    /// made.
    Folder {
        folder: FolderPath,
        place: Option<Item>,
    },
    /// A new name for this item.
    Rename(Item),
}

impl Ask {
    /// The folder the field's new thing goes in, if it makes one.
    fn folder(&self) -> Option<&FolderPath> {
        match self {
            Ask::Note(folder) | Ask::Folder { folder, .. } => Some(folder),
            Ask::Rename(_) => None,
        }
    }

    fn placeholder(&self) -> &'static str {
        match self {
            Ask::Note(_) => "Note name",
            Ask::Folder { .. } => "Folder name",
            Ask::Rename(_) => "Name",
        }
    }

    /// Whether renaming to `name` would change nothing.
    fn unchanged(&self, name: &str) -> bool {
        matches!(self, Ask::Rename(item) if item.name() == name)
    }

    /// What submitting `name` asks for.
    fn event(self, name: String) -> SidebarEvent {
        match self {
            Ask::Note(folder) => SidebarEvent::CreateNote { folder, name },
            Ask::Folder { folder, place } => SidebarEvent::CreateFolder {
                folder,
                name,
                place,
            },
            Ask::Rename(item) => SidebarEvent::Rename { item, name },
        }
    }
}

struct Field {
    ask: Ask,
    input: Entity<InputState>,
    _events: Subscription,
}

/// An item being dragged. Dropped on a folder, it moves into that folder.
#[derive(Clone)]
struct DraggedItem {
    item: Item,
    name: SharedString,
}

/// What a menu item does.
#[derive(Clone)]
enum Choice {
    Ask(Ask),
    Emit(SidebarEvent),
    Move(Item, FolderPath),
}

/// A click handler for a menu item that does `choice`.
fn choose(
    sidebar: &Entity<Sidebar>,
    choice: Choice,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let sidebar = sidebar.clone();
    move |_, window, cx| {
        sidebar.update(cx, |this, cx| match choice.clone() {
            Choice::Ask(ask) => this.open_field(ask, window, cx),
            Choice::Emit(event) => cx.emit(event),
            Choice::Move(item, to) => this.move_into(&item, &to, cx),
        });
    }
}

fn entry(
    label: &'static str,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .accessibility_label(label)
        .on_click(handler)
}

/// The items of a row's menu. The inbox has "Move to" first; a folder has its
/// new note and folder first.
fn row_items(
    menu: PopupMenu,
    sidebar: &Entity<Sidebar>,
    library: &Entity<Library>,
    item: &Item,
    inbox: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let mut menu = menu;
    if let Item::Folder(folder) = item {
        let new_note = Choice::Ask(Ask::Note(folder.clone()));
        let new_folder = Choice::Ask(Ask::Folder {
            folder: folder.clone(),
            place: None,
        });
        menu = menu
            .item(entry("New note", choose(sidebar, new_note)))
            .item(entry("New folder", choose(sidebar, new_folder)))
            .separator();
    }
    let rename = entry(
        "Rename",
        choose(sidebar, Choice::Ask(Ask::Rename(item.clone()))),
    );
    if inbox {
        menu = move_to(menu, sidebar, library, item, window, cx).item(rename);
    } else {
        menu = menu.item(rename);
        menu = move_to(menu, sidebar, library, item, window, cx);
    }
    if let Item::Note(note) = item {
        let file = SidebarEvent::FileCard(note.clone());
        let attach = SidebarEvent::AttachToCard(note.clone());
        menu = menu
            .separator()
            .item(entry(
                "File Factory card",
                choose(sidebar, Choice::Emit(file)),
            ))
            .item(entry(
                "Attach to Factory card…",
                choose(sidebar, Choice::Emit(attach)),
            ));
    }
    let reveal = entry(
        "Reveal in Finder",
        choose(sidebar, Choice::Emit(SidebarEvent::Reveal(item.clone()))),
    );
    menu = menu.item(reveal);
    if matches!(item, Item::Folder(_)) {
        menu = menu.separator();
    }
    let trash = entry(
        "Move to Trash",
        choose(sidebar, Choice::Emit(SidebarEvent::Delete(item.clone()))),
    );
    menu.item(trash)
}

/// A "Move to" submenu, scrollable when there are many folders.
fn move_to(
    menu: PopupMenu,
    sidebar: &Entity<Sidebar>,
    library: &Entity<Library>,
    item: &Item,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let (sidebar, library, item) = (sidebar.clone(), library.clone(), item.clone());
    menu.submenu("Move to", window, cx, move |menu, _, cx| {
        let menu = menu.scrollable(true).max_h(px(MENU_HEIGHT));
        move_items(menu, &sidebar, &library, &item, cx)
    })
}

/// The "Move to" choices: the top level, each folder the item may go to, then
/// "New folder…", which makes a folder at the top and moves the item into it.
fn move_items(
    menu: PopupMenu,
    sidebar: &Entity<Sidebar>,
    library: &Entity<Library>,
    item: &Item,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let targets: Vec<FolderPath> = {
        let library = library.read(cx);
        std::iter::once(FolderPath::root())
            .chain(library.folders().iter().cloned())
            .filter(|to| can_move(item, to))
            .collect()
    };
    let mut menu = menu;
    for to in targets {
        let label = if to.is_root() {
            "Top level".to_owned()
        } else {
            to.as_str().to_owned()
        };
        let handler = choose(sidebar, Choice::Move(item.clone(), to));
        menu = menu.item(
            PopupMenuItem::new(label.clone())
                .accessibility_label(label)
                .on_click(handler),
        );
    }
    let new_folder = Choice::Ask(Ask::Folder {
        folder: FolderPath::root(),
        place: Some(item.clone()),
    });
    menu.separator()
        .item(entry("New folder…", choose(sidebar, new_folder)))
}

/// Whether `item` may move into `to`: not into the folder it is in already, and
/// a folder not into itself or anything inside it.
fn can_move(item: &Item, to: &FolderPath) -> bool {
    match item {
        Item::Note(path) => path.folder() != to.as_str(),
        Item::Folder(folder) => folder.parent().as_ref() != Some(to) && !folder.holds(to.as_str()),
    }
}

/// Where `folder` is after `from` became `to`. `None` if it did not move.
fn moved_path(folder: &FolderPath, from: &FolderPath, to: &FolderPath) -> Option<FolderPath> {
    if !from.holds(folder.as_str()) {
        return None;
    }
    let rest = &folder.as_str()[from.as_str().len()..];
    FolderPath::new(format!("{to}{rest}")).ok()
}

/// The folder a note is in.
fn folder_of(path: &NotePath) -> FolderPath {
    FolderPath::new(path.folder()).unwrap_or_default()
}

pub(crate) fn in_inbox(path: &NotePath) -> bool {
    FolderPath::new(INBOX).is_ok_and(|inbox| inbox.holds(path.as_str()))
}

fn text_of(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_owned()
}

/// One line of the list. The list is `Vec<Row>`; the virtual list draws only the
/// rows in view.
enum Row {
    Section {
        id: &'static str,
        title: &'static str,
        count: Option<usize>,
        /// The Files section, which has buttons and takes drops.
        files: bool,
    },
    /// A muted line that says why there is nothing below.
    Empty {
        id: &'static str,
        text: &'static str,
    },
    Inbox {
        path: NotePath,
        meta: String,
    },
    Folder {
        path: FolderPath,
        depth: usize,
        open: bool,
    },
    Note {
        path: NotePath,
        depth: usize,
    },
    /// The inline name field, in place of the row it names or at the top of the
    /// folder it makes something in. `tree` is false for an inbox row, whose
    /// name is not in the tree's columns.
    Field {
        depth: usize,
        tree: bool,
    },
}

impl Row {
    fn height(&self) -> Pixels {
        match self {
            Row::Section { .. } => px(SECTION_HEIGHT),
            Row::Inbox { .. } => px(INBOX_HEIGHT),
            Row::Field { .. } => px(FIELD_HEIGHT),
            Row::Empty { .. } | Row::Folder { .. } | Row::Note { .. } => px(ROW_HEIGHT),
        }
    }

    fn note_path(&self) -> Option<&NotePath> {
        match self {
            Row::Inbox { path, .. } | Row::Note { path, .. } => Some(path),
            _ => None,
        }
    }

    /// The item the row shows, if it is one the cursor can be on.
    fn item(&self) -> Option<Item> {
        match self {
            Row::Inbox { path, .. } | Row::Note { path, .. } => Some(Item::Note(path.clone())),
            Row::Folder { path, .. } => Some(Item::Folder(path.clone())),
            _ => None,
        }
    }

    fn is_item(&self, item: &Item) -> bool {
        match (self, item) {
            (Row::Inbox { path, .. } | Row::Note { path, .. }, Item::Note(target)) => {
                path == target
            }
            (Row::Folder { path, .. }, Item::Folder(target)) => path == target,
            _ => false,
        }
    }

    /// Whether the cursor can stop on the row.
    fn selectable(&self) -> bool {
        self.item().is_some()
    }

    /// How deep a tree row is: 0 at the top of the Files tree.
    fn depth(&self) -> Option<usize> {
        match self {
            Row::Folder { depth, .. } | Row::Note { depth, .. } | Row::Field { depth, .. } => {
                Some(*depth)
            }
            _ => None,
        }
    }
}

/// Each folder's child folders and notes, found once, so that no row needs a
/// search. Each group is sorted by name, ignoring case.
#[derive(Default)]
struct Groups<'a> {
    folders: HashMap<&'a str, Vec<&'a FolderPath>>,
    notes: HashMap<&'a str, Vec<&'a NotePath>>,
}

impl<'a> Groups<'a> {
    fn new(library: &'a Library) -> Self {
        let mut groups = Groups::default();
        for folder in library.folders() {
            groups
                .folders
                .entry(parent_of(folder.as_str()))
                .or_default()
                .push(folder);
        }
        for note in library.notes() {
            groups.notes.entry(note.folder()).or_default().push(note);
        }
        for folders in groups.folders.values_mut() {
            folders.sort_by_cached_key(|folder| by_name(folder.name(), folder.as_str()));
        }
        for notes in groups.notes.values_mut() {
            notes.sort_by_cached_key(|note| by_name(note.name(), note.as_str()));
        }
        groups
    }
}

fn by_name(name: &str, path: &str) -> (String, String) {
    (name.to_lowercase(), path.to_owned())
}

/// The folder a folder path is in, as text. The root is `""`.
fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(up, _)| up)
}

fn renames(ask: Option<&Ask>, item: &Item) -> bool {
    matches!(ask, Some(Ask::Rename(target)) if target == item)
}

fn build_rows(
    library: &Library,
    open: &BTreeSet<FolderPath>,
    ask: Option<&Ask>,
    now: SystemTime,
) -> Vec<Row> {
    let mut rows = Vec::new();
    let inbox = library.inbox();
    rows.push(Row::Section {
        id: "section:inbox",
        title: "Inbox",
        count: Some(inbox.len()),
        files: false,
    });
    if inbox.is_empty() {
        rows.push(Row::Empty {
            id: "inbox-empty",
            text: "Nothing new.",
        });
    }
    for item in inbox {
        let path = item.path.clone();
        if renames(ask, &Item::Note(path.clone())) {
            rows.push(Row::Field {
                depth: 0,
                tree: false,
            });
        } else {
            rows.push(Row::Inbox {
                path,
                meta: inbox_meta(item, now),
            });
        }
    }

    rows.push(Row::Section {
        id: "section:files",
        title: "Files",
        count: None,
        files: true,
    });
    let groups = Groups::new(library);
    let before = rows.len();
    walk(&groups, "", 0, open, ask, &mut rows);
    if rows.len() == before {
        rows.push(Row::Empty {
            id: "files-empty",
            text: "No notes yet.",
        });
    }
    rows
}

/// Adds the rows inside `folder` (`""` is the root), at `depth`. Only open
/// folders are walked into, so a closed folder costs one row.
fn walk(
    groups: &Groups<'_>,
    folder: &str,
    depth: usize,
    open: &BTreeSet<FolderPath>,
    ask: Option<&Ask>,
    rows: &mut Vec<Row>,
) {
    if ask
        .and_then(Ask::folder)
        .is_some_and(|target| target.as_str() == folder)
    {
        rows.push(Row::Field { depth, tree: true });
    }
    for &sub in groups.folders.get(folder).into_iter().flatten() {
        let is_open = open.contains(sub);
        if renames(ask, &Item::Folder(sub.clone())) {
            rows.push(Row::Field { depth, tree: true });
        } else {
            rows.push(Row::Folder {
                path: sub.clone(),
                depth,
                open: is_open,
            });
        }
        // An open folder still shows its children while it is renamed.
        if is_open {
            walk(groups, sub.as_str(), depth + 1, open, ask, rows);
        }
    }
    for &note in groups.notes.get(folder).into_iter().flatten() {
        if renames(ask, &Item::Note(note.clone())) {
            rows.push(Row::Field { depth, tree: true });
        } else {
            rows.push(Row::Note {
                path: note.clone(),
                depth,
            });
        }
    }
}

pub(crate) fn inbox_meta(item: &InboxItem, now: SystemTime) -> String {
    let when = ago(item.arrived, now);
    match item.provenance.as_ref().map(|known| known.agent.trim()) {
        Some(agent) if !agent.is_empty() => format!("{agent} · {when}"),
        _ => when,
    }
}

/// The icon of a document that opens in a window of its own.
fn kind_icon(path: &NotePath) -> Option<IconName> {
    match path.kind() {
        Kind::Markdown | Kind::Typst | Kind::Latex => None,
        Kind::Html => Some(IconName::Globe),
        Kind::Pdf => Some(IconName::FileText),
    }
}

/// A row's content in the tree: a chevron or an icon, or the same space empty
/// so that names line up.
fn glyph_slot(icon: Option<IconName>) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(GLYPH))
        .flex()
        .items_center()
        .justify_center()
        .when_some(icon, |slot, icon| {
            slot.child(gpui_kit::component::Icon::new(icon).small())
        })
}

fn name_text(name: &str) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .child(name.to_owned())
}

fn empty_line(id: &'static str, text: &'static str, cx: &mut Context<Sidebar>) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .h(px(ROW_HEIGHT))
        .w_full()
        .px(px(8.))
        .flex()
        .items_center()
        .text_size(px(11.))
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

/// What the drag shows under the pointer.
struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_size(px(13.))
            .child(self.0.clone())
    }
}

const MINUTE: Duration = Duration::from_secs(60);
const GROUP: &str = "note-row";
const SECTION_HEIGHT: f32 = 30.;
const ROW_HEIGHT: f32 = 28.;
const INBOX_HEIGHT: f32 = 46.;
const FIELD_HEIGHT: f32 = 34.;
/// How far each level of the tree is indented.
const INDENT: f32 = 14.;
/// The width of the chevron and icon columns.
const GLYPH: f32 = 14.;
/// The space between the columns of a row (`gap_1`).
const GAP: f32 = 4.;
/// The tallest a "Move to" menu gets before it scrolls.
const MENU_HEIGHT: f32 = 320.;

/// The text of a moment `elapsed` seconds ago, as the inbox shows it. `now`
/// decides whether a date needs its year.
pub fn ago(arrived: SystemTime, now: SystemTime) -> String {
    let elapsed = unix_seconds(now) - unix_seconds(arrived);
    if elapsed < 60 {
        return "just now".to_owned();
    }
    let minutes = elapsed / 60;
    if minutes < 60 {
        return format!("{minutes} min ago");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours} h ago");
    }
    match hours / 24 {
        1 => "yesterday".to_owned(),
        days @ 2..=6 => format!("{days} days ago"),
        _ => date_text(arrived, now),
    }
}

/// `3 Dec`, or `3 Dec 2025` when `now` is in another year.
fn date_text(arrived: SystemTime, now: SystemTime) -> String {
    let (year, month, day) = civil_date(unix_seconds(arrived).div_euclid(86_400));
    let (now_year, _, _) = civil_date(unix_seconds(now).div_euclid(86_400));
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS[(month - 1) as usize];
    if year == now_year {
        format!("{day} {month}")
    } else {
        format!("{day} {month} {year}")
    }
}

fn unix_seconds(time: SystemTime) -> i64 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

/// The UTC calendar date of `days` after 1970-01-01, as (year, month 1-12, day).
/// Howard Hinnant's `civil_from_days`.
fn civil_date(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_based = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_based + 2) / 5 + 1;
    let month = if march_based < 10 {
        march_based + 3
    } else {
        march_based - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        fs,
        rc::Rc,
        time::{Duration, Instant, SystemTime},
    };

    use gpui_kit::{
        AnyWindowHandle, App, MouseButton, TestAppContext, Window,
        base::Root,
        test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
    };
    use neon_vault::{Format, NewAsset, Vault};
    use tempfile::TempDir;

    use super::*;

    /// 2025-12-03 00:00 UTC.
    const DEC_3_2025: u64 = 1_764_720_000;
    const HOUR: u64 = 3_600;
    const DAY: u64 = 24 * HOUR;

    type Events = Rc<RefCell<Vec<SidebarEvent>>>;

    struct Mounted {
        window: AnyWindowHandle,
        library: Entity<Library>,
        sidebar: Entity<Sidebar>,
        events: Events,
    }

    fn vault_dir() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    fn vault(dir: &TempDir) -> Vault {
        Vault::open(dir.path()).unwrap()
    }

    fn publish(dir: &TempDir, title: &str, agent: &str) -> NotePath {
        let asset = NewAsset {
            format: Format::Markdown,
            title: title.into(),
            body: "Body.\n".into(),
            agent: agent.into(),
            sources: Vec::new(),
        };
        vault(dir).publish(&asset).unwrap().0
    }

    fn write(dir: &TempDir, path: &str) -> NotePath {
        let path = NotePath::new(path).unwrap();
        vault(dir).create(&path, "Text.\n").unwrap();
        path
    }

    /// Makes a folder. The vault's own folder making is not written yet.
    fn folder(dir: &TempDir, path: &str) -> FolderPath {
        fs::create_dir_all(dir.path().join(path)).unwrap();
        FolderPath::new(path).unwrap()
    }

    fn mount(cx: &mut TestAppContext, dir: &TempDir) -> Mounted {
        let library = Library::open(dir.path()).unwrap();
        let library = cx.update(|cx| cx.new(|_| library));
        let mut sidebar = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| Sidebar::new(library.clone(), window, cx));
            sidebar = Some(view.clone());
            Root::new(view, window, cx)
        });
        let sidebar = sidebar.expect("the window ran its builder");
        let events: Events = Rc::default();
        let sink = Rc::clone(&events);
        cx.update(|cx| {
            cx.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                sink.borrow_mut().push(event.clone());
            })
            .detach();
        });
        Mounted {
            window: window.into(),
            library,
            sidebar,
            events,
        }
    }

    /// Draws a frame, then runs `step` against the window.
    fn act(
        cx: &mut TestAppContext,
        window: AnyWindowHandle,
        step: impl FnOnce(&mut Window, &mut App),
    ) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            step(window, cx);
        })
        .unwrap();
    }

    /// Clicks the one element with this accessibility label, at its centre.
    fn click_label(window: &mut Window, label: &str, cx: &mut App) {
        let at = window.find_by_label(label).bounds().center();
        window.pointer_down(at, MouseButton::Left, cx);
        window.pointer_up(at, MouseButton::Left, cx);
    }

    /// Clicks the last element with this label: the menu's, which is drawn last.
    fn click_menu(window: &mut Window, label: &str, cx: &mut App) {
        let found = window.find_all_by_label(label);
        let at = found
            .last()
            .unwrap_or_else(|| panic!("no menu item {label:?}"))
            .bounds()
            .center();
        window.pointer_down(at, MouseButton::Left, cx);
        window.pointer_up(at, MouseButton::Left, cx);
    }

    fn reload(cx: &mut TestAppContext, library: &Entity<Library>) {
        cx.update(|cx| {
            library.update(cx, |library, cx| {
                library.refresh().unwrap();
                cx.notify();
            });
        });
    }

    /// Presses the move button of an inbox row, which shows only while hovered.
    fn press_move_button(cx: &mut TestAppContext, window: AnyWindowHandle, path: &NotePath) {
        let row = format!("note:{path}");
        act(cx, window, |w, cx| w.hover(row, cx));
        let button = format!("move:{path}");
        act(cx, window, |w, cx| w.click(button, cx));
    }

    /// Tells the open name field that it lost the keyboard, as its input does
    /// when focus moves away. The harness does not report that focus move, so
    /// the event is sent directly.
    fn blur(cx: &mut TestAppContext, input: &Entity<InputState>) {
        cx.update(|cx| {
            input.update(cx, |_, cx| cx.emit(InputEvent::Blur));
        });
    }

    /// The input of the open name field.
    fn field_input(cx: &mut TestAppContext, mounted: &Mounted) -> Entity<InputState> {
        cx.read(|cx| {
            let sidebar = mounted.sidebar.read(cx);
            sidebar.field.as_ref().map(|field| field.input.clone())
        })
        .expect("a name field is open")
    }

    /// Clicks a folder row: it opens or closes, and the list takes the keyboard.
    fn click_folder_row(cx: &mut TestAppContext, window: AnyWindowHandle, path: &str) {
        let id = format!("folder:{path}");
        act(cx, window, |w, cx| w.click(id, cx));
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// The cursor, as the sidebar has it now.
    fn cursor(cx: &mut TestAppContext, mounted: &Mounted) -> Option<Item> {
        cx.read(|cx| mounted.sidebar.read(cx).cursor.clone())
    }

    /// The open folders, as the sidebar has them now.
    fn opened(cx: &mut TestAppContext, mounted: &Mounted) -> Vec<String> {
        cx.read(|cx| {
            mounted
                .sidebar
                .read(cx)
                .open
                .iter()
                .map(|folder| folder.as_str().to_owned())
                .collect()
        })
    }

    /// The text of the open name field.
    fn field_text(cx: &mut TestAppContext, mounted: &Mounted) -> Option<String> {
        cx.read(|cx| {
            let sidebar = mounted.sidebar.read(cx);
            sidebar
                .field
                .as_ref()
                .map(|field| text_of(&field.input, cx))
        })
    }

    /// A vault with `A/` (holding `A/B/` and `A/n1.md`), a sibling `C/`, and
    /// `r.md` at the top. Nothing is open.
    fn tree(dir: &TempDir) {
        folder(dir, "A/B");
        write(dir, "A/n1.md");
        folder(dir, "C");
        write(dir, "r.md");
    }

    #[gpui_kit::test]
    fn rows_fill_the_sidebar_whatever_their_text(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let short = publish(&dir, "A", "Claude");
        let long = publish(&dir, &"Long title ".repeat(10), "Claude");
        let note = write(&dir, "Orbits/Plan.md");
        folder(&dir, "Orbits");
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |window, cx| {
            window.resize(size(px(280.), px(600.)));
            window.render_frame(cx);
        });
        click_folder_row(cx, mounted.window, "Orbits");
        act(cx, mounted.window, |window, _| {
            let width = window.viewport_size().width - px(12.);
            for id in [
                format!("note:{short}"),
                format!("note:{long}"),
                format!("note:{note}"),
                "folder:Orbits".to_owned(),
            ] {
                let row = window.find(id.clone());
                assert_eq!(row.bounds().size.width, width, "{id}");
            }
            assert_eq!(
                window.find(format!("note:{note}")).bounds().size.height,
                px(ROW_HEIGHT)
            );
            assert_eq!(
                window.find(format!("note:{short}")).bounds().size.height,
                px(INBOX_HEIGHT)
            );
            assert_eq!(
                window.find("folder:Orbits").bounds().size.height,
                px(ROW_HEIGHT)
            );
        });
    }

    #[gpui_kit::test]
    fn the_sections_and_their_buttons_are_visible(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("section:inbox").is_some());
            assert!(w.try_find("section:files").is_some());
            assert!(w.try_find("new-note").is_some());
            assert!(w.try_find("new-folder").is_some());
            assert!(w.try_find("files-empty").is_some());
        });
    }

    #[gpui_kit::test]
    fn clicking_an_inbox_row_opens_its_note(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let path = publish(&dir, "Plan", "Claude");
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| {
            w.click(format!("note:{path}"), cx)
        });
        assert_eq!(*mounted.events.borrow(), [SidebarEvent::Open(path)]);
    }

    #[gpui_kit::test]
    fn an_empty_inbox_says_nothing_new_and_an_empty_files_tree_says_no_notes_yet(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("inbox-empty").is_some());
            assert!(w.try_find("files-empty").is_some());
        });
        write(&dir, "Loose.md");
        reload(cx, &mounted.library);
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("files-empty").is_none());
            assert!(w.try_find("note:Loose.md").is_some());
        });
    }

    #[gpui_kit::test]
    fn folders_open_and_close_on_click(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("note:A/n1.md").is_none(), "closed at first");
        });
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, _| {
            assert!(w.find("note:A/n1.md").visible());
            assert!(w.try_find("folder:A/B").is_some());
        });
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("note:A/n1.md").is_none());
        });
        assert!(mounted.events.borrow().is_empty(), "folders emit nothing");
    }

    #[gpui_kit::test]
    fn folders_come_before_notes_and_sort_ignoring_case(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        folder(&dir, "zeta");
        folder(&dir, "Alpha/inner");
        folder(&dir, "beta");
        write(&dir, "b.md");
        write(&dir, "A.md");
        write(&dir, "Alpha/x.md");
        let library = Library::open(dir.path()).unwrap();
        let open: BTreeSet<FolderPath> = [FolderPath::new("Alpha").unwrap()].into();
        let rows = build_rows(&library, &open, None, SystemTime::now());
        let shape: Vec<String> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Folder { path, depth, .. } => Some(format!("{depth}:{path}/")),
                Row::Note { path, depth } => Some(format!("{depth}:{path}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            shape,
            [
                "0:Alpha/",
                "1:Alpha/inner/",
                "1:Alpha/x.md",
                "0:beta/",
                "0:zeta/",
                "0:A.md",
                "0:b.md",
            ]
        );
    }

    #[gpui_kit::test]
    fn the_move_menu_places_the_note_in_the_chosen_folder(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let path = publish(&dir, "Plan", "Claude");
        folder(&dir, "Orbits");
        folder(&dir, "Atlas");
        let mounted = mount(cx, &dir);
        press_move_button(cx, mounted.window, &path);
        act(cx, mounted.window, |w, cx| click_label(w, "Atlas", cx));
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Move {
                item: Item::Note(path),
                to: FolderPath::new("Atlas").unwrap(),
            }]
        );
    }

    #[gpui_kit::test]
    fn new_folder_from_the_move_menu_makes_it_and_places_the_note(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let path = publish(&dir, "Plan", "Claude");
        let mounted = mount(cx, &dir);
        press_move_button(cx, mounted.window, &path);
        act(cx, mounted.window, |w, cx| {
            click_label(w, "New folder…", cx)
        });
        act(cx, mounted.window, |w, cx| {
            w.input("Atlas", cx);
            w.press("enter", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::CreateFolder {
                folder: FolderPath::root(),
                name: "Atlas".to_owned(),
                place: Some(Item::Note(path)),
            }]
        );
    }

    #[gpui_kit::test]
    fn typing_a_note_name_and_enter_creates_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| w.click("new-note", cx));
        act(cx, mounted.window, |w, cx| {
            w.input("   ", cx);
            w.press("enter", cx);
        });
        assert!(mounted.events.borrow().is_empty(), "blank names do nothing");
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_none(), "a blank name cancels");
        });
        act(cx, mounted.window, |w, cx| w.click("new-note", cx));
        act(cx, mounted.window, |w, cx| {
            w.input("Plan ", cx);
            w.press("enter", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::CreateNote {
                folder: FolderPath::root(),
                name: "Plan".to_owned(),
            }]
        );
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_none(), "the field is hidden");
        });
    }

    #[gpui_kit::test]
    fn escape_hides_the_name_field_and_emits_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| w.click("new-folder", cx));
        act(cx, mounted.window, |w, cx| w.input("Atlas", cx));
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_some())
        });
        act(cx, mounted.window, |w, cx| w.press("escape", cx));
        assert!(mounted.events.borrow().is_empty());
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_none());
        });
    }

    #[gpui_kit::test]
    fn a_new_note_opens_its_folder_and_the_field_is_in_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| w.press("n", cx));
        act(cx, mounted.window, |w, cx| w.input("Idea", cx));
        act(cx, mounted.window, |w, cx| w.press("enter", cx));
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::CreateNote {
                folder: FolderPath::new("A").unwrap(),
                name: "Idea".to_owned(),
            }]
        );
    }

    #[gpui_kit::test]
    fn a_new_folder_in_a_nested_folder_is_made_there(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| w.click("folder:A/B", cx));
        act(cx, mounted.window, |w, cx| w.press("shift-n", cx));
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_some());
        });
        act(cx, mounted.window, |w, cx| {
            w.input("Deep", cx);
            w.press("enter", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::CreateFolder {
                folder: FolderPath::new("A/B").unwrap(),
                name: "Deep".to_owned(),
                place: None,
            }]
        );
    }

    #[gpui_kit::test]
    fn keys_move_the_cursor_over_the_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        let a = Item::Folder(FolderPath::new("A").unwrap());
        assert_eq!(cursor(cx, &mounted), Some(a));
        act(cx, mounted.window, |w, cx| w.press("down", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Folder(FolderPath::new("A/B").unwrap()))
        );
        act(cx, mounted.window, |w, cx| w.press("j", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Note(NotePath::new("A/n1.md").unwrap()))
        );
        // Folders come before notes, so C is next, then the note at the top.
        act(cx, mounted.window, |w, cx| w.press("down", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Folder(FolderPath::new("C").unwrap()))
        );
        act(cx, mounted.window, |w, cx| w.press("down", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Note(NotePath::new("r.md").unwrap()))
        );
        for _ in 0..4 {
            act(cx, mounted.window, |w, cx| w.press("up", cx));
        }
        act(cx, mounted.window, |w, cx| w.press("k", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Folder(FolderPath::new("A").unwrap()))
        );
    }

    #[gpui_kit::test]
    fn right_and_left_open_close_and_walk_the_tree(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        // Right on an open folder goes to its first child.
        act(cx, mounted.window, |w, cx| w.press("right", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Folder(FolderPath::new("A/B").unwrap()))
        );
        // Left on a closed child goes to its parent.
        act(cx, mounted.window, |w, cx| w.press("left", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Folder(FolderPath::new("A").unwrap()))
        );
        // Left on an open folder closes it.
        act(cx, mounted.window, |w, cx| w.press("h", cx));
        assert!(opened(cx, &mounted).is_empty());
        // Right on a closed folder opens it.
        act(cx, mounted.window, |w, cx| w.press("l", cx));
        assert_eq!(opened(cx, &mounted), ["A"]);
    }

    #[gpui_kit::test]
    fn enter_opens_a_note_and_toggles_a_folder(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "C");
        act(cx, mounted.window, |w, cx| w.press("enter", cx));
        assert!(opened(cx, &mounted).is_empty(), "C closed again");
        act(cx, mounted.window, |w, cx| w.press("enter", cx));
        assert_eq!(opened(cx, &mounted), ["C"]);
        act(cx, mounted.window, |w, cx| w.press("down", cx));
        assert_eq!(
            cursor(cx, &mounted),
            Some(Item::Note(NotePath::new("r.md").unwrap()))
        );
        act(cx, mounted.window, |w, cx| w.press("enter", cx));
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Open(NotePath::new("r.md").unwrap())]
        );
    }

    #[gpui_kit::test]
    fn f2_renames_with_the_name_filled_in_and_emits_once(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| w.press("down", cx));
        act(cx, mounted.window, |w, cx| w.press("down", cx));
        act(cx, mounted.window, |w, cx| w.press("f2", cx));
        assert_eq!(field_text(cx, &mounted).as_deref(), Some("n1"));
        act(cx, mounted.window, |w, cx| {
            w.input("Plan", cx);
            w.press("enter", cx);
        });
        let note = NotePath::new("A/n1.md").unwrap();
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Rename {
                item: Item::Note(note),
                name: "Plan".to_owned(),
            }]
        );
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_none());
        });
    }

    #[gpui_kit::test]
    fn renaming_to_the_same_name_does_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| w.press("down", cx));
        act(cx, mounted.window, |w, cx| w.press("r", cx));
        act(cx, mounted.window, |w, cx| w.press("enter", cx));
        assert!(mounted.events.borrow().is_empty());
    }

    #[gpui_kit::test]
    fn cmd_backspace_asks_to_delete_the_cursor(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "C");
        act(cx, mounted.window, |w, cx| {
            w.press(
                if cfg!(target_os = "macos") {
                    "cmd-backspace"
                } else {
                    "ctrl-backspace"
                },
                cx,
            )
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Delete(Item::Folder(
                FolderPath::new("C").unwrap()
            ))]
        );
    }

    #[gpui_kit::test]
    fn enter_in_the_name_field_emits_once_even_when_focus_moves(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| w.click("new-note", cx));
        act(cx, mounted.window, |w, cx| w.input("Idea", cx));
        let input = field_input(cx, &mounted);
        act(cx, mounted.window, |w, cx| w.press("enter", cx));
        // The input reports the blur that follows the enter. The field has
        // gone, so nothing more is emitted.
        blur(cx, &input);
        click_folder_row(cx, mounted.window, "C");
        act(cx, mounted.window, |_, _| {});
        assert_eq!(mounted.events.borrow().len(), 1);
    }

    #[gpui_kit::test]
    fn losing_focus_submits_a_name_and_cancels_a_blank_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| w.click("new-note", cx));
        act(cx, mounted.window, |w, cx| w.input("Idea", cx));
        let input = field_input(cx, &mounted);
        blur(cx, &input);
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::CreateNote {
                folder: FolderPath::root(),
                name: "Idea".to_owned(),
            }]
        );
        act(cx, mounted.window, |w, cx| w.click("new-folder", cx));
        let input = field_input(cx, &mounted);
        blur(cx, &input);
        assert_eq!(mounted.events.borrow().len(), 1, "a blank name cancels");
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_none());
        });
    }

    #[gpui_kit::test]
    fn the_name_field_is_in_its_place_in_the_list(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| w.click("folder:A/B", cx));
        let folder_b = Item::Folder(FolderPath::new("A/B").unwrap());
        let before = cx.read(|cx| {
            let rows = &mounted.sidebar.read(cx).rows;
            rows.iter().position(|row| row.is_item(&folder_b))
        });
        act(cx, mounted.window, |w, cx| w.press("f2", cx));
        let position = cx.read(|cx| {
            let rows = &mounted.sidebar.read(cx).rows;
            rows.iter().position(|row| matches!(row, Row::Field { .. }))
        });
        assert!(before.is_some());
        assert_eq!(
            position, before,
            "renaming puts the field where the folder was"
        );
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("name-field").is_some());
        });
    }

    #[gpui_kit::test]
    fn an_opened_folder_shows_its_notes_and_stays_open_after_a_refresh(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        folder(&dir, "Orbits");
        let note = write(&dir, "Orbits/Two.md");
        let mounted = mount(cx, &dir);
        let row = format!("note:{note}");
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find(row.clone()).is_none())
        });
        click_folder_row(cx, mounted.window, "Orbits");
        act(cx, mounted.window, |w, _| {
            assert!(w.find(row.clone()).visible())
        });

        publish(&dir, "Later", "Claude");
        reload(cx, &mounted.library);
        act(cx, mounted.window, |w, _| {
            assert!(w.find(row.clone()).visible())
        });
    }

    #[gpui_kit::test]
    fn an_open_folder_that_is_gone_is_forgotten(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        assert_eq!(opened(cx, &mounted), ["A"]);
        fs::remove_dir_all(dir.path().join("A")).unwrap();
        reload(cx, &mounted.library);
        act(cx, mounted.window, |_, _| {});
        assert!(opened(cx, &mounted).is_empty());
    }

    #[gpui_kit::test]
    fn selecting_a_note_in_closed_folders_opens_them(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let note = write(&dir, "Orbits/drafts/Plan.md");
        let mounted = mount(cx, &dir);
        let selected = note.clone();
        cx.update(|cx| {
            mounted
                .sidebar
                .update(cx, |sidebar, cx| sidebar.select(Some(selected), cx));
        });
        act(cx, mounted.window, |w, _| {
            assert!(w.find(format!("note:{note}")).visible());
            assert!(w.find("folder:Orbits/drafts").visible());
        });
        assert_eq!(opened(cx, &mounted), ["Orbits", "Orbits/drafts"]);
    }

    #[gpui_kit::test]
    fn the_menu_of_a_folder_lists_its_choices_and_emits_them(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| {
            w.right_click("folder:A", cx);
        });
        act(cx, mounted.window, |w, _| {
            for label in [
                "New note",
                "New folder",
                "Rename",
                "Move to",
                "Reveal in Finder",
                "Move to Trash",
            ] {
                assert!(!w.find_all_by_label(label).is_empty(), "{label}");
            }
        });
        act(cx, mounted.window, |w, cx| {
            click_menu(w, "Reveal in Finder", cx)
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Reveal(Item::Folder(
                FolderPath::new("A").unwrap()
            ))]
        );
    }

    #[gpui_kit::test]
    fn the_menu_of_a_note_moves_it_into_a_folder(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        let note = NotePath::new("A/n1.md").unwrap();
        act(cx, mounted.window, |w, cx| {
            w.right_click(format!("note:{note}"), cx);
        });
        act(cx, mounted.window, |w, cx| {
            w.hover("note:A/n1.md", cx);
            click_menu(w, "Move to", cx);
        });
        act(cx, mounted.window, |w, cx| click_menu(w, "C", cx));
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Move {
                item: Item::Note(note),
                to: FolderPath::new("C").unwrap(),
            }]
        );
    }

    #[gpui_kit::test]
    fn move_to_leaves_out_the_folder_itself_and_what_is_inside_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| {
            w.right_click("folder:A", cx);
        });
        act(cx, mounted.window, |w, cx| {
            click_menu(w, "Move to", cx);
        });
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find_by_label("C").is_some(), "a sibling is a choice");
            assert!(w.try_find_by_label("A/B").is_none(), "a child is not");
            assert!(
                w.try_find_by_label("A").is_none(),
                "the folder itself is not"
            );
            assert!(
                w.try_find_by_label("Top level").is_none(),
                "its own place is not"
            );
        });
    }

    #[gpui_kit::test]
    fn dragging_an_inbox_row_onto_a_folder_moves_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let path = publish(&dir, "Plan", "Claude");
        folder(&dir, "Orbits");
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| {
            w.drag_to(format!("note:{path}"), "folder:Orbits", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Move {
                item: Item::Note(path),
                to: FolderPath::new("Orbits").unwrap(),
            }]
        );
    }

    #[gpui_kit::test]
    fn dropping_a_note_into_its_own_folder_does_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| {
            w.drag_to("note:A/n1.md", "folder:A", cx);
        });
        assert!(mounted.events.borrow().is_empty());
    }

    #[gpui_kit::test]
    fn a_folder_cannot_move_into_itself_or_below(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("folder:A/B").is_some(), "A is open");
        });
        act(cx, mounted.window, |w, cx| {
            w.drag_to("folder:A", "folder:A/B", cx);
        });
        assert!(mounted.events.borrow().is_empty());
        act(cx, mounted.window, |w, cx| {
            w.drag_to("folder:A/B", "folder:C", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Move {
                item: Item::Folder(FolderPath::new("A/B").unwrap()),
                to: FolderPath::new("C").unwrap(),
            }]
        );
    }

    #[gpui_kit::test]
    fn dropping_on_the_files_section_moves_into_the_root(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "A");
        act(cx, mounted.window, |w, cx| {
            w.drag_to("note:A/n1.md", "section:files", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Move {
                item: Item::Note(NotePath::new("A/n1.md").unwrap()),
                to: FolderPath::root(),
            }]
        );
    }

    #[test]
    fn can_move_refuses_the_same_place_and_the_folder_itself() {
        let folder = |path: &str| FolderPath::new(path).unwrap();
        let note = Item::Note(NotePath::new("A/B/n.md").unwrap());
        assert!(!can_move(&note, &folder("A/B")));
        assert!(can_move(&note, &folder("A")));
        assert!(can_move(&note, &FolderPath::root()));
        let a = Item::Folder(folder("A"));
        assert!(!can_move(&a, &FolderPath::root()), "already at the top");
        assert!(!can_move(&a, &folder("A")));
        assert!(!can_move(&a, &folder("A/B")));
        assert!(can_move(&Item::Folder(folder("A/B")), &FolderPath::root()));
        assert!(can_move(&a, &folder("C")));
    }

    #[gpui_kit::test]
    fn the_ask_note_name_goes_to_the_cursor_folder_and_never_the_inbox(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        tree(&dir);
        let inbox_note = publish(&dir, "Plan", "Claude");
        let mounted = mount(cx, &dir);
        let target = |cx: &mut TestAppContext| {
            cx.read(|cx| {
                let sidebar = mounted.sidebar.read(cx);
                sidebar.target_folder(cx).as_str().to_owned()
            })
        };
        assert_eq!(target(cx), "", "the root at first");
        click_folder_row(cx, mounted.window, "A");
        assert_eq!(target(cx), "A");
        act(cx, mounted.window, |w, cx| {
            w.click(format!("note:{inbox_note}"), cx);
        });
        assert_eq!(target(cx), "", "an inbox note means the root");
        cx.update(|cx| {
            mounted.sidebar.update(cx, |sidebar, cx| {
                sidebar.cursor = None;
                sidebar.select(Some(NotePath::new("A/n1.md").unwrap()), cx);
            });
        });
        assert_eq!(
            target(cx),
            "A",
            "the open note's folder when nothing is under the cursor"
        );
        cx.update(|cx| {
            mounted.sidebar.update(cx, |sidebar, _| {
                sidebar.cursor = Some(Item::Folder(FolderPath::new("Gone").unwrap()));
            });
        });
        assert_eq!(target(cx), "", "a folder that is gone means the root");
    }

    #[gpui_kit::test]
    fn select_opens_the_folders_above_and_scrolls_the_row_into_view(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let note = write(&dir, "A/B/x.md");
        let mounted = mount(cx, &dir);
        cx.update(|cx| {
            mounted
                .sidebar
                .update(cx, |sidebar, cx| sidebar.select(Some(note.clone()), cx));
        });
        act(cx, mounted.window, |w, _| {
            assert!(w.find(format!("note:{note}")).visible());
        });
    }

    #[gpui_kit::test]
    fn a_vault_of_five_thousand_notes_builds_only_a_screenful(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        many_notes(&dir);
        let mounted = mount(cx, &dir);
        click_folder_row(cx, mounted.window, "Topics");
        act(cx, mounted.window, |w, _| {
            let built = w
                .elements()
                .iter()
                .filter(|element| element.label().is_some_and(|l| l.starts_with("Topics/")))
                .count();
            assert!(built > 0, "some notes are drawn");
            assert!(built <= 40, "only a screenful is built, not {built}");
        });
    }

    /// 5,000 notes in `Topics/`, named `0000` to `4999`.
    fn many_notes(dir: &TempDir) {
        fs::create_dir_all(dir.path().join("Topics")).unwrap();
        for n in 0..5_000 {
            fs::write(dir.path().join(format!("Topics/{n:04}.md")), "Text.\n").unwrap();
        }
    }

    #[gpui_kit::test]
    fn selecting_a_note_far_down_scrolls_it_into_view(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        many_notes(&dir);
        let mounted = mount(cx, &dir);
        let last = NotePath::new("Topics/4999.md").unwrap();
        let row = format!("note:{last}");
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find(row.clone()).is_none())
        });
        let selected = last.clone();
        cx.update(|cx| {
            mounted
                .sidebar
                .update(cx, |sidebar, cx| sidebar.select(Some(selected), cx));
        });
        act(cx, mounted.window, |w, _| {
            assert!(w.find(row.clone()).visible())
        });
    }

    #[test]
    fn ten_thousand_notes_in_an_open_folder_build_quickly() {
        let dir = vault_dir();
        let topics = dir.path().join("Topics");
        fs::create_dir_all(&topics).unwrap();
        for n in 0..10_000 {
            fs::write(topics.join(format!("note {n:05}.md")), "Text.\n").unwrap();
        }
        let library = Library::open(dir.path()).unwrap();
        let open: BTreeSet<FolderPath> = [FolderPath::new("Topics").unwrap()].into();
        let started = Instant::now();
        let rows = build_rows(&library, &open, None, SystemTime::now());
        let took = started.elapsed();
        let notes = rows
            .iter()
            .filter(|row| matches!(row, Row::Note { .. }))
            .count();
        assert_eq!(notes, 10_000);
        assert!(took < Duration::from_secs(5), "took {took:?}");
    }

    #[gpui_kit::test]
    fn the_tree_is_three_levels_deep_with_names_aligned(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        write(&dir, "Projects/Orbits/drafts/Abstract.md");
        folder(&dir, "Projects/Orbits/drafts");
        let mounted = mount(cx, &dir);
        for path in ["Projects", "Projects/Orbits", "Projects/Orbits/drafts"] {
            click_folder_row(cx, mounted.window, path);
        }
        act(cx, mounted.window, |w, _| {
            assert!(w.find("folder:Projects/Orbits/drafts").visible());
            assert!(w.find("note:Projects/Orbits/drafts/Abstract.md").visible());
        });
        let depths: Vec<Option<usize>> = cx.read(|cx| {
            mounted
                .sidebar
                .read(cx)
                .rows
                .iter()
                .map(Row::depth)
                .collect()
        });
        assert!(depths.contains(&Some(2)), "the note is two levels down");
    }

    #[test]
    fn ago_reads_in_minutes_hours_days_and_dates() {
        let now = at(DEC_3_2025 + 10 * DAY + 12 * HOUR);
        let before = |seconds: u64| at(now.duration_since(at(0)).unwrap().as_secs() - seconds);
        assert_eq!(ago(now, now), "just now");
        assert_eq!(ago(before(59), now), "just now");
        assert_eq!(ago(before(60), now), "1 min ago");
        assert_eq!(ago(before(59 * 60 + 59), now), "59 min ago");
        assert_eq!(ago(before(HOUR), now), "1 h ago");
        assert_eq!(ago(before(23 * HOUR + 59 * 60), now), "23 h ago");
        assert_eq!(ago(before(DAY), now), "yesterday");
        assert_eq!(ago(before(2 * DAY - 60), now), "yesterday");
        assert_eq!(ago(before(2 * DAY), now), "2 days ago");
        assert_eq!(ago(before(6 * DAY), now), "6 days ago");
        assert_eq!(ago(before(7 * DAY), now), "6 Dec");
        assert_eq!(
            ago(at(DEC_3_2025 + HOUR), at(DEC_3_2025 + 40 * DAY)),
            "3 Dec 2025"
        );
    }

    #[test]
    fn ago_treats_the_future_as_just_now_and_dates_leap_days() {
        let now = at(DEC_3_2025);
        assert_eq!(ago(at(DEC_3_2025 + HOUR), now), "just now");
        let leap_day = at(1_709_164_800);
        assert_eq!(ago(leap_day, at(1_767_225_600)), "29 Feb 2024");
        assert_eq!(ago(at(1_735_689_600), at(1_735_689_600 + 8 * DAY)), "1 Jan");
        assert_eq!(
            ago(at(1_735_689_600), at(1_767_225_600 + 8 * DAY)),
            "1 Jan 2025"
        );
    }
}
