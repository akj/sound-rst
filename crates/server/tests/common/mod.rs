//! A real server on a free local port, and WebSocket clients that speak
//! the protocol to it.

#![allow(dead_code)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use soundrts_protocol::game::Inflater;
use soundrts_protocol::*;
use soundrts_server::{ServerConfig, ServerHandle};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// Long enough for a slow machine; only a failing test waits this long.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Starts a server on 127.0.0.1 and a free port, with `tweak` applied to
/// the defaults.
pub fn server(tweak: impl FnOnce(&mut ServerConfig)) -> ServerHandle {
    let mut config = ServerConfig {
        name: server_name("test"),
        ip: Ipv4Addr::LOCALHOST.into(),
        port: 0,
        ..ServerConfig::default()
    };
    tweak(&mut config);
    soundrts_server::start(config).expect("server starts")
}

pub fn server_name(s: &str) -> ServerName {
    ServerName::new(s).unwrap()
}

pub fn login(s: &str) -> Login {
    Login::new(s).unwrap()
}

pub fn content() -> ContentHash {
    ContentHash::new("content1").unwrap()
}

pub fn chat(s: &str) -> ChatText {
    ChatText::clean(s).unwrap()
}

/// A map for `min` to `max` players, and its file.
pub fn map(min: u8, max: u8) -> (MapInfo, MapData) {
    let bytes = format!("title 1000\nnb_players_min {min}\nnb_players_max {max}\n").into_bytes();
    map_of(bytes, min, max)
}

/// A map for 2 to 4 players, with a comment that makes its file `size`
/// bytes long.
pub fn large_map(size: usize) -> (MapInfo, MapData) {
    let mut bytes = b"title 1000\nnb_players_min 2\nnb_players_max 4\n; ".to_vec();
    bytes.resize(size - 1, b'x');
    bytes.push(b'\n');
    map_of(bytes, 2, 4)
}

fn map_of(bytes: Vec<u8>, min: u8, max: u8) -> (MapInfo, MapData) {
    let file_name = MapFileName::new("test.txt").unwrap();
    let info = MapInfo {
        file_name: file_name.clone(),
        hash: MapHash::of(&bytes),
        title: vec![soundrts_world::msg::MsgPart::Name("ambience/path".into())],
        nb_players_min: min,
        nb_players_max: max,
    };
    let data = MapData {
        file_name,
        bytes: MapBytes::new(bytes).unwrap(),
    };
    (info, data)
}

pub fn lobby(change: LobbyChange) -> ServerMsg {
    ServerMsg::Lobby { change }
}

pub fn moved(login: &Login, whereabouts: Whereabouts) -> ServerMsg {
    lobby(LobbyChange::PlayerMoved {
        player: LobbyPlayer {
            login: login.clone(),
            whereabouts,
        },
    })
}

pub fn refused(reason: Refusal) -> ServerMsg {
    ServerMsg::Refused { reason }
}

pub fn human(login: &Login) -> SlotPlayer {
    SlotPlayer::Human(login.clone())
}

/// A message from the server: JSON, or a binary frame of a game.
#[derive(Debug)]
pub enum Frame {
    Msg(ServerMsg),
    Binary(Vec<u8>),
}

pub struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub login: Login,
    inflater: Inflater,
}

impl Client {
    /// Connects without saying hello.
    pub async fn connect(addr: SocketAddr) -> Client {
        let (ws, _) = tokio::time::timeout(
            TIMEOUT,
            tokio_tungstenite::connect_async(format!("ws://{addr}")),
        )
        .await
        .expect("connects in time")
        .expect("connects");
        Client {
            ws,
            login: login("nobody"),
            inflater: Inflater::default(),
        }
    }

