//! The window's contents: it carries out what the sidebar and the pane ask for.

use std::{path::Path, time::Duration};

use futures_util::StreamExt as _;
use gpui_kit::{
    App, Bounds, Context, Entity, KeyBinding, Menu, MenuItem, OsAction, PromptLevel, Render,
    SharedString, Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowOptions,
    component::{
        Theme, WindowExt as _,
        input::{Copy, Cut, Paste, Redo, SelectAll, Undo},
        notification::Notification,
        resizable::{h_resizable, resizable_panel},
    },
    div,
    prelude::*,
    px, size,
};
use neon_vault::{Error, NotePath};
use notify::RecommendedWatcher;

use crate::{
    library::{Contents, Library},
    pane::{Pane, PaneEvent, Save},
    sidebar::{Sidebar, SidebarEvent},
    watch::watch,
};

gpui_kit::actions!(neon, [NewNote, Back, Forward, Quit]);

/// Changes arrive in bursts; wait this long after the first before reading.
const SETTLE: Duration = Duration::from_millis(150);

pub struct Workspace {
    library: Entity<Library>,
    sidebar: Entity<Sidebar>,
    pane: Entity<Pane>,
    back: Vec<NotePath>,
    forward: Vec<NotePath>,
    /// Reads the vault off the main thread.
    reading: Option<Task<()>>,
    /// Something changed while reading, so what is being read may be old.
    stale: bool,
    /// Show the open note's row once the sidebar knows where it is.
    reveal: bool,
    _watching: Option<(RecommendedWatcher, Task<()>)>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(library: Library, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let library = cx.new(|_| library);
        let sidebar = cx.new(|cx| Sidebar::new(library.clone(), window, cx));
        let pane = cx.new(|cx| Pane::new(library.clone(), window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&sidebar, window, Self::on_sidebar),
            cx.subscribe_in(&pane, window, Self::on_pane),
        ];
        Self {
            library,
            sidebar,
            pane,
            back: Vec::new(),
            forward: Vec::new(),
            reading: None,
            stale: false,
            reveal: false,
            _watching: None,
            _subscriptions: subscriptions,
        }
    }

