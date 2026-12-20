//! Draws the window into PNG files, for a person to look at.
//!
//! `NEON_PICTURES=<folder> cargo test -p neon --test pictures`
//!
//! It has its own `main` because macOS only draws from the main thread.

use std::{path::Path, sync::Arc};

use gpui_kit::{
    App, AppContext as _, Entity, HeadlessAppContext, Window,
    component::{Theme, ThemeMode},
    px, size,
    test::TestWindowExt as _,
};
use neon::release_bar::{Steps, UpdateBar};
use neon::{
    library::Library, publications::Publications, publish::PublishBar, settings::Settings,
    skills::SkillsPage, web::Page, welcome::Welcome, workspace::Workspace,
};
use neon_kamio::Client;
use neon_vault::{Address, Format, NewAsset, NotePath, PrivateCopy, Revision, Vault};

const REPORT: &str = "The transfer from [[Two bodies]] holds to about 0.1 % once the
burn is split, which agrees with [[Launch window]]. The drag term is
still open; see [[Atmosphere model]].

## Method

1. Integrate the planar problem with a *fixed* step of `10 s`.
2. Compare the **energy drift** against the analytic orbit.

```typst
#let drift(start, end) = calc.abs(end - start) / start
```

| Step (s) | Drift    | Time (s) |
|---------:|---------:|---------:|
|       10 | 1.2e-7   |      4.1 |
|       60 | 8.8e-6   |      0.7 |

## Open questions

- [ ] Does the split burn survive a real engine's start-up transient?
- Source data: <https://ssd.jpl.nasa.gov/horizons/>
";

fn main() {
    let Some(folder) = std::env::var_os("NEON_PICTURES") else {
        println!("set NEON_PICTURES to the folder for the pictures");
        return;
    };
    let folder = Path::new(&folder);
    std::fs::create_dir_all(folder).unwrap();

    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(neon::look::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(neon::look::init);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Research");
    let report = fill(&root);
    let paper = NotePath::new("Projects/Orbits/Transfer.typ").unwrap();
    Vault::open(&root)
        .unwrap()
        .create(
            &paper,
            r#"#set text(size: 11pt)
#let mission = "Orbital transfer"
#let radius = 6800

= Flight notes <flight>

We split the *burn* in two and held the time step _fixed_.
The circular speed at radius $r$ is

$ v = sqrt(mu / r) $

== Method

// Compare each integration step with the initial orbit.
#let drift(start, end) = calc.abs(end - start) / start

- Run the simulation at `10 s` intervals.
- Compare the energy drift with @flight.

#figure(
  table(
    columns: 2,
    [Step], [Energy drift],
    [10 s], [1.2e-7],
    [60 s], [8.8e-6],
  ),
  caption: [Results for #mission],
)
"#,
        )
        .unwrap();
    for (mode, name) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        cx.update(|cx| Theme::change(mode, None, cx));
        picture(
            &mut cx,
            &root,
            &folder.join(format!("{name}.png")),
            Some(&report),
            None,
            Some(open_folders),
        );
        picture(
            &mut cx,
            &root,
            &folder.join(format!("typst-{name}.png")),
            Some(&paper),
            None,
            None,
        );
    }
    cx.update(|cx| Theme::change(ThemeMode::Light, None, cx));
    picture(
        &mut cx,
        &root,
        &folder.join("conflict.png"),
        Some(&report),
        Some("Changed by an agent.\n"),
        Some(open_folders),
    );
    picture(
        &mut cx,
        &root,
        &folder.join("naming.png"),
        Some(&report),
        None,
        Some(name_in_folder),
    );
    for (name, keys) in [("vim", VIM_OPERATOR), ("vim-visual", VIM_VISUAL)] {
        picture(
            &mut cx,
            &root,
            &folder.join(format!("{name}.png")),
            Some(&NotePath::new("Reading list.md").unwrap()),
            None,
            Some(keys),
        );
    }
    welcome(&mut cx, &folder.join("welcome.png"));
    update(&mut cx, &folder.join("update.png"));
    let vault = Vault::open(dir.path()).unwrap();
    for (name, signing_in, published) in [
        ("publish", false, None),
        ("sign-in", true, None),
        ("published", false, Some("<html>")),
        ("published-older", false, Some("<html>old")),
    ] {
        if let Some(text) = published {
            let address = Address {
                name: "e83940ed2384853a.html".into(),
                url: "https://kamio.ink/blob/e83940ed2384853a.html".into(),
                text: Revision::of(text),
            };
            vault.keep_address(&report, address).unwrap();
        }
        let to = folder.join(format!("{name}.png"));
        publish_bar(&mut cx, &vault, &report, signing_in, &to);
    }
    let copy = PrivateCopy {
        server: "http://127.0.0.1:9".into(),
        id: "file:1".into(),
        name: "Results.html".into(),
        text: Revision::of("<html>"),
    };
    let results = NotePath::new("Inbox/Results.html").unwrap();
    vault.create(&results, "<html>").unwrap();
    vault.keep_first_private(&results, copy).unwrap();
    publish_bar(
        &mut cx,
        &vault,
        &results,
        false,
        &folder.join("private.png"),
    );
    publications(&mut cx, &vault, &folder.join("publications.png"));
    skills(&mut cx, dir.path(), folder);
    for (mode, name) in [
        (ThemeMode::Light, "settings"),
        (ThemeMode::Dark, "settings-dark"),
    ] {
        cx.update(|cx| Theme::change(mode, None, cx));
        let to = folder.join(format!("{name}.png"));
        picture(
            &mut cx,
            &root,
            &to,
            None,
            None,
            Some(|window, cx| window.click("settings", cx)),
        );
    }
    cx.update(|cx| Theme::change(ThemeMode::Light, None, cx));
    let empty = dir.path().join("Empty");
    picture(&mut cx, &empty, &folder.join("empty.png"), None, None, None);
}

