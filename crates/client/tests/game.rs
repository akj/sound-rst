//! A whole training game through the real menus, on the real game data,
//! with a recording voice and a test clock. These tests check what the
//! client sends to its voice (texts and recorded sounds), not what a screen
//! reader says.

mod common;

use common::{N, ScriptedPlayer, Step, install};
use soundrts::config::Config;
use soundrts::input::{Key, Mods};
use soundrts::mainmenu::main_menu;
use soundrts::testkit::{Harness, LiveKeys, Script};

/// The position of `map` in the training menu's map list.
fn map_index(map: &str) -> usize {
    let mut h = Harness::new("en", Script::new());
    h.client
        .res
        .multiplayer_maps()
        .iter()
        .position(|m| m.name == map)
        .expect("the map exists")
}

/// The keys from the main menu to jl1 in the training menu's map list, and
/// the time of the next key.
fn to_jl1() -> (Script, f64) {
    let index = map_index("jl1");
    let mut script = Script::new()
        .keep_open()
        .at(5.0)
        .tap(Key::Down)
        .at(15.0)
        .tap(Key::Return)
        .at(30.0)
        .type_text("s")
        .at(50.0)
        .tap(Key::Return);
    let mut t = 65.0;
    for _ in 0..=index {
        script = script.at(t).tap(Key::Down);
        t += 10.0;
    }
    (script, t)
}

