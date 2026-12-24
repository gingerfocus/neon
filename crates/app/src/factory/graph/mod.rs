//! The reports and notes of an organization as a graph: what cites what, what still
//! holds, and the text of whichever one is being read.

pub mod model;
mod paint;

use std::{cell::Cell, collections::BTreeSet, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollDelta,
    ScrollEvent, ScrollHandle, SharedString, Size, Task, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    deferred, div, point,
    prelude::*,
    px, relative,
};
use neon_kamio::{
    Error,
    factory::{Evidence, FileDetail, Synthesis},
};

use super::{Action, Factory, View, Wanted, ago, card, input, status::state_badge};
use crate::brand::{self, Tone};
use model::{Ask, Edge, Filter, Filters, Graph, Kind, Node, Rel, Scene, Spot, State};
use paint::{Picture, swatch};

/// How often the graph is read again: the change feed does not report every change to it.
const POLL: Duration = Duration::from_secs(10);
const ZOOM: (f32, f32) = (0.04, 4.);
/// How far a key moves the picture.
const STEP: f32 = 80.;
/// A press that moves less than this is a click.
const SLOP: f32 = 5.;
const FOUND: usize = 8;

const FILTERS: [(Filter, &str); 8] = [
    (Filter::Kind(Kind::Note), "Notes"),
    (Filter::Kind(Kind::Report), "Reports"),
    (Filter::Kind(Kind::Synthesis), "Syntheses"),
    (Filter::Kind(Kind::Missing), "Missing"),
    (Filter::Withdrawn, "Withdrawn"),
    (Filter::Rel(Rel::Supports), "Supports"),
    (Filter::Rel(Rel::Attacks), "Challenges"),
    (Filter::Rel(Rel::Depends), "Depends"),
];

/// Where the scene's origin is on the canvas, and how large the scene is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    x: f32,
    y: f32,
    zoom: f32,
}

impl Camera {
    fn on_screen(self, spot: Spot) -> (f32, f32) {
        (spot.x * self.zoom + self.x, spot.y * self.zoom + self.y)
    }

    fn fit(scene: &Scene, (w, h): (f32, f32)) -> Self {
        let (mut low, mut high) = ([f32::MAX; 2], [f32::MIN; 2]);
        for (_, spot) in &scene.nodes {
            low = [low[0].min(spot.x), low[1].min(spot.y)];
            high = [high[0].max(spot.x), high[1].max(spot.y)];
        }
        if scene.nodes.is_empty() {
            (low, high) = ([0.; 2], [0.; 2]);
        }
        let zoom = ((w - 100.) / (high[0] - low[0]).max(1.))
            .min((h - 100.) / (high[1] - low[1]).max(1.))
            .clamp(ZOOM.0, 1.4);
        Self {
            x: w / 2. - (low[0] + high[0]) / 2. * zoom,
            y: h / 2. - (low[1] + high[1]) / 2. * zoom,
            zoom,
        }
    }

    /// Zooms while the place under `(x, y)` stays there.
    fn zoomed(self, factor: f32, (x, y): (f32, f32)) -> Self {
        let zoom = (self.zoom * factor).clamp(ZOOM.0, ZOOM.1);
        let by = zoom / self.zoom;
        Self {
            x: x - (x - self.x) * by,
            y: y - (y - self.y) * by,
            zoom,
        }
    }
}

/// What the camera is on. It becomes a [`Camera`] once the size of the canvas is known.
#[derive(Clone, Debug, PartialEq)]
pub enum Aim {
    /// All of it.
    Fit,
    /// This place, moved so that the node, if one is given, can be seen.
    At(Camera, Option<String>),
    /// A node in the middle, at this zoom.
    Node(String, f32),
}

impl Aim {
    fn camera(&self, scene: &Scene, size: Size<Pixels>) -> Camera {
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let spot = |id: &str| scene.index(id).map(|i| scene.nodes[i].1);
        let centred = |spot: Spot, zoom: f32| Camera {
            x: w / 2. - spot.x * zoom,
            y: h / 2. - spot.y * zoom,
            zoom,
        };
        match self {
            Aim::Fit => Camera::fit(scene, (w, h)),
            Aim::Node(id, zoom) => {
                spot(id).map_or_else(|| Camera::fit(scene, (w, h)), |s| centred(s, *zoom))
            }
            Aim::At(camera, node) => {
                let Some(spot) = node.as_deref().and_then(spot) else {
                    return *camera;
                };
                let (x, y) = camera.on_screen(spot);
                let seen = (40. ..=w - 40.).contains(&x) && (40. ..=h - 40.).contains(&y);
                if seen {
                    *camera
                } else {
                    centred(spot, camera.zoom)
                }
            }
        }
    }
}

/// The text of what is being read.
enum Text {
    File(Box<FileDetail>),
    Synthesis(Box<Synthesis>),
}

struct Reading {
    id: String,
    /// A revision that was asked for; the newest if `None`.
    rev: Option<i64>,
    text: Option<Text>,
    problem: Option<SharedString>,
}

struct Press {
    at: Point<Pixels>,
    camera: Camera,
    moved: bool,
}

pub(super) struct GraphView {
    graph: Option<Arc<Graph>>,
    /// Kamio's name for the state that `graph` shows.
    version: String,
    loading: bool,
    /// The last read failed, so what is shown may be old.
    behind: bool,
    /// Why there is nothing to show.
    missing: Option<SharedString>,
    scene: Arc<Scene>,
    /// Raised by each new scene asked for, so an older one is not shown over it.
    scenes: u64,
    /// Where to look once that scene is there.
    then: Option<Aim>,
    aim: Aim,
    /// Where the canvas was last drawn.
    area: Rc<Cell<Bounds<Pixels>>>,
    filters: Filters,
    expanded: BTreeSet<String>,
    /// Only what is within this many links of a node.
    focus: Option<(String, usize)>,
    /// The node the keyboard is on.
    cursor: Option<String>,
    hover: Option<String>,
    press: Option<Press>,
    reading: Option<Reading>,
    /// Raised by each text asked for.
    reads: u64,
    scroll: ScrollHandle,
    pub find: Entity<InputState>,
    poll: Option<Task<()>>,
}

