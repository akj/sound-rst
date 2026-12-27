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

use std::collections::{HashMap, HashSet};
use std::path::Path;

use soundrts_world::defs::{
    FileLine, FileProblems, MAX_TEXT_BYTES, Problem, What, by_file, code_lines,
};
use soundrts_world::map::random_ways;
use soundrts_world::msg::is_name;
use soundrts_world::{
    AiScripts, Controller, MapHeader, Rules, World, multiplayer_default_triggers,
};

use crate::audio::SoundBuffer;
use crate::bindings::{Bindings, game_bindings_text};
use crate::campaign::{Campaign, Chapter, chapter_of};
use crate::client::open_resources;
use crate::game::command::GameCommand;
use crate::layers::language_folder;
use crate::log::Log;
use crate::mapfile::Map;
use crate::options::Options;
use crate::package::Package;
use crate::paths::Paths;
use crate::probe::read_config;
use crate::resource::{Resources, campaigns_of, maps_of};
use crate::sound_cache::{Kept, SOUNDS_FOLDER};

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
    let mut mistakes: Vec<Problem> = Vec::new();
    let what = match &target {
        Target::Mod(p) => {
            if p.name.is_empty() || p.name.contains(',') || p.name.trim() != p.name {
                return Err(format!(
                    "{:?} cannot be the name of a mod: it has a comma, or a blank at an end",
                    p.name
                ));
            }
            let mut below = Below::default();
            for name in names(mods).chain(names(soundpacks)) {
                below.add(&res, name, "");
            }
            below.missing.clear();
            let of_the_player = below.mods.len();
            below.add_required(&res, p);
            if below.mods.contains(&p.name) {
                let name = &p.name;
                return Err(format!(
                    "the mods that it is read over include {name} itself: a mod that it needs, \
                     --mods or --soundpacks, names it"
                ));
            }
            mistakes.append(&mut below.missing);
            mistakes.extend(p.read_mod_file().1);
            let required = below.mods.get(of_the_player..).unwrap_or_default();
            res.set_mods(&format!("{},{}", res.mods, required.join(",")));
            base_is_right(&res)?;
            let kind = if p.is_a_soundpack() {
                "soundpack"
            } else {
                "mod"
            };
            format!("the {kind} {}", p.name)
        }
        Target::Campaign(c) => format!("the campaign {}", c.name),
        Target::Map(m) => {
            base_is_right(&res)?;
            format!("the map {}", m.name)
        }
    };

    // What is wrong without the package is not its mistake.
    let mut known = Known::default();
    mistakes_of_layers(&mut res, &mut known);
    // Which maps wait for rules without a mistake.
    let mut not_built = Vec::new();
    match &target {
        Target::Mod(p) => {
            res.packages.lend(p.clone());
            // On top of the others of its kind, as nothing else hides it.
            let with_it = |others: &str| format!("{others},{}", p.name);
            if p.is_a_soundpack() {
                res.set_soundpacks(&with_it(&res.soundpacks));
            } else {
                res.set_mods(&with_it(&res.mods));
            }
            mistakes.extend(mistakes_of_layers(&mut res, &mut known));
            // A soundpack can hide its help.
            mistakes.extend(mistakes_of_help(&mut res, p, None, &mut known));
            mistakes.extend(mistakes_of_recordings(&res, p));
            let mod_is_right = base_is_right(&res).is_ok();
            let single = p.subpackage("single");
            let files = single.map_or_else(Vec::new, |s| s.filenames());
            for file in files.iter().filter(|f| !f.starts_with('.')) {
                let at = FileLine::whole(format!("{}/single/{file}", p.name));
                let what = "the game does not read it: a campaign is a folder";
                mistakes.push(Problem::new(at, what));
            }
            for c in campaigns_of(p, Some(&p.name)) {
                match mistakes_of_campaign(
                    &mut res,
                    &c,
                    Some(p),
                    &mut known,
                    &mut not_built,
                    &mut mistakes,
                ) {
                    Ok(()) => {}
                    Err(e) if mod_is_right => {
                        let at = FileLine::whole(c.resources.name);
                        mistakes.push(Problem::new(at, format!("it is not checked: {e}")));
                    }
                    // The rules of the mod are told: it waits for them.
                    Err(_) => not_built.push(c.resources.name),
                }
            }
            let (maps, wrong) = maps_of(p);
            mistakes.extend(wrong);
            for mut m in maps {
                // `isle.txt` and the folder `isle` have one name.
                m.name = format!("{}/multi/{}", p.name, m.file_name);
                mistakes.extend(mistakes_of_map(&mut res, &m, &mut known, &mut not_built));
            }
        }
        Target::Campaign(c) => {
            mistakes_of_campaign(&mut res, c, None, &mut known, &mut not_built, &mut mistakes)?;
        }
        Target::Map(m) => mistakes.extend(mistakes_of_map(&mut res, m, &mut known, &mut not_built)),
    }

    let mistakes = by_file(mistakes);
    let count = mistakes.iter().map(Problem::count).sum();
    let mut text = match count {
        0 => format!("{what}: no mistake found.\n"),
        1 => format!("{what}: 1 mistake.\n"),
        n => format!("{what}: {n} mistakes.\n"),
    };
    for m in &mistakes {
        text.push_str(&format!("{m}\n"));
    }
    if !not_built.is_empty() {
        let maps = not_built.join(", ");
        text.push_str(&format!(
            "Correct the rules, then check again. Not built until then: {maps}\n"
        ));
    }
    Ok(Checked {
        mistakes: count,
        text,
    })
}

