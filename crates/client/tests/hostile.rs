//! Hostile interface files and hostile games on a server.
//!
//! Every style, key bindings and language file of the game, its mods and
//! its campaigns is changed at random many times over,
//! and each changed text must be read without a panic within
//! [`CASE_BOUND`]: as an installed layer, then as the layer of a map that
//! came from a server.
//!
//! The frames a server sends a seat during a real game are changed at
//! random, and put out of order, and the game interface must take each
//! stream without a panic: it plays on, or ends the game, says why, and
//! leaves it.
//!
//! The changes come from a fixed seed, so a failure reproduces: the message
//! gives the file or frame, the case and the start of what changed. The
//! cases run on a stack of 1 MiB, the size of a Windows program's main
//! thread.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use soundrts::bindings::{BindingError, Bindings, Chord};
use soundrts::clock::Clock;
use soundrts::input::{Key, Mods};
use soundrts::log::Log;
use soundrts::mapfile::Map;
use soundrts::multiplayer::play_on;
use soundrts::net::lobby::MAX_LOBBY_ROOMS;
use soundrts::package::TextFile;
use soundrts::parameters::Parameters;
use soundrts::sound_cache::{SoundCache, read_language_file};
use soundrts::style::Style;
use soundrts::testkit::{
    FakeServer, FakeStream, Harness, Script, TestGame, game_root, slot, snapshot,
};
use soundrts_protocol::game::{RulesHash, SeatFrame, encode_frame};
use soundrts_protocol::{
    ClockChange, Computer, Login, MapFileName, MapInfo, RoomId, RoomSummary, SeatChange, ServerMsg,
    Skill, SlotPlayer, Speed,
};
use soundrts_world::msg::MsgPart;
use soundrts_world::player::{Objective, StatEvent, StatTarget};
use soundrts_world::{EntityId, Event, KnownEntity, Place, TurnChange, TurnMessage};

/// The longest one case may take: reading the changed text as an installed
/// layer and as a downloaded one, then looking up what the game looks up.
/// The original's files take a few milliseconds in a debug build.
const CASE_BOUND: Duration = Duration::from_secs(2);

/// Changed texts per file. With the 47 files, 3760 cases.
const CASES_PER_FILE: u64 = 80;

const SEED: u64 = 0x50_756e_6453;

/// SplitMix64: small, and the same on every machine.
struct Rng(u64);

