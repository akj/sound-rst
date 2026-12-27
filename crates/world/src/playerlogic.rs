//! What players do (`worldplayerbase.py`): perception and memory, menace,
//! resources, victory and defeat.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::abort::{Invariant, Res};
use crate::entity::{Entity, EntityId, MemoryRef, Place, PlayerId, SquareId, Target, ZoomTarget};
use crate::events::Event;
use crate::ledger::{Project, Purpose};
use crate::msg::{Msg, msg};
use crate::nofloat::{PRECISION, floordiv, square_of_distance};
use crate::orders::TargetRef;
use crate::phrases::Phrase;
use crate::player::{PlayerKind, Remembrance, StatEvent, StatTarget};
use crate::questions;
use crate::rules::{AirGround, ClassId, EntityClass, MAX_NB_OF_RESOURCE_TYPES, TypeId};
use crate::world::{INF, World};

/// The side of the buckets used to find units near a point.
pub const BUCKET_SIDE: i64 = 12 * PRECISION;
/// The slowest a mobile unit can go.
pub const VERY_SLOW: i64 = PRECISION / 100;

/// What `_is_seeing` reads of an entity or of a remembered copy.
#[derive(Clone, Copy)]
struct Seen {
    id: EntityId,
    x: i64,
    y: i64,
    place: Option<Place>,
    hidden: bool,
}

impl Seen {
    fn of(e: &Entity) -> Seen {
        Seen {
            id: e.id,
            x: e.x,
            y: e.y,
            place: e.place,
            hidden: e.is_invisible() || e.is_cloaked(),
        }
    }
}

/// What decides what a unit has in view and which walls it reveals: two
/// units with the same outlook have the same squares in view.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Outlook {
    player: Option<PlayerId>,
    place: Option<Place>,
    height: i64,
    on_ground: bool,
}

type InView = BTreeMap<Outlook, Vec<SquareId>>;

/// The square of how far a unit sees. An upgrade can take a mod's absurd
/// range past what squares to a whole number: it wraps, as it always has in
/// the program that players run.
fn sight2(e: &Entity) -> i64 {
    e.stats.sight_range.wrapping_mul(e.stats.sight_range)
}

/// A unit that has a square in view.
#[derive(Clone, Copy)]
pub(crate) struct Lookout {
    x: i64,
    y: i64,
    /// The square of its sight range.
    sight2: i64,
    /// The bucket it was in when the turn began: it sees only what is in
    /// that bucket or beside it.
    bucket: (i64, i64),
}

/// The allied units that have each square in view, during one player's
/// perception update.
#[derive(Clone, Default)]
pub(crate) struct Lookouts {
    /// Whether they were found: if not, the units themselves are asked.
    found: bool,
    /// By the square's index. The lists are kept from one player to the
    /// next, so that a turn need not make them again.
    by_square: Vec<Vec<Lookout>>,
}

impl Lookouts {
    fn on(&self, s: SquareId) -> &[Lookout] {
        self.by_square.get(s.0 as usize).map_or(&[], Vec::as_slice)
    }
}

impl Lookout {
    fn sees(&self, u: &Seen) -> bool {
        square_of_distance(self.x, self.y, u.x, u.y) < self.sight2
            && self.bucket.0.abs_diff(floordiv(u.x, BUCKET_SIDE)) <= 1
            && self.bucket.1.abs_diff(floordiv(u.y, BUCKET_SIDE)) <= 1
    }
}

impl World {
    // relations

    /// `Player.is_an_enemy(o)`: the entity belongs to a player who is not an
    /// ally.
    pub(crate) fn player_is_an_enemy_of_entity(&self, p: PlayerId, e: &Entity) -> bool {
        e.player()
            .is_some_and(|op| !self.pl(p).allied.contains(&op))
    }

    /// `Player.player_is_an_enemy(other)`.
    pub fn player_is_an_enemy(&self, p: PlayerId, other: PlayerId) -> bool {
        !self.pl(p).allied.contains(&other)
    }

    /// `observe`: a visible entity revealed by its action stays perceived
    /// for 3 seconds.
    pub(crate) fn observe(&mut self, p: PlayerId, o: EntityId) {
        let e = self.e(o);
        if e.is_invisible() || e.is_cloaked() {
            return;
        }
        let t = self.time + 3000;
        self.plm(p).observed_objects.insert(o, t);
    }

    pub(crate) fn get_safest_subsquare(&self, p: PlayerId, place: SquareId) -> (i64, i64) {
        let sw = self.square_width();
        let sq = self.square(place);
        let (x, y) = (floordiv(sq.x * 3, sw), floordiv(sq.y * 3, sw));
        let mut candidates = Vec::new();
        for dx in [0, 1, -1] {
            for dy in [0, 1, -1] {
                candidates.push((x + dx, y + dy));
            }
        }
        let knowledge = self.pl(p).tactical_knowledge.as_ref();
        let threat = |k: &(i64, i64)| knowledge.map_or(0, |t| t.threat_on(*k));
        candidates.sort_by_key(threat);
        let sub = candidates[0];
        (
            floordiv(sub.0 * sw, 3) + floordiv(sw, 6),
            floordiv(sub.1 * sw, 3) + floordiv(sw, 6),
        )
    }

