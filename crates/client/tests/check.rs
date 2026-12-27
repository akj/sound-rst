//! `--check` on packages written here and on those that come with the game.
//! These check the answer that the command prints.

use std::path::Path;

use soundrts::check::check_with;
use soundrts::paths::Paths;
use soundrts::testkit::game_root;

/// The answer to `--check <package>`, with an empty player's folder.
fn check(package: &str) -> String {
    let user = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: game_root(),
        program_data: soundrts::paths::program_data_from_environment(),
        user: user.path().to_path_buf(),
    };
    match check_with(&paths, "", "", package) {
        Ok(checked) => checked.text,
        Err(e) => format!("not checked: {e}"),
    }
}

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

#[test]
fn a_mod_with_a_mistake_in_each_file_is_told_all_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken");
    write(
        &broken,
        &[
            ("mod.txt", "mods missing\n"),
            (
                "rules.txt",
                "; mine\ndef footman\nhp_max fourty\ndef knight\ncost 4\n",
            ),
            ("ai.txt", "def easy\nget 3 footman\ndance\n"),
            (
                "ui/style.txt",
                "def footman\ntitel footman\ntitle no_such\n",
            ),
            ("ui/bindings.txt", "q: no_such\n"),
            ("ui/game_help.txt", "no_such\n"),
            ("text/fr.txt", "hello = salut\noops\nbye =\n"),
        ],
    );
    assert_eq!(
        check(broken.to_str().unwrap()),
        "the mod broken: 10 mistakes.\n\
         broken/mod.txt: it needs the mod missing, which is not installed\n\
         broken/ui/style.txt, line 2: footman.titel: the game has no attribute of this name\n\
         broken/ui/style.txt, line 3: footman.title: no_such names no phrase and no sound\n\
         broken/ui/game_help.txt, line 1: no_such names no phrase and no sound\n\
         broken/ui/bindings.txt, line 1: it is ignored ('no_such' is not a command): q: no_such\n\
         broken/text/fr.txt, line 2: not 'name = words', so the whole file is refused\n\
         broken/text/fr.txt, line 3: no words after '=', so the whole file is refused\n\
         broken/rules.txt, line 3: error in footman.hp_max: fourty is not a number\n\
         broken/rules.txt, line 5: error in knight.cost: it gives 1 amount, and the number of \
         resource types is 2\n\
         broken/ai.txt, line 3: in easy, \"dance\": unknown command: 'dance'\n"
    );
}

/// Only `ai.txt` says which scripts there are, so the rules alone take any.
#[test]
fn a_faction_that_names_a_script_that_is_not_there_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let elves = dir.path().join("elves");
    write(
        &elves,
        &[
            (
                "rules.txt",
                "def elves\nclass faction\npeasant archer\neasy elf_easy\nagressive elf_easy\n",
            ),
            ("ai.txt", "def elf_eazy\nget 3 archer\n"),
        ],
    );
    assert_eq!(
        check(elves.to_str().unwrap()),
        "the mod elves: 2 mistakes.\n\
         elves/rules.txt, line 4: error in elves.easy: ai.txt has no script elf_easy\n\
         elves/rules.txt, line 5: error in elves.agressive: ai.txt has no script agressive\n"
    );
}

const MAP: &str = "square_width 12\nnb_columns 1\nnb_lines 1\n";

