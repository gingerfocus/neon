//! A window that shows one web page, PDF or typeset document from the vault.

use std::time::Duration;

use futures_util::StreamExt as _;
use gpui_kit::{
    AnyWindowHandle, App, Context, Entity, FocusHandle, Focusable as _, PromptLevel, Render,
    SharedString, Subscription, Task, WeakEntity, Window,
    component::{ActiveTheme as _, Theme},
    div,
    prelude::*,
};
use neon_kamio::Client;
use neon_latex::Typesetter;
use neon_vault::{Kind, NotePath, Revision, Stamp, Vault, page};

use crate::{
    publish::PublishBar,
    web::{self, Content, Page},
    workspace::{Minimize, Quit, Workspace},
};

gpui_kit::actions!(neon, [CloseWindow]);

/// The longest address shown when asking whether to open it.
const LONGEST_ADDRESS: usize = 300;

/// How long the platform gets to take a page out of its window.
const LETTING_GO: Duration = Duration::from_millis(50);

pub struct Viewer {
    vault: Vault,
    path: NotePath,
    /// What is shown now, or `None` if it could not be read.
    shown: Option<Revision>,
    /// The file as it was when last read, so one that is untouched is not read again.
    stamp: Option<Stamp>,
    page: Page,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    view: Option<Entity<gpui_webview::WebView>>,
    problem: Option<SharedString>,
    /// Typesets a Typst or LaTeX document off the main thread.
    typesetting: Task<()>,
    latex: Typesetter,
    /// `None` for a document that Neon does not publish.
    bar: Option<Entity<PublishBar>>,
    /// The window to ask about quitting, since it may hold unsaved text.
    main: (AnyWindowHandle, WeakEntity<Workspace>),
    embedded: bool,
    focus: FocusHandle,
    _links: Task<()>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    _theme: Option<Subscription>,
}

impl Viewer {
    pub fn new(
        vault: Vault,
        path: NotePath,
        main: (AnyWindowHandle, WeakEntity<Workspace>),
        kamio: Option<Client>,
        embedded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (links, mut asked) = futures_channel::mpsc::unbounded::<String>();
        let asking = cx.spawn_in(window, async move |_, cx| {
            while let Some(address) = asked.next().await {
                let Ok(answer) = cx.update(|window, cx| ask_to_open(&address, window, cx)) else {
                    return;
                };
                if answer.await == Ok(1) {
                    cx.update(|_, cx| cx.open_url(&address)).ok();
                }
                // A page that keeps asking gets one question at a time.
                while asked.try_recv().is_ok() {}
            }
        });
        let page = Page::new("");
        let bar = path
            .is_html()
            .then(|| cx.new(|_| PublishBar::new(vault.clone(), path.clone(), page.clone(), kamio)));
        let mut viewer = Self {
            shown: None,
            stamp: None,
            bar,
            vault,
            path,
            page,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            view: None,
            problem: None,
            typesetting: Task::ready(()),
            latex: Typesetter::default(),
            main,
            embedded,
            focus: cx.focus_handle(),
            _links: asking,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            _theme: None,
        };
        if !embedded {
            let closing = cx.weak_entity();
            window.on_window_should_close(cx, move |window, cx| {
                closing
                    .update(cx, |viewer, cx| viewer.close(window, cx))
                    .is_err()
            });
        }
        viewer.load(cx);
        viewer.refresh_bar(cx);
        viewer.show(links, window, cx);
        viewer.focus.focus(window, cx);
        viewer
    }

