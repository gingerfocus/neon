//! Manage local skill links and deploy skills and shared instructions over SSH.

use std::path::{Path, PathBuf};

use crate::skill_links::{Skill, Skills};
use gpui_kit::{
    App, Context, Entity, EventEmitter, FontWeight, PathPromptOptions, Render, SharedString,
    Subscription, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};

pub enum Action {
    /// The user chose the folder that holds the skills.
    Folder(PathBuf),
    /// Show a skill's file.
    Open(PathBuf),
    Destinations(Vec<String>),
    AgentFile(PathBuf),
    Close,
}

pub struct SkillsPage {
    /// The folder the user chose, whether or not it is there.
    folder: Option<PathBuf>,
    /// Where agents look for skills. `None` when there is no home folder.
    home: Option<PathBuf>,
    /// The folder to offer when none is chosen.
    suggested: PathBuf,
    found: Option<Skills>,
    skills: Vec<Skill>,
    leftovers: usize,
    /// Why the folder cannot be read.
    unreadable: Option<String>,
    /// Why the last button did not work.
    problem: Option<String>,
    /// The name being typed for a new skill.
    naming: Option<(Entity<InputState>, Subscription)>,
    destinations: Vec<String>,
    agent_file: Option<PathBuf>,
    host_field: Option<Entity<InputState>>,
    deploying: bool,
    deployed: Option<String>,
}

impl EventEmitter<Action> for SkillsPage {}

impl SkillsPage {
    pub fn new(folder: Option<PathBuf>, home: Option<PathBuf>, vault: &Path) -> Self {
        Self {
            folder,
            home,
            suggested: vault.join("Skills"),
            found: None,
            skills: Vec::new(),
            leftovers: 0,
            unreadable: None,
            problem: None,
            naming: None,
            destinations: Vec::new(),
            agent_file: None,
            host_field: None,
            deploying: false,
            deployed: None,
        }
    }

    pub fn configure_deployment(&mut self, destinations: Vec<String>, agent_file: Option<PathBuf>) {
        self.destinations = destinations;
        self.agent_file = agent_file;
    }

