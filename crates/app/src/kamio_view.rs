//! Live session-aware WebView tab for Kamio (separate from sandboxed `neon-page://`).
//!
//! A top-level web view is not an iframe, so Kamio's `X-Frame-Options: DENY`
//! and `frame-ancestors 'none'` do not block it. External hosts open in the browser.

use gpui_kit::{
    Context, EventEmitter, FontWeight, Render, SharedString, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::{Client, same_origin};

#[cfg(any(target_os = "macos", target_os = "linux"))]
use {
    futures_util::StreamExt as _,
    gpui_kit::{Entity, Subscription, Task, component::Theme},
};

pub enum Action {
    Close,
    DeepLink(String),
}

pub struct KamioView {
    server: String,
    current_url: String,
    title: Option<SharedString>,
    problem: Option<SharedString>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    view: Option<Entity<gpui_webview::WebView>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    _events: Vec<Task<()>>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    _theme: Option<Subscription>,
}

impl EventEmitter<Action> for KamioView {}

/// Resolves a path or absolute URL against `server`. Returns `None` for other origins.
fn resolve(server: &str, url_or_path: &str) -> Option<String> {
    let trimmed = url_or_path.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        same_origin(trimmed, server).then(|| trimmed.to_string())
    } else if trimmed.starts_with('/') {
        Some(format!("{server}{trimmed}"))
    } else {
        Some(format!("{server}/{trimmed}"))
    }
}

impl KamioView {
    pub fn new(
        client: Option<&Client>,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let server = client
            .map(|c| c.server().to_string())
            .unwrap_or_else(|| neon_kamio::SERVER.to_string());
        let initial_url = resolve(&server, initial).unwrap_or_else(|| format!("{server}/links"));
        let mut this = Self {
            server,
            current_url: initial_url.clone(),
            title: None,
            problem: None,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            view: None,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            _events: Vec::new(),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            _theme: None,
        };
        this.mount(client, &initial_url, window, cx);
        this
    }

