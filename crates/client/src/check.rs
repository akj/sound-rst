//! `--check`: every mistake in a mod, a campaign or a map, without starting
//! a game. The package is read over the game as a game reads it, so what is
//! listed here is what the game refuses or leaves out.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::collections::HashSet;
use std::path::Path;

use soundrts_world::msg::MsgPart;
use soundrts_world::{AiScripts, Rules, World, multiplayer_default_triggers};

use crate::bindings::{Bindings, game_bindings_text};
use crate::campaign::{Campaign, Chapter};
use crate::client::{open_resources, read_help_table};
use crate::game::command::GameCommand;
use crate::layers::InterfaceFile;
use crate::log::Log;
use crate::mapfile::Map;
use crate::options::Options;
use crate::package::Package;
use crate::paths::Paths;
use crate::probe::read_config;
use crate::resource::Resources;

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
/// installed mod, campaign or map. The mods of the command line are read
/// under it, for a package made for a mod. The error says why there is
/// nothing to check.
pub fn check(options: &Options, package: &str) -> Result<Checked, String> {
    let paths = Paths::from_environment(options.root.as_deref()).map_err(|e| e.to_string())?;
    check_with(&paths, options.mods.as_deref().unwrap_or_default(), package)
}

/// [`check`] with the folders of `paths`.
pub fn check_with(paths: &Paths, mods: &str, package: &str) -> Result<Checked, String> {
    let log = Log::silent();
    let params = read_config(paths, &log).parameters.clone();
    log.keep_mistakes();
    let mut res = open_resources(paths, params, mods, "", Some("en".to_owned()), &log);
    let target = find(&mut res, package)?;
    let mut mistakes = Vec::new();
    let what = match &target {
        Target::Mod(p) => {
            let mut below: Vec<String> = vec![res.mods.clone()];
            for required in &p.required_mods {
                match res.packages.find_mod(required) {
                    Some(_) => below.push(required.clone()),
                    None => mistakes.push(format!(
                        "{}/mod.txt: the mod {required:?} is not installed",
                        p.name
                    )),
                }
            }
            res.set_mods(&below.join(","));
            format!("the mod {}", p.name)
        }
        Target::Campaign(c) => {
            if let Some(needed) = &c.mods {
                res.set_mods(needed);
            }
            format!("the campaign {}", c.name)
        }
        Target::Map(m) => format!("the map {}", m.name),
    };

    // What is wrong without the package is not its mistake.
    let known: HashSet<String> = all_mistakes(&mut res, paths, &log).into_iter().collect();
    match target {
        // A mod is read as a campaign is, over the game and other mods.
        Target::Mod(p) => {
            let name = p.name.clone();
            res.set_campaign(Some(&Campaign::new(p, &name)));
            mistakes.extend(all_mistakes(&mut res, paths, &log));
        }
        Target::Campaign(c) => {
            res.set_campaign(Some(&c));
            mistakes.extend(all_mistakes(&mut res, paths, &log));
            for chapter in &c.chapters {
                match chapter {
                    Chapter::CutScene {
                        number,
                        title,
                        sequence,
                    } => {
                        let sounds = res.sounds();
                        for part in title.iter().chain(sequence) {
                            if let MsgPart::Name(n) = part
                                && !sounds.has(n)
                            {
                                mistakes.push(format!(
                                    "{}/{number}.txt: {n} names no phrase and no sound",
                                    c.name
                                ));
                            }
                        }
                    }
                    Chapter::Mission { map, .. } => {
                        mistakes.extend(mistakes_of_map(&mut res, paths, &log, map));
                    }
                }
            }
        }
        Target::Map(m) => mistakes.extend(mistakes_of_map(&mut res, paths, &log, &m)),
    }

    let mut seen = known;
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
    Ok(Checked {
        mistakes: mistakes.len(),
        text,
    })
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
    let extension = path.extension().and_then(|e| e.to_str());
    if path.is_file() && extension == Some("txt") {
        return Map::from_path(path).map(Target::Map).map_err(error);
    }
    if path.is_file() && extension != Some("zip") {
        return Err("a package is a folder, a .zip file or the .txt file of a map".to_owned());
    }
    // `.` and `mods/..` have the name of the folder they lead to.
    let full = path.canonicalize().map_err(error)?;
    let name = full.file_stem().map(|n| n.to_string_lossy().into_owned());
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
    if p.isfile("0.txt") || p.isfile("0.zip") {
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
fn all_mistakes(res: &mut Resources, paths: &Paths, log: &Log) -> Vec<String> {
    let mut mistakes = log.take_mistakes();
    for language in res.available_languages() {
        res.set_language(&language);
        let files = game_bindings_text(res, &paths.custom_bindings());
        Bindings::new().load(&files, &GameCommand::parse, log);
        mistakes.extend(log.take_mistakes());
    }
    res.set_language("en");
    for help in [InterfaceFile::MENU_HELP, InterfaceFile::GAME_HELP] {
        read_help_table(res, help, log);
    }
    mistakes.extend(log.take_mistakes());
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

/// Every mistake in a map and in the files it has of its own. The game is
/// built from it as a game builds it, if its rules have no mistake.
fn mistakes_of_map(res: &mut Resources, paths: &Paths, log: &Log, map: &Map) -> Vec<String> {
    log.take_mistakes();
    res.set_map(Some(map));
    let mut mistakes = all_mistakes(res, paths, log);
    if let Ok(rules) = Rules::load(&[res.rules_text()]) {
        let ai = AiScripts::load(&[res.ai_text()]);
        let mut world = World::new(rules, ai, multiplayer_default_triggers(), 0);
        if let Err(e) = world.load_and_build_map(&map.definition) {
            mistakes.push(format!("map {}: {e}", map.name));
        }
        let warnings = world.drain_warnings();
        mistakes.extend(warnings.iter().map(|w| format!("map {}: {w}", map.name)));
    }
    res.set_map(None);
    mistakes
}