impl Rng {
    fn new(file: u64, case: u64) -> Rng {
        let mut r = Rng(SEED ^ file.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        r.0 ^= r.next().wrapping_add(case);
        r
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number from 0 to `n - 1`, or 0 when `n` is 0.
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    fn pick<'a>(&mut self, items: &'a [&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

/// A word chosen to break a reader of these files.
fn hostile_word(r: &mut Rng) -> String {
    match r.below(11) {
        0 => "9".repeat(1 + r.below(400)),
        1 => r
            .pick(&[
                "-1",
                "0",
                "1e308",
                "nan",
                "inf",
                "-0",
                "99999999999999999999",
            ])
            .to_owned(),
        2 => r
            .pick(&[
                "é",
                "日本",
                "\u{202e}",
                "1é",
                "a_level_é",
                "_level_",
                "x_level_",
                "\u{0}",
            ])
            .to_owned(),
        3 => r
            .pick(&[
                "if_me", "else", "ambient", "loop", "repeat", "is_a", "def", "clear",
            ])
            .to_owned(),
        4 => r
            .pick(&[
                "#define", ":", "::", "CTRL", "ALT", "SHIFT", "WIN", "F13", "KP0",
            ])
            .to_owned(),
        5 => r
            .pick(&["\\", ";", "\r", "\u{feff}", "\t", "  "])
            .to_owned(),
        6 => format!("Z{}", r.below(8)),
        7 => r
            .pick(&["footman", "peasant", "parameters", "unit", "a", "b"])
            .to_owned(),
        8 => "x ".repeat(1 + r.below(3000)),
        9 => format!(
            "{}_level_{}",
            r.pick(&["attack_hit", "title", "noise"]),
            r.below(12)
        ),
        _ => format!("{}", r.below(100_000)),
    }
}

/// Changes the text one to three times.
fn mutate(text: &str, r: &mut Rng) -> String {
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    for _ in 0..1 + r.below(3) {
        let n = lines.len();
        let i = r.below(n);
        let j = r.below(n);
        match r.below(14) {
            0 if n > 0 => {
                lines.remove(i);
            }
            1 if n > 0 => {
                let l = lines[i].clone();
                lines.insert(j, l);
            }
            2 if n > 0 => lines.swap(i, j),
            3..=5 if n > 0 => {
                let mut words: Vec<String> =
                    lines[i].split_whitespace().map(str::to_owned).collect();
                let k = r.below(words.len());
                let m = r.below(words.len());
                match r.below(5) {
                    0 if !words.is_empty() => {
                        words.remove(k);
                    }
                    1 if !words.is_empty() => {
                        let w = words[k].clone();
                        words.insert(m, w);
                    }
                    2 if !words.is_empty() => words.swap(k, m),
                    3 if !words.is_empty() => words[k] = hostile_word(r),
                    _ => words.insert(k, hostile_word(r)),
                }
                lines[i] = words.join(" ");
            }
            6 if n > 0 => {
                // A line, or its first word, repeated many times.
                let count = 1 + r.below(2000);
                if r.below(2) == 0 {
                    let first = lines[i].split_whitespace().next().unwrap_or("def");
                    lines.insert(j, vec![first; count].join(" "));
                } else {
                    let l = lines[i].clone();
                    for _ in 0..count {
                        lines.insert(j, l.clone());
                    }
                }
            }
            7 => {
                // Definitions that double: each name twice the last.
                let depth = 1 + r.below(64);
                lines.insert(j, "#define Z0 x x".to_owned());
                for d in 1..depth {
                    lines.insert(j + d, format!("#define Z{d} Z{} Z{}", d - 1, d - 1));
                }
                lines.insert(j + depth, format!("a: z Z{}", depth - 1));
            }
            8 => {
                // A chain or a web of parents.
                let count = 1 + r.below(300);
                let parents = 1 + r.below(12);
                for d in 0..count {
                    let is_a: Vec<String> = (0..parents)
                        .map(|_| format!("o{}", r.below(count + 1)))
                        .collect();
                    lines.insert(j, format!("def o{d}\nis_a {}\nt{d} 1", is_a.join(" ")));
                }
            }
            9 if n > 0 => {
                let l = lines[i].clone();
                lines[i] = format!("{l} \\");
            }
            10 if n > 0 => {
                // Cut a line at any byte, even inside a character.
                let bytes = lines[i].as_bytes();
                let cut = r.below(bytes.len() + 1);
                lines[i] = String::from_utf8_lossy(&bytes[..cut]).into_owned();
            }
            11 => {
                let w = r.pick(&["is_a", "noise", "noise_when_moving", "title", "alert"]);
                lines.insert(j, format!("{w} {}", hostile_word(r)));
            }
            12 => lines.insert(j, format!("{} {}", r.below(100_000), hostile_word(r))),
            _ => lines.insert(j, hostile_word(r)),
        }
    }
    lines.join(if r.below(10) == 0 { "\r\n" } else { "\n" })
}

/// What kind of interface file a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Style,
    Bindings,
    Translation,
}

/// The files changed, in a fixed order.
fn files() -> Vec<(PathBuf, Kind)> {
    let root = game_root();
    let mut found = Vec::new();
    let mut dirs = vec![root.join("res"), root.join("mods"), root.join("single")];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = e.path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let folder = path.parent().and_then(Path::file_name);
            let folder = folder.map(|d| d.to_string_lossy().into_owned());
            let name = path.file_name().and_then(|n| n.to_str());
            let kind = match (folder.as_deref(), name) {
                (Some("ui"), Some("style.txt")) => Kind::Style,
                (Some("ui"), Some("bindings.txt")) => Kind::Bindings,
                (Some("text"), Some(_)) => Kind::Translation,
                _ => continue,
            };
            found.push((path, kind));
        }
    }
    found.sort();
    found
}

/// Reads any name as a command.
fn any(name: &str, args: Vec<String>) -> Result<(String, Vec<String>), BindingError> {
    Ok((name.to_owned(), args))
}

/// Reads `text` as the game would, as an installed layer over `base`
/// (the game's own text of that kind), then as a downloaded map's.
fn read(kind: Kind, base: &str, text: &str) {
    let log = Log::silent();
    match kind {
        Kind::Style => {
            let file = |text: &str| TextFile {
                path: "ui/style.txt".to_owned(),
                text: text.to_owned(),
            };
            // Some names exist and some do not.
            let exists = |name: &str| !name.len().is_multiple_of(3);
            let mut style = Style::default();
            style.load(&[file(base), file(text)], &exists);
            look_up(&style);
            let mut style = Style::default();
            style.load(&[file(base)], &exists);
            style.add_downloaded(&[file(text)], &exists);
            look_up(&style);
        }
        Kind::Bindings => {
            let file = |text: &str| TextFile {
                path: "ui/bindings.txt".to_owned(),
                text: text.to_owned(),
            };
            let mut b = Bindings::new();
            b.load(&[file(base), file(text)], &any);
            for chord in ["a", "SHIFT z", "CTRL SHIFT F2", "ALT F4"] {
                if let Ok(c) = Chord::parse(chord) {
                    let _ = b.get(&c);
                }
            }
            assert!(b.len() < 100_000);
        }
        Kind::Translation => {
            let file = |text: &str| TextFile {
                path: "text/en.txt".to_owned(),
                text: text.to_owned(),
            };
            let _ = read_language_file(&file(text));
            let params = Arc::new(Parameters::default());
            let (mut cache, _) =
                SoundCache::new(&[file(base), file(text)], &[], params.clone(), log.clone());
            translate(&mut cache);
            let (mut cache, _) = SoundCache::new(&[file(base)], &[], params, log);
            cache.add_downloaded(&[file(text)], &[]);
            translate(&mut cache);
        }
    }
}

fn look_up(style: &Style) {
    for (name, object) in style.objects().take(300) {
        assert_eq!(style.get(name), object);
        let _ = (object.title_msg(), object.title_names());
        let _ = (object.attack_hit_at(2), object.attack_hit_at(10));
        let _ = object.refusal_msg(&soundrts_world::events::Reason::NotEnoughResource(3));
        let _ = object.resource_title_msg(0);
        let _ = soundrts::style::mine(&object.alert);
    }
    let _ = style.get("é_level_1").title_msg();
}

fn translate(cache: &mut SoundCache) {
    for key in [
        "0",
        "5",
        "9000",
        "1001",
        "999999999999",
        "18446744073709551616",
        "é",
        "../../secret",
        "what_are_your_orders",
    ] {
        let _ = cache.translate(&MsgPart::Name(key.to_owned()));
    }
}

/// A language file in the player's folder that cannot be read is refused
/// whole, with its line in the log, and the game says its own words.
#[test]
fn a_hostile_language_file_in_the_players_folder_is_refused() {
    let user_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(user_dir.path().join("text")).unwrap();
    let mut bad = b"single_player = Partie solo,\n".to_vec();
    bad.extend_from_slice(&[0xff, 0xfe, 0x00, b'\n']);
    bad.extend_from_slice(b"../../evil = x\n");
    std::fs::write(user_dir.path().join("text/fr.txt"), bad).unwrap();
    let script = Script::new().at(5.0).tap(soundrts::input::Key::Down);
    let mut h = Harness::with_player_folder("fr", script, Default::default(), user_dir);
    let _ = soundrts::mainmenu::main_menu(&mut h.client);
    assert_eq!(
        h.spoken()[1],
        "Un seul joueur, , jouer seul sur votre ordinateur"
    );
    let log = h.log_text();
    assert!(
        log.contains("text/fr.txt, line 2: not 'name = words'"),
        "{log}"
    );
}

#[test]
fn hostile_interface_files_are_read_without_a_panic() {
    let files = files();
    assert_eq!(files.len(), 47, "{files:#?}");
    let root = game_root();
    let base = |name: &str| std::fs::read_to_string(root.join("res").join(name)).unwrap();
    let bases = [
        base("ui/style.txt"),
        base("ui/bindings.txt"),
        base("text/en.txt"),
    ];
    let worker = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            let mut failures = Vec::new();
            let mut slowest = Duration::ZERO;
            for (f, (path, kind)) in files.iter().enumerate() {
                let original = std::fs::read_to_string(path).unwrap();
                let base = match kind {
                    Kind::Style => &bases[0],
                    Kind::Bindings => &bases[1],
                    Kind::Translation => &bases[2],
                };
                for case in 0..CASES_PER_FILE {
                    let mut r = Rng::new(f as u64, case);
                    let text = mutate(&original, &mut r);
                    let start = Instant::now();
                    let result = catch_unwind(AssertUnwindSafe(|| read(*kind, base, &text)));
                    let took = start.elapsed();
                    slowest = slowest.max(took);
                    if result.is_err() || took > CASE_BOUND {
                        let head: String = text.chars().take(300).collect();
                        failures.push(format!(
                            "{} case {case}: {} after {took:?}\n{head}",
                            path.display(),
                            if result.is_err() { "panic" } else { "too slow" }
                        ));
                    }
                }
            }
            (failures, slowest)
        })
        .unwrap();
    let (failures, slowest) = worker.join().unwrap();
    eprintln!("slowest case: {slowest:?}");
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// -- Hostile games on a server --------------------------------------------

/// Turns of the real game whose frames are changed.
const STREAM_TURNS: usize = 30;

/// Streams with a frame changed at random.
const FRAME_CASES: u64 = 300;

