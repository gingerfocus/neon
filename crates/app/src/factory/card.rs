//! One card: everything Kamio's card page shows, and the links into the vault.

use std::{collections::HashMap, sync::Arc, time::Duration};

use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, ExternalPaths, FontWeight, Image, ImageFormat,
    ImageSource, ObjectFit, PathPromptOptions, ScrollHandle, SharedString, Subscription, Task,
    TestSupportExt as _, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        text::TextView,
    },
    div, img, point,
    prelude::*,
    px,
};
use neon_kamio::{
    Client, Error,
    factory::{
        Artifact, CARD_NEEDS, Card, CardDetail, CardReviews, Checkpoint, Column, ContextPack,
        FileDetail, Impact, Pull, Review, Settings, Timeline, Verification,
    },
};

use super::{
    Action, Factory, Purpose, View, Wanted, ago, board, card_link, detail_note, forms::Picker,
    input, status::state_badge,
};
use crate::brand::{self, Tone};

/// How often a card with a run or a check under way is read again: the change feed
/// reports neither.
const LIVE_POLL: Duration = Duration::from_secs(5);
/// Screenshots larger than this are only offered for saving.
const INLINE_IMAGE: u64 = 10 << 20;
/// How far j and k move the page.
const STEP: f32 = 80.;

pub(super) struct CardView {
    pub id: String,
    pub detail: Option<CardDetail>,
    verification: Verification,
    context: Option<ContextPack>,
    reviews: CardReviews,
    checkpoints: Vec<Checkpoint>,
    /// The chosen claim; the newest if `None`.
    epoch: Option<i64>,
    timeline: Option<Timeline>,
    images: HashMap<String, Arc<Image>>,
    /// The open report or note, and what depends on it.
    file: Option<(FileDetail, Vec<Impact>)>,
    /// The open verdict log.
    log: Option<(String, String)>,
    /// The subjects of the patch's commits.
    commits: Option<(String, Result<Vec<String>, String>)>,
    repo: Entity<InputState>,
    model: Entity<InputState>,
    effort: Entity<InputState>,
    needs: Vec<String>,
    message: Entity<InputState>,
    scroll: ScrollHandle,
    /// Raised by each read, so an older reply is not shown over a newer one.
    seq: u64,
    poll: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl CardView {
    /// Stops asking Kamio for anything.
    pub fn stop(&mut self) {
        self.poll = None;
    }
}

/// Nothing from an older server that does not know what was asked for. Any other
/// failure stays one, so that it is not taken for an empty answer.
fn if_offered<T: Default>(result: Result<T, Error>) -> Result<T, Error> {
    match result {
        Err(Error::NotFound(_)) => Ok(T::default()),
        other => other,
    }
}

struct Loaded {
    detail: CardDetail,
    verification: Verification,
    context: Option<ContextPack>,
    reviews: CardReviews,
    checkpoints: Vec<Checkpoint>,
    timeline: Option<Timeline>,
    images: Vec<(String, Vec<u8>)>,
    commits: Option<(String, Result<Vec<String>, String>)>,
}

fn read(
    client: &Client,
    id: &str,
    epoch: Option<i64>,
    had: &[String],
    patch: Option<&str>,
) -> Result<Loaded, Error> {
    let detail = client.factory_card(id)?;
    let verification = client.factory_verification(id)?;
    let context = client.factory_context(id).unwrap_or_default();
    let reviews = if_offered(client.factory_reviews(id))?;
    let checkpoints = if_offered(client.factory_checkpoints(id))?;
    let timeline = match epoch {
        Some(epoch) => Some(client.factory_timeline(id, Some(epoch))?),
        None => None,
    };
    let artifacts = &timeline.as_ref().unwrap_or(&detail.timeline).artifacts;
    let images = fetch_images(client, id, artifacts, had);
    let commits = detail
        .card
        .patch
        .as_deref()
        .filter(|id| Some(*id) != patch)
        .map(|artifact| {
            let found = client
                .factory_artifact(id, artifact)
                .map(|bytes| commits(&String::from_utf8_lossy(&bytes)))
                .map_err(|e| e.to_string());
            (artifact.to_owned(), found)
        });
    Ok(Loaded {
        detail,
        verification,
        context,
        reviews,
        checkpoints,
        timeline,
        images,
        commits,
    })
}

fn image_format(content_type: &str) -> Option<ImageFormat> {
    match content_type {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

fn fetch_images(
    client: &Client,
    card: &str,
    artifacts: &[Artifact],
    had: &[String],
) -> Vec<(String, Vec<u8>)> {
    artifacts
        .iter()
        .filter(|a| image_format(&a.content_type).is_some() && a.size <= INLINE_IMAGE)
        .filter(|a| !had.contains(&a.id))
        .filter_map(|a| Some((a.id.clone(), client.factory_artifact(card, &a.id).ok()?)))
        .collect()
}

/// The subjects of the commits in `git format-patch` output.
pub(super) fn commits(patch: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut lines = patch.lines().peekable();
    while let Some(line) = lines.next() {
        let start = line.strip_prefix("From ").and_then(|r| r.split(' ').next());
        if !start
            .is_some_and(|hash| hash.len() >= 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        while let Some(header) = lines.next() {
            if header.is_empty() {
                break;
            }
            let Some(subject) = header.strip_prefix("Subject: ") else {
                continue;
            };
            let mut subject = subject.to_owned();
            while let Some(more) = lines.next_if(|l| l.starts_with([' ', '\t'])) {
                subject.push(' ');
                subject.push_str(more.trim());
            }
            let subject = match subject.strip_prefix("[PATCH") {
                Some(rest) => rest.split_once("] ").map_or(rest, |(_, s)| s).to_owned(),
                None => subject,
            };
            found.push(subject);
        }
    }
    found
}

/// A name from Kamio made safe to suggest as a file name.
fn file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_start_matches('.').trim();
    if name.is_empty() {
        "file".into()
    } else {
        name.into()
    }
}

fn downloads() -> std::path::PathBuf {
    std::env::home_dir()
        .map(|home| home.join("Downloads"))
        .filter(|folder| folder.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

fn verdict_tone(verdict: &str) -> (Tone, IconName) {
    match verdict {
        "pass" => (Tone::Ok, IconName::Check),
        "fail" => (Tone::Bad, IconName::X),
        "stale" => (Tone::Neutral, IconName::RotateCcw),
        "error" => (Tone::Bad, IconName::TriangleAlert),
        _ => (Tone::Warn, IconName::TriangleAlert),
    }
}

pub(super) fn reference_tone(status: &str) -> (Tone, IconName) {
    match status {
        "current" => (Tone::Ok, IconName::Check),
        "recheck" => (Tone::Warn, IconName::RefreshCw),
        "stale" => (Tone::Bad, IconName::TriangleAlert),
        _ => (Tone::Neutral, IconName::Link2),
    }
}

fn section(title: &'static str, cx: &App) -> gpui_kit::Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded(px(8.))
        .border_1()
        .border_color(cx.theme().border)
        .child(div().font_family(brand::SERIF).text_lg().child(title))
}

impl Factory {
    pub fn open_card(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.member() {
            // Shown once the board has been read.
            self.wanted = Some(Wanted::Card(id.to_owned()));
            return;
        }
        self.graph.stop();
        self.cursor = Some(id.to_owned());
        self.picker = None;
        self.overriding = None;
        (self.problem, self.info) = (None, None);
        if matches!(&self.view, View::Card(card) if card.id == id) {
            self.focus_board(window, cx);
            return self.reload_card(window, cx);
        }
        let card = self.card(id).cloned().unwrap_or_default();
        let repo = input(
            "owner/repo or URL",
            card.repo.as_deref().unwrap_or(""),
            window,
            cx,
        );
        let model = input("Model", card.model.as_deref().unwrap_or(""), window, cx);
        let effort = input("Effort", card.effort.as_deref().unwrap_or(""), window, cx);
        let message = input("Message to the card's agent", "", window, cx);
        let subs = vec![cx.subscribe_in(
            &message,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.send_message(window, cx);
                }
            },
        )];
        self.view = View::Card(Box::new(CardView {
            id: id.to_owned(),
            detail: None,
            verification: Verification::default(),
            context: None,
            reviews: CardReviews::default(),
            checkpoints: Vec::new(),
            epoch: None,
            timeline: None,
            images: HashMap::new(),
            file: None,
            log: None,
            commits: None,
            repo,
            model,
            effort,
            needs: card.needs,
            message,
            scroll: ScrollHandle::new(),
            seq: 0,
            poll: None,
            _subs: subs,
        }));
        self.focus_board(window, cx);
        self.reload_card(window, cx);
    }

    fn view_card(&mut self) -> Option<&mut CardView> {
        match &mut self.view {
            View::Card(card) => Some(card),
            _ => None,
        }
    }

    pub(super) fn reload_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let (Some(client), generation) = (self.client.clone(), self.generation) else {
            return;
        };
        let Some(card) = self.view_card() else {
            return;
        };
        card.seq += 1;
        let (id, seq, epoch) = (card.id.clone(), card.seq, card.epoch);
        let had: Vec<String> = card.images.keys().cloned().collect();
        let patch = match &card.commits {
            Some((id, Ok(_))) => Some(id.clone()),
            _ => None,
        };
        let asked = id.clone();
        let job = cx
            .background_executor()
            .spawn(async move { read(&client, &asked, epoch, &had, patch.as_deref()) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation
                    || !matches!(&this.view, View::Card(c) if c.id == id && c.seq == seq)
                {
                    return;
                }
                match result {
                    Ok(loaded) => this.show_card(loaded, window, cx),
                    Err(Error::NotFound(_)) => {
                        this.show_board(window, cx);
                        this.problem = Some("That card is not on this board.".into());
                    }
                    Err(error) => this.problem = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_card(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.view_card() else {
            return;
        };
        let card = &loaded.detail.card;
        // Fill the next claim's fields when the card first shows, not over typing.
        if view.detail.is_none() {
            for (field, value) in [
                (&view.repo, &card.repo),
                (&view.model, &card.model),
                (&view.effort, &card.effort),
            ] {
                let value = value.clone().unwrap_or_default();
                field.update(cx, |input, cx| input.set_value(value, window, cx));
            }
            view.needs = card.needs.clone();
        }
        // Neither a run's timeline nor a check's progress comes by the feed.
        let working = card.column == Column::Working
            || loaded
                .verification
                .checks
                .iter()
                .any(|c| c.status == "pending" || c.status == "running");
        for (id, bytes) in loaded.images {
            let timeline = loaded.timeline.as_ref().unwrap_or(&loaded.detail.timeline);
            if let Some(format) = timeline
                .artifacts
                .iter()
                .find(|a| a.id == id)
                .and_then(|a| image_format(&a.content_type))
            {
                view.images
                    .insert(id, Arc::new(Image::from_bytes(format, bytes)));
            }
        }
        view.timeline = loaded.timeline;
        view.verification = loaded.verification;
        view.context = loaded.context;
        view.reviews = loaded.reviews;
        view.checkpoints = loaded.checkpoints;
        if loaded.detail.card.patch.is_none() {
            view.commits = None;
        } else if loaded.commits.is_some() {
            view.commits = loaded.commits;
        }
        let open_file = view.file.as_ref().map(|(f, _)| (f.file.id.clone(), f.rev));
        let newer = open_file.and_then(|(id, rev)| {
            let note = loaded.detail.notes.iter().find(|n| n.id == id)?;
            let shown = view.file.as_ref().map(|(f, _)| &f.file)?;
            (note.head != shown.head || note.withdrawn != shown.withdrawn).then_some((id, rev))
        });
        view.detail = Some(loaded.detail);
        if !working {
            view.poll = None;
        } else if view.poll.is_none() {
            view.poll = Some(Self::poll_card(window, cx));
        }
        if let Some((id, _)) = newer {
            self.open_file(id, None, window, cx);
        }
    }

    /// Reads the open card again every few seconds, while it is shown.
    fn poll_card(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(LIVE_POLL).await;
                if this
                    .update_in(cx, |this, window, cx| this.reload_card(window, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
    }

    fn choose_claim(&mut self, epoch: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.view_card() {
            view.epoch = Some(epoch);
        }
        self.reload_card(window, cx);
    }

    pub(super) fn open_file(
        &mut self,
        id: String,
        rev: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(client), generation) = (self.client.clone(), self.generation) else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            let file = client.factory_file(&id, rev)?;
            let impact = client.factory_impact(&id).unwrap_or_default();
            Ok::<_, Error>((file, impact))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(found) => {
                        if let Some(view) = this.view_card() {
                            view.file = Some(found);
                        }
                    }
                    Err(error) => this.problem = Some(error.to_string().into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_log(&mut self, verdict: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.view_card() else {
            return;
        };
        if view.log.as_ref().is_some_and(|(id, _)| *id == verdict) {
            view.log = None;
            return cx.notify();
        }
        let card = view.id.clone();
        let asked = verdict.clone();
        self.act(
            move |client| client.factory_verdict_log(&card, &asked),
            move |this, text, _, _| {
                if let Some(view) = this.view_card() {
                    view.log = Some((verdict, text));
                }
            },
            window,
            cx,
        );
    }

    /// Asks where to put an artifact and writes it there.
    fn save_artifact(
        &mut self,
        artifact: String,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = self.view_card().map(|v| v.id.clone()) else {
            return;
        };
        let asked = cx.prompt_for_new_path(&downloads(), Some(&file_name(name)));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = asked.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let shown = path.display().to_string();
                this.act(
                    move |client| {
                        let bytes = client.factory_artifact(&card, &artifact)?;
                        std::fs::write(&path, bytes).map_err(|e| Error::Store(e.to_string()))
                    },
                    move |this, (), _, _| this.info = Some(format!("Saved {shown}.").into()),
                    window,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    /// Fetches a recording and plays it in the computer's own player.
    fn play(&mut self, artifact: &Artifact, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.view_card().map(|v| v.id.clone()) else {
            return;
        };
        // The name is ours, so what comes down is only ever opened as a video.
        let ending = if artifact.content_type == "video/webm" {
            "webm"
        } else {
            "mp4"
        };
        let id: String = artifact
            .id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let path = std::env::temp_dir().join(format!("neon-factory-{id}.{ending}"));
        let artifact = artifact.id.clone();
        self.act(
            move |client| {
                let bytes = client.factory_artifact(&card, &artifact)?;
                std::fs::write(&path, bytes).map_err(|e| Error::Store(e.to_string()))?;
                Ok(path)
            },
            |_, path, _, cx| cx.open_with_system(&path),
            window,
            cx,
        );
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.view_card().map(|v| v.id.clone()) else {
            return;
        };
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.attach_files(card, paths, window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn pick_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(card) = self.view_card().map(|v| v.id.clone()) else {
            return;
        };
        let notes = match self.vault.list() {
            Ok(notes) => notes,
            Err(error) => {
                self.problem = Some(format!("Could not read the vault: {error}").into());
                return cx.notify();
            }
        };
        self.picker = Some(Picker::new(card, notes, window, cx));
        cx.notify();
    }

    fn send_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.view_card() else {
            return;
        };
        let (card, message) = (view.id.clone(), view.message.clone());
        let text = message.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.act(
            move |client| client.factory_message(&card, &text),
            move |this, _, window, cx| {
                message.update(cx, |input, cx| input.set_value("", window, cx));
                this.info = Some("Sent.".into());
            },
            window,
            cx,
        );
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.view_card() else {
            return;
        };
        let (card, needs) = (view.id.clone(), view.needs.clone());
        let fields = [view.repo.clone(), view.model.clone(), view.effort.clone()];
        let [repo, model, effort] = fields.map(|field| {
            let value = field.read(cx).value().trim().to_owned();
            (!value.is_empty()).then_some(value)
        });
        let settings = Settings {
            repo,
            model,
            effort,
            needs,
        };
        self.act(
            move |client| client.factory_configure(&card, &settings),
            |this, _, _, _| this.info = Some("Saved for the next claim.".into()),
            window,
            cx,
        );
    }

    pub(super) fn card_key(
        &mut self,
        key: &str,
        plain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !plain {
            return false;
        }
        let Some(view) = self.view_card() else {
            return false;
        };
        let scroll = view.scroll.clone();
        let message = view.message.clone();
        let link = card_link(&view.id);
        let note = view.detail.as_ref().map(detail_note);
        let step = |by: f32| {
            let offset = scroll.offset();
            let lowest = -scroll.max_offset().y;
            let y = (offset.y + px(by)).max(lowest).min(px(0.));
            scroll.set_offset(point(offset.x, y));
        };
        match key {
            "down" | "j" => step(-STEP),
            "up" | "k" => step(STEP),
            "left" | "h" => self.step_out(window, cx),
            "m" => message.update(cx, |input, cx| input.focus(window, cx)),
            "y" => {
                cx.write_to_clipboard(ClipboardItem::new_string(link));
                self.info = Some("Copied the card's link.".into());
            }
            "s" => {
                if let Some((title, body)) = note {
                    self.save_to_inbox(title, body, cx);
                }
            }
            "a" => self.pick_note(window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    pub(super) fn card_page(&self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let View::Card(view) = &self.view else {
            return div().into_any_element();
        };
        if let Some(picker) = &self.picker {
            return self.picker_page(picker, cx);
        }
        let muted = cx.theme().muted_foreground;
        let back = Button::new("card-back")
            .small()
            .ghost()
            .icon(IconName::ArrowLeft)
            .label(if self.from_graph { "Graph" } else { "Factory" })
            .tooltip("Back (Esc)")
            .on_click(cx.listener(|this, _, window, cx| this.step_out(window, cx)));
        let Some(detail) = &view.detail else {
            return div()
                .p_4()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .child(back)
                .child(div().text_color(muted).child("Loading…"))
                .into_any_element();
        };
        let card = &detail.card;
        let mut column = div()
            .w_full()
            .max_w(px(900.))
            .flex()
            .flex_col()
            .gap_3()
            .child(self.card_head(detail, back, cx))
            .child(self.progress(detail, cx));
        if card.patch.is_some() {
            column = column.child(self.patch(view, card, cx));
        }
        let verification = &view.verification;
        if card.column == Column::Review
            || !verification.verdicts.is_empty()
            || !verification.overrides.is_empty()
        {
            column = column.child(self.verification(view, card, cx));
        }
        if let Some(pull) = &card.pull {
            column = column.child(Self::pull_request(card, pull, cx));
        }
        if !(view.reviews.received.is_empty() && view.reviews.given.is_empty()) {
            column = column.child(self.reviews(&view.reviews, cx));
        }
        if !view.checkpoints.is_empty() {
            column = column.child(Self::checkpoints(&view.checkpoints, cx));
        }
        column = column.child(self.attachments(detail, cx));
        if !detail.notes.is_empty() {
            column = column.child(self.reports(view, detail, cx));
        }
        if let Some(context) = &view.context {
            column = column.child(Self::context_pack(context, cx));
        }
        column = column
            .child(self.timeline(view, detail, cx))
            .child(self.messages(view, card, cx))
            .child(self.next_claim(view, cx));
        let id = card.id.clone();
        div()
            .id("card-page")
            .test_support()
            .size_full()
            .track_scroll(&view.scroll)
            .overflow_y_scroll()
            .p_4()
            .drag_over::<ExternalPaths>({
                let drop = cx.theme().drop_target;
                move |style, _, _, _| style.bg(drop)
            })
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.attach_files(id.clone(), paths.paths().to_vec(), window, cx);
            }))
            .child(column)
            .into_any_element()
    }

    fn card_head(&self, detail: &CardDetail, back: Button, cx: &mut Context<Self>) -> AnyElement {
        let card = &detail.card;
        let muted = cx.theme().muted_foreground;
        let (title, body) = detail_note(detail);
        let link = card_link(&card.id);
        let web = format!("/factory/cards/{}", card.id);
        let tools = div()
            .flex()
            .flex_wrap()
            .gap_1()
            .child(
                Button::new("card-save")
                    .small()
                    .ghost()
                    .icon(IconName::Inbox)
                    .label("Save to Inbox")
                    .tooltip("Save this card as a note (S)")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save_to_inbox(title.clone(), body.clone(), cx)
                    })),
            )
            .child(
                Button::new("card-link")
                    .small()
                    .ghost()
                    .icon(IconName::Link)
                    .label("Copy link")
                    .tooltip("Copy its neon:// link for a note (Y)")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                        this.info = Some("Copied the card's link.".into());
                        cx.notify();
                    })),
            )
            .child(
                Button::new("card-web")
                    .small()
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .label("Open on Kamio")
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(Action::OpenKamio(web.clone()))),
                    ),
            );
        let (icon, tone) = board::lane(card.column);
        let mut badges = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(brand::badge(tone, icon, card.column.title(), cx));
        if let Some((icon, tone, name)) = board::kind(&card.kind) {
            badges = badges.child(brand::badge(tone, icon, name, cx));
        }
        if let Some(pool) = &card.pool {
            badges = badges.child(brand::badge(Tone::Info, IconName::Server, pool.clone(), cx));
        }
        if let Some(standing) = &card.standing {
            badges = badges.child(state_badge(standing, cx));
        }
        if let Some(issue) = &card.issue {
            let url = issue.url.clone();
            badges = badges.child(
                Button::new("card-issue-link")
                    .xsmall()
                    .ghost()
                    .icon(IconName::CircleDot)
                    .label(format!("{}#{}", issue.repo, issue.number))
                    .tooltip("The GitHub issue it was filed from")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.follow(&url, window, cx)),
                    ),
            );
        }
        if let Some(parent) = card.parent.clone() {
            let name = self
                .card(&parent)
                .map_or_else(|| parent.clone(), |p| p.title.clone());
            badges = badges.child(
                Button::new("card-parent")
                    .xsmall()
                    .ghost()
                    .icon(IconName::ArrowUp)
                    .label(format!("Parent: {name}"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_card(&parent, window, cx)),
                    ),
            );
        }
        for dep in card.deps.clone() {
            let found = self.card(&dep);
            let name = found.map_or_else(|| dep.clone(), |p| p.title.clone());
            let done = found.is_some_and(|p| p.column == Column::Done);
            let icon = if done {
                IconName::Check
            } else {
                IconName::Clock
            };
            badges = badges.child(
                Button::new(format!("dep:{dep}"))
                    .xsmall()
                    .ghost()
                    .icon(icon)
                    .label(format!("Needs: {name}"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_card(&dep, window, cx)),
                    ),
            );
        }
        if card.updated > 0 {
            badges = badges.child(div().text_xs().text_color(muted).child(ago(card.updated)));
        }
        let mut moves = div().flex().flex_wrap().items_center().gap_2();
        for (at, (to, label)) in card.moves().into_iter().enumerate() {
            let (id, busy) = (card.id.clone(), self.busy);
            let key = match to {
                Column::Queued => "Q",
                Column::Working => "Shift+Q",
                Column::Loaded => "B",
                _ => "D",
            };
            let button = Button::new(format!("move:{}", to.title()))
                .small()
                .label(label)
                .tooltip(format!("{label} ({key})"))
                .disabled(busy)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.move_card(&id, to, window, cx)),
                );
            moves = moves.child(if at == 0 {
                button.primary()
            } else {
                button.outline()
            });
        }
        let id = card.id.clone();
        moves = moves.child(
            Button::new("card-remove")
                .small()
                .ghost()
                .icon(IconName::Trash)
                .label("Remove")
                .text_color(Tone::Bad.color(cx))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.remove_card(&id, window, cx)),
                ),
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(back)
                    .child(div().flex_1())
                    .child(tools),
            )
            .when_some(card.repo.clone(), |head, repo| {
                head.child(
                    div()
                        .font_family("Menlo")
                        .text_xs()
                        .text_color(cx.theme().link)
                        .child(repo),
                )
            })
            .child(
                div()
                    .id("card-title")
                    .test_support()
                    .aria_label(card.title.clone())
                    .font_family(brand::SERIF)
                    .text_2xl()
                    .child(card.title.clone()),
            )
            .child(badges)
            .child(moves)
            .into_any_element()
    }

    fn progress(&self, detail: &CardDetail, cx: &mut Context<Self>) -> AnyElement {
        let card = &detail.card;
        let muted = cx.theme().muted_foreground;
        let mut progress = section("Progress", cx);
        progress = match &card.summary {
            Some(summary) => progress.child(summary.clone()),
            None => progress.child(div().text_color(muted).child("No progress yet.")),
        };
        if let Some(blocked) = &card.blocked {
            progress = progress.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(Tone::Bad.color(cx))
                    .child(Icon::new(IconName::TriangleAlert).small())
                    .child(div().flex_1().min_w_0().child(blocked.clone())),
            );
        }
        let body = if detail.body.is_empty() {
            div()
                .text_color(muted)
                .child("No description.")
                .into_any_element()
        } else {
            markdown("card-issue", &detail.body, cx)
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(progress)
            .child(section("Issue", cx).child(body))
            .into_any_element()
    }

    fn patch(&self, view: &CardView, card: &Card, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let patch = card.patch.clone().unwrap_or_default();
        let name = format!("{}.patch", card.id);
        let am = format!("git am -3 {name}");
        let mut found = section("Patch", cx);
        match &view.commits {
            Some((_, Ok(commits))) => {
                for subject in commits {
                    found = found.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Icon::new(IconName::GitCommitHorizontal).small())
                            .child(div().flex_1().min_w_0().child(subject.clone())),
                    );
                }
            }
            Some((_, Err(why))) => {
                found = found.child(div().text_color(Tone::Bad.color(cx)).child(why.clone()));
            }
            None => found = found.child(div().text_color(muted).child("Loading…")),
        }
        let save = name.clone();
        found
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().font_family("Menlo").text_xs().child(am.clone()))
                    .child(
                        Button::new("patch-copy")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .label("Copy")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(am.clone()))
                            }),
                    )
                    .child(
                        Button::new("patch-save")
                            .xsmall()
                            .outline()
                            .icon(IconName::Download)
                            .label("Save patch…")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_artifact(patch.clone(), &save, window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn verification(&self, view: &CardView, card: &Card, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let found = &view.verification;
        let mut list = section("Verification", cx);
        for check in found
            .checks
            .iter()
            .filter(|c| c.status == "pending" || c.status == "running")
        {
            list = list.child(div().flex().child(brand::badge(
                Tone::Info,
                IconName::Loader,
                format!("{} {}", check.kind, check.status),
                cx,
            )));
        }
        for verdict in &found.verdicts {
            let shown = if verdict.stale {
                "stale"
            } else {
                &verdict.verdict
            };
            let (tone, icon) = verdict_tone(shown);
            let mut row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(brand::badge(tone, icon, shown.to_owned(), cx))
                .child(div().text_xs().text_color(muted).child(format!(
                    "claim {} · {} · {} · {} · {}",
                    verdict.epoch,
                    verdict.kind,
                    verdict.mode,
                    verdict.lab_name,
                    ago(verdict.created)
                )));
            if verdict.log_pin.is_some() {
                let id = verdict.id.clone();
                row = row.child(
                    Button::new(format!("log:{}", verdict.id))
                        .xsmall()
                        .ghost()
                        .label("Log")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_log(id.clone(), window, cx)
                        })),
                );
            }
            list = list.child(row);
            if !verdict.summary.is_empty() {
                list = list.child(div().child(verdict.summary.clone()));
            }
            if let Some((id, log)) = &view.log
                && *id == verdict.id
            {
                list = list.child(
                    div()
                        .id("verdict-log")
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .p_2()
                        .rounded(px(6.))
                        .bg(cx.theme().muted)
                        .font_family("Menlo")
                        .text_xs()
                        .child(log.clone()),
                );
            }
        }
        for over in &found.overrides {
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(brand::badge(Tone::Warn, IconName::Flag, "Override", cx))
                    .child(format!("{}: {}", over.user_name, over.reason))
                    .child(div().text_xs().text_color(muted).child(format!(
                        "claim {} · {}",
                        over.epoch,
                        ago(over.created)
                    ))),
            );
        }
        if found.verdicts.is_empty() && found.checks.is_empty() {
            list = list.child(div().text_color(muted).child("Not checked yet."));
        }
        if card.column == Column::Review {
            let id = card.id.clone();
            list = list.child(
                div().flex().child(
                    Button::new("check-again")
                        .xsmall()
                        .outline()
                        .icon(IconName::ShieldCheck)
                        .label("Check again")
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let id = id.clone();
                            this.act(
                                move |client| client.factory_recheck_card(&id),
                                |this, (), _, _| {
                                    this.info = Some("Asked the lab to check again.".into())
                                },
                                window,
                                cx,
                            );
                        })),
                ),
            );
        }
        list.into_any_element()
    }

    fn pull_request(card: &Card, pull: &Pull, cx: &mut Context<Self>) -> AnyElement {
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(state_badge(&pull.stage, cx));
        let name = match pull.number {
            Some(number) => format!("{}#{number}", pull.repo),
            None => pull.repo.clone(),
        };
        row = match pull.url.clone() {
            Some(url) => row.child(
                Button::new("card-pull")
                    .xsmall()
                    .ghost()
                    .icon(IconName::GitPullRequest)
                    .label(name)
                    .tooltip("Open it on GitHub")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.follow(&url, window, cx)),
                    ),
            ),
            None => row.child(name),
        };
        row = row.child(
            div()
                .font_family("Menlo")
                .text_xs()
                .child(pull.branch.clone()),
        );
        if let Some(by) = &pull.merged_by {
            row = row.child(format!("Merged by {by}"));
        }
        let mut found = section("Pull request", cx).child(row);
        if let Some(error) = &pull.error {
            found = found.child(div().text_color(Tone::Bad.color(cx)).child(error.clone()));
        }
        // Kamio leaves the talking to GitHub to its command-line tool.
        if matches!(pull.stage.as_str(), "awaiting_export" | "export_failed") {
            let command = format!("kamio factory export {}", card.id);
            let copied = command.clone();
            found = found.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().font_family("Menlo").text_xs().child(command))
                    .child(
                        Button::new("pull-copy")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .label("Copy")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                            }),
                    ),
            );
        }
        found.into_any_element()
    }

    fn reviews(&self, reviews: &CardReviews, cx: &mut Context<Self>) -> AnyElement {
        let mut list = section("Independent reviews", cx);
        for (title, all, received) in [
            ("Of this card's work", &reviews.received, true),
            ("Given by this card", &reviews.given, false),
        ] {
            if all.is_empty() {
                continue;
            }
            list = list.child(div().font_weight(FontWeight::SEMIBOLD).child(title));
            for review in all {
                list = list.child(self.review(review, received, cx));
            }
        }
        list.into_any_element()
    }

    fn review(&self, review: &Review, received: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(state_badge(&review.verdict, cx));
        for (on, tone, icon, text) in [
            (
                !review.independent,
                Tone::Neutral,
                IconName::ShieldQuestionMark,
                "does not count",
            ),
            (
                review.superseded,
                Tone::Neutral,
                IconName::RotateCcw,
                "replaced by a later verdict",
            ),
            (
                review.outdated,
                Tone::Warn,
                IconName::TriangleAlert,
                "about an older revision",
            ),
            (
                review.resolution.is_some(),
                Tone::Ok,
                IconName::Check,
                "settled",
            ),
        ] {
            if on {
                row = row.child(brand::badge(tone, icon, text, cx));
            }
        }
        // The other card: the reviewer's, or the one reviewed.
        let other = if received {
            Some(review.card.clone())
        } else {
            review.subject.clone()
        };
        if let Some(other) = other {
            row = row.child(
                Button::new(format!("review-card:{received}:{}", review.id))
                    .xsmall()
                    .ghost()
                    .label(if received {
                        "Review card"
                    } else {
                        "Reviewed card"
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.open_card(&other, window, cx)),
                    ),
            );
        }
        if review.created > 0 {
            row = row.child(div().text_xs().text_color(muted).child(ago(review.created)));
        }
        let mut item = div().flex().flex_col().gap_1().child(row);
        if !review.summary.is_empty() {
            item = item.child(review.summary.clone());
        }
        for finding in &review.findings {
            item = item.child(div().pl_3().child(format!("• {}", finding.detail)));
            if let Some(quote) = &finding.quote {
                item = item.child(div().pl_3().text_color(muted).child(format!("“{quote}”")));
            }
        }
        if let Some(settled) = &review.resolution {
            item = item.child(
                div()
                    .text_color(muted)
                    .child(format!("{}: {}", settled.by, settled.reason)),
            );
        }
        if received && review.open() {
            let id = review.id.clone();
            item = item.child(
                div().flex().child(
                    Button::new(format!("review-settle:{id}"))
                        .xsmall()
                        .outline()
                        .label("Settle…")
                        .tooltip("Close this verdict with a reason")
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let purpose = Purpose::Settle { review: id.clone() };
                            this.ask_reason(purpose, None, window, cx)
                        })),
                ),
            );
        }
        item.into_any_element()
    }

    fn checkpoints(checkpoints: &[Checkpoint], cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut list = section("Checkpoints", cx);
        for point in checkpoints {
            let mut item = div().flex().flex_col().gap_1().child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(point.milestone.clone()),
                    )
                    .child(div().text_xs().text_color(muted).child(format!(
                        "claim {} · {}",
                        point.epoch,
                        ago(point.at)
                    ))),
            );
            let failed = point.failed_approaches.join("; ");
            for (label, value) in [
                ("Hypothesis", point.hypothesis.as_deref().unwrap_or("")),
                ("Did not work", failed.as_str()),
                ("Next", point.next_action.as_deref().unwrap_or("")),
            ] {
                if !value.is_empty() {
                    item = item.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_none().w(px(90.)).text_color(muted).child(label))
                            .child(div().flex_1().min_w_0().child(value.to_owned())),
                    );
                }
            }
            list = list.child(item);
        }
        list.into_any_element()
    }

    fn attachments(&self, detail: &CardDetail, cx: &mut Context<Self>) -> AnyElement {
        let mut list = section("Attachments", cx);
        for (id, name) in &detail.files {
            let (id, save) = (id.clone(), name.clone());
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(IconName::Paperclip).small())
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .child(
                        Button::new(format!("save:{id}"))
                            .xsmall()
                            .ghost()
                            .label("Save…")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.save_artifact(id.clone(), &save, window, cx)
                            })),
                    ),
            );
        }
        list.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    Button::new("attach-note")
                        .xsmall()
                        .outline()
                        .icon(IconName::FileText)
                        .label("Attach a note…")
                        .tooltip("Attach a note from the vault (A)")
                        .on_click(cx.listener(|this, _, window, cx| this.pick_note(window, cx))),
                )
                .child(
                    Button::new("attach-file")
                        .xsmall()
                        .outline()
                        .icon(IconName::Paperclip)
                        .label("Attach a file…")
                        .on_click(cx.listener(|this, _, window, cx| this.pick_files(window, cx))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("or drop files here"),
                ),
        )
        .into_any_element()
    }

    fn reports(&self, view: &CardView, detail: &CardDetail, cx: &mut Context<Self>) -> AnyElement {
        let mut list = section("Reports and notes", cx);
        let open = view.file.as_ref().map(|(f, _)| f.file.id.as_str());
        for note in &detail.notes {
            let id = note.id.clone();
            let shown = open == Some(note.id.as_str());
            let mut row = div().flex().items_center().gap_2().child(
                Button::new(format!("file:{}", note.id))
                    .small()
                    .ghost()
                    .icon(IconName::FileText)
                    .label(format!("{} · {} v{}", note.name, note.kind, note.head))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(view) = this.view_card()
                            && shown
                        {
                            view.file = None;
                            return cx.notify();
                        }
                        this.open_file(id.clone(), None, window, cx)
                    })),
            );
            if note.withdrawn {
                row = row.child(brand::badge(
                    Tone::Bad,
                    IconName::TriangleAlert,
                    "withdrawn",
                    cx,
                ));
            }
            list = list.child(row);
        }
        if let Some((file, impact)) = &view.file {
            list = list.child(self.file(file, impact, detail, cx));
        }
        list.into_any_element()
    }

    fn file(
        &self,
        found: &FileDetail,
        impact: &[Impact],
        detail: &CardDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let card = &detail.card;
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let id = found.file.id.clone();
        let name = found.file.name.clone();
        let mut tools = div().flex().flex_wrap().items_center().gap_1();
        for revision in &found.revisions {
            let (id, rev) = (id.clone(), revision.rev);
            let button = Button::new(format!("rev:{rev}"))
                .xsmall()
                .label(format!("v{rev}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_file(id.clone(), Some(rev), window, cx)
                }));
            tools = tools.child(if revision.rev == found.rev {
                button.primary()
            } else {
                button.ghost()
            });
        }
        let (title, body) = file_note(found, &card.title, &card_link(&card.id));
        let shown = id.clone();
        tools = tools
            .child(div().flex_1())
            .child(
                Button::new("file-graph")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Network)
                    .label("Show in graph")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_graph(Some((shown.clone(), None)), window, cx)
                    })),
            )
            .child(
                Button::new("file-save")
                    .xsmall()
                    .outline()
                    .icon(IconName::Inbox)
                    .label("Save to Inbox")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save_to_inbox(title.clone(), body.clone(), cx)
                    })),
            );
        let withdrawn = found.file.withdrawn;
        let act_id = id.clone();
        let label = if withdrawn { "Delete" } else { "Withdraw" };
        tools = tools.child(
            Button::new("file-withdraw")
                .xsmall()
                .ghost()
                .label(label)
                .text_color(Tone::Bad.color(cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.drop_file(act_id.clone(), name.clone(), withdrawn, window, cx)
                })),
        );
        let mut view = div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(border)
            .child(tools)
            .child(markdown(
                SharedString::from(format!("file-text:{id}:{}", found.rev)),
                without_front_matter(&found.content),
                cx,
            ))
            .children(
                found
                    .not_shown
                    .clone()
                    .map(|why| div().text_color(muted).child(why)),
            );
        if !found.refs_out.is_empty() {
            view = view.child(div().font_weight(FontWeight::SEMIBOLD).child("Citations"));
            for (at, reference) in found.refs_out.iter().enumerate() {
                let cited = detail.notes.iter().find(|n| n.id == reference.dst);
                let name = cited.map(|n| n.name.as_str());
                view = view.child(self.reference(at, reference, &reference.dst, name, cx));
            }
        }
        if !found.refs_in.is_empty() {
            view = view.child(div().font_weight(FontWeight::SEMIBOLD).child("Cited by"));
            for (at, reference) in found.refs_in.iter().enumerate() {
                view = view.child(self.reference(
                    found.refs_out.len() + at,
                    reference,
                    &reference.src,
                    Some(&reference.src_name),
                    cx,
                ));
            }
        }
        if !impact.is_empty() {
            view = view.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Depends on this"),
            );
            for entry in impact {
                let (tone, icon) = reference_tone(&entry.status);
                view = view.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl(px(12. * entry.depth.saturating_sub(1).min(8) as f32))
                        .child(brand::badge(tone, icon, entry.status.clone(), cx))
                        .child(format!("{} {} this", entry.src_name, entry.rel))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("v{}", entry.src_rev)),
                        ),
                );
            }
        }
        view.into_any_element()
    }

    fn drop_file(
        &mut self,
        id: String,
        name: String,
        withdrawn: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, detail, label) = if withdrawn {
            (
                format!("Delete {name} permanently?"),
                "All its revisions are removed. This cannot be undone.",
                "Delete",
            )
        } else {
            (
                format!("Withdraw {name}?"),
                "What cites it will need checking again.",
                "Withdraw",
            )
        };
        self.confirm(
            &title,
            detail,
            label,
            move |this, window, cx| {
                let asked = id.clone();
                this.act(
                    move |client| {
                        if withdrawn {
                            client.factory_delete_file(&asked)
                        } else {
                            client.factory_withdraw(&asked)
                        }
                    },
                    move |this, (), window, cx| {
                        if let Some(view) = this.view_card() {
                            view.file = None;
                        }
                        if !withdrawn {
                            this.open_file(id, None, window, cx);
                        }
                    },
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    /// One citation, with the buttons that record whether it still holds.
    pub(super) fn reference(
        &self,
        at: usize,
        reference: &neon_kamio::factory::Reference,
        other: &str,
        name: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let (tone, icon) = reference_tone(&reference.status);
        let name = match name {
            Some(name) if !name.is_empty() => name.to_owned(),
            // Kamio does not name the file a citation points at.
            _ => other.chars().take(8).collect(),
        };
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(brand::badge(tone, icon, reference.status.clone(), cx))
            .child(format!("{} {name}", reference.rel))
            .child(div().text_xs().text_color(muted).child(format!(
                "v{} → v{}",
                reference.src_rev,
                reference.confirmed_rev.unwrap_or(reference.dst_rev)
            )));
        if let Some(mode) = &reference.settled_mode {
            let by = reference.settled_by.as_deref().unwrap_or_default();
            row = row.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("{mode} {by}")),
            );
        }
        let other = other.to_owned();
        if matches!(self.view, View::Card(_)) {
            row = row.child(
                Button::new(format!("ref-open:{at}"))
                    .xsmall()
                    .ghost()
                    .label("Open")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_file(other.clone(), None, window, cx)
                    })),
            );
        }
        if reference.status != "current" {
            for (holds, label) in [(true, "Still holds"), (false, "No longer holds")] {
                let reference = reference.clone();
                row = row.child(
                    Button::new(format!("settle:{at}:{holds}"))
                        .xsmall()
                        .outline()
                        .label(label)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let asked = reference.clone();
                            this.act(
                                move |client| client.factory_settle(&asked, holds),
                                |this, (), window, cx| {
                                    this.info = Some("Recorded under your name.".into());
                                    if matches!(this.view, View::Graph) {
                                        return this.read_text(window, cx);
                                    }
                                    let open = this.view_card().and_then(|v| {
                                        v.file.as_ref().map(|(f, _)| (f.file.id.clone(), f.rev))
                                    });
                                    if let Some((id, rev)) = open {
                                        this.open_file(id, Some(rev), window, cx);
                                    }
                                },
                                window,
                                cx,
                            );
                        })),
                );
            }
        }
        let reason = reference
            .reason
            .clone()
            .map(|why| div().text_color(muted).child(why));
        let quote = (!reference.quote.is_empty()).then(|| {
            div()
                .text_color(muted)
                .child(format!("“{}”", reference.quote))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(row)
            .children(reason)
            .children(quote)
            .into_any_element()
    }

    fn context_pack(context: &ContextPack, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let pack = &context.pack;
        let (tone, icon, label) = if context.stale {
            (Tone::Warn, IconName::TriangleAlert, "stale")
        } else {
            (Tone::Ok, IconName::Check, "fresh")
        };
        let graph: String = pack.graph_version.chars().take(12).collect();
        let damping = pack.weights["damping"].as_f64().unwrap_or(0.85);
        let mut list = section("Context pack", cx).child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(brand::badge(tone, icon, label, cx))
                .child(div().text_xs().text_color(muted).child(format!(
                    "graph {graph} · d={damping} · {}/{} B",
                    pack.used_bytes, pack.budget_bytes
                ))),
        );
        for entry in &pack.entries {
            list = list.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(entry.name.clone())
                    .child(brand::badge(
                        Tone::Neutral,
                        IconName::ListOrdered,
                        format!("{:.3}", entry.score),
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{} · {} B", entry.reason, entry.size)),
                    ),
            );
        }
        if pack.entries.is_empty() {
            list = list.child(div().text_color(muted).child("No entries."));
        }
        list.into_any_element()
    }

    fn timeline(&self, view: &CardView, detail: &CardDetail, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let timeline = view.timeline.as_ref().unwrap_or(&detail.timeline);
        let mut list = section("Timeline", cx);
        if timeline.epochs.len() > 1 {
            let mut claims = div().flex().flex_wrap().items_center().gap_1();
            for &epoch in &timeline.epochs {
                let button =
                    Button::new(format!("claim:{epoch}"))
                        .xsmall()
                        .icon(IconName::RotateCcw)
                        .label(epoch.to_string())
                        .tooltip(format!("Claim {epoch}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_claim(epoch, window, cx)
                        }));
                claims = claims.child(if epoch == timeline.epoch {
                    button.primary()
                } else {
                    button.ghost()
                });
            }
            list = list.child(claims);
        }
        if timeline.events.is_empty() {
            list = list.child(div().text_color(muted).child("No events yet."));
        }
        for event in &timeline.events {
            let (icon, tone) = match event.kind.as_str() {
                "message" => (IconName::MessageSquare, Tone::Accent),
                "tool" => (IconName::Wrench, Tone::Neutral),
                "error" => (IconName::TriangleAlert, Tone::Bad),
                "finish" => (IconName::Flag, Tone::Ok),
                _ => (IconName::Play, Tone::Info),
            };
            list = list.child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .pt(px(2.))
                            .child(Icon::new(icon).small().text_color(tone.color(cx))),
                    )
                    .child(
                        div()
                            .w(px(64.))
                            .flex_none()
                            .text_xs()
                            .text_color(muted)
                            .child(ago(event.at)),
                    )
                    .when(!event.name.is_empty(), |row| {
                        row.child(
                            div()
                                .font_family("Menlo")
                                .text_xs()
                                .child(event.name.clone()),
                        )
                    })
                    .child(div().flex_1().min_w_0().child(event.text.clone())),
            );
        }
        let media: Vec<&Artifact> = timeline
            .artifacts
            .iter()
            .filter(|a| {
                a.content_type.starts_with("image/") || a.content_type.starts_with("video/")
            })
            .collect();
        if !media.is_empty() {
            let mut gallery = div()
                .flex()
                .flex_wrap()
                .gap_3()
                .pt_2()
                .border_t_1()
                .border_color(border);
            for artifact in media {
                let video = artifact.content_type.starts_with("video/");
                let (id, save) = (artifact.id.clone(), artifact.name.clone());
                let mut figure = div().flex().flex_col().gap_1().w(px(280.));
                if let Some(image) = view.images.get(&artifact.id) {
                    figure = figure.child(
                        img(ImageSource::from(image.clone()))
                            .w(px(280.))
                            .h(px(180.))
                            .object_fit(ObjectFit::Contain),
                    );
                }
                if video {
                    let artifact = artifact.clone();
                    figure = figure.child(
                        Button::new(format!("play:{}", artifact.id))
                            .small()
                            .outline()
                            .icon(IconName::Film)
                            .label("Play")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.play(&artifact, window, cx)
                            })),
                    );
                }
                figure = figure.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(artifact.name.clone()),
                        )
                        .child(
                            Button::new(format!("save:{id}"))
                                .xsmall()
                                .ghost()
                                .label("Save…")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.save_artifact(id.clone(), &save, window, cx)
                                })),
                        ),
                );
                gallery = gallery.child(figure);
            }
            list = list.child(gallery);
        }
        list.into_any_element()
    }

    fn messages(&self, view: &CardView, card: &Card, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let delivered = usize::try_from(card.delivered).unwrap_or(0);
        let mut list = section("Messages", cx);
        for (at, message) in card.messages.iter().enumerate() {
            let (icon, tone) = if at < delivered {
                (IconName::Check, Tone::Ok)
            } else {
                (IconName::Clock, Tone::Warn)
            };
            list = list.child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(Icon::new(icon).small().text_color(tone.color(cx)))
                    .child(div().flex_1().min_w_0().child(message.clone())),
            );
        }
        if card.column == Column::Done {
            list = list.child(div().text_color(muted).child("The card is Done."));
        } else {
            list = list.child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&view.message).small()))
                    .child(
                        Button::new("send")
                            .small()
                            .primary()
                            .label("Send")
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.send_message(window, cx)),
                            ),
                    ),
            );
        }
        list.into_any_element()
    }

    fn next_claim(&self, view: &CardView, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let field = |label: &'static str, state: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(80.)).text_color(muted).child(label))
                .child(div().flex_1().child(Input::new(state).small()))
        };
        let needs = view.needs.clone();
        let mut boxes = div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(80.)).text_color(muted).child("Needs"));
        for need in CARD_NEEDS {
            boxes = boxes.child(
                Checkbox::new(SharedString::from(format!("need:{need}")))
                    .label(need)
                    .checked(needs.iter().any(|n| n == need))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        if let Some(view) = this.view_card() {
                            view.needs.retain(|n| n != need);
                            if *checked {
                                view.needs.push(need.into());
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        section("Next claim", cx)
            .child(field("Repository", &view.repo))
            .child(field("Model", &view.model))
            .child(field("Effort", &view.effort))
            .child(boxes)
            .child(
                div().flex().child(
                    Button::new("save-settings")
                        .small()
                        .outline()
                        .label("Save")
                        .disabled(self.busy)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.save_settings(window, cx)),
                        ),
                ),
            )
            .into_any_element()
    }
}

