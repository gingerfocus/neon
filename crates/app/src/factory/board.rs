//! The five lanes, their summary, and the keys that walk them.

use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, ExternalPaths, FontWeight, Render,
    SharedString, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::factory::{Card, Column};

use super::{Factory, View, ago, status::state_badge};
use crate::brand::{self, Tone};

/// Done cards are many and old; a lane shows this many of the newest.
const DONE_SHOWN: usize = 50;

pub(super) fn lane(column: Column) -> (IconName, Tone) {
    match column {
        Column::Loaded => (IconName::Inbox, Tone::Neutral),
        Column::Queued => (IconName::Play, Tone::Accent),
        Column::Working => (IconName::Loader, Tone::Info),
        Column::Review => (IconName::FileDiff, Tone::Ok),
        Column::Done => (IconName::Check, Tone::Ok),
    }
}

pub(super) fn kind(kind: &str) -> Option<(IconName, Tone, &'static str)> {
    match kind {
        "research" => Some((IconName::BookOpen, Tone::Accent, "Research")),
        "verify" => Some((IconName::ShieldCheck, Tone::Info, "Verify")),
        "rank" => Some((IconName::ListOrdered, Tone::Warn, "Rank")),
        _ => None,
    }
}

/// A card being dragged to another lane.
#[derive(Clone)]
struct Dragged {
    id: String,
    title: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().primary)
            .text_sm()
            .child(self.title.clone())
    }
}

/// The cards of each lane that the filter lets through, in the order they show.
pub(super) fn lanes<'a>(cards: &'a [Card], filter: &str) -> [Vec<&'a Card>; 5] {
    let filter = filter.to_lowercase();
    Column::ALL.map(|column| {
        let mut lane: Vec<&Card> = cards
            .iter()
            .filter(|card| card.column == column)
            .filter(|card| {
                filter.is_empty()
                    || card.title.to_lowercase().contains(&filter)
                    || card
                        .repo
                        .as_ref()
                        .is_some_and(|r| r.to_lowercase().contains(&filter))
            })
            .collect();
        if column == Column::Done {
            lane.sort_by_key(|card| std::cmp::Reverse(card.updated));
            lane.truncate(DONE_SHOWN);
        } else {
            lane.sort_by_key(|card| (card.rank, card.updated));
        }
        lane
    })
}

impl Factory {
    fn shown(&self, cx: &App) -> [Vec<&Card>; 5] {
        lanes(self.cards(), &self.filter.read(cx).value())
    }

    /// Keeps the cursor on a card that exists, or puts it on the first one.
    pub(super) fn keep_cursor(&mut self) {
        if self
            .cursor
            .as_ref()
            .is_some_and(|id| self.card(id).is_some())
        {
            return;
        }
        self.cursor = lanes(self.cards(), "")
            .iter()
            .find_map(|lane| lane.first().map(|card| card.id.clone()));
    }

    /// Where the cursor is: lane and row.
    fn position(&self, cx: &App) -> Option<(usize, usize)> {
        let id = self.cursor.as_ref()?;
        self.shown(cx).iter().enumerate().find_map(|(lane, cards)| {
            let row = cards.iter().position(|card| &card.id == id)?;
            Some((lane, row))
        })
    }

    /// Moves the cursor by lanes or rows, skipping empty lanes.
    fn walk(&mut self, across: isize, down: isize, cx: &mut Context<Self>) {
        let position = self.position(cx);
        let lanes = self.shown(cx);
        let found = match position {
            None => lanes
                .iter()
                .enumerate()
                .find(|(_, cards)| !cards.is_empty())
                .map(|(lane, _)| (lane, 0)),
            Some((lane, row)) if across == 0 => {
                let last = lanes[lane].len().saturating_sub(1);
                Some((lane, row.saturating_add_signed(down).min(last)))
            }
            Some((lane, row)) => {
                let mut next = lane.checked_add_signed(across);
                while let Some(at) = next
                    && at < lanes.len()
                    && lanes[at].is_empty()
                {
                    next = at.checked_add_signed(across);
                }
                next.filter(|&at| at < lanes.len())
                    .map(|at| (at, row.min(lanes[at].len() - 1)))
            }
        };
        let Some((lane, row)) = found else {
            return;
        };
        let id = lanes[lane].get(row).map(|card| card.id.clone());
        self.cursor = id;
        self.lanes[lane].scroll_to_item(row);
        cx.notify();
    }