impl GraphView {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            graph: None,
            version: String::new(),
            loading: false,
            behind: false,
            missing: None,
            scene: Arc::default(),
            scenes: 0,
            then: None,
            aim: Aim::Fit,
            area: Rc::default(),
            filters: Filters::default(),
            expanded: BTreeSet::new(),
            focus: None,
            cursor: None,
            hover: None,
            press: None,
            reading: None,
            reads: 0,
            scroll: ScrollHandle::new(),
            find: input("Find a note (/)", "", window, cx),
            poll: None,
        }
    }

    /// Forgets another account's graph.
    pub fn clear(&mut self) {
        self.stop();
        self.graph = None;
        self.version.clear();
        (self.loading, self.behind, self.missing) = (false, false, None);
        self.scene = Arc::default();
        self.scenes += 1;
        (self.then, self.aim) = (None, Aim::Fit);
        self.filters = Filters::default();
        self.expanded.clear();
        (self.focus, self.cursor, self.hover) = (None, None, None);
        self.reading = None;
        self.reads += 1;
    }

    /// Shows the text that was asked for as `seq`, unless something else was since.
    fn take_text(&mut self, seq: u64, result: Result<Text, Error>) {
        let Some(reading) = self.reading.as_mut().filter(|_| self.reads == seq) else {
            return;
        };
        match result {
            Ok(text) => (reading.text, reading.problem) = (Some(text), None),
            Err(error) => reading.problem = Some(error.to_string().into()),
        }
    }

    /// Stops asking Kamio for anything.
    pub fn stop(&mut self) {
        self.poll = None;
        self.press = None;
    }

    fn camera(&self) -> Camera {
        self.aim.camera(&self.scene, self.area.get().size)
    }

    fn look(&mut self, aim: Aim) {
        self.aim = aim;
        self.then = None;
    }

    fn node(&self, id: &str) -> Option<&Node> {
        self.graph.as_ref()?.nodes.get(id)
    }

    /// The position in the canvas of one in the window.
    fn inside(&self, at: Point<Pixels>) -> (f32, f32) {
        let at = at - self.area.get().origin;
        (at.x.into(), at.y.into())
    }

    fn node_at(&self, at: Point<Pixels>) -> Option<String> {
        let (x, y) = self.inside(at);
        let camera = self.camera();
        self.scene
            .nodes
            .iter()
            .filter_map(|(node, spot)| {
                let (nx, ny) = camera.on_screen(*spot);
                let far = (nx - x).hypot(ny - y);
                let reach = (node.radius() * camera.node_scale() + 4.).max(14.);
                (far <= reach).then_some((far, node))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, node)| node.id.clone())
    }

    #[cfg(test)]
    pub fn shown(&self) -> (Option<String>, usize) {
        let reading = self.reading.as_ref().map(|r| r.id.clone());
        (reading, self.scene.nodes.len())
    }

    #[cfg(test)]
    pub fn polls(&self) -> bool {
        self.poll.is_some()
    }

    /// Where a node is on the canvas.
    #[cfg(test)]
    pub fn place(&self, id: &str) -> Point<Pixels> {
        let at = self.scene.index(id).expect("the node is on screen");
        let (x, y) = self.camera().on_screen(self.scene.nodes[at].1);
        point(px(x), px(y))
    }

    /// What the keys act on.
    fn pointed(&self) -> Option<&str> {
        self.cursor
            .as_deref()
            .or(self.reading.as_ref().map(|r| r.id.as_str()))
    }
}

/// The `neon://` address of a node.
fn graph_link(id: &str, rev: Option<i64>) -> String {
    let rev = rev.map_or_else(String::new, |rev| format!("&rev={rev}"));
    format!("neon://factory/graph?note={id}{rev}")
}

