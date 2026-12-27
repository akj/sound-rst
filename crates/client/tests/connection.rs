//! The connection to a server against servers that misbehave: one that
//! floods the client, one that stops reading. Each is a bare WebSocket
//! server on 127.0.0.1 written here. And a slow link to a real server.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use soundrts::config::Config;
use soundrts::input::Key;
use soundrts::multiplayer;
use soundrts::net::conn::{self, EVENT_QUEUE, NetEvent};
use soundrts::testkit::{Cable, Harness, Script, test_server};
use soundrts_protocol::*;
use soundrts_world::msg::{Phrase, msg};
use tokio_tungstenite::tungstenite::{self, Message};

fn hello() -> ClientMsg {
    ClientMsg::Hello {
        protocol: PROTOCOL_VERSION,
        login: Login::new("andrew").unwrap(),
        content: ContentHash::new("x").unwrap(),
    }
}

fn welcome() -> ServerMsg {
    ServerMsg::Welcome {
        lobby: LobbySnapshot {
            server_name: ServerName::new("bad").unwrap(),
            you: Login::new("andrew").unwrap(),
            players: Vec::new(),
            rooms: Vec::new(),
            chat: Vec::new(),
        },
    }
}

fn line(i: usize) -> ServerMsg {
    ServerMsg::Chat {
        line: ChatLine {
            channel: Channel::Lobby,
            from: Login::new("flood").unwrap(),
            watcher: false,
            text: ChatText::clean(&format!("{i} {}", "x".repeat(390))).unwrap(),
        },
    }
}

/// A server for one client on its own thread: it welcomes the client,
/// then runs `then` on the socket.
fn bad_server<F, Fut>(then: F) -> SocketAddr
where
    F: FnOnce(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    bad_server_with(welcome(), then)
}

/// A server as [`bad_server`], with its own welcome.
fn bad_server_with<F, Fut>(welcome: ServerMsg, then: F) -> SocketAddr
where
    F: FnOnce(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()>,
{
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            listener.set_nonblocking(true).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.next().await;
            ws.send(Message::Text(welcome.to_json().into()))
                .await
                .unwrap();
            then(ws).await;
        });
    });
    addr
}

#[test]
fn a_server_that_welcomes_with_more_players_than_a_client_keeps_is_refused() {
    let mut welcome = welcome();
    let ServerMsg::Welcome { lobby } = &mut welcome else {
        unreachable!()
    };
    lobby.players = (0..=soundrts::net::lobby::MAX_LOBBY_PLAYERS)
        .map(|i| LobbyPlayer {
            login: Login::new(format!("p{i}")).unwrap(),
            whereabouts: Whereabouts::Lobby,
        })
        .collect();
    let addr = bad_server_with(welcome, |ws| async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        drop(ws);
    });
    let opened = conn::open(&addr.into(), hello(), Duration::from_secs(5));
    assert_eq!(
        opened.err(),
        Some(conn::ConnectError::NotAServer("too many players".into()))
    );
}

