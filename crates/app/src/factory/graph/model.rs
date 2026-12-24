//! The graph of reports and notes without its view: what it holds, what is folded or
//! filtered away, where each node goes, and which names fit.
//!
//! It reads a graph as Kamio's own page does (`kamio-frontend/src/graph.js`), so both
//! show the same picture.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use neon_kamio::factory::Corpus;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Note,
    Report,
    /// An accepted synthesis, which stands for the files it covers.
    Synthesis,
    /// A name that no file, or more than one, goes by.
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rel {
    Supports,
    Attacks,
    Depends,
    /// To a [`Kind::Missing`] name.
    Unresolved,
}

impl Rel {
    fn of(word: &str) -> Self {
        match word {
            "supports" => Rel::Supports,
            "attacks" => Rel::Attacks,
            _ => Rel::Depends,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Rel::Supports => "Supports",
            Rel::Attacks => "Challenges",
            Rel::Depends => "Depends",
            Rel::Unresolved => "Unresolved",
        }
    }
}

/// Whether a citation still holds, best first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    #[default]
    Current,
    Recheck,
    Stale,
}

impl State {
    fn of(word: &str) -> Self {
        match word {
            "recheck" => State::Recheck,
            "stale" => State::Stale,
            _ => State::Current,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            State::Current => "current",
            State::Recheck => "recheck",
            State::Stale => "stale",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// The newest revision; for a synthesis the accepted one.
    pub head: i64,
    pub card: Option<String>,
    pub withdrawn: bool,
    /// The worst state among what it cites.
    pub state: State,
    pub degree: usize,
    /// The study of a synthesis.
    pub study: Option<String>,
    /// The files a synthesis covers.
    pub files: Vec<String>,
    /// More than one file goes by a missing name.
    pub ambiguous: bool,
}

impl Node {
    fn new(id: String, name: String, kind: Kind) -> Self {
        Self {
            id,
            name,
            kind,
            head: 0,
            card: None,
            withdrawn: false,
            state: State::Current,
            degree: 0,
            study: None,
            files: Vec::new(),
            ambiguous: false,
        }
    }

    /// In pixels, before zoom.
    pub fn radius(&self) -> f32 {
        6. + (2. * (self.degree as f32).sqrt()).min(7.)
    }

    /// The name as it fits beside a node.
    pub fn short(&self) -> String {
        let name = self.name.strip_suffix(".md").unwrap_or(&self.name);
        // Text on one line cannot hold a line break.
        let name = name.replace(char::is_control, " ");
        if name.chars().count() > 30 {
            name.chars().take(29).chain(['…']).collect()
        } else {
            name
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub src: String,
    pub dst: String,
    pub rel: Rel,
    pub state: State,
}

/// Links by their ends and relation, each with the worst state found for it.
type Edges = BTreeMap<(String, String, Rel), State>;

fn add(edges: &mut Edges, src: &str, dst: &str, rel: Rel, state: State) {
    let known = edges.entry((src.into(), dst.into(), rel)).or_default();
    *known = (*known).max(state);
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Graph {
    pub nodes: BTreeMap<String, Node>,
    pub edges: Vec<Edge>,
}

/// Names match without case or a final `.md`.
pub fn name_key(name: &str) -> String {
    let key = name.trim().to_lowercase();
    key.strip_suffix(".md").unwrap_or(&key).to_owned()
}

impl Graph {
    pub fn new(corpus: Corpus) -> Self {
        let mut nodes: BTreeMap<String, Node> = corpus
            .nodes
            .into_iter()
            .map(|n| {
                let kind = if n.kind == "report" {
                    Kind::Report
                } else {
                    Kind::Note
                };
                let node = Node {
                    head: n.head,
                    card: n.card,
                    withdrawn: n.withdrawn,
                    ..Node::new(n.id.clone(), n.name, kind)
                };
                (n.id, node)
            })
            .collect();
        let mut edges = Edges::new();
        for e in &corpus.edges {
            if nodes.contains_key(&e.src) && nodes.contains_key(&e.dst) {
                add(
                    &mut edges,
                    &e.src,
                    &e.dst,
                    Rel::of(&e.rel),
                    State::of(&e.status),
                );
            }
        }
        for link in corpus.unresolved {
            if !nodes.contains_key(&link.src) {
                continue;
            }
            let id = format!("unresolved:{}", name_key(&link.target));
            add(&mut edges, &link.src, &id, Rel::Unresolved, State::Current);
            nodes.entry(id.clone()).or_insert_with(|| Node {
                ambiguous: link.reason == "ambiguous",
                ..Node::new(id, link.target, Kind::Missing)
            });
        }
        for ((src, ..), state) in &edges {
            if let Some(node) = nodes.get_mut(src) {
                node.state = node.state.max(*state);
            }
        }
        for synthesis in corpus.syntheses {
            let id = format!("study:{}", synthesis.study);
            let mut files = Vec::new();
            for file in &synthesis.files {
                if !nodes.contains_key(&file.file) {
                    continue;
                }
                let (rel, state) = (Rel::of(&file.rel), State::of(&file.status));
                // Evidence points at the claim; a file merely summed up is pointed at.
                if rel == Rel::Depends {
                    add(&mut edges, &id, &file.file, rel, state);
                } else {
                    add(&mut edges, &file.file, &id, rel, state);
                }
                if !files.contains(&file.file) {
                    files.push(file.file.clone());
                }
            }
            let node = Node {
                head: synthesis.rev,
                state: if synthesis.stale {
                    State::Stale
                } else {
                    State::Current
                },
                study: Some(synthesis.study),
                files,
                ..Node::new(id.clone(), synthesis.name, Kind::Synthesis)
            };
            nodes.insert(id, node);
        }
        Self::counted(nodes, edges)
    }

    fn counted(mut nodes: BTreeMap<String, Node>, edges: Edges) -> Self {
        for node in nodes.values_mut() {
            node.degree = 0;
        }
        for (src, dst, _) in edges.keys() {
            for id in [src, dst] {
                if let Some(node) = nodes.get_mut(id) {
                    node.degree += 1;
                }
            }
        }
        let edges = edges
            .into_iter()
            .map(|((src, dst, rel), state)| Edge {
                src,
                dst,
                rel,
                state,
            })
            .collect();
        Self { nodes, edges }
    }

    /// Puts the files of each synthesis into it, unless it is in `expanded`. Also says
    /// where each file went.
    fn fold(&self, expanded: &BTreeSet<String>) -> (Self, HashMap<String, String>) {
        let syntheses = || self.nodes.values().filter(|n| n.kind == Kind::Synthesis);
        // An open synthesis shows every file it covers, even one that another covers too.
        let open: HashSet<&String> = syntheses()
            .filter(|n| expanded.contains(&n.id))
            .flat_map(|n| &n.files)
            .collect();
        let mut within = HashMap::new();
        for node in syntheses() {
            for file in node.files.iter().filter(|f| !open.contains(f)) {
                within
                    .entry(file.clone())
                    .or_insert_with(|| node.id.clone());
            }
        }
        let mut nodes: BTreeMap<String, Node> = self
            .nodes
            .iter()
            .filter(|(id, _)| !within.contains_key(*id))
            .map(|(id, node)| (id.clone(), node.clone()))
            .collect();
        for (file, synthesis) in &within {
            if let Some(node) = nodes.get_mut(synthesis) {
                node.state = node.state.max(self.nodes[file].state);
            }
        }
        let at = |id: &String| within.get(id).unwrap_or(id).clone();
        let mut edges = Edges::new();
        for edge in &self.edges {
            let (src, dst) = (at(&edge.src), at(&edge.dst));
            if src != dst {
                add(&mut edges, &src, &dst, edge.rel, edge.state);
            }
        }
        (Self::counted(nodes, edges), within)
    }

    pub fn links_from<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> {
        self.edges.iter().filter(move |e| e.src == id)
    }

    pub fn links_to<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Edge> {
        self.edges.iter().filter(move |e| e.dst == id)
    }

    pub fn count(&self, kind: Kind) -> usize {
        self.nodes.values().filter(|n| n.kind == kind).count()
    }

    /// The file that goes by `name`, if only one does.
    pub fn named(&self, name: &str) -> Option<&Node> {
        let key = name_key(name);
        let mut found = self
            .nodes
            .values()
            .filter(|n| matches!(n.kind, Kind::Note | Kind::Report) && name_key(&n.name) == key);
        found.next().filter(|_| found.next().is_none())
    }

    /// The nodes whose name holds `query`, those that start with it first.
    pub fn find(&self, query: &str) -> Vec<&Node> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<_> = self
            .nodes
            .values()
            .filter_map(|n| Some((n.name.to_lowercase().find(&query)?, n)))
            .collect();
        found.sort_by_key(|(at, n)| (*at > 0, std::cmp::Reverse(n.degree)));
        found.into_iter().map(|(_, n)| n).collect()
    }

    /// The nodes and links that the filters leave.
    fn filter(&self, filters: &Filters) -> (BTreeSet<String>, Vec<Edge>) {
        let shown = |node: &Node| {
            !filters.hidden.contains(&Filter::Kind(node.kind))
                && !(node.withdrawn && filters.hidden.contains(&Filter::Withdrawn))
        };
        let edges: Vec<Edge> = self
            .edges
            .iter()
            .filter(|e| {
                !filters.hidden.contains(&Filter::Rel(e.rel))
                    && shown(&self.nodes[&e.src])
                    && shown(&self.nodes[&e.dst])
                    && (!filters.stale || e.state > State::Current || self.nodes[&e.dst].withdrawn)
            })
            .cloned()
            .collect();
        let linked: HashSet<&String> = edges.iter().flat_map(|e| [&e.src, &e.dst]).collect();
        let ids = self
            .nodes
            .values()
            .filter(|node| {
                let alone = if filters.stale {
                    // A synthesis can be stale through a file folded into it, which
                    // leaves no link to show.
                    node.withdrawn || (node.kind == Kind::Synthesis && node.state > State::Current)
                } else {
                    // A missing name exists only through its links.
                    node.kind != Kind::Missing
                };
                shown(node) && (alone || linked.contains(&node.id))
            })
            .map(|node| node.id.clone())
            .collect();
        (ids, edges)
    }
}

/// Something that can be switched off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Filter {
    Kind(Kind),
    Withdrawn,
    Rel(Rel),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub hidden: BTreeSet<Filter>,
    /// Only what needs checking.
    pub stale: bool,
}

/// The ids within `depth` links of `id`, in either direction.
fn neighbourhood(edges: &[Edge], id: &str, depth: usize) -> BTreeSet<String> {
    let mut found = BTreeSet::from([id.to_owned()]);
    for _ in 0..depth {
        let next: Vec<String> = edges
            .iter()
            .filter_map(|e| match (found.contains(&e.src), found.contains(&e.dst)) {
                (true, false) => Some(e.dst.clone()),
                (false, true) => Some(e.src.clone()),
                _ => None,
            })
            .collect();
        found.extend(next);
    }
    found
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spot {
    pub x: f32,
    pub y: f32,
}

pub type Places = HashMap<String, Spot>;

/// The distance that linked nodes settle at.
const REACH: f64 = 90.;

/// A force layout: nodes push each other apart, links pull. It always gives the same
/// picture for the same graph, and starts from `previous` so that a refresh does not
/// reshuffle it.
fn layout(ids: &BTreeSet<String>, edges: &[Edge], previous: &Places) -> Places {
    let used: Vec<&Edge> = edges
        .iter()
        .filter(|e| e.src != e.dst && ids.contains(&e.src) && ids.contains(&e.dst))
        .collect();
    let mut degree: HashMap<&String, usize> = HashMap::new();
    let mut beside: HashMap<&String, Spot> = HashMap::new();
    for edge in &used {
        for (id, other) in [(&edge.src, &edge.dst), (&edge.dst, &edge.src)] {
            *degree.entry(id).or_default() += 1;
            if let Some(at) = previous.get(other) {
                beside.entry(id).or_insert(*at);
            }
        }
    }
    let mut order: Vec<&String> = ids.iter().collect();
    order.sort_by_key(|id| std::cmp::Reverse(degree.get(id).copied().unwrap_or(0)));
    let n = order.len();
    let mut known = 0;
    let mut at: Vec<[f64; 2]> = order
        .iter()
        .enumerate()
        .map(|(i, id)| {
            if let Some(spot) = previous.get(*id) {
                known += 1;
                return [f64::from(spot.x), f64::from(spot.y)];
            }
            // A new node starts beside something it links to, the others on a spiral.
            let near = beside.get(id);
            let step = if near.is_some() { 8. } else { 55. };
            let (radius, angle) = (step * (i as f64 + 0.5).sqrt(), i as f64 * 2.39996);
            let near = near.copied().unwrap_or_default();
            [
                f64::from(near.x) + radius * angle.cos(),
                f64::from(near.y) + radius * angle.sin(),
            ]
        })
        .collect();
    let index: HashMap<&String, usize> = order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let pairs: Vec<(usize, usize)> = used
        .iter()
        .map(|e| (index[&e.src], index[&e.dst]))
        .collect();
    // With nothing new every node stays; a few new ones only nudge the rest.
    let mostly_known = known > n / 2;
    let steps = if known == n {
        0
    } else if mostly_known {
        30
    } else {
        (90_000 / n.max(1)).clamp(80, 300)
    };
    let mut heat = if mostly_known { REACH / 6. } else { REACH * 4. };
    for _ in 0..steps {
        let mut push = vec![[0f64; 2]; n];
        for i in 0..n {
            for j in i + 1..n {
                let (ax, ay) = (at[i][0] - at[j][0], at[i][1] - at[j][1]);
                let force = REACH * REACH / (ax * ax + ay * ay).max(0.01);
                push[i][0] += ax * force;
                push[i][1] += ay * force;
                push[j][0] -= ax * force;
                push[j][1] -= ay * force;
            }
            push[i][0] -= at[i][0];
            push[i][1] -= at[i][1];
        }
        for &(a, b) in &pairs {
            let (ax, ay) = (at[a][0] - at[b][0], at[a][1] - at[b][1]);
            let force = ax.hypot(ay) / REACH;
            push[a][0] -= ax * force;
            push[a][1] -= ay * force;
            push[b][0] += ax * force;
            push[b][1] += ay * force;
        }
        for (at, push) in at.iter_mut().zip(push) {
            let length = push[0].hypot(push[1]);
            if length > 0. {
                let step = length.min(heat) / length;
                at[0] += push[0] * step;
                at[1] += push[1] * step;
            }
        }
        heat = (heat * 0.97).max(1.);
    }
    order
        .into_iter()
        .zip(at)
        .map(|(id, [x, y])| {
            let spot = Spot {
                x: x as f32,
                y: y as f32,
            };
            (id.clone(), spot)
        })
        .collect()
}

/// What to put on screen.
pub struct Ask {
    pub graph: Arc<Graph>,
    /// The syntheses whose files are shown.
    pub expanded: BTreeSet<String>,
    pub filters: Filters,
    /// The node being read, which is never folded or filtered away.
    pub open: Option<String>,
    /// Only what is within this many links of a node.
    pub focus: Option<(String, usize)>,
    pub places: Places,
}

/// A link between two of a scene's nodes, by index.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub from: usize,
    pub to: usize,
    pub rel: Rel,
    pub state: State,
    /// How many widths to the side it runs, so that links between the same two nodes
    /// do not cover each other.
    pub side: f32,
}

/// What is on screen, and where.
#[derive(Default)]
pub struct Scene {
    /// Everything, with the files of closed syntheses folded away.
    pub graph: Graph,
    pub nodes: Vec<(Node, Spot)>,
    pub lines: Vec<Line>,
    pub expanded: BTreeSet<String>,
    /// Where everything goes when there is no focus, for the next scene to start from.
    pub places: Places,
}

impl Scene {
    /// Takes a while for a large graph.
    pub fn new(ask: Ask) -> Self {
        let Ask {
            graph,
            mut expanded,
            filters,
            open,
            focus,
            mut places,
        } = ask;
        // Without the syntheses their files stand for themselves.
        let all = filters.hidden.contains(&Filter::Kind(Kind::Synthesis));
        let every: BTreeSet<String> = graph.nodes.keys().cloned().collect();
        let fold = |expanded: &BTreeSet<String>| graph.fold(if all { &every } else { expanded });
        let (mut view, mut within) = fold(&expanded);
        for id in open.iter().chain(focus.as_ref().map(|(id, _)| id)) {
            if let Some(synthesis) = within.get(id) {
                expanded.insert(synthesis.clone());
                (view, within) = fold(&expanded);
            }
        }
        let every: BTreeSet<String> = view.nodes.keys().cloned().collect();
        places.retain(|id, _| graph.nodes.contains_key(id));
        places.extend(layout(&every, &view.edges, &places));
        let (mut ids, mut edges) = view.filter(&filters);
        let open = open.filter(|id| view.nodes.contains_key(id));
        ids.extend(open.clone());
        let near = focus
            .filter(|(id, _)| view.nodes.contains_key(id))
            .map(|(id, depth)| {
                ids = neighbourhood(&edges, &id, depth);
                ids.extend(open);
                edges.retain(|e| ids.contains(&e.src) && ids.contains(&e.dst));
                layout(&ids, &edges, &Places::new())
            });
        let shown = near.as_ref().unwrap_or(&places);
        let nodes: Vec<(Node, Spot)> = ids
            .iter()
            .map(|id| (view.nodes[id].clone(), shown[id]))
            .collect();
        let index: HashMap<&String, usize> =
            ids.iter().enumerate().map(|(i, id)| (id, i)).collect();
        let mut between: BTreeMap<(usize, usize), Vec<&Edge>> = BTreeMap::new();
        for edge in &edges {
            let (a, b) = (index[&edge.src], index[&edge.dst]);
            between.entry((a.min(b), a.max(b))).or_default().push(edge);
        }
        let mut lines = Vec::with_capacity(edges.len());
        for edges in between.values() {
            for (at, edge) in edges.iter().enumerate() {
                let (from, to) = (index[&edge.src], index[&edge.dst]);
                let side = at as f32 - (edges.len() - 1) as f32 / 2.;
                lines.push(Line {
                    from,
                    to,
                    rel: edge.rel,
                    state: edge.state,
                    side: if from < to { side } else { -side },
                });
            }
        }
        Self {
            graph: view,
            nodes,
            lines,
            expanded,
            places,
        }
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|(node, _)| node.id == id)
    }

    /// The node itself and those one link away.
    pub fn near(&self, at: usize) -> HashSet<usize> {
        self.lines
            .iter()
            .filter(|l| l.from == at || l.to == at)
            .flat_map(|l| [l.from, l.to])
            .chain([at])
            .collect()
    }

    /// The nearest node in a direction, preferring those straight ahead.
    pub fn towards(&self, from: usize, ux: f32, uy: f32) -> Option<usize> {
        let start = self.nodes.get(from)?.1;
        let score = |spot: &Spot| {
            let (dx, dy) = (spot.x - start.x, spot.y - start.y);
            let (ahead, side) = (dx * ux + dy * uy, (dx * uy - dy * ux).abs());
            (ahead > 0.).then_some(ahead + side * 2. + if side > ahead * 2. { 1e7 } else { 0. })
        };
        self.nodes
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != from)
            .filter_map(|(i, (_, spot))| Some((i, score(spot)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }
}

/// A name that wants a place under its node, in pixels on screen.
pub struct Label {
    /// The node it is for.
    pub node: usize,
    pub x: f32,
    pub y: f32,
    /// The node's radius.
    pub r: f32,
    pub width: f32,
    pub rank: usize,
    /// May cover smaller nodes.
    pub hub: bool,
    /// Shown whatever it covers.
    pub force: bool,
}

/// The height of a name, and its distance from the node.
pub const LABEL: (f32, f32) = (15., 2.);
const MOST_LABELS: usize = 120;

type Rect = [f32; 4];

/// Rectangles by the 100-pixel squares they touch.
#[derive(Default)]
struct Grid(HashMap<(i32, i32), Vec<(Rect, usize)>>);

impl Grid {
    fn squares(rect: Rect) -> impl Iterator<Item = (i32, i32)> {
        let [left, top, right, bottom] = rect.map(|v| (v / 100.).floor() as i32);
        (left..=right).flat_map(move |x| (top..=bottom).map(move |y| (x, y)))
    }

    fn take(&mut self, rect: Rect, owner: usize) {
        for square in Self::squares(rect) {
            self.0.entry(square).or_default().push((rect, owner));
        }
    }

    fn free(&self, a: Rect, owner: usize) -> bool {
        Self::squares(a).all(|square| {
            self.0
                .get(&square)
                .into_iter()
                .flatten()
                .all(|&(b, other)| {
                    other == owner || a[2] <= b[0] || a[0] >= b[2] || a[3] <= b[1] || a[1] >= b[3]
                })
        })
    }
}

/// The nodes whose names are shown, so that names do not overlap. The best come first.
pub fn place_labels(mut labels: Vec<Label>) -> Vec<usize> {
    let (mut nodes, mut names, mut shown) = (Grid::default(), Grid::default(), Vec::new());
    for l in &labels {
        nodes.take([l.x - l.r, l.y - l.r, l.x + l.r, l.y + l.r], l.node);
    }
    labels.sort_by_key(|l| std::cmp::Reverse((l.force, l.rank)));
    for l in labels {
        let (top, half) = (l.y + l.r + LABEL.1, l.width / 2.);
        let rect = [l.x - half, top, l.x + half, top + LABEL.0];
        let fits = shown.len() < MOST_LABELS
            && names.free(rect, l.node)
            && (l.hub || nodes.free(rect, l.node));
        if l.force || fits {
            names.take(rect, l.node);
            shown.push(l.node);
        }
    }
    shown
}

/// The file and revision that a `file:<id>`, `file:<id>?rev=<n>` or `file:<id>@<n>`
/// address in a report names.
pub fn file_link(address: &str) -> Option<(String, Option<i64>)> {
    let rest = address.trim().strip_prefix("file:")?;
    let (id, rev) = match rest.split_once("?rev=").or_else(|| rest.split_once('@')) {
        Some((id, rev)) => {
            let rev = rev.split('&').next()?.parse().ok().filter(|r| *r > 0)?;
            (id, Some(rev))
        }
        None => (rest, None),
    };
    let valid = (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b));
    valid.then(|| (id.to_owned(), rev))
}

/// Markdown whose `[[Name]]` links are ones that [`file_link`] reads. A name that
/// `find` does not know stays as it is.
pub fn with_file_links(text: &str, find: impl Fn(&str) -> Option<(String, Option<i64>)>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for link in neon_vault::links(text) {
        let Some((id, rev)) = find(&link.target) else {
            continue;
        };
        out.push_str(&text[from..link.range.start]);
        out.push('[');
        for c in link.alias.as_deref().unwrap_or(&link.target).chars() {
            if matches!(c, '[' | ']' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push_str("](file:");
        out.push_str(&id);
        if let Some(rev) = rev {
            out.push_str(&format!("@{rev}"));
        }
        out.push(')');
        from = link.range.end;
    }
    out.push_str(&text[from..]);
    out
}

#[cfg(test)]
pub fn sample() -> Corpus {
    serde_json::from_value(serde_json::json!({
        "version": "1",
        "nodes": [
            {"id": "a", "name": "Alpha.md", "kind": "report", "head": 2, "card": "c1", "withdrawn": false},
            {"id": "b", "name": "Beta", "kind": "note", "head": 1, "withdrawn": false},
            {"id": "c", "name": "Gamma", "kind": "note", "head": 1, "withdrawn": true},
            {"id": "d", "name": "Delta", "kind": "report", "head": 1, "withdrawn": false},
        ],
        "edges": [
            {"src": "a", "dst": "b", "rel": "supports", "status": "current"},
            {"src": "a", "dst": "b", "rel": "supports", "status": "recheck", "role": "evidence"},
            {"src": "b", "dst": "a", "rel": "attacks", "status": "current"},
            {"src": "d", "dst": "c", "rel": "depends", "status": "current"},
            {"src": "d", "dst": "gone", "rel": "depends", "status": "current"},
        ],
        "unresolved": [
            {"src": "b", "target": "Nowhere", "reason": "missing"},
            {"src": "d", "target": "nowhere.md", "reason": "missing"},
        ],
        "syntheses": [
            {"study": "s", "name": "Study", "rev": 3, "stale": false, "files": [
                {"file": "a", "rel": "supports", "status": "current"},
                {"file": "b", "rel": "depends", "status": "current"},
            ]},
        ],
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(change: impl FnOnce(&mut Ask)) -> Scene {
        let mut ask = Ask {
            graph: Arc::new(Graph::new(sample())),
            expanded: BTreeSet::new(),
            filters: Filters::default(),
            open: None,
            focus: None,
            places: Places::new(),
        };
        change(&mut ask);
        Scene::new(ask)
    }

    fn ids(scene: &Scene) -> Vec<&str> {
        scene.nodes.iter().map(|(n, _)| n.id.as_str()).collect()
    }

    #[test]
    fn a_link_shows_its_worst_state_and_missing_names_become_one_node() {
        let graph = Graph::new(sample());
        let edge = graph.links_from("a").find(|e| e.dst == "b").unwrap();
        assert_eq!((edge.rel, edge.state), (Rel::Supports, State::Recheck));
        assert_eq!(graph.nodes["a"].state, State::Recheck);
        assert_eq!(graph.count(Kind::Missing), 1);
        assert_eq!(graph.links_to("unresolved:nowhere").count(), 2);
        // Evidence points at the claim, what is summed up is pointed at.
        assert!(graph.links_from("a").any(|e| e.dst == "study:s"));
        assert!(graph.links_from("study:s").any(|e| e.dst == "b"));
        assert_eq!(graph.named("ALPHA").unwrap().id, "a");
        assert!(graph.named("nowhere").is_none());
    }

    #[test]
    fn a_synthesis_stands_for_its_files_until_expanded() {
        let folded = scene(|_| {});
        assert_eq!(ids(&folded), ["c", "d", "study:s", "unresolved:nowhere"]);
        let study = &folded.graph.nodes["study:s"];
        assert_eq!(study.state, State::Recheck);
        assert!(
            folded
                .graph
                .links_from("study:s")
                .any(|e| e.rel == Rel::Unresolved)
        );

        let all = ["a", "b", "c", "d", "study:s", "unresolved:nowhere"];
        let open = scene(|ask| ask.expanded = ["study:s".to_owned()].into());
        assert_eq!(ids(&open), all);
        // Reading a covered file expands it too.
        let read = scene(|ask| ask.open = Some("a".into()));
        assert_eq!(ids(&read), all);
        assert!(read.expanded.contains("study:s"));
    }

    #[test]
    fn filters_leave_what_they_say() {
        let hide = |filter| scene(|ask| ask.filters.hidden = [filter].into());
        let no_missing = hide(Filter::Kind(Kind::Missing));
        assert_eq!(ids(&no_missing), ["c", "d", "study:s"]);
        assert_eq!(
            ids(&hide(Filter::Withdrawn)),
            ["d", "study:s", "unresolved:nowhere"]
        );
        // Without the syntheses their files are shown.
        let files = hide(Filter::Kind(Kind::Synthesis));
        assert_eq!(ids(&files), ["a", "b", "c", "d", "unresolved:nowhere"]);
        let stale = scene(|ask| ask.filters.stale = true);
        assert_eq!(ids(&stale), ["c", "d", "study:s"]);
    }

    #[test]
    fn focus_shows_a_neighbourhood_of_its_own() {
        let near = scene(|ask| ask.focus = Some(("c".into(), 1)));
        assert_eq!(ids(&near), ["c", "d"]);
        let far = scene(|ask| ask.focus = Some(("c".into(), 2)));
        assert_eq!(ids(&far), ["c", "d", "unresolved:nowhere"]);
        // What is being read stays, however near the focus reaches.
        let reading = scene(|ask| {
            ask.focus = Some(("c".into(), 1));
            ask.open = Some("study:s".into());
        });
        assert_eq!(ids(&reading), ["c", "d", "study:s"]);
        // The rest keeps its place for when the focus ends.
        assert!(near.places.contains_key("study:s"));
    }

    #[test]
    fn the_picture_is_the_same_each_time_and_survives_a_refresh() {
        let first = scene(|_| {});
        assert_eq!(first.places, scene(|_| {}).places);
        for (i, (_, a)) in first.nodes.iter().enumerate() {
            assert!(a.x.is_finite() && a.y.is_finite());
            for (_, b) in &first.nodes[i + 1..] {
                assert!((a.x - b.x).hypot(a.y - b.y) > 20.);
            }
        }
        let again = scene(|ask| ask.places = first.places.clone());
        assert_eq!(first.places, again.places);
    }

    #[test]
    fn links_between_the_same_two_run_side_by_side() {
        let open = scene(|ask| ask.filters.hidden = [Filter::Kind(Kind::Synthesis)].into());
        let (a, b) = (open.index("a").unwrap(), open.index("b").unwrap());
        let sides: Vec<f32> = open
            .lines
            .iter()
            .filter(|l| (l.from.min(l.to), l.from.max(l.to)) == (a, b))
            // The way each runs, seen from the same end.
            .map(|l| if l.from < l.to { l.side } else { -l.side })
            .collect();
        assert_eq!(sides, [-0.5, 0.5]);
    }

    #[test]
    fn arrows_go_to_the_nearest_node_ahead() {
        let node = |id: &str, x, y| {
            let node = Node::new(id.into(), id.into(), Kind::Note);
            (node, Spot { x, y })
        };
        let scene = Scene {
            nodes: vec![
                node("here", 0., 0.),
                node("ahead", 100., 10.),
                node("aside", 60., 90.),
                node("behind", -20., 0.),
            ],
            ..Scene::default()
        };
        assert_eq!(scene.towards(0, 1., 0.), Some(1));
        assert_eq!(scene.towards(0, 0., 1.), Some(2));
        assert_eq!(scene.towards(0, -1., 0.), Some(3));
        assert_eq!(scene.towards(0, 0., -1.), None);
    }

    #[test]
    fn names_that_would_overlap_are_left_out() {
        let label = |node, x, rank, force| Label {
            node,
            x,
            y: 0.,
            r: 6.,
            width: 80.,
            rank,
            hub: false,
            force,
        };
        let shown = |labels| {
            let mut shown = place_labels(labels);
            shown.sort_unstable();
            shown
        };
        let three = |force| {
            vec![
                label(0, 0., 1, force),
                label(1, 30., 5, false),
                label(2, 300., 0, false),
            ]
        };
        assert_eq!(shown(three(false)), [1, 2]);
        assert_eq!(shown(three(true)), [0, 2]);
    }

    #[test]
    fn names_in_a_report_become_links_to_files() {
        let find = |name: &str| (name == "Alpha").then(|| ("id-1".to_owned(), Some(2)));
        assert_eq!(
            with_file_links("See [[Alpha|the [x]]] and [[Beta]], not `[[Alpha]]`.", find),
            "See [the \\[x](file:id-1@2)] and [[Beta]], not `[[Alpha]]`."
        );
        assert_eq!(file_link("file:id-1@2"), Some(("id-1".into(), Some(2))));
        assert_eq!(
            file_link("file:id-1?rev=3&x"),
            Some(("id-1".into(), Some(3)))
        );
        assert_eq!(file_link("file:id"), Some(("id".into(), None)));
        for bad in ["file:///etc/passwd", "file:a@0", "file:", "https://x"] {
            assert_eq!(file_link(bad), None, "{bad}");
        }
    }
}
