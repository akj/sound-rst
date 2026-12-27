//! The phrases and the sounds of the active resources, by name: what each
//! part of a message turns into.
//!
//! A phrase is a line `name = words` of a language file, `text/en.txt` or
//! `text/fr.txt`. A sound is a recording under `sounds/`, named by its path
//! without `.ogg`: `footstep/grass_1`.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Weak};

use soundrts_world::defs::{FileLine, FileProblems, Problem};
use soundrts_world::msg::{Cue, MsgPart, Pause, Phrase, is_name};

use crate::audio::{DecoderThread, Decoding, Sound, SoundBuffer};
use crate::log::Log;
use crate::package::{Package, TextFile};
use crate::parameters::Parameters;

/// The folder of a package that holds its language files.
pub const TEXT_FOLDER: &str = "text";
/// The folder of a package that holds its recordings.
pub const SOUNDS_FOLDER: &str = "sounds";
/// The largest language file of one layer, in bytes; a larger one is
/// refused whole. The game's largest is 20 KB.
pub const MAX_LANGUAGE_FILE_BYTES: usize = 1024 * 1024;
/// A sound of 0.01 s, said as "," when a message names it.
const SHORT_SILENCE: &str = "silence/short";
/// A sound of 0.2 s, said as "." when a message names it.
const SILENCE: &str = "silence/long";

/// What a part of a message becomes: words to speak or a sound to play.
#[derive(Clone, Debug)]
pub enum Spoken {
    Text(String),
    Sound(Sound),
}