/// A report as a note: its title, and its text with where it came from.
pub(super) fn file_note(found: &FileDetail, source: &str, link: &str) -> (String, String) {
    let name = &found.file.name;
    let title = name.strip_suffix(".md").unwrap_or(name).to_owned();
    let body = format!(
        "{}\n\n---\n\nFrom [{}]({link}), revision {} of {name}.\n",
        without_front_matter(&found.content).trim(),
        source.replace(['[', ']'], ""),
        found.rev,
    );
    (title, body)
}

pub(super) fn without_front_matter(text: &str) -> &str {
    neon_vault::front_matter(text).map_or(text, |front| &text[front.len()..])
}

/// Markdown written by agents and members. Its images are not fetched, and its links
/// open only as [`Factory::follow`] allows.
pub(super) fn markdown(
    id: impl Into<gpui_kit::ElementId>,
    text: &str,
    cx: &mut Context<Factory>,
) -> AnyElement {
    let page = cx.entity().downgrade();
    TextView::markdown(id, text.to_owned())
        .on_link_click(move |url, _, window, cx| {
            page.update(cx, |page, cx| page.follow(url, window, cx))
                .ok();
        })
        .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
        .selectable(true)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_list_their_commit_subjects() {
        let hash = "a".repeat(40);
        let patch = format!(
            "From {hash} Mon Sep 17 00:00:00 2001\nFrom: A\nSubject: [PATCH 1/2] First\n\nbody\n\
             Subject: not this\n---\nFrom {hash} Mon\nSubject: Second line that\n wraps\n\ndiff\n"
        );
        assert_eq!(commits(&patch), ["First", "Second line that wraps"]);
    }

    #[test]
    fn only_an_endpoint_that_is_not_there_counts_as_empty() {
        let missing = Err::<Vec<u8>, _>(Error::NotFound(String::new()));
        assert!(if_offered(missing).unwrap().is_empty());
        assert!(if_offered(Err::<Vec<u8>, _>(Error::Offline("timeout".into()))).is_err());
    }

    #[test]
    fn names_from_kamio_stay_names() {
        assert_eq!(file_name("../../.ssh/key"), "-..-.ssh-key");
        assert_eq!(file_name("..."), "file");
    }
}
