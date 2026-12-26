//! Shortest paths between squares (`Square._shortest_path_to`,
//! `World._create_graphs` and `lib/priodict.py`).
//!
//! Ground units travel through exits: the ground graph links the exits of a
//! square to each other and each exit to its other side. Air and water
//! units travel from square to square.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use crate::abort::{Abort, Invariant, Res};
use crate::entity::{EntityId, Names, PlayerId, SquareId};
use crate::nofloat::int_distance;
use crate::rules::AirGround;
use crate::world::{INF, World};

/// A vertex of a path graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Node {
    Square(SquareId),
    Exit(EntityId),
}

/// A path graph. Its vertices are numbered from 0, so that a search keeps
/// what it finds in flat lists: first every square of the map, in order,
/// then the exits.
#[derive(Clone, Debug, Default)]
struct Graph {
    nodes: Vec<Node>,
    /// The number of each exit.
    exits: BTreeMap<EntityId, usize>,
    /// By number: the vertices a vertex leads to, and how far each is.
    edges: Vec<Vec<(usize, i64)>>,
}

impl Graph {
    /// A graph of squares, not linked yet.
    fn of_squares(n: usize) -> Graph {
        Graph {
            nodes: (0..n as u32).map(|i| Node::Square(SquareId(i))).collect(),
            exits: BTreeMap::new(),
            edges: vec![Vec::new(); n],
        }
    }

    /// The number of an exit, new or not.
    fn add_exit(&mut self, e: EntityId) -> usize {
        *self.exits.entry(e).or_insert_with(|| {
            self.nodes.push(Node::Exit(e));
            self.edges.push(Vec::new());
            self.nodes.len() - 1
        })
    }

    fn link(&mut self, from: usize, to: usize, len: i64) {
        if let Some(edges) = self.edges.get_mut(from) {
            edges.push((to, len));
        }
    }

    fn edges_from(&self, n: usize) -> &[(usize, i64)] {
        self.edges.get(n).map_or(&[], Vec::as_slice)
    }
}

/// The path graphs of the three layers.
#[derive(Clone, Debug, Default)]
pub struct Graphs {
    ground: Graph,
    air: Graph,
    water: Graph,
}

/// The result of a shortest path search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PathResult {
    /// The next exit or square and the distance, or `None` and [`INF`].
    Next(Option<Node>, i64),
    /// The squares of the exits on the way.
    Places(Vec<SquareId>),
}

type CacheKey = (
    SquareId,
    SquareId,
    AirGround,
    Option<PlayerId>,
    bool,
    bool,
    Forests,
);

/// Whose view of the dense forests a path search takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Forests {
    /// As they are now: the paths units walk.
    AsTheyAre,
    /// As the player perceives or remembers each exit: the paths a player
    /// can plan. An exit it knows nothing of is open.
    AsKnownBy(PlayerId),
}

/// The results computed during the current world time. The original keeps
/// them until the time changes, even if exits get blocked meanwhile.
#[derive(Clone, Debug, Default)]
pub struct PathCache {
    time: Option<i64>,
    results: BTreeMap<CacheKey, PathResult>,
}

impl Names for Node {
    fn names(&self, f: &mut impl FnMut(EntityId)) {
        match self {
            Node::Square(_) => {}
            Node::Exit(e) => f(*e),
        }
    }
}

/// The graphs name their exits: a path search looks them up. An exit
/// removed from its square stays in them.
impl Names for Graphs {
    fn names(&self, f: &mut impl FnMut(EntityId)) {
        let Graphs { ground, air, water } = self;
        for g in [ground, air, water] {
            g.nodes.iter().for_each(|n| n.names(f));
        }
    }
}

impl Names for PathCache {
    fn names(&self, f: &mut impl FnMut(EntityId)) {
        let PathCache { time: _, results } = self;
        for r in results.values() {
            match r {
                PathResult::Next(node, _) => node.names(f),
                PathResult::Places(_) => {}
            }
        }
    }
}

