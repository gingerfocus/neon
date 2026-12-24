//! Neon's colours and icons. The orange and dark surfaces match Kamio.

use std::{borrow::Cow, rc::Rc, sync::Once};

use gpui_kit::{
    App, AssetSource, Global, SharedString, Window, WindowAppearance,
    component::{
        Theme, ThemeConfig, ThemeMode,
        highlighter::{GrammarConfig, LanguageRegistry},
    },
};

use crate::settings::Appearance;

gpui_kit::assets::icon_assets!(
    Extra,
    [
        ArrowLeft,
        ArrowUp,
        BookOpen,
        Check,
        CircleDot,
        CircleX,
        Clock,
        Columns3,
        Copy,
        Database,
        Download,
        Eraser,
        ExternalLink,
        FileDiff,
        FilePlus,
        FileText,
        Film,
        Flag,
        FoldVertical,
        FolderPlus,
        GitCommitHorizontal,
        GitMerge,
        GitPullRequest,
        Inbox,
        Info,
        KeyRound,
        Laptop,
        Link,
        Link2,
        ListOrdered,
        Loader,
        Maximize,
        MessageSquare,
        Network,
        Paperclip,
        PenLine,
        Play,
        Plus,
        RefreshCw,
        RotateCcw,
        Server,
        ShieldAlert,
        ShieldCheck,
        ShieldQuestionMark,
        Trash,
        TriangleAlert,
        UnfoldVertical,
        Upload,
        UserPlus,
        Users,
        Wrench,
        X,
        ZoomIn,
        ZoomOut
    ]
);

/// Neon's icon and the Kamio artwork it shows.
const ART: [(&str, &[u8]); 4] = [
    ("neon.svg", include_bytes!("../../../etc/branding/icon.svg")),
    (
        crate::brand::FACTORY,
        include_bytes!("../../../etc/branding/kamio-factory.svg"),
    ),
    (
        crate::brand::LINKS,
        include_bytes!("../../../etc/branding/kamio-links.svg"),
    ),
    (
        crate::brand::SUNSET,
        include_bytes!("../../../etc/branding/kamio-sunset.svg"),
    ),
];

/// The toolkit's icons, and the few that Neon adds to them.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ART.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        match Extra.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut found = gpui_kit::assets::Assets.list(path)?;
        found.extend(Extra.list(path)?);
        found.extend(
            ART.iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::from(*name)),
        );
        Ok(found)
    }
}

/// Starts the toolkit with Neon's colours, for light and for dark.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    // The registry is shared by all app contexts, including in tests.
    static LANGUAGES: Once = Once::new();
    LANGUAGES.call_once(|| {
        let typst = GrammarConfig::new(
            "typst",
            tree_sitter_typst::LANGUAGE.into(),
            vec![],
            include_str!("typst.scm"),
            tree_sitter_typst::INJECTIONS_QUERY,
            "",
        );
        let registry = LanguageRegistry::singleton();
        registry.register("typst", &typst);
        registry.register("typ", &typst);

        let latex = GrammarConfig::new(
            "latex",
            tree_sitter_latex::LANGUAGE.into(),
            vec![],
            include_str!("latex.scm"),
            "",
            "",
        );
        registry.register("latex", &latex);
        registry.register("tex", &latex);

        // Extend the bundled Markdown queries, keeping inline and fenced injections.
        let mut markdown = registry
            .language("markdown")
            .expect("bundled Markdown grammar");
        markdown.highlights =
            format!("{}\n{}", markdown.highlights, include_str!("markdown.scm")).into();
        registry.register("markdown", &markdown);
    });
    let [light, dark] = themes();
    let mode = Theme::global(cx).mode;
    let theme = Theme::global_mut(cx);
    (theme.light_theme, theme.dark_theme) = (Rc::new(light), Rc::new(dark));
    Theme::change(mode, None, cx);
}

/// What the user chose, for windows that open later.
struct Chosen(Appearance);

impl Global for Chosen {}

/// Shows Neon as the user chose, now and in windows that open later.
pub fn apply(appearance: Appearance, window: &mut Window, cx: &mut App) {
    cx.set_global(Chosen(appearance));
    // The title bars, and the web pages that ask, follow this.
    cx.set_window_appearance(match appearance {
        Appearance::System => None,
        Appearance::Light => Some(WindowAppearance::Light),
        Appearance::Dark => Some(WindowAppearance::Dark),
    });
    sync(window, cx);
}

/// Shows the theme the user chose, in a new window or after the system changed.
pub fn sync(window: &mut Window, cx: &mut App) {
    let mode = match cx.try_global::<Chosen>().map(|chosen| chosen.0) {
        Some(Appearance::Light) => ThemeMode::Light,
        Some(Appearance::Dark) => ThemeMode::Dark,
        // The app's own, since a window hears of a change only later.
        Some(Appearance::System) => cx.window_appearance().into(),
        None => window.appearance().into(),
    };
    if Theme::global(cx).mode != mode {
        Theme::change(mode, Some(window), cx);
    }
}

