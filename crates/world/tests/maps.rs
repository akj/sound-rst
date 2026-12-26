//! Every map of the original game loads, and games run on them.

mod common;

use std::path::Path;

use soundrts_world::{AiScripts, Controller, Rules, World, multiplayer_default_triggers};

/// The text maps of a folder of the original, by file name.
fn maps_in(relative: &str) -> Vec<String> {
    let dir = common::upstream().join(relative);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".txt"))
        .collect();
    names.sort();
    names
}

fn joined(paths: &[&str]) -> String {
    paths
        .iter()
        .map(|p| common::read(p))
        .collect::<Vec<_>>()
        .join("\n")
}

fn build(rules: &str, ai: &str, map: &str, seed: i64) -> Result<World, String> {
    let mut w = World::new(
        Rules::load(&[rules]).unwrap(),
        AiScripts::load(&[ai]),
        multiplayer_default_triggers(),
        seed,
    );
    w.load_and_build_map(map).map_err(|e| e.0)?;
    Ok(w)
}

/// The original's rules, and each of its mods and campaigns with rules,
/// have no mistake: none is refused.
#[test]
fn the_rules_of_the_original_and_its_mods_load() {
    let layers = [
        "mods/orc/rules.txt",
        "mods/flyingtownhall/rules.txt",
        "mods/teleportation/rules.txt",
        "single/orc/rules.txt",
    ];
    let base = common::read("res/rules.txt");
    assert_eq!(Rules::load(&[&base]).err(), None);
    for layer in layers {
        let rules = Rules::load(&[base.clone(), common::read(layer)]);
        assert_eq!(rules.err(), None, "{layer}");
    }
}

/// A mod gives a class of the game another kind, or derives a class of its
/// own from one: when that is a mistake, it is told in the mod's file, not
/// in the game's, which is right.
#[test]
fn a_mistake_of_a_mod_is_never_told_in_a_file_of_the_game() {
    let base = common::read("res/rules.txt");
    let game = Rules::load(&[&base]).unwrap();
    // Each kind, with a class of the game that is of it.
    let kinds = [
        ("worker", "peasant"),
        ("soldier", "footman"),
        ("building", "farm"),
        ("effect", "meteors"),
        ("deposit", "wood"),
        ("upgrade", "melee_weapon"),
        ("ability", "a_recall"),
        ("faction", "human_faction"),
    ];
    let mut refused = 0;
    for name in game.classnames() {
        for (kind, of_it) in kinds {
            for layer in [
                format!("def {name}\nclass {kind}\n"),
                format!("def {name}\nclass {kind}\nis_a {of_it}\n"),
                format!("def new\nclass {kind}\nis_a {name}\n"),
            ] {
                if let Err(e) = Rules::load(&[&base, &layer]) {
                    refused += 1;
                    assert!(e.contains("text 2, line "), "{layer}{e}");
                }
            }
        }
    }
    assert!(refused > 0);
    // The keep and the castle derive from the town hall.
    assert_eq!(
        Rules::load(&[&base, "def townhall\nmana_cost 4\n"])
            .err()
            .as_deref(),
        Some(
            "the rules are refused: text 2, line 2: error in townhall.mana_cost: a building has no \
             such property"
        )
    );
}

fn multiplayer_maps() -> Vec<String> {
    maps_in("res/multi")
        .into_iter()
        .map(|n| format!("res/multi/{n}"))
        .collect()
}

/// A campaign folder: its rules and AI layers, and its mission maps.
struct Campaign {
    name: String,
    rules: Vec<String>,
    ai: Vec<String>,
    missions: Vec<String>,
}

/// The campaign folders (cut scene chapters are not maps).
fn campaigns() -> Vec<Campaign> {
    let root = common::upstream().join("single");
    let mut out = Vec::new();
    let mut dirs: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    dirs.sort();
    for d in dirs {
        let rel = format!("single/{d}");
        let mut rules = vec!["res/rules.txt".to_owned()];
        let mut ai = vec!["res/ai.txt".to_owned()];
        if Path::new(&root.join(&d).join("rules.txt")).is_file() {
            rules.push(format!("{rel}/rules.txt"));
        }
        if Path::new(&root.join(&d).join("ai.txt")).is_file() {
            ai.push(format!("{rel}/ai.txt"));
        }
        let missions: Vec<String> = (0..)
            .map(|n| format!("{rel}/{n}.txt"))
            .take_while(|p| common::upstream().join(p).is_file())
            .filter(|p| !common::read(p).starts_with("cut_scene_chapter\n"))
            .collect();
        out.push(Campaign {
            name: d,
            rules,
            ai,
            missions,
        });
    }
    out
}