/// The frames a server sends Andrew in a real game against a computer on
/// jl1, encoded: the seat, the start, the whole message, a change a turn,
/// and the end.
fn real_stream(h: &mut Harness) -> Vec<Vec<u8>> {
    let slots = [
        slot(
            soundrts_protocol::SlotPlayer::Human(Login::new("andrew").unwrap()),
            1,
        ),
        slot(
            soundrts_protocol::SlotPlayer::Computer(Computer::Quiet(Skill::NORMAL)),
            2,
        ),
    ];
    let mut stream = FakeStream::new(h, "jl1", &slots, 0, 1);
    let map = h.multiplayer_map("jl1").info().unwrap();
    let mut frames = stream.opening(map, Speed::Normal);
    for _ in 0..STREAM_TURNS {
        frames.extend(stream.turn(Vec::new()));
    }
    frames.push(stream.end());
    frames.iter().map(|f| encode_frame(f).unwrap()).collect()
}

/// Changes one to four bytes of `bytes`, cuts it, or grows it.
fn mutate_bytes(r: &mut Rng, bytes: &mut Vec<u8>) {
    for _ in 0..1 + r.below(4) {
        let i = r.below(bytes.len());
        match r.below(6) {
            0 if !bytes.is_empty() => bytes[i] ^= 1 << r.below(8),
            1 if !bytes.is_empty() => bytes[i] = r.next() as u8,
            2 if !bytes.is_empty() => bytes[i] = 0xff,
            3 => bytes.truncate(i),
            4 => bytes.insert(i, r.next() as u8),
            _ if !bytes.is_empty() => {
                bytes.remove(i);
            }
            _ => bytes.push(0),
        }
    }
}

/// Plays a stream of frames as Andrew's client takes them from a server,
/// a turn every 0.3 s, to its end. Whether the game ended on a frame that
/// cannot be right.
fn play_stream(h: &mut Harness, frames: &[Vec<u8>]) -> bool {
    let server = h.join_fake_server("andrew", &[]);
    let t0 = h.clock.now();
    for (i, f) in frames.iter().enumerate() {
        server.bytes_at(t0 + 0.3 * i.saturating_sub(2) as f64, f);
    }
    let said = h.utterances().len();
    let refused = |h: &Harness| {
        h.said_since(said)
            .iter()
            .any(|s| s == "game ended: the server sent what cannot be right")
    };
    soundrts::net::pump(&mut h.client);
    let Some(seated) = h.client.net.as_mut().and_then(|n| n.started.take()) else {
        return false;
    };
    let map = h.multiplayer_map("jl1");
    h.client.res.set_map(Some(&map));
    let Some(game) = soundrts::session::join_server_game(&mut h.client, &seated) else {
        h.client.res.set_map(None);
        h.run_voice_for(5.0);
        return refused(h);
    };
    let mut g = TestGame {
        session: None,
        game,
    };
    h.run_for(&mut g, 0.3 * frames.len() as f64 + 5.0);
    assert!(g.game.end_loop, "the stream ended, and the game did not");
    h.finish(&mut g);
    h.client.res.set_map(None);
    refused(h)
}

/// The frame at `i` of `frames`, decoded.
fn frame(frames: &[Vec<u8>], i: usize) -> SeatFrame {
    soundrts_protocol::game::decode_frame(&frames[i]).unwrap()
}

fn encoded(f: SeatFrame) -> Vec<u8> {
    encode_frame(&f).unwrap()
}

/// Streams in the wrong order, or with frames no game sends. Each ends the
/// game as soon as it is read, except those [`MAY_PLAY_ON`] names.
fn out_of_order(frames: &[Vec<u8>]) -> Vec<(&'static str, Vec<Vec<u8>>)> {
    let n = frames.len();
    let with = |at: usize, f: Vec<u8>| {
        let mut s = frames.to_vec();
        s.insert(at, f);
        s
    };
    let mut cases = vec![
        ("a change before the start", {
            let mut s = frames.to_vec();
            s.swap(1, 3);
            s
        }),
        ("the start twice", with(2, frames[1].clone())),
        ("the whole message twice", with(3, frames[2].clone())),
        (
            "a whole message during the game",
            with(10, frames[2].clone()),
        ),
        ("a turn played again", with(10, frames[5].clone())),
        ("a turn missed", {
            let mut s = frames.to_vec();
            s.remove(6);
            s
        }),
        ("the end twice", with(n - 1, frames[n - 1].clone())),
        ("a turn after the end", with(n, frames[n - 2].clone())),
        ("a seat during the game", with(8, frames[0].clone())),
        (
            "news of a slot that is not in the room",
            with(
                8,
                encoded(SeatFrame::Seat {
                    slot: usize::MAX,
                    change: SeatChange::Returned,
                }),
            ),
        ),
        (
            "a refused start during the game",
            with(
                8,
                encoded(SeatFrame::NotStarted(soundrts_protocol::StartRefusal::Busy)),
            ),
        ),
        ("bytes that are no frame", with(8, vec![0xff; 40])),
        ("food out of range", {
            let mut s = frames.to_vec();
            let SeatFrame::Whole(mut m) = frame(frames, 2) else {
                panic!("a whole message");
            };
            m.state.available_food = i64::MAX;
            m.state.used_food = -1;
            s[2] = encoded(SeatFrame::Whole(m));
            s
        }),
        ("an entity inside itself", {
            let mut s = frames.to_vec();
            let SeatFrame::Whole(mut m) = frame(frames, 2) else {
                panic!("a whole message");
            };
            let e = &mut m.perceived[0];
            e.place = Some(Place::Inside(e.id));
            s[2] = encoded(SeatFrame::Whole(m));
            s
        }),
        ("too many objectives", {
            let mut s = frames.to_vec();
            let SeatFrame::Whole(mut m) = frame(frames, 2) else {
                panic!("a whole message");
            };
            m.state.objectives = (0..=soundrts_world::MAX_OBJECTIVES)
                .map(|i| Objective {
                    number: i.to_string(),
                    description: soundrts_world::msg::nb2msg(1),
                })
                .collect();
            s[2] = encoded(SeatFrame::Whole(m));
            s
        }),
        ("statistics out of range", {
            let mut s = frames.to_vec();
            let SeatFrame::End(mut end) = frame(frames, n - 1) else {
                panic!("an end");
            };
            end.stats
                .add(StatEvent::Gathered, StatTarget::Resource(9), i64::MAX);
            s[n - 1] = encoded(SeatFrame::End(end));
            s
        }),
        ("more events than a game can tell", {
            let mut s = frames.to_vec();
            let SeatFrame::Change(mut c) = frame(frames, 3) else {
                panic!("a change");
            };
            c.events
                .extend(std::iter::repeat_n(Event::Speed(1.0), 70_000));
            s[3] = encoded(SeatFrame::Change(c));
            s
        }),
        ("units replaced by units that do not exist", {
            let mut s = frames.to_vec();
            let SeatFrame::Whole(m) = frame(frames, 2) else {
                panic!("a whole message");
            };
            let mine = m.perceived.iter().find(|e| e.player == Some(m.seat));
            let old = mine.expect("a unit of the player").id;
            for (i, f) in s.iter_mut().enumerate().skip(3) {
                let SeatFrame::Change(mut c) = frame(frames, i) else {
                    continue;
                };
                let new =
                    (0..1000).map(|k| soundrts_world::EntityId(1_000_000 + 1000 * i as u32 + k));
                c.events.extend(new.map(|new| Event::Replaced { old, new }));
                *f = encoded(SeatFrame::Change(c));
            }
            s
        }),
    ];
    cases.push((
        "a clock change",
        with(
            8,
            encoded(SeatFrame::Clock {
                by: Login::new("nobody").unwrap(),
                change: ClockChange::Paused,
            }),
        ),
    ));
    cases
}