    /// Closes the window, once nothing in it holds the web view: that must not
    /// outlive the window it is in.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(view) = self.view.take() {
            view.read(cx).set_visible(false).ok();
        }
        cx.notify();
        cx.spawn_in(window, async move |_, cx| {
            // The last frame holds the web view too, until another one replaces it.
            cx.update(|window, cx| window.draw(cx).clear(cx)).ok();
            cx.background_executor().timer(LETTING_GO).await;
            cx.update(|window, _| window.remove_window()).ok();
        })
        .detach();
    }

    pub fn set_visible(&self, visible: bool, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(view) = &self.view {
            view.read(cx).set_visible(visible).ok();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = (visible, cx);
    }

    pub fn path(&self) -> &NotePath {
        &self.path
    }

    /// Follows the file to a new place.
    pub fn moved(&mut self, path: NotePath, window: &mut Window, cx: &mut Context<Self>) {
        if !self.embedded {
            window.set_window_title(path.name());
        }
        if let Some(bar) = &self.bar {
            bar.update(cx, |bar, _| bar.moved(path.clone()));
        }
        self.path = path;
    }

    pub fn refresh_bar(&self, cx: &mut Context<Self>) {
        if let Some(bar) = &self.bar {
            bar.update(cx, PublishBar::refresh);
        }
    }

    pub fn set_kamio(&self, client: Option<Client>, cx: &mut Context<Self>) {
        if let Some(bar) = &self.bar {
            bar.update(cx, |bar, cx| bar.set_client(client, cx));
        }
    }

    /// Shows the file again if it changed. One that is gone stays on screen.
    pub fn check_disk(&mut self, cx: &mut Context<Self>) {
        self.load(cx);
        if let Some(bar) = &self.bar {
            bar.update(cx, PublishBar::check_private_copy);
        }
    }

    /// Reads the file, and shows it once it is ready if it changed. One that is typeset
    /// may use other files, so it is typeset again whatever changed.
    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.path.is_typeset() {
            // Taken before the read, so a write in between is seen the next time.
            let stamp = self.vault.stamp(&self.path);
            if stamp.is_some() && stamp == self.stamp {
                return;
            }
            let content = self.content().map_err(|error| error.to_string());
            self.stamp = stamp.filter(|_| content.is_ok());
            return self.loaded(content, cx);
        }
        let (vault, path) = (self.vault.clone(), self.path.clone());
        let typeset = if path.kind() == Kind::Latex {
            #[cfg(target_os = "macos")]
            if self.shown.is_none() && self.problem.is_none() {
                // The first time takes a few seconds, or a minute if TeX fetches packages.
                self.problem = Some("Typesetting…".into());
            }
            let run = self.latex.run(vault, path);
            cx.background_executor().spawn(async move {
                let pdf = run()?;
                let revision = Revision::of_bytes(&pdf);
                Ok((Content::Pdf(pdf.into()), revision))
            })
        } else {
            cx.background_executor().spawn(async move {
                let pdf = neon_typst::pdf(&vault, &path)?;
                let revision = Revision::of_bytes(&pdf);
                Ok((Content::Pdf(pdf.into()), revision))
            })
        };
        self.typesetting = cx.spawn(async move |this, cx| {
            let page = typeset.await;
            this.update(cx, |this, cx| this.loaded(page, cx)).ok();
        });
    }

    fn loaded(&mut self, content: Result<(Content, Revision), String>, cx: &mut Context<Self>) {
        if self.take(content) {
            // Its text may be newer than what is on Kamio.
            self.refresh_bar(cx);
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if let Some(view) = &self.view
                && let Err(error) = view.read(cx).raw().reload()
            {
                self.problem = Some(format!("Could not show the new version: {error}").into());
            }
            cx.notify();
        }
    }

    /// Takes what was read. Returns whether there is something new to show.
    fn take(&mut self, content: Result<(Content, Revision), String>) -> bool {
        match content {
            Ok((_, revision)) if self.shown.as_ref() == Some(&revision) => {
                // A mistake in a typeset document may be gone again.
                self.problem.take().is_some()
            }
            Ok((content, revision)) => {
                self.page.replace(content);
                self.shown = Some(revision);
                self.problem = None;
                true
            }
            Err(error) if self.path.is_typeset() => {
                self.problem = Some(error.into());
                true
            }
            Err(_) if self.shown.is_some() => false,
            Err(error) => {
                self.problem = Some(format!("Could not read it: {error}").into());
                true
            }
        }
    }

    fn content(&self) -> neon_vault::Result<(Content, Revision)> {
        if self.path.kind() == Kind::Pdf {
            let (bytes, revision) = self.vault.bytes(&self.path)?;
            return Ok((Content::Pdf(bytes.into()), revision));
        }
        let file = self.vault.read(&self.path)?;
        Ok((Content::Html(page(&file.text).into()), file.revision))
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn show(
        &mut self,
        links: futures_channel::mpsc::UnboundedSender<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A test window has no system window to put the web view in.
        if cfg!(test) {
            return;
        }
        match web::view(self.page.clone(), links, window, cx) {
            Ok(view) => {
                let theme = if cx.theme().mode.is_dark() {
                    wry::Theme::Dark
                } else {
                    wry::Theme::Light
                };
                view.set_theme(theme).ok();
                // The page takes the keys, so that it scrolls without a click first.
                view.focus().ok();
                self.focus = view.focus_handle(cx);
                let entity = cx.new(|_| view);
                let weak = entity.downgrade();
                self._theme = Some(cx.observe_global::<Theme>(move |_, cx| {
                    if let Some(view) = weak.upgrade() {
                        let theme = if cx.theme().mode.is_dark() {
                            wry::Theme::Dark
                        } else {
                            wry::Theme::Light
                        };
                        view.read(cx).set_theme(theme).ok();
                    }
                }));
                self.view = Some(entity);
            }
            Err(error) => self.problem = Some(format!("Could not show it: {error}").into()),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn show(
        &mut self,
        _: futures_channel::mpsc::UnboundedSender<String>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.problem = Some("Neon shows web pages and PDFs only on macOS and Linux for now.".into());
    }

    /// The content on screen and the message above it.
    #[cfg(test)]
    pub fn shown(&self) -> (Vec<u8>, Option<String>) {
        let content = match self.page.content() {
            Content::Html(text) => text.as_bytes().to_vec(),
            Content::Pdf(bytes) => bytes.to_vec(),
        };
        let problem = self.problem.as_ref().map(ToString::to_string);
        (content, problem)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn view_is_missing(&self) -> bool {
        self.view.is_none()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn view_is_missing(&self) -> bool {
        true
    }

    fn quit(&mut self, _: &Quit, window: &mut Window, cx: &mut Context<Self>) {
        let (main, workspace) = self.main.clone();
        window.defer(cx, move |_, cx| {
            let asked = main.update(cx, |_, window, cx| {
                window.activate_window();
                workspace.update(cx, |workspace, cx| workspace.quit(window, cx))
            });
            if !matches!(asked, Ok(Ok(()))) {
                cx.quit();
            }
        });
    }
}

fn ask_to_open(
    address: &str,
    window: &mut Window,
    cx: &mut App,
) -> futures_channel::oneshot::Receiver<usize> {
    let mut shown: String = address.chars().take(LONGEST_ADDRESS).collect();
    if shown.len() < address.len() {
        shown.push('…');
    }
    window.prompt(
        PromptLevel::Info,
        "Open this link in your browser?",
        Some(&shown),
        &["Cancel", "Open"],
        cx,
    )
}

impl Render for Viewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let shown = div()
            .size_full()
            .flex()
            .flex_col()
            .when(!self.embedded, |shown| {
                shown
                    .key_context("Viewer")
                    .when(self.view_is_missing(), |shown| {
                        shown.track_focus(&self.focus)
                    })
                    .on_action(
                        cx.listener(|this, _: &CloseWindow, window, cx| this.close(window, cx)),
                    )
                    .on_action(|_: &Minimize, window, _| window.minimize_window())
                    .on_action(cx.listener(Self::quit))
            })
            .bg(theme.background)
            .text_color(theme.foreground)
            .children(
                self.bar
                    .clone()
                    .filter(|_| self.shown.is_some() && !crate::sidebar::in_inbox(&self.path)),
            )
            .children(
                self.problem
                    .clone()
                    .map(|problem| div().flex_none().p_4().text_sm().child(problem)),
            );
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let shown = shown.children(
            self.view
                .clone()
                .map(|view| div().flex_1().min_h_0().child(view)),
        );
        shown
    }
}