/// A computer player's unit is looked up in the rules, each file of the
/// campaign is read, and each mission is built with a player at its start.
#[test]
fn a_campaign_is_checked_with_its_missions() {
    let dir = tempfile::tempdir().unwrap();
    let story = dir.path().join("story");
    let mission = format!(
        "title no_such\n{MAP}player 10 10 a1 peasant\n\
         trigger player1 (has_entered z9) (victory)\n"
    );
    write(
        &story,
        &[
            (
                "campaign.txt",
                "title no_such_name\nmods orc,missing\nmods missing\n",
            ),
            (
                "0.txt",
                "cut_scene_chapter\ntitle Capital\nsequence prologue ; the start\nsequnce \
                 prologue\nsequence prologue\\",
            ),
            ("1.txt", &mission),
            ("2.txt", &format!("{MAP}player 10 10 z9 peasant\n")),
            ("4.txt", MAP),
            ("02.txt", MAP),
            ("3/map.txt", MAP),
            ("ai.txt", "def easy\nget 3 dancer\n"),
        ],
    );
    assert_eq!(
        check(story.to_str().unwrap()),
        "the campaign story: 14 mistakes.\n\
         story: it needs the mod missing, which is not installed\n\
         story: there is no chapter 3, so chapter 4 is not in the campaign\n\
         story/campaign.txt, line 1: no_such_name names no phrase and no sound\n\
         story/campaign.txt, line 2: the game does not use it: the mods line below, line 3, \
         replaces it\n\
         story/0.txt, line 2: Capital is not a name or a count\n\
         story/0.txt, line 3: the game does not use it: the sequence line below, line 5, \
         replaces it\n\
         story/0.txt, line 4: the game does not use it: it does not start with title or \
         sequence\n\
         story/0.txt, line 5: prologue\\ is not a name or a count\n\
         story/02.txt: it is not in the campaign: 2.txt is chapter 2\n\
         story/3: it is not in the campaign: a chapter is a .txt or a .zip file, not a folder\n\
         story/ai.txt, line 2: in easy, \"get 3 dancer\": get: unknown unit: 'dancer'\n\
         map story/1, line 1: no_such names no phrase and no sound\n\
         map story/1: no square z9 (in \"trigger player1 ( has_entered z9 ) ( victory )\")\n\
         map story/2: no square z9\n"
    );
}

/// The files of one map are not those of the next, and what is not checked
/// is said.
#[test]
fn a_map_whose_rules_have_a_mistake_is_said_not_to_be_built() {
    let dir = tempfile::tempdir().unwrap();
    let island = dir.path().join("island");
    write(
        &island,
        &[
            ("map.txt", &format!("{MAP}player 10 10 z9 peasant\n")),
            ("rules.txt", "def footman\nhp_max fourty\n"),
            ("sounds/beep.ogg", "not a recording"),
            ("sounds/Horn.wav", ""),
            ("lang/fr/sounds/beep.ogg", "not a recording"),
        ],
    );
    assert_eq!(
        check(island.to_str().unwrap()),
        "the map island: 4 mistakes.\n\
         island/rules.txt, line 2: error in footman.hp_max: fourty is not a number\n\
         island/sounds/Horn.wav: the game never plays it: a recording ends with .ogg\n\
         island/sounds/beep.ogg: it cannot be played: The format of the data has not been \
         recognized.\n\
         island/lang/fr/sounds/beep.ogg: it cannot be played: The format of the data has not \
         been recognized.\n\
         Correct the rules, then check again. Not built until then: island\n"
    );
}

/// A choice that a game rarely makes is enough to refuse the map in it.
#[test]
fn every_choice_of_a_random_map_is_built() {
    let dir = tempfile::tempdir().unwrap();
    let right = "player 10 10 a1 peasant\n#end_choice\n".repeat(40);
    let map = format!("{MAP}#random_choice\n{right}player 10 10 a1 typo\n#end_random_choice\n");
    write(dir.path(), &[("lucky.txt", &map)]);
    assert_eq!(
        check(dir.path().join("lucky.txt").to_str().unwrap()),
        "the map lucky: 1 mistake.\nmap lucky: unknown: typo (in \"player 10 10 a1 typo\")\n"
    );
}

/// The menus read a map as a game does, so only a line that another one
/// replaces is told.
#[test]
fn a_line_of_a_map_that_a_later_line_replaces_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let start = "player 10 10 a1 peasant\n".repeat(2);
    let map =
        format!("{MAP}nb_players_min 1\nnb_players_min 2\nnb_players_max 2 ; a duel\n{start}");
    write(dir.path(), &[("duel.txt", &map)]);
    assert_eq!(
        check(dir.path().join("duel.txt").to_str().unwrap()),
        "the map duel: 1 mistake.\n\
         map duel, line 4: the nb_players_min line below, line 5, replaces it\n"
    );
}