    /// Follows changes that other programs make.
    fn start_watching(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (watcher, mut changes) = match watch(self.library.read(cx).vault().root()) {
            Ok(watching) => watching,
            Err(error) => {
                return notice(format!("Cannot watch the vault: {error}"), window, cx);
            }
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            while changes.next().await.is_some() {
                cx.background_executor().timer(SETTLE).await;
                while changes.try_recv().is_ok() {}
                if this
                    .update_in(cx, |this, window, cx| this.reload(window, cx))
                    .is_err()
                {
                    return;
                }
            }
        });
        self._watching = Some((watcher, task));
    }

    /// Reads the vault again and shows what changed.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading.is_some() {
            self.stale = true;
            return;
        }
        let vault = self.library.read(cx).vault().clone();
        let read = cx
            .background_executor()
            .spawn(async move { Contents::read(&vault) });
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            let contents = read.await;
            this.update_in(cx, |this, window, cx| this.loaded(contents, window, cx))
                .ok();
        }));
    }

    fn loaded(
        &mut self,
        contents: neon_vault::Result<Contents>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reading = None;
        if std::mem::take(&mut self.stale) {
            return self.reload(window, cx);
        }
        match contents {
            Ok(contents) => self.library.update(cx, |library, cx| {
                if library.replace(contents) {
                    cx.notify();
                }
            }),
            Err(error) => notice(format!("Could not read the vault: {error}"), window, cx),
        }
        self.pane.update(cx, |pane, cx| pane.check_disk(window, cx));
        if std::mem::take(&mut self.reveal) {
            self.select_open_note(cx);
        }
    }

    fn select_open_note(&self, cx: &mut Context<Self>) {
        let path = self.pane.read(cx).path().cloned();
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select(path, cx));
    }

    fn on_sidebar(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Open(path) => self.visit(path, window, cx),
            SidebarEvent::Place { note, project } => self.place(note, project, window, cx),
            SidebarEvent::CreateProject { name, place } => {
                let made = self.library.read(cx).vault().create_project(name);
                match (made, place) {
                    (Ok(()), Some(note)) => self.place(note, name, window, cx),
                    (Ok(()), None) => self.reload(window, cx),
                    (Err(error), _) => {
                        notice(format!("Could not make the project: {error}"), window, cx);
                    }
                }
            }
            SidebarEvent::CreateNote(name) => match note_named(name) {
                Some(path) => self.create(&path, window, cx),
                None => notice(format!("“{name}” cannot be a note's name"), window, cx),
            },
        }
    }

    fn on_pane(
        &mut self,
        _: &Entity<Pane>,
        event: &PaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PaneEvent::Follow(path) => self.visit(path, window, cx),
            PaneEvent::Create(path) => self.create(path, window, cx),
            PaneEvent::Closed => self.select_open_note(cx),
        }
    }

    fn show(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let shown = self.pane.update(cx, |pane, cx| pane.open(path, window, cx));
        if shown {
            window.set_window_title(path.name());
            self.select_open_note(cx);
        }
        shown
    }

    /// Opens a note and remembers the one before it, for Back.
    pub fn visit(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.pane.read(cx).path().cloned();
        if self.show(path, window, cx)
            && let Some(before) = before.filter(|before| before != path)
        {
            self.back.push(before);
            self.forward.clear();
        }
    }

    fn go_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.back.last().cloned() else {
            return;
        };
        let before = self.pane.read(cx).path().cloned();
        if self.show(&path, window, cx) {
            self.back.pop();
            self.forward.extend(before);
        }
    }

    fn go_forward(&mut self, _: &Forward, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.forward.last().cloned() else {
            return;
        };
        let before = self.pane.read(cx).path().cloned();
        if self.show(&path, window, cx) {
            self.forward.pop();
            self.back.extend(before);
        }
    }

    fn place(
        &mut self,
        note: &NotePath,
        project: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_open = self.pane.read(cx).path() == Some(note);
        // Text that cannot be saved must not lose the file it belongs to.
        if is_open && !self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return;
        }
        let placed = self.library.read(cx).vault().place(note, project);
        match placed {
            Ok(to) => {
                for visited in self.back.iter_mut().chain(&mut self.forward) {
                    if visited == note {
                        *visited = to.clone();
                    }
                }
                if is_open {
                    self.pane.update(cx, |pane, cx| pane.moved(to, cx));
                    self.reveal = true;
                }
                self.reload(window, cx);
            }
            Err(error) => notice(format!("Could not move the note: {error}"), window, cx),
        }
    }

    /// Makes an empty note and opens it. Opens the one that is there, if any.
    fn create(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return;
        }
        match self.library.read(cx).vault().create(path, "") {
            Ok(_) | Err(Error::Exists(_)) => {
                self.visit(path, window, cx);
                self.reveal = true;
                self.reload(window, cx);
            }
            Err(error) => notice(format!("Could not make the note: {error}"), window, cx),
        }
    }

    fn ask_note_name(&mut self, _: &NewNote, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.ask_note_name(window, cx));
    }

    /// Saves and quits. If the text cannot be saved, asks first.
    fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return cx.quit();
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "This note has edits that are not saved.",
            Some("The message above the text says why."),
            &["Cancel", "Quit without saving"],
            cx,
        );
        cx.spawn(async move |_, cx| {
            if answer.await == Ok(1) {
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .key_context("Neon")
            .on_action(cx.listener(Self::ask_note_name))
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::go_forward))
            .on_action(cx.listener(|this, _: &Quit, window, cx| this.quit(window, cx)))
            .child(
                h_resizable("columns")
                    .child(
                        resizable_panel()
                            .size(px(270.))
                            .size_range(px(180.)..px(480.))
                            .child(self.sidebar.clone()),
                    )
                    .child(resizable_panel().child(self.pane.clone())),
            )
    }
}

fn notice(message: String, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(SharedString::from(message)), cx);
}

