//! The page driven by keys and clicks, on a board that is set rather than fetched.

use gpui_kit::{AnyWindowHandle, TestAppContext, base::Root, test::TestWindowExt as _};
use neon_kamio::factory::{Card, Column, Organization, Workspace};
use tempfile::TempDir;

use super::*;

struct Fixture {
    _dir: TempDir,
    window: AnyWindowHandle,
    page: Entity<Factory>,
}

fn card(id: &str, column: Column, rank: i64) -> Card {
    Card {
        id: id.into(),
        title: format!("Card {id}"),
        kind: "code".into(),
        column,
        rank,
        ..Card::default()
    }
}

fn setup(cx: &mut TestAppContext, cards: Vec<Card>) -> Fixture {
    cx.update(gpui_kit::init);
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::open(dir.path()).unwrap();
    let mut made = None;
    let window = cx.add_window(|window, cx| {
        let page = cx.new(|cx| Factory::new(vault, None, window, cx));
        made = Some(page.clone());
        Root::new(page, window, cx)
    });
    let fixture = Fixture {
        _dir: dir,
        window: window.into(),
        page: made.unwrap(),
    };
    fixture.act(cx, |window, cx| {
        fixture.page.update(cx, |page, cx| {
            page.status = Status::Ready;
            page.snapshot = Some(Snapshot {
                workspace: Workspace {
                    organization: Some(Organization {
                        name: "Test".into(),
                        owner: true,
                        members: 1,
                    }),
                    ..Workspace::default()
                },
                cards,
                dispatch: None,
                rechecks: Vec::new(),
            });
            page.keep_cursor();
            page.focus_board(window, cx);
        });
    });
    fixture
}

impl Fixture {
    fn act(&self, cx: &mut TestAppContext, step: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            step(window, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn press(&self, cx: &mut TestAppContext, keys: &[&str]) {
        for key in keys {
            self.act(cx, |window, cx| window.press(key, cx));
        }
    }

    fn cursor(&self, cx: &mut TestAppContext) -> String {
        cx.read(|cx| self.page.read(cx).cursor.clone().unwrap_or_default())
    }

    fn on_board(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| matches!(self.page.read(cx).view, View::Board))
    }
}

fn three() -> Vec<Card> {
    vec![
        card("a", Column::Loaded, 1),
        card("b", Column::Loaded, 2),
        card("c", Column::Review, 1),
    ]
}

#[gpui_kit::test]
fn vim_and_arrow_keys_walk_the_lanes(cx: &mut TestAppContext) {
    let fixture = setup(cx, three());
    assert_eq!(fixture.cursor(cx), "a");
    fixture.press(cx, &["j"]);
    assert_eq!(fixture.cursor(cx), "b");
    fixture.press(cx, &["j"]);
    assert_eq!(fixture.cursor(cx), "b");
    // Queued and Working are empty, so they are passed over.
    fixture.press(cx, &["l"]);
    assert_eq!(fixture.cursor(cx), "c");
    fixture.press(cx, &["left", "up"]);
    assert_eq!(fixture.cursor(cx), "a");
}

#[gpui_kit::test]
fn a_card_opens_and_escape_returns_to_the_board(cx: &mut TestAppContext) {
    let fixture = setup(cx, three());
    fixture.press(cx, &["enter"]);
    assert!(!fixture.on_board(cx));
    fixture.press(cx, &["escape"]);
    assert!(fixture.on_board(cx));
    fixture.act(cx, |window, cx| window.click("card:c", cx));
    cx.read(|cx| {
        let page = fixture.page.read(cx);
        assert!(matches!(&page.view, View::Card(card) if card.id == "c"));
    });
}

#[gpui_kit::test]
fn a_move_the_card_cannot_make_is_explained(cx: &mut TestAppContext) {
    let fixture = setup(cx, three());
    fixture.press(cx, &["q"]);
    cx.read(|cx| {
        let problem = fixture.page.read(cx).problem.clone();
        assert_eq!(
            problem.as_deref(),
            Some("Set a repository before queueing.")
        );
    });
}

#[gpui_kit::test]
fn a_new_card_needs_a_title(cx: &mut TestAppContext) {
    let fixture = setup(cx, three());
    fixture.press(cx, &["n", "enter"]);
    cx.read(|cx| {
        let page = fixture.page.read(cx);
        assert!(matches!(page.view, View::New(_)));
        assert_eq!(page.problem.as_deref(), Some("A card needs a title."));
    });
}

#[gpui_kit::test]
fn slash_filters_and_escape_clears(cx: &mut TestAppContext) {
    let fixture = setup(cx, three());
    fixture.press(cx, &["/"]);
    fixture.act(cx, |window, cx| window.input("card c", cx));
    cx.read(|cx| {
        let filter = fixture.page.read(cx).filter.read(cx).value();
        assert_eq!(filter.as_ref(), "card c");
    });
    fixture.press(cx, &["escape"]);
    cx.read(|cx| assert!(fixture.page.read(cx).filter.read(cx).value().is_empty()));
}
