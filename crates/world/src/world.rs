//! The world: the arena of squares, entities and players, and the update
//! loop (`world.py`).

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::abort::{Abort, Res};
use crate::ai::Skill;
use crate::collision::CollisionMatrix;
use crate::command::Command;
use crate::entity::{
    Action, ActionKind, COLLISION_RADIUS, Creature, Entity, EntityId, Kind, MemoryRef, Names,
    Place, PlayerId, SquareId, Target, hash_apart,
};
use crate::events::{EntityEvent, Event};
use crate::known::KnownEntity;
use crate::map::MapDef;
use crate::pathfinding::{Graphs, PathCache};
use crate::player::{EndOfTurn, Player};
use crate::pyrandom::PyRandom;
use crate::rules::{AiScripts, AirGround, HarmTarget, Rules, TypeId, VIRTUAL_TIME_INTERVAL};
use crate::square::Square;

/// `float("inf")` for path distances.
pub const INF: i64 = i64::MAX;

/// The food limit when the map does not set one.
pub const GLOBAL_FOOD_LIMIT: i64 = 80;

/// There is no free space for an entity where it should appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotEnoughSpace;

/// A default trigger of a game type: owners (`players`, `computers`,
/// `all`, `player1`...), condition and action.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DefaultTrigger {
    pub owners: String,
    pub condition: Vec<String>,
    pub action: Vec<String>,
}

/// The default triggers of multiplayer and training games: a player wins
/// when no enemy player is left and loses with its last building; a
/// computer loses with its last unit.
pub fn multiplayer_default_triggers() -> Vec<DefaultTrigger> {
    let t = |o: &str, c: &str, a: &str| DefaultTrigger {
        owners: o.into(),
        condition: vec![c.into()],
        action: vec![a.into()],
    };
    vec![
        t("players", "no_enemy_player_left", "victory"),
        t("players", "no_building_left", "defeat"),
        t("computers", "no_unit_left", "defeat"),
    ]
}

/// What the target of a reference is placed on, as `target.place` in the
/// original: a square is placed in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TPlace {
    Nowhere,
    World,
    At(Place),
}

/// The entities a world stores, in id order, and where each one is. An id
/// is given once, by [`World::get_next_id`], so a new entity always comes
/// last; an id that named an entity which is no longer stored names
/// nothing, for ever.
#[derive(Clone, Default)]
struct Entities {
    /// The entities, in increasing order of id.
    slots: Vec<Entity>,
    /// For each id, the position of its entity in `slots`, or [`NO_SLOT`]
    /// for an id that names no entity stored: one freed, or a square's or
    /// a player's. It keeps a place for every id up to the greatest given
    /// to an entity, 4 bytes each, since an id is never given again: 16
    /// computers on js13 give about 4,600 ids in 20 minutes, some 55 kB an
    /// hour.
    index: Vec<u32>,
}

/// The place in [`Entities::index`] of an id that names no entity stored.
const NO_SLOT: u32 = u32::MAX;

impl Entities {
    /// The position in `slots` of the entity with this id.
    fn slot(&self, id: EntityId) -> Option<usize> {
        let &i = self.index.get(id.0 as usize)?;
        (i != NO_SLOT).then_some(i as usize)
    }

    fn get(&self, id: EntityId) -> Option<&Entity> {
        self.slot(id).and_then(|i| self.slots.get(i))
    }

    fn get_mut(&mut self, id: EntityId) -> Option<&mut Entity> {
        self.slot(id).and_then(|i| self.slots.get_mut(i))
    }

    /// Stores an entity under its id. A new id is greater than every id
    /// given before, so the entity goes last.
    fn insert(&mut self, e: Entity) {
        let id = e.id;
        if let Some(i) = self.slot(id) {
            if let Some(slot) = self.slots.get_mut(i) {
                *slot = e;
            }
            return;
        }
        let at = id.0 as usize;
        if self.index.len() <= at {
            self.index.resize(at + 1, NO_SLOT);
        }
        if self.slots.last().is_none_or(|last| last.id < id) {
            let i = self.slots.len() as u32;
            if let Some(x) = self.index.get_mut(at) {
                *x = i;
            }
            self.slots.push(e);
        } else {
            let i = self.slots.partition_point(|s| s.id < id);
            self.slots.insert(i, e);
            self.reindex();
        }
    }

    /// Frees the entities whose ids `gone` holds.
    fn free(&mut self, gone: &BTreeSet<EntityId>) {
        if gone.is_empty() {
            return;
        }
        self.slots.retain(|e| !gone.contains(&e.id));
        self.reindex();
    }

    /// Makes `index` give the position of every entity in `slots` again.
    fn reindex(&mut self) {
        self.index.fill(NO_SLOT);
        for (i, e) in self.slots.iter().enumerate() {
            if let Some(x) = self.index.get_mut(e.id.0 as usize) {
                *x = i as u32;
            }
        }
    }

    fn iter(&self) -> impl Iterator<Item = &Entity> {
        self.slots.iter()
    }
}

/// The entities stored, in id order; the index follows from them.
impl Hash for Entities {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.slots.hash(state);
    }
}

/// The entities found named during [`World::named_among`], among those
/// that left the map.
struct Marker<'a> {
    left: &'a BTreeSet<EntityId>,
    named: BTreeSet<EntityId>,
    /// Named, and what they hold not yet walked.
    to_walk: Vec<EntityId>,
}

impl Marker<'_> {
    fn name(&mut self, id: EntityId) {
        if self.left.contains(&id) && self.named.insert(id) {
            self.to_walk.push(id);
        }
    }
}

