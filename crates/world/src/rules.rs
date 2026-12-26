//! The rules and the computer player scripts (`definitions.py`, without
//! `Style`, which belongs to the client).
//!
//! `rules.txt` defines classes with `def <name>` followed by properties.
//! Classes inherit missing properties through `is_a`. A class whose `class`
//! is one of the base classes (worker, soldier, building, effect, deposit,
//! upgrade, ability) becomes a [`UnitType`], and one whose `class` is
//! `faction` a [`Faction`].
//!
//! Rules with a mistake are refused whole, with its line: no game is
//! played with rules that do not say what their author meant. The rules of
//! a map come from a server, so a text over one of the limits below is
//! refused too.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::ai::script::{Line, Script};
use crate::defs::{FileLine, Problem, Source, check_size, code_lines_within_limits};
use crate::nofloat::PRECISION;

mod definitions;
mod effect;
mod properties;
mod words;

pub use effect::{Effect, Summoned};

use definitions::{Definition, Definitions, Mistakes, PARAMETERS, Parameters, Property};
use properties::Written;
use words::{
    INFINITE, decimal, decimal_or_inf, is_number, known, not_negative, one, unknown, whole,
};

/// The most characters of a mistake that are said. A word of hostile rules
/// can be as long as a line.
const MAX_REFUSAL_CHARS: usize = 300;

/// Game time between two world updates, in milliseconds.
pub const VIRTUAL_TIME_INTERVAL: i64 = 300;
/// The largest number of resource types a map can use.
pub const MAX_NB_OF_RESOURCE_TYPES: usize = 10;

/// The most characters a class's name may have. The longest of CrazyMod has
/// 29.
pub const MAX_NAME_CHARS: usize = 100;

/// The most files, each with a line, that the rules may be made of. A game
/// has the game's, one of each mod, the campaign's and the map's.
pub const MAX_FILES: usize = 100;

/// The most classes the rules may define, or scripts a scripts text. The
/// original's rules with a mod define 81 classes; its scripts are 3.
pub const MAX_DEFINITIONS: usize = 500;

/// The most parents (`is_a` words) a class may list. The original's
/// classes list one.
pub const MAX_PARENTS: usize = 8;

/// The most ancestors (parents, their parents, and so on) a class may have,
/// which bounds how deep inheritance goes. The original's classes have 2
/// at most.
pub const MAX_ANCESTORS: usize = 32;

/// The most properties a class may have once it inherits, counted as its
/// own and each ancestor's added together. The original's classes have 20
/// of their own and at most 25 counted this way.
pub const MAX_PROPERTIES: usize = 200;

/// The most properties all the classes may have together once they
/// inherit, counted as for [`MAX_PROPERTIES`]. Inheritance copies
/// properties to every class below. The original's rules come to 675 at
/// most.
pub const MAX_INHERITED_PROPERTIES: usize = 10_000;

/// The Python class a rules class derives from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BaseClass {
    Worker,
    Soldier,
    Building,
    Effect,
    Deposit,
    Upgrade,
    Ability,
}

impl BaseClass {
    /// The word of the rules for it, as a sentence names one.
    fn with_article(self) -> &'static str {
        match self {
            BaseClass::Worker => "a worker",
            BaseClass::Soldier => "a soldier",
            BaseClass::Building => "a building",
            BaseClass::Effect => "an effect",
            BaseClass::Deposit => "a deposit",
            BaseClass::Upgrade => "an upgrade",
            BaseClass::Ability => "an ability",
        }
    }

    fn from_name(s: &str) -> Option<BaseClass> {
        Some(match s {
            "worker" => BaseClass::Worker,
            "soldier" => BaseClass::Soldier,
            "building" => BaseClass::Building,
            "effect" => BaseClass::Effect,
            "deposit" => BaseClass::Deposit,
            "upgrade" => BaseClass::Upgrade,
            "ability" => BaseClass::Ability,
            _ => return None,
        })
    }
}

macro_rules! stats {
    (
        numbers { $($number:ident: $number_stat:ident),* $(,)? }
        flags { $($flag:ident: $flag_stat:ident),* $(,)? }
    ) => {
        /// A statistic of an entity or a unit type, which an upgrade's
        /// effect may name.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Stat {
            $($number_stat,)*
            $($flag_stat,)*
        }

        impl Stat {
            /// The statistic the rules call `name`.
            pub fn parse(name: &str) -> Option<Stat> {
                match name {
                    $(stringify!($number) => Some(Stat::$number_stat),)*
                    $(stringify!($flag) => Some(Stat::$flag_stat),)*
                    _ => None,
                }
            }

            /// The name the rules give the statistic.
            pub fn name(self) -> &'static str {
                match self {
                    $(Stat::$number_stat => stringify!($number),)*
                    $(Stat::$flag_stat => stringify!($flag),)*
                }
            }
        }

        /// The attributes of an entity or a unit type, by their Python
        /// names: numbers, decimals multiplied by [`PRECISION`], and
        /// yes-or-no flags.
        #[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
        pub struct Stats {
            $(pub $number: i64,)*
            $(pub $flag: bool,)*
        }

        impl Stats {
            /// The value of a statistic, a flag as 0 or 1, as Python counts
            /// a boolean.
            pub fn get(&self, stat: Stat) -> i64 {
                match stat {
                    $(Stat::$number_stat => self.$number,)*
                    $(Stat::$flag_stat => i64::from(self.$flag),)*
                }
            }

            /// Sets a statistic to the value the rules give it. A flag is
            /// set when the value is not 0.
            pub fn set(&mut self, stat: Stat, value: i64) {
                match stat {
                    $(Stat::$number_stat => self.$number = value,)*
                    $(Stat::$flag_stat => self.$flag = value != 0,)*
                }
            }

            /// Adds `delta` to a statistic, as an upgrade's bonus does. A
            /// flag counts as 0 or 1, and is set when the sum is not 0.
            pub fn add(&mut self, stat: Stat, delta: i64) {
                self.set(stat, self.get(stat).saturating_add(delta));
            }
        }
    };
}

stats! {
    numbers {
        bonus_height: BonusHeight,
        harm_level: HarmLevel,
        heal_level: HealLevel,
        qty: Qty,
        transport_capacity: TransportCapacity,
        transport_volume: TransportVolume,
        sight_range: SightRange,
        detection_range: DetectionRange,
        cloaking_range: CloakingRange,
        speed: Speed,
        hp_max: HpMax,
        hp_regen: HpRegen,
        mana_max: ManaMax,
        mana_start: ManaStart,
        mana_regen: ManaRegen,
        time_cost: TimeCost,
        food_cost: FoodCost,
        food_provided: FoodProvided,
        armor: Armor,
        damage: Damage,
        damage_radius: DamageRadius,
        range: Range,
        minimal_range: MinimalRange,
        cooldown: Cooldown,
        decay: Decay,
        count_limit: CountLimit,
        mana_cost: ManaCost,
        effect_range: EffectRange,
        effect_radius: EffectRadius,
        extraction_time: ExtractionTime,
        extraction_qty: ExtractionQty,
    }
    flags {
        collision: Collision,
        is_vulnerable: IsVulnerable,
        is_repairable: IsRepairable,
        is_healable: IsHealable,
        is_undead: IsUndead,
        is_teleportable: IsTeleportable,
        is_a_building_land: IsABuildingLand,
        is_invisible: IsInvisible,
        is_cloakable: IsCloakable,
        is_a_detector: IsADetector,
        is_a_cloaker: IsACloaker,
        is_ballistic: IsBallistic,
        corpse: Corpse,
        presence: Presence,
        is_a_gate: IsAGate,
        provides_survival: ProvidesSurvival,
        is_buildable_anywhere: IsBuildableAnywhere,
        is_buildable_on_exits_only: IsBuildableOnExitsOnly,
        is_buildable_near_water_only: IsBuildableNearWaterOnly,
        is_a_unit: IsAUnit,
        is_a_building: IsABuilding,
        universal_notification: UniversalNotification,
    }
}

/// The kind of Python class an entity is an instance of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EntityClass {
    Deposit,
    Meadow,
    Corpse,
    Exit,
    Worker,
    Soldier,
    Effect,
    Building,
    BuildingSite,
}

impl EntityClass {
    /// `isinstance(o, Creature)`.
    pub fn is_creature(self) -> bool {
        matches!(
            self,
            EntityClass::Worker
                | EntityClass::Soldier
                | EntityClass::Effect
                | EntityClass::Building
                | EntityClass::BuildingSite
        )
    }

    /// `isinstance(o, Unit)`.
    pub fn is_unit(self) -> bool {
        matches!(
            self,
            EntityClass::Worker | EntityClass::Soldier | EntityClass::Effect
        )
    }

    /// `isinstance(o, _Building)`.
    pub fn is_building_class(self) -> bool {
        matches!(self, EntityClass::Building | EntityClass::BuildingSite)
    }

    /// The class attribute defaults of the Python class.
    pub fn default_stats(self) -> Stats {
        let mut s = Stats {
            collision: true,
            transport_volume: 99,
            sight_range: 85 * PRECISION / 10,
            detection_range: 85 * PRECISION / 10,
            cloaking_range: 6 * PRECISION,
            ..Stats::default()
        };
        match self {
            EntityClass::Deposit => {}
            EntityClass::Meadow => {
                s.is_a_building_land = true;
                s.collision = false;
            }
            EntityClass::Corpse | EntityClass::Exit => s.collision = false,
            EntityClass::Worker
            | EntityClass::Soldier
            | EntityClass::Effect
            | EntityClass::Building
            | EntityClass::BuildingSite => {
                // Creature
                s.is_buildable_anywhere = true;
                s.transport_volume = 1;
                s.is_vulnerable = true;
                s.is_healable = true;
                s.corpse = true;
                s.presence = true;
                if self.is_unit() {
                    s.food_cost = 1;
                    s.is_cloakable = true;
                    s.is_a_gate = true;
                    s.is_a_unit = true;
                }
                match self {
                    EntityClass::Worker | EntityClass::Soldier => s.is_teleportable = true,
                    EntityClass::Effect => {
                        s.collision = false;
                        s.corpse = false;
                        s.food_cost = 0;
                        s.is_vulnerable = false;
                        s.presence = false;
                    }
                    EntityClass::Building | EntityClass::BuildingSite => {
                        s.is_repairable = true;
                        s.is_healable = false;
                        s.is_a_building = true;
                        s.transport_volume = 99;
                        s.corpse = false;
                        if self == EntityClass::Building {
                            s.is_buildable_anywhere = false;
                            s.provides_survival = true;
                        }
                    }
                    EntityClass::Deposit
                    | EntityClass::Meadow
                    | EntityClass::Corpse
                    | EntityClass::Exit => {}
                }
            }
        }
        s
    }
}

/// `"ground"`, `"air"` or `"water"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AirGround {
    #[default]
    Ground,
    Air,
    Water,
}

impl AirGround {
    pub fn parse(s: &str) -> Option<AirGround> {
        Some(match s {
            "ground" => AirGround::Ground,
            "air" => AirGround::Air,
            "water" => AirGround::Water,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AirGround::Ground => "ground",
            AirGround::Air => "air",
            AirGround::Water => "water",
        }
    }

    /// `ground_or_air`: water units count as ground units.
    pub fn ground_or_air(self) -> AirGround {
        match self {
            AirGround::Air => AirGround::Air,
            AirGround::Ground | AirGround::Water => AirGround::Ground,
        }
    }
}

/// A kind of unit that a type's harm (`harm_target_type`) is limited to.
/// The harm reaches a type only if it is of every kind listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarmTarget {
    Healable,
    Building,
    /// Air units, or ground units (water units among them).
    Layer(AirGround),
    Unit,
    Undead,
}

impl HarmTarget {
    fn parse(s: &str) -> Option<HarmTarget> {
        Some(match s {
            "healable" => HarmTarget::Healable,
            "building" => HarmTarget::Building,
            "air" => HarmTarget::Layer(AirGround::Air),
            "ground" => HarmTarget::Layer(AirGround::Ground),
            "unit" => HarmTarget::Unit,
            "undead" => HarmTarget::Undead,
            _ => return None,
        })
    }
}

/// Where an ability aims (`effect_target`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectTarget {
    /// The player chooses the target (`ask`).
    Ask,
    /// A square chosen at random (`random`).
    Random,
    /// The unit that uses the ability (`self`).
    User,
}

impl EffectTarget {
    fn parse(w: &str) -> Option<EffectTarget> {
        Some(match w {
            "ask" => EffectTarget::Ask,
            "random" => EffectTarget::Random,
            "self" => EffectTarget::User,
            _ => return None,
        })
    }
}

