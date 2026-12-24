//! Draws a scene: links with a head for each relation, nodes with a shape for each kind,
//! and the names that fit. Shapes tell things apart without colour.

use std::sync::Arc;

use gpui_kit::{
    AnyElement, App, Background, BorderStyle, Bounds, Hsla, IntoElement, Path, PathBuilder, Pixels,
    Point, ShapedLine, SharedString, StrikethroughStyle, Styled as _, TextAlign, TextRun, Window,
    canvas, component::ActiveTheme as _, fill, font, point, px, quad, size,
};

use super::{
    Aim, Camera,
    model::{Filter, Kind, LABEL, Label, Line, Node, Rel, Scene, State, place_labels},
};
use crate::brand::Tone;

/// The size of names.
const TEXT: f32 = 12.;
/// Nodes with this many links keep their names over smaller nodes.
const HUB: usize = 6;

/// How far the tips of a diamond reach, for a node of radius 1.
const TIP: f32 = 1.3;

/// What a frame of the graph shows.
pub struct Picture {
    pub scene: Arc<Scene>,
    pub aim: Aim,
    /// The node under the pointer or the keyboard.
    pub lit: Option<usize>,
    /// The node being read.
    pub open: Option<usize>,
    /// Whether the keyboard is on `lit`.
    pub ring: bool,
}

fn rel_color(rel: Rel, cx: &App) -> Hsla {
    match rel {
        Rel::Supports => Tone::Ok.color(cx),
        Rel::Attacks => Tone::Bad.color(cx),
        Rel::Depends => cx.theme().muted_foreground,
        Rel::Unresolved => cx.theme().muted_foreground.opacity(0.7),
    }
}

/// A shape's fill, border and whether the border is dashed.
fn kind_colors(kind: Kind, withdrawn: bool, open: bool, cx: &App) -> (Hsla, Hsla, bool) {
    let back = cx.theme().background;
    let color = match kind {
        _ if withdrawn => Tone::Bad.color(cx),
        Kind::Report => Tone::Info.color(cx),
        Kind::Missing => Tone::Neutral.color(cx),
        Kind::Note | Kind::Synthesis => cx.theme().primary,
    };
    let inside = match kind {
        _ if open => color,
        Kind::Synthesis if !withdrawn => color,
        Kind::Missing => back,
        // Opaque, so that links do not show through.
        _ => back.blend(color.opacity(0.18)),
    };
    (inside, color, withdrawn || kind == Kind::Missing)
}

/// How far a node reaches from its middle.
fn extent(node: &Node, scale: f32) -> f32 {
    node.radius()
        * scale
        * if node.kind == Kind::Synthesis {
            TIP
        } else {
            1.
        }
}

/// How solid something is while others are looked at.
#[derive(Clone, Copy, PartialEq)]
struct Fade(f32);