    fn ask_agent_file(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose AGENT.md".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(files))) = chosen.await
                && let Some(file) = files.into_iter().next()
            {
                this.update(cx, |this, cx| {
                    this.agent_file = Some(file.clone());
                    cx.emit(Action::AgentFile(file));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn add_destination(&mut self, cx: &mut Context<Self>) {
        let Some(field) = &self.host_field else {
            return;
        };
        let host = field.read(cx).value().trim().to_owned();
        if !crate::deploy::valid_host(&host) {
            self.problem = Some("Enter an SSH alias or user@host, such as brickbook.".into());
        } else if !self.destinations.contains(&host) {
            self.destinations.push(host);
            self.problem = None;
            cx.emit(Action::Destinations(self.destinations.clone()));
        }
        cx.notify();
    }

    fn deploy(&mut self, host: Option<String>, instructions: bool, cx: &mut Context<Self>) {
        if self.deploying {
            return;
        }
        let skills = self.found.clone();
        let file = self.agent_file.clone();
        self.deploying = true;
        self.problem = None;
        self.deployed = None;
        let job = cx.background_executor().spawn(async move {
            let payload = if instructions {
                file.as_deref()
                    .ok_or_else(|| std::io::Error::other("Choose AGENT.md first."))
                    .and_then(crate::deploy::instructions_payload)
            } else {
                skills
                    .as_ref()
                    .ok_or_else(|| std::io::Error::other("Choose a skills folder first."))
                    .and_then(crate::deploy::skills_payload)
            }?;
            crate::deploy::install(host.as_deref(), payload)
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                this.deploying = false;
                match result {
                    Ok(message) => this.deployed = Some(message),
                    Err(error) => this.problem = Some(format!("Deployment failed: {error}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn deployment(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let busy = self.deploying;
        let mut view = div().pt_5().flex().flex_col().gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Deploy to machines"))
            .child("SSH uses your configured aliases and keys. Destinations need Python 3. Deploy Skills copies every skill and its supporting files; deploy again after editing.")
            .child(line(cx)
                .child(div().flex_1().child(self.agent_file.as_ref().map(|p| self.short(p)).unwrap_or_else(|| "Choose your shared AGENT.md instructions.".into())))
                .child(Button::new("choose-agent-file").small().outline().label("Choose AGENT.md…")
                    .disabled(busy).on_click(cx.listener(|this, _, _, cx| this.ask_agent_file(cx)))))
            .child(line(cx)
                .child(div().flex_1().child("This computer"))
                .child(Button::new("local-agent-file").small().outline().label("Deploy AGENT.md")
                    .disabled(busy || self.agent_file.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.deploy(None, true, cx)))));
        for host in &self.destinations {
            let (skills_host, agent_host, removed) = (host.clone(), host.clone(), host.clone());
            view = view.child(
                line(cx)
                    .child(div().flex_1().child(host.clone()))
                    .child(
                        Button::new(format!("deploy-skills:{host}"))
                            .small()
                            .outline()
                            .label("Deploy Skills")
                            .disabled(busy || self.found.is_none())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.deploy(Some(skills_host.clone()), false, cx)
                            })),
                    )
                    .child(
                        Button::new(format!("deploy-agent:{host}"))
                            .small()
                            .outline()
                            .label("Deploy AGENT.md")
                            .disabled(busy || self.agent_file.is_none())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.deploy(Some(agent_host.clone()), true, cx)
                            })),
                    )
                    .child(
                        Button::new(format!("remove-host:{host}"))
                            .small()
                            .ghost()
                            .label("Forget")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.destinations.retain(|host| host != &removed);
                                cx.emit(Action::Destinations(this.destinations.clone()));
                                cx.notify();
                            })),
                    ),
            );
        }
        if let Some(field) = &self.host_field {
            view = view.child(
                line(cx)
                    .child(div().w(px(260.)).child(Input::new(field).small()))
                    .child(
                        Button::new("add-ssh-host")
                            .small()
                            .outline()
                            .label("Add Machine")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.add_destination(cx))),
                    ),
            );
        }
        view.when(busy, |view| view.child("Deploying…"))
            .when_some(self.deployed.clone(), |view, message| view.child(message))
    }

    #[cfg(test)]
    pub fn set_home(&mut self, home: &Path) {
        self.home = Some(home.to_path_buf());
    }

    /// Reads the folder and the links again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.unreadable = self.read().err();
        if self.unreadable.is_some() {
            self.found = None;
            self.skills.clear();
            self.leftovers = 0;
        }
        cx.notify();
    }

    fn read(&mut self) -> Result<(), String> {
        let Some(folder) = &self.folder else {
            return Ok(());
        };
        let home = self.home.as_ref().ok_or("There is no home folder.")?;
        let cannot = |error| format!("Cannot read {}: {error}", folder.display());
        let skills = Skills::open(folder, home).map_err(cannot)?;
        self.skills = skills.list().map_err(cannot)?;
        self.leftovers = skills.leftovers().len();
        self.found = Some(skills);
        Ok(())
    }

    fn choose(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.problem = None;
        self.folder = Some(folder.clone());
        self.refresh(cx);
        cx.emit(Action::Folder(folder));
    }

    fn use_suggested(&mut self, cx: &mut Context<Self>) {
        match std::fs::create_dir_all(&self.suggested) {
            Ok(()) => self.choose(self.suggested.clone(), cx),
            Err(error) => {
                self.problem = Some(format!("Could not make the folder: {error}"));
                cx.notify();
            }
        }
    }

    fn ask_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(folders))) = chosen.await
                && let Some(folder) = folders.into_iter().next()
            {
                this.update(cx, |this, cx| this.choose(folder, cx)).ok();
            }
        })
        .detach();
    }

    /// Carries out a button and shows what is on disk afterwards.
    fn run(
        &mut self,
        what: &str,
        step: impl FnOnce(&Skills) -> std::io::Result<()>,
        cx: &mut Context<Self>,
    ) {
        if let Some(skills) = &self.found {
            let result = step(skills);
            self.problem = result
                .err()
                .map(|error| format!("Could not {what}: {error}"));
        }
        self.refresh(cx);
    }

    fn ask_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| InputState::new(window, cx).placeholder("name-of-the-skill"));
        let typed = cx.subscribe(&field, |this: &mut Self, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.create(cx);
            }
        });
        field.update(cx, |field, cx| field.focus(window, cx));
        self.naming = Some((field, typed));
        cx.notify();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let (Some((field, _)), Some(skills)) = (&self.naming, &self.found) else {
            return;
        };
        match skills.create(field.read(cx).value().trim()) {
            Ok(file) => {
                self.naming = None;
                self.problem = None;
                cx.emit(Action::Open(file));
            }
            Err(error) => self.problem = Some(format!("Could not make the skill: {error}")),
        }
        self.refresh(cx);
    }

    /// Says who has a skill, and what is wrong with it.
    fn status(&self, skill: &Skill) -> String {
        let mut parts = Vec::new();
        if skill.manual {
            parts.push("Only when you ask".to_owned());
        }
        if skill.linked.is_empty() {
            parts.push("Off".to_owned());
        } else {
            parts.push(format!("On for {}", skill.linked.join(", ")));
            if !skill.missing.is_empty() {
                parts.push(format!("not for {}", skill.missing.join(", ")));
            }
        }
        if skill.misplaced {
            parts.push("also linked for agents that may start it on their own".to_owned());
        }
        parts.join(" · ")
    }

    /// A path as people write it.
    fn short(&self, path: &Path) -> String {
        match self.home.as_ref().map(|home| path.strip_prefix(home)) {
            Some(Ok(rest)) => format!("~/{}", rest.display()),
            _ => path.display().to_string(),
        }
    }

    fn row(&self, skill: &Skill, cx: &Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let name = skill.name.clone();
        let (file, toggled) = (name.clone(), name.clone());
        let warnings =
            skill
                .problem
                .iter()
                .map(|problem| format!("{problem}, so agents may leave it out."))
                .chain(skill.taken.iter().map(|path| {
                    format!("Something else is at {}. Neon leaves it.", self.short(path))
                }));
        let button = if skill.can_link() {
            Button::new(format!("link:{name}"))
                .label(if skill.linked.is_empty() {
                    "Turn On"
                } else {
                    "Update"
                })
                .outline()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run("turn it on", |skills| skills.link(&toggled), cx);
                }))
        } else {
            Button::new(format!("unlink:{name}"))
                .label("Turn Off")
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run("turn it off", |skills| skills.unlink(&toggled), cx);
                }))
        };
        line(cx)
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .child(div().font_weight(FontWeight::MEDIUM).child(name.clone()))
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .line_clamp(2)
                            .child(skill.description.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.status(skill)),
                    )
                    .children(
                        warnings.map(|text| div().text_xs().text_color(theme.danger).child(text)),
                    ),
            )
            .child(
                Button::new(format!("edit:{name}"))
                    .small()
                    .ghost()
                    .label("Open")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(skills) = &this.found {
                            cx.emit(Action::Open(skills.file(&file)));
                        }
                    })),
            )
            // With every place taken there is nothing to turn on or off.
            .when(skill.can_link() || !skill.linked.is_empty(), |row| {
                row.child(button.small())
            })
    }

    /// The question which folder to use, when there is no answer yet.
    fn question(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        div()
            .py_5()
            .flex()
            .flex_col()
            .gap_3()
            .max_w(px(520.))
            .child(
                "Keep your skills in one folder. Neon links the ones you turn on to Claude \
                 Code, Codex and the other agents on this computer.",
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("use-suggested")
                            .small()
                            .primary()
                            .label(SharedString::from(format!(
                                "Use {}",
                                self.short(&self.suggested)
                            )))
                            .on_click(cx.listener(|this, _, _, cx| this.use_suggested(cx))),
                    )
                    .child(folder_button("Choose Another Folder…", cx)),
            )
    }
}