    pub fn navigate(&mut self, url_or_path: &str, client: Option<&Client>, cx: &mut Context<Self>) {
        let Some(target) = resolve(&self.server, url_or_path) else {
            cx.open_url(url_or_path);
            return;
        };
        self.current_url = target.clone();
        self.problem = None;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(view) = &self.view {
            let handle = view.read(cx).handle();
            let token = client.and_then(|c| c.session_token().ok().flatten());
            let server = self.server.clone();
            cx.spawn(async move |this, cx| {
                if let Err(err) = sync_and_load(&handle, &server, token, &target) {
                    let _ = this.update(cx, |this, cx| {
                        this.problem = Some(format!("Could not open {target}: {err}").into());
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = client;
        cx.notify();
    }

    pub fn set_visible(&self, visible: bool, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(view) = &self.view {
            view.read(cx).set_visible(visible).ok();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = (visible, cx);
    }

    /// Removes the `auth_token` cookie from the WebView store (outside any `App` borrow).
    pub fn clear_session(&self, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(view) = &self.view {
            let handle = view.read(cx).handle();
            let server = self.server.clone();
            cx.spawn(async move |_, _| {
                if let Some(cookie) = build_cookie(&server, "") {
                    let _ = handle.raw().delete_cookie(&cookie);
                }
            })
            .detach();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = cx;
    }

    pub fn sync_session(&self, client: &Client, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(view) = &self.view {
            let handle = view.read(cx).handle();
            let server = self.server.clone();
            let token = client.session_token().ok().flatten();
            cx.spawn(async move |_, _| {
                match token {
                    Some(tok) => {
                        if let Some(cookie) = build_cookie(&server, &tok) {
                            let _ = handle.raw().set_cookie(&cookie);
                        }
                    }
                    None => {
                        if let Some(cookie) = build_cookie(&server, "") {
                            let _ = handle.raw().delete_cookie(&cookie);
                        }
                    }
                }
                let _ = handle.raw().reload();
            })
            .detach();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = (client, cx);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn mount(
        &mut self,
        client: Option<&Client>,
        initial_url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) {
            return;
        }
        let (nav_tx, mut nav_rx) = futures_channel::mpsc::unbounded::<String>();
        let nav_tx2 = nav_tx.clone();
        let origin = self.server.clone();
        let origin2 = self.server.clone();
        let (title_tx, mut title_rx) = futures_channel::mpsc::unbounded::<String>();

        let builder = wry::WebViewBuilder::new()
            .with_incognito(false)
            .with_hotkeys_zoom(true)
            .with_navigation_handler(move |url| {
                if same_origin(&url, &origin) {
                    return true;
                }
                forward_url(&url, &nav_tx);
                false
            })
            .with_new_window_req_handler(move |url, _| {
                // Always deny bare popup windows; route same-origin links back into this tab.
                if same_origin(&url, &origin2) {
                    nav_tx2.unbounded_send(url).ok();
                } else {
                    forward_url(&url, &nav_tx2);
                }
                wry::NewWindowResponse::Deny
            })
            .with_document_title_changed_handler(move |title| {
                title_tx.unbounded_send(title).ok();
            });

        match gpui_webview::WebView::build(builder, window, cx) {
            Ok(view) => {
                let theme = if cx.theme().mode.is_dark() {
                    wry::Theme::Dark
                } else {
                    wry::Theme::Light
                };
                view.set_theme(theme).ok();
                let handle = view.handle();
                let server = self.server.clone();
                let token = client.and_then(|c| c.session_token().ok().flatten());
                let target = initial_url.to_string();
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
                // Set cookie before first load, outside GPUI's App borrow.
                cx.spawn_in(window, async move |this, cx| {
                    if let Err(err) = sync_and_load(&handle, &server, token, &target) {
                        let _ = this.update(cx, |this, cx| {
                            this.problem = Some(format!("Could not open {target}: {err}").into());
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            Err(error) => {
                self.problem = Some(format!("Could not open Kamio view: {error}").into());
            }
        }

        let nav_task = cx.spawn_in(window, async move |this, cx| {
            while let Some(url) = nav_rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    if url.starts_with("neon://") {
                        cx.emit(Action::DeepLink(url));
                    } else if same_origin(&url, &this.server) {
                        this.navigate(&url, None, cx);
                    } else {
                        cx.open_url(&url);
                    }
                });
            }
        });
        let title_task = cx.spawn_in(window, async move |this, cx| {
            while let Some(title) = title_rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.title = (!title.trim().is_empty()).then(|| title.into());
                    cx.notify();
                });
            }
        });
        self._events = vec![nav_task, title_task];
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn mount(&mut self, _: Option<&Client>, _: &str, _: &mut Window, _: &mut Context<Self>) {
        self.problem = Some("Embedded Kamio view is available only on macOS and Linux for now.".into());
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn forward_url(url: &str, tx: &futures_channel::mpsc::UnboundedSender<String>) {
    if url.starts_with("neon://") || url.starts_with("https://") || url.starts_with("http://") {
        tx.unbounded_send(url.to_string()).ok();
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn sync_and_load(
    handle: &gpui_webview::WebViewHandle,
    server: &str,
    token: Option<String>,
    target: &str,
) -> wry::Result<()> {
    if let Some(tok) = token
        && let Some(cookie) = build_cookie(server, &tok)
    {
        handle.raw().set_cookie(&cookie)?;
    }
    handle.raw().load_url(target)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn build_cookie(server: &str, value: &str) -> Option<wry::cookie::Cookie<'static>> {
    let rest = server.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        let addr = after_open.split(']').next()?;
        format!("[{addr}]")
    } else {
        authority.split(':').next().unwrap_or(authority).to_string()
    };
    Some(
        wry::cookie::Cookie::build(("auth_token", value.to_string()))
            .domain(host)
            .path("/")
            .http_only(true)
            .secure(server.starts_with("https://"))
            .same_site(wry::cookie::SameSite::Strict)
            .build(),
    )
}

impl Render for KamioView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (links_url, account_url) = (
            format!("{}/links", self.server),
            format!("{}/account", self.server),
        );
        let title = self
            .title
            .clone()
            .unwrap_or_else(|| SharedString::from("Kamio"));
        let bar = div()
            .flex_none()
            .w_full()
            .min_h(px(42.))
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                Button::new("kamio-nav-links")
                    .xsmall()
                    .ghost()
                    .label("Links")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate(&links_url, None, cx);
                    })),
            )
            .child(
                Button::new("kamio-nav-account")
                    .xsmall()
                    .ghost()
                    .label("Account")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.navigate(&account_url, None, cx);
                    })),
            )
            .child(
                Button::new("kamio-reload")
                    .xsmall()
                    .outline()
                    .label("Reload")
                    .on_click(cx.listener(|this, _, _, cx| {
                        #[cfg(any(target_os = "macos", target_os = "linux"))]
                        if let Some(view) = &this.view {
                            view.read(cx).raw().reload().ok();
                        }
                        cx.notify();
                    })),
            )
            .child(
                Button::new("kamio-open-browser")
                    .xsmall()
                    .ghost()
                    .label("Browser")
                    .on_click(cx.listener(|this, _, _, cx| {
                        #[cfg(any(target_os = "macos", target_os = "linux"))]
                        let url = this
                            .view
                            .as_ref()
                            .and_then(|v| v.read(cx).raw().url().ok())
                            .unwrap_or_else(|| this.current_url.clone());
                        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                        let url = this.current_url.clone();
                        cx.open_url(&url);
                    })),
            )
            .child(
                Button::new("kamio-close")
                    .xsmall()
                    .ghost()
                    .label("Done")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::Close))),
            );

        let mut root = div()
            .id("kamio-page")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(bar);
        if let Some(problem) = &self.problem {
            root = root.child(
                div()
                    .flex_none()
                    .p_4()
                    .text_sm()
                    .text_color(theme.danger)
                    .child(problem.clone()),
            );
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(view) = &self.view {
            root = root.child(div().flex_1().min_h_0().child(view.clone()));
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_handles_paths_and_absolute_urls() {
        assert_eq!(
            resolve("https://kamio.ink", "https://kamio.ink/blob/a.html").as_deref(),
            Some("https://kamio.ink/blob/a.html")
        );
        assert_eq!(
            resolve("https://kamio.ink", "/links").as_deref(),
            Some("https://kamio.ink/links")
        );
        assert_eq!(
            resolve("https://kamio.ink", "account").as_deref(),
            Some("https://kamio.ink/account")
        );
        assert_eq!(resolve("https://kamio.ink", "https://evil.example/"), None);
    }

    #[gpui_kit::test]
    fn new_with_absolute_url_does_not_double_prefix(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let client = Client::new("https://kamio.ink", std::path::PathBuf::from("none.json"));
        let mut made = None;
        cx.add_window(|window, cx| {
            let view = cx.new(|cx| {
                KamioView::new(Some(&client), "https://kamio.ink/blob/a.html", window, cx)
            });
            made = Some(view.clone());
            gpui_kit::base::Root::new(view, window, cx)
        });
        assert_eq!(
            made.unwrap().read_with(cx, |v, _| v.current_url.clone()),
            "https://kamio.ink/blob/a.html"
        );
    }
}
