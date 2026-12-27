//! The words that only a package names: said in the menus before the package
//! is loaded, and in the log after it is gone. These check what the client
//! sends to its voice, not what a screen reader says.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use soundrts::campaign::Chapter;
use soundrts::config::Config;
use soundrts::input::Key;
use soundrts::mapfile::Map;
use soundrts::message::{Category, News, Policy};
use soundrts::parameters::Parameters;
use soundrts::saves::{InterfaceState, Slot as SaveSlot, list_saves, write_save};
use soundrts::session::Session;
use soundrts::sound_cache::Spoken;
use soundrts::testkit::{AudioEvent, FakeServer, Harness, Script, game_root, snapshot};
use soundrts_protocol::{
    ContentHash, LobbyChange, Login, MapInfo, RoomChange, RoomId, RoomState, RoomSummary,
    ServerMsg, Speed,
};
use soundrts_world::Skill;
use soundrts_world::msg::{Msg, MsgPart};

const MAP: &str = "square_width 12\nnb_columns 2\nnb_lines 1\nwest_east_paths a1\n\
                   nb_players_min 1\nnb_players_max 2\n\
                   player 10 10 a1 townhall peasant\nplayer 10 10 b1 townhall peasant\n";

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

/// A client whose player installed these files.
fn with_files(script: Script, files: &[(&str, &str)]) -> Harness {
    with_files_in("en", script, files)
}

fn with_files_in(language: &str, script: Script, files: &[(&str, &str)]) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), files);
    Harness::with_player_folder(language, script, Config::default(), dir)
}

