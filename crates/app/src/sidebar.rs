//! The list on the left: the inbox, the projects and the other notes.
//!
//! The sidebar changes nothing in the vault. It emits what the user asked for,
//! because placing a note that is open must first save it.
//!
//! Element ids, for the glue and the tests:
//! - `note:<path>` on every note row (inbox, project and other notes),
//! - `project:<name>` on a project row (a click toggles it),
//! - `move:<path>` on the "Move to project" button of an inbox row,
//! - `section:inbox`, `section:projects`, `section:notes` on the section labels,
//! - `new-note` and `new-project` on the header and section buttons,
//! - `name-field` on the inline name field, `inbox-empty` on the empty line.
//!
//! Right-clicking a note row and pressing its move button open the same menu.

use std::{collections::BTreeSet, ops::Range, rc::Rc, time::Duration, time::SystemTime};

use gpui_kit::component::{
    ActiveTheme, IconName, Sizable as _, VirtualListScrollHandle,
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_virtual_list,
};
use gpui_kit::{
    AnyElement, App, AppContext, ClickEvent, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Render, ScrollStrategy,
    SharedString, Size, StatefulInteractiveElement, Styled, Subscription, TestSupportExt as _,
    Window, div, prelude::FluentBuilder as _, px, size,
};
use neon_vault::{InboxItem, NotePath, PROJECTS};

use crate::library::Library;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarEvent {
    Open(NotePath),
    /// Move a note into an existing project.
    Place {
        note: NotePath,
        project: String,
    },
    /// Make a project, then move `place` into it if given.
    CreateProject {
        name: String,
        place: Option<NotePath>,
    },
    /// Make a note with this name and open it.
    CreateNote(String),
}

