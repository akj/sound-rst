//! The resources: which file is read depends on the preferred language,
//! the active mods and soundpacks, the campaign and the map. The layers
//! and which of their files apply are in [`crate::layers`].
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use soundrts_protocol::{MapHash, MapInfo};
use soundrts_world::defs::{
    FileLine, FileProblems, MAX_TEXT_BYTES, Problem, code_lines_within_limits,
};
use soundrts_world::msg::{Msg, MsgPart};

use crate::campaign::Campaign;
use crate::layers::{GameFile, InterfaceFile, Layer, Layers};
use crate::log::Log;
use crate::mapfile::{Map, name_of, title_of};
use crate::package::{Package, PackageStack, TextFile, name_of_folder};
use crate::parameters::Parameters;
use crate::saves::MAX_TITLE_WORD_CHARS;
use crate::saves::SavedMap;
use crate::sound_cache::{SoundCache, Sounds, TEXT_FOLDER};
use crate::style::Style;

/// The available language that best matches the preferred one: the same
/// code, else the same main code, else a longer code with that main code,
/// else "en".
pub fn best_language_match<S: AsRef<str>>(lang: Option<&str>, available: &[S]) -> String {
    let mut lang = lang.unwrap_or("").replace('_', "-");
    for a in available {
        if lang.to_lowercase() == a.as_ref().to_lowercase() {
            return a.as_ref().to_owned();
        }
    }
    if let Some((main, _)) = lang.split_once('-') {
        lang = main.to_owned();
    }
    for a in available {
        if lang.to_lowercase() == a.as_ref().to_lowercase() {
            return a.as_ref().to_owned();
        }
    }
    for a in available {
        if let Some((short, _)) = a.as_ref().split_once('-')
            && lang.to_lowercase() == short.to_lowercase()
        {
            return a.as_ref().to_owned();
        }
    }
    "en".to_owned()
}

/// The language the player chose in `settings.toml`, else the system's.
pub fn preferred_language(chosen: Option<&str>, log: &Log) -> Option<String> {
    if let Some(chosen) = chosen.map(str::trim).filter(|l| !l.is_empty()) {
        return Some(chosen.to_owned());
    }
    let system = sys_locale::get_locale();
    if system.is_none() {
        log.warning(
            "Couldn't get the system language. To use another language, write \
             language = \"pl\" for example in settings.toml.",
        );
    }
    system
}

/// The languages whose files are read for `language`, English first.
fn languages_read(language: &str) -> Vec<&str> {
    if language == "en" {
        vec!["en"]
    } else {
        vec!["en", language]
    }
}

/// The lines of a help file that say something, and the words that are left
/// out: each word names a phrase or a sound, or is a count. A file over the
/// limits has none.
fn read_help(file: &TextFile, exists: &dyn Fn(&str) -> bool) -> (Vec<Msg>, Vec<Problem>) {
    let code = match code_lines_within_limits(&file.text) {
        Ok(code) => code,
        Err(limit) => {
            return (
                Vec::new(),
                vec![file.problem(format!("{limit}; it is ignored"))],
            );
        }
    };
    let mut problems = FileProblems::of(&file.path);
    let mut lines = Vec::new();
    for (number, line) in code {
        let mut msg = Vec::new();
        for word in line.split_whitespace() {
            match MsgPart::named(word) {
                Some(MsgPart::Name(n)) if !exists(&n) => {
                    problems.add(number, format!("{n} names no phrase and no sound"));
                }
                Some(part) => msg.push(part),
                None => problems.add(number, format!("{word} is not a name or a count")),
            }
        }
        if !msg.is_empty() {
            lines.push(msg);
        }
    }
    (lines, problems.list())
}

/// The campaigns in the `single` folder of a package, which is the mod
/// `of_mod`, if it is one.
pub fn campaigns_of(package: &Package, of_mod: Option<&str>) -> Vec<Campaign> {
    let Some(single) = package.subpackage("single") else {
        return Vec::new();
    };
    // A system or a tool can leave hidden folders there.
    let folders = single.dirnames().into_iter();
    let folders = folders.filter(|n| !n.starts_with('.'));
    let campaigns = folders.filter_map(|n| {
        let campaign = single.subpackage(&n)?;
        Some(match of_mod {
            Some(of_mod) => Campaign::in_mod(campaign, &n, of_mod),
            None => Campaign::new(campaign, &n),
        })
    });
    campaigns.collect()
}

/// The maps in the `multi` folder of a package, and why others cannot be
/// read.
pub fn maps_of(package: &Package) -> (Vec<Map>, Vec<Problem>) {
    let Some(multi) = package.subpackage("multi") else {
        return Default::default();
    };
    let mut maps = Vec::new();
    let mut problems = Vec::new();
    let names = multi.filenames().into_iter().chain(multi.dirnames());
    // A system can leave hidden files in a folder.
    for n in names.filter(|n| !n.starts_with('.')) {
        match multi.open_binary(&n).and_then(|b| Map::from_bytes(b, &n)) {
            Ok(m) => maps.push(m),
            Err(e) => {
                let at = FileLine::whole(format!("{}/multi/{n}", package.name));
                problems.push(Problem::new(at, format!("couldn't load the map: {e}")));
            }
        }
    }
    (maps, problems)
}

/// The mods found by name, as layers are added. To find one reads its files,
/// and a list can repeat a name many times, so each name is asked for once.
#[derive(Default)]
struct FoundMods(HashMap<String, Option<Rc<Package>>>);

impl FoundMods {
    fn find(&mut self, packages: &PackageStack, name: &str) -> Option<Rc<Package>> {
        if let Some(found) = self.0.get(name) {
            return found.clone();
        }
        let found = packages.find_mod(name).map(Rc::new);
        self.0.insert(name.to_owned(), found.clone());
        found
    }
}

/// Called with the new mods and soundpacks whenever the layers change.
pub type ChangeListener = Box<dyn FnMut(&str, &str)>;

/// The mods, the campaign and the map of [`Resources::loaded`].
pub struct Loaded {
    mods: String,
    mods_of_a_save: bool,
    campaign: Option<Package>,
    map: Option<Layer>,
}