    pub(super) fn board_key(
        &mut self,
        key: &str,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match key {
            "up" | "k" if plain => self.walk(0, -1, cx),
            "down" | "j" if plain => self.walk(0, 1, cx),
            "left" | "h" if plain => self.walk(-1, 0, cx),
            "right" | "l" if plain => self.walk(1, 0, cx),
            "enter" if plain => {
                if let Some(id) = self.cursor.clone() {
                    self.choose(&id, window, cx);
                }
            }
            "n" if plain => self.open_new(None, window, cx),
            "g" if plain => self.open_graph(None, window, cx),
            "o" if plain => self.open_organization(window, cx),
            "/" if plain => self.filter.update(cx, |input, cx| input.focus(window, cx)),
            _ => return false,
        }
        true
    }

    /// Enter or a click on a card: opens it, or attaches the waiting note to it.
    fn choose(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor = Some(id.to_owned());
        match self.attaching.take() {
            Some(note) => self.attach_vault_note(id.to_owned(), note, window, cx),
            None => self.open_card(id, window, cx),
        }
    }

    fn drop_card(&mut self, id: &str, to: Column, window: &mut Window, cx: &mut Context<Self>) {
        // Dropping on Working asks to run the card next; where it cannot move, nothing
        // happens.
        if self
            .card(id)
            .is_some_and(|card| card.moves().iter().any(|&(column, _)| column == to))
        {
            self.move_card(id, to, window, cx);
        }
    }