/// The bar above a web page. Without an account, it never asks the server.
fn publish_bar(
    cx: &mut HeadlessAppContext,
    vault: &Vault,
    page: &NotePath,
    signing_in: bool,
    to: &Path,
) {
    let (vault, path) = (vault.clone(), page.clone());
    let store = vault.root().join("no-account.json");
    let handle = cx
        .open_window(size(px(900.), px(60.)), |window, cx| {
            let client = Client::new("http://127.0.0.1:9", store);
            let view = cx.new(|cx| {
                let mut bar = PublishBar::new(vault, path, Page::new("<html>"), Some(client));
                bar.refresh(cx);
                bar
            });
            cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
        })
        .unwrap();
    if signing_in {
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("publish", cx);
        })
        .unwrap();
        cx.run_until_parked();
    }
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save(to)
        .unwrap();
    println!("wrote {}", to.display());
}

/// The inbox next to Kamio. Without an account, it never asks the server.
fn publications(cx: &mut HeadlessAppContext, vault: &Vault, to: &Path) {
    let client = Client::new("http://127.0.0.1:9", vault.root().join("no-account.json"));
    let handle = cx
        .open_window(size(px(850.), px(640.)), |window, cx| {
            let view = cx.new(|cx| {
                let mut page = Publications::new(vault.clone());
                page.set_client(Some(client), cx);
                page.load_local(cx);
                page
            });
            cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save(to)
        .unwrap();
    println!("wrote {}", to.display());
}

/// The page for agents' skills: before a folder is chosen, and with some in it.
fn skills(cx: &mut HeadlessAppContext, dir: &Path, folder: &Path) {
    let (home, from) = (dir.join("home"), dir.join("home/Notes/Skills"));
    for agent in [".claude", ".codex", ".gemini"] {
        std::fs::create_dir_all(home.join(agent)).unwrap();
    }
    for (name, about, more) in [
        (
            "literature-search",
            "Use this to find papers on a question, read them and write a map of what they agree on.",
            "",
        ),
        (
            "release-notes",
            "Use this when the person asks for release notes.",
            "disable-model-invocation: true\n",
        ),
        ("style-check", "Use this before you publish a document.", ""),
    ] {
        std::fs::create_dir_all(from.join(name)).unwrap();
        let text = format!("---\nname: {name}\ndescription: {about}\n{more}---\n");
        std::fs::write(from.join(name).join("SKILL.md"), text).unwrap();
    }
    let made = neon::skill_links::Skills::open(&from, &home).unwrap();
    made.link("literature-search").unwrap();
    made.link("release-notes").unwrap();
    for (chosen, name) in [(None, "skills-first.png"), (Some(from), "skills.png")] {
        let home = home.clone();
        let handle = cx
            .open_window(size(px(850.), px(420.)), |window, cx| {
                let view = cx.new(|cx| {
                    let mut page = SkillsPage::new(chosen, Some(home.clone()), &home.join("Notes"));
                    page.refresh(cx);
                    page
                });
                cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
            })
            .unwrap();
        let to = folder.join(name);
        cx.capture_screenshot(handle.into())
            .unwrap()
            .save(&to)
            .unwrap();
        println!("wrote {}", to.display());
    }
}

/// The question at a first start.
fn welcome(cx: &mut HeadlessAppContext, to: &Path) {
    let suggested = std::env::home_dir().map(|home| home.join("Neon"));
    let handle = cx
        .open_window(size(px(520.), px(300.)), |window, cx| {
            let view = cx.new(|_| Welcome::new(Settings::default(), suggested));
            cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save(to)
        .unwrap();
    println!("wrote {}", to.display());
}

/// A word changed and half a command typed.
const VIM_OPERATOR: fn(&mut Window, &mut App) = |window, cx| press(window, cx, "j w d w 2 d");
const VIM_VISUAL: fn(&mut Window, &mut App) = |window, cx| press(window, cx, "j w v j e");

fn press(window: &mut Window, cx: &mut App, keys: &'static str) {
    for key in keys.split(' ') {
        window.press(key, cx);
        window.render_frame(cx);
    }
}

/// Opens the folders down to the deepest one, so the tree is three levels deep.
fn open_folders(window: &mut Window, cx: &mut App) {
    for path in ["Projects", "Projects/Orbits", "Projects/Orbits/drafts"] {
        window.click(format!("folder:{path}"), cx);
    }
}

/// Opens the folders, then asks for a new note in the deepest one from the keyboard.
fn name_in_folder(window: &mut Window, cx: &mut App) {
    open_folders(window, cx);
    window.press("n", cx);
    window.input("Second draft", cx);
}

/// Opens the vault, shows `open`, and if `theirs` is given, types something and
/// lets another program write the file. `then` runs last, on the drawn window.
fn picture(
    cx: &mut HeadlessAppContext,
    root: &Path,
    to: &Path,
    open: Option<&NotePath>,
    theirs: Option<&str>,
    then: Option<fn(&mut Window, &mut App)>,
) {
    let library = Library::open(root).unwrap();
    let mut made: Option<Entity<Workspace>> = None;
    let handle = cx
        .open_window(size(px(1120.), px(760.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(library, Settings::default(), window, cx));
            made = Some(workspace.clone());
            cx.new(|cx| gpui_kit::base::Root::new(workspace, window, cx))
        })
        .unwrap();
    let workspace = made.expect("the window ran its builder");
    cx.update_window(handle.into(), |_, window, cx| {
        // Only the active window shows its caret and selection.
        window.activate_window();
        if let Some(path) = open {
            workspace.update(cx, |workspace, cx| workspace.visit(path, window, cx));
        }
        window.render_frame(cx);
        if theirs.is_some() {
            window.input("My own words. ", cx);
        }
    })
    .unwrap();
    if let (Some(path), Some(text)) = (open, theirs) {
        std::fs::write(root.join(path.as_str()), text).unwrap();
        cx.update_window(handle.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.reload(window, cx));
        })
        .unwrap();
    }
    cx.run_until_parked();
    if let Some(then) = then {
        cx.update_window(handle.into(), |_, window, cx| then(window, cx))
            .unwrap();
        cx.run_until_parked();
    }
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save(to)
        .unwrap();
    println!("wrote {}", to.display());
}

/// A vault with a bit of everything. Returns the note to show.
fn fill(root: &Path) -> NotePath {
    let vault = Vault::open(root).unwrap();
    let publish = |title: &str, agent: &str, body: &str, sources: &[&str]| {
        let sources = sources.iter().map(|&source| source.to_owned()).collect();
        let (title, agent, body) = (title.to_owned(), agent.to_owned(), body.to_owned());
        let asset = NewAsset {
            format: Format::Markdown,
            title,
            body,
            agent,
            sources,
        };
        vault.publish(&asset).unwrap().0
    };
    for folder in [
        "Projects/Orbits/drafts",
        "Projects/Atlas",
        "Projects/Grant renewal",
    ] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    for note in [
        "Projects/Orbits/Two bodies.md",
        "Projects/Orbits/Launch window.md",
        "Projects/Orbits/drafts/Abstract.md",
        "Projects/Atlas/Projections.md",
        "Reading list.md",
        "Daily/2026-12-17.md",
    ] {
        let path = NotePath::new(note).unwrap();
        let text = "# A note\nOne two three four.\nFive six seven eight.\n";
        vault.create(&path, text).unwrap();
    }
    publish(
        "Literature map of split burns, 1998 to 2026",
        "Scout",
        "Text.",
        &[],
    );
    publish("Projection error tables", "Codex", "Text.", &[]);
    publish(
        "Transfer orbit report",
        "Claude",
        REPORT,
        &["Two bodies", "Launch window"],
    )
}

/// The strip that offers a newer Neon. It never asks GitHub.
fn update(cx: &mut HeadlessAppContext, to: &Path) {
    let steps = Steps {
        check: || {
            Ok(Some(neon::release::Release {
                version: neon::release::Version([9, 0, 0]),
                page: String::new(),
                image: Some(neon::release::Image {
                    url: String::new(),
                    sha256: String::new(),
                }),
            }))
        },
        install: |_, _| Err("This is only a picture.".into()),
    };
    let handle = cx
        .open_window(size(px(900.), px(60.)), |window, cx| {
            let view = cx.new(|cx| {
                let mut bar = UpdateBar::with(Some("/Neon.app".into()), steps);
                bar.check(true, cx);
                bar
            });
            cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.capture_screenshot(handle.into())
        .unwrap()
        .save(to)
        .unwrap();
    println!("wrote {}", to.display());
}
