//! Campaigns (`campaign.py`): the packages the resource stack discovers
//! (title, mods, chapters), the chapter menu, the sequence of missions and
//! cut scenes, and the bookmark of the last chapter unlocked.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use soundrts_world::Skill;
use soundrts_world::defs::{FileLine, Problem, check_size};
use soundrts_world::msg::{Msg, MsgPart, Phrase, comma, msg, nb2msg};

use crate::client::Client;
use crate::mapfile::Map;
use crate::menu::{Action, Exit, Flow, Menu};
use crate::package::{Keywords, Package, read_keyword_file};
use crate::resource::Resources;
use crate::saves::Saved;
use crate::session::{Session, SessionKind};

/// A numbered step of a campaign.
#[derive(Clone, Debug)]
pub enum Chapter {
    /// A game on a map.
    Mission { number: usize, map: Arc<Map> },
    /// Sounds and texts said in order, between missions.
    CutScene {
        number: usize,
        title: Msg,
        sequence: Msg,
    },
}

impl Chapter {
    pub fn number(&self) -> usize {
        match self {
            Chapter::Mission { number, .. } | Chapter::CutScene { number, .. } => *number,
        }
    }

    /// The title of this chapter of the campaign, which is loaded. Empty if
    /// it has none that can be said.
    pub fn title(&self, res: &Resources) -> Msg {
        match self {
            Chapter::Mission { map, .. } => mission_title(res, map),
            Chapter::CutScene { title, .. } => {
                let sounds = res.sounds();
                let can_be_said = |part: &&MsgPart| match part {
                    MsgPart::Name(name) => sounds.has(name),
                    _ => true,
                };
                title.iter().filter(can_be_said).cloned().collect()
            }
        }
    }

    /// Its title, or its number without one.
    pub fn title_or_number(&self, res: &Resources) -> Msg {
        let title = self.title(res);
        if title.is_empty() {
            return nb2msg(self.number() as i64);
        }
        title
    }

    /// Its number, then its title. The first chapter has a number only
    /// without a title.
    fn numbered_title(&self, res: &Resources) -> Msg {
        if self.number() == 0 {
            return self.title_or_number(res);
        }
        [nb2msg(self.number() as i64), self.title(res)].concat()
    }
}

/// The title of a mission's map, without the name of its file.
pub fn mission_title(res: &Resources, map: &Map) -> Msg {
    res.map_title(map).split_off(1)
}

/// A campaign: a folder of numbered chapters with its own resources.
#[derive(Clone, Debug)]
pub struct Campaign {
    pub name: String,
    /// The mod that brings it, if one does: two mods can each bring a
    /// campaign of the same name.
    pub of_mod: Option<String>,
    pub resources: Package,
    pub title: Msg,
    /// The mods the campaign switches to; `None` keeps the player's mods.
    pub mods: Option<String>,
    pub chapters: Vec<Chapter>,
    /// What is wrong with `campaign.txt` and the cut scenes, then each
    /// numbered file or folder that is not a chapter.
    pub problems: Vec<Problem>,
}

/// What the line of `keyword` says: phrases, sounds and counts. None without
/// such a line, if it has no word, or if one is no name and no count.
fn said(lines: &Keywords, keyword: &str) -> Option<Msg> {
    let (_, words) = lines.get(keyword).filter(|(_, words)| !words.is_empty())?;
    MsgPart::all_named(words.split_whitespace()).ok()
}

/// The number of the chapter that a file with this name looks like.
pub fn chapter_of(file: &str) -> Option<i64> {
    let stem = file
        .strip_suffix(".txt")
        .or_else(|| file.strip_suffix(".zip"))?;
    let is_number = stem.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| stem.parse().ok()).flatten()
}

impl Campaign {
    /// Reads the campaign in `package`, named after the last part of `path`.
    pub fn new(package: Package, path: &str) -> Campaign {
        let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let name = base.rsplit_once('.').map_or(base, |(stem, _)| stem);
        Campaign::named(package.with_name(name), name)
    }

