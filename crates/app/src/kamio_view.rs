//! Live session-aware WebView tab for Kamio (separate from sandboxed `neon-page://`).
//!
//! Because this is a top-level `WKWebView`, Kamio's `X-Frame-Options: DENY` and
//! `frame-ancestors 'none'` do not block it. External hosts open in the browser.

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
use neon_kamio::Client;

#[cfg(target_os = "macos")]
use {
    futures_util::StreamExt as _,
    gpui_kit::{Entity, Task},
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
    #[cfg(target_os = "macos")]
    view: Option<Entity<gpui_webview::WebView>>,
    #[cfg(target_os = "macos")]
    _events: Vec<Task<()>>,
}

impl EventEmitter<Action> for KamioView {}

impl KamioView {
    pub fn new(
        client: Option<&Client>,
        initial_path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let server = client
            .map(|c| c.server().to_string())
            .unwrap_or_else(|| neon_kamio::SERVER.to_string());
        let path = if initial_path.starts_with('/') {
            initial_path.to_string()
        } else {
            format!("/{initial_path}")
        };
        let initial_url = format!("{server}{path}");
        let mut this = Self {
            server: server.clone(),
            current_url: initial_url.clone(),
            title: None,
            problem: None,
            #[cfg(target_os = "macos")]
            view: None,
            #[cfg(target_os = "macos")]
            _events: Vec::new(),
        };
        this.mount(client, &initial_url, window, cx);
        this
    }

    pub fn navigate(&mut self, url_or_path: &str, client: Option<&Client>, cx: &mut Context<Self>) {
        if let Some(client) = client {
            self.server = client.server().to_string();
        }
        let target = if url_or_path.starts_with("http://") || url_or_path.starts_with("https://") {
            if !same_origin(url_or_path, &self.server) {
                cx.open_url(url_or_path);
                return;
            }
            url_or_path.to_string()
        } else {
            let path = if url_or_path.starts_with('/') {
                url_or_path.to_string()
            } else {
                format!("/{url_or_path}")
            };
            format!("{}{path}", self.server)
        };
        self.current_url = target.clone();
        self.problem = None;
        #[cfg(target_os = "macos")]
        if let Some(view) = &self.view {
            if let Some(client) = client {
                apply_session_cookie(view.read(cx).raw(), client);
            }
            if let Err(err) = view.read(cx).raw().load_url(&target) {
                self.problem = Some(format!("Could not open {target}: {err}").into());
            }
        }
        cx.notify();
    }

    pub fn set_visible(&self, visible: bool, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(view) = &self.view {
            view.read(cx).set_visible(visible).ok();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (visible, cx);
    }

    pub fn sync_session(&self, client: &Client, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(view) = &self.view {
            apply_session_cookie(view.read(cx).raw(), client);
            view.read(cx).raw().reload().ok();
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (client, cx);
    }

    #[cfg(target_os = "macos")]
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
        let allowed_origin = self.server.clone();
        let allowed_origin2 = self.server.clone();
        let (title_tx, mut title_rx) = futures_channel::mpsc::unbounded::<String>();

        let builder = wry::WebViewBuilder::new()
            .with_incognito(false)
            .with_hotkeys_zoom(true)
            .with_navigation_handler(move |url| {
                if same_origin(&url, &allowed_origin) {
                    return true;
                }
                if url.starts_with("neon://")
                    || url.starts_with("https://")
                    || url.starts_with("http://")
                {
                    nav_tx.unbounded_send(url).ok();
                }
                false
            })
            .with_new_window_req_handler(move |url, _| {
                if same_origin(&url, &allowed_origin2) {
                    return wry::NewWindowResponse::Allow;
                }
                if url.starts_with("neon://")
                    || url.starts_with("https://")
                    || url.starts_with("http://")
                {
                    nav_tx2.unbounded_send(url).ok();
                }
                wry::NewWindowResponse::Deny
            })
            .with_document_title_changed_handler(move |title| {
                title_tx.unbounded_send(title).ok();
            })
            .with_url(initial_url);

        match gpui_webview::WebView::build(builder, window, cx) {
            Ok(view) => {
                if let Some(client) = client {
                    apply_session_cookie(view.raw(), client);
                    if client.signed_in() {
                        // Reload once the cookie is in the WKWebView store.
                        view.raw().load_url(initial_url).ok();
                    }
                }
                self.view = Some(cx.new(|_| view));
            }
            Err(error) => {
                self.problem = Some(format!("Could not open Kamio view: {error}").into());
            }
        }

        let nav_task = cx.spawn_in(window, async move |this, cx| {
            while let Some(url) = nav_rx.next().await {
                let _ = this.update(cx, |_, cx| {
                    if url.starts_with("neon://") {
                        cx.emit(Action::DeepLink(url));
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

    #[cfg(not(target_os = "macos"))]
    fn mount(&mut self, _: Option<&Client>, _: &str, _: &mut Window, _: &mut Context<Self>) {
        self.problem = Some("Embedded Kamio view is available only on macOS for now.".into());
    }
}

#[cfg(target_os = "macos")]
fn apply_session_cookie(webview: &wry::WebView, client: &Client) {
    let Ok(Some(token)) = client.session_token() else {
        return;
    };
    let server = client.server();
    let Some(host) = authority_host(server) else {
        return;
    };
    let secure = server.starts_with("https://");
    let cookie = wry::cookie::Cookie::build(("auth_token", token))
        .domain(host.to_string())
        .path("/")
        .http_only(true)
        .secure(secure)
        .same_site(wry::cookie::SameSite::Strict)
        .build();
    let _ = webview.set_cookie(&cookie);
}

#[cfg(target_os = "macos")]
fn authority_host(origin: &str) -> Option<&str> {
    let rest = origin.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    if let Some(ipv6) = authority.strip_prefix('[') {
        return ipv6.split(']').next();
    }
    Some(authority.split(':').next().unwrap_or(authority))
}

fn same_origin(url: &str, origin: &str) -> bool {
    let origin = origin.trim_end_matches('/');
    url == origin
        || url.strip_prefix(origin).is_some_and(|rest| {
            rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#')
        })
}

impl Render for KamioView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (links_url, account_url, open_url) = (
            format!("{}/links", self.server),
            format!("{}/account", self.server),
            self.current_url.clone(),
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
                        #[cfg(target_os = "macos")]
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
                    .on_click(move |_, _, cx| cx.open_url(&open_url)),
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
        #[cfg(target_os = "macos")]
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
    fn same_origin_checks_exact_boundary() {
        assert!(same_origin("https://kamio.ink", "https://kamio.ink"));
        assert!(same_origin("https://kamio.ink/links", "https://kamio.ink"));
        assert!(same_origin("https://kamio.ink?a=1", "https://kamio.ink"));
        assert!(!same_origin(
            "https://kamio.ink.evil/x",
            "https://kamio.ink"
        ));
        assert!(!same_origin("https://other.example/", "https://kamio.ink"));
    }
}
