//! The settings page: how Neon looks, and the command that connects an agent.

use std::path::Path;

use gpui_kit::{
    App, ClipboardItem, Context, Entity, EventEmitter, FontWeight, Render, SharedString, Window,
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup, ButtonVariants as _},
        input::{Input, InputState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::Client;

use crate::{look, settings::Appearance};

pub enum Action {
    /// The user chose how Neon looks. It is already shown.
    Appearance(Appearance),
    Browser(bool),
    KamioServer(Option<String>),
    KamioSignInBrowser,
    KamioSignInToken(String),
    KamioSignOut,
    OpenKamio,
    Close,
}

pub struct SettingsPage {
    embedded: bool,
    appearance: Appearance,
    /// The shell command that connects an agent.
    command: SharedString,
    copied: bool,
    kamio_server_input: Entity<InputState>,
    kamio_token_input: Entity<InputState>,
    kamio_status: SharedString,
    kamio_signed_in: bool,
    kamio_problem: Option<SharedString>,
}

impl EventEmitter<Action> for SettingsPage {}

impl SettingsPage {
    pub fn new(
        appearance: Appearance,
        embedded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            embedded,
            appearance,
            command: mcp_command(std::env::current_exe().ok().as_deref()).into(),
            copied: false,
            kamio_server_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(neon_kamio::SERVER)
                    .default_value(neon_kamio::SERVER)
            }),
            kamio_token_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Kamio login token")
            }),
            kamio_status: "Not signed in.".into(),
            kamio_signed_in: false,
            kamio_problem: None,
        }
    }

    pub fn update_kamio(
        &mut self,
        client: Option<&Client>,
        problem: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.kamio_problem = problem.map(SharedString::from);
        let Some(client) = client else {
            self.kamio_signed_in = false;
            self.kamio_status = "Kamio session storage is unavailable.".into();
            return cx.notify();
        };
        let server = client.server().to_string();
        self.kamio_server_input
            .update(cx, |s, cx| s.set_value(server, window, cx));
        self.kamio_signed_in = client.signed_in();
        self.kamio_status = if self.kamio_signed_in {
            match client.session_meta() {
                Some(meta) => {
                    let who = meta
                        .user
                        .and_then(|u| u.email.or(u.name).or(Some(u.id)))
                        .unwrap_or_else(|| "signed in".into());
                    match meta.expires_at {
                        Some(exp) => format!("Signed in as {who} (expires epoch {exp}).").into(),
                        None => format!("Signed in as {who}.").into(),
                    }
                }
                None => "Signed in.".into(),
            }
        } else {
            "Not signed in.".into()
        };
        cx.notify();
    }

    /// Forgets what was copied on an earlier visit.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.copied = false;
        cx.notify();
    }

    fn choose(&mut self, appearance: Appearance, window: &mut Window, cx: &mut Context<Self>) {
        self.appearance = appearance;
        look::apply(appearance, window, cx);
        cx.emit(Action::Appearance(appearance));
        cx.notify();
    }

    fn theme(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choices = [
            ("theme-system", "System", Appearance::System),
            ("theme-light", "Light", Appearance::Light),
            ("theme-dark", "Dark", Appearance::Dark),
        ];
        let buttons = choices.map(|(id, label, appearance)| {
            Button::new(id)
                .label(label)
                .selected(self.appearance == appearance)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose(appearance, window, cx);
                }))
        });
        let theme = cx.theme();
        let shown = format!("Now showing {}.", theme.theme_name());
        section("Theme", "System follows your computer.", cx).child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(
                    ButtonGroup::new("theme")
                        .small()
                        .outline()
                        .children(buttons),
                )
                .child(div().text_color(theme.muted_foreground).child(shown)),
        )
    }

    fn kamio(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (danger, muted) = (theme.danger, theme.muted_foreground);
        let (server_in, token_in) = (
            self.kamio_server_input.clone(),
            self.kamio_token_input.clone(),
        );
        let (save_in, reset_in, submit_token_in) =
            (server_in.clone(), server_in.clone(), token_in.clone());

        let mut body = section(
            "Kamio",
            "Connect to kamio.ink or a self-hosted Kamio server for publishing, Bookmarks and \
             Factory.",
            cx,
        )
        .child(div().flex().child(crate::brand::sunset(160., cx)))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().w(px(280.)).child(Input::new(&server_in).small()))
                .child(
                    Button::new("kamio-save-server")
                        .small()
                        .outline()
                        .label("Save Server")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let raw = save_in.read(cx).value().trim().to_string();
                            let next =
                                (!raw.is_empty() && raw != neon_kamio::SERVER).then_some(raw);
                            this.kamio_problem = None;
                            cx.emit(Action::KamioServer(next));
                        })),
                )
                .child(
                    Button::new("kamio-reset-server")
                        .small()
                        .ghost()
                        .label("Reset")
                        .on_click(cx.listener(move |_, _, window, cx| {
                            reset_in
                                .update(cx, |s, cx| s.set_value(neon_kamio::SERVER, window, cx));
                            cx.emit(Action::KamioServer(None));
                        })),
                ),
        )
        .child(div().text_color(muted).child(self.kamio_status.clone()))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    Button::new("kamio-signin-browser")
                        .small()
                        .primary()
                        .label("Sign in with Browser")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::KamioSignInBrowser))),
                )
                .child(
                    Button::new("kamio-open-tab")
                        .small()
                        .outline()
                        .label("Open Kamio Tab")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::OpenKamio))),
                )
                .when(self.kamio_signed_in, |d| {
                    d.child(
                        Button::new("kamio-sign-out")
                            .small()
                            .ghost()
                            .text_color(danger)
                            .label("Sign Out")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::KamioSignOut))),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().w(px(280.)).child(Input::new(&token_in).small()))
                .child(
                    Button::new("kamio-signin-token")
                        .small()
                        .outline()
                        .label("Use Login Token")
                        .on_click(cx.listener(move |_, _, window, cx| {
                            let val = submit_token_in.read(cx).value().to_string();
                            submit_token_in.update(cx, |s, cx| s.set_value("", window, cx));
                            cx.emit(Action::KamioSignInToken(val));
                        })),
                ),
        );

        if let Some(problem) = &self.kamio_problem {
            body = body.child(div().text_color(danger).child(problem.clone()));
        }
        body
    }

    fn agents(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let command = div()
            .max_w_full()
            .pl_3()
            .pr(px(6.))
            .py(px(6.))
            .flex()
            .items_center()
            .gap_3()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.muted)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .child(self.command.clone()),
            )
            .child(
                Button::new("copy-mcp")
                    .label(if self.copied { "Copied" } else { "Copy" })
                    .xsmall()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(this.command.to_string()));
                        this.copied = true;
                        cx.notify();
                    })),
            );
        section(
            "Connect an agent",
            "To let Claude Code use your vault, run this in a terminal. Any other MCP client \
             can start the same server.",
            cx,
        )
        // Keeps the box as wide as the command, not the page.
        .child(div().flex().child(command))
    }
}

