//! The open note: the editor, saving, links, and changes made by other programs.
//!
//! Key bindings sit on the pane's `NotePane` key context, which `Pane::new`
//! installs: ⌘-S saves. ⌘-Enter follows the link at the cursor, through the
//! editor's own Enter event.

mod modal;

use std::{cell::RefCell, ops::Range, path::Path, rc::Rc, time::Duration};

use gpui_kit::{
    App, ClipboardItem, Context, Edges, Entity, EventEmitter, FontWeight, HighlightStyle,
    KeyBinding, Render, Result, Subscription, Task, TestSupportExt as _, UnderlineStyle,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{
            CompletionProvider, DefinitionProvider, Editor, EditorState, InputEvent, Rope, RopeExt,
            ShowDocumentHandler, TextDecoration, TextDecorationCollection,
        },
    },
    div,
    prelude::*,
    px, relative,
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, CompletionTextEdit, LocationLink,
    Range as LspRange, TextEdit, Uri,
};
use neon_vault::{Error, Kind, NotePath, links};

use modal::Modal;

use crate::{
    document::{Disk, Document},
    library::{Library, Target},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneEvent {
    /// The user followed a link to this note.
    Follow(NotePath),
    /// The user followed a link to a note that does not exist. Make it and open it.
    Create(NotePath),
    /// Show this Typst document typeset.
    Preview(NotePath),
    /// The pane closed its note because the file is gone and the user let it go.
    Closed,
    /// Vim's ctrl-o, ctrl-i and `:q`.
    Back,
    Forward,
    Quit,
}

gpui_kit::actions!(note_pane, [Save]);

/// The key context the pane sets; ⌘-S is bound under it.
const KEY_CONTEXT: &str = "NotePane";
const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);
const RELINK_DELAY: Duration = Duration::from_millis(150);
/// How long a check of the file waits while an IME composition is open.
const RECHECK_DELAY: Duration = Duration::from_millis(100);
/// Above this many bytes, links are redrawn after a pause instead of on each edit.
const LARGE_NOTE: usize = 200 * 1024;
const COMPLETION_LIMIT: usize = 50;
/// How far before the cursor a `[[` may start. Longer names are not offered.
const MAX_NAME: usize = 256;
/// Scheme of the private URIs that carry a link's byte offset to the editor.
const LINK_SCHEME: &str = "neon-link:";

/// What the banner above the text says, and the buttons it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Banner {
    /// Another program changed the note while it has unsaved edits.
    Changed,
    Deleted,
    /// A link names several notes; each path is a button.
    Choose {
        name: String,
        paths: Vec<NotePath>,
    },
    SaveFailed(String),
    /// Something other than saving failed; only a close button.
    Message(String),
}

