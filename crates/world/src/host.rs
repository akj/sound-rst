//! The host of one game: it owns the world, takes the players' commands and
//! steps the game a turn at a time.

use std::sync::Arc;

use crate::change::TurnChange;
use crate::command::{Cheat, Command, Refused};
use crate::entity::PlayerId;
use crate::events::Event;
use crate::message::{GameEnd, GameStart, TurnMessage};
use crate::nofloat::PRECISION;
use crate::player::ControllerKind;
use crate::record::{Record, Recorder};
use crate::setup::{BuildError, GameSetup};
use crate::world::World;

/// The host of one game. It owns the world: everything that changes the
/// game goes through it, as a [`Command`] for a player, and the game moves
/// on only when the host is stepped.
///
/// Order: the commands queued before a [`Host::step`] run at the start of
/// that step, in the order they were queued, and before the turn itself.
/// The exception is the cheats that change the game at once
/// ([`Cheat::Resources`], [`Cheat::AllTechs`], [`Cheat::InfiniteMana`],
/// [`Cheat::PlayAs`]): the host carries them out when they are queued,
/// between steps, as the single-player console always has, and tells the
/// seat at once what it knows now.
///
/// Nothing steps the host on its own: the game loop and the tests call
/// [`Host::step`] when a turn is due.
///
/// The host tells its [`Recorder`] every command it takes, where it took
/// it, and every step. A cheat that acts at once is recorded where it took
/// effect, among the commands of the next step. Who builds the host chooses
/// the recorder: with [`Host::new`] it is the whole [`Record`] of the game,
/// and with [`Host::with_recorder`] it can be `None`, which keeps nothing.
///
/// What a seat is told is plain data, as a host over a network would send
/// it: [`Host::game_start`] once, a [`TurnMessage`] with each step, and
/// [`Host::game_end`] when the game is over for the seat.
pub struct Host<R = Record> {
    pub(crate) world: World,
    start: Arc<GameStart>,
    seats: Vec<PlayerId>,
    warnings: Vec<String>,
    record: R,
}

/// What a step gives back.
#[derive(Debug)]
pub struct TurnReport {
    /// The end of the seat's turn: everything as of then, with what the
    /// seat perceived during the turn. `None` for a seat that was no longer
    /// in the game at the end of the turn. Only a local human has one.
    pub end_of_turn: Option<Arc<TurnMessage>>,
    /// What the seat perceived after the end of its turn: the players
    /// leaving, when the turn ended the game. For a seat without an end of
    /// turn, everything it perceived during the step.
    pub then: Vec<Event>,
    /// What the seat knows after the step: the end of its turn, unless the
    /// game ended then or the seat had no end of turn.
    pub message: Arc<TurnMessage>,
    /// What went wrong in the game since the last step: a refused or
    /// broken command, a map problem... For the log; a player does not
    /// hear them.
    pub warnings: Vec<String>,
}

/// What one seat was told of a step: as [`TurnReport`], without the
/// warnings, which are the game's.
#[derive(Clone, Debug)]
pub struct SeatTurn {
    pub end_of_turn: Option<Arc<TurnMessage>>,
    pub then: Vec<Event>,
    pub message: Arc<TurnMessage>,
}

impl SeatTurn {
    /// The changes that bring a seat from `last`, the message it was last
    /// sent, through this turn: the end of its turn, with `missed` told
    /// first (see [`TurnChange::catching_up`]); then, if anything came
    /// after the end of the turn (the players leaving, when it ended the
    /// game), what the seat knows after the step, with those events, of
    /// the same game time. A seat with no end of turn gets the second
    /// alone, with `missed` first.
    pub fn changes<'a>(
        &self,
        last: &TurnMessage,
        missed: impl IntoIterator<Item = &'a Event>,
    ) -> Vec<TurnChange> {
        let after = || TurnMessage {
            events: self.then.clone(),
            ..(*self.message).clone()
        };
        match &self.end_of_turn {
            Some(end) => {
                let mut changes = vec![TurnChange::catching_up(last, missed, end)];
                if !self.then.is_empty() || !Arc::ptr_eq(end, &self.message) {
                    changes.push(TurnChange::between(end, &after()));
                }
                changes
            }
            None => vec![TurnChange::catching_up(last, missed, &after())],
        }
    }
}

/// Whether a cheat changes the game at once. The other cheats wait for the
/// next step.
fn acts_at_once(cheat: &Cheat) -> bool {
    match cheat {
        Cheat::ToggleMode | Cheat::Victory | Cheat::AddUnits { .. } | Cheat::Trigger(_) => false,
        Cheat::Resources | Cheat::AllTechs | Cheat::InfiniteMana | Cheat::PlayAs(_) => true,
    }
}

