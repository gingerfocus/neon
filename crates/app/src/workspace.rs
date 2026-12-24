//! The window's contents: it carries out what the sidebar and the pane ask for.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use futures_channel::mpsc::unbounded;
use futures_util::StreamExt as _;
use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, Entity, Global, KeyBinding, Menu, MenuItem, OsAction,
    PathPromptOptions, PromptLevel, Render, SharedString, Subscription, Task, TestSupportExt as _,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions,
    component::{
        ActiveTheme as _, WindowExt as _,
        input::{Copy, Cut, Paste, Redo, SelectAll, Undo},
        notification::Notification,
        resizable::{h_resizable, resizable_panel},
    },
    div,
    prelude::*,
    px, size,
};
use neon_kamio::{Client, ConnectRequest, SessionMeta, same_origin};
use neon_vault::{Error, FolderPath, Kind, NotePath, PrivateCopy};
use notify::RecommendedWatcher;

use crate::{
    bookmarks::{self, Bookmarks},
    deep_link::{self, DeepLink},
    factory::{self, Factory},
    kamio_view::{self, KamioView},
    library::{Contents, Library},
    look,
    pane::{Pane, PaneEvent, Save},
    publications::{self, Action, Publications},
    settings::Settings,
    settings_page::{self, SettingsPage},
    sidebar::{Item, Sidebar, SidebarEvent},
    skills::{self, SkillsPage},
    viewer::{CloseWindow, Viewer},
    watch::watch,
    welcome::Welcome,
};
use crate::{
    release,
    release_bar::{self, UpdateBar},
};

gpui_kit::actions!(
    neon,
    [
        NewNote,
        OpenVault,
        OpenSettings,
        SwitchSide,
        ToggleVim,
        OpenFactory,
        NewFactoryCard,
        FileCardFromNote,
        AttachNoteToCard,
        CheckForUpdates,
        ToggleUpdates,
        Back,
        Forward,
        Hide,
        HideOthers,
        Minimize,
        Quit
    ]
);

/// Changes arrive in bursts; wait this long after the first before reading.
const SETTLE: Duration = Duration::from_millis(150);

/// What the right side shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Preview,
    Note,
    Publications,
    Links,
    Kamio,
    Factory,
    Skills,
    Settings,
}

struct ActiveWorkspace {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
}
impl Global for ActiveWorkspace {}

#[derive(Default)]
struct PendingDeepLinks(Vec<String>);
impl Global for PendingDeepLinks {}