pub struct Pane {
    library: Entity<Library>,
    editor: Entity<EditorState>,
    /// The front matter, drawn quietly.
    front: TextDecorationCollection,
    /// The link underlines, updated after edits and after the library changes.
    links: TextDecorationCollection,
    /// Vim's block cursor.
    block: TextDecorationCollection,
    /// What `block` shows.
    drawn_block: Option<TextDecoration>,
    /// Vim keys, if they are on.
    modal: Option<Modal>,
    document: Option<Document>,
    /// The open note's path, for the editor's providers, which cannot see the pane.
    current: Rc<RefCell<Option<NotePath>>>,
    /// Whether the text holds edits not yet written.
    edited: bool,
    banner: Option<Banner>,
    autosave: Task<()>,
    relink: Task<()>,
    /// A check of the file that waits for an IME composition to end.
    recheck: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PaneEvent> for Pane {}

impl Pane {
    pub fn new(library: Entity<Library>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.bind_keys([KeyBinding::new("cmd-s", Save, Some(KEY_CONTEXT))]);
        let pane = cx.weak_entity();
        let current = Rc::new(RefCell::new(None));
        let editor = cx.new(|cx| new_editor(&library, &pane, &current, window, cx));
        let (front, links, block) = editor.update(cx, |state, cx| {
            let links = state.create_decorations_collection(Vec::new(), cx);
            let block = state.create_decorations_collection(Vec::new(), cx);
            // Last, so that the links in it keep their colour and the cursor shows.
            let front = state.create_decorations_collection(Vec::new(), cx);
            (front, links, block)
        });
        let (this, here) = (cx.weak_entity(), window.window_handle());
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let used = window.window_handle() == here
                && this
                    .update(cx, |pane, cx| pane.vim_key(&event.keystroke, window, cx))
                    .unwrap_or(false);
            if used {
                cx.stop_propagation();
            }
        });
        let subscriptions = vec![
            cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                this.on_editor_event(event, cx);
            }),
            cx.observe(&library, |this, _, cx| this.relink_now(cx)),
            // A click or a drag moves the cursor too.
            cx.observe(&editor, |this, _, cx| this.draw_block(cx)),
            keys,
        ];
        Self {
            library,
            editor,
            front,
            links,
            block,
            drawn_block: None,
            modal: None,
            document: None,
            current,
            edited: false,
            banner: None,
            autosave: Task::ready(()),
            relink: Task::ready(()),
            recheck: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    pub fn path(&self) -> Option<&NotePath> {
        self.document.as_ref().map(Document::path)
    }

    /// Saves the open note, then shows `path` and focuses the editor. If the save
    /// fails, the open note stays, with the reason shown, and this returns false.
    /// Opening the note that is already open only focuses it.
    pub fn open(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.blocked() {
            return false;
        }
        if self.path() == Some(path) {
            self.focus(window, cx);
            return true;
        }
        if !self.write(cx) {
            return false;
        }
        let document = match Document::open(self.library.read(cx).vault(), path) {
            Ok(document) => document,
            Err(error) => {
                self.banner = Some(Banner::Message(format!(
                    "Could not open this note: {error}"
                )));
                cx.notify();
                return false;
            }
        };
        let text = document.saved().to_owned();
        self.document = Some(document);
        self.current.replace(Some(path.clone()));
        let language = match path.kind() {
            Kind::Markdown => "markdown",
            _ => "text",
        };
        self.editor
            .update(cx, |state, cx| state.set_highlighter(language, cx));
        self.set_text(&text, window, cx);
        self.edited = false;
        self.banner = None;
        self.focus(window, cx);
        cx.notify();
        true
    }

    /// Writes any unsaved text now. Returns false, with the reason shown, if it
    /// could not. True when there is nothing to save.
    pub fn save(&mut self, cx: &mut Context<Self>) -> bool {
        self.write(cx)
    }

    /// Compares the open note with its file, after something in the vault changed.
    /// Shows a newer file at once if there are no unsaved edits; otherwise asks.
    pub fn check_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).is_composing() {
            self.recheck = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(RECHECK_DELAY).await;
                this.update_in(cx, |pane, window, cx| pane.check_disk(window, cx))
                    .ok();
            });
            return;
        }
        let Some(mut document) = self.document.take() else {
            return;
        };
        let disk = document.disk(self.library.read(cx).vault());
        match disk {
            // Also a file that was deleted or changed and is now back as it was.
            Ok(Disk::Same) => {
                if self.blocked() {
                    self.banner = None;
                    if self.edited {
                        self.schedule_autosave(cx);
                    }
                }
            }
            Ok(Disk::Gone) => self.banner = Some(Banner::Deleted),
            Ok(Disk::Changed(note)) => {
                let text = self.text(cx);
                if note.text != text && document.is_dirty(&text) {
                    self.banner = Some(Banner::Changed);
                } else {
                    if note.text != text {
                        self.replace_keeping_place(&note.text, window, cx);
                    }
                    document.accept(note);
                    self.finish_reload();
                }
            }
            Err(error) => {
                self.banner = Some(Banner::Message(format!(
                    "Could not read this note: {error}"
                )))
            }
        }
        self.document = Some(document);
        cx.notify();
    }

    /// The open note's file was moved. The text and cursor stay as they are.
    pub fn moved(&mut self, to: NotePath, cx: &mut Context<Self>) {
        if let Some(document) = &mut self.document {
            document.moved(to.clone());
            self.current.replace(Some(to));
            cx.notify();
        }
    }

    /// Whether a banner forbids saving: the file changed or was deleted under the
    /// text, and the user must choose first.
    fn blocked(&self) -> bool {
        matches!(self.banner, Some(Banner::Changed | Banner::Deleted))
    }

    /// Writes the text if it has edits. False, with the banner set, if it failed.
    fn write(&mut self, cx: &mut Context<Self>) -> bool {
        if self.blocked() {
            return false;
        }
        if !self.edited {
            return true;
        }
        let text = self.text(cx);
        let Some(document) = &mut self.document else {
            return true;
        };
        match document.save(self.library.read(cx).vault(), &text) {
            Ok(()) => {
                self.edited = false;
                self.autosave = Task::ready(());
                if matches!(self.banner, Some(Banner::SaveFailed(_))) {
                    self.banner = None;
                }
                cx.notify();
                true
            }
            Err(error) => {
                self.banner = Some(match error {
                    Error::Conflict { .. } => Banner::Changed,
                    Error::NotFound(_) => Banner::Deleted,
                    other => Banner::SaveFailed(other.to_string()),
                });
                cx.notify();
                false
            }
        }
    }

    /// Writes the text over whatever the file says now, creating it if it is gone.
    fn keep_mine(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let Some(document) = &mut self.document else {
            return;
        };
        match document.overwrite(self.library.read(cx).vault(), &text) {
            Ok(()) => {
                self.edited = false;
                self.banner = None;
                self.autosave = Task::ready(());
            }
            Err(error) => self.banner = Some(Banner::SaveFailed(error.to_string())),
        }
        cx.notify();
    }

    /// Replaces the text with what the file says at the time of the click.
    fn use_theirs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut document) = self.document.take() else {
            return;
        };
        let disk = document.disk(self.library.read(cx).vault());
        match disk {
            Ok(Disk::Changed(note)) => {
                self.replace_keeping_place(&note.text, window, cx);
                document.accept(note);
                self.finish_reload();
            }
            Ok(Disk::Same) => {
                let text = document.saved().to_owned();
                self.replace_keeping_place(&text, window, cx);
                self.finish_reload();
            }
            Ok(Disk::Gone) => self.banner = Some(Banner::Deleted),
            Err(error) => {
                self.banner = Some(Banner::Message(format!(
                    "Could not read this note: {error}"
                )))
            }
        }
        self.document = Some(document);
        cx.notify();
    }

    fn finish_reload(&mut self) {
        self.edited = false;
        self.banner = None;
    }

    /// Forgets the note: the empty state shows, and the pane says so.
    pub fn close_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.document = None;
        self.current.replace(None);
        self.edited = false;
        self.banner = None;
        self.autosave = Task::ready(());
        self.set_text("", window, cx);
        cx.emit(PaneEvent::Closed);
        cx.notify();
    }

    fn follow_choice(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(Banner::Choose { paths, .. }) = self.banner.take()
            && let Some(path) = paths.into_iter().nth(index)
        {
            cx.emit(PaneEvent::Follow(path));
        }
        cx.notify();
    }

    /// Follows the link covering `offset`, or ending there, in the open note.
    fn follow_at(&mut self, offset: usize, cx: &mut Context<Self>) {
        let Some(path) = self.path().cloned() else {
            return;
        };
        let text = self.text(cx);
        let Some((range, target)) = self.library.read(cx).follow(&path, &text, offset) else {
            if let Some(range) = web_address(&text, offset) {
                cx.open_url(&text[range]);
            }
            return;
        };
        match target {
            Target::Note(to) if to == path => self.jump_to_heading(&text, range, cx),
            Target::Note(to) => cx.emit(PaneEvent::Follow(to)),
            Target::New(to) => cx.emit(PaneEvent::Create(to)),
            Target::Choose(paths) => {
                let name = links(&text)
                    .into_iter()
                    .find(|link| link.range == range)
                    .map(|link| link.target)
                    .unwrap_or_default();
                self.banner = Some(Banner::Choose { name, paths });
                cx.notify();
            }
        }
    }

    /// Moves the cursor to the heading a link to this note names, or to the top.
    fn jump_to_heading(&mut self, text: &str, range: Range<usize>, cx: &mut Context<Self>) {
        let heading = links(text)
            .into_iter()
            .find(|link| link.range == range)
            .and_then(|link| link.heading);
        let at = heading
            .and_then(|heading| heading_offset(text, &heading))
            .unwrap_or(0);
        self.editor
            .update(cx, |state, cx| state.set_selected_range(at..at, cx));
    }

    fn follow_at_cursor(&mut self, cx: &mut Context<Self>) {
        let offset = self.editor.read(cx).cursor();
        self.follow_at(offset, cx);
    }

    fn on_editor_event(&mut self, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                self.edited = true;
                self.schedule_autosave(cx);
                self.schedule_relink(cx);
                self.redraw_block(cx);
                cx.notify();
            }
            InputEvent::PressEnter {
                secondary: true, ..
            } => self.follow_at_cursor(cx),
            _ => {}
        }
    }

    fn schedule_autosave(&mut self, cx: &mut Context<Self>) {
        self.autosave = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_DELAY).await;
            this.update(cx, |pane, cx| pane.autosave(cx)).ok();
        });
    }

    /// Waits while an IME composition is open, so saving cannot break it.
    fn autosave(&mut self, cx: &mut Context<Self>) {
        if self.editor.read(cx).is_composing() {
            self.schedule_autosave(cx);
        } else {
            self.write(cx);
        }
    }

    fn schedule_relink(&mut self, cx: &mut Context<Self>) {
        if self.editor.read(cx).text().len() <= LARGE_NOTE {
            self.relink = Task::ready(());
            self.relink_now(cx);
        } else {
            self.relink = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RELINK_DELAY).await;
                this.update(cx, |pane, cx| pane.relink_now(cx)).ok();
            });
        }
    }

    fn relink_now(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let is_note = |path: &NotePath| path.kind() == Kind::Markdown;
        let spans = if self.path().is_some_and(is_note) {
            self.library.read(cx).spans(&text)
        } else {
            Vec::new()
        };
        let (link, muted) = {
            let theme = cx.theme();
            (theme.link, theme.muted_foreground)
        };
        let decorations = spans
            .into_iter()
            .map(|span| TextDecoration::new(span.range, link_style(span.resolves, link, muted)))
            .collect();
        self.links.set(decorations, cx);
        let front = neon_vault::front_matter(&text).map(|front| {
            let quiet = HighlightStyle {
                color: Some(muted),
                ..HighlightStyle::default()
            };
            TextDecoration::new(0..front.len(), quiet)
        });
        self.front.set(front.into_iter().collect(), cx);
    }

    /// Replaces the text without making it an edit. The cursor keeps its offset,
    /// clamped to a character boundary, and the scroll position is kept.
    fn replace_keeping_place(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (cursor, scroll) = {
            let state = self.editor.read(cx);
            (state.cursor(), state.scroll_offset())
        };
        let mut at = cursor.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        self.editor.update(cx, |state, cx| {
            state.set_value(text.to_owned(), window, cx);
            state.set_selected_range(at..at, cx);
            state.set_scroll_offset(scroll, cx);
        });
        self.edited = false;
        self.relink_now(cx);
    }

    /// Shows `text` from the top, as a load: not an edit, and not undoable.
    fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
        self.edited = false;
        if let Some(modal) = &mut self.modal {
            modal.reset();
        }
        self.redraw_block(cx);
        self.relink_now(cx);
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |state, cx| state.focus(window, cx));
    }

    fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }
}