    /// The campaign of a package, with exactly this name. The package has the
    /// name that its files are told by.
    fn named(resources: Package, name: &str) -> Campaign {
        let name = name.to_owned();
        let mut problems = Vec::new();
        let mut lines = Keywords::new();
        if let Some(file) = resources.text_file("campaign.txt") {
            (lines, problems) = read_keyword_file(&file, &["title", "mods"], 0);
        }
        let title = said(&lines, "title");
        let title = title.unwrap_or_else(|| vec![MsgPart::literal(name.as_str())]);
        // `mods.txt` is no file of lines: it holds the names, separated by
        // commas.
        let mods =
            resources
                .text_file("mods.txt")
                .and_then(|file| match check_size(file.text.len()) {
                    Ok(()) => Some(file.text),
                    Err(limit) => {
                        problems.push(file.problem(format!("{limit}; it is ignored")));
                        None
                    }
                });
        let mods = mods.or_else(|| lines.get("mods").map(|(_, mods)| mods.clone()));
        let mut campaign = Campaign {
            name,
            of_mod: None,
            resources,
            title,
            mods,
            chapters: Vec::new(),
            problems,
        };
        let (chapters, problems) = campaign.read_chapters();
        campaign.chapters = chapters;
        campaign.problems.extend(problems);
        campaign
    }

    /// The campaign that the mod `of_mod` brings in the folder `name`. It
    /// plays with the mods that are on, or with those that it names and this
    /// one.
    pub fn in_mod(package: Package, name: &str, of_mod: &str) -> Campaign {
        // A campaign can have the name of its mod.
        let package = package.with_name(&format!("{of_mod}/single/{name}"));
        let mut campaign = Campaign::named(package, name);
        if let Some(mods) = &mut campaign.mods
            && !mods.split(',').any(|m| m.trim() == of_mod)
        {
            let named = mods.trim();
            *mods = match named {
                "" => of_mod.to_owned(),
                _ => format!("{named},{of_mod}"),
            };
        }
        campaign.of_mod = Some(of_mod.to_owned());
        campaign
    }

    /// The chapters from 0 to the last before a number without a file, or a
    /// file that is no map, and what is wrong with them.
    fn read_chapters(&self) -> (Vec<Chapter>, Vec<Problem>) {
        let mut problems = Vec::new();
        let mut chapters = Vec::new();
        // The files and the folders that are no chapter.
        let mut lost: Vec<Problem> = Vec::new();
        let of = |file: &str, what: String| {
            Problem::new(
                FileLine::whole(format!("{}/{file}", self.resources.name)),
                what,
            )
        };
        let mut read = Vec::new();
        for number in 0_i64.. {
            let mut filename = format!("{number}.txt");
            if !self.resources.isfile(&filename) {
                filename = format!("{number}.zip");
                if !self.resources.isfile(&filename) {
                    let later = |f: &String| chapter_of(f).filter(|n| *n > number);
                    if let Some(later) = self.resources.filenames().iter().filter_map(later).min() {
                        let what = format!(
                            "there is no chapter {number}, so chapter {later} is not in the campaign"
                        );
                        lost.push(Problem::new(FileLine::whole(&self.resources.name), what));
                    }
                    break;
                }
            }
            read.push(filename.clone());
            let cutscene = filename
                .ends_with(".txt")
                .then(|| self.resources.text_file(&filename))
                .flatten()
                .filter(|file| file.text.split('\n').next() == Some("cut_scene_chapter"));
            match cutscene {
                Some(file) => {
                    // After the line that makes it a cut scene.
                    let (lines, wrong) = read_keyword_file(&file, &["title", "sequence"], 1);
                    problems.extend(wrong);
                    let title = said(&lines, "title").unwrap_or_default();
                    // A word that names nothing silences only itself.
                    let sequence = lines.get("sequence").map_or("", |(_, words)| words);
                    let sequence = sequence.split_whitespace();
                    let sequence = sequence.filter_map(MsgPart::named).collect();
                    chapters.push(Chapter::CutScene {
                        number: number as usize,
                        title,
                        sequence,
                    });
                }
                _ => {
                    let read = self.resources.open_binary(&filename);
                    let mut map = match read.and_then(|bytes| Map::from_bytes(bytes, &filename)) {
                        Ok(map) => map,
                        Err(e) => {
                            let what =
                                format!("{e}; it is not in the campaign, nor what comes after it");
                            lost.push(of(&filename, what));
                            break;
                        }
                    };
                    map.name = format!("{}/{number}", self.name);
                    chapters.push(Chapter::Mission {
                        number: number as usize,
                        map: map.into(),
                    });
                }
            }
        }
        // Files with a number that was passed, under another name.
        let last = i64::try_from(chapters.len()).unwrap_or(i64::MAX);
        for file in self.resources.filenames() {
            if let Some(number) = chapter_of(&file).filter(|n| *n <= last && !read.contains(&file))
            {
                let chapter = read.iter().find(|f| chapter_of(f) == Some(number));
                let why = match chapter {
                    Some(chapter) => format!("{chapter} is chapter {number}"),
                    None => format!("chapter {number} is {number}.txt or {number}.zip"),
                };
                lost.push(of(&file, format!("it is not in the campaign: {why}")));
            }
        }
        for folder in self.resources.dirnames() {
            if folder.parse::<u32>().is_ok() {
                let what = "it is not in the campaign: a chapter is a .txt or a .zip file, not a \
                            folder";
                lost.push(of(&folder, what.to_owned()));
            }
        }
        problems.extend(lost);
        (chapters, problems)
    }

