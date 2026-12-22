//! What Neon shows of Kamio: its product icons, sunset mark, serif headings and
//! status colours. See `etc/branding/README.md`.

use gpui_kit::{
    App, Div, Hsla, ParentElement as _, SharedString, Styled as _,
    assets::IconName,
    component::{ActiveTheme as _, Icon, Sizable as _},
    div, px, rgb, svg,
};

/// The orange wireframe cubes.
pub const FACTORY: &str = "kamio/factory.svg";
/// The stacked sheets of Links.
pub const LINKS: &str = "kamio/links.svg";
pub const SUNSET: &str = "kamio/sunset.svg";

/// Kamio's display face.
pub const SERIF: &str = "Georgia";

/// A status colour. Each state keeps one tone wherever it appears, with an icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Info,
    Ok,
    Warn,
    Bad,
}

impl Tone {
    #[cfg(test)]
    pub(crate) const ALL: [Tone; 6] = [
        Tone::Neutral,
        Tone::Accent,
        Tone::Info,
        Tone::Ok,
        Tone::Warn,
        Tone::Bad,
    ];

    /// The colour of text and icons.
    pub fn color(self, cx: &App) -> Hsla {
        let theme = cx.theme();
        let dark = theme.mode.is_dark();
        let pick = |night: u32, day: u32| Hsla::from(rgb(if dark { night } else { day }));
        match self {
            Tone::Neutral => theme.muted_foreground,
            Tone::Accent => theme.link,
            Tone::Info => pick(0x60a5fa, 0x1d4ed8),
            Tone::Ok => pick(0x4ade80, 0x166534),
            Tone::Warn => pick(0xfacc15, 0x854d0e),
            Tone::Bad => pick(0xf87171, 0xb91c1c),
        }
    }

    /// The tint behind a badge.
    pub fn soft(self, cx: &App) -> Hsla {
        let alpha = if cx.theme().mode.is_dark() {
            0.13
        } else {
            0.09
        };
        match self {
            Tone::Neutral => cx.theme().muted,
            Tone::Accent => cx.theme().primary.opacity(alpha),
            tone => tone.color(cx).opacity(alpha),
        }
    }
}

/// A pill with an icon and a few words, in one tone.
pub fn badge(tone: Tone, icon: IconName, text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .px(px(7.))
        .py(px(1.))
        .rounded_full()
        .text_xs()
        .bg(tone.soft(cx))
        .text_color(tone.color(cx))
        .child(Icon::new(icon).xsmall())
        .child(text.into())
}

/// A product icon in Kamio's orange.
pub fn product(path: &'static str, size: f32, cx: &App) -> Icon {
    Icon::default()
        .path(path)
        .size(px(size))
        .text_color(cx.theme().primary)
}

/// The sunset-and-wordmark mark.
pub fn sunset(width: f32, cx: &App) -> gpui_kit::Svg {
    svg()
        .path(SUNSET)
        .w(px(width))
        .h(px(width * 236. / 800.))
        .flex_none()
        .text_color(cx.theme().primary)
}

/// A page heading: the product's icon and its name in Kamio's serif.
pub fn heading(icon: &'static str, title: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(product(icon, 20., cx))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(SERIF)
                .text_xl()
                .child(title.into()),
        )
}