    fn metric(
        id: &'static str,
        label: impl Into<SharedString>,
        icon: IconName,
        tone: Tone,
        value: String,
        cx: &App,
    ) -> AnyElement {
        let label = label.into();
        brand::badge(tone, icon, value, cx)
            .id(id)
            .test_support()
            .aria_label(label.clone())
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(label.clone()).build(window, cx)
            })
            .into_any_element()
    }

    fn metrics(&self, cx: &mut Context<Self>) -> AnyElement {
        let cards = self.cards();
        let count = |column| cards.iter().filter(|c| c.column == column).count();
        let mut row = div().flex().flex_wrap().items_center().gap_1();
        for column in Column::ALL {
            let (icon, tone) = lane(column);
            row = row.child(Self::metric(
                column.title(),
                column.title(),
                icon,
                tone,
                count(column).to_string(),
                cx,
            ));
        }
        let blocked = cards.iter().filter(|c| c.blocked.is_some()).count();
        let tone = if blocked > 0 {
            Tone::Bad
        } else {
            Tone::Neutral
        };
        row = row.child(Self::metric(
            "metric-blocked",
            "Blocked",
            IconName::TriangleAlert,
            tone,
            blocked.to_string(),
            cx,
        ));
        let Some(snapshot) = &self.snapshot else {
            return row.into_any_element();
        };
        if let Some(pool) = &snapshot.pool {
            let tone = match pool.state.as_str() {
                "active" if pool.connected => Tone::Ok,
                "active" => Tone::Bad,
                _ => Tone::Warn,
            };
            let value = match pool.state.as_str() {
                "active" if pool.connected => format!("{} running", pool.running()),
                "active" => "not connected".into(),
                state => state.to_owned(),
            };
            let why = pool
                .idle
                .as_ref()
                .filter(|_| pool.running() == 0)
                .map(|idle| {
                    if idle.detail.is_empty() {
                        &idle.reason
                    } else {
                        &idle.detail
                    }
                });
            let label = match why {
                Some(why) => format!("Worker pool: {why}"),
                None => "Worker pool".into(),
            };
            row = row.child(Self::metric(
                "metric-pool",
                label,
                IconName::Server,
                tone,
                value,
                cx,
            ));
        }
        if !snapshot.rechecks.is_empty() {
            let count = snapshot.rechecks.len().to_string();
            row = row.child(
                Button::new("rechecks")
                    .xsmall()
                    .outline()
                    .icon(IconName::Link2)
                    .label(format!("{count} to recheck"))
                    .text_color(Tone::Warn.color(cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.view = View::Rechecks;
                        this.focus_board(window, cx);
                    })),
            );
        }
        row.into_any_element()
    }

    pub(super) fn board(&self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let organization = self
            .snapshot
            .as_ref()
            .and_then(|s| s.workspace.organization.as_ref())
            .map_or_else(String::new, |o| o.name.clone());
        let head = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(border)
            .child(brand::heading(brand::FACTORY, "Factory", cx))
            .child(self.switch(cx))
            .child(
                Button::new("organization")
                    .small()
                    .ghost()
                    .icon(IconName::Users)
                    .label(organization)
                    .tooltip("Organization and seats (O)")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_organization(window, cx)),
                    ),
            )
            .child(div().flex_1().child(self.metrics(cx)))
            .child(div().w(px(190.)).child(Input::new(&self.filter).small()))
            .child(
                Button::new("factory-refresh")
                    .small()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .tooltip("Refresh (R)")
                    .accessibility_label("Refresh")
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(
                Button::new("new-card")
                    .small()
                    .primary()
                    .icon(IconName::Plus)
                    .label("New card")
                    .tooltip("New card (N)")
                    .on_click(cx.listener(|this, _, window, cx| this.open_new(None, window, cx))),
            );
        let shown = self.shown(cx);
        let columns = Column::ALL
            .into_iter()
            .zip(shown)
            .enumerate()
            .map(|(at, (column, cards))| self.lane(at, column, &cards, cx))
            .collect::<Vec<_>>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(head)
            .child(
                div()
                    .id("lanes")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap_2()
                    .p_2()
                    .overflow_x_scroll()
                    .children(columns),
            )
            .into_any_element()
    }

    fn lane(
        &self,
        at: usize,
        column: Column,
        cards: &[&Card],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (icon, tone) = lane(column);
        let theme = cx.theme();
        let (panel, muted, drop) = (theme.sidebar, theme.muted_foreground, theme.drop_target);
        let total = self.cards().iter().filter(|c| c.column == column).count();
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .child(Icon::new(icon).small().text_color(tone.color(cx)))
            .child(
                div()
                    .flex_1()
                    .font_family(brand::SERIF)
                    .text_base()
                    .child(column.title()),
            )
            .when(column == Column::Done && total > 0, |head| {
                head.child(
                    Button::new("clear-done")
                        .xsmall()
                        .ghost()
                        .icon(IconName::Eraser)
                        .tooltip("Clear Done cards")
                        .accessibility_label("Clear Done cards")
                        .on_click(cx.listener(|this, _, window, cx| this.clear_done(window, cx))),
                )
            })
            .child(div().text_color(muted).child(total.to_string()));
        let mut list = div()
            .id(SharedString::from(format!("lane-list:{}", column.title())))
            .track_scroll(&self.lanes[at])
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .px_2()
            .pb_2()
            .children(cards.iter().map(|card| self.tile(card, cx)));
        if cards.is_empty() {
            list = list.child(div().py_3().text_center().text_color(muted).child("—"));
        }
        if column == Column::Done && total > DONE_SHOWN && cards.len() == DONE_SHOWN {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("The newest {DONE_SHOWN}; filter to find others.")),
            );
        }
        div()
            .id(SharedString::from(format!("lane:{}", column.title())))
            .test_support()
            .flex_1()
            .min_w(px(170.))
            .h_full()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .bg(panel)
            .drag_over::<Dragged>(move |style, _, _, _| style.bg(drop))
            .on_drop(cx.listener(move |this, dragged: &Dragged, window, cx| {
                this.drop_card(&dragged.id, column, window, cx);
            }))
            .child(head)
            .child(list)
            .into_any_element()
    }

    fn tile(&self, card: &Card, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (background, border, ring, muted, drop) = (
            theme.background,
            theme.border,
            theme.ring,
            theme.muted_foreground,
            theme.drop_target,
        );
        let cursor = self.cursor.as_deref() == Some(card.id.as_str());
        let attached = self.snapshot.as_ref().map_or(0, |s| {
            s.workspace
                .files
                .iter()
                .filter(|(owner, ..)| owner == &card.id)
                .count()
        });
        let top = match (&card.repo, kind(&card.kind)) {
            (Some(repo), _) => div()
                .truncate()
                .text_xs()
                .font_family("Menlo")
                .text_color(muted)
                .child(repo.clone())
                .into_any_element(),
            (None, Some(_)) => div().into_any_element(),
            (None, None) => brand::badge(Tone::Warn, IconName::TriangleAlert, "No repository", cx)
                .into_any_element(),
        };
        let mut badges = div().flex().flex_wrap().gap_1();
        if let Some((icon, tone, name)) = kind(&card.kind) {
            badges = badges.child(brand::badge(tone, icon, name, cx));
        }
        if card.blocked.is_some() {
            badges = badges.child(brand::badge(
                Tone::Bad,
                IconName::TriangleAlert,
                "Blocked",
                cx,
            ));
        }
        if let Some(pool) = &card.pool {
            badges = badges.child(brand::badge(Tone::Info, IconName::Server, pool.clone(), cx));
        }
        if card.patch.is_some() {
            badges = badges.child(brand::badge(Tone::Ok, IconName::FileDiff, "Patch", cx));
        }
        if let Some(standing) = &card.standing {
            badges = badges.child(state_badge(standing, cx));
        }
        if let Some(pull) = &card.pull {
            badges = badges.child(state_badge(&pull.stage, cx));
        }
        if let Some(issue) = &card.issue {
            badges = badges.child(brand::badge(
                Tone::Neutral,
                IconName::CircleDot,
                format!("#{}", issue.number),
                cx,
            ));
        }
        if attached > 0 {
            badges = badges.child(brand::badge(
                Tone::Neutral,
                IconName::Paperclip,
                attached.to_string(),
                cx,
            ));
        }
        let unread = card
            .messages
            .len()
            .saturating_sub(usize::try_from(card.delivered).unwrap_or(0));
        if unread > 0 {
            badges = badges.child(brand::badge(
                Tone::Warn,
                IconName::MessageSquare,
                unread.to_string(),
                cx,
            ));
        }
        let id = card.id.clone();
        let (click, files) = (id.clone(), id.clone());
        let dragged = Dragged {
            id: id.clone(),
            title: card.title.clone().into(),
        };
        div()
            .id(SharedString::from(format!("card:{id}")))
            .test_support()
            .aria_label(card.title.clone())
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded(px(8.))
            .bg(background)
            .border_1()
            .border_color(if cursor { ring } else { border })
            .cursor_pointer()
            .hover(move |style| style.border_color(ring))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.focus_board(window, cx);
                this.choose(&click, window, cx);
            }))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.attach_files(files.clone(), paths.paths().to_vec(), window, cx);
            }))
            .child(top)
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(card.title.clone()),
            )
            .child(badges)
            .when(card.updated > 0, |tile| {
                tile.child(div().text_xs().text_color(muted).child(ago(card.updated)))
            })
            .into_any_element()
    }
}