/// A class of `rules.txt` built on one of the base classes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitType {
    pub name: String,
    /// The class of the rules the type is.
    pub class: ClassId,
    pub base: BaseClass,
    pub stats: Stats,
    pub airground_type: AirGround,
    /// The cost in each resource, with [`PRECISION`]. Deposits have none.
    pub cost: Vec<i64>,
    /// The classes a player must have a unit of, or an upgrade of.
    pub requirements: Vec<ClassId>,
    pub is_a: Vec<ClassId>,
    /// The parents, grandparents and so on, nearest first.
    pub expanded_is_a: Vec<ClassId>,
    pub can_build: Vec<TypeId>,
    pub can_train: Vec<TypeId>,
    pub can_use: Vec<TypeId>,
    pub can_research: Vec<TypeId>,
    pub can_upgrade_to: Vec<TypeId>,
    /// The layers of the units it can attack: ground, air, or both.
    pub target_types: Vec<AirGround>,
    pub harm_target_type: Vec<HarmTarget>,
    /// The speed on each terrain it names, in place of its own.
    pub speed_on_terrain: Vec<(String, i64)>,
    pub storable_resource_types: Vec<i64>,
    pub storage_bonus: Vec<i64>,
    /// The damage against units of a class, the type's own or one it
    /// derives from.
    pub damage_vs: Vec<(ClassId, i64)>,
    /// The armor against attackers of a class.
    pub armor_vs: Vec<(ClassId, i64)>,
    pub splash: bool,
    /// The `<stat>_bonus` values.
    pub bonuses: Vec<(Stat, i64)>,
    /// Deposits: the resource it holds.
    pub resource_type: Option<i64>,
    /// Upgrades and abilities: the effect, if the rules give one.
    pub effect: Option<Effect>,
    /// Abilities: where it aims.
    pub effect_target: Option<EffectTarget>,
}

impl UnitType {
    /// The entity class instances of this type have.
    pub fn entity_class(&self) -> Option<EntityClass> {
        Some(match self.base {
            BaseClass::Worker => EntityClass::Worker,
            BaseClass::Soldier => EntityClass::Soldier,
            BaseClass::Building => EntityClass::Building,
            BaseClass::Effect => EntityClass::Effect,
            BaseClass::Deposit => EntityClass::Deposit,
            BaseClass::Upgrade | BaseClass::Ability => return None,
        })
    }

    /// `getattr(type, stat + "_bonus", 0)`.
    pub fn bonus(&self, stat: Stat) -> i64 {
        self.bonuses
            .iter()
            .find(|(k, _)| *k == stat)
            .map_or(0, |(_, v)| *v)
    }

    pub fn is_upgrade(&self) -> bool {
        self.base == BaseClass::Upgrade
    }

    pub fn is_ability(&self) -> bool {
        self.base == BaseClass::Ability
    }

    fn new(name: &str, class: ClassId, base: BaseClass, nb_res: usize) -> UnitType {
        let entity_class = match base {
            BaseClass::Worker => EntityClass::Worker,
            BaseClass::Soldier => EntityClass::Soldier,
            BaseClass::Building => EntityClass::Building,
            BaseClass::Effect => EntityClass::Effect,
            BaseClass::Deposit => EntityClass::Deposit,
            BaseClass::Upgrade | BaseClass::Ability => EntityClass::Deposit,
        };
        let mut stats = entity_class.default_stats();
        if matches!(base, BaseClass::Upgrade | BaseClass::Ability) {
            stats = Stats::default();
            if base == BaseClass::Ability {
                stats.effect_range = 6 * PRECISION;
                stats.effect_radius = 6 * PRECISION;
            }
        }
        UnitType {
            name: name.to_owned(),
            class,
            base,
            stats,
            airground_type: AirGround::Ground,
            cost: if base == BaseClass::Deposit {
                Vec::new()
            } else {
                vec![0; nb_res]
            },
            requirements: Vec::new(),
            is_a: Vec::new(),
            expanded_is_a: Vec::new(),
            can_build: Vec::new(),
            can_train: Vec::new(),
            can_use: Vec::new(),
            can_research: Vec::new(),
            can_upgrade_to: Vec::new(),
            target_types: vec![AirGround::Ground],
            harm_target_type: Vec::new(),
            speed_on_terrain: Vec::new(),
            storable_resource_types: Vec::new(),
            storage_bonus: Vec::new(),
            damage_vs: Vec::new(),
            armor_vs: Vec::new(),
            splash: false,
            bonuses: Vec::new(),
            resource_type: None,
            effect: None,
            effect_target: (base == BaseClass::Ability).then_some(EffectTarget::User),
        }
    }
}

/// An index into [`Rules`] unit types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TypeId(pub u32);

/// A class of the rules: a type, or a class that types derive from, in
/// definition order. `parameters` is not a class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClassId(u32);

/// An index into the factions of [`Rules`]: the classes whose `class` is
/// `faction`. Factions are not unit types, so they have no [`TypeId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FactionId(u32);

/// A faction: its name, and the types it uses instead of others (`peasant
/// peon` in `orc_faction`).
#[derive(Clone, Debug, Default)]
pub struct Faction {
    pub name: String,
    equivalents: BTreeMap<TypeId, TypeId>,
    /// What it calls a word that names no type: a computer player's
    /// script, or a [`Role`] the rules lack.
    words: BTreeMap<String, String>,
    /// Where each of them is.
    places: BTreeMap<String, FileLine>,
}

/// A type the simulation itself names. A computer player trains the
/// worker, builds the farm for food, the town hall as a warehouse and the
/// gate on an exit, each as its player's faction has it; woods make a
/// square a forest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Worker,
    Farm,
    TownHall,
    Gate,
    Wood,
}

impl Role {
    const ALL: [Role; 5] = [
        Role::Worker,
        Role::Farm,
        Role::TownHall,
        Role::Gate,
        Role::Wood,
    ];

    /// The name of the type that plays the role.
    pub fn name(self) -> &'static str {
        match self {
            Role::Worker => "peasant",
            Role::Farm => "farm",
            Role::TownHall => "townhall",
            Role::Gate => "gate",
            Role::Wood => "wood",
        }
    }
}

/// The type that plays each [`Role`], if the rules have it.
#[derive(Clone, Debug, Default)]
pub struct Roles {
    worker: Option<TypeId>,
    farm: Option<TypeId>,
    town_hall: Option<TypeId>,
    gate: Option<TypeId>,
    wood: Option<TypeId>,
}

impl Roles {
    fn new(by_name: &BTreeMap<String, TypeId>) -> Roles {
        let find = |r: Role| by_name.get(r.name()).copied();
        Roles {
            worker: find(Role::Worker),
            farm: find(Role::Farm),
            town_hall: find(Role::TownHall),
            gate: find(Role::Gate),
            wood: find(Role::Wood),
        }
    }

    pub fn get(&self, role: Role) -> Option<TypeId> {
        match role {
            Role::Worker => self.worker,
            Role::Farm => self.farm,
            Role::TownHall => self.town_hall,
            Role::Gate => self.gate,
            Role::Wood => self.wood,
        }
    }
}

/// The game rules: `rules.txt`, then the mods' and the map's rules.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    parameters: Parameters,
    types: Vec<UnitType>,
    by_name: BTreeMap<String, TypeId>,
    classes: Vec<Class>,
    class_ids: BTreeMap<String, ClassId>,
    factions: Vec<Faction>,
    pub roles: Roles,
}

impl Rules {
    /// Reads rules from the texts of the layers in order: `rules.txt`, then
    /// the mods', the campaign's and the map's. As the original's resource
    /// loader does, the texts are joined with a line break and read as one,
    /// with any line end accepted.
    ///
    /// Rules with a mistake are refused. So are rules over one of the
    /// limits ([`crate::defs::MAX_TEXT_BYTES`], [`MAX_DEFINITIONS`],
    /// [`MAX_ANCESTORS`]...). The error is a sentence that gives one mistake
    /// of [`Rules::check`]: the first line that cannot be read, else the
    /// first of all.
    pub fn load<S: AsRef<str>>(texts: &[S]) -> Result<Rules, String> {
        Rules::read_all(texts).map_err(|(source, mistakes)| {
            let first = mistakes
                .first(&source)
                .map_or_else(String::new, |p| p.to_string());
            let first: String = first.chars().take(MAX_REFUSAL_CHARS).collect();
            format!("the rules are refused: {first}")
        })
    }

    /// The same, with the problem of each line that has a mistake, in the
    /// order of the texts. It gives the line in its file if the texts name
    /// their files ([`crate::defs::with_file_name`]), else the text's, or
    /// with several texts, its number too.
    pub fn check<S: AsRef<str>>(texts: &[S]) -> Result<Rules, Vec<Problem>> {
        Rules::read_all(texts).map_err(|(source, mistakes)| mistakes.problems(&source))
    }

    fn read_all<S: AsRef<str>>(texts: &[S]) -> Result<Rules, (Source, Mistakes)> {
        if let Err(e) = check_size(layers_size(texts)) {
            let mut mistakes = Mistakes::default();
            mistakes.add(0, || e);
            return Err((Source::new::<&str>(&[]), mistakes));
        }
        let source = Source::new(texts);
        let mut mistakes = Mistakes::default();
        match Rules::read(&source, &mut mistakes) {
            Ok(rules) if mistakes.is_empty() => Ok(rules),
            Ok(_) => Err((source, mistakes)),
            Err(limit) => {
                mistakes.add(0, || limit);
                Err((source, mistakes))
            }
        }
    }

    /// The rules, to be used only if no mistake is added. The error is a
    /// limit that the text is over.
    fn read(source: &Source, mistakes: &mut Mistakes) -> Result<Rules, String> {
        let mut definitions = Definitions::read(source, mistakes)?;
        definitions.apply_inheritance();
        let Definitions {
            parameters,
            classes: definitions,
            ..
        } = definitions;
        let mut kinds: Vec<Kind> = definitions.iter().map(|d| kind(d, mistakes)).collect();
        check_kinds(&definitions, &mut kinds, mistakes);
        let by_name: BTreeMap<&String, (&Definition, Kind)> = definitions
            .iter()
            .zip(&kinds)
            .map(|(d, &kind)| (&d.name, (d, kind)))
            .collect();
        // What was of a kind before a later file counts, and its parents.
        let was = |d: &Definition, of: fn(Kind) -> bool| d.kinds.iter().any(|(_, k)| of(*k));
        let was_a_type = |d: &Definition| was(d, |kind| matches!(kind, Kind::Type(_)));
        let of_types = parents_of(&by_name, |d, _| was_a_type(d));
        let was_a_faction = |d: &Definition| was(d, |kind| kind == Kind::Faction);
        let of_factions = parents_of(&by_name, |d, _| was_a_faction(d));
        let mut names = Names::new(&definitions, &kinds);
        let factions = definitions.iter().filter(|d| was_a_faction(d));
        names.factions = factions
            .map(|d| &d.name)
            .chain(of_factions.iter().copied())
            .cloned()
            .collect();
        let read = Reading {
            source,
            parameters: &parameters,
            names: &names,
            by_name: &by_name,
        };
        let mut types = Vec::new();
        let mut factions = Vec::new();
        let mut classes = Vec::new();
        for (i, (d, kind)) in definitions.iter().zip(kinds).enumerate() {
            let mut ty = None;
            match kind {
                Kind::Type(base) => {
                    ty = Some(TypeId(types.len() as u32));
                    let class = ClassId(i as u32);
                    types.push(read.build_type(d, class, base, mistakes));
                    read.check_replaced(d, mistakes);
                }
                Kind::Faction => factions.push(read.faction(d, mistakes)),
                // Read as what inherits it, for its mistakes alone.
                Kind::Nothing if of_factions.contains(&d.name) && !of_types.contains(&d.name) => {
                    read.faction(d, mistakes);
                }
                // Its children may set again what it says.
                Kind::Nothing => {
                    // What it inherits is checked where it is written.
                    let own = d.properties.iter().filter(|p| p.class == d.name);
                    for p in own.filter(|p| p.name != "class") {
                        read.check_property(d, p, mistakes);
                    }
                    read.check_replaced(d, mistakes);
                }
                Kind::Mistaken => {}
            }
            classes.push(Class {
                name: d.name.clone(),
                ty,
            });
        }
        let Names {
            types: by_name,
            classes: class_ids,
            ..
        } = names;
        Ok(Rules {
            parameters,
            roles: Roles::new(&by_name),
            types,
            by_name,
            classes,
            class_ids,
            factions,
        })
    }

