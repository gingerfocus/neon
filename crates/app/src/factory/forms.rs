//! Filing a card, and choosing a vault note to attach to one.

use gpui_kit::{
    AnyElement, Context, Entity, KeyDownEvent, ScrollHandle, SharedString, Subscription,
    TestSupportExt as _, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::factory::{CARD_KINDS, CARD_NEEDS, NewCard};
use neon_vault::NotePath;

use super::{Factory, View, input};
use crate::brand;

/// The most of a note that a card's body takes.
const MAX_BODY: usize = 100_000;
/// How many notes the picker lists.
const PICKS: usize = 50;

pub(super) struct NewForm {
    title: Entity<InputState>,
    repo: Entity<InputState>,
    parent: Entity<InputState>,
    body: Entity<TextareaState>,
    kind: &'static str,
    needs: Vec<String>,
    queue: bool,
    _subs: Vec<Subscription>,
}

pub(super) struct Picker {
    card: String,
    notes: Vec<NotePath>,
    query: Entity<InputState>,
    at: usize,
    scroll: ScrollHandle,
    _sub: Subscription,
}

impl Picker {
    pub fn new(
        card: String,
        notes: Vec<NotePath>,
        window: &mut Window,
        cx: &mut Context<Factory>,
    ) -> Self {
        let query = input("Which note?", "", window, cx);
        let sub =
            cx.subscribe_in(
                &query,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        if let Some(picker) = &mut this.picker {
                            picker.at = 0;
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.pick(None, window, cx),
                    _ => {}
                },
            );
        query.update(cx, |input, cx| input.focus(window, cx));
        Self {
            card,
            notes,
            query,
            at: 0,
            scroll: ScrollHandle::new(),
            _sub: sub,
        }
    }

    fn matching(&self, cx: &gpui_kit::App) -> Vec<&NotePath> {
        let query = self.query.read(cx).value().to_lowercase();
        self.notes
            .iter()
            .filter(|note| note.as_str().to_lowercase().contains(&query))
            .take(PICKS)
            .collect()
    }
}

impl Factory {
    /// The form for a new card, filled from a note if one is given.
    pub fn open_new(
        &mut self,
        note: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, mut text) = note.unwrap_or_default();
        if text.len() > MAX_BODY {
            let mut end = MAX_BODY;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        let title = input("Title", &name, window, cx);
        let repo = input("owner/repo or URL", "", window, cx);
        let parent = input("Optional card ID", "", window, cx);
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("What should be done?")
                .default_value(text)
        });
        let subs =
            [&title, &repo, &parent]
                .into_iter()
                .map(|field| {
                    cx.subscribe_in(field, window, |this, _, event: &InputEvent, window, cx| {
                        match event {
                            InputEvent::PressEnter { .. } => this.create(window, cx),
                            InputEvent::Change => cx.notify(),
                            _ => {}
                        }
                    })
                })
                .collect();
        title.update(cx, |input, cx| input.focus(window, cx));
        self.picker = None;
        (self.problem, self.info) = (None, None);
        self.view = View::New(Box::new(NewForm {
            title,
            repo,
            parent,
            body,
            kind: CARD_KINDS[0],
            needs: vec!["linux".into()],
            queue: false,
            _subs: subs,
        }));
        cx.notify();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let View::New(form) = &self.view else {
            return;
        };
        let value = |field: &Entity<InputState>| {
            let value = field.read(cx).value().trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let Some(title) = value(&form.title) else {
            self.problem = Some("A card needs a title.".into());
            return cx.notify();
        };
        let repo = value(&form.repo);
        let card = NewCard {
            title,
            body: form.body.read(cx).value().to_string(),
            kind: form.kind.into(),
            parent: value(&form.parent),
            queue: form.queue && (repo.is_some() || form.kind != "code"),
            repo,
            model: None,
            effort: None,
            needs: form.needs.clone(),
        };
        self.act(
            move |client| client.factory_create(&card),
            |this, card, window, cx| {
                this.show_board(window, cx);
                this.cursor = Some(card.id);
                this.info = Some(format!("Filed “{}”.", card.title).into());
            },
            window,
            cx,
        );
    }

    pub(super) fn new_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let View::New(form) = &self.view else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let field = |label: &'static str, state: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(80.)).text_color(muted).child(label))
                .child(div().flex_1().child(Input::new(state).small()))
        };
        let mut kinds = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(div().w(px(80.)).text_color(muted).child("Kind"));
        for kind in CARD_KINDS {
            let button = Button::new(SharedString::from(format!("kind:{kind}")))
                .xsmall()
                .label(kind)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let View::New(form) = &mut this.view {
                        form.kind = kind;
                        cx.notify();
                    }
                }));
            kinds = kinds.child(if form.kind == kind {
                button.primary()
            } else {
                button.outline()
            });
        }
        let mut needs = div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w(px(80.)).text_color(muted).child("Needs"));
        for need in CARD_NEEDS {
            needs = needs.child(
                Checkbox::new(SharedString::from(format!("new-need:{need}")))
                    .label(need)
                    .checked(form.needs.iter().any(|n| n == need))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        if let View::New(form) = &mut this.view {
                            form.needs.retain(|n| n != need);
                            if *checked {
                                form.needs.push(need.into());
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        let queueable = form.kind != "code" || !form.repo.read(cx).value().trim().is_empty();
        div()
            .id("new-card-page")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .child(
                div()
                    .max_w(px(760.))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(brand::heading(brand::FACTORY, "New card", cx))
                    .child(field("Title", &form.title))
                    .child(kinds)
                    .child(field("Repository", &form.repo))
                    .child(field("Parent", &form.parent))
                    .child(div().h(px(240.)).child(Textarea::new(&form.body).h_full()))
                    .child(needs)
                    .child(
                        Checkbox::new("queue")
                            .label("Queue immediately")
                            .checked(form.queue && queueable)
                            .disabled(!queueable)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let View::New(form) = &mut this.view {
                                    form.queue = *checked;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("create-card")
                                    .small()
                                    .primary()
                                    .icon(IconName::Plus)
                                    .label("Create")
                                    .disabled(self.busy)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.create(window, cx)),
                                    ),
                            )
                            .child(Self::button(
                                "cancel-card",
                                "Cancel",
                                cx,
                                |this, window, cx| this.show_board(window, cx),
                            )),
                    ),
            )
            .into_any_element()
    }

    /// Attaches the chosen note, or the one the arrow keys are on.
    fn pick(&mut self, note: Option<NotePath>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.picker else {
            return;
        };
        let Some(note) = note.or_else(|| picker.matching(cx).get(picker.at).map(|&n| n.clone()))
        else {
            return;
        };
        let card = picker.card.clone();
        self.picker = None;
        self.focus_board(window, cx);
        self.attach_vault_note(card, note, window, cx);
    }

    pub(super) fn picker_page(&self, picker: &Picker, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (selected, muted) = (theme.sidebar_accent, theme.muted_foreground);
        let matching = picker.matching(cx);
        let mut list = div()
            .id("picker-list")
            .track_scroll(&picker.scroll)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col();
        if matching.is_empty() {
            list = list.child(div().p_2().text_color(muted).child("No such note."));
        }
        for (at, note) in matching.into_iter().enumerate() {
            let note = note.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("pick:{note}")))
                    .test_support()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(at == picker.at, |row| row.bg(selected))
                    .hover(move |style| style.bg(selected))
                    .child(note.as_str().to_owned())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick(Some(note.clone()), window, cx)
                    })),
            );
        }
        div()
            .id("picker")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let Some(picker) = &mut this.picker else {
                    return;
                };
                let last = picker.matching(cx).len().saturating_sub(1);
                picker.at = match event.keystroke.key.as_str() {
                    "up" => picker.at.saturating_sub(1),
                    "down" => (picker.at + 1).min(last),
                    _ => return,
                };
                picker.scroll.scroll_to_item(picker.at);
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div()
                    .font_family(brand::SERIF)
                    .text_lg()
                    .child("Attach a note"),
            )
            .child(Input::new(&picker.query).small())
            .child(list)
            .into_any_element()
    }
}