#[test]
fn every_campaign_mission_builds() {
    let mut n = 0;
    for c in campaigns() {
        let rules: Vec<&str> = c.rules.iter().map(String::as_str).collect();
        let ai: Vec<&str> = c.ai.iter().map(String::as_str).collect();
        let (rules, ai) = (joined(&rules), joined(&ai));
        for m in c.missions {
            build(&rules, &ai, &common::read(&m), 0)
                .unwrap_or_else(|e| panic!("{} {m}: {e}", c.name));
            n += 1;
        }
    }
    // 12 missions and a cut scene in the main campaign, 1 orc mission.
    assert_eq!(n, 13, "missions built");
}

/// The mods have no maps of their own; their rules must still accept every
/// multiplayer map.
#[test]
fn every_multiplayer_map_builds_with_each_mod() {
    let mods = ["flyingtownhall", "orc", "teleportation"];
    for m in mods {
        let rules = joined(&["res/rules.txt", &format!("mods/{m}/rules.txt")]);
        let ai_path = format!("mods/{m}/ai.txt");
        let ai = if common::upstream().join(&ai_path).is_file() {
            joined(&["res/ai.txt", &ai_path])
        } else {
            joined(&["res/ai.txt"])
        };
        for map in multiplayer_maps() {
            build(&rules, &ai, &common::read(&map), 0)
                .unwrap_or_else(|e| panic!("mod {m}, {map}: {e}"));
        }
    }
}

#[test]
fn two_player_games_run_200_turns_on_every_multiplayer_map() {
    let rules = joined(&["res/rules.txt"]);
    let ai = joined(&["res/ai.txt"]);
    let mut played = 0;
    let maps = multiplayer_maps();
    assert!(maps.len() >= 60, "only {} maps found", maps.len());
    for (i, m) in maps.iter().enumerate() {
        let mut w = build(&rules, &ai, &common::read(m), i as i64).unwrap();
        if w.map.header.nb_players_max < 2 {
            continue;
        }
        let players = w
            .populate_map(
                &[Controller::human("me", true), Controller::computer("easy")],
                true,
                true,
            )
            .unwrap_or_else(|e| panic!("{m}: {e}"));
        let me = players[0];
        let townhall = w
            .player(me)
            .units
            .iter()
            .copied()
            .find(|&u| &*w.entity(u).unwrap().type_name == "townhall");
        if let Some(th) = townhall {
            w.queue_command(me, &format!("control {th}"));
            w.queue_command(me, "order 0 0 train peasant");
        }
        w.drain_warnings();
        for _ in 0..200 {
            w.update();
            w.drain_events(me);
        }
        assert_eq!(w.time, 200 * 300, "{m}");
        // A warning during the game would be an error the original catches.
        let warnings = w.drain_warnings();
        assert!(warnings.is_empty(), "{m}: {warnings:?}");
        played += 1;
    }
    assert!(played >= 5, "games played: {played}");
}

/// The error of a small map that asks for too much, made of `lines` and a
/// start on a1.
fn map_error(lines: &str) -> String {
    let text = format!("square_width 12\nnb_columns 3\nstarting_squares a1\n{lines}\n");
    match build(
        &joined(&["res/rules.txt"]),
        &joined(&["res/ai.txt"]),
        &text,
        0,
    ) {
        Ok(_) => panic!("the map built: {text}"),
        Err(e) => e,
    }
}

#[test]
fn a_map_with_too_many_lines_is_refused() {
    assert_eq!(
        map_error("nb_lines 100\nstarting_units farm"),
        "100 lines, more than 99"
    );
}

#[test]
fn a_map_with_too_many_meadows_is_refused() {
    assert_eq!(
        map_error("nb_lines 3\nnb_meadows_by_square 1000000000\nstarting_units farm"),
        "1000000000 meadows by square, more than 50"
    );
}

#[test]
fn a_map_with_too_many_start_units_is_refused() {
    assert_eq!(
        map_error("nb_lines 3\nstarting_units 9000 footman 1001 peasant"),
        "the starts give 10001 units, more than 10000"
    );
}

