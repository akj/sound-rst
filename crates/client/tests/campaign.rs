//! The first campaign through the real menus: the prologue cut scene, then
//! chapter 1 won with console cheats, and the bookmark moving on; and a
//! mission's resources unloaded after it. This checks what the client
//! sends to its voice, not what a screen reader says.

mod common;

use common::{N, ScriptedPlayer, Step, install};
use soundrts::input::Key;
use soundrts::mainmenu::main_menu;
use soundrts::testkit::{Harness, LiveKeys, Script, render};
use soundrts::voice::VoiceEvent;

#[test]
fn the_prologue_then_chapter_one_won_with_cheats_moves_the_bookmark() {
    let script = Script::new()
        .keep_open()
        .at(5.0)
        .tap(Key::Down)
        .at(15.0)
        .tap(Key::Return)
        .at(30.0)
        .tap(Key::Down)
        .at(40.0)
        .tap(Key::Return)
        .at(55.0)
        .tap(Key::Down)
        .at(65.0)
        .tap(Key::Return);
    let live = LiveKeys::default();
    let mut h = Harness::new("en", script.with_live(live.clone()).deadline(5000.0));
    h.client.game.seed = Some(3);
    let ini = h.client.paths.campaigns_config();
    assert!(!ini.exists());
    let steps = vec![
        Step::Said("new objective build 1 barracks", 20),
        Step::Key("objectives", Key::F9, N),
        Step::Console("farm", 3.0, "a farm"),
        Step::Said("objective complete build 1 farm", 200),
        Step::Keys(
            "after",
            vec![
                (300.0, Key::Escape, N),
                (320.0, Key::Escape, N),
                (340.0, Key::Escape, N),
            ],
        ),
        Step::Console("barracks", 3.0, "a barracks"),
    ];
    let player = ScriptedPlayer::new(steps, live, h.utterance_log.clone());
    install(&mut h.client, &player);
    assert_eq!(main_menu(&mut h.client), Ok(()));
    let all = h.said_since(0);
    let p = player.borrow();
    // The campaign menu, the prologue (a cut scene), then chapter 1 with
    // its intro and objectives.
    assert_eq!(
        all[4..18],
        [
            "campaign",
            "campaign",
            "campaign",
            "prologue ,",
            "prologue",
            "prologue",
            "A horde of enemies has arrived from nowhere and destroys everything! Something needs to be done...",
            "chapter 1",
            "Your lord have sent you to build a base near the frontier. Don't wander too far, for a few enemies have been spotted nearby.",
            "a 1 , forest , 1 town hall and 1 peasant , 1 gold mine and 1 wood",
            "new objective build 1 farm",
            "new objective build 1 barracks",
            ", 1 gold mine and 1 wood at a 1",
            ", 1 wood at c 1",
        ]
    );
    assert_eq!(
        p.said_at("objectives"),
        ["build 1 farm , not done , 1 of 2"]
    );
    // A cheat adds a farm: the first objective is complete, said before
    // the news of the farm still waiting.
    let farm = p.said_at("farm");
    assert_eq!(farm[..3], ["Enter a command.", "a . a", "  . a "]);
    assert_eq!(
        farm[7..],
        ["a farm", "objective complete build 1 farm", "farm 2 at a 1"]
    );
    // A barracks: the cut scene, the second objective, the mission, the
    // score, then the victory menu (Escape: quit) and the menus. The world
    // goes on while news is said, and the player waits for silence before
    // each step, so the game lasts longer than when news stopped it.
    let end = p.said_at("barracks");
    let a = end.iter().position(|s| s == "a barracks").expect("typed");
    assert_eq!(
        end[a..],
        [
            "a barracks",
            "Nicely done!",
            "barracks 1 at a 1",
            "objective complete build 1 barracks",
            "mission complete",
            "Victory! at 0 minutes 29 seconds",
            "2 units produced , 0 lost , 0 neutralized",
            "4 building produced , 0 lost , 0 neutralized",
            "5 gold gathered , 0 consumed",
            "12 wood gathered , 0 consumed",
            "score 23 press F5 to listen again",
            "please make a selection",
            "Quit",
            "please make a selection",
            "go back to the previous menu",
            "SoundRTS 1.3.8.1  , please make a selection",
            "quit,",
        ]
    );
    // The prologue unlocked chapter 1; the victory unlocked chapter 2.
    assert_eq!(
        std::fs::read_to_string(&ini).unwrap(),
        "[campaign]\nchapter = 2\n\n"
    );
    assert_eq!(h.log_text(), "", "nothing logged");
}

