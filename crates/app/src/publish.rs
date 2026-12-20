//! The bar above a web page: it puts the page on Kamio and shows where it is.

use std::sync::{Arc, Mutex, PoisonError};

use gpui_kit::{
    ClipboardItem, Context, Entity, Render, SharedString, Subscription, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::{Client, Error, Published};
use neon_vault::{Address, NotePath, Revision, Vault};

use crate::web::Page;

pub struct PublishBar {
    vault: Vault,
    /// Shared with an upload that is under way, since the page may move meanwhile.
    path: Arc<Mutex<NotePath>>,
    page: Page,
    /// The text on screen.
    current: Revision,
    /// `None` when there is nowhere to keep a sign-in.
    kamio: Option<Client>,
    state: State,
    /// Where versions of this page are, oldest first.
    published: Vec<Address>,
    /// Whether Neon put a copy on Kamio that only the owner can open.
    private: bool,
    /// Why the last thing asked for did not work.
    problem: Option<SharedString>,
}

enum State {
    Ready,
    /// Waiting for Kamio. Says what for.
    Busy(&'static str),
    SignIn {
        token: Entity<InputState>,
        _events: Subscription,
    },
}

impl PublishBar {
    pub fn new(vault: Vault, path: NotePath, page: Page, kamio: Option<Client>) -> Self {
        Self {
            vault,
            path: Arc::new(Mutex::new(path)),
            current: Revision::of(&page.text()),
            page,
            kamio,
            state: State::Ready,
            published: Vec::new(),
            private: false,
            problem: None,
        }
    }

    /// Looks again at the page, and at where it was published.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.current = Revision::of(&self.page.text());
        self.find_addresses();
        cx.notify();
    }

    /// Replaces the Kamio client (for example after changing server in Settings).
    pub fn set_client(&mut self, client: Option<Client>, cx: &mut Context<Self>) {
        self.kamio = client;
        self.problem = None;
        cx.notify();
    }

    /// Follows the page to a new place.
    pub fn moved(&self, path: NotePath) {
        *self.path.lock().unwrap_or_else(PoisonError::into_inner) = path;
    }

    /// Looks for a private copy again: an agent's upload ends after its page is written.
    pub fn check_private_copy(&mut self, cx: &mut Context<Self>) {
        let private = self.has_private_copy();
        if std::mem::replace(&mut self.private, private) != private {
            cx.notify();
        }
    }

    /// A list that cannot be read is reported by Publications.
    fn has_private_copy(&self) -> bool {
        self.vault
            .private_copies(&path_now(&self.path), &self.current)
            .is_ok_and(|copies| !copies.is_empty())
    }

    fn find_addresses(&mut self) {
        self.private = self.has_private_copy();
        match self.vault.addresses(&path_now(&self.path), &self.current) {
            Ok(addresses) => self.published = addresses,
            Err(error) => {
                self.problem =
                    Some(format!("Could not read where it was published: {error}").into());
            }
        }
    }

    /// Runs `ask` off the main thread, then `then` with its answer.
    fn ask<T: Send + 'static>(
        &mut self,
        doing: &'static str,
        ask: impl FnOnce(&Client) -> Result<T, Error> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.state, State::Busy(_)) {
            return;
        }
        let Some(kamio) = self.kamio.clone() else {
            self.problem = Some("There is no home folder to keep a sign-in in.".into());
            return cx.notify();
        };
        self.state = State::Busy(doing);
        self.problem = None;
        cx.notify();
        let answer = cx.background_executor().spawn(async move { ask(&kamio) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            this.update_in(cx, |this, window, cx| {
                this.state = State::Ready;
                match answer {
                    Ok(answer) => then(this, answer, window, cx),
                    Err(Error::SignedOut) => this.ask_token(window, cx),
                    Err(error) => {
                        if matches!(error, Error::BadToken) {
                            this.ask_token(window, cx);
                        }
                        // Part of it may have been done.
                        this.find_addresses();
                        this.problem = Some(sentence(&error).into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Puts the page on Kamio as it is on screen now.
    fn publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.page.text();
        let (vault, path) = (self.vault.clone(), self.path.clone());
        self.ask(
            "Publishing…",
            // The address is saved here, so closing the window does not lose it.
            move |kamio| {
                let Published { filename, url } = kamio.publish(&text)?;
                let address = Address {
                    name: filename,
                    url,
                    text: Revision::of(&text),
                };
                let kept = vault.keep_address(&path_now(&path), address.clone());
                Ok((address, kept))
            },
            |this, (address, kept), _, _| match kept {
                Ok(()) => this.find_addresses(),
                Err(error) => {
                    this.problem = Some(
                        format!("It is at {}, but saving that failed: {error}", address.url).into(),
                    );
                    this.published.push(address);
                }
            },
            window,
            cx,
        );
    }

    /// Takes down every version of the page.
    fn take_down(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (vault, addresses) = (self.vault.clone(), self.published.clone());
        self.ask(
            "Taking it down…",
            move |kamio| {
                let mut kept = Ok(());
                for Address { name, url, .. } in addresses {
                    let page = Published {
                        filename: name,
                        url,
                    };
                    kamio.remove(&page)?;
                    kept = kept.and(vault.drop_address(&page.filename));
                }
                Ok(kept)
            },
            |this, kept, _, _| {
                this.published.clear();
                if let Err(error) = kept {
                    this.problem =
                        Some(format!("It is down, but saving that failed: {error}").into());
                }
            },
            window,
            cx,
        );
    }

    fn ask_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Login token from your Kamio account")
        });
        let events = cx.subscribe_in(&token, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.sign_in(window, cx);
            }
        });
        token.update(cx, |token, cx| token.focus(window, cx));
        self.state = State::SignIn {
            token,
            _events: events,
        };
    }

    /// Signs in, then publishes, which is what the user asked for at first.
    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::SignIn { token, .. } = &self.state else {
            return;
        };
        let token = token.read(cx).value().to_string();
        self.ask(
            "Signing in…",
            move |kamio| kamio.sign_in(&token).map(|_| ()),
            |this, (), window, cx| this.publish(window, cx),
            window,
            cx,
        );
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.state = State::Ready;
        self.problem = None;
        cx.notify();
    }

    fn button(
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(id)
            .label(label)
            .small()
            .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
    }

    /// The buttons for a page that is on Kamio at `url`.
    fn published_buttons(&self, url: &str, cx: &mut Context<Self>) -> Vec<Button> {
        let (copied, opened) = (url.to_owned(), url.to_owned());
        vec![
            Self::button("take-down", "Take Down", cx, Self::take_down).ghost(),
            Self::button("open-published", "Open", cx, move |_, _, cx| {
                cx.open_url(&opened);
            })
            .ghost(),
            Self::button("copy-link", "Copy Link", cx, move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
            })
            .outline(),
        ]
    }
}