    /// The name in `campaigns.ini`: the campaign's name with only letters,
    /// digits and underscores. That of a mod is `mod/campaign`, with each
    /// other byte as `%2D`, so that no two are the same.
    fn ini_id(&self) -> String {
        let is_kept = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let Some(of_mod) = &self.of_mod else {
            let name = self.name.chars();
            return name.map(|c| if is_kept(c) { c } else { '_' }).collect();
        };
        let id = |name: &str| -> String {
            let bytes = name.bytes().map(|b| match char::from(b) {
                c if is_kept(c) => c.to_string(),
                _ => format!("%{b:02X}"),
            });
            bytes.collect()
        };
        format!("{}/{}", id(of_mod), id(&self.name))
    }

    /// The value of `key` in the campaign's section of `ini`.
    fn ini_value(&self, ini: &Path, key: &str) -> Option<String> {
        let text = std::fs::read_to_string(ini).unwrap_or_default();
        read_ini(&text)
            .into_iter()
            .find(|(s, _)| *s == self.ini_id())
            .and_then(|(_, keys)| keys.into_iter().find(|(k, _)| k == key))
            .map(|(_, v)| v)
    }

    /// Sets `key` to `value` in the campaign's section of `ini`, keeping
    /// the rest of the file.
    fn set_ini_value(&self, ini: &Path, key: &str, value: String) -> std::io::Result<()> {
        let text = std::fs::read_to_string(ini).unwrap_or_default();
        let mut sections = read_ini(&text);
        let id = self.ini_id();
        let i = match sections.iter().position(|(s, _)| *s == id) {
            Some(i) => i,
            None => {
                sections.push((id, Vec::new()));
                sections.len() - 1
            }
        };
        let keys = &mut sections[i].1;
        match keys.iter_mut().find(|(k, _)| k == key) {
            Some(kv) => kv.1 = value,
            None => keys.push((key.into(), value)),
        }
        std::fs::write(ini, write_ini(&sections))
    }