/// Who asks whether an exit is blocked: nobody, a player, or a unit. A
/// gate lets its friends through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Viewer {
    Nobody,
    Player(PlayerId),
    Unit(EntityId),
}

impl World {
    pub(crate) fn create_graphs(&mut self) {
        let mut ground = Graph::of_squares(self.squares.len());
        for sq in &self.squares {
            for &e in &sq.exits {
                let from = ground.add_exit(e);
                for &f in sq.exits.iter().filter(|&&f| f != e) {
                    let (a, b) = (self.e(e), self.e(f));
                    let to = ground.add_exit(f);
                    ground.link(from, to, int_distance(a.x, a.y, b.x, b.y));
                }
                if let Some(os) = self.exit_other_side(e) {
                    let to = ground.add_exit(os);
                    ground.link(from, to, 0);
                }
            }
        }
        let air = self.layer_graph(|sq| sq.is_air);
        let water = self.layer_graph(|sq| sq.is_water);
        self.graphs = Graphs { ground, air, water };
    }

    fn layer_graph(&self, open: impl Fn(&crate::square::Square) -> bool) -> Graph {
        let mut g = Graph::of_squares(self.squares.len());
        for (i, z) in self.squares.iter().enumerate().filter(|(_, z)| open(z)) {
            // Some diagonals are missing next to a closed square.
            let n = if z.strict_neighbors.iter().any(|&s| !open(self.square(s))) {
                &z.strict_neighbors
            } else {
                &z.neighbors
            };
            for &z2 in n {
                let s2 = self.square(z2);
                if open(s2) {
                    g.link(i, z2.0 as usize, int_distance(z.x, z.y, s2.x, s2.y));
                }
            }
        }
        g
    }

    /// The other side of an exit.
    pub fn exit_other_side(&self, e: EntityId) -> Option<EntityId> {
        self.e(e).exit().and_then(|x| x.other_side)
    }

    /// The blockers of both sides of an exit.
    pub(crate) fn exit_blockers(&self, e: EntityId) -> impl Iterator<Item = EntityId> {
        let side = |e: EntityId| self.e(e).exit().map_or(&[][..], |x| &x.blockers);
        let other = self.exit_other_side(e).map_or(&[][..], side);
        side(e).iter().chain(other).copied()
    }

    /// `Exit.is_blocked`: a dense forest, or a blocker that is not a gate or
    /// is not a friend of the viewer. With `ignore_enemy_walls`, enemy
    /// blockers do not count.
    pub(crate) fn exit_is_blocked(
        &self,
        e: EntityId,
        viewer: Viewer,
        ignore_enemy_walls: bool,
        ignore_forests: bool,
    ) -> bool {
        let forest = self.e(e).exit().is_some_and(|x| x.is_blocked_by_forests);
        if !ignore_forests && forest {
            return true;
        }
        for b in self.exit_blockers(e) {
            let enemy = match viewer {
                Viewer::Nobody => true,
                Viewer::Player(p) => self.player_is_an_enemy_of_entity(p, self.e(b)),
                Viewer::Unit(u) => self.is_an_enemy(u, &crate::entity::Target::Entity(b)),
            };
            if ignore_enemy_walls && enemy {
                continue;
            }
            if !self.e(b).stats.is_a_gate || enemy {
                return true;
            }
        }
        false
    }

    fn graph(&self, plane: AirGround) -> &Graph {
        match plane {
            AirGround::Ground => &self.graphs.ground,
            AirGround::Air => &self.graphs.air,
            AirGround::Water => &self.graphs.water,
        }
    }

    /// The id that orders two vertices at the same distance.
    fn node_id(&self, n: Node) -> u32 {
        match n {
            Node::Square(s) => self.square(s).id,
            Node::Exit(e) => e.0,
        }
    }