#[cfg(target_os = "linux")]
struct IpcGuard(#[allow(dead_code)] crate::instance::Guard);
#[cfg(target_os = "linux")]
impl Global for IpcGuard {}

pub struct Workspace {
    library: Entity<Library>,
    sidebar: Entity<Sidebar>,
    pane: Entity<Pane>,
    publications: Entity<Publications>,
    bookmarks: Entity<Bookmarks>,
    factory: Entity<Factory>,
    kamio_view: Option<Entity<KamioView>>,
    kamio_view_sub: Option<Subscription>,
    pending_connect: Option<(ConnectRequest, Client)>,
    skills: Entity<SkillsPage>,
    settings_page: Entity<SettingsPage>,
    page: Page,
    tab_scroll: gpui_kit::ScrollHandle,
    tabs: Vec<(Page, Option<NotePath>)>,
    preview: Option<Entity<Viewer>>,
    hidden_previews: HashMap<NotePath, Entity<Viewer>>,
    parked: HashMap<NotePath, (Entity<Pane>, Subscription)>,
    pane_events: Subscription,
    settings: Settings,
    back: Vec<NotePath>,
    forward: Vec<NotePath>,
    /// Reads the vault off the main thread.
    reading: Option<Task<()>>,
    /// Something changed while reading, so what is being read may be old.
    stale: bool,
    /// The windows showing web pages, PDFs and typeset documents.
    viewers: Vec<(AnyWindowHandle, WeakEntity<Viewer>)>,
    /// The page whose window is on its way, so a double click opens only one.
    opening: Option<NotePath>,
    /// Show the open note's row once the sidebar knows where it is.
    reveal: bool,
    /// Puts a file or folder in the Trash. Tests replace it.
    trash: fn(&Path) -> Result<(), String>,
    /// Offers a newer Neon.
    update: Entity<UpdateBar>,
    _watching: Option<(RecommendedWatcher, Task<()>)>,
    _subscriptions: Vec<Subscription>,
}

fn kamio_client_for(settings: &Settings) -> Option<Client> {
    if cfg!(test) {
        return None;
    }
    Client::for_server(settings.kamio_server().as_deref())
}

impl Workspace {
    pub fn new(
        library: Library,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let library = cx.new(|_| library);
        let sidebar = cx.new(|cx| Sidebar::new(library.clone(), window, cx));
        let pane = cx.new(|cx| {
            let mut pane = Pane::new(library.clone(), window, cx);
            pane.set_vim(settings.vim(), cx);
            pane
        });
        let update = cx.new(|_| UpdateBar::new(release::running_app()));
        let kamio = kamio_client_for(&settings);
        let publications = cx.new(|cx| {
            let mut page = Publications::new(library.read(cx).vault().clone());
            page.set_client(kamio.clone(), cx);
            page
        });
        let bookmarks = cx.new(|cx| Bookmarks::new(kamio.clone(), window, cx));
        let factory = cx.new(|cx| {
            let vault = library.read(cx).vault().clone();
            Factory::new(vault, kamio.clone(), window, cx)
        });
        // Tests must not find the user's agents.
        let home = if cfg!(test) {
            None
        } else {
            std::env::home_dir()
        };
        let skills = cx.new(|cx| {
            let mut page =
                SkillsPage::new(settings.skills(), home, library.read(cx).vault().root());
            page.configure_deployment(settings.skill_destinations(), settings.agent_file());
            page
        });
        let settings_page = cx.new(|cx| {
            let mut page = SettingsPage::new(
                settings.appearance(),
                settings.embedded_browser(),
                window,
                cx,
            );
            page.update_kamio(kamio.as_ref(), None, window, cx);
            page
        });
        let subscriptions = vec![
            cx.subscribe_in(&settings_page, window, Self::on_settings),
            cx.subscribe_in(&bookmarks, window, Self::on_bookmarks),
            cx.subscribe_in(&factory, window, Self::on_factory),
            cx.subscribe_in(&skills, window, Self::on_skills),
            cx.observe_window_activation(window, |this, window, cx| {
                // A skill may have changed in another program.
                if this.page == Page::Skills && window.is_window_active() {
                    this.skills.update(cx, |page, cx| page.refresh(cx));
                }
            }),
            cx.subscribe_in(
                &publications,
                window,
                |this: &mut Self, _, event, window, cx| match event {
                    Action::Open(path) => this.visit(path, window, cx),
                    Action::Close => this.close_page(window, cx),
                    Action::Changed => this.for_viewers(cx, |viewer, _, cx| viewer.refresh_bar(cx)),
                },
            ),
            cx.subscribe_in(&sidebar, window, Self::on_sidebar),
            cx.subscribe_in(&update, window, Self::on_update),
        ];
        Self {
            library,
            sidebar,
            pane_events: cx.subscribe_in(&pane, window, Self::on_pane),
            pane,
            publications,
            bookmarks,
            factory,
            kamio_view: None,
            kamio_view_sub: None,
            pending_connect: None,
            skills,
            settings_page,
            page: Page::Note,
            tab_scroll: Default::default(),
            tabs: vec![],
            preview: None,
            hidden_previews: HashMap::new(),
            parked: HashMap::new(),
            settings,
            back: Vec::new(),
            forward: Vec::new(),
            reading: None,
            stale: false,
            viewers: Vec::new(),
            opening: None,
            reveal: false,
            trash: move_to_trash,
            update,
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

    /// Looks for a newer Neon if it is time to, and if Neon could install it.
    fn look_for_update(&self, cx: &mut Context<Self>) {
        if self.settings.updates()
            && self.settings.check_is_due(SystemTime::now())
            && self.update.read(cx).can_install()
        {
            self.update.update(cx, |bar, cx| bar.check(false, cx));
        }
    }

    fn check_for_updates(&mut self, _: &CheckForUpdates, _: &mut Window, cx: &mut Context<Self>) {
        self.update.update(cx, |bar, cx| bar.check(true, cx));
    }

    fn on_update(
        &mut self,
        _: &Entity<UpdateBar>,
        event: &release_bar::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            release_bar::Action::Newest => {
                // If this is not remembered, Neon only looks again sooner.
                let _ = self.settings.set_newest(SystemTime::now());
            }
            release_bar::Action::Restart(app) => {
                if self.pane.update(cx, |pane, cx| pane.save(cx)) {
                    cx.set_restart_path(app.clone());
                    cx.restart();
                } else {
                    notice(
                        "Save or discard this note's edits, then restart.".into(),
                        window,
                        cx,
                    );
                }
            }
        }
    }

    fn toggle_updates(&mut self, _: &ToggleUpdates, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.settings.updates();
        if let Err(error) = self.settings.set_updates(on) {
            notice(format!("Could not remember this: {error}"), window, cx);
        }
        cx.set_menus(menus(&self.settings));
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
        match self.page {
            Page::Note | Page::Settings | Page::Links | Page::Kamio | Page::Factory => {}
            Page::Preview => self
                .preview
                .as_ref()
                .unwrap()
                .update(cx, |v, cx| v.check_disk(cx)),
            Page::Publications => self.publications.update(cx, |page, cx| page.load_local(cx)),
            Page::Skills => self.skills.update(cx, |page, cx| page.refresh(cx)),
        }
        self.pane.update(cx, |pane, cx| pane.check_disk(window, cx));
        self.for_viewers(cx, |viewer, _, cx| viewer.check_disk(cx));
        if std::mem::take(&mut self.reveal) {
            self.select_open_note(cx);
        }
    }

    fn select_open_note(&self, cx: &mut Context<Self>) {
        let path = self.current(cx).1;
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
            SidebarEvent::Publications => {
                self.activate(Page::Publications, None, cx);
                self.publications
                    .update(cx, |page, cx| page.refresh(window, cx));
                cx.notify();
            }
            SidebarEvent::Bookmarks => {
                self.activate(Page::Links, None, cx);
                self.bookmarks
                    .update(cx, |page, cx| page.refresh(window, cx));
                cx.notify();
            }
            SidebarEvent::Skills => {
                self.activate(Page::Skills, None, cx);
                self.skills.update(cx, |page, cx| page.refresh(cx));
                cx.notify();
            }
            SidebarEvent::Factory => self.open_factory(window, cx),
            SidebarEvent::Settings => self.open_settings(&OpenSettings, window, cx),
            SidebarEvent::FileCard(path) => self.file_card(path, window, cx),
            SidebarEvent::AttachToCard(path) => self.attach_to_card(path.clone(), window, cx),
            SidebarEvent::Open(path) => self.visit(path, window, cx),
            SidebarEvent::CreateNote { folder, name } => match note_named(folder, name) {
                Some(path) => self.create(&path, window, cx),
                None => bad_name(name, window, cx),
            },
            SidebarEvent::CreateFolder {
                folder,
                name,
                place,
            } => {
                let Some(path) = folder_named(folder, name) else {
                    return bad_name(name, window, cx);
                };
                let made = self.library.read(cx).vault().create_folder(&path);
                match (made, place) {
                    (Ok(()), Some(item)) => self.move_into(item, &path, window, cx),
                    (Ok(()), None) => {
                        self.sidebar.update(cx, |sidebar, cx| {
                            sidebar.point_at(Item::Folder(path), cx);
                        });
                        self.reload(window, cx);
                    }
                    (Err(error), _) => {
                        notice(format!("Could not make the folder: {error}"), window, cx);
                    }
                }
            }
            SidebarEvent::Move { item, to } => self.move_into(item, to, window, cx),
            SidebarEvent::Rename { item, name } => {
                let to = match item {
                    Item::Note(path) => renamed(path, name).map(Item::Note),
                    Item::Folder(path) => {
                        folder_named(&path.parent().unwrap_or_default(), name).map(Item::Folder)
                    }
                };
                match to {
                    Some(to) => self.move_item(item, &to, window, cx),
                    None => bad_name(name, window, cx),
                }
            }
            SidebarEvent::Delete(item) => self.ask_delete(item, window, cx),
            SidebarEvent::Reveal(item) => cx.reveal_path(&self.file(item, cx)),
        }
    }

    /// Where an item is on disk.
    fn file(&self, item: &Item, cx: &App) -> PathBuf {
        let root = self.library.read(cx).vault().root();
        match item {
            Item::Note(path) => root.join(path.as_str()),
            Item::Folder(path) => root.join(path.as_str()),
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
            PaneEvent::DeepLink(address) => self.handle_deep_link(address, window, cx),
            PaneEvent::Create(path) => self.create(path, window, cx),
            PaneEvent::Preview(path) => self.open_page(path, window, cx),
            PaneEvent::Closed => {
                if self.pane.read(cx).path().is_none() {
                    self.tabs.retain(|(page, path)| {
                        *page != Page::Note
                            || path.as_ref().is_some_and(|p| self.parked.contains_key(p))
                    });
                    if self.page == Page::Note && !self.tabs.is_empty() {
                        self.select_tab(self.tabs.len() - 1, window, cx);
                    }
                    cx.notify();
                }
                self.select_open_note(cx);
            }
            PaneEvent::Back => self.go_back(&Back, window, cx),
            PaneEvent::Forward => self.go_forward(&Forward, window, cx),
            PaneEvent::Quit => self.quit(window, cx),
        }
    }

    fn on_skills(
        &mut self,
        _: &Entity<SkillsPage>,
        event: &skills::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            skills::Action::Folder(folder) => {
                if let Err(error) = self.settings.set_skills(folder) {
                    notice(format!("Could not remember this: {error}"), window, cx);
                }
            }
            skills::Action::Destinations(hosts) => {
                if let Err(error) = self.settings.set_skill_destinations(hosts) {
                    notice(
                        format!("Could not remember destinations: {error}"),
                        window,
                        cx,
                    );
                }
            }
            skills::Action::AgentFile(file) => {
                if let Err(error) = self.settings.set_agent_file(file) {
                    notice(format!("Could not remember AGENT.md: {error}"), window, cx);
                }
            }
            // One outside the vault opens in the user's own editor.
            skills::Action::Open(file) => match self.in_vault(file, cx) {
                Some(path) => self.visit(&path, window, cx),
                None => cx.open_with_system(file),
            },
            skills::Action::Close => self.close_page(window, cx),
        }
    }

    fn kamio_client(&self) -> Option<Client> {
        kamio_client_for(&self.settings)
    }

    fn drop_kamio_view(&mut self, clear_cookie: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.kamio_view.take() {
            if clear_cookie {
                view.update(cx, |v, cx| v.clear_session(cx));
            }
            view.update(cx, |v, cx| v.set_visible(false, cx));
        }
        self.kamio_view_sub = None;
        self.tabs.retain(|(page, _)| *page != Page::Kamio);
        if self.page == Page::Kamio {
            self.page = Page::Note;
            if !self.tabs.is_empty() {
                self.select_tab(self.tabs.len() - 1, window, cx);
            }
        }
    }

    fn sync_kamio_clients(
        &mut self,
        reset_view: bool,
        clear_cookie: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.kamio_client();
        self.publications
            .update(cx, |p, cx| p.set_client(client.clone(), cx));
        self.bookmarks
            .update(cx, |b, cx| b.set_client(client.clone(), cx));
        self.factory
            .update(cx, |f, cx| f.set_client(client.clone(), window, cx));
        self.settings_page.update(cx, |s, cx| {
            s.update_kamio(client.as_ref(), None, window, cx)
        });
        if let Some(view) = &self.preview {
            view.update(cx, |v, cx| v.set_kamio(client.clone(), cx));
        }
        for view in self.hidden_previews.values() {
            view.update(cx, |v, cx| v.set_kamio(client.clone(), cx));
        }
        let viewers = self.viewers.clone();
        for (handle, viewer) in viewers {
            if let Some(viewer) = viewer.upgrade() {
                let c = client.clone();
                let _ = handle.update(cx, |_, _, cx| {
                    viewer.update(cx, |v, cx| v.set_kamio(c, cx));
                });
            }
        }
        if reset_view {
            self.drop_kamio_view(clear_cookie, window, cx);
        } else if let (Some(view), Some(client)) = (&self.kamio_view, client.as_ref()) {
            view.update(cx, |v, cx| v.sync_session(client, cx));
        }
    }

    fn open_kamio(&mut self, url_or_path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let client = self.kamio_client();
        if let Some(view) = self.kamio_view.clone() {
            view.update(cx, |v, cx| {
                v.navigate(url_or_path, client.as_ref(), cx);
                v.set_visible(true, cx);
            });
        } else {
            let view = cx.new(|cx| KamioView::new(client.as_ref(), url_or_path, window, cx));
            let sub = cx.subscribe_in(
                &view,
                window,
                |this, _, event: &kamio_view::Action, w, cx| match event {
                    kamio_view::Action::Close => this.close_page(w, cx),
                    kamio_view::Action::DeepLink(raw) => this.handle_deep_link(raw, w, cx),
                },
            );
            self.kamio_view = Some(view);
            self.kamio_view_sub = Some(sub);
        }
        self.activate(Page::Kamio, None, cx);
    }

    fn start_browser_sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.kamio_client() else {
            notice("Kamio session storage is unavailable.".into(), window, cx);
            return;
        };
        match client.connect_request() {
            Ok(req) => {
                let url = req.url.clone();
                self.pending_connect = Some((req, client));
                cx.open_url(&url);
                info_notice(
                    "Finish signing in to Kamio in your browser.".into(),
                    window,
                    cx,
                );
            }
            Err(err) => notice(
                format!("Could not start browser sign-in: {err}"),
                window,
                cx,
            ),
        }
    }

    fn finish_sign_in(
        &mut self,
        work: impl FnOnce() -> neon_kamio::Result<SessionMeta> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let job = cx.background_executor().spawn(async move { work() });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = job.await;
            this.update_in(cx, |this, window, cx| match outcome {
                Ok(_) => {
                    this.sync_kamio_clients(false, false, window, cx);
                    info_notice("Signed in to Kamio.".into(), window, cx);
                    if this.page == Page::Links {
                        this.bookmarks.update(cx, |b, cx| b.refresh(window, cx));
                    } else if this.page == Page::Publications {
                        this.publications.update(cx, |p, cx| p.refresh(window, cx));
                    }
                }
                Err(err) => {
                    let client = this.kamio_client();
                    this.settings_page.update(cx, |p, cx| {
                        p.update_kamio(client.as_ref(), Some(err.to_string()), window, cx)
                    });
                    notice(format!("Kamio sign-in failed: {err}"), window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn on_bookmarks(
        &mut self,
        _: &Entity<Bookmarks>,
        event: &bookmarks::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            bookmarks::Action::Close => self.close_page(window, cx),
            bookmarks::Action::OpenKamio(path) => self.open_kamio(path, window, cx),
            bookmarks::Action::SignInBrowser => self.start_browser_sign_in(window, cx),
        }
    }

    fn on_factory(
        &mut self,
        _: &Entity<Factory>,
        event: &factory::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            factory::Action::Close => self.close_page(window, cx),
            factory::Action::Saved(_) => self.reload(window, cx),
            factory::Action::SignInBrowser => self.start_browser_sign_in(window, cx),
            factory::Action::OpenSettings => self.open_settings(&OpenSettings, window, cx),
            factory::Action::OpenKamio(path) => self.open_kamio(path, window, cx),
        }
    }

    fn open_factory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(Page::Factory, None, cx);
        self.factory.update(cx, |page, cx| page.show(window, cx));
        cx.notify();
    }

    /// The note on screen, if a Factory card can be made from it.
    fn open_note(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<NotePath> {
        let path = self.current(cx).1;
        if path.is_none() {
            notice("Open a note first.".into(), window, cx);
        }
        path
    }

    /// Fills the new card form with a note.
    fn file_card(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) {
        if path.kind() == Kind::Pdf {
            return notice(
                "A card's text cannot come from a PDF. Attach it to a card instead.".into(),
                window,
                cx,
            );
        }
        // The card gets the text as it is on screen.
        if !self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return notice(
                "Save or discard this note's edits first.".into(),
                window,
                cx,
            );
        }
        let text = match self.library.read(cx).vault().read(path) {
            Ok(note) => note.text,
            Err(error) => return notice(format!("Could not read it: {error}"), window, cx),
        };
        let text = match neon_vault::front_matter(&text) {
            Some(front) => text[front.len()..].trim_start().to_owned(),
            None => text,
        };
        let name = path.name();
        let title = name.strip_suffix(".md").unwrap_or(name).to_owned();
        self.open_factory(window, cx);
        self.factory.update(cx, |page, cx| {
            page.open_new(Some((title, text)), window, cx)
        });
    }

    fn attach_to_card(&mut self, path: NotePath, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return notice(
                "Save or discard this note's edits first.".into(),
                window,
                cx,
            );
        }
        self.open_factory(window, cx);
        self.factory
            .update(cx, |page, cx| page.attach_note(path, window, cx));
    }

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        let client = self.kamio_client();
        self.activate(Page::Settings, None, cx);
        self.settings_page.update(cx, |page, cx| {
            page.update_kamio(client.as_ref(), None, window, cx);
            page.refresh(cx);
        });
        cx.notify();
    }

    fn on_settings(
        &mut self,
        _: &Entity<SettingsPage>,
        event: &settings_page::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            settings_page::Action::Appearance(appearance) => {
                if let Err(error) = self.settings.set_appearance(*appearance) {
                    notice(format!("Could not remember this: {error}"), window, cx);
                }
            }
            settings_page::Action::Browser(on) => {
                if let Err(error) = self.settings.set_embedded_browser(*on) {
                    notice(format!("Could not remember this: {error}"), window, cx)
                }
            }
            settings_page::Action::KamioServer(next) => {
                let normalized = match next.as_deref() {
                    Some(raw) => match neon_kamio::normalize_server(raw) {
                        Ok(url) => Some(url),
                        Err(err) => {
                            let client = self.kamio_client();
                            self.settings_page.update(cx, |p, cx| {
                                p.update_kamio(client.as_ref(), Some(err.to_string()), window, cx)
                            });
                            return;
                        }
                    },
                    None => None,
                };
                if let Err(error) = self.settings.set_kamio_server(normalized.as_deref()) {
                    notice(
                        format!("Could not remember Kamio server: {error}"),
                        window,
                        cx,
                    );
                    return;
                }
                self.pending_connect = None;
                self.sync_kamio_clients(true, false, window, cx);
            }
            settings_page::Action::KamioSignInBrowser => self.start_browser_sign_in(window, cx),
            settings_page::Action::KamioSignInToken(token) => {
                let Some(client) = self.kamio_client() else {
                    return notice("Kamio session storage is unavailable.".into(), window, cx);
                };
                let token = token.clone();
                self.finish_sign_in(move || client.sign_in(&token), window, cx);
            }
            settings_page::Action::KamioSignOut => {
                let Some(client) = self.kamio_client() else {
                    return;
                };
                let job = cx
                    .background_executor()
                    .spawn(async move { client.sign_out() });
                cx.spawn_in(window, async move |this, cx| {
                    let result = job.await;
                    this.update_in(cx, |this, window, cx| {
                        this.sync_kamio_clients(true, true, window, cx);
                        match result {
                            Ok(()) => info_notice("Signed out of Kamio.".into(), window, cx),
                            Err(err) => notice(format!("Sign-out failed: {err}"), window, cx),
                        }
                    })
                    .ok();
                })
                .detach();
            }
            settings_page::Action::OpenKamio => self.open_kamio("/links", window, cx),
            settings_page::Action::Close => self.close_page(window, cx),
        }
    }

    fn handle_deep_link(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = deep_link::parse(raw) else {
            return;
        };
        match link {
            DeepLink::AuthCallback { state, code, error } => {
                let Some((pending, client)) = self.pending_connect.take() else {
                    return notice(
                        "No Kamio sign-in is waiting for a reply.".into(),
                        window,
                        cx,
                    );
                };
                if pending.state != state {
                    self.pending_connect = Some((pending, client));
                    return notice(
                        "Ignored Kamio sign-in reply (state mismatch).".into(),
                        window,
                        cx,
                    );
                }
                if let Some(err) = error {
                    return notice(format!("Kamio sign-in was cancelled ({err})."), window, cx);
                }
                let Some(code) = code else {
                    return;
                };
                let verifier = pending.verifier;
                self.finish_sign_in(
                    move || client.connect_exchange(&code, &verifier),
                    window,
                    cx,
                );
            }
            DeepLink::Links { table } => {
                self.activate(Page::Links, None, cx);
                self.bookmarks.update(cx, |b, cx| {
                    b.select_table(table, cx);
                    b.refresh(window, cx);
                });
            }
            DeepLink::Publications => {
                self.activate(Page::Publications, None, cx);
                self.publications.update(cx, |p, cx| p.refresh(window, cx));
            }
            DeepLink::OpenPath(rel) => {
                if let Ok(path) = NotePath::new(&rel) {
                    self.visit(&path, window, cx);
                } else {
                    notice(format!("Cannot open “{rel}”"), window, cx);
                }
            }
            DeepLink::OpenUrl(url) => {
                let matches_kamio = self
                    .kamio_client()
                    .is_some_and(|c| same_origin(&url, c.server()));
                if matches_kamio {
                    self.open_kamio(&url, window, cx);
                } else {
                    cx.open_url(&url);
                }
            }
            DeepLink::Settings => self.open_settings(&OpenSettings, window, cx),
            DeepLink::FactoryGraph { note } => {
                self.open_factory(window, cx);
                self.factory
                    .update(cx, |page, cx| page.open_graph(note, window, cx));
            }
            DeepLink::Factory { card } => {
                self.open_factory(window, cx);
                self.factory.update(cx, |page, cx| match card {
                    Some(id) => page.open_card(&id, window, cx),
                    None => page.show_board(window, cx),
                });
            }
        }
    }

    /// The note that a file is, if the vault has it.
    fn in_vault(&self, file: &Path, cx: &App) -> Option<NotePath> {
        let root = self.library.read(cx).vault().root().canonicalize().ok()?;
        NotePath::new(file.strip_prefix(root).ok()?.to_str()?).ok()
    }

    fn strip(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let active = self.current(cx);
        let theme = cx.theme();
        div()
            .flex()
            .flex_none()
            .items_center()
            .text_sm()
            .bg(theme.muted)
            .h(px(36.))
            .child(
                div()
                    .id("tabs")
                    .track_scroll(&self.tab_scroll)
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(self.tabs.iter().enumerate().map(|(i, tab)| {
                        let label = match tab {
                            (Page::Preview, Some(p)) if p.is_typeset() => {
                                format!("{} preview", p.name())
                            }
                            (_, Some(p)) => p.name().to_owned(),
                            (Page::Settings, _) => "Settings".into(),
                            (Page::Skills, _) => "Skills".into(),
                            (Page::Links, _) => "Bookmarks".into(),
                            (Page::Kamio, _) => "Kamio".into(),
                            (Page::Factory, _) => "Factory".into(),
                            _ => "Publications".into(),
                        };
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .h(px(36.))
                            .border_b_2()
                            .border_color(gpui_kit::transparent_black())
                            .text_color(theme.muted_foreground)
                            .when(tab == &active, |d| {
                                d.bg(theme.background)
                                    .text_color(theme.foreground)
                                    .border_color(theme.primary)
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("tab-{i}")))
                                    .test_support()
                                    .cursor_pointer()
                                    .child(label)
                                    .on_click(
                                        cx.listener(move |this, _, w, cx| {
                                            this.select_tab(i, w, cx)
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("close-tab-{i}")))
                                    .test_support()
                                    .cursor_pointer()
                                    .text_color(theme.muted_foreground)
                                    .child("×")
                                    .on_click(
                                        cx.listener(move |this, _, w, cx| this.close_tab(i, w, cx)),
                                    ),
                            )
                    })),
            )
            .when(
                active.0 == Page::Note && active.1.is_some_and(|p| p.is_typeset()),
                |d| {
                    d.child(
                        div()
                            .id("preview")
                            .test_support()
                            .cursor_pointer()
                            .px_2()
                            .child("Preview")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pane.update(cx, |p, cx| p.preview(cx))
                            })),
                    )
                },
            )
            .child(
                div()
                    .id("inbox-tab")
                    .test_support()
                    .cursor_pointer()
                    .px_3()
                    .child("Inbox")
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.on_sidebar(&this.sidebar.clone(), &SidebarEvent::Publications, w, cx)
                    })),
            )
    }

    fn hide_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.preview.take() {
            view.update(cx, |v, cx| v.set_visible(false, cx));
            self.hidden_previews
                .insert(view.read(cx).path().clone(), view);
        }
    }

    fn activate(&mut self, page: Page, path: Option<NotePath>, cx: &mut Context<Self>) {
        if page != Page::Preview {
            self.hide_preview(cx);
        }
        if page != Page::Kamio
            && let Some(view) = &self.kamio_view
        {
            view.update(cx, |v, cx| v.set_visible(false, cx));
        }
        if page != Page::Factory {
            self.factory.update(cx, |f, _| f.hide());
        }
        self.page = page;
        let tab = (page, path);
        let index = self.tabs.iter().position(|t| *t == tab).unwrap_or_else(|| {
            self.tabs.push(tab);
            self.tabs.len() - 1
        });
        self.tab_scroll.scroll_to_item(index);
        self.select_open_note(cx);
        cx.notify();
    }

    fn current(&self, cx: &App) -> (Page, Option<NotePath>) {
        (
            self.page,
            match self.page {
                Page::Note => self.pane.read(cx).path().cloned(),
                Page::Preview => self.preview.as_ref().map(|v| v.read(cx).path().clone()),
                _ => None,
            },
        )
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (page, path) = self.tabs[index].clone();
        if let Some(path) = path {
            if page == Page::Preview {
                self.open_page(&path, window, cx)
            } else {
                self.visit(&path, window, cx)
            }
        } else {
            let event = match page {
                Page::Settings => SidebarEvent::Settings,
                Page::Skills => SidebarEvent::Skills,
                Page::Links => SidebarEvent::Bookmarks,
                Page::Factory => SidebarEvent::Factory,
                Page::Kamio => {
                    if let Some(view) = &self.kamio_view {
                        view.update(cx, |v, cx| v.set_visible(true, cx));
                        self.activate(Page::Kamio, None, cx);
                    } else {
                        self.open_kamio("/links", window, cx);
                    }
                    return;
                }
                _ => SidebarEvent::Publications,
            };
            self.on_sidebar(&self.sidebar.clone(), &event, window, cx);
        }
    }

    fn close_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.tabs.iter().position(|t| *t == self.current(cx)) {
            self.close_tab(i, window, cx);
        }
    }

    fn close_tab(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.tabs[i] == self.current(cx);
        if let (Page::Note, Some(path)) = &self.tabs[i] {
            if self.pane.read(cx).path() == Some(path) {
                if !self.pane.update(cx, |p, cx| p.save(cx)) {
                    return;
                }
                self.pane.update(cx, |p, cx| p.close_note(window, cx));
            } else {
                self.parked.remove(path);
            }
        }
        if let (Page::Preview, Some(path)) = &self.tabs[i] {
            self.hidden_previews.remove(path);
        }
        if self.tabs[i].0 == Page::Factory {
            self.factory.update(cx, |f, _| f.hide());
        }
        if let (Page::Kamio, _) = &self.tabs[i] {
            if let Some(view) = self.kamio_view.take() {
                view.update(cx, |v, cx| v.set_visible(false, cx));
            }
            self.kamio_view_sub = None;
        }
        self.tabs.remove(i);
        if active {
            self.preview = None;
            if let Some(view) = &self.kamio_view {
                view.update(cx, |v, cx| v.set_visible(false, cx));
            }
            self.page = Page::Note;
            if !self.tabs.is_empty() {
                self.select_tab(i.saturating_sub(1), window, cx);
            } else {
                window.set_window_title("Neon");
            }
        }
        cx.notify();
    }

    fn show(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let old = self.pane.read(cx).path().cloned();
        let shown = if old.as_ref() == Some(path) {
            self.pane.update(cx, |p, cx| p.focus(window, cx));
            true
        } else if !self.pane.update(cx, |p, cx| p.save(cx)) {
            false
        } else if old.is_none() && !self.parked.contains_key(path) {
            self.pane.update(cx, |p, cx| p.open(path, window, cx))
        } else {
            let (pane, events) = if let Some(pair) = self.parked.remove(path) {
                pair
            } else {
                let pane = cx.new(|cx| Pane::new(self.library.clone(), window, cx));
                if !pane.update(cx, |p, cx| p.open(path, window, cx)) {
                    notice(format!("Could not open {path}"), window, cx);
                    return false;
                }
                let events = cx.subscribe_in(&pane, window, Self::on_pane);
                (pane, events)
            };
            let previous = std::mem::replace(&mut self.pane, pane);
            let subscription = std::mem::replace(&mut self.pane_events, events);
            if let Some(old) = old {
                self.parked.insert(old, (previous, subscription));
            }
            self.pane.update(cx, |p, cx| {
                p.set_vim(self.settings.vim(), cx);
                p.check_disk(window, cx);
                p.focus(window, cx)
            });
            true
        };
        if shown {
            self.activate(Page::Note, Some(path.clone()), cx);
            cx.notify();
            window.set_window_title(path.name());
        }
        shown
    }

    /// Records text navigation for Back. Web pages and PDFs use the preview mode chosen at launch.
    pub fn visit(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(path.kind(), Kind::Html | Kind::Pdf) {
            return self.open_page(path, window, cx);
        }
        let before = self.pane.read(cx).path().cloned();
        if self.show(path, window, cx)
            && let Some(before) = before.filter(|before| before != path)
        {
            self.back.push(before);
            self.forward.clear();
        }
    }

    /// Reuse a preview in its tab or its own window.
    fn open_page(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.embedded_at_launch {
            if self.current(cx) == (Page::Preview, Some(path.clone())) {
                return;
            }
            self.hide_preview(cx);
            if let Some(view) = self.hidden_previews.remove(path) {
                view.update(cx, |v, cx| {
                    v.check_disk(cx);
                    v.set_visible(true, cx);
                    v.refresh_bar(cx);
                });
                self.preview = Some(view);
            } else {
                let vault = self.library.read(cx).vault().clone();
                let main = (window.window_handle(), cx.weak_entity());
                let client = self.kamio_client();
                self.preview =
                    Some(cx.new(|cx| {
                        Viewer::new(vault, path.clone(), main, client, true, window, cx)
                    }));
            }
            self.activate(Page::Preview, Some(path.clone()), cx);
            return;
        }
        let mut found = false;
        self.for_viewers(cx, |viewer, window, _| {
            if viewer.path() == path {
                window.activate_window();
                found = true;
            }
        });
        if found || self.opening.as_ref() == Some(path) {
            return;
        }
        self.opening = Some(path.clone());
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(900.), px(760.)),
                cx,
            ))),
            window_min_size: Some(size(px(360.), px(240.))),
            titlebar: Some(TitlebarOptions {
                title: Some(path.name().to_owned().into()),
                ..TitlebarOptions::default()
            }),
            ..WindowOptions::default()
        };
        let vault = self.library.read(cx).vault().clone();
        let main = (window.window_handle(), cx.weak_entity());
        // Tests must not find the user's account.
        let kamio = self.kamio_client();
        let path = path.clone();
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            look::sync(window, cx);
            cx.new(|cx| Viewer::new(vault, path, main, kamio, false, window, cx))
        });
        cx.spawn_in(window, async move |this, cx| {
            let opened = opening.await;
            this.update_in(cx, |this, window, cx| {
                this.opening = None;
                match opened {
                    Ok((handle, viewer)) => this.viewers.push((handle, viewer.downgrade())),
                    Err(error) => notice(format!("Could not open a window: {error}"), window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Runs `step` in each window that shows a web page, forgetting closed ones.
    fn for_viewers(
        &mut self,
        cx: &mut App,
        mut step: impl FnMut(&mut Viewer, &mut Window, &mut Context<Viewer>),
    ) {
        self.viewers.retain(|(handle, viewer)| {
            let Some(viewer) = viewer.upgrade() else {
                return false;
            };
            handle
                .update(cx, |_, window, cx| {
                    viewer.update(cx, |viewer, cx| step(viewer, window, cx));
                })
                .is_ok()
        });
    }

    fn go_back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Factory && self.factory.update(cx, |f, cx| f.go_back(window, cx)) {
            return;
        }
        if self.page != Page::Note {
            if let Some(path) = self.pane.read(cx).path().cloned() {
                self.show(&path, window, cx);
                return;
            }
            return self.close_page(window, cx);
        }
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

    fn move_into(
        &mut self,
        item: &Item,
        folder: &FolderPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let to = match item {
            Item::Note(path) => folder.note(path.name()).map(Item::Note),
            Item::Folder(path) => folder.folder(path.name()).map(Item::Folder),
        };
        match to {
            Ok(to) => self.move_item(item, &to, window, cx),
            Err(error) => notice(format!("Could not move it: {error}"), window, cx),
        }
    }

    /// Moves or renames, keeps links working, and follows the open note.
    fn move_item(&mut self, from: &Item, to: &Item, window: &mut Window, cx: &mut Context<Self>) {
        // Text that cannot be saved must not lose the file it belongs to, and
        // links in it can only be rewritten on disk.
        if !self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return notice(
                "Save or discard this note's edits first.".into(),
                window,
                cx,
            );
        }
        let vault = self.library.read(cx).vault();
        let moved = match (from, to) {
            (Item::Note(from), Item::Note(to)) => vault.move_note(from, to),
            (Item::Folder(from), Item::Folder(to)) => vault.move_folder(from, to),
            _ => return,
        };
        let moved = match moved {
            Ok(moved) => moved,
            Err(error) => return notice(format!("Could not move it: {error}"), window, cx),
        };
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.moved(from, to, cx));
        let paths: HashMap<&NotePath, &NotePath> =
            moved.notes.iter().map(|(from, to)| (from, to)).collect();
        for (from, to) in &moved.notes {
            if let Some(view) = self.hidden_previews.remove(from) {
                view.update(cx, |v, cx| v.moved(to.clone(), window, cx));
                self.hidden_previews.insert(to.clone(), view);
            }
            if let Some(pair) = self.parked.remove(from) {
                pair.0.update(cx, |p, cx| p.moved(to.clone(), cx));
                self.parked.insert(to.clone(), pair);
            }
        }
        if let Some(view) = &self.preview {
            view.update(cx, |v, cx| {
                if let Some(to) = paths.get(v.path()) {
                    v.moved((*to).clone(), window, cx)
                }
            });
        }
        for visited in self
            .back
            .iter_mut()
            .chain(&mut self.forward)
            .chain(self.tabs.iter_mut().filter_map(|t| t.1.as_mut()))
        {
            if let Some(to) = paths.get(visited) {
                *visited = (*to).clone();
            }
        }
        let open = self.pane.read(cx).path().and_then(|path| paths.get(path));
        if let Some(to) = open {
            window.set_window_title(to.name());
            self.pane
                .update(cx, |pane, cx| pane.moved((*to).clone(), cx));
            self.reveal = true;
        }
        self.for_viewers(cx, |viewer, window, cx| {
            if let Some(to) = paths.get(viewer.path()) {
                viewer.moved((*to).clone(), window, cx);
            }
        });
        if !moved.not_relinked.is_empty() {
            let names: Vec<&str> = moved.not_relinked.iter().map(NotePath::name).collect();
            let message = format!(
                "Links in these notes could not be updated: {}",
                names.join(", ")
            );
            notice(message, window, cx);
        }
        self.reload(window, cx);
    }

    fn delete_copies(
        &mut self,
        copies: Vec<PrivateCopy>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vault = self.library.read(cx).vault().clone();
        let client = self.kamio_client();
        let job = cx
            .background_executor()
            .spawn(async move { publications::delete_copies(&vault, client.as_ref(), &copies) });
        cx.spawn_in(window, async move |_, cx| {
            if let Some(message) = job.await {
                cx.update(|window, cx| notice(message, window, cx)).ok();
            }
        })
        .detach();
    }

    /// Deletes, after asking if that takes notes the user may not have in mind.
    fn ask_delete(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        let Item::Folder(folder) = item else {
            return self.delete(item, window, cx);
        };
        let notes = self.library.read(cx).notes();
        let count = notes.filter(|note| folder.holds(note.as_str())).count();
        if count == 0 {
            return self.delete(item, window, cx);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Move “{}” to the Trash?", folder.name()),
            Some(&match count {
                1 => "It holds 1 note.".to_owned(),
                count => format!("It holds {count} notes."),
            }),
            &["Cancel", "Move to Trash"],
            cx,
        );
        let item = item.clone();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                this.update_in(cx, |this, window, cx| this.delete(&item, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn delete(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.pane.read(cx).path().cloned();
        let deletes = |open: &NotePath| match item {
            Item::Note(path) => path == open,
            Item::Folder(folder) => folder.holds(open.as_str()),
        };
        let deletes_open = open.as_ref().is_some_and(deletes);
        // The Trash should get the text as it is on screen.
        if deletes_open && !self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return notice(
                "Save or discard this note's edits first.".into(),
                window,
                cx,
            );
        }
        if let Err(error) = (self.trash)(&self.file(item, cx)) {
            return notice(format!("Could not delete it: {error}"), window, cx);
        }
        // The private copies on Kamio go too.
        let (copies, kept) = self.library.read(cx).vault().pages_deleted(deletes);
        if !copies.is_empty() {
            self.delete_copies(copies, window, cx);
        }
        if let Err(error) = kept {
            let message = format!(
                "Moved to the Trash, but Neon could not update its records of publications and private copies: {error}"
            );
            notice(message, window, cx);
        }
        self.for_viewers(cx, |viewer, window, cx| {
            if deletes(viewer.path()) {
                viewer.close(window, cx);
            }
        });
        self.tabs.retain(|t| !t.1.as_ref().is_some_and(deletes));
        self.hidden_previews.retain(|p, _| !deletes(p));
        self.parked.retain(|p, _| !deletes(p));
        if self
            .preview
            .as_ref()
            .is_some_and(|v| deletes(v.read(cx).path()))
        {
            self.preview = None;
            self.page = Page::Note;
            if !deletes_open && !self.tabs.is_empty() {
                self.select_tab(self.tabs.len() - 1, window, cx);
            }
        }
        cx.notify();
        if deletes_open {
            window.set_window_title("Neon");
            self.pane.update(cx, |pane, cx| pane.close_note(window, cx));
        }
        self.reload(window, cx);
    }

    /// Makes an empty note and opens it. Opens the one that is there, if any.
    fn create(&mut self, path: &NotePath, window: &mut Window, cx: &mut Context<Self>) {
        if path.kind() == Kind::Pdf {
            return notice("Neon cannot make a PDF.".into(), window, cx);
        }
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

    /// Moves the keyboard between the files and the text.
    fn switch_side(&mut self, _: &SwitchSide, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar.read(cx).has_keyboard(window) {
            if self.page == Page::Factory {
                self.factory.update(cx, |f, cx| f.focus_board(window, cx));
            } else {
                self.pane.update(cx, |pane, cx| pane.focus(window, cx));
            }
        } else {
            self.sidebar
                .update(cx, |sidebar, cx| sidebar.take_keyboard(window, cx));
        }
    }

    /// Asks for a folder and shows it in a new window in place of this one.
    fn choose_vault(&mut self, _: &OpenVault, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(folders))) = chosen.await else {
                return;
            };
            let Some(folder) = folders.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.open_vault(&folder, window, cx))
                .ok();
        })
        .detach();
    }

    fn open_vault(&mut self, folder: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pane.update(cx, |pane, cx| pane.save(cx)) {
            return notice(
                "Save or discard this note's edits first.".into(),
                window,
                cx,
            );
        }
        let library = match Library::open(folder) {
            Ok(library) => library,
            Err(error) => return notice(format!("Could not open it: {error}"), window, cx),
        };
        if let Err(error) = self.settings.set_vault(library.vault().root()) {
            notice(format!("Could not remember this: {error}"), window, cx);
        }
        self.for_viewers(cx, |viewer, window, cx| viewer.close(window, cx));
        let settings = self.settings.clone();
        window.defer(cx, |window, cx| {
            show(library, settings, cx);
            window.remove_window();
        });
    }

    fn toggle_vim(&mut self, _: &ToggleVim, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.pane.read(cx).has_vim();
        self.pane.update(cx, |pane, cx| pane.set_vim(on, cx));
        if let Err(error) = self.settings.set_vim(on) {
            notice(format!("Could not remember this: {error}"), window, cx);
        }
        cx.set_menus(menus(&self.settings));
    }

    /// Saves and quits. If the text cannot be saved, asks first.
    pub(crate) fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            .on_action(cx.listener(Self::choose_vault))
            .on_action(cx.listener(Self::open_settings))
            .on_action(|_: &Hide, _, cx| cx.hide())
            .on_action(|_: &HideOthers, _, cx| cx.hide_other_apps())
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(cx.listener(Self::switch_side))
            .on_action(cx.listener(Self::toggle_vim))
            .on_action(
                cx.listener(|this, _: &OpenFactory, window, cx| this.open_factory(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewFactoryCard, window, cx| {
                this.open_factory(window, cx);
                this.factory
                    .update(cx, |page, cx| page.open_new(None, window, cx));
            }))
            .on_action(cx.listener(|this, _: &FileCardFromNote, window, cx| {
                if let Some(path) = this.open_note(window, cx) {
                    this.file_card(&path, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &AttachNoteToCard, window, cx| {
                if let Some(path) = this.open_note(window, cx) {
                    this.attach_to_card(path, window, cx);
                }
            }))
            .on_action(cx.listener(Self::check_for_updates))
            .on_action(cx.listener(Self::toggle_updates))
            .on_action(cx.listener(|this, _: &CloseWindow, w, cx| {
                if this.tabs.is_empty() {
                    this.quit(w, cx)
                } else {
                    this.close_page(w, cx)
                }
            }))
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::go_forward))
            .on_action(cx.listener(|this, _: &Quit, window, cx| this.quit(window, cx)))
            .flex()
            .flex_col()
            .child(self.update.clone())
            .child(
                h_resizable("columns")
                    .child(
                        resizable_panel()
                            .size(px(270.))
                            .size_range(px(180.)..px(480.))
                            .child(self.sidebar.clone()),
                    )
                    .child(
                        resizable_panel().child(
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .child(self.strip(cx))
                                .child(div().flex_1().min_h_0().child(match self.page {
                                    Page::Preview => {
                                        self.preview.clone().unwrap().into_any_element()
                                    }
                                    Page::Note => self.pane.clone().into_any_element(),
                                    Page::Publications => {
                                        self.publications.clone().into_any_element()
                                    }
                                    Page::Links => self.bookmarks.clone().into_any_element(),
                                    Page::Factory => self.factory.clone().into_any_element(),
                                    Page::Kamio => self.kamio_view.clone().map_or_else(
                                        || div().into_any_element(),
                                        |v| v.into_any_element(),
                                    ),
                                    Page::Skills => self.skills.clone().into_any_element(),
                                    Page::Settings => self.settings_page.clone().into_any_element(),
                                })),
                        ),
                    ),
            )
    }
}

fn notice(message: String, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(SharedString::from(message)), cx);
}

fn info_notice(message: String, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::info(SharedString::from(message)), cx);
}