fn number(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

impl Factory {
    /// Shows the graph, and a file or synthesis in it if one is given.
    pub fn open_graph(
        &mut self,
        node: Option<(String, Option<i64>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.member() {
            self.wanted = Some(Wanted::Graph(node));
            return;
        }
        self.view = View::Graph;
        self.from_graph = false;
        self.picker = None;
        self.overriding = None;
        (self.problem, self.info) = (None, None);
        if let Some((id, rev)) = node {
            self.read_node(id, rev, true, window, cx);
        }
        self.load_graph(window, cx);
        self.focus_board(window, cx);
    }

    /// Reads the graph if it is on screen, and keeps reading it while it is.
    pub(super) fn load_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || !matches!(self.view, View::Graph) {
            return;
        }
        if self.live && self.graph.poll.is_none() {
            self.graph.poll = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(POLL).await;
                    let on = this.update_in(cx, |this, window, cx| {
                        let on = matches!(this.view, View::Graph);
                        if on {
                            this.load_graph(window, cx);
                        } else {
                            this.graph.poll = None;
                        }
                        on
                    });
                    if !on.unwrap_or(false) {
                        return;
                    }
                }
            }));
        }
        let (Some(client), false) = (self.client.clone(), self.graph.loading) else {
            return;
        };
        self.graph.loading = true;
        let generation = self.generation;
        let had = self.graph.version.clone();
        let job = cx.background_executor().spawn(async move {
            let corpus = client.factory_graph()?;
            let version = corpus.version.clone();
            let same = !version.is_empty() && version == had;
            Ok((!same).then(|| (version, Graph::new(corpus))))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<_, Error> = job.await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.graph.loading = false;
                this.graph_read(result, window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn graph_read(
        &mut self,
        result: Result<Option<(String, Graph)>, Error>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // This banner is ours to take away; the feed takes away its own.
        if std::mem::take(&mut self.graph.behind) && result.is_ok() {
            self.offline = None;
        }
        match result {
            Ok(None) => {}
            Ok(Some((version, graph))) => self.take_graph(version, graph, window, cx),
            Err(Error::SignedOut) => self.status = super::Status::SignedOut,
            Err(Error::NotFound(_)) => {
                self.graph.missing = Some("This Kamio server does not offer the graph.".into());
            }
            Err(error) if self.graph.graph.is_none() => {
                self.graph.missing = Some(error.to_string().into());
            }
            // What is shown stays; the next read may work.
            Err(error) => {
                self.graph.behind = true;
                self.offline = Some(error.to_string().into());
            }
        }
    }

    pub(super) fn take_graph(
        &mut self,
        version: String,
        graph: Graph,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let first = self.graph.graph.is_none();
        let had = |id: &str| self.graph.node(id).is_some();
        let gone = |id: &str| had(id) && !graph.nodes.contains_key(id);
        let closed = self.graph.reading.as_ref().is_some_and(|r| gone(&r.id));
        let unfocused = self.graph.focus.as_ref().is_some_and(|(id, _)| gone(id));
        self.graph.missing = None;
        self.graph.version = version;
        self.graph.graph = Some(Arc::new(graph));
        if closed {
            self.graph.reading = None;
        }
        if unfocused {
            self.graph.focus = None;
        }
        // A new revision may be there; a pinned one does not change.
        if self
            .graph
            .reading
            .as_ref()
            .is_some_and(|r| r.rev.is_none() || r.text.is_none())
        {
            self.read_text(window, cx);
        }
        let aim = (first && self.graph.then.is_none()).then_some(Aim::Fit);
        self.lay_out(aim, window, cx);
    }

    /// Works out what is on screen again, and looks at `then` once that is known.
    fn lay_out(&mut self, then: Option<Aim>, window: &mut Window, cx: &mut Context<Self>) {
        let view = &mut self.graph;
        if then.is_some() {
            view.then = then;
        }
        let Some(graph) = view.graph.clone() else {
            return;
        };
        view.scenes += 1;
        let seq = view.scenes;
        let ask = Ask {
            graph,
            expanded: view.expanded.clone(),
            filters: view.filters.clone(),
            open: view.reading.as_ref().map(|r| r.id.clone()),
            focus: view.focus.clone(),
            places: view.scene.places.clone(),
        };
        let job = cx
            .background_executor()
            .spawn(async move { Scene::new(ask) });
        cx.spawn_in(window, async move |this, cx| {
            let scene = job.await;
            this.update(cx, |this, cx| {
                let view = &mut this.graph;
                if view.scenes != seq {
                    return;
                }
                view.expanded.clone_from(&scene.expanded);
                view.scene = Arc::new(scene);
                view.hover = None;
                if view
                    .cursor
                    .as_ref()
                    .is_some_and(|id| view.scene.index(id).is_none())
                {
                    view.cursor = None;
                }
                if let Some(aim) = view.then.take() {
                    view.aim = aim;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens a node beside the graph; `jump` puts it in the middle.
    fn read_node(
        &mut self,
        id: String,
        rev: Option<i64>,
        jump: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = &mut self.graph;
        let camera = view.camera();
        let shown = view.scene.index(&id).is_some();
        if !shown {
            // It lies outside the focus, or in a synthesis that opens for it.
            view.focus = None;
        }
        let aim = if jump || !shown {
            Aim::Node(id.clone(), camera.zoom.max(0.9))
        } else {
            Aim::At(camera, Some(id.clone()))
        };
        if shown {
            view.look(aim.clone());
        }
        view.cursor = Some(id.clone());
        let same = view
            .reading
            .as_ref()
            .is_some_and(|r| r.id == id && r.rev == rev);
        if !same {
            view.reading = Some(Reading {
                id,
                rev,
                text: None,
                problem: None,
            });
            view.scroll.set_offset(point(px(0.), px(0.)));
        }
        self.read_text(window, cx);
        self.lay_out(Some(aim), window, cx);
        cx.notify();
    }

    /// Asks for the text of the node being read.
    pub(super) fn read_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = &mut self.graph;
        // A reply still on its way is for what was read before.
        view.reads += 1;
        let (Some(client), Some(reading), Some(graph)) =
            (self.client.clone(), &mut view.reading, &view.graph)
        else {
            return;
        };
        let node = graph.nodes.get(&reading.id);
        if node.is_some_and(|n| n.kind == Kind::Missing) {
            return;
        }
        let study = match reading.id.strip_prefix("study:") {
            Some(study) => {
                let Some(rev) = reading.rev.or(node.map(|n| n.head)) else {
                    reading.problem = Some("That study has no accepted synthesis.".into());
                    return;
                };
                Some((study.to_owned(), rev))
            }
            None => None,
        };
        let (seq, generation) = (view.reads, self.generation);
        let (id, rev) = (reading.id.clone(), reading.rev);
        let job = cx.background_executor().spawn(async move {
            Ok::<_, Error>(match study {
                Some((study, rev)) => {
                    Text::Synthesis(Box::new(client.factory_synthesis(&study, rev)?))
                }
                None => Text::File(Box::new(client.factory_file(&id, rev)?)),
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.graph.take_text(seq, result);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn close_node(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.graph.reading.take().is_some() {
            // A node that the filters hide was shown only to be read.
            self.lay_out(None, window, cx);
            cx.notify();
        }
    }

    fn focus_node(
        &mut self,
        focus: Option<(String, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.graph.focus = focus;
        self.lay_out(Some(Aim::Fit), window, cx);
        cx.notify();
    }

    /// Shows only what is near a node, or everything again if that is so already.
    fn toggle_focus(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (on, depth) = match &self.graph.focus {
            Some((at, depth)) => (at == id, *depth),
            None => (false, 1),
        };
        self.focus_node((!on).then(|| (id.to_owned(), depth)), window, cx);
    }

    /// Shows the files of a synthesis, or folds them into it.
    fn toggle_fold(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .graph
            .node(id)
            .is_some_and(|n| n.kind == Kind::Synthesis)
        {
            return;
        }
        if !self.graph.expanded.remove(id) {
            self.graph.expanded.insert(id.to_owned());
        } else if let Some(reading) = &self.graph.reading
            && reading.id != id
        {
            // Reading one of the files would open it again.
            self.graph.reading = None;
        }
        self.graph.cursor = Some(id.to_owned());
        let camera = self.graph.camera();
        self.lay_out(Some(Aim::At(camera, Some(id.to_owned()))), window, cx);
        cx.notify();
    }

    fn toggle_filter(&mut self, filter: Filter, window: &mut Window, cx: &mut Context<Self>) {
        let hidden = &mut self.graph.filters.hidden;
        // A missing name is there only through its links, which go with it.
        if !hidden.remove(&filter) {
            hidden.insert(filter);
        }
        self.lay_out(None, window, cx);
        cx.notify();
    }

    /// Goes to the first name that matches what is typed.
    pub(super) fn find_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.graph.find.read(cx).value();
        let found = self
            .graph
            .graph
            .as_ref()
            .and_then(|g| g.find(&query).first().map(|n| n.id.clone()));
        if let Some(id) = found {
            self.go_to(id, window, cx);
        }
    }

    fn go_to(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_find(window, cx);
        self.read_node(id, None, true, window, cx);
    }

    pub(super) fn leave_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.graph
            .find
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.focus_board(window, cx);
    }

    /// Escape on the graph: closes the note, then the focus. `false` if neither is there.
    pub(super) fn graph_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.graph.reading.is_some() {
            self.close_node(window, cx);
        } else if self.graph.focus.is_some() {
            self.focus_node(None, window, cx);
        } else {
            return false;
        }
        true
    }

    fn walk_graph(&mut self, x: f32, y: f32, window: &mut Window, cx: &mut Context<Self>) {
        let view = &mut self.graph;
        let from = view.pointed().and_then(|id| view.scene.index(id));
        let next = match from {
            Some(from) => view.scene.towards(from, x, y),
            None => (0..view.scene.nodes.len()).max_by_key(|&i| view.scene.nodes[i].0.degree),
        };
        let Some(next) = next else {
            return;
        };
        let id = view.scene.nodes[next].0.id.clone();
        view.hover = None;
        view.cursor = Some(id.clone());
        let camera = view.camera();
        view.look(Aim::At(camera, Some(id.clone())));
        // With a note open, the arrows read through the graph.
        if view.reading.is_some() {
            self.read_node(id, None, false, window, cx);
        }
        cx.notify();
    }

    fn pan(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        let mut camera = self.graph.camera();
        (camera.x, camera.y) = (camera.x + x, camera.y + y);
        self.graph.look(Aim::At(camera, None));
        cx.notify();
    }

    /// Zooms about a place in the canvas, or its middle.
    fn zoom(&mut self, factor: f32, about: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let size = self.graph.area.get().size;
        let middle = (f32::from(size.width) / 2., f32::from(size.height) / 2.);
        let camera = self.graph.camera().zoomed(factor, about.unwrap_or(middle));
        self.graph.look(Aim::At(camera, None));
        cx.notify();
    }

    fn fit_graph(&mut self, cx: &mut Context<Self>) {
        self.graph.look(Aim::Fit);
        cx.notify();
    }

    pub(super) fn graph_key(
        &mut self,
        key: &str,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let way = match key {
            "left" | "h" => Some((-1., 0.)),
            "right" | "l" => Some((1., 0.)),
            "up" | "k" => Some((0., -1.)),
            "down" | "j" => Some((0., 1.)),
            _ => None,
        };
        if let Some((x, y)) = way {
            if shift {
                self.pan(-x * STEP, -y * STEP, cx);
            } else {
                self.walk_graph(x, y, window, cx);
            }
            return true;
        }
        match key {
            "+" | "=" => self.zoom(1.3, None, cx),
            "-" | "_" => self.zoom(1. / 1.3, None, cx),
            _ if shift => return false,
            "0" => self.fit_graph(cx),
            "g" => self.show_board(window, cx),
            "/" => {
                let find = self.graph.find.clone();
                find.update(cx, |input, cx| input.focus(window, cx));
            }
            "1" | "2" | "3" => {
                if let Some((id, _)) = self.graph.focus.clone() {
                    let depth = usize::from(key.as_bytes()[0] - b'0');
                    self.focus_node(Some((id, depth)), window, cx);
                }
            }
            "s" => self.save_node(cx),
            "enter" | "f" | "e" | "y" => {
                let Some(id) = self.graph.pointed().map(str::to_owned) else {
                    return true;
                };
                match key {
                    "enter" => self.read_node(id, None, false, window, cx),
                    "f" => self.toggle_focus(&id, window, cx),
                    "e" => self.toggle_fold(&id, window, cx),
                    _ => self.copy_node(&id, cx),
                }
            }
            _ => return false,
        }
        true
    }

    fn copy_node(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.graph.node(id).is_some_and(|n| n.kind == Kind::Missing) {
            return;
        }
        let rev = self
            .graph
            .reading
            .as_ref()
            .filter(|r| r.id == id)
            .and_then(|r| r.rev);
        cx.write_to_clipboard(ClipboardItem::new_string(graph_link(id, rev)));
        self.info = Some("Copied its link.".into());
        cx.notify();
    }

    /// Saves what is being read as a note in the vault.
    fn save_node(&mut self, cx: &mut Context<Self>) {
        let Some(reading) = &self.graph.reading else {
            return;
        };
        let (title, body) = match &reading.text {
            Some(Text::File(found)) => {
                card::file_note(found, &found.file.name, &graph_link(&reading.id, None))
            }
            Some(Text::Synthesis(found)) => {
                let title = self
                    .graph
                    .node(&reading.id)
                    .map_or_else(|| "Synthesis".to_owned(), |n| n.name.clone());
                let body = synthesis_note(found, &title, &graph_link(&reading.id, None));
                (title, body)
            }
            None => return,
        };
        self.save_to_inbox(title, body, cx);
    }

    fn graph_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_board(window, cx);
        self.graph.press = Some(Press {
            at: event.position,
            camera: self.graph.camera(),
            moved: false,
        });
    }

    fn graph_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let view = &mut self.graph;
        if event.pressed_button != Some(MouseButton::Left) {
            view.press = None;
        }
        if let Some(press) = &mut view.press {
            let by = event.position - press.at;
            let (x, y) = (f32::from(by.x), f32::from(by.y));
            press.moved |= x.hypot(y) > SLOP;
            if press.moved {
                let camera = Camera {
                    x: press.camera.x + x,
                    y: press.camera.y + y,
                    ..press.camera
                };
                view.hover = None;
                view.look(Aim::At(camera, None));
                cx.notify();
            }
            return;
        }
        let hover = view.node_at(event.position);
        if hover != view.hover {
            view.hover = hover;
            cx.notify();
        }
    }

    fn graph_release(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = self.graph.press.take() else {
            return;
        };
        if press.moved {
            return;
        }
        match self.graph.node_at(event.position) {
            Some(id) if event.click_count == 2 => self.toggle_focus(&id, window, cx),
            Some(id) => self.read_node(id, None, false, window, cx),
            None => {
                self.graph.cursor = None;
                self.close_node(window, cx);
                cx.notify();
            }
        }
    }

    fn graph_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let about = Some(self.graph.inside(event.position));
        let keys = event.modifiers;
        match event.delta {
            // A wheel zooms, fingers on a trackpad move the picture.
            ScrollDelta::Lines(by) => self.zoom(1.15f32.powf(by.y.clamp(-5., 5.)), about, cx),
            ScrollDelta::Pixels(by) if keys.control || keys.platform => {
                self.zoom((f32::from(by.y) / 200.).clamp(-1., 1.).exp(), about, cx);
            }
            ScrollDelta::Pixels(by) => self.pan(by.x.into(), by.y.into(), cx),
        }
    }

    /// Follows a link in a report. Only what is known to be safe leaves the page.
    pub(super) fn follow(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, rev)) = model::file_link(url) {
            if let View::Card(view) = &self.view
                && let Some(detail) = &view.detail
                && detail.notes.iter().any(|n| n.id == id)
            {
                return self.open_file(id, rev, window, cx);
            }
            if matches!(self.view, View::Graph) {
                return self.read_node(id, rev, false, window, cx);
            }
            return self.open_graph(Some((id, rev)), window, cx);
        }
        let safe = ["https://", "http://", "mailto:", "neon://"];
        if safe.iter().any(|scheme| {
            url.get(..scheme.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
        }) {
            cx.open_url(url);
        }
    }

    pub(super) fn graph_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.graph;
        let stage = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden();
        let note = |text: SharedString, cx: &App| {
            div()
                .id("graph-note")
                .test_support()
                .absolute()
                .top(relative(0.45))
                .w_full()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let stage = match &view.graph {
            None => stage.child(note(
                view.missing
                    .clone()
                    .unwrap_or_else(|| "Loading the graph…".into()),
                cx,
            )),
            Some(graph) => {
                let index = |id: Option<&str>| id.and_then(|id| view.scene.index(id));
                let hover = index(view.hover.as_deref());
                let picture = Picture {
                    scene: view.scene.clone(),
                    aim: view.aim.clone(),
                    lit: hover.or(index(view.cursor.as_deref())),
                    open: index(view.reading.as_ref().map(|r| r.id.as_str())),
                    ring: hover.is_none(),
                };
                let area = view.area.clone();
                let text = if graph.nodes.is_empty() {
                    Some("No reports or notes yet.")
                } else if view.scene.nodes.is_empty() && view.scene.places.is_empty() {
                    Some("Laying out the graph…")
                } else if view.scene.nodes.is_empty() {
                    Some("Nothing matches these filters.")
                } else {
                    None
                };
                let dragging = view.press.as_ref().is_some_and(|p| p.moved);
                stage
                    .child(
                        div()
                            .id("graph-canvas")
                            .test_support()
                            .aria_label(self.describe_scene())
                            .size_full()
                            .map(|canvas| match (dragging, hover) {
                                (true, _) => canvas.cursor_grabbing(),
                                (_, Some(_)) => canvas.cursor_pointer(),
                                _ => canvas.cursor_grab(),
                            })
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::graph_press))
                            .on_mouse_move(cx.listener(Self::graph_move))
                            .on_mouse_up(MouseButton::Left, cx.listener(Self::graph_release))
                            .on_mouse_up_out(
                                MouseButton::Left,
                                cx.listener(|this, _, _, _| this.graph.press = None),
                            )
                            .on_hover(cx.listener(|this, on: &bool, _, cx| {
                                if !on && this.graph.hover.take().is_some() {
                                    cx.notify();
                                }
                            }))
                            .on_scroll(cx.listener(Self::graph_scroll))
                            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| {
                                let about = Some(this.graph.inside(event.position));
                                this.zoom((1. + event.delta).max(0.1), about, cx);
                            }))
                            .child(picture.element(move |bounds| area.set(bounds))),
                    )
                    .children(text.map(|text| note(text.into(), cx)))
                    .children(self.focus_bar(cx))
                    .child(Self::zoom_buttons(cx))
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.graph_head(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(stage)
                    .children(view.reading.as_ref().map(|r| self.reading_panel(r, cx))),
            )
            .into_any_element()
    }

    /// The picture in words, for a screen reader.
    fn describe_scene(&self) -> String {
        let view = &self.graph;
        let mut text = format!(
            "Graph of {} and {}",
            number(view.scene.nodes.len(), "file", "files"),
            number(view.scene.lines.len(), "link", "links"),
        );
        if let Some(node) = view.pointed().and_then(|id| view.scene.graph.nodes.get(id)) {
            text.push_str(&format!(
                "; on {}, {}, {}",
                node.name,
                kind_word(node),
                number(node.degree, "link", "links")
            ));
        }
        text
    }

    fn focus_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, depth) = self.graph.focus.clone()?;
        let theme = cx.theme();
        let name = self.graph.node(&id)?.short();
        let mut bar = div()
            .absolute()
            .top_2()
            .left_2()
            .occlude()
            .flex()
            .items_center()
            .gap_1()
            .pl_3()
            .pr_1()
            .py_1()
            .rounded_full()
            .border_1()
            .border_color(theme.primary)
            .bg(theme.popover)
            .child(div().text_color(theme.link).mr_1().child(name));
        for n in 1..=3 {
            let id = id.clone();
            bar = bar.child(
                Button::new(format!("graph-depth:{n}"))
                    .xsmall()
                    .ghost()
                    .selected(n == depth)
                    .label(number(n, "link", "links"))
                    .tooltip(format!("Within {} ({n})", number(n, "link", "links")))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus_node(Some((id.clone(), n)), window, cx)
                    })),
            );
        }
        let all = Button::new("graph-all")
            .xsmall()
            .outline()
            .label("Show all")
            .on_click(cx.listener(|this, _, window, cx| this.focus_node(None, window, cx)));
        Some(bar.child(all).into_any_element())
    }

    fn zoom_buttons(cx: &mut Context<Self>) -> AnyElement {
        let button = |id: &'static str, icon, label: &'static str| {
            Button::new(id)
                .small()
                .outline()
                .icon(icon)
                .tooltip(label)
                .accessibility_label(label)
        };
        div()
            .absolute()
            .bottom_2()
            .right_2()
            .occlude()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                button("graph-in", IconName::ZoomIn, "Zoom in (+)")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(1.3, None, cx))),
            )
            .child(
                button("graph-out", IconName::ZoomOut, "Zoom out (-)")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom(1. / 1.3, None, cx))),
            )
            .child(
                button("graph-fit", IconName::Maximize, "Fit (0)")
                    .on_click(cx.listener(|this, _, _, cx| this.fit_graph(cx))),
            )
            .into_any_element()
    }

    fn graph_head(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.graph;
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let mut filters = div().flex().flex_wrap().items_center().gap_1();
        let mut counts = Vec::new();
        if let Some(graph) = &view.graph {
            let stale = graph
                .edges
                .iter()
                .filter(|e| e.state > State::Current)
                .count();
            counts = vec![
                number(graph.count(Kind::Report), "report", "reports"),
                number(graph.count(Kind::Note), "note", "notes"),
                number(graph.edges.len(), "link", "links"),
            ];
            for (filter, label) in FILTERS {
                let any = match filter {
                    Filter::Kind(kind) => graph.count(kind) > 0,
                    Filter::Withdrawn => graph.nodes.values().any(|n| n.withdrawn),
                    Filter::Rel(rel) => graph.edges.iter().any(|e| e.rel == rel),
                };
                // Nothing to switch off.
                if !any {
                    continue;
                }
                let on = !view.filters.hidden.contains(&filter);
                filters = filters.child(
                    Button::new(format!("graph-filter:{label}"))
                        .xsmall()
                        .ghost()
                        .toggled(on)
                        .selected(on)
                        .when(!on, |button| button.opacity(0.5))
                        .child(swatch(filter))
                        .child(label)
                        .tooltip(if on { "Hide these" } else { "Show these" })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_filter(filter, window, cx)
                        })),
                );
            }
            let only = view.filters.stale;
            if stale > 0 || only || graph.nodes.values().any(|n| n.withdrawn) {
                filters = filters.child(
                    Button::new("graph-stale")
                        .xsmall()
                        .outline()
                        .toggled(only)
                        .selected(only)
                        .icon(IconName::TriangleAlert)
                        .label(format!("To check only ({stale})"))
                        .tooltip("Only links and files that may no longer hold")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.graph.filters.stale ^= true;
                            this.lay_out(Some(Aim::Fit), window, cx);
                            cx.notify();
                        })),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(brand::heading(brand::FACTORY, "Factory", cx))
                    .child(self.switch(cx))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(muted)
                            .child(counts.join(" · ")),
                    )
                    .child(self.graph_find(cx))
                    .child(
                        Button::new("factory-refresh")
                            .small()
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .tooltip("Refresh (R)")
                            .accessibility_label("Refresh")
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    ),
            )
            .child(filters)
            .into_any_element()
    }

    /// The buttons that go between the board and the graph.
    pub(super) fn switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let graph = matches!(self.view, View::Graph);
        let button = |id: &'static str, icon, label: &'static str, on| {
            Button::new(id)
                .small()
                .ghost()
                .icon(icon)
                .label(label)
                .toggled(on)
                .selected(on)
        };
        div()
            .flex()
            .flex_none()
            .child(
                button("factory-board", IconName::Columns3, "Board", !graph)
                    .on_click(cx.listener(|this, _, window, cx| this.show_board(window, cx))),
            )
            .child(
                button("factory-graph", IconName::Network, "Graph", graph)
                    .tooltip("Reports and notes, and what they cite (G)")
                    .on_click(cx.listener(|this, _, window, cx| this.open_graph(None, window, cx))),
            )
            .into_any_element()
    }

    fn graph_find(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.graph.find.read(cx).value();
        let mut list = None;
        if let Some(graph) = &self.graph.graph
            && !query.trim().is_empty()
        {
            let theme = cx.theme();
            let mut rows = div()
                .absolute()
                .top(px(32.))
                .right_0()
                .w(px(300.))
                .occlude()
                .flex()
                .flex_col()
                .p_1()
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover);
            let found = graph.find(&query);
            for node in found.iter().take(FOUND) {
                let id = node.id.clone();
                rows = rows.child(
                    Button::new(format!("graph-found:{id}"))
                        .small()
                        .ghost()
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(swatch(shown_as(node)))
                                .child(node.short()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.go_to(id.clone(), window, cx)
                        })),
                );
            }
            let more = found.len().saturating_sub(FOUND);
            if more > 0 || found.is_empty() {
                let text = if more > 0 {
                    format!("{more} more")
                } else {
                    "No such name.".into()
                };
                rows = rows.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text),
                );
            }
            list = Some(deferred(rows).with_priority(1));
        }
        div()
            .relative()
            .w(px(190.))
            .child(Input::new(&self.graph.find).small())
            .children(list)
            .into_any_element()
    }

    fn reading_panel(&self, reading: &Reading, cx: &mut Context<Self>) -> AnyElement {
        let view = &self.graph;
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let node = view.node(&reading.id);
        let file = match &reading.text {
            Some(Text::File(file)) => Some(file),
            _ => None,
        };
        let name = node
            .map(|n| n.name.clone())
            .or(file.map(|f| f.file.name.clone()))
            .unwrap_or_else(|| "Loading…".into());
        let head = div()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .id("graph-title")
                    .test_support()
                    .aria_label(name.clone())
                    .flex_1()
                    .min_w_0()
                    .font_family(brand::SERIF)
                    .text_xl()
                    .child(name),
            )
            .child(
                Button::new("graph-close")
                    .small()
                    .ghost()
                    .icon(IconName::X)
                    .tooltip("Close (Esc)")
                    .accessibility_label("Close")
                    .on_click(cx.listener(|this, _, window, cx| this.close_node(window, cx))),
            );
        let mut panel = div()
            .id("graph-panel")
            .test_support()
            .flex_none()
            .w(px(400.))
            .max_w(relative(0.5))
            .h_full()
            .track_scroll(&view.scroll)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .border_l_1()
            .border_color(border)
            .child(head);
        if let Some(node) = node {
            let kind = match &reading.text {
                Some(Text::Synthesis(found)) if found.rev != node.head => {
                    format!("synthesis, version {} of {}", found.rev, node.head)
                }
                _ => kind_word(node),
            };
            let mut badges = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(swatch(shown_as(node)))
                .child(div().text_xs().text_color(muted).child(kind));
            if node.withdrawn {
                badges = badges.child(state_badge("withdrawn", cx));
            }
            if node.state > State::Current {
                badges = badges.child(state_badge(node.state.word(), cx));
            }
            panel = panel.child(badges);
        }
        panel = panel.child(self.panel_tools(reading, node, cx));
        if let Some(problem) = &reading.problem {
            panel = panel.child(div().text_color(Tone::Bad.color(cx)).child(problem.clone()));
        }
        panel = match &reading.text {
            Some(Text::File(file)) => panel.children(self.file_text(file, cx)),
            Some(Text::Synthesis(found)) => {
                panel.children(self.synthesis_text(&reading.id, found, cx))
            }
            None if node.is_some_and(|n| n.kind == Kind::Missing) => {
                let text = if node.is_some_and(|n| n.ambiguous) {
                    "More than one file goes by this name, so the link leads nowhere."
                } else {
                    "No file goes by this name yet."
                };
                panel.child(div().text_color(muted).child(text))
            }
            None if reading.problem.is_none() => {
                panel.child(div().text_color(muted).child("Loading…"))
            }
            None => panel,
        };
        if let Some(graph) = &view.graph {
            let to: Vec<&Edge> = graph.links_to(&reading.id).collect();
            let from: Vec<&Edge> = graph.links_from(&reading.id).collect();
            panel = panel
                .children(self.link_list("Linked from", &to, true, cx))
                .children(self.link_list("Links to", &from, false, cx));
        }
        let source = node
            .and_then(|n| n.card.clone())
            .or(file.and_then(|f| f.file.card.clone()));
        if let Some(id) = source {
            let title = self
                .card(&id)
                .map_or_else(|| "Open its card".to_owned(), |c| c.title.clone());
            panel = panel.child(small_heading("Source card", cx)).child(
                div().flex().child(
                    Button::new("graph-card")
                        .small()
                        .outline()
                        .icon(IconName::FileText)
                        .label(title)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_card(&id, window, cx);
                            this.from_graph = matches!(this.view, View::Card(_));
                        })),
                ),
            );
        }
        panel.into_any_element()
    }

    fn panel_tools(
        &self,
        reading: &Reading,
        node: Option<&Node>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut tools = div().flex().flex_wrap().gap_1();
        if let Some(node) = node {
            if !node.files.is_empty() {
                let folded = !self.graph.expanded.contains(&node.id);
                let (icon, label) = if folded {
                    let files = number(node.files.len(), "file", "files");
                    (IconName::UnfoldVertical, format!("Show {files}"))
                } else {
                    (IconName::FoldVertical, "Fold files".to_owned())
                };
                let id = node.id.clone();
                tools = tools.child(
                    Button::new("graph-fold")
                        .small()
                        .outline()
                        .icon(icon)
                        .label(label)
                        .tooltip("Show or fold what it sums up (E)")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_fold(&id, window, cx)
                        })),
                );
            }
            let on = matches!(&self.graph.focus, Some((at, _)) if *at == node.id);
            let id = node.id.clone();
            tools = tools.child(
                Button::new("graph-focus")
                    .small()
                    .outline()
                    .icon(IconName::Network)
                    .label(if on { "Show all" } else { "Focus" })
                    .tooltip("Only what is near it (F, or double-click)")
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.toggle_focus(&id, window, cx)),
                    ),
            );
            if node.kind == Kind::Missing {
                return tools.into_any_element();
            }
        }
        let web = match reading.id.strip_prefix("study:") {
            Some(study) => format!("/factory?view=studies&study={study}"),
            None => {
                let rev = reading
                    .rev
                    .map_or_else(String::new, |rev| format!("&rev={rev}"));
                format!("/factory?view=graph&note={}{rev}", reading.id)
            }
        };
        let id = reading.id.clone();
        tools
            .when(reading.text.is_some(), |tools| {
                tools.child(
                    Button::new("graph-save")
                        .small()
                        .ghost()
                        .icon(IconName::Inbox)
                        .label("Save to Inbox")
                        .tooltip("Save it as a note (S)")
                        .on_click(cx.listener(|this, _, _, cx| this.save_node(cx))),
                )
            })
            .child(
                Button::new("graph-link")
                    .small()
                    .ghost()
                    .icon(IconName::Link)
                    .label("Copy link")
                    .tooltip("Copy its neon:// link for a note (Y)")
                    .on_click(cx.listener(move |this, _, _, cx| this.copy_node(&id, cx))),
            )
            .child(
                Button::new("graph-web")
                    .small()
                    .ghost()
                    .icon(IconName::ExternalLink)
                    .label("Open on Kamio")
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(Action::OpenKamio(web.clone()))),
                    ),
            )
            .into_any_element()
    }

    fn file_text(&self, found: &FileDetail, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut parts = Vec::new();
        let id = &found.file.id;
        if found.revisions.len() > 1 {
            let mut row = div().flex().flex_wrap().items_center().gap_1();
            for revision in &found.revisions {
                let (id, rev) = (id.clone(), revision.rev);
                // The newest is not pinned, so that a newer one takes its place.
                let pin = (rev != found.file.head).then_some(rev);
                row = row.child(
                    Button::new(format!("graph-rev:{rev}"))
                        .xsmall()
                        .ghost()
                        .selected(rev == found.rev)
                        .label(format!("v{rev}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.read_node(id.clone(), pin, false, window, cx)
                        })),
                );
            }
            parts.push(row.into_any_element());
        }
        if let Some(why) = &found.not_shown {
            parts.push(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(why.clone())
                    .into_any_element(),
            );
        }
        let pinned = |id: &str| {
            found
                .refs_out
                .iter()
                .find(|r| r.dst == id)
                .map(|r| r.confirmed_rev.unwrap_or(r.dst_rev))
        };
        let text = model::with_file_links(card::without_front_matter(&found.content), |name| {
            let node = self.graph.graph.as_ref()?.named(name)?;
            Some((node.id.clone(), pinned(&node.id)))
        });
        parts.push(card::markdown(
            SharedString::from(format!("graph-text:{id}:{}", found.rev)),
            &text,
            cx,
        ));
        let mut open = found
            .refs_out
            .iter()
            .enumerate()
            .filter(|(_, r)| r.status != "current")
            .peekable();
        if open.peek().is_some() && found.rev == found.file.head {
            parts.push(small_heading("Does it still hold?", cx));
            for (at, reference) in open {
                let name = self.graph.node(&reference.dst).map(|n| n.name.as_str());
                parts.push(self.reference(at, reference, &reference.dst, name, cx));
            }
        }
        parts
    }

    fn synthesis_text(
        &self,
        id: &str,
        found: &Synthesis,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let muted = cx.theme().muted_foreground;
        let mut parts = Vec::new();
        if let Some(decision) = &found.decision {
            let what = if decision.accepted {
                "Accepted"
            } else {
                "Sent back"
            };
            let why = decision
                .reason
                .as_ref()
                .map_or_else(String::new, |why| format!(": {why}"));
            parts.push(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!(
                        "{what} by {} {}{why}",
                        decision.by,
                        ago(decision.at)
                    ))
                    .into_any_element(),
            );
        }
        let text = model::with_file_links(&found.body, |name| {
            let node = self.graph.graph.as_ref()?.named(name)?;
            Some((node.id.clone(), None))
        });
        parts.push(card::markdown(
            SharedString::from(format!("graph-text:{id}:{}", found.rev)),
            &text,
            cx,
        ));
        if !found.conclusions.is_empty() {
            parts.push(small_heading("Conclusions", cx));
        }
        for (at, conclusion) in found.conclusions.iter().enumerate() {
            let mut item = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(conclusion.text.clone())
                .child(div().flex().child(state_badge(&conclusion.status, cx)));
            for (list, word, evidence) in [
                (0, "Rests on", &conclusion.evidence),
                (1, "Challenged by", &conclusion.challenges),
            ] {
                if !evidence.is_empty() {
                    item = item.child(div().text_xs().text_color(muted).child(word));
                    for (i, file) in evidence.iter().enumerate() {
                        let id = format!("graph-evidence:{at}:{list}:{i}");
                        item = item.child(Self::evidence(id, file, cx));
                    }
                }
            }
            parts.push(item.into_any_element());
        }
        if !found.covers.is_empty() {
            parts.push(small_heading("Also sums up", cx));
            for (i, file) in found.covers.iter().enumerate() {
                parts.push(Self::evidence(format!("graph-covers:{i}"), file, cx));
            }
        }
        parts
    }

    fn evidence(key: String, file: &Evidence, cx: &mut Context<Self>) -> AnyElement {
        let (id, rev) = (file.file.clone(), file.rev);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(
                Button::new(key)
                    .xsmall()
                    .ghost()
                    .icon(IconName::FileText)
                    .label(format!("{} v{rev}", file.name))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.read_node(id.clone(), Some(rev), false, window, cx)
                    })),
            )
            .when(file.withdrawn, |row| {
                row.child(state_badge("withdrawn", cx))
            })
            .when(file.changed && !file.withdrawn, |row| {
                row.child(brand::badge(
                    Tone::Warn,
                    IconName::RefreshCw,
                    format!("now v{}", file.head),
                    cx,
                ))
            })
            .into_any_element()
    }

    fn link_list(
        &self,
        title: &'static str,
        edges: &[&Edge],
        incoming: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if edges.is_empty() {
            return Vec::new();
        }
        let mut parts = vec![small_heading(title, cx)];
        for (at, edge) in edges.iter().enumerate() {
            let id = if incoming { &edge.src } else { &edge.dst }.clone();
            let Some(node) = self.graph.node(&id) else {
                continue;
            };
            let mut row = div().flex().flex_wrap().items_center().gap_1().child(
                Button::new(format!("graph-link:{incoming}:{at}"))
                    .xsmall()
                    .ghost()
                    .child(swatch(Filter::Rel(edge.rel)))
                    .child(node.short())
                    .tooltip(edge.rel.label())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.read_node(id.clone(), None, false, window, cx)
                    })),
            );
            if edge.state > State::Current {
                row = row.child(state_badge(edge.state.word(), cx));
            }
            if node.withdrawn {
                row = row.child(state_badge("withdrawn", cx));
            }
            parts.push(row.into_any_element());
        }
        parts
    }
}