fn path_now(path: &Mutex<NotePath>) -> NotePath {
    path.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// An error as a sentence on its own.
fn sentence(error: &Error) -> String {
    let text = error.to_string();
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        format!("{}{}.", first.to_uppercase(), chars.as_str())
    })
}

impl Render for PublishBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger, border) = (theme.muted_foreground, theme.danger, theme.border);
        let bar = div()
            .flex_none()
            .w_full()
            .min_h(px(44.))
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(border)
            .text_sm();
        let problem = self.problem.clone();
        let says = |text: SharedString| {
            let (text, color) = match problem.clone() {
                Some(problem) => (problem, danger),
                None => (text, muted),
            };
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(color)
                .child(text)
        };
        if let State::SignIn { token, .. } = &self.state {
            let field = Input::new(token).id("kamio-token").small();
            return bar
                .flex_wrap()
                .child(div().w(px(280.)).child(field))
                .child(Self::button("sign-in", "Sign In and Publish", cx, Self::sign_in).primary())
                .child(
                    Self::button("get-token", "Get a Token", cx, |this, _, cx| {
                        let url = this.kamio.as_ref().map_or_else(
                            || format!("{}/account", neon_kamio::SERVER),
                            Client::account_page,
                        );
                        cx.open_url(&url);
                    })
                    .outline(),
                )
                .child(
                    Self::button("cancel-sign-in", "Cancel", cx, |this, _, cx| {
                        this.cancel(cx);
                    })
                    .ghost(),
                )
                .children(self.problem.is_some().then(|| says("".into())));
        }
        if let State::Busy(doing) = self.state {
            return bar.child(says(doing.into())).child(
                Button::new("publish")
                    .label("Publish")
                    .small()
                    .primary()
                    .disabled(true),
            );
        }
        let publish = |label, cx: &mut Context<Self>| {
            Self::button("publish", label, cx, Self::publish).primary()
        };
        let same = |address: &&Address| address.text == self.current;
        let current = self.published.iter().find(same);
        match current.or(self.published.last()) {
            None => bar
                .child(says(if self.private {
                    "Neon put a private copy on Kamio. Publishing lets anyone with the link read it.".into()
                } else {
                    "Only on this computer. Publishing lets anyone with the link read it.".into()
                }))
                .child(publish("Publish", cx)),
            Some(published) => {
                let current = current.is_some();
                let shown = if current {
                    published.url.clone()
                } else {
                    format!("{} has an older version.", published.url)
                };
                bar.child(says(shown.into()))
                    .children(self.published_buttons(&published.url, cx))
                    .children((!current).then(|| publish("Publish New Version", cx)))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        io::{Read as _, Write as _},
        net::TcpListener,
        path::Path,
        thread,
    };

    use gpui_kit::{TestAppContext, VisualTestContext, base::Root, test::TestWindowExt as _};

    use super::*;
    use crate::web::Content;

    /// A Kamio that gives each request the next reply, and returns what it was asked.
    pub(crate) fn kamio(replies: Vec<String>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let server_url = address.clone();
        let served = thread::spawn(move || {
            let mut asked = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().unwrap();
                asked.push(request(&mut stream));
                let reply = reply.replace("$SERVER", &server_url);
                let (head, body) = reply.split_once("\n\n").unwrap_or((reply.as_str(), ""));
                let head = head.replace('\n', "\r\n");
                let length = body.len();
                write!(
                    stream,
                    "HTTP/1.1 {head}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                )
                .unwrap();
            }
            asked
        });
        (address, served)
    }

    fn request(stream: &mut std::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut part = [0; 1024];
        loop {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length: ")?
                            .parse()
                            .ok()
                    })
                    .unwrap_or(0);
                if body.len() >= length {
                    return text;
                }
            }
            let read = stream.read(&mut part).unwrap();
            assert!(read > 0, "the request ended early");
            bytes.extend_from_slice(&part[..read]);
        }
    }

    fn bar<'a>(
        cx: &'a mut TestAppContext,
        server: &str,
        store: &Path,
    ) -> (Entity<PublishBar>, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);
        // The bar really waits for another thread, which the scheduler refuses by default.
        cx.executor().allow_parking();
        let client = Client::new(server, store.to_owned());
        let vault = Vault::open(store.parent().unwrap()).unwrap();
        let path = NotePath::new("Page.html").unwrap();
        let mut made = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view =
                cx.new(|_| PublishBar::new(vault, path, Page::new("<html>one"), Some(client)));
            made = Some(view.clone());
            Root::new(view, window, cx)
        });
        (made.unwrap(), cx)
    }

    fn click(cx: &mut VisualTestContext, id: &'static str) {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        });
        cx.run_until_parked();
    }

    pub(crate) const PAGE: &str =
        "201 Created\n\n{\"filename\":\"abc.html\",\"url\":\"$SERVER/blob/abc.html\"}";

    const NEXT_PAGE: &str =
        "201 Created\n\n{\"filename\":\"def.html\",\"url\":\"$SERVER/blob/def.html\"}";

    #[gpui_kit::test]
    fn one_click_publishes_the_page_and_another_takes_it_down(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (server, served) = kamio(vec![
            PAGE.into(),
            NEXT_PAGE.into(),
            "200 OK".into(),
            "200 OK".into(),
        ]);
        let store = dir.path().join("client.json");
        std::fs::write(&store, format!(r#"{{"servers":{{"{server}":"session"}}}}"#)).unwrap();
        let (bar, cx) = bar(cx, &server, &store);

        click(cx, "publish");
        bar.read_with(cx, |bar, _| {
            assert_eq!(bar.published[0].url, format!("{server}/blob/abc.html"));
        });
        click(cx, "copy-link");
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.unwrap(), format!("{server}/blob/abc.html"));

        // An agent's new version can be published in turn.
        cx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("publish").is_none());
            bar.update(cx, |bar, cx| {
                bar.page.replace(Content::Html("<html>two".into()));
                bar.refresh(cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("publish").is_some());
        });

        click(cx, "publish");

        // A window opened later knows both addresses, wherever the page is by then.
        let vault = bar.read_with(cx, |bar, _| bar.vault.clone());
        let (old, new) = (NotePath::new("Page.html"), NotePath::new("New.html"));
        let (old, new) = (old.unwrap(), new.unwrap());
        vault.create(&old, "<html>two").unwrap();
        vault.move_note(&old, &new).unwrap();
        bar.update(cx, |bar, cx| {
            bar.published.clear();
            bar.moved(new.clone());
            bar.refresh(cx);
            assert_eq!(bar.published.len(), 2);
        });
        click(cx, "copy-link");
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.unwrap(), format!("{server}/blob/def.html"));

        click(cx, "take-down");
        bar.read_with(cx, |bar, _| {
            assert!(bar.published.is_empty() && bar.problem.is_none());
            assert!(vault.addresses(&new, &bar.current).unwrap().is_empty());
        });
        let asked = served.join().unwrap();
        assert!(asked[0].starts_with("POST /api/v1/priv/blobs?ext=html "));
        assert!(asked[0].ends_with("\r\n\r\n<html>one"), "{}", asked[0]);
        assert!(asked[1].ends_with("\r\n\r\n<html>two"), "{}", asked[1]);
        assert!(asked[2].starts_with("DELETE /api/v1/priv/blobs/abc.html "));
        assert!(asked[3].starts_with("DELETE /api/v1/priv/blobs/def.html "));
    }

    #[gpui_kit::test]
    fn a_private_copy_is_noticed_and_is_not_an_address(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (bar, cx) = bar(cx, "http://127.0.0.1:9", &dir.path().join("client.json"));
        bar.update(cx, |bar, cx| {
            bar.refresh(cx);
            assert!(!bar.private);
            let page = NotePath::new("Page.html").unwrap();
            bar.vault.create(&page, "<html>one").unwrap();
            let copy = neon_vault::PrivateCopy {
                server: "http://127.0.0.1:9".into(),
                id: "file:1".into(),
                name: "Page.html".into(),
                text: Revision::of("<html>one"),
            };
            bar.vault.keep_first_private(&page, copy).unwrap();
            bar.check_private_copy(cx);
            assert!(bar.private && bar.published.is_empty());
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("publish").is_some());
            assert!(window.try_find("copy-link").is_none());
        });
    }

    #[gpui_kit::test]
    fn publishing_signed_out_asks_for_a_token_and_then_goes_on(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (server, served) = kamio(vec![
            "401 Unauthorized".into(),
            "200 OK\n\n{\"session_token\":\"session\"}".into(),
            PAGE.into(),
        ]);
        let store = dir.path().join("client.json");
        let (bar, cx) = bar(cx, &server, &store);

        click(cx, "publish");
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.input("wrong", cx);
        });
        click(cx, "sign-in");
        bar.read_with(cx, |bar, _| {
            let problem = bar.problem.as_ref().unwrap();
            assert_eq!(problem.as_ref(), "Kamio did not accept that login token.");
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.input("right", cx);
            window.press("enter", cx);
        });
        cx.run_until_parked();
        bar.read_with(cx, |bar, _| {
            assert!(!bar.published.is_empty() && bar.problem.is_none());
        });
        let asked = served.join().unwrap();
        assert!(asked[1].contains(r#"{"token":"right"}"#));
        assert!(
            asked[2]
                .to_ascii_lowercase()
                .contains("authorization: bearer session"),
            "{}",
            asked[2]
        );
    }

    #[gpui_kit::test]
    fn a_refusal_is_shown_and_can_be_tried_again(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let (server, served) = kamio(vec!["507 Insufficient Storage".into(), PAGE.into()]);
        let store = dir.path().join("client.json");
        std::fs::write(&store, format!(r#"{{"servers":{{"{server}":"session"}}}}"#)).unwrap();
        let (bar, cx) = bar(cx, &server, &store);
        click(cx, "publish");
        bar.read_with(cx, |bar, _| {
            let problem = bar.problem.as_ref().unwrap();
            assert_eq!(problem.as_ref(), "Your Kamio account is full.");
        });
        click(cx, "publish");
        bar.read_with(cx, |bar, _| assert!(!bar.published.is_empty()));
        served.join().unwrap();
    }
}