    /// The class names in definition order, without `parameters`.
    pub fn classnames(&self) -> Vec<&str> {
        self.classes.iter().map(|c| c.name.as_str()).collect()
    }

    /// Whether `name` is a class name (`name in rules.classnames()`).
    pub fn has_class(&self, name: &str) -> bool {
        self.class_ids.contains_key(name)
    }

    /// The class called `name`.
    pub fn class_id(&self, name: &str) -> Option<ClassId> {
        self.class_ids.get(name).copied()
    }

    /// The name of a class these rules gave.
    pub fn class_name(&self, class: ClassId) -> &str {
        self.classes
            .get(class.0 as usize)
            .map_or("", |c| c.name.as_str())
    }

    /// The type a class is, if it is one.
    pub fn class_type(&self, class: ClassId) -> Option<TypeId> {
        self.classes.get(class.0 as usize).and_then(|c| c.ty)
    }

    /// Whether units of type `t` are of `class`: of the type itself or of
    /// a class it derives from.
    pub fn is_of_class(&self, t: TypeId, class: ClassId) -> bool {
        let t = self.ty(t);
        t.class == class || t.expanded_is_a.contains(&class)
    }

    /// The names of the factions, in definition order.
    pub fn factions(&self) -> Vec<String> {
        self.factions.iter().map(|f| f.name.clone()).collect()
    }

    /// The faction called `name`.
    pub fn faction_id(&self, name: &str) -> Option<FactionId> {
        let i = self.factions.iter().position(|f| f.name == name)?;
        Some(FactionId(i as u32))
    }

    /// The faction at `index` among [`Rules::factions`].
    pub(crate) fn faction_at(&self, index: usize) -> Option<FactionId> {
        (index < self.factions.len()).then_some(FactionId(index as u32))
    }

    /// The faction of an id these rules gave.
    #[expect(
        clippy::indexing_slicing,
        reason = "a FactionId comes from the same rules, whose factions do not change"
    )]
    pub fn faction(&self, id: FactionId) -> &Faction {
        &self.factions[id.0 as usize]
    }

    /// The number of resource types (`parameters nb_of_resource_types`,
    /// 2 by default, [`MAX_NB_OF_RESOURCE_TYPES`] at most).
    pub fn nb_of_resource_types(&self) -> usize {
        self.parameters.resource_types
    }

    /// Pads with zeros or truncates to the number of resource types.
    pub fn normalized_cost_or_resources(&self, lst: &[i64]) -> Vec<i64> {
        normalized(lst, self.nb_of_resource_types())
    }

    pub fn type_id(&self, name: &str) -> Option<TypeId> {
        self.by_name.get(name).copied()
    }

    /// `rules.unit_class(name)`.
    pub fn unit_type(&self, name: &str) -> Option<&UnitType> {
        self.type_id(name).map(|id| self.ty(id))
    }

    /// The unit type called `name`, to change it (tests change rules).
    pub fn unit_type_mut(&mut self, name: &str) -> Option<&mut UnitType> {
        let id = self.type_id(name)?;
        self.types.get_mut(id.0 as usize)
    }

    /// The unit type of an id this rules gave.
    #[expect(
        clippy::indexing_slicing,
        reason = "a TypeId comes from the same rules, whose types do not change in number"
    )]
    pub fn ty(&self, id: TypeId) -> &UnitType {
        &self.types[id.0 as usize]
    }

    /// All unit types in definition order.
    pub fn types(&self) -> &[UnitType] {
        &self.types
    }

    /// The type a faction uses instead of `t`, or `t`. A player whose
    /// faction the rules do not define uses every type as it is.
    pub fn equivalent(&self, faction: Option<FactionId>, t: TypeId) -> TypeId {
        faction
            .and_then(|f| self.faction(f).equivalents.get(&t))
            .copied()
            .unwrap_or(t)
    }

    /// What a faction calls `name`, a word that names no type: a computer
    /// player's script (`easy orc_easy`), or a role the rules lack. `name`
    /// if the faction says nothing of it.
    pub fn equivalent_name(&self, faction: Option<FactionId>, name: &str) -> String {
        faction
            .and_then(|f| self.faction(f).words.get(name).cloned())
            .unwrap_or_else(|| name.to_owned())
    }

    /// The name of the type a faction uses for a role: the role's type as
    /// the faction has it, or, when the rules lack the role,
    /// [`Rules::equivalent_name`] of the role's name.
    pub fn role_name(&self, faction: Option<FactionId>, role: Role) -> String {
        match self.roles.get(role) {
            Some(t) => self.ty(self.equivalent(faction, t)).name.clone(),
            None => self.equivalent_name(faction, role.name()),
        }
    }

    /// The types able to build, train, upgrade to, research or summon `t`,
    /// in definition order.
    pub fn get_makers(&self, t: TypeId) -> Vec<TypeId> {
        let summons = |ability: &TypeId| {
            matches!(
                &self.ty(*ability).effect,
                Some(Effect::Summon { items, .. }) if items.iter().any(|s| s.ty == t)
            )
        };
        (0..self.types.len())
            .map(|i| TypeId(i as u32))
            .filter(|&m| {
                let mt = self.ty(m);
                [
                    &mt.can_build,
                    &mt.can_train,
                    &mt.can_upgrade_to,
                    &mt.can_research,
                ]
                .iter()
                .any(|l| l.contains(&t))
                    || mt.can_use.iter().any(summons)
            })
            .collect()
    }

    /// The least damage of a hit (`parameters minimal_damage`), 0.17 by
    /// default.
    pub fn minimal_damage(&self) -> i64 {
        self.parameters.minimal_damage
    }
}

/// A class of the rules: its name, and the type it is if it is one.
#[derive(Clone, Debug)]
struct Class {
    name: String,
    ty: Option<TypeId>,
}

/// What a class of the rules defines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Type(BaseClass),
    Faction,
    /// It has no `class`: it only names what others derive from, and holds
    /// what they inherit.
    Nothing,
    /// It would have one but for a mistake.
    Mistaken,
}

/// The kind the `class` of `d` gives it, its own or its parents'.
fn kind(d: &Definition, mistakes: &mut Mistakes) -> Kind {
    let mut was = None;
    for p in d.replaced.iter().filter(|p| p.name == "class") {
        match kind_of(&p.words) {
            Ok(kind) => was = Some(kind),
            Err(e) => p.mistake(&e, mistakes),
        }
    }
    let Some(p) = d.properties.iter().find(|p| p.name == "class") else {
        return Kind::Nothing;
    };
    let kind = match (was, kind_of(&p.words)) {
        // What names the unit would name a unit that does not exist.
        (Some(Kind::Type(base)), Ok(Kind::Faction)) => {
            Err(format!("{} cannot become a faction", base.with_article()))
        }
        (_, kind) => kind,
    };
    kind.unwrap_or_else(|e| {
        p.mistake(&e, mistakes);
        Kind::Mistaken
    })
}

/// The kind that the words after `class` give.
fn kind_of(words: &[String]) -> Result<Kind, String> {
    let w = one(words)?;
    match BaseClass::from_name(w) {
        Some(base) => Ok(Kind::Type(base)),
        None if matches!(w, "faction" | "race") => Ok(Kind::Faction),
        None => Err(format!("{w} is not a class of the game")),
    }
}

/// What the classes whose kind is `of` derive from, or did before a mod
/// gave them, or a parent of theirs, another parent.
fn parents_of<'a>(
    by_name: &BTreeMap<&'a String, (&'a Definition, Kind)>,
    of: impl Fn(&Definition, Kind) -> bool,
) -> BTreeSet<&'a String> {
    let of_kind = by_name.values().filter(|(d, kind)| of(d, *kind));
    let mut to_follow: Vec<&Definition> = of_kind.map(|(d, _)| *d).collect();
    let mut found = BTreeSet::new();
    while let Some(d) = to_follow.pop() {
        let given = d.properties.iter().chain(&d.replaced);
        for parent in given.filter(|p| p.name == "is_a").flat_map(|p| &p.words) {
            if found.insert(parent) {
                to_follow.extend(by_name.get(parent).map(|(d, _)| *d));
            }
        }
    }
    found
}

/// Finds the kinds that are a mistake: a faction that derives from a type,
/// what takes its `class` from a mistaken one, and a class without a kind.
/// Of those, a parent that the rules lack is already a mistake. Else, if
/// nothing inherits its properties, its `class` is missing, or its name is a
/// mistake for the class it was to change.
fn check_kinds(definitions: &[Definition], kinds: &mut [Kind], mistakes: &mut Mistakes) {
    let by_name: BTreeMap<&String, &Definition> =
        definitions.iter().map(|d| (&d.name, d)).collect();
    let with_kinds: BTreeMap<&String, (&Definition, Kind)> = definitions
        .iter()
        .zip(&*kinds)
        .map(|(d, &kind)| (&d.name, (d, kind)))
        .collect();
    let used = parents_of(&with_kinds, |_, kind| kind != Kind::Nothing);
    let kind_of: BTreeMap<&String, Kind> = definitions
        .iter()
        .map(|d| &d.name)
        .zip(kinds.iter().copied())
        .collect();
    let has_kind = |name: &String, of: fn(Kind) -> bool| kind_of.get(name).is_some_and(|k| of(*k));
    let is_type = |kind| matches!(kind, Kind::Type(_));
    for (d, kind) in definitions.iter().zip(kinds) {
        let class = d.properties.iter().find(|p| p.name == "class");
        if class.is_some_and(|p| p.class != d.name && has_kind(&p.class, |k| k == Kind::Mistaken)) {
            *kind = Kind::Mistaken;
        }
        // As in `kind`, by a parent: what names the unit would name a unit
        // that does not exist.
        let (lost, what): (fn(Kind) -> bool, _) = match kind {
            Kind::Faction => (
                |kind| !matches!(kind, Kind::Type(_)),
                "cannot become a faction",
            ),
            _ => (|kind| kind == Kind::Nothing, "then has no class"),
        };
        if matches!(kind, Kind::Faction | Kind::Nothing)
            && d.kinds.iter().any(|(_, kind)| !lost(*kind))
            && let Some(file) = d.since_kind(lost)
            && let Some(at) = change_of_kind(d, file, &with_kinds)
        {
            *kind = Kind::Mistaken;
            at.mistake(&format!("{} {what}", d.name), mistakes);
        }
        // Else what names the faction would name a unit that does not exist.
        if *kind == Kind::Faction
            && let Some(parent) = d.ancestors.iter().find(|a| has_kind(a, is_type))
            && let Some(p) = class
        {
            *kind = Kind::Mistaken;
            // A faction between them is told, and not what derives from it.
            let between = d.ancestors.iter().filter_map(|a| with_kinds.get(a));
            let told = between
                .filter(|(a, k)| *k == Kind::Faction && !a.ancestors.contains(&d.name))
                .any(|(a, _)| a.ancestors.contains(parent));
            if told {
                continue;
            }
            let name = &d.name;
            let e =
                format!("the faction {name} cannot derive from {parent}, which is not a faction");
            let p = d.since("class").unwrap_or(p);
            let mut at = d
                .since("is_a")
                .filter(|is_a| is_a.line > p.line)
                .unwrap_or(p);
            // As for `culprit`, the line of the last file.
            let above = d.ancestors.iter().filter_map(|a| with_kinds.get(a));
            for p in above.flat_map(|(a, _)| [a.since("is_a"), a.since("class")]) {
                if let Some(p) = p.filter(|p| p.file > at.file) {
                    at = p;
                }
            }
            at.mistake(&e, mistakes);
        }
        if *kind != Kind::Nothing {
            continue;
        }
        if d.ancestors.iter().any(|a| !by_name.contains_key(a)) {
            *kind = Kind::Mistaken;
        } else if !d.properties.is_empty() && !used.contains(&d.name) {
            *kind = Kind::Mistaken;
            // Perhaps it is `class` that is misspelt.
            let names_a_type = |name: &String| by_name.contains_key(name);
            let unknown = d.properties.iter().find(|p| {
                p.class == d.name
                    && properties::written(&p.name).is_none()
                    && !names_a_type(&p.name)
            });
            if let Some(p) = unknown {
                p.unknown(mistakes);
                continue;
            }
            mistakes.add(d.line, || {
                format!(
                    "error in {}: it has no class, and nothing derives from it",
                    d.name
                )
            });
        }
    }
}