    /// `known_enemies`: the perceived, vulnerable enemy units on a square,
    /// found once per world time, less those that left the map since. In id
    /// order.
    pub fn known_enemies(&mut self, p: PlayerId, place: SquareId) -> &[EntityId] {
        let time = self.time;
        let cached = self.pl(p).known_enemies_cache.get(&place);
        let found = match cached.filter(|(t, _)| *t == time) {
            Some((_, list)) if list.iter().all(|&u| self.e(u).place.is_some()) => None,
            Some((_, list)) => {
                let mut list = list.clone();
                list.retain(|&u| self.e(u).place.is_some());
                Some(list)
            }
            None => {
                // The units of the players in the game who see this player as
                // an enemy, that this player perceives on the square.
                let is_known_enemy = |u: &EntityId| {
                    let e = self.e(*u);
                    e.player().is_some_and(|owner| {
                        self.players.contains(&owner)
                            && self.player_is_an_enemy(owner, p)
                            && self.pl(owner).units.contains(u)
                    }) && self.pl(p).perception.contains(u)
                        && e.stats.is_vulnerable
                        && !e.is_inside()
                };
                let objects = self.square(place).objects.iter().copied();
                let mut list: Vec<EntityId> = objects.filter(is_known_enemy).collect();
                list.sort();
                list.dedup();
                Some(list)
            }
        };
        let cached = self.plm(p).known_enemies_cache.entry(place).or_default();
        if let Some(list) = found {
            *cached = (time, list);
        }
        &cached.1
    }

    pub(crate) fn enemy_menace(&self, p: PlayerId, place: SquareId) -> i64 {
        self.pl(p).enemy_menace.get(&place).copied().unwrap_or(0)
    }

    /// The menace of the enemies a player knows on a square, and around it
    /// for ranged enemies.
    pub fn enemy_menace_on(&self, p: PlayerId, place: SquareId) -> i64 {
        self.enemy_menace(p, place)
    }

    pub fn square_is_dangerous(&self, p: PlayerId, s: SquareId) -> bool {
        self.pl(p).enemy_menace.contains_key(&s)
    }

    /// Whether the player knows of an enemy on a dangerous square. Only a
    /// computer player keeps where it knows of enemies: for any other
    /// player, no square is very dangerous.
    pub fn square_is_very_dangerous(&self, p: PlayerId, s: SquareId) -> bool {
        self.square_is_dangerous(p, s) && self.knows_enemies_on(p, s)
    }

    fn knows_enemies_on(&self, p: PlayerId, s: SquareId) -> bool {
        self.pl(p)
            .tactical_knowledge
            .as_ref()
            .is_some_and(|k| k.knows_enemies_on(s))
    }

    pub fn exit_is_very_dangerous(&self, p: PlayerId, e: EntityId) -> bool {
        let Some(os) = self.exit_other_side(e) else {
            return false;
        };
        let Some(Place::Square(s)) = self.e(os).place else {
            return false;
        };
        self.square_is_very_dangerous(p, s)
    }

    /// `is_very_dangerous` of a square or an exit. Any other target, such
    /// as a unit a moving explorer was sent to before, is not a way that
    /// leads into danger.
    pub fn is_very_dangerous(&self, p: PlayerId, t: &Target) -> bool {
        match t {
            Target::Square(s) => self.square_is_very_dangerous(p, *s),
            Target::Entity(e) if self.e(*e).is_exit() => self.exit_is_very_dangerous(p, *e),
            Target::Memory(m) if m.snapshot.is_exit() => {
                self.exit_is_very_dangerous(p, m.snapshot.id)
            }
            _ => false,
        }
    }

    /// `balance`: the menace of the player's units on the squares (and of
    /// `add`), times `mult`, divided by the enemy menace on the first
    /// square; 1000 without enemy menace.
    pub fn balance(
        &self,
        p: PlayerId,
        squares: &[Option<Place>],
        add: Option<EntityId>,
        mult: i64,
    ) -> i64 {
        let em = match squares.first() {
            Some(Some(Place::Square(s))) => self.enemy_menace(p, *s),
            _ => 0,
        };
        if em == 0 {
            return 1000;
        }
        let mut a = 0;
        for &u in &self.pl(p).units {
            let e = self.e(u);
            if squares.contains(&e.place) || Some(u) == add {
                a += e.menace();
            }
        }
        floordiv(a * mult, em)
    }

    pub(crate) fn unknown_starting_squares(&mut self, p: PlayerId) -> Vec<SquareId> {
        let result: Vec<SquareId> = self
            .map
            .starting_squares
            .iter()
            .filter_map(|n| self.square_by_name(n))
            .filter(|s| !self.pl(p).strictly_observed_before_squares.contains(s))
            .collect();
        let n = result.len();
        self.random.sample(&result, n).unwrap_or_default()
    }