/// Whether the rules that a package is read over have no mistake.
fn base_is_right(res: &Resources) -> Result<(), String> {
    let read = Rules::load(&[res.rules_text()]);
    let told = |e| format!("the mods that it is read over have a mistake: {e}");
    read.map(|_| ()).map_err(told)
}

/// Every mistake in the help of a mod that is not `known` yet, in every
/// language. A soundpack can hide this help from the layers.
fn mistakes_of_help(
    res: &mut Resources,
    p: &Package,
    campaign: Option<&Package>,
    known: &mut Known,
) -> Vec<Problem> {
    let mut readings = Vec::new();
    for language in res.available_languages() {
        res.set_language(&language);
        readings.push(res.mistakes_of_help(p, campaign));
    }
    res.set_language("en");
    known.new_of(readings)
}

/// Adds every mistake in a campaign and its missions, read over the mods that
/// it needs. `checked` is the mod that brings it, if that is checked. The error
/// says why the rest cannot be checked.
fn mistakes_of_campaign(
    res: &mut Resources,
    c: &Campaign,
    checked: Option<&Package>,
    known: &mut Known,
    not_built: &mut Vec<String>,
    mistakes: &mut Vec<Problem>,
) -> Result<(), String> {
    let before = res.loaded();
    let file = c.resources.text_file("campaign.txt");
    let in_the_menus = title_words(res, file.as_ref().map_or("", |f| &f.text));
    if let Some(needed) = &c.mods {
        let mut below = Below::default();
        for name in names(needed) {
            below.add(res, name, &c.resources.name);
        }
        mistakes.append(&mut below.missing);
        res.set_mods(needed);
    }
    mistakes.extend(c.problems.clone());
    // Another problem can say why already.
    if c.chapters.is_empty() && c.problems.is_empty() {
        let at = FileLine::whole(&c.resources.name);
        mistakes.push(Problem::new(at, "it has no chapter to play"));
    }
    if let Err(e) = base_is_right(res) {
        res.restore(before);
        return Err(e);
    }
    // What is wrong without the campaign is not its mistake. It can be that of
    // its mod, if this is checked, since other mods are below it now: then it
    // is told below, if the campaign does not put it right.
    let below = mistakes_of_layers(res, known);
    if let Some(start) = checked.map(|p| format!("{}/", p.name)) {
        known.forget(below.iter().filter(|m| m.at.file.starts_with(&start)));
    }
    res.set_campaign(Some(c));
    mistakes.extend(mistakes_of_layers(res, known));
    if let Some(p) = checked {
        mistakes.extend(mistakes_of_help(res, p, Some(&c.resources), known));
    }
    mistakes.extend(mistakes_of_recordings(res, &c.resources));
    let file = format!("{}/campaign.txt", c.resources.name);
    mistakes.extend(recordings_in_the_title(res, &file, &in_the_menus));
    let cut_scenes = c.chapters.iter().filter_map(|chapter| match chapter {
        Chapter::CutScene { number, .. } => Some(format!("{number}.txt")),
        Chapter::Mission { .. } => None,
    });
    for file in std::iter::once("campaign.txt".to_owned()).chain(cut_scenes) {
        if let Some(file) = c.resources.text_file(&file) {
            mistakes.extend(res.words_that_name_nothing(&file.path, &file.text));
        }
    }
    for chapter in &c.chapters {
        if let Chapter::Mission { map, number } = chapter {
            let mut map = Map::clone(map);
            map.name = format!("{}/{number}", c.resources.name);
            mistakes.extend(mistakes_of_map(res, &map, known, not_built));
        }
    }
    res.restore(before);
    Ok(())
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
    missing: Vec<Problem>,
}