    /// Connects with a receive buffer of `bytes` in the kernel, so that a
    /// client that stops reading soon stops the server's writes, and says
    /// hello with `name`.
    pub async fn hello_with_small_buffer(
        addr: SocketAddr,
        name: &str,
        bytes: u32,
    ) -> (Client, LobbySnapshot) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(bytes).unwrap();
        let tcp = tokio::time::timeout(TIMEOUT, socket.connect(addr))
            .await
            .expect("connects in time")
            .expect("connects");
        let (ws, _) =
            tokio_tungstenite::client_async(format!("ws://{addr}"), MaybeTlsStream::Plain(tcp))
                .await
                .expect("handshake");
        let mut c = Client {
            ws,
            login: login("nobody"),
            inflater: Inflater::default(),
        };
        c.send(ClientMsg::Hello {
            protocol: PROTOCOL_VERSION,
            login: login(name),
            content: content(),
        })
        .await;
        match c.recv().await {
            ServerMsg::Welcome { lobby } => {
                c.login = lobby.you.clone();
                (c, lobby)
            }
            other => panic!("expected a welcome, got {other:?}"),
        }
    }

    /// Connects and says hello with `name`, and returns the lobby the
    /// server sent back. The client's login is the one the server gave.
    pub async fn hello(addr: SocketAddr, name: &str) -> (Client, LobbySnapshot) {
        Client::hello_with(addr, name, content()).await
    }

    pub async fn hello_with(
        addr: SocketAddr,
        name: &str,
        content: ContentHash,
    ) -> (Client, LobbySnapshot) {
        let mut c = Client::connect(addr).await;
        c.send(ClientMsg::Hello {
            protocol: PROTOCOL_VERSION,
            login: login(name),
            content,
        })
        .await;
        match c.recv().await {
            ServerMsg::Welcome { lobby } => {
                c.login = lobby.you.clone();
                (c, lobby)
            }
            other => panic!("expected a welcome, got {other:?}"),
        }
    }

    pub async fn send(&mut self, msg: ClientMsg) {
        self.send_text(&msg.to_json()).await;
    }

    pub async fn send_text(&mut self, text: &str) {
        self.ws
            .send(Message::Text(text.into()))
            .await
            .expect("sends");
    }

    /// The TCP socket under the WebSocket, to send what a WebSocket would
    /// not.
    pub fn tcp(&mut self) -> &mut TcpStream {
        match self.ws.get_mut() {
            MaybeTlsStream::Plain(tcp) => tcp,
            _ => unreachable!("tests use plain TCP"),
        }
    }

    /// Sends, whether or not the server still reads.
    pub async fn send_text_lossy(&mut self, text: &str) {
        let _ = self.ws.send(Message::Text(text.into())).await;
    }

    pub async fn send_binary(&mut self, bytes: &[u8]) {
        self.ws
            .send(Message::Binary(bytes.to_vec().into()))
            .await
            .expect("sends");
    }

    /// Pings the server, which answers with the same bytes.
    pub async fn ping(&mut self, bytes: &[u8]) {
        self.ws
            .send(Message::Ping(bytes.to_vec().into()))
            .await
            .expect("sends");
    }

    /// The next message; fails the test if none comes in time. Pings and
    /// binary frames do not count.
    pub async fn recv(&mut self) -> ServerMsg {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let msg = tokio::time::timeout_at(deadline, self.ws.next())
                .await
                .unwrap_or_else(|_| panic!("{}: no message in time", self.login))
                .unwrap_or_else(|| panic!("{}: connection closed", self.login))
                .unwrap_or_else(|e| panic!("{}: connection error: {e}", self.login));
            match msg {
                Message::Text(text) => {
                    return ServerMsg::from_json(&text)
                        .unwrap_or_else(|e| panic!("cannot read {text}: {e}"));
                }
                Message::Close(_) => panic!("{}: connection closed", self.login),
                // The frames after it are compressed against it.
                Message::Binary(bytes) => {
                    self.inflater.inflate(&bytes).expect("decompresses");
                }
                _ => {}
            }
        }
    }

    /// The next message or binary frame, if one comes within `wait`.
    /// `None` too if the connection is closed.
    pub async fn frame_within(&mut self, wait: Duration) -> Option<Frame> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let msg = tokio::time::timeout_at(deadline, self.ws.next())
                .await
                .ok()??;
            match msg.ok()? {
                Message::Text(text) => {
                    return Some(Frame::Msg(
                        ServerMsg::from_json(&text)
                            .unwrap_or_else(|e| panic!("cannot read {text}: {e}")),
                    ));
                }
                Message::Binary(bytes) => {
                    let frame = self.inflater.inflate(&bytes);
                    return Some(Frame::Binary(frame.expect("decompresses")));
                }
                Message::Close(_) => return None,
                _ => {}
            }
        }
    }

    /// The next message or binary frame; fails the test if none comes in
    /// time.
    pub async fn frame(&mut self) -> Frame {
        match self.frame_within(TIMEOUT).await {
            Some(f) => f,
            None => panic!("{}: no message in time, or closed", self.login),
        }
    }

    pub async fn expect(&mut self, expected: ServerMsg) {
        let got = self.recv().await;
        assert_eq!(got, expected, "{} got the wrong message", self.login);
    }

    /// Expects the server to close the connection, with nothing before.
    pub async fn expect_closed(&mut self) {
        loop {
            let msg = tokio::time::timeout(TIMEOUT, self.ws.next())
                .await
                .expect("closed in time");
            match msg {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                Some(Ok(Message::Text(text))) => panic!("expected a close, got {text}"),
                Some(Ok(_)) => {}
            }
        }
    }

    /// Skips messages until `expected`.
    pub async fn skip_to(&mut self, expected: &ServerMsg) {
        while self.recv().await != *expected {}
    }

    /// Skips messages until one that `pred` accepts, and returns it.
    pub async fn skip_until(&mut self, pred: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        loop {
            let msg = self.recv().await;
            if pred(&msg) {
                return msg;
            }
        }
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
        while let Ok(Some(Ok(_))) = tokio::time::timeout(TIMEOUT, self.ws.next()).await {}
    }
}

