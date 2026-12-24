//! Factory, Kamio's issue board, shown with Neon's own views.
//!
//! All of it waits for the network on background threads. Nothing is asked of Kamio
//! until the page is first shown, and the change feed runs only while it is on screen.

mod board;
mod card;
mod feed;
mod forms;
mod graph;
mod organization;
mod status;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    PromptLevel, Render, ScrollHandle, SharedString, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::{
    Client, Error,
    factory::{Card, CardDetail, Column, Pool, Reference, Workspace},
};
use neon_vault::{NotePath, Vault};

use crate::brand::{self, Tone};
use card::CardView;
use forms::{NewForm, Picker};
use graph::GraphView;
use organization::OrganizationView;

pub enum Action {
    Close,
    /// The vault has a new note.
    Saved(NotePath),
    SignInBrowser,
    OpenSettings,
    /// Show this path on Kamio's website.
    OpenKamio(String),
}

/// Where the page is.
enum View {
    Board,
    Card(Box<CardView>),
    New(Box<NewForm>),
    Organization(Box<OrganizationView>),
    Rechecks,
    /// The reports and notes, which [`Factory::graph`] holds.
    Graph,
}

/// What to show once signed in and loaded.
enum Wanted {
    Card(String),
    /// A file in the graph, and its revision.
    Graph(Option<(String, Option<i64>)>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Status {
    #[default]
    Loading,
    Ready,
    SignedOut,
    /// The server has no Factory.
    NotOffered,
    Failed,
}

/// What a reason is being asked for.
#[derive(Clone)]
enum Purpose {
    /// Moving this card to Done although something speaks against it.
    Done { card: String, title: String },
    /// Settling this review.
    Settle { review: String },
}

/// A step that Kamio takes only with a reason.
struct Asking {
    purpose: Purpose,
    reason: Entity<InputState>,
    _sub: Subscription,
}

/// All that a board shows, read in one go.
struct Snapshot {
    workspace: Workspace,
    cards: Vec<Card>,
    pool: Option<Pool>,
    rechecks: Vec<Reference>,
}

fn snapshot(client: &Client) -> Result<Snapshot, Error> {
    let workspace = client.factory_workspace()?;
    let (mut cards, mut pool, mut rechecks) = (Vec::new(), None, Vec::new());
    if workspace.organization.is_some() {
        cards = client.factory_cards()?;
        // An older server has none.
        pool = client.factory_pool().unwrap_or_default();
        rechecks = client.factory_rechecks().unwrap_or_default();
    }
    Ok(Snapshot {
        workspace,
        cards,
        pool,
        rechecks,
    })
}

pub struct Factory {
    vault: Vault,
    client: Option<Client>,
    /// Raised when the client changes, so late replies are discarded.
    generation: u64,
    visible: bool,
    /// Off in tests, whose scheduler refuses threads that report at any time.
    live: bool,
    feed: Option<feed::Feeder>,
    status: Status,
    snapshot: Option<Snapshot>,
    loading: bool,
    /// Something changed while loading.
    stale: bool,
    wanted: Option<Wanted>,
    /// The card the keyboard is on.
    cursor: Option<String>,
    view: View,
    graph: GraphView,
    /// The open card was reached from the graph, so stepping out of it returns there.
    from_graph: bool,
    filter: Entity<InputState>,
    focus: FocusHandle,
    lanes: [ScrollHandle; 5],
    busy: bool,
    problem: Option<SharedString>,
    info: Option<SharedString>,
    /// Why the board may be behind: the feed cannot reach Kamio.
    offline: Option<SharedString>,
    overriding: Option<Asking>,
    /// A note waiting for the card it is to be attached to.
    attaching: Option<NotePath>,
    /// Choosing a note to attach to a card.
    picker: Option<Picker>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<Action> for Factory {}

impl Focusable for Factory {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Factory {
    pub fn new(
        vault: Vault,
        client: Option<Client>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter cards (/)"));
        let sub = cx.subscribe_in(
            &filter,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.focus_board(window, cx),
                _ => {}
            },
        );
        let graph = GraphView::new(window, cx);
        let found = cx.subscribe_in(
            &graph.find,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.find_first(window, cx),
                _ => {}
            },
        );
        Self {
            vault,
            client,
            generation: 0,
            visible: false,
            live: !cfg!(test),
            feed: None,
            status: Status::Loading,
            snapshot: None,
            loading: false,
            stale: false,
            wanted: None,
            cursor: None,
            view: View::Board,
            graph,
            from_graph: false,
            filter,
            focus: cx.focus_handle(),
            lanes: Default::default(),
            busy: false,
            problem: None,
            info: None,
            offline: None,
            overriding: None,
            attaching: None,
            picker: None,
            _subs: vec![sub, found],
        }
    }

    pub fn set_client(
        &mut self,
        client: Option<Client>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.client = client;
        self.generation += 1;
        self.feed = None;
        self.status = Status::Loading;
        self.snapshot = None;
        (self.loading, self.stale, self.busy) = (false, false, false);
        (self.problem, self.info, self.offline) = (None, None, None);
        self.cursor = None;
        self.view = View::Board;
        self.graph.clear();
        self.from_graph = false;
        self.overriding = None;
        self.picker = None;
        if self.visible {
            self.refresh(window, cx);
        }
        cx.notify();
    }

    /// The page came on screen.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.visible, true) {
            self.refresh(window, cx);
        }
        self.focus_board(window, cx);
    }

