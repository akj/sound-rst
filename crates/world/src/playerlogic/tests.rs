use super::*;
use crate::orders::{Keyword, Request};
use crate::player::Controller;
use crate::rules::{AiScripts, Rules};

const RULES: &str = "
def footman
class soldier
speed 1

def boat
class soldier
airground_type water
speed 1

def dragon
class soldier
airground_type air
speed 1

def gate
class building
is_a_gate 1

def people
class faction
";

/// Three squares in a row, a1 to c1, each of water that can be walked.
const FORDS: &str = "
square_width 12
nb_columns 3
nb_lines 1
west_east_paths a1 b1
water a1 b1 c1
ground a1 b1 c1
nb_players_min 2
nb_players_max 2
starting_squares a1 c1
";

/// What a player sees from b1, whose exit to a1 an enemy blocks from the
/// far side of a1, out of sight.
struct Fords {
    w: World,
    me: PlayerId,
    enemy: PlayerId,
    blocker: EntityId,
}

impl Fords {
    fn new() -> Fords {
        let mut w = World::new(
            Rules::load(&[RULES]).unwrap(),
            AiScripts::load(&[""]),
            Vec::new(),
            0,
        );
        w.load_and_build_map(FORDS).unwrap();
        let seats = ["me", "you"].map(|name| Controller::human(name, false));
        let players = w.populate_map(&seats, false, false).unwrap();
        let mut f = Fords {
            w,
            me: players[0],
            enemy: players[1],
            blocker: EntityId(0),
        };
        f.blocker = f.create("footman", f.enemy, "a1", 1);
        let exit = f.exit();
        assert_eq!(
            f.w.e(f.w.exit_other_side(exit).unwrap())
                .square()
                .unwrap()
                .0,
            0
        );
        f.w.block(f.blocker, exit);
        f
    }

    /// The exit of b1 to a1.
    fn exit(&self) -> EntityId {
        let b1 = self.w.square_by_name("b1").unwrap();
        self.w.square(b1).exits[0]
    }

    /// Creates a unit `x` meters from the west side of a square.
    fn create(&mut self, kind: &str, p: PlayerId, square: &str, x: i64) -> EntityId {
        let s = self.w.square_by_name(square).unwrap();
        let t = self.w.rules.type_id(kind).unwrap();
        let (x, y) = (self.w.square(s).xmin + x * PRECISION, self.w.square(s).y);
        self.w
            .create_creature(t, Some(p), Place::Square(s), x, y)
            .unwrap()
    }

    /// Has the player look around, and says whether what blocks the exit
    /// was revealed.
    fn reveals_the_blocker(&mut self) -> bool {
        self.w.update_buckets();
        self.w.update_perception_and_memory(self.me).unwrap();
        let seen = &self.w.player(self.me).observed_objects;
        seen.contains_key(&self.blocker)
    }
}

#[test]
fn a_ground_unit_reveals_what_blocks_its_way_beside_a_flying_one() {
    let mut f = Fords::new();
    f.create("dragon", f.me, "b1", 6);
    assert!(!f.reveals_the_blocker(), "it flies over");
    f.create("footman", f.me, "b1", 8);
    assert!(f.reveals_the_blocker());
}

/// The boat looks for both, since they are in the same place at the same
/// height, and no wall stops a boat. The footman's own way is tried only
/// when it may see what the boat does not.
#[test]
fn a_ground_unit_beside_a_boat_reveals_what_blocks_its_way_once_it_is_asked() {
    let mut f = Fords::new();
    f.create("boat", f.me, "b1", 4);
    f.create("footman", f.me, "b1", 11);
    assert!(!f.reveals_the_blocker(), "nothing is near the footman");
    let near = f.create("footman", f.enemy, "c1", 6);
    assert!(f.reveals_the_blocker());
    assert!(f.w.player(f.me).perception.contains(&near));
}

/// The gate stands for the units it lets through. No order given now makes
/// a unit go to a gate of its side as to an enemy (it attacks it), so the
/// test changes where the order aims.
#[test]
fn a_unit_that_goes_to_its_own_gate_as_to_an_enemy_reveals_it_once_it_is_asked() {
    let mut f = Fords::new();
    f.w.unblock(f.blocker);
    f.blocker = f.create("gate", f.me, "b1", 1);
    let exit = f.exit();
    f.w.block(f.blocker, exit);
    f.create("footman", f.me, "b1", 4);
    let goer = f.create("footman", f.me, "b1", 11);
    f.create("footman", f.enemy, "c1", 6);
    assert!(!f.reveals_the_blocker(), "it lets them through");

    let c1 = f.w.square_by_name("c1").unwrap();
    let go = Request::go(TargetRef::Square(c1));
    f.w.take_order(goer, go, true, true, None).unwrap();
    let order = &mut f.w.cm(goer).unwrap().orders[0];
    assert!(order.is_imperative && order.keyword() == Keyword::Go);
    order.kind.aim_mut().unwrap().target = Some(Target::Entity(f.blocker));
    assert!(f.reveals_the_blocker());
}

#[test]
fn a_unit_is_seen_only_within_sight_range_on_a_square_in_view() {
    let mut f = Fords::new();
    f.create("dragon", f.me, "b1", 6);
    // 8.5 meters is the sight range.
    let near = f.create("footman", f.enemy, "c1", 2);
    let far = f.create("footman", f.enemy, "c1", 3);
    f.reveals_the_blocker();
    let seen = &f.w.player(f.me).perception;
    assert_eq!((seen.contains(&near), seen.contains(&far)), (true, false));
}
