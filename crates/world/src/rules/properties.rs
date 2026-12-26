//! The properties a type may have: how each is written, and which base
//! classes have it. A property named `<p>_bonus`, where `<p>` is a decimal,
//! is written and held as `<p>` is.

use super::BaseClass;

/// How the value of a property is written in the rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Written {
    /// A whole number. A flag is one: 0 for no, anything else for yes.
    Whole,
    /// A decimal, multiplied by [`crate::nofloat::PRECISION`].
    Decimal,
    /// Words that only this property takes.
    Words,
}

/// A property of the rules.
#[derive(Debug)]
struct Property {
    name: &'static str,
    written: Written,
    held_by: &'static [BaseClass],
}

use BaseClass::{Ability, Building, Deposit, Effect, Soldier, Upgrade, Worker};
use Written::{Decimal, Whole, Words};

const ALL: &[BaseClass] = &[Worker, Soldier, Building, Effect, Deposit, Upgrade, Ability];
const CREATURE: &[BaseClass] = &[Worker, Soldier, Building, Effect];
const ENTITY: &[BaseClass] = &[Worker, Soldier, Building, Effect, Deposit];
const BOUGHT: &[BaseClass] = &[Worker, Soldier, Building, Effect, Upgrade, Ability];
const TECHNOLOGY: &[BaseClass] = &[Upgrade, Ability];

macro_rules! properties {
    ($($held_by:expr => [$($name:literal: $written:ident),* $(,)?]),* $(,)?) => {
        &[$($(Property { name: $name, written: $written, held_by: $held_by },)*)*]
    };
}

/// Every property.
const PROPERTIES: &[Property] = properties![
    // Any type can inherit. Only a unit counts as what it derives from.
    ALL => ["is_a": Words],
    ENTITY => [
        "airground_type": Words, "bonus_height": Whole, "cloaking_range": Decimal,
        "collision": Whole, "detection_range": Decimal, "harm_level": Whole,
        "is_a_building_land": Whole, "is_a_cloaker": Whole, "is_a_detector": Whole,
        "is_cloakable": Whole, "is_healable": Whole, "is_invisible": Whole,
        "is_repairable": Whole, "is_teleportable": Whole, "is_undead": Whole,
        "is_vulnerable": Whole, "qty": Decimal, "sight_range": Decimal, "speed": Decimal,
        "speed_on_terrain": Words, "transport_capacity": Whole, "transport_volume": Whole,
    ],
    CREATURE => [
        "armor": Decimal, "armor_vs": Words, "can_build": Words, "can_research": Words,
        "can_train": Words, "can_upgrade_to": Words, "can_use": Words, "cooldown": Decimal,
        "corpse": Whole, "damage": Decimal, "damage_radius": Decimal, "damage_vs": Words,
        "decay": Decimal, "food_provided": Whole, "harm_target_type": Words,
        "heal_level": Whole, "hp_max": Decimal, "hp_regen": Decimal,
        "is_a_gate": Whole, "is_ballistic": Whole, "is_buildable_anywhere": Whole, "mana_max": Decimal,
        "mana_regen": Decimal, "mana_start": Decimal, "minimal_range": Decimal,
        "presence": Whole, "provides_survival": Whole, "range": Decimal,
        "special_range": Words, "splash": Words, "storable_resource_types": Words,
        "storage_bonus": Words, "target_types": Words,
    ],
    &[Building] => ["is_buildable_near_water_only": Whole, "is_buildable_on_exits_only": Whole],
    &[Deposit] => ["extraction_qty": Decimal, "extraction_time": Decimal, "resource_type": Words],
    BOUGHT => [
        "cost": Words, "count_limit": Whole, "food_cost": Whole, "requirements": Words,
        "time_cost": Decimal,
    ],
    TECHNOLOGY => ["effect": Words],
    &[Ability] => [
        "effect_radius": Decimal, "effect_range": Decimal, "effect_target": Words,
        "mana_cost": Decimal, "universal_notification": Whole,
    ],
];

/// The property called `name`, or the one it is the bonus of.
fn property(name: &str) -> Option<&'static Property> {
    let find = |n: &str| PROPERTIES.iter().find(|p| p.name == n);
    find(name).or_else(|| {
        let base = find(name.strip_suffix("_bonus")?)?;
        (base.written == Decimal).then_some(base)
    })
}

/// How the value of the property called `name` is written, if there is one.
pub(super) fn written(name: &str) -> Option<Written> {
    property(name).map(|p| p.written)
}

/// The base classes that have the property called `name`.
pub(super) fn holders(name: &str) -> &'static [BaseClass] {
    property(name).map_or(&[], |p| p.held_by)
}

/// Whether types of `base` have the property called `name`.
pub(super) fn is_held_by(name: &str, base: BaseClass) -> bool {
    holders(name).contains(&base)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_property_is_listed_once() {
        for (i, p) in PROPERTIES.iter().enumerate() {
            assert!(
                PROPERTIES.iter().skip(i + 1).all(|q| q.name != p.name),
                "{}",
                p.name
            );
        }
    }

    #[test]
    fn a_bonus_is_written_as_its_property_when_that_is_a_decimal() {
        assert_eq!(written("damage_bonus"), Some(Decimal));
        assert_eq!(written("collision_bonus"), None);
        assert_eq!(written("storage_bonus"), Some(Words));
        assert!(is_held_by("armor_bonus", Soldier));
        assert!(!is_held_by("armor_bonus", Deposit));
    }
}