fn folder_button(label: &'static str, cx: &Context<SkillsPage>) -> Button {
    Button::new("skills-folder")
        .small()
        .outline()
        .label(label)
        .on_click(cx.listener(|this, _, window, cx| this.ask_folder(window, cx)))
}

fn line(cx: &App) -> gpui_kit::Div {
    div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .py_3()
        .border_b_1()
        .border_color(cx.theme().border)
}

impl Render for SkillsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.host_field.is_none() {
            self.host_field = Some(
                cx.new(|cx| InputState::new(window, cx).placeholder("SSH alias or user@host")),
            );
        }
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let ready = self.found.is_some();
        let problems = self.problem.iter().chain(&self.unreadable);
        div()
            .id("skills-page")
            .size_full()
            .overflow_y_scroll()
            .p_5()
            .text_sm()
            .child(
                line(cx)
                    .child(
                        div()
                            .flex_1()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Skills"),
                    )
                    .when(ready, |row| {
                        row.child(
                            Button::new("new-skill")
                                .small()
                                .outline()
                                .label("New Skill")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.ask_name(window, cx)),
                                ),
                        )
                    })
                    .child(
                        Button::new("skills-done")
                            .small()
                            .ghost()
                            .label("Done")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Action::Close))),
                    ),
            )
            .children(problems.map(|text| div().pt_3().text_color(danger).child(text.clone())))
            .when_some(self.folder.as_ref(), |page, folder| {
                page.child(
                    line(cx)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.))
                                .truncate()
                                .text_color(muted)
                                .child(self.short(folder)),
                        )
                        .child(folder_button("Change Folder…", cx)),
                )
            })
            .when(self.folder.is_none(), |page| page.child(self.question(cx)))
            .when_some(self.naming.as_ref(), |page, (field, _)| {
                page.child(
                    line(cx)
                        .child(div().w(px(260.)).child(Input::new(field).small()))
                        .child(
                            Button::new("create-skill")
                                .small()
                                .primary()
                                .label("Create")
                                .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                        )
                        .child(
                            Button::new("cancel-skill")
                                .small()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.naming = None;
                                    this.problem = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(self.deployment(cx))
            .children(self.skills.iter().map(|skill| self.row(skill, cx)))
            .when(ready && self.skills.is_empty(), |page| {
                page.child(div().py_3().text_color(muted).child("No skills yet."))
            })
            .when(self.leftovers > 0, |page| {
                page.child(
                    line(cx)
                        .child(div().flex_1().child(match self.leftovers {
                            1 => "1 link leads to a skill that is gone.".to_owned(),
                            count => format!("{count} links lead to skills that are gone."),
                        }))
                        .child(
                            Button::new("clear-leftovers")
                                .small()
                                .outline()
                                .label("Remove Links")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run("remove the links", Skills::remove_leftovers, cx);
                                })),
                        ),
                )
            })
    }
}