/// The game world. A clone plays on as the original would, apart from it:
/// they share only what no turn changes.
#[derive(Clone)]
pub struct World {
    /// The rules of this game. Tests change them; a game does not.
    pub rules: Arc<Rules>,
    pub ai_scripts: Arc<AiScripts>,
    pub(crate) default_triggers: Vec<DefaultTrigger>,
    pub seed: i64,
    /// Whether `toggle_cheatmode` and `cmd` commands run. Off by default:
    /// the world ignores them, with a warning.
    pub allow_cheatmode: bool,
    /// The level of the computers that the map makes, as in a campaign
    /// mission.
    pub computer_skill: Skill,
    /// The world's own id: 1.
    pub id: u32,
    next_id: u32,
    next_order_id: u64,
    next_order_uid: u64,
    current_player_number: u32,
    pub random: PyRandom,
    /// World time in milliseconds.
    pub time: i64,
    pub squares: Vec<Square>,
    pub(crate) grid_names: BTreeMap<String, SquareId>,
    pub(crate) grid_xy: BTreeMap<(i64, i64), SquareId>,
    pub(crate) square_by_obj: BTreeMap<u32, SquareId>,
    entities: Entities,
    /// Entities that left the map since the last turn began, or were kept
    /// then because something named them: what the next turn may free.
    left_the_map: BTreeSet<EntityId>,
    pub(crate) active_objects: Vec<EntityId>,
    players_arena: Vec<Player>,
    /// The players still in the game, in creation order.
    pub players: Vec<PlayerId>,
    /// The players who left.
    pub ex_players: Vec<PlayerId>,
    harm_target_types: BTreeMap<(TypeId, TypeId), bool>,
    /// The map definition as parsed.
    pub map: Arc<MapDef>,
    pub(crate) collision_ground: CollisionMatrix,
    pub(crate) collision_air: CollisionMatrix,
    pub(crate) graphs: Graphs,
    pub(crate) path_cache: PathCache,
    /// The squares each unit observes, during one player's perception update.
    pub(crate) observed_cache: Option<BTreeMap<(EntityId, bool), Vec<SquareId>>>,
    previous_slow_update: i64,
    /// Groups joined with `join_group`, shared by all players as in the
    /// original (where the dict is a class attribute).
    pub groups: Vec<(String, Vec<EntityId>)>,
    pending_commands: Vec<(PlayerId, Command)>,
    warnings: Vec<String>,
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "World({})", self.seed)
    }
}

/// The state that a later turn depends on. The rules, the AI scripts and
/// the map are the same for a whole game and are compared when players
/// join; the indexes and caches are derived from the rest; the commands
/// waiting and the warnings belong to one machine.
impl Hash for World {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let World {
            rules: _,
            ai_scripts: _,
            default_triggers,
            seed,
            allow_cheatmode,
            computer_skill,
            id,
            next_id,
            next_order_id,
            next_order_uid,
            current_player_number,
            random,
            time,
            squares,
            grid_names: _,
            grid_xy: _,
            square_by_obj: _,
            entities,
            left_the_map: _,
            active_objects,
            players_arena,
            players,
            ex_players,
            harm_target_types: _,
            map: _,
            collision_ground,
            collision_air,
            graphs: _,
            path_cache: _,
            observed_cache: _,
            previous_slow_update,
            groups,
            pending_commands: _,
            warnings: _,
        } = self;
        default_triggers.hash(state);
        seed.hash(state);
        allow_cheatmode.hash(state);
        computer_skill.hash(state);
        id.hash(state);
        next_id.hash(state);
        next_order_id.hash(state);
        next_order_uid.hash(state);
        current_player_number.hash(state);
        random.hash(state);
        time.hash(state);
        squares.hash(state);
        entities.hash(state);
        active_objects.hash(state);
        players_arena.hash(state);
        players.hash(state);
        ex_players.hash(state);
        collision_ground.hash(state);
        collision_air.hash(state);
        previous_slow_update.hash(state);
        groups.hash(state);
    }
}

impl World {
    /// Shares what no turn changes with `other`, a world built from the
    /// same setup, as a clone of it would.
    pub(crate) fn share_with(&mut self, other: &World) {
        self.rules = Arc::clone(&other.rules);
        self.ai_scripts = Arc::clone(&other.ai_scripts);
        self.map = Arc::clone(&other.map);
    }

    /// The bytes a clone of this world takes, at most or nearly: its
    /// longest lists as stored, and the bytes that the hash of everything
    /// a clone does not share takes in, with each remembered entity once.
    pub(crate) fn copy_size(&self) -> u64 {
        /// A list's pointer, length and capacity, and the least that is
        /// allocated for what it holds.
        const LIST: u64 = 24 + 32;
        #[derive(Default)]
        struct Count(u64);
        impl Hasher for Count {
            fn write(&mut self, bytes: &[u8]) {
                self.0 = self.0.saturating_add(bytes.len() as u64);
            }
            // A list or a map gives its length, and a string ends with this
            // byte. Each has an allocation of its own.
            fn write_usize(&mut self, _: usize) {
                self.0 = self.0.saturating_add(LIST);
            }
            fn write_u8(&mut self, byte: u8) {
                self.0 = self.0.saturating_add(if byte == 0xff { LIST } else { 1 });
            }
            // What kind an enum is, which is no length.
            fn write_isize(&mut self, _: isize) {
                self.0 = self.0.saturating_add(8);
            }
            fn finish(&self) -> u64 {
                self.0
            }
        }
        let lists = [
            size_of_val(self.entities.slots.as_slice()),
            size_of_val(self.squares.as_slice()),
            size_of_val(self.players_arena.as_slice()),
        ];
        let mut count = Count(lists.iter().fold(0, |sum, &n| sum.saturating_add(n as u64)));
        let mut remembered = hash_apart(self, &mut count);
        let mut counted = BTreeSet::new();
        while let Some(e) = remembered.pop() {
            if counted.insert(Arc::as_ptr(&e)) {
                remembered.extend(hash_apart(&*e, &mut count));
            }
        }
        // What the hash of a world leaves out, and a large map, or a long
        // or hostile game, can make large.
        self.grid_names.hash(&mut count);
        self.grid_xy.hash(&mut count);
        self.square_by_obj.hash(&mut count);
        self.entities.index.hash(&mut count);
        self.harm_target_types.hash(&mut count);
        self.graphs.hash(&mut count);
        self.path_cache.hash(&mut count);
        // A hash set has room for more than twice the cells hashed above.
        let cells = self.collision_ground.len() + self.collision_air.len();
        count.0.saturating_add(24 * cells as u64)
    }
}