impl Host {
    /// Builds the game of a set-up, and keeps its record. The warnings of
    /// building wait for [`Host::drain_warnings`] or the first step.
    pub fn new(setup: &GameSetup) -> Result<Host, BuildError> {
        Host::with_recorder(setup, Record::new(setup.clone()))
    }

    /// Goes back to when `turn` turns of this game had run: `world` as it
    /// was then.
    pub(crate) fn go_back(&mut self, turn: u64, world: World) {
        self.world = world;
        self.warnings.clear();
        self.record.back_to(turn);
    }
}

impl<R: Recorder> Host<R> {
    /// Builds the game of a set-up, as [`Host::new`] does, for `record` to
    /// note.
    pub fn with_recorder(setup: &GameSetup, record: R) -> Result<Host<R>, BuildError> {
        let (world, seats) = setup.build_world()?;
        Ok(Host {
            start: Arc::new(GameStart::of(&world)),
            world,
            seats,
            warnings: Vec::new(),
            record,
        })
    }

    /// The player of each controller of the set-up, in seat order.
    pub fn seats(&self) -> &[PlayerId] {
        &self.seats
    }

    /// Queues a command of `player` for the next step, or carries out at
    /// once a cheat that changes the game between turns (see [`Host`]).
    /// After such a cheat, returns what the seat is told of the game now:
    /// after [`Cheat::PlayAs`], the seat it plays as.
    /// A command naming a player or a square the game does not have is
    /// refused, with a warning (see [`Host::check`]). The recorder is told
    /// every command taken, in the order taken.
    #[must_use = "a cheat carried out at once changes what the seat is told now"]
    pub fn queue(&mut self, player: PlayerId, command: Command) -> Option<TurnMessage> {
        if let Err(why) = self.takes(player, &command) {
            self.warnings.push(why);
            return None;
        }
        if let Command::Cheat(cheat) = &command
            && acts_at_once(cheat)
        {
            let seat = self.cheat_at_once(player, cheat);
            self.record.command(player, &command);
            return Some(self.message(seat));
        }
        self.record.command(player, &command);
        self.world.queue(player, command);
        None
    }

    /// Whether [`Host::queue`] takes a command of `player`, or refuses it
    /// at once because it names a player or a square the game does not
    /// have: what no player's interface sends.
    pub fn check(&self, player: PlayerId, command: &Command) -> Result<(), Refused> {
        self.world.check_command(player, command)
    }

    /// Whether [`Host::queue`] takes a command of `player`, or why not. No
    /// command queued or cheat carried out before the next step changes the
    /// answer.
    pub(crate) fn takes(&self, player: PlayerId, command: &Command) -> Result<(), String> {
        self.check(player, command)
            .map_err(|r| format!("command {command:?} refused: {r}"))?;
        match command {
            Command::Cheat(cheat) if acts_at_once(cheat) && !self.world.allow_cheatmode => {
                Err(format!("cheat mode is not allowed: {cheat:?}"))
            }
            Command::Cheat(Cheat::PlayAs(other)) if !self.world.players.contains(other) => {
                Err(format!("no player {} to play as", other.0))
            }
            _ => Ok(()),
        }
    }

    /// Queues a command of `player` written as the original's line of
    /// text, for tests. A line that is not a command is a warning. Only the
    /// `truth` feature has it.
    #[cfg(feature = "truth")]
    pub fn queue_line(&mut self, player: PlayerId, line: &str) {
        match Command::parse(line, &self.world) {
            Ok((command, warning)) => {
                if let Some(m) = warning {
                    self.warnings.push(format!("command {line:?}: {m}"));
                }
                // As the scenarios have always given them: a cheat that
                // acts at once is carried out, and nothing is told.
                let _told = self.queue(player, command);
            }
            Err(m) => self.warnings.push(format!("command {line:?}: {m}")),
        }
    }

    /// Runs one turn: the commands queued, then 300 ms of game time.
    /// Returns what `seat` was told and the warnings since the last step.
    pub fn step(&mut self, seat: PlayerId) -> TurnReport {
        // Counted first: the record of a turn that fails replays to the
        // failure.
        self.record.step();
        self.world.update_telling(&[seat]);
        let SeatTurn {
            end_of_turn,
            then,
            message,
        } = self.seat_turn(seat);
        TurnReport {
            end_of_turn,
            then,
            message,
            warnings: self.drain_warnings(),
        }
    }

