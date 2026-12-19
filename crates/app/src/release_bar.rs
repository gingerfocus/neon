//! The strip above the window's contents that offers a newer Neon and installs it.

use std::path::{Path, PathBuf};

use crate::release::{self, PAGE, Release, Version};
use gpui_kit::{
    Context, EventEmitter, Render, SharedString, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};

pub enum Action {
    /// GitHub has nothing newer.
    Newest,
    /// The new app is in place, so Neon should start again from here.
    Restart(PathBuf),
}

/// The calls that leave the program. Tests replace them.
#[derive(Clone, Copy)]
pub struct Steps {
    pub check: fn() -> Result<Option<Release>, String>,
    pub install: fn(&Release, &Path) -> Result<(), String>,
}

#[derive(Debug)]
enum State {
    /// Nothing to say, so nothing is shown.
    Quiet,
    Checking,
    Newest,
    Found(Release),
    Installing(Version),
    Installed(Version),
    Failed {
        why: String,
        /// What to try again, if it was found.
        release: Option<Release>,
    },
}

pub struct UpdateBar {
    state: State,
    /// The app to replace. `None` when Neon was not started from one.
    app: Option<PathBuf>,
    steps: Steps,
}

impl EventEmitter<Action> for UpdateBar {}

impl UpdateBar {
    pub fn new(app: Option<PathBuf>) -> Self {
        let steps = Steps {
            check: release::check,
            install: release::install,
        };
        Self::with(app, steps)
    }

    pub fn with(app: Option<PathBuf>, steps: Steps) -> Self {
        Self {
            state: State::Quiet,
            app,
            steps,
        }
    }

    #[cfg(test)]
    pub fn replace(&mut self, app: Option<PathBuf>, steps: Steps) {
        (self.app, self.steps) = (app, steps);
    }

    /// Whether Neon can replace itself.
    pub fn can_install(&self) -> bool {
        self.app.is_some()
    }

    /// Asks GitHub for a newer release. Unless the person `asked`, only good news is
    /// shown.
    pub fn check(&mut self, asked: bool, cx: &mut Context<Self>) {
        if matches!(
            self.state,
            State::Checking | State::Installing(_) | State::Installed(_)
        ) {
            return;
        }
        if asked {
            self.state = State::Checking;
            cx.notify();
        }
        let check = self.steps.check;
        let found = cx.background_executor().spawn(async move { check() });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            this.update(cx, |this, cx| this.checked(found, asked, cx))
                .ok();
        })
        .detach();
    }

    fn checked(
        &mut self,
        found: Result<Option<Release>, String>,
        asked: bool,
        cx: &mut Context<Self>,
    ) {
        // A quiet check may end after one that the person asked for.
        if !asked && !matches!(self.state, State::Quiet) {
            return;
        }
        self.state = match found {
            Ok(Some(release)) => State::Found(release),
            Ok(None) => {
                cx.emit(Action::Newest);
                if asked { State::Newest } else { State::Quiet }
            }
            Err(why) if asked => State::Failed { why, release: None },
            Err(_) => State::Quiet,
        };
        cx.notify();
    }

    fn install(&mut self, release: Release, cx: &mut Context<Self>) {
        let Some(app) = self.app.clone() else {
            return;
        };
        self.state = State::Installing(release.version);
        cx.notify();
        let install = self.steps.install;
        let done = cx.background_executor().spawn(async move {
            let done = install(&release, &app);
            (done, release, app)
        });
        cx.spawn(async move |this, cx| {
            let (done, release, app) = done.await;
            this.update(cx, |this, cx| {
                this.state = match done {
                    Ok(()) => {
                        cx.emit(Action::Restart(app));
                        State::Installed(release.version)
                    }
                    Err(why) => State::Failed {
                        why,
                        release: Some(release),
                    },
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn says(&self) -> Option<SharedString> {
        Some(match &self.state {
            State::Quiet => return None,
            State::Checking => "Looking for a newer Neon…".into(),
            State::Newest => format!("Neon {} is the newest version.", Version::current()).into(),
            State::Found(release) => format!("Neon {} is out.", release.version).into(),
            State::Installing(version) => format!("Installing Neon {version}…").into(),
            State::Installed(version) => {
                format!("Neon {version} is installed. Restart to use it.").into()
            }
            State::Failed { why, .. } => why.clone().into(),
        })
    }

    /// A release this app can be replaced with, and what its button says.
    fn offer(&self) -> Option<(&'static str, &Release)> {
        let (label, release) = match &self.state {
            State::Found(release) => ("Install and Restart", release),
            State::Failed {
                release: Some(release),
                ..
            } => ("Try Again", release),
            _ => return None,
        };
        (self.can_install() && release.has_image()).then_some((label, release))
    }
}

impl Render for UpdateBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(says) = self.says() else {
            return div();
        };
        let theme = cx.theme();
        let failed = matches!(self.state, State::Failed { .. });
        let busy = matches!(self.state, State::Checking | State::Installing(_));
        let page = match &self.state {
            State::Found(release)
            | State::Failed {
                release: Some(release),
                ..
            } => Some(release.page.clone()),
            State::Failed { .. } => Some(PAGE.to_owned()),
            _ => None,
        };
        let offer = self
            .offer()
            .map(|(label, release)| (label, release.clone()));
        let button = |id: &'static str, label: &'static str| Button::new(id).small().label(label);
        div()
            .flex_none()
            .w_full()
            .min_h(px(40.))
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .text_sm()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(failed, |text| text.text_color(theme.danger))
                    .child(says),
            )
            .when_some(page, |bar, page| {
                let label = match &self.state {
                    State::Found(release) if release.has_image() => "What's New",
                    _ => "Open Release Page",
                };
                bar.child(
                    button("release-page", label)
                        .ghost()
                        .on_click(move |_, _, cx| cx.open_url(&page)),
                )
            })
            .when_some(offer, |bar, (label, release)| {
                bar.child(
                    button("install-update", label)
                        .primary()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.install(release.clone(), cx);
                        })),
                )
            })
            .when(matches!(self.state, State::Installed(_)), |bar| {
                bar.child(button("restart", "Restart").primary().on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(app) = &this.app {
                            cx.emit(Action::Restart(app.clone()));
                        }
                    },
                )))
            })
            .when(!busy, |bar| {
                bar.child(
                    button("hide-update", "Later")
                        .when(!matches!(self.state, State::Found(_)), |it| {
                            it.label("Close")
                        })
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state = State::Quiet;
                            cx.notify();
                        })),
                )
            })
    }
}