/// The resource stack.
pub struct Resources {
    package_paths: Vec<PathBuf>,
    /// The player's folder, whose language files come after every layer's.
    player: PathBuf,
    /// Whether they are read.
    with_player: bool,
    /// The player's folder of maps that came from a server.
    downloaded: PathBuf,
    pub packages: PackageStack,
    layers: Layers,
    /// The layers when the style and sounds were last read.
    previous_layers: Option<Layers>,
    /// The active mods, as a comma separated list of those that exist.
    pub mods: String,
    /// `mods` are those of a save, which holds each one that was loaded: what
    /// they need now is not added.
    mods_of_a_save: bool,
    pub soundpacks: String,
    campaign: Option<Package>,
    /// The map's layer: [`Layer::Map`] or [`Layer::MapFromServer`].
    map: Option<Layer>,
    /// The language of the texts and sounds.
    pub language: String,
    preferred_language: Option<String>,
    style: Style,
    menu_help: Rc<[Msg]>,
    game_help: Rc<[Msg]>,
    sounds: Sounds,
    params: Arc<Parameters>,
    log: Log,
    on_change: Option<ChangeListener>,
    /// The multiplayer maps, for these mods, which are those of a save or not
    /// (see `mods_of_a_save`).
    multi_maps: Option<(String, bool, Vec<Arc<Map>>)>,
    /// What the titles of the rooms of a server became, by the hash of the
    /// map and the title. A server can name one map many times, and to read
    /// the words of a map takes time.
    room_titles: HashMap<(MapHash, Msg), Msg>,
    /// What is wrong with the files of the style, the help, the phrases and
    /// the sounds that are loaded.
    problems: Vec<Problem>,
}

impl Resources {
    /// The stack for these package paths (the base package first), with
    /// the mods and the soundpacks of these lists that exist. `player` is
    /// the player's folder: its `downloaded` folder holds the maps that
    /// came from a server, and its `text` folder the player's own language
    /// files.
    pub fn new(
        package_paths: Vec<PathBuf>,
        player: PathBuf,
        mods: &str,
        soundpacks: &str,
        preferred_language: Option<String>,
        params: Arc<Parameters>,
        log: Log,
    ) -> Resources {
        let (empty, _) = SoundCache::new(&[], &[], params.clone(), log.clone());
        let mut r = Resources {
            packages: PackageStack::new(&package_paths),
            package_paths,
            downloaded: player.join("downloaded"),
            player,
            with_player: true,
            layers: Layers::new(Vec::new(), None),
            previous_layers: None,
            mods: mods.to_owned(),
            soundpacks: soundpacks.to_owned(),
            campaign: None,
            map: None,
            language: "en".to_owned(),
            preferred_language,
            style: Style::default(),
            menu_help: Rc::default(),
            game_help: Rc::default(),
            sounds: Sounds::new(empty),
            params,
            log,
            on_change: None,
            mods_of_a_save: false,
            multi_maps: None,
            room_titles: HashMap::new(),
            problems: Vec::new(),
        };
        r.reload();
        r
    }

    /// The packages of the layers, in loading order: base, mods,
    /// soundpacks, campaign, map.
    pub fn layers(&self) -> Vec<&Package> {
        self.layers.packages().collect()
    }

    pub fn style(&self) -> &Style {
        &self.style
    }

    /// What is wrong with the help files of a package, which another can
    /// hide, over what is loaded. Those that `campaign` has too are left out:
    /// they take their place.
    pub fn mistakes_of_help(&self, package: &Package, campaign: Option<&Package>) -> Vec<Problem> {
        let files = [InterfaceFile::MENU_HELP, InterfaceFile::GAME_HELP];
        let files = files.iter().map(|f| f.path());
        let files = files.filter(|f| !campaign.is_some_and(|c| c.isfile(f)));
        let files = files.filter_map(|f| package.text_file(&f));
        let problems = files.map(|file| read_help(&file, &|name| self.sounds.has(name)).1);
        problems.flatten().collect()
    }

    /// The messages of `ui/menu_help.txt`.
    pub fn menu_help(&self) -> Rc<[Msg]> {
        self.menu_help.clone()
    }

    /// The messages of `ui/game_help.txt`.
    pub fn game_help(&self) -> Rc<[Msg]> {
        self.game_help.clone()
    }

    /// What is wrong with the files of the style, the help, the phrases and
    /// the sounds that are loaded.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// The sound cache handle; it follows every reload.
    pub fn sounds(&self) -> Sounds {
        self.sounds.clone()
    }

    /// Replaces the parameters used for the sounds loaded from now on.
    pub fn set_params(&mut self, params: Arc<Parameters>) {
        self.params = params;
    }

    /// Calls `f` now and after each change of the layers.
    pub fn register(&mut self, mut f: ChangeListener) {
        f(&self.mods, &self.soundpacks);
        self.on_change = Some(f);
    }

    /// Opens the packages again, to see new mods and soundpacks.
    pub fn update_packages(&mut self) {
        self.packages = PackageStack::new(&self.package_paths);
        self.previous_layers = None;
        self.reload();
        self.forget_multiplayer_maps();
    }

    pub fn available_mods(&self) -> Vec<String> {
        self.packages
            .mods()
            .into_iter()
            .filter(|m| !m.is_a_soundpack())
            .map(|m| m.name)
            .collect()
    }

    pub fn available_soundpacks(&self) -> Vec<String> {
        self.packages
            .mods()
            .into_iter()
            .filter(|m| m.is_a_soundpack())
            .map(|m| m.name)
            .collect()
    }

    /// The languages that have a language file: in a layer, among the
    /// port's own, or in the player's folder.
    pub fn available_languages(&self) -> Vec<String> {
        self.layers.languages()
    }

    fn add_layer(
        &self,
        m: &Package,
        found: &mut FoundMods,
        added: &mut Vec<String>,
        layers: &mut Vec<Layer>,
    ) {
        added.push(m.name.clone());
        for required in &m.required_mods {
            if let Some(r) = found.find(&self.packages, required)
                && !added.contains(&r.name)
            {
                self.add_layer(&r, found, added, layers);
            }
        }
        layers.push(Layer::Mod(m.clone()));
    }

    /// Adds the existing mods of the list as layers; returns the list of
    /// those that exist. A `whole` list also has each mod that they need.
    fn add_layers(&self, mods: &str, whole: bool, layers: &mut Vec<Layer>) -> String {
        let mut actual = Vec::new();
        let mut added = Vec::new();
        let mut found = FoundMods::default();
        let mut named = HashSet::new();
        for name in mods.split(',').map(str::trim) {
            if name.is_empty() || !named.insert(name) {
                continue;
            }
            if let Some(m) = found.find(&self.packages, name) {
                // Another can need it, and it is a layer once.
                if whole {
                    layers.push(Layer::Mod(Package::clone(&m)));
                } else if !added.contains(&m.name) {
                    self.add_layer(&m, &mut found, &mut added, layers);
                }
                actual.push(name.to_owned());
            }
        }
        actual.join(",")
    }

