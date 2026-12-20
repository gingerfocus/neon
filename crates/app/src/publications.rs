//! Inbox revisions, the current account's public uploads, and the private copies of
//! what agents put in the inbox.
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
use neon_kamio::{Audience, Client, Error, Published};
use neon_vault::{
    Address, InboxItem, NotePath, PrivateCopy, PrivateRecord, Publication, Revision, Vault,
    document, page,
};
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
    /// Its latest private copy, and whether that has the text of now.
    private: Option<(PrivateCopy, bool)>,
}

#[derive(Default)]
struct Local {
    items: Vec<Item>,
    records: Vec<Publication>,
    copies: Vec<PrivateRecord>,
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
        match vault.private_records() {
            Ok(copies) => local.copies = copies,
            Err(error) => local
                .errors
                .push(format!("Cannot read the list of private copies: {error}")),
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
                    let private = (!local.copies.is_empty())
                        .then(|| latest_copy(vault, &local.copies, &inbox.path))
                        .flatten();
                    local.items.push(Item {
                        inbox,
                        revision,
                        private,
                    });
                }
            }
            Err(error) => local.errors.push(format!("Cannot read inbox: {error}")),
        }
        local
    }
}

fn latest_copy(
    vault: &Vault,
    records: &[PrivateRecord],
    path: &NotePath,
) -> Option<(PrivateCopy, bool)> {
    let note = vault.read(path).ok()?;
    let now = Revision::of(document(path, &note.text));
    let copy = vault.private_copies_among(records, path, &now).pop()?;
    let current = copy.text == now;
    Some((copy, current))
}

/// Who can open each private copy that was looked for, by its id. `None` if it is gone.
type Audiences = HashMap<String, Option<Audience>>;

/// What became of a private copy. Only a copy that Kamio was asked about is called
/// private, since its owner can share it there.
fn private_status(copy: &PrivateCopy, current: bool, seen: &Audiences) -> &'static str {
    match seen.get(&copy.id) {
        Some(Some(Audience::Owner)) if current => "Private on Kamio",
        Some(Some(Audience::Owner)) => "Private on Kamio, older version",
        Some(Some(Audience::Organization)) => "Shared with your organization on Kamio",
        Some(Some(Audience::Public)) => "Made public on Kamio",
        Some(None) => "Private copy missing on Kamio",
        Some(Some(Audience::Unknown)) | None => "Private copy, unverified",
    }
}

