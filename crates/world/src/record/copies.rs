//! The copies of the game a [`Replayer`](super::Replayer) keeps of the
//! turns it passes, so that going back replays the turns since the last
//! copy before, and not the whole game.
//!
//! The copies are of turns a fixed number apart. Once there are too many,
//! every other one is dropped and the distance doubles, so their number
//! does not grow with the length of the game.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use crate::world::World;

/// The turns between two copies at first: a minute of game time.
const FIRST_EVERY: u64 = 200;

/// The most copies kept.
const MAX_COPIES: usize = 30;

/// The most entities in all the copies together. A large game reaches it
/// before [`MAX_COPIES`]; the largest map has about 130,000.
const MAX_ENTITIES: usize = 150_000;

/// The game as it was after `turn` turns.
struct Kept {
    turn: u64,
    entities: usize,
    world: World,
}

pub(super) struct Copies {
    /// In the order of their turns, each a multiple of `every`.
    kept: Vec<Kept>,
    every: u64,
}

impl Copies {
    pub(super) fn new() -> Copies {
        Copies {
            kept: Vec::new(),
            every: FIRST_EVERY,
        }
    }

    /// Notes that `world` is the game after `turn` turns: a copy is kept if
    /// one is due.
    pub(super) fn passed(&mut self, turn: u64, world: &World) {
        if !self.due(turn) || self.kept.last().is_some_and(|c| c.turn >= turn) {
            return;
        }
        let entities = world.entities().count();
        while !self.has_room(entities) {
            if self.kept.is_empty() {
                return;
            }
            self.every = self.every.saturating_mul(2);
            let every = self.every;
            self.kept.retain(|c| c.turn.is_multiple_of(every));
            if !self.due(turn) {
                return;
            }
        }
        self.kept.push(Kept {
            turn,
            entities,
            world: world.clone(),
        });
    }

    fn due(&self, turn: u64) -> bool {
        turn.is_multiple_of(self.every)
    }

    /// Whether one more copy, of a world of this many entities, may be kept.
    fn has_room(&self, entities: usize) -> bool {
        let all = self
            .kept
            .iter()
            .fold(entities, |sum, c| sum.saturating_add(c.entities));
        self.kept.len() < MAX_COPIES && all <= MAX_ENTITIES
    }

    /// Drops the copies of the turns after `turn`, and gives the last one
    /// left.
    pub(super) fn back_to(&mut self, turn: u64) -> Option<(u64, &World)> {
        self.kept.retain(|c| c.turn <= turn);
        self.kept.last().map(|c| (c.turn, &c.world))
    }

    #[cfg(test)]
    pub(super) fn turns(&self) -> Vec<u64> {
        self.kept.iter().map(|c| c.turn).collect()
    }
}