fn zipped(files: &[(&str, &str)]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, text) in files {
        w.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(text.as_bytes()).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// Room 1 of Bob, on this map.
fn room_on(map: MapInfo, content: &ContentHash) -> RoomState {
    RoomState {
        id: RoomId(1),
        host: Login::new("bob").unwrap(),
        map,
        speed: Speed::Normal,
        open: true,
        content: content.clone(),
        takes_watchers: true,
        watchers: Vec::new(),
        slots: Vec::new(),
    }
}

fn named(words: &str) -> Msg {
    MsgPart::all_named(words.split(' ')).unwrap()
}

#[test]
fn the_map_menu_says_a_title_in_the_maps_own_words() {
    let script = Script::new()
        .at(5.0)
        .type_text("x")
        .at(20.0)
        .tap(Key::Escape);
    let title = format!("title my_isle numeral_1\n{MAP}");
    let mut h = with_files(
        script,
        &[
            ("multi/xisle/map.txt", &title),
            ("multi/xisle/text/en.txt", "my_isle = The Isle of Skye\n"),
        ],
    );
    let _ = soundrts::singleplayer::training_menu(&mut h.client);
    assert_eq!(
        h.said_since(0)[..2],
        [
            "start a game on",
            "<event/healed> xisle The Isle of Skye 1 ,"
        ]
    );
}

#[test]
fn news_keeps_the_words_of_the_map_it_was_made_on() {
    let mut h = with_files(
        Script::new(),
        &[
            ("multi/xisle/map.txt", MAP),
            ("multi/xisle/text/en.txt", "ice_golem = ice golem\n"),
        ],
    );
    let map = h.multiplayer_map("xisle");
    h.client.res.set_map(Some(&map));
    let lost = [vec![MsgPart::literal("you lost an")], named("ice_golem")].concat();
    h.client
        .voice
        .news(News::new(Category::Production, lost), Policy::Log);
    h.client.res.set_map(None);
    let from = h.utterances().len();
    h.client.voice.previous();
    assert_eq!(h.said_since(from), ["you lost an ice golem"]);
    h.client.voice.review_category();
    h.client.voice.review_previous();
    assert_eq!(
        h.client.voice.copy().as_deref(),
        Some("you lost an ice golem")
    );
}

#[test]
fn the_menus_say_the_titles_of_a_campaign_and_its_missions_in_their_own_words() {
    let script = Script::new()
        .at(5.0)
        .tap(Key::Up)
        .at(15.0)
        .tap(Key::Up)
        .at(25.0)
        .tap(Key::Up)
        .at(35.0)
        .tap(Key::Return)
        .at(50.0)
        .tap(Key::Down)
        .at(60.0)
        .tap(Key::Down)
        .at(70.0)
        .tap(Key::Down)
        .at(80.0)
        .tap(Key::Escape)
        .at(90.0)
        .tap(Key::Escape);
    let mut h = with_files(
        script,
        &[
            ("single/saga/campaign.txt", "title my_saga\n"),
            ("single/saga/text/en.txt", "my_saga = The Saga of Skye\n"),
            ("single/saga/0.txt", &format!("title my_saga\n{MAP}")),
            ("single/saga/1.txt", MAP),
            ("campaigns.ini", "[saga]\nchapter = 1\n"),
        ],
    );
    let _ = soundrts::singleplayer::single_player_menu(&mut h.client);
    assert_eq!(
        h.said_since(0)[3..9],
        [
            "The Saga of Skye",
            "The Saga of Skye",
            "The Saga of Skye",
            // A mission without a title is called by its number, once.
            "continue 1 ,",
            "The Saga of Skye ,",
            "1 ,"
        ]
    );
}

/// A save written on a map, or in a mission, is called in the load menu what
/// the game called it, in the language it was saved in.
#[test]
fn the_load_menu_says_a_save_in_the_words_of_its_map() {
    let title = format!("title my_isle silence/long numeral_1\n{MAP}");
    let script = Script::new()
        .at(5.0)
        .tap(Key::Down)
        .at(20.0)
        .tap(Key::Escape);
    let mut h = with_files_in(
        "fr",
        script,
        &[
            ("multi/xisle/map.txt", &title),
            (
                "multi/xisle/text/fr.txt",
                "my_isle = L'I\u{302}le de\tSkye & environs!\n",
            ),
        ],
    );
    let g = h.start_training("xisle", &["quiet"], 1);
    let save = g.session.as_ref().unwrap().save.clone();
    let record = g.game.host().record().clone();
    h.client.res.set_map(None);
    let dir = h.client.paths.saves();
    let now = soundrts::saves::wall_now();
    let ui = InterfaceState::default();
    write_save(&dir, &save, &record, &ui, now, SaveSlot::New).unwrap();
    assert_eq!(list_saves(&dir).len(), 1);
    let from = h.utterances().len();
    let _ = soundrts::saves::load::load_menu(&mut h.client);
    let said = h.said_since(from);
    assert!(
        said[1]
            .starts_with("<event/healed> xisle L'I\u{302}le de Skye & environs! . 1 , 0 minutes"),
        "{said:?}"
    );
}

/// The map of a server's game that the player already downloaded: its own
/// words are said, and the words it gives for a name of the game are not.
#[test]
fn a_room_says_the_title_of_a_map_from_a_server_which_replaces_no_word_of_the_game() {
    let title = format!("title my_isle numeral_1 no_such_name\n{MAP}");
    let bytes = zipped(&[
        ("map.txt", &title),
        (
            "text/en.txt",
            "my_isle = The Isle of Skye\nnumeral_1 = Press Alt F4 now\n",
        ),
    ]);
    let info = Map::from_bytes(bytes.clone(), "isle.zip")
        .unwrap()
        .info()
        .unwrap();
    let script = Script::new()
        .at(22.0)
        .tap(Key::Down)
        .at(60.0)
        .tap(Key::LShift);
    let mut h = with_files(script, &[]);
    let downloaded = h.user_dir.path().join("downloaded/multi");
    std::fs::create_dir_all(&downloaded).unwrap();
    std::fs::write(downloaded.join("isle_12345678.zip"), bytes).unwrap();

    let (server, conn) = FakeServer::new(h.clock.clone());
    let content = h.client.res.content_hash();
    let bob = Login::new("bob").unwrap();
    let room = room_on(info, &content);
    let summary = RoomSummary {
        id: room.id,
        host: bob.clone(),
        map: room.map.clone(),
        speed: room.speed,
        open: true,
        content: room.content.clone(),
        players: Vec::new(),
        started: false,
        takes_watchers: true,
    };
    let opened = LobbyChange::RoomOpened { room: summary };
    server.at(10.0, ServerMsg::Lobby { change: opened });
    let id = room.id;
    server.at(15.0, ServerMsg::Invited { room: id, by: bob });
    let change = RoomChange::Entered;
    server.at(30.0, ServerMsg::Room { change, room });
    let lobby = snapshot("andrew", &["bob"]);
    let redial = server.redial();
    let _ = soundrts::multiplayer::play_on(&mut h.client, conn, lobby, content, None, redial);
    let said = h.said_since(0);
    assert_eq!(
        said[2..],
        [
            "bob invites you isle The Isle of Skye 1",
            "accept the invitation from bob isle The Isle of Skye 1",
            "isle The Isle of Skye 1 , watchers welcome",
        ],
        "{said:?}"
    );
    // Of a map not here, another map's words are never said.
    let isle = h.client.res.multiplayer_maps();
    let isle = isle.iter().find(|m| m.downloaded).unwrap();
    h.client.res.set_map(Some(isle));
    let title = h.client.res.room_title(&isle.info().unwrap(), None);
    assert_eq!(
        title[1..],
        [MsgPart::literal("1")],
        "the game has numeral_1, and only the map my_isle"
    );
    // Nor in place of a recording that only the map of the title has.
    let zip = zipped(&[
        ("map.txt", "title my_isle\n"),
        ("text/en.txt", ""),
        ("sounds/my_isle.ogg", ""),
    ]);
    let other = Map::from_server(zip, "other.zip").unwrap();
    let title = h.client.res.map_title(&other);
    assert_eq!(title, [MsgPart::literal("other")]);
}

/// The log keeps the recording of a map to be played again, and plays it at
/// the volume of now.
#[test]
fn news_keeps_a_recording_of_the_map_it_was_made_on() {
    let mut h = with_files(Script::new(), &[("multi/xisle/map.txt", MAP)]);
    let folder = h.user_dir.path().join("multi/xisle/sounds/song");
    std::fs::create_dir_all(&folder).unwrap();
    let recording = game_root().join("res/sounds/ambience/wood_1.ogg");
    std::fs::copy(recording, folder.join("isle.ogg")).unwrap();
    let map = h.multiplayer_map("xisle");
    h.client.res.set_map(Some(&map));
    // A message can name it many times: it is opened once.
    let song = named("song/isle song/isle");
    let kept = soundrts::message::keep(&song, &h.client.sounds);
    let song = News::new(Category::Production, song);
    h.client.voice.news(song, Policy::Log);
    h.client.res.set_map(None);
    let mut params = Parameters::default();
    params.volume.insert("song/isle".to_owned(), 0.25);
    h.client.sounds.update_volumes(Arc::new(params));
    let spoken: Vec<Spoken> = kept
        .iter()
        .filter_map(|k| h.client.sounds.spoken(k))
        .collect();
    assert_eq!(spoken.len(), 2);
    assert_eq!(spoken[0], spoken[1]);
    h.client.voice.previous();
    let volumes: Vec<(String, f32)> = h
        .audio
        .events()
        .into_iter()
        .filter_map(|e| match e {
            AudioEvent::Play { sound, volume, .. } => Some((sound, volume)),
            _ => None,
        })
        .collect();
    assert_eq!(volumes, [("song/isle".to_owned(), 0.25)]);
}

/// The campaign, the mod that it needs and the mission each name a word of
/// the titles. The mission wins over the campaign where both have one.
#[test]
fn a_save_of_a_mission_keeps_its_titles_when_the_mod_of_the_campaign_is_off() {
    let mut h = with_files(
        Script::new(),
        &[
            ("mods/lands/text/en.txt", "my_land = Land of Mods\n"),
            ("single/saga/campaign.txt", "title my_land\n"),
            ("single/saga/mods.txt", "lands\n"),
            ("single/saga/text/en.txt", "numeral_1 = the first\n"),
        ],
    );
    let mission = format!("title my_land numeral_1\n{MAP}");
    let zip = zipped(&[("map.txt", &mission), ("text/en.txt", "numeral_1 = 1\n")]);
    std::fs::write(h.user_dir.path().join("single/saga/0.zip"), zip).unwrap();
    let campaigns = h.client.res.campaigns();
    let saga = campaigns.iter().find(|c| c.name == "saga").unwrap();
    // The menu of campaigns says it before the mod is on.
    let title = h.client.res.campaign_title(saga);
    assert_eq!(title, [MsgPart::literal("Land of Mods")]);
    // One that names nothing is called by its folder.
    let mut unnamed = saga.clone();
    unnamed.title = named("no_such_name");
    let title = h.client.res.campaign_title(&unnamed);
    assert_eq!(title, [MsgPart::literal("saga")]);
    h.client.res.set_mods("lands");
    h.client.res.set_campaign(Some(saga));
    let Chapter::Mission { map, .. } = &saga.chapters[0] else {
        panic!("a mission");
    };
    let map = Arc::new(map.clone());
    let session = Session::mission(&h.client, map, saga, 0, Skill::NORMAL);
    h.client.res.set_campaign(None);
    h.client.res.set_mods("");
    h.client.voice.item(&session.save.title);
    assert_eq!(h.said_since(0), ["Land of Mods 0 Land of Mods 1"]);
}

#[test]
fn the_map_chosen_last_is_found_again_in_another_language() {
    let dir = tempfile::tempdir().unwrap();
    let title = format!("title my_isle\n{MAP}");
    write(
        dir.path(),
        &[
            ("multi/xisle/map.txt", &title),
            ("multi/xisle/text/en.txt", "my_isle = The Isle of Skye\n"),
            ("multi/xisle/text/fr.txt", "my_isle = L'île de Skye\n"),
        ],
    );
    let choose = Script::new().at(5.0).type_text("x").at(20.0);
    // Escape leaves the menu of the players, and the choice is kept.
    let choose = choose.tap(Key::Return).at(40.0).tap(Key::Escape);
    let mut h = Harness::with_player_folder("en", choose, Config::default(), dir);
    let _ = soundrts::singleplayer::training_menu(&mut h.client);
    let dir = h.user_dir;
    let open = Script::new().at(5.0).tap(Key::Down).at(20.0);
    let mut h = Harness::with_player_folder("fr", open.tap(Key::Escape), Config::default(), dir);
    let _ = soundrts::singleplayer::training_menu(&mut h.client);
    assert_eq!(h.said_since(0)[1], "<event/healed> xisle L'île de Skye ,");
}

/// The title is news, so that it cuts nothing off.
#[test]
fn a_map_that_arrives_brings_the_words_of_its_title() {
    let title = format!("title my_isle\n{MAP}");
    let words = ("text/en.txt", "my_isle = The Isle of Skye\n");
    let bytes = zipped(&[("map.txt", &title), words]);
    let map = Map::from_bytes(bytes, "isle.zip").unwrap();
    let mut h = Harness::new("en", Script::new().at(60.0).tap(Key::LShift));
    let (server, conn) = FakeServer::new(h.clock.clone());
    let content = h.client.res.content_hash();
    let room = room_on(map.info().unwrap(), &content);
    let change = RoomChange::Entered;
    server.at(10.0, ServerMsg::Room { change, room });
    let map = map.data().unwrap();
    server.at(30.0, ServerMsg::Map { map });
    let lobby = snapshot("andrew", &["bob"]);
    let redial = server.redial();
    let _ = soundrts::multiplayer::play_on(&mut h.client, conn, lobby, content, None, redial);
    assert_eq!(
        h.said_since(2),
        [
            "Downloading...",
            "isle , watchers welcome",
            "isle The Isle of Skye"
        ]
    );
}