/// A synthesis as a note's text.
fn synthesis_note(found: &Synthesis, name: &str, link: &str) -> String {
    let mut body = found.body.trim().to_owned();
    if !found.conclusions.is_empty() {
        body.push_str("\n\n## Conclusions\n\n");
        for conclusion in &found.conclusions {
            body.push_str(&format!("- {}", conclusion.text.trim()));
            let names: Vec<String> = conclusion
                .evidence
                .iter()
                .map(|e| format!("{} v{}", e.name, e.rev))
                .collect();
            if !names.is_empty() {
                body.push_str(&format!(" ({})", names.join(", ")));
            }
            body.push('\n');
        }
    }
    let name = name.replace(['[', ']'], "");
    body.push_str(&format!(
        "\n\n---\n\nFrom [{name}]({link}), version {}.\n",
        found.rev
    ));
    body
}

fn shown_as(node: &Node) -> Filter {
    if node.withdrawn {
        Filter::Withdrawn
    } else {
        Filter::Kind(node.kind)
    }
}

fn kind_word(node: &Node) -> String {
    match node.kind {
        Kind::Note => "note".into(),
        Kind::Report => "report".into(),
        Kind::Synthesis => format!("synthesis, version {}", node.head),
        Kind::Missing if node.ambiguous => "ambiguous name".into(),
        Kind::Missing => "missing".into(),
    }
}