/// The mods below are read once each, in the order of a game, so a mod that
/// two of them need does not undo the first.
#[test]
fn the_mods_that_the_needed_mods_need_are_read_once() {
    let user = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: game_root(),
        program_data: soundrts::paths::program_data_from_environment(),
        user: user.path().to_path_buf(),
    };
    let rules = std::fs::read_to_string(game_root().join("res/rules.txt")).unwrap();
    write(
        &user.path().join("mods"),
        &[
            ("base/rules.txt", &format!("clear\n{rules}")),
            ("addon/mod.txt", "mods base,gone\n"),
            ("addon/rules.txt", "def wyvern\nis_a dragon\n"),
            ("top/mod.txt", "mods addon,base\n"),
            ("top/rules.txt", "def castle\ncan_train wyvern\n"),
        ],
    );
    assert_eq!(
        check_with(&paths, "", "", "top").unwrap().text,
        "the mod top: 1 mistake.\n\
         addon/mod.txt: it needs the mod gone, which is not installed\n"
    );
    assert_eq!(
        check_with(&paths, "top", "", "top").unwrap_err(),
        "the mods that it is read over include top itself: a mod that it needs, --mods or --soundpacks, names it"
    );
}

#[test]
fn a_package_that_comes_with_the_game_is_found_by_its_name() {
    assert_eq!(check("crazymod"), "the mod crazymod: no mistake found.\n");
    assert_eq!(
        check("jl4"),
        "the map jl4: 2 mistakes.\n\
         jl4/ai.txt, line 15: in aggressive, \"teleportation 1\": unknown command: 'teleportation'\n\
         jl4/ai.txt, line 76: in timers, \"retaliate 0\": unknown command: 'retaliate'\n"
    );
    assert_eq!(
        check("no_such"),
        "not checked: no_such: no file or folder is there, and no mod, campaign or map has this \
         name"
    );
}

/// The menus say the words of a campaign, a mission or a map, but cannot
/// play a recording of theirs.
#[test]
fn a_title_that_the_menus_cannot_say_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let recording = game_root().join("res/sounds/ambience/wood_1.ogg");
    let record = |package: &Path| {
        std::fs::create_dir_all(package.join("sounds/song")).unwrap();
        std::fs::copy(&recording, package.join("sounds/song/saga.ogg")).unwrap();
    };
    let saga = dir.path().join("saga");
    let mission = format!("{MAP}player 10 10 a1 peasant\n");
    write(
        &saga,
        &[
            ("campaign.txt", "title my_saga \\\nsong/saga no_such\\\n"),
            ("text/en.txt", "my_saga = The Saga of Skye\n"),
            ("0.txt", &format!("title song/saga\n{mission}")),
        ],
    );
    record(&saga);
    // The menu of the chapters has the recordings of the campaign.
    assert_eq!(
        check(saga.to_str().unwrap()),
        "the campaign saga: 2 mistakes.\n\
         saga/campaign.txt, line 2: the menu cannot play song/saga: a recording of the package, \
         or of a mod that it needs, is not loaded there, so write the title in words\n\
         saga/campaign.txt, line 2: no_such names no phrase and no sound\n"
    );
    let isle = dir.path().join("isle");
    write(
        &isle,
        &[
            (
                "map.txt",
                &format!(
                    "{mission}title song/saga \\\n2\ntitle my_isle song/saga footman\nobjective song/saga\n"
                ),
            ),
            ("text/en.txt", "my_isle = The Isle of Skye\n"),
        ],
    );
    record(&isle);
    assert_eq!(
        check(isle.to_str().unwrap()),
        "the map isle: 2 mistakes.\n\
         map isle, line 5: the title line below, line 7, replaces it\n\
         map isle, line 7: the menu cannot play song/saga: a recording of the package, or of a \
         mod that it needs, is not loaded there, so write the title in words\n"
    );
}

