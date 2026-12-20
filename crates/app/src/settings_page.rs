//! The settings page: how Neon looks, and the command that connects an agent.

use std::path::Path;

use gpui_kit::{
    App, ClipboardItem, Context, EventEmitter, FontWeight, Render, SharedString, Window,
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};

use crate::{look, settings::Appearance};

pub enum Action {
    /// The user chose how Neon looks. It is already shown.
    Appearance(Appearance),
    Browser(bool),
    Close,
}

pub struct SettingsPage {
    embedded: bool,
    appearance: Appearance,
    /// The shell command that connects an agent.
    command: SharedString,
    copied: bool,
}

impl EventEmitter<Action> for SettingsPage {}

impl SettingsPage {
    pub fn new(appearance: Appearance, embedded: bool) -> Self {
        Self {
            embedded,
            appearance,
            command: mcp_command(std::env::current_exe().ok().as_deref()).into(),
            copied: false,
        }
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
    let folder = app.parent()?.to_str()?;
    let bundle = folder.strip_suffix("/Contents/MacOS")?;
    // Started from the disk image or a place macOS made up: the path will not last.
    let bundle = if bundle.starts_with("/Volumes/") || bundle.contains("/AppTranslocation/") {
        "/Applications/Neon.app"
    } else {
        bundle
    };
    Some(format!("{bundle}/Contents/MacOS/neon-mcp"))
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
}