    /// Runs one turn, as [`Host::step`] does, and gives each of `seats`
    /// what [`Host::step`] gives one seat, in the order of `seats`: what a
    /// host serving several seats sends each of them. Every player's events
    /// are taken, asked for or not, so nothing piles up for a seat left out,
    /// nor for a player without a seat that a cheat plays as; only the seats
    /// asked for are told the end of the turn. Each of `seats` is one of
    /// [`Host::seats`], once. The warnings wait for
    /// [`Host::drain_warnings`].
    pub fn step_seats(&mut self, seats: &[PlayerId]) -> Vec<SeatTurn> {
        self.record.step();
        self.world.update_telling(seats);
        let mut turns = Vec::new();
        for &seat in seats {
            if self.seats.contains(&seat) {
                turns.push(self.seat_turn(seat));
            }
        }
        self.world.forget_untold();
        turns
    }

    /// What `seat` was told of the turn just run: its events split at the
    /// end of its turn, and what it knows after.
    fn seat_turn(&mut self, seat: PlayerId) -> SeatTurn {
        let mut events = self.world.drain_events(seat);
        let end = self.world.player_mut(seat).end_of_turn.take();
        match end {
            Some(end) => {
                let then = events.split_off(end.after_events);
                let end = Arc::new(TurnMessage {
                    events,
                    ..end.message
                });
                // A seat leaves the game after the end of its turn only
                // when that turn ended the game.
                let message = if self.world.players.contains(&seat) {
                    Arc::clone(&end)
                } else {
                    Arc::new(self.message(seat))
                };
                SeatTurn {
                    end_of_turn: Some(end),
                    then,
                    message,
                }
            }
            None => SeatTurn {
                end_of_turn: None,
                then: events,
                message: Arc::new(self.message(seat)),
            },
        }
    }

    /// What the recorder has of the game so far: for a [`Record`], what
    /// the game was built from, every command taken and every step.
    pub fn record(&self) -> &R {
        &self.record
    }

    /// Ends the game, and gives what the recorder has of it.
    pub fn into_record(self) -> R {
        self.record
    }

    /// What every seat is sent once, when the game starts.
    pub fn game_start(&self) -> Arc<GameStart> {
        Arc::clone(&self.start)
    }

    /// What `seat` is told of the game as it is now, without events: what
    /// a seat is sent when it joins, before its first step.
    pub fn message(&self, seat: PlayerId) -> TurnMessage {
        self.world.turn_message(seat, Vec::new())
    }

    /// What `seat` is sent when the game is over for it.
    pub fn game_end(&self, seat: PlayerId) -> GameEnd {
        self.world.game_end(seat)
    }

    /// The warnings since the last call or step.
    pub fn drain_warnings(&mut self) -> Vec<String> {
        let mut w = std::mem::take(&mut self.warnings);
        w.extend(self.world.drain_warnings());
        w
    }

    /// The whole world, to check a game's results in tests. Only the
    /// `truth` feature has it, and the interface is built without that
    /// feature: a seat knows only what it is told.
    #[cfg(feature = "truth")]
    pub fn world(&self) -> &World {
        &self.world
    }

    /// Carries out a cheat that [`acts_at_once`] and that the game
    /// [`takes`](Host::takes). Returns the seat that gave it, or now plays.
    fn cheat_at_once(&mut self, player: PlayerId, cheat: &Cheat) -> PlayerId {
        let w = &mut self.world;
        match cheat {
            Cheat::Resources => {
                for r in &mut w.player_mut(player).resources {
                    *r += 1000 * PRECISION;
                }
            }
            Cheat::AllTechs => w.player_mut(player).cheat_has_all = true,
            Cheat::InfiniteMana => {
                for u in w.player(player).units.clone() {
                    if let Some(e) = w.entity_mut(u) {
                        e.stats.mana_regen *= 1000;
                    }
                }
            }
            &Cheat::PlayAs(other) => {
                if other != player {
                    let login = w.player(other).controller.login();
                    w.player_mut(other).controller.kind =
                        ControllerKind::Human { login, local: true };
                    if let ControllerKind::Human { local, .. } =
                        &mut w.player_mut(player).controller.kind
                    {
                        *local = false;
                    }
                }
                return other;
            }
            Cheat::ToggleMode | Cheat::Victory | Cheat::AddUnits { .. } | Cheat::Trigger(_) => {}
        }
        player
    }
}

#[cfg(test)]
mod tests;
