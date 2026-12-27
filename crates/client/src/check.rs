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

use soundrts_world::defs::MAX_TEXT_BYTES;
use soundrts_world::map::random_ways;
use soundrts_world::msg::is_name;
use soundrts_world::{AiScripts, Controller, Rules, World, multiplayer_default_triggers};

use crate::audio::SoundBuffer;
use crate::bindings::{Bindings, game_bindings_text};
use crate::campaign::{Campaign, Chapter, chapter_of, lines_passed_over};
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
use crate::sound_cache::{Kept, MAX_LANGUAGE_FILE_BYTES, SOUNDS_FOLDER, language_lines};

/// The most ways in which a map with a `#random_choice` is built.
const MOST_WAYS: usize = 500;

/// The ends of the files that a modder takes for a recording. The game plays
/// only the first.
const AUDIO_FILES: [&str; 8] = ["ogg", "wav", "mp3", "flac", "opus", "m4a", "aac", "wma"];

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
    if names(package).next().is_none() {
        return Err("give the path or the name of a package".to_owned());
    }
    let target = find(&mut res, package)?;
    let mut mistakes = Vec::new();
    // The words of the title, as the menu of campaigns has them.
    let mut in_the_menus = Vec::new();
    let what = match &target {
        Target::Mod(p) => {
            let mut below = Below::default();
            for name in names(mods) {
                below.add(&res, name, "");
            }
            below.missing.clear();
            let of_the_player = below.mods.len();
            below.add_required(&res, p);
            if below.mods.contains(&p.name) {
                let name = &p.name;
                return Err(format!(
                    "the mods that it is read over include {name} itself: a mod that it needs, \
                     or --mods, names it"
                ));
            }
            mistakes.append(&mut below.missing);
            let text = p.read_text("mod.txt").unwrap_or_default();
            let name = &p.name;
            if !text.trim().is_empty() && !text.starts_with("mods ") {
                mistakes.push(format!(
                    "{name}/mod.txt line 1: it is not 'mods' and the names of the mods that it needs"
                ));
            }
            let more = (1_usize..).zip(text.lines()).skip(1);
            for (number, _) in more.filter(|(_, line)| !line.trim().is_empty()) {
                mistakes.push(format!(
                    "{name}/mod.txt line {number}: the game reads only the first line"
                ));
            }
            let required = below.mods.get(of_the_player..).unwrap_or_default();
            res.set_mods(&format!("{},{}", res.mods, required.join(",")));
            let kind = if p.is_a_soundpack() {
                "soundpack"
            } else {
                "mod"
            };
            format!("the {kind} {}", p.name)
        }
        Target::Campaign(c) => {
            let text = c.resources.read_text("campaign.txt").unwrap_or_default();
            in_the_menus = title_words(&res, &text);
            if let Some(needed) = &c.mods {
                let mut below = Below::default();
                for name in names(needed) {
                    below.add(&res, name, &c.name);
                }
                mistakes.append(&mut below.missing);
                res.set_mods(needed);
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
            mistakes.extend(mistakes_of_recordings(&res, p));
        }
        Target::Campaign(c) => {
            res.set_campaign(Some(c));
            let file = format!("{}/campaign.txt", c.name);
            mistakes.extend(recordings_in_the_title(&res, &file, &in_the_menus));
            mistakes.extend(mistakes_of_layers(&mut res, &log));
            mistakes.extend(mistakes_of_recordings(&res, &c.resources));
            let text = c.resources.read_text("campaign.txt").unwrap_or_default();
            let file = format!("{}/campaign.txt", c.name);
            mistakes.extend(mistakes_of_story(&res, &file, &text, &["title", "mods"], 0));
            for chapter in &c.chapters {
                if let Chapter::CutScene { number, .. } = chapter {
                    let file = format!("{number}.txt");
                    let text = c.resources.read_text(&file).unwrap_or_default();
                    let file = format!("{}/{file}", c.name);
                    mistakes.extend(mistakes_of_story(
                        &res,
                        &file,
                        &text,
                        &["title", "sequence"],
                        1,
                    ));
                }
            }
            for chapter in &c.chapters {
                if let Chapter::Mission { map, .. } = chapter {
                    mistakes.extend(mistakes_of_map(&mut res, &log, map, true, &mut not_built));
                }
            }
            mistakes.extend(c.lost.clone());
        }
        Target::Map(m) => {
            mistakes.extend(mistakes_of_map(&mut res, &log, m, false, &mut not_built))
        }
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
            "Correct the rules, then check again. Not built until then: {maps}\n"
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

/// The mods that a package is read over, each after those that it needs, as
/// a game reads them.
#[derive(Default)]
struct Below {
    mods: Vec<String>,
    /// Those whose own needs are being followed.
    seen: HashSet<String>,
    /// The mistake for each mod that is not installed.
    missing: Vec<String>,
}

impl Below {
    /// Adds the mod `name`, which `file` names.
    fn add(&mut self, res: &Resources, name: &str, file: &str) {
        if !self.seen.insert(name.to_owned()) {
            return;
        }
        let Some(package) = res.packages.find_mod(name) else {
            let what = format!("{file}: it needs the mod {name}, which is not installed");
            return self.missing.push(what);
        };
        self.add_required(res, &package);
        self.mods.push(name.to_owned());
    }

    /// Adds the mods that `package` needs. One that names itself needs
    /// nothing by that.
    fn add_required(&mut self, res: &Resources, package: &Package) {
        let file = format!("{}/mod.txt", package.name);
        for name in package.required_mods.iter().filter(|m| **m != package.name) {
            self.add(res, name, &file);
        }
    }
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
    // A mod can keep a note called `2024.txt`, but none called `0.txt`.
    let files = p.filenames();
    let chapter = files.iter().filter_map(|f| chapter_of(f)).min();
    let campaign = |p: Package| Ok(Target::Campaign(Campaign::new(p, &name)));
    if p.isfile("campaign.txt") || chapter == Some(0) {
        return campaign(p);
    }
    let files = ["rules.txt", "ai.txt", "mod.txt"];
    let folders = ["ui", "text", "sounds", "lang"];
    if files.iter().any(|f| p.isfile(f)) || folders.iter().any(|f| p.isdir(f)) {
        return Ok(Target::Mod(p.into_mod(&name)));
    }
    if chapter.is_some() {
        return campaign(p);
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
            if file.text.len() <= MAX_LANGUAGE_FILE_BYTES {
                let wrong = language_lines(&file.text).filter_map(Result::err);
                mistakes.extend(wrong.map(|e| format!("{} is refused: {e}", file.path)));
            }
            // What a text that is not UTF-8 is read as.
            if let Some(line) = file.text.split('\n').position(|l| l.contains('\u{fffd}')) {
                mistakes.push(format!(
                    "{}: line {}: a letter cannot be read: save the file as UTF-8",
                    file.path,
                    line.saturating_add(1)
                ));
            }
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

/// Each word of the `title` lines of a map or of a `campaign.txt`, with its
/// line and the recording that it plays with what is loaded. None for a text
/// over the limit, which is not checked.
type TitleWords = Vec<(usize, String, Option<Kept>)>;

fn title_words(res: &Resources, text: &str) -> TitleWords {
    if text.len() > MAX_TEXT_BYTES {
        return Vec::new();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let is_title = |line: usize| {
        let line = lines.get(line.saturating_sub(1));
        line.and_then(|l| l.split_whitespace().next()) == Some("title")
    };
    let words = soundrts_import::words_a_map_says(text).into_iter();
    words
        .filter(|(line, _)| is_title(*line))
        .map(|(line, word)| {
            let recording = res.sounds().recording(&word);
            (line, word, recording)
        })
        .collect()
}

/// Each of the `words` that plays another recording now that the package of
/// the title is loaded than it did in the menus. They say a title in the
/// words of its package, but cannot play its recordings.
fn recordings_in_the_title(res: &Resources, file: &str, words: &TitleWords) -> Vec<String> {
    let sounds = res.sounds();
    let of_the_package = words.iter().filter(|(_, word, in_the_menus)| {
        let recording = sounds.recording(word);
        recording.is_some() && recording != *in_the_menus
    });
    of_the_package
        .map(|(line, word, _)| {
            format!(
                "{file}, line {line}: the menu cannot play {word}: a recording of the package, or \
                 of a mod that it needs, is not loaded there, so write the title in words"
            )
        })
        .collect()
}

/// Every mistake in a file of a campaign that holds only lines of
/// `keywords`, after the first `skip` lines.
fn mistakes_of_story(
    res: &Resources,
    file: &str,
    text: &str,
    keywords: &[&str],
    skip: usize,
) -> Vec<String> {
    if text.len() > MAX_TEXT_BYTES {
        return vec![format!(
            "{file}: more than {MAX_TEXT_BYTES} bytes, so not checked"
        )];
    }
    let mut found = mistakes_of_lines(res, text, keywords, "the game");
    for (number, line) in (1_usize..).zip(text.split('\n')).skip(skip) {
        let first = line.split_whitespace().next();
        if first.is_some_and(|w| !w.starts_with(';') && !keywords.contains(&w)) {
            let known = keywords.join(" or ");
            found.push((
                number,
                format!("the game passes over it: it does not start with {known}"),
            ));
        }
    }
    found.sort_by_key(|(line, _)| *line);
    let found = found.into_iter();
    found
        .map(|(line, e)| format!("{file}, line {line}: {e}"))
        .collect()
}

/// Each line of `keywords` that `reader` passes over, and each word that
/// names nothing in the others, with its line.
fn mistakes_of_lines(
    res: &Resources,
    text: &str,
    keywords: &[&str],
    reader: &str,
) -> Vec<(usize, String)> {
    let passed_over = lines_passed_over(text, keywords);
    let mut found: Vec<(usize, String)> = res.words_that_name_nothing(text);
    // Such a word is why the line is passed over.
    found.retain(|(line, what)| {
        !(what.ends_with("is not a name or a count") && passed_over.iter().any(|(l, _)| l == line))
    });
    let passed_over = passed_over.into_iter();
    found.extend(passed_over.map(|(line, why)| {
        let what = format!("{reader} passes over the whole line, because {why}");
        (line, what)
    }));
    found.sort_by_key(|(line, _)| *line);
    found
}

/// Each recording in the folders of `package` that cannot be played.
fn mistakes_of_recordings(res: &Resources, package: &Package) -> Vec<String> {
    let languages = res.available_languages();
    let of_languages = languages
        .iter()
        .map(|l| format!("{}/{SOUNDS_FOLDER}", language_folder(l)));
    let mut mistakes = Vec::new();
    for folder in std::iter::once(SOUNDS_FOLDER.to_owned()).chain(of_languages) {
        for path in package.relative_paths_of_files_in_subtree(&folder) {
            let name = path.strip_prefix(&folder).and_then(|p| p.strip_prefix('/'));
            let Some((name, end)) = name.and_then(|n| n.rsplit_once('.')) else {
                continue;
            };
            if !AUDIO_FILES.contains(&end.to_ascii_lowercase().as_str()) {
                continue;
            }
            let wrong = if end != "ogg" {
                Some("the game never plays it: a recording ends with .ogg".to_owned())
            } else if !is_name(name) {
                Some(
                    "the game never plays it: its name can hold only lower case letters, digits \
                     and underscores, and starts with a letter"
                        .to_owned(),
                )
            } else {
                let bytes = package.open_binary(&path).map_err(|e| e.to_string());
                let read = bytes.and_then(|b| SoundBuffer::decode(b, name, &package.name, 1.0));
                read.err().map(|e| format!("it cannot be played: {e}"))
            };
            mistakes.extend(wrong.map(|w| format!("{}/{path}: {w}", package.name)));
        }
    }
    // Only its words are in another language.
    for language in &languages {
        for help in ["ui/game_help.txt", "ui/menu_help.txt"] {
            let path = format!("{}/{help}", language_folder(language));
            if package.isfile(&path) {
                mistakes.push(format!(
                    "{}/{path}: the game never reads it: the help is {help}, in every language",
                    package.name
                ));
            }
        }
    }
    mistakes
}

/// Every mistake in a map and in the files it has of its own. It is built
/// from them as a game builds it, with a player at every start. If its rules
/// have a mistake, it goes to `not_built`.
fn mistakes_of_map(
    res: &mut Resources,
    log: &Log,
    map: &Map,
    is_a_mission: bool,
    not_built: &mut Vec<String>,
) -> Vec<String> {
    let name = &map.name;
    // A mission is called by its number in the campaign.
    let mut map = map.clone();
    map.resources = map.resources.map(|r| r.with_name(name));
    let is_read = map.definition.len() <= MAX_TEXT_BYTES;
    let in_the_menus = title_words(res, &map.definition);
    res.set_map(Some(&map));
    log.take_kept();
    let file = format!("map {name}");
    let mut mistakes = recordings_in_the_title(res, &file, &in_the_menus);
    // A longer text is refused as it is built.
    if is_read {
        // The counts of players of a mission are not used.
        let keywords: &[&str] = match is_a_mission {
            true => &["title"],
            false => &["title", "nb_players_min", "nb_players_max"],
        };
        let found = mistakes_of_lines(res, &map.definition, keywords, "the menu").into_iter();
        mistakes.extend(found.map(|(line, e)| format!("map {name}, line {line}: {e}")));
    }
    if let Some(package) = &map.resources {
        // A game calls every map `map`, so that players of a game have the
        // same rules.
        let of_the_map = |m: String| match m.strip_prefix("map/") {
            Some(rest) => format!("{name}/{rest}"),
            None => m,
        };
        mistakes.extend(mistakes_of_layers(res, log).into_iter().map(of_the_map));
        mistakes.extend(mistakes_of_recordings(res, package));
    }
    match Rules::load(&[res.rules_text()]) {
        Ok(rules) => {
            let ai = AiScripts::load(&[res.ai_text()]);
            let (ways, count) = random_ways(&map.definition, MOST_WAYS);
            for way in &ways {
                let wrong = build(&rules, &ai, way).into_iter();
                mistakes.extend(wrong.map(|w| format!("map {name}: {w}")));
            }
            if count > MOST_WAYS {
                mistakes.push(format!(
                    "map {name}: of its {count} random choices, only {MOST_WAYS} were checked"
                ));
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
fn build(rules: &Rules, ai: &AiScripts, map: &str) -> Vec<String> {
    let triggers = multiplayer_default_triggers();
    let mut world = World::new(rules.clone(), ai.clone(), triggers, 0);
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
    // A server refuses such a map, and so does a game with nobody in it.
    if wrong.is_empty() && world.map.nb_players_min < 1 {
        wrong.push("nb_players_min is less than 1".to_owned());
    }
    wrong.extend(world.drain_warnings());
    wrong
}