/// The replaced titles and the words that name nothing count together, and
/// a file that a map from a server cannot change is told.
#[test]
fn the_mistakes_of_a_file_are_told_together_and_a_hundred_of_them() {
    let user = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: game_root(),
        program_data: soundrts::paths::program_data_from_environment(),
        user: user.path().to_path_buf(),
    };
    let titles: String = (0..70).map(|n| format!("title no_such_{n}\n")).collect();
    let map = format!("{titles}{MAP}player 10 10 a1 peasant\n");
    let folder = user.path().join("downloaded/multi/isle");
    write(
        &folder,
        &[
            ("map.txt", &map),
            ("ui/bindings.txt", "a: escape\n"),
            ("text/en.txt", "footman = joe\n"),
        ],
    );
    let checked = check_with(&paths, "", "", "isle").unwrap();
    let lines: Vec<&str> = checked.text.lines().collect();
    assert_eq!(checked.mistakes, 141);
    assert_eq!(
        lines[..3],
        [
            "the map isle: 141 mistakes.",
            "map isle, line 1: the title line below, line 2, replaces it",
            "map isle, line 1: no_such_0 names no phrase and no sound",
        ]
    );
    assert_eq!(
        lines[100..],
        [
            "map isle, line 50: no_such_49 names no phrase and no sound",
            "map isle: 39 more mistakes",
            "isle: it is a map from a server: 0 style attributes and 1 phrases or sounds that the \
             game already has are ignored",
            "isle/ui/bindings.txt: it is ignored: it is of a map from a server",
        ]
    );
}

/// The words of a campaign are read again for each mission with files of its
/// own, and each mission can have the same mistake as another.
#[test]
fn the_files_of_a_campaign_and_of_each_mission_count_once() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let saga = dir.path().join("saga");
    let helps: String = (0..104).map(|n| format!("word_{n}\n")).collect();
    // Each mission has words for the first of the help.
    let mission_words: String = (0..50).map(|n| format!("word_{n} = help\n")).collect();
    let gets = format!("def easy\nget {}typo_a typo_b\n", "footman ".repeat(125));
    write(
        &saga,
        &[
            ("text/fr.txt", &"oops\n".repeat(102)),
            ("ai.txt", &gets),
            ("ui/menu_help.txt", &helps),
        ],
    );
    for mission in ["0.zip", "1.zip"] {
        let mut w = zip::ZipWriter::new(std::fs::File::create(saga.join(mission)).unwrap());
        let map = format!("{MAP}player 10 10 a1 peasant\n");
        for (name, text) in [
            ("map.txt", map.as_str()),
            ("rules.txt", "def footman\nhp_max x\n"),
            ("text/en.txt", mission_words.as_str()),
        ] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(text.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }
    let answer = check(saga.to_str().unwrap());
    let lines: Vec<&str> = answer.lines().collect();
    assert_eq!(lines[0], "the campaign saga: 210 mistakes.");
    assert_eq!(lines[101], "saga/ui/menu_help.txt: 4 more mistakes");
    assert_eq!(lines[202], "saga/text/fr.txt: 2 more mistakes");
    let quoted = format!("get {}", "footman ".repeat(24));
    assert_eq!(
        lines[203..],
        [
            format!(
                "saga/ai.txt, line 2: in easy, \"{quoted}foot...\": get: unknown unit: 'typo_a'"
            ),
            format!(
                "saga/ai.txt, line 2: in easy, \"{quoted}foot...\": get: unknown unit: 'typo_b'"
            ),
            "saga/0/rules.txt, line 2: error in footman.hp_max: x is not a number".to_owned(),
            "saga/1/rules.txt, line 2: error in footman.hp_max: x is not a number".to_owned(),
            "Correct the rules, then check again. Not built until then: saga/0, saga/1".to_owned(),
        ]
    );
}

