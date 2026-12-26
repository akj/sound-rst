//! The copies of the game a [`Replayer`](super::Replayer) keeps of the
//! turns it passes, so that going back replays the turns since the last
//! copy before, and not the whole game.
//!
//! The copies are of turns a fixed number apart. Once they hold too much,
//! every other one is dropped and the distance doubles: what they hold does
//! not grow with the length of the game, nor with what a record from a
//! stranger makes of its world.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use crate::world::World;

/// The turns between two copies at first: a minute of game time.
const FIRST_EVERY: u64 = 200;

/// The most the copies of a game hold, in bytes as [`World::copy_size`]
/// counts them: more than they really do, but for some very small worlds.
const MAX_SIZE: u64 = 160 * 1024 * 1024;

/// The game as it was after `turn` turns.
struct Kept {
    turn: u64,
    size: u64,
    world: World,
}

pub(super) struct Copies {
    /// In the order of their turns, each a multiple of `every`.
    kept: Vec<Kept>,
    every: u64,
    max_size: u64,
}

impl Copies {
    pub(super) fn new() -> Copies {
        Copies::holding(MAX_SIZE)
    }

    pub(super) fn holding(max_size: u64) -> Copies {
        Copies {
            kept: Vec::new(),
            every: FIRST_EVERY,
            max_size,
        }
    }

    /// Notes that `world` is the game after `turn` turns, above 0: a copy
    /// is kept if one is due.
    pub(super) fn passed(&mut self, turn: u64, world: &World) {
        let due = |every| turn.checked_rem(every) == Some(0);
        if !due(self.every) || self.kept.last().is_some_and(|c| c.turn >= turn) {
            return;
        }
        let size = world.copy_size();
        if size > self.max_size {
            return;
        }
        while self.size().saturating_add(size) > self.max_size {
            self.every = self.every.saturating_mul(2);
            let every = self.every;
            self.kept.retain(|c| c.turn.checked_rem(every) == Some(0));
            if !due(every) {
                return;
            }
        }
        self.kept.push(Kept {
            turn,
            size,
            world: world.clone(),
        });
    }

    /// The last copy of a turn up to `turn`, and its turn.
    pub(super) fn before(&self, turn: u64) -> Option<(u64, &World)> {
        let c = self.kept.iter().rev().find(|c| c.turn <= turn)?;
        Some((c.turn, &c.world))
    }

    pub(super) fn size(&self) -> u64 {
        self.kept
            .iter()
            .fold(0, |sum, c| sum.saturating_add(c.size))
    }

    #[cfg(test)]
    pub(super) fn turns(&self) -> Vec<u64> {
        self.kept.iter().map(|c| c.turn).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AiScripts, Rules};

    /// The turns kept of a game of 4000 turns whose world stays as it is,
    /// when the copies may hold `worlds` times its size.
    fn kept(worlds: u64) -> Vec<u64> {
        let world = World::new(Rules::load(&[""]), AiScripts::load(&[""]), Vec::new(), 1);
        let mut copies = Copies::holding(world.copy_size().saturating_mul(worlds));
        for turn in 1..=4000 {
            copies.passed(turn, &world);
            assert!(copies.size() <= copies.max_size, "turn {turn}");
        }
        copies.turns()
    }

    #[test]
    fn the_copies_are_a_minute_apart_and_further_apart_once_they_hold_too_much() {
        assert_eq!(kept(20).len(), 20);
        assert_eq!(kept(20).first(), Some(&200));
        assert_eq!(kept(5), [800, 1600, 2400, 3200, 4000]);
        assert_eq!(kept(1), [3200]);
        assert!(kept(0).is_empty());
    }
}