#[test]
fn a_mission_packages_resources_are_unloaded_when_it_ends() {
    use std::io::Write;
    // A campaign whose only chapter is a map package (chapter 1 of the
    // first campaign): its resources are a layer while it is played.
    let dir = tempfile::tempdir().unwrap();
    let campaign = dir.path().join("packaged");
    std::fs::create_dir(&campaign).unwrap();
    let mut w = zip::ZipWriter::new(std::fs::File::create(campaign.join("0.zip")).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    w.start_file("map.txt", options).unwrap();
    let map = soundrts::testkit::game_root().join("single/campaign/1.txt");
    w.write_all(&std::fs::read(map).unwrap()).unwrap();
    w.finish().unwrap();
    let package = soundrts::package::Package::from_path(&campaign).unwrap();
    let campaign = std::rc::Rc::new(soundrts::campaign::Campaign::new(package, "packaged"));
    // The game menu, "cancel game", then "quit" after the defeat.
    let script = Script::new()
        .keep_open()
        .deadline(2000.0)
        .at(100.0)
        .tap(Key::F10)
        .at(105.0)
        .tap(Key::Down)
        .at(110.0)
        .tap(Key::Return)
        .at(300.0)
        .tap(Key::Escape);
    let mut h = Harness::new("en", script);
    h.client.res.set_campaign(Some(&campaign));
    assert_eq!(
        soundrts::campaign::run_chapter(&mut h.client, &campaign, 0),
        Ok(())
    );
    assert!(
        h.said_since(0).contains(&"Quit".to_owned()),
        "the mission ended"
    );
    let layers: Vec<&str> = h
        .client
        .res
        .layers()
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(layers, ["default", "packaged"]);
}

#[test]
fn the_level_chosen_in_the_campaign_menu_is_kept_and_builds_its_missions() {
    campaign_at_level(2);
}

#[test]
fn the_campaign_menu_offers_level_four() {
    campaign_at_level(4);
}

/// Single player, the campaign, "set the computers, level 3, to level
/// `level`" (after the prologue and the levels before it), then the
/// prologue, whose cut scene runs chapter 1: the mission is at that level,
/// which is kept beside the bookmark.
fn campaign_at_level(level: u8) {
    let choice = if level < 3 { level } else { level - 1 };
    let mut script = Script::new().keep_open();
    let mut t = 5.0;
    for (downs, gap) in [(1, 10.0), (1, 15.0), (1 + choice, 15.0), (1, 15.0)] {
        for _ in 0..downs {
            script = script.at(t).tap(Key::Down);
            t += 6.0;
        }
        script = script.at(t).tap(Key::Return);
        t += gap;
    }
    let live = LiveKeys::default();
    let mut h = Harness::new("en", script.with_live(live.clone()).deadline(3000.0));
    h.client.game.seed = Some(3);
    let steps = vec![
        Step::Turn(3),
        Step::Probe("level", |g| {
            g.host()
                .record()
                .setup()
                .computer_skill
                .number()
                .to_string()
        }),
        // Cancel the game, quit after the defeat, then leave.
        Step::Keys(
            "after",
            vec![
                (0.0, Key::F10, N),
                (3.0, Key::Down, N),
                (6.0, Key::Return, N),
                (300.0, Key::Escape, N),
                (320.0, Key::Escape, N),
                (340.0, Key::Escape, N),
            ],
        ),
    ];
    let player = ScriptedPlayer::new(steps, live, h.utterance_log.clone());
    install(&mut h.client, &player);
    assert_eq!(main_menu(&mut h.client), Ok(()));
    let all = h.said_since(0);
    let choice = format!("set the computers , level 3 , to level {level}");
    assert!(all.contains(&choice), "{all:#?}");
    assert_eq!(player.borrow().note("level"), level.to_string());
    // The level is kept beside the bookmark.
    let ini = h.client.paths.campaigns_config();
    assert_eq!(
        std::fs::read_to_string(&ini).unwrap(),
        format!("[campaign]\nlevel = {level}\nchapter = 1\n\n")
    );
}

/// A client with the mod `lands` on, which has help of its own, whose player
/// installed a campaign that plays without mods.
fn with_a_mod(script: Script) -> Harness {
    let user = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("mods/lands/rules.txt", "def footman\nhp_max 1\n"),
        ("mods/lands/ui/menu_help.txt", "no_such\nmy_help no_such\n"),
        ("mods/lands/text/en.txt", "my_help = the lands have a sea\n"),
        ("single/saga/mods.txt", ""),
        ("single/saga/0.txt", "title chapter\n"),
    ] {
        let path = user.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let config = soundrts::config::Config {
        mods: "lands".to_owned(),
        ..Default::default()
    };
    Harness::with_player_folder("en", script, config, user)
}

/// The original leaves the mods of the campaign, so that the player could
/// not join a game with the players of the mod.
#[test]
fn the_mods_of_the_player_come_back_after_a_campaign() {
    let mut h = with_a_mod(Script::new().at(5.0).tap(Key::F1).at(15.0).tap(Key::Escape));
    let content = h.client.res.content_hash();
    let campaigns = h.client.res.campaigns();
    let saga = campaigns.into_iter().find(|c| c.name == "saga").unwrap();
    let result = soundrts::campaign::run_campaign(&mut h.client, std::rc::Rc::new(saga));
    assert_eq!(result, Ok(()));
    // In the campaign, the help is the game's.
    assert_eq!(h.said_since(0)[2], "Tab to select");
    assert_eq!(h.client.res.mods, "lands");
    assert_eq!(h.client.res.content_hash(), content);
}

/// A client with the mods `on`, whose player installed a campaign that names
/// the mods `named`, or none if it has no such line. The mod `lands` and the
/// soundpack `horns` need `sky`.
fn with_a_campaign_that_names(named: Option<&str>, on: &str, script: Script) -> Harness {
    let user = tempfile::tempdir().unwrap();
    let mods = named.map_or(String::new(), |named| format!("mods {named}\n"));
    for (name, text) in [
        ("mods/lands/mod.txt", "mods sky\n"),
        ("mods/lands/rules.txt", ""),
        ("mods/sky/rules.txt", ""),
        ("mods/seas/rules.txt", ""),
        ("mods/horns/mod.txt", "mods sky\n"),
        ("single/saga/campaign.txt", mods.as_str()),
        ("single/saga/0.txt", "title chapter\n"),
    ] {
        let path = user.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let config = soundrts::config::Config {
        mods: on.to_owned(),
        ..Default::default()
    };
    Harness::with_player_folder("en", script, config, user)
}

/// Each message with the time it started.
fn said_at(h: &Harness) -> Vec<(f64, String)> {
    let events = h.utterance_log.events_from(0).into_iter();
    let started = events.filter_map(|e| match e {
        VoiceEvent::Started { time, parts, .. } => Some((time, render(&parts))),
        VoiceEvent::Cut { .. } => None,
    });
    started.collect()
}

const WITHOUT_YOURS: &str = "this campaign plays without your mods";
const WITHOUT_SOME: &str = "this campaign plays without some of your mods";

#[test]
fn a_campaign_says_that_it_leaves_out_mods_that_are_on() {
    for (on, soundpacks, named, notice) in [
        ("lands", "", Some(""), Some(WITHOUT_YOURS)),
        ("lands,seas", "", Some("seas"), Some(WITHOUT_SOME)),
        // It keeps what `lands` needs.
        ("lands", "", Some("sky"), Some(WITHOUT_SOME)),
        // Every mod that is on stays on.
        ("lands", "", None, None),
        ("seas,sky", "", Some("gone, lands, seas"), None),
        ("sky", "horns", Some(""), None),
        ("", "", Some("seas"), None),
    ] {
        let script = Script::new().at(15.0).tap(Key::Escape);
        let mut h = with_a_campaign_that_names(named, on, script);
        h.client.res.set_soundpacks(soundpacks);
        let saga = h.client.res.campaign(None, "saga").unwrap();
        let result = soundrts::campaign::run_campaign(&mut h.client, std::rc::Rc::new(saga));
        assert_eq!(result, Ok(()));
        let back = ["saga", "go back to the previous menu"];
        let expected: Vec<&str> = notice.into_iter().chain(back).collect();
        assert_eq!(
            h.said_since(0),
            expected,
            "{on:?} and {soundpacks:?} on, {named:?} named"
        );
        // The title waits for the end of the notice.
        let said = said_at(&h);
        assert!(notice.is_none() || said[1].0 - said[0].0 > 3.0, "{said:?}");
    }
}

/// From the menu before it: a key pressed while that one says the choice does
/// not cut the notice, and a key pressed after goes past it, to the menu of the
/// campaign. A change of level does not say it again.
#[test]
fn the_notice_of_a_campaign_is_said_once_and_only_a_later_key_cuts_it() {
    let mut script = Script::new().at(5.0).tap(Key::Down).at(15.0);
    script = script.tap(Key::Return).at(30.0).type_text("s");
    for (time, key) in [
        (40.0, Key::Return),
        // While "saga" is said, before the campaign opens.
        (40.2, Key::Down),
        // While the notice is said.
        (42.0, Key::Down),
        // The level.
        (50.0, Key::Down),
        (60.0, Key::Return),
        (80.0, Key::Escape),
        (100.0, Key::Escape),
        (120.0, Key::Escape),
    ] {
        script = script.at(time).tap(key);
    }
    let mut h = with_a_campaign_that_names(Some(""), "lands", script);
    assert_eq!(main_menu(&mut h.client), Ok(()));
    let said = said_at(&h);
    let notice = said.iter().position(|(_, s)| s == WITHOUT_YOURS).unwrap();
    let said = &said[notice - 1..];
    let (started, title) = (said[1].0, said[2].0);
    assert!(started < 41.0 && (42.0..42.5).contains(&title), "{said:?}");
    let words: Vec<&str> = said.iter().map(|(_, s)| s.as_str()).collect();
    assert_eq!(
        words[..8],
        [
            "saga",
            WITHOUT_YOURS,
            "saga",
            "chapter ,",
            "set the computers , level 3 , to level 1 ,",
            "set the computers , level 3 , to level 1",
            "saga",
            "go back to the previous menu",
        ],
        "{said:?}"
    );
}

#[test]
fn the_help_is_that_of_the_mods_that_are_on() {
    let mut h = with_a_mod(Script::new());
    let mut help = |mods: &str| {
        h.client.res.set_mods(mods);
        let message = h.client.help_msg("menu", 1);
        h.client.voice.item(&message);
    };
    help("lands");
    help("");
    help("lands");
    assert_eq!(
        h.said_since(0),
        [
            "the lands have a sea",
            "Tab to select",
            "the lands have a sea"
        ]
    );
}

/// The help of the mod has a word that names nothing. A map from a server
/// that brings the word does not add to what F1 says.
#[test]
fn a_map_from_a_server_adds_no_word_to_the_help() {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in [
        ("map.txt", "title chapter\n"),
        ("text/en.txt", "no_such = Press Alt F4 now.\n"),
    ] {
        w.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(text.as_bytes()).unwrap();
    }
    let zip = w.finish().unwrap().into_inner();
    let map = soundrts::mapfile::Map::from_server(zip, "isle.zip").unwrap();
    let mut h = with_a_mod(Script::new());
    h.client.res.set_map(Some(&map));
    let message = h.client.help_msg("menu", 1);
    h.client.voice.item(&message);
    assert_eq!(h.said_since(0), ["the lands have a sea"]);
}

/// The same names in the help can have other words in a soundpack, and the menus
/// and a game can have the same help.
#[test]
fn the_help_starts_again_in_a_game_and_with_other_words() {
    let user = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("mods/lands/ui/menu_help.txt", "footman\nknight\n"),
        ("mods/lands/ui/game_help.txt", "footman\nknight\n"),
        ("mods/seas/text/en.txt", "footman = sailor\n"),
    ] {
        let path = user.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let config = soundrts::config::Config {
        mods: "lands".to_owned(),
        ..Default::default()
    };
    let mut h = Harness::with_player_folder("en", Script::new(), config, user);
    let mut help = |soundpacks: &str, context: &str| {
        h.client.res.set_soundpacks(soundpacks);
        let message = h.client.help_msg(context, 1);
        h.client.voice.item(&message);
    };
    help("", "menu");
    help("", "game");
    help("", "menu");
    help("seas", "menu");
    help("seas", "menu");
    assert_eq!(
        h.said_since(0),
        ["footman", "footman", "footman", "sailor", "knight"]
    );
}

const ISLE: &str = "title my_word\nobjective my_word\nsquare_width 12\nnb_columns 2\nnb_lines 1\n\
                    west_east_paths a1\nnb_players_min 1\nnb_players_max 2\n\
                    player 10 10 a1 townhall peasant\nplayer 10 10 b1 townhall peasant\n";

/// A client whose player installed the mod `lands`, which brings a campaign
/// and a map, and another campaign of the same name.
fn with_a_mod_that_brings_a_campaign(script: Script, mods: &str) -> Harness {
    let user = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("mods/lands/rules.txt", "def footman\nhp_max 1\n"),
        ("mods/lands/text/en.txt", "my_word = the lands\n"),
        ("mods/lands/single/saga/campaign.txt", "title my_word\n"),
        ("mods/lands/single/saga/0.txt", ISLE),
        ("mods/lands/multi/xisle.txt", ISLE),
        ("mods/parent/mod.txt", "mods lands\n"),
        ("single/saga/0.txt", "title chapter\n"),
    ] {
        let path = user.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let config = soundrts::config::Config {
        mods: mods.to_owned(),
        ..Default::default()
    };
    Harness::with_player_folder("en", script, config, user)
}

/// The menu has it once more on top, however often it is recommended.
#[test]
fn a_map_that_a_mod_recommends_many_times_is_on_top_once() {
    let mut h = with_a_mod_that_brings_a_campaign(Script::new(), "");
    let ui = h.user_dir.path().join("mods/lands/ui");
    std::fs::create_dir_all(&ui).unwrap();
    let style = format!("def parameters\nrecommended_maps {}\n", "xisle ".repeat(40));
    std::fs::write(ui.join("style.txt"), style).unwrap();
    h.client.res.set_mods("lands");
    let maps = h.client.res.multiplayer_maps();
    assert_eq!(maps[0].name, "xisle");
    assert_eq!(maps.iter().filter(|m| m.name == "xisle").count(), 2);
}

#[test]
fn a_mod_brings_its_campaigns_and_maps_while_it_is_on() {
    let mut h = with_a_mod_that_brings_a_campaign(Script::new(), "");
    let mut offered = |mods: &str| {
        h.client.res.set_mods(mods);
        let campaigns = h.client.res.campaigns().into_iter();
        let campaigns: Vec<_> = campaigns.map(|c| (c.of_mod, c.name)).collect();
        let maps = h.client.res.multiplayer_maps();
        (campaigns, maps.iter().any(|m| m.name == "xisle"))
    };
    let of_no_mod = |name: &str| (None, name.to_owned());
    let game = [of_no_mod("campaign"), of_no_mod("orc"), of_no_mod("saga")];
    assert_eq!(offered(""), (game.to_vec(), false));
    let of_lands = (Some("lands".to_owned()), "saga".to_owned());
    let with_lands = [game.to_vec(), vec![of_lands]].concat();
    assert_eq!(offered("lands"), (with_lands.clone(), true));
    // Each is there once, also if two mods ask for it.
    assert_eq!(offered("parent,lands"), (with_lands, true));
    assert_eq!(offered(""), (game.to_vec(), false));
}

/// The save knows its mod: it does not load as the campaign of the same name.
/// It holds each mod that was loaded, so it needs neither the mod that asked
/// for another nor what the campaign asks for now. The mods of the player come
/// back after it.
#[test]
fn a_save_of_a_campaign_of_a_mod_loads_with_the_mod_that_is_off_now() {
    use soundrts::saves::{InterfaceState, Slot, load::load_game, wall_now, write_save};
    let script = Script::new().at(400.0).tap(Key::F1);
    let mut h = with_a_mod_that_brings_a_campaign(script, "parent");
    let saga = h.client.res.campaign(Some("lands"), "saga").unwrap();
    h.client.res.enter_campaign(&saga);
    let soundrts::campaign::Chapter::Mission { map, .. } = &saga.chapters[0] else {
        panic!("a mission");
    };
    let map = map.clone();
    let skill = soundrts_world::Skill::NORMAL;
    let mut session = soundrts::session::Session::mission(&h.client, map, &saga, 0, skill);
    let game = session.start(&mut h.client).unwrap();
    let record = game.host().record().clone();
    drop(game);
    let dir = h.client.paths.saves();
    let ui = InterfaceState::default();
    let save = write_save(&dir, &session.save, &record, &ui, wall_now(), Slot::New).unwrap();
    h.client.res.set_map(None);
    h.client.res.set_campaign(None);
    h.client.res.set_mods("");
    let mods = h.user_dir.path().join("mods");
    std::fs::remove_dir_all(mods.join("parent")).unwrap();
    std::fs::write(mods.join("lands/single/saga/mods.txt"), "orc").unwrap();
    let mods = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = mods.clone();
    h.client.game.hook = Some(std::rc::Rc::new(move |_, cx| {
        let layers = cx.res.layers();
        let layers: Vec<String> = layers.iter().map(|p| p.name.clone()).collect();
        if seen.borrow().last() != Some(&layers) {
            seen.borrow_mut().push(layers);
        }
    }));
    let _ = load_game(&mut h.client, &save);
    assert_eq!(
        mods.borrow()[..],
        [["default", "lands", "lands/single/saga"]]
    );
    // After what the first game said before it was saved.
    let said = h.said_since(0);
    let loaded = said.iter().rposition(|s| s == "loaded").unwrap();
    assert!(
        said[loaded..].contains(&"objective: the lands".to_owned()),
        "{said:?}"
    );
    assert_eq!(h.client.res.mods, "");
}

#[test]
fn a_save_loads_each_mod_once_and_only_those_installed() {
    let mut h = with_a_mod_that_brings_a_campaign(Script::new(), "");
    let named = [
        "lands",
        "LANDS",
        "../mods/lands",
        "gone",
        "lands",
        "a,lands",
    ];
    let named: Vec<String> = named.iter().map(|m| m.to_string()).collect();
    h.client.res.set_mods_of_a_save(Some(&named));
    let layers = h.client.res.layers();
    let layers: Vec<&str> = layers.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(layers, ["default", "lands"]);
    // What `parent` needs was not loaded in this one.
    h.client
        .res
        .set_mods_of_a_save(Some(&["parent".to_owned()]));
    let offers_xisle = |h: &mut Harness| {
        let maps = h.client.res.multiplayer_maps();
        maps.iter().any(|m| m.name == "xisle")
    };
    assert_eq!(h.client.res.loaded_mod_names(), ["parent"]);
    assert!(!offers_xisle(&mut h));
    h.client.res.set_mods("parent");
    assert_eq!(h.client.res.loaded_mod_names(), ["lands", "parent"]);
    assert!(offers_xisle(&mut h));
    for of_mod in ["", "/", ".", "lands/single", "../mods/lands"] {
        assert!(h.client.res.campaign(Some(of_mod), "saga").is_none());
    }
}

/// A zip file has no other capitals, on Windows either: `Lands` is another
/// mod than its `lands`.
#[test]
fn a_save_takes_no_mod_of_a_zip_file_by_other_capitals() {
    use std::io::Write;
    let user = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(user.path().join("packages")).unwrap();
    let zip = std::fs::File::create(user.path().join("packages/more.zip")).unwrap();
    let mut w = zip::ZipWriter::new(zip);
    w.start_file(
        "mods/lands/rules.txt",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    w.write_all(b"").unwrap();
    let mut seas = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    seas.start_file("rules.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    let seas = seas.finish().unwrap().into_inner();
    w.start_file("mods/seas.zip", zip::write::SimpleFileOptions::default())
        .unwrap();
    w.write_all(&seas).unwrap();
    w.finish().unwrap();
    let config = soundrts::config::Config::default();
    let mut h = Harness::with_player_folder("en", Script::new(), config, user);
    let mut loaded = |name: &str| {
        h.client.res.set_mods_of_a_save(Some(&[name.to_owned()]));
        h.client.res.loaded_mod_names()
    };
    assert_eq!(loaded("lands"), ["lands"]);
    assert!(loaded("Lands").is_empty());
    // A mod that is a zip file in it is found by its whole name.
    assert_eq!(loaded("seas.zip"), ["seas.zip"]);
    h.client.res.set_mods("seas.zip");
    assert_eq!(h.client.res.loaded_mod_names(), ["seas.zip"]);
}

/// A zip file is read as a folder is, also a map that is a folder in it.
#[test]
fn a_mod_in_a_zipped_package_brings_a_map_with_files_of_its_own() {
    use std::io::Write;
    let user = tempfile::tempdir().unwrap();
    let zip = std::fs::File::create(user.path().join("lands.zip")).unwrap();
    let mut w = zip::ZipWriter::new(zip);
    // A zip file can list its folders too.
    let options = zip::write::SimpleFileOptions::default();
    w.add_directory("multi/isle/text", options).unwrap();
    w.add_directory("multi/isle", options).unwrap();
    for name in ["multi/isle/text/en.txt", "multi/isle/map.txt"] {
        w.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(ISLE.as_bytes()).unwrap();
    }
    w.finish().unwrap();
    let package = soundrts::package::Package::from_path(&user.path().join("lands.zip")).unwrap();
    let (maps, problems) = soundrts::resource::maps_of(&package);
    assert_eq!(problems, []);
    assert_eq!(maps[0].name, "isle");
    assert!(maps[0].resources.is_some());
    let bytes = maps[0].bytes.as_ref().unwrap().to_vec();
    let packed = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut names: Vec<_> = packed.file_names().map(|n| n.unwrap()).collect();
    names.sort();
    assert_eq!(names, ["map.txt", "text/en.txt"]);
    // A player with the same mod in a folder has the same map.
    let isle = user.path().join("lands/multi/isle");
    std::fs::create_dir_all(isle.join("text")).unwrap();
    for name in ["map.txt", "text/en.txt"] {
        std::fs::write(isle.join(name), ISLE).unwrap();
    }
    let folder = soundrts::package::Package::from_path(&user.path().join("lands")).unwrap();
    assert_eq!(
        soundrts::resource::maps_of(&folder).0[0].hash(),
        maps[0].hash()
    );
}

/// Two maps of a mod, one of another mod and one of the game can have the same
/// text, and only one of them has these words.
#[test]
fn a_training_save_is_of_the_map_that_the_mod_brought() {
    use soundrts::saves::{InterfaceState, Slot, load::load_game, wall_now, write_save};
    let user = tempfile::tempdir().unwrap();
    let text = std::fs::read_to_string(soundrts::testkit::game_root().join("res/multi/jl1.txt"));
    let text = text.unwrap();
    for (name, text) in [
        ("lands/multi/jl1.txt", text.as_str()),
        ("lands/multi/jl1/map.txt", &text),
        ("lands/multi/jl1/text/en.txt", "footman = sentry\n"),
        ("seas/multi/jl1/map.txt", &text),
        ("seas/multi/jl1/text/en.txt", "footman = pirate\n"),
    ] {
        let path = user.path().join("mods").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let config = soundrts::config::Config {
        mods: "lands,seas".to_owned(),
        ..Default::default()
    };
    let mut h = Harness::with_player_folder("en", Script::new(), config, user);
    let maps = h.client.res.multiplayer_maps();
    let map = maps
        .iter()
        .find(|m| m.of_mod.as_deref() == Some("lands") && m.file_name == "jl1");
    let map = map.unwrap().clone();
    let seats = soundrts::testkit::training_players(&h.client, &["easy"]);
    let mut session = soundrts::session::Session::training(&h.client, map, seats);
    let game = session.start(&mut h.client).unwrap();
    let record = game.host().record().clone();
    drop(game);
    let dir = h.client.paths.saves();
    let ui = InterfaceState::default();
    let save = write_save(&dir, &session.save, &record, &ui, wall_now(), Slot::New).unwrap();
    h.client.res.set_map(None);
    h.client.res.set_mods("");
    let words = std::rc::Rc::new(std::cell::RefCell::new(None));
    let heard = words.clone();
    h.client.game.hook = Some(std::rc::Rc::new(move |_, cx| {
        *heard.borrow_mut() = cx.res.sounds().text("footman").map(|t| t.to_string());
    }));
    let _ = load_game(&mut h.client, &save);
    assert_eq!(words.borrow().as_deref(), Some("sentry"));
    // Packed, or unpacked, it is still the same one.
    let multi = h.user_dir.path().join("mods/lands/multi");
    std::fs::rename(multi.join("jl1"), multi.join("jl1.zip")).unwrap();
    h.client.res.update_packages();
    let _ = load_game(&mut h.client, &save);
    assert_eq!(words.borrow().as_deref(), Some("sentry"));
    // Without its map, it has the words of no other.
    std::fs::remove_dir_all(h.user_dir.path().join("mods/lands")).unwrap();
    h.client.res.update_packages();
    let _ = load_game(&mut h.client, &save);
    assert_eq!(words.borrow().as_deref(), Some("footman"));
}

/// A player without the mod would hear an objective without its words.
#[test]
fn a_mod_that_brings_maps_counts_when_players_meet_on_a_server() {
    let user = tempfile::tempdir().unwrap();
    for name in ["isles/multi/isle.txt", "words/single/saga/0.txt"] {
        let path = user.path().join("mods").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, ISLE).unwrap();
    }
    let config = soundrts::config::Config::default();
    let mut h = Harness::with_player_folder("en", Script::new(), config, user);
    let without = h.client.res.content_hash();
    h.client.res.set_mods("words");
    assert_eq!(h.client.res.content_hash(), without);
    h.client.res.set_mods("isles");
    let isles = h.client.res.content_hash();
    assert_ne!(isles, without);
    // Nor would one without a mod that it needs.
    let needs = h.user_dir.path().join("mods/isles/mod.txt");
    std::fs::write(needs, "mods words").unwrap();
    h.client.res.update_packages();
    let both = h.client.res.content_hash();
    assert_ne!(both, isles);
    h.client.res.set_mods("isles,words");
    assert_eq!(h.client.res.content_hash(), both);
}