/// The campaigns and the maps that a mod brings are checked over it, though
/// it is not installed.
#[test]
fn a_mod_is_checked_with_its_campaigns_and_maps() {
    let dir = tempfile::tempdir().unwrap();
    let lands = dir.path().join("lands");
    let start = |unit: &str| format!("title my_word\n{MAP}player 10 10 a1 {unit}\n");
    write(
        &lands,
        &[
            ("rules.txt", "def dragoon\nis_a knight\n"),
            ("text/en.txt", "my_word = the lands\n"),
            ("single/saga/campaign.txt", "title my_word no_such\n"),
            ("single/saga/0.txt", &start("dragoon")),
            ("single/saga/1.txt", &start("dragon_rider")),
            ("multi/isle.txt", &start("dragoon goblin")),
            ("multi/bad.zip", "not a zip file"),
            ("single/tale.zip", "a campaign in a zip file"),
            ("single/empty/notes.txt", "later"),
            // A system can leave such files.
            ("single/.DS_Store", "hidden"),
            ("multi/.DS_Store", "hidden"),
            ("single/.git/HEAD", "hidden"),
        ],
    );
    assert_eq!(
        check(lands.to_str().unwrap()),
        "the mod lands: 6 mistakes.\n\
         lands/single/tale.zip: the game does not read it: a campaign is a folder\n\
         lands/single/empty: it has no chapter to play\n\
         lands/single/saga/campaign.txt, line 1: no_such names no phrase and no sound\n\
         map lands/single/saga/1: unknown: dragon_rider (in \"player 10 10 a1 dragon_rider\")\n\
         lands/multi/bad.zip: couldn't load the map: invalid Zip archive: Could not find EOCD\n\
         map lands/multi/isle.txt: unknown: goblin (in \"player 10 10 a1 dragoon goblin\")\n"
    );
}

/// The game cannot switch on such a mod, so nothing of it would be read.
#[test]
fn a_mod_with_a_comma_in_its_name_is_not_called_right() {
    let dir = tempfile::tempdir().unwrap();
    let lands = dir.path().join("my,lands");
    write(
        &lands,
        &[
            ("rules.txt", "def footman\nhp_max x\n"),
            ("mod.txt", "mods bad\n"),
        ],
    );
    assert_eq!(
        check(lands.to_str().unwrap()),
        "not checked: \"my,lands\" cannot be the name of a mod: it has a comma, or a \
         blank at an end"
    );
}

