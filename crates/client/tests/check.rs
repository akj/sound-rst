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
         broken/ui/style.txt line 2: footman.titel: the game has no attribute of this name\n\
         broken/ui/style.txt line 3: footman.title: no_such names no phrase and no sound\n\
         broken/ui/bindings.txt line 1 is ignored ('no_such' is not a command): q: no_such\n\
         broken/text/fr.txt is refused: line 2: not 'name = words'\n\
         broken/text/fr.txt is refused: line 3: no words after '='\n\
         broken/ui/game_help.txt line 1: no_such names no phrase and no sound\n\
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
         elves/rules.txt, line 5: error in elves.agressive: ai.txt has no script agressive\n\
         elves/rules.txt, line 4: error in elves.easy: ai.txt has no script elf_easy\n"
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
            ("campaign.txt", "title no_such_name\nmods missing\n"),
            (
                "0.txt",
                "cut_scene_chapter\ntitle Capital\nsequence prologue\n",
            ),
            ("1.txt", &mission),
            ("2.txt", &format!("{MAP}player 10 10 z9 peasant\n")),
            ("4.txt", MAP),
            ("ai.txt", "def easy\nget 3 dancer\n"),
        ],
    );
    assert_eq!(
        check(story.to_str().unwrap()),
        "the campaign story: 8 mistakes.\n\
         story: it needs the mod missing, which is not installed\n\
         story/ai.txt, line 2: in easy, \"get 3 dancer\": get: unknown unit: 'dancer'\n\
         story/campaign.txt, line 1: no_such_name names no phrase and no sound\n\
         story/0.txt, line 2: Capital is not a name or a count\n\
         map story/1, line 1: no_such names no phrase and no sound\n\
         map story/1: no square z9 (in \"trigger player1 ( has_entered z9 ) ( victory )\")\n\
         map story/2: no square z9\n\
         story: there is no chapter 3, so chapter 4 is not in the campaign\n"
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
        ],
    );
    assert_eq!(
        check(island.to_str().unwrap()),
        "the map island: 2 mistakes.\n\
         island/rules.txt, line 2: error in footman.hp_max: fourty is not a number\n\
         couldn't load sounds/beep.ogg from island: The format of the data has not been \
         recognized.\n\
         Correct the rules, then check again: these maps were not built: island\n"
    );
}

/// One way in twenty is enough to refuse it in a game.
#[test]
fn every_choice_of_a_random_map_is_built() {
    let dir = tempfile::tempdir().unwrap();
    let map = format!(
        "{MAP}#random_choice\nplayer 10 10 a1 typo\n#end_choice\nplayer 10 10 a1 peasant\n\
         #end_random_choice\n"
    );
    write(dir.path(), &[("lucky.txt", &map)]);
    assert_eq!(
        check(dir.path().join("lucky.txt").to_str().unwrap()),
        "the map lucky: 1 mistake.\nmap lucky: unknown: typo (in \"player 10 10 a1 typo\")\n"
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