pub struct Sidebar {
    library: Entity<Library>,
    selected: Option<NotePath>,
    /// Names of the projects the user opened. Kept across library changes.
    open: BTreeSet<String>,
    /// Everything on screen, flattened. Rebuilt only by `rebuild`.
    rows: Vec<Row>,
    /// The height of each row, for the virtual list.
    sizes: Rc<Vec<Size<Pixels>>>,
    scroll: VirtualListScrollHandle,
    field: Option<Field>,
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
            rows: Vec::new(),
            sizes: Rc::new(Vec::new()),
            scroll: VirtualListScrollHandle::new(),
            field: None,
        };
        sidebar.rebuild(cx);
        sidebar
    }

    /// Marks the open note, opens its project, and scrolls to its row only if it
    /// is out of sight.
    pub fn select(&mut self, note: Option<NotePath>, cx: &mut Context<Self>) {
        let project = note.as_ref().and_then(project_of).map(str::to_owned);
        self.selected = note;
        let opened = project.is_some_and(|name| self.open.insert(name));
        if opened {
            self.rebuild(cx);
        } else {
            cx.notify();
        }
        self.reveal_selected();
    }

    /// Shows the field that asks for a new note's name, and focuses it.
    pub fn ask_note_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_field(Ask::NoteName, window, cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.rows = build_rows(self.library.read(cx), &self.open, SystemTime::now());
        self.sizes = Rc::new(
            self.rows
                .iter()
                .map(|row| size(px(0.), row.height()))
                .collect(),
        );
        cx.notify();
    }

    fn toggle(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.open.remove(name) {
            self.open.insert(name.to_owned());
        }
        self.rebuild(cx);
    }

    fn reveal_selected(&self) {
        let Some(path) = &self.selected else { return };
        let Some(index) = self
            .rows
            .iter()
            .position(|row| row.note_path() == Some(path))
        else {
            return;
        };
        let scroll = self.scroll.base_handle();
        let top = self
            .sizes
            .iter()
            .take(index)
            .fold(px(0.), |sum, row| sum + row.height);
        let bottom = top + self.sizes[index].height;
        let shown_top = -scroll.offset().y;
        let shown_bottom = shown_top + scroll.bounds().size.height;
        if top < shown_top || bottom > shown_bottom {
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    fn is_selected(&self, path: &NotePath) -> bool {
        self.selected.as_ref() == Some(path)
    }

    fn open_field(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        let label = ask.placeholder();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(label.clone()));
        let events = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            this.on_field_event(event, cx);
        });
        input.update(cx, |state, cx| state.focus(window, cx));
        self.field = Some(Field {
            ask,
            input,
            label,
            _events: events,
        });
        cx.notify();
    }

    fn hide_field(&mut self, cx: &mut Context<Self>) {
        self.field = None;
        cx.notify();
    }

    fn field_text(&self, cx: &App) -> String {
        self.field
            .as_ref()
            .map(|field| field.input.read(cx).value().trim().to_owned())
            .unwrap_or_default()
    }

    fn on_field_event(&mut self, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::PressEnter { .. } => self.submit_field(cx),
            InputEvent::Blur if self.field_text(cx).is_empty() => self.hide_field(cx),
            _ => {}
        }
    }

    fn submit_field(&mut self, cx: &mut Context<Self>) {
        let text = self.field_text(cx);
        if text.is_empty() {
            return;
        }
        let Some(field) = self.field.take() else {
            return;
        };
        let event = match field.ask {
            Ask::NoteName => SidebarEvent::CreateNote(text),
            Ask::ProjectName => SidebarEvent::CreateProject {
                name: text,
                place: None,
            },
            Ask::ProjectFor(note) => SidebarEvent::CreateProject {
                name: text,
                place: Some(note),
            },
        };
        cx.emit(event);
        cx.notify();
    }

    fn drop_note(&mut self, note: &DraggedNote, project: &str, cx: &mut Context<Self>) {
        if project_of(&note.path) != Some(project) {
            cx.emit(SidebarEvent::Place {
                note: note.path.clone(),
                project: project.to_owned(),
            });
        }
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
                new_project,
            } => self.section(id, title, *count, *new_project, cx),
            Row::Empty => empty_line(cx),
            Row::Inbox { path, meta } => self.inbox_row(path, meta, cx),
            Row::Project { name, notes, open } => self.project_row(name, *notes, *open, cx),
            Row::Note {
                path,
                label,
                detail,
                indented,
            } => self.note_line(path, label, detail.as_deref(), *indented, cx),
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
            .px(px(12.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(folder),
            )
            .child(
                Button::new("new-note")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .tooltip("New note")
                    .accessibility_label("New note")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.ask_note_name(window, cx);
                    })),
            )
    }

    fn section(
        &self,
        id: &'static str,
        title: &'static str,
        count: Option<usize>,
        new_project: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let label = div()
            .flex()
            .gap_1()
            .child(title)
            .when_some(count, |row, n| row.child(n.to_string()));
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
            .when(new_project, |row| {
                row.child(
                    Button::new("new-project")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .tooltip("New project")
                        .accessibility_label("New project")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_field(Ask::ProjectName, window, cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn project_row(
        &self,
        name: &str,
        notes: usize,
        open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (hover, drop, muted) = (
            theme.sidebar_accent,
            theme.drop_target,
            theme.muted_foreground,
        );
        let chevron = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let (toggle, target, dropped_on) = (name.to_owned(), name.to_owned(), name.to_owned());
        div()
            .id(format!("project:{name}"))
            .test_support()
            .aria_label(format!("Project {name}"))
            .w_full()
            .px(px(8.))
            .h(px(ROW_HEIGHT))
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap_1()
            .hover(move |style| style.bg(hover))
            .drag_over::<DraggedNote>(move |style, note, _, _| {
                if project_of(&note.path) == Some(target.as_str()) {
                    style
                } else {
                    style.bg(drop)
                }
            })
            .on_drop(cx.listener(move |this, note: &DraggedNote, _, cx| {
                this.drop_note(note, &dropped_on, cx);
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle(&toggle, cx);
            }))
            .child(div().flex_none().child(chevron_icon(chevron)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(name.to_owned()),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(notes.to_string()),
            )
            .into_any_element()
    }

    fn inbox_row(&self, path: &NotePath, meta: &str, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.is_selected(path);
        let muted = cx.theme().muted_foreground;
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
        let menu = self.place_menu(path, cx);
        self.note_row(path, px(INBOX_HEIGHT), selected, false, cx)
            .child(text)
            .child(slot)
            .context_menu(menu)
            .into_any_element()
    }

    fn note_line(
        &self,
        path: &NotePath,
        label: &str,
        detail: Option<&str>,
        indented: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.is_selected(path);
        let muted = cx.theme().muted_foreground;
        let menu = self.place_menu(path, cx);
        self.note_row(path, px(ROW_HEIGHT), selected, indented, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(label.to_owned()),
            )
            .when_some(detail, |row, folder| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(muted)
                        .child(folder.to_owned()),
                )
            })
            .context_menu(menu)
            .into_any_element()
    }

    /// The part shared by every note row: id, colours, a click that opens the
    /// note, and a drag that carries it to a project.
    fn note_row(
        &self,
        path: &NotePath,
        height: Pixels,
        selected: bool,
        indented: bool,
        cx: &mut Context<Self>,
    ) -> impl Styled + StatefulInteractiveElement + ParentElement + IntoElement + use<> {
        let theme = cx.theme();
        let (accent, accent_text, hover) = (
            theme.sidebar_accent,
            theme.sidebar_accent_foreground,
            theme.sidebar_accent,
        );
        let open = path.clone();
        let drag = DraggedNote {
            path: path.clone(),
            name: SharedString::from(path.name().to_owned()),
        };
        div()
            .id(format!("note:{path}"))
            .test_support()
            .group(GROUP)
            .aria_label(path.as_str().to_owned())
            .w_full()
            .pl(px(if indented { 22. } else { 8. }))
            .pr(px(8.))
            .h(height)
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .hover(move |style| style.bg(hover))
            .when(selected, |row| row.bg(accent).text_color(accent_text))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(SidebarEvent::Open(open.clone()));
            }))
            .on_drag(drag, |drag: &DraggedNote, _, _, cx| {
                cx.new(|_| DragPreview(drag.name.clone()))
            })
    }

    fn move_button(&self, path: &NotePath, cx: &Context<Self>) -> impl IntoElement {
        Button::new(format!("move:{path}"))
            .ghost()
            .xsmall()
            .icon(IconName::Ellipsis)
            .tooltip("Move to project")
            .accessibility_label("Move to project")
            .dropdown_menu(self.place_menu(path, cx))
    }

    /// The menu of a note: every project but its own, then "New project…".
    fn place_menu(
        &self,
        note: &NotePath,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let (sidebar, library, note) = (cx.entity(), self.library.clone(), note.clone());
        move |menu, window, cx| place_menu_items(&sidebar, &library, &note, menu, window, cx)
    }

    fn field_row(&self, field: &Field, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .pb(px(6.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.hide_field(cx);
                }
            }))
            .child(
                Input::new(&field.input)
                    .id("name-field")
                    .aria_label(field.label.clone()),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .size_full()
            .flex()
            .flex_col()
            .bg(background)
            .text_color(foreground)
            .text_size(px(13.))
            .child(self.header(cx))
            .when_some(self.field.as_ref(), |this, field| {
                this.child(self.field_row(field, cx))
            })
            .child(list)
    }
}