#[test]
fn a_server_that_floods_the_client_waits_for_it() {
    const TOTAL: usize = 100_000;
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    let addr = bad_server(move |mut ws| async move {
        for i in 0..TOTAL {
            if ws
                .send(Message::Text(line(i).to_json().into()))
                .await
                .is_err()
            {
                return;
            }
            counter.store(i + 1, Ordering::SeqCst);
        }
    });
    let (mut conn, _) = conn::open(&addr.into(), hello(), Duration::from_secs(5)).unwrap();
    // The client reads nothing for a while: the server cannot send it all
    // (about 40 MB), the socket's buffers and the queue being full.
    std::thread::sleep(Duration::from_secs(2));
    let stalled = sent.load(Ordering::SeqCst);
    assert!(
        stalled < TOTAL / 2,
        "{stalled} messages sent to a client that reads none"
    );
    // Then everything comes, in order, as the client reads.
    let mut got = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    while got < TOTAL {
        match conn.poll() {
            Some(NetEvent::Msg(m)) => {
                assert_eq!(m, line(got));
                got += 1;
            }
            Some(NetEvent::Closed(r)) => panic!("closed after {got}: {r}"),
            Some(NetEvent::Frame(f, _)) => panic!("a frame after {got}: {f:?}"),
            None => {
                assert!(Instant::now() < deadline, "{got} messages read");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    const { assert!(EVENT_QUEUE < TOTAL) };
}

#[test]
fn a_frame_that_cannot_be_decompressed_ends_the_connection() {
    let addr = bad_server(|mut ws| async move {
        // The last block of a stream, then a message like any other.
        for m in [
            Message::Binary(vec![3, 0].into()),
            Message::Text(line(1).to_json().into()),
        ] {
            ws.send(m).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let (mut conn, _) = conn::open(&addr.into(), hello(), Duration::from_secs(5)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let event = loop {
        if let Some(event) = conn.poll() {
            break event;
        }
        assert!(Instant::now() < deadline, "nothing came");
        std::thread::sleep(Duration::from_millis(1));
    };
    let why = "cannot read a message from the server: the compressed stream ends";
    assert_eq!(event, NetEvent::Closed(why.into()));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(conn.poll(), None);
}

#[test]
fn a_connection_to_a_server_that_stops_reading_closes_in_time() {
    let addr = bad_server(|ws| async move {
        // Never reads again, and keeps the socket open.
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(ws);
    });
    let (mut conn, _) = conn::open(&addr.into(), hello(), Duration::from_secs(5)).unwrap();
    // Far more than the socket's buffers hold.
    conn.send(ClientMsg::Map {
        map: MapData {
            file_name: MapFileName::new("large.zip").unwrap(),
            bytes: MapBytes::new(vec![7; 15_000_000]).unwrap(),
        },
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(conn.poll(), None);
    let _alone = closing_alone();
    let start = Instant::now();
    drop(conn);
    conn::finish_closing();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "closing took {:?}",
        start.elapsed()
    );
}

#[test]
fn dropping_a_connection_does_not_wait_for_a_server_that_does_not_answer_the_close() {
    let dropped: Vec<_> = (0..10)
        .map(|_| {
            let addr = bad_server(|ws| async move {
                tokio::time::sleep(Duration::from_secs(60)).await;
                drop(ws);
            });
            conn::open(&addr.into(), hello(), Duration::from_secs(5)).unwrap()
        })
        .collect();
    // Each waits a second for the answer, on its own thread.
    let start = Instant::now();
    drop(dropped);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "dropping took {:?}",
        start.elapsed()
    );
}

/// Held by a test that waits for connections to close: the program keeps one
/// list of them, and a test that waits for all takes those of the others.
fn closing_alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[test]
fn a_server_is_told_that_the_player_leaves_before_the_program_ends() {
    let _alone = closing_alone();
    let (told, closed) = mpsc::channel();
    let addr = bad_server(move |mut ws| async move {
        // More than the client keeps: it stops to hand them over.
        for _ in 0..conn::EVENT_QUEUE + 10 {
            let again = Message::Text(welcome().to_json().into());
            ws.send(again).await.unwrap();
        }
        while let Some(Ok(m)) = ws.next().await {
            told.send(m).unwrap();
        }
    });
    let (mut connection, _) = conn::open(&addr.into(), hello(), Duration::from_secs(5)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    connection.send(ClientMsg::LeaveGame);
    drop(connection);
    conn::finish_closing();
    let told: Vec<_> = closed.try_iter().collect();
    let leave = Message::Text(ClientMsg::LeaveGame.to_json().into());
    assert!(
        matches!(&told[..], [m, Message::Close(_)] if *m == leave),
        "{told:?}"
    );
}

#[test]
fn a_player_who_comes_back_at_once_is_welcomed_after_the_server_took_them_out() {
    let _alone = closing_alone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (event, events) = mpsc::channel();
    std::thread::spawn(move || {
        for (i, stream) in listener.incoming().take(2).enumerate() {
            event.send(format!("{i} came")).unwrap();
            let event = event.clone();
            std::thread::spawn(move || {
                let mut ws = tungstenite::accept(stream.unwrap()).unwrap();
                ws.read().unwrap();
                ws.send(Message::Text(welcome().to_json().into())).unwrap();
                // Slow to take the player out.
                while !matches!(ws.read(), Ok(Message::Close(_)) | Err(_)) {}
                std::thread::sleep(Duration::from_millis(300));
                let _ = event.send(format!("{i} left"));
                while ws.read().is_ok() {}
            });
        }
    });
    let open = || conn::open(&addr.into(), hello(), Duration::from_secs(5)).unwrap();
    drop(open());
    let _back = open();
    let first: Vec<_> = events.iter().take(3).collect();
    assert_eq!(first, ["0 came", "0 left", "1 came"]);
}

/// A player at the menus, in real time; the window stays open.
fn player(script: Script) -> Harness {
    let config = Config {
        login: soundrts::config::Login::parse("andrew").unwrap(),
        wait_delay_per_character: 0.01,
        ..Config::default()
    };
    let h = Harness::with_config("en", script.keep_open(), config);
    h.clock.follow_real_time();
    h
}

/// What the player of `script` hears, after an alert, while the client
/// connects to `addr` from the menus.
fn said_while_connecting(addr: SocketAddr, script: Script) -> Vec<String> {
    let mut h = player(script);
    h.client.voice.alert(&msg(Phrase::NoServerFound));
    let left = multiplayer::connect(&mut h.client, &addr.into(), None);
    assert_eq!(left, Ok(()));
    h.said_since(0)
}

#[test]
fn escape_gives_up_a_server_that_does_not_answer_and_the_menu_keys_work_meanwhile() {
    // Takes the connection and never answers the WebSocket handshake.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let script = Script::new()
        .wait_for("processing")
        .tap(Key::F5)
        .wait_for("no server found")
        .tap(Key::Down)
        .wait_for("cancel")
        .tap(Key::Escape);
    let said = said_while_connecting(addr, script);
    let alert = "no server found";
    assert_eq!(said, [alert, "processing", alert, "cancel", "cancel"]);
}

#[test]
fn escape_gives_up_a_server_that_takes_the_hello_and_does_not_welcome() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (told, closed) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        while let Ok(m) = ws.read() {
            told.send(m).unwrap();
        }
    });
    let script = Script::new()
        .wait_for("processing")
        .tap(Key::Escape)
        .tap(Key::Escape);
    let said = said_while_connecting(addr, script);
    assert_eq!(said, ["no server found", "processing", "cancel"]);
    // The server hears that the player it was about to welcome is gone.
    let told: Vec<_> = closed.iter().collect();
    assert!(
        matches!(&told[..], [Message::Text(_), Message::Close(_)]),
        "{told:?}"
    );
}

#[test]
fn escape_gives_up_the_list_of_servers_while_the_public_list_does_not_answer() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let script = Script::new()
        .wait_for("make a selection")
        .tap(Key::Down)
        .wait_for("list")
        .tap(Key::Return)
        .wait_for("processing")
        .tap(Key::Escape);
    let mut h = player(script);
    h.client.net_config.public_list_url = Some(format!("https://{addr}/servers.txt"));
    assert_eq!(multiplayer::multiplayer_menu(&mut h.client), Ok(()));
    assert_eq!(h.said_since(3), ["processing", "cancel"]);
}

#[test]
fn one_pass_of_the_menus_reads_a_bounded_number_of_messages() {
    let mut h = Harness::new("en", Script::new());
    let server = h.join_fake_server("andrew", &[]);
    for i in 0..200 {
        server.at(0.0, line(i));
    }
    soundrts::net::pump(&mut h.client);
    let read = h.client.net.as_ref().unwrap().chat.len();
    assert_eq!(read, soundrts::net::PUMP_LIMIT);
    for _ in 0..10 {
        soundrts::net::pump(&mut h.client);
    }
    assert_eq!(
        h.client.net.as_ref().unwrap().chat.len(),
        100,
        "the log keeps 100"
    );
}

/// Opens a connection to `addr` that pings a silent server after 0.2 s and
/// gives it up after 2 s.
fn quick_to_notice(addr: SocketAddr) -> conn::Connection {
    let dialer = conn::Dialer {
        address: addr.into(),
        trust: conn::Trust::built_in(),
        hello: hello(),
        timeout: Duration::from_secs(5),
        liveness: conn::Liveness {
            ping: Duration::from_millis(200),
            silence: Duration::from_secs(2),
        },
    };
    dialer.open().unwrap().0
}

#[test]
fn a_connection_to_a_server_that_stops_answering_is_lost() {
    let addr = bad_server(|ws| async move {
        // Neither reads nor sends again, and keeps the socket open, as a
        // server behind a pulled cable.
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(ws);
    });
    let mut conn = quick_to_notice(addr);
    let deadline = Instant::now() + Duration::from_secs(30);
    let reason = loop {
        match conn.poll() {
            Some(NetEvent::Closed(r)) => break r,
            Some(other) => panic!("{other:?}"),
            None => {
                assert!(Instant::now() < deadline, "the connection stayed open");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    assert_eq!(reason, "the server stopped answering");
}

#[test]
fn a_connection_to_a_server_that_answers_pings_stays_open() {
    let addr = bad_server(|mut ws| async move {
        // Reads, which answers the client's pings, and sends nothing.
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(Ok(_)) = ws.next().await {}
        })
        .await;
    });
    let mut conn = quick_to_notice(addr);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        if let Some(e) = conn.poll() {
            panic!("{e:?} after {:?}", start.elapsed());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_connection_given_up_while_it_opens_stops_at_once() {
    // Takes the connection and never answers the WebSocket handshake.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let held = std::thread::spawn(move || listener.accept().map(|(s, _)| s));
    let dialer = conn::Dialer {
        address: addr.into(),
        trust: conn::Trust::built_in(),
        hello: hello(),
        timeout: Duration::from_secs(60),
        liveness: conn::Liveness::default(),
    };
    let mut opening = dialer.start();
    let _socket = held.join().unwrap().unwrap();
    assert!(opening.poll().is_none());
    let _alone = closing_alone();
    let start = Instant::now();
    drop(opening);
    conn::finish_closing();
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "giving up took {:?}",
        start.elapsed()
    );
}

/// The next message of `conn` that `wanted` picks something of.
fn wait_for<T>(conn: &mut conn::Connection, wanted: impl Fn(ServerMsg) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match conn.poll() {
            Some(NetEvent::Msg(m)) => {
                if let Some(found) = wanted(m) {
                    return found;
                }
            }
            Some(other) => panic!("{other:?}"),
            None => {
                assert!(Instant::now() < deadline, "it never came");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[test]
fn a_map_that_crosses_the_link_for_longer_than_a_silence_may_last_arrives() {
    // Each end gives the other up after 2 s of silence. The map takes 4 s
    // each way: 300 KB, a third more on the wire, at 100 KB a second.
    let server = test_server(5, |c| {
        c.heartbeat_interval = Duration::from_millis(500);
        c.heartbeat_timeout = Duration::from_secs(2);
    });
    let cable = Cable::slow(server.local_addr(), 100_000);
    let sent = MapData {
        file_name: MapFileName::new("large.zip").unwrap(),
        bytes: MapBytes::new(vec![7; 300_000]).unwrap(),
    };
    let hash = sent.hash();
    let mut host = quick_to_notice(cable.addr());
    host.send(ClientMsg::CreateRoom {
        map: MapInfo {
            file_name: sent.file_name.clone(),
            hash: hash.clone(),
            title: Vec::new(),
            nb_players_min: 2,
            nb_players_max: 2,
        },
        speed: Speed::Normal,
        open: true,
        watchers: true,
    });
    wait_for(&mut host, |m| {
        matches!(m, ServerMsg::SendMap { .. }).then_some(())
    });
    host.send(ClientMsg::Map { map: sent.clone() });
    let room = wait_for(&mut host, |m| match m {
        ServerMsg::Room { room, .. } => Some(room.id),
        _ => None,
    });

    let mut guest = quick_to_notice(cable.addr());
    guest.send(ClientMsg::JoinRoom { room });
    guest.send(ClientMsg::GetMap { hash });
    let received = wait_for(&mut guest, |m| match m {
        ServerMsg::Map { map } => Some(map),
        _ => None,
    });
    assert!(received == sent, "another map came");
}
