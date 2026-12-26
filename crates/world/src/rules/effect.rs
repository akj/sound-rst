//! What an upgrade or an ability does (`effect`), read when the rules
//! load.

use super::properties::{self, Written};
use super::words::{decimal, is_number, not_negative, whole};
use super::{BaseClass, Stat, TypeId};
use crate::map::MAX_START_UNITS;

/// The effect of an upgrade or an ability. The rules give it as a kind
/// and its arguments: `effect summon 15 meteors`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// An upgrade: `bonus <stat> <value> [<per level>]` adds the value to
    /// the statistic of each unit it applies to, and the value per level
    /// times the level the unit starts at.
    Bonus {
        stat: Stat,
        value: i64,
        per_level: i64,
    },
    /// An upgrade: `apply_bonus <stat>` adds the `<stat>_bonus` of each
    /// unit's own type.
    ApplyBonus(Stat),
    /// Moves the user's units around it to the target square.
    Teleportation,
    /// Brings the user's units around the target to the user's square.
    Recall,
    /// Gives the target unit to the user's player.
    Conversion,
    /// `summon <decay> <items>`: adds the units the items name at the
    /// target, for a time, in thousandths of a second.
    Summon { decay: i64, items: Vec<Summoned> },
    /// `raise_dead <decay> <items>`: raises the units the items name from
    /// the corpses around the target, for a time.
    RaiseDead { decay: i64, items: Vec<Summoned> },
    /// `resurrection <count>`: brings back to life up to that many of the
    /// player's dead units around the target.
    Resurrection { count: i64 },
}

/// An item of a summon: a type, and how many units of it. The rules
/// write `2 dragon`, or `dragon` for one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summoned {
    pub count: i64,
    pub ty: TypeId,
}

impl Effect {
    /// The effect that a type of `base` has, written as `words`. The error
    /// is what is wrong with them.
    pub(super) fn parse(
        base: BaseClass,
        words: &[String],
        type_id: impl Fn(&str) -> Option<TypeId>,
    ) -> Result<Effect, String> {
        let Some((kind, args)) = words.split_first() else {
            return Err("the effect is missing".to_owned());
        };
        let duration = |w: &str| not_negative(w, decimal(w)?);
        Ok(match (base, kind.as_str(), args) {
            (BaseClass::Upgrade, "bonus", [stat, value, per_level @ ..])
                if per_level.len() <= 1 =>
            {
                let stat = statistic(stat)?;
                let read = |w: &String| match properties::written(stat.name()) {
                    Some(Written::Decimal) => decimal(w),
                    _ => whole(w),
                };
                Effect::Bonus {
                    stat,
                    value: read(value)?,
                    per_level: per_level.first().map_or(Ok(0), read)?,
                }
            }
            (BaseClass::Upgrade, "apply_bonus", [name]) => {
                let stat = statistic(name)?;
                if properties::written(&format!("{name}_bonus")).is_none() {
                    return Err(format!("{name} has no bonus to apply"));
                }
                Effect::ApplyBonus(stat)
            }
            (BaseClass::Ability, "teleportation", []) => Effect::Teleportation,
            (BaseClass::Ability, "recall", []) => Effect::Recall,
            (BaseClass::Ability, "conversion", []) => Effect::Conversion,
            (BaseClass::Ability, "summon", [decay, items @ ..]) => Effect::Summon {
                decay: duration(decay)?,
                items: summoned(items, type_id)?,
            },
            (BaseClass::Ability, "raise_dead", [decay, items @ ..]) => Effect::RaiseDead {
                decay: duration(decay)?,
                items: summoned(items, type_id)?,
            },
            (BaseClass::Ability, "resurrection", [count]) => Effect::Resurrection {
                count: not_negative(count, whole(count)?)?,
            },
            (BaseClass::Upgrade, "bonus" | "apply_bonus", _)
            | (
                BaseClass::Ability,
                "teleportation" | "recall" | "conversion" | "summon" | "raise_dead"
                | "resurrection",
                _,
            ) => return Err(format!("{kind} has too few words after it, or too many")),
            _ => {
                return Err(format!(
                    "{kind} is not an effect of {}",
                    base.with_article()
                ));
            }
        })
    }

    /// Whether a unit may use an ability with this effect: an upgrade's
    /// effect is never used.
    pub fn is_used(&self) -> bool {
        !matches!(self, Effect::Bonus { .. } | Effect::ApplyBonus(_))
    }
}

fn statistic(w: &str) -> Result<Stat, String> {
    Stat::parse(w).ok_or_else(|| format!("{w} is not a statistic"))
}

/// The items of a summon: each type name, with the number before it, or
/// 1.
fn summoned(
    words: &[String],
    type_id: impl Fn(&str) -> Option<TypeId>,
) -> Result<Vec<Summoned>, String> {
    let mut items = Vec::new();
    let mut count = None;
    for w in words {
        if w.bytes().all(|b| b.is_ascii_digit()) {
            let n = whole(w)?;
            if n > MAX_START_UNITS {
                return Err(format!("{w} is more than {MAX_START_UNITS} units"));
            }
            if count.replace((w, n)).is_some() {
                return Err(format!("no unit is before {w}"));
            }
        } else if is_number(w) {
            return Err(format!("{w} is not a number of units"));
        } else {
            let ty = type_id(w).ok_or_else(|| format!("{w} doesn't exist"))?;
            let count = count.take().map_or(1, |(_, n)| n);
            items.push(Summoned { count, ty });
        }
    }
    match count {
        Some((w, _)) => Err(format!("no unit is after {w}")),
        None if items.is_empty() => Err("the units are missing".to_owned()),
        None => Ok(items),
    }
}