/// The streams of [`out_of_order`] that may play on: a turn missed may
/// look like a seat catching up, the game is over at the first end, clock
/// news names its player by login, who need not be in the room, and a
/// unit replaced by one the player is not told of is only lost.
const MAY_PLAY_ON: [&str; 5] = [
    "a turn missed",
    "units replaced by units that do not exist",
    "the end twice",
    "a turn after the end",
    "a clock change",
];

#[test]
fn hostile_frames_of_a_game_on_a_server_are_taken_without_a_panic() {
    let worker = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let mut h = Harness::new("en", Script::new().keep_open());
            let frames = real_stream(&mut h);
            let mut failures = Vec::new();
            // The real stream plays to its end.
            assert!(!play_stream(&mut h, &frames), "the real stream was refused");
            for (what, stream) in out_of_order(&frames) {
                let refused = catch_unwind(AssertUnwindSafe(|| play_stream(&mut h, &stream)));
                match refused {
                    Ok(true) => {}
                    Ok(false) if MAY_PLAY_ON.contains(&what) => {}
                    Ok(false) => failures.push(format!("{what}: not refused")),
                    Err(_) => failures.push(format!("{what}: panic")),
                }
            }
            let mut refused = 0;
            for case in 0..FRAME_CASES {
                let mut r = Rng::new(0xF2A3, case);
                let mut stream = frames.clone();
                let i = r.below(stream.len());
                mutate_bytes(&mut r, &mut stream[i]);
                let start = Instant::now();
                let result = catch_unwind(AssertUnwindSafe(|| play_stream(&mut h, &stream)));
                let took = start.elapsed();
                refused += usize::from(matches!(result, Ok(true)));
                if result.is_err() {
                    let kind = format!("{:?}", frame(&frames, i));
                    let kind: String = kind.chars().take(60).collect();
                    failures.push(format!(
                        "case {case}: frame {i} ({kind}...): panic after {took:?}"
                    ));
                }
            }
            (failures, refused)
        })
        .unwrap();
    let (failures, refused) = worker.join().unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // Most changed frames cannot be right; some still are.
    assert!(
        refused > FRAME_CASES as usize / 4,
        "{refused} changed streams refused"
    );
}

/// Andrew's game against a computer on jl1 for a fake server, encoded: what
/// is sent before the connection is lost (the seat, the start, the whole
/// message, 5 turns); after 3 turns he missed, what is sent when he
/// returns (the seat, the start, the whole message); and 3 turns more,
/// then the end.
fn return_stream(h: &mut Harness) -> [Vec<Vec<u8>>; 3] {
    let mut stream = FakeStream::new(h, "jl1", &slots(), 0, 1);
    let map = h.multiplayer_map("jl1").info().unwrap();
    let mut before = stream.opening(map.clone(), Speed::Normal);
    for _ in 0..5 {
        before.extend(stream.turn(Vec::new()));
    }
    for _ in 0..3 {
        stream.turn(Vec::new());
    }
    let back = stream.opening(map, Speed::Normal);
    let mut later = Vec::new();
    for _ in 0..3 {
        later.extend(stream.turn(Vec::new()));
    }
    later.push(stream.end());
    let encode = |frames: Vec<SeatFrame>| frames.into_iter().map(encoded).collect();
    [encode(before), encode(back), encode(later)]
}

fn slots() -> [soundrts_protocol::Slot; 2] {
    [
        slot(
            soundrts_protocol::SlotPlayer::Human(Login::new("andrew").unwrap()),
            1,
        ),
        slot(
            soundrts_protocol::SlotPlayer::Computer(Computer::Quiet(Skill::NORMAL)),
            2,
        ),
    ]
}

/// Plays `before` as Andrew's client takes it from a server, a turn every
/// 0.3 s; loses the connection; then returns to a server that sends
/// `back`, as it comes. What was said meanwhile.
fn play_return(h: &mut Harness, before: &[Vec<u8>], back: &[Vec<u8>]) -> Vec<String> {
    play_return_as(h, "andrew", before, back)
}

/// As [`play_return`], for the client of `login`.
fn play_return_as(
    h: &mut Harness,
    login: &str,
    before: &[Vec<u8>],
    back: &[Vec<u8>],
) -> Vec<String> {
    let server = h.join_fake_server(login, &[]);
    let map = h.multiplayer_map("jl1").info().unwrap();
    let room = soundrts::testkit::fake_room(map, slots().to_vec());
    h.enter_fake_room(&room);
    let t0 = h.clock.now();
    for (i, f) in before.iter().enumerate() {
        server.bytes_at(t0 + 0.3 * i.saturating_sub(2) as f64, f);
    }
    let lost = t0 + 0.3 * before.len() as f64;
    server.close_at(lost);
    let returned = server.dial_to(soundrts::testkit::welcome_back(login, &room, &[]));
    for (i, f) in back.iter().enumerate() {
        returned.bytes_at(lost + 0.5 + 0.3 * i.saturating_sub(2) as f64, f);
    }
    let said = h.utterances().len();
    soundrts::net::pump(&mut h.client);
    let seated = h
        .client
        .net
        .as_mut()
        .and_then(|n| n.started.take())
        .unwrap();
    let map = h.multiplayer_map("jl1");
    h.client.res.set_map(Some(&map));
    let game = soundrts::session::join_server_game(&mut h.client, &seated).unwrap();
    let mut g = TestGame {
        session: None,
        game,
    };
    h.run_for(&mut g, lost - t0 + 0.3 * back.len() as f64 + 5.0);
    let ended = g.game.end_loop;
    // Every stream ends the game in time: its end, a refusal, or a return
    // that gives up once the server no longer holds the seat.
    h.run_for(&mut g, RETURN_BOUND);
    assert!(g.game.end_loop, "the game did not end");
    h.finish(&mut g);
    h.client.res.set_map(None);
    h.run_voice_for(5.0);
    let said = h.said_since(said);
    assert!(
        ended || !refused(&said),
        "the game said it ended, and went on"
    );
    said
}

/// How much longer than its stream a game a client returns to may take
/// to end, on the test clock: more than the fake server holds a seat
/// ([`soundrts::testkit::FAKE_HOLD`]) and the pause before an attempt.
const RETURN_BOUND: f64 = 60.0;

/// Whether the game ended on what cannot be right.
fn refused(said: &[String]) -> bool {
    said.iter()
        .any(|s| s == "game ended: the server sent what cannot be right")
}

