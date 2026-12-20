//! Native Bookmarks page backed by Kamio Links tables.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::{
    ClipboardItem, Context, Entity, EventEmitter, FontWeight, PromptLevel, Render, SharedString,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::{Client, Error, FetchAll, LinkRow, Table};

pub enum Action {
    Close,
    OpenKamio(String),
    SignInBrowser,
    InsertLink { title: String, url: String },
}

pub struct Bookmarks {
    client: Option<Client>,
    tables: Vec<Table>,
    etag: Option<String>,
    selected: Option<String>,
    filter: Option<Entity<InputState>>,
    filter_text: String,
    new_table: Option<Entity<InputState>>,
    new_url: Option<Entity<InputState>>,
    new_title: Option<Entity<InputState>>,
    token: Option<Entity<InputState>>,
    signed_out: bool,
    busy: Option<&'static str>,
    problem: Option<SharedString>,
    _subs: Vec<gpui_kit::Subscription>,
}

impl EventEmitter<Action> for Bookmarks {}

impl Bookmarks {
    pub fn new(client: Option<Client>) -> Self {
        let cached = client.as_ref().and_then(Client::load_links_cache);
        let (tables, etag) = match cached {
            Some(c) => (c.tables, c.etag),
            None => (Vec::new(), None),
        };
        let selected = tables.first().map(|t| t.meta.id.clone());
        Self {
            client,
            tables,
            etag,
            selected,
            filter: None,
            filter_text: String::new(),
            new_table: None,
            new_url: None,
            new_title: None,
            token: None,
            signed_out: false,
            busy: None,
            problem: None,
            _subs: Vec::new(),
        }
    }

    pub fn set_client(&mut self, client: Option<Client>, cx: &mut Context<Self>) {
        self.client = client;
        self.etag = None;
        self.signed_out = false;
        self.problem = None;
        if let Some(c) = self.client.as_ref().and_then(Client::load_links_cache) {
            self.tables = c.tables;
            self.etag = c.etag;
            self.selected = self.tables.first().map(|t| t.meta.id.clone());
        } else {
            self.tables.clear();
            self.selected = None;
        }
        cx.notify();
    }

