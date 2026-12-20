//! The window of a first start: it asks which folder is the vault.

use std::path::{Path, PathBuf};

use gpui_kit::{
    Context, FontWeight, PathPromptOptions, Render, SharedString, Window,
    component::{
        ActiveTheme as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};

use crate::{
    library::Library,
    settings::Settings,
    workspace::{OpenVault, Quit, show},
};

pub struct Welcome {
    settings: Settings,
    /// The remembered vault, when it is no longer there.
    missing: Option<PathBuf>,
    /// The folder offered without a search, such as `~/Neon`.
    suggested: Option<PathBuf>,
    problem: Option<SharedString>,
}

impl Welcome {
    pub fn new(settings: Settings, suggested: Option<PathBuf>) -> Self {
        Self {
            missing: settings.missing_vault(),
            settings,
            suggested,
            problem: None,
        }
    }

    fn choose(&mut self, _: &OpenVault, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use This Folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(folders))) = chosen.await else {
                return;
            };
            let Some(folder) = folders.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.take(&folder, window, cx))
                .ok();
        })
        .detach();
    }

    /// Remembers the folder, then opens it in place of this window. A choice that
    /// cannot be kept is shown here, so the user does not meet it at the next start.
    fn take(&mut self, folder: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let opened = Library::open(folder)
            .map_err(|error| format!("Could not open it: {error}"))
            .and_then(|library| {
                self.settings
                    .set_vault(library.vault().root())
                    .map_err(|error| format!("Could not remember it: {error}"))?;
                Ok(library)
            });
        match opened {
            Ok(library) => {
                let settings = self.settings.clone();
                window.defer(cx, |window, cx| {
                    show(library, settings, cx);
                    window.remove_window();
                });
            }
            Err(problem) => {
                self.problem = Some(problem.into());
                cx.notify();
            }
        }
    }
}

impl Render for Welcome {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let explanation = match &self.missing {
            Some(folder) => format!(
                "The folder Neon used last, {}, is not there now.",
                shown(folder)
            ),
            None => "Notes are plain files in a folder you choose. One that already holds \
                     Markdown, such as an Obsidian vault, works as it is."
                .to_owned(),
        };
        let suggested = self.suggested.clone().map(|folder| {
            Button::new("use-suggested")
                .primary()
                .label(format!("Use {}", shown(&folder)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.take(&folder, window, cx);
                }))
        });
        div()
            .size_full()
            .key_context("Neon")
            .on_action(cx.listener(Self::choose))
            .on_action(|_: &Quit, _, cx| cx.quit())
            .flex()
            .flex_col()
            .justify_center()
            .gap_4()
            .px(px(48.))
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(gpui_kit::img("neon.svg").size(px(36.)))
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Where are your notes?"),
            )
            .child(div().text_sm().text_color(muted).child(explanation))
            .child(
                div().flex().gap_2().children(suggested).child(
                    Button::new("choose-folder")
                        .outline()
                        .label("Choose Folder…")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.choose(&OpenVault, window, cx);
                        })),
                ),
            )
            .children(
                self.problem
                    .clone()
                    .map(|problem| div().text_sm().text_color(danger).child(problem)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Neon opens this folder each time. File › Open Vault… changes it."),
            )
    }
}

/// A path as people write it, with `~` for the home folder.
fn shown(folder: &Path) -> String {
    std::env::home_dir()
        .and_then(|home| folder.strip_prefix(home).ok().map(Path::to_path_buf))
        .map_or_else(
            || folder.display().to_string(),
            |rest| format!("~/{}", rest.display()),
        )
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AnyWindowHandle, TestAppContext, base::Root, test::TestWindowExt as _};

    use super::*;

    fn welcome(cx: &mut TestAppContext, suggested: PathBuf) -> AnyWindowHandle {
        cx.update(gpui_kit::init);
        cx.add_window(|window, cx| {
            let welcome = cx.new(|_| Welcome::new(Settings::default(), Some(suggested)));
            Root::new(welcome, window, cx)
        })
        .into()
    }

    fn click(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn the_suggested_folder_is_made_and_opened_in_place(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Neon");
        let window = welcome(cx, folder.clone());
        click(cx, window, "use-suggested");
        assert!(folder.join("Inbox").is_dir());
        let windows = cx.windows();
        assert_eq!(windows.len(), 1);
        assert_ne!(windows[0].window_id(), window.window_id());
    }

    #[gpui_kit::test]
    fn a_folder_that_cannot_be_opened_leaves_the_question(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let window = welcome(cx, file);
        click(cx, window, "use-suggested");
        let windows = cx.windows();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window_id(), window.window_id());
    }
}