#[test]
fn hostile_frames_of_a_return_to_a_game_are_taken_without_a_panic() {
    let worker = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let mut h = Harness::new("en", Script::new().keep_open());
            let [before, back, later] = return_stream(&mut h);
            let returned = |back: Vec<Vec<u8>>| [back, later.clone()].concat();
            // The real return plays on to the end.
            let said = play_return(&mut h, &before, &returned(back.clone()));
            assert!(!refused(&said), "the real return was refused: {said:#?}");
            assert!(said.iter().any(|s| s == "back in the game"), "{said:#?}");
            let with = |i: usize, f: Vec<u8>| {
                let mut s = back.clone();
                s[i] = f;
                returned(s)
            };
            // The opening of another seat of the game, or of another game.
            let mut other = |map: &str, you: usize| {
                let mut stream = FakeStream::new(&mut h, map, &slots(), you, 1);
                for _ in 0..8 {
                    stream.turn(Vec::new());
                }
                let map = h.multiplayer_map(map).info().unwrap();
                let opening = stream.opening(map, Speed::Normal);
                opening.into_iter().map(encoded).collect::<Vec<_>>()
            };
            let another_game = other("jl6", 0);
            let another_player = other("jl1", 1);
            let SeatFrame::Seated {
                map,
                speed,
                paused,
                hold,
                token,
                ..
            } = frame(&back, 0)
            else {
                panic!("a seat");
            };
            let SeatFrame::Start { start, .. } = frame(&back, 1) else {
                panic!("a start");
            };
            let cases = [
                (
                    "the seat of another slot",
                    with(
                        0,
                        encoded(SeatFrame::Seated {
                            you: soundrts_protocol::game::Role::Player(1),
                            map,
                            speed,
                            paused,
                            hold,
                            token,
                        }),
                    ),
                ),
                (
                    "the start of another game",
                    with(1, another_game[1].clone()),
                ),
                (
                    "the start of the game with other rules",
                    with(
                        1,
                        encoded(SeatFrame::Start {
                            start,
                            rules: RulesHash::of("other rules"),
                        }),
                    ),
                ),
                (
                    "the message of another player",
                    with(2, another_player[2].clone()),
                ),
                ("a message back in time", with(2, before[2].clone())),
                (
                    "a change before the whole message",
                    with(2, later[0].clone()),
                ),
                ("the whole message before the start", {
                    let mut s = back.clone();
                    s.swap(1, 2);
                    returned(s)
                }),
                ("the start before the seat", {
                    let mut s = back.clone();
                    s.swap(0, 1);
                    returned(s)
                }),
                ("bytes that are no frame", with(1, vec![0xff; 40])),
            ];
            let mut failures = Vec::new();
            for (what, stream) in cases {
                match catch_unwind(AssertUnwindSafe(|| play_return(&mut h, &before, &stream))) {
                    Ok(said) if refused(&said) => {}
                    Ok(_) => failures.push(format!("{what}: not refused")),
                    Err(_) => failures.push(format!("{what}: panic")),
                }
            }
            for case in 0..RETURN_CASES {
                let mut r = Rng::new(0x8E7, case);
                let mut stream = back.clone();
                let i = r.below(stream.len());
                mutate_bytes(&mut r, &mut stream[i]);
                let result = catch_unwind(AssertUnwindSafe(|| {
                    play_return(&mut h, &before, &returned(stream))
                }));
                if result.is_err() {
                    failures.push(format!("case {case}: frame {i} of the return: panic"));
                }
            }
            failures
        })
        .unwrap();
    let failures = worker.join().unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Carol watches Andrew's game. While her connection is lost, the server
/// moves her on to the computer; on her return, it says the computer is no
/// longer in the game. She hears that the server sent what cannot be
/// right, and not first that she is back in the game.
#[test]
fn a_watcher_returned_to_a_player_no_longer_in_the_game_is_not_back() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let mut stream = FakeStream::new(&mut h, "jl1", &slots(), 0, 1).watching();
    let map = h.multiplayer_map("jl1").info().unwrap();
    let mut before = stream.opening(map.clone(), Speed::Normal);
    for _ in 0..5 {
        before.extend(stream.turn(Vec::new()));
    }
    for _ in 0..3 {
        stream.turn(Vec::new());
    }
    let SeatFrame::Whole(mut gone) = stream.follow(1) else {
        panic!("a whole message");
    };
    gone.state.players.retain(|&p| p != gone.seat);
    let mut back = stream.opening(map, Speed::Normal);
    back[2] = SeatFrame::Whole(gone);
    let encode = |frames: Vec<SeatFrame>| frames.into_iter().map(encoded).collect::<Vec<_>>();
    let said = play_return_as(&mut h, "carol", &encode(before), &encode(back));
    assert!(refused(&said), "{said:#?}");
    assert!(!said.iter().any(|s| s == "back in the game"), "{said:#?}");
}

/// Returns with a frame changed at random.
const RETURN_CASES: u64 = 60;

/// The frames a server sends Carol, who watches Andrew's game against a
/// computer on jl1: the seat, the start, Andrew's whole message, then a
/// change a turn, and Andrew's whole message again every other turn, as
/// when she asks to follow the next player and he is the only one; then
/// the end.
fn watcher_stream(h: &mut Harness) -> Vec<Vec<u8>> {
    let mut stream = FakeStream::new(h, "jl1", &slots(), 0, 1).watching();
    let map = h.multiplayer_map("jl1").info().unwrap();
    let mut frames = stream.opening(map, Speed::Normal);
    for turn in 0..STREAM_TURNS {
        frames.extend(stream.turn(Vec::new()));
        if turn % 2 == 1 {
            frames.push(stream.follow(0));
        }
    }
    frames.push(stream.end());
    frames.into_iter().map(encoded).collect()
}

#[test]
fn hostile_frames_of_a_watched_game_are_taken_without_a_panic() {
    let worker = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let mut h = Harness::new("en", Script::new().keep_open());
            let frames = watcher_stream(&mut h);
            let mut failures = Vec::new();
            // The real stream plays to its end: a whole message during the
            // game is a watcher's own.
            assert!(!play_stream(&mut h, &frames), "the real stream was refused");
            let whole = |i: usize| {
                let SeatFrame::Whole(m) = frame(&frames, i) else {
                    panic!("a whole message at {i}");
                };
                m
            };
            let later = frames
                .iter()
                .rposition(|f| {
                    matches!(
                        soundrts_protocol::game::decode_frame(f),
                        Ok(SeatFrame::Whole(_))
                    )
                })
                .unwrap();
            let with = |at: usize, f: Vec<u8>| {
                let mut s = frames.clone();
                s.insert(at, f);
                s
            };
            let cases = [
                // The first whole message, from the start of the game.
                (
                    "a whole message back in time",
                    with(later + 1, frames[2].clone()),
                ),
                ("a whole message of a player no longer in the game", {
                    let mut m = whole(later);
                    m.state.players.retain(|&p| p != m.seat);
                    with(later + 1, encoded(SeatFrame::Whole(m)))
                }),
                ("a whole message of a player that is none", {
                    let mut m = whole(later);
                    m.seat = soundrts_world::PlayerId(200);
                    with(later + 1, encoded(SeatFrame::Whole(m)))
                }),
            ];
            for (what, stream) in cases {
                match catch_unwind(AssertUnwindSafe(|| play_stream(&mut h, &stream))) {
                    Ok(true) => {}
                    Ok(false) => failures.push(format!("{what}: not refused")),
                    Err(_) => failures.push(format!("{what}: panic")),
                }
            }
            for case in 0..FRAME_CASES / 3 {
                let mut r = Rng::new(0x5A7C, case);
                let mut stream = frames.clone();
                let i = r.below(stream.len());
                mutate_bytes(&mut r, &mut stream[i]);
                if catch_unwind(AssertUnwindSafe(|| play_stream(&mut h, &stream))).is_err() {
                    failures.push(format!("case {case}: frame {i}: panic"));
                }
            }
            failures
        })
        .unwrap();
    let failures = worker.join().unwrap();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Andrew's game against a quiet computer on jl1 at a fake server, its