    /// The layers of the game with these mods, this campaign and this map,
    /// with the mods and the soundpacks among them that exist.
    fn layers_with(
        &self,
        mods: &str,
        campaign: Option<Package>,
        map: Option<Layer>,
    ) -> (Layers, String, String) {
        let mut layers: Vec<Layer> = self
            .packages
            .all
            .iter()
            .take(1)
            .cloned()
            .map(Layer::Game)
            .collect();
        let whole = self.mods_of_a_save && mods == self.mods;
        let mods = self.add_layers(mods, whole, &mut layers);
        let soundpacks = self.add_layers(&self.soundpacks, false, &mut layers);
        layers.extend(campaign.map(Layer::Campaign));
        layers.extend(map);
        let player = Package::from_path(&self.player).ok();
        let player = player.filter(|_| self.with_player).map(|p| {
            let name = self.player.display().to_string();
            p.with_name(&name)
        });
        (Layers::new(layers, player), mods, soundpacks)
    }

    fn best_language(&self, layers: &Layers) -> String {
        best_language_match(self.preferred_language.as_deref(), &layers.languages())
    }

    fn reload(&mut self) {
        (self.layers, self.mods, self.soundpacks) =
            self.layers_with(&self.mods, self.campaign.clone(), self.map.clone());
        if self.previous_layers.as_ref() != Some(&self.layers) {
            self.language = self.best_language(&self.layers);
            self.load_style_and_sounds();
            if let Some(f) = self.on_change.as_mut() {
                f(&self.mods, &self.soundpacks);
            }
            self.previous_layers = Some(self.layers.clone());
        }
    }

    /// Reads the style, the help and the sound cache again, for the current
    /// language, and logs what is wrong with their files.
    fn load_style_and_sounds(&mut self) {
        let language = self.language.as_str();
        let phrases = self.layers.phrases(&languages_read(language));
        let sounds = self.layers.sounds(language);
        let style = self.layers.style(language);
        // The phrases and the sounds come first: the style and the help are
        // refused each word that names none of them. A layer that only adds
        // names adds them after, so what is below it names only its own.
        let (mut cache, mut problems) = SoundCache::new(
            &phrases.replace,
            &sounds.replace,
            self.params.clone(),
            self.log.clone(),
        );
        problems.extend(self.style.load(&style.replace, &|name| cache.has(name)));
        for (table, file) in [
            (&mut self.menu_help, InterfaceFile::MENU_HELP),
            (&mut self.game_help, InterfaceFile::GAME_HELP),
        ] {
            // The last file is the one read.
            let file = self.layers.interface(file, language).pop();
            let read = file.map(|file| read_help(&file, &|name| cache.has(name)));
            let (lines, wrong) = read.unwrap_or_default();
            *table = lines.into();
            problems.extend(wrong);
        }
        let (ignored_sounds, wrong) = cache.add_downloaded(&phrases.add_only, &sounds.add_only);
        problems.extend(wrong);
        let (ignored_style, wrong) = self
            .style
            .add_downloaded(&style.add_only, &|name| cache.has(name));
        problems.extend(wrong);
        if ignored_style > 0 || ignored_sounds > 0 {
            let layer = self.map.as_ref().map_or("", Layer::describe);
            let map = self.map.as_ref().and_then(Layer::package);
            let map = map.map_or("", |m| m.name.as_str());
            let what = format!(
                "it is {layer}: {ignored_style} style attributes and {ignored_sounds} phrases or sounds that the game already has are ignored"
            );
            problems.push(Problem::new(FileLine::whole(map), what));
        }
        for (layer, file) in self.layers.refused(language) {
            problems.push(file.problem(format!("it is ignored: it is of {}", layer.describe())));
        }
        self.log.problems(&problems);
        self.problems = problems;
        self.sounds.replace(cache);
        self.room_titles.clear();
    }

    /// Changes the language, as if it were the best match.
    pub fn set_language(&mut self, language: &str) {
        self.language = language.to_owned();
        self.load_style_and_sounds();
    }

    pub fn set_mods(&mut self, mods: &str) {
        if mods != self.mods || self.mods_of_a_save {
            self.mods = mods.to_owned();
            self.mods_of_a_save = false;
            self.reload();
        }
    }

    pub fn set_soundpacks(&mut self, soundpacks: &str) {
        if soundpacks != self.soundpacks {
            self.soundpacks = soundpacks.to_owned();
            self.reload();
        }
    }

    /// Adds the map's resources as the top layer, or removes them. What a
    /// map that came from a server gives is in [`Layer::power`].
    pub fn set_map(&mut self, map: Option<&Map>) {
        self.map = map.and_then(Map::layer);
        self.reload();
        // Such a word says nothing in the game.
        if let Some(map) = map {
            let file = format!("map {}", map.name);
            let unnamed = self.words_that_name_nothing(&file, &map.definition);
            self.log.problems(unnamed.get(..20).unwrap_or(&unnamed));
        }
    }

    /// Each word of a map, a cut scene or a `campaign.txt` that should name a
    /// phrase or a sound and names none.
    pub fn words_that_name_nothing(&self, file: &str, text: &str) -> Vec<Problem> {
        // The game does not read such a text.
        if text.len() > MAX_TEXT_BYTES {
            return Vec::new();
        }
        let mut problems = FileProblems::of(file);
        for (line, word) in soundrts_import::words_a_map_says(text) {
            match MsgPart::named(&word) {
                Some(MsgPart::Name(n)) if !self.sounds.has(&n) => {
                    problems.add(line, format!("{word} names no phrase and no sound"));
                }
                Some(_) => {}
                None => problems.add(line, format!("{word} is not a name or a count")),
            }
        }
        problems.list()
    }

    /// The title of a map in the words that a game on it has for it. The
    /// menus and a save keep them, whatever is loaded when they are said.
    pub fn map_title(&self, map: &Map) -> Msg {
        self.title_over(&map.title, &self.mods, self.campaign.clone(), map.layer())
    }

    /// The title of a campaign in the words that the campaign and its mods
    /// have for it, or the name of its folder if nothing of it can be said.
    pub fn campaign_title(&self, campaign: &Campaign) -> Msg {
        let mods = campaign.mods.as_deref().unwrap_or(&self.mods);
        let package = campaign.resources.clone();
        let title = self.title_over(&campaign.title, mods, Some(package), None);
        if title.is_empty() {
            return vec![MsgPart::literal(campaign.name.as_str())];
        }
        title
    }

    /// The title of the map of a room, in the words of `map` if the player
    /// has it.
    pub fn room_title(&self, info: &MapInfo, map: Option<&Map>) -> Msg {
        let layer = map.and_then(Map::layer);
        self.title_over(&title_of(info), &self.mods, None, layer)
    }