/// The path for a note the user names. A `/` puts it in a folder. Characters that
/// would break a link to it are refused.
fn note_named(name: &str) -> Option<NotePath> {
    let name = name.strip_suffix(".md").unwrap_or(name);
    if name.contains(['[', ']', '#', '^', '|', ':']) {
        return None;
    }
    let parts: Vec<&str> = name.split('/').map(str::trim).collect();
    NotePath::new(format!("{}.md", parts.join("/"))).ok()
}

/// Opens the vault in a window and runs until the user quits.
pub fn run(folder: &Path) -> neon_vault::Result<()> {
    let library = Library::open(folder)?;
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            cx.bind_keys([
                KeyBinding::new("cmd-n", NewNote, None),
                KeyBinding::new("ctrl-cmd-left", Back, None),
                KeyBinding::new("ctrl-cmd-right", Forward, None),
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("cmd-w", Quit, None),
            ]);
            cx.set_menus(menus());
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1120.), px(760.)),
                    cx,
                ))),
                window_min_size: Some(size(px(560.), px(360.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Neon".into()),
                    ..TitlebarOptions::default()
                }),
                ..WindowOptions::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| open(library, window, cx))
                .detach_and_log_err(cx);
            cx.activate(true);
        });
    Ok(())
}

fn open(library: Library, window: &mut Window, cx: &mut App) -> Entity<Workspace> {
    Theme::sync_system_appearance(Some(window), cx);
    window
        .observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx))
        .detach();
    let workspace = cx.new(|cx| {
        let mut workspace = Workspace::new(library, window, cx);
        workspace.start_watching(window, cx);
        workspace
    });
    let closing = workspace.downgrade();
    window.on_window_should_close(cx, move |window, cx| {
        closing
            .update(cx, |workspace, cx| workspace.quit(window, cx))
            .is_err()
    });
    // Quitting from the Dock or at log-out does not pass through `Quit`.
    let quitting = workspace.downgrade();
    cx.on_app_quit(move |cx| {
        quitting
            .update(cx, |workspace, cx| {
                workspace.pane.update(cx, |pane, cx| pane.save(cx))
            })
            .ok();
        async {}
    })
    .detach();
    workspace
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Neon").items([MenuItem::action("Quit Neon", Quit)]),
        Menu::new("File").items([
            MenuItem::action("New Note", NewNote),
            MenuItem::action("Save", Save),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("Go").items([
            MenuItem::action("Back", Back),
            MenuItem::action("Forward", Forward),
        ]),
    ]
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gpui_kit::{AnyWindowHandle, TestAppContext, base::Root, test::TestWindowExt as _};
    use neon_vault::{NewAsset, Vault};
    use tempfile::TempDir;

    use super::*;

    struct Fixture {
        dir: TempDir,
        window: AnyWindowHandle,
        workspace: Entity<Workspace>,
    }

    fn note(path: &str) -> NotePath {
        NotePath::new(path).unwrap()
    }

    fn setup(cx: &mut TestAppContext, notes: &[(&str, &str)]) -> Fixture {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        for (path, text) in notes {
            vault.create(&note(path), text).unwrap();
        }
        let library = Library::open(dir.path()).unwrap();
        let mut made = None;
        let window = cx.add_window(|window, cx| {
            let workspace = cx.new(|cx| Workspace::new(library, window, cx));
            made = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        Fixture {
            dir,
            window: window.into(),
            workspace: made.unwrap(),
        }
    }

    impl Fixture {
        /// Runs `step` on a drawn window, then lets all work finish.
        fn act(&self, cx: &mut TestAppContext, step: impl FnOnce(&mut Window, &mut App)) {
            cx.update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                step(window, cx);
            })
            .unwrap();
            cx.run_until_parked();
        }

        fn run(
            &self,
            cx: &mut TestAppContext,
            step: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
        ) {
            self.act(cx, |window, cx| {
                self.workspace
                    .update(cx, |workspace, cx| step(workspace, window, cx));
            });
        }

        fn open_note(&self, cx: &mut TestAppContext) -> Option<String> {
            cx.read(|cx| {
                let pane = self.workspace.read(cx).pane.read(cx);
                pane.path().map(ToString::to_string)
            })
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.dir.path().join(path)).unwrap()
        }
    }

    #[gpui_kit::test]
    fn what_an_agent_publishes_can_be_opened_and_placed(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Projects/Orbits/Plan.md", "plan\n")]);
        let asset = NewAsset {
            title: "Report".into(),
            body: "Findings.".into(),
            agent: "Claude".into(),
            sources: Vec::new(),
        };
        let vault = Vault::open(fixture.dir.path()).unwrap();
        vault.publish(&asset).unwrap();
        fixture.run(cx, |workspace, window, cx| workspace.reload(window, cx));

        fixture.act(cx, |window, cx| window.click("note:Inbox/Report.md", cx));
        assert_eq!(fixture.open_note(cx).unwrap(), "Inbox/Report.md");

        // Placing it keeps edits that were not saved yet, and keeps it open.
        fixture.act(cx, |window, cx| window.input("Mine. ", cx));
        fixture.run(cx, |workspace, window, cx| {
            workspace.place(&note("Inbox/Report.md"), "Orbits", window, cx);
        });
        assert_eq!(fixture.open_note(cx).unwrap(), "Projects/Orbits/Report.md");
        assert!(
            fixture
                .read("Projects/Orbits/Report.md")
                .starts_with("Mine. ---")
        );
        assert!(!fixture.dir.path().join("Inbox/Report.md").exists());
        fixture.act(cx, |window, _| {
            assert!(window.try_find("inbox-empty").is_some());
            assert!(window.try_find("note:Projects/Orbits/Report.md").is_some());
        });
    }

    #[gpui_kit::test]
    fn back_and_forward_follow_a_note_that_moved(cx: &mut TestAppContext) {
        let fixture = setup(
            cx,
            &[("A.md", "a"), ("B.md", "b"), ("Projects/P/C.md", "c")],
        );
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("A.md"), window, cx);
            workspace.visit(&note("B.md"), window, cx);
            workspace.place(&note("A.md"), "P", window, cx);
        });
        fixture.run(cx, |workspace, window, cx| {
            workspace.go_back(&Back, window, cx)
        });
        assert_eq!(fixture.open_note(cx).unwrap(), "Projects/P/A.md");
        fixture.run(cx, |workspace, window, cx| {
            workspace.go_forward(&Forward, window, cx);
        });
        assert_eq!(fixture.open_note(cx).unwrap(), "B.md");
    }

    #[gpui_kit::test]
    fn a_missing_link_makes_the_note(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Projects/P/A.md", "[[New idea]]")]);
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("Projects/P/A.md"), window, cx);
        });
        fixture.act(cx, |window, cx| window.press("cmd-enter", cx));
        assert_eq!(fixture.open_note(cx).unwrap(), "Projects/P/New idea.md");
        assert_eq!(fixture.read("Projects/P/New idea.md"), "");
    }

    #[gpui_kit::test]
    fn a_project_can_be_made_while_placing(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Inbox/A.md", "a")]);
        fixture.run(cx, |workspace, window, cx| {
            let sidebar = workspace.sidebar.clone();
            let event = SidebarEvent::CreateProject {
                name: "New".into(),
                place: Some(note("Inbox/A.md")),
            };
            workspace.on_sidebar(&sidebar, &event, window, cx);
        });
        assert_eq!(fixture.read("Projects/New/A.md"), "a");
    }

    #[test]
    fn names_that_links_cannot_hold_are_refused() {
        assert_eq!(note_named("Ideas/ One ").unwrap().as_str(), "Ideas/One.md");
        assert_eq!(note_named("One.md").unwrap().as_str(), "One.md");
        for bad in ["", " ", "a#b", "[[a]]", "../a", ".hidden", "a|b"] {
            assert!(note_named(bad).is_none(), "{bad:?}");
        }
    }
}