fn themes() -> [ThemeConfig; 2] {
    serde_json::from_str(include_str!("theme.json")).expect("theme.json is part of the program")
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        Hsla, Rgba, TestAppContext,
        component::{ActiveTheme as _, ThemeMode, highlighter::SyntaxHighlighter, input::Rope},
    };

    use super::*;

    /// How far apart two colours are, as WCAG counts it.
    fn contrast(one: Hsla, other: Hsla) -> f32 {
        let light = |color: Hsla| {
            let color = Rgba::from(color);
            let part = |value: f32| {
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * part(color.r) + 0.7152 * part(color.g) + 0.0722 * part(color.b) + 0.05
        };
        let (one, other) = (light(one), light(other));
        one.max(other) / one.min(other)
    }

    #[test]
    fn every_icon_that_neon_adds_can_be_drawn() {
        for icon in Extra.list("").unwrap() {
            assert!(Assets.load(&icon).unwrap().is_some(), "{icon}");
        }
        for (name, _) in ART {
            assert!(Assets.load(name).unwrap().is_some(), "{name}");
        }
        assert!(Assets.load("icons/folder.svg").unwrap().is_some());
    }

    #[gpui_kit::test]
    fn each_language_uses_the_active_palette(cx: &mut TestAppContext) {
        cx.update(init);
        let check = |cx: &mut TestAppContext, language, source: &str, tokens: &[(&str, &str)]| {
            let mut parser = SyntaxHighlighter::new(language);
            assert_eq!(parser.language().as_ref(), language);
            parser.update(None, &Rope::from(source), None);
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                cx.update(|cx| Theme::change(mode, None, cx));
                cx.read(|cx| {
                    let palette = cx.theme().highlight_theme.as_ref();
                    let styles = parser.styles(&(0..source.len()), palette);
                    for &(token, name) in tokens {
                        let index = source.find(token).unwrap();
                        let expected = palette.style(name).unwrap().color.unwrap();
                        let found = styles
                            .iter()
                            .find(|(range, _)| range.contains(&index))
                            .and_then(|(_, style)| style.color);
                        assert_eq!(found, Some(expected), "{language} {token} in {mode:?}");
                    }
                });
            }
        };
        check(
            cx,
            "markdown",
            "# Notes\n\n- [x] `code` and [site](https://example.org)\n\n\
             | Tasks |\n| --- |\n| Done |\n\n```typst\n#let x = 42\n```\n",
            &[
                ("Notes", "title"),
                ("- ", "punctuation.list_marker"),
                ("[x]", "string"),
                ("Tasks", "title"),
                ("typst", "label"),
                ("code", "text.code.span"),
                ("site", "link_text"),
                ("https", "link_uri"),
                ("let", "keyword"),
                ("42", "number"),
            ],
        );
        check(
            cx,
            "typst",
            "= Notes\n// comment\n#let n = 42\n#text(size: 12pt)[Hello]\n#let s = \"abc\"\n$x^2$\n",
            &[
                ("Notes", "title"),
                ("comment", "comment"),
                ("let", "keyword"),
                ("42", "number"),
                ("text", "function"),
                ("size", "property"),
                ("abc", "string"),
                ("x^", "variable"),
            ],
        );
        check(
            cx,
            "latex",
            "\\documentclass{article}\n% remark\n\\begin{document}\n\\section{Notes}\n\
             Hello \\emph{you}, see \\ref{one}: $x^2$\n\\end{document}\n",
            &[
                ("\\documentclass", "function"),
                ("remark", "comment"),
                ("\\begin", "keyword"),
                ("document}\n\\section", "property"),
                ("\\section", "function"),
                ("Notes", "title"),
                ("\\emph", "function"),
                ("one", "link_text"),
                ("$x", "punctuation.special"),
                ("^", "operator"),
            ],
        );
    }

    #[gpui_kit::test]
    fn text_is_easy_to_read_in_light_and_dark(cx: &mut TestAppContext) {
        cx.update(init);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            cx.update(|cx| Theme::change(mode, None, cx));
            cx.read(|cx| {
                let theme = cx.theme();
                let syntax = &theme.highlight_theme.style.syntax;
                let entries = serde_json::to_value(syntax).unwrap();
                for name in entries.as_object().unwrap().keys() {
                    if let Some(text) = syntax.style(name).and_then(|style| style.color) {
                        for behind in [theme.background, theme.sidebar] {
                            let found = contrast(text, behind);
                            assert!(found >= 4.5, "{name} in {mode:?}: {found}");
                        }
                    }
                }
                for (what, text, behind) in [
                    ("text", theme.foreground, theme.background),
                    ("muted", theme.muted_foreground, theme.background),
                    ("banner", theme.foreground, theme.muted),
                    ("link", theme.link, theme.background),
                    ("button", theme.primary_foreground, theme.primary),
                    ("sidebar", theme.sidebar_foreground, theme.sidebar),
                    ("sidebar muted", theme.muted_foreground, theme.sidebar),
                    (
                        "selected",
                        theme.sidebar_accent_foreground,
                        theme.sidebar_accent,
                    ),
                    (
                        "selected muted",
                        theme.muted_foreground,
                        theme.sidebar_accent,
                    ),
                    ("problem", theme.danger, theme.background),
                ] {
                    let found = contrast(text, behind);
                    assert!(found >= 4.5, "{what} in {mode:?}: {found}");
                }
                // Status words sit on a tint of their own colour, over the page.
                for tone in crate::brand::Tone::ALL {
                    for behind in [theme.background, theme.sidebar] {
                        let badge = behind.blend(tone.soft(cx));
                        let found = contrast(tone.color(cx), badge);
                        assert!(found >= 4.5, "{tone:?} in {mode:?}: {found}");
                    }
                }
            });
        }
    }
}