// Slices of integers hash as their bytes in memory, which the hasher
// cannot reorder.
#[cfg(not(target_endian = "little"))]
compile_error!("the digest of a world assumes a little-endian machine");

/// FNV-1a 64, with every integer written in little-endian and `usize` and
/// `isize` written as 64 bits, so that the result is the same on every
/// little-endian machine. The digest of the `truth` feature.
#[cfg(feature = "truth")]
#[derive(Debug)]
pub(crate) struct Fnv1a(u64);

#[cfg(feature = "truth")]
impl Default for Fnv1a {
    fn default() -> Self {
        Fnv1a(0xcbf2_9ce4_8422_2325)
    }
}

#[cfg(feature = "truth")]
impl Hasher for Fnv1a {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn write_u8(&mut self, i: u8) {
        self.write(&[i]);
    }

    fn write_u16(&mut self, i: u16) {
        self.write(&i.to_le_bytes());
    }

    fn write_u32(&mut self, i: u32) {
        self.write(&i.to_le_bytes());
    }

    fn write_u64(&mut self, i: u64) {
        self.write(&i.to_le_bytes());
    }

    fn write_u128(&mut self, i: u128) {
        self.write(&i.to_le_bytes());
    }

    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    fn write_i8(&mut self, i: i8) {
        self.write_u8(i as u8);
    }

    fn write_i16(&mut self, i: i16) {
        self.write_u16(i as u16);
    }

    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }

    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }

    fn write_i128(&mut self, i: i128) {
        self.write_u128(i as u128);
    }

    fn write_isize(&mut self, i: isize) {
        self.write_i64(i as i64);
    }
}

impl World {
    /// A world without a map yet. `default_triggers` are used when the map
    /// has no trigger of its own.
    pub fn new(
        rules: Rules,
        ai_scripts: AiScripts,
        default_triggers: Vec<DefaultTrigger>,
        seed: i64,
    ) -> World {
        let mut w = World {
            rules: Arc::new(rules),
            ai_scripts: Arc::new(ai_scripts),
            default_triggers,
            seed,
            allow_cheatmode: false,
            computer_skill: Skill::NORMAL,
            id: 0,
            next_id: 0,
            next_order_id: 0,
            next_order_uid: 0,
            current_player_number: 0,
            random: PyRandom::new(seed),
            time: 0,
            squares: Vec::new(),
            grid_names: BTreeMap::new(),
            grid_xy: BTreeMap::new(),
            square_by_obj: BTreeMap::new(),
            entities: Entities::default(),
            left_the_map: BTreeSet::new(),
            active_objects: Vec::new(),
            players_arena: Vec::new(),
            players: Vec::new(),
            ex_players: Vec::new(),
            harm_target_types: BTreeMap::new(),
            map: Arc::default(),
            collision_ground: CollisionMatrix::default(),
            collision_air: CollisionMatrix::default(),
            graphs: Graphs::default(),
            path_cache: PathCache::default(),
            observed_cache: None,
            previous_slow_update: 0,
            groups: Vec::new(),
            pending_commands: Vec::new(),
            warnings: Vec::new(),
        };
        w.id = w.get_next_id();
        w
    }

    // ids