    /// The page left the screen, so it stops asking Kamio for anything.
    pub fn hide(&mut self) {
        self.visible = false;
        self.feed = None;
        self.graph.stop();
        if let View::Card(card) = &mut self.view {
            card.stop();
        }
    }

    /// Reads everything on screen again, and follows changes from now on.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The cursor of the feed is taken before the board is read, so no change is
        // missed between the two.
        self.start_feed(window, cx);
        self.load(window, cx);
        self.reload_card(window, cx);
        self.load_graph(window, cx);
        cx.notify();
    }

    fn start_feed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.live || !self.visible || self.feed.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.feed = Some(feed::Feeder::start(client, window, cx));
    }

    /// What the change feed reported.
    fn on_feed(&mut self, report: feed::Report, window: &mut Window, cx: &mut Context<Self>) {
        match report {
            feed::Report::Changed { cards, reset } => {
                self.offline = None;
                let open = match &self.view {
                    View::Card(card) => Some(card.id.clone()),
                    _ => None,
                };
                self.load(window, cx);
                self.load_graph(window, cx);
                if open.is_some_and(|open| reset || cards.contains(&open)) {
                    self.reload_card(window, cx);
                }
            }
            feed::Report::Offline(why) => self.offline = Some(why.into()),
            feed::Report::Online => {
                if self.offline.take().is_some() {
                    self.load(window, cx);
                    self.reload_card(window, cx);
                    self.load_graph(window, cx);
                }
            }
            // The next refresh starts it again.
            feed::Report::Ended => {
                self.feed = None;
                self.load(window, cx);
            }
        }
        cx.notify();
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        if self.loading {
            self.stale = true;
            return;
        }
        let Some(client) = self.client.clone() else {
            self.status = Status::Failed;
            self.problem = Some("Kamio session storage is unavailable.".into());
            return;
        };
        self.loading = true;
        let generation = self.generation;
        let job = cx
            .background_executor()
            .spawn(async move { snapshot(&client) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                this.loaded(result, window, cx);
                if std::mem::take(&mut this.stale) {
                    this.load(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn loaded(
        &mut self,
        result: Result<Snapshot, Error>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(snapshot) => {
                if self.status != Status::Ready {
                    self.problem = None;
                }
                self.status = Status::Ready;
                let member = snapshot.workspace.organization.is_some();
                self.snapshot = Some(snapshot);
                if !member && !matches!(self.view, View::Organization(_)) {
                    self.open_organization(window, cx);
                }
                self.keep_cursor();
                if member {
                    // The feed stops when Kamio refuses it, as before joining.
                    self.start_feed(window, cx);
                    match self.wanted.take() {
                        Some(Wanted::Card(id)) => self.open_card(&id, window, cx),
                        Some(Wanted::Graph(node)) => self.open_graph(node, window, cx),
                        None => {}
                    }
                }
            }
            Err(Error::SignedOut) => {
                self.status = Status::SignedOut;
                self.feed = None;
            }
            Err(Error::NotFound(_)) => {
                self.status = Status::NotOffered;
                self.feed = None;
            }
            Err(error) => {
                if self.snapshot.is_none() {
                    self.status = Status::Failed;
                }
                self.problem = Some(error.to_string().into());
            }
        }
        cx.notify();
    }

    fn cards(&self) -> &[Card] {
        self.snapshot.as_ref().map_or(&[], |s| &s.cards)
    }

    fn card(&self, id: &str) -> Option<&Card> {
        self.cards().iter().find(|c| c.id == id)
    }

    fn member(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.workspace.organization.is_some())
    }

    /// Asks Kamio for a change, then reads the board again. One at a time.
    fn act<T: Send + 'static>(
        &mut self,
        ask: impl FnOnce(&Client) -> Result<T, Error> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.act_or(ask, done, |_, _, _, _| false, window, cx);
    }

    /// Like `act`, but `failed` may take care of an error.
    fn act_or<T: Send + 'static>(
        &mut self,
        ask: impl FnOnce(&Client) -> Result<T, Error> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        failed: impl FnOnce(&mut Self, &Error, &mut Window, &mut Context<Self>) -> bool + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let generation = self.generation;
        self.busy = true;
        (self.problem, self.info) = (None, None);
        cx.notify();
        let job = cx.background_executor().spawn(async move { ask(&client) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(value) => done(this, value, window, cx),
                    Err(Error::SignedOut) => this.status = Status::SignedOut,
                    Err(error) => {
                        if !failed(this, &error, window, cx) {
                            this.problem = Some(error.to_string().into());
                        }
                    }
                }
                this.load(window, cx);
                this.reload_card(window, cx);
                this.load_graph(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Asks Kamio for a move, after asking the user if it takes a card from its agent.
    fn move_card(&mut self, id: &str, to: Column, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.card_now(id) else {
            return;
        };
        if !card.moves().iter().any(|&(column, _)| column == to) {
            let why = if card.column == Column::Loaded && !card.can_queue() {
                "Set a repository before queueing.".to_owned()
            } else {
                format!(
                    "A {} card cannot move to {}.",
                    card.column.title(),
                    to.title()
                )
            };
            self.problem = Some(why.into());
            return cx.notify();
        }
        if card.column != Column::Working {
            return self.send_move(card.id, card.title, to, window, cx);
        }
        let detail = format!("{}: the agent stops on its next call.", card.title);
        self.confirm(
            "Take the card from its agent?",
            &detail,
            "Move",
            move |this, window, cx| this.send_move(card.id, card.title, to, window, cx),
            window,
            cx,
        );
    }

    fn send_move(
        &mut self,
        id: String,
        title: String,
        to: Column,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (ask_id, done_title) = (id.clone(), title.clone());
        self.act_or(
            move |client| client.factory_move(&ask_id, to, None),
            move |this, _, _, _| {
                this.info = Some(format!("Moved “{done_title}” to {}.", to.title()).into());
            },
            move |this, error, window, cx| {
                let gated =
                    matches!(error, Error::Conflict(why) if why.contains("override reason"));
                if gated && to == Column::Done {
                    let purpose = Purpose::Done { card: id, title };
                    this.ask_reason(purpose, Some(error.to_string()), window, cx);
                }
                gated
            },
            window,
            cx,
        );
    }

    /// Asks for a reason above the page. `why` says what is in the way.
    fn ask_reason(
        &mut self,
        purpose: Purpose,
        why: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reason =
            cx.new(|cx| InputState::new(window, cx).placeholder("Reason, recorded with your name"));
        let sub = cx.subscribe_in(
            &reason,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.send_reason(window, cx);
                }
            },
        );
        reason.update(cx, |input, cx| input.focus(window, cx));
        self.problem = why.map(Into::into);
        self.overriding = Some(Asking {
            purpose,
            reason,
            _sub: sub,
        });
        cx.notify();
    }

    fn send_reason(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.overriding else {
            return;
        };
        let reason = pending.reason.read(cx).value().trim().to_owned();
        if reason.is_empty() {
            return;
        }
        let (purpose, info) = match pending.purpose.clone() {
            Purpose::Done { card, title } => {
                let info = format!("“{title}” is Done; your override is recorded.");
                (Purpose::Done { card, title }, info)
            }
            settle => (settle, "Settled; your reason is recorded.".to_owned()),
        };
        self.act(
            move |client| match purpose {
                Purpose::Done { card, .. } => client
                    .factory_move(&card, Column::Done, Some(&reason))
                    .map(drop),
                Purpose::Settle { review } => client.factory_resolve(&review, &reason),
            },
            move |this, (), window, cx| {
                this.overriding = None;
                this.info = Some(info.into());
                this.focus_board(window, cx);
            },
            window,
            cx,
        );
    }

    /// The card as last read, from the open card or the board.
    fn card_now(&self, id: &str) -> Option<Card> {
        if let View::Card(view) = &self.view
            && view.id == id
            && let Some(detail) = &view.detail
        {
            return Some(detail.card.clone());
        }
        self.card(id).cloned()
    }

    fn confirm(
        &mut self,
        title: &str,
        detail: &str,
        label: &'static str,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            title,
            Some(detail),
            &["Cancel", label],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                this.update_in(cx, |this, window, cx| then(this, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn remove_card(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.card_now(id) else {
            return;
        };
        let detail = format!("“{}” and its artifacts will be removed.", card.title);
        self.confirm(
            "Remove this card?",
            &detail,
            "Remove",
            move |this, window, cx| {
                this.act(
                    move |client| client.factory_remove(&card.id),
                    |this, (), window, cx| {
                        this.show_board(window, cx);
                        this.info = Some("Removed the card.".into());
                    },
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    fn clear_done(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self
            .cards()
            .iter()
            .filter(|c| c.column == Column::Done)
            .count();
        let title = format!("Clear {count} Done cards?");
        self.confirm(
            &title,
            "Their artifacts are removed too.",
            "Clear",
            |this, window, cx| {
                this.act(
                    |client| client.factory_clear(),
                    |this, (), _, _| this.info = Some("Cleared the Done cards.".into()),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    /// Shows the board with the keyboard on it.
    pub fn show_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wanted = None;
        if self.member() {
            self.view = View::Board;
        }
        self.graph.stop();
        self.from_graph = false;
        self.picker = None;
        self.overriding = None;
        self.keep_cursor();
        self.focus_board(window, cx);
        cx.notify();
    }

    /// Leaves what is open for where it was opened from.
    fn step_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.from_graph && matches!(self.view, View::Card(_)) {
            self.open_graph(None, window, cx);
        } else {
            self.show_board(window, cx);
        }
    }

    pub fn focus_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Whether the keyboard is on the page itself or something in it.
    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Offers `note` to whichever card the user picks next.
    pub fn attach_note(&mut self, note: NotePath, window: &mut Window, cx: &mut Context<Self>) {
        self.show_board(window, cx);
        self.attaching = Some(note);
        cx.notify();
    }

    /// Steps out of a card or a form. `false` if the board was already there.
    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let inside = self.member() && !matches!(self.view, View::Board);
        if inside {
            self.step_out(window, cx);
        }
        inside
    }

    fn attach_vault_note(
        &mut self,
        card: String,
        note: NotePath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vault = self.vault.clone();
        let name = note
            .as_str()
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let attached = name.clone();
        self.act(
            move |client| {
                let (bytes, _) = vault
                    .bytes(&note)
                    .map_err(|e| Error::Store(e.to_string()))?;
                client.factory_attach(&card, &name, &bytes)
            },
            move |this, (), _, _| this.info = Some(format!("Attached {attached}.").into()),
            window,
            cx,
        );
    }

    fn attach_files(
        &mut self,
        card: String,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = paths.len();
        self.act(
            move |client| {
                for path in paths {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .ok_or(Error::Invalid("that is not a file"))?;
                    let large = std::fs::metadata(&path).is_ok_and(|m| {
                        !m.is_file() || m.len() > neon_kamio::factory::ATTACHMENT_LIMIT as u64
                    });
                    if large {
                        return Err(Error::Invalid("attachments are files of at most 5 MiB"));
                    }
                    let bytes = std::fs::read(&path).map_err(|e| Error::Store(e.to_string()))?;
                    client.factory_attach(&card, &name, &bytes)?;
                }
                Ok(())
            },
            move |this, (), _, _| {
                let what = if count == 1 { "file" } else { "files" };
                this.info = Some(format!("Attached {count} {what}.").into());
            },
            window,
            cx,
        );
    }

    /// Writes a new note to the vault's Inbox and says where it went.
    fn save_to_inbox(&mut self, title: String, body: String, cx: &mut Context<Self>) {
        let vault = self.vault.clone();
        let job = cx.background_executor().spawn(async move {
            vault.publish(&neon_vault::NewAsset {
                format: neon_vault::Format::Markdown,
                title,
                body,
                agent: "Factory".into(),
                sources: Vec::new(),
            })
        });
        cx.spawn(async move |this, cx| {
            let saved = job.await;
            this.update(cx, |this, cx| {
                match saved {
                    Ok((path, _)) => {
                        this.info = Some(format!("Saved {path}.").into());
                        cx.emit(Action::Saved(path));
                    }
                    Err(error) => this.problem = Some(format!("Could not save it: {error}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let keys = event.keystroke.modifiers;
        let none = !(keys.control || keys.alt || keys.platform || keys.function);
        let (plain, shift) = (none && !keys.shift, none && keys.shift);
        let key = event.keystroke.key.as_str();
        let command = if cfg!(target_os = "macos") {
            keys.platform && !(keys.control || keys.alt || keys.shift)
        } else {
            keys.control && !(keys.platform || keys.alt || keys.shift)
        };
        // In a field, only Escape is ours.
        if !self.focus.is_focused(window) {
            if key == "escape" && plain {
                self.leave_field(window, cx);
                return true;
            }
            return false;
        }
        if plain && key == "escape" {
            self.back(window, cx);
            return true;
        }
        if plain && key == "r" {
            self.refresh(window, cx);
            return true;
        }
        if self.picker.is_some() {
            return false;
        }
        let remove = (plain && key == "delete") || (command && key == "backspace");
        let used = match &self.view {
            View::Board => self.board_key(key, plain, window, cx),
            View::Card(_) => self.card_key(key, plain, window, cx),
            View::Graph => none && self.graph_key(key, keys.shift, window, cx),
            _ => false,
        };
        if used {
            return true;
        }
        let Some(id) = self.pointed() else {
            return false;
        };
        let to = match key {
            "q" if plain => Column::Queued,
            "q" if shift => Column::Working,
            "b" if plain => Column::Loaded,
            "d" if plain => Column::Done,
            _ if remove => {
                self.remove_card(&id, window, cx);
                return true;
            }
            _ => return false,
        };
        self.move_card(&id, to, window, cx);
        true
    }

    /// The card that the move keys act on.
    fn pointed(&self) -> Option<String> {
        match &self.view {
            View::Board => self.cursor.clone(),
            View::Card(card) => Some(card.id.clone()),
            _ => None,
        }
    }

    fn leave_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overriding.take().is_some() || self.picker.take().is_some() {
            self.problem = None;
        } else if matches!(self.view, View::Graph) {
            return self.leave_find(window, cx);
        } else if matches!(self.view, View::Board) {
            self.filter
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.focus_board(window, cx);
    }

    /// Escape: closes what is on top.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overriding.take().is_some() || self.picker.take().is_some() {
            self.problem = None;
        } else if self.attaching.take().is_none() {
            if matches!(self.view, View::Graph) && self.graph_back(window, cx) {
                return;
            }
            if !matches!(self.view, View::Board) {
                return self.step_out(window, cx);
            }
            self.filter
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// A button for one of the page's own steps.
    fn button(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        let id: SharedString = id.into();
        let label: SharedString = label.into();
        Button::new(id)
            .small()
            .outline()
            .label(label)
            .on_click(cx.listener(move |this, _, window, cx| on(this, window, cx)))
    }

    /// Messages above the page: what failed, what was done, and what is being asked.
    fn banners(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let line = |id: &'static str, tone: Tone, text: SharedString, cx: &App| {
            let icon = match tone {
                Tone::Bad => gpui_kit::assets::IconName::TriangleAlert,
                Tone::Ok => gpui_kit::assets::IconName::Check,
                _ => gpui_kit::assets::IconName::Info,
            };
            div()
                .id(id)
                .test_support()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_1()
                .bg(tone.soft(cx))
                .text_color(tone.color(cx))
                .child(gpui_kit::component::Icon::new(icon).small())
                .child(div().flex_1().min_w_0().child(text))
        };
        if let Some(why) = &self.offline {
            let text = format!("Not live: {why}. Trying again.").into();
            rows.push(line("factory-offline", Tone::Warn, text, cx).into_any_element());
        }
        if let Some(problem) = &self.problem {
            rows.push(line("factory-problem", Tone::Bad, problem.clone(), cx).into_any_element());
        }
        if let Some(info) = &self.info {
            rows.push(line("factory-info", Tone::Ok, info.clone(), cx).into_any_element());
        }
        if let Some(note) = &self.attaching {
            let text = format!("Choose a card to attach {note} to: Enter or click.").into();
            rows.push(
                line("factory-attaching", Tone::Accent, text, cx)
                    .child(Self::button(
                        "attach-cancel",
                        "Cancel",
                        cx,
                        |this, _, cx| {
                            this.attaching = None;
                            cx.notify();
                        },
                    ))
                    .into_any_element(),
            );
        }
        if let Some(pending) = &self.overriding {
            let (text, confirm) = match &pending.purpose {
                Purpose::Done { title, .. } => {
                    (format!("Mark “{title}” done anyway?"), "Mark done")
                }
                Purpose::Settle { .. } => ("Settle this review?".to_owned(), "Settle"),
            };
            rows.push(
                line("factory-override", Tone::Warn, text.into(), cx)
                    .child(div().w(px(280.)).child(Input::new(&pending.reason).small()))
                    .child(
                        Self::button("override-confirm", confirm, cx, |this, window, cx| {
                            this.send_reason(window, cx)
                        })
                        .primary()
                        .disabled(self.busy),
                    )
                    .child(Self::button(
                        "override-cancel",
                        "Cancel",
                        cx,
                        |this, window, cx| this.leave_field(window, cx),
                    ))
                    .into_any_element(),
            );
        }
        rows
    }

    /// The page when there is no board to show.
    fn gate(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let text: SharedString = match self.status {
            Status::Loading => "Loading Factory…".into(),
            Status::SignedOut => "Sign in to Kamio to see your Factory board.".into(),
            Status::NotOffered => "This Kamio server does not offer Factory.".into(),
            _ => "Factory could not be read.".into(),
        };
        let mut gate = div()
            .id("factory-gate")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(brand::sunset(260., cx))
            .child(div().font_family(brand::SERIF).text_2xl().child("Factory"))
            .child(div().text_color(muted).child(text));
        gate = match self.status {
            Status::Loading => gate,
            Status::SignedOut => gate.child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Self::button("factory-sign-in", "Sign in with Browser", cx, |_, _, cx| {
                            cx.emit(Action::SignInBrowser)
                        })
                        .primary(),
                    )
                    .child(Self::button(
                        "factory-settings",
                        "Settings",
                        cx,
                        |_, _, cx| cx.emit(Action::OpenSettings),
                    )),
            ),
            _ => gate.child(Self::button(
                "factory-retry",
                "Try again",
                cx,
                |this, window, cx| {
                    this.status = Status::Loading;
                    this.problem = None;
                    this.refresh(window, cx);
                },
            )),
        };
        gate.into_any_element()
    }
}

impl Render for Factory {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.status {
            Status::Ready => match &self.view {
                View::Board => self.board(window, cx),
                View::Card(_) => self.card_page(window, cx),
                View::New(_) => self.new_page(cx),
                View::Organization(_) => self.organization_page(cx),
                View::Rechecks => self.rechecks_page(cx),
                View::Graph => self.graph_page(cx),
            },
            _ => self.gate(cx),
        };
        let banners = self.banners(cx);
        div()
            .id("factory")
            .test_support()
            .track_focus(&self.focus)
            .key_context("Factory")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.on_key(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .children(banners)
            .child(div().flex_1().min_h_0().child(body))
    }
}

/// A one-line field holding `value`.
fn input(placeholder: &str, value: &str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let (placeholder, value) = (placeholder.to_owned(), value.to_owned());
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

/// How long ago a time in seconds was.
fn ago(at: i64) -> String {
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at.max(0).unsigned_abs());
    crate::sidebar::ago(at, std::time::SystemTime::now())
}

/// The `neon://` address of a card.
pub fn card_link(id: &str) -> String {
    format!("neon://factory/cards/{id}")
}

/// A card as a note: its title and its text.
fn detail_note(detail: &CardDetail) -> (String, String) {
    let card = &detail.card;
    let mut body = format!(
        "[Factory card]({}) · {}\n",
        card_link(&card.id),
        card.column.title()
    );
    if let Some(repo) = &card.repo {
        body.push_str(&format!("\nRepository: `{repo}`\n"));
    }
    if let Some(summary) = &card.summary {
        body.push_str(&format!("\n## Progress\n\n{summary}\n"));
    }
    if let Some(blocked) = &card.blocked {
        body.push_str(&format!("\n## Blocked\n\n{blocked}\n"));
    }
    if !detail.body.is_empty() {
        body.push_str(&format!("\n## Issue\n\n{}\n", detail.body));
    }
    (card.title.clone(), body)
}
