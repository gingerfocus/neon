//! Shows one web page or PDF with the system's web view.
//!
//! Pages come from agents, so they get the same sandbox as on Kamio: their own
//! scripts and styles run, but they can load nothing and store nothing, and they
//! cannot leave the page.

use std::sync::{Arc, Mutex, PoisonError};

use futures_channel::mpsc::UnboundedSender;

/// Where the page is, as WebKit sees it. Nothing else is reachable.
const ADDRESS: &str = "neon-page://page/";

/// The policy Kamio serves pages with, so a page works here if it works there.
const POLICY: &str = "sandbox allow-scripts; default-src 'none'; \
    script-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; \
    style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'";

/// The policy does not cover WebRTC, which could still send data out. This runs in
/// every frame before the page's own scripts.
const NO_WEBRTC: &str = "for (const name of ['RTCPeerConnection', 'webkitRTCPeerConnection']) \
    Object.defineProperty(window, name, { value: undefined });";

/// What a window shows.
#[derive(Clone)]
pub enum Content {
    Html(Arc<str>),
    Pdf(Arc<[u8]>),
}

impl Content {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Html(text) => text.as_bytes(),
            Self::Pdf(bytes) => bytes,
        }
    }

    /// The content type and the policy. WebKit draws a PDF with a view of its own,
    /// which a sandbox blocks. That view runs no page scripts and loads nothing; on
    /// Linux, WebKitGTK's built-in PDF.js wrapper needs inline styles to fill the view.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn headers(&self) -> (&'static str, &'static str) {
        match self {
            Self::Html(_) => ("text/html; charset=utf-8", POLICY),
            #[cfg(target_os = "linux")]
            Self::Pdf(_) => ("application/pdf", "default-src 'none'; style-src 'unsafe-inline'"),
            #[cfg(not(target_os = "linux"))]
            Self::Pdf(_) => ("application/pdf", "default-src 'none'"),
        }
    }
}

/// The content being shown. WebKit asks for it at each load.
#[derive(Clone)]
pub struct Page(Arc<Mutex<Content>>);

impl Page {
    pub fn new(html: &str) -> Self {
        Self(Arc::new(Mutex::new(Content::Html(html.into()))))
    }

    pub fn replace(&self, content: Content) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = content;
    }

    pub fn content(&self) -> Content {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The page's HTML. Empty for a PDF.
    pub fn text(&self) -> Arc<str> {
        match self.content() {
            Content::Html(text) => text,
            Content::Pdf(_) => "".into(),
        }
    }
}

/// Whether WebKit may go to `address`. Other addresses that a person could want
/// to open go to `links`.
fn may_open(address: &str, links: &UnboundedSender<String>) -> bool {
    if address.starts_with(ADDRESS) {
        return true;
    }
    if ["https://", "http://", "mailto:"]
        .iter()
        .any(|scheme| address.starts_with(scheme))
    {
        links.unbounded_send(address.to_owned()).ok();
    }
    false
}

/// A web view for `page`. Nothing it keeps outlives it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn view(
    page: Page,
    links: UnboundedSender<String>,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
) -> Result<gpui_webview::WebView, String> {
    use wry::http::{Response, header};

    let more_links = links.clone();
    let builder = wry::WebViewBuilder::new()
        .with_incognito(true)
        .with_hotkeys_zoom(true)
        .with_initialization_script(NO_WEBRTC)
        .with_custom_protocol("neon-page".into(), move |_, _| {
            let content = page.content();
            let (media, policy) = content.headers();
            let mut response = Response::new(content.bytes().to_vec().into());
            let headers = response.headers_mut();
            for (name, value) in [
                (header::CONTENT_TYPE, media),
                (header::CONTENT_SECURITY_POLICY, policy),
                (header::CACHE_CONTROL, "no-store"),
            ] {
                headers.insert(name, header::HeaderValue::from_static(value));
            }
            response
        })
        .with_navigation_handler(move |address| may_open(&address, &links))
        .with_new_window_req_handler(move |address, _| {
            may_open(&address, &more_links);
            wry::NewWindowResponse::Deny
        })
        .with_url(ADDRESS);
    gpui_webview::WebView::build(builder, window, cx).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use futures_channel::mpsc::unbounded;

    use super::*;

    #[test]
    fn only_the_page_itself_opens_and_links_are_passed_on() {
        let (send, mut links) = unbounded();
        assert!(may_open("neon-page://page/#results", &send));
        assert!(links.try_recv().is_err());
        assert!(!may_open("https://example.com/", &send));
        assert_eq!(links.try_recv().unwrap(), "https://example.com/");
        for address in ["file:///etc/passwd", "neon-page://other/", "javascript:x()"] {
            assert!(!may_open(address, &send), "{address}");
            assert!(links.try_recv().is_err(), "{address}");
        }
    }
}