fn bad_name(name: &str, window: &mut Window, cx: &mut App) {
    notice(format!("“{name}” cannot be used as a name"), window, cx);
}

fn move_to_trash(path: &Path) -> Result<(), String> {
    let context = trash::TrashContext::default();
    // The default asks the Finder, which needs the user's permission.
    #[cfg(target_os = "macos")]
    let context = {
        use trash::macos::{DeleteMethod, TrashContextExtMacos as _};
        let mut context = context;
        context.set_delete_method(DeleteMethod::NsFileManager);
        context
    };
    context.delete(path).map_err(|error| error.to_string())
}

fn folder_of(path: &NotePath) -> FolderPath {
    // A note's path is valid, so its folder is too.
    FolderPath::new(path.folder()).unwrap_or_default()
}

/// The path for a note the user names. A `/` puts it in a folder. Characters that
/// would break a link to it are refused.
fn note_named(folder: &FolderPath, name: &str) -> Option<NotePath> {
    let name = name.strip_suffix(".md").unwrap_or(name);
    folder.note(&tidy(name)?).ok()
}

/// The path after the user renames `path` to `name`. Anything but a note stays what it
/// is, however its new name is typed.
fn renamed(path: &NotePath, name: &str) -> Option<NotePath> {
    let folder = folder_of(path);
    let to = note_named(&folder, name)?;
    if to.kind() == path.kind() || path.kind() == Kind::Markdown {
        return Some(to);
    }
    let (_, ending) = path.name().rsplit_once('.')?;
    note_named(&folder, &format!("{name}.{ending}"))
}