/// The types and the classes of the rules by name, which the properties
/// of a type name.
struct Names {
    types: BTreeMap<String, TypeId>,
    classes: BTreeMap<String, ClassId>,
    /// The factions, what was one, and what they derive from: each has words.
    factions: BTreeSet<String>,
    /// The names of which there are levels, such as `archer_level_1`.
    leveled: BTreeSet<String>,
}

impl Names {
    fn new(definitions: &[Definition], kinds: &[Kind]) -> Names {
        let mut types = BTreeMap::new();
        let mut classes = BTreeMap::new();
        let mut ids = 0u32;
        for (d, kind) in definitions.iter().zip(kinds) {
            classes.insert(d.name.clone(), ClassId(classes.len() as u32));
            match kind {
                Kind::Type(_) => {
                    types.insert(d.name.clone(), TypeId(ids));
                    ids = ids.saturating_add(1);
                }
                // The rules are refused for it once, and not again for each
                // line that names it.
                Kind::Mistaken => {
                    types.insert(d.name.clone(), TypeId(u32::MAX));
                }
                Kind::Faction | Kind::Nothing => {}
            }
        }
        let leveled = types.keys().filter_map(|t: &String| without_level(t));
        Names {
            leveled: leveled.map(str::to_owned).collect(),
            types,
            classes,
            factions: BTreeSet::new(),
        }
    }

    fn type_id(&self, w: &str) -> Result<TypeId, String> {
        let id = self.types.get(w).copied();
        id.ok_or_else(|| format!("{w} doesn't exist"))
    }

    fn type_ids(&self, words: &[String]) -> Result<Vec<TypeId>, String> {
        words.iter().map(|w| self.type_id(w)).collect()
    }

    fn class_id(&self, w: &str) -> Result<ClassId, String> {
        let id = self.classes.get(w).copied();
        id.ok_or_else(|| format!("{w} doesn't exist"))
    }

    fn class_ids(&self, words: &[String]) -> Result<Vec<ClassId>, String> {
        words.iter().map(|w| self.class_id(w)).collect()
    }
}

/// `name` without its `_level_<character>` ending, if it has one.
fn without_level(name: &str) -> Option<&str> {
    let (last, _) = name.char_indices().next_back()?;
    name.get(..last)?.strip_suffix("_level_")
}

/// The bytes of the texts together.
fn layers_size<S: AsRef<str>>(texts: &[S]) -> usize {
    texts
        .iter()
        .map(|s| s.as_ref().len())
        .fold(0, usize::saturating_add)
}

fn normalized(lst: &[i64], n: usize) -> Vec<i64> {
    let mut l = lst.to_vec();
    l.resize(n, 0);
    l
}

/// What a faction says of a word.
enum Word<'a> {
    /// The type it uses instead of a type.
    Type(TypeId, TypeId),
    /// What it calls a role that the rules lack, or a script.
    Other(&'a str),
}

/// What the properties of a class are read with.
struct Reading<'a> {
    source: &'a Source,
    parameters: &'a Parameters,
    names: &'a Names,
    by_name: &'a BTreeMap<&'a String, (&'a Definition, Kind)>,
}

impl Reading<'_> {
    /// A faction: the type it uses instead of each type it names, and what it
    /// calls the other words. A word that is neither a type nor a [`Role`] is
    /// taken as a computer player's script, which only `ai.txt` defines,
    /// unless what it stands for is a type.
    fn faction(&self, d: &Definition, mistakes: &mut Mistakes) -> Faction {
        let names = self.names;
        let mut faction = Faction {
            name: d.name.clone(),
            ..Faction::default()
        };
        // Those replaced first: what replaces them is what counts.
        for p in d.replaced.iter().chain(&d.properties) {
            if matches!(p.name.as_str(), "class" | "is_a") || mistakes.has(p.line) {
                continue;
            }
            if PARAMETERS.contains(&p.name.as_str()) {
                p.mistake("only parameters have this property", mistakes);
                continue;
            }
            if !names.types.contains_key(&p.name) && properties::written(&p.name).is_some() {
                if !told_by_a_parent(d, Kind::Faction, p, self.by_name) {
                    self.misplaced(d, p, "a faction", mistakes);
                }
                continue;
            }
            let read = self.word(p).map(|word| match word {
                Word::Type(t, own) => {
                    faction.equivalents.insert(t, own);
                }
                Word::Other(own) => {
                    faction.words.insert(p.name.clone(), own.to_owned());
                    let place = self.source.place(p.line);
                    faction.places.insert(p.name.clone(), place);
                }
            });
            if let Err(e) = read {
                p.mistake(&e, mistakes);
            }
        }
        // What it says of `peasant` goes for `peasant_level_1` too, unless it
        // says something of that.
        let given = faction.equivalents.clone();
        for (name, &t) in &names.types {
            let Some(name) = without_level(name) else {
                continue;
            };
            let of_a_type = names.types.get(name).and_then(|t| given.get(t));
            let of_a_role = || faction.words.get(name).and_then(|w| names.types.get(w));
            if let Some(&own) = of_a_type.or_else(of_a_role) {
                faction.equivalents.entry(t).or_insert(own);
            }
        }
        faction
    }

    /// What a faction says of the word `p`: the type it uses instead of a type,
    /// or what it calls the word. A word that is neither a type nor a [`Role`]
    /// is taken as a computer player's script, which only `ai.txt` defines,
    /// unless what it stands for is a type.
    fn word<'p>(&self, p: &'p Property) -> Result<Word<'p>, String> {
        let names = self.names;
        let w = one(&p.words)?;
        if let Some(&t) = names.types.get(&p.name) {
            return Ok(Word::Type(t, names.type_id(w)?));
        }
        // A name that only stands for its levels, `archer` of
        // `archer_level_1`, is as good as a type.
        let is_a_role = Role::ALL.iter().any(|r| r.name() == p.name);
        if is_a_role || names.leveled.contains(&p.name) {
            names.type_id(w)?;
        } else if names.types.contains_key(w) {
            return Err(format!("{} doesn't exist", p.name));
        }
        Ok(Word::Other(w))
    }

    /// Whether `p` is right for the kind `kind`.
    fn suits(&self, p: &Property, kind: Kind) -> bool {
        let written = properties::written(&p.name).is_some();
        match kind {
            Kind::Type(base) => properties::is_held_by(&p.name, base) && self.of(p, base).is_ok(),
            // It has only words.
            Kind::Faction => !written,
            Kind::Nothing | Kind::Mistaken => true,
        }
    }

    /// Reads `p` as a type of `base` has it. The error is what is wrong.
    fn of(&self, p: &Property, base: BaseClass) -> Result<(), String> {
        let mut t = UnitType::new("", ClassId(0), base, self.parameters.resource_types);
        t.set(p, self.parameters, self.names)
    }

    /// Reads a property that the game has as a type of any kind has it. The
    /// error is what is wrong with it for every kind.
    fn of_any_kind(&self, p: &Property) -> Result<(), String> {
        let mut read = Err(String::new());
        for &base in properties::holders(&p.name) {
            read = self.of(p, base);
            if read.is_ok() {
                break;
            }
        }
        read
    }

    /// Adds what is wrong with `p` whatever has it, as a class without a kind.
    fn check_property(&self, d: &Definition, p: &Property, mistakes: &mut Mistakes) {
        if properties::written(&p.name).is_none() {
            if !self.names.factions.contains(&d.name) {
                p.unknown(mistakes);
            } else if let Err(e) = self.word(p) {
                p.mistake(&e, mistakes);
            }
        } else if let Err(e) = self.of_any_kind(p) {
            p.mistake(&e, mistakes);
        }
    }

    /// Adds the mistakes of what later lines replaced in `d`, each read for the
    /// kind that `d` had at the end of its file.
    fn check_replaced(&self, d: &Definition, mistakes: &mut Mistakes) {
        // A `class` further down in the same file.
        let class = d.since("class");
        let before = |p: &Property| class.is_some_and(|c| c.file == p.file && p.opened < c.opened);
        // One that says what a parent gives changes nothing.
        let mut parents = d.words("is_a").iter().filter_map(|a| self.by_name.get(a));
        let as_a_parent =
            parents.any(|(_, kind)| class.is_some_and(|c| kind_of(&c.words) == Ok(*kind)));
        for p in d.replaced.iter().filter(|p| p.name != "class") {
            match d.kind_at(p.file) {
                Kind::Type(base) if as_a_parent || !before(p) => {
                    if properties::written(&p.name).is_none() {
                        p.unknown(mistakes);
                    } else if !properties::is_held_by(&p.name, base) {
                        let e = format!("{} has no such property", base.with_article());
                        p.mistake(&e, mistakes);
                    } else if let Err(e) = self.of(p, base) {
                        p.mistake(&e, mistakes);
                    }
                }
                Kind::Type(_) | Kind::Nothing => self.check_property(d, p, mistakes),
                Kind::Faction | Kind::Mistaken => {}
            }
        }
    }

    /// The line that made the property `p` of `d`, right for some kind, wrong
    /// for its own: the last of those that together make the mistake. They are
    /// `p`, each `is_a` through which `d` inherits it, and the line that gave `d`
    /// the kind it has. In one file, a `class` of a later definition comes after
    /// `p`, and an `is_a` counts for `p`.
    fn culprit<'a>(&'a self, d: &'a Definition, p: &'a Property) -> &'a Property {
        let inherits = p.class != d.name;
        let is_a = d.since("is_a").filter(|_| inherits).map(|p| &**p);
        let mut found = is_a.unwrap_or(p);
        let between = d.ancestors.iter().filter(|a| inherits && **a != p.class);
        let between = between.filter_map(|a| self.by_name.get(a));
        let has_it = |d: &&Definition| d.properties.iter().any(|q| q.line == p.line);
        let between = between.map(|(a, _)| *a).filter(has_it);
        let above = between.filter_map(|a| a.since("is_a")).map(|p| &**p);
        for other in std::iter::once(p).chain(above) {
            if other.file > found.file {
                found = other;
            }
        }
        let wrong = |kind| !self.suits(p, kind);
        if let Some(file) = d.since_kind(wrong)
            && file > found.file
        {
            return change_of_kind(d, file, self.by_name).unwrap_or(found);
        }
        match d.since("class") {
            Some(class) if class.file == found.file && found.opened < class.opened => class,
            _ => found,
        }
    }

    /// Adds that `d`, which is `a_kind`, has the property `p` that its kind
    /// lacks.
    fn misplaced(&self, d: &Definition, p: &Property, a_kind: &str, mistakes: &mut Mistakes) {
        let (name, class) = (&p.name, &p.class);
        // A faction has a word for each unit and each script it names. What was
        // one, or derives from one, has them too.
        let of_a_faction = self.names.factions.contains(class)
            || d.kinds.iter().any(|(_, kind)| *kind == Kind::Faction)
            || d.ancestors.iter().any(|a| self.names.factions.contains(a));
        if properties::written(name).is_none() && !of_a_faction {
            p.unknown(mistakes);
            return;
        }
        let at = self.culprit(d, p);
        let what = if at.line == p.line {
            format!("{a_kind} has no such property")
        } else if at.class == *class {
            format!("{a_kind} has no {name}")
        } else {
            format!("{a_kind} has no {name}, which {class} has")
        };
        at.mistake(&what, mistakes);
    }

    /// The type that the class `d` defines, but for what is a mistake.
    fn build_type(
        &self,
        d: &Definition,
        class: ClassId,
        base: BaseClass,
        mistakes: &mut Mistakes,
    ) -> UnitType {
        let (parameters, names) = (self.parameters, self.names);
        let told = |p: &Rc<Property>| told_by_a_parent(d, Kind::Type(base), p, self.by_name);
        let mut t = UnitType::new(&d.name, class, base, parameters.resource_types);
        for p in d.properties.iter() {
            if p.name == "class" || mistakes.has(p.line) {
                continue;
            }
            let held = properties::is_held_by(&p.name, base);
            if !held && told(p) {
                continue;
            }
            if !held {
                self.misplaced(d, p, base.with_article(), mistakes);
            } else if let Err(e) = t.set(p, parameters, names)
                && !told(p)
            {
                // Right for another kind: the mistake is where `d` came to
                // have it.
                let at = if self.of_any_kind(p).is_ok() {
                    self.culprit(d, p)
                } else {
                    p
                };
                at.mistake(&e, mistakes);
            }
        }
        // A parent that the rules lack is already a mistake.
        t.expanded_is_a = names.class_ids(&d.ancestors).unwrap_or_default();
        // Two ways of the original's older rules to say more than they write.
        if d.properties.iter().any(|p| p.name == "sight_range") && t.stats.sight_range == PRECISION
        {
            t.stats.sight_range = 12 * PRECISION;
            t.stats.bonus_height = 1;
        }
        if d.properties.iter().any(|p| p.name == "special_range") {
            t.stats.range = 12 * PRECISION;
            t.stats.minimal_range = 4 * PRECISION;
            t.stats.is_ballistic = true;
        }
        t
    }
}