    /// The number of the last chapter unlocked (0 at first).
    pub fn bookmark(&self, ini: &Path) -> usize {
        self.ini_value(ini, "chapter")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    fn set_bookmark(&self, ini: &Path, number: usize) -> std::io::Result<()> {
        self.set_ini_value(ini, "chapter", number.to_string())
    }

    /// The level of the computers of its missions: the normal level unless
    /// the player chose another.
    pub fn skill(&self, ini: &Path) -> Skill {
        self.ini_value(ini, "level")
            .and_then(|v| v.parse().ok())
            .and_then(Skill::from_number)
            .unwrap_or(Skill::NORMAL)
    }

    /// Chooses the level of the computers of its missions, from the next
    /// mission on.
    pub fn set_skill(&self, cx: &Client, skill: Skill) {
        let ini = cx.paths.campaigns_config();
        if let Err(e) = self.set_ini_value(&ini, "level", skill.number().to_string()) {
            cx.log
                .warning(format!("cannot write {}: {e}", ini.display()));
        }
    }

    /// The chapters up to the bookmark.
    pub fn available_chapters(&self, ini: &Path) -> &[Chapter] {
        let n = (self.bookmark(ini) + 1).min(self.chapters.len());
        &self.chapters[..n]
    }

    /// Unlocks the chapter after `number`, if `number` is the last one
    /// unlocked.
    pub fn unlock_next(&self, cx: &Client, number: usize) {
        let ini = cx.paths.campaigns_config();
        if self.bookmark(&ini) == number
            && number + 1 < self.chapters.len()
            && let Err(e) = self.set_bookmark(&ini, number + 1)
        {
            cx.log
                .warning(format!("cannot write {}: {e}", ini.display()));
        }
    }
}

/// The sections of an INI file as Python's `configparser` reads them, in
/// file order, with lower case keys.
fn read_ini(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name.to_owned(), Vec::new()));
        } else if let Some((k, v)) = line.split_once(['=', ':'])
            && let Some((_, keys)) = sections.last_mut()
        {
            keys.push((k.trim().to_lowercase(), v.trim().to_owned()));
        }
    }
    sections
}

/// The sections as `configparser` writes them.
fn write_ini(sections: &[(String, Vec<(String, String)>)]) -> String {
    let mut out = String::new();
    for (name, keys) in sections {
        out.push_str(&format!("[{name}]\n"));
        for (k, v) in keys {
            out.push_str(&format!("{k} = {v}\n"));
        }
        out.push('\n');
    }
    out
}

/// Plays a campaign with its mods and its resources: runs its chapter menu
/// once. The player's mods come back after it, unlike in the original. If it
/// leaves any out, that is said once, before the menu.
pub fn run_campaign(cx: &mut Client, campaign: Rc<Campaign>) -> Result<(), Exit> {
    let yours = cx.res.loaded_mod_names();
    cx.with_loaded(
        |res| res.enter_campaign(&campaign),
        |cx| {
            let stays = |m: &String| cx.res.has_loaded_mod(m);
            if !yours.iter().all(stays) {
                let told = match yours.iter().any(stays) {
                    true => Phrase::CampaignWithoutSomeOfYourMods,
                    false => Phrase::CampaignWithoutYourMods,
                };
                // A key pressed before it starts was not meant to cut it. One
                // that does cut it is left to the menu.
                cx.input.clear_keydowns();
                cx.voice.confirmation(&msg(told));
            }
            let mut menu = campaign_menu(cx, &campaign);
            loop {
                menu.run(cx)?;
                if menu.ended() {
                    return Ok(());
                }
                // The level changed: its choices say the new one.
                let new = campaign_menu(cx, &campaign);
                menu.update_menu(cx, new);
            }
        },
    )
}

/// Plays a chapter, then leaves the campaign's menu.
fn chapter_action(campaign: &Rc<Campaign>, number: usize) -> Action {
    let campaign = campaign.clone();
    Action::run(move |cx| run_chapter(cx, &campaign, number).map(|()| Flow::CloseMenu))
}

/// Plays a chapter from the menu after a mission, which is run once.
fn next_chapter_action(campaign: &Rc<Campaign>, number: usize) -> Action {
    let campaign = campaign.clone();
    Action::run(move |cx| run_chapter(cx, &campaign, number).map(|()| Flow::Stay))
}

/// The choices of the level of the campaign's computers, one for each level
/// it does not have: "set the computers, level 3, to level 2". The menu
/// stays open.
fn level_choices(menu: &mut Menu, campaign: &Rc<Campaign>, current: Skill) {
    for skill in Skill::ALL.into_iter().filter(|s| *s != current) {
        let label = [
            msg(Phrase::Set),
            msg(Phrase::TheComputers),
            comma(),
            msg(Phrase::Level),
            nb2msg(current.number().into()),
            comma(),
            msg(Phrase::SetTo),
            msg(Phrase::Level),
            nb2msg(skill.number().into()),
        ]
        .concat();
        let campaign = campaign.clone();
        let action = Action::run(move |cx| {
            campaign.set_skill(cx, skill);
            Ok(Flow::Stay)
        });
        menu.append(label, action, None);
    }
}