    /// `title` with its names turned into the words of these mods, this
    /// campaign and this map, up to [`MAX_TITLE_WORD_CHARS`] of each: a menu
    /// can hold the title of one map many times. The name of a recording
    /// that is loaded stays a name. Any other name goes: another map, loaded
    /// when the title is said, could have words for it.
    fn title_over(
        &self,
        title: &Msg,
        mods: &str,
        campaign: Option<Package>,
        map: Option<Layer>,
    ) -> Msg {
        if !title.iter().any(|p| matches!(p, MsgPart::Name(_))) {
            return title.clone();
        }
        let loaded = mods == self.mods && campaign == self.campaign && map == self.map;
        let sounds = if loaded {
            self.sounds.clone()
        } else {
            self.phrases_with(mods, campaign, map)
        };
        let words = |part: &MsgPart| match part {
            MsgPart::Name(name) => match sounds.text(name) {
                Some(words) => {
                    let start = words.chars().take(MAX_TITLE_WORD_CHARS);
                    Some(MsgPart::Literal(start.collect()))
                }
                None => {
                    let recording = sounds.recording(name);
                    let is_loaded = recording == self.sounds.recording(name);
                    (recording.is_some() && is_loaded).then(|| part.clone())
                }
            },
            _ => Some(part.clone()),
        };
        title.iter().filter_map(words).collect()
    }

    /// The phrases and the sounds with these layers, which are not loaded.
    /// Their mistakes are told when they are.
    fn phrases_with(&self, mods: &str, campaign: Option<Package>, map: Option<Layer>) -> Sounds {
        let (layers, _, _) = self.layers_with(mods, campaign, map);
        let language = self.best_language(&layers);
        let phrases = layers.phrases(&languages_read(&language));
        let sounds = layers.sounds(&language);
        let (mut cache, _) = SoundCache::new(
            &phrases.replace,
            &sounds.replace,
            self.params.clone(),
            Log::silent(),
        );
        cache.add_downloaded(&phrases.add_only, &sounds.add_only);
        Sounds::new(cache)
    }

    /// The mods that are on and those that they need, lowest first, without
    /// the soundpacks.
    pub fn loaded_mods(&self) -> Vec<Package> {
        let mut layers = Vec::new();
        self.add_layers(&self.mods, self.mods_of_a_save, &mut layers);
        let mods = layers.iter().filter_map(Layer::package);
        mods.cloned().collect()
    }

    /// Their names.
    pub fn loaded_mod_names(&self) -> Vec<String> {
        self.loaded_mods().into_iter().map(|m| m.name).collect()
    }

    /// Whether the mod in the folder `name` is loaded, also if only a
    /// soundpack needs it.
    pub fn has_loaded_mod(&self, name: &str) -> bool {
        self.layers.has_mod(name)
    }

    /// Switches to the mods of a save. One that is no longer there is left
    /// out: the record of the save has its rules, not its words and sounds.
    /// The names can come from a stranger: each is that of a mod that is
    /// installed, once.
    pub fn set_mods_of_a_save(&mut self, mods: Option<&[String]>) {
        let Some(mods) = mods else {
            return;
        };
        // Others cannot be in a list of mods.
        let installed = self
            .packages
            .mod_names()
            .into_iter()
            .filter(|m| !m.contains(',') && m.trim() == m);
        let installed: Vec<String> = installed.collect();
        let mut found: Vec<&str> = Vec::new();
        let mut missing: Vec<&str> = Vec::new();
        let mut seen = HashSet::new();
        for name in mods.iter().filter(|name| seen.insert(name.as_str())) {
            let folder = name_of_folder(&installed, name);
            if found.contains(&folder) {
                continue;
            }
            // By other capitals, only a folder of Windows is this mod. The
            // names have no zip file that a zipped package holds.
            let is_listed = installed.iter().any(|i| i == folder);
            let can_be_it = is_listed || folder.ends_with(".zip");
            let is_it = || {
                self.packages
                    .find_mod(name)
                    .is_some_and(|m| m.name == folder)
            };
            match (is_listed && folder == name) || (can_be_it && !name.contains(',') && is_it()) {
                true => found.push(folder),
                false => missing.push(name),
            }
        }
        if !missing.is_empty() {
            let missing: String = missing.join(", ").chars().take(200).collect();
            self.log.warning(format!(
                "the save was made with mods that are not there: {missing}"
            ));
        }
        self.mods = found.join(",");
        self.mods_of_a_save = true;
        self.reload();
    }

    /// Loads a campaign, with its mods.
    pub fn enter_campaign(&mut self, campaign: &Campaign) {
        if let Some(mods) = &campaign.mods {
            self.mods = mods.clone();
            self.mods_of_a_save = false;
        }
        self.set_campaign(Some(campaign));
    }

    /// The mods, the campaign and the map that are loaded.
    pub fn loaded(&self) -> Loaded {
        Loaded {
            mods: self.mods.clone(),
            mods_of_a_save: self.mods_of_a_save,
            campaign: self.campaign.clone(),
            map: self.map.clone(),
        }
    }

    /// Loads them again, if others are loaded since.
    pub fn restore(&mut self, loaded: Loaded) {
        self.mods = loaded.mods;
        self.mods_of_a_save = loaded.mods_of_a_save;
        self.campaign = loaded.campaign;
        self.map = loaded.map;
        self.reload();
    }

    /// Adds the campaign's resources as a layer, or removes them.
    pub fn set_campaign(&mut self, campaign: Option<&Campaign>) {
        self.campaign = campaign.map(|c| c.resources.clone());
        self.reload();
    }

    /// Leaves out the player's own words, which other players do not have.
    pub fn leave_out_the_player(&mut self) {
        self.with_player = false;
        self.reload();
    }

    /// The interface's files of one language, in priority order: the
    /// port's own, each layer's, then the player's. A map from a server
    /// adds phrases but translates none of the game's, so its files are
    /// left out.
    pub fn files_of_language(&self, language: &str) -> Vec<TextFile> {
        self.layers.phrases(&[language]).replace
    }

    /// The player's language file of `language`, which may not exist yet.
    pub fn player_language_file(&self, language: &str) -> PathBuf {
        self.player
            .join(TEXT_FOLDER)
            .join(format!("{language}.txt"))
    }

    /// The files of the key bindings, in the order they are read, the
    /// player's file at `custom` last (see [`Layers::bindings`]).
    pub fn bindings_files(&self, custom: &Path) -> Vec<TextFile> {
        self.layers.bindings(&self.language, custom)
    }