    pub(crate) fn unknown_squares(&mut self, p: PlayerId) -> Vec<SquareId> {
        let result: Vec<SquareId> = (0..self.squares.len() as u32)
            .map(SquareId)
            .filter(|s| !self.pl(p).strictly_observed_before_squares.contains(s))
            .collect();
        let n = result.len();
        self.random.sample(&result, n).unwrap_or_default()
    }

    pub(crate) fn squares_to_watch(&mut self, p: PlayerId) -> Vec<SquareId> {
        let mut squares: BTreeSet<SquareId> = BTreeSet::new();
        for r in self.pl(p).memory.values() {
            let m = &r.snapshot;
            let Some(Place::Square(s)) = m.place else {
                continue;
            };
            if self.player_is_an_enemy_of_entity(p, m) {
                squares.insert(s);
                for &ex in &self.square(s).exits {
                    if let Some(os) = self.exit_other_side(ex)
                        && let Some(Place::Square(o)) = self.e(os).place
                    {
                        squares.insert(o);
                    }
                }
            } else if m.is_deposit() {
                squares.insert(s);
            }
        }
        let mut result: Vec<SquareId> = squares.into_iter().collect();
        result.sort_by(|a, b| self.square(*a).name.cmp(&self.square(*b).name));
        let n = result.len();
        self.random.sample(&result, n).unwrap_or_default()
    }

    // update

    pub(crate) fn player_update(&mut self, p: PlayerId) -> Res {
        self.update_actual_speed(p);
        self.update_storage_bonus(p);
        self.update_allied_upgrades(p)?;
        self.update_perception_and_memory(p)?;
        self.update_menace(p);
        self.update_enemy_menace_and_tactical_knowledge(p);
        self.ai_play(p)?;
        self.update_drowning(p)?;
        self.update_counterattacks(p)
    }

    pub(crate) fn player_slow_update(&mut self, p: PlayerId) -> Res {
        self.refund_projects_without_workers(p);
        self.run_triggers(p)
    }

    pub(crate) fn update_actual_speed(&mut self, p: PlayerId) {
        for u in self.pl(p).units.clone() {
            let e = self.e(u);
            let speed = e.stats.speed;
            let actual = (|| -> Option<i64> {
                let Some(Place::Square(s)) = e.place else {
                    return None;
                };
                let sq = self.square(s);
                let sot = e.type_id().map(|t| &self.rules.ty(t).speed_on_terrain)?;
                let mut actual = if let Some((_, speed)) =
                    sot.iter().find(|(terrain, _)| *terrain == sq.type_name)
                {
                    *speed
                } else if e.airground_type == AirGround::Water {
                    speed
                } else {
                    let ts = if e.airground_type == AirGround::Ground {
                        sq.terrain_speed.0
                    } else {
                        sq.terrain_speed.1
                    };
                    floordiv(speed * ts, 100)
                };
                if speed != 0 {
                    actual = actual.max(VERY_SLOW);
                }
                Some(actual)
            })()
            .unwrap_or(speed);
            if let Some(c) = self.cm(u) {
                c.actual_speed = actual;
            }
        }
        for (_, g) in self.groups.clone() {
            if g.is_empty() {
                continue;
            }
            // Only creatures join a group.
            let min = g
                .iter()
                .map(|&u| self.c(u).map_or(0, |c| c.actual_speed))
                .min()
                .expect("not empty");
            for u in g {
                if let Some(c) = self.cm(u) {
                    c.actual_speed = min;
                }
            }
        }
    }

    fn update_storage_bonus(&mut self, p: PlayerId) {
        let mut bonus = vec![0; MAX_NB_OF_RESOURCE_TYPES];
        for &u in &self.pl(p).units {
            if let Some(t) = self.e(u).type_id() {
                for (r, &b) in self.rules.ty(t).storage_bonus.iter().enumerate() {
                    if r < bonus.len() {
                        bonus[r] = bonus[r].max(b);
                    }
                }
            }
        }
        self.plm(p).storage_bonus = bonus;
    }

    fn update_allied_upgrades(&mut self, p: PlayerId) -> Res {
        for a in self.pl(p).allied.clone() {
            for (upg, _) in self.pl(a).upgrades.clone().iter() {
                while self.pl(p).upgrades.level(upg) < self.pl(a).upgrades.level(upg) {
                    self.upgrade_player(upg, p)?;
                }
            }
        }
        Ok(())
    }

    fn team_has_lost(&self, p: PlayerId) -> bool {
        self.pl(p)
            .allied
            .iter()
            .all(|&a| self.pl(a).has_been_defeated)
    }