fn paint_shape(
    kind: Kind,
    at: Point<Pixels>,
    r: f32,
    border: f32,
    (inside, edge, dashed): (Hsla, Hsla, bool),
    window: &mut Window,
) {
    if kind == Kind::Synthesis {
        // As large as a square of this radius turned on its corner.
        let reach = px(r * TIP);
        let corners = [
            point(at.x, at.y - reach),
            point(at.x + reach, at.y),
            point(at.x, at.y + reach),
            point(at.x - reach, at.y),
        ];
        let mut outline = PathBuilder::stroke(px(border));
        if dashed {
            outline = outline.dash_array(&[px(4.), px(3.)]);
        }
        for (builder, color) in [(PathBuilder::fill(), inside), (outline, edge)] {
            let mut path = builder;
            path.move_to(corners[0]);
            for corner in &corners[1..] {
                path.line_to(*corner);
            }
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
        return;
    }
    let bounds = Bounds::centered_at(at, size(px(2. * r), px(2. * r)));
    let round = if kind == Kind::Report { r * 0.3 } else { r };
    window.paint_quad(quad(
        bounds,
        px(round),
        inside,
        px(border),
        edge,
        if dashed {
            BorderStyle::Dashed
        } else {
            BorderStyle::Solid
        },
    ));
}

/// Paths of one look, painted together.
struct Batch {
    rel: Rel,
    dashed: bool,
    faded: bool,
    line: PathBuilder,
    head: PathBuilder,
}

impl Batch {
    fn new(rel: Rel, dashed: bool, faded: bool, scale: f32) -> Self {
        let line = PathBuilder::stroke(px(1.4));
        let line = match rel {
            Rel::Unresolved => line.dash_array(&[px(2.), px(4.)]),
            _ if dashed => line.dash_array(&[px(7.), px(4.)]),
            _ => line,
        };
        let head = match rel {
            Rel::Supports => PathBuilder::fill(),
            Rel::Attacks => PathBuilder::stroke(px((3. * scale).max(1.5))),
            _ => PathBuilder::stroke(px(1.4)),
        };
        Self {
            rel,
            dashed,
            faded,
            line,
            head,
        }
    }

    /// A line from `a` to `b`, which are where the shapes end.
    fn add(&mut self, a: Point<Pixels>, b: Point<Pixels>, along: (f32, f32), scale: f32) {
        self.line.move_to(a);
        self.line.line_to(b);
        let (ux, uy) = along;
        let at = |back: f32, side: f32| {
            point(
                b.x - px((ux * back + uy * side) * scale),
                b.y - px((uy * back - ux * side) * scale),
            )
        };
        match self.rel {
            Rel::Supports => {
                self.head.move_to(at(0., 0.));
                self.head.line_to(at(9., 5.));
                self.head.line_to(at(9., -5.));
                self.head.close();
            }
            Rel::Attacks => {
                self.head.move_to(at(2., 6.));
                self.head.line_to(at(2., -6.));
            }
            Rel::Depends | Rel::Unresolved => {
                self.head.move_to(at(8., 4.5));
                self.head.line_to(at(0., 0.));
                self.head.line_to(at(8., -4.5));
            }
        }
    }

    /// Paints the lines and gives back the heads, which go over the names' backing.
    fn paint_line(self, window: &mut Window, cx: &App) -> Option<(Path, Hsla)> {
        let color = rel_color(self.rel, cx).opacity(if self.faded { 0.15 } else { 1. });
        if let Ok(line) = self.line.build() {
            window.paint_path(line, color);
        }
        Some((self.head.build().ok()?, color))
    }
}

fn dot(at: Point<Pixels>, r: f32, color: impl Into<Background>, window: &mut Window) {
    let bounds = Bounds::centered_at(at, size(px(2. * r), px(2. * r)));
    window.paint_quad(fill(bounds, color).corner_radii(px(r)));
}

fn state_tone(state: State) -> Tone {
    if state == State::Stale {
        Tone::Bad
    } else {
        Tone::Warn
    }
}

impl Picture {
    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let camera = self.aim.camera(&self.scene, bounds.size);
        let scale = camera.node_scale();
        let at: Vec<Point<Pixels>> = self
            .scene
            .nodes
            .iter()
            .map(|(_, spot)| {
                let (x, y) = camera.on_screen(*spot);
                bounds.origin + point(px(x), px(y))
            })
            .collect();
        // Looking at a node dims what it does not link to.
        let near = self
            .lit
            .or(self.open)
            .map(|node| (node, self.scene.near(node)));
        let quiet = |node: usize| near.as_ref().is_some_and(|(_, near)| !near.contains(&node));
        let faded = |line: &Line| {
            near.as_ref()
                .is_some_and(|(node, _)| line.from != *node && line.to != *node)
        };
        let heads = self.paint_links(&at, scale, bounds, faded, window, cx);
        for (i, (node, _)) in self.scene.nodes.iter().enumerate() {
            let r = node.radius() * scale;
            if !bounds.dilate(px(r + 20.)).contains(&at[i]) {
                continue;
            }
            let fade = Fade(if quiet(i) { 0.25 } else { 1. });
            self.paint_node(i, node, at[i], r, fade, window, cx);
        }
        let names = self.names(&at, scale, bounds, quiet, window, cx);
        let back = cx.theme().background.opacity(0.75);
        for (origin, line) in &names {
            // Links pass behind the names, but their heads say what they mean.
            let behind = Bounds::new(
                *origin - point(px(2.), px(0.)),
                size(line.width + px(4.), px(LABEL.0)),
            );
            window.paint_quad(fill(behind, back).corner_radii(px(3.)));
        }
        for (head, color) in heads {
            window.paint_path(head, color);
        }
        for (origin, line) in names {
            line.paint(origin, px(LABEL.0), TextAlign::Left, None, window, cx)
                .ok();
        }
    }

    fn paint_links(
        &self,
        at: &[Point<Pixels>],
        scale: f32,
        bounds: Bounds<Pixels>,
        faded: impl Fn(&Line) -> bool,
        window: &mut Window,
        cx: &App,
    ) -> Vec<(Path, Hsla)> {
        let mut batches: Vec<Batch> = Vec::new();
        let mut marks = Vec::new();
        for line in &self.scene.lines {
            let (a, b) = (at[line.from], at[line.to]);
            let seen = Bounds::from_corners(a.min(&b), a.max(&b));
            if !bounds.dilate(px(20.)).intersects(&seen.dilate(px(1.))) {
                continue;
            }
            let (dx, dy) = (f32::from(b.x - a.x), f32::from(b.y - a.y));
            let length = dx.hypot(dy);
            let ends = |i: usize| extent(&self.scene.nodes[i].0, scale) + 3.;
            let (start, end) = (ends(line.from), ends(line.to));
            if length <= start + end {
                continue;
            }
            let (ux, uy) = (dx / length, dy / length);
            let side = line.side * 7. * scale.max(0.6);
            let shift = point(px(-uy * side), px(ux * side));
            let a = a + shift + point(px(ux * start), px(uy * start));
            let b = b + shift - point(px(ux * end), px(uy * end));
            let (dashed, faded) = (line.state > State::Current, faded(line));
            let found = batches
                .iter()
                .position(|x| (x.rel, x.dashed, x.faded) == (line.rel, dashed, faded));
            let batch = found.unwrap_or_else(|| {
                batches.push(Batch::new(line.rel, dashed, faded, scale));
                batches.len() - 1
            });
            batches[batch].add(a, b, (ux, uy), scale);
            if dashed && !faded {
                let middle = point((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
                marks.push((middle, state_tone(line.state)));
            }
        }
        // The bright ones go on top.
        batches.sort_by_key(|batch| !batch.faded);
        let heads = batches
            .into_iter()
            .filter_map(|batch| batch.paint_line(window, cx))
            .collect();
        for (middle, tone) in marks {
            dot(middle, 3.5 * scale.max(0.6), tone.color(cx), window);
        }
        heads
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_node(
        &self,
        i: usize,
        node: &Node,
        at: Point<Pixels>,
        r: f32,
        Fade(fade): Fade,
        window: &mut Window,
        cx: &mut App,
    ) {
        let theme = cx.theme();
        let (back, front) = (theme.background, theme.foreground);
        let open = self.open == Some(i);
        let (inside, mut edge, dashed) = kind_colors(node.kind, node.withdrawn, open, cx);
        let mut border = 2. * (r / 8.).clamp(0.5, 1.);
        if open || self.lit == Some(i) {
            (edge, border) = (front, 2.5);
        }
        if self.ring && self.lit == Some(i) {
            let around = Bounds::centered_at(at, size(px(2. * r + 12.), px(2. * r + 12.)));
            window.paint_quad(quad(
                around,
                px(r + 6.),
                gpui_kit::transparent_black(),
                px(2.),
                theme.ring,
                BorderStyle::Solid,
            ));
        }
        // Faded over the background, so that links stay behind it.
        let dim = |color: Hsla| back.blend(color.opacity(fade));
        paint_shape(
            node.kind,
            at,
            r,
            border,
            (dim(inside), dim(edge), dashed),
            window,
        );
        if node.state > State::Current && r > 4. {
            let spot = at + point(px(r * 0.8), px(-r * 0.8));
            dot(spot, 6., dim(state_tone(node.state).color(cx)), window);
            let mut bold = font(".SystemUIFont");
            bold.weight = gpui_kit::FontWeight::BOLD;
            let mark = TextRun {
                len: 1,
                font: bold,
                color: dim(back),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window
                .text_system()
                .shape_line("!".into(), px(10.), &[mark], None);
            let origin = spot - point(line.width * 0.5, px(6.));
            line.paint(origin, px(12.), TextAlign::Left, None, window, cx)
                .ok();
        }
    }

    /// The names that fit, and where each goes.
    fn names(
        &self,
        at: &[Point<Pixels>],
        scale: f32,
        bounds: Bounds<Pixels>,
        quiet: impl Fn(usize) -> bool,
        window: &mut Window,
        cx: &App,
    ) -> Vec<(Point<Pixels>, ShapedLine)> {
        let looking = self.lit.or(self.open).is_some();
        let mut names = Vec::new();
        let mut labels = Vec::new();
        for (i, (node, _)) in self.scene.nodes.iter().enumerate() {
            if !bounds.dilate(px(100.)).contains(&at[i]) {
                continue;
            }
            let name = node.short();
            let near = looking && !quiet(i);
            labels.push(Label {
                node: i,
                x: at[i].x.into(),
                y: at[i].y.into(),
                r: extent(node, scale),
                width: name.chars().count() as f32 * 6.6 + 6.,
                rank: node.degree + if near { 1000 } else { 0 },
                hub: near || node.degree >= HUB,
                force: self.lit == Some(i) || self.open == Some(i),
            });
            names.push((i, name));
        }
        let front = cx.theme().foreground;
        let mut placed = Vec::new();
        let style = window.text_style();
        for i in place_labels(labels) {
            let Ok(found) = names.binary_search_by_key(&i, |(i, _)| *i) else {
                continue;
            };
            let name = SharedString::from(std::mem::take(&mut names[found].1));
            let node = &self.scene.nodes[i].0;
            let color = match node.kind {
                _ if node.withdrawn => Tone::Bad.color(cx),
                Kind::Missing => Tone::Neutral.color(cx),
                _ => front,
            };
            let mut font = style.font();
            if node.kind == Kind::Missing {
                font = font.italic();
            }
            let color = if quiet(i) { color.opacity(0.3) } else { color };
            let run = TextRun {
                len: name.len(),
                font,
                color,
                background_color: None,
                underline: None,
                strikethrough: node.withdrawn.then(|| StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(color),
                }),
            };
            let line = window
                .text_system()
                .shape_line(name, px(TEXT), &[run], None);
            let top = at[i].y + px(extent(node, scale) + LABEL.1);
            let origin = point(at[i].x - line.width * 0.5, top);
            placed.push((origin, line));
        }
        placed
    }

    pub fn element(self, measured: impl FnOnce(Bounds<Pixels>) + 'static) -> AnyElement {
        canvas(
            move |bounds, _, _| measured(bounds),
            move |bounds, (), window, cx| {
                window.with_content_mask(Some(gpui_kit::ContentMask { bounds }), |window| {
                    self.paint(bounds, window, cx)
                });
            },
        )
        .size_full()
        .into_any_element()
    }
}

/// What a filter lets through, as it is drawn.
pub fn swatch(filter: Filter) -> impl IntoElement {
    let wide = if matches!(filter, Filter::Rel(_)) {
        24.
    } else {
        12.
    };
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            let (kind, withdrawn) = match filter {
                Filter::Kind(kind) => (kind, false),
                Filter::Withdrawn => (Kind::Note, true),
                Filter::Rel(rel) => {
                    let y = bounds.center().y;
                    let mut batch = Batch::new(rel, false, false, 0.9);
                    batch.add(
                        point(bounds.left(), y),
                        point(bounds.right(), y),
                        (1., 0.),
                        0.9,
                    );
                    if let Some((head, color)) = batch.paint_line(window, cx) {
                        window.paint_path(head, color);
                    }
                    return;
                }
            };
            let r = if kind == Kind::Synthesis { 4. } else { 5. };
            let colors = kind_colors(kind, withdrawn, false, cx);
            paint_shape(kind, bounds.center(), r, 1.5, colors, window);
        },
    )
    .flex_none()
    .w(px(wide))
    .h(px(12.))
}

impl Camera {
    /// How large nodes are drawn: they shrink less than the picture.
    pub fn node_scale(self) -> f32 {
        self.zoom.sqrt().clamp(0.35, 1.2)
    }
}