fn new_editor(
    library: &Entity<Library>,
    pane: &WeakEntity<Pane>,
    current: &Rc<RefCell<Option<NotePath>>>,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> EditorState {
    let mut state = EditorState::new(window, cx)
        .language("markdown")
        .soft_wrap(true)
        .line_number(false)
        .auto_close(false)
        .folding(false)
        .indent_guides(false);
    state.set_editor_paddings(Edges {
        top: px(12.),
        right: px(24.),
        bottom: px(12.),
        left: px(24.),
    });
    let lsp = state.lsp_mut();
    lsp.definition_provider = Some(Rc::new(LinkUnderPointer {
        library: library.clone(),
        current: current.clone(),
    }));
    lsp.completion_provider = Some(Rc::new(NameCompletion {
        library: library.clone(),
        current: current.clone(),
    }));
    lsp.show_document = Some(show_link(pane.clone()));
    state
}

fn link_style(resolves: bool, link: gpui_kit::Hsla, muted: gpui_kit::Hsla) -> HighlightStyle {
    if resolves {
        HighlightStyle {
            color: Some(link),
            ..HighlightStyle::default()
        }
    } else {
        HighlightStyle {
            color: Some(muted),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(muted),
                wavy: true,
            }),
            ..HighlightStyle::default()
        }
    }
}

/// Answers ⌘-hover with the link under the pointer, so it underlines.
struct LinkUnderPointer {
    library: Entity<Library>,
    current: Rc<RefCell<Option<NotePath>>>,
}

impl DefinitionProvider for LinkUnderPointer {
    fn definitions(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        let Some(path) = self.current.borrow().clone() else {
            return Task::ready(Ok(Vec::new()));
        };
        let written = text.to_string();
        let found = self
            .library
            .read(cx)
            .follow(&path, &written, offset)
            .map(|(range, _)| range)
            .or_else(|| web_address(&written, offset));
        let locations = found.map_or_else(Vec::new, |range| link_locations(text, range));
        Task::ready(Ok(locations))
    }
}

/// A location that names the link by its byte offset, for [`show_link`].
fn link_locations(text: &Rope, range: Range<usize>) -> Vec<LocationLink> {
    let Ok(uri) = format!("{LINK_SCHEME}{}", range.start).parse::<Uri>() else {
        return Vec::new();
    };
    let origin = LspRange::new(
        text.offset_to_position(range.start),
        text.offset_to_position(range.end),
    );
    vec![LocationLink {
        origin_selection_range: Some(origin),
        target_uri: uri,
        target_range: LspRange::default(),
        target_selection_range: LspRange::default(),
    }]
}

/// Handles the editor's "show document" for a link. The editor is mid-update
/// while it asks, so the pane follows the link after the update ends.
fn show_link(pane: WeakEntity<Pane>) -> ShowDocumentHandler {
    Rc::new(move |params, window, cx| {
        let Some(offset) = params
            .uri
            .as_str()
            .strip_prefix(LINK_SCHEME)
            .and_then(|offset| offset.parse::<usize>().ok())
        else {
            return false;
        };
        let pane = pane.clone();
        window.defer(cx, move |_, cx| {
            pane.update(cx, |pane, cx| pane.follow_at(offset, cx)).ok();
        });
        true
    })
}

/// Offers note names inside `[[`.
struct NameCompletion {
    library: Entity<Library>,
    current: Rc<RefCell<Option<NotePath>>>,
}

impl CompletionProvider for NameCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let is_note = |path: &NotePath| path.kind() == Kind::Markdown;
        let items = if self.current.borrow().as_ref().is_some_and(is_note) {
            name_items(text, offset, self.library.read(cx))
        } else {
            Vec::new()
        };
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !new_text.contains(['\n', '\r'])
    }
}

fn name_items(text: &Rope, cursor: usize, library: &Library) -> Vec<CompletionItem> {
    let Some((start, typed)) = typed_name(text, cursor) else {
        return Vec::new();
    };
    let closed = text.chars_at(cursor).take(2).eq("]]".chars());
    let close = if closed { "" } else { "]]" };
    let range = LspRange::new(
        text.offset_to_position(start),
        text.offset_to_position(cursor),
    );
    library
        .complete(&typed, COMPLETION_LIMIT)
        .into_iter()
        .map(|name| CompletionItem {
            label: name.clone(),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range,
                new_text: format!("{name}{close}"),
            })),
            ..CompletionItem::default()
        })
        .collect()
}

/// The name typed after the last `[[` on the cursor's line, and where it starts.
/// None once the name holds a character that ends a link's name.
fn typed_name(text: &Rope, cursor: usize) -> Option<(usize, String)> {
    let mut from = cursor.saturating_sub(MAX_NAME);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let before = text.slice(from..cursor).to_string();
    let line = before.rsplit('\n').next()?;
    let open = line.rfind("[[")?;
    let typed = &line[open + 2..];
    if typed.contains([']', '[', '|', '#']) {
        return None;
    }
    Some((cursor - typed.len(), typed.to_owned()))
}

