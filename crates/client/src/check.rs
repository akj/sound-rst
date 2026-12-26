//! `--check`: every mistake in a mod, a campaign or a map, without starting
//! a game. The package is read over the game as a game reads it, so what is
//! listed here is what the game refuses or leaves out. The answer never says
//! that a package has no mistake when a part of it was not read.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::collections::HashSet;
use std::path::Path;

use soundrts_world::{AiScripts, Controller, Rules, World, multiplayer_default_triggers};

use crate::bindings::{Bindings, game_bindings_text};
use crate::campaign::{Campaign, Chapter};
use crate::client::{open_resources, read_help_table};
use crate::game::command::GameCommand;
use crate::game::order::orders_list;
use crate::layers::{InterfaceFile, language_folder};
use crate::log::Log;
use crate::mapfile::Map;
use crate::options::Options;
use crate::package::Package;
use crate::paths::Paths;
use crate::probe::read_config;
use crate::resource::Resources;
use crate::sound_cache::{SOUNDS_FOLDER, language_lines, recordings};

/// How many ways a map with a `#random_choice` is built.
const RANDOM_BUILDS: i64 = 20;

/// What the player asked to check.
enum Target {
    Mod(Package),
    Campaign(Campaign),
    Map(Map),
}

/// The mistakes found in a package, and the answer that lists them.
#[derive(Debug, PartialEq, Eq)]
pub struct Checked {
    pub mistakes: usize,
    pub text: String,
}

/// Checks `package`: a folder, a zip file or a map file, or the name of an
/// installed mod, campaign or map. The mods and the soundpacks of the
/// command line are read under it, for a package made for them. The error
/// says why the package cannot be checked.
pub fn check(options: &Options, package: &str) -> Result<Checked, String> {
    let paths = Paths::from_environment(options.root.as_deref()).map_err(|e| e.to_string())?;
    let mods = options.mods.as_deref().unwrap_or_default();
    let soundpacks = options.soundpacks.as_deref().unwrap_or_default();
    check_with(&paths, mods, soundpacks, package)
}

/// [`check`] with the folders of `paths`.
pub fn check_with(
    paths: &Paths,
    mods: &str,
    soundpacks: &str,
    package: &str,
) -> Result<Checked, String> {
    let log = Log::silent();
    let params = read_config(paths, &log).parameters.clone();
    log.keep_mistakes();
    let language = Some("en".to_owned());
    let mut res = open_resources(paths, params, mods, soundpacks, language, &log);
    // Other players do not have the words of the one who checks.
    res.leave_out_the_player();
    let missing = names(mods).chain(names(soundpacks));
    if let Some(name) = missing
        .into_iter()
        .find(|m| res.packages.find_mod(m).is_none())
    {
        return Err(format!("no mod and no soundpack is called {name}"));
    }
    let target = find(&mut res, package)?;
    let mut mistakes = Vec::new();
    let what = match &target {
        Target::Mod(p) => {
            let required = p.required_mods.iter().filter(|m| **m != p.name);
            let required: Vec<&str> = required.map(String::as_str).collect();
            let below = format!("{},{}", res.mods, required.join(","));
            mistakes.extend(mods_that_lack(
                &res,
                &required,
                &format!("{}/mod.txt", p.name),
            ));
            let text = p.read_text("mod.txt").unwrap_or_default();
            if !text.trim().is_empty() && !text.starts_with("mods ") {
                mistakes.push(format!(
                    "{}/mod.txt line 1: it is not 'mods' and the names of the mods that it needs",
                    p.name
                ));
            }
            res.set_mods(&below);
            let kind = if p.is_a_soundpack() {
                "soundpack"
            } else {
                "mod"
            };
            format!("the {kind} {}", p.name)
        }
        Target::Campaign(c) => {
            if let Some(needed) = &c.mods {
                let needed: Vec<&str> = names(needed).collect();
                mistakes.extend(mods_that_lack(&res, &needed, &c.name));
                res.set_mods(&needed.join(","));
            }
            format!("the campaign {}", c.name)
        }
        Target::Map(m) => format!("the map {}", m.name),
    };
    if let Err(e) = Rules::load(&[res.rules_text()]) {
        return Err(format!("the mods that it is read over have a mistake: {e}"));
    }

    // What is wrong without the package is not its mistake.
    let mut seen: HashSet<String> = mistakes_of_layers(&mut res, &log).into_iter().collect();
    // Which maps wait for rules without a mistake.
    let mut not_built = Vec::new();
    match &target {
        Target::Mod(p) => {
            res.set_top(Some(p.clone()));
            mistakes.extend(mistakes_of_layers(&mut res, &log));
            mistakes.extend(unread_recordings(&mut res, p, &log));
        }
        Target::Campaign(c) => {
            res.set_campaign(Some(c));
            mistakes.extend(mistakes_of_layers(&mut res, &log));
            mistakes.extend(unread_recordings(&mut res, &c.resources, &log));
            let mut words = |file: &str| {
                let text = c.resources.read_text(file).unwrap_or_default();
                let words = res.words_that_name_nothing(&text).into_iter();
                mistakes.extend(words.map(|w| format!("{}/{file}, {w}", c.name)));
            };
            words("campaign.txt");
            for chapter in &c.chapters {
                if let Chapter::CutScene { number, .. } = chapter {
                    words(&format!("{number}.txt"));
                }
            }
            for chapter in &c.chapters {
                if let Chapter::Mission { map, .. } = chapter {
                    mistakes.extend(mistakes_of_map(&mut res, &log, map, &mut not_built));
                }
            }
            mistakes.extend(c.lost.clone());
        }
        Target::Map(m) => mistakes.extend(mistakes_of_map(&mut res, &log, m, &mut not_built)),
    }

    mistakes.retain(|m| seen.insert(m.clone()));
    let mut text = match mistakes.len() {
        0 => format!("{what}: no mistake found.\n"),
        1 => format!("{what}: 1 mistake.\n"),
        n => format!("{what}: {n} mistakes.\n"),
    };
    for m in &mistakes {
        text.push_str(m);
        text.push('\n');
    }
    if !not_built.is_empty() {
        let maps = not_built.join(", ");
        text.push_str(&format!(
            "Correct the rules, then check again: these maps were not built: {maps}\n"
        ));
    }
    Ok(Checked {
        mistakes: mistakes.len(),
        text,
    })
}

