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
                pool: None,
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

/// The graph open on [`graph::model::sample`], laid out and drawn.
fn on_graph(cx: &mut TestAppContext) -> Fixture {
    let fixture = setup(cx, vec![card("c1", Column::Review, 1)]);
    fixture.press(cx, &["g"]);
    fixture.act(cx, |window, cx| {
        fixture.page.update(cx, |page, cx| {
            let graph = graph::model::Graph::new(graph::model::sample());
            page.take_graph("1".into(), graph, window, cx);
        });
    });
    // The canvas learns its size when it is drawn.
    fixture.act(cx, |_, _| {});
    fixture
}

impl Fixture {
    /// The node being read, and how many nodes are on screen.
    fn graph(&self, cx: &mut TestAppContext) -> (Option<String>, usize) {
        cx.read(|cx| self.page.read(cx).graph.shown())
    }

    fn click_node(&self, cx: &mut TestAppContext, id: &str) {
        self.act(cx, |window, cx| {
            let at = self.page.read(cx).graph.place(id);
            window.click_at("graph-canvas", at, cx);
        });
    }
}

#[gpui_kit::test]
fn the_graph_opens_and_escape_closes_the_note_the_focus_and_then_the_graph(
    cx: &mut TestAppContext,
) {
    let fixture = on_graph(cx);
    assert_eq!(fixture.graph(cx), (None, 4));
    fixture.click_node(cx, "d");
    assert_eq!(fixture.graph(cx).0.as_deref(), Some("d"));
    fixture.press(cx, &["f"]);
    assert_eq!(fixture.graph(cx).1, 3, "d, c and the missing name");
    fixture.press(cx, &["escape"]);
    assert_eq!(fixture.graph(cx), (None, 3));
    fixture.press(cx, &["escape"]);
    assert_eq!(fixture.graph(cx), (None, 4));
    assert!(!fixture.on_board(cx));
    fixture.press(cx, &["escape"]);
    assert!(fixture.on_board(cx));
}

#[gpui_kit::test]
fn a_synthesis_unfolds_and_a_name_inside_it_is_found(cx: &mut TestAppContext) {
    let fixture = on_graph(cx);
    fixture.click_node(cx, "study:s");
    fixture.press(cx, &["e"]);
    assert_eq!(fixture.graph(cx).1, 6);
    fixture.press(cx, &["e"]);
    assert_eq!(fixture.graph(cx).1, 4);
    fixture.press(cx, &["/"]);
    fixture.act(cx, |window, cx| window.input("alph", cx));
    fixture.press(cx, &["enter"]);
    assert_eq!(fixture.graph(cx), (Some("a".into()), 6));
}

#[gpui_kit::test]
fn a_card_opened_from_the_graph_goes_back_to_it(cx: &mut TestAppContext) {
    let fixture = on_graph(cx);
    fixture.act(cx, |window, cx| {
        fixture.page.update(cx, |page, cx| {
            page.open_graph(Some(("a".into(), None)), window, cx);
        });
    });
    fixture.act(cx, |window, cx| window.click("graph-card", cx));
    let on_card = |cx: &mut TestAppContext| {
        cx.read(|cx| matches!(&fixture.page.read(cx).view, View::Card(card) if card.id == "c1"))
    };
    assert!(on_card(cx));
    fixture.press(cx, &["escape"]);
    assert_eq!(fixture.graph(cx).0.as_deref(), Some("a"));
    assert!(!on_card(cx) && !fixture.on_board(cx));
    // From the board, a card goes back to the board.
    fixture.press(cx, &["g", "enter", "escape"]);
    assert!(fixture.on_board(cx));
}

#[gpui_kit::test]
fn kamio_is_asked_for_the_graph_only_while_it_shows(cx: &mut TestAppContext) {
    let fixture = setup(cx, three());
    fixture.act(cx, |_, cx| {
        fixture
            .page
            .update(cx, |page, _| (page.live, page.visible) = (true, true));
    });
    let polls = |cx: &mut TestAppContext| cx.read(|cx| fixture.page.read(cx).graph.polls());
    fixture.press(cx, &["g"]);
    assert!(polls(cx));
    fixture.press(cx, &["escape"]);
    assert!(!polls(cx));
}

#[gpui_kit::test]
fn a_failed_read_keeps_the_graph_and_the_next_good_one_clears_the_warning(cx: &mut TestAppContext) {
    let fixture = on_graph(cx);
    let read = |cx: &mut TestAppContext, result: Result<_, Error>| {
        fixture.act(cx, |window, cx| {
            fixture
                .page
                .update(cx, |page, cx| page.graph_read(result, window, cx));
        });
        cx.read(|cx| fixture.page.read(cx).offline.is_some())
    };
    assert!(read(cx, Err(Error::Offline("no route".into()))));
    assert_eq!(fixture.graph(cx).1, 4);
    assert!(!read(cx, Ok(None)));
}

#[gpui_kit::test]
fn filters_and_arrows_work_on_the_graph(cx: &mut TestAppContext) {
    let fixture = on_graph(cx);
    fixture.act(cx, |window, cx| {
        window.click("graph-filter:Missing", cx);
    });
    assert_eq!(fixture.graph(cx).1, 3);
    fixture.act(cx, |window, cx| {
        window.click("graph-filter:Missing", cx);
    });
    assert_eq!(fixture.graph(cx).1, 4);
    // The arrows start at the node with the most links, and Enter reads it.
    fixture.press(cx, &["right", "enter"]);
    assert_eq!(fixture.graph(cx).0.as_deref(), Some("unresolved:nowhere"));
    // A press on nothing closes it.
    fixture.act(cx, |window, cx| {
        window.click_at("graph-canvas", gpui_kit::point(px(3.), px(3.)), cx);
    });
    assert_eq!(fixture.graph(cx).0, None);
}

#[gpui_kit::test]
fn links_in_reports_open_files_here_and_never_reach_the_disk(cx: &mut TestAppContext) {
    let fixture = on_graph(cx);
    let follow = |cx: &mut TestAppContext, url: &'static str| {
        fixture.act(cx, |window, cx| {
            fixture
                .page
                .update(cx, |page, cx| page.follow(url, window, cx));
        });
    };
    follow(cx, "file:d@1");
    assert_eq!(fixture.graph(cx).0.as_deref(), Some("d"));
    for url in ["file:///etc/passwd", "smb://host/share", "javascript:x"] {
        follow(cx, url);
        assert_eq!(cx.opened_url(), None, "{url}");
    }
    follow(cx, "https://example.org/");
    assert_eq!(cx.opened_url().as_deref(), Some("https://example.org/"));
}