/// `n` clients said hello, the earlier ones having seen the later ones
/// arrive.
pub async fn clients(addr: SocketAddr, names: &[&str]) -> Vec<Client> {
    let mut all: Vec<Client> = Vec::new();
    for name in names {
        let (c, _) = Client::hello(addr, name).await;
        for other in &mut all {
            other
                .expect(lobby(LobbyChange::PlayerArrived {
                    player: LobbyPlayer {
                        login: c.login.clone(),
                        whereabouts: Whereabouts::Lobby,
                    },
                }))
                .await;
        }
        all.push(c);
    }
    all
}

/// Skips every client's messages to `last`.
pub async fn sync(clients: &mut [Client], last: &ServerMsg) {
    for c in clients {
        c.skip_to(last).await;
    }
}

/// `clients[host]` creates a room on `map` and uploads the map if asked;
/// every client is then past the host's move into the room.
pub async fn open_room(
    clients: &mut [Client],
    host: usize,
    (info, data): &(MapInfo, MapData),
    open: bool,
) -> RoomId {
    let h = &mut clients[host];
    h.send(ClientMsg::CreateRoom {
        map: info.clone(),
        speed: Speed::Fast4,
        open,
        watchers: true,
    })
    .await;
    // News of the lobby can come first, as of a room that closes late.
    let to_host = |m: &ServerMsg| !matches!(m, ServerMsg::Lobby { .. });
    let mut msg = h.skip_until(to_host).await;
    if msg
        == (ServerMsg::SendMap {
            hash: info.hash.clone(),
        })
    {
        h.send(ClientMsg::Map { map: data.clone() }).await;
        msg = h.skip_until(to_host).await;
    }
    let ServerMsg::Room {
        change: RoomChange::Entered,
        room,
    } = msg
    else {
        panic!("expected to enter the room, got {msg:?}");
    };
    let last = moved(&h.login.clone(), Whereabouts::InRoom(room.id));
    sync(clients, &last).await;
    room.id
}

/// `clients[who]` joins `room`; every client is then past the move.
pub async fn join_room(clients: &mut [Client], who: usize, room: RoomId) {
    clients[who].send(ClientMsg::JoinRoom { room }).await;
    let last = moved(&clients[who].login.clone(), Whereabouts::InRoom(room));
    sync(clients, &last).await;
}

/// The host (`clients[0]`) adds a computer; every client is then past the
/// room's change.
pub async fn add_computer(clients: &mut [Client], room: RoomId) {
    clients[0]
        .send(ClientMsg::AddComputer {
            computer: Computer::Quiet(Skill::NORMAL),
        })
        .await;
    for c in clients.iter_mut() {
        loop {
            if let ServerMsg::Lobby {
                change: LobbyChange::RoomChanged { room: r },
            } = c.recv().await
                && r.id == room
            {
                break;
            }
        }
    }
}

/// `clients[who]` says they are ready; the room's members see it.
pub async fn ready(clients: &mut [Client], who: usize, members: &[usize]) {
    clients[who].send(ClientMsg::SetReady { ready: true }).await;
    for &m in members {
        loop {
            if let ServerMsg::Room {
                change: RoomChange::Ready { .. },
                ..
            } = clients[m].recv().await
            {
                break;
            }
        }
    }
}

/// A file of the original game.
pub fn read(relative: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../vendor/game-data")
        .join(relative);
    let bytes = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("{relative}: {e}: run cargo fetch-upstream"));
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn text(s: &str) -> GameText {
    GameText::new(s).unwrap()
}

/// The original's rules, scripts and the map jl2, for 2 to 4 players.
pub fn texts() -> GameTexts {
    GameTexts {
        rules: text(&read("res/rules.txt")),
        ai: text(&read("res/ai.txt")),
        map: text(&read("res/multi/jl2.txt")),
    }
}

/// Starts the game of `room` hosted by `clients[0]`, where every human
/// listed in `players` (by index, in slot order) is ready: the server
/// builds it from [`texts`]. Every client is then past the moves into the
/// game; the game's frames come after.
pub async fn start_game(clients: &mut [Client], room: RoomId, players: &[usize]) {
    clients[0].send(ClientMsg::Start { texts: texts() }).await;
    let last_player = clients[*players.last().unwrap()].login.clone();
    let last = moved(&last_player, Whereabouts::Playing(room));
    sync(clients, &last).await;
}