/// The names of a list of mods, separated by commas.
fn names(mods: &str) -> impl Iterator<Item = &str> {
    mods.split(',').map(str::trim).filter(|m| !m.is_empty())
}

/// Each of the `needed` mods that is not installed, as a mistake of `file`.
fn mods_that_lack(res: &Resources, needed: &[&str], file: &str) -> Vec<String> {
    let missing = needed.iter().filter(|m| res.packages.find_mod(m).is_none());
    missing
        .map(|m| format!("{file}: it needs the mod {m}, which is not installed"))
        .collect()
}

/// The package at the path `package`, else the installed one of that name.
fn find(res: &mut Resources, package: &str) -> Result<Target, String> {
    let path = Path::new(package);
    if path.exists() {
        return open(path).map_err(|e| format!("{package}: {e}"));
    }
    if let Some(p) = res.packages.find_mod(package) {
        return Ok(Target::Mod(p));
    }
    if let Some(c) = res.campaigns().into_iter().find(|c| c.name == package) {
        return Ok(Target::Campaign(c));
    }
    let maps = res.multiplayer_maps();
    if let Some(m) = maps.iter().find(|m| m.name == package) {
        return Ok(Target::Map(Map::clone(m)));
    }
    Err(format!(
        "{package}: no file or folder is there, and no mod, campaign or map has this name"
    ))
}

/// The package at `path`, of the kind that its files show.
fn open(path: &Path) -> Result<Target, String> {
    let error = |e: std::io::Error| e.to_string();
    // `.` and `mods/..` have the name of the folder they lead to.
    let path = &path.canonicalize().map_err(error)?;
    let extension = path.extension().and_then(|e| e.to_str());
    if path.is_file() && extension == Some("txt") {
        return Map::from_path(path).map(Target::Map).map_err(error);
    }
    if path.is_file() && extension != Some("zip") {
        return Err("a package is a folder, a .zip file or the .txt file of a map".to_owned());
    }
    let name = if path.is_dir() {
        path.file_name()
    } else {
        path.file_stem()
    };
    let name = name.map(|n| n.to_string_lossy().into_owned());
    let name = name.unwrap_or_default();
    let p = Package::from_path(path).map_err(error)?;
    if p.isfile("ui/tts.txt") {
        return Err(
            "it holds files of the original game. Import it first: soundrts --import <from> <to>"
                .to_owned(),
        );
    }
    if p.isfile("map.txt") {
        return Map::from_path(path).map(Target::Map).map_err(error);
    }
    let is_chapter = |f: &String| {
        let stem = f.strip_suffix(".txt").or_else(|| f.strip_suffix(".zip"));
        stem.is_some_and(|stem| stem.parse::<u32>().is_ok())
    };
    if p.isfile("campaign.txt") || p.filenames().iter().any(is_chapter) {
        return Ok(Target::Campaign(Campaign::new(p, &name)));
    }
    let files = ["rules.txt", "ai.txt", "mod.txt"];
    let folders = ["ui", "text", "sounds", "lang"];
    if files.iter().any(|f| p.isfile(f)) || folders.iter().any(|f| p.isdir(f)) {
        return Ok(Target::Mod(p.into_mod(&name)));
    }
    Err("it holds no file that the game reads".to_owned())
}