/// The path for a folder the user names, by the same rules.
fn folder_named(folder: &FolderPath, name: &str) -> Option<FolderPath> {
    let name = tidy(name).filter(|name| !name.is_empty())?;
    folder.folder(&name).ok()
}

fn tidy(name: &str) -> Option<String> {
    if name.contains(['[', ']', '#', '^', '|', ':']) {
        return None;
    }
    let parts: Vec<&str> = name.split('/').map(str::trim).collect();
    Some(parts.join("/"))
}

/// Opens the vault in a window, or asks for one if there is none, and runs until the user quits.
pub fn run(settings: Settings) -> neon_vault::Result<()> {
    run_with_urls(settings, Vec::new())
}

/// Opens the vault and dispatches any `neon://` links passed at startup.
pub fn run_with_urls(settings: Settings, initial_urls: Vec<String>) -> neon_vault::Result<()> {
    let library = settings
        .vault()
        .map(|folder| Library::open(&folder))
        .transpose()?;
    let (url_tx, url_rx) = unbounded::<String>();
    for url in initial_urls {
        let _ = url_tx.unbounded_send(url);
    }
    #[cfg(target_os = "linux")]
    let _ipc = crate::instance::listen(url_tx.clone());
    #[cfg(target_os = "linux")]
    let app =
        gpui_kit::platform::linux(gpui_kit::WindowingModes::X11).with_assets(crate::look::Assets);
    #[cfg(not(target_os = "linux"))]
    let app = gpui_kit::application().with_assets(crate::look::Assets);
    app.on_open_urls(move |urls| {
        for url in urls {
            let _ = url_tx.unbounded_send(url);
        }
    });
    app.run(move |cx: &mut App| {
        #[cfg(target_os = "linux")]
        if let Some(guard) = _ipc {
            cx.set_global(IpcGuard(guard));
        }
        crate::look::init(cx);
        cx.spawn(async move |cx| {
            let mut rx = url_rx;
            while let Some(url) = rx.next().await {
                cx.update(|cx| {
                    let Some(active) = cx.try_global::<ActiveWorkspace>() else {
                        if cx.try_global::<PendingDeepLinks>().is_none() {
                            cx.set_global(PendingDeepLinks::default());
                        }
                        cx.global_mut::<PendingDeepLinks>().0.push(url);
                        return;
                    };
                    let (handle, weak) = (active.window, active.workspace.clone());
                    if let Some(ws) = weak.upgrade() {
                        let _ = handle.update(cx, |_, window, cx| {
                            ws.update(cx, |ws, cx| ws.handle_deep_link(&url, window, cx));
                        });
                    }
                });
            }
        })
        .detach();
        let mut bindings = if cfg!(target_os = "macos") {
            vec![
                KeyBinding::new("cmd-n", NewNote, None),
                KeyBinding::new("cmd-o", OpenVault, None),
                KeyBinding::new("cmd-,", OpenSettings, None),
                KeyBinding::new("cmd-h", Hide, None),
                KeyBinding::new("alt-cmd-h", HideOthers, None),
                KeyBinding::new("cmd-m", Minimize, None),
                KeyBinding::new("cmd-shift-e", SwitchSide, None),
                KeyBinding::new("cmd-shift-b", OpenFactory, None),
                KeyBinding::new("ctrl-cmd-left", Back, None),
                KeyBinding::new("ctrl-cmd-right", Forward, None),
                KeyBinding::new("cmd-q", Quit, None),
                KeyBinding::new("cmd-w", CloseWindow, None),
            ]
        } else {
            vec![
                KeyBinding::new("ctrl-n", NewNote, None),
                KeyBinding::new("ctrl-shift-o", OpenVault, None),
                KeyBinding::new("ctrl-,", OpenSettings, None),
                KeyBinding::new("ctrl-shift-e", SwitchSide, None),
                KeyBinding::new("ctrl-shift-b", OpenFactory, None),
                KeyBinding::new("alt-left", Back, None),
                KeyBinding::new("alt-right", Forward, None),
                KeyBinding::new("ctrl-q", Quit, None),
                KeyBinding::new("ctrl-w", CloseWindow, None),
            ]
        };
        cx.bind_keys(bindings.drain(..));
        cx.set_menus(menus(&settings));
        match library {
            Some(library) => show(library, settings, cx),
            None => ask_for_vault(settings, cx),
        }
        cx.activate(true);
    });
    Ok(())
}