/// What the inline field is for.
enum Ask {
    NoteName,
    ProjectName,
    /// "New project…" from the menu of this note.
    ProjectFor(NotePath),
}

impl Ask {
    fn placeholder(&self) -> String {
        match self {
            Ask::NoteName => "Note name".to_owned(),
            Ask::ProjectName => "Project name".to_owned(),
            Ask::ProjectFor(note) => format!("New project for “{}”", note.name()),
        }
    }
}

struct Field {
    ask: Ask,
    input: Entity<InputState>,
    label: String,
    _events: Subscription,
}

/// A note being dragged. Dropped on a project row, it becomes `Place`.
#[derive(Clone)]
struct DraggedNote {
    path: NotePath,
    name: SharedString,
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

/// One line of the list. The list is `Vec<Row>`; the virtual list draws only the
/// rows in view.
enum Row {
    Section {
        id: &'static str,
        title: &'static str,
        count: Option<usize>,
        new_project: bool,
    },
    Empty,
    Inbox {
        path: NotePath,
        meta: String,
    },
    Project {
        name: String,
        notes: usize,
        open: bool,
    },
    Note {
        path: NotePath,
        label: String,
        /// Muted text after the label: the folder of a note outside projects.
        detail: Option<String>,
        indented: bool,
    },
}

impl Row {
    fn height(&self) -> Pixels {
        match self {
            Row::Section { .. } => px(SECTION_HEIGHT),
            Row::Inbox { .. } => px(INBOX_HEIGHT),
            Row::Empty | Row::Project { .. } | Row::Note { .. } => px(ROW_HEIGHT),
        }
    }