#[test]
fn a_map_with_squares_too_wide_or_empty_is_refused() {
    assert_eq!(
        map_error("nb_lines 3\nsquare_width 101\nstarting_units farm"),
        "a square width of 101, not from 1 to 100"
    );
    assert_eq!(
        map_error("nb_lines 3\nsquare_width 0\nstarting_units farm"),
        "a square width of 0, not from 1 to 100"
    );
}

#[test]
fn a_trigger_owner_ending_in_a_wide_character_is_unknown() {
    let text = "square_width 12\nnb_columns 3\nnb_lines 3\nstarting_squares a1\n\
                starting_units farm\ntrigger 1é (timer 0) (victory)\n";
    let mut w = build(
        &joined(&["res/rules.txt"]),
        &joined(&["res/ai.txt"]),
        text,
        0,
    )
    .unwrap();
    assert_eq!(
        w.drain_warnings(),
        ["1é is unknown (in \"trigger 1é ( timer 0 ) ( victory )\")"]
    );
}

#[test]
fn a_map_text_over_the_size_limits_is_refused() {
    let big = format!("; {}\n", "x".repeat(300_000));
    assert_eq!(map_error(&big), "300053 bytes, more than 262144");
    assert_eq!(
        map_error(&"\n".repeat(10_000)),
        "10005 lines, more than 10000"
    );
    let long = format!("starting_units {}", "farm ".repeat(1000));
    assert_eq!(
        map_error(&long),
        "a line of 5015 bytes, more than 4096 (in \"starting_units farm farm farm farm farm ...\")"
    );
}

/// Each `(` of a trigger went one call deeper when the trigger was dropped,
/// so deep enough parentheses overflowed the stack. Parentheses as deep as
/// the limit are read, and a list where the condition's name should be is
/// refused.
#[test]
fn a_trigger_nested_too_deep_is_refused() {
    let nested = |depth: usize| {
        format!(
            "nb_lines 3\nstarting_units farm\ntrigger players {}timer 0{} ( victory )",
            "( ".repeat(depth),
            " )".repeat(depth)
        )
    };
    assert!(
        map_error(&nested(32))
            .starts_with("a list where a word is expected (in \"trigger players ( ( ( "),
        "{}",
        map_error(&nested(32))
    );
    assert!(
        map_error(&nested(33))
            .starts_with("parentheses nested more than 32 deep in trigger players"),
        "{}",
        map_error(&nested(33))
    );
    assert!(map_error(&nested(10_000)).starts_with("a line of 40035 bytes, more than 4096"));
}

#[test]
fn a_map_with_too_many_starts_or_triggers_is_refused() {
    assert_eq!(
        map_error(&"computer_only 0 0 a1 farm\n".repeat(200)),
        "201 starting places, more than 200"
    );
    assert_eq!(
        map_error(&format!(
            "nb_lines 3\n{}",
            "trigger players ( timer 0 ) ( victory )\n".repeat(1001)
        )),
        "more than 1000 triggers (in \"trigger players ( timer 0 ) ( victory )\")"
    );
}

/// A trigger is copied to each start it belongs to, so a short line could
/// make many copies.
#[test]
fn triggers_too_large_once_copied_are_refused() {
    let owners = "players ".repeat(500);
    let text = format!(
        "nb_lines 3\nstarting_units farm\n{}trigger ( {owners}) ( timer 0 ) ( victory )",
        "player 0 0 a1 farm\n".repeat(100)
    );
    let e = map_error(&text);
    assert!(
        e.starts_with(
            "the triggers come to more than 20000 words and lists once copied to their starts"
        ),
        "{e}"
    );
}

#[test]
fn starting_units_copied_to_too_many_starting_squares_are_refused() {
    let squares: Vec<String> = (1..=10).map(|n| format!("a{n} b{n} c{n}")).collect();
    let text = format!(
        "nb_lines 10\nstarting_squares {}\nstarting_units {}",
        squares.join(" "),
        "0 farm ".repeat(200)
    );
    assert_eq!(
        map_error(&text),
        "400 starting units on 31 starting squares, more than 10000"
    );
}

/// Each passage is a pair of exits, and finding a way goes from each exit
/// of a square to each other, so repeated passage lines made the first turn
/// take seconds.
#[test]
fn a_map_with_too_many_passages_or_exits_is_refused() {
    assert_eq!(
        map_error(&format!(
            "nb_lines 3\nstarting_units farm\n{}",
            "west_east_paths a1 a2 a3 b1 b2 b3\n".repeat(334)
        )),
        "2004 passages, more than 2000"
    );
    assert_eq!(
        map_error(&format!(
            "nb_lines 3\nstarting_units farm\n{}",
            "west_east_paths a1\n".repeat(17)
        )),
        "a1 has 17 exits, more than 16"
    );
}