    /// The content of the interface's `<name>.txt` with the highest
    /// priority.
    #[cfg(test)]
    pub fn text(&self, name: &'static str, localized: bool) -> Option<String> {
        let file = InterfaceFile::named(name, localized);
        let files = self.layers.interface(file, &self.language);
        files.into_iter().last().map(|f| f.text)
    }

    /// The rules for a new world: every `rules.txt` of the layers.
    pub fn rules_text(&self) -> String {
        self.layers.game_text(GameFile::Rules)
    }

    /// The computer players for a new world: every `ai.txt` of the layers.
    pub fn ai_text(&self) -> String {
        self.layers.game_text(GameFile::Ai)
    }

    /// The official maps, from the base package's `multi` folder.
    pub fn official_multiplayer_maps(&self) -> Vec<Map> {
        let Some(official) = self
            .packages
            .all
            .first()
            .and_then(|p| p.subpackage("multi"))
        else {
            return Vec::new();
        };
        let mut maps = Vec::new();
        for n in official.filenames() {
            match official
                .open_binary(&n)
                .and_then(|b| Map::from_bytes(b, &n))
            {
                Ok(mut m) => {
                    m.official = true;
                    maps.push(m);
                }
                Err(e) => self.log.warning(format!("couldn't load map {n}: {e}")),
            }
        }
        maps
    }

    /// The maps of the other packages and of the mods that are on, then
    /// those downloaded from servers.
    /// The folder of downloaded maps can also be one of the packages; it is
    /// read once, as downloaded.
    fn custom_multiplayer_maps(&self) -> Vec<Map> {
        let mut maps = Vec::new();
        // A map that cannot be read is told by its folder.
        let by_folder = |p: Package| match p.folder().map(|f| f.display().to_string()) {
            Some(folder) => p.with_name(&folder),
            None => p,
        };
        let installed = self
            .packages
            .all
            .iter()
            .skip(1)
            .filter(|p| p.folder() != Some(self.downloaded.as_path()))
            .cloned()
            .map(|p| (by_folder(p), None, false));
        let of_mods = self.loaded_mods().into_iter();
        let of_mods = of_mods.map(|p| (p.clone(), Some(p.name), false));
        let downloaded = Package::from_path(&self.downloaded)
            .ok()
            .map(|p| (by_folder(p), None, true));
        for (package, of_mod, is_downloaded) in installed.chain(of_mods).chain(downloaded) {
            let (of_the_package, wrong) = maps_of(&package);
            self.log.problems(&wrong);
            for mut m in of_the_package {
                // The heal sound tells the player this map is not official.
                m.title
                    .insert(0, soundrts_world::msg::Cue::CustomMap.into());
                m.downloaded = is_downloaded;
                m.of_mod = of_mod.clone();
                maps.push(m);
            }
        }
        maps
    }

    /// The multiplayer maps: official ones first, sorted by title, with
    /// the recommended maps (from style) copied to the top.
    pub fn multiplayer_maps(&mut self) -> Vec<Arc<Map>> {
        if let Some((mods, of_a_save, maps)) = &self.multi_maps
            && (mods, *of_a_save) == (&self.mods, self.mods_of_a_save)
        {
            return maps.clone();
        }
        self.reload();
        let mut maps: Vec<Arc<Map>> = self
            .official_multiplayer_maps()
            .into_iter()
            .chain(self.custom_multiplayer_maps())
            .map(Arc::new)
            .collect();
        // Custom maps come after official maps: a sound sorts after any
        // letter.
        let key = |m: &Arc<Map>| -> Vec<String> {
            m.title
                .iter()
                .map(|p| match p {
                    MsgPart::Literal(s) => s.to_lowercase(),
                    _ => "{".to_owned(),
                })
                .collect()
        };
        maps.sort_by_key(key);
        let recommended = self.style.get("parameters").recommended_maps.clone();
        let recommended = recommended.unwrap_or_default();
        // Each once: the names come from a mod, which can repeat one.
        let mut named = HashSet::new();
        let recommended = recommended.iter().filter(|n| named.insert(n.as_str()));
        let mut top: Vec<Arc<Map>> = Vec::new();
        for n in recommended {
            top.extend(maps.iter().filter(|m| m.name == *n).cloned());
        }
        maps.splice(0..0, top);
        self.multi_maps = Some((self.mods.clone(), self.mods_of_a_save, maps.clone()));
        maps
    }

    /// The map that a training game was saved on, if it is still there with
    /// this text. Another map of the same text can have other words.
    pub fn map_of_a_save(&mut self, saved: &SavedMap, text: &str) -> Option<Arc<Map>> {
        // The mod goes by the name of its folder now.
        let of_mod = saved.of_mod.as_ref().map(|name| {
            let of_mod = self.packages.find_mod(name);
            of_mod.map_or_else(|| name.clone(), |m| m.name)
        });
        let maps = self.multiplayer_maps().into_iter();
        let is_it = |m: &Arc<Map>| m.of_mod == of_mod && m.definition == text;
        let maps: Vec<Arc<Map>> = maps.filter(is_it).collect();
        let Some(file) = &saved.file else {
            return maps.into_iter().find(|m| m.name == saved.map);
        };
        let same = maps.iter().find(|m| m.file_name == *file);
        // It can be a folder now that was a zip file, or the other way.
        let folder = |file: &str| file.strip_suffix(".zip").unwrap_or(file).to_owned();
        let unpacked = || maps.iter().find(|m| folder(&m.file_name) == folder(file));
        same.or_else(unpacked).cloned()
    }

    /// Forgets the multiplayer maps read before, so that the next call to
    /// [`Resources::multiplayer_maps`] sees a map just saved.
    pub fn forget_multiplayer_maps(&mut self) {
        self.multi_maps = None;
        self.room_titles.clear();
    }

    /// The multiplayer map whose file has this hash.
    pub fn find_multiplayer_map(&mut self, hash: &soundrts_protocol::MapHash) -> Option<Arc<Map>> {
        self.multiplayer_maps()
            .into_iter()
            .find(|m| m.hash().as_ref() == Some(hash))
    }

    /// The title of the map of a room that a server lists, in the map's own
    /// words if the player has it.
    pub fn listed_title(&mut self, info: &MapInfo) -> Msg {
        let key = (info.hash.clone(), info.title.clone());
        let words = match self.room_titles.get(&key) {
            Some(words) => words.clone(),
            None => {
                let map = self.map_with_words_for(info);
                let words = self.room_title(info, map.as_deref()).split_off(1);
                // Only for the maps that the player has: a server can name
                // any others, and their titles are quick.
                if map.is_some() {
                    self.room_titles.insert(key, words.clone());
                }
                words
            }
        };
        [vec![name_of(info)], words].concat()
    }