    /// `shortest_path_to`: the next exit (ground) or square (air, water) on
    /// the shortest path, or `None` if there is no path or `start` is
    /// `dest`.
    pub fn shortest_path_to(
        &mut self,
        start: SquareId,
        dest: SquareId,
        player: Option<PlayerId>,
        plane: AirGround,
        avoid: bool,
    ) -> Res<Option<Node>> {
        match self.shortest_path(start, dest, plane, player, false, avoid, Forests::AsTheyAre)? {
            PathResult::Next(n, _) => Ok(n),
            PathResult::Places(_) => Ok(None),
        }
    }

    /// `shortest_path_distance_to`: the distance, or [`INF`] without a path.
    pub fn shortest_path_distance_to(
        &mut self,
        start: SquareId,
        dest: SquareId,
        player: Option<PlayerId>,
        plane: AirGround,
        avoid: bool,
    ) -> Res<i64> {
        match self.shortest_path(start, dest, plane, player, false, avoid, Forests::AsTheyAre)? {
            PathResult::Next(_, d) => Ok(d),
            PathResult::Places(_) => Ok(INF),
        }
    }

    /// `shortest_path_to(..., places=True)`: the squares of the exits on
    /// the way (ground), or of the squares of the way (air, water).
    pub fn shortest_path_places(
        &mut self,
        start: SquareId,
        dest: SquareId,
        player: Option<PlayerId>,
        plane: AirGround,
        avoid: bool,
    ) -> Result<Vec<SquareId>, Abort> {
        match self.shortest_path(start, dest, plane, player, true, avoid, Forests::AsTheyAre)? {
            PathResult::Places(p) => Ok(p),
            PathResult::Next(..) => Ok(Vec::new()),
        }
    }