/// first turns taken and told: the server, the stream, the game, and the
/// last message the client was sent.
fn doctored_game(h: &mut Harness) -> (FakeServer, FakeStream, TestGame, TurnMessage) {
    let server = h.join_fake_server("andrew", &[]);
    let slots = [
        slot(SlotPlayer::Human(Login::new("andrew").unwrap()), 1),
        slot(SlotPlayer::Computer(Computer::Quiet(Skill::NORMAL)), 2),
    ];
    let mut stream = FakeStream::new(h, "jl1", &slots, 0, 1);
    let mut g = h.join_fake_game(&server, &stream, "jl1", Speed::Normal);
    for turn in 1..=3 {
        for frame in stream.turn(Vec::new()) {
            server.frame_at(h.clock.now(), frame);
        }
        h.run_until_turn(&mut g, turn);
    }
    h.run_until_voice_idle(&mut g);
    let last = stream.message().clone();
    (server, stream, g, last)
}

/// The server plays a turn and sends the change from `last` to its
/// message as `doctor` changes it, now; `last` becomes that message. The
/// turn the client then has.
fn send_doctored(
    h: &Harness,
    server: &FakeServer,
    stream: &mut FakeStream,
    last: &mut TurnMessage,
    doctor: impl FnOnce(&mut TurnMessage),
) -> i64 {
    let _ = stream.turn(Vec::new());
    let mut next = stream.message().clone();
    doctor(&mut next);
    let change = TurnChange::between(last, &next);
    server.frame_at(h.clock.now(), SeatFrame::Change(change));
    *last = next;
    last.time / 300
}

/// The first of the player's peasants in `m`.
fn peasant(m: &TurnMessage) -> KnownEntity {
    let mine = |e: &&KnownEntity| e.player == Some(m.seat) && &*e.type_name == "peasant";
    m.perceived.iter().find(mine).unwrap().clone()
}

/// `n` entities like `e`, each with an id of its own from `first` on.
fn clones(e: &KnownEntity, first: u32, n: u32) -> Vec<KnownEntity> {
    (first..first + n)
        .map(|id| KnownEntity {
            id: EntityId(id),
            ..e.clone()
        })
        .collect()
}

#[test]
fn a_unit_the_player_controls_and_does_not_perceive_is_not_selected() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, mut stream, mut g, mut last) = doctored_game(&mut h);
    let hidden = peasant(&last).id;
    // The server lists the peasant, on its square, among the units the
    // player controls and does not perceive.
    let turn = send_doctored(&h, &server, &mut stream, &mut last, |m| {
        let i = m.perceived.iter().position(|e| e.id == hidden).unwrap();
        let e = m.perceived.remove(i);
        assert!(!e.is_inside());
        m.unperceived_units.push(e);
        m.unperceived_units.sort_by_key(|e| e.id);
    });
    h.run_until_turn(&mut g, turn);
    assert_eq!(
        h.key(&mut g, Key::Q, Mods::CTRL),
        ["town hall 1 at b 1 , awaiting your orders"]
    );
    assert_eq!(h.key(&mut g, Key::E, Mods::NONE), Vec::<String>::new());
    assert!(!g.game.end_loop, "the game plays on");
}

/// Makes `m` replace `n` units, from the id `first_old` on, which the
/// player does not know, by units like `like`, which it tells of, from the
/// id `first_new` on.
fn replace_others(m: &mut TurnMessage, like: &KnownEntity, first_old: u32, first_new: u32, n: u32) {
    let new = clones(like, first_new, n);
    let replaced = new.iter().zip(first_old..).map(|(e, old)| Event::Replaced {
        old: EntityId(old),
        new: e.id,
    });
    m.events.extend(replaced);
    m.perceived.extend(new);
    m.perceived.sort_by_key(|e| e.id);
}

#[test]
fn a_chain_of_replacements_is_read_once_to_find_a_unit() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, mut stream, mut g, mut last) = doctored_game(&mut h);
    let a = peasant(&last);
    // Two hundred turns sent at once: in each the peasant's last unit is
    // replaced by the next, from 1001 to 1200, which the turn tells of.
    let chain = clones(&a, 1001, 200);
    let z = chain.last().unwrap().id;
    let mut old = a.id;
    for e in &chain {
        send_doctored(&h, &server, &mut stream, &mut last, |m| {
            m.events.push(Event::Replaced { old, new: e.id });
            m.perceived.push(e.clone());
            m.perceived.sort_by_key(|e| e.id);
        });
        old = e.id;
    }
    // Once the last turn is taken, before the ends waiting are handled:
    // the replacements kept, and those read to find the last unit.
    let found = Rc::new(Cell::new(None));
    let seen = Rc::clone(&found);
    h.client.game.hook = Some(Rc::new(move |g, _| {
        if seen.get().is_none() && g.view().known(z).is_some() {
            let before = g.known().steps_read();
            let shown = g.known().unit(z).map(|v| v.type_name() == "peasant");
            let read = g.known().steps_read() - before;
            seen.set(Some((g.known().replacements(), read, shown)));
        }
    }));
    for _ in 0..10 {
        h.step(&mut g);
    }
    h.client.game.hook = None;
    assert_eq!(found.get(), Some((198, 197, Some(true))));
}

#[test]
fn units_replaced_count_against_the_events_a_game_tells() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, mut stream, mut g, mut last) = doctored_game(&mut h);
    let a = peasant(&last);
    let from = h.utterances().len();
    // Seventy turns at once, each replacing a thousand units: more than a
    // game tells.
    for turn in 0..70 {
        send_doctored(&h, &server, &mut stream, &mut last, |m| {
            replace_by_one(m, &a, 500_000 + 1000 * turn, 1_000_000 + turn, 1000);
        });
    }
    // The most kept, read once the frames of each pass are taken and
    // before an end of turn is handled.
    let most = Rc::new(Cell::new(0));
    let seen = Rc::clone(&most);
    h.client.game.hook = Some(Rc::new(move |g, _| {
        seen.set(seen.get().max(g.known().replacements()));
    }));
    for _ in 0..100 {
        h.step(&mut g);
        if g.game.end_loop {
            break;
        }
    }
    h.client.game.hook = None;
    assert!(most.get() <= 65_536, "{} kept", most.get());
    assert!(g.game.end_loop, "the game ended");
    h.run_voice_for(5.0);
    let said = h.said_since(from);
    assert!(
        said.contains(&"game ended: the server sent what cannot be right".to_owned()),
        "{said:#?}"
    );
}