/// A campaign of a mod whose other mod is broken is not called right, and a
/// mod can hold nothing but maps.
#[test]
fn a_campaign_of_a_mod_is_checked_with_the_mods_it_names() {
    let user = tempfile::tempdir().unwrap();
    let mods = user.path().join("mods");
    let start = format!("{MAP}player 10 10 a1 dragoon\n");
    write(
        &mods,
        &[
            ("lands/rules.txt", "def dragoon\nis_a knight\n"),
            ("lands/ui/menu_help.txt", "of_others\n"),
            ("others/text/en.txt", "of_others = the others\n"),
            ("lands/single/saga/mods.txt", "orc"),
            ("lands/single/saga/0.txt", &start),
            ("lands/single/tale/mods.txt", "broken,gone"),
            ("lands/single/tale/0.txt", &start),
            ("lands/single/tale/2.txt", &start),
            ("broken/rules.txt", "def footman\nhp_max fourty\n"),
            (
                "isles/multi/isle.txt",
                &format!("{MAP}player 10 10 a1 peasant\n"),
            ),
        ],
    );
    let paths = Paths {
        root: game_root(),
        program_data: soundrts::paths::program_data_from_environment(),
        user: user.path().to_path_buf(),
    };
    let check = |mods: &str, package: &Path| {
        let checked = check_with(&paths, mods, "", package.to_str().unwrap());
        checked.map(|c| c.text)
    };
    // The help of the mod is right over `others`, but not in its campaign.
    // Also if a soundpack hides it.
    write(&mods, &[("sounds/ui/menu_help.txt", "footman\n")]);
    let lands = mods.join("lands");
    let hidden = check_with(&paths, "others", "sounds", lands.to_str().unwrap()).unwrap();
    assert!(hidden.text.contains("of_others names"), "{}", hidden.text);
    let told = check("others", &mods.join("lands")).unwrap();
    let lines: Vec<&str> = told.lines().collect();
    assert_eq!(
        lines[..4],
        [
            "the mod lands: 4 mistakes.",
            "lands/ui/menu_help.txt, line 1: of_others names no phrase and no sound",
            "lands/single/tale: it needs the mod gone, which is not installed",
            "lands/single/tale: there is no chapter 1, so chapter 2 is not in the campaign",
        ]
    );
    assert_eq!(
        lines[4],
        "lands/single/tale: it is not checked: the mods that it is read over have a mistake: \
         the rules are refused: broken/rules.txt, line 2: error in footman.hp_max: fourty is \
         not a number"
    );
    assert_eq!(
        check("lands", &mods.join("lands/single/saga")).unwrap(),
        "the campaign saga: no mistake found.\n"
    );
    // Not if the campaign has the words.
    write(
        &mods,
        &[("lands/single/saga/text/en.txt", "of_others = the saga\n")],
    );
    let told = check("others", &mods.join("lands")).unwrap();
    assert!(!told.contains("of_others"), "{told}");
    std::fs::write(
        mods.join("lands/single/tale/campaign.txt"),
        "title footman\n",
    )
    .unwrap();
    for chapter in ["0.txt", "2.txt"] {
        std::fs::remove_file(mods.join("lands/single/tale").join(chapter)).unwrap();
    }
    std::fs::remove_file(mods.join("lands/single/tale/mods.txt")).unwrap();
    assert_eq!(
        check("lands", &mods.join("lands/single/tale")).unwrap(),
        "the campaign tale: 1 mistake.\nlands/single/tale: it has no chapter to play\n"
    );
    assert_eq!(
        check("", &mods.join("isles")).unwrap(),
        "the mod isles: no mistake found.\n"
    );
}

/// The help of a soundpack below it does not hide its own.
#[test]
fn a_soundpack_is_checked_over_other_soundpacks() {
    let user = tempfile::tempdir().unwrap();
    let mods = user.path().join("mods");
    write(
        &mods,
        &[
            ("bells/ui/menu_help.txt", "footman\n"),
            ("drums/ui/menu_help.txt", "no_such\n"),
        ],
    );
    let paths = Paths {
        root: game_root(),
        program_data: soundrts::paths::program_data_from_environment(),
        user: user.path().to_path_buf(),
    };
    let checked = check_with(&paths, "", "bells", "drums").unwrap();
    assert_eq!(
        checked.text,
        "the soundpack drums: 1 mistake.\n\
         drums/ui/menu_help.txt, line 1: no_such names no phrase and no sound\n"
    );
    assert!(check_with(&paths, "", "drums", "drums").is_err());
    // A mod is read below them, and its help is checked all the same, in each
    // language: only English has the sound `tip`.
    write(
        &mods,
        &[
            ("lands/rules.txt", "def footman\nhp_max 1\n"),
            ("lands/ui/menu_help.txt", "no_such\ntip\n"),
            ("lands/text/fr.txt", "french = le nord\n"),
            ("lands/lang/en/sounds/tip.ogg", ""),
        ],
    );
    assert_eq!(
        check_with(&paths, "", "bells", "lands").unwrap().text,
        "the mod lands: 3 mistakes.\n\
         lands/ui/menu_help.txt, line 1: no_such names no phrase and no sound\n\
         lands/ui/menu_help.txt, line 2: tip names no phrase and no sound\n\
         lands/lang/en/sounds/tip.ogg: it cannot be played: The format of the data has not been \
         recognized.\n"
    );
}