    fn note_path(&self) -> Option<&NotePath> {
        match self {
            Row::Inbox { path, .. } | Row::Note { path, .. } => Some(path),
            Row::Section { .. } | Row::Empty | Row::Project { .. } => None,
        }
    }
}

fn build_rows(library: &Library, open: &BTreeSet<String>, now: SystemTime) -> Vec<Row> {
    let mut rows = Vec::new();
    let inbox = library.inbox();
    rows.push(Row::Section {
        id: "section:inbox",
        title: "Inbox",
        count: Some(inbox.len()),
        new_project: false,
    });
    if inbox.is_empty() {
        rows.push(Row::Empty);
    }
    rows.extend(inbox.iter().map(|item| Row::Inbox {
        path: item.path.clone(),
        meta: inbox_meta(item, now),
    }));

    rows.push(Row::Section {
        id: "section:projects",
        title: "Projects",
        count: None,
        new_project: true,
    });
    for project in library.projects() {
        let is_open = open.contains(&project.name);
        rows.push(Row::Project {
            name: project.name.clone(),
            notes: project.notes.len(),
            open: is_open,
        });
        if is_open {
            let prefix = format!("{PROJECTS}/{}/", project.name);
            rows.extend(project.notes.iter().map(|entry| Row::Note {
                path: entry.path.clone(),
                label: project_label(&prefix, &entry.path),
                detail: None,
                indented: true,
            }));
        }
    }

    let others = library.others();
    if !others.is_empty() {
        rows.push(Row::Section {
            id: "section:notes",
            title: "Notes",
            count: None,
            new_project: false,
        });
        rows.extend(others.iter().map(|entry| Row::Note {
            path: entry.path.clone(),
            label: entry.path.name().to_owned(),
            detail: Some(entry.path.folder().to_owned()).filter(|folder| !folder.is_empty()),
            indented: false,
        }));
    }
    rows
}

fn inbox_meta(item: &InboxItem, now: SystemTime) -> String {
    let when = ago(item.arrived, now);
    match item.provenance.as_ref().map(|known| known.agent.trim()) {
        Some(agent) if !agent.is_empty() => format!("{agent} · {when}"),
        _ => when,
    }
}

/// The path under a project folder, without `.md`: `drafts/Plan` for
/// `Projects/Orbits/drafts/Plan.md`.
fn project_label(prefix: &str, path: &NotePath) -> String {
    let rest = path.as_str().strip_prefix(prefix).unwrap_or(path.as_str());
    rest.strip_suffix(".md").unwrap_or(rest).to_owned()
}

/// The project a note is in: the folder directly under `Projects/`.
fn project_of(path: &NotePath) -> Option<&str> {
    let rest = path.as_str().strip_prefix("Projects/")?;
    let (project, _) = rest.split_once('/')?;
    Some(project)
}

fn chevron_icon(icon: IconName) -> impl IntoElement {
    gpui_kit::component::Icon::new(icon).small()
}

fn empty_line(cx: &mut Context<Sidebar>) -> AnyElement {
    div()
        .id("inbox-empty")
        .test_support()
        .h(px(ROW_HEIGHT))
        .w_full()
        .px(px(8.))
        .flex()
        .items_center()
        .text_size(px(11.))
        .text_color(cx.theme().muted_foreground)
        .child("Nothing new.")
        .into_any_element()
}

fn place_menu_items(
    sidebar: &Entity<Sidebar>,
    library: &Entity<Library>,
    note: &NotePath,
    mut menu: PopupMenu,
    _window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let current = project_of(note);
    let names: Vec<String> = library
        .read(cx)
        .projects()
        .iter()
        .map(|project| project.name.clone())
        .filter(|name| Some(name.as_str()) != current)
        .collect();
    for name in names {
        let item = PopupMenuItem::new(name.clone())
            .accessibility_label(name.clone())
            .on_click(place_into(sidebar, note, name));
        menu = menu.item(item);
    }
    menu.separator().item(
        PopupMenuItem::new("New project…")
            .accessibility_label("New project…")
            .on_click(new_project_for(sidebar, note)),
    )
}

fn place_into(
    sidebar: &Entity<Sidebar>,
    note: &NotePath,
    project: String,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let (sidebar, note) = (sidebar.clone(), note.clone());
    move |_, _, cx| {
        sidebar.update(cx, |_, cx| {
            cx.emit(SidebarEvent::Place {
                note: note.clone(),
                project: project.clone(),
            });
        });
    }
}

fn new_project_for(
    sidebar: &Entity<Sidebar>,
    note: &NotePath,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let (sidebar, note) = (sidebar.clone(), note.clone());
    move |_, window, cx| {
        sidebar.update(cx, |this, cx| {
            this.open_field(Ask::ProjectFor(note.clone()), window, cx);
        });
    }
}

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
        time::{Duration, SystemTime},
    };

    use gpui_kit::{
        AnyWindowHandle, App, MouseButton, TestAppContext, Window,
        base::Root,
        test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
    };
    use neon_vault::{NewAsset, Vault};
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

    fn open_project_row(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str) {
        let id = format!("project:{name}");
        act(cx, window, |w, cx| w.click(id, cx));
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[gpui_kit::test]
    fn rows_fill_the_sidebar_whatever_their_text(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let short = publish(&dir, "A", "Claude");
        let long = publish(&dir, &"Long title ".repeat(10), "Claude");
        let project = write(&dir, "Projects/Orbits/Plan.md");
        let sidebar = mount(cx, &dir);
        act(cx, sidebar.window, |window, cx| {
            window.resize(size(px(280.), px(600.)));
            window.render_frame(cx);
        });
        act(cx, sidebar.window, |window, _| {
            let width = window.viewport_size().width - px(12.);
            for id in [format!("note:{short}"), format!("note:{long}")] {
                assert_eq!(window.find(id.clone()).bounds().size.width, width, "{id}");
            }
            let row = window.find(format!("project:{}", project_of(&project).unwrap()));
            assert_eq!(row.bounds().size.width, width);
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
    fn move_menu_places_the_note_in_the_chosen_project(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let path = publish(&dir, "Plan", "Claude");
        vault(&dir).create_project("Orbits").unwrap();
        vault(&dir).create_project("Atlas").unwrap();
        let mounted = mount(cx, &dir);
        press_move_button(cx, mounted.window, &path);
        act(cx, mounted.window, |w, cx| click_label(w, "Atlas", cx));
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Place {
                note: path,
                project: "Atlas".to_owned(),
            }]
        );
    }

    #[gpui_kit::test]
    fn new_project_from_the_menu_carries_the_note(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let path = publish(&dir, "Plan", "Claude");
        vault(&dir).create_project("Orbits").unwrap();
        let mounted = mount(cx, &dir);
        press_move_button(cx, mounted.window, &path);
        act(cx, mounted.window, |w, cx| {
            click_label(w, "New project…", cx)
        });
        act(cx, mounted.window, |w, cx| {
            w.input("Atlas", cx);
            w.press("enter", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::CreateProject {
                name: "Atlas".to_owned(),
                place: Some(path),
            }]
        );
    }

    #[gpui_kit::test]
    fn an_empty_inbox_says_nothing_new_and_hides_the_notes_section(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find("inbox-empty").is_some());
            assert!(w.try_find("section:notes").is_none());
        });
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
            assert!(w.try_find("name-field").is_some())
        });
        act(cx, mounted.window, |w, cx| {
            w.input("Plan ", cx);
            w.press("enter", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::CreateNote("Plan".to_owned())]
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
        act(cx, mounted.window, |w, cx| w.click("new-project", cx));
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
    fn an_opened_project_shows_its_notes_and_stays_open_after_a_refresh(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        vault(&dir).create_project("Orbits").unwrap();
        let note = write(&dir, "Projects/Orbits/Two.md");
        let mounted = mount(cx, &dir);
        let row = format!("note:{note}");
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find(row.clone()).is_none())
        });
        open_project_row(cx, mounted.window, "Orbits");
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
    fn selecting_a_note_in_a_closed_project_opens_the_project(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        vault(&dir).create_project("Orbits").unwrap();
        let note = write(&dir, "Projects/Orbits/drafts/Plan.md");
        let mounted = mount(cx, &dir);
        let selected = note.clone();
        cx.update(|cx| {
            mounted
                .sidebar
                .update(cx, |sidebar, cx| sidebar.select(Some(selected), cx));
        });
        act(cx, mounted.window, |w, _| {
            assert!(w.find(format!("note:{note}")).visible());
        });
    }

    #[gpui_kit::test]
    fn the_menu_of_a_project_note_leaves_its_own_project_out(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        vault(&dir).create_project("Orbits").unwrap();
        vault(&dir).create_project("Atlas").unwrap();
        let note = write(&dir, "Projects/Orbits/Two.md");
        let mounted = mount(cx, &dir);
        open_project_row(cx, mounted.window, "Orbits");
        act(cx, mounted.window, |w, cx| {
            w.right_click(format!("note:{note}"), cx);
        });
        act(cx, mounted.window, |w, _| {
            assert!(w.try_find_by_label("Atlas").is_some());
            assert!(w.try_find_by_label("Orbits").is_none());
        });
        act(cx, mounted.window, |w, cx| click_label(w, "Atlas", cx));
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Place {
                note,
                project: "Atlas".to_owned(),
            }]
        );
    }

    #[gpui_kit::test]
    fn dragging_an_inbox_row_onto_a_project_places_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        let path = publish(&dir, "Plan", "Claude");
        vault(&dir).create_project("Orbits").unwrap();
        let mounted = mount(cx, &dir);
        act(cx, mounted.window, |w, cx| {
            w.drag_to(format!("note:{path}"), "project:Orbits", cx);
        });
        assert_eq!(
            *mounted.events.borrow(),
            [SidebarEvent::Place {
                note: path,
                project: "Orbits".to_owned(),
            }]
        );
    }

    #[gpui_kit::test]
    fn dropping_a_note_on_its_own_project_does_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        vault(&dir).create_project("Orbits").unwrap();
        let note = write(&dir, "Projects/Orbits/Two.md");
        let mounted = mount(cx, &dir);
        open_project_row(cx, mounted.window, "Orbits");
        act(cx, mounted.window, |w, cx| {
            w.drag_to(format!("note:{note}"), "project:Orbits", cx);
        });
        assert!(mounted.events.borrow().is_empty());
    }

    /// 5,000 notes in `Topics/`, named `0000` to `4999`.
    fn many_notes(dir: &TempDir) {
        fs::create_dir_all(dir.path().join("Topics")).unwrap();
        for n in 0..5_000 {
            fs::write(dir.path().join(format!("Topics/{n:04}.md")), "Text.\n").unwrap();
        }
    }

    #[gpui_kit::test]
    fn a_vault_of_five_thousand_notes_builds_only_a_screenful(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = vault_dir();
        many_notes(&dir);
        let mounted = mount(cx, &dir);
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