/// Every mistake in the files of the layers: the phrases, the style and the
/// keys in every language, the help, the rules and the computer players.
fn mistakes_of_layers(res: &mut Resources, log: &Log) -> Vec<String> {
    let mut mistakes = log.take_kept();
    for language in res.available_languages() {
        // The game stops at the first of a language file.
        for file in res.files_of_language(&language) {
            let wrong = language_lines(&file.text).filter_map(Result::err);
            mistakes.extend(wrong.map(|e| format!("{} is refused: {e}", file.path)));
        }
        res.set_language(&language);
        let no_file = Path::new("");
        let files = game_bindings_text(res, no_file);
        Bindings::new().load(&files, &GameCommand::parse, log);
        orders_list(res.style(), log);
        mistakes.extend(log.take_kept());
    }
    res.set_language("en");
    for help in [InterfaceFile::MENU_HELP, InterfaceFile::GAME_HELP] {
        read_help_table(res, help, log);
    }
    mistakes.extend(log.take_kept());
    let ai = AiScripts::load(&[res.ai_text()]);
    match Rules::check(&[res.rules_text()]) {
        Ok(rules) => mistakes.extend(ai.check(&rules)),
        // Which units a script can name is not known.
        Err(wrong) => {
            mistakes.extend(wrong);
            mistakes.extend(ai.warnings);
        }
    }
    mistakes
}

/// Each recording of `package`, which is a layer, that cannot be played.
fn unread_recordings(res: &mut Resources, package: &Package, log: &Log) -> Vec<String> {
    for language in res.available_languages() {
        let own = format!("{}/{SOUNDS_FOLDER}", language_folder(&language));
        let mut folders = vec![own];
        if language == "en" {
            folders.push(SOUNDS_FOLDER.to_owned());
        }
        let found = folders.iter().flat_map(|f| recordings(package, f));
        let found: Vec<(String, String)> = found.collect();
        if found.is_empty() {
            continue;
        }
        res.set_language(&language);
        let sounds = res.sounds();
        log.take_kept();
        for (name, _) in found.iter().filter(|(n, _)| sounds.text(n).is_none()) {
            sounds.get_sound(name);
        }
    }
    res.set_language("en");
    let failed = log.take_kept().into_iter();
    failed.filter(|m| m.starts_with("couldn't load")).collect()
}

/// Every mistake in a map and in the files it has of its own. It is built
/// from them as a game builds it, with a player at every start. If its rules
/// have a mistake, it goes to `not_built`.
fn mistakes_of_map(
    res: &mut Resources,
    log: &Log,
    map: &Map,
    not_built: &mut Vec<String>,
) -> Vec<String> {
    let name = &map.name;
    res.set_map(Some(map));
    let words = res.words_that_name_nothing(&map.definition).into_iter();
    let mut mistakes: Vec<String> = words.map(|w| format!("map {name}, {w}")).collect();
    if let Some(package) = &map.resources {
        // A game calls every map `map`, so that players of a game have the
        // same rules.
        let of_the_map = |m: String| match m.strip_prefix("map/") {
            Some(rest) => format!("{name}/{rest}"),
            None => m,
        };
        mistakes.extend(mistakes_of_layers(res, log).into_iter().map(of_the_map));
        mistakes.extend(unread_recordings(res, package, log));
    }
    match Rules::load(&[res.rules_text()]) {
        Ok(rules) => {
            let ai = AiScripts::load(&[res.ai_text()]);
            let builds = match map.definition.contains("#random_choice") {
                true => RANDOM_BUILDS,
                false => 1,
            };
            for seed in 0..builds {
                let wrong = build(&rules, &ai, &map.definition, seed).into_iter();
                mistakes.extend(wrong.map(|w| format!("map {name}: {w}")));
            }
        }
        Err(_) => not_built.push(name.clone()),
    }
    res.set_map(None);
    log.take_kept();
    mistakes
}

/// What keeps a map from being built and its players from being placed, and
/// what is left out of it.
fn build(rules: &Rules, ai: &AiScripts, map: &str, seed: i64) -> Vec<String> {
    let triggers = multiplayer_default_triggers();
    let mut world = World::new(rules.clone(), ai.clone(), triggers, seed);
    let built = world.load_and_build_map(map).and_then(|()| {
        let starts = world.map.players_starts.iter();
        let players: Vec<Controller> = starts.map(|_| Controller::human("player", false)).collect();
        world.populate_map(&players, false, false)
    });
    let refused = built.err().map(|e| match e.0.as_str() {
        "no square " => "a start has no square before its units".to_owned(),
        _ => e.0,
    });
    let mut wrong: Vec<String> = refused.into_iter().collect();
    wrong.extend(world.drain_warnings());
    wrong
}