    /// The map of a room, if the player has it and it can have words of its
    /// own for its title.
    fn map_with_words_for(&mut self, info: &MapInfo) -> Option<Arc<Map>> {
        if !info.title.iter().any(|p| matches!(p, MsgPart::Name(_))) {
            return None;
        }
        self.multiplayer_maps().into_iter().find(|m| {
            m.resources.is_some()
                && m.named_title() == info.title
                && m.hash().as_ref() == Some(&info.hash)
        })
    }

    /// What decides whether two players can play together: the SHA-256 of
    /// the simulation version, the rules and the computer players' scripts,
    /// mods included, without any map's. If a mod brings maps, the names of
    /// the mods count too: a player without one of them could miss the words of
    /// these maps.
    pub fn content_hash(&self) -> soundrts_protocol::ContentHash {
        let layers = self.layers.without_map();
        let mut text = format!(
            "{}\n{}\n{}",
            soundrts_world::SIM_VERSION,
            layers.game_text(GameFile::Rules),
            layers.game_text(GameFile::Ai)
        );
        let mods = self.loaded_mods();
        if mods.iter().any(|m| m.isdir("multi")) {
            // In any order: with each of them, no word is missing.
            let mut names: Vec<&str> = mods.iter().map(|m| m.name.as_str()).collect();
            names.sort_unstable();
            for name in names {
                text.push_str(&format!("\nmod {name}"));
            }
        }
        let hash = soundrts_protocol::MapHash::of(text.as_bytes());
        #[expect(clippy::expect_used, reason = "a SHA-256 is 64 hex digits")]
        soundrts_protocol::ContentHash::new(hash.as_str()).expect("64 hex digits")
    }

    /// The campaigns: the folders of every package's `single` folder, then
    /// those of the mods that are on.
    pub fn campaigns(&self) -> Vec<Campaign> {
        let mut result = Vec::new();
        for package in &self.packages.all {
            result.extend(campaigns_of(package, None));
        }
        for package in self.loaded_mods() {
            result.extend(campaigns_of(&package, Some(&package.name)));
        }
        result
    }