fn small_heading(title: &'static str, cx: &App) -> AnyElement {
    div()
        .pt_1()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().foreground)
        .child(title)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::size;

    fn scene() -> Scene {
        Scene::new(Ask {
            graph: Arc::new(Graph::new(model::sample())),
            expanded: BTreeSet::new(),
            filters: Filters::default(),
            open: None,
            focus: None,
            places: model::Places::new(),
        })
    }

    #[test]
    fn everything_fits_and_a_node_out_of_sight_is_brought_in() {
        let (scene, size) = (scene(), size(px(600.), px(400.)));
        let inside = |camera: Camera, spot| {
            let (x, y) = camera.on_screen(spot);
            (0. ..=600.).contains(&x) && (0. ..=400.).contains(&y)
        };
        let fit = Aim::Fit.camera(&scene, size);
        assert!(scene.nodes.iter().all(|(_, spot)| inside(fit, *spot)));

        let away = Camera { x: 9000., ..fit };
        let (node, spot) = &scene.nodes[0];
        assert_eq!(Aim::At(away, None).camera(&scene, size), away);
        let seen = Aim::At(away, Some(node.id.clone())).camera(&scene, size);
        assert!(inside(seen, *spot));
        // One in sight already does not move the picture.
        let still = Aim::At(fit, Some(node.id.clone()));
        assert_eq!(still.camera(&scene, size), fit);
    }

    #[test]
    fn zooming_keeps_the_place_under_the_pointer() {
        let camera = Camera {
            x: 10.,
            y: 20.,
            zoom: 1.,
        };
        let under = |c: Camera| ((100. - c.x) / c.zoom, (50. - c.y) / c.zoom);
        let closer = camera.zoomed(2., (100., 50.));
        assert_eq!(under(closer), under(camera));
        assert_eq!(camera.zoomed(1e6, (0., 0.)).zoom, ZOOM.1);
    }

    #[gpui_kit::test]
    fn a_late_text_is_not_shown_for_another_node(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let vault = neon_vault::Vault::open(dir.path()).unwrap();
        let window = cx.add_window(|window, cx| Factory::new(vault, None, window, cx));
        window
            .update(cx, |page, window, cx| {
                let graph = Graph::new(model::sample());
                page.take_graph("1".into(), graph, window, cx);
                let text = || Ok(Text::File(Box::default()));
                let shown = |page: &Factory| page.graph.reading.as_ref().unwrap().text.is_some();
                page.read_node("d".into(), None, false, window, cx);
                let late = page.graph.reads;
                page.read_node("unresolved:nowhere".into(), None, false, window, cx);
                page.graph.take_text(late, text());
                assert!(!shown(page));
                page.graph.take_text(page.graph.reads, text());
                assert!(shown(page));
            })
            .unwrap();
    }

    #[test]
    fn a_saved_synthesis_keeps_its_conclusions_and_source() {
        let found: Synthesis = serde_json::from_value(serde_json::json!({
            "rev": 2,
            "body": "It holds.\n",
            "conclusions": [{"text": "Yes", "status": "current",
                "evidence": [{"file": "a", "rev": 3, "name": "Alpha"}]}],
        }))
        .unwrap();
        assert_eq!(
            synthesis_note(&found, "A [b]", "neon://x"),
            "It holds.\n\n## Conclusions\n\n- Yes (Alpha v3)\n\n\n---\n\nFrom [A b](neon://x), version 2.\n"
        );
    }
}
