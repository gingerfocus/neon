//! Native Bookmarks page backed by Kamio Links tables.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::{
    ClipboardItem, Context, Entity, EventEmitter, FontWeight, PromptLevel, Render, SharedString,
    Subscription, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::{Client, Error, LinkRow, Table};

pub enum Action {
    Close,
    OpenKamio(String),
    SignInBrowser,
}

pub struct Bookmarks {
    client: Option<Client>,
    /// Incremented whenever the client changes so late replies are discarded.
    generation: u64,
    tables: Vec<Table>,
    selected: Option<String>,
    filter: Entity<InputState>,
    filter_text: String,
    new_table: Entity<InputState>,
    new_url: Entity<InputState>,
    new_title: Entity<InputState>,
    signed_out: bool,
    busy: Option<&'static str>,
    problem: Option<SharedString>,
    _sub: Subscription,
}

impl EventEmitter<Action> for Bookmarks {}

impl Bookmarks {
    pub fn new(client: Option<Client>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter links…"));
        let _sub = cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_text = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        Self {
            client,
            generation: 0,
            tables: Vec::new(),
            selected: None,
            filter,
            filter_text: String::new(),
            new_table: cx.new(|cx| InputState::new(window, cx).placeholder("New list name")),
            new_url: cx.new(|cx| InputState::new(window, cx).placeholder("https://…")),
            new_title: cx.new(|cx| InputState::new(window, cx).placeholder("Title (optional)")),
            signed_out: false,
            busy: None,
            problem: None,
            _sub,
        }
    }

    pub fn set_client(&mut self, client: Option<Client>, cx: &mut Context<Self>) {
        self.client = client;
        self.generation += 1;
        self.busy = None;
        self.tables.clear();
        self.selected = None;
        self.signed_out = false;
        self.problem = None;
        cx.notify();
    }