/// The rules and the simulation add and multiply these numbers in 64 bits.
#[test]
fn a_map_number_beyond_the_limit_is_refused() {
    assert_eq!(
        map_error("nb_lines 3\nstarting_units farm\nstarting_resources 3000000"),
        "3000000000 is beyond 2147483647 (in \"starting_resources 3000000\")"
    );
    assert_eq!(
        map_error("nb_lines 3\nstarting_units farm\nglobal_food_limit 9223372036854775807"),
        "9223372036854775807 is beyond 2147483647 (in \"global_food_limit 9223372036854775807\")"
    );
    assert_eq!(
        map_error("nb_lines 3\nstarting_units farm\ngoldmine 3000000 a1"),
        "3000000000 is beyond 2147483647 (in \"goldmine 3000000\")"
    );
}

#[test]
fn removed_meadows_take_the_first_meadow_left_on_their_square() {
    let text = "square_width 12\nnb_columns 2\nnb_lines 1\nstarting_squares a1\n\
                starting_units farm\nnb_meadows_by_square 2\nadditional_meadows a1 b1\n\
                remove_meadows b1 a1 b1 b1 b1\n";
    let w = build(
        &joined(&["res/rules.txt"]),
        &joined(&["res/ai.txt"]),
        text,
        0,
    )
    .unwrap();
    let meadows = |name: &str| {
        let s = w.squares.iter().position(|s| s.name == name).unwrap();
        w.nb_meadows(soundrts_world::SquareId(s as u32))
    };
    assert_eq!((meadows("a1"), meadows("b1")), (2, 0));
}

/// A timer's number is read when the map loads and multiplied by the map's
/// timer coefficient: the trigger first runs at the first check of the
/// triggers on or after that second. `0.1 * 30` is 3 seconds, `0.25 * 30`
/// is 7.5, and a time of 0 or less runs at the first check.
#[test]
fn a_timer_runs_at_the_second_its_number_gives() {
    let text = "square_width 12\nnb_columns 3\nnb_lines 3\nstarting_squares a1\n\
                starting_units townhall farm peasant\ntimer_coefficient 30\n\
                trigger all (timer 0.1) (add_objective 1 1)\n\
                trigger all (timer 0) (add_objective 2 2)\n\
                trigger all (timer -1) (add_objective 3 3)\n\
                trigger all (timer 0.25) (add_objective 4 4)\n";
    let mut w = build(
        &joined(&["res/rules.txt"]),
        &joined(&["res/ai.txt"]),
        text,
        0,
    )
    .unwrap();
    let me = w
        .populate_map(&[Controller::human("me", true)], true, true)
        .unwrap()[0];
    let mut first_run: Vec<(String, i64)> = Vec::new();
    for _ in 0..40 {
        w.update();
        for o in &w.player(me).objectives {
            if !first_run.iter().any(|(n, _)| *n == o.number) {
                first_run.push((o.number.clone(), w.time));
            }
        }
    }
    // The milliseconds of the first run, the same as when the number was
    // read at each check.
    let expected = [("2", 1500), ("3", 1500), ("1", 3300), ("4", 8400)];
    let first_run: Vec<(&str, i64)> = first_run.iter().map(|(n, t)| (&**n, *t)).collect();
    assert_eq!(first_run, expected);
}

/// A default trigger of the game type that names nothing refuses the map,
/// and the refusal quotes the whole trigger.
#[test]
fn a_default_trigger_naming_nothing_is_refused_with_its_words() {
    let mut w = World::new(
        Rules::load(&[joined(&["res/rules.txt"])]).unwrap(),
        AiScripts::load(&[joined(&["res/ai.txt"])]),
        vec![soundrts_world::DefaultTrigger {
            owners: "players".to_owned(),
            condition: vec!["has".to_owned(), "easy".to_owned()],
            action: vec!["victory".to_owned()],
        }],
        0,
    );
    let text = "square_width 12\nnb_columns 3\nnb_lines 3\nstarting_squares a1\n\
                starting_units townhall farm peasant\n";
    assert_eq!(
        w.load_and_build_map(text).map_err(|e| e.0),
        Err("no type easy (in \"trigger players ( has easy ) ( victory )\")".to_owned())
    );
}