fn peasant_orders(g: &soundrts::game::GameInterface) -> String {
    let p = g.host().world().player(g.me);
    p.units
        .iter()
        .filter_map(|&u| g.host().world().entity(u))
        .filter(|e| &*e.type_name == "peasant")
        .map(|e| {
            e.orders()
                .iter()
                .map(|o| o.keyword().as_str())
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[test]
fn a_training_game_on_jl1_through_the_menus() {
    let (script, t) = to_jl1();
    let script = script
        .at(t)
        .tap(Key::Return)
        .at(t + 15.0)
        .tap(Key::Down)
        .at(t + 25.0)
        .tap(Key::Return)
        .at(t + 40.0)
        .tap(Key::Down)
        .at(t + 50.0)
        .tap(Key::Return);
    let live = LiveKeys::default();
    let mut h = Harness::new("en", script.with_live(live.clone()).deadline(3000.0));
    h.client.game.seed = Some(1);
    let steps = vec![
        Step::Turn(3),
        Step::Key("west", Key::Left, N),
        Step::Key("east", Key::Right, N),
        Step::Key("north", Key::Up, N),
        Step::Key("gold", Key::Z, N),
        Step::Key("wood", Key::X, N),
        Step::Key("food", Key::C, N),
        Step::Key("select town hall", Key::W, N),
        Step::Key("train menu", Key::A, N),
        Step::Key("train", Key::Return, N),
        Step::Said("ready", 600),
        Step::Key("select peasant", Key::E, N),
        Step::Key("order go", Key::A, N),
        Step::Key("order gather", Key::A, N),
        Step::Key("to the gold mine", Key::Left, N),
        Step::KeyUntil("target", Key::Tab, N, "gold mine", 10),
        Step::Key("gather", Key::Return, N),
        Step::Probe("gathering", peasant_orders),
        Step::Key("back home", Key::Right, N),
        Step::Key("order build", Key::A, N),
        Step::Key("order build 2", Key::A, N),
        Step::Key("order build 3", Key::A, N),
        Step::Key("meadow", Key::Tab, N),
        Step::Key("build", Key::Return, N),
        Step::Probe("building", peasant_orders),
        Step::Probe("peasants", |g| {
            g.host()
                .world()
                .player(g.me)
                .units
                .iter()
                .filter(|&&u| {
                    g.host()
                        .world()
                        .entity(u)
                        .is_some_and(|e| &*e.type_name == "peasant")
                })
                .count()
                .to_string()
        }),
        Step::Key("units", Key::Space, N),
        Step::Keys(
            "game menu",
            vec![
                (0.0, Key::F10, N),
                (3.0, Key::Down, N),
                (6.0, Key::Return, N),
                (400.0, Key::Escape, N),
                (420.0, Key::Escape, N),
            ],
        ),
    ];
    let player = ScriptedPlayer::new(steps, live, h.utterance_log.clone());
    install(&mut h.client, &player);
    assert_eq!(main_menu(&mut h.client), Ok(()));
    let p = player.borrow();
    let all = h.said_since(0);
    // The menus, up to the start of the game.
    let start = all
        .iter()
        .position(|s| s == "start")
        .expect("the game started");
    assert_eq!(
        all[..4],
        [
            "SoundRTS 1.3.8.1  , please make a selection",
            "single player, , play on your computer",
            "single player,",
            "please make a selection",
        ]
    );
    assert_eq!(
        all[start - 7..=start],
        [
            "jl1 1 ,",
            "jl1 1",
            "please make a selection",
            "invite quiet computer , level 3 ,",
            "invite quiet computer , level 3",
            "please make a selection",
            "start ,",
            "start",
        ]
    );
    // The objective, the first square, then what was seen around, by
    // square.
    assert_eq!(
        all[start + 1..start + 6],
        [
            "objective: neutralized enemy",
            "b 1 , meadows , 1 town hall , 1 farm and 1 peasant",
            ", 1 gold mine at a 1",
            ", 1 wood at c 1",
            ", 1 gold mine and 2 wood at c 2",
        ]
    );
    // Squares: a path west (its sound first), no path north.
    assert_eq!(
        p.said_at("west"),
        ["<move/through_path> a 1 , meadows , in the fog of war , 1 gold mine"]
    );
    assert_eq!(
        p.said_at("east"),
        ["<move/through_path> b 1 , meadows , 1 town hall , 1 farm and 1 peasant"]
    );
    assert_eq!(
        p.said_at("north")[0],
        "<ui/blocked> b 1 , meadows , 1 town hall , 1 farm and 1 peasant"
    );
    // Status keys (news may follow what a key says).
    assert_eq!(p.said_at("gold")[0], "10 gold");
    assert_eq!(p.said_at("wood")[0], "10 wood");
    assert_eq!(p.said_at("food")[0], "9 food to 1");
    // Training a peasant: the order, the gold left, then the new peasant.
    assert_eq!(
        p.said_at("select town hall"),
        ["town hall 1 at b 1 , awaiting your orders"]
    );
    assert_eq!(
        p.said_at("train menu"),
        ["recruit peasant , requires 4 gold and 1 food , press enter to confirm"]
    );
    assert_eq!(
        p.said_at("train"),
        ["recruit peasant", "6 gold", "peasant 2 ready!"]
    );
    assert_eq!(p.note("peasants"), "2");
    // Gathering: the order menu, the target, the confirmation.
    assert_eq!(
        p.said_at("select peasant"),
        ["peasant 1 at b 1 , awaiting your orders"]
    );
    assert_eq!(
        p.said_at("order gather"),
        ["exploit , , press tab to select the target and then press enter to confirm"]
    );
    assert_eq!(
        p.said_at("target").last().map(String::as_str),
        Some(
            "<ui/positional_beep> gold mine in the fog of war , to the southwest , contains 75 gold , exploit"
        )
    );
    assert_eq!(
        p.said_at("gather"),
        ["exploit gold mine in the fog of war ,"]
    );
    assert_eq!(p.note("gathering"), "gather;");
    // Building a farm on a meadow. The gold the peasant brought back is
    // news that waited for the menu to be said.
    assert_eq!(
        p.said_at("order build 3"),
        [
            "build farm on , requires 5 gold and 5 wood , press tab to select the target and then press enter to confirm",
            "7 gold"
        ]
    );
    assert_eq!(
        p.said_at("meadow"),
        ["<ui/positional_beep> a meadow to the northwest , build farm on"]
    );
    assert_eq!(
        p.said_at("build"),
        ["build farm on a meadow", "2 gold", "5 wood"]
    );
    assert_eq!(p.note("building"), "build;");
    assert_eq!(
        p.said_at("units"),
        ["a 1 You control peasant 1 at a 1 , build farm on a meadow ,"]
    );
    // The game menu, the score, and the menus again.
    let end = p.said_at("game menu");
    assert_eq!(end[..3], ["Menu", "cancel game ,", "cancel game"]);
    assert!(end[3].starts_with("Defeat at 2 minutes "), "{}", end[3]);
    assert_eq!(end[4], "2 units produced , 0 lost , 0 neutralized");
    assert!(
        end[6].ends_with(" gold gathered , 9 consumed"),
        "{}",
        end[6]
    );
    assert_eq!(end[7], "10 wood gathered , 5 consumed");
    assert!(end[8].starts_with("score "), "{}", end[8]);
    assert_eq!(
        end[9..],
        [
            "please make a selection",
            "go back to the previous menu",
            "SoundRTS 1.3.8.1  , please make a selection",
            "quit,",
        ]
    );
    assert_eq!(h.log_text(), "", "nothing logged");
}

#[test]
fn a_command_given_before_changing_player_is_the_new_players() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let mut g = h.start_training("jl1", &["easy"], 1);
    h.run_until_turn(&mut g, 2);
    // Paused, so that no turn runs until the end.
    g.game.execute_command(&mut h.client, "p");
    h.run_for(&mut g, 1.0);
    let turn = g.game.host().world().turn();
    let me = g.game.me;
    g.game.execute_command(&mut h.client, "v");
    let ctrl_shift = Mods {
        ctrl: true,
        alt: false,
        shift: true,
    };
    h.key(&mut g, Key::F4, ctrl_shift);
    let other = g.game.me;
    assert_ne!(other, me);
    assert_eq!(g.game.host().world().turn(), turn);
    g.game.execute_command(&mut h.client, "p");
    h.run_until_turn(&mut g, turn + 1);
    let world = g.game.host().world();
    assert!(world.player(other).has_victory);
    assert!(!world.player(me).has_victory);
}

/// Each player of the game: `login` or `ai_type level`, and its income.
fn seats(g: &soundrts::game::GameInterface) -> String {
    use soundrts_world::ControllerKind;
    g.host()
        .record()
        .setup()
        .controllers
        .iter()
        .map(|c| {
            let who = match &c.kind {
                ControllerKind::Human { login, .. } => login.clone(),
                ControllerKind::Computer { ai_type, skill } => {
                    format!("{ai_type} {}", skill.number())
                }
                ControllerKind::Neutral => "neutral".into(),
            };
            format!("{who} {}%", c.income.percent())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[test]
fn the_training_menu_builds_the_game_with_each_players_level_and_income() {
    training_at_level(2);
}

#[test]
fn the_training_menu_offers_level_four() {
    training_at_level(4);
}

/// A training game on jl1 with a quiet computer set from level 3 to
/// `level`, and the player at 200 percent income.
fn training_at_level(level: u8) {
    let (mut script, mut t) = to_jl1();
    // The map; invite a quiet computer; "set quiet computer, level 3, to
    // level 2", the seventh item, or "to level 4", the eighth; "set player
    // to 200 percent income", the fifth; start, the first.
    script = script.at(t).tap(Key::Return);
    t += 15.0;
    let choice = if level < 3 { 5 + level } else { 4 + level };
    for downs in [1, choice, 5, 1] {
        for _ in 0..downs {
            script = script.at(t).tap(Key::Down);
            t += 8.0;
        }
        script = script.at(t).tap(Key::Return);
        t += 15.0;
    }
    let live = LiveKeys::default();
    let mut h = Harness::new("en", script.with_live(live.clone()).deadline(3000.0));
    h.client.game.seed = Some(1);
    let steps = vec![
        Step::Turn(3),
        Step::Probe("seats", seats),
        Step::Keys(
            "game menu",
            vec![
                (0.0, Key::F11, N),
                (5.0, Key::F10, N),
                (8.0, Key::Down, N),
                (11.0, Key::Return, N),
                (400.0, Key::Escape, N),
                (420.0, Key::Escape, N),
            ],
        ),
    ];
    let player = ScriptedPlayer::new(steps, live, h.utterance_log.clone());
    install(&mut h.client, &player);
    assert_eq!(main_menu(&mut h.client), Ok(()));
    let all = h.said_since(0);
    // The list of players names the computer at its level.
    let players = format!("player , quiet computer , level {level} ,");
    assert!(all.contains(&players), "{all:#?}");
    let choice = format!("set quiet computer , level 3 , to level {level}");
    assert!(
        all.contains(&choice) && all.contains(&"set player to 200 percent income".to_owned()),
        "{all:#?}"
    );
    assert_eq!(
        player.borrow().note("seats"),
        format!("player 200%, easy {level} 100%")
    );
}

/// A mod whose rules have a mistake: the player hears what is wrong and
/// where, in place of a game, and is back in the menus.
#[test]
fn a_mod_with_a_mistake_in_its_rules_says_the_file_and_the_line_and_starts_no_game() {
    let user_dir = tempfile::tempdir().unwrap();
    let broken = user_dir.path().join("mods/broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("rules.txt"), "def footman\r\nhp_max fourty\r\n").unwrap();
    let (script, t) = to_jl1();
    // The map; invite a quiet computer; start.
    let script = script
        .at(t)
        .tap(Key::Return)
        .at(t + 15.0)
        .tap(Key::Down)
        .at(t + 25.0)
        .tap(Key::Return)
        .at(t + 40.0)
        .tap(Key::Down)
        .at(t + 50.0)
        .tap(Key::Return);
    let config = Config {
        mods: "broken".to_owned(),
        ..Config::default()
    };
    let mut h = Harness::with_player_folder("en", script.deadline(t + 100.0), config, user_dir);
    let _ = main_menu(&mut h.client);
    let spoken = h.spoken();
    assert_eq!(
        spoken[spoken.len() - 3..],
        [
            "start",
            "the rules are refused: broken/rules.txt, line 2: error in footman.hp_max: \
             fourty is not a number",
            "please make a selection",
        ]
    );
}