/// The line of a file that changed the kind of `d`: its `class` or its `is_a`,
/// else one of its ancestors'.
fn change_of_kind<'a>(
    d: &'a Definition,
    file: usize,
    by_name: &BTreeMap<&'a String, (&'a Definition, Kind)>,
) -> Option<&'a Property> {
    let above = d.ancestors.iter().filter_map(|a| by_name.get(a));
    let above = above.map(|(a, _)| *a);
    let lines = std::iter::once(d).chain(above).map(|d| d.lines_of(file));
    lines
        .filter_map(|lines| lines.min_by_key(|p| p.name != "class"))
        .next()
}

/// Whether a parent of `d` of the same kind has the property `p`, which is
/// a mistake in `d`: then it is one in the parent too, and told there.
fn told_by_a_parent(
    d: &Definition,
    kind: Kind,
    p: &Rc<Property>,
    by_name: &BTreeMap<&String, (&Definition, Kind)>,
) -> bool {
    let parents = d.words("is_a").iter().filter_map(|name| by_name.get(name));
    parents
        // Of classes that derive from each other, each would leave it to
        // the other.
        .filter(|(parent, _)| parent.name != d.name && !parent.ancestors.contains(&d.name))
        .any(|(parent, k)| *k == kind && parent.properties.iter().any(|q| Rc::ptr_eq(p, q)))
}

impl UnitType {
    /// Sets what the property `p` says. The error is what is wrong with
    /// it.
    fn set(&mut self, p: &Property, parameters: &Parameters, names: &Names) -> Result<(), String> {
        let written = properties::written(&p.name).unwrap_or(Written::Words);
        let words = p.words.as_slice();
        let of_its_file = parameters.at_the_end_of.get(&p.file).copied();
        let of_its_file = of_its_file.unwrap_or(parameters.resource_types);
        let amounts = |words| {
            let known = [p.resource_types, of_its_file];
            amounts(words, known, parameters.resource_types)
        };
        let resource = |w: &String| resource(w, p.resource_types.max(of_its_file));
        let layer = |w: &str| match AirGround::parse(w) {
            Some(AirGround::Water) | None => None,
            layer => layer,
        };
        match (p.name.as_str(), written) {
            ("airground_type", _) => {
                let w = one(words)?;
                self.airground_type = AirGround::parse(w).ok_or_else(|| unknown(w))?;
            }
            ("cost", _) => self.cost = amounts(words)?,
            ("storage_bonus", _) => self.storage_bonus = amounts(words)?,
            ("storable_resource_types", _) => {
                self.storable_resource_types =
                    words.iter().map(resource).collect::<Result<_, _>>()?;
            }
            ("resource_type", _) => {
                self.resource_type = Some(resource(&one(words)?.to_owned())?);
            }
            ("requirements", _) => self.requirements = names.class_ids(words)?,
            ("is_a", _) => self.is_a = names.class_ids(words)?,
            ("can_build", _) => self.can_build = names.type_ids(words)?,
            ("can_train", _) => self.can_train = names.type_ids(words)?,
            ("can_use", _) => self.can_use = names.type_ids(words)?,
            ("can_research", _) => self.can_research = names.type_ids(words)?,
            ("can_upgrade_to", _) => self.can_upgrade_to = names.type_ids(words)?,
            ("target_types", _) => self.target_types = known(words, layer)?,
            ("harm_target_type", _) => self.harm_target_type = known(words, HarmTarget::parse)?,
            ("speed_on_terrain", _) => self.speed_on_terrain = speeds(words)?,
            ("effect", _) => {
                let type_id = |w: &str| names.types.get(w).copied();
                self.effect = Some(Effect::parse(self.base, words, type_id)?);
            }
            ("effect_target", _) => {
                let w = one(words)?;
                self.effect_target = Some(EffectTarget::parse(w).ok_or_else(|| unknown(w))?);
            }
            ("damage_vs", _) => self.damage_vs = versus(words, names)?,
            ("armor_vs", _) => self.armor_vs = versus(words, names)?,
            // Any value, 0 too, turned these on in the original.
            ("splash" | "special_range", _) => match one(words)? {
                "1" if p.name == "splash" => self.splash = true,
                // See `build_type`.
                "1" => {}
                w => return Err(format!("{w} is not 1, the only value it takes")),
            },
            (name, written) => {
                let w = one(words)?;
                let value = match (name, w) {
                    ("effect_range", "square") => 6 * PRECISION,
                    ("effect_range", "nearby") => 12 * PRECISION,
                    ("effect_range", "anywhere") => INFINITE,
                    _ if written == Written::Decimal => decimal_or_inf(w)?,
                    _ => whole(w)?,
                };
                if let Some(stat) = Stat::parse(name) {
                    // Armor below 0 makes each hit worse. Mana below 0 to
                    // start with means all of it, as 0 does.
                    let value = match stat {
                        Stat::Armor | Stat::ManaStart => value,
                        _ => not_negative(w, value)?,
                    };
                    self.stats.set(stat, value);
                } else if let Some(stat) = name.strip_suffix("_bonus").and_then(Stat::parse) {
                    self.bonuses.push((stat, value));
                }
            }
        }
        Ok(())
    }
}

/// An amount of each resource type: as many as the rules had where they are
/// written, or at the end of that file, which are `known`. A type that a
/// later file adds counts for 0: what a file says does not depend on the
/// files it is played with.
fn amounts(words: &[String], known: [usize; 2], types: usize) -> Result<Vec<i64>, String> {
    let given = words.len();
    if !known.contains(&given) {
        let s = if given == 1 { "" } else { "s" };
        let [there, _] = known;
        return Err(format!(
            "it gives {given} amount{s}, and the number of resource types is {there}"
        ));
    }
    let mut amounts = words
        .iter()
        .map(|w| not_negative(w, decimal(w)?))
        .collect::<Result<Vec<_>, _>>()?;
    amounts.resize(types, 0);
    Ok(amounts)
}

/// The number of a resource type, one of the first `types`.
fn resource(w: &str, types: usize) -> Result<i64, String> {
    let n = whole(w)?;
    match usize::try_from(n) {
        Ok(i) if i < types => Ok(n),
        _ => Err(format!("there is no resource type {w}")),
    }
}

/// A speed on each terrain: `marsh 1 ford 1`.
fn speeds(words: &[String]) -> Result<Vec<(String, i64)>, String> {
    let mut speeds: Vec<(String, i64)> = Vec::new();
    let mut named = BTreeSet::new();
    for pair in words.chunks(2) {
        let [terrain, speed] = pair else {
            return Err(format!("no speed is after {}", pair.concat()));
        };
        if !named.insert(terrain) {
            return Err(format!("{terrain} is given twice"));
        }
        speeds.push((terrain.clone(), not_negative(speed, decimal(speed)?)?));
    }
    Ok(speeds)
}

/// A value against each class, written after the classes it is for: `a b 2
/// c 3`.
fn versus(words: &[String], names: &Names) -> Result<Vec<(ClassId, i64)>, String> {
    let mut values: Vec<(ClassId, i64)> = Vec::new();
    let mut classes: Vec<(&String, ClassId)> = Vec::new();
    for w in words {
        let value = match decimal(w) {
            Ok(value) => value,
            // A number, but too large.
            Err(e) if is_number(w) => return Err(e),
            Err(_) => {
                classes.push((w, names.class_id(w)?));
                continue;
            }
        };
        if classes.is_empty() {
            return Err(format!("no class is before {w}"));
        }
        for (name, class) in classes.drain(..) {
            if values.iter().any(|(c, _)| *c == class) {
                return Err(format!("{name} is given twice"));
            }
            values.push((class, value));
        }
    }
    match classes.first() {
        Some((name, _)) => Err(format!("no value is after {name}")),
        None => Ok(values),
    }
}

/// The computer player scripts of `ai.txt`, by name, in definition order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiScripts {
    scripts: Vec<(String, Script)>,
    /// What went wrong while reading.
    pub warnings: Vec<Problem>,
}

impl AiScripts {
    /// `load_ai`: reads the `ai.txt` texts of the layers, joined with a line
    /// break as the original's resource loader does. A second `def` of the
    /// same name restarts that script.
    ///
    /// Scripts over one of the limits ([`crate::defs::MAX_TEXT_BYTES`],
    /// [`MAX_DEFINITIONS`]...) are refused: they load as no scripts with a
    /// warning that says which limit.
    pub fn load<S: AsRef<str>>(texts: &[S]) -> AiScripts {
        let mut ai = AiScripts::default();
        let read = check_size(layers_size(texts))
            .map(|()| Source::new(texts))
            .and_then(|source| ai.read(&source));
        if let Err(e) = read {
            return AiScripts {
                scripts: Vec::new(),
                warnings: vec![Problem::new(
                    FileLine::default(),
                    format!("the computer player scripts are refused: {e}"),
                )],
            };
        }
        ai
    }

    /// What is wrong with the scripts when they are played with `rules`: the
    /// warnings of reading them, each unit to get that the rules lack, and
    /// each script that a faction names and that is not there.
    pub fn check(&self, rules: &Rules) -> Vec<Problem> {
        let mut mistakes = self.warnings.clone();
        for (_, script) in &self.scripts {
            script.plan(rules, &mut mistakes);
        }
        for faction in &rules.factions {
            let scripts = faction.words.iter().filter(|(word, own)| {
                rules.type_id(own).is_none() && Role::ALL.iter().all(|r| r.name() != *word)
            });
            for (word, own) in scripts {
                if let Some(missing) = [word, own].into_iter().find(|n| self.get(n).is_none()) {
                    let place = faction.places.get(word).cloned().unwrap_or_default();
                    let faction = &faction.name;
                    let what = format!("error in {faction}.{word}: ai.txt has no script {missing}");
                    mistakes.push(Problem::new(place, what));
                }
            }
        }
        mistakes
    }

    fn read(&mut self, source: &Source) -> Result<(), String> {
        let lines = code_lines_within_limits(&source.text)?;
        for &line in &source.unfinished {
            let what = "a backslash ends the last line of the file";
            self.warnings.push(Problem::new(source.place(line), what));
        }
        let mut scripts: Vec<(String, Vec<Line>)> = Vec::new();
        let mut name: Option<String> = None;
        for (number, line) in lines {
            let words: Vec<&str> = line.split_whitespace().collect();
            let Some(&w0) = words.first() else {
                continue;
            };
            if w0 == "def" {
                let Some(n) = words.get(1) else {
                    let place = source.place(number);
                    self.warnings
                        .push(Problem::new(place, "a def without a name"));
                    continue;
                };
                let n = (*n).to_owned();
                let count = scripts.len();
                match scripts.iter_mut().find(|(k, _)| *k == n) {
                    Some(e) => e.1.clear(),
                    None if count >= MAX_DEFINITIONS => {
                        return Err(format!("more than {MAX_DEFINITIONS} scripts"));
                    }
                    None => scripts.push((n.clone(), Vec::new())),
                }
                name = Some(n);
            } else if let Some(n) = &name {
                if let Some(e) = scripts.iter_mut().find(|(k, _)| k == n) {
                    e.1.push(Line {
                        text: line,
                        place: source.place(number),
                    });
                }
            } else {
                let place = source.place(number);
                self.warnings
                    .push(Problem::new(place, "'def <AI_name>' is missing above it"));
            }
        }
        self.scripts = scripts
            .into_iter()
            .map(|(n, lines)| {
                let script = Script::parse(&n, lines, &mut self.warnings);
                (n, script)
            })
            .collect();
        Ok(())
    }