    /// `_is_seeing`: an allied unit has the entity in sight range and its
    /// square in view. Invisible and cloaked entities must be detected; a
    /// remembered copy never is.
    fn is_seeing(&mut self, p: PlayerId, u: Seen, is_copy: bool) -> Res<bool> {
        if u.hidden && (is_copy || !self.pl(p).detected_units.contains(&u.id)) {
            return Ok(false);
        }
        // An interior is never among the observed squares.
        let square = u.place.and_then(Place::square);
        if self.lookouts.found {
            return Ok(square.is_some_and(|s| self.lookouts.on(s).iter().any(|l| l.sees(&u))));
        }
        for avp in self.pl(p).allied.clone() {
            for avu in self.potential_neighbors(avp, u.x, u.y) {
                let a = self.e(avu);
                if square_of_distance(a.x, a.y, u.x, u.y) < sight2(a) {
                    let observed = self.get_observed_squares(avu, false)?;
                    if square.is_some_and(|s| observed.contains(&s)) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Whether it is known already that no allied unit sees anything on the
    /// square, or in no square.
    fn nobody_sees(&self, square: Option<SquareId>) -> bool {
        self.lookouts.found && square.is_none_or(|s| self.lookouts.on(s).is_empty())
    }

    /// Finds the allied units that have each square in view, for
    /// [`World::is_seeing`] to ask of one square instead of every allied
    /// unit around. `in_view` holds what the units already asked have in
    /// view.
    ///
    /// Asking a unit what it has in view reveals the walls beside it. What
    /// a unit in `in_view` revealed stands for every unit with the same
    /// [`Outlook`]. If a wall is beside a unit that nothing there stands
    /// for, the lookouts are not found: each question must ask the units
    /// themselves, since only the units asked reveal it.
    fn find_lookouts(&mut self, p: PlayerId, mut in_view: InView) -> Res {
        self.lookouts.found = false;
        let n = self.squares.len();
        let by_square = &mut self.lookouts.by_square;
        by_square.iter_mut().for_each(Vec::clear);
        by_square.resize_with(n, Vec::new);
        for a in self.pl(p).allied.clone() {
            for (bucket, units) in self.pl(a).buckets.clone() {
                for u in units {
                    let e = self.e(u);
                    let Some(Place::Square(s)) = e.place else {
                        continue;
                    };
                    let lookout = Lookout {
                        x: e.x,
                        y: e.y,
                        sight2: sight2(e),
                        bucket,
                    };
                    let outlook = self.outlook(e)?;
                    let known = outlook.as_ref().and_then(|o| in_view.get(o));
                    let squares = if let Some(squares) = known {
                        squares.clone()
                    } else {
                        if e.airground_type == AirGround::Ground && self.is_beside_a_wall(s) {
                            return Ok(());
                        }
                        let squares = self.get_observed_squares(u, false)?;
                        if let Some(o) = outlook {
                            in_view.insert(o, squares.clone());
                        }
                        squares
                    };
                    for s in squares {
                        if let Some(l) = self.lookouts.by_square.get_mut(s.0 as usize) {
                            l.push(lookout);
                        }
                    }
                }
            }
        }
        self.lookouts.found = true;
        Ok(())
    }

    /// `None` for a unit with an imperative order that aims at something
    /// that closes an exit: if the order is `go`, that is its enemy even if
    /// it is its own side's gate, which lets the other units of its player
    /// through. This is a precaution: an imperative `go` toward a unit is
    /// taken as `attack` (see [`World::imperative_go`]).
    fn outlook(&self, e: &Entity) -> Res<Option<Outlook>> {
        let first = e.orders().first().filter(|o| o.is_imperative);
        let aims_at_a_wall = matches!(first.and_then(|o| o.target()), Some(Target::Entity(t))
            if self.e(*t).blocked_exit().is_some());
        Ok(if aims_at_a_wall {
            None
        } else {
            Some(Outlook {
                player: e.player(),
                place: e.place,
                height: self.height_of(e)?,
                on_ground: e.airground_type == AirGround::Ground,
            })
        })
    }

    /// Whether something closes an exit of the square, on either side.
    fn is_beside_a_wall(&self, s: SquareId) -> bool {
        let exits = &self.square(s).exits;
        exits
            .iter()
            .any(|&x| self.exit_blockers(x).next().is_some())
    }

    pub(crate) fn update_perception_and_memory(&mut self, p: PlayerId) -> Res {
        let previous = self.pl(p).perception.clone();
        // Nothing moves during this update, so the squares a unit observes
        // are computed once; repeating the computation would only reveal the
        // same wall blockers again until the same time.
        self.observed_cache = Some(BTreeMap::new());
        let result = self
            .update_perception(p)
            .and_then(|()| self.update_memory(p, &previous));
        self.observed_cache = None;
        self.lookouts.found = false;
        result
    }

    pub(crate) fn update_perception(&mut self, p: PlayerId) -> Res {
        if self.pl(p).cheatmode || self.team_has_lost(p) {
            let all: BTreeSet<SquareId> = (0..self.squares.len() as u32).map(SquareId).collect();
            let mut perception = BTreeSet::new();
            for s in &self.squares {
                perception.extend(s.objects.iter().copied());
            }
            let pl = self.plm(p);
            pl.observed_squares = all;
            pl.partly_observed_squares.clear();
            pl.perception = perception;
            return Ok(());
        }
        let mut perception: BTreeSet<EntityId> = BTreeSet::new();
        let mut observed: BTreeSet<SquareId> = BTreeSet::new();
        let mut partially: BTreeSet<SquareId> = BTreeSet::new();
        let mut in_view = InView::new();
        let sw = self.square_width();
        for ap in self.pl(p).allied.clone() {
            let mut done: Vec<(bool, bool, i64, Option<Place>)> = Vec::new();
            for u in self.pl(ap).units.clone() {
                let e = self.e(u);
                let k = (
                    e.is_inside(),
                    e.stats.sight_range < sw,
                    self.height_of(e)?,
                    e.place,
                );
                if done.contains(&k) {
                    continue;
                }
                observed.extend(self.get_observed_squares(u, true)?);
                let squares = self.get_observed_squares(u, false)?;
                partially.extend(squares.iter().copied());
                if let Some(o) = self.outlook(self.e(u))? {
                    in_view.insert(o, squares);
                }
                done.push(k);
            }
        }
        self.find_lookouts(p, in_view)?;
        let partially: BTreeSet<SquareId> = partially.difference(&observed).copied().collect();
        {
            let pl = self.plm(p);
            pl.observed_before_squares.extend(partially.iter().copied());
            pl.strictly_observed_before_squares
                .extend(observed.iter().copied());
            pl.partly_observed_squares = partially.clone();
        }
        for &s in &observed {
            for &o in &self.square(s).objects {
                if self.e(o).player().is_none() {
                    perception.insert(o);
                }
            }
        }
        for &s in &partially {
            for o in self.square(s).objects.clone() {
                if self.e(o).player().is_none() {
                    let seen = Seen::of(self.e(o));
                    if self.is_seeing(p, seen, false)? {
                        perception.insert(o);
                    } else {
                        self.memorize(p, o);
                    }
                }
            }
        }
        for ap in self.pl(p).allied.clone() {
            let keys: Vec<EntityId> = self.pl(ap).observed_objects.keys().copied().collect();
            for o in keys {
                let until = self.pl(ap).observed_objects[&o];
                if until < self.time || self.e(o).place.is_none() {
                    self.plm(ap).observed_objects.remove(&o);
                }
            }
            perception.extend(self.pl(ap).observed_objects.keys().copied());
        }
        for op in self.players.clone() {
            if self.pl(p).allied.contains(&op) {
                perception.extend(self.pl(op).units.iter().copied());
            } else {
                for u in self.pl(op).units.clone() {
                    let seen = Seen::of(self.e(u));
                    if self.is_seeing(p, seen, false)? {
                        perception.insert(u);
                    }
                }
            }
        }
        let units: BTreeSet<EntityId> = self.pl(p).units.iter().copied().collect();
        perception.retain(|o| !(self.e(*o).is_inside() && !units.contains(o)));
        let pl = self.plm(p);
        pl.perception = perception;
        pl.observed_squares = observed;
        Ok(())
    }

    fn update_memory(&mut self, p: PlayerId, previous: &BTreeSet<EntityId>) -> Res {
        let observed = self.pl(p).observed_squares.clone();
        self.plm(p).observed_before_squares.extend(observed);
        let duration = self.pl(p).memory_duration();
        let mut forgotten = Vec::new();
        let mut in_doubt = Vec::new();
        // All three are in id order.
        let mut perceived = self.pl(p).perception.iter().peekable();
        let mut left = self.left_the_map.iter().peekable();
        for (id, r) in &self.pl(p).memory {
            while perceived.next_if(|&o| o < id).is_some() {}
            while left.next_if(|&o| o < id).is_some() {}
            if perceived.peek() == Some(&id)
                || (left.peek() == Some(&id) && self.e(*id).place.is_none())
                || (!r.is_scenery
                    && r.time_stamp + duration < self.time
                    && self.e(*id).stats.speed != 0)
            {
                forgotten.push(*id);
            } else if !self.nobody_sees(r.square) {
                in_doubt.push(Seen::of(&r.snapshot));
            }
        }
        for u in in_doubt {
            if self.is_seeing(p, u, true)? {
                forgotten.push(u.id);
            }
        }
        for id in forgotten {
            self.plm(p).memory.remove(&id);
        }
        let gone: Vec<EntityId> = previous
            .difference(&self.pl(p).perception)
            .copied()
            .collect();
        for o in gone {
            let e = self.e(o);
            if e.is_invisible() || e.is_cloaked() {
                continue;
            }
            if e.place.is_some() {
                self.memorize(p, o);
            }
        }
        Ok(())
    }

    fn memorize(&mut self, p: PlayerId, o: EntityId) {
        let time = self.time;
        if let Some(r) = self.plm(p).memory.get_mut(&o) {
            r.time_stamp = time;
            return;
        }
        let snapshot = Arc::new(self.e(o).clone());
        self.plm(p)
            .memory
            .insert(o, Remembrance::new(time, snapshot));
    }

    /// Whether the player remembers the entity.
    pub fn remembers(&self, p: PlayerId, o: EntityId) -> bool {
        self.pl(p).memory.contains_key(&o)
    }

    fn update_menace(&mut self, p: PlayerId) {
        let m = self
            .pl(p)
            .units
            .iter()
            .map(|&u| self.e(u))
            .filter(|e| e.stats.speed > 0 && e.class() == EntityClass::Soldier)
            .map(Entity::menace)
            .sum();
        self.plm(p).menace = m;
    }

    /// Finds again, from what the player perceives and remembers, the
    /// enemy menace by square, and for a computer player the places of its
    /// tactical knowledge.
    pub(crate) fn update_enemy_menace_and_tactical_knowledge(&mut self, p: PlayerId) {
        let mut menace: BTreeMap<SquareId, i64> = BTreeMap::new();
        let mut presence: Vec<SquareId> = Vec::new();
        let mut corpses = BTreeSet::new();
        let mut friends = BTreeSet::new();
        let mut cataclysmic = BTreeSet::new();
        let allied = self.pl(p).allied.clone();
        // Both in id order.
        let perceived = self.pl(p).perception.iter().map(|&o| self.e(o));
        let remembered = self.pl(p).memory.values();
        // Scenery changes nothing here.
        let remembered = remembered.filter(|r| !r.is_scenery).map(|r| &*r.snapshot);
        let entities = perceived.chain(remembered);
        for o in entities {
            let Some(Place::Square(place)) = o.place else {
                continue;
            };
            if self.player_is_an_enemy_of_entity(p, o) {
                let m = o.menace();
                if let Some(v) = menace.get_mut(&place) {
                    *v += m;
                } else {
                    menace.insert(place, m);
                    presence.push(place);
                }
                if !o.is_melee() {
                    for &n in &self.square(place).neighbors {
                        *menace.entry(n).or_insert(0) += floordiv(m, 10);
                    }
                }
            } else if o.is_corpse() {
                corpses.insert(place);
            } else if o.player().is_some_and(|op| allied.contains(&op)) && o.stats.is_vulnerable {
                friends.insert(place);
            }
            if o.time_limit().is_some_and(|t| t != 0) && o.stats.harm_level != 0 {
                cataclysmic.insert(place);
            }
        }
        let pl = self.plm(p);
        pl.enemy_menace = menace;
        if let Some(k) = &mut pl.tactical_knowledge {
            k.set_places(presence, corpses, friends, cataclysmic);
        }
    }

    fn update_drowning(&mut self, p: PlayerId) -> Res {
        for u in self.pl(p).units.clone() {
            let e = self.e(u);
            let on_ground = match e.place {
                Some(Place::Square(s)) => self.square(s).is_ground,
                _ => true,
            };
            if e.stats.is_vulnerable && e.airground_type == AirGround::Ground && !on_ground {
                self.die(u, None)?;
            }
        }
        Ok(())
    }

    pub(crate) fn update_counterattacks(&mut self, p: PlayerId) -> Res {
        let places = std::mem::take(&mut self.plm(p).counterattack_places);
        let mut nearby: BTreeMap<SquareId, SquareId> = BTreeMap::new();
        for &ap in &places {
            for &n in &self.square(ap).neighbors {
                if !places.contains(&n) {
                    nearby.insert(n, ap);
                }
            }
        }
        for u in self.pl(p).units.clone() {
            if let Some(Place::Square(s)) = self.e(u).place
                && let Some(&ap) = nearby.get(&s)
            {
                self.counterattack(u, ap)?;
            }
        }
        Ok(())
    }

    /// `on_unit_attacked`: humans and random computers prepare
    /// counterattacks; scripted computers let their AI react.
    pub(crate) fn on_unit_attacked(&mut self, p: PlayerId, unit: EntityId, attacker: EntityId) {
        if matches!(self.pl(p).kind, PlayerKind::Computer { .. }) {
            self.computer_on_unit_attacked(p, unit, attacker);
            return;
        }
        if self.pl(p).perception.contains(&attacker)
            && let Some(Place::Square(s)) = self.e(attacker).place
            && !self.pl(p).counterattack_places.contains(&s)
        {
            self.plm(p).counterattack_places.push(s);
        }
    }

    /// The squares where units of the player will counterattack at the next
    /// update.
    pub fn counterattack_places(&self, p: PlayerId) -> &[SquareId] {
        &self.pl(p).counterattack_places
    }

    /// `time_has_come` of a computer player, for `wait` orders. A player
    /// without a script, to whom only a map's trigger can give `wait`,
    /// never gives the signal: the unit waits.
    pub(crate) fn time_has_come(&mut self, p: PlayerId, target: Option<&Target>) -> bool {
        if !matches!(self.pl(p).kind, PlayerKind::Computer { .. }) {
            return false;
        }
        let Some(Target::Square(s)) = target else {
            return false;
        };
        if self
            .pl(p)
            .tactical_knowledge
            .as_ref()
            .is_some_and(|k| k.is_cataclysmic(*s))
        {
            return false;
        }
        self.computer_time_has_come(p, *s)
    }

    // lookups

    /// `has`: an upgrade, or a unit of the class or derived from it.
    pub fn has(&self, p: PlayerId, class: ClassId) -> bool {
        questions::has(self, self.facts(p), class)
    }

    /// What a target means to a player now: a subsquare, a square, a
    /// perceived entity, or a remembered one. A point outside its square
    /// means nothing: the interface sends the center of a subsquare.
    pub(crate) fn resolve_target(&self, p: PlayerId, t: &TargetRef) -> Option<Target> {
        match *t {
            TargetRef::Square(s) | TargetRef::SquareNamed(s) => Some(Target::Square(s)),
            TargetRef::Point { square, x, y } => {
                self.square(square)
                    .contains(x, y)
                    .then_some(Target::Zoom(ZoomTarget {
                        place: square,
                        x,
                        y,
                        given: true,
                    }))
            }
            TargetRef::Entity(id) => {
                if let Some(s) = self.square_by_obj_id(id.0) {
                    return Some(Target::Square(s));
                }
                if let Some(e) = self.entity(id)
                    && e.place.is_some()
                    && self.pl(p).perception.contains(&id)
                {
                    return Some(Target::Entity(id));
                }
                self.pl(p).memory.get(&id).map(|r| {
                    Target::Memory(MemoryRef {
                        owner: p,
                        snapshot: r.snapshot.clone(),
                    })
                })
            }
            TargetRef::Nothing => None,
        }
    }

    /// `updated_target`: the target if still perceived or remembered, else
    /// what its id means now.
    pub(crate) fn updated_target(&self, p: PlayerId, t: &Target) -> Res<Option<Target>> {
        match t {
            Target::Zoom(_) | Target::Square(_) => return Ok(Some(t.clone())),
            Target::Entity(id) => {
                if self.pl(p).perception.contains(id) && self.e(*id).place.is_some() {
                    return Ok(Some(t.clone()));
                }
            }
            Target::Memory(m) => {
                if m.owner == p && self.memory_is_current(m) && m.snapshot.place.is_some() {
                    return Ok(Some(t.clone()));
                }
            }
            Target::Xy(..) => return Err(Invariant::OrderAimsAtCoordinates.into()),
        }
        let id = t.entity_id().expect("an entity");
        Ok(self.resolve_target(p, &TargetRef::Entity(id)))
    }

    // resources

    pub(crate) fn pay(&mut self, p: PlayerId, cost: &[i64]) {
        let r = &mut self.plm(p).resources;
        for (i, &c) in cost.iter().enumerate() {
            if let Some(x) = r.get_mut(i) {
                *x -= c;
            }
        }
    }

    pub(crate) fn unpay(&mut self, p: PlayerId, cost: &[i64]) {
        let neg: Vec<i64> = cost.iter().map(|c| -c).collect();
        self.pay(p, &neg);
    }

    /// `store`: adds a gathered quantity, with the storage bonus, at the
    /// player's income.
    pub(crate) fn store(&mut self, p: PlayerId, resource: i64, qty: i64) {
        let r = resource as usize;
        let bonus = self.pl(p).storage_bonus.get(r).copied().unwrap_or(0);
        let pl = self.plm(p);
        let qty = pl.controller.income.of(qty + bonus);
        if let Some(x) = pl.resources.get_mut(r) {
            *x += qty;
        }
        pl.stats
            .add(StatEvent::Gathered, StatTarget::Resource(r), qty);
    }

    /// Pays `cost` for `purpose`, by the order `payer`, unless the player
    /// has already paid for it.
    pub(crate) fn reserve(&mut self, p: PlayerId, purpose: Purpose, payer: u64, cost: Vec<i64>) {
        let pl = self.plm(p);
        pl.ledger.reserve(&mut pl.resources, purpose, payer, cost);
    }

    /// Gives back what the player paid for `purpose`, if it still holds it.
    pub(crate) fn refund(&mut self, p: PlayerId, purpose: &Purpose) {
        let pl = self.plm(p);
        pl.ledger.refund(&mut pl.resources, purpose);
    }

    /// Refunds each building project that no queued `build` order of the
    /// player holds any more. The payment follows the target of the order
    /// that made it (see [`crate::ledger::Ledger::follow`]).
    fn refund_projects_without_workers(&mut self, p: PlayerId) {
        let projects: Vec<Project> = self.pl(p).ledger.projects().collect();
        for project in projects {
            let worker = self.pl(p).units.iter().any(|&u| {
                self.e(u)
                    .orders()
                    .iter()
                    .any(|o| o.project() == Some(project))
            });
            if !worker {
                self.refund(p, &Purpose::Building(project));
            }
        }
    }

    /// `future_count`: units of a type, building sites for it, and units
    /// being trained or upgraded to it.
    pub fn future_count(&self, p: PlayerId, t: TypeId) -> i64 {
        questions::future_count(self, self.facts(p), t)
    }

    /// `check_count_limit`: whether the player may have one more of the
    /// type.
    pub fn check_count_limit(&self, p: PlayerId, t: TypeId) -> bool {
        questions::check_count_limit(self, self.facts(p), t)
    }

    /// `nearest_warehouse`: the allied unit storing the resource with the
    /// shortest path from `place`; one without path comes last.
    pub fn nearest_warehouse(
        &mut self,
        p: PlayerId,
        place: Place,
        resource_type: i64,
        include_building_sites: bool,
    ) -> Res<Option<EntityId>> {
        // The place is a gatherer's, which takes no order inside, or a
        // deposit's.
        let Place::Square(start) = place else {
            return Err(Invariant::ActingInside.into());
        };
        let mut warehouses: Vec<(i64, EntityId)> = Vec::new();
        for a in self.pl(p).allied.clone() {
            for u in self.pl(a).units.clone() {
                let e = self.e(u);
                let stores = e.type_id().is_some_and(|t| {
                    self.rules
                        .ty(t)
                        .storable_resource_types
                        .contains(&resource_type)
                });
                let site_stores = include_building_sites
                    && e.site().is_some_and(|s| {
                        self.rules
                            .ty(s.building_type)
                            .storable_resource_types
                            .contains(&resource_type)
                    });
                if stores || site_stores {
                    // A mod's unit that stores may be inside a transport,
                    // where nobody can bring it anything.
                    let Some(Place::Square(s)) = e.place else {
                        continue;
                    };
                    let d = self.shortest_path_distance_to(
                        start,
                        s,
                        Some(p),
                        AirGround::Ground,
                        false,
                    )?;
                    if d == 0 {
                        return Ok(Some(u));
                    }
                    warehouses.push((d, u));
                }
            }
        }
        warehouses.sort();
        Ok(warehouses.first().map(|w| w.1))
    }

    /// Distance used when no path exists.
    pub fn no_path() -> i64 {
        INF
    }

    // victory and defeat

    pub(crate) fn send_voice_important(&mut self, p: PlayerId, m: Msg) {
        self.push(p, Event::VoiceImportant(m));
    }

    fn broadcast_to_others_only(&mut self, p: PlayerId, m: &Msg) {
        for op in self.players.clone() {
            if op != p {
                self.send_voice_important(op, m.clone());
            }
        }
    }

    /// `quit_game`: the player leaves; its units disappear.
    pub fn quit_game(&mut self, p: PlayerId) {
        self.push(p, Event::Quit);
        if self.true_players().contains(&p) {
            let mut m = self.pl(p).name();
            m.extend(msg(Phrase::HasJustQuitGame));
            self.broadcast_to_others_only(p, &m);
        }
        for u in self.pl(p).units.clone() {
            self.delete(u);
        }
        match self.players.iter().position(|&x| x == p) {
            Some(i) => {
                self.players.remove(i);
                self.ex_players.push(p);
            }
            None => self.warn(format!("{} quits a game it is not in", self.who(p))),
        }
    }

    /// `defeat`: the player loses its units, then watches or leaves.
    pub fn defeat(&mut self, p: PlayerId, force_quit: bool) {
        let time = self.time;
        self.plm(p).has_been_defeated = true;
        self.plm(p).stats.freeze(time);
        if self.true_players().contains(&p) {
            let mut m = self.pl(p).name();
            m.extend(msg(Phrase::HasBeenDefeated));
            self.broadcast_to_others_only(p, &m);
        }
        for u in self.pl(p).units.clone() {
            self.delete(u);
        }
        if force_quit {
            self.quit_game(p);
        } else if self.pl(p).observer_if_defeated && !self.true_playing_players().is_empty() {
            let mut m = msg(Phrase::YouHaveBeenDefeated);
            if self.at_least_two_camps() {
                m.extend(msg(Phrase::YouAreNowInObserverMode));
            }
            self.send_voice_important(p, m);
        } else {
            self.quit_game(p);
        }
    }

    /// `victory`: the player and its allies win; the others lose.
    pub fn victory(&mut self, p: PlayerId) {
        let time = self.time;
        // A loser who quits leaves the list, so walk a copy.
        for op in self.players.clone() {
            if self.pl(op).is_playing() {
                if self.pl(p).allied.contains(&op) {
                    self.plm(op).has_victory = true;
                    self.plm(op).stats.freeze(time);
                } else {
                    self.defeat(op, false);
                }
            }
        }
    }

    // creation

    /// `add_unit` of a starting unit: on a meadow if it needs one.
    pub(crate) fn add_start_unit(&mut self, p: PlayerId, type_name: &str, place: SquareId) {
        let Some(tid) = self.rules.type_id(type_name) else {
            return;
        };
        let t = self.rules.ty(tid).clone();
        if t.entity_class().is_none_or(|c| c == EntityClass::Deposit) {
            self.warn(format!("couldn't create an initial unit: {type_name}"));
            return;
        }
        let (x, y, land) = self.find_and_remove_meadow(place, t.stats.is_buildable_anywhere);
        let Some((x, y)) = self.find_free_space(place, t.airground_type, x, y) else {
            return;
        };
        if let Ok(u) = self.create_creature(tid, Some(p), Place::Square(place), x, y)
            && let Some(c) = self.cm(u)
        {
            c.building_land = land;
        }
    }

    /// The menace of a player's mobile soldiers.
    pub fn player_menace(&self, p: PlayerId) -> i64 {
        self.pl(p).menace
    }

    /// Whether `o` is an enemy of the player.
    pub fn is_enemy_entity(&self, p: PlayerId, o: EntityId) -> bool {
        self.player_is_an_enemy_of_entity(p, self.e(o))
    }
}

#[cfg(test)]
mod tests;