/// The menu of the chapters unlocked: "continue" with the last one, then
/// each chapter, then the level of the computers, then back.
fn campaign_menu(cx: &Client, campaign: &Rc<Campaign>) -> Menu {
    let ini = cx.paths.campaigns_config();
    let mut menu = Menu::new(cx.res.campaign_title(campaign), Vec::new());
    let available = campaign.available_chapters(&ini);
    if available.len() > 1 {
        let last = &available[available.len() - 1];
        menu.append(
            [msg(Phrase::Continue), last.title_or_number(&cx.res)].concat(),
            chapter_action(campaign, last.number()),
            None,
        );
    }
    for chapter in available {
        menu.append(
            chapter.numbered_title(&cx.res),
            chapter_action(campaign, chapter.number()),
            None,
        );
    }
    level_choices(&mut menu, campaign, campaign.skill(&ini));
    menu.append(msg(Phrase::Back), Action::CloseMenu, None);
    menu
}

/// Plays a chapter: a cut scene goes on to the next chapter; a mission
/// asks to continue after a victory, to restart after a defeat.
pub fn run_chapter(cx: &mut Client, campaign: &Rc<Campaign>, number: usize) -> Result<(), Exit> {
    let Some(chapter) = campaign.chapters.get(number) else {
        return Ok(());
    };
    let title = chapter.title_or_number(&cx.res);
    cx.voice.important(&title);
    match chapter {
        Chapter::CutScene { sequence, .. } => {
            cx.play_sequence(sequence);
            campaign.unlock_next(cx, number);
            if number + 1 < campaign.chapters.len() {
                run_chapter(cx, campaign, number + 1)?;
            }
        }
        Chapter::Mission { map, .. } => {
            let skill = campaign.skill(&cx.paths.campaigns_config());
            let game = Session::mission(cx, map.clone(), campaign, number, skill);
            play_mission(cx, campaign, number, game)?;
        }
    }
    Ok(())
}

/// Plays a mission of chapter `number`, then asks to continue after a
/// victory, which unlocks the next chapter, or to restart after a defeat.
fn play_mission(
    cx: &mut Client,
    campaign: &Rc<Campaign>,
    number: usize,
    mut game: Session,
) -> Result<(), Exit> {
    game.run(cx)?;
    if game.has_victory {
        campaign.unlock_next(cx, number);
        if number + 1 < campaign.chapters.len() {
            let mut menu = Menu::new(Vec::new(), Vec::new());
            menu.append(
                msg(Phrase::Continue),
                next_chapter_action(campaign, number + 1),
                None,
            );
            menu.append(msg(Phrase::Quit), Action::Nothing, None);
            menu.run(cx)?;
        }
    } else {
        let mut menu = Menu::new(Vec::new(), Vec::new());
        menu.append(
            msg(Phrase::Restart),
            next_chapter_action(campaign, number),
            None,
        );
        menu.append(msg(Phrase::Quit), Action::Nothing, None);
        menu.run(cx)?;
    }
    Ok(())
}