    pub fn select_table(&mut self, table_id: Option<String>, cx: &mut Context<Self>) {
        if let Some(id) = table_id {
            self.selected = Some(id);
            cx.notify();
        }
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            "Refreshing…",
            |client| client.links_all(),
            |this, tables, _, _| {
                this.tables = tables;
                this.keep_valid_selection();
            },
            window,
            cx,
        );
    }

    fn run<T: Send + 'static>(
        &mut self,
        label: &'static str,
        ask: impl FnOnce(&Client) -> Result<T, Error> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            self.problem = Some("Kamio session storage is unavailable.".into());
            return cx.notify();
        };
        let generation = self.generation;
        self.busy = Some(label);
        self.problem = None;
        cx.notify();
        let job = cx.background_executor().spawn(async move { ask(&client) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = None;
                match result {
                    Ok(value) => {
                        this.signed_out = false;
                        done(this, value, window, cx);
                    }
                    Err(Error::SignedOut) => this.signed_out = true,
                    Err(err) => this.problem = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn create_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_table.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        let input = self.new_table.clone();
        self.run(
            "Creating…",
            move |client| client.links_create_table(&name),
            move |this, table, window, cx| {
                input.update(cx, |s, cx| s.set_value("", window, cx));
                this.selected = Some(table.id.clone());
                this.tables.push(table);
            },
            window,
            cx,
        );
    }

    fn delete_table(
        &mut self,
        id: String,
        revision: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            "Delete this Kamio bookmark list?",
            Some("This removes the list and all its links from Kamio."),
            &["Cancel", "Delete"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(1) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                let table_id = id.clone();
                this.run(
                    "Deleting…",
                    move |client| client.links_delete_table(&table_id, revision),
                    move |this, (), _, _| {
                        this.tables.retain(|t| t.id != id);
                        this.keep_valid_selection();
                    },
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.new_url.read(cx).value().trim().to_string();
        if url.is_empty() {
            return;
        }
        let Some(table_id) = self.selected.clone() else {
            return;
        };
        let title_raw = self.new_title.read(cx).value().trim().to_string();
        let row = LinkRow {
            title: if title_raw.is_empty() {
                url.clone()
            } else {
                title_raw
            },
            target: url,
            created: now_ms(),
            ..LinkRow::default()
        };
        let (url_in, title_in) = (self.new_url.clone(), self.new_title.clone());
        self.run(
            "Adding…",
            move |client| client.links_add_row(&table_id, &row, true),
            move |this, updated, window, cx| {
                url_in.update(cx, |s, cx| s.set_value("", window, cx));
                title_in.update(cx, |s, cx| s.set_value("", window, cx));
                this.replace_table(updated);
            },
            window,
            cx,
        );
    }

    fn delete_row(
        &mut self,
        table_id: String,
        row: LinkRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let created = (row.created > 0).then_some(row.created);
        self.run(
            "Removing…",
            move |client| client.links_delete_row(&table_id, &row.target, created),
            |this, updated, _, _| this.replace_table(updated),
            window,
            cx,
        );
    }

    fn keep_valid_selection(&mut self) {
        if self
            .selected
            .as_deref()
            .is_some_and(|sel| self.tables.iter().any(|t| t.id == sel))
        {
            return;
        }
        self.selected = self.tables.first().map(|t| t.id.clone());
    }

    fn replace_table(&mut self, updated: Table) {
        if let Some(slot) = self.tables.iter_mut().find(|t| t.id == updated.id) {
            *slot = updated;
        } else {
            self.tables.push(updated);
        }
    }

    fn active_table(&self) -> Option<&Table> {
        let id = self.selected.as_deref()?;
        self.tables.iter().find(|t| t.id == id)
    }
}

fn web_url(server: Option<&str>, row: &LinkRow) -> Option<String> {
    let candidate = row
        .public_path
        .as_deref()
        .and_then(|p| server.map(|s| format!("{s}{p}")))
        .unwrap_or_else(|| row.target.clone());
    (candidate.starts_with("https://") || candidate.starts_with("http://")).then_some(candidate)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

impl Render for Bookmarks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, danger, accent) = (
            theme.border,
            theme.muted_foreground,
            theme.danger,
            theme.sidebar_accent,
        );
        let busy = self.busy.is_some();
        let server = self.client.as_ref().map(|c| c.server());

        let mut root = div()
            .id("bookmarks-page")
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_3()
                    .px_5()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Bookmarks"),
                    )
                    .child(
                        Button::new("bookmarks-open-kamio")
                            .small()
                            .ghost()
                            .label("Open in Kamio")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let path = this.selected.as_deref().map_or_else(
                                    || "/links".into(),
                                    |id| format!("/links?table={id}"),
                                );
                                cx.emit(Action::OpenKamio(path));
                            })),
                    )
                    .child(
                        Button::new("bookmarks-refresh")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label(self.busy.unwrap_or("Refresh"))
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    )
                    .child(
                        Button::new("bookmarks-done")
                            .small()
                            .ghost()
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::Close))),
                    ),
            );

        if let Some(problem) = &self.problem {
            root = root.child(
                div()
                    .px_5()
                    .pt_3()
                    .text_color(danger)
                    .child(problem.clone()),
            );
        }
        if self.signed_out {
            root = root.child(
                div()
                    .px_5()
                    .py_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        Button::new("bookmarks-signin-browser")
                            .small()
                            .primary()
                            .label("Sign in with Browser")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::SignInBrowser))),
                    ),
            );
        }

        let mut left = div()
            .id("bookmarks-tables")
            .w(px(230.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .border_r_1()
            .border_color(border)
            .p_3()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pb_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.new_table).small()),
                    )
                    .child(
                        Button::new("bookmarks-create-table")
                            .xsmall()
                            .outline()
                            .disabled(busy)
                            .label("Add")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.create_table(window, cx)),
                            ),
                    ),
            );
        if self.tables.is_empty() {
            left = left.child(
                div()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child("No lists yet."),
            );
        }
        for table in &self.tables {
            let id = table.id.clone();
            let active = self.selected.as_deref() == Some(id.as_str());
            left = left.child(
                div()
                    .id(SharedString::from(format!("table:{id}")))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .when(active, |d| d.bg(accent))
                    .hover(|s| s.bg(accent))
                    .truncate()
                    .child(format!("{} ({})", table.name, table.rows.len()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(id.clone());
                        cx.notify();
                    })),
            );
        }

        let mut right = div()
            .id("bookmarks-rows")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_3();

        if let Some(table) = self.active_table().cloned() {
            let (table_id, rev) = (table.id.clone(), table.revision);
            right = right
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(table.name.clone()),
                        )
                        .child(
                            Button::new("bookmarks-delete-table")
                                .xsmall()
                                .ghost()
                                .text_color(danger)
                                .disabled(busy)
                                .label("Delete List")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.delete_table(table_id.clone(), rev, window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.))
                                .child(Input::new(&self.new_url).small()),
                        )
                        .child(div().w(px(160.)).child(Input::new(&self.new_title).small()))
                        .child(
                            Button::new("bookmarks-add-row")
                                .small()
                                .primary()
                                .disabled(busy)
                                .label("Add Link")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.add_row(window, cx)),
                                ),
                        ),
                )
                .child(Input::new(&self.filter).small());

            let needle = self.filter_text.trim().to_ascii_lowercase();
            let matching: Vec<&LinkRow> = table
                .rows
                .iter()
                .filter(|r| {
                    needle.is_empty()
                        || r.title.to_ascii_lowercase().contains(&needle)
                        || r.target.to_ascii_lowercase().contains(&needle)
                        || r.tags
                            .iter()
                            .any(|t| t.to_ascii_lowercase().contains(&needle))
                })
                .collect();
            if matching.is_empty() {
                right = right.child(
                    div()
                        .py_3()
                        .text_color(muted)
                        .child("No matching bookmarks."),
                );
            }
            for (idx, row) in matching.into_iter().enumerate() {
                let title = if row.title.is_empty() {
                    row.target.clone()
                } else {
                    row.title.clone()
                };
                let safe_url = web_url(server, row);
                let copy_target = safe_url.clone().unwrap_or_else(|| row.target.clone());
                let (del_table, del_row) = (table.id.clone(), row.clone());
                let meta_line = if row.tags.is_empty() {
                    row.target.clone()
                } else {
                    format!("{} · {}", row.target, row.tags.join(", "))
                };
                right = right.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .py_2()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .child(div().truncate().child(title))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .truncate()
                                        .child(meta_line),
                                ),
                        )
                        .when_some(safe_url, |d, url| {
                            d.child(
                                Button::new(format!("bm-open:{idx}"))
                                    .xsmall()
                                    .ghost()
                                    .label("Open")
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                        })
                        .child(
                            Button::new(format!("bm-copy:{idx}"))
                                .xsmall()
                                .outline()
                                .label("Copy")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_target.clone(),
                                    ));
                                }),
                        )
                        .child(
                            Button::new(format!("bm-del:{idx}"))
                                .xsmall()
                                .ghost()
                                .text_color(danger)
                                .disabled(busy)
                                .label("Delete")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.delete_row(del_table.clone(), del_row.clone(), window, cx);
                                })),
                        ),
                );
            }
        } else {
            right = right.child(
                div()
                    .py_3()
                    .text_color(muted)
                    .child("Select or create a Kamio bookmark list."),
            );
        }

        root.child(div().flex_1().min_h_0().flex().child(left).child(right))
    }
}