/// Makes `m` replace `n` units, from the id `first_old` on, all by one unit
/// like `like`, of the id `new`: many replacements in few bytes.
fn replace_by_one(m: &mut TurnMessage, like: &KnownEntity, first_old: u32, new: u32, n: u32) {
    replace_others(m, like, first_old, new, 1);
    m.events.extend((1..n).map(|i| Event::Replaced {
        old: EntityId(first_old + i),
        new: EntityId(new),
    }));
}

/// More replacements than a game tells, in the first message of a
/// watcher: the game is not played.
#[test]
fn a_watcher_first_told_more_replacements_than_a_game_tells_does_not_play() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let stream = FakeStream::new(&mut h, "jl1", &slots(), 0, 1).watching();
    let map = h.multiplayer_map("jl1").info().unwrap();
    let mut frames = stream.opening(map, Speed::Normal);
    let SeatFrame::Whole(m) = &mut frames[2] else {
        panic!("a whole message");
    };
    let mine = peasant(m);
    replace_by_one(m, &mine, 500_000, 2_000_000, 66_000);
    frames.push(stream.end());
    let frames: Vec<Vec<u8>> = frames.into_iter().map(encoded).collect();
    assert!(play_stream(&mut h, &frames), "not refused");
}

/// Carol watches Andrew's game. While her connection is lost, the server
/// moves her on to the computer, whose whole message on her return has
/// more replacements than a game tells: she hears that the server sent
/// what cannot be right.
#[test]
fn a_watcher_returned_to_another_player_with_more_replacements_than_a_game_tells_is_not_back() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let mut stream = FakeStream::new(&mut h, "jl1", &slots(), 0, 1).watching();
    let map = h.multiplayer_map("jl1").info().unwrap();
    let mut before = stream.opening(map.clone(), Speed::Normal);
    for _ in 0..5 {
        before.extend(stream.turn(Vec::new()));
    }
    for _ in 0..3 {
        stream.turn(Vec::new());
    }
    let SeatFrame::Whole(mut other) = stream.follow(1) else {
        panic!("a whole message");
    };
    let theirs = peasant(&other);
    replace_by_one(&mut other, &theirs, 500_000, 2_000_000, 66_000);
    let mut back = stream.opening(map, Speed::Normal);
    back[2] = SeatFrame::Whole(other);
    let encode = |frames: Vec<SeatFrame>| frames.into_iter().map(encoded).collect::<Vec<_>>();
    let said = play_return_as(&mut h, "carol", &encode(before), &encode(back));
    assert!(refused(&said), "{said:#?}");
}

#[test]
fn a_tab_reads_each_replacement_once() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, mut stream, mut g, mut last) = doctored_game(&mut h);
    let a = peasant(&last);
    // In one turn the peasant is replaced by 1001, and 999 units the
    // player does not know by units it is told of: a thousand kept.
    let first = EntityId(1001);
    send_doctored(&h, &server, &mut stream, &mut last, |m| {
        replace_others(m, &a, a.id.0, first.0, 1);
        replace_others(m, &a, 500_000, 1002, 999);
    });
    // Tab, once the turn is taken and before its end: the steps read.
    let shown = g.game.known().views().count();
    let before = g.game.known().steps_read();
    let read = Rc::new(Cell::new(None));
    let seen = Rc::clone(&read);
    h.client.game.hook = Some(Rc::new(move |g, _| {
        if seen.get().is_none() && g.view().known(first).is_some() {
            let read = g.known().steps_read() - before;
            let now = g.known().entities().find(|(_, v)| v.id() == a.id);
            seen.set(Some((read, now.map(|(id, _)| id))));
        }
    }));
    let from = h.utterances().len();
    h.press(Key::Tab, Mods::NONE);
    h.step(&mut g);
    h.client.game.hook = None;
    assert_eq!(
        h.said_since(from).first().map(String::as_str),
        Some("<ui/positional_beep> a meadow to the northwest")
    );
    // The peasant is the first unit that took its place.
    assert_eq!((shown, read.get()), (27, Some((1000, Some(first)))));
}

#[test]
fn a_unit_inside_that_the_player_remembers_outside_is_not_selected() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, mut stream, mut g, mut last) = doctored_game(&mut h);
    let hidden = peasant(&last).id;
    // The server puts the peasant inside the town hall, among the units
    // the player controls and does not perceive; the player remembers it
    // on its square.
    let turn = send_doctored(&h, &server, &mut stream, &mut last, |m| {
        let hall = m.perceived.iter().find(|e| &*e.type_name == "townhall");
        let hall = hall.unwrap().id;
        let i = m.perceived.iter().position(|e| e.id == hidden).unwrap();
        let outside = m.perceived.remove(i);
        let inside = KnownEntity {
            place: Some(Place::Inside(hall)),
            ..outside.clone()
        };
        m.unperceived_units.push(inside);
        m.unperceived_units.sort_by_key(|e| e.id);
        let remembered = KnownEntity {
            last_seen: Some(m.time),
            own: None,
            ..outside
        };
        m.remembered.push(remembered);
        m.remembered.sort_by_key(|e| e.id);
    });
    h.run_until_turn(&mut g, turn);
    assert_eq!(h.key(&mut g, Key::E, Mods::NONE), Vec::<String>::new());
    assert!(!g.game.end_loop, "the game plays on");
}

/// A turn that catches up others replaces the selected peasant by a unit
/// it does not tell of, which it replaces in turn by one it tells of: the
/// player still controls the last.
#[test]
fn a_unit_replaced_twice_in_a_turn_that_catches_up_stays_selected() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, mut stream, mut g, mut last) = doctored_game(&mut h);
    let a = peasant(&last);
    assert_eq!(
        h.key(&mut g, Key::E, Mods::NONE),
        ["peasant 1 at b 1 , awaiting your orders"]
    );
    let (b, c) = (EntityId(1001), clones(&a, 1002, 1).remove(0));
    let turn = send_doctored(&h, &server, &mut stream, &mut last, |m| {
        m.perceived.retain(|e| e.id != a.id);
        m.events.push(Event::Replaced { old: a.id, new: b });
        m.events.push(Event::Replaced { old: b, new: c.id });
        m.perceived.push(c.clone());
        m.perceived.sort_by_key(|e| e.id);
    });
    h.run_until_turn(&mut g, turn);
    h.run_until_voice_idle(&mut g);
    assert_eq!(g.game.group, [c.id]);
    assert_eq!(
        h.key(&mut g, Key::Space, Mods::NONE),
        ["b 1 You control peasant 1 at b 1 ,"]
    );
}