fn section(title: &'static str, about: &'static str, cx: &App) -> gpui_kit::Div {
    div()
        .w_full()
        .py_5()
        .flex()
        .flex_col()
        .gap_3()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            div()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(div().text_color(cx.theme().muted_foreground).child(about)),
        )
}

impl Render for SettingsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kamio = self.kamio(cx);
        div()
            .id("settings-page")
            .size_full()
            .overflow_y_scroll()
            .p_5()
            .text_sm()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .py_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(
                        Button::new("settings-done")
                            .small()
                            .ghost()
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::Close))),
                    ),
            )
            .child(self.theme(cx))
            .child(kamio)
            .child(self.agents(cx))
            .child(
                section("Browser", "Changes take effect after restarting Neon.", cx).child(
                    ButtonGroup::new("browser").small().outline().children(
                        [
                            ("popup", "Pop-up window", false),
                            ("embedded", "Embedded tab", true),
                        ]
                        .map(|(id, label, on)| {
                            Button::new(id)
                                .label(label)
                                .selected(self.embedded == on)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.embedded = on;
                                    cx.emit(Action::Browser(on));
                                    cx.notify();
                                }))
                        }),
                    ),
                ),
            )
    }
}

/// The shell command that connects an agent. It names no vault, since the server
/// uses the one chosen in the app. `app` is the running program: the Mac app
/// brings its own `neon-mcp`, which is not on the `PATH`.
fn mcp_command(app: Option<&Path>) -> String {
    let server = app
        .and_then(bundled_server)
        .map_or_else(|| "neon-mcp".to_owned(), |path| shell_quote(&path));
    format!("claude mcp add neon -- {server}")
}

fn bundled_server(app: &Path) -> Option<String> {
    let dir = app.parent()?;
    if let Some(bundle) = dir.to_str().and_then(|s| s.strip_suffix("/Contents/MacOS")) {
        // Started from the disk image or a place macOS made up: the path will not last.
        let bundle = if bundle.starts_with("/Volumes/") || bundle.contains("/AppTranslocation/") {
            "/Applications/Neon.app"
        } else {
            bundle
        };
        return Some(format!("{bundle}/Contents/MacOS/neon-mcp"));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let sibling = dir.join("neon-mcp");
        if sibling
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        {
            return sibling.to_str().map(str::to_owned);
        }
    }
    None
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_names_the_server_that_came_with_the_app() {
        assert_eq!(mcp_command(None), "claude mcp add neon -- neon-mcp");
        assert_eq!(
            mcp_command(Some(Path::new("/My Apps/Neon.app/Contents/MacOS/neon"))),
            "claude mcp add neon -- '/My Apps/Neon.app/Contents/MacOS/neon-mcp'"
        );
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        let server = |app: &str| bundled_server(Path::new(app));
        let installed = "/Applications/Neon.app/Contents/MacOS/neon-mcp";
        assert_eq!(server("/usr/local/bin/neon"), None);
        assert_eq!(
            server("/Volumes/Neon/Neon.app/Contents/MacOS/neon").as_deref(),
            Some(installed)
        );
        assert_eq!(
            server("/Users/me/My Apps/Neon.app/Contents/MacOS/neon").as_deref(),
            Some("/Users/me/My Apps/Neon.app/Contents/MacOS/neon-mcp")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_detects_only_executable_sibling_server() {
        use std::{fs, os::unix::fs::PermissionsExt as _};

        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("neon");
        let mcp = dir.path().join("neon-mcp");
        fs::write(&app, "").unwrap();
        fs::write(&mcp, "").unwrap();
        fs::set_permissions(&mcp, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(bundled_server(&app), None);

        fs::set_permissions(&mcp, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(bundled_server(&app).as_deref(), Some(mcp.to_str().unwrap()));
    }
}
