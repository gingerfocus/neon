//! Inbox revisions and the current account's static uploads.
use crate::sidebar::inbox_meta;
use gpui_kit::{
    ClipboardItem, Context, Entity, EventEmitter, FontWeight, PromptLevel, Render, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::{Client, Error, Published};
use neon_vault::{Address, InboxItem, NotePath, Publication, Revision, Vault, page};
use std::{
    collections::{HashMap, HashSet},
    time::SystemTime,
};

pub enum Action {
    Open(NotePath),
    Close,
    Changed,
}

struct Item {
    inbox: InboxItem,
    revision: Result<Option<Revision>, String>,
}

#[derive(Default)]
struct Local {
    items: Vec<Item>,
    records: Vec<Publication>,
    errors: Vec<String>,
}

impl Local {
    fn read(vault: &Vault) -> Self {
        let mut local = Self::default();
        match vault.publications() {
            Ok(records) => local.records = records,
            Err(error) => local
                .errors
                .push(format!("Cannot read publication history: {error}")),
        }
        match vault.inbox() {
            Ok(items) => {
                for inbox in items {
                    let revision = inbox
                        .path
                        .is_html()
                        .then(|| {
                            vault
                                .read(&inbox.path)
                                .map(|file| Revision::of(page(&file.text)))
                                .map_err(|e| e.to_string())
                        })
                        .transpose();
                    local.items.push(Item { inbox, revision });
                }
            }
            Err(error) => local.errors.push(format!("Cannot read inbox: {error}")),
        }
        local
    }
}

fn status(history: &[&Address], revision: &Revision, live: Option<&HashSet<&str>>) -> &'static str {
    if history.is_empty() {
        return "Local only";
    }
    let Some(live) = live else {
        return "Unverified";
    };
    let mut state = "Missing on Kamio";
    for record in history {
        if live.contains(record.name.as_str()) {
            if record.text == *revision {
                return "Published";
            }
            state = "Changed";
        }
    }
    state
}

#[derive(Clone, Copy)]
enum Operation {
    Refresh,
    SignIn,
    Update,
}

pub struct Publications {
    vault: Vault,
    client: Option<Client>,
    local: Local,
    loading: Option<gpui_kit::Task<()>>,
    remote: Option<Vec<Published>>,
    problem: Option<String>,
    busy: Option<&'static str>,
    token: Option<Entity<InputState>>,
}

impl EventEmitter<Action> for Publications {}

impl Publications {
    pub fn new(vault: Vault) -> Self {
        Self {
            vault,
            client: if cfg!(test) {
                None
            } else {
                Client::for_server(None)
            },
            local: Local::default(),
            loading: None,
            remote: None,
            problem: None,
            busy: None,
            token: None,
        }
    }

    pub fn set_client(&mut self, client: Option<Client>, cx: &mut Context<Self>) {
        self.client = client;
        self.remote = None;
        self.problem = None;
        cx.notify();
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_local(cx);
        self.run(Operation::Refresh, |_| Ok(()), window, cx);
    }

    pub fn load_local(&mut self, cx: &mut Context<Self>) {
        let vault = self.vault.clone();
        let job = cx
            .background_executor()
            .spawn(async move { Local::read(&vault) });
        self.loading = Some(cx.spawn(async move |this, cx| {
            let local = job.await;
            this.update(cx, |this, cx| {
                this.loading = None;
                this.local = local;
                cx.notify();
            })
            .ok();
        }));
    }