    /// `get_ai(name)`: a script.
    pub(crate) fn get(&self, name: &str) -> Option<&Script> {
        self.scripts.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    /// `get_ai_names()`, in definition order.
    pub fn names(&self) -> Vec<&str> {
        self.scripts.iter().map(|(k, _)| k.as_str()).collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::defs::sentences;

    /// The rules of `text`, which have no mistake.
    fn loaded(text: &str) -> Rules {
        Rules::load(&[text]).unwrap()
    }

    /// Why the rules of `text` are refused, after the words that all
    /// refusals share.
    fn refused(text: &str) -> String {
        refused_layers(&[text])
    }

    fn refused_layers<S: AsRef<str>>(texts: &[S]) -> String {
        let e = Rules::load(texts).unwrap_err();
        e.strip_prefix("the rules are refused: ")
            .unwrap()
            .to_owned()
    }

    /// Why a soldier of two resource types with this line is refused. The
    /// line is the fourth.
    fn refused_line(line: &str) -> String {
        refused(&format!("def b\ndef a\nclass soldier\n{line}\n"))
    }

    #[test]
    fn a_class_inherits_through_is_a_and_expands_its_ancestors() {
        let r = Rules::load(&[
            "def a\nclass soldier\nhp_max 3\ndef b\nis_a a\nspeed 2\ndef c\nis_a b\n",
        ])
        .unwrap();
        assert_eq!(r.unit_type("c").unwrap().stats.hp_max, 3000);
        assert_eq!(r.unit_type("c").unwrap().stats.speed, 2000);
        let ancestors = &r.unit_type("c").unwrap().expanded_is_a;
        let names: Vec<&str> = ancestors.iter().map(|&c| r.class_name(c)).collect();
        assert_eq!(names, ["b", "a"]);
    }

    #[test]
    fn class_race_means_class_faction() {
        let r = Rules::load(&["def human\nclass race\n"]).unwrap();
        assert_eq!(r.factions(), ["human"]);
    }

    #[test]
    fn each_kind_of_effect_is_read_with_its_arguments() {
        let r = Rules::load(&["def u\nclass upgrade\neffect apply_bonus armor\n\
             def s\nclass ability\neffect summon 120 2 dragon\n\
             def d\nclass ability\neffect raise_dead 600 zombie\n\
             def r\nclass ability\neffect resurrection 6\n\
             def c\nclass ability\neffect conversion\n\
             def dragon\nclass soldier\ndef zombie\nclass soldier\n"])
        .unwrap();
        let effect = |name: &str| r.unit_type(name).unwrap().effect.clone().unwrap();
        assert_eq!(effect("u"), Effect::ApplyBonus(Stat::Armor));
        assert_eq!(
            effect("s"),
            Effect::Summon {
                decay: 120_000,
                items: vec![Summoned {
                    count: 2,
                    ty: r.type_id("dragon").unwrap()
                }]
            }
        );
        assert_eq!(
            effect("d"),
            Effect::RaiseDead {
                decay: 600_000,
                items: vec![Summoned {
                    count: 1,
                    ty: r.type_id("zombie").unwrap()
                }]
            }
        );
        assert_eq!(effect("r"), Effect::Resurrection { count: 6 });
        assert_eq!(effect("c"), Effect::Conversion);
    }

    #[test]
    fn target_kinds_are_read() {
        let r = loaded(
            "def a\nclass soldier\ntarget_types air\nharm_target_type undead unit\n\
             def b\nis_a a\nharm_target_type\n\
             def s\nclass ability\neffect recall\neffect_target ask\n",
        );
        let a = r.unit_type("a").unwrap();
        assert_eq!(a.target_types, [AirGround::Air]);
        assert_eq!(a.harm_target_type, [HarmTarget::Undead, HarmTarget::Unit]);
        // A list left empty takes nothing of the parent's.
        assert_eq!(r.unit_type("b").unwrap().harm_target_type, []);
        assert_eq!(
            r.unit_type("s").unwrap().effect_target,
            Some(EffectTarget::Ask)
        );
    }

    #[test]
    fn a_value_that_cannot_be_read_refuses_the_rules() {
        for (line, mistake) in [
            ("hp_max fourty", "a.hp_max: fourty is not a number"),
            ("hp_max", "a.hp_max: a value is missing"),
            ("hp_max 40 50", "a.hp_max: it takes one value, not 2"),
            ("hp_max -40", "a.hp_max: -40 is below 0"),
            ("hp_max -0.0009", "a.hp_max: -0.0009 is below 0"),
            ("hp_max 3000000", "a.hp_max: 3000000 is too large"),
            (
                "food_provided 9223372036854775807",
                "a.food_provided: 9223372036854775807 is too large",
            ),
            (
                "special_range 0",
                "a.special_range: 0 is not 1, the only value it takes",
            ),
            (
                "food_cost 99999999999999999999",
                "a.food_cost: 99999999999999999999 is too large",
            ),
            ("splash 0", "a.splash: 0 is not 1, the only value it takes"),
            ("food_cost 1.5", "a.food_cost: 1.5 is not a whole number"),
            (
                "airground_type sea",
                "a.airground_type: sea is not a word that this property takes",
            ),
            (
                "target_types air sea",
                "a.target_types: sea is not a word that this property takes",
            ),
            (
                "harm_target_type b",
                "a.harm_target_type: b is not a word that this property takes",
            ),
            ("damage_vs b", "a.damage_vs: no value is after b"),
            ("damage_vs b 99999999", "a.damage_vs: 99999999 is too large"),
            ("damage_vs b 1e20", "a.damage_vs: 1e20 is too large"),
            ("cost inf 0", "a.cost: inf is not a number"),
            (
                "speed_on_terrain marsh inf",
                "a.speed_on_terrain: inf is not a number",
            ),
            (
                "speed_on_terrain marsh 1 marsh 2",
                "a.speed_on_terrain: marsh is given twice",
            ),
            ("damage_vs 2 b 3", "a.damage_vs: no class is before 2"),
            ("damage_vs b 2 b 3", "a.damage_vs: b is given twice"),
            (
                "speed_on_terrain marsh",
                "a.speed_on_terrain: no speed is after marsh",
            ),
            (
                "speed_on_terrain marsh slow",
                "a.speed_on_terrain: slow is not a number",
            ),
        ] {
            assert_eq!(refused_line(line), format!("line 4: error in {mistake}"));
        }
        // An armor, a bonus and the mana to start with can be below 0.
        let r = loaded("def a\nclass soldier\narmor -1\ndamage_bonus -2\nmana_start -1\n");
        assert_eq!(r.unit_type("a").unwrap().stats.mana_start, -1000);
        assert_eq!(r.unit_type("a").unwrap().stats.armor, -1000);
        assert_eq!(r.unit_type("a").unwrap().bonus(Stat::Damage), -2000);
    }

    #[test]
    fn an_effect_that_cannot_be_read_refuses_the_rules() {
        for (class, effect, mistake) in [
            ("ability", "fly", "fly is not an effect of an ability"),
            (
                "ability",
                "bonus armor 1",
                "bonus is not an effect of an ability",
            ),
            ("upgrade", "recall", "recall is not an effect of an upgrade"),
            ("upgrade", "bonus armour 1", "armour is not a statistic"),
            (
                "upgrade",
                "apply_bonus food_provided",
                "food_provided has no bonus to apply",
            ),
            (
                "upgrade",
                "bonus armor",
                "bonus has too few words after it, or too many",
            ),
            (
                "upgrade",
                "bonus collision 0.5",
                "0.5 is not a whole number",
            ),
            (
                "upgrade",
                "bonus collision 9223372036854775807",
                "9223372036854775807 is too large",
            ),
            (
                "ability",
                "recall all",
                "recall has too few words after it, or too many",
            ),
            ("ability", "summon soon b", "soon is not a number"),
            ("ability", "summon 10", "the units are missing"),
            ("ability", "summon 10 b 2", "no unit is after 2"),
            ("ability", "summon 10 -2 b", "-2 is not a number of units"),
            ("ability", "summon 10 2 3 b", "no unit is before 3"),
            (
                "ability",
                "summon 10 10001 b",
                "10001 is more than 10000 units",
            ),
            ("ability", "resurrection 1.5", "1.5 is not a whole number"),
            ("ability", "", "the effect is missing"),
        ] {
            assert_eq!(
                refused(&format!(
                    "def b\nclass soldier\ndef a\nclass {class}\neffect {effect}\n"
                )),
                format!("line 5: error in a.effect: {mistake}")
            );
        }
        let r = loaded("def a\nclass upgrade\neffect bonus armor 1.5 -2\n");
        assert_eq!(
            r.unit_type("a").unwrap().effect,
            Some(Effect::Bonus {
                stat: Stat::Armor,
                value: 1500,
                per_level: -2000
            })
        );
    }

    #[test]
    fn a_property_given_twice_in_a_definition_refuses_the_rules() {
        assert_eq!(
            refused_line("hp_max 40\nspeed 1\nhp_max 5"),
            "line 6: error in a.hp_max: it is given twice in the same definition"
        );
        // Given again in a later definition, a mistake is still one.
        assert_eq!(
            refused(
                "def u\nclass upgrade\neffect recall\ndef u\nclass upgrade\neffect bonus armor 1\n"
            ),
            "line 3: error in u.effect: recall is not an effect of an upgrade"
        );
        assert_eq!(
            refused("def a\nclass soldier\nhp_max x\ndef a\nhp_max 5\n"),
            "line 3: error in a.hp_max: x is not a number"
        );
        // A later definition of the class, as in a mod, changes it.
        let r = loaded("def a\nclass soldier\nhp_max 40\ndef a\nhp_max 5\n");
        assert_eq!(r.unit_type("a").unwrap().stats.hp_max, 5000);
    }

    /// An amount is given for each resource type that the rules have where
    /// it is written: a map can add a type to the rules of the game.
    #[test]
    fn a_cost_gives_an_amount_of_each_resource_type() {
        assert_eq!(
            refused_line("cost 4"),
            "line 4: error in a.cost: it gives 1 amount, and the number of resource types is 2"
        );
        assert_eq!(
            refused_line("cost 4 0 9"),
            "line 4: error in a.cost: it gives 3 amounts, and the number of resource types is 2"
        );
        assert_eq!(
            refused_line("storable_resource_types 0 2"),
            "line 4: error in a.storable_resource_types: there is no resource type 2"
        );
        // A class that counts on no resource can be above the number of them.
        let r = loaded(
            "def f\nclass faction\ndef gold\nclass deposit\nresource_type 0\n\
             def parameters\nnb_of_resource_types 1\n\
             def a\nclass soldier\ncost 3\nspeed_on_terrain marsh 1.5\nhp_regen -0\n",
        );
        assert_eq!(r.unit_type("a").unwrap().cost, [3000]);
        assert_eq!(
            r.unit_type("a").unwrap().speed_on_terrain,
            [("marsh".to_owned(), 1500)]
        );
        let game = "def a\nclass soldier\ncost 4 1\n";
        // What a mod says is right or wrong whatever map comes after it.
        let more = "def parameters\nnb_of_resource_types 3\n";
        assert_eq!(
            refused_layers(&[game, "def a\ncost 5 5 5\n", more]),
            "text 2, line 2: error in a.cost: it gives 3 amounts, and the number of resource types is 2"
        );
        let below = "def a\ncost 5 5 5\ndef parameters\nnb_of_resource_types 3\n";
        let r = Rules::load(&[game, below, "def parameters\nnb_of_resource_types 4\n"]).unwrap();
        assert_eq!(r.unit_type("a").unwrap().cost, [5000, 5000, 5000, 0]);
        let map = "def parameters\nnb_of_resource_types 3\ndef b\nclass soldier\n";
        let r = Rules::load(&[game.to_owned(), format!("{map}cost 0 0 9\n")]).unwrap();
        assert_eq!(r.nb_of_resource_types(), 3);
        assert_eq!(r.unit_type("a").unwrap().cost, [4000, 1000, 0]);
        assert_eq!(r.unit_type("b").unwrap().cost, [0, 0, 9000]);
        assert_eq!(
            refused_layers(&[game.to_owned(), format!("{map}cost 0 9\n")]),
            "text 2, line 5: error in b.cost: it gives 2 amounts, and the number of resource types is 3"
        );
    }

    #[test]
    fn a_class_of_no_kind_refuses_the_rules_unless_another_derives_from_it() {
        assert_eq!(
            refused("def a\nclass solder\n"),
            "line 2: error in a.class: solder is not a class of the game"
        );
        assert_eq!(
            refused("def a\nclas soldier\nhp_max 5\n"),
            "line 2: error in a.clas: the game has no such property"
        );
        assert_eq!(
            refused("def f\nclass faction\ndeff parameters\nminimal_damage 1\n"),
            "line 4: error in f.minimal_damage: only parameters have this property"
        );
        assert_eq!(
            refused("def a\nclass soldier\n\ndef b\nhp_max 5\n"),
            "line 4: error in b: it has no class, and nothing derives from it"
        );
        // What it holds is checked, though each child sets it again.
        assert_eq!(
            refused("def b\nhp_max x\ndef a\nclass soldier\nis_a b\nhp_max 1\n"),
            "line 2: error in b.hp_max: x is not a number"
        );
        // A parent misspelt is the mistake, not the class it leaves out.
        assert_eq!(
            sentences(
                &Rules::check(&["def a\nclass building\ncan_train c\ndef c\nis_a aa\nhp_max 5\n"])
                    .unwrap_err()
            ),
            ["line 5: error in c.is_a: aa doesn't exist"]
        );
        // The class that a misspelt parent leaves without a child is right.
        assert_eq!(
            refused("def b\nhp_max 4\ndef a\nclass soldier\nis_a bb\n"),
            "line 5: error in a.is_a: bb doesn't exist"
        );
        // A mod gives the only child of a parent another parent.
        let r = loaded(
            "def p\nhp_max 4\ndef q\nis_a p\ndef a\nclass soldier\nis_a q\n\
             def q\nis_a o\ndef o\nhp_max 7\n",
        );
        assert_eq!(r.unit_type("a").unwrap().stats.hp_max, 7000);
        let r = loaded(
            "def b\nhp_max 5\ndef a\nclass soldier\nis_a b\n\
             def o\nhp_max 7\ndef a\nis_a o\n",
        );
        assert_eq!(r.unit_type("a").unwrap().stats.hp_max, 7000);
        // Nor does it count that it derives from itself.
        assert_eq!(
            refused("def b\nis_a b\nhp_max 5\n"),
            "line 1: error in b: it has no class, and nothing derives from it"
        );
        let r = loaded("def b\nhp_max 5\ndef a\nclass soldier\nis_a b\ndef named\n");
        assert_eq!(r.unit_type("a").unwrap().stats.hp_max, 5000);
        assert!(r.has_class("named"));
    }

    #[test]
    fn a_line_outside_a_definition_and_a_parameter_the_game_lacks_refuse_the_rules() {
        for (text, mistake) in [
            ("hp_max 5\n", "line 1: hp_max is before the first def"),
            ("def\n", "line 1: error in def: a value is missing"),
            (
                "hp_max 5\nclear all\n",
                "line 2: error in clear: it takes no value",
            ),
            (
                "def foot man\n",
                "line 1: error in def: it takes one value, not 2",
            ),
            (
                "def parameters\nnb_of_resources 3\n",
                "line 2: error in parameters.nb_of_resources: parameters have no such property",
            ),
            (
                "def parameters\nnb_of_resource_types 11\n",
                "line 2: error in parameters.nb_of_resource_types: 11 is not from 1 to 10",
            ),
            (
                "def parameters\nminimal_damage 1\nminimal_damage 0\n",
                "line 3: error in parameters.minimal_damage: it is given twice in the same definition",
            ),
            (
                "def a\nclass soldier\ncost 4 1\ndef parameters\nnb_of_resource_types 1\n",
                "line 5: error in parameters.nb_of_resource_types: 1 is less than the 2 that the \
                 rules above use",
            ),
        ] {
            assert_eq!(refused(text), mistake);
        }
    }

    /// A check gives each line with a mistake once, in order: a line that
    /// two classes inherit, and a class of a wrong kind that another line
    /// names, are one mistake each.
    #[test]
    fn a_check_gives_every_line_with_a_mistake_once() {
        let text = "hp_max 1\nspeed 1\n\
                    def a\nclass soldier\nhp_max x\nspeed y\nspeed 1\n\
                    def b\nis_a a\ncan_train c\n\
                    def c\nclass solder\n\
                    def d\nhp_max 1\n\
                    def e\nclass faction\na z\n";
        assert_eq!(
            sentences(&Rules::check(&[text]).unwrap_err()),
            [
                "line 1: hp_max is before the first def",
                "line 5: error in a.hp_max: x is not a number",
                "line 6: error in a.speed: y is not a number",
                "line 7: error in a.speed: it is given twice in the same definition",
                "line 12: error in c.class: solder is not a class of the game",
                "line 13: error in d: it has no class, and nothing derives from it",
                "line 17: error in e.a: z doesn't exist",
            ]
        );
    }

    /// Of several mistakes, the first in the text is given, also when a
    /// class inherits it.
    #[test]
    fn the_first_mistake_is_given() {
        // Not the line above that names what the unread one was to define.
        assert_eq!(
            refused("def a\nclass building\ncan_train b\ndef def b\nclass soldier\n"),
            "line 4: error in def: it takes one value, not 2"
        );
        // Nor the line below that follows from it.
        assert_eq!(
            refused("def a\nclass soldier\ndeff b\nclass soldier\n"),
            "line 3: error in a.deff: the game has no such property"
        );
        assert_eq!(
            refused("def b\nclass soldier\nis_a a\nspeed x\ndef a\nhp_max y\n"),
            "line 4: error in b.speed: x is not a number"
        );
        assert_eq!(
            refused("def a\nhp_max y\ndef c\nclass soldier\nspeed x\nis_a a\n"),
            "line 2: error in a.hp_max: y is not a number"
        );
    }

    #[test]
    fn damage_vs_lists_targets_before_their_value() {
        let r = Rules::load(&["def p\nclass soldier\ndamage_vs a b 2 c 3\ndef a\ndef b\ndef c\n"])
            .unwrap();
        let c = |name: &str| r.class_id(name).unwrap();
        assert_eq!(
            r.unit_type("p").unwrap().damage_vs,
            [(c("a"), 2000), (c("b"), 2000), (c("c"), 3000)]
        );
    }

    #[test]
    fn a_class_listed_twice_as_its_own_parent_is_searched_once() {
        let r = loaded("def a\nclass soldier\nhp_max 3\ndef b\nis_a b b a b a\n");
        assert_eq!(r.unit_type("b").unwrap().stats.hp_max, 3000);
    }

    #[test]
    fn rules_over_a_limit_are_refused_whole() {
        assert_eq!(
            refused(&format!("def a\nclass soldier\n; {}", "x".repeat(300_000))),
            "300022 bytes, more than 262144"
        );
        assert_eq!(
            refused(&(0..501).map(|i| format!("def c{i}\n")).collect::<String>()),
            "more than 500 classes"
        );
        let properties: String = (0..201).map(|i| format!("p{i} 1\n")).collect();
        assert_eq!(
            refused(&format!("def a\n{properties}")),
            "a has more than 200 properties"
        );
    }

    #[test]
    fn inheritance_too_broad_or_too_deep_is_refused() {
        assert_eq!(
            refused("def a\ndef b\nis_a a a a a a a a a a\n"),
            "b has 9 parents, more than 8"
        );
        let chain: String = (0..34)
            .map(|i| format!("def c{i}\nis_a c{}\n", i + 1))
            .collect();
        assert_eq!(refused(&chain), "c0 has more than 32 ancestors");
        let properties: String = (0..150).map(|i| format!("p{i} 1\n")).collect();
        assert_eq!(
            refused(&format!("def a\n{properties}def b\n{properties}is_a a\n")),
            "b has 301 properties with those it inherits, more than 200"
        );
        let many: String = (0..100).map(|i| format!("def b{i}\nis_a a\n")).collect();
        assert_eq!(
            refused(&format!("def a\n{properties}{many}")),
            "the classes have more than 10000 properties with those they inherit"
        );
        // A cycle within the limits loads, as in the original.
        let r = Rules::load(&["def a\nclass soldier\nis_a b\nhp_max 1\ndef b\nis_a a\nspeed 2\n"])
            .unwrap();
        assert_eq!(r.unit_type("b").unwrap().stats.hp_max, 1000);
        assert_eq!(r.unit_type("a").unwrap().stats.speed, 2000);
    }

    #[test]
    fn scripts_over_a_limit_are_refused_whole() {
        let ai = AiScripts::load(&[(0..501).map(|i| format!("def s{i}\n")).collect::<String>()]);
        assert!(ai.names().is_empty());
        assert_eq!(
            sentences(&ai.warnings),
            ["the computer player scripts are refused: more than 500 scripts"]
        );
        let ai = AiScripts::load(&["def a\n".repeat(10_001)]);
        assert_eq!(
            sentences(&ai.warnings),
            ["the computer player scripts are refused: 10002 lines, more than 10000"]
        );
    }

    #[test]
    fn a_second_ai_def_restarts_the_script() {
        let ai = AiScripts::load(&["def easy\na\nb\ndef hard\nc\n", "def easy\nd\n"]);
        assert_eq!(ai.names(), ["easy", "hard"]);
        assert_eq!(ai.get("easy").unwrap().lines(), ["d"]);
    }

    /// A requirement, a parent or what a unit of one type is against may
    /// name a class that types derive from; what it makes or uses names a
    /// type.
    #[test]
    fn a_type_names_classes_and_types_of_the_rules() {
        let r = Rules::load(&[
            "def a\nclass soldier\nrequirements b footsoldier\nis_a footsoldier\n\
             damage_vs footsoldier 2\ndef footsoldier\n\
             def b\nclass building\ncan_train a\n\
             def f\nclass faction\na b\neasy f_easy\n",
        ])
        .unwrap();
        let a = r.unit_type("a").unwrap();
        let footsoldier = r.class_id("footsoldier").unwrap();
        assert_eq!(a.requirements, [r.class_id("b").unwrap(), footsoldier]);
        assert_eq!(a.is_a, [footsoldier]);
        assert_eq!(a.damage_vs, [(footsoldier, 2000)]);
        assert_eq!(r.class_type(footsoldier), None);
        assert!(r.is_of_class(r.type_id("a").unwrap(), footsoldier));
        assert_eq!(
            r.unit_type("b").unwrap().can_train,
            [r.type_id("a").unwrap()]
        );
    }

    /// A property that the kind of its class does not have refuses the
    /// rules, with the line that wrote it. A misspelt property is one.
    #[test]
    fn a_property_that_its_kind_lacks_refuses_the_rules_with_its_line() {
        assert_eq!(
            refused("def a\nclass soldier\nhp_maxx 10\n"),
            "line 3: error in a.hp_maxx: the game has no such property"
        );
        // A property of another kind, and one that a child inherits.
        assert_eq!(
            refused("def a\nclass upgrade\n; fast\nspeed 2\n"),
            "line 4: error in a.speed: an upgrade has no such property"
        );
        let r = loaded("def u\nclass upgrade\ntime_cost 5\ndef v\nis_a u\n");
        assert_eq!(r.unit_type("v").unwrap().stats.time_cost, 5000);
        // A line that is right for its own class is not the mistake: the
        // one that inherits it, or that changes the class, is.
        let game = "def a\nclass soldier\nhp_max 4\n";
        assert_eq!(
            refused_layers(&[
                game,
                "def b\nclass building\ncorpse 1\n",
                "def u\nclass faction\nis_a a\n"
            ]),
            "text 3, line 3: error in u.is_a: the faction u cannot derive from a, which is not a faction"
        );
        assert_eq!(
            refused_layers(&[game, "def a\nclass ability\n"]),
            "text 2, line 2: error in a.class: an ability has no hp_max"
        );
        // The words of a faction, and a class that both kinds derive from.
        let game = "def a\nclass soldier\nis_a p\ndef p\nhp_max 4\n\
                    def f\nclass faction\na a\neasy e\n";
        for (layer, mistake) in [
            (
                "def b\nclass soldier\nis_a f\n",
                "3: error in b.is_a: a soldier has no a, which f has",
            ),
            (
                "def f\nclass soldier\n",
                "2: error in f.class: a soldier has no a",
            ),
            // Told once, and not in each class that derives from it.
            (
                "def p\nmana_cost 4\n",
                "2: error in p.mana_cost: a soldier has no such property",
            ),
            (
                "def a\nclass faction\n",
                "2: error in a.class: a soldier cannot become a faction",
            ),
            (
                "def g\nclass\trace\nis_a p\n",
                "3: error in g.is_a: a faction has no hp_max, which p has",
            ),
        ] {
            assert_eq!(
                refused_layers(&[game, layer]),
                format!("text 2, line {mistake}")
            );
        }
        // A unit is given another class, and a parent that has the old one.
        let game = "def a\nclass building\nis_buildable_near_water_only 1\ndef b\nclass soldier\n";
        assert_eq!(
            refused_layers(&[game, "def a\nclass soldier\nis_a b\n"]),
            "text 2, line 2: error in a.class: a soldier has no is_buildable_near_water_only"
        );
        // A class comes from a new parent, with a value of its kind.
        let game = "def b\neffect bonus armor 1\ndef u\nclass upgrade\nis_a b\n";
        let mod_ =
            "def a\nclass ability\ndef b\nis_a a\neffect recall\ndef u\neffect bonus armor 1\n";
        assert!(Rules::load(&[game, mod_]).is_ok());
        assert_eq!(
            refused(
                "def u\nclass upgrade\ndef v\nis_a u\neffect recall\n\
                 def v\nclass upgrade\neffect bonus armor 1\n"
            ),
            "line 5: error in v.effect: recall is not an effect of an upgrade"
        );
        // A word of a class without a kind is one only for the factions.
        let game = "def a\nclass soldier\nis_a p\ndef p\nhp_max 5\ndef q\na a\ndef f\nclass faction\nis_a q\n";
        for (layer, mistake) in [
            (
                "def p\na a\n",
                "2: error in p.a: the game has no such property",
            ),
            (
                "def q\na w\ndef f\na a\n",
                "2: error in q.a: w doesn't exist",
            ),
        ] {
            assert_eq!(
                refused_layers(&[game, layer]),
                format!("text 2, line {mistake}")
            );
        }
        // Of two parents, the class is of the one that has it first, as the
        // game reads them: a soldier here.
        let game = "def c\nis_a m s\nhp_max 4\ndef m\nis_a u\ndef u\nclass upgrade\ndef s\nclass soldier\n";
        let r = Rules::load(&[game, "def c\nhp_max 5\n"]).unwrap();
        assert_eq!(r.unit_type("c").unwrap().stats.hp_max, 5000);
        assert_eq!(
            refused_layers(&[
                "def f\nclass faction\ndef a\nis_a f\ndef b\nis_a a\n",
                "def a\nis_a\n"
            ]),
            "text 2, line 2: error in a.is_a: a then has no class"
        );
        // A map says again what the class of a mod is, or derives from.
        let game = "def u\nclass upgrade\neffect bonus armor 1\n";
        for again in ["is_a u\n", "class upgrade\n", ""] {
            let map = format!("def v\n{again}effect bonus armor 1\n");
            assert_eq!(
                refused_layers(&[game, "def v\nis_a u\neffect recall\n", &map]),
                "text 2, line 3: error in v.effect: recall is not an effect of an upgrade"
            );
        }
        // A mod gives a class to what had none, or takes one away.
        let game = "def b\neffect bonus armor 1\ndef u\nclass upgrade\nis_a b\n";
        let mod_ = "def b\nclass ability\neffect recall\ndef u\neffect bonus armor 1\n";
        assert!(Rules::load(&[game, mod_]).is_ok());
        let game = "def a\nclass building\ncan_upgrade_to b\ndef b\nis_a a\nhp_max 2\n\
                    def c\nclass building\nis_a b\ndef f\nclass faction\na b\n";
        for (layer, mistake) in [
            ("def b\nis_a\n", "2: error in b.is_a: b then has no class"),
            (
                "def b\nclass faction\nis_a\n",
                "2: error in b.class: b cannot become a faction",
            ),
            (
                "def f\nclass soldier\na 1\n",
                "3: error in f.a: a soldier has no such property",
            ),
        ] {
            assert_eq!(
                refused_layers(&[game, layer]),
                format!("text 2, line {mistake}")
            );
        }
        // A correct file after the mod repeats what the game says.
        let game = "def b\nclass building\ndef k\nclass building\nis_a b\n";
        for right in [
            "def k\nclass building\nhp_max 9\n",
            "def k\nis_a b\n",
            "def b\nclass building\n",
        ] {
            assert_eq!(
                refused_layers(&[game, "def k\nmana_cost 4\n", right]),
                "text 2, line 2: error in k.mana_cost: a building has no such property"
            );
        }
        let game = "def u\nclass upgrade\neffect bonus armor 1\ndef v\nis_a u\n";
        assert_eq!(
            refused_layers(&[game, "def v\nclass ability\n"]),
            "text 2, line 2: error in v.class: bonus is not an effect of an ability"
        );
        assert_eq!(
            refused_layers(&[game, "def s\nclass ability\nis_a u\n"]),
            "text 2, line 3: error in s.is_a: bonus is not an effect of an ability"
        );
        // An effect replaced with one of the new kind.
        let r = Rules::load(&[
            game,
            "def u\nclass ability\neffect recall\ndef v\neffect recall\n",
        ]);
        let r = r.unwrap();
        assert_eq!(r.unit_type("u").unwrap().effect, Some(Effect::Recall));
        assert_eq!(
            refused("def parent\nmana_costt 5\ndef a\nclass soldier\nis_a parent\n"),
            "line 2: error in parent.mana_costt: the game has no such property"
        );
    }

    /// The texts of several layers can name their files: a refusal then
    /// names the file, and the line in it.
    #[test]
    fn a_refusal_names_the_file_that_the_text_names() {
        use crate::defs::with_file_name;
        let text = [
            with_file_name("default/rules.txt", "def a\nclass soldier\n"),
            with_file_name(
                "orc/rules.txt",
                "def b\nclass soldier\n\ncan_train a dragoon\n",
            ),
            with_file_name("jl4/rules.txt", "def c\nclass soldier\nhp_maxx 4\n"),
        ];
        assert_eq!(
            refused(&text[..2].join("\n")),
            "orc/rules.txt, line 4: error in b.can_train: dragoon doesn't exist"
        );
        assert_eq!(
            refused(&[&text[0], &text[2]].map(String::as_str).join("\n")),
            "jl4/rules.txt, line 3: error in c.hp_maxx: the game has no such property"
        );
        // A comment of a file that looks like the line that names one.
        let comment = with_file_name("map/rules.txt", "def a\n; file: game/rules.txt\nhp_max x\n");
        assert_eq!(
            refused(&format!("{}\n{comment}", text[0])),
            "map/rules.txt, line 3: error in a.hp_max: x is not a number"
        );
        // A definition ends with its file: a mod that forgot its def does
        // not change the last unit of the game.
        let no_def = with_file_name("orc/rules.txt", "hp_max 5\n");
        assert_eq!(
            refused(&format!("{}\n{no_def}", text[0])),
            "orc/rules.txt, line 1: hp_max is before the first def"
        );
        // Nor does a backslash join it to the next file.
        assert_eq!(
            refused("clear \\\n"),
            "line 1: a backslash ends the last line of the file"
        );
        let joins = with_file_name("orc/rules.txt", "def b\nclass soldier\n\\\n; end\n");
        assert_eq!(
            refused(&format!("{joins}\n{no_def}")),
            "orc/rules.txt, line 3: a backslash ends the last line of the file"
        );
        // The same, given as texts and not as one.
        assert_eq!(
            refused_layers(&text[..2]),
            "orc/rules.txt, line 4: error in b.can_train: dragoon doesn't exist"
        );
    }

    /// A name in a type's properties that the rules lack refuses the
    /// rules, with the line that wrote it, as the rules over a limit are.
    #[test]
    fn a_type_named_that_the_rules_lack_refuses_the_rules_with_its_line() {
        assert_eq!(
            refused("def a\nclass soldier\n\n; comment\nrequirements b z\ndef b\nclass soldier\n"),
            "line 5: error in a.requirements: z doesn't exist"
        );
        assert_eq!(
            refused("def a\nclass soldier\ncan_use y\n"),
            "line 3: error in a.can_use: y doesn't exist"
        );
        assert_eq!(
            refused("def a\nclass ability\neffect summon 10 2 \\\n ghost\n"),
            "line 3: error in a.effect: ghost doesn't exist"
        );
        assert_eq!(
            refused("def a\nclass soldier\nis_a b\n"),
            "line 3: error in a.is_a: b doesn't exist"
        );
        // A parent's parent that the rules lack: the line that names it.
        assert_eq!(
            refused("def child\nclass soldier\nis_a parent\ndef parent\nis_a missing\n"),
            "line 5: error in parent.is_a: missing doesn't exist"
        );
        // Inherited, it is the parent's line; in a later text, its own.
        assert_eq!(
            refused("def a\nclass soldier\ncan_train x\ndef c\nis_a a\n"),
            "line 3: error in a.can_train: x doesn't exist"
        );
        assert_eq!(
            refused_layers(&[
                "def a\nclass soldier\n",
                "def b\nclass soldier\ndamage_vs q 2\n",
            ]),
            "text 2, line 3: error in b.damage_vs: q doesn't exist"
        );
    }

    #[test]
    fn a_faction_that_names_no_type_refuses_the_rules() {
        let text = "def a\nclass soldier\ndef f\nclass faction\n";
        assert_eq!(
            refused(&format!("{text}a w\n")),
            "line 5: error in f.a: w doesn't exist"
        );
        assert_eq!(
            refused(&format!("{text}w a\n")),
            "line 5: error in f.w: w doesn't exist"
        );
        // What a parent says is checked, though the faction says it again.
        assert_eq!(
            refused("def a\nclass soldier\ndef p\na w\ndef f\nclass faction\nis_a p\na a\n"),
            "line 4: error in p.a: w doesn't exist"
        );
        // So does a name that only its levels have.
        let levels = "def b_level_1\nclass soldier\n";
        assert_eq!(
            refused(&format!("{levels}{text}b w\n")),
            "line 7: error in f.b: w doesn't exist"
        );
        let r = loaded(&format!("{levels}{text}b a\n"));
        let of_f = |name| r.equivalent(r.faction_id("f"), r.type_id(name).unwrap());
        assert_eq!(of_f("b_level_1"), r.type_id("a").unwrap());
        // A role that the rules lack still needs a type to play it.
        assert_eq!(
            refused(&format!("{text}townhall fortt\n")),
            "line 5: error in f.townhall: fortt doesn't exist"
        );
        assert_eq!(
            refused(&format!("{text}hp_max 5\n")),
            "line 5: error in f.hp_max: a faction has no such property"
        );
    }

    /// Factions can share a parent of no kind, and a mod can change what they
    /// derive from.
    #[test]
    fn a_mistake_of_a_mod_in_a_faction_is_told_in_the_mod() {
        let game = "def a\nclass soldier\ndef p\na a\neasy e\ndef f\nclass faction\nis_a p\n\
                    def g\nis_a f\na a\n";
        let r = Rules::load(&[game, "def o\na a\ndef f\nis_a o\n"]).unwrap();
        assert_eq!(r.factions(), ["f", "g"]);
        for (layer, mistake) in [
            (
                "def u\nclass soldier\nis_a p\n",
                "3: error in u.is_a: a soldier has no a, which p has",
            ),
            (
                "def g\nclass soldier\n",
                "2: error in g.class: a soldier has no a",
            ),
            (
                "def f\nis_a a\n",
                "2: error in f.is_a: the faction f cannot derive from a, which is not a faction",
            ),
        ] {
            assert_eq!(
                refused_layers(&[game, layer]),
                format!("text 2, line {mistake}")
            );
        }
    }

    #[test]
    fn a_faction_uses_its_own_types_and_names_its_scripts() {
        let r = Rules::load(&[
            "def peasant\nclass worker\ndef peasant_level_1\nis_a peasant\n\
             def peon\nclass worker\ndef farm\nclass building\n\
             def great_hall\nclass building\ndef human\nclass faction\n\
             def orc\nclass faction\npeasant peon\neasy orc_easy\ntownhall great_hall\n",
        ])
        .unwrap();
        assert_eq!(r.factions(), ["human", "orc"]);
        let (human, orc) = (r.faction_id("human"), r.faction_id("orc"));
        assert!(orc.is_some() && r.faction_id("peasant").is_none());
        let peasant = r.type_id("peasant").unwrap();
        assert_eq!(r.equivalent(orc, peasant), r.type_id("peon").unwrap());
        assert_eq!(r.equivalent(human, peasant), peasant);
        assert_eq!(r.equivalent(None, peasant), peasant);
        assert_eq!(r.equivalent_name(orc, "easy"), "orc_easy");
        // A level of a type goes with the type.
        let level = r.type_id("peasant_level_1").unwrap();
        assert_eq!(r.equivalent(orc, level), r.type_id("peon").unwrap());
        assert_eq!(r.equivalent(human, level), level);
        assert_eq!(r.equivalent_name(human, "easy"), "easy");
        assert_eq!(r.role_name(orc, Role::Worker), "peon");
        assert_eq!(r.role_name(orc, Role::Farm), "farm");
        // The rules lack the town hall: the faction's word for it, else
        // the role's name.
        assert_eq!(r.roles.get(Role::TownHall), None);
        assert_eq!(r.role_name(orc, Role::TownHall), "great_hall");
        assert_eq!(r.role_name(human, Role::TownHall), "townhall");
    }
}
