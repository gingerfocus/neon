//! The organization, agent seats, Boat credentials, the lab, and citations to check.

use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, Subscription, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};
use neon_kamio::factory::{Lab, Seat, Workspace, WorkspaceChange};

use super::{Factory, View, ago, input};
use crate::brand::{self, Tone};

pub(super) struct OrganizationView {
    name: Entity<InputState>,
    code: Entity<InputState>,
    seat: Entity<InputState>,
    key: Entity<InputState>,
    template: Entity<InputState>,
    seats: Option<Vec<Seat>>,
    /// Seats whose token is still on screen; Kamio tells it once.
    tokens: Vec<Seat>,
    lab: Option<Lab>,
    /// The newest invitation code.
    invite: Option<String>,
    _subs: Vec<Subscription>,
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
    pub fn open_organization(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.view, View::Organization(_)) {
            return;
        }
        let name = input("Organization name", "", window, cx);
        let code = input("Invitation code", "", window, cx);
        let seat = input("Seat name", "", window, cx);
        let template = input("Worker snapshot", "factory-worker", window, cx);
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Your Boat API key")
        });
        let mut subs = Vec::new();
        let enter = |field: &Entity<InputState>,
                     run: fn(&mut Self, &mut Window, &mut Context<Self>),
                     window: &mut Window,
                     cx: &mut Context<Self>| {
            cx.subscribe_in(
                field,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        run(this, window, cx);
                    }
                },
            )
        };
        subs.push(enter(&name, Self::create_organization, window, cx));
        subs.push(enter(&code, Self::join_organization, window, cx));
        subs.push(enter(&seat, Self::create_seat, window, cx));
        subs.push(enter(&key, Self::connect_boat, window, cx));
        self.picker = None;
        (self.problem, self.info) = (None, None);
        self.view = View::Organization(Box::new(OrganizationView {
            name,
            code,
            seat,
            key,
            template,
            seats: None,
            tokens: Vec::new(),
            lab: None,
            invite: None,
            _subs: subs,
        }));
        self.focus_board(window, cx);
        if self.member() {
            self.load_seats(window, cx);
        }
    }

    fn organization_view(&mut self) -> Option<&mut OrganizationView> {
        match &mut self.view {
            View::Organization(view) => Some(view),
            _ => None,
        }
    }

    fn load_seats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(client), generation) = (self.client.clone(), self.generation) else {
            return;
        };
        let job = cx.background_executor().spawn(async move {
            (
                client.factory_seats(),
                client.factory_lab().unwrap_or_default(),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let (seats, lab) = job.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let error = seats.as_ref().err().map(ToString::to_string);
                if let Some(view) = this.organization_view() {
                    view.seats = seats.ok();
                    view.lab = lab;
                }
                if let Some(error) = error {
                    this.problem = Some(error.into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn change(&mut self, change: WorkspaceChange, window: &mut Window, cx: &mut Context<Self>) {
        // Joining and leaving change what the whole page shows.
        let moves = matches!(
            change,
            WorkspaceChange::Create { .. } | WorkspaceChange::Join { .. } | WorkspaceChange::Leave
        );
        self.act(
            move |client| client.factory_change(&change),
            move |this, code, window, cx| {
                if moves {
                    // The feed is per organization.
                    this.feed = None;
                    this.snapshot = None;
                    this.status = super::Status::Loading;
                    this.view = View::Board;
                    this.focus_board(window, cx);
                    this.refresh(window, cx);
                } else if let Some(view) = this.organization_view() {
                    if code.is_some() {
                        view.invite = code;
                    }
                    let key = view.key.clone();
                    key.update(cx, |input, cx| input.set_value("", window, cx));
                }
            },
            window,
            cx,
        );
    }

    fn create_organization(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.organization_view().map(|v| v.name.clone());
        if let Some(name) = name.map(|n| n.read(cx).value().trim().to_owned())
            && !name.is_empty()
        {
            self.change(WorkspaceChange::Create { name }, window, cx);
        }
    }

    fn join_organization(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.organization_view().map(|v| v.code.clone());
        if let Some(code) = code.map(|c| c.read(cx).value().trim().to_owned())
            && !code.is_empty()
        {
            self.change(WorkspaceChange::Join { code }, window, cx);
        }
    }

    fn create_seat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.organization_view().map(|v| v.seat.clone()) else {
            return;
        };
        let name = field.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        self.act(
            move |client| client.factory_new_seat(&name),
            move |this, seat, window, cx| {
                field.update(cx, |input, cx| input.set_value("", window, cx));
                if let Some(view) = this.organization_view() {
                    view.tokens.push(seat);
                }
                this.load_seats(window, cx);
            },
            window,
            cx,
        );
    }

    fn connect_boat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.organization_view() else {
            return;
        };
        let (key, template) = (view.key.clone(), view.template.clone());
        let key = key.read(cx).value().trim().to_owned();
        let template = template.read(cx).value().trim().to_owned();
        if !key.is_empty() {
            self.change(WorkspaceChange::Connect { key, template }, window, cx);
        }
    }

    /// A change that takes something away, after asking.
    fn confirm_change(
        &mut self,
        title: &str,
        detail: &str,
        label: &'static str,
        change: WorkspaceChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm(
            title,
            detail,
            label,
            |this, window, cx| this.change(change, window, cx),
            window,
            cx,
        );
    }

    pub(super) fn organization_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let View::Organization(view) = &self.view else {
            return div().into_any_element();
        };
        let Some(workspace) = self.snapshot.as_ref().map(|s| &s.workspace) else {
            return div().into_any_element();
        };
        let mut column = div().max_w(px(760.)).flex().flex_col().gap_3();
        match &workspace.organization {
            None => {
                column = column
                    .child(brand::sunset(220., cx))
                    .child(brand::heading(
                        brand::FACTORY,
                        "Create or join an organization",
                        cx,
                    ))
                    .child(self.field_row(
                        &view.name,
                        "create-organization",
                        "Create organization",
                        Self::create_organization,
                        cx,
                    ))
                    .child(self.field_row(
                        &view.code,
                        "join-organization",
                        "Join organization",
                        Self::join_organization,
                        cx,
                    ));
                if workspace.connected {
                    column = column.child(self.boat(view, workspace, cx));
                }
            }
            Some(organization) => {
                let count = organization.members;
                let members = if count == 1 { "member" } else { "members" };
                column = column.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new("organization-back")
                                .small()
                                .ghost()
                                .icon(IconName::ArrowLeft)
                                .label("Factory")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.show_board(window, cx)),
                                ),
                        )
                        .child(brand::heading(
                            brand::FACTORY,
                            organization.name.clone(),
                            cx,
                        ))
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{count} {members}")),
                        ),
                );
                column = column
                    .child(self.members(view, workspace, organization.owner, cx))
                    .child(self.seats(view, cx))
                    .child(self.boat(view, workspace, cx))
                    .child(self.lab(view, cx));
            }
        }
        div()
            .id("organization-page")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .child(column)
            .into_any_element()
    }

    fn field_row(
        &self,
        field: &Entity<InputState>,
        id: &'static str,
        label: &'static str,
        run: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().child(Input::new(field).small()))
            .child(Self::button(id, label, cx, run).disabled(self.busy))
            .into_any_element()
    }

    fn members(
        &self,
        view: &OrganizationView,
        workspace: &Workspace,
        owner: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut list = section("Members", cx);
        if owner {
            list = list.child(
                div().flex().child(
                    Self::button("invite", "Invite member", cx, |this, window, cx| {
                        this.change(WorkspaceChange::Invite, window, cx)
                    })
                    .icon(IconName::UserPlus),
                ),
            );
            if let Some(code) = view.invite.clone() {
                list = list.child(secret(
                    "invite-code",
                    "Single-use code, good for 24 hours",
                    code,
                    cx,
                ));
            }
            for peer in &workspace.peers {
                let (remove, transfer) = (peer.clone(), peer.clone());
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family("Menlo")
                                .text_xs()
                                .child(peer.clone()),
                        )
                        .child(Self::button(
                            format!("transfer:{peer}"),
                            "Transfer ownership",
                            cx,
                            move |this, window, cx| {
                                this.confirm_change(
                                    "Give this member control of the organization?",
                                    &transfer,
                                    "Transfer",
                                    WorkspaceChange::Transfer {
                                        member: transfer.clone(),
                                    },
                                    window,
                                    cx,
                                )
                            },
                        ))
                        .child(
                            Self::button(
                                format!("remove:{peer}"),
                                "Remove",
                                cx,
                                move |this, window, cx| {
                                    this.confirm_change(
                                        "Remove this member and stop their runs?",
                                        &remove,
                                        "Remove",
                                        WorkspaceChange::Remove {
                                            member: remove.clone(),
                                        },
                                        window,
                                        cx,
                                    )
                                },
                            )
                            .text_color(Tone::Bad.color(cx)),
                        ),
                );
            }
        } else {
            list = list.child(div().flex().child(Self::button(
                "leave",
                "Leave organization",
                cx,
                |this, window, cx| {
                    this.confirm_change(
                        "Leave this organization?",
                        "Your seats are revoked.",
                        "Leave",
                        WorkspaceChange::Leave,
                        window,
                        cx,
                    )
                },
            )));
        }
        list.into_any_element()
    }

    fn seats(&self, view: &OrganizationView, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut list = section("Agent seats", cx);
        for seat in &view.tokens {
            let token = seat.token.clone().unwrap_or_default();
            let id = seat.id.clone();
            list = list
                .child(secret(
                    "seat-token",
                    &format!("Token for {}, shown once", seat.name),
                    token,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().text_xs().text_color(muted).child(
                            "Set it as KAMIO_SEAT_TOKEN for `kamio factory claim`, or send it \
                             as a bearer token to /mcp.",
                        ))
                        .child(Self::button(
                            format!("seat-done:{id}"),
                            "Done",
                            cx,
                            move |this, _, cx| {
                                if let Some(view) = this.organization_view() {
                                    view.tokens.retain(|s| s.id != id);
                                    cx.notify();
                                }
                            },
                        )),
                );
        }
        list = list.child(self.field_row(
            &view.seat,
            "create-seat",
            "Create seat",
            Self::create_seat,
            cx,
        ));
        match &view.seats {
            None => list = list.child(div().text_color(muted).child("Loading seats…")),
            Some(seats) if seats.is_empty() => {
                list = list.child(div().text_color(muted).child("No seats yet."));
            }
            Some(seats) => {
                for seat in seats {
                    let (id, name) = (seat.id.clone(), seat.name.clone());
                    let used = if seat.last_used > 0 {
                        ago(seat.last_used)
                    } else {
                        String::new()
                    };
                    list = list.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(Icon::new(IconName::Laptop).small())
                            .child(seat.name.clone())
                            .child(div().flex_1().text_xs().text_color(muted).child(used))
                            .child(
                                Self::button(
                                    format!("revoke:{}", seat.id),
                                    "Revoke",
                                    cx,
                                    move |this, window, cx| {
                                        this.revoke_seat(id.clone(), &name, window, cx)
                                    },
                                )
                                .text_color(Tone::Bad.color(cx)),
                            ),
                    );
                }
            }
        }
        list.into_any_element()
    }

    fn revoke_seat(&mut self, id: String, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm(
            &format!("Revoke the seat “{name}”?"),
            "Its agent is refused at once and its cards are queued again.",
            "Revoke",
            move |this, window, cx| {
                let asked = id.clone();
                this.act(
                    move |client| client.factory_revoke_seat(&asked),
                    move |this, (), window, cx| {
                        if let Some(view) = this.organization_view() {
                            view.tokens.retain(|s| s.id != id);
                        }
                        this.load_seats(window, cx);
                    },
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    fn boat(
        &self,
        view: &OrganizationView,
        workspace: &Workspace,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut list = section("Boat VMs (optional)", cx);
        if workspace.connected {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(brand::badge(
                        Tone::Ok,
                        IconName::KeyRound,
                        "Your Boat key is connected",
                        cx,
                    ))
                    .child(Self::button(
                        "disconnect-boat",
                        "Disconnect",
                        cx,
                        |this, window, cx| {
                            this.confirm_change(
                                "Disconnect your Boat key?",
                                "Kamio forgets it.",
                                "Disconnect",
                                WorkspaceChange::Disconnect,
                                window,
                                cx,
                            )
                        },
                    )),
            );
        }
        if workspace.organization.is_some() {
            let label = if workspace.connected {
                "Replace Boat key"
            } else {
                "Connect Boat"
            };
            list = list
                .child(Input::new(&view.template).small())
                .child(self.field_row(&view.key, "connect-boat", label, Self::connect_boat, cx))
                .child(div().text_xs().text_color(muted).child(
                    "Runs you queue use your Boat account. The key is sent to Kamio and not \
                     kept on this computer.",
                ));
        }
        list.into_any_element()
    }

    fn lab(&self, view: &OrganizationView, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let owner = self
            .snapshot
            .as_ref()
            .and_then(|s| s.workspace.organization.as_ref())
            .is_some_and(|o| o.owner);
        let mut list = section("Verification lab", cx);
        match &view.lab {
            None => {
                list = list.child(div().text_color(muted).child(
                    "No lab. On the machine that will run checks: kamio-lab enroll --server \
                     <url> --name <name>",
                ));
            }
            Some(lab) => {
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(brand::badge(
                            Tone::Ok,
                            IconName::ShieldCheck,
                            lab.name.clone(),
                            cx,
                        ))
                        .child(div().flex_1().text_xs().text_color(muted).child(format!(
                            "{} · seen {}",
                            lab.version,
                            ago(lab.last_seen)
                        )))
                        .when(owner, |row| {
                            row.child(Self::button(
                                "remove-lab",
                                "Remove lab",
                                cx,
                                |this, window, cx| this.remove_lab(window, cx),
                            ))
                        }),
                );
            }
        }
        list.into_any_element()
    }

    fn remove_lab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm(
            "Remove the verification lab?",
            "Its credential stops working.",
            "Remove",
            |this, window, cx| {
                this.act(
                    |client| client.factory_remove_lab(),
                    |this, (), window, cx| this.load_seats(window, cx),
                    window,
                    cx,
                );
            },
            window,
            cx,
        );
    }

    pub(super) fn rechecks_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let rechecks = self.snapshot.as_ref().map_or(&[][..], |s| &s.rechecks);
        let mut column = div().max_w(px(760.)).flex().flex_col().gap_3().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new("rechecks-back")
                        .small()
                        .ghost()
                        .icon(IconName::ArrowLeft)
                        .label("Factory")
                        .on_click(cx.listener(|this, _, window, cx| this.show_board(window, cx))),
                )
                .child(brand::heading(brand::FACTORY, "Citations to check", cx)),
        );
        if rechecks.is_empty() {
            column = column.child(div().child("Nothing needs checking."));
        }
        for (at, reference) in rechecks.iter().enumerate() {
            let (src, rev) = (reference.src.clone(), reference.src_rev);
            let title = Button::new(format!("recheck:{at}"))
                .small()
                .ghost()
                .icon(IconName::Network)
                .label(reference.src_name.clone())
                .tooltip("Read it in the graph")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_graph(Some((src.clone(), Some(rev))), window, cx)
                }));
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(div().flex().child(title))
                    .child(self.reference(at, reference, &reference.dst, None, cx)),
            );
        }
        div()
            .id("rechecks-page")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .child(column)
            .into_any_element()
    }
}

/// A value shown once, with a button that copies it.
fn secret(id: &'static str, label: &str, value: String, cx: &mut Context<Factory>) -> AnyElement {
    let copy = value.clone();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_xs().child(label.to_owned()))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .p_2()
                        .rounded(px(6.))
                        .bg(cx.theme().muted)
                        .font_family("Menlo")
                        .text_xs()
                        .child(value),
                )
                .child(
                    Button::new(id)
                        .small()
                        .outline()
                        .icon(IconName::Copy)
                        .label("Copy")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                ),
        )
        .into_any_element()
}