/// Opens the window that asks for a vault. Closing it without an answer quits.
fn ask_for_vault(settings: Settings, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(520.), px(300.)),
            cx,
        ))),
        is_resizable: false,
        titlebar: Some(TitlebarOptions {
            title: Some("Welcome to Neon".into()),
            ..TitlebarOptions::default()
        }),
        ..WindowOptions::default()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        look::apply(settings.appearance(), window, cx);
        window.on_window_should_close(cx, |_, cx| {
            cx.quit();
            true
        });
        let home = std::env::home_dir();
        cx.new(|_| Welcome::new(settings, home.map(|home| home.join("Neon"))))
    })
    .detach_and_log_err(cx);
}

/// Opens a window on a vault.
pub(crate) fn show(library: Library, settings: Settings, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1120.), px(760.)),
            cx,
        ))),
        window_min_size: Some(size(px(560.), px(360.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Neon".into()),
            appears_transparent: true,
            ..TitlebarOptions::default()
        }),
        ..WindowOptions::default()
    };
    gpui_kit::open_window(options, cx, |window, cx| {
        open(library, settings, window, cx)
    })
    .detach_and_log_err(cx);
}

fn open(
    library: Library,
    settings: Settings,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Workspace> {
    look::apply(settings.appearance(), window, cx);
    window.observe_window_appearance(look::sync).detach();
    let workspace = cx.new(|cx| {
        let mut workspace = Workspace::new(library, settings, window, cx);
        // Its thread reports at any time, which the test scheduler refuses.
        if !cfg!(test) {
            workspace.start_watching(window, cx);
            workspace.look_for_update(cx);
        }
        // Without the keyboard somewhere in the window, no menu item would reach it.
        workspace
            .sidebar
            .update(cx, |sidebar, cx| sidebar.take_keyboard(window, cx));
        workspace
    });
    cx.set_global(ActiveWorkspace {
        window: window.window_handle(),
        workspace: workspace.downgrade(),
    });
    if let Some(pending) = cx.try_global::<PendingDeepLinks>().map(|p| p.0.clone()) {
        cx.remove_global::<PendingDeepLinks>();
        for url in pending {
            workspace.update(cx, |ws, cx| ws.handle_deep_link(&url, window, cx));
        }
    }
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

fn menus(settings: &Settings) -> Vec<Menu> {
    let mut app_items = vec![
        MenuItem::action("Settings…", OpenSettings),
        MenuItem::separator(),
        MenuItem::action("Check for Updates…", CheckForUpdates),
        MenuItem::action("Check Every Day", ToggleUpdates).checked(settings.updates()),
        MenuItem::separator(),
    ];
    if cfg!(target_os = "macos") {
        app_items.push(MenuItem::action("Hide Neon", Hide));
        app_items.push(MenuItem::action("Hide Others", HideOthers));
        app_items.push(MenuItem::separator());
    }
    app_items.push(MenuItem::action("Quit Neon", Quit));
    vec![
        Menu::new("Neon").items(app_items),
        Menu::new("File").items([
            MenuItem::action("New Note", NewNote),
            MenuItem::action("Open Vault…", OpenVault),
            MenuItem::separator(),
            MenuItem::action("New Factory Card", NewFactoryCard),
            MenuItem::action("File Card from Note", FileCardFromNote),
            MenuItem::action("Attach Note to Card…", AttachNoteToCard),
            MenuItem::separator(),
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
        Menu::new("View").items([MenuItem::action("Vim Keys", ToggleVim).checked(settings.vim())]),
        Menu::new("Go").items([
            MenuItem::action("Files or Text", SwitchSide),
            MenuItem::action("Factory", OpenFactory),
            MenuItem::action("Back", Back),
            MenuItem::action("Forward", Forward),
        ]),
        Menu::new("Window").items([MenuItem::action("Minimize", Minimize)]),
    ]
}

#[cfg(test)]
mod tests {
    use std::fs;

    use futures_util::FutureExt as _;
    use gpui_kit::{AnyWindowHandle, TestAppContext, base::Root, test::TestWindowExt as _};
    use neon_vault::{Format, NewAsset, Vault};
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

    fn folder(path: &str) -> FolderPath {
        FolderPath::new(path).unwrap()
    }

    /// A window with no Vim keys, so that tests can type.
    fn setup(cx: &mut TestAppContext, notes: &[(&str, &str)]) -> Fixture {
        let mut settings = Settings::default();
        settings.set_vim(false).unwrap();
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        for (path, text) in notes {
            vault.create(&note(path), text).unwrap();
        }
        let library = Library::open(dir.path()).unwrap();
        let mut made = None;
        let window = cx.add_window(|window, cx| {
            let workspace = cx.new(|cx| Workspace::new(library, settings, window, cx));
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

        fn ask(&self, cx: &mut TestAppContext, event: SidebarEvent) {
            self.run(cx, |workspace, window, cx| {
                let sidebar = workspace.sidebar.clone();
                workspace.on_sidebar(&sidebar, &event, window, cx);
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

    /// A window on an empty vault, with a home folder that has Claude Code.
    fn with_home(cx: &mut TestAppContext) -> (Fixture, TempDir) {
        let fixture = setup(cx, &[]);
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".claude")).unwrap();
        fixture.run(cx, |workspace, _, cx| {
            workspace
                .skills
                .update(cx, |page, _| page.set_home(home.path()));
        });
        (fixture, home)
    }

    #[gpui_kit::test]
    fn factory_opens_from_the_sidebar_a_link_and_a_note(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Fix the bug.md", "---\ntags: x\n---\nIt breaks.")]);
        let page = |cx: &mut TestAppContext| cx.read(|cx| fixture.workspace.read(cx).page);
        fixture.act(cx, |window, cx| window.click("factory", cx));
        assert_eq!(page(cx), Page::Factory);
        fixture.run(cx, |workspace, window, cx| workspace.close_page(window, cx));
        assert_eq!(page(cx), Page::Note);
        fixture.run(cx, |workspace, window, cx| {
            workspace.handle_deep_link("neon://factory/cards/abc", window, cx)
        });
        assert_eq!(page(cx), Page::Factory);
        fixture.run(cx, |workspace, window, cx| {
            workspace.file_card(&note("Fix the bug.md"), window, cx)
        });
        assert_eq!(page(cx), Page::Factory);
    }

    #[gpui_kit::test]
    fn a_skill_is_made_in_the_vault_and_turned_on_and_off(cx: &mut TestAppContext) {
        let (fixture, home) = with_home(cx);
        fixture.act(cx, |window, cx| window.click("skills", cx));
        fixture.act(cx, |window, cx| window.click("use-suggested", cx));
        let folder = fixture.dir.path().join("Skills");
        cx.read(|cx| {
            let settings = &fixture.workspace.read(cx).settings;
            assert!(settings.skills().unwrap().ends_with("Skills"));
        });
        fixture.act(cx, |window, cx| window.click("new-skill", cx));
        fixture.act(cx, |window, cx| {
            window.input("Bad name", cx);
            window.click("create-skill", cx);
        });
        assert!(fs::read_dir(&folder).unwrap().next().is_none());
        fixture.act(cx, |window, cx| window.click("cancel-skill", cx));
        fixture.act(cx, |window, cx| window.click("new-skill", cx));
        fixture.act(cx, |window, cx| {
            window.input("weekly-review", cx);
            window.press("enter", cx);
        });
        assert_eq!(
            fixture.open_note(cx).as_deref(),
            Some("Skills/weekly-review/SKILL.md")
        );

        let link = home.path().join(".claude/skills/weekly-review");
        assert!(!link.is_symlink());
        fixture.act(cx, |window, cx| window.click("skills", cx));
        fixture.act(cx, |window, cx| window.click("link:weekly-review", cx));
        assert!(link.join("SKILL.md").is_file());
        fixture.act(cx, |window, cx| window.click("unlink:weekly-review", cx));
        assert!(!link.is_symlink());
        assert!(folder.join("weekly-review/SKILL.md").is_file());
    }

    #[gpui_kit::test]
    fn files_and_settings_share_tabs(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "first"), ("B.md", "second")]);
        fixture.act(cx, |w, cx| w.click("note:A.md", cx));
        fixture.act(cx, |w, cx| w.input("Edited ", cx));
        fixture.act(cx, |w, cx| w.click("note:B.md", cx));
        fixture.act(cx, |w, cx| w.click("settings", cx));
        fixture.act(cx, |w, cx| w.click("tab-0", cx));
        assert_eq!(fixture.open_note(cx).as_deref(), Some("A.md"));
        assert_eq!(fixture.read("A.md"), "Edited first");
        fixture.act(cx, |w, cx| w.click("tab-2", cx));
        fixture.act(cx, |w, cx| w.click("close-tab-2", cx));
        assert_eq!(fixture.open_note(cx).as_deref(), Some("B.md"));
        fixture.act(cx, |w, cx| w.click("inbox-tab", cx));
        fixture.run(cx, |ws, _, _| assert_eq!(ws.page, Page::Publications));
    }

    #[gpui_kit::test]
    fn embedded_previews_share_the_main_window(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Inbox/Web.html", "<p>Hi</p>")]);
        fixture.run(cx, |ws, w, cx| {
            ws.settings.embedded_at_launch = true;
            ws.visit(&note("Inbox/Web.html"), w, cx);
            assert_eq!(ws.page, Page::Preview);
        });
        fixture.act(cx, |w, cx| w.click("settings", cx));
        fixture.act(cx, |w, cx| w.click("popup", cx));
        fixture.act(cx, |w, cx| w.click("tab-0", cx));
        fixture.run(cx, |ws, _, _| assert_eq!(ws.page, Page::Preview));
        fixture.act(cx, |w, cx| w.click("close-tab-0", cx));
        assert_eq!(cx.windows().len(), 1);
        fixture.run(cx, |ws, _, _| assert!(ws.preview.is_none()));
    }

    #[gpui_kit::test]
    fn settings_hold_the_theme_and_the_command_for_agents(cx: &mut TestAppContext) {
        use crate::settings::Appearance;
        use gpui_kit::component::{ActiveTheme as _, ThemeMode};

        let fixture = setup(cx, &[("A.md", "one")]);
        fixture.act(cx, |window, cx| window.click("settings", cx));
        for (button, chosen, mode) in [
            ("theme-dark", Appearance::Dark, ThemeMode::Dark),
            ("theme-light", Appearance::Light, ThemeMode::Light),
        ] {
            fixture.act(cx, |window, cx| window.click(button, cx));
            cx.read(|cx| {
                assert_eq!(cx.theme().mode, mode);
                assert_eq!(fixture.workspace.read(cx).settings.appearance(), chosen);
            });
        }
        fixture.act(cx, |window, cx| window.click("copy-mcp", cx));
        let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert!(copied.unwrap().starts_with("claude mcp add neon -- "));
        fixture.act(cx, |window, cx| window.click("settings-done", cx));
        fixture.act(cx, |window, _| {
            assert!(window.try_find("copy-mcp").is_none());
        });
    }

    #[gpui_kit::test]
    fn links_to_a_skill_that_is_gone_can_be_removed(cx: &mut TestAppContext) {
        let (fixture, home) = with_home(cx);
        fixture.act(cx, |window, cx| window.click("skills", cx));
        fixture.act(cx, |window, cx| window.click("use-suggested", cx));
        let skill = fixture.dir.path().join("Skills/old");
        fs::create_dir(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "---\nname: old\n---\n").unwrap();
        fixture.run(cx, Workspace::reload);
        fixture.act(cx, |window, cx| window.click("link:old", cx));
        let link = home.path().join(".claude/skills/old");
        assert!(link.is_symlink());
        fs::remove_dir_all(&skill).unwrap();
        fixture.run(cx, Workspace::reload);
        fixture.act(cx, |window, cx| window.click("clear-leftovers", cx));
        assert!(!link.is_symlink());
        fixture.act(cx, |window, cx| {
            assert!(window.try_find("clear-leftovers").is_none());
            window.click("skills-done", cx);
        });
    }

    #[gpui_kit::test]
    fn publications_opens_an_inbox_note_without_a_session(cx: &mut TestAppContext) {
        let fixture = setup(
            cx,
            &[
                ("Inbox/Plan.md", "review"),
                ("Inbox/Web.html", "<p>Hello</p>"),
            ],
        );
        fixture.act(cx, |window, cx| window.click("publications", cx));
        fixture.act(cx, |window, cx| {
            assert!(window.try_find("publish:Inbox/Web.html").is_some());
            assert!(window.try_find("publish:Inbox/Plan.md").is_none());
            window.click("open:Inbox/Plan.md", cx);
        });
        assert_eq!(fixture.open_note(cx).as_deref(), Some("Inbox/Plan.md"));
        fixture.act(cx, |window, cx| window.click("publications", cx));
        fixture.act(cx, |window, cx| window.click("done", cx));
        assert_eq!(fixture.open_note(cx).as_deref(), Some("Inbox/Plan.md"));
    }

    #[gpui_kit::test]
    fn what_an_agent_publishes_can_be_opened_and_placed(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Projects/Orbits/Plan.md", "plan\n")]);
        let asset = NewAsset {
            format: Format::Markdown,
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
            let item = Item::Note(note("Inbox/Report.md"));
            workspace.move_into(&item, &folder("Projects/Orbits"), window, cx);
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
    fn a_web_page_gets_one_window_that_follows_its_file(cx: &mut TestAppContext) {
        let fixture = setup(
            cx,
            &[("A.md", "[[Report.html]]"), ("Report.html", "<html>")],
        );
        let shown = |cx: &mut TestAppContext| {
            let mut paths = Vec::new();
            fixture.run(cx, |workspace, _, cx| {
                workspace.for_viewers(cx, |viewer, _, _| paths.push(viewer.path().to_string()));
            });
            paths
        };
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("A.md"), window, cx);
        });
        fixture.act(cx, |window, cx| {
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-enter"
                } else {
                    "ctrl-enter"
                },
                cx,
            )
        });
        fixture.act(cx, |window, cx| window.click("note:Report.html", cx));
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("Other.html"), window, cx);
            workspace.visit(&note("Other.html"), window, cx);
        });
        assert_eq!(shown(cx), ["Report.html", "Other.html"]);
        fixture.run(cx, |workspace, window, cx| {
            workspace.trash = |_| Ok(());
            workspace.delete(&Item::Note(note("Other.html")), window, cx);
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(shown(cx), ["Report.html"]);
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(fixture.open_note(cx).unwrap(), "A.md");

        // The ending stays, or the page would turn into a note.
        let item = Item::Note(note("Report.html"));
        let name = "Results".to_owned();
        fixture.ask(cx, SidebarEvent::Rename { item, name });
        assert_eq!(shown(cx), ["Results.html"]);
        assert_eq!(fixture.read("A.md"), "[[Results.html]]");

        fixture.run(cx, |workspace, window, cx| {
            workspace.trash = |path| fs::remove_file(path).map_err(|error| error.to_string());
            workspace.delete(&Item::Note(note("Results.html")), window, cx);
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
    }

    #[gpui_kit::test]
    fn back_and_forward_follow_a_folder_that_moved(cx: &mut TestAppContext) {
        let fixture = setup(
            cx,
            &[("F/A.md", "a"), ("B.md", "b"), ("Projects/C.md", "c")],
        );
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("F/A.md"), window, cx);
            workspace.visit(&note("B.md"), window, cx);
            let item = Item::Folder(folder("F"));
            workspace.move_into(&item, &folder("Projects"), window, cx);
        });
        fixture.run(cx, |workspace, window, cx| {
            workspace.go_back(&Back, window, cx)
        });
        assert_eq!(fixture.open_note(cx).unwrap(), "Projects/F/A.md");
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
        fixture.act(cx, |window, cx| {
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-enter"
                } else {
                    "ctrl-enter"
                },
                cx,
            )
        });
        assert_eq!(fixture.open_note(cx).unwrap(), "Projects/P/New idea.md");
        assert_eq!(fixture.read("Projects/P/New idea.md"), "");
    }

    #[gpui_kit::test]
    fn a_folder_can_be_made_while_placing(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Inbox/A.md", "a")]);
        fixture.ask(
            cx,
            SidebarEvent::CreateFolder {
                folder: FolderPath::root(),
                name: "New".into(),
                place: Some(Item::Note(note("Inbox/A.md"))),
            },
        );
        assert_eq!(fixture.read("New/A.md"), "a");
    }

    #[gpui_kit::test]
    fn renaming_the_open_note_keeps_its_edits_and_the_links_to_it(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "a"), ("B.md", "See [[A|this]].")]);
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("A.md"), window, cx);
        });
        fixture.act(cx, |window, cx| window.input("Mine ", cx));
        fixture.ask(
            cx,
            SidebarEvent::Rename {
                item: Item::Note(note("A.md")),
                name: "Better".into(),
            },
        );
        assert_eq!(fixture.open_note(cx).unwrap(), "Better.md");
        assert_eq!(fixture.read("Better.md"), "Mine a");
        assert_eq!(fixture.read("B.md"), "See [[Better|this]].");
        fixture.act(cx, |_, cx| {
            assert!(fixture.workspace.update(cx, |workspace, cx| {
                workspace.pane.update(cx, |pane, cx| pane.save(cx))
            }));
        });
    }

    #[gpui_kit::test]
    fn deleting_the_open_note_saves_it_first_and_closes_it(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "a")]);
        fixture.run(cx, |workspace, window, cx| {
            workspace.trash = |path| {
                let kept = path.with_extension("trashed");
                fs::rename(path, kept).map_err(|error| error.to_string())
            };
            workspace.visit(&note("A.md"), window, cx);
        });
        fixture.act(cx, |window, cx| window.input("Mine ", cx));
        fixture.ask(cx, SidebarEvent::Delete(Item::Note(note("A.md"))));
        assert_eq!(fixture.open_note(cx), None);
        assert_eq!(fixture.read("A.trashed"), "Mine a");
    }

    #[gpui_kit::test]
    fn deleting_a_folder_with_notes_asks_first(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("F/A.md", "a")]);
        fixture.run(cx, |workspace, _, _| {
            workspace.trash = |path| fs::remove_dir_all(path).map_err(|error| error.to_string());
        });
        fixture.ask(cx, SidebarEvent::Delete(Item::Folder(folder("F"))));
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(fixture.read("F/A.md"), "a");

        fixture.ask(cx, SidebarEvent::Delete(Item::Folder(folder("F"))));
        cx.simulate_prompt_answer("Move to Trash");
        cx.run_until_parked();
        assert!(!fixture.dir.path().join("F").exists());
    }

    #[gpui_kit::test]
    fn the_keyboard_renames_an_open_folder_and_comes_back(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("F/G/A.md", "a")]);
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("F/G/A.md"), window, cx);
        });
        fixture.run(cx, |workspace, window, cx| {
            workspace.switch_side(&SwitchSide, window, cx);
        });
        for key in ["h", "k", "r"] {
            fixture.act(cx, |window, cx| window.press(key, cx));
        }
        fixture.act(cx, |window, cx| window.input("H", cx));
        fixture.act(cx, |window, cx| window.press("enter", cx));
        assert_eq!(fixture.open_note(cx).unwrap(), "H/G/A.md");
        fixture.act(cx, |window, _| {
            assert!(window.try_find("note:H/G/A.md").is_some(), "it stays open");
        });
        // The cursor is still on the folder.
        fixture.act(cx, |window, cx| window.press("h", cx));
        fixture.act(cx, |window, _| {
            assert!(window.try_find("folder:H").is_some());
            assert!(window.try_find("folder:H/G").is_none());
        });
        fixture.run(cx, |workspace, window, cx| {
            workspace.switch_side(&SwitchSide, window, cx);
        });
        fixture.act(cx, |window, cx| window.input("Mine ", cx));
        fixture.run(cx, |workspace, _, cx| {
            assert!(workspace.pane.update(cx, |pane, cx| pane.save(cx)));
        });
        assert_eq!(fixture.read("H/G/A.md"), "Mine a");
    }

    #[gpui_kit::test]
    fn another_vault_opens_in_place_of_this_one(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "a")]);
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("A.md"), window, cx);
        });
        fixture.act(cx, |window, cx| window.input("Mine ", cx));
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("Other.md"), "o").unwrap();
        fixture.run(cx, |workspace, window, cx| {
            workspace.open_vault(other.path(), window, cx);
        });
        assert_eq!(fixture.read("A.md"), "Mine a");
        let windows = cx.windows();
        assert_eq!(windows.len(), 1);
        cx.update_window(windows[0], |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("note:Other.md").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_pdf_opens_in_a_window_without_a_publish_bar(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("A.md", "[[Paper.pdf]]")]);
        fs::write(fixture.dir.path().join("Paper.pdf"), b"%PDF-1.7\n\xff").unwrap();
        fixture.run(cx, |workspace, window, cx| workspace.reload(window, cx));
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("A.md"), window, cx);
        });
        fixture.act(cx, |window, cx| {
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-enter"
                } else {
                    "ctrl-enter"
                },
                cx,
            )
        });
        let windows = cx.windows();
        assert_eq!(windows.len(), 2);
        assert_eq!(fixture.open_note(cx).unwrap(), "A.md");
        let viewer = windows.into_iter().find(|&it| it != fixture.window);
        cx.update_window(viewer.unwrap(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("publish").is_none());
        })
        .unwrap();
        fixture.ask(
            cx,
            SidebarEvent::CreateNote {
                folder: FolderPath::root(),
                name: "New.pdf".into(),
            },
        );
        assert!(!fixture.dir.path().join("New.pdf").exists());
    }

    #[gpui_kit::test]
    fn a_typst_document_opens_as_text_and_its_preview_follows_it(cx: &mut TestAppContext) {
        let fixture = setup(cx, &[("Paper.typ", "= One\n[[x]]")]);
        let vault = Vault::open(fixture.dir.path()).unwrap();
        let before = neon_typst::pdf(&vault, &note("Paper.typ")).unwrap();
        fixture.act(cx, |window, cx| window.click("note:Paper.typ", cx));
        assert_eq!(fixture.open_note(cx).unwrap(), "Paper.typ");
        assert_eq!(cx.windows().len(), 1);
        // What is on screen is saved first.
        fixture.act(cx, |window, cx| window.input("= New\n", cx));
        fixture.act(cx, |window, cx| window.click("preview", cx));
        assert_eq!(fixture.read("Paper.typ"), "= New\n= One\n[[x]]");
        let shown = |cx: &mut TestAppContext| {
            let mut shown = Vec::new();
            fixture.run(cx, |workspace, _, cx| {
                workspace.for_viewers(cx, |viewer, _, _| shown.push(viewer.shown()));
            });
            shown
        };
        let [(pdf, None)] = &shown(cx)[..] else {
            panic!("one window without a problem");
        };
        assert!(pdf.starts_with(b"%PDF-"));
        assert_ne!(pdf, &before, "preview should reflect the saved edit");
        let after = neon_typst::pdf(&vault, &note("Paper.typ")).unwrap();
        assert_eq!(pdf, &after);

        // A mistake is told, and the last good version stays.
        fs::write(fixture.dir.path().join("Paper.typ"), "#nope").unwrap();
        fixture.run(cx, |workspace, window, cx| workspace.reload(window, cx));
        cx.run_until_parked();
        let [(same, Some(problem))] = &shown(cx)[..] else {
            panic!("one window with a problem");
        };
        assert_eq!(same, pdf);
        assert!(problem.contains("Line 1: unknown variable"), "{problem}");
    }

    #[test]
    fn a_page_or_a_pdf_keeps_its_ending_when_renamed() {
        for (path, name, to) in [
            ("F/A.html", "B", "F/B.html"),
            ("F/A.html", "B.html", "F/B.html"),
            ("F/A.PDF", "B", "F/B.PDF"),
            ("F/A.pdf", "v1.2", "F/v1.2.pdf"),
            ("F/A.typ", "B", "F/B.typ"),
            ("F/A.tex", "B", "F/B.tex"),
            ("F/A.md", "B", "F/B.md"),
        ] {
            assert_eq!(renamed(&note(path), name), Some(note(to)), "{path} {name}");
        }
    }

    #[test]
    fn names_that_links_cannot_hold_are_refused() {
        let root = FolderPath::root();
        let named = |name| note_named(&root, name).map(|path| path.to_string());
        assert_eq!(named("Ideas/ One ").unwrap(), "Ideas/One.md");
        assert_eq!(named("One.md").unwrap(), "One.md");
        assert_eq!(
            note_named(&folder("F"), "One").unwrap().as_str(),
            "F/One.md"
        );
        assert_eq!(folder_named(&folder("F"), " G ").unwrap().as_str(), "F/G");
        for bad in ["", " ", "a#b", "[[a]]", "../a", ".hidden", "a|b"] {
            assert!(named(bad).is_none(), "{bad:?}");
            assert!(folder_named(&root, bad).is_none(), "{bad:?}");
        }
    }

    #[gpui_kit::test]
    fn the_menus_work_as_soon_as_a_vault_is_open(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let library = Library::open(dir.path()).unwrap();
        let mut made = None;
        let window = cx.add_window(|window, cx| {
            let workspace = open(library, Settings::default(), window, cx);
            made = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        let fixture = Fixture {
            dir,
            window: window.into(),
            workspace: made.unwrap(),
        };
        fixture.act(cx, |window, cx| {
            window.dispatch_action(Box::new(NewNote), cx);
        });
        fixture.act(cx, |window, cx| {
            window.input("First", cx);
            window.press("enter", cx);
        });
        assert_eq!(fixture.open_note(cx).as_deref(), Some("First.md"));
    }

    fn newer() -> Option<release::Release> {
        Some(release::Release {
            version: release::Version([9, 0, 0]),
            page: String::new(),
            image: Some(release::Image {
                url: String::new(),
                sha256: String::new(),
            }),
        })
    }

    fn updating(cx: &mut TestAppContext, app: Option<&str>, steps: release_bar::Steps) -> Fixture {
        let fixture = setup(cx, &[("A.md", "text")]);
        let app = app.map(PathBuf::from);
        fixture.run(cx, |workspace, _, cx| {
            workspace
                .update
                .update(cx, |bar, _| bar.replace(app, steps));
        });
        fixture.act(cx, |window, cx| window.click("note:A.md", cx));
        fixture
    }

    #[gpui_kit::test]
    fn an_update_is_installed_after_a_click_and_restarts_with_the_text_saved(
        cx: &mut TestAppContext,
    ) {
        let steps = release_bar::Steps {
            check: || Ok(newer()),
            install: |_, app| {
                (app == Path::new("/Neon.app"))
                    .then_some(())
                    .ok_or("".into())
            },
        };
        let fixture = updating(cx, Some("/Neon.app"), steps);
        let restarted = cx.expect_restart();
        fixture.run(cx, |workspace, window, cx| {
            workspace.visit(&note("A.md"), window, cx);
            workspace.look_for_update(cx);
        });
        fixture.act(cx, |window, cx| window.input("More ", cx));
        fixture.act(cx, |window, cx| {
            assert!(window.try_find("restart").is_none());
            window.click("install-update", cx);
        });
        assert_eq!(fixture.read("A.md"), "More text");
        let path = restarted.now_or_never().unwrap().unwrap().0;
        assert_eq!(path, Some(PathBuf::from("/Neon.app")));
    }

    #[gpui_kit::test]
    fn a_failed_update_says_why_and_can_be_tried_again(cx: &mut TestAppContext) {
        let steps = release_bar::Steps {
            check: || Ok(newer()),
            install: |_, _| Err("No room".into()),
        };
        let fixture = updating(cx, Some("/Neon.app"), steps);
        fixture.act(cx, |window, cx| {
            window.dispatch_action(Box::new(CheckForUpdates), cx);
        });
        fixture.act(cx, |window, cx| window.click("install-update", cx));
        fixture.act(cx, |window, cx| window.click("install-update", cx));
        fixture.act(cx, |window, cx| window.click("hide-update", cx));
        fixture.act(cx, |window, _| {
            assert!(window.try_find("install-update").is_none());
        });
    }

    #[gpui_kit::test]
    fn without_an_app_to_replace_neon_only_looks_when_asked(cx: &mut TestAppContext) {
        let steps = release_bar::Steps {
            check: || Ok(newer()),
            install: |_, _| unreachable!(),
        };
        let fixture = updating(cx, None, steps);
        fixture.run(cx, |workspace, _, cx| workspace.look_for_update(cx));
        fixture.act(cx, |window, cx| {
            assert!(window.try_find("release-page").is_none());
            window.dispatch_action(Box::new(CheckForUpdates), cx);
        });
        fixture.act(cx, |window, _| {
            assert!(window.try_find("release-page").is_some());
            assert!(window.try_find("install-update").is_none());
        });
    }

    #[gpui_kit::test]
    fn being_the_newest_is_remembered_and_a_quiet_failure_is_not_shown(cx: &mut TestAppContext) {
        let quiet = |check| release_bar::Steps {
            check,
            install: |_, _| unreachable!(),
        };
        let fixture = updating(cx, Some("/Neon.app"), quiet(|| Err("Offline".into())));
        fixture.run(cx, |workspace, _, cx| workspace.look_for_update(cx));
        fixture.act(cx, |window, _| {
            assert!(window.try_find("hide-update").is_none());
        });
        let fixture = updating(cx, Some("/Neon.app"), quiet(|| Ok(None)));
        fixture.run(cx, |workspace, _, cx| workspace.look_for_update(cx));
        fixture.run(cx, |workspace, _, _| {
            assert!(!workspace.settings.check_is_due(SystemTime::now()));
        });
    }
}