    /// A shortest path search: with `places`, the squares of the way,
    /// else the next step and the distance. `player` is whose walls close
    /// exits and, with `avoid`, whose knowledge of danger is avoided.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn shortest_path(
        &mut self,
        start: SquareId,
        dest: SquareId,
        plane: AirGround,
        player: Option<PlayerId>,
        places: bool,
        avoid: bool,
        forests: Forests,
    ) -> Res<PathResult> {
        if self.path_cache.time != Some(self.time) {
            self.path_cache.results.clear();
            self.path_cache.time = Some(self.time);
        }
        let key = (start, dest, plane, player, places, avoid, forests);
        if let Some(r) = self.path_cache.results.get(&key) {
            return Ok(r.clone());
        }
        let r = self.dijkstra(start, dest, plane, player, places, avoid, forests)?;
        self.path_cache.results.insert(key, r.clone());
        Ok(r)
    }

    fn is_avoided(&self, player: Option<PlayerId>, avoid: bool, n: Node) -> Res<bool> {
        if !avoid {
            return Ok(false);
        }
        let Some(p) = player else {
            return Err(Invariant::AvoidingDangerForNobody.into());
        };
        Ok(match n {
            Node::Square(s) => self.square_is_very_dangerous(p, s),
            Node::Exit(e) => self.exit_is_very_dangerous(p, e),
        })
    }

    fn is_blocked_node(&self, player: Option<PlayerId>, forests: Forests, n: Node) -> bool {
        match n {
            Node::Exit(e) => {
                let v = player.map_or(Viewer::Nobody, Viewer::Player);
                match forests {
                    Forests::AsTheyAre => self.exit_is_blocked(e, v, true, false),
                    Forests::AsKnownBy(p) => {
                        self.forests_close_as_known(p, e) || self.exit_is_blocked(e, v, true, true)
                    }
                }
            }
            Node::Square(_) => false,
        }
    }

    /// Whether dense forests close an exit as the player last saw it.
    fn forests_close_as_known(&self, p: PlayerId, e: EntityId) -> bool {
        let pl = self.pl(p);
        let known = if pl.perception.contains(&e) {
            self.entity(e)
        } else {
            pl.memory.get(&e).map(|r| &*r.snapshot)
        };
        known
            .and_then(|x| x.exit())
            .is_some_and(|x| x.is_blocked_by_forests)
    }

    /// The exits of a square, by number, and how far each is from its
    /// center: on the ground, the graph links no square.
    fn ways_out(&self, s: SquareId, graph: &Graph) -> Vec<(usize, i64)> {
        let sq = self.square(s);
        let exits = sq.exits.iter().filter_map(|e| {
            let x = self.e(*e);
            Some((*graph.exits.get(e)?, int_distance(sq.x, sq.y, x.x, x.y)))
        });
        exits.collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn dijkstra(
        &self,
        start: SquareId,
        dest: SquareId,
        plane: AirGround,
        player: Option<PlayerId>,
        places: bool,
        avoid: bool,
        forests: Forests,
    ) -> Res<PathResult> {
        if dest == start {
            return Ok(if places {
                PathResult::Places(vec![start])
            } else {
                PathResult::Next(None, 0)
            });
        }
        let nowhere = if places {
            PathResult::Places(Vec::new())
        } else {
            PathResult::Next(None, INF)
        };
        let is_closed = |n: Node| -> Res<bool> {
            Ok(self.is_blocked_node(player, forests, n) || self.is_avoided(player, avoid, n)?)
        };
        if is_closed(Node::Square(start))? {
            return Ok(nowhere);
        }

        /// What the search knows of a vertex.
        #[derive(Clone)]
        struct Reached {
            /// The shortest distance yet.
            distance: i64,
            /// The vertex before it on the way of that distance.
            from: usize,
            /// No way is shorter.
            is_final: bool,
            /// Whether it is blocked or to avoid, once asked.
            is_closed: Option<bool>,
        }
        let graph = self.graph(plane);
        let mut reached = vec![
            Reached {
                distance: i64::MAX,
                from: 0,
                is_final: false,
                is_closed: None,
            };
            graph.nodes.len()
        ];
        let (start_n, end_n) = (start.0 as usize, dest.0 as usize);
        let (ways_out, ways_in) = if plane == AirGround::Ground {
            (self.ways_out(start, graph), self.ways_out(dest, graph))
        } else {
            (Vec::new(), Vec::new())
        };
        // By distance, then by id, which makes the result the same on any
        // machine.
        let mut heap = BinaryHeap::from([Reverse((0, 0, start_n))]);
        while let Some(Reverse((d, _, v))) = heap.pop() {
            let was_final = reached
                .get_mut(v)
                .map(|r| std::mem::replace(&mut r.is_final, true));
            if was_final != Some(false) {
                continue;
            }
            if v == end_n {
                break;
            }
            let from_start = ways_out.iter().filter(|_| v == start_n).copied();
            let to_end = ways_in.iter().filter(|w| w.0 == v).map(|w| (end_n, w.1));
            let edges = graph.edges_from(v).iter().copied();
            for (w, len) in edges.chain(from_start).chain(to_end) {
                let (Some(r), Some(&node)) = (reached.get_mut(w), graph.nodes.get(w)) else {
                    continue;
                };
                if r.is_final || d + len >= r.distance {
                    continue;
                }
                let is_closed = match r.is_closed {
                    Some(c) => c,
                    None => *r.is_closed.insert(is_closed(node)?),
                };
                if !is_closed {
                    r.distance = d + len;
                    r.from = v;
                    heap.push(Reverse((d + len, self.node_id(node), w)));
                }
            }
        }
        // A vertex blocked or to avoid is never reached.
        let Some(end) = reached.get(end_n).filter(|r| r.is_final) else {
            return Ok(nowhere);
        };
        let mut path = vec![end_n];
        let mut from = end.from;
        while let Some(r) = reached.get(from).filter(|_| from != start_n) {
            path.push(from);
            from = r.from;
        }
        // After the start, from the first step to the destination.
        let mut path = path.iter().rev().filter_map(|&n| graph.nodes.get(n));
        if places {
            let squares = path.filter_map(|n| match n {
                Node::Exit(e) => self.e(*e).square(),
                Node::Square(_) => None,
            });
            return Ok(PathResult::Places(squares.collect()));
        }
        Ok(PathResult::Next(path.next().copied(), end.distance))
    }
}