    pub(crate) fn get_next_id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id
    }

    pub(crate) fn get_next_order_id(&mut self) -> u64 {
        self.next_order_id += 1;
        self.next_order_id
    }

    pub(crate) fn next_order_uid(&mut self) -> u64 {
        self.next_order_uid += 1;
        self.next_order_uid
    }

    pub(crate) fn get_next_player_number(&mut self) -> u32 {
        self.current_player_number += 1;
        self.current_player_number
    }

    /// World time in turns of [`VIRTUAL_TIME_INTERVAL`].
    pub fn turn(&self) -> i64 {
        self.time / VIRTUAL_TIME_INTERVAL
    }

    // warnings

    pub(crate) fn warn(&mut self, s: impl Into<String>) {
        self.warnings.push(s.into());
    }

    /// Warns that a piece of work of a unit or a player stopped part-way.
    pub(crate) fn warn_stopped(&mut self, work: &str, whose: &str, e: &Abort) {
        self.warn(format!(
            "the {work} of {whose} stopped at turn {}: {e}",
            self.turn()
        ));
    }

    /// A player, as a warning names it.
    pub(crate) fn who(&self, p: PlayerId) -> String {
        format!("player {}", self.pl(p).obj_id)
    }

    /// An entity, as a warning names it.
    pub(crate) fn what(&self, id: EntityId) -> String {
        let e = self.e(id);
        match e.player() {
            Some(p) => format!("{} {id} of {}", e.type_name, self.who(p)),
            None => format!("{} {id}", e.type_name),
        }
    }

    /// The warnings since the last call: what the original logs.
    pub fn drain_warnings(&mut self) -> Vec<String> {
        std::mem::take(&mut self.warnings)
    }

    // access

    /// The entity with this id. A deleted entity stays, without a place,
    /// while something names it (see [`Names`]), and is then freed: its id
    /// names nothing from then on.
    pub fn entity(&self, id: EntityId) -> Option<&Entity> {
        self.entities.get(id)
    }

    /// The entity with this id, to change it. Tests use this; a game does
    /// not.
    pub fn entity_mut(&mut self, id: EntityId) -> Option<&mut Entity> {
        self.entities.get_mut(id)
    }

    /// The entity with this id, which something names: an entity is freed
    /// only once nothing does.
    pub(crate) fn e(&self, id: EntityId) -> &Entity {
        self.entity(id)
            .expect("an id that something names names a stored entity")
    }

    pub(crate) fn em(&mut self, id: EntityId) -> &mut Entity {
        self.entity_mut(id)
            .expect("an id that something names names a stored entity")
    }

    /// The creature with this id: `None` for an entity of another kind.
    pub(crate) fn c(&self, id: EntityId) -> Option<&Creature> {
        self.e(id).creature()
    }

    /// The creature with this id, to change it: `None` for an entity of
    /// another kind.
    pub(crate) fn cm(&mut self, id: EntityId) -> Option<&mut Creature> {
        self.em(id).creature_mut()
    }

    /// Every entity stored, in id order: those on the map, and those that
    /// left it and that something still names (see [`Names`]).
    pub fn entities(&self) -> impl Iterator<Item = &Entity> {
        self.entities.iter()
    }

    /// Whether the map has a square of this id.
    pub fn has_square(&self, id: SquareId) -> bool {
        (id.0 as usize) < self.squares.len()
    }

    pub fn square(&self, id: SquareId) -> &Square {
        &self.squares[id.0 as usize]
    }

    pub(crate) fn sqm(&mut self, id: SquareId) -> &mut Square {
        &mut self.squares[id.0 as usize]
    }

    /// The square called `name` (`a1`...).
    pub fn square_by_name(&self, name: &str) -> Option<SquareId> {
        self.grid_names.get(name).copied()
    }

    /// The square at a column and a row, from 0.
    pub fn square_at(&self, col: i64, row: i64) -> Option<SquareId> {
        self.grid_xy.get(&(col, row)).copied()
    }

    /// The square with this protocol id.
    pub fn square_by_obj_id(&self, id: u32) -> Option<SquareId> {
        self.square_by_obj.get(&id).copied()
    }

    /// Whether the game has, or had, a player of this id.
    pub fn has_player(&self, id: PlayerId) -> bool {
        (id.0 as usize) < self.players_arena.len()
    }

    pub fn player(&self, id: PlayerId) -> &Player {
        &self.players_arena[id.0 as usize]
    }

    /// The name of a player's faction: as the rules name it, or as its
    /// controller named one the rules do not define.
    pub fn faction_name(&self, id: PlayerId) -> String {
        let p = self.player(id);
        match p.faction {
            Some(f) => self.rules.faction(f).name.clone(),
            None => p.controller.faction.clone(),
        }
    }

    /// The player, to change it. Tests use this; a game does not.
    pub fn player_mut(&mut self, id: PlayerId) -> &mut Player {
        &mut self.players_arena[id.0 as usize]
    }

    pub(crate) fn pl(&self, id: PlayerId) -> &Player {
        &self.players_arena[id.0 as usize]
    }

    pub(crate) fn plm(&mut self, id: PlayerId) -> &mut Player {
        &mut self.players_arena[id.0 as usize]
    }

    /// Every player created, including those who left.
    pub fn all_players(&self) -> impl Iterator<Item = (PlayerId, &Player)> {
        self.players_arena
            .iter()
            .enumerate()
            .map(|(i, p)| (PlayerId(i as u32), p))
    }

    pub(crate) fn add_player(&mut self, p: Player) -> PlayerId {
        self.players_arena.push(p);
        PlayerId(self.players_arena.len() as u32 - 1)
    }

    pub fn square_width(&self) -> i64 {
        self.map.square_width
    }

    pub fn food_limit(&self) -> i64 {
        self.map.global_food_limit
    }

    pub(crate) fn collision(&self, a: AirGround) -> &CollisionMatrix {
        match a {
            AirGround::Air => &self.collision_air,
            _ => &self.collision_ground,
        }
    }

    pub(crate) fn collision_mut(&mut self, a: AirGround) -> &mut CollisionMatrix {
        match a {
            AirGround::Air => &mut self.collision_air,
            _ => &mut self.collision_ground,
        }
    }

    /// The square containing a point.
    pub fn get_place_from_xy(&self, x: i64, y: i64) -> Option<SquareId> {
        let w = self.square_width();
        self.square_at(
            crate::nofloat::floordiv(x, w),
            crate::nofloat::floordiv(y, w),
        )
    }

    pub fn get_subsquare_id_from_xy(&self, x: i64, y: i64) -> (i64, i64) {
        crate::square::subsquare_id(x, y, self.square_width())
    }

    // targets

    /// Whether a remembered entity is still in its owner's memory. A
    /// forgotten one has no place any more.
    pub(crate) fn memory_is_current(&self, m: &MemoryRef) -> bool {
        self.pl(m.owner)
            .memory
            .get(&m.snapshot.id)
            .is_some_and(|r| Arc::ptr_eq(&r.snapshot, &m.snapshot))
    }

    /// The entity a reference shows: the live one, or the remembered copy.
    pub(crate) fn t_entity<'a>(&'a self, t: &'a Target) -> Option<&'a Entity> {
        match t {
            Target::Entity(id) => self.entity(*id),
            Target::Memory(m) => Some(&m.snapshot),
            _ => None,
        }
    }

    /// `target.place`.
    pub(crate) fn t_place(&self, t: &Target) -> TPlace {
        match t {
            Target::Square(_) => TPlace::World,
            Target::Zoom(z) => TPlace::At(Place::Square(z.place)),
            Target::Entity(id) => match self.e(*id).place {
                Some(p) => TPlace::At(p),
                None => TPlace::Nowhere,
            },
            Target::Memory(m) => {
                if !self.memory_is_current(m) {
                    return TPlace::Nowhere;
                }
                match m.snapshot.place {
                    Some(p) => TPlace::At(p),
                    None => TPlace::Nowhere,
                }
            }
            Target::Xy(..) => TPlace::Nowhere,
        }
    }

    /// `target.place` as a place, if it is one.
    pub(crate) fn t_place_of(&self, t: &Target) -> Option<Place> {
        match self.t_place(t) {
            TPlace::At(p) => Some(p),
            _ => None,
        }
    }

    /// `target.x, target.y`.
    pub(crate) fn t_xy(&self, t: &Target) -> (i64, i64) {
        match t {
            Target::Square(s) => (self.square(*s).x, self.square(*s).y),
            Target::Zoom(z) => (z.x, z.y),
            Target::Entity(id) => (self.e(*id).x, self.e(*id).y),
            Target::Memory(m) => (m.snapshot.x, m.snapshot.y),
            Target::Xy(x, y) => (*x, *y),
        }
    }

    /// `target.radius`: squares have none.
    pub(crate) fn t_radius(&self, t: &Target) -> i64 {
        self.t_entity(t).map_or(0, Entity::radius)
    }

    // entity lifecycle

    /// Whether the original's class has an `update` method, which puts its
    /// instances in the active objects.
    fn is_active_kind(kind: &Kind) -> bool {
        match kind {
            Kind::Meadow | Kind::Exit(_) => false,
            Kind::Deposit(_) | Kind::Corpse(_) | Kind::Creature(_) => true,
        }
    }

    /// The position a new entity takes on `place`: `(x, y)`, or the place's
    /// center, moved to free space if it has collision.
    pub(crate) fn initial_position(
        &mut self,
        collision: bool,
        airground: AirGround,
        place: Place,
        xy: Option<(i64, i64)>,
    ) -> Result<(i64, i64), NotEnoughSpace> {
        let (x, y) = match (xy, place) {
            (Some(xy), _) => xy,
            (None, Place::Square(s)) => (self.square(s).x, self.square(s).y),
            (None, Place::Inside(c)) => (self.e(c).x, self.e(c).y),
        };
        if !collision {
            return Ok((x, y));
        }
        match place {
            Place::Square(s) => self
                .find_free_space(s, airground, x, y)
                .ok_or(NotEnoughSpace),
            Place::Inside(_) => Ok((x, y)),
        }
    }

    /// Registers a new entity at a position already found free: gives it an
    /// id and puts it on the place (`Entity.__init__` after the space
    /// search).
    pub(crate) fn insert_entity(
        &mut self,
        mut e: Entity,
        place: Place,
        x: i64,
        y: i64,
        o: i64,
    ) -> EntityId {
        let id = EntityId(self.get_next_id());
        e.id = id;
        e.x = x;
        e.y = y;
        e.o = o;
        e.place = None;
        let active = Self::is_active_kind(&e.kind);
        self.entities.insert(e);
        self.enter(place, id);
        if active {
            self.active_objects.push(id);
        }
        let ent = self.em(id);
        ent.previous_place = None;
        ent.place = Some(place);
        if let Some(c) = ent.creature_mut() {
            c.action = Some(Action {
                kind: ActionKind::Plain,
                target: None,
            });
        }
        self.occupy_space(id);
        if self.e(id).stats.speed != 0 {
            self.em(id).is_moving = true;
        }
        id
    }

    /// Gives a new id to an entity stored outside the arena (a resurrected
    /// unit) and stores it, without a place.
    pub(crate) fn register_unplaced(&mut self, mut e: Entity) -> EntityId {
        let id = EntityId(self.get_next_id());
        e.id = id;
        e.place = None;
        let active = Self::is_active_kind(&e.kind);
        self.entities.insert(e);
        self.left_the_map.insert(id);
        if active {
            self.active_objects.push(id);
        }
        id
    }

    fn enter(&mut self, place: Place, id: EntityId) {
        match place {
            Place::Square(s) => self.sqm(s).objects.push(id),
            Place::Inside(c) => {
                if let Some(inside) = self.cm(c).and_then(|c| c.inside.as_mut()) {
                    inside.push(id);
                }
            }
        }
    }

    fn leave(&mut self, place: Place, id: EntityId) {
        let list = match place {
            Place::Square(s) => Some(&mut self.sqm(s).objects),
            Place::Inside(c) => self.cm(c).and_then(|c| c.inside.as_mut()),
        };
        if let Some(list) = list
            && let Some(i) = list.iter().position(|&o| o == id)
        {
            list.remove(i);
        }
    }

    pub(crate) fn occupy_space(&mut self, id: EntityId) {
        let e = self.e(id);
        if !e.stats.collision {
            return;
        }
        if let Some(Place::Square(_)) = e.place {
            let (a, x, y) = (e.airground_type, e.x, e.y);
            self.collision_mut(a).add(x, y);
        }
    }

    pub(crate) fn free_space(&mut self, id: EntityId) {
        let e = self.e(id);
        if let Some(Place::Square(_)) = e.place {
            let (a, x, y) = (e.airground_type, e.x, e.y);
            self.collision_mut(a).remove(x, y);
        }
    }

    /// `move_to`: moves an entity to a place, or out of the world with
    /// `None`. With collision, the entity takes the nearest free space; if
    /// there is none, it stays where it is.
    pub(crate) fn move_to(
        &mut self,
        id: EntityId,
        new_place: Option<Place>,
        xy: Option<(i64, i64)>,
        o: i64,
    ) -> Result<(), NotEnoughSpace> {
        let (mut x, mut y) = match (xy, new_place) {
            (Some(xy), _) => xy,
            (None, Some(Place::Square(s))) => (self.square(s).x, self.square(s).y),
            (None, Some(Place::Inside(c))) => (self.e(c).x, self.e(c).y),
            (None, None) => (0, 0),
        };
        let collision = self.e(id).stats.collision;
        if let (Some(np), true) = (new_place, collision) {
            match np {
                Place::Square(s) => {
                    self.free_space(id);
                    let a = self.e(id).airground_type;
                    let found = self.find_free_space(s, a, x, y);
                    self.occupy_space(id);
                    match found {
                        Some((fx, fy)) => {
                            x = fx;
                            y = fy;
                        }
                        None => {
                            if self.e(id).place.is_some() {
                                return Ok(());
                            }
                            return Err(NotEnoughSpace);
                        }
                    }
                }
                Place::Inside(_) => {}
            }
        }
        if collision {
            self.free_space(id);
        }
        {
            let e = self.em(id);
            e.x = x;
            e.y = y;
            e.o = o;
        }
        if new_place != self.e(id).place {
            self.move_to_new_place(id, new_place);
        }
        if collision {
            self.occupy_space(id);
        }
        if self.e(id).stats.speed != 0 {
            self.em(id).is_moving = true;
        }
        Ok(())
    }

    fn move_to_new_place(&mut self, id: EntityId, new_place: Option<Place>) {
        let old = self.e(id).place;
        if let Some(p) = old {
            self.leave(p, id);
            if new_place.is_none() {
                self.unregister_entity(id);
                self.left_the_map.insert(id);
            }
        }
        {
            let e = self.em(id);
            e.previous_place = old;
            e.place = new_place;
        }
        if let Some(np) = new_place {
            self.enter(np, id);
            if let Some(c) = self.cm(id) {
                c.action = Some(Action {
                    kind: ActionKind::Plain,
                    target: None,
                });
            }
        }
    }

    pub(crate) fn unregister_entity(&mut self, id: EntityId) {
        if let Some(i) = self.active_objects.iter().position(|&o| o == id) {
            self.active_objects.remove(i);
        }
    }

    /// `Entity.delete`: unblocks the exit and leaves the world.
    pub(crate) fn entity_delete_base(&mut self, id: EntityId) {
        self.unblock(id);
        let _ = self.move_to(id, None, Some((0, 0)), 90);
    }

    /// `delete()` of any entity, with the behavior of its class.
    pub(crate) fn delete(&mut self, id: EntityId) {
        match self.e(id).kind {
            Kind::Exit(_) => self.exit_delete(id),
            Kind::Creature(_) => {
                self.entity_delete_base(id);
                self.set_player(id, None);
            }
            Kind::Meadow | Kind::Deposit(_) | Kind::Corpse(_) => self.entity_delete_base(id),
        }
    }

    /// `Exit.delete`. In the original, the exit is removed from its
    /// square's exits, then setting the other side's `other_side` raises
    /// (the property has no setter), so nothing else happens.
    fn exit_delete(&mut self, id: EntityId) {
        if let Some(Place::Square(s)) = self.e(id).place {
            let exits = &mut self.sqm(s).exits;
            if let Some(i) = exits.iter().position(|&e| e == id) {
                exits.remove(i);
            }
        }
        self.warn("a deleted exit keeps its other side");
    }

    pub(crate) fn unblock(&mut self, id: EntityId) {
        if let Some(exit) = self.e(id).blocked_exit() {
            if let Some(data) = self.em(exit).exit_mut()
                && let Some(i) = data.blockers.iter().position(|&b| b == id)
            {
                data.blockers.remove(i);
            }
            if let Some(c) = self.cm(id) {
                c.blocked_exit = None;
            }
        }
    }

    /// `block(e)`: units block only one exit at a time; buildings replace
    /// the exit they block. Only a creature blocks: every caller passes a
    /// unit, a building or a building site.
    pub(crate) fn block(&mut self, id: EntityId, exit: EntityId) {
        let is_unit = self.e(id).is_unit();
        let Some(c) = self.cm(id) else {
            return;
        };
        if is_unit && c.blocked_exit.is_some() {
            return;
        }
        c.blocked_exit = Some(exit);
        if let Some(data) = self.em(exit).exit_mut() {
            data.blockers.push(id);
        }
    }

    // events

    /// `notify`: tells the players perceiving the entity (or its container)
    /// that something happened, or every player if `universal`.
    pub(crate) fn notify(&mut self, id: EntityId, event: EntityEvent, universal: bool) {
        let emitter = match self.e(id).place {
            Some(Place::Inside(c)) => c,
            _ => id,
        };
        if self.e(emitter).place.is_none() {
            return;
        }
        for p in self.players.clone() {
            if universal || self.pl(p).perception.contains(&emitter) {
                self.send_event(p, emitter, event.clone());
            }
        }
    }

    pub(crate) fn send_event(&mut self, p: PlayerId, o: EntityId, event: EntityEvent) {
        if self.pl(p).is_local_human() {
            let entity = Box::new(KnownEntity::of(self, p, self.e(o), None));
            self.plm(p).events.push(Event::Entity { entity, event });
        }
    }

    /// `player.push(...)`: only a local human records events.
    pub(crate) fn push(&mut self, p: PlayerId, event: Event) {
        if self.pl(p).is_local_human() {
            self.plm(p).events.push(event);
        }
    }

    /// Forgets what no player was told yet: the events and the ends of
    /// their turns.
    pub(crate) fn forget_untold(&mut self) {
        for p in &mut self.players_arena {
            p.drain_events();
            p.end_of_turn = None;
        }
    }

    /// The events of a player since the last call, oldest first.
    pub fn drain_events(&mut self, p: PlayerId) -> Vec<Event> {
        self.plm(p).drain_events()
    }

    // harm

    /// Whether units of the first type can harm units of the second type
    /// (`harm_target_type`).
    pub fn can_harm(&mut self, unit_type: TypeId, other_type: TypeId) -> bool {
        let key = (unit_type, other_type);
        if let Some(&r) = self.harm_target_types.get(&key) {
            return r;
        }
        let (unit, other) = (self.rules.ty(unit_type), self.rules.ty(other_type));
        let result = unit.harm_target_type.iter().all(|&t| match t {
            HarmTarget::Healable => other.stats.is_healable,
            HarmTarget::Building => other.stats.is_a_building,
            HarmTarget::Layer(a) => other.airground_type.ground_or_air() == a,
            HarmTarget::Unit => other.stats.is_a_unit,
            HarmTarget::Undead => other.stats.is_undead,
        });
        self.harm_target_types.insert(key, result);
        result
    }

    // freeing

    /// Frees the entities that left the map and that nothing names (see
    /// [`Names`]), once the players who left the game have forgotten what
    /// they no longer need. Done when a turn begins, before its commands:
    /// the last turn's messages were built from what the players knew. An
    /// entity named only by another one that left is freed with it.
    fn free_unnamed(&mut self) {
        for p in self.ex_players.clone() {
            self.plm(p).forget_after_leaving();
        }
        let mut left = std::mem::take(&mut self.left_the_map);
        left.retain(|&id| self.entity(id).is_some_and(|e| e.place.is_none()));
        if left.is_empty() {
            return;
        }
        let named = self.named_among(&left);
        let gone: BTreeSet<EntityId> = left.difference(&named).copied().collect();
        self.entities.free(&gone);
        self.left_the_map = named;
    }

    /// Which of `left` something names: the recallable groups, the
    /// objects updated each turn, the path graphs, the entities on the map,
    /// the players, and what each entity named holds in turn.
    fn named_among(&self, left: &BTreeSet<EntityId>) -> BTreeSet<EntityId> {
        let mut m = Marker {
            left,
            named: BTreeSet::new(),
            to_walk: Vec::new(),
        };
        let mut name = |id: EntityId| m.name(id);
        for (_, units) in &self.groups {
            units.names(&mut name);
        }
        self.active_objects.names(&mut name);
        // They name only exits, which seldom leave the map.
        if left
            .iter()
            .any(|&id| self.entity(id).is_some_and(Entity::is_exit))
        {
            self.graphs.names(&mut name);
            self.path_cache.names(&mut name);
        }
        for e in self.entities.iter().filter(|e| e.place.is_some()) {
            e.names(&mut name);
        }
        let now = self.time;
        for (id, pl) in self.all_players() {
            let buckets_read = !self.ex_players.contains(&id)
                || self
                    .players
                    .iter()
                    .any(|&q| self.pl(q).allied.contains(&id));
            pl.names(now, buckets_read, &mut name);
        }
        while let Some(id) = m.to_walk.pop() {
            if let Some(e) = self.entity(id) {
                e.names(&mut |n| m.name(n));
            }
        }
        m.named
    }

    // update

    /// Queues a command of a player. Commands run in order at the start of
    /// the next [`World::update`], unless the player has left the game by
    /// then. A command naming a player or a square the game does not have
    /// is refused now, with a warning (see [`World::check_command`]).
    pub fn queue(&mut self, player: PlayerId, command: Command) {
        match self.check_command(player, &command) {
            Ok(()) => self.pending_commands.push((player, command)),
            Err(r) => self.warn(format!("command {command:?} refused: {r}")),
        }
    }

    /// Queues a command of a player written as the original's line of text,
    /// for the tests' scenarios. A line that is not a command is a warning.
    /// Only the `truth` feature has it.
    #[cfg(feature = "truth")]
    pub fn queue_command(&mut self, player: PlayerId, line: &str) {
        match Command::parse(line, self) {
            Ok((command, warning)) => {
                if let Some(m) = warning {
                    self.warn(format!("command {line:?}: {m}"));
                }
                self.queue(player, command);
            }
            Err(m) => self.warn(format!("command {line:?}: {m}")),
        }
    }

    /// Runs the queued commands, then advances the world by one turn of
    /// [`VIRTUAL_TIME_INTERVAL`]. The commands of a player who has left the
    /// game are dropped, including a player who left earlier in this turn.
    pub fn update(&mut self) {
        self.free_unnamed();
        for (p, cmd) in std::mem::take(&mut self.pending_commands) {
            if !self.players.contains(&p) {
                continue;
            }
            if let Err(e) = self.execute_command(p, &cmd) {
                let who = self.who(p);
                self.warn(format!("command {cmd:?} of {who} stopped: {e}"));
            }
        }
        self.tick();
    }

    fn tick(&mut self) {
        self.update_terrain_of_squares();
        self.update_buckets();
        self.update_cloaking();
        self.update_detection();
        for p in self.players.clone() {
            if self.players.contains(&p)
                && let Err(e) = self.player_update(p)
            {
                self.warn_stopped("update", &self.who(p), &e);
            }
        }
        let mut active = std::mem::take(&mut self.active_objects);
        self.random.shuffle(&mut active);
        self.active_objects = active;
        for o in self.active_objects.clone() {
            if self.e(o).place.is_some()
                && let Err(e) = self.entity_update(o)
            {
                self.warn_stopped("update", &self.what(o), &e);
            }
        }
        if self.time >= self.previous_slow_update + 1000 {
            for o in self.active_objects.clone() {
                if self.e(o).place.is_some()
                    && let Err(e) = self.entity_slow_update(o)
                {
                    self.warn_stopped("slow update", &self.what(o), &e);
                }
            }
            for p in self.players.clone() {
                if self.players.contains(&p)
                    && let Err(e) = self.player_slow_update(p)
                {
                    self.warn_stopped("slow update", &self.who(p), &e);
                }
            }
            self.previous_slow_update += 1000;
        }
        for p in self.players.clone() {
            let gone: Vec<EntityId> = self
                .pl(p)
                .perception
                .iter()
                .copied()
                .filter(|&o| self.e(o).place.is_none())
                .collect();
            for o in gone {
                self.plm(p).perception.remove(&o);
            }
        }
        self.time += VIRTUAL_TIME_INTERVAL;
        for p in self.players.clone() {
            if self.pl(p).is_local_human() {
                let end = EndOfTurn {
                    after_events: self.pl(p).events.len(),
                    message: self.turn_message(p, Vec::new()),
                };
                self.plm(p).end_of_turn = Some(end);
            }
        }
        // The only change after the end of a turn: when nobody is left
        // playing, every player leaves the game.
        if self.true_playing_players().is_empty() {
            for p in self.players.clone() {
                self.quit_game(p);
            }
        }
    }

    pub(crate) fn entity_update(&mut self, id: EntityId) -> Res {
        if self.e(id).is_creature() {
            self.creature_update(id)
        } else {
            Ok(())
        }
    }

    pub(crate) fn entity_slow_update(&mut self, id: EntityId) -> Res {
        let e = self.e(id);
        match &e.kind {
            Kind::Deposit(d) => {
                if d.resource_regen != 0 && e.stats.qty < d.qty_max {
                    let q = (e.stats.qty + d.resource_regen).min(d.qty_max);
                    self.em(id).stats.qty = q;
                }
                Ok(())
            }
            Kind::Corpse(c) => {
                if self.time >= c.time_limit {
                    self.delete(id);
                }
                Ok(())
            }
            Kind::Creature(_) => {
                self.regenerate(id);
                if self.e(id).time_limit().is_some_and(|t| self.time >= t) {
                    self.die(id, None)?;
                }
                Ok(())
            }
            Kind::Meadow | Kind::Exit(_) => Ok(()),
        }
    }

    /// The players who are not neutral.
    pub fn true_players(&self) -> Vec<PlayerId> {
        self.players
            .iter()
            .copied()
            .filter(|&p| !self.pl(p).neutral)
            .collect()
    }

    /// The true players still playing.
    pub fn true_playing_players(&self) -> Vec<PlayerId> {
        self.true_players()
            .into_iter()
            .filter(|&p| self.pl(p).is_playing())
            .collect()
    }

    /// Whether the players still playing belong to at least two camps.
    pub fn at_least_two_camps(&self) -> bool {
        let playing = self.true_playing_players();
        let Some(&first) = playing.first() else {
            return false;
        };
        let first_camp = self.pl(first).allied.clone();
        playing.iter().any(|p| !first_camp.contains(p))
    }

    /// The players whose AI is not `timers` (`cpu_intensive_players`), who
    /// play in turns.
    pub fn cpu_intensive_players(&self) -> Vec<PlayerId> {
        self.players
            .iter()
            .copied()
            .filter(|&p| self.pl(p).is_cpu_intensive())
            .collect()
    }

    /// The number of human players in the game.
    pub fn current_nb_human_players(&self) -> usize {
        self.players
            .iter()
            .filter(|&&p| self.pl(p).is_human())
            .count()
    }

    /// The units of a player whose position is in the buckets around a
    /// point (computed at the start of the update).
    pub(crate) fn potential_neighbors(&self, p: PlayerId, x: i64, y: i64) -> Vec<EntityId> {
        let a = crate::playerlogic::BUCKET_SIDE;
        let (bx, by) = (
            crate::nofloat::floordiv(x, a),
            crate::nofloat::floordiv(y, a),
        );
        let mut result = Vec::new();
        let buckets = &self.pl(p).buckets;
        for dx in [0, 1, -1] {
            for dy in [0, 1, -1] {
                if let Some(b) = buckets.get(&(bx + dx, by + dy)) {
                    result.extend_from_slice(b);
                }
            }
        }
        result
    }

    pub(crate) fn update_buckets(&mut self) {
        for p in self.players.clone() {
            let a = crate::playerlogic::BUCKET_SIDE;
            let mut buckets: BTreeMap<(i64, i64), Vec<EntityId>> = BTreeMap::new();
            for &u in &self.pl(p).units {
                let e = self.e(u);
                let k = (
                    crate::nofloat::floordiv(e.x, a),
                    crate::nofloat::floordiv(e.y, a),
                );
                buckets.entry(k).or_default().push(u);
            }
            self.plm(p).buckets = buckets;
        }
    }

    pub(crate) fn update_cloaking(&mut self) {
        for p in self.players.clone() {
            for u in self.pl(p).units.clone() {
                if self.e(u).stats.is_cloakable
                    && let Some(c) = self.cm(u)
                {
                    c.is_cloaked = false;
                }
            }
        }
        for p in self.players.clone() {
            for u in self.pl(p).units.clone() {
                let e = self.e(u);
                if !e.stats.is_a_cloaker {
                    continue;
                }
                let r2 = e.stats.cloaking_range * e.stats.cloaking_range;
                let (ux, uy) = (e.x, e.y);
                for vp in self.pl(p).allied.clone() {
                    for vu in self.potential_neighbors(vp, ux, uy) {
                        let v = self.e(vu);
                        if !v.stats.is_cloakable || v.is_cloaked() {
                            continue;
                        }
                        if crate::nofloat::square_of_distance(v.x, v.y, ux, uy) < r2
                            && let Some(c) = self.cm(vu)
                        {
                            c.is_cloaked = true;
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn update_detection(&mut self) {
        for p in self.players.clone() {
            self.plm(p).detected_units = BTreeSet::new();
        }
        for p in self.players.clone() {
            for u in self.pl(p).units.clone() {
                let e = self.e(u);
                if !e.stats.is_a_detector {
                    continue;
                }
                let r2 = e.stats.detection_range * e.stats.detection_range;
                let (ux, uy) = (e.x, e.y);
                for ep in self.players.clone() {
                    if self.pl(p).allied.contains(&ep) {
                        continue;
                    }
                    for iu in self.potential_neighbors(ep, ux, uy) {
                        let i = self.e(iu);
                        if !(i.is_invisible() || i.is_cloaked()) {
                            continue;
                        }
                        if self.pl(p).detected_units.contains(&iu) {
                            continue;
                        }
                        if crate::nofloat::square_of_distance(i.x, i.y, ux, uy) < r2 {
                            for a in self.pl(p).allied.clone() {
                                self.plm(a).detected_units.insert(iu);
                            }
                        }
                    }
                }
            }
        }
    }

    // digest

    /// A digest of every part of the state that can change a later turn,
    /// the same on every machine: two worlds that will play on alike have
    /// the same digest. The traces' tests compare games by it; only the
    /// `truth` feature has it.
    #[cfg(feature = "truth")]
    pub fn digest_u64(&self) -> u64 {
        let mut h = Fnv1a::default();
        self.hash(&mut h);
        h.finish()
    }

    pub(crate) fn collision_radius() -> i64 {
        COLLISION_RADIUS
    }
}