    fn run(
        &mut self,
        operation: Operation,
        change: impl FnOnce(&Client) -> Result<(), String> + Send + 'static,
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
        self.busy = Some(match operation {
            Operation::Refresh => "Refreshing…",
            Operation::SignIn => "Signing in…",
            Operation::Update => "Updating…",
        });
        self.problem = None;
        self.token = None;
        cx.notify();
        let job = cx.background_executor().spawn(async move {
            let result = change(&client);
            (result, client.list())
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, remote) = job.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = None;
                this.problem = result.err();
                if matches!(operation, Operation::Update) {
                    this.load_local(cx);
                    cx.emit(Action::Changed);
                }
                match remote {
                    Ok(rows) => this.remote = Some(rows),
                    Err(error) => {
                        this.remote = None;
                        if matches!(error, Error::SignedOut) {
                            this.token = Some(cx.new(|cx| {
                                InputState::new(window, cx)
                                    .masked(true)
                                    .placeholder("Kamio login token")
                            }));
                        }
                        this.problem
                            .get_or_insert_with(|| format!("Cannot list uploads: {error}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn confirm(
        &mut self,
        title: String,
        detail: &'static str,
        label: &'static str,
        change: impl FnOnce(&Client) -> Result<(), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(detail),
            &["Cancel", label],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                this.update_in(cx, |this, window, cx| {
                    this.run(Operation::Update, change, window, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn publish(
        &mut self,
        path: NotePath,
        revision: Revision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vault = self.vault.clone();
        self.confirm(
            format!("Publish “{}” to Kamio?", path.name()),
            "Anyone with the link can read this page. Older versions stay online.",
            "Publish",
            move |client| {
                let file = vault.read(&path).map_err(|e| e.to_string())?;
                let html = page(&file.text);
                if Revision::of(html) != revision {
                    return Err("The page changed. Review it before publishing.".into());
                }
                let blob = client.publish(html).map_err(|e| e.to_string())?;
                vault
                    .keep_address(
                        &path,
                        Address {
                            name: blob.filename,
                            url: blob.url,
                            text: revision,
                        },
                    )
                    .map_err(|e| format!("Published, but could not save the address: {e}"))
            },
            window,
            cx,
        );
    }

    fn remove(&mut self, blob: Published, window: &mut Window, cx: &mut Context<Self>) {
        let vault = self.vault.clone();
        self.confirm(
            format!("Remove {} from Kamio?", blob.filename),
            "This removes the upload for all pages sharing it in this account. Other copies may keep the URL live. Local files stay intact.",
            "Remove",
            move |client| {
                client.remove(&blob).map_err(|e| e.to_string())?;
                vault.drop_address(&blob.filename)
                    .map_err(|e| format!("Removed, but could not update publication history: {e}"))
            },
            window,
            cx,
        );
    }
}

impl Render for Publications {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, danger) = (theme.border, theme.muted_foreground, theme.danger);
        let busy = self.busy.is_some();
        let row = || {
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .py_3()
                .border_b_1()
                .border_color(border)
        };
        let title = |text: String| {
            div()
                .flex_1()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let info = |name: String, detail: String| {
            div()
                .flex_1()
                .min_w(px(145.))
                .child(div().truncate().child(name))
                .child(div().text_xs().text_color(muted).child(detail))
        };
        let mut view = div()
            .id("publication-page")
            .size_full()
            .overflow_y_scroll()
            .p_5()
            .text_sm()
            .child(
                row()
                    .child(title("Publications".into()))
                    .child(
                        Button::new("refresh")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label(self.busy.unwrap_or("Refresh"))
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    )
                    .child(
                        Button::new("done")
                            .small()
                            .ghost()
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::Close))),
                    ),
            );
        for message in self.problem.iter().chain(&self.local.errors) {
            view = view.child(div().pt_3().text_color(danger).child(message.clone()));
        }
        if let Some(token) = &self.token {
            let field = token.clone();
            view = view.child(
                row()
                    .child(div().w(px(210.)).child(Input::new(token).small()))
                    .child(
                        Button::new("sign-in")
                            .small()
                            .primary()
                            .label("Sign In")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let value = field.read(cx).value().to_string();
                                this.run(
                                    Operation::SignIn,
                                    move |client| {
                                        client
                                            .sign_in(&value)
                                            .map(|_| ())
                                            .map_err(|e| e.to_string())
                                    },
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("account")
                            .small()
                            .ghost()
                            .label("Get Token")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let url = this.client.as_ref().map_or_else(
                                    || format!("{}/account", neon_kamio::SERVER),
                                    Client::account_page,
                                );
                                cx.open_url(&url);
                            })),
                    ),
            );
        }
        let live = self.remote.as_ref().map(|rows| {
            rows.iter()
                .map(|b| b.filename.as_str())
                .collect::<HashSet<_>>()
        });
        view = view.child(
            div()
                .pt_5()
                .child(title(format!("Inbox · {}", self.local.items.len()))),
        );
        let now = SystemTime::now();
        for item in &self.local.items {
            let path = item.inbox.path.clone();
            let open = path.clone();
            let (state, revision) = match &item.revision {
                Ok(None) => ("Markdown · Local only", None),
                Err(_) => ("Unreadable", None),
                Ok(Some(rev)) => {
                    let history = Publication::for_page(&self.local.records, &path, rev);
                    let state = if self.local.errors.is_empty() {
                        status(&history, rev, live.as_ref())
                    } else {
                        "Unknown"
                    };
                    (state, Some(rev.clone()))
                }
            };
            let mut line = row()
                .child(info(
                    path.name().into(),
                    format!("{state} · {}", inbox_meta(&item.inbox, now)),
                ))
                .child(
                    Button::new(format!("open:{path}"))
                        .small()
                        .ghost()
                        .label("Open")
                        .on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(Action::Open(open.clone()))),
                        ),
                );
            if let Some(revision) = revision
                && state != "Published"
            {
                line = line.child(
                    Button::new(format!("publish:{path}"))
                        .small()
                        .outline()
                        .label("Publish")
                        .disabled(busy || live.is_none() || !self.local.errors.is_empty())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.publish(path.clone(), revision.clone(), window, cx)
                        })),
                );
            }
            view = view.child(line);
        }
        if self.loading.is_some() && self.local.items.is_empty() {
            view = view.child(div().py_3().text_color(muted).child("Reading inbox…"));
        } else if self.local.items.is_empty() && self.local.errors.is_empty() {
            view = view.child(div().py_3().text_color(muted).child("No inbox items."));
        }
        view = view.child(div().pt_5().child(title(self.remote.as_ref().map_or_else(
            || "Kamio uploads".into(),
            |rows| format!("Kamio uploads · {}", rows.len()),
        ))));
        if let Some(rows) = &self.remote {
            if rows.is_empty() {
                view = view.child(
                    div()
                        .py_3()
                        .text_color(muted)
                        .child("No uploads on this account."),
                );
            }
            let revisions: HashMap<_, _> = self
                .local
                .items
                .iter()
                .filter_map(|item| {
                    Some((
                        item.inbox.path.as_str(),
                        item.revision.as_ref().ok()?.as_ref()?,
                    ))
                })
                .collect();
            let mut sources = HashMap::<&str, Vec<String>>::new();
            for record in &self.local.records {
                let source = match &record.page {
                    None => "Deleted source".into(),
                    Some(path) => match revisions.get(path.as_str()) {
                        Some(current) if **current == record.address.text => {
                            format!("{path} · Current")
                        }
                        Some(_) => format!("{path} · Older version"),
                        None => path.to_string(),
                    },
                };
                sources
                    .entry(&record.address.name)
                    .or_default()
                    .push(source);
            }
            for blob in rows {
                let detail = sources.get(blob.filename.as_str()).map_or_else(
                    || "No matching vault record".into(),
                    |paths| paths.join(", "),
                );
                let (url, copy, remove) = (blob.url.clone(), blob.url.clone(), blob.clone());
                view = view.child(
                    row()
                        .child(info(blob.filename.clone(), detail))
                        .child(
                            Button::new(format!("view:{}", blob.filename))
                                .small()
                                .ghost()
                                .label("Open")
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                        .child(
                            Button::new(format!("copy:{}", blob.filename))
                                .small()
                                .outline()
                                .label("Copy Link")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                                }),
                        )
                        .child(
                            Button::new(format!("remove:{}", blob.filename))
                                .small()
                                .ghost()
                                .label("Remove")
                                .disabled(busy)
                                .text_color(danger)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.remove(remove.clone(), window, cx)
                                })),
                        ),
                );
            }
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn publish_copy_and_remove(cx: &mut gpui_kit::TestAppContext) {
        use crate::publish::tests::{PAGE, kamio};
        use gpui_kit::{base::Root, test::TestWindowExt as _};
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        let path = NotePath::new("Inbox/Report.html").unwrap();
        vault.create(&path, "<p>Report</p>").unwrap();
        let empty = "200 OK\n\n[]".to_string();
        let (server, served) = kamio(vec![
            empty.clone(),
            PAGE.into(),
            "200 OK\n\n[{\"filename\":\"abc.html\"}]".into(),
            "204 No Content".into(),
            empty,
        ]);
        let store = dir.path().join("client.json");
        std::fs::write(&store, format!(r#"{{"servers":{{"{server}":"session"}}}}"#)).unwrap();
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|_| {
                let mut page = Publications::new(vault.clone());
                page.client = Some(Client::new(&server, store));
                page
            });
            view.update(cx, |page, cx| page.refresh(window, cx));
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let click = |id: &'static str, cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(window.into(), |_, window, cx| {
                window.render_frame(cx);
                window.click(id, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        click("publish:Inbox/Report.html", cx);
        cx.simulate_prompt_answer("Publish");
        cx.run_until_parked();
        assert_eq!(vault.publications().unwrap().len(), 1);
        click("copy:abc.html", cx);
        let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.unwrap(), format!("{server}/blob/abc.html"));
        click("remove:abc.html", cx);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(vault.publications().unwrap().len(), 1);
        click("remove:abc.html", cx);
        cx.simulate_prompt_answer("Remove");
        cx.run_until_parked();
        assert!(vault.publications().unwrap().is_empty());
        assert_eq!(vault.read(&path).unwrap().text, "<p>Report</p>");
        let requests = served.join().unwrap();
        assert!(requests[1].ends_with("<p>Report</p>"));
        assert!(requests[3].starts_with("DELETE /api/v1/priv/blobs/abc.html "));
    }

    #[test]
    fn only_versions_in_the_account_count_as_published() {
        let old = Address {
            name: "old.html".into(),
            url: String::new(),
            text: Revision::of("old"),
        };
        let new = Address {
            name: "new.html".into(),
            url: String::new(),
            text: Revision::of("new"),
        };
        let history = [&old, &new];
        let live = HashSet::from(["old.html"]);
        assert_eq!(status(&[], &new.text, Some(&live)), "Local only");
        assert_eq!(status(&history, &new.text, None), "Unverified");
        assert_eq!(status(&history, &new.text, Some(&live)), "Changed");
        assert_eq!(status(&history, &old.text, Some(&live)), "Published");
        assert_eq!(
            status(&history, &new.text, Some(&HashSet::new())),
            "Missing on Kamio"
        );
    }
}