/// A server replaces the selected peasant by the farm, which the player
/// already sees: no game does so, and the peasant stays selected.
#[test]
fn a_unit_replaced_by_one_already_shown_is_not_followed() {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, mut stream, mut g, mut last) = doctored_game(&mut h);
    let a = peasant(&last);
    let farm = last.perceived.iter().find(|e| &*e.type_name == "farm");
    let farm = farm.unwrap().id;
    h.key(&mut g, Key::E, Mods::NONE);
    let turn = send_doctored(&h, &server, &mut stream, &mut last, |m| {
        m.events.push(Event::Replaced {
            old: a.id,
            new: farm,
        });
    });
    h.run_until_turn(&mut g, turn);
    h.run_until_voice_idle(&mut g);
    assert_eq!(g.game.group, [a.id]);
    assert_eq!(
        h.key(&mut g, Key::Space, Mods::NONE),
        ["b 1 You control peasant 1 at b 1 ,"]
    );
}

/// A change that ends no turn, sent when nothing waits, with `events`
/// events: whether the game ended on it.
fn ended_on_events(events: usize) -> bool {
    let mut h = Harness::new("en", Script::new().keep_open());
    let (server, _stream, mut g, last) = doctored_game(&mut h);
    assert!(!g.game.has_pending_server_events());
    let mut next = last.clone();
    next.events = vec![Event::Speed(1.0); events];
    let change = TurnChange::between(&last, &next);
    server.frame_at(h.clock.now(), SeatFrame::Change(change));
    h.step(&mut g);
    g.game.end_loop
}

#[test]
fn a_change_that_ends_no_turn_may_bring_as_many_events_as_may_wait() {
    assert!(!ended_on_events(65_536));
    assert!(ended_on_events(65_537));
}

/// A server lists as many rooms as a client keeps on one map that the player
/// has, each with other counts of players and another name, and invites the
/// player to them. The words of the map, 30,000 phrases, are read once and
/// not for each room or each invitation.
#[test]
fn a_lobby_full_of_rooms_on_one_map_opens_at_once() {
    use std::io::Write;
    let mut words = "my_isle = The Isle of Skye\n".to_owned();
    for n in 0..30_000 {
        words.push_str(&format!("phrase_{n} = words\n"));
    }
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in [("map.txt", "title my_isle\n"), ("text/en.txt", &words)] {
        w.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(text.as_bytes()).unwrap();
    }
    let bytes = w.finish().unwrap().into_inner();
    let map = Map::from_bytes(bytes.clone(), "isle.zip").unwrap();
    let info = map.info().unwrap();
    let script = Script::new().at(22.0).tap(Key::Down);
    let mut h = Harness::new("en", script.at(60.0).tap(Key::LShift));
    let folder = h.client.paths.downloaded().join("multi");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("isle.zip"), bytes).unwrap();
    let (server, conn) = FakeServer::new(h.clock.clone());
    let content = h.client.res.content_hash();
    let mut lobby = snapshot("andrew", &["bob"]);
    lobby.rooms = (0..MAX_LOBBY_ROOMS)
        .map(|n| RoomSummary {
            id: RoomId(n as u32 + 1),
            host: Login::new("bob").unwrap(),
            map: MapInfo {
                file_name: MapFileName::new(format!("isle{n}.zip")).unwrap(),
                nb_players_min: (n % 200) as u8 + 1,
                nb_players_max: 255,
                ..info.clone()
            },
            speed: Speed::Normal,
            open: true,
            content: content.clone(),
            players: Vec::new(),
            started: false,
            takes_watchers: true,
        })
        .collect();
    for n in 0..200 {
        let (room, by) = (RoomId(n + 1), Login::new("bob").unwrap());
        server.at(30.0, ServerMsg::Invited { room, by });
    }
    let start = Instant::now();
    let redial = server.redial();
    let _ = play_on(&mut h.client, conn, lobby, content, None, redial);
    assert!(start.elapsed() < 5 * CASE_BOUND, "{:?}", start.elapsed());
    let said = h.said_since(0);
    assert!(
        said.contains(&"join bob isle0 The Isle of Skye , 0 players on 255".to_owned()),
        "{said:?}"
    );
}

/// A map names one damaged recording many times: it is opened once, while
/// the map is loaded and after it is gone.
#[test]
fn a_damaged_recording_that_a_message_repeats_is_opened_once() {
    let mut h = Harness::new("en", Script::new());
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(folder.path().join("sounds/song")).unwrap();
    std::fs::write(folder.path().join("map.txt"), "title song/isle\n").unwrap();
    std::fs::write(folder.path().join("sounds/song/isle.ogg"), "no recording").unwrap();
    let map = Map::from_path(folder.path()).unwrap();
    h.client.res.set_map(Some(&map));
    let song = vec![MsgPart::Name("song/isle".to_owned()); 50];
    h.client.voice.alert(&song);
    let failures = |h: &Harness| h.log_text().matches("couldn't load").count();
    assert_eq!(failures(&h), 1);
    h.client.res.set_map(None);
    h.client.voice.previous();
    assert_eq!(failures(&h), 2);
}

/// Each line of a help file takes many times its size once it is read.
#[test]
fn a_help_file_over_the_limit_is_ignored() {
    let user = tempfile::tempdir().unwrap();
    let ui = user.path().join("mods/lands/ui");
    std::fs::create_dir_all(&ui).unwrap();
    std::fs::write(ui.join("menu_help.txt"), "1\n".repeat(1 << 20)).unwrap();
    let config = soundrts::config::Config {
        mods: "lands".to_owned(),
        ..Default::default()
    };
    let h = Harness::with_player_folder("en", Script::new(), config, user);
    assert!(h.client.res.menu_help().is_empty());
    let problems: Vec<String> = h
        .client
        .res
        .problems()
        .iter()
        .map(|p| p.to_string())
        .collect();
    assert_eq!(
        problems,
        ["lands/ui/menu_help.txt: 2097152 bytes, more than 262144; it is ignored"]
    );
}

/// It took 22 seconds when each mention read the mod again, in what a mod
/// needs or in the mods of a campaign.
#[test]
fn a_mod_that_is_named_many_times_is_read_once() {
    let user = tempfile::tempdir().unwrap();
    let lands = user.path().join("mods/lands");
    std::fs::create_dir_all(&lands).unwrap();
    std::fs::write(
        lands.join("mod.txt"),
        format!("mods {}", "lands,gone,Lands,".repeat(15_000)),
    )
    .unwrap();
    let config = Default::default();
    let mut h = Harness::with_player_folder("en", Script::new(), config, user);
    let start = std::time::Instant::now();
    h.client.res.set_mods(&"lands,".repeat(16_000));
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    assert_eq!(h.client.res.loaded_mod_names(), ["lands"]);
    let saga = lands.join("single/saga");
    std::fs::create_dir_all(&saga).unwrap();
    std::fs::write(saga.join("mods.txt"), "lands,".repeat(50_000)).unwrap();
    let saga = h.client.res.campaign(Some("lands"), "saga").unwrap();
    assert_eq!(saga.mods, None);
    let problems: Vec<String> = saga.problems.iter().map(|p| p.to_string()).collect();
    assert_eq!(
        problems,
        ["lands/single/saga/mods.txt: 300000 bytes, more than 262144; it is ignored"]
    );
}