/// Asks who can open the remembered copies on this server. It asks nothing if there
/// are none.
fn audiences(client: &Client, copies: &[PrivateRecord]) -> Result<Audiences, Error> {
    let here: Vec<_> = copies
        .iter()
        .map(|record| &record.copy)
        .filter(|copy| copy.server == client.server())
        .collect();
    if here.is_empty() {
        return Ok(Audiences::new());
    }
    let files: HashMap<_, _> = client
        .links_files()?
        .iter()
        .map(|file| (file.id.clone(), file.audience()))
        .collect();
    Ok(here
        .into_iter()
        .map(|copy| (copy.id.clone(), files.get(&copy.id).copied()))
        .collect())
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
    seen: Audiences,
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
            seen: Audiences::new(),
            problem: None,
            busy: None,
            token: None,
        }
    }

    pub fn set_client(&mut self, client: Option<Client>, cx: &mut Context<Self>) {
        self.client = client;
        self.remote = None;
        self.seen.clear();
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
        let vault = self.vault.clone();
        let job = cx.background_executor().spawn(async move {
            let result = change(&client);
            let remote = client.list();
            // A list that cannot be read is reported with the other local errors.
            let seen = match &remote {
                Ok(_) => audiences(&client, &vault.private_records().unwrap_or_default()),
                Err(_) => Ok(Audiences::new()),
            };
            (result, remote, seen)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, remote, seen) = job.await;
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
                this.seen = seen.unwrap_or_else(|error| {
                    this.problem
                        .get_or_insert_with(|| format!("Cannot check private copies: {error}"));
                    Audiences::new()
                });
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

    fn remove_private(&mut self, copy: PrivateCopy, window: &mut Window, cx: &mut Context<Self>) {
        let vault = self.vault.clone();
        self.confirm(
            format!("Delete the copy of {} from Kamio?", copy.name),
            "Files on this computer stay. If an agent updates the document, Neon puts a new private copy there.",
            "Delete Copy",
            move |client| {
                if copy.server != client.server() {
                    return Err(format!("This copy is on {}.", copy.server));
                }
                client.remove_private(&copy.id).map_err(|e| e.to_string())?;
                vault
                    .drop_private(&copy)
                    .map_err(|e| format!("Deleted, but could not forget it: {e}"))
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
            let (mut state, revision) = match &item.revision {
                Ok(None) => ("Local only", None),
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
            let published = state == "Published";
            // What is public comes first, so that nothing public is called private.
            if let Some((copy, current)) = &item.private
                && matches!(state, "Local only" | "Missing on Kamio")
            {
                state = private_status(copy, *current, &self.seen);
            }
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
                && !published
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
        if !self.local.copies.is_empty() {
            let count = self.local.copies.len();
            view = view.child(
                div()
                    .pt_5()
                    .child(title(format!("Private copies · {count}"))),
            );
        }
        for PrivateRecord { page, copy } in &self.local.copies {
            let source = page
                .as_ref()
                .map_or_else(|| "Deleted source".into(), ToString::to_string);
            // Whether it is the latest version is said above, next to the document.
            let state = private_status(copy, true, &self.seen);
            let id = &copy.id;
            let here = self
                .client
                .as_ref()
                .filter(|client| client.server() == copy.server);
            let url = here.and_then(|client| client.private_url(id).ok());
            let remove = copy.clone();
            view = view.child(
                row()
                    .child(info(copy.name.clone(), format!("{state} · {source}")))
                    .children(url.map(|url| {
                        Button::new(format!("view-private:{id}"))
                            .small()
                            .ghost()
                            .label("Open")
                            .on_click(move |_, _, cx| cx.open_url(&url))
                    }))
                    .child(
                        Button::new(format!("remove-private:{id}"))
                            .small()
                            .ghost()
                            .label("Delete Copy")
                            .disabled(busy || here.is_none())
                            .text_color(danger)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_private(remove.clone(), window, cx)
                            })),
                    ),
            );
        }
        view = view.child(div().pt_5().child(title(self.remote.as_ref().map_or_else(
            || "Public uploads".into(),
            |rows| format!("Public uploads · {}", rows.len()),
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

/// Deletes from Kamio the private copies of documents that were just deleted, and
/// forgets them. Returns what to tell the owner about any that are still there; those
/// stay listed under Private copies, to delete from there.
pub fn delete_copies(
    vault: &Vault,
    client: Option<&Client>,
    copies: &[PrivateCopy],
) -> Option<String> {
    let mut kept = Vec::new();
    for copy in copies {
        let removed = match client {
            None => Err("Neon is not signed in to Kamio".to_owned()),
            Some(client) if copy.server != client.server() => {
                Err(format!("it is on {}", copy.server))
            }
            Some(client) => client.remove_private(&copy.id).map_err(|e| e.to_string()),
        };
        match removed.and_then(|()| {
            vault
                .drop_private(copy)
                .map_err(|e| format!("it was deleted, but Neon could not forget it: {e}"))
        }) {
            Ok(()) => {}
            Err(why) => kept.push(format!("{} ({why})", copy.name)),
        }
    }
    (!kept.is_empty()).then(|| {
        format!(
            "Moved to the Trash, but not deleted from Kamio: {}. Delete it under Private copies in Publications.",
            kept.join(", ")
        )
    })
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

    #[gpui_kit::test]
    fn a_private_copy_is_checked_shown_and_deleted(cx: &mut gpui_kit::TestAppContext) {
        use crate::publish::tests::kamio;
        use gpui_kit::{base::Root, test::TestWindowExt as _};
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        let path = NotePath::new("Inbox/Report.md").unwrap();
        vault.create(&path, "Report").unwrap();
        let (server, served) = kamio(vec![
            "200 OK\n\n[]".into(),
            "200 OK\n\n[{\"id\":\"file:1\",\"name\":\"Report.md\",\"share\":null}]".into(),
            "204 No Content".into(),
            "200 OK\n\n[]".into(),
        ]);
        let copy = PrivateCopy {
            server: server.clone(),
            id: "file:1".into(),
            name: "Report.md".into(),
            text: Revision::of("Report"),
        };
        vault.keep_first_private(&path, copy.clone()).unwrap();
        let store = dir.path().join("client.json");
        std::fs::write(&store, format!(r#"{{"servers":{{"{server}":"session"}}}}"#)).unwrap();
        let mut made = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|_| {
                let mut page = Publications::new(vault.clone());
                page.client = Some(Client::new(&server, store));
                page
            });
            made = Some(view.clone());
            view.update(cx, |page, cx| page.refresh(window, cx));
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        made.unwrap().read_with(cx, |page, _| {
            assert_eq!(page.local.items[0].private, Some((copy.clone(), true)));
            assert_eq!(private_status(&copy, true, &page.seen), "Private on Kamio");
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("publish:Inbox/Report.md").is_none());
            window.click("remove-private:file:1", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_prompt_answer("Delete Copy");
        cx.run_until_parked();
        assert!(vault.private_records().unwrap().is_empty());
        assert_eq!(vault.read(&path).unwrap().text, "Report");
        let requests = served.join().unwrap();
        assert!(requests[1].starts_with("GET /api/v1/priv/links/blobs "));
        assert!(requests[2].starts_with("DELETE /api/v1/priv/links/blobs/file%3A1 "));
    }

    #[test]
    fn deleting_a_note_deletes_its_private_copy_from_kamio() {
        use crate::publish::tests::kamio;
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(dir.path()).unwrap();
        let (server, served) = kamio(vec!["204 No Content".into(), "500 Oops\n\n{}".into()]);
        let copy = |id: &str, server: &str| PrivateCopy {
            server: server.into(),
            id: format!("file:{id}"),
            name: format!("{id}.md"),
            text: Revision::of(id),
        };
        let copies = [
            copy("1", &server),
            copy("2", "https://other.example"),
            copy("3", &server),
        ];
        for (at, copy) in copies.iter().enumerate() {
            let page = NotePath::new(format!("Inbox/{at}.md")).unwrap();
            vault.create(&page, "note").unwrap();
            vault.keep_first_private(&page, copy.clone()).unwrap();
        }
        let (gone, done) = vault.pages_deleted(|_| true);
        done.unwrap();
        assert_eq!(gone, copies);
        let store = dir.path().join("client.json");
        std::fs::write(&store, format!(r#"{{"servers":{{"{server}":"session"}}}}"#)).unwrap();
        let client = Client::new(&server, store);
        let told = delete_copies(&vault, Some(&client), &gone).unwrap();
        assert!(told.starts_with("Moved to the Trash, but not deleted from Kamio: 2.md (it is on https://other.example), 3.md ("));
        let left: Vec<_> = vault.private_records().unwrap();
        let left: Vec<_> = left.into_iter().map(|record| record.copy.id).collect();
        assert_eq!(left, ["file:2", "file:3"]);
        let requests = served.join().unwrap();
        assert!(requests[0].starts_with("DELETE /api/v1/priv/links/blobs/file%3A1 "));
        assert!(requests[1].starts_with("DELETE /api/v1/priv/links/blobs/file%3A3 "));
        assert_eq!(requests.len(), 2);

        let signed_out = delete_copies(&vault, None, &gone[2..]).unwrap();
        assert!(signed_out.contains("3.md (Neon is not signed in to Kamio)"));
        assert_eq!(vault.private_records().unwrap().len(), 2);
    }

    #[test]
    fn a_copy_is_only_called_private_if_kamio_says_so() {
        let copy = PrivateCopy {
            server: String::new(),
            id: "file:1".into(),
            name: "A.md".into(),
            text: Revision::of("a"),
        };
        let says = |seen: Option<Option<Audience>>, current| {
            let seen = seen.map(|audience| (copy.id.clone(), audience));
            private_status(&copy, current, &seen.into_iter().collect())
        };
        assert_eq!(says(Some(Some(Audience::Owner)), true), "Private on Kamio");
        assert_eq!(
            says(Some(Some(Audience::Owner)), false),
            "Private on Kamio, older version"
        );
        for seen in [
            None,
            Some(None),
            Some(Some(Audience::Public)),
            Some(Some(Audience::Organization)),
            Some(Some(Audience::Unknown)),
        ] {
            assert!(!says(seen, true).contains("Private on Kamio"), "{seen:?}");
        }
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