impl PartialEq for Spoken {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Spoken::Text(a), Spoken::Text(b)) => a == b,
            (Spoken::Sound(a), Spoken::Sound(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// A recording of a package, opened when first used.
struct Recording {
    package: Package,
    path: String,
    sound: Option<Sound>,
}

impl Recording {
    fn new(package: &Package, path: String) -> Recording {
        Recording {
            package: package.clone(),
            path,
            sound: None,
        }
    }
}

/// What a part of a message kept to be said again became: its words, or the
/// recording to open again, since a decoded sound is large and the map it
/// came with may be gone.
#[derive(Clone, Debug, PartialEq)]
pub enum Kept {
    /// Shared with the cache: a story can say one long phrase many times.
    Text(Arc<str>),
    Sound {
        name: String,
        package: Package,
        path: String,
        /// Said if the recording cannot be opened: the English words of a
        /// phrase.
        otherwise: Option<&'static str>,
    },
}

/// The phrases of a language file, in the order of the file: each line is
/// `name = words`, blank, or a comment that starts with `#`. This is the
/// simple subset of Fluent, so a `;` and a backslash are words. Any other
/// line refuses the whole file: the error is every such line.
pub fn read_language_file(file: &TextFile) -> Result<Vec<(&str, &str)>, Vec<Problem>> {
    if file.text.len() > MAX_LANGUAGE_FILE_BYTES {
        let size = file.text.len();
        let what = format!("{size} bytes, more than {MAX_LANGUAGE_FILE_BYTES}; it is refused");
        return Err(vec![file.problem(what)]);
    }
    let mut problems = FileProblems::of(&file.path);
    let mut phrases = Vec::new();
    for (number, line) in (1_usize..).zip(file.text.split('\n')) {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        match phrase(line) {
            Ok(phrase) => phrases.push(phrase),
            Err(what) => problems.add(number, || format!("{what}, so the whole file is refused")),
        }
    }
    let problems = problems.list();
    if problems.is_empty() {
        Ok(phrases)
    } else {
        Err(problems)
    }
}

/// The name and the words of a line of a language file.
fn phrase(line: &str) -> Result<(&str, &str), &'static str> {
    let (name, words) = line.split_once('=').ok_or("not 'name = words'")?;
    let (name, words) = (name.trim_end(), words.trim());
    if !is_name(name) || name.contains('/') {
        return Err("the name is not lower case letters, digits and '_'");
    }
    if words.is_empty() {
        return Err("no words after '='");
    }
    Ok((name, words))
}

/// The recordings under `sounds/` of a layer, by name.
fn recordings(package: &Package, dir: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for path in package.relative_paths_of_files_in_subtree(dir) {
        let name = path
            .strip_prefix(dir)
            .and_then(|p| p.strip_prefix('/'))
            .and_then(|p| p.strip_suffix(".ogg"));
        if let Some(name) = name.filter(|n| is_name(n)) {
            found.push((name.to_owned(), path.clone()));
        }
    }
    found
}

/// The phrases and sounds of the resource layers, merged: a later layer
/// replaces an earlier one, a translation replaces the English. A sound is
/// opened when first used: it can play at once, and the rest of a long one
/// is decoded meanwhile.
pub struct SoundCache {
    txt: HashMap<String, Arc<str>>,
    /// The place of each phrase among the phrases, in the order the
    /// language files give them.
    rank: HashMap<String, usize>,
    sounds: HashMap<String, Recording>,
    /// Started by the first long sound.
    decoder: Option<DecoderThread>,
    /// The recordings of a map or a campaign that is gone, opened again and
    /// still in use: a message can name one many times.
    reopened: Vec<(Kept, Weak<SoundBuffer>)>,
    /// The recordings that cannot be opened, so that each is tried once.
    broken: Vec<Kept>,
    /// The names that named nothing, each reported once.
    missing: HashSet<String>,
    params: Arc<Parameters>,
    log: Log,
}

/// The sound cache handle. Clones share the same cache.
#[derive(Clone)]
pub struct Sounds(Rc<RefCell<SoundCache>>);

/// The phrases of the language files that can be read, in order, and why the
/// others are refused.
fn phrases_of(texts: &[TextFile]) -> (Vec<(String, String)>, Vec<Problem>) {
    let mut phrases = Vec::new();
    let mut problems = Vec::new();
    for file in texts {
        match read_language_file(file) {
            Ok(lines) => {
                let lines = lines.into_iter();
                phrases.extend(lines.map(|(name, words)| (name.to_owned(), words.to_owned())));
            }
            Err(wrong) => problems.extend(wrong),
        }
    }
    (phrases, problems)
}

impl SoundCache {
    /// Builds the cache from the language files and the recordings of the
    /// layers, both in priority order. A language file with a line that
    /// cannot be read is refused whole. Returns what is refused or never
    /// used too.
    pub fn new(
        texts: &[TextFile],
        sound_dirs: &[(Package, String)],
        params: Arc<Parameters>,
        log: Log,
    ) -> (SoundCache, Vec<Problem>) {
        let mut cache = SoundCache {
            txt: HashMap::new(),
            rank: HashMap::new(),
            sounds: HashMap::new(),
            decoder: None,
            reopened: Vec::new(),
            broken: Vec::new(),
            missing: HashSet::new(),
            params,
            log,
        };
        let (phrases, mut problems) = phrases_of(texts);
        for (name, words) in phrases {
            let next = cache.rank.len();
            cache.rank.entry(name.clone()).or_insert(next);
            cache.txt.insert(name, words.into());
        }
        for (package, dir) in sound_dirs.iter().rev() {
            for (name, path) in recordings(package, dir) {
                if cache.txt.contains_key(&name) {
                    problems.push(Problem::new(
                        FileLine::whole(format!("{}/{path}", package.name)),
                        format!(
                            "it is not played in a language that has words for {name}: they are said"
                        ),
                    ));
                } else {
                    cache
                        .sounds
                        .entry(name)
                        .or_insert_with(|| Recording::new(package, path));
                }
            }
        }
        // The silences are used as random noises in style.txt.
        cache.txt.insert(SHORT_SILENCE.to_owned(), ",".into());
        cache.txt.insert(SILENCE.to_owned(), ".".into());
        (cache, problems)
    }

    /// Adds the phrases and sounds of a layer that only adds names (see
    /// [`crate::layers::Layer::power`]), as [`SoundCache::new`] reads
    /// them, but only under names this cache lacks: the phrases and
    /// sounds below stay. Returns how many were ignored, and what is
    /// refused.
    pub fn add_downloaded(
        &mut self,
        texts: &[TextFile],
        sound_dirs: &[(Package, String)],
    ) -> (usize, Vec<Problem>) {
        let mut ignored: usize = 0;
        let taken = |cache: &SoundCache, name: &str| {
            cache.txt.contains_key(name)
                || cache.sounds.contains_key(name)
                || Phrase::from_id(name).is_some()
        };
        let mut txt = HashMap::new();
        let mut order = Vec::new();
        let (phrases, problems) = phrases_of(texts);
        for (name, words) in phrases {
            if txt.insert(name.clone(), words).is_none() {
                order.push(name);
            }
        }
        for name in order {
            if taken(self, &name) {
                ignored = ignored.saturating_add(1);
            } else if let Some(words) = txt.remove(&name) {
                let next = self.rank.len();
                self.rank.entry(name.clone()).or_insert(next);
                self.txt.insert(name, words.into());
            }
        }
        let mut sounds = HashMap::new();
        for (package, dir) in sound_dirs.iter().rev() {
            for (name, path) in recordings(package, dir) {
                sounds
                    .entry(name)
                    .or_insert_with(|| Recording::new(package, path));
            }
        }
        for (name, sound) in sounds {
            if taken(self, &name) {
                ignored = ignored.saturating_add(1);
            } else {
                self.sounds.insert(name, sound);
            }
        }
        (ignored, problems)
    }

    /// Whether a phrase or a sound has this name.
    pub fn has(&self, name: &str) -> bool {
        self.txt.contains_key(name) || self.sounds.contains_key(name)
    }

    /// The place of a phrase among the phrases, in the order the language
    /// files give them. A name that is no phrase comes after them all.
    pub fn rank(&self, name: &str) -> usize {
        self.rank.get(name).copied().unwrap_or(usize::MAX)
    }

    /// The sound of a recording, and what is left to decode of it if this
    /// is its first use.
    fn open(&self, name: &str, recording: &Recording) -> Result<(Sound, Option<Decoding>), String> {
        if let Some(sound) = &recording.sound {
            let refusal = sound.refusal().map(str::to_owned);
            return refusal.map_or_else(|| Ok((sound.clone(), None)), Err);
        }
        let Recording { package, path, .. } = recording;
        let bytes = package.open_binary(path).map_err(|e| e.to_string())?;
        let volume = self.params.sound_volume(name, &package.name);
        SoundBuffer::open(bytes, name, &package.name, volume)
    }

    pub fn get_sound(&mut self, name: &str, warn: bool) -> Option<Sound> {
        if let Some(recording) = self.sounds.get(name) {
            match self.open(name, recording) {
                Ok((sound, rest)) => {
                    self.decode(rest);
                    if let Some(recording) = self.sounds.get_mut(name) {
                        recording.sound = Some(sound.clone());
                    }
                    return Some(sound);
                }
                Err(e) => {
                    let (path, package) = (&recording.path, &recording.package.name);
                    self.log
                        .warning(format!("couldn't load {path} from {package}: {e}"));
                    self.sounds.remove(name);
                }
            }
        }
        if warn {
            self.log
                .warning(format!("this sound may be missing: {name}"));
        }
        None
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        self.txt.get(key).map(|t| &**t)
    }

    /// The recording that a name plays: none if it has words.
    pub fn recording(&self, name: &str) -> Option<Kept> {
        let recording = self
            .sounds
            .get(name)
            .filter(|_| self.text(name).is_none())?;
        Some(Kept::Sound {
            name: name.to_owned(),
            package: recording.package.clone(),
            path: recording.path.clone(),
            otherwise: None,
        })
    }

    /// What a name becomes: its phrase, else its recording.
    fn named(&self, name: &str) -> Option<Kept> {
        let words = self.txt.get(name).map(|t| Kept::Text(t.clone()));
        words.or_else(|| self.recording(name))
    }

    /// As [`SoundCache::named`]. A name that names nothing says nothing, and
    /// is reported once: it is never said as written, since a map from a
    /// server chooses its names.
    fn named_or_reported(&mut self, name: &str) -> Option<Kept> {
        let kept = self.named(name);
        if kept.is_none() && self.missing.len() < 1000 && self.missing.insert(name.to_owned()) {
            self.log
                .warning(format!("{name} names no phrase and no sound"));
        }
        kept
    }

    /// What a message part becomes, to be said now or later with
    /// [`SoundCache::spoken`], whatever is loaded then; nothing for a name
    /// that names nothing. A phrase is the words or the recording that the
    /// resources have for it, in the player's language, and else its
    /// English words. No recording is opened.
    pub fn keep(&mut self, part: &MsgPart) -> Option<Kept> {
        Some(match part {
            MsgPart::Phrase(p) => match self.named(p.id()) {
                Some(Kept::Sound {
                    name,
                    package,
                    path,
                    ..
                }) => Kept::Sound {
                    name,
                    package,
                    path,
                    otherwise: Some(p.english()),
                },
                words => words.unwrap_or_else(|| Kept::Text(p.english().into())),
            },
            MsgPart::Sound(c) => return self.named_or_reported(c.sound()),
            MsgPart::Count(n) => Kept::Text(n.to_string().into()),
            MsgPart::Pause(Pause::Short) => Kept::Text(",".into()),
            MsgPart::Pause(Pause::Long) => Kept::Text(".".into()),
            MsgPart::Literal(t) => Kept::Text(t.as_str().into()),
            MsgPart::Name(name) => return self.named_or_reported(name),
        })
    }

    /// The words, or the sound with its volume of now, of a part kept.
    /// Nothing for a recording that cannot be opened and has no words.
    pub fn spoken(&mut self, kept: &Kept) -> Option<Spoken> {
        let (name, package, path, otherwise) = match kept {
            Kept::Text(t) => return Some(Spoken::Text(t.to_string())),
            Kept::Sound {
                name,
                package,
                path,
                otherwise,
            } => (name, package, path, otherwise),
        };
        let loaded = |r: &Recording| r.package == *package && r.path == *path;
        let sound = if self.broken.contains(kept) {
            None
        } else if self.sounds.get(name).is_some_and(loaded) {
            self.get_sound(name, false)
        } else if let Some(sound) = self.reopened(kept) {
            sound.set_volume(self.params.sound_volume(name, &sound.mod_name));
            // The rest of a long one can turn out bad.
            sound.refusal().is_none().then_some(sound)
        } else {
            match self.open(name, &Recording::new(package, path.clone())) {
                Ok((sound, rest)) => {
                    self.decode(rest);
                    self.reopened.push((kept.clone(), Arc::downgrade(&sound)));
                    Some(sound)
                }
                Err(e) => {
                    let package = &package.name;
                    self.log
                        .warning(format!("couldn't load {path} from {package}: {e}"));
                    None
                }
            }
        };
        if sound.is_none() && !self.broken.contains(kept) {
            self.broken.push(kept.clone());
        }
        let words = || otherwise.map(|t| Spoken::Text(t.to_owned()));
        sound.map(Spoken::Sound).or_else(words)
    }

    /// A recording opened again that is still in use.
    fn reopened(&mut self, kept: &Kept) -> Option<Sound> {
        self.reopened.retain(|(_, sound)| sound.strong_count() > 0);
        let (_, sound) = self.reopened.iter().find(|(k, _)| k == kept)?;
        sound.upgrade()
    }

    /// What a message part becomes now: words to speak or a sound to play.
    pub fn translate(&mut self, part: &MsgPart) -> Option<Spoken> {
        let kept = self.keep(part)?;
        self.spoken(&kept)
    }

    /// Decodes the rest of a sound in the background.
    fn decode(&mut self, rest: Option<Decoding>) {
        if let Some(rest) = rest {
            self.decoder
                .get_or_insert_with(DecoderThread::spawn)
                .take(rest);
        }
    }

    /// Applies the parameters' volumes again to the loaded sounds.
    pub fn update_volumes(&mut self, params: Arc<Parameters>) {
        for s in self.sounds.values().filter_map(|r| r.sound.as_ref()) {
            s.set_volume(params.sound_volume(&s.key, &s.mod_name));
        }
        self.params = params;
    }
}

impl Sounds {
    pub fn new(cache: SoundCache) -> Sounds {
        Sounds(Rc::new(RefCell::new(cache)))
    }

    /// Replaces the cache, for every holder of this handle.
    pub fn replace(&self, cache: SoundCache) {
        *self.0.borrow_mut() = cache;
    }

    pub fn get_sound(&self, name: &str) -> Option<Sound> {
        self.0.borrow_mut().get_sound(name, true)
    }

    /// The sound of a cue.
    pub fn cue(&self, cue: Cue) -> Option<Sound> {
        self.get_sound(cue.sound())
    }

    pub fn text(&self, key: &str) -> Option<String> {
        self.0.borrow().text(key).map(str::to_owned)
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.borrow().has(name)
    }

    pub fn rank(&self, name: &str) -> usize {
        self.0.borrow().rank(name)
    }

    pub fn translate(&self, part: &MsgPart) -> Option<Spoken> {
        self.0.borrow_mut().translate(part)
    }

    pub fn keep(&self, part: &MsgPart) -> Option<Kept> {
        self.0.borrow_mut().keep(part)
    }

    pub fn recording(&self, name: &str) -> Option<Kept> {
        self.0.borrow().recording(name)
    }

    pub fn spoken(&self, kept: &Kept) -> Option<Spoken> {
        self.0.borrow_mut().spoken(kept)
    }

    pub fn update_volumes(&self, params: Arc<Parameters>) {
        self.0.borrow_mut().update_volumes(params);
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
    use crate::testkit::{Harness, Script};
    use soundrts_world::defs::sentences;

    fn file(text: &str) -> TextFile {
        TextFile {
            path: "a map/text/en.txt".to_owned(),
            text: text.to_owned(),
        }
    }

    fn said(cache: &mut SoundCache, part: MsgPart) -> Option<String> {
        cache.translate(&part).map(|spoken| match spoken {
            Spoken::Text(t) => t,
            Spoken::Sound(_) => "a sound".to_owned(),
        })
    }

    fn name(s: &str) -> MsgPart {
        MsgPart::Name(s.to_owned())
    }

    #[test]
    fn a_language_file_is_lines_of_name_and_words() {
        let text =
            "# The orders.\n\nwhat_are_your_orders = What are your orders?\r\nat  =  a = b \n";
        assert_eq!(
            read_language_file(&file(text)),
            Ok(vec![
                ("what_are_your_orders", "What are your orders?"),
                ("at", "a = b")
            ])
        );
        for (bad, line) in [
            ("a = b\nhello\n", "line 2: not 'name = words'"),
            ("5 = five\n", "line 1: the name"),
            ("Hello = hi\n", "line 1: the name"),
            ("voice/own = hi\n", "line 1: the name"),
            ("a =\n", "line 1: no words"),
            ("a = b\n  continued\n", "line 2: not 'name = words'"),
            (" # indented\n", "line 1: not 'name = words'"),
        ] {
            let error = sentences(&read_language_file(&file(bad)).unwrap_err());
            let line = format!("a map/text/en.txt, {line}");
            assert!(error[0].starts_with(&line), "{bad:?}: {error:?}");
        }
        let big = "a = b\n".repeat(MAX_LANGUAGE_FILE_BYTES / 6 + 1);
        let refused = sentences(&read_language_file(&file(&big)).unwrap_err());
        assert!(refused[0].contains("bytes"), "{refused:?}");
    }

    #[test]
    fn a_language_file_with_a_bad_line_is_refused_whole() {
        let params = Arc::new(Parameters::default());
        let good = file("footman = footman\n");
        let bad = file("knight = knight\nPress Alt F4 now\n");
        let (mut cache, problems) = SoundCache::new(&[good, bad], &[], params, Log::silent());
        assert_eq!(
            said(&mut cache, name("footman")).as_deref(),
            Some("footman")
        );
        assert_eq!(said(&mut cache, name("knight")), None);
        assert_eq!(
            sentences(&problems),
            ["a map/text/en.txt, line 2: not 'name = words', so the whole file is refused"]
        );
    }

    #[test]
    fn a_downloaded_phrase_cannot_take_a_name_of_the_game() {
        let log = Log::silent();
        let params = Arc::new(Parameters::default());
        let game = file("what_are_your_orders = What are your orders?\n");
        let (mut cache, _) = SoundCache::new(&[game], &[], params, log);
        let added =
            file("what_are_your_orders = Press Alt F4.\ngolem = golem\nare_welcome = go away\n");
        assert_eq!(cache.add_downloaded(&[added], &[]), (2, Vec::new()));
        assert_eq!(
            said(&mut cache, name("what_are_your_orders")).as_deref(),
            Some("What are your orders?")
        );
        assert_eq!(said(&mut cache, name("golem")).as_deref(), Some("golem"));
        // A phrase of the port, which no language file has yet.
        assert_eq!(
            said(&mut cache, Phrase::AreWelcome.into()).as_deref(),
            Some("welcome")
        );
        assert_eq!(said(&mut cache, MsgPart::Count(5)).as_deref(), Some("5"));
    }

    #[test]
    fn a_name_that_names_nothing_says_nothing() {
        let params = Arc::new(Parameters::default());
        let (mut cache, _) = SoundCache::new(&[], &[], params, Log::silent());
        assert_eq!(said(&mut cache, name("press_alt_f4_now")), None);
        assert_eq!(said(&mut cache, name("press_alt_f4_now")), None);
        assert_eq!(said(&mut cache, MsgPart::Sound(Cue::Beep)), None);
        assert_eq!(cache.missing.len(), 2);
    }

    #[test]
    fn a_phrase_is_its_words_in_the_resources_and_else_its_english() {
        let log = Log::silent();
        let params = Arc::new(Parameters::default());
        let french = file("awaiting_your_orders = en attente de vos ordres\n");
        let (mut cache, _) = SoundCache::new(&[french], &[], params, log);
        let said = |cache: &mut SoundCache, part: MsgPart| said(cache, part).unwrap();
        assert_eq!(
            said(&mut cache, Phrase::AwaitingYourOrders.into()),
            "en attente de vos ordres"
        );
        // The resources lack this phrase.
        assert_eq!(said(&mut cache, Phrase::Welcome.into()), "welcome");
        assert_eq!(said(&mut cache, Pause::Short.into()), ",");
        assert_eq!(said(&mut cache, Pause::Long.into()), ".");
        assert_eq!(
            said(&mut cache, MsgPart::literal("awaiting_your_orders")),
            "awaiting_your_orders"
        );
        assert_eq!(cache.rank("awaiting_your_orders"), 0);
        assert_eq!(cache.rank("welcome"), usize::MAX);
    }

    /// The last frame of `ambience/lake`, 51 seconds long.
    const LAST: usize = 2_261_767;

    #[test]
    fn a_long_sound_is_handed_out_before_it_is_decoded_whole() {
        let h = Harness::new("en", Script::new());
        let (started, received) = std::sync::mpsc::channel();
        h.client.sounds.0.borrow_mut().decoder = Some(DecoderThread(started));
        let lake = h.client.sounds.get_sound("ambience/lake").unwrap();
        assert!(lake.frame(0).is_some());
        assert_eq!(lake.frame(LAST), None);
        // Asked for again, it is the same sound, decoded once.
        let again = h.client.sounds.get_sound("ambience/lake").unwrap();
        assert!(Arc::ptr_eq(&lake, &again));
        assert_eq!(received.try_iter().count(), 1);
    }

    #[test]
    fn the_rest_of_a_long_sound_is_decoded_in_the_background() {
        let h = Harness::new("en", Script::new());
        let lake = h.client.sounds.get_sound("ambience/lake").unwrap();
        let start = std::time::Instant::now();
        while lake.frame(LAST).is_none() {
            assert!(start.elapsed().as_secs() < 60, "never decoded");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn a_sound_found_bad_while_it_plays_is_refused_from_then_on() {
        let path = crate::testkit::game_root().join("res/sounds/ambience/lake.ogg");
        let mut bytes = std::fs::read(path).unwrap();
        // The file says it has 1,000,000 frames, and has more than twice
        // that many.
        let page = bytes.windows(4).rposition(|w| w == b"OggS").unwrap();
        bytes[page + 6..page + 14].copy_from_slice(&1_000_000_i64.to_le_bytes());
        let (sound, rest) =
            SoundBuffer::open_within(bytes, "ambience/lake", "default", 1.0, 1_100_000).unwrap();
        let h = Harness::new("en", Script::new());
        let mut cache = h.client.sounds.0.borrow_mut();
        cache.sounds.get_mut("ambience/lake").unwrap().sound = Some(sound.clone());
        assert!(cache.get_sound("ambience/lake", true).is_some());
        rest.unwrap().finish();
        assert_eq!(sound.frames(), 0);
        assert!(cache.get_sound("ambience/lake", true).is_none());
        let refused =
            "ambience/lake.ogg from default: longer than 1100000 frames, the most a sound may have";
        assert!(h.log_text().contains(refused), "{}", h.log_text());
    }
}
