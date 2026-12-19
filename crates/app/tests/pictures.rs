//! Draws the window into PNG files, for a person to look at.
//!
//! `NEON_PICTURES=<folder> cargo test -p neon --test pictures`
//!
//! It has its own `main` because macOS only draws from the main thread.

use std::{path::Path, sync::Arc};

use gpui_kit::{
    AppContext as _, Entity, HeadlessAppContext,
    component::{Theme, ThemeMode},
    px, size,
    test::TestWindowExt as _,
};
use neon::{library::Library, workspace::Workspace};
use neon_vault::{NewAsset, NotePath, Vault};

const REPORT: &str = "The transfer from [[Two bodies]] holds to about 0.1 % once the
burn is split, which agrees with [[Launch window]]. The drag term is
still open; see [[Atmosphere model]].

## Method

1. Integrate the planar problem with a *fixed* step.
2. Compare the **energy drift** against the analytic orbit.

```python
def drift(e0, e1):
    return abs(e1 - e0) / abs(e0)
```

| Step (s) | Drift    | Time (s) |
|---------:|---------:|---------:|
|       10 | 1.2e-7   |      4.1 |
|       60 | 8.8e-6   |      0.7 |

## Open questions

- Does the split burn survive a real engine's start-up transient?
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
        Arc::new(gpui_kit::assets::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(gpui_kit::init);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Research");
    let report = fill(&root);
    for (mode, name) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        cx.update(|cx| Theme::change(mode, None, cx));
        picture(
            &mut cx,
            &root,
            &folder.join(format!("{name}.png")),
            Some(&report),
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
    );
    let empty = dir.path().join("Empty");
    picture(&mut cx, &empty, &folder.join("empty.png"), None, None);
}

/// Opens the vault, shows `open`, and if `theirs` is given, types something and
/// lets another program write the file.
fn picture(
    cx: &mut HeadlessAppContext,
    root: &Path,
    to: &Path,
    open: Option<&NotePath>,
    theirs: Option<&str>,
) {
    let library = Library::open(root).unwrap();
    let mut made: Option<Entity<Workspace>> = None;
    let handle = cx
        .open_window(size(px(1120.), px(760.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(library, window, cx));
            made = Some(workspace.clone());
            cx.new(|cx| gpui_kit::base::Root::new(workspace, window, cx))
        })
        .unwrap();
    let workspace = made.expect("the window ran its builder");
    cx.update_window(handle.into(), |_, window, cx| {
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
            title,
            body,
            agent,
            sources,
        };
        vault.publish(&asset).unwrap().0
    };
    for project in ["Orbits", "Atlas", "Grant renewal"] {
        vault.create_project(project).unwrap();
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
        vault.create(&path, "A note.\n").unwrap();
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