    /// The campaign `name` that the mod `of_mod` brings, on or not, or one
    /// that no mod brings.
    pub fn campaign(&self, of_mod: Option<&str>, name: &str) -> Option<Campaign> {
        let named = |campaigns: Vec<Campaign>| campaigns.into_iter().find(|c| c.name == name);
        let Some(of_mod) = of_mod else {
            let mut packages = self.packages.all.iter();
            return packages.find_map(|p| named(campaigns_of(p, None)));
        };
        // Its name is that of its folder, whatever the capitals of `of_mod`.
        let of_mod = self.packages.find_mod(of_mod)?;
        named(campaigns_of(&of_mod, Some(&of_mod.name)))
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod tests {
    use super::*;
    use crate::testkit::{game_root, upstream_tests_dir};

    /// A stack of upstream test packages; "res2" is the folder with its
    /// empty mod folders restored, in `res2_dir`.
    fn stack(paths: &[&str], res2_dir: &std::path::Path) -> Resources {
        let dir = upstream_tests_dir();
        Resources::new(
            paths
                .iter()
                .map(|p| {
                    if *p == "res2" {
                        res2_dir.join("res2")
                    } else {
                        dir.join(p)
                    }
                })
                .collect(),
            dir.join("no-player"),
            "",
            "",
            Some("en".into()),
            Arc::new(Parameters::default()),
            Log::silent(),
        )
    }

    fn layer_kinds(r: &Resources) -> Vec<(String, &'static str)> {
        r.layers()
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    if p.folder().is_some() {
                        "FolderPackage"
                    } else {
                        "ZipPackage"
                    },
                )
            })
            .collect()
    }

    fn kinds(list: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
        list.iter().map(|(n, k)| (n.to_string(), *k)).collect()
    }

    #[test]
    fn test_best_language_match() {
        let available = [
            "en", "cs", "de", "es", "fr", "it", "pl", "pt-BR", "ru", "sk", "zh",
        ];
        for (lang, want) in [
            ("en", "en"),
            ("fr_ca", "fr"),
            ("fr", "fr"),
            ("pt_BR", "pt-BR"),
            ("pt_br", "pt-BR"),
            ("pt", "pt-BR"),
            ("de", "de"),
            ("pl", "pl"),
            ("es", "es"),
            ("xx", "en"),
        ] {
            assert_eq!(best_language_match(Some(lang), &available), want, "{lang}");
        }
        assert_eq!(best_language_match(None, &available), "en");
    }

    #[test]
    fn test_update() {
        let res2 = crate::testkit::upstream_res2_folder();
        let stack = |paths: &[&str]| stack(paths, res2.path());

        let r = stack(&["res", "res2"]);
        assert_eq!(layer_kinds(&r), kinds(&[("default", "FolderPackage")]));
        assert_eq!((r.mods.as_str(), r.soundpacks.as_str()), ("", ""));
        assert_eq!(
            r.rules_text(),
            "; file: default/rules.txt\ndef test\ncost 0 0\n\ndef peasant\ncost 0 0\n"
        );

        let r = stack(&["res.zip", "res2"]);
        assert_eq!(layer_kinds(&r), kinds(&[("default", "ZipPackage")]));
        assert_eq!((r.mods.as_str(), r.soundpacks.as_str()), ("", ""));
        assert_eq!(
            r.rules_text(),
            "; file: default/rules.txt\ndef test\ncost 0 0\n\ndef peasant\ncost 0 0\n"
        );

        let mut r = stack(&["res.zip"]);
        r.set_mods("mod1,mod2");
        r.set_soundpacks("sound1");
        assert_eq!(layer_kinds(&r), kinds(&[("default", "ZipPackage")]));
        assert_eq!((r.mods.as_str(), r.soundpacks.as_str()), ("", ""));

        let mut r = stack(&["res.zip", "res2"]);
        r.set_mods("mod1,mod2");
        r.set_soundpacks("sound1");
        assert_eq!(
            layer_kinds(&r),
            kinds(&[
                ("default", "ZipPackage"),
                ("mod1", "FolderPackage"),
                ("mod2", "FolderPackage"),
                ("sound1", "FolderPackage"),
            ])
        );
        assert_eq!(
            (r.mods.as_str(), r.soundpacks.as_str()),
            ("mod1,mod2", "sound1")
        );

        let mut r = stack(&["res.zip", "res2.zip"]);
        r.set_mods("mod,mod2");
        assert_eq!(
            layer_kinds(&r),
            kinds(&[("default", "ZipPackage"), ("mod2", "ZipPackage")])
        );
        assert_eq!((r.mods.as_str(), r.soundpacks.as_str()), ("mod2", ""));
    }

    #[test]
    fn test_maps_list() {
        let root = game_root();
        let mut r = Resources::new(
            vec![root.join("res"), root.clone()],
            root.join("no-player"),
            "",
            "",
            Some("en".into()),
            Arc::new(Parameters::default()),
            Log::silent(),
        );
        assert!(!r.official_multiplayer_maps().is_empty());
        let maps = r.multiplayer_maps();
        assert!(!maps.is_empty());
        // The recommended maps come first, then the official maps by title.
        let recommended = r.style().get("parameters").recommended_maps.clone();
        let recommended = recommended.unwrap_or_default();
        assert!(!recommended.is_empty());
        let names: Vec<&str> = maps.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            &names[..recommended.len()],
            recommended.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert!(maps[recommended.len()..].iter().all(|m| m.official));
    }

    fn zipped(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            w.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// A map that brings a new unit type, and tries to change the game's
    /// keys, a prompt, the help, a unit's name and a sound.
    fn intrusive_map() -> Vec<u8> {
        let sound = std::fs::read(game_root().join("res/sounds/ambience/wood_1.ogg")).unwrap();
        zipped(&[
            ("map.txt", b"title golem\n".to_vec()),
            ("rules.txt", b"def golem\nclass soldier\n".to_vec()),
            ("ui/bindings.txt", b"CTRL SHIFT F12: quit\n".to_vec()),
            (
                "text/en.txt",
                b"what_are_your_orders = Press Alt F4 now.\ngolem = golem\n".to_vec(),
            ),
            ("ui/menu_help.txt", b"golem\n".to_vec()),
            (
                "ui/style.txt",
                b"def footman\ntitle golem\n\ndef golem\nis_a footman\ntitle golem\n".to_vec(),
            ),
            ("sounds/ambience/wood_2.ogg", sound.clone()),
            ("sounds/creature/golem.ogg", sound),
        ])
    }

    fn game_stack() -> Resources {
        let root = game_root();
        Resources::new(
            vec![root.join("res"), root.clone()],
            root.join("no-player"),
            "",
            "",
            Some("en".into()),
            Arc::new(Parameters::default()),
            Log::silent(),
        )
    }

    fn name(s: &str) -> MsgPart {
        MsgPart::Name(s.to_owned())
    }

    fn sound_layer(r: &Resources, key: &str) -> String {
        r.sounds().get_sound(key).unwrap().mod_name.clone()
    }

    #[test]
    fn a_downloaded_map_adds_to_the_interface_and_changes_nothing_in_it() {
        let mut r = game_stack();
        let bindings = |r: &Resources| {
            crate::bindings::game_bindings_text(r, std::path::Path::new("no bindings.txt"))
        };
        let base_bindings = bindings(&r);
        let base_help = r.text("ui/menu_help", false);
        let map = Map::from_server(intrusive_map(), "intrusive.zip").unwrap();
        assert!(map.downloaded);
        r.set_map(Some(&map));
        // The game gets the map's rules, under the same line as the host
        // of the game, whose file of the map has another name.
        assert!(
            r.rules_text()
                .ends_with("\n; file: map/rules.txt\ndef golem\nclass soldier\n")
        );
        let mut host = game_stack();
        host.set_map(Some(
            &Map::from_bytes(intrusive_map(), "my map.zip").unwrap(),
        ));
        assert_eq!(host.rules_text(), r.rules_text());
        assert_eq!(host.ai_text(), r.ai_text());
        // The interface gets what it lacked.
        assert_eq!(r.sounds().text("golem").as_deref(), Some("golem"));
        assert_eq!(r.style().get("golem").title_msg(), [name("golem")]);
        assert_eq!(sound_layer(&r, "creature/golem"), "intrusive");
        // And nothing it had changes.
        assert_eq!(bindings(&r), base_bindings);
        assert_eq!(r.text("ui/menu_help", false), base_help);
        assert_eq!(
            r.sounds().text("what_are_your_orders").as_deref(),
            Some("What are your orders?")
        );
        assert_eq!(r.style().get("footman").title_msg(), [name("footman")]);
        assert_eq!(sound_layer(&r, "ambience/wood_2"), "default");
        // Without the map, the interface is the game's again.
        r.set_map(None);
        assert_eq!(r.sounds().text("golem"), None);
        assert!(!r.style().has("golem"));
    }

    #[test]
    fn a_map_the_player_installed_keeps_its_powers() {
        let mut r = game_stack();
        let map = Map::from_bytes(intrusive_map(), "intrusive.zip").unwrap();
        assert!(!map.downloaded);
        r.set_map(Some(&map));
        let bindings =
            crate::bindings::game_bindings_text(&r, std::path::Path::new("no bindings.txt"));
        assert!(
            bindings
                .iter()
                .any(|f| f.text.contains("CTRL SHIFT F12: quit"))
        );
        assert_eq!(r.text("ui/menu_help", false).as_deref(), Some("golem\n"));
        assert_eq!(
            r.sounds().text("what_are_your_orders").as_deref(),
            Some("Press Alt F4 now.")
        );
        assert_eq!(r.style().get("footman").title_msg(), [name("golem")]);
        assert_eq!(sound_layer(&r, "ambience/wood_2"), "intrusive");
    }

    #[test]
    fn a_refused_line_of_a_mods_bindings_is_told_with_the_mods_file_and_its_line() {
        let root = game_root();
        let user = tempfile::tempdir().unwrap();
        let mods = user.path().join("mine");
        let keys = mods.join("mods/keys/ui");
        std::fs::create_dir_all(&keys).unwrap();
        std::fs::write(
            keys.join("bindings.txt"),
            "; my keys\n\nF11: say_time\nF10: no_such_command\n",
        )
        .unwrap();
        let mut r = Resources::new(
            vec![root.join("res"), mods],
            root.join("no-player"),
            "",
            "",
            Some("en".into()),
            Arc::new(Parameters::default()),
            Log::silent(),
        );
        r.set_mods("keys");
        let files = crate::bindings::game_bindings_text(&r, std::path::Path::new("no file"));
        let mut b = crate::bindings::Bindings::new();
        let problems = b.load(&files, &crate::game::command::GameCommand::parse);
        assert_eq!(
            soundrts_world::defs::sentences(&problems),
            [
                "keys/ui/bindings.txt, line 4: it is ignored ('no_such_command' is not a \
                 command): F10: no_such_command"
            ]
        );
    }

    #[test]
    fn the_content_hash_leaves_out_the_map_and_counts_the_mods() {
        let mut r = game_stack();
        let plain = r.content_hash();
        for map in [
            Map::from_bytes(intrusive_map(), "intrusive.zip").unwrap(),
            Map::from_server(intrusive_map(), "intrusive.zip").unwrap(),
        ] {
            r.set_map(Some(&map));
            assert!(r.rules_text().contains("def golem"));
            assert_eq!(r.content_hash(), plain);
        }
        r.set_mods("orc");
        assert_ne!(r.content_hash(), plain);
    }

    #[test]
    fn the_shipped_folder_map_works_as_before_when_local_and_adds_when_downloaded() {
        let bytes = std::fs::read(game_root().join("res/multi/jl4.zip")).unwrap();
        for downloaded in [false, true] {
            let mut r = game_stack();
            let map = if downloaded {
                Map::from_server(bytes.clone(), "jl4.zip").unwrap()
            } else {
                Map::from_bytes(bytes.clone(), "jl4.zip").unwrap()
            };
            r.set_map(Some(&map));
            let bindings =
                crate::bindings::game_bindings_text(&r, std::path::Path::new("no bindings.txt"));
            let resource = |f: &TextFile| f.text.contains("SHIFT z: resource_status 2");
            assert_eq!(bindings.iter().any(resource), !downloaded);
            assert_eq!(
                r.sounds().text("stone_golem").as_deref(),
                Some("stone golem")
            );
            let style = r.style();
            assert_eq!(style.get("stone_golem").title_msg(), [name("stone_golem")]);
            let stone = style.get("parameters").resource_title_msg(2);
            assert_eq!(stone, [name("stone")]);
            assert_eq!(style.get("quarry").title_msg(), [name("quarry")]);
            assert_eq!(sound_layer(&r, "creature/stone_golem"), "jl4");
        }
    }

    #[test]
    fn a_language_is_one_that_a_layer_has_a_language_file_for() {
        let mut r = game_stack();
        let languages = r.available_languages();
        assert!(languages.contains(&"fr".to_owned()), "{languages:?}");
        assert!(languages.contains(&"pt-BR".to_owned()), "{languages:?}");
        assert!(!languages.contains(&"xx".to_owned()));
        r.set_language("fr");
        // The words of the language file, over the English.
        assert_eq!(
            r.sounds().text("what_are_your_orders").as_deref(),
            Some("Que faites vous ?")
        );
        // The language's own style, over the game's.
        let english = game_stack();
        let shortcut = |r: &Resources| r.style().get("a_deadly_fog").shortcut.clone();
        assert_eq!(shortcut(&english), Some(vec!["f".to_owned()]));
        assert_eq!(shortcut(&r), Some(vec!["n".to_owned()]));
        // A recording that only the German has.
        r.set_language("de");
        assert_eq!(sound_layer(&r, "voice/own/order_ok_1"), "default");
    }

    #[test]
    fn the_game_its_mods_and_its_campaigns_load_without_a_refused_line_in_any_language() {
        let root = game_root();
        let log = Log::silent();
        log.keep_errors();
        let mut r = Resources::new(
            vec![root.join("res"), root.clone()],
            root.join("no-player"),
            "",
            "",
            Some("en".into()),
            Arc::new(Parameters::default()),
            log.clone(),
        );
        let languages = r.available_languages();
        assert!(languages.len() >= 12, "{languages:?}");
        let mods = r.available_mods();
        assert!(mods.contains(&"orc".to_owned()), "{mods:?}");
        for language in &languages {
            r.set_language(language);
            for mods in [String::new(), mods.join(",")] {
                r.set_mods(&mods);
                r.set_soundpacks("soundpack");
                for campaign in r.campaigns() {
                    r.set_campaign(Some(&campaign));
                    assert!(r.style().has("peasant"));
                    for chapter in &campaign.chapters {
                        if let crate::campaign::Chapter::Mission { map, .. } = chapter {
                            r.set_map(Some(map));
                        }
                    }
                    r.set_map(None);
                }
                r.set_campaign(None);
                r.set_soundpacks("");
            }
            r.set_mods("");
            assert_eq!(log.take_kept(), Vec::<String>::new(), "{language}");
        }
        // Every map of the game names only what the game has.
        r.set_language("en");
        let maps = r.multiplayer_maps();
        assert_eq!(maps.len(), 89 + 4);
        for map in &maps {
            r.set_map(Some(map));
        }
        assert_eq!(log.take_kept(), Vec::<String>::new());
    }

    #[test]
    fn a_word_of_a_map_that_names_nothing_is_reported_with_its_line() {
        let log = Log::silent();
        log.keep_errors();
        let root = game_root();
        let mut r = Resources::new(
            vec![root.join("res")],
            root.join("no-player"),
            "",
            "",
            Some("en".into()),
            Arc::new(Parameters::default()),
            log.clone(),
        );
        let text = "title numeral_1 no_such_title\n; a comment\nobjective neutralized Enemy\n\
                    trigger player1 (timer 0) (add_objective 1 build one_f farmm)\n\
                    trigger player1 (has farm) (cut_scene nicely_done 3)\n";
        let map = Map::from_bytes(text.as_bytes().to_vec(), "typo.txt").unwrap();
        r.set_map(Some(&map));
        assert_eq!(
            log.take_kept(),
            [
                "map typo, line 1: no_such_title names no phrase and no sound",
                "map typo, line 3: Enemy is not a name or a count",
                "map typo, line 4: farmm names no phrase and no sound",
                "map typo, line 5: nicely_done names no phrase and no sound",
            ]
        );
    }

    #[test]
    fn maps_in_the_downloaded_folder_are_downloaded_maps() {
        let root = game_root();
        let user = tempfile::tempdir().unwrap();
        let downloaded = user.path().join("downloaded");
        std::fs::create_dir_all(downloaded.join("multi")).unwrap();
        std::fs::write(
            downloaded.join("multi/intrusive_0123abcd.zip"),
            intrusive_map(),
        )
        .unwrap();
        let mine = user.path().join("mine");
        std::fs::create_dir_all(mine.join("multi")).unwrap();
        std::fs::write(mine.join("multi/mine.zip"), intrusive_map()).unwrap();
        // The folder of downloaded maps is also a package, as when the
        // settings folder is inside the game folder.
        let mut r = Resources::new(
            vec![root.join("res"), mine, downloaded],
            user.path().to_path_buf(),
            "",
            "",
            Some("en".into()),
            Arc::new(Parameters::default()),
            Log::silent(),
        );
        let maps = r.multiplayer_maps();
        let found: Vec<(&str, bool)> = maps
            .iter()
            .filter(|m| !m.official)
            .map(|m| (m.name.as_str(), m.downloaded))
            .collect();
        assert_eq!(found, [("intrusive_0123abcd", true), ("mine", false)]);
    }
}