    pub fn select_table(&mut self, table_id: Option<String>, cx: &mut Context<Self>) {
        if let Some(id) = table_id {
            self.selected = Some(id);
            cx.notify();
        }
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.is_some() {
            return;
        }
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter links…"));
        let sub = cx.subscribe(&filter, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_text = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        let new_table = cx.new(|cx| InputState::new(window, cx).placeholder("New list name"));
        let new_url = cx.new(|cx| InputState::new(window, cx).placeholder("https://…"));
        let new_title = cx.new(|cx| InputState::new(window, cx).placeholder("Title (optional)"));
        self.filter = Some(filter);
        self.new_table = Some(new_table);
        self.new_url = Some(new_url);
        self.new_title = Some(new_title);
        self._subs.push(sub);
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            self.problem = Some("Kamio session storage is unavailable.".into());
            return cx.notify();
        };
        let etag = self.etag.clone();
        self.busy = Some("Refreshing…");
        self.problem = None;
        cx.notify();
        let job = cx
            .background_executor()
            .spawn(async move { client.links_all(etag.as_deref()) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = job.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match outcome {
                    Ok(FetchAll::NotModified) => {
                        this.signed_out = false;
                        this.token = None;
                    }
                    Ok(FetchAll::Updated { tables, etag }) => {
                        this.signed_out = false;
                        this.token = None;
                        if let Some(c) = &this.client {
                            let _ = c.save_links_cache(&tables, etag.as_deref());
                        }
                        this.etag = etag;
                        this.tables = tables;
                        this.keep_valid_selection();
                    }
                    Err(Error::SignedOut) => {
                        this.signed_out = true;
                        this.ensure_token_input(window, cx);
                    }
                    Err(error) => {
                        this.problem = Some(error.to_string().into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn keep_valid_selection(&mut self) {
        if let Some(sel) = &self.selected
            && self.tables.iter().any(|t| &t.meta.id == sel)
        {
            return;
        }
        self.selected = self.tables.first().map(|t| t.meta.id.clone());
    }

    fn ensure_token_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.token.is_none() {
            self.token = Some(cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Kamio login token")
            }));
        }
    }

    fn sign_in_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(token_input) = self.token.clone() else {
            return;
        };
        let value = token_input.read(cx).value().to_string();
        let Some(client) = self.client.clone() else {
            return;
        };
        self.busy = Some("Signing in…");
        self.problem = None;
        cx.notify();
        let job = cx
            .background_executor()
            .spawn(async move { client.sign_in(&value) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(_) => {
                        this.signed_out = false;
                        this.token = None;
                        this.etag = None;
                        this.refresh(window, cx);
                    }
                    Err(err) => this.problem = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn create_table(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.new_table.clone() else {
            return;
        };
        let name = input.read(cx).value().trim().to_string();
        if name.is_empty() || self.busy.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.busy = Some("Creating…");
        self.problem = None;
        cx.notify();
        let job = cx
            .background_executor()
            .spawn(async move { client.links_create_table(&name) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(summary) => {
                        input.update(cx, |state, cx| state.set_value("", window, cx));
                        this.selected = Some(summary.id.clone());
                        this.etag = None;
                        this.tables.push(Table {
                            meta: summary,
                            rows: Vec::new(),
                        });
                        this.refresh(window, cx);
                    }
                    Err(err) => this.problem = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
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
            this.update_in(cx, |this, _, cx| {
                let Some(client) = this.client.clone() else {
                    return;
                };
                this.busy = Some("Deleting…");
                this.problem = None;
                cx.notify();
                let table_id = id.clone();
                let job = cx
                    .background_executor()
                    .spawn(async move { client.links_delete_table(&table_id, revision) });
                cx.spawn(async move |this, cx| {
                    let result = job.await;
                    this.update(cx, |this, cx| {
                        this.busy = None;
                        match result {
                            Ok(()) => {
                                this.tables.retain(|t| t.meta.id != id);
                                this.etag = None;
                                this.keep_valid_selection();
                                if let Some(c) = &this.client {
                                    let _ = c.save_links_cache(&this.tables, None);
                                }
                            }
                            Err(err) => this.problem = Some(err.to_string().into()),
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            })
            .ok();
        })
        .detach();
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(url_input) = self.new_url.clone() else {
            return;
        };
        let Some(title_input) = self.new_title.clone() else {
            return;
        };
        let url = url_input.read(cx).value().trim().to_string();
        if url.is_empty() || self.busy.is_some() {
            return;
        }
        let title_raw = title_input.read(cx).value().trim().to_string();
        let title = if title_raw.is_empty() {
            url.clone()
        } else {
            title_raw
        };
        let Some(table) = self.active_table() else {
            return;
        };
        let (table_id, rev) = (table.meta.id.clone(), table.meta.revision);
        let Some(client) = self.client.clone() else {
            return;
        };
        let row = LinkRow {
            title,
            target: url,
            created: now_ms(),
            ..LinkRow::default()
        };
        self.busy = Some("Adding…");
        self.problem = None;
        cx.notify();
        let job = cx
            .background_executor()
            .spawn(async move { client.links_add_row(&table_id, &row, Some(rev), true) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(updated) => {
                        url_input.update(cx, |state, cx| state.set_value("", window, cx));
                        title_input.update(cx, |state, cx| state.set_value("", window, cx));
                        this.replace_table(updated);
                    }
                    Err(err) => this.problem = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn delete_row(
        &mut self,
        table_id: String,
        revision: i64,
        row: LinkRow,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.busy = Some("Removing…");
        self.problem = None;
        cx.notify();
        let created = (row.created > 0).then_some(row.created);
        let job = cx.background_executor().spawn(async move {
            client.links_delete_row(&table_id, &row.target, created, Some(revision))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(updated) => this.replace_table(updated),
                    Err(err) => this.problem = Some(err.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn replace_table(&mut self, updated: Table) {
        if let Some(slot) = self
            .tables
            .iter_mut()
            .find(|t| t.meta.id == updated.meta.id)
        {
            *slot = updated;
        } else {
            self.tables.push(updated);
        }
        self.etag = None;
        if let Some(c) = &self.client {
            let _ = c.save_links_cache(&self.tables, None);
        }
    }

    fn active_table(&self) -> Option<&Table> {
        let id = self.selected.as_deref()?;
        self.tables.iter().find(|t| t.meta.id == id)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

impl Render for Bookmarks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_inputs(window, cx);
        let theme = cx.theme();
        let (border, muted, danger, accent) = (
            theme.border,
            theme.muted_foreground,
            theme.danger,
            theme.sidebar_accent,
        );
        let busy = self.busy.is_some();

        let header = div()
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
                        let path = this
                            .selected
                            .as_deref()
                            .map_or_else(|| "/links".into(), |id| format!("/links?table={id}"));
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
            );

        let mut root = div()
            .id("bookmarks-page")
            .size_full()
            .flex()
            .flex_col()
            .text_sm()
            .child(header);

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
            let mut auth_bar = div()
                .px_5()
                .py_3()
                .flex()
                .flex_wrap()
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
                );
            if let Some(token) = &self.token {
                auth_bar = auth_bar
                    .child(div().w(px(220.)).child(Input::new(token).small()))
                    .child(
                        Button::new("bookmarks-signin-token")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label("Use Token")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.sign_in_token(window, cx)),
                            ),
                    );
            }
            root = root.child(auth_bar);
        }

        // Left pane: list of tables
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
            .gap_1();
        if let Some(input) = &self.new_table {
            left = left.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pb_2()
                    .child(div().flex_1().min_w_0().child(Input::new(input).small()))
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
        }
        if self.tables.is_empty() {
            left = left.child(
                div()
                    .py_2()
                    .text_xs()
                    .text_color(muted)
                    .child("No bookmark lists yet."),
            );
        }
        for table in &self.tables {
            let id = table.meta.id.clone();
            let active = self.selected.as_deref() == Some(id.as_str());
            let label = format!("{} ({})", table.meta.name, table.rows.len());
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
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(id.clone());
                        cx.notify();
                    })),
            );
        }

        // Right pane: active table rows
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
            let table_id = table.meta.id.clone();
            let rev = table.meta.revision;
            right = right.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} · rev {}", table.meta.name, rev)),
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
            );
            if let (Some(url_in), Some(title_in)) = (&self.new_url, &self.new_title) {
                right = right.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.))
                                .child(Input::new(url_in).small()),
                        )
                        .child(div().w(px(160.)).child(Input::new(title_in).small()))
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
                );
            }
            if let Some(filter) = &self.filter {
                right = right.child(Input::new(filter).small());
            }
            let needle = self.filter_text.trim().to_ascii_lowercase();
            let matching: Vec<&LinkRow> = table
                .rows
                .iter()
                .filter(|row| {
                    needle.is_empty()
                        || row.title.to_ascii_lowercase().contains(&needle)
                        || row.target.to_ascii_lowercase().contains(&needle)
                        || row
                            .tags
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
                let open_target = row
                    .public_path
                    .as_deref()
                    .and_then(|p| self.client.as_ref().map(|c| format!("{}{p}", c.server())))
                    .unwrap_or_else(|| row.target.clone());
                let copy_target = open_target.clone();
                let insert_title = title.clone();
                let insert_url = open_target.clone();
                let del_row = row.clone();
                let del_table = table.meta.id.clone();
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
                        .child(
                            Button::new(format!("bm-open:{idx}"))
                                .xsmall()
                                .ghost()
                                .label("Open")
                                .on_click(move |_, _, cx| cx.open_url(&open_target)),
                        )
                        .child(
                            Button::new(format!("bm-insert:{idx}"))
                                .xsmall()
                                .ghost()
                                .label("Insert")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(Action::InsertLink {
                                        title: insert_title.clone(),
                                        url: insert_url.clone(),
                                    });
                                })),
                        )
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
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.delete_row(del_table.clone(), rev, del_row.clone(), cx);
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