/// Plays on a mission saved in chapter `number` of `campaign`: switches
/// to the campaign's mods and resources, as [`run_campaign`] does, replays
/// the save, and plays it as the chapter's mission. A save of a mission
/// the campaign no longer has plays alone, on its own map.
pub fn resume_mission(
    cx: &mut Client,
    campaign: Rc<Campaign>,
    number: usize,
    saved: Saved,
) -> Result<(), Exit> {
    cx.with_loaded(
        |res| res.enter_campaign(&campaign),
        |cx| {
            let mission = matches!(campaign.chapters.get(number), Some(Chapter::Mission { .. }));
            let map = match campaign.chapters.get(number) {
                Some(Chapter::Mission { map, .. })
                    if map.definition == saved.record.setup().map =>
                {
                    Some(map.clone())
                }
                _ => crate::saves::load::map_of(&saved),
            };
            let Some(map) = map else {
                return crate::saves::load::cannot_load(cx);
            };
            let Some(game) = crate::saves::load::replayed(cx, SessionKind::Mission, map, saved)?
            else {
                return Ok(());
            };
            if mission {
                play_mission(cx, &campaign, number, game)
            } else {
                let mut game = game;
                game.run(cx)
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::imported_tests_dir;

    /// The bookmark of one is never that of another.
    #[test]
    fn each_campaign_of_a_mod_has_a_name_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let id = |of_mod: &str, name: &str| {
            let package = Package::from_path(dir.path()).unwrap();
            Campaign::in_mod(package, name, of_mod).ini_id()
        };
        assert_eq!(id("my_mod", "saga"), "my_mod/saga");
        assert_eq!(id("my-mod", "saga"), "my%2Dmod/saga");
        assert_eq!(id("my_mod", "saga.1"), "my_mod/saga%2E1");
    }

    #[test]
    fn the_lines_of_a_campaign_take_comments_and_the_last_of_each_counts() {
        let read = |text: &str| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("campaign.txt"), text).unwrap();
            let c = Campaign::new(Package::from_path(dir.path()).unwrap(), "saga");
            (c.title, c.mods)
        };
        let (title, mods) =
            read("; mine\ntitle prologue ; the start\nmods orc\n mods orc, my_mod\n");
        assert_eq!(title, [MsgPart::Name("prologue".into())]);
        assert_eq!(mods.as_deref(), Some("orc, my_mod"));
        // Without a title that can be said, it is called by its folder.
        for text in ["", "title\n", "title Capital\n"] {
            assert_eq!(
                read(text),
                (vec![MsgPart::literal("saga")], None),
                "{text:?}"
            );
        }
        assert_eq!(read("mods\n").1.as_deref(), Some(""));
        // A bad word of a story silences only itself.
        let dir = tempfile::tempdir().unwrap();
        let story = "cut_scene_chapter\nsequence prologue 1x \\\n 5 ; the end\n";
        std::fs::write(dir.path().join("0.txt"), story).unwrap();
        let c = Campaign::new(Package::from_path(dir.path()).unwrap(), "saga");
        let Chapter::CutScene { sequence, .. } = &c.chapters[0] else {
            panic!("a cut scene");
        };
        assert_eq!(
            sequence[..],
            [MsgPart::Name("prologue".into()), MsgPart::Count(5)]
        );
        assert_eq!(c.problems, []);
        // The name of a mod is the name of its folder, with its blanks.
        assert_eq!(read("mods  my  mod \n").1.as_deref(), Some("my  mod"));
    }

    #[test]
    fn the_bookmark_file_reads_and_writes_as_configparser_does() {
        let text = "[campaign1]\nchapter = 2\n\n[Other_one]\nChapter: 5\n";
        let sections = read_ini(text);
        assert_eq!(
            sections,
            vec![
                ("campaign1".into(), vec![("chapter".into(), "2".into())]),
                ("Other_one".into(), vec![("chapter".into(), "5".into())]),
            ]
        );
        assert_eq!(
            write_ini(&sections),
            "[campaign1]\nchapter = 2\n\n[Other_one]\nchapter = 5\n\n"
        );
    }

    #[test]
    fn the_level_is_normal_unless_one_was_chosen_and_is_kept_beside_the_bookmark() {
        let package = Package::from_path(&imported_tests_dir().join("single/campaign1")).unwrap();
        let c = Campaign::new(package, "campaign1");
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("campaigns.ini");
        let skill_in = |text: &str| {
            std::fs::write(&ini, text).unwrap();
            c.skill(&ini)
        };
        assert_eq!(c.skill(&ini), Skill::NORMAL, "no file");
        assert_eq!(skill_in("[campaign1]\nchapter = 2\n"), Skill::NORMAL);
        for bad in ["0", "5", "-1", "level 2", "", "99999999999999999999"] {
            let text = format!("[campaign1]\nlevel = {bad}\n");
            assert_eq!(skill_in(&text), Skill::NORMAL, "{bad:?}");
        }
        assert_eq!(skill_in("[other]\nlevel = 1\n"), Skill::NORMAL);
        assert_eq!(skill_in("[campaign1]\nLevel: 2\n"), Skill::Level2);
        assert_eq!(skill_in("[campaign1]\nlevel = 4\n"), Skill::Level4);
        // Writing the level keeps the bookmark and the other campaigns.
        std::fs::write(&ini, "[campaign1]\nchapter = 2\n\n[other]\nlevel = 1\n").unwrap();
        c.set_ini_value(&ini, "level", Skill::Level2.number().to_string())
            .unwrap();
        assert_eq!(c.skill(&ini), Skill::Level2);
        assert_eq!(c.bookmark(&ini), 2);
        assert_eq!(
            std::fs::read_to_string(&ini).unwrap(),
            "[campaign1]\nchapter = 2\nlevel = 2\n\n[other]\nlevel = 1\n\n"
        );
    }

    /// The importer rewrites a number to a name in the `title` and
    /// `sequence` lines of a cut scene, and the campaign reads names from
    /// them. Where the importer misses a word, a phrase stays a number and
    /// is said as a count; where it takes a word too many, a count becomes
    /// a name. Either way the two lists below differ.
    #[test]
    fn the_importer_and_the_campaign_agree_on_the_words_each_cut_scene_says() {
        let mut cut_scenes = 0;
        for entry in std::fs::read_dir(crate::testkit::game_root().join("single")).unwrap() {
            let dir = entry.unwrap().path();
            if !dir.is_dir() {
                continue;
            }
            let name = dir.file_name().unwrap().to_string_lossy().into_owned();
            let c = Campaign::new(Package::from_path(&dir).unwrap(), &name);
            for chapter in &c.chapters {
                let Chapter::CutScene {
                    number,
                    title,
                    sequence,
                } = chapter
                else {
                    continue;
                };
                let text = std::fs::read_to_string(dir.join(format!("{number}.txt"))).unwrap();
                let lines: Vec<&str> = text.split('\n').collect();
                // Each word with its line and the first word of that line;
                // the title first, as the campaign keeps it. A said line
                // continued with a backslash gets the wrong kind here: the
                // test then fails falsely, and never passes falsely.
                let mut importer: Vec<(usize, &str, MsgPart)> =
                    soundrts_import::words_a_map_says(&text)
                        .into_iter()
                        .map(|(line, word)| {
                            let first = lines[line - 1].split_whitespace().next().unwrap_or("");
                            let part = MsgPart::named(&word).unwrap_or(MsgPart::Literal(word));
                            (line, first, part)
                        })
                        .collect();
                importer.sort_by_key(|(_, kind, _)| *kind != "title");
                let campaign: Vec<(&str, MsgPart)> = title
                    .iter()
                    .map(|p| ("title", p.clone()))
                    .chain(sequence.iter().map(|p| ("sequence", p.clone())))
                    .collect();
                // Where the two lists first differ, in one sentence.
                let at = (0..importer.len().max(campaign.len())).find(|&i| {
                    importer.get(i).map(|(_, kind, part)| (*kind, part))
                        != campaign.get(i).map(|(kind, part)| (*kind, part))
                });
                if let Some(at) = at {
                    let importer_has = importer
                        .get(at)
                        .map_or("nothing more".to_owned(), |(line, kind, part)| {
                            format!("{part:?} in a {kind} line on line {line}")
                        });
                    let campaign_has = campaign
                        .get(at)
                        .map_or("nothing more".to_owned(), |(kind, part)| {
                            format!("{part:?} in a {kind} line")
                        });
                    panic!(
                        "{name}/{number}.txt: at said word {}, the importer has {importer_has}, and the campaign has {campaign_has}",
                        at + 1
                    );
                }
                cut_scenes += 1;
            }
        }
        // Chapter 0 of the campaign.
        assert_eq!(cut_scenes, 1, "cut scenes compared");
    }
}