/// The `http` or `https` address around `offset`, without punctuation that ends
/// a sentence or a Markdown link.
fn web_address(text: &str, offset: usize) -> Option<Range<usize>> {
    let ends = |c: char| c.is_whitespace() || "<>\"`|(".contains(c);
    let before = text.get(..offset)?;
    let start = before
        .char_indices()
        .rev()
        .find(|&(_, c)| ends(c))
        .map_or(0, |(at, c)| at + c.len_utf8());
    let rest = &text[start..];
    let end = rest.find(ends).unwrap_or(rest.len());
    let address = rest[..end].trim_end_matches([')', ']', '.', ',', ';', ':', '!', '?', '*', '_']);
    let host = address
        .strip_prefix("https://")
        .or_else(|| address.strip_prefix("http://"))?;
    (!host.is_empty() && offset <= start + address.len()).then(|| start..start + address.len())
}

/// Where the line holding `heading` begins, if a heading in `text` has that title.
fn heading_offset(text: &str, heading: &str) -> Option<usize> {
    let wanted = heading.trim();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with('#')
            && line
                .trim_start_matches('#')
                .trim()
                .eq_ignore_ascii_case(wanted)
        {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// The shell command that connects an agent. It names no vault, since the server
/// uses the one chosen in the app. `app` is the running program: the Mac app
/// brings its own `neon-mcp`, which is not on the `PATH`.
fn mcp_command(app: Option<&Path>) -> String {
    let server = app
        .and_then(bundled_server)
        .map_or_else(|| "neon-mcp".to_owned(), |path| shell_quote(&path));
    format!("claude mcp add neon -- {server}")
}

fn bundled_server(app: &Path) -> Option<String> {
    let folder = app.parent()?.to_str()?;
    let bundle = folder.strip_suffix("/Contents/MacOS")?;
    // Started from the disk image or a place macOS made up: the path will not last.
    let bundle = if bundle.starts_with("/Volumes/") || bundle.contains("/AppTranslocation/") {
        "/Applications/Neon.app"
    } else {
        bundle
    };
    Some(format!("{bundle}/Contents/MacOS/neon-mcp"))
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// A button that runs `run` on the pane when clicked.
fn pane_button(
    pane: &Entity<Pane>,
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<gpui_kit::SharedString>,
    run: impl Fn(&mut Pane, &mut Window, &mut Context<Pane>) + 'static,
) -> Button {
    let pane = pane.clone();
    Button::new(id)
        .label(label)
        .xsmall()
        .ghost()
        .on_click(move |_, window, cx| {
            pane.update(cx, |pane, cx| run(pane, window, cx));
        })
}

impl Pane {
    fn banner_row(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let banner = self.banner.clone()?;
        let entity = cx.entity();
        let (message, buttons) = match banner {
            Banner::Changed => (
                "Another program changed this note.".to_owned(),
                vec![
                    pane_button(&entity, "keep-mine", "Keep mine", |pane, _, cx| {
                        pane.keep_mine(cx);
                    }),
                    pane_button(&entity, "use-theirs", "Use theirs", |pane, window, cx| {
                        pane.use_theirs(window, cx);
                    }),
                ],
            ),
            Banner::Deleted => (
                "This note was deleted.".to_owned(),
                vec![
                    pane_button(&entity, "restore", "Restore", |pane, _, cx| {
                        pane.keep_mine(cx);
                    }),
                    pane_button(&entity, "close-note", "Close", |pane, window, cx| {
                        pane.close_note(window, cx);
                    }),
                ],
            ),
            Banner::Choose { name, paths } => {
                let mut buttons: Vec<Button> = paths
                    .iter()
                    .enumerate()
                    .map(|(index, path)| {
                        pane_button(
                            &entity,
                            ("choose", index),
                            path.as_str().to_owned(),
                            move |pane, _, cx| {
                                pane.follow_choice(index, cx);
                            },
                        )
                    })
                    .collect();
                buttons.push(pane_button(
                    &entity,
                    "close-banner",
                    "Close",
                    |pane, _, cx| {
                        pane.banner = None;
                        cx.notify();
                    },
                ));
                (format!("Several notes are called “{name}”."), buttons)
            }
            Banner::SaveFailed(error) => (
                format!("Could not save: {error}"),
                vec![pane_button(
                    &entity,
                    "try-again",
                    "Try again",
                    |pane, _, cx| {
                        pane.write(cx);
                    },
                )],
            ),
            Banner::Message(message) => (
                message,
                vec![pane_button(
                    &entity,
                    "close-banner",
                    "Close",
                    |pane, _, cx| {
                        pane.banner = None;
                        cx.notify();
                    },
                )],
            ),
        };
        let muted_background = cx.theme().muted;
        Some(
            div()
                .h(px(36.))
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px(px(24.))
                .bg(muted_background)
                .text_size(px(13.))
                .child(div().flex_1().min_w_0().truncate().child(message))
                .children(buttons),
        )
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        if self.write(cx)
            && let Some(path) = self.path().cloned()
        {
            cx.emit(PaneEvent::Preview(path));
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let (name, folder) = self
            .path()
            .map(|path| (path.name().to_owned(), path.folder().replace('/', " › ")))
            .unwrap_or_default();
        let state = if self.edited { "Edited" } else { "" };
        let typeset = self.path().is_some_and(|path| path.kind() == Kind::Typst);
        div()
            .h(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px(px(24.))
            .text_size(px(13.))
            .when(!folder.is_empty(), |row| {
                row.child(div().min_w_0().truncate().text_color(muted).child(folder))
                    .child(div().flex_none().text_color(muted).child("›"))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            .child(div().ml_auto().text_color(muted).child(state))
            .children(typeset.then(|| {
                pane_button(&cx.entity(), "preview", "Preview", |pane, _, cx| {
                    pane.preview(cx);
                })
            }))
    }

    fn note(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let body = div()
            .id("note-text")
            .test_support()
            .flex_1()
            .min_h_0()
            // The editor insets its text by 12 px; the header starts at 24.
            .pl(px(12.))
            .child(
                Editor::new(&self.editor)
                    .h(relative(1.))
                    .appearance(false)
                    .bordered(false)
                    .aria_label("Note text"),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.header(cx))
            .children(self.banner_row(cx))
            .child(body)
            .children(self.status_line(cx))
    }

    fn empty(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let command = mcp_command(std::env::current_exe().ok().as_deref());
        let (muted, foreground, behind, border, mono) = {
            let theme = cx.theme();
            (
                theme.muted_foreground,
                theme.foreground,
                theme.muted,
                theme.border,
                theme.mono_font_family.clone(),
            )
        };
        let copied = command.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .text_color(muted)
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(foreground)
                    .child("No note is open"),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .child("Select a note, or press ⌘N to write one."),
            )
            .child(
                div()
                    .mt_8()
                    .text_size(px(12.))
                    .child("To let an agent use your vault, run this in a terminal:"),
            )
            .child(
                div()
                    .max_w(relative(0.9))
                    .pl(px(12.))
                    .pr(px(6.))
                    .py(px(6.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(border)
                    .bg(behind)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono)
                            .text_size(px(12.))
                            .text_color(foreground)
                            .child(command),
                    )
                    .child(
                        Button::new("copy-mcp")
                            .label("Copy")
                            .xsmall()
                            .ghost()
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                            }),
                    ),
            )
    }
}

impl Render for Pane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = if self.document.is_some() {
            self.note(cx).into_any_element()
        } else {
            self.empty(cx).into_any_element()
        };
        div()
            .key_context(KEY_CONTEXT)
            .size_full()
            .on_action(cx.listener(|this, _: &Save, _, cx| {
                this.save(cx);
            }))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fs, path::PathBuf, rc::Rc, time::Duration};

    use gpui_kit::{
        AnyWindowHandle, Subscription, TestAppContext, WindowHandle, base::Root,
        component::input::Rope, test::TestWindowExt,
    };
    use lsp_types::ShowDocumentParams;
    use std::os::unix::fs::PermissionsExt as _;
    use tempfile::TempDir;

    use super::*;

    /// A library over a temporary vault, with one pane in a test window.
    struct Fixture {
        dir: TempDir,
        pane: Entity<Pane>,
        window: WindowHandle<Root>,
        events: Rc<RefCell<Vec<PaneEvent>>>,
        _events: Subscription,
    }

    fn setup(cx: &mut TestAppContext, notes: &[(&str, &str)]) -> Fixture {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in notes {
            write_file(dir.path(), name, text.as_bytes());
        }
        let library = cx.new(|_| Library::open(dir.path()).unwrap());
        let mut pane = None;
        let window = cx.add_window({
            let library = library.clone();
            |window, cx| {
                let view = cx.new(|cx| Pane::new(library, window, cx));
                pane = Some(view.clone());
                Root::new(view, window, cx)
            }
        });
        let pane = pane.unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let subscription = cx.update(|cx| {
            cx.subscribe(&pane, move |_, event: &PaneEvent, _| {
                log.borrow_mut().push(event.clone());
            })
        });
        Fixture {
            dir,
            pane,
            window,
            events,
            _events: subscription,
        }
    }

    fn write_file(root: &Path, name: &str, bytes: &[u8]) {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }

    fn note(name: &str) -> NotePath {
        NotePath::new(name).unwrap()
    }

    impl Fixture {
        fn file(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.file(name)).unwrap()
        }

        fn write_outside(&self, name: &str, text: &str) {
            fs::write(self.file(name), text).unwrap();
        }

        fn with_pane<R>(
            &self,
            cx: &mut TestAppContext,
            run: impl FnOnce(&mut Pane, &mut Window, &mut Context<Pane>) -> R,
        ) -> R {
            let pane = self.pane.clone();
            cx.update_window(self.handle(), |_, window, cx| {
                pane.update(cx, |pane, cx| run(pane, window, cx))
            })
            .unwrap()
        }

        fn handle(&self) -> AnyWindowHandle {
            self.window.into()
        }

        fn open(&self, cx: &mut TestAppContext, name: &str) -> bool {
            self.with_pane(cx, |pane, window, cx| pane.open(&note(name), window, cx))
        }

        fn text(&self, cx: &mut TestAppContext) -> String {
            self.pane.read_with(cx, |pane, cx| pane.text(cx))
        }

        fn edited(&self, cx: &mut TestAppContext) -> bool {
            self.pane.read_with(cx, |pane, _| pane.edited)
        }

        fn type_text(&self, cx: &mut TestAppContext, text: &str) {
            cx.update_window(self.handle(), |_, window, cx| window.input(text, cx))
                .unwrap();
            cx.run_until_parked();
        }

        fn press(&self, cx: &mut TestAppContext, key: &str) {
            cx.update_window(self.handle(), |_, window, cx| window.press(key, cx))
                .unwrap();
            cx.run_until_parked();
        }

        fn check_disk(&self, cx: &mut TestAppContext) {
            self.with_pane(cx, |pane, window, cx| pane.check_disk(window, cx));
        }

        /// Lets the test clock run, as time passing in the app.
        fn advance(&self, cx: &mut TestAppContext, by: Duration) {
            cx.executor().advance_clock(by);
            cx.run_until_parked();
        }

        /// Whether the window shows an element with this id.
        fn shows(&self, cx: &mut TestAppContext, id: &str) -> bool {
            cx.update_window(self.handle(), |_, window, cx| {
                window.render_frame(cx);
                window.try_find(id.to_owned()).is_some()
            })
            .unwrap()
        }

        fn click(&self, cx: &mut TestAppContext, id: &str) {
            cx.update_window(self.handle(), |_, window, cx| {
                window.click(id.to_owned(), cx)
            })
            .unwrap();
            cx.run_until_parked();
        }

        fn click_choice(&self, cx: &mut TestAppContext, index: usize) {
            cx.update_window(self.handle(), |_, window, cx| {
                window.click(("choose", index), cx)
            })
            .unwrap();
            cx.run_until_parked();
        }

        fn events(&self) -> Vec<PaneEvent> {
            self.events.borrow().clone()
        }
    }

    #[test]
    fn finds_the_web_address_under_the_cursor() {
        let text = "See [the é data](https://example.org/a?b=1). Or <http://x.org/>, not https://";
        let at = |needle: &str| text.find(needle).unwrap() + 3;
        let found = |offset| web_address(text, offset).map(|range| &text[range]);
        assert_eq!(
            found(at("https://example")),
            Some("https://example.org/a?b=1")
        );
        assert_eq!(found(at("http://x")), Some("http://x.org/"));
        assert_eq!(found(at("the é")), None);
        assert_eq!(found(text.len()), None);
    }

    #[gpui_kit::test]
    fn following_a_web_address_opens_the_browser(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "https://example.org/a and more")]);
        fixture.with_pane(cx, |pane, window, cx| pane.open(&note("A.md"), window, cx));
        fixture.with_pane(cx, |pane, _, cx| pane.follow_at(5, cx));
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.org/a"));
        assert!(fixture.events.borrow().is_empty());
    }

    /// Run with `cargo test --release -p neon --lib typing_cost -- --ignored --nocapture`.
    #[ignore = "measures time; only means something in a release build"]
    #[gpui_kit::test]
    fn typing_cost(cx: &mut TestAppContext) {
        let line = "Some *ordinary* words with a [[Link]] and a bit more text.\n";
        for kilobytes in [10, 15, 190, 1024] {
            let text = line.repeat(kilobytes * 1024 / line.len());
            let fixture = setup(cx, &[("A.md", &text)]);
            fixture.with_pane(cx, |pane, window, cx| {
                pane.set_vim(true, cx);
                pane.open(&note("A.md"), window, cx)
            });
            let mut times: Vec<f64> = (0..60)
                .map(|_| {
                    let start = std::time::Instant::now();
                    cx.update_window(fixture.handle(), |_, window, cx| window.input("a", cx))
                        .unwrap();
                    start.elapsed().as_secs_f64() * 1000.
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!(
                "{kilobytes} KB: a key takes {:.1} ms, at worst {:.1} ms",
                times[30], times[59]
            );
            let start = std::time::Instant::now();
            cx.update_window(fixture.handle(), |_, window, cx| window.press("j", cx))
                .unwrap();
            println!(
                "  a Vim motion: {:.1} ms",
                start.elapsed().as_secs_f64() * 1000.
            );
            let start = std::time::Instant::now();
            fixture.with_pane(cx, |pane, _, cx| pane.relink_now(cx));
            println!(
                "  redrawing links: {:.1} ms",
                start.elapsed().as_secs_f64() * 1000.
            );
        }
    }

    #[gpui_kit::test]
    fn the_text_fills_the_pane(cx: &mut TestAppContext) {
        let long = "line\n".repeat(200);
        let fixture = setup(cx, &[("A.md", &long)]);
        fixture.with_pane(cx, |pane, window, cx| pane.open(&note("A.md"), window, cx));
        cx.update_window(fixture.handle(), |_, window, cx| window.render_frame(cx))
            .unwrap();
        let (shown, expected) = fixture.with_pane(cx, |pane, window, cx| {
            let state = pane.editor.read(cx);
            let height = window.viewport_size().height - px(44.);
            let lines = height / state.line_height().unwrap();
            (state.visible_row_range().unwrap().len(), lines as usize)
        });
        assert!(shown + 2 >= expected, "{shown} of about {expected} lines");
    }

    #[gpui_kit::test]
    fn a_file_that_comes_back_clears_the_banner(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "text\n")]);
        fixture.with_pane(cx, |pane, window, cx| pane.open(&note("A.md"), window, cx));
        fs::remove_file(fixture.file("A.md")).unwrap();
        fixture.with_pane(cx, |pane, window, cx| pane.check_disk(window, cx));
        assert!(!fixture.with_pane(cx, |pane, _, cx| pane.save(cx)));

        fixture.write_outside("A.md", "new text\n");
        fixture.with_pane(cx, |pane, window, cx| pane.check_disk(window, cx));

        assert!(fixture.with_pane(cx, |pane, _, cx| pane.save(cx)));
        assert_eq!(
            fixture.with_pane(cx, |pane, _, cx| pane.text(cx)),
            "new text\n"
        );
    }

    #[gpui_kit::test]
    fn opening_shows_the_text_with_the_cursor_at_the_start(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "# Title\n\nBody")]);
        assert!(fixture.open(cx, "Note.md"));
        assert_eq!(fixture.text(cx), "# Title\n\nBody");
        assert_eq!(
            fixture.pane.read_with(cx, |pane, _| pane.path().cloned()),
            Some(note("Note.md"))
        );
        assert!(!fixture.edited(cx));
        assert!(fixture.shows(cx, "note-text"));
    }

    #[gpui_kit::test]
    fn no_note_shows_the_empty_state_with_the_connect_command(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[]);
        assert!(fixture.shows(cx, "copy-mcp"));
        assert!(!fixture.shows(cx, "note-text"));
    }

    #[gpui_kit::test]
    fn typing_is_saved_a_second_after_the_last_edit(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one")]);
        fixture.open(cx, "Note.md");

        fixture.type_text(cx, "x");
        assert!(fixture.edited(cx));
        assert_eq!(fixture.read("Note.md"), "one");

        fixture.advance(cx, Duration::from_millis(900));
        fixture.type_text(cx, "y");
        fixture.advance(cx, Duration::from_millis(900));
        assert_eq!(
            fixture.read("Note.md"),
            "one",
            "the timer restarts on each edit"
        );

        fixture.advance(cx, Duration::from_millis(200));
        assert_eq!(fixture.read("Note.md"), "xyone");
        assert!(!fixture.edited(cx));
    }

    #[gpui_kit::test]
    fn opening_another_note_saves_first_and_undo_stays_in_its_note(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "a"), ("B.md", "b")]);
        fixture.open(cx, "A.md");
        fixture.type_text(cx, "1");

        assert!(fixture.open(cx, "B.md"));
        assert_eq!(fixture.read("A.md"), "1a");
        assert_eq!(fixture.text(cx), "b");
        assert!(!fixture.edited(cx), "opening is not an edit");

        fixture.press(cx, "cmd-z");
        assert_eq!(fixture.text(cx), "b", "undo does not go back into A");
    }

    #[gpui_kit::test]
    fn an_external_change_with_no_edits_appears(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one")]);
        fixture.open(cx, "Note.md");

        fixture.write_outside("Note.md", "two");
        fixture.check_disk(cx);
        assert_eq!(fixture.text(cx), "two");
        assert!(!fixture.edited(cx));
        assert!(!fixture.shows(cx, "keep-mine"));
    }

    #[gpui_kit::test]
    fn an_external_change_with_edits_asks_and_keep_mine_writes_mine(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one"), ("Other.md", "other")]);
        fixture.open(cx, "Note.md");
        fixture.type_text(cx, "!");

        fixture.write_outside("Note.md", "theirs");
        fixture.check_disk(cx);
        assert!(fixture.shows(cx, "keep-mine"));
        assert!(fixture.shows(cx, "use-theirs"));
        assert_eq!(fixture.text(cx), "!one", "my edits stay in the editor");

        fixture.advance(cx, Duration::from_secs(2));
        assert_eq!(
            fixture.read("Note.md"),
            "theirs",
            "autosave does nothing while asking"
        );
        assert!(!fixture.with_pane(cx, |pane, window, cx| pane.open(
            &note("Other.md"),
            window,
            cx
        )));

        fixture.click(cx, "keep-mine");
        assert_eq!(fixture.read("Note.md"), "!one");
        assert!(!fixture.shows(cx, "keep-mine"));
        assert!(!fixture.edited(cx));
    }

    #[gpui_kit::test]
    fn an_external_reload_keeps_the_cursor_where_it_was(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one two")]);
        fixture.open(cx, "Note.md");
        for _ in 0..4 {
            fixture.press(cx, "right");
        }

        fixture.write_outside("Note.md", "zero one two");
        fixture.check_disk(cx);
        fixture.type_text(cx, "!");
        assert_eq!(fixture.text(cx), "zero! one two");
    }

    #[gpui_kit::test]
    fn use_theirs_loads_what_is_on_disk_at_the_click(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one")]);
        fixture.open(cx, "Note.md");
        fixture.type_text(cx, "!");
        fixture.write_outside("Note.md", "two");
        fixture.check_disk(cx);

        fixture.write_outside("Note.md", "three");
        fixture.click(cx, "use-theirs");
        assert_eq!(fixture.text(cx), "three");
        assert!(!fixture.edited(cx));
        assert!(!fixture.shows(cx, "use-theirs"));

        fixture.advance(cx, Duration::from_secs(2));
        assert_eq!(fixture.read("Note.md"), "three");
    }

    #[gpui_kit::test]
    fn a_deleted_note_can_be_restored(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one")]);
        fixture.open(cx, "Note.md");
        fixture.type_text(cx, "!");
        fs::remove_file(fixture.file("Note.md")).unwrap();

        fixture.check_disk(cx);
        assert!(fixture.shows(cx, "restore"));
        assert!(fixture.shows(cx, "close-note"));
        fixture.advance(cx, Duration::from_secs(2));
        assert!(
            !fixture.file("Note.md").exists(),
            "autosave does nothing while asking"
        );

        fixture.click(cx, "restore");
        assert_eq!(fixture.read("Note.md"), "!one");
        assert!(!fixture.shows(cx, "restore"));
    }

    #[gpui_kit::test]
    fn a_deleted_note_can_be_closed_even_without_edits(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one")]);
        fixture.open(cx, "Note.md");
        fs::remove_file(fixture.file("Note.md")).unwrap();

        fixture.check_disk(cx);
        assert!(fixture.shows(cx, "close-note"));
        fixture.click(cx, "close-note");
        assert_eq!(fixture.events(), [PaneEvent::Closed]);
        assert_eq!(
            fixture.pane.read_with(cx, |pane, _| pane.path().cloned()),
            None
        );
        assert!(fixture.shows(cx, "copy-mcp"));
    }

    #[gpui_kit::test]
    fn following_a_link_by_keyboard_asks_the_app_to_open_it(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Top.md", "see [[Other]]"), ("Other.md", "x")]);
        fixture.open(cx, "Top.md");
        for _ in 0..7 {
            fixture.press(cx, "right");
        }

        fixture.press(cx, "cmd-enter");
        assert_eq!(fixture.events(), [PaneEvent::Follow(note("Other.md"))]);
        assert_eq!(
            fixture.text(cx),
            "see [[Other]]",
            "following changes no text"
        );
    }

    #[gpui_kit::test]
    fn following_a_missing_link_asks_to_create_it(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Top.md", "[[Nope]]")]);
        fixture.open(cx, "Top.md");
        fixture.press(cx, "right");

        fixture.press(cx, "cmd-enter");
        assert_eq!(fixture.events(), [PaneEvent::Create(note("Nope.md"))]);
    }

    #[gpui_kit::test]
    fn an_ambiguous_link_offers_each_note(cx: &mut TestAppContext) {
        let fixture = setup(
            cx,
            &[
                ("Top.md", "[[Kamio]]"),
                ("Work/Kamio.md", "w"),
                ("Home/Kamio.md", "h"),
            ],
        );
        fixture.open(cx, "Top.md");
        fixture.press(cx, "right");

        fixture.press(cx, "cmd-enter");
        assert!(fixture.events().is_empty());
        assert!(fixture.shows(cx, "close-banner"));

        fixture.click_choice(cx, 1);
        assert_eq!(fixture.events(), [PaneEvent::Follow(note("Work/Kamio.md"))]);
    }

    #[gpui_kit::test]
    fn a_heading_link_to_this_note_moves_the_cursor_to_the_heading(cx: &mut TestAppContext) {
        let fixture = setup(
            cx,
            &[("Top.md", "# Top\n\ntext [[#Notes]]\n\n## Notes\nmore")],
        );
        fixture.open(cx, "Top.md");
        for _ in 0..15 {
            fixture.press(cx, "right");
        }
        fixture.press(cx, "cmd-enter");
        assert!(fixture.events().is_empty());
        fixture.type_text(cx, "!");
        assert_eq!(
            fixture.text(cx),
            "# Top\n\ntext [[#Notes]]\n\n!## Notes\nmore"
        );
    }

    #[gpui_kit::test]
    fn completing_a_link_inserts_the_name_and_the_closing_brackets(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Top.md", ""), ("Kamio.md", "k")]);
        fixture.open(cx, "Top.md");
        fixture.type_text(cx, "[[Kam");
        fixture.press(cx, "enter");
        assert_eq!(fixture.text(cx), "[[Kamio]]");
    }

    #[gpui_kit::test]
    fn completing_keeps_closing_brackets_that_already_follow(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Top.md", "[[]]"), ("Kamio.md", "k")]);
        fixture.open(cx, "Top.md");
        fixture.press(cx, "right");
        fixture.press(cx, "right");
        fixture.type_text(cx, "Kam");
        fixture.press(cx, "enter");
        assert_eq!(fixture.text(cx), "[[Kamio]]");
    }

    #[gpui_kit::test]
    fn a_failed_save_says_why_and_can_be_tried_again(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Note.md", "one")]);
        fixture.open(cx, "Note.md");
        fixture.type_text(cx, "!");
        let root = fixture.dir.path().to_owned();

        fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
        fixture.advance(cx, Duration::from_secs(2));
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(fixture.shows(cx, "try-again"));
        assert_eq!(fixture.read("Note.md"), "one");

        fixture.click(cx, "try-again");
        assert_eq!(fixture.read("Note.md"), "!one");
        assert!(!fixture.shows(cx, "try-again"));
    }

    #[gpui_kit::test]
    fn an_unedited_crlf_file_stays_byte_identical(cx: &mut TestAppContext) {
        let crlf = "first line\r\nsecond line\r\n";
        let fixture = setup(cx, &[("Crlf.md", crlf), ("Other.md", "other")]);
        fixture.open(cx, "Crlf.md");
        assert_eq!(
            fixture.text(cx),
            crlf,
            "the editor keeps the file's line endings"
        );
        assert!(!fixture.edited(cx));

        fixture.press(cx, "cmd-s");
        assert!(fixture.open(cx, "Other.md"));
        assert_eq!(fs::read(fixture.file("Crlf.md")).unwrap(), crlf.as_bytes());
        assert!(!fixture.edited(cx));
    }

    #[gpui_kit::test]
    fn a_link_hook_follows_the_link_it_was_given(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Top.md", "see [[Other]]"), ("Other.md", "x")]);
        fixture.open(cx, "Top.md");
        let pane = fixture.pane.downgrade();
        let handler = show_link(pane);
        let params = ShowDocumentParams {
            uri: format!("{LINK_SCHEME}4").parse().unwrap(),
            external: None,
            take_focus: None,
            selection: None,
        };
        let handled = cx
            .update_window(fixture.handle(), |_, window, cx| {
                handler(&params, window, cx)
            })
            .unwrap();
        assert!(handled);
        cx.run_until_parked();
        assert_eq!(fixture.events(), [PaneEvent::Follow(note("Other.md"))]);
    }

    #[test]
    fn a_name_is_offered_only_after_an_open_brackets_on_its_line() {
        let rope = Rope::from("see [[Ka");
        assert_eq!(typed_name(&rope, 8), Some((6, "Ka".to_owned())));
        assert_eq!(typed_name(&Rope::from("[[Ka]]"), 6), None);
        assert_eq!(typed_name(&Rope::from("[[Ka\nnext"), 9), None);
        assert_eq!(typed_name(&Rope::from("[[Ka|alias"), 10), None);
        assert_eq!(typed_name(&Rope::from("no link"), 7), None);
    }

    #[test]
    fn link_locations_name_the_link_by_offset() {
        let rope = Rope::from("a\n[[Two]]");
        let locations = link_locations(&rope, 2..9);
        assert_eq!(locations[0].target_uri.as_str(), "neon-link:2");
        assert_eq!(locations[0].origin_selection_range.unwrap().end.line, 1);
        assert_eq!(link_offset_of(&locations[0].target_uri), Some(2));
    }

    fn link_offset_of(uri: &Uri) -> Option<usize> {
        uri.as_str().strip_prefix(LINK_SCHEME)?.parse().ok()
    }

    #[test]
    fn headings_are_found_by_title_ignoring_case_and_level() {
        let text = "# Top\n\n### Notes\nbody\n## Other";
        assert_eq!(heading_offset(text, "notes"), Some(7));
        assert_eq!(heading_offset(text, "Missing"), None);
        assert_eq!(heading_offset("text Notes", "Notes"), None);
    }

    #[test]
    fn the_command_names_the_server_that_came_with_the_app() {
        assert_eq!(mcp_command(None), "claude mcp add neon -- neon-mcp");
        assert_eq!(
            mcp_command(Some(Path::new("/My Apps/Neon.app/Contents/MacOS/neon"))),
            "claude mcp add neon -- '/My Apps/Neon.app/Contents/MacOS/neon-mcp'"
        );
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        let server = |app: &str| bundled_server(Path::new(app));
        let installed = "/Applications/Neon.app/Contents/MacOS/neon-mcp";
        assert_eq!(server("/usr/local/bin/neon"), None);
        assert_eq!(
            server("/Volumes/Neon/Neon.app/Contents/MacOS/neon").as_deref(),
            Some(installed)
        );
        assert_eq!(
            server("/Users/me/My Apps/Neon.app/Contents/MacOS/neon").as_deref(),
            Some("/Users/me/My Apps/Neon.app/Contents/MacOS/neon-mcp")
        );
    }

    /// Presses keys written as `cw`, with special ones as `<escape>`.
    fn vim(fixture: &Fixture, cx: &mut TestAppContext, keys: &str) {
        let mut rest = keys;
        while !rest.is_empty() {
            let (key, after) = match rest.strip_prefix('<') {
                Some(named) => named.split_once('>').unwrap(),
                None => rest.split_at(1),
            };
            let key = match key {
                " " => "space".to_owned(),
                key if key.len() == 1 && key.as_bytes()[0].is_ascii_uppercase() => {
                    format!("shift-{}", key.to_lowercase())
                }
                key => key.to_owned(),
            };
            cx.update_window(fixture.handle(), |_, window, cx| {
                window.press(&key, cx);
                window.render_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
            rest = after;
        }
    }

    fn vim_setup(cx: &mut TestAppContext, text: &str) -> Fixture {
        let fixture = setup(cx, &[("A.md", text), ("B.md", "b")]);
        fixture.pane.update(cx, |pane, cx| pane.set_vim(true, cx));
        assert!(fixture.open(cx, "A.md"));
        fixture
    }

    #[gpui_kit::test]
    fn vim_keys_edit_and_typing_goes_to_the_editor(cx: &mut TestAppContext) {
        let fixture = vim_setup(cx, "one two three\nnext\n");
        vim(&fixture, cx, "wcw");
        fixture.type_text(cx, "2");
        vim(&fixture, cx, "<escape>");
        assert_eq!(fixture.text(cx), "one 2 three\nnext\n");
        vim(&fixture, cx, "w.");
        assert_eq!(fixture.text(cx), "one 2 2\nnext\n");
        vim(&fixture, cx, "ddp");
        assert_eq!(fixture.text(cx), "next\none 2 2\n");
    }

    #[gpui_kit::test]
    fn vim_undo_takes_back_a_whole_change(cx: &mut TestAppContext) {
        let fixture = vim_setup(cx, "one two\n");
        vim(&fixture, cx, "cw");
        fixture.type_text(cx, "1");
        fixture.type_text(cx, "0");
        vim(&fixture, cx, "<escape>o");
        fixture.type_text(cx, "more");
        vim(&fixture, cx, "<escape>");
        assert_eq!(fixture.text(cx), "10 two\nmore\n");
        vim(&fixture, cx, "u");
        assert_eq!(fixture.text(cx), "10 two\n");
        vim(&fixture, cx, "u");
        assert_eq!(fixture.text(cx), "one two\n");
        vim(&fixture, cx, "<ctrl-r>");
        assert_eq!(fixture.text(cx), "10 two\n");
        // Undo leaves a cursor, not a selection that the next key would act on.
        vim(&fixture, cx, "x");
        assert_eq!(fixture.text(cx), "0 two\n");
    }

    #[gpui_kit::test]
    fn vim_visual_mode_selects_what_the_editor_shows(cx: &mut TestAppContext) {
        let fixture = vim_setup(cx, "one two\nnext\n");
        vim(&fixture, cx, "ve");
        fixture.pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.editor.read(cx).selected_range(), 0..3);
        });
        vim(&fixture, cx, "<escape>Vjy");
        vim(&fixture, cx, "P");
        assert_eq!(fixture.text(cx), "one two\nnext\none two\nnext\n");
    }

    #[gpui_kit::test]
    fn vim_leaves_other_keys_and_other_notes_alone(cx: &mut TestAppContext) {
        let fixture = vim_setup(cx, "one\n");
        vim(&fixture, cx, "x<cmd-s>");
        assert_eq!(fixture.read("A.md"), "ne\n");
        vim(&fixture, cx, "i");
        assert!(fixture.open(cx, "B.md"));
        vim(&fixture, cx, "x");
        assert_eq!(fixture.text(cx), "", "a new note starts in normal mode");
        fixture.pane.update(cx, |pane, cx| pane.set_vim(false, cx));
        fixture.type_text(cx, "x");
        assert_eq!(fixture.text(cx), "x");
    }

    #[gpui_kit::test]
    fn vim_commands_leave_the_pane(cx: &mut TestAppContext) {
        let fixture = vim_setup(cx, "see [[B]]\n");
        vim(&fixture, cx, "$gd<ctrl-o>:q<enter>");
        assert_eq!(
            *fixture.events.borrow(),
            [
                PaneEvent::Follow(NotePath::new("B.md").unwrap()),
                PaneEvent::Back,
                PaneEvent::Quit
            ]
        );
        vim(&fixture, cx, "x:w<enter>");
        assert_eq!(fixture.read("A.md"), "see [[B]\n");
    }
}