impl Below {
    /// Adds the mod `name`, which `file` names.
    fn add(&mut self, res: &Resources, name: &str, file: &str) {
        if !self.seen.insert(name.to_owned()) {
            return;
        }
        let Some(package) = res.packages.find_mod(name) else {
            let what = format!("it needs the mod {name}, which is not installed");
            let what = Problem::new(FileLine::whole(file), what);
            return self.missing.push(what);
        };
        self.add_required(res, &package);
        self.mods.push(package.name);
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
        if let Some(c) = campaign_of_a_mod(res, path) {
            return Ok(Target::Campaign(c));
        }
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

/// The campaign in this folder, if a mod that is on brings it.
fn campaign_of_a_mod(res: &Resources, path: &Path) -> Option<Campaign> {
    let path = path.canonicalize().ok()?;
    let name = path.file_name()?.to_str()?;
    let single = path.parent()?;
    let mods = res.loaded_mods().into_iter();
    let mut brings_it = mods.filter(|m| {
        let folder = m.folder().map(|f| f.join("single"));
        folder.and_then(|f| f.canonicalize().ok()).as_deref() == Some(single)
    });
    let of_mod = brings_it.next()?;
    let campaigns = campaigns_of(&of_mod, Some(&of_mod.name));
    campaigns.into_iter().find(|c| c.name == name)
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
    let folders = ["ui", "text", "sounds", "lang", "single", "multi"];
    if files.iter().any(|f| p.isfile(f)) || folders.iter().any(|f| p.isdir(f)) {
        return Ok(Target::Mod(p.into_mod(&name)));
    }
    if chapter.is_some() {
        return campaign(p);
    }
    Err("it holds no file that the game reads".to_owned())
}

/// What is told already, as the same files are read again: in each language,
/// and for each map over them.
#[derive(Default)]
struct Known {
    problems: HashSet<Problem>,
    /// The files with more mistakes than their reader lists. One reading of
    /// such a file counts them all, so no other reading adds to it.
    counted: HashSet<String>,
}

impl Known {
    /// The problems of these readings of the same files that are new. Of a
    /// file with more than its reader lists, those of the reading that has
    /// the most.
    fn new_of(&mut self, readings: Vec<Vec<Problem>>) -> Vec<Problem> {
        let mut most: HashMap<String, (usize, usize)> = HashMap::new();
        for (i, reading) in readings.iter().enumerate() {
            let mut totals: HashMap<&str, (usize, bool)> = HashMap::new();
            for problem in reading {
                let total = totals.entry(&problem.at.file).or_default();
                total.0 = total.0.saturating_add(problem.count());
                total.1 |= matches!(problem.what, What::More(_));
            }
            for (file, (total, _)) in totals.into_iter().filter(|(_, (_, more))| *more) {
                let best = most.entry(file.to_owned()).or_insert((i, total));
                if total > best.1 {
                    *best = (i, total);
                }
            }
        }
        let mut new = Vec::new();
        for (i, reading) in readings.into_iter().enumerate() {
            for problem in reading {
                let file = &problem.at.file;
                let is_of_another = most.get(file).is_some_and(|(best, _)| *best != i);
                if !is_of_another
                    && !self.counted.contains(file)
                    && self.problems.insert(problem.clone())
                {
                    new.push(problem);
                }
            }
        }
        self.counted.extend(most.into_keys());
        new
    }

    /// Tells these again if they are still there.
    fn forget<'a>(&mut self, problems: impl Iterator<Item = &'a Problem>) {
        for problem in problems {
            self.problems.remove(problem);
            self.counted.remove(&problem.at.file);
        }
    }

    /// The next map can have the same mistakes in its files, which every
    /// game calls the same.
    fn forget_the_map(&mut self) {
        let is_of_a_map = |file: &str| file.starts_with("map/");
        self.problems.retain(|m| !is_of_a_map(&m.at.file));
        self.counted.retain(|file| !is_of_a_map(file));
    }
}

/// Every mistake in the files of the layers that is not `known` yet: the
/// phrases, the style and the keys in every language, the help, the rules
/// and the computer players.
fn mistakes_of_layers(res: &mut Resources, known: &mut Known) -> Vec<Problem> {
    let mut readings = Vec::new();
    for language in res.available_languages() {
        let mut mistakes = Vec::new();
        for file in res.files_of_language(&language) {
            // What a text that is not UTF-8 is read as.
            let mut lines = (1_usize..).zip(file.text.split('\n'));
            if let Some((line, _)) = lines.find(|(_, l)| l.contains('\u{fffd}')) {
                let what = "a letter cannot be read: save the file as UTF-8";
                mistakes.push(Problem::new(FileLine::new(file.path, line), what));
            }
        }
        res.set_language(&language);
        mistakes.extend(res.problems().to_vec());
        let files = game_bindings_text(res, Path::new(""));
        mistakes.extend(Bindings::new().load(&files, &GameCommand::parse));
        readings.push(mistakes);
    }
    res.set_language("en");
    let mut mistakes = Vec::new();
    let ai = AiScripts::load(&[res.ai_text()]);
    match Rules::check(&[res.rules_text()]) {
        Ok(rules) => mistakes.extend(ai.check(&rules)),
        // Which units a script can name is not known.
        Err(wrong) => {
            mistakes.extend(wrong);
            mistakes.extend(ai.warnings);
        }
    }
    readings.push(mistakes);
    known.new_of(readings)
}

/// Each word of the title of a map or of a `campaign.txt`, with its line and
/// the recording that it plays with what is loaded. None for a text over the
/// limit, which is not checked.
type TitleWords = Vec<(usize, String, Option<Kept>)>;

fn title_words(res: &Resources, text: &str) -> TitleWords {
    if text.len() > MAX_TEXT_BYTES {
        return Vec::new();
    }
    // The last `title` line counts, and it can go on in the lines below.
    let lines: Vec<(usize, String)> = code_lines(text).collect();
    let says_title = |line: &str| line.split_whitespace().next() == Some("title");
    let title = lines.iter().rposition(|(_, line)| says_title(line));
    let is_title = |line: usize| {
        let above = lines.partition_point(|(start, _)| *start <= line);
        title.is_some() && above.checked_sub(1) == title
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
fn recordings_in_the_title(res: &Resources, file: &str, words: &TitleWords) -> Vec<Problem> {
    let sounds = res.sounds();
    let of_the_package = words.iter().filter(|(_, word, in_the_menus)| {
        let recording = sounds.recording(word);
        recording.is_some() && recording != *in_the_menus
    });
    of_the_package
        .map(|(line, word, _)| {
            let what = format!(
                "the menu cannot play {word}: a recording of the package, or of a mod that it \
                 needs, is not loaded there, so write the title in words"
            );
            Problem::new(FileLine::new(file, *line), what)
        })
        .collect()
}

/// Each recording in the folders of `package` that cannot be played.
fn mistakes_of_recordings(res: &Resources, package: &Package) -> Vec<Problem> {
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
            let at = FileLine::whole(format!("{}/{path}", package.name));
            mistakes.extend(wrong.map(|w| Problem::new(at, w)));
        }
    }
    // Only its words are in another language.
    for language in &languages {
        for help in ["ui/game_help.txt", "ui/menu_help.txt"] {
            let path = format!("{}/{help}", language_folder(language));
            if package.isfile(&path) {
                let at = FileLine::whole(format!("{}/{path}", package.name));
                let what =
                    format!("the game never reads it: the help is {help}, in every language");
                mistakes.push(Problem::new(at, what));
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
    map: &Map,
    known: &mut Known,
    not_built: &mut Vec<String>,
) -> Vec<Problem> {
    let name = &map.name;
    // A mission is called by its number in the campaign.
    let mut map = map.clone();
    map.resources = map.resources.map(|r| r.with_name(name));
    let in_the_menus = title_words(res, &map.definition);
    res.set_map(Some(&map));
    let file = format!("map {name}");
    let mut mistakes = recordings_in_the_title(res, &file, &in_the_menus);
    // A longer text is refused as it is built.
    if map.definition.len() <= MAX_TEXT_BYTES {
        let mut replaced = FileProblems::of(&file);
        for (line, what) in MapHeader::read(&map.definition).1 {
            replaced.add(line, what);
        }
        mistakes.extend(replaced.list());
        mistakes.extend(res.words_that_name_nothing(&file, &map.definition));
    }
    if let Some(package) = &map.resources {
        // A game calls every map `map`, so that players of a game have the
        // same rules.
        for mut mistake in mistakes_of_layers(res, known) {
            if let Some(rest) = mistake.at.file.strip_prefix("map/") {
                mistake.at.file = format!("{name}/{rest}");
            }
            mistakes.push(mistake);
        }
        known.forget_the_map();
        mistakes.extend(mistakes_of_recordings(res, package));
    }
    match Rules::load(&[res.rules_text()]) {
        Ok(rules) => {
            let ai = AiScripts::load(&[res.ai_text()]);
            let (ways, count) = random_ways(&map.definition, MOST_WAYS);
            let of_the_map = |what: String| Problem::new(FileLine::whole(&file), what);
            for way in &ways {
                mistakes.extend(build(&rules, &ai, way).into_iter().map(of_the_map));
            }
            if count > MOST_WAYS {
                mistakes.push(of_the_map(format!(
                    "of its {count} random choices, only {MOST_WAYS} were checked"
                )));
            }
        }
        Err(_) => not_built.push(name.clone()),
    }
    res.set_map(None);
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
    if wrong.is_empty() && world.map.header.nb_players_min < 1 {
        wrong.push("nb_players_min is less than 1".to_owned());
    }
    wrong.extend(world.drain_warnings());
    wrong
}
