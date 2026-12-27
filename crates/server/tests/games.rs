//! Games the server runs itself, through a real server on 127.0.0.1: each
//! human seat is played by a test client that rebuilds its player's view
//! from the stream alone, and what it rebuilt is checked against a host
//! that plays the same game locally.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use soundrts_protocol::game::{Role, RulesHash, SeatFrame, decode_frame, encode_command};
use soundrts_protocol::*;
use soundrts_server::{ServerConfig, ServerHandle};
use soundrts_world::{
    Command, EntityEvent, EntityId, Event, GameEnd, GameSetup, GameStart, Host, KeywordOrder,
    Order, OrderTarget, PlayerId, Queue, Rules, SeatView, TurnMessage, orders::Keyword,
};

/// Every game here is played from this seed, so a local host can play it
/// too.
const SEED: i64 = 7;

/// A turn at the speed of the rooms here, [`Speed::Fast4`].
const TURN: Duration = Duration::from_millis(75);

/// The room's map: jl2's file.
fn jl2() -> (MapInfo, MapData) {
    let bytes = read("res/multi/jl2.txt").into_bytes();
    let file_name = MapFileName::new("jl2.txt").unwrap();
    let info = MapInfo {
        file_name: file_name.clone(),
        hash: MapHash::of(&bytes),
        title: vec![soundrts_world::msg::MsgPart::Name("numeral_2".into())],
        nb_players_min: 2,
        nb_players_max: 4,
    };
    let data = MapData {
        file_name,
        bytes: MapBytes::new(bytes).unwrap(),
    };
    (info, data)
}

/// The slots of a room here: the seats' humans in order, then easy
/// computers, as many as the game has players, each in an alliance of
/// its own, with random factions.
fn room_slots(seats: &[&Seat]) -> Vec<Slot> {
    let players = seats[0].view().game_start().player_names.len();
    (0..players)
        .map(|i| Slot {
            player: match seats.iter().find(|s| s.slot == i) {
                Some(s) => SlotPlayer::Human(s.c.login.clone()),
                None => SlotPlayer::Computer(Computer::Quiet(Skill::NORMAL)),
            },
            faction: Faction::random(),
            alliance: u8::try_from(i + 1).unwrap(),
            ready: true,
            income: Income::FULL,
        })
        .collect()
}

fn setup(texts: &GameTexts, slots: &[Slot]) -> GameSetup {
    GameSetup::multiplayer(
        texts.rules.as_str().to_owned(),
        texts.ai.as_str().to_owned(),
        texts.map.as_str().to_owned(),
        SEED,
        slots.iter().map(Slot::controller).collect(),
    )
}

/// A server whose games are played from [`SEED`].
fn hosting_server(tweak: impl FnOnce(&mut ServerConfig)) -> ServerHandle {
    server(|c| {
        c.seed = Some(SEED);
        tweak(c);
    })
}

/// `clients[0]` hosts a room on jl2 that every other client joins, ready,
/// with `computers` easy computers after them.
async fn room(clients: &mut [Client], computers: usize) -> RoomId {
    let room = open_room(clients, 0, &jl2(), true).await;
    for i in 1..clients.len() {
        join_room(clients, i, room).await;
    }
    for _ in 0..computers {
        add_computer(clients, room).await;
    }
    let members: Vec<usize> = (0..clients.len()).collect();
    for i in 1..clients.len() {
        ready(clients, i, &members).await;
    }
    room
}

/// What a client is told: a JSON message, or a frame of a game
/// that is not of the stream itself.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
enum Heard {
    Msg(ServerMsg),
    Game(SeatFrame),
}

impl From<ServerMsg> for Heard {
    fn from(m: ServerMsg) -> Heard {
        Heard::Msg(m)
    }
}

impl From<SeatFrame> for Heard {
    fn from(f: SeatFrame) -> Heard {
        Heard::Game(f)
    }
}

/// What happened to a seat, as the others are told it.
fn news(slot: SlotIndex, change: SeatChange) -> SeatFrame {
    SeatFrame::Seat { slot, change }
}

/// The next message or frame a client is told.
async fn heard(c: &mut Client) -> Heard {
    match c.frame().await {
        Frame::Msg(m) => Heard::Msg(m),
        Frame::Binary(b) => Heard::Game(decode_frame(&b).unwrap()),
    }
}

/// Reads until the client is told what `pred` accepts, and returns it.
async fn heard_until(c: &mut Client, pred: impl Fn(&Heard) -> bool) -> Heard {
    loop {
        let h = heard(c).await;
        if pred(&h) {
            return h;
        }
    }
}

/// How a message reached a seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Came {
    Whole,
    Change,
}

/// A human seat, played by a client that knows only what it was sent.
struct Seat {
    c: Client,
    /// The player's slot, for a player's seat.
    slot: SlotIndex,
    role: Role,
    token: SeatToken,
    rules: String,
    start: Option<Arc<GameStart>>,
    view: Option<SeatView>,
    /// Every message the seat had, and how it came.
    history: Vec<(Came, TurnMessage)>,
    end: Option<GameEnd>,
    /// What the seat was told since the game started, beside the stream.
    told: Vec<Heard>,
    /// When each change came.
    arrivals: Vec<Instant>,
    /// The game is over for this seat: it is back in the lobby.
    left: bool,
}

impl Seat {
    /// Waits for the game to start for this client, and takes its start
    /// and whole message.
    async fn join(c: Client, rules: &str) -> Seat {
        let mut seat = Seat {
            c,
            slot: 0,
            role: Role::Watcher,
            token: SeatToken::from_bits(0),
            rules: rules.to_owned(),
            start: None,
            view: None,
            history: Vec::new(),
            end: None,
            told: Vec::new(),
            arrivals: Vec::new(),
            left: false,
        };
        seat.until_seated().await;
        seat
    }

    /// Reads until the server says the client has a seat, then its start
    /// and whole message.
    async fn until_seated(&mut self) {
        loop {
            match heard(&mut self.c).await {
                Heard::Game(SeatFrame::Seated { you, token, .. }) => {
                    if let Role::Player(slot) = you {
                        self.slot = slot;
                    }
                    self.role = you;
                    self.token = token;
                    break;
                }
                Heard::Msg(_) => {}
                Heard::Game(f) => panic!("{}: {f:?} before the game", self.c.login),
            }
        }
        self.start = None;
        self.view = None;
        // The lobby's own news may come between.
        let mut frames = 0;
        while frames < 2 {
            match self.c.frame().await {
                Frame::Binary(b) => {
                    self.take(&b);
                    frames += 1;
                }
                Frame::Msg(m) => self.told.push(Heard::Msg(m)),
            }
        }
        assert!(self.view.is_some(), "the whole message came");
    }

    fn player(&self) -> PlayerId {
        self.view().player()
    }

    fn view(&self) -> &SeatView {
        self.view.as_ref().expect("a view")
    }

    fn time(&self) -> i64 {
        self.view().time()
    }

    /// Takes a binary frame, checking it as a client must.
    fn take(&mut self, bytes: &[u8]) {
        let who = self.c.login.clone();
        match decode_frame(bytes).unwrap_or_else(|e| panic!("{who}: {e}")) {
            SeatFrame::Start { start: s, rules } => {
                // The hash of exactly the text the game was built from.
                assert_eq!(rules, RulesHash::of(&self.rules), "{who}");
                s.check().unwrap();
                let rules = Rules::load(&[self.rules.as_str()]).unwrap();
                self.start = Some(Arc::new(GameStart::from_message(s, rules)));
            }
            SeatFrame::Whole(m) => {
                let start = self.start.clone().expect("the start first");
                start.check(&m).unwrap();
                self.history.push((Came::Whole, m.clone()));
                self.view = Some(SeatView::new(start, m));
            }
            SeatFrame::Change(change) => {
                let start = self.start.clone().expect("the start first");
                let view = self.view.as_mut().expect("a whole message first");
                let m = change.apply(view.message()).unwrap();
                start.check(&m).unwrap();
                self.history.push((Came::Change, m.clone()));
                view.install(m);
                self.arrivals.push(Instant::now());
            }
            SeatFrame::End(end) => {
                assert!(self.end.is_none(), "{who}: two ends");
                self.end = Some(end.clone());
                self.view.as_mut().expect("a view").install_end(end);
            }
            news => self.told.push(Heard::Game(news)),
        }
    }

    /// Reads one frame or message, if one comes within `wait`.
    async fn step(&mut self, wait: Duration) -> bool {
        match self.c.frame_within(wait).await {
            Some(Frame::Binary(b)) => {
                self.take(&b);
                true
            }
            Some(Frame::Msg(m)) => {
                if m == ServerMsg::GameEnded {
                    self.left = true;
                }
                self.told.push(Heard::Msg(m));
                true
            }
            None => false,
        }
    }

    /// Reads until the seat's game time is at least `turn` turns.
    async fn play_to(&mut self, turn: i64) {
        while self.time() < turn * 300 && !self.left {
            assert!(self.step(TIMEOUT).await, "{}: nothing came", self.c.login);
        }
    }

    /// Reads until the seat is told `expected`, beside the stream.
    async fn hear(&mut self, expected: impl Into<Heard>) {
        let expected = expected.into();
        let seen = self.told.len();
        while !self.told[seen..].contains(&expected) {
            assert!(
                self.step(TIMEOUT).await,
                "{}: nothing came, waiting for {expected:?}",
                self.c.login
            );
        }
    }

    /// Reads for `wait`, and gives the changes that came meanwhile.
    async fn read_for(&mut self, wait: Duration) -> usize {
        let before = self.arrivals.len();
        let deadline = Instant::now() + wait;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            self.step(left).await;
        }
        self.arrivals.len() - before
    }

    /// Takes the seat back on `c`, a new connection, with its token. The
    /// connection it had is given back.
    async fn take_back(&mut self, c: Client, room: RoomId) -> Client {
        let (token, role) = (self.token.clone(), self.role);
        let old = std::mem::replace(&mut self.c, c);
        let back = ClientMsg::ReturnToGame {
            room,
            token: token.clone(),
        };
        self.c.send(back).await;
        self.until_seated().await;
        assert_eq!((self.role, &self.token), (role, &token));
        old
    }

    /// What the seat was told of the seats of the game.
    fn told_of_seats(&self) -> Vec<&Heard> {
        self.told
            .iter()
            .filter(|h| matches!(h, Heard::Game(SeatFrame::Seat { .. })))
            .collect()
    }

    async fn command(&mut self, command: Command) {
        self.c.send_binary(&encode_command(&command).unwrap()).await;
    }

    /// The seat's own units of a type, from what it knows.
    fn own(&self, type_name: &str) -> Vec<EntityId> {
        self.view()
            .own_units()
            .filter(|u| &*u.type_name == type_name)
            .map(|u| u.id)
            .collect()
    }

    /// The units that answered an order with `ok`, in what the seat was
    /// told since message `from`.
    fn answered(&self, from: usize) -> Vec<EntityId> {
        self.history
            .iter()
            .skip(from)
            .flat_map(|(_, m)| &m.events)
            .filter_map(|e| match e {
                Event::Entity {
                    entity,
                    event: EntityEvent::OrderOk,
                } => Some(entity.id),
                _ => None,
            })
            .collect()
    }
}

/// Sends `units` to `square`.
fn go(units: Vec<EntityId>, square: soundrts_world::SquareId) -> [Command; 2] {
    [
        Command::Control(units),
        Command::Order {
            order: Order::Keyword(
                KeywordOrder::new(Keyword::Go)
                    .unwrap()
                    .at(OrderTarget::Square(square)),
            ),
            queue: Queue::Replace,
            imperative: false,
        },
    ]
}

/// Starts a game of the room: `clients[0]` hosts, `players` are the
/// humans in slot order.
async fn start(clients: Vec<Client>, texts: &GameTexts) -> Vec<Seat> {
    let mut clients = clients;
    clients[0]
        .send(ClientMsg::Start {
            texts: texts.clone(),
        })
        .await;
    let mut seats = Vec::new();
    for c in clients {
        seats.push(Seat::join(c, texts.rules.as_str()).await);
    }
    for (i, s) in seats.iter().enumerate() {
        assert_eq!(s.slot, i, "humans come first in the room");
    }
    seats
}

/// Plays the game locally from the same set-up, with the commands `given`
/// to players (by the turn they ran in), and checks every message each
/// seat rebuilt, and its end, against the host's own.
///
/// Each turn a seat is told the end of its turn and, when something came
/// after it, what it knows after the step. A seat that was not sent some
/// turns was told, in its next change, the events of those turns that are
/// not about an entity; a seat sent a whole message was told no event with
/// it.
fn check_against_host(texts: &GameTexts, seats: &[&Seat], given: &[(PlayerId, i64, Command)]) {
    let mut host = Host::new(&setup(texts, &room_slots(seats))).unwrap();
    let players: Vec<PlayerId> = host.seats().to_vec();
    let humans: Vec<PlayerId> = seats.iter().map(|s| players[s.slot]).collect();
    for s in seats {
        assert_eq!(s.player(), players[s.slot], "the seat's player");
    }
    let last = seats
        .iter()
        .flat_map(|s| s.history.last())
        .map(|(_, m)| m.time / 300)
        .max()
        .unwrap();
    // What each seat is told, by turn, from the host.
    let mut by_turn: Vec<Vec<Vec<TurnMessage>>> =
        vec![humans.iter().map(|&p| vec![host.message(p)]).collect()];
    let mut ends: Vec<Option<GameEnd>> = vec![None; seats.len()];
    for turn in 1..=last {
        for (p, at, c) in given {
            if *at == turn {
                let _ = host.queue(*p, c.clone());
            }
        }
        let turns = host.step_seats(&humans);
        by_turn.push(
            turns
                .iter()
                .map(|t| {
                    let after = TurnMessage {
                        events: t.then.clone(),
                        ..(*t.message).clone()
                    };
                    match &t.end_of_turn {
                        Some(end) if t.then.is_empty() && Arc::ptr_eq(end, &t.message) => {
                            vec![(**end).clone()]
                        }
                        Some(end) => vec![(**end).clone(), after],
                        None => vec![after],
                    }
                })
                .collect(),
        );
        for (i, t) in turns.iter().enumerate() {
            if ends[i].is_none() && !t.message.state.players.contains(&humans[i]) {
                ends[i] = Some(host.game_end(humans[i]));
            }
        }
    }
    let mut checked = 0;
    for (i, s) in seats.iter().enumerate() {
        // The turn, and which of its messages, the seat last had.
        let mut previous: Option<(usize, usize)> = None;
        for (came, m) in &s.history {
            let turn = (m.time / 300) as usize;
            let told = &by_turn[turn][i];
            let (expected, at) = match (came, previous) {
                (Came::Whole, _) => {
                    let mut whole = told.last().unwrap().clone();
                    whole.events.clear();
                    (whole, told.len() - 1)
                }
                (Came::Change, Some((t, k))) if t == turn && k + 1 < told.len() => {
                    (told[k + 1].clone(), k + 1)
                }
                (Came::Change, Some((t, _))) => {
                    let mut first = told[0].clone();
                    first.events = ((t + 1)..turn)
                        .flat_map(|t| by_turn[t][i].iter().flat_map(|m| m.events.clone()))
                        .filter(|e| !matches!(e, Event::Entity { .. }))
                        .chain(first.events)
                        .collect();
                    (first, 0)
                }
                (Came::Change, None) => panic!("a change before a whole message"),
            };
            assert_eq!(m, &expected, "{} at turn {turn}", s.c.login);
            previous = Some((turn, at));
            checked += 1;
        }
        if let Some(end) = &s.end {
            assert_eq!(Some(end), ends[i].as_ref(), "{}'s end", s.c.login);
        }
    }
    assert!(checked > 0);
}

/// The turn a seat's player left the game, as its stream tells it.
fn left_at(seat: &Seat) -> i64 {
    seat.history
        .iter()
        .find(|(_, m)| !m.state.players.contains(&seat.player()))
        .map(|(_, m)| m.time / 300)
        .expect("the player left")
}

#[tokio::test]
async fn a_game_runs_to_its_end_and_each_seat_sees_what_the_host_says() {
    let server = hosting_server(|_| {});
    let mut clients = clients(server.local_addr(), &["andrew", "bob"]).await;
    let room = room(&mut clients, 2).await;
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let (a, b) = seats.split_at_mut(1);
    let (a, b) = (&mut a[0], &mut b[0]);
    assert_ne!(a.token, b.token);
    tokio::join!(a.play_to(40), b.play_to(40));
    a.command(Command::Quit).await;
    tokio::join!(a.play_to(60), b.play_to(60));
    b.command(Command::Quit).await;
    for s in [&mut *a, &mut *b] {
        while !s.left {
            assert!(s.step(TIMEOUT).await);
        }
        assert!(
            s.end.is_some(),
            "{} got its end before the lobby",
            s.c.login
        );
        let last = s.history.last().unwrap();
        assert!(!last.1.state.players.contains(&s.player()));
    }
    // b was told a left at 40, as a player leaving.
    let gone = b
        .history
        .iter()
        .find(|(_, m)| !m.state.players.contains(&a.player()));
    assert!(gone.is_some(), "b saw a quit");
    // Every seat is gone, so the room closes.
    a.c.skip_to(&lobby(LobbyChange::RoomClosed { id: room }))
        .await;
    let quits = [
        (a.player(), left_at(a), Command::Quit),
        (b.player(), left_at(b), Command::Quit),
    ];
    check_against_host(&texts, &[&*a, &*b], &quits);
    let turns: usize = [&*a, &*b].iter().map(|s| s.history.len()).sum();
    assert!(turns > 100, "{turns} messages");
}

#[tokio::test]
async fn a_seat_hears_how_the_game_ended_before_its_end() {
    let server = hosting_server(|_| {});
    let mut clients = clients(server.local_addr(), &["andrew"]).await;
    room(&mut clients, 1).await;
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let a = &mut seats[0];
    a.play_to(3).await;
    // The host removes the only other player: Andrew has won, and the game
    // ends at the end of a turn.
    a.c.send(ClientMsg::RemovePlayer { slot: 1 }).await;
    while !a.left {
        assert!(a.step(TIMEOUT).await);
    }
    // The last turn came as two changes of the same time: its end, won,
    // with Andrew still playing, then everyone leaving.
    let n = a.history.len();
    let (end, after) = (&a.history[n - 2].1, &a.history[n - 1].1);
    assert_eq!(end.time, after.time);
    assert!(end.state.has_victory);
    assert!(end.state.players.contains(&a.player()));
    assert!(
        matches!(after.events[..], [Event::Quit]),
        "{:?}",
        after.events
    );
    assert!(after.state.players.is_empty());
    // Then the end, then the lobby.
    assert!(a.end.is_some(), "the end came");
    assert_eq!(a.told.last(), Some(&Heard::Msg(ServerMsg::GameEnded)));
    let computer = PlayerId(1);
    let removed = a
        .history
        .iter()
        .find(|(_, m)| !m.state.players.contains(&computer))
        .map(|(_, m)| m.time / 300)
        .unwrap();
    check_against_host(&texts, &[&*a], &[(computer, removed, Command::Quit)]);
}

#[tokio::test]
async fn a_command_takes_effect_and_one_from_outside_the_game_is_refused() {
    let server = hosting_server(|_| {});
    let mut clients = clients(server.local_addr(), &["andrew", "bob", "carol"]).await;
    let mut carol = clients.pop().unwrap();
    room(&mut clients, 1).await;
    let mut seats = start(clients, &texts()).await;
    let (a, b) = seats.split_at_mut(1);
    let (a, b) = (&mut a[0], &mut b[0]);
    tokio::join!(a.play_to(3), b.play_to(3));

    let b2 = a.view().square_at(1, 1).unwrap();
    let go = |units| go(units, b2);
    // Andrew orders Bob's peasants, then his own: only his own obey, and
    // Bob hears nothing of either.
    let mine = a.own("peasant");
    let bobs = b.own("peasant");
    assert!(!mine.is_empty() && !bobs.is_empty());
    let (from_a, from_b) = (a.history.len(), b.history.len());
    for c in go(bobs.clone()) {
        a.command(c).await;
    }
    for c in go(mine.clone()) {
        a.command(c).await;
    }
    tokio::join!(a.play_to(12), b.play_to(12));
    let mut obeyed = a.answered(from_a);
    obeyed.sort();
    obeyed.dedup();
    let mut expected = mine.clone();
    expected.sort();
    assert_eq!(obeyed, expected);
    assert_eq!(b.answered(from_b), [], "Bob's peasants were not ordered");

    // No cheat and no speed from a seat.
    for c in [
        Command::Cheat(soundrts_world::Cheat::Resources),
        Command::Speed(2.0),
    ] {
        a.command(c).await;
        a.hear(refused(Refusal::NotNow)).await;
    }
    // A player outside the game has no seat to command.
    carol
        .send_binary(&encode_command(&Command::Quit).unwrap())
        .await;
    carol.skip_to(&refused(Refusal::NotNow)).await;
    // Bob is still playing.
    tokio::join!(a.play_to(15), b.play_to(15));
    assert!(b.view().players().contains(&b.player()));
}

#[tokio::test]
async fn a_seat_that_stops_reading_is_caught_up_and_holds_up_nobody() {
    let server = hosting_server(|c| c.send_buffer = Some(2048));
    let addr = server.local_addr();
    let (andrew, _) = Client::hello(addr, "andrew").await;
    let (bob, _) = Client::hello_with_small_buffer(addr, "bob", 1024).await;
    let mut clients = vec![andrew, bob];
    clients[0]
        .skip_until(|m| {
            matches!(
                m,
                ServerMsg::Lobby {
                    change: LobbyChange::PlayerArrived { .. }
                }
            )
        })
        .await;
    room(&mut clients, 2).await;
    let mut seats = start(clients, &texts()).await;
    let (a, b) = seats.split_at_mut(1);
    let (a, b) = (&mut a[0], &mut b[0]);
    tokio::join!(a.play_to(2), b.play_to(2));

    // Bob stops reading, but keeps sending his units one way then the
    // other, so that each turn he is told their answers and moves. The
    // answers to his pings fill his connection, and he soon falls behind.
    // Andrew's turns keep coming at the clock's pace.
    let units: Vec<EntityId> = b.view().own_units().map(|u| u.id).collect();
    let (cols, rows) = b.view().grid_max();
    let corners: Vec<_> = [(0, 0), (cols, rows)]
        .into_iter()
        .map(|(c, r)| b.view().square_at(c, r).unwrap())
        .collect();
    let stalled = Duration::from_secs(4);
    let before = a.arrivals.len();
    let orders = async {
        let until = Instant::now() + stalled;
        let mut n = 0;
        while Instant::now() < until {
            for c in go(units.clone(), corners[n % 2]) {
                b.command(c).await;
            }
            for _ in 0..4 {
                b.c.ping(&[0; 125]).await;
            }
            n += 1;
            tokio::time::sleep(TURN).await;
        }
    };
    tokio::join!(a.read_for(stalled), orders);
    let gaps: Vec<Duration> = a.arrivals[before..]
        .windows(2)
        .map(|w| w[1] - w[0])
        .collect();
    let longest = gaps.iter().max().copied().unwrap();
    let mean = gaps.iter().sum::<Duration>() / gaps.len() as u32;
    eprintln!(
        "while Bob stalled: {} turns to Andrew, mean {mean:?}, longest {longest:?}",
        gaps.len() + 1
    );
    assert!(gaps.len() as u32 >= stalled.as_millis() as u32 / 75 / 2);
    assert!(mean < TURN * 2, "mean {mean:?}");
    assert!(longest < TURN * 6, "longest {longest:?}");

    // Bob reads again: the turns he was not sent come as one change, which
    // takes him to where the game is by then. Whoever is behind reads on.
    let at = a.time() / 300;
    b.play_to(at + 5).await;
    while a.time() != b.time() {
        let (behind, ahead) = if a.time() < b.time() {
            (&mut *a, &*b)
        } else {
            (&mut *b, &*a)
        };
        behind.play_to(ahead.time() / 300).await;
    }
    let skipped = b
        .history
        .windows(2)
        .map(|w| (w[1].1.time - w[0].1.time) / 300)
        .max()
        .unwrap();
    eprintln!("Bob's largest catch-up: {skipped} turns");
    assert!(skipped > 1, "Bob was never behind");
    // Every change applied to what Bob had and was checked against the
    // game as it came; he is now as far on as Andrew.
    assert_eq!(b.time(), a.time());
}

#[tokio::test]
async fn a_dropped_player_returns_with_their_token() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob"]).await;
    let room = room(&mut clients, 1).await;
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    tokio::join!(a.play_to(5), b.play_to(5));

    let old = std::mem::replace(&mut b.c, Client::connect(addr).await);
    old.close().await;
    a.hear(news(1, SeatChange::Dropped)).await;
    let (mut c, _) = Client::hello(addr, "bob").await;
    // A token for no seat is refused.
    let token = SeatToken::from_bits(1);
    c.send(ClientMsg::ReturnToGame { room, token }).await;
    c.skip_to(&refused(Refusal::NotNow)).await;
    a.play_to(a.time() / 300 + 10).await;
    b.take_back(c, room).await;
    assert_eq!(b.slot, 1);
    a.hear(news(1, SeatChange::Returned)).await;
    let at = a.time() / 300;
    tokio::join!(a.play_to(at + 5), b.play_to(at + 5));
    check_against_host(&texts, &[&a, &b], &[]);
}

/// Checks that `c` is told its game is over, then closed.
async fn is_ended(mut c: Client) {
    let over = Heard::Msg(ServerMsg::GameEnded);
    heard_until(&mut c, |h| *h == over).await;
    c.expect_closed().await;
}

#[tokio::test]
async fn a_player_back_before_the_server_notices_has_the_seat_at_once_and_nobody_is_told() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob", "carol"]).await;
    let mut carol = clients.pop().unwrap();
    let room = room(&mut clients, 1).await;
    watch(&mut carol, room).await;
    let texts = texts();
    let (mut players, mut watchers) = start_watched(clients, vec![carol], &texts).await;
    let mut c = watchers.pop().unwrap();
    let mut b = players.pop().unwrap();
    let mut a = players.pop().unwrap();
    tokio::join!(a.play_to(3), b.play_to(3), c.play_to(3));

    // The organizer, in a paused game: the server still has him on the
    // old connection, so the new one is numbered until the seat is his.
    a.c.send(ClientMsg::PauseGame).await;
    let paused = SeatFrame::Clock {
        by: login("andrew"),
        change: ClockChange::Paused,
    };
    a.hear(paused).await;
    let (back, lobby) = Client::hello(addr, "andrew").await;
    assert_eq!(lobby.you, login("andrew2"));
    is_ended(a.take_back(back, room).await).await;
    a.c.send(ClientMsg::ResumeGame).await;
    let resumed = SeatFrame::Clock {
        by: login("andrew"),
        change: ClockChange::Resumed,
    };
    b.hear(resumed).await;

    // A watcher, too.
    let (back, _) = Client::hello(addr, "carol").await;
    is_ended(c.take_back(back, room).await).await;

    let at = a.time() / 300 + 4;
    tokio::join!(a.play_to(at), b.play_to(at), c.play_to(at));
    for told in [a.told_of_seats(), b.told_of_seats()] {
        assert!(told.is_empty(), "{told:?}");
    }
    assert_eq!(told_watching(&b, &login("carol"), false), 0);
    let (_, lobby) = Client::hello(addr, "dave").await;
    let logins: Vec<&str> = lobby.players.iter().map(|p| p.login.as_str()).collect();
    assert_eq!(logins, ["bob", "andrew", "carol", "dave"]);
    check_against_host(&texts, &[&a, &b], &[]);
}

#[tokio::test]
async fn the_end_of_the_old_connection_does_not_drop_a_seat_taken_back() {
    use soundrts_server::fault;
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob"]).await;
    let room = room(&mut clients, 0).await;
    let mut texts = texts();
    texts.rules = text(&format!("{}{}", fault::SLOW_TURN, texts.rules.as_str()));
    let mut seats = start(clients, &texts).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    a.play_to(1).await;

    // The game is in a turn nearly all the time, and takes what it is sent
    // after it: the return, then the end of the old connection, which the
    // lobby passed on before it knew of the return.
    let (back, _) = Client::hello(addr, "bob").await;
    let old = std::mem::replace(&mut b.c, back);
    let token = b.token.clone();
    b.c.send(ClientMsg::ReturnToGame { room, token }).await;
    tokio::time::sleep(fault::SLOW / 10).await;
    old.close().await;
    b.until_seated().await;
    let at = b.time() / 300 + 3;
    tokio::join!(a.play_to(at), b.play_to(at));
}

#[tokio::test]
async fn a_token_held_up_on_an_earlier_attempt_does_not_take_the_seat_from_a_later_one() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob"]).await;
    let room = room(&mut clients, 0).await;
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();

    let (mut given_up, _) = Client::hello(addr, "bob").await;
    let (later, _) = Client::hello(addr, "bob").await;
    is_ended(b.take_back(later, room).await).await;
    let token = b.token.clone();
    given_up.send(ClientMsg::ReturnToGame { room, token }).await;
    given_up.skip_to(&refused(Refusal::NotNow)).await;

    let at = a.time() / 300 + 3;
    tokio::join!(a.play_to(at), b.play_to(at));
    assert!(!b.left);
    check_against_host(&texts, &[&a, &b], &[]);
}

#[tokio::test]
async fn a_connection_lost_while_it_takes_the_seat_back_leaves_the_seat_dropped() {
    use soundrts_server::fault;
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob"]).await;
    let room = room(&mut clients, 0).await;
    let mut texts = texts();
    texts.rules = text(&format!("{}{}", fault::SLOW_TURN, texts.rules.as_str()));
    let mut seats = start(clients, &texts).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    a.play_to(1).await;

    // The game is in a turn nearly all the time: the lobby knows that the
    // new connection is gone before the game gives it the seat.
    let (mut back, _) = Client::hello(addr, "bob").await;
    let token = b.token.clone();
    back.send(ClientMsg::ReturnToGame { room, token }).await;
    back.close().await;
    a.hear(news(1, SeatChange::Dropped)).await;
    let (back, _) = Client::hello(addr, "bob").await;
    is_ended(std::mem::replace(&mut b.c, back)).await;
    let token = b.token.clone();
    b.c.send(ClientMsg::ReturnToGame { room, token }).await;
    b.until_seated().await;
    a.hear(news(1, SeatChange::Returned)).await;
}

#[tokio::test]
async fn hostile_returns_to_a_seat_in_use_do_not_disturb_its_player() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob"]).await;
    let room = room(&mut clients, 1).await;
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    // Guesses, and what is no token at all.
    let (mut mallory, _) = Client::hello(addr, "bob").await;
    for guess in 0..20 {
        let token = SeatToken::from_bits(guess);
        mallory.send(ClientMsg::ReturnToGame { room, token }).await;
        mallory.skip_to(&refused(Refusal::NotNow)).await;
    }
    let short = format!(
        r#"{{"type":"return_to_game","room":{},"token":""}}"#,
        room.0
    );
    mallory.send_text(&short).await;
    mallory.skip_to(&refused(Refusal::Invalid)).await;
    // The token of a seat from someone who has a seat already.
    let token = b.token.clone();
    a.c.send(ClientMsg::ReturnToGame { room, token }).await;
    a.hear(refused(Refusal::NotNow)).await;
    let at = a.time() / 300 + 3;
    tokio::join!(a.play_to(at), b.play_to(at));
    assert!(!b.left);

    // Connections that all hold the token, one after another: the newest has
    // the seat, and each other is ended for good.
    for _ in 0..5 {
        let (back, _) = Client::hello(addr, "bob").await;
        is_ended(b.take_back(back, room).await).await;
    }
    let at = a.time() / 300 + 3;
    tokio::join!(a.play_to(at), b.play_to(at));
    assert!(a.told_of_seats().is_empty(), "{:?}", a.told_of_seats());
    check_against_host(&texts, &[&a, &b], &[]);
}

#[tokio::test]
async fn a_player_back_under_a_numbered_login_has_the_seats_login_again() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob"]).await;
    let room = room(&mut clients, 1).await;
    let mut seats = start(clients, &texts()).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    let andrew = a.c.login.clone();
    let token = a.token.clone();
    let old = std::mem::replace(&mut a.c, Client::connect(addr).await);
    old.close().await;
    b.hear(news(0, SeatChange::Dropped)).await;

    // While Andrew is away, another connection says hello as "andrew": a
    // second window, or someone else. Andrew's new connection is then
    // numbered, and the server no longer has "andrew" playing, so his
    // client presents the token on it.
    let (other, _) = Client::hello(addr, "andrew").await;
    let (mut back, lobby) = Client::hello(addr, "andrew").await;
    assert_eq!(lobby.you, login("andrew2"));
    assert!(
        !lobby
            .players
            .iter()
            .any(|p| p.whereabouts == Whereabouts::Playing(room) && p.login == andrew)
    );
    // The other connection goes before the seat is back.
    other.close().await;
    back.skip_to(&ServerMsg::Lobby {
        change: LobbyChange::PlayerLeft {
            login: andrew.clone(),
        },
    })
    .await;
    back.send(ClientMsg::ReturnToGame { room, token }).await;
    a.c = back;
    a.until_seated().await;

    // The seat's login is his again: everyone is told, and he writes and
    // hosts as "andrew".
    let renamed = ServerMsg::Lobby {
        change: LobbyChange::PlayerRenamed {
            from: login("andrew2"),
            to: andrew.clone(),
        },
    };
    // Andrew may be told before his seat, which the seat's reading skips.
    b.hear(renamed).await;
    a.c.send(ClientMsg::Chat {
        channel: Channel::Game,
        text: chat("back"),
    })
    .await;
    b.hear(ServerMsg::Chat {
        line: ChatLine {
            channel: Channel::Game,
            from: andrew.clone(),
            watcher: false,
            text: chat("back"),
        },
    })
    .await;
    a.c.send(ClientMsg::PauseGame).await;
    b.hear(SeatFrame::Clock {
        by: andrew.clone(),
        change: ClockChange::Paused,
    })
    .await;
    // A newcomer who asks for "andrew" is numbered.
    let (_, lobby) = Client::hello(addr, "andrew").await;
    assert_eq!(lobby.you, login("andrew2"));
}

#[tokio::test]
async fn a_player_not_back_in_time_has_quit() {
    let server = hosting_server(|c| c.grace_period = Duration::from_millis(500));
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob"]).await;
    let room = room(&mut clients, 1).await;
    let mut seats = start(clients, &texts()).await;
    let b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    let token = b.token.clone();
    let bob = b.player();
    let dropped = Instant::now();
    b.c.close().await;
    a.hear(news(1, SeatChange::Dropped)).await;
    a.hear(news(1, SeatChange::GivenUp)).await;
    let waited = dropped.elapsed();
    eprintln!("given up after {waited:?}");
    assert!(waited >= Duration::from_millis(500));
    // Bob's player quits in a coming turn.
    let at = a.time() / 300;
    a.play_to(at + 3).await;
    assert!(!a.view().players().contains(&bob));
    let (mut c, _) = Client::hello(addr, "bob").await;
    c.send(ClientMsg::ReturnToGame { room, token }).await;
    c.skip_to(&refused(Refusal::NotNow)).await;
}

#[tokio::test]
async fn a_dead_connection_is_closed_by_the_heartbeat() {
    let server = hosting_server(|c| {
        c.heartbeat_interval = Duration::from_millis(100);
        c.heartbeat_timeout = Duration::from_millis(600);
    });
    let mut clients = clients(server.local_addr(), &["andrew", "bob"]).await;
    room(&mut clients, 0).await;
    let mut seats = start(clients, &texts()).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    // Bob goes silent: he reads nothing, so answers no ping.
    let silent = Instant::now();
    a.hear(news(1, SeatChange::Dropped)).await;
    let waited = silent.elapsed();
    eprintln!("dropped after {waited:?} of silence");
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
    assert!(waited < Duration::from_secs(3), "{waited:?}");
    // Andrew, who reads, is still connected; Bob's connection is closed.
    a.read_for(Duration::from_millis(800)).await;
    assert!(!a.left);
    while b.c.frame_within(TIMEOUT).await.is_some() {}
}

#[tokio::test]
async fn the_host_pauses_resumes_sets_the_speed_and_removes_a_player() {
    let server = hosting_server(|_| {});
    let mut clients = clients(server.local_addr(), &["andrew", "bob", "carol"]).await;
    room(&mut clients, 1).await;
    let mut seats = start(clients, &texts()).await;
    let mut c = seats.pop().unwrap();
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    let andrew = a.c.login.clone();
    let clock = |change| SeatFrame::Clock {
        by: andrew.clone(),
        change,
    };

    a.c.send(ClientMsg::PauseGame).await;
    for s in [&mut a, &mut b, &mut c] {
        s.hear(clock(ClockChange::Paused)).await;
    }
    assert_eq!(a.read_for(Duration::from_millis(500)).await, 0, "paused");
    // Only the host may.
    b.c.send(ClientMsg::ResumeGame).await;
    b.hear(refused(Refusal::NotNow)).await;
    a.c.send(ClientMsg::PauseGame).await;
    a.hear(refused(Refusal::NotNow)).await;
    a.c.send(ClientMsg::ResumeGame).await;
    for s in [&mut a, &mut b, &mut c] {
        s.hear(clock(ClockChange::Resumed)).await;
    }
    assert!(a.read_for(Duration::from_millis(500)).await >= 3, "running");

    a.c.send(ClientMsg::SetGameSpeed { speed: Speed::Slow })
        .await;
    let slow = clock(ClockChange::Speed { speed: Speed::Slow });
    for s in [&mut a, &mut b, &mut c] {
        s.hear(slow.clone()).await;
    }
    let came = a.read_for(Duration::from_millis(1500)).await;
    eprintln!("{came} turns in 1.5 s at the slow speed");
    assert!((1..=4).contains(&came), "{came} turns at 600 ms");

    // The host removes Carol, then the computer, and not himself.
    a.c.send(ClientMsg::RemovePlayer { slot: 2 }).await;
    let removed = news(2, SeatChange::Removed { by: andrew.clone() });
    for s in [&mut a, &mut b, &mut c] {
        s.hear(removed.clone()).await;
    }
    while !c.left {
        assert!(c.step(TIMEOUT).await);
    }
    assert!(c.end.is_some(), "Carol got her end");
    a.c.send(ClientMsg::RemovePlayer { slot: 3 }).await;
    let computer = news(3, SeatChange::Removed { by: andrew.clone() });
    a.hear(computer.clone()).await;
    b.hear(computer).await;
    for slot in [0, 2, 9] {
        a.c.send(ClientMsg::RemovePlayer { slot }).await;
        a.hear(refused(Refusal::NoSuchPlayer)).await;
    }
    let at = a.time() / 300;
    tokio::join!(a.play_to(at + 3), b.play_to(at + 3));
    let computer_player = PlayerId(3);
    assert!(!a.view().players().contains(&computer_player));
    assert!(!a.view().players().contains(&c.player()));
    assert!(a.view().players().contains(&b.player()));
}

/// How many times a seat was told that the player of `slot` is now the
/// room's host.
fn told_host(s: &Seat, slot: SlotIndex) -> usize {
    let host = Heard::Game(SeatFrame::Host { slot });
    s.told.iter().filter(|h| **h == host).count()
}

#[tokio::test]
async fn the_hosts_powers_pass_to_the_next_player_and_a_paused_game_is_never_stuck() {
    let server = hosting_server(|c| c.grace_period = Duration::from_secs(1));
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob", "carol", "dave"]).await;
    let dave = clients.pop().unwrap();
    let room = room(&mut clients, 1).await;
    let mut dave = dave;
    watch(&mut dave, room).await;
    let texts = texts();
    let (mut players, mut watchers) = start_watched(clients, vec![dave], &texts).await;
    let mut d = watchers.pop().unwrap();
    let mut c = players.pop().unwrap();
    let mut b = players.pop().unwrap();
    let mut a = players.pop().unwrap();
    let (bob, carol) = (login("bob"), login("carol"));
    let host = |slot| SeatFrame::Host { slot };
    let clock = |by: &Login, change| SeatFrame::Clock {
        by: by.clone(),
        change,
    };

    // The host pauses and leaves: Bob, next in the room, holds the powers,
    // and the game waits for him.
    a.c.send(ClientMsg::PauseGame).await;
    let paused = clock(&a.c.login, ClockChange::Paused);
    for s in [&mut a, &mut b, &mut c, &mut d] {
        s.hear(paused.clone()).await;
    }
    a.c.send(ClientMsg::LeaveGame).await;
    for s in [&mut b, &mut c, &mut d] {
        s.hear(news(0, SeatChange::Left)).await;
        s.hear(host(1)).await;
    }
    assert_eq!(b.read_for(Duration::from_millis(500)).await, 0, "paused");
    c.c.send(ClientMsg::ResumeGame).await;
    c.hear(refused(Refusal::NotNow)).await;
    d.c.send(ClientMsg::ResumeGame).await;
    d.hear(refused(Refusal::NotNow)).await;
    b.c.send(ClientMsg::ResumeGame).await;
    for s in [&mut b, &mut c, &mut d] {
        s.hear(clock(&bob, ClockChange::Resumed)).await;
    }

    // Bob pauses and drops: he keeps the powers while his seat is held,
    // then Carol has them, and the game waits for her.
    b.c.send(ClientMsg::PauseGame).await;
    for s in [&mut b, &mut c, &mut d] {
        s.hear(clock(&bob, ClockChange::Paused)).await;
    }
    b.c.close().await;
    c.hear(news(1, SeatChange::Dropped)).await;
    c.c.send(ClientMsg::ResumeGame).await;
    c.hear(refused(Refusal::NotNow)).await;
    assert_eq!(told_host(&c, 2), 0);
    for s in [&mut c, &mut d] {
        s.hear(news(1, SeatChange::GivenUp)).await;
        s.hear(host(2)).await;
    }
    // The lobby names her the room's host.
    let (_, lobby) = Client::hello(addr, "erin").await;
    let summary = lobby.rooms.iter().find(|r| r.id == room).unwrap();
    assert_eq!(summary.host, carol);
    assert_eq!(c.read_for(Duration::from_millis(500)).await, 0, "paused");
    c.c.send(ClientMsg::ResumeGame).await;
    for s in [&mut c, &mut d] {
        s.hear(clock(&carol, ClockChange::Resumed)).await;
    }

    // Carol, the last player, pauses and leaves: nobody can resume, so the
    // game runs on, and her watcher has the end of her game.
    c.c.send(ClientMsg::PauseGame).await;
    for s in [&mut c, &mut d] {
        s.hear(clock(&carol, ClockChange::Paused)).await;
    }
    c.c.send(ClientMsg::LeaveGame).await;
    d.hear(news(2, SeatChange::Left)).await;
    while d.end.is_none() {
        assert!(d.step(TIMEOUT).await, "the watcher's end did not come");
    }
    // Each new host was told once, after the news of the seat, and the
    // room names them.
    for slot in [1, 2] {
        assert_eq!(told_host(&d, slot), 1, "{:?}", d.told);
    }
    let after = |s: &Seat, first: &Heard, then: &Heard| {
        let at = |h: &Heard| s.told.iter().position(|t| t == h);
        assert!(at(first) < at(then), "{:?}", s.told);
    };
    after(&d, &news(0, SeatChange::Left).into(), &host(1).into());
    after(&d, &news(1, SeatChange::GivenUp).into(), &host(2).into());
}

/// How many flares a seat was told of.
fn flares(s: &Seat) -> Vec<(PlayerId, soundrts_world::SquareId)> {
    s.told
        .iter()
        .filter_map(|h| match h {
            Heard::Game(SeatFrame::Flare { from, square }) => Some((*from, *square)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_flare_reaches_the_allies_and_their_watchers_only_and_no_faster_than_the_limit() {
    use soundrts_world::SquareId;
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob", "carol", "dave", "erin"]).await;
    let erin = clients.pop().unwrap();
    let dave = clients.pop().unwrap();
    let room = room(&mut clients, 0).await;
    // Andrew and Bob are allies; Carol is on her own.
    clients[0]
        .send(ClientMsg::SetAlliance {
            slot: 1,
            alliance: 1,
        })
        .await;
    let (mut dave, mut erin) = (dave, erin);
    watch(&mut dave, room).await;
    watch(&mut erin, room).await;
    let texts = texts();
    let (mut players, mut watchers) = start_watched(clients, vec![dave, erin], &texts).await;
    let mut e = watchers.pop().unwrap();
    let mut d = watchers.pop().unwrap();
    let mut c = players.pop().unwrap();
    let mut b = players.pop().unwrap();
    let mut a = players.pop().unwrap();
    // Dave follows Andrew, the first player; Erin goes back to Carol.
    e.c.send(ClientMsg::Follow {
        step: Step::Previous,
    })
    .await;
    while wholes(&e) < 2 {
        assert!(e.step(TIMEOUT).await);
    }
    assert_eq!(e.view().player(), c.player());
    let (andrew, carol) = (a.player(), c.player());

    // Andrew's flare reaches him, Bob and Dave.
    a.c.send(ClientMsg::Flare {
        square: SquareId(0),
    })
    .await;
    let flare = |from, square| SeatFrame::Flare {
        from,
        square: SquareId(square),
    };
    for s in [&mut a, &mut b, &mut d] {
        s.hear(flare(andrew, 0)).await;
    }
    // Carol's reaches her and Erin, after Andrew's would have.
    c.c.send(ClientMsg::Flare {
        square: SquareId(1),
    })
    .await;
    for s in [&mut c, &mut e] {
        s.hear(flare(carol, 1)).await;
    }
    for s in [&c, &e] {
        assert_eq!(flares(s), [(carol, SquareId(1))], "{}", s.c.login);
    }

    // A square off the map, and a watcher, are refused.
    a.c.send(ClientMsg::Flare {
        square: SquareId(u32::MAX),
    })
    .await;
    a.hear(refused(Refusal::Invalid)).await;
    d.c.send(ClientMsg::Flare {
        square: SquareId(0),
    })
    .await;
    d.hear(refused(Refusal::NotNow)).await;

    // Andrew's third flare goes; his fourth in the window does not.
    for square in [2, 3] {
        a.c.send(ClientMsg::Flare {
            square: SquareId(square),
        })
        .await;
        a.hear(flare(andrew, square)).await;
    }
    a.c.send(ClientMsg::Flare {
        square: SquareId(4),
    })
    .await;
    a.hear(refused(Refusal::SlowDown)).await;
    // Bob, who has his own allowance, is heard after it.
    b.c.send(ClientMsg::Flare {
        square: SquareId(5),
    })
    .await;
    let bob = b.player();
    let heard = [0, 2, 3]
        .map(|i| (andrew, SquareId(i)))
        .into_iter()
        .chain([(bob, SquareId(5))])
        .collect::<Vec<_>>();
    for s in [&mut a, &mut b, &mut d] {
        s.hear(flare(bob, 5)).await;
        assert_eq!(flares(s), heard, "{}", s.c.login);
    }

    // Once out of the game, Carol sends none.
    c.c.send(ClientMsg::LeaveGame).await;
    while !c.left {
        assert!(c.step(TIMEOUT).await);
    }
    c.c.send(ClientMsg::Flare {
        square: SquareId(0),
    })
    .await;
    c.c.skip_to(&refused(Refusal::NotNow)).await;
    assert_eq!(flares(&e), [(carol, SquareId(1))]);
}

#[tokio::test]
async fn a_game_that_cannot_be_built_is_refused_and_the_room_goes_on() {
    let server = hosting_server(|_| {});
    let mut clients = clients(server.local_addr(), &["andrew", "bob"]).await;
    let room = room(&mut clients, 0).await;
    let mut bad = texts();
    bad.map = text("nb_columns x\n");
    clients[0].send(ClientMsg::Start { texts: bad }).await;
    let refusal = heard_until(&mut clients[0], |h| {
        matches!(
            h,
            Heard::Game(SeatFrame::NotStarted(_) | SeatFrame::Seated { .. })
        )
    })
    .await;
    let Heard::Game(SeatFrame::NotStarted(StartRefusal::CannotBuild { error })) = refusal else {
        panic!("{refusal:?}");
    };
    eprintln!("refused: {}", error.as_str());
    // Everyone is back in the room, which starts with a good map.
    for c in clients.iter_mut() {
        c.skip_to(&moved(&login("bob"), Whereabouts::InRoom(room)))
            .await;
    }
    let seats = start(clients, &texts()).await;
    assert_eq!(seats.len(), 2);
}

#[tokio::test]
async fn a_game_slower_to_build_or_play_than_its_budget_is_stopped() {
    use soundrts_server::fault;
    let slow = |line: &str| {
        let mut t = texts();
        t.rules = text(&format!("{line}{}", t.rules.as_str()));
        t
    };
    let budget = fault::SLOW / 5;
    let server = hosting_server(|c| c.load_budget = budget);
    let mut first = clients(server.local_addr(), &["andrew"]).await;
    room(&mut first, 1).await;
    // Each build too slow is refused but runs on; while two do, the server
    // starts no game, and once they end it does again.
    let started = Instant::now();
    for expected in [
        StartRefusal::TooSlow,
        StartRefusal::TooSlow,
        StartRefusal::Busy,
    ] {
        first[0]
            .send(ClientMsg::Start {
                texts: slow(fault::SLOW_TO_BUILD),
            })
            .await;
        let answer = heard_until(&mut first[0], |h| {
            matches!(
                h,
                Heard::Game(SeatFrame::NotStarted(_) | SeatFrame::Seated { .. })
            )
        })
        .await;
        assert_eq!(answer, Heard::Game(SeatFrame::NotStarted(expected)));
    }
    assert!(started.elapsed() < fault::SLOW, "the refusals came in time");
    tokio::time::sleep(fault::SLOW * 2).await;
    start(first, &texts()).await;

    let server = hosting_server(|c| c.turn_budget = budget);
    let mut clients = clients(server.local_addr(), &["andrew"]).await;
    room(&mut clients, 1).await;
    let mut seats = start(clients, &slow(fault::SLOW_TURN)).await;
    let a = &mut seats[0];
    a.hear(SeatFrame::Stopped(StopReason::TooSlow)).await;
    a.hear(ServerMsg::GameEnded).await;
}

#[tokio::test]
async fn a_panic_in_one_game_leaves_another_running() {
    use soundrts_server::fault;
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().to_path_buf();
    let server = hosting_server(|c| c.records = Some(records.clone()));
    let addr = server.local_addr();
    let mut steady = clients(addr, &["andrew"]).await;
    room(&mut steady, 1).await;
    let mut steady = start(steady, &texts()).await;
    for fault in [fault::PANIC_IN_TURN, fault::PANIC_IN_TASK] {
        let mut doomed = clients(addr, &["bob"]).await;
        room(&mut doomed, 1).await;
        let mut texts = texts();
        texts.rules = text(&format!("{fault}{}", texts.rules.as_str()));
        let mut doomed = start(doomed, &texts).await;
        let d = &mut doomed[0];
        d.hear(SeatFrame::Stopped(StopReason::Crashed)).await;
        d.hear(ServerMsg::GameEnded).await;
        // The other game plays on.
        let a = &mut steady[0];
        let at = a.time() / 300;
        a.play_to(at + 5).await;
        d.c.send(ClientMsg::LeaveRoom).await;
        d.c.skip_to(&refused(Refusal::NotNow)).await;
    }
    // The game whose turn panicked was recorded, to replay to the turn
    // that failed; the one whose task panicked was not.
    let written: Vec<_> = std::fs::read_dir(&records)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(written.len(), 1, "{written:?}");
    let (record, _) = soundrts_world::Record::read(&std::fs::read(&written[0]).unwrap()).unwrap();
    assert!(record.setup().rules.starts_with(fault::PANIC_IN_TURN));
}

#[tokio::test]
async fn hostile_start_texts_and_commands_are_refused_without_a_panic() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew"]).await;
    room(&mut clients, 1).await;

    // A text that is not compressed cannot be read at all.
    let json = r#"{"type":"start","texts":{"rules":"dGl0bGUgMQo=","ai":"","map":""}}"#;
    clients[0].send_text(json).await;
    clients[0].skip_to(&refused(Refusal::Invalid)).await;

    // Texts cut and scrambled are refused or built, never a crash.
    let good = texts();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n.max(1) as u64) as usize
    };
    let mut built = 0;
    for i in 0..12 {
        let mut map = good.map.as_str().as_bytes().to_vec();
        for _ in 0..1 + next(8) {
            let at = next(map.len());
            match next(3) {
                0 => map[at] = b"0123456789 -\nxa"[next(15)],
                1 => map.truncate(at),
                _ => map.insert(at, b"\n;9 "[next(4)]),
            }
        }
        let scrambled = GameTexts {
            map: text(&String::from_utf8_lossy(&map)),
            ..good.clone()
        };
        clients[0].send(ClientMsg::Start { texts: scrambled }).await;
        match heard_until(&mut clients[0], |h| {
            matches!(
                h,
                Heard::Game(SeatFrame::NotStarted(_) | SeatFrame::Seated { .. })
            )
        })
        .await
        {
            Heard::Game(SeatFrame::Seated { .. }) => {
                built += 1;
                clients[0].send(ClientMsg::LeaveGame).await;
                clients[0].skip_to(&ServerMsg::GameEnded).await;
                let c = clients.pop().unwrap();
                c.close().await;
                clients = vec![Client::hello(addr, &format!("andrew{i}")).await.0];
                room(&mut clients, 1).await;
            }
            Heard::Game(SeatFrame::NotStarted(_)) => {
                clients[0]
                    .skip_until(|m| {
                        matches!(m, ServerMsg::Lobby { change: LobbyChange::RoomChanged { room } } if !room.started)
                    })
                    .await;
            }
            _ => unreachable!(),
        }
    }
    eprintln!("{built} of 12 scrambled maps built");

    // Commands that decode, but name what is not there, given to units of
    // the seat's own: a square off the map is refused at the door, the
    // rest is the world's to refuse.
    let mut seats = start(clients, &good).await;
    let a = &mut seats[0];
    a.play_to(2).await;
    let own: Vec<EntityId> = a.view().own_units().map(|u| u.id).collect();
    let here = a.view().square_at(0, 0).unwrap();
    let off_map = soundrts_world::SquareId(u32::MAX);
    let order = |target, imperative| Command::Order {
        order: Order::Keyword(KeywordOrder::new(Keyword::Go).unwrap().at(target)),
        queue: Queue::Replace,
        imperative,
    };
    let point = |square, x, y| OrderTarget::Point { square, x, y };
    a.command(Command::Control(own.clone())).await;
    for c in [
        order(OrderTarget::Square(off_map), true),
        order(point(off_map, 0, 0), true),
        order(point(off_map, 0, 0), false),
        Command::Order {
            order: Order::Default(OrderTarget::Square(off_map)),
            queue: Queue::Append,
            imperative: true,
        },
    ] {
        a.command(c).await;
        a.hear(refused(Refusal::Invalid)).await;
    }
    for c in [
        Command::Control(vec![EntityId(u32::MAX), EntityId(0)]),
        Command::Control(own),
        order(point(here, i64::MAX, i64::MIN), true),
        order(point(here, i64::MIN, i64::MAX), false),
        order(OrderTarget::Entity(EntityId(u32::MAX)), true),
        Command::Order {
            order: Order::Default(OrderTarget::Entity(EntityId(u32::MAX))),
            queue: Queue::Append,
            imperative: true,
        },
        Command::Order {
            order: Order::JoinGroup("é".repeat(1000)),
            queue: Queue::Replace,
            imperative: false,
        },
    ] {
        a.command(c).await;
    }
    let at = a.time() / 300;
    a.play_to(at + 3).await;
    // Bytes that are no command, and a command too long.
    for bytes in [vec![], vec![0xff; 3], vec![1; MAX_COMMAND_BYTES + 1]] {
        a.c.send_binary(&bytes).await;
        a.hear(refused(Refusal::Invalid)).await;
    }
    // A flood of commands for one turn is slowed down.
    let control = Command::Control((0..1000).map(EntityId).collect());
    for _ in 0..20 {
        a.command(control.clone()).await;
    }
    a.hear(refused(Refusal::SlowDown)).await;
    let at = a.time() / 300;
    a.play_to(at + 5).await;
}

// -- Watchers ----------------------------------------------------------------

/// `c` asks to watch `room`, and is in it: the room as it is told.
async fn watch(c: &mut Client, room: RoomId) -> RoomState {
    c.send(ClientMsg::Watch { room }).await;
    let entered = c
        .skip_until(|m| {
            matches!(
                m,
                ServerMsg::Room {
                    change: RoomChange::Entered,
                    ..
                }
            )
        })
        .await;
    let ServerMsg::Room { room, .. } = entered else {
        unreachable!()
    };
    room
}

/// Whether `m` tells that `login` watches (or, `false`, stopped).
fn is_watching_news(m: &ServerMsg, login: &Login, watching: bool) -> bool {
    match m {
        ServerMsg::Room {
            change: RoomChange::Watching { login: l },
            ..
        } => watching && l == login,
        ServerMsg::Room {
            change: RoomChange::StoppedWatching { login: l },
            ..
        } => !watching && l == login,
        _ => false,
    }
}

/// Reads until `c` hears that `login` watches (or, `false`, stopped).
async fn hears_watching(c: &mut Client, login: &Login, watching: bool) {
    c.skip_until(|m| is_watching_news(m, login, watching)).await;
}

/// How many times a seat was told, beside the stream, that `login`
/// watches (or, `false`, stopped).
fn told_watching(s: &Seat, login: &Login, watching: bool) -> usize {
    s.told
        .iter()
        .filter(|h| matches!(h, Heard::Msg(m) if is_watching_news(m, login, watching)))
        .count()
}

/// Checks that every message the watcher `w` had of `p`'s side, from game
/// time `from`, is one `p` had of the same time: a change as `p` had it,
/// a whole message without its events. How many there were.
fn as_the_player_had(w: &Seat, p: &Seat, from: i64) -> usize {
    let mut n = 0;
    for (came, m) in &w.history {
        if m.seat != p.player() || m.time < from {
            continue;
        }
        let found = p.history.iter().any(|(_, pm)| {
            pm.time == m.time
                && match came {
                    Came::Change => pm == m,
                    Came::Whole => {
                        let mut whole = pm.clone();
                        whole.events.clear();
                        &whole == m
                    }
                }
        });
        assert!(
            found,
            "{} at {}: not what {} had",
            w.c.login, m.time, p.c.login
        );
        n += 1;
    }
    n
}

/// The whole messages a seat had.
fn wholes(s: &Seat) -> usize {
    s.history.iter().filter(|(c, _)| *c == Came::Whole).count()
}

/// The host, `clients[0]`, starts the game of their room, which
/// `watchers` watch: each joins it.
async fn start_watched(
    clients: Vec<Client>,
    watchers: Vec<Client>,
    texts: &GameTexts,
) -> (Vec<Seat>, Vec<Seat>) {
    let mut clients = clients;
    clients[0]
        .send(ClientMsg::Start {
            texts: texts.clone(),
        })
        .await;
    let mut players = Vec::new();
    for c in clients {
        players.push(Seat::join(c, texts.rules.as_str()).await);
    }
    let mut seated = Vec::new();
    for c in watchers {
        seated.push(Seat::join(c, texts.rules.as_str()).await);
    }
    for w in &seated {
        assert_eq!(w.role, Role::Watcher);
    }
    (players, seated)
}

#[tokio::test]
async fn watchers_are_sent_what_the_player_they_follow_is_and_change_nothing() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob", "carol", "dave"]).await;
    let mut dave = clients.pop().unwrap();
    let mut carol = clients.pop().unwrap();
    let room = room(&mut clients, 1).await;
    let carol_login = carol.login.clone();
    let dave_login = dave.login.clone();

    // Carol watches before the start: the room says so to everyone in it,
    // and names her as a watcher, in no slot.
    let state = watch(&mut carol, room).await;
    assert_eq!(state.watchers, std::slice::from_ref(&carol_login));
    assert!(state.slots.iter().all(|s| s.player != human(&carol_login)));
    for c in clients.iter_mut() {
        hears_watching(c, &carol_login, true).await;
    }
    let texts = texts();
    let (mut players, mut watchers) = start_watched(clients, vec![carol], &texts).await;
    let mut c = watchers.pop().unwrap();
    let mut b = players.pop().unwrap();
    let mut a = players.pop().unwrap();
    assert_eq!(c.player(), a.player(), "Carol follows the first player");
    tokio::join!(a.play_to(3), b.play_to(3), c.play_to(3));

    // Nothing Carol sends of a player's is taken: commands to Andrew's
    // units, a cheat, a speed, quitting, the clock, a removal, a line to
    // allies.
    let b2 = c.view().square_at(1, 1).unwrap();
    let mut refused_commands = go(a.own("peasant"), b2).to_vec();
    refused_commands.extend([
        Command::Cheat(soundrts_world::Cheat::Resources),
        Command::Speed(2.0),
        Command::Quit,
    ]);
    for command in refused_commands {
        c.command(command).await;
        c.hear(refused(Refusal::NotNow)).await;
    }
    for msg in [
        ClientMsg::PauseGame,
        ClientMsg::SetGameSpeed { speed: Speed::Slow },
        ClientMsg::RemovePlayer { slot: 1 },
        ClientMsg::Chat {
            channel: Channel::Allies,
            text: chat("go north"),
        },
    ] {
        c.c.send(msg).await;
        c.hear(refused(Refusal::NotNow)).await;
    }
    // Only a watcher follows another player.
    a.c.send(ClientMsg::Follow { step: Step::Next }).await;
    a.hear(refused(Refusal::NotNow)).await;
    // A watcher's line to the game reaches every player, marked as hers.
    c.c.send(ClientMsg::Chat {
        channel: Channel::Game,
        text: chat("good luck"),
    })
    .await;
    let line = ServerMsg::Chat {
        line: ChatLine {
            channel: Channel::Game,
            from: carol_login.clone(),
            watcher: true,
            text: chat("good luck"),
        },
    };
    for s in [&mut a, &mut b, &mut c] {
        s.hear(line.clone()).await;
    }

    // Dave joins the game that runs, and follows Andrew from his whole
    // message on; the players hear it once.
    let at = a.time();
    dave.send(ClientMsg::Watch { room }).await;
    let mut d = Seat::join(dave, texts.rules.as_str()).await;
    assert_eq!(d.role, Role::Watcher);
    assert_eq!(d.player(), a.player(), "Dave follows the first player");
    assert!(d.time() >= at, "Dave starts from the game as it is");
    let joined = d.time();
    let at = a.time() / 300 + 6;
    tokio::join!(a.play_to(at), b.play_to(at), c.play_to(at), d.play_to(at));
    // Every message either had was Andrew's, as he had it.
    assert_eq!(as_the_player_had(&c, &a, 0), c.history.len());
    assert_eq!(as_the_player_had(&d, &a, joined), d.history.len());
    assert!(c.history.len() > 8 && d.history.len() > 4);
    for p in [&a, &b] {
        assert_eq!(told_watching(p, &dave_login, true), 1, "{}", p.c.login);
    }

    // Carol follows the next player, Bob, then the previous, Andrew.
    let switched = c.time();
    c.c.send(ClientMsg::Follow { step: Step::Next }).await;
    while c.player() != b.player() {
        assert!(c.step(TIMEOUT).await);
    }
    let on_bob = c.time();
    let at = a.time() / 300 + 4;
    tokio::join!(a.play_to(at), b.play_to(at), c.play_to(at), d.play_to(at));
    assert!(as_the_player_had(&c, &b, switched) > 2);
    assert_eq!(wholes(&c), 2, "the start, and Bob's whole message");
    c.c.send(ClientMsg::Follow {
        step: Step::Previous,
    })
    .await;
    while c.player() != a.player() {
        assert!(c.step(TIMEOUT).await);
    }
    let at = a.time() / 300 + 3;
    tokio::join!(a.play_to(at), b.play_to(at), c.play_to(at), d.play_to(at));
    assert!(as_the_player_had(&c, &a, on_bob) > 1);
    assert!(as_the_player_had(&d, &a, joined) > 8);

    // Carol leaves: she is told her end, and the players that she stopped.
    c.c.send(ClientMsg::LeaveGame).await;
    while !c.left {
        assert!(c.step(TIMEOUT).await);
    }
    assert!(c.end.is_some());
    let at = a.time() / 300 + 2;
    tokio::join!(a.play_to(at), b.play_to(at), d.play_to(at));
    for p in [&a, &b] {
        assert_eq!(told_watching(p, &carol_login, false), 1, "{}", p.c.login);
    }
    // The game is the one played with no watcher at all, turn for turn.
    check_against_host(&texts, &[&a, &b], &[]);
}

#[tokio::test]
async fn a_room_takes_eight_watchers_and_none_if_its_host_says_so() {
    let server = hosting_server(|_| {});
    let addr = server.local_addr();
    let names: Vec<String> = (1..=9).map(|i| format!("w{i}")).collect();
    let names: Vec<&str> = ["andrew", "zoe"]
        .into_iter()
        .chain(names.iter().map(String::as_str))
        .collect();
    let mut clients = clients(addr, &names).await;
    let map = map(2, 4);
    let room = open_room(&mut clients, 0, &map, true).await;
    for (n, c) in clients[2..10].iter_mut().enumerate() {
        let state = watch(c, room).await;
        assert_eq!(state.watchers.len(), n + 1);
        assert!(state.takes_watchers);
    }
    let ninth = &mut clients[10];
    ninth.send(ClientMsg::Watch { room }).await;
    ninth.skip_to(&refused(Refusal::WatchersFull)).await;
    // The host heard each of the eight.
    for i in 2..10 {
        let login = clients[i].login.clone();
        hears_watching(&mut clients[0], &login, true).await;
    }

    // Zoe's room takes no watchers.
    clients[1]
        .send(ClientMsg::CreateRoom {
            map: map.0.clone(),
            speed: Speed::Normal,
            open: true,
            watchers: false,
        })
        .await;
    let entered = clients[1]
        .skip_until(|m| matches!(m, ServerMsg::Room { .. }))
        .await;
    let ServerMsg::Room {
        room: unwatched, ..
    } = entered
    else {
        unreachable!()
    };
    assert!(!unwatched.takes_watchers);
    let ninth = &mut clients[10];
    ninth.send(ClientMsg::Watch { room: unwatched.id }).await;
    ninth.skip_to(&refused(Refusal::NoWatchers)).await;
    // Ten requests to watch a minute, then the server slows them down:
    // everyone in a room hears each watcher come and go.
    for _ in 0..8 {
        ninth.send(ClientMsg::Watch { room: RoomId(999) }).await;
        ninth.skip_to(&refused(Refusal::NoSuchRoom)).await;
    }
    ninth.send(ClientMsg::Watch { room }).await;
    ninth.skip_to(&refused(Refusal::SlowDown)).await;

    // A watcher leaves; when the host leaves too, no player is left and
    // the room closes: its watchers are back in the lobby.
    clients[2].send(ClientMsg::LeaveRoom).await;
    clients[2]
        .skip_to(&ServerMsg::RoomExited {
            reason: RoomExit::Left,
        })
        .await;
    let w1 = clients[2].login.clone();
    hears_watching(&mut clients[0], &w1, false).await;
    clients[0].send(ClientMsg::LeaveRoom).await;
    for c in &mut clients[3..10] {
        c.skip_to(&ServerMsg::RoomExited {
            reason: RoomExit::Closed,
        })
        .await;
        let me = c.login.clone();
        c.skip_to(&moved(&me, Whereabouts::Lobby)).await;
    }
}

#[tokio::test]
async fn a_closed_room_is_watched_only_by_those_invited_who_then_do_nothing_a_player_does() {
    let server = hosting_server(|_| {});
    let mut clients = clients(server.local_addr(), &["andrew", "carol", "dave"]).await;
    let room = open_room(&mut clients, 0, &jl2(), false).await;
    clients[2].send(ClientMsg::Watch { room }).await;
    clients[2].skip_to(&refused(Refusal::NotNow)).await;
    let carol = clients[1].login.clone();
    clients[0].send(ClientMsg::Invite { login: carol }).await;
    clients[1]
        .skip_until(|m| matches!(m, ServerMsg::Invited { .. }))
        .await;
    watch(&mut clients[1], room).await;
    // A watcher in the room has no slot: nothing of a player's is taken,
    // and the room goes on.
    for msg in [
        ClientMsg::SetReady { ready: true },
        ClientMsg::SetFaction {
            slot: 0,
            faction: Faction::random(),
        },
        ClientMsg::AddComputer {
            computer: Computer::Quiet(Skill::NORMAL),
        },
        ClientMsg::RemoveSlot { slot: 0 },
        ClientMsg::Start { texts: texts() },
        ClientMsg::LeaveGame,
        ClientMsg::Follow { step: Step::Next },
    ] {
        clients[1].send(msg).await;
        clients[1].skip_to(&refused(Refusal::NotNow)).await;
    }
    // Its line to the room reaches the host, marked as a watcher's.
    clients[1]
        .send(ClientMsg::Chat {
            channel: Channel::Room,
            text: chat("hello"),
        })
        .await;
    let line = ServerMsg::Chat {
        line: ChatLine {
            channel: Channel::Room,
            from: clients[1].login.clone(),
            watcher: true,
            text: chat("hello"),
        },
    };
    clients[0].skip_to(&line).await;
}

#[tokio::test]
async fn a_watcher_returns_unheard_and_one_away_too_long_stops_watching() {
    let server = hosting_server(|c| c.grace_period = Duration::from_secs(2));
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "carol", "dave"]).await;
    let mut dave = clients.pop().unwrap();
    let mut carol = clients.pop().unwrap();
    let room = room(&mut clients, 1).await;
    watch(&mut carol, room).await;
    let texts = texts();
    let (mut players, mut watchers) = start_watched(clients, vec![carol], &texts).await;
    let mut c = watchers.pop().unwrap();
    let mut a = players.pop().unwrap();
    dave.send(ClientMsg::Watch { room }).await;
    let d = Seat::join(dave, texts.rules.as_str()).await;
    tokio::join!(a.play_to(4), c.play_to(4));

    // Carol's connection is lost, and she comes back with her token;
    // Dave's is lost, and he does not.
    let token = c.token.clone();
    let old = std::mem::replace(&mut c.c, Client::connect(addr).await);
    old.close().await;
    // Before the close: the server starts to wait as soon as it reads it.
    let lost = Instant::now();
    d.c.close().await;
    let at = a.time() / 300 + 6;
    a.play_to(at).await;
    let (mut back, _) = Client::hello(addr, "carol").await;
    back.send(ClientMsg::ReturnToGame { room, token }).await;
    c.c = back;
    c.until_seated().await;
    assert_eq!(c.role, Role::Watcher);
    let returned = c.time();
    // Andrew may not have read as far as the turn that Carol is back at.
    let at = a.time().max(returned) / 300 + 4;
    tokio::join!(a.play_to(at), c.play_to(at));
    assert!(as_the_player_had(&c, &a, returned) > 2);
    let dave = login("dave");
    while told_watching(&a, &dave, false) == 0 {
        assert!(a.step(TIMEOUT).await);
    }
    assert!(lost.elapsed() >= Duration::from_secs(2));
    // The players heard nothing of Carol's loss and return, and of Dave
    // only that he stopped watching.
    assert!(
        !a.told
            .iter()
            .any(|h| matches!(h, Heard::Game(SeatFrame::Seat { .. }))),
        "{:?}",
        a.told
    );
    assert_eq!(told_watching(&a, &login("carol"), false), 0);
    check_against_host(&texts, &[&a], &[]);
}

#[tokio::test]
async fn hostile_watchers_change_nothing_and_hold_up_nobody() {
    let server = hosting_server(|c| c.send_buffer = Some(2048));
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "bob", "eve"]).await;
    let (mut dave, _) = Client::hello_with_small_buffer(addr, "dave", 1024).await;
    for c in clients.iter_mut() {
        c.skip_until(|m| {
            matches!(
                m,
                ServerMsg::Lobby {
                    change: LobbyChange::PlayerArrived { .. }
                }
            )
        })
        .await;
    }
    let mut eve = clients.pop().unwrap();
    let room = room(&mut clients, 1).await;
    watch(&mut eve, room).await;
    watch(&mut dave, room).await;
    let texts = texts();
    let (mut players, mut watchers) = start_watched(clients, vec![eve, dave], &texts).await;
    let mut d = watchers.pop().unwrap();
    let mut e = watchers.pop().unwrap();
    let mut b = players.pop().unwrap();
    let mut a = players.pop().unwrap();
    tokio::join!(a.play_to(2), b.play_to(2), e.play_to(2), d.play_to(2));

    // For four seconds Eve floods the game with requests to follow
    // another player and with commands, and Dave asks to follow another
    // player at every turn but stops reading. The players' turns keep
    // coming at the clock's pace.
    let stalled = Duration::from_secs(4);
    let before = a.arrivals.len();
    let wholes_before = wholes(&e);
    let turn_before = a.time() / 300;
    let peasants = a.own("peasant");
    let square = a.view().square_at(1, 1).unwrap();
    let eve_floods = async {
        let until = Instant::now() + stalled;
        while Instant::now() < until {
            for _ in 0..10 {
                e.c.send(ClientMsg::Follow { step: Step::Next }).await;
            }
            for c in go(peasants.clone(), square) {
                e.c.send_binary(&encode_command(&c).unwrap()).await;
            }
            e.read_for(TURN / 3).await;
        }
    };
    let dave_switches = async {
        let until = Instant::now() + stalled;
        while Instant::now() < until {
            d.c.send_text_lossy(&ClientMsg::Follow { step: Step::Next }.to_json())
                .await;
            tokio::time::sleep(TURN).await;
        }
    };
    tokio::join!(
        a.read_for(stalled),
        b.read_for(stalled),
        eve_floods,
        dave_switches
    );
    let gaps: Vec<Duration> = a.arrivals[before..]
        .windows(2)
        .map(|w| w[1] - w[0])
        .collect();
    let longest = gaps.iter().max().copied().unwrap();
    let mean = gaps.iter().sum::<Duration>() / gaps.len() as u32;
    eprintln!(
        "while the watchers flooded: {} turns to Andrew, mean {mean:?}, longest {longest:?}",
        gaps.len() + 1
    );
    assert!(gaps.len() as u32 >= stalled.as_millis() as u32 / 75 / 2);
    assert!(mean < TURN * 2, "mean {mean:?}");
    assert!(longest < TURN * 6, "longest {longest:?}");
    // Eve was refused for going too fast, and was sent at most one whole
    // message a turn however much she asked.
    assert!(e.told.contains(&Heard::Msg(refused(Refusal::SlowDown))));
    let turns = a.time() / 300 - turn_before;
    let sent = wholes(&e) - wholes_before;
    eprintln!("Eve was sent {sent} whole messages in {turns} turns");
    assert!(sent as i64 <= turns + 1, "{sent} wholes in {turns} turns");
    assert!(sent >= 2, "Eve's steps were taken");
    // Dave reads again: he is caught up, or was dropped as any slow
    // reader is; either way the game went on without him.
    let at = a.time() / 300 + 3;
    let dave_reads = async { while d.time() < at * 300 && d.step(Duration::from_secs(5)).await {} };
    tokio::join!(a.play_to(at), b.play_to(at), e.play_to(at), dave_reads);
    eprintln!("Dave got to turn {} of {at}", d.time() / 300);
    // The game is the one played with no watcher at all, turn for turn.
    check_against_host(&texts, &[&a, &b], &[]);
}

#[tokio::test]
async fn a_player_whose_game_is_over_comes_back_to_watch_it_as_a_watcher() {
    let server = hosting_server(|_| {});
    let mut clients = clients(server.local_addr(), &["andrew", "bob"]).await;
    let room = room(&mut clients, 1).await;
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let mut b = seats.pop().unwrap();
    let mut a = seats.pop().unwrap();
    tokio::join!(a.play_to(3), b.play_to(3));
    // Bob leaves the game, then comes back to watch it: his old slot is
    // no seat of his any more.
    b.c.send(ClientMsg::LeaveGame).await;
    while !b.left {
        assert!(b.step(TIMEOUT).await);
    }
    b.c.send(ClientMsg::Watch { room }).await;
    let mut w = Seat::join(b.c, texts.rules.as_str()).await;
    assert_eq!(w.role, Role::Watcher);
    assert_eq!(w.player(), a.player());
    // A line to the allies is a player's: refused.
    w.c.send(ClientMsg::Chat {
        channel: Channel::Allies,
        text: chat("psst"),
    })
    .await;
    w.hear(refused(Refusal::NotNow)).await;
    // He hears a line to the game once, as everyone in it does.
    let hello = ServerMsg::Chat {
        line: ChatLine {
            channel: Channel::Game,
            from: a.c.login.clone(),
            watcher: false,
            text: chat("hello"),
        },
    };
    a.c.send(ClientMsg::Chat {
        channel: Channel::Game,
        text: chat("hello"),
    })
    .await;
    w.hear(hello.clone()).await;
    w.read_for(TURN * 4).await;
    let lines = w
        .told
        .iter()
        .filter(|h| **h == Heard::Msg(hello.clone()))
        .count();
    assert_eq!(lines, 1);
    // He follows, as a watcher does: Andrew is the only player left.
    let wholes_before = wholes(&w);
    w.c.send(ClientMsg::Follow { step: Step::Next }).await;
    while wholes(&w) == wholes_before {
        assert!(w.step(TIMEOUT).await);
    }
    assert_eq!(w.player(), a.player());
    // He leaves as a watcher: Andrew hears that he stopped watching.
    w.c.send(ClientMsg::LeaveGame).await;
    while !w.left {
        assert!(w.step(TIMEOUT).await);
    }
    let bob = w.c.login.clone();
    while told_watching(&a, &bob, false) == 0 {
        assert!(a.step(TIMEOUT).await);
    }
}

#[tokio::test]
async fn watchers_of_a_game_not_built_after_its_players_left_are_back_in_the_lobby() {
    use soundrts_server::fault;
    let server = hosting_server(|c| c.load_budget = fault::SLOW * 4);
    let addr = server.local_addr();
    let mut clients = clients(addr, &["andrew", "carol"]).await;
    let mut carol = clients.pop().unwrap();
    let room = open_room(&mut clients, 0, &jl2(), true).await;
    add_computer(&mut clients, room).await;
    watch(&mut carol, room).await;
    // A game slow to build that cannot be built; its host is gone before
    // it fails.
    let mut bad = texts();
    bad.rules = text(&format!("{}{}", fault::SLOW_TO_BUILD, bad.rules.as_str()));
    bad.map = text("nb_columns x\n");
    clients[0].send(ClientMsg::Start { texts: bad }).await;
    carol
        .skip_until(|m| matches!(m, ServerMsg::Lobby { change: LobbyChange::PlayerMoved { player } } if player.whereabouts == Whereabouts::Playing(room)))
        .await;
    clients.pop().unwrap().close().await;
    carol
        .skip_to(&ServerMsg::RoomExited {
            reason: RoomExit::Closed,
        })
        .await;
    let me = carol.login.clone();
    carol.skip_to(&moved(&me, Whereabouts::Lobby)).await;
    // The lobby goes on: Carol is told what she cannot do, and chats.
    carol
        .send(ClientMsg::Chat {
            channel: Channel::Room,
            text: chat("anyone?"),
        })
        .await;
    carol.skip_to(&refused(Refusal::NotNow)).await;
    carol
        .send(ClientMsg::Chat {
            channel: Channel::Lobby,
            text: chat("anyone?"),
        })
        .await;
    carol
        .skip_until(|m| matches!(m, ServerMsg::Chat { .. }))
        .await;
}

#[tokio::test]
async fn the_server_records_a_game_and_its_record_replays_to_the_game_it_played() {
    use soundrts_world::{Completeness, Record};
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let server = hosting_server(|c| c.records = Some(records.clone()));
    let mut clients = clients(server.local_addr(), &["andrew", "bob"]).await;
    let room = room(&mut clients, 1).await;
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let (a, b) = seats.split_at_mut(1);
    let (a, b) = (&mut a[0], &mut b[0]);
    tokio::join!(a.play_to(3), b.play_to(3));
    let b2 = a.view().square_at(1, 1).unwrap();
    for c in go(a.own("peasant"), b2) {
        a.command(c).await;
    }
    for c in go(b.own("peasant"), b2) {
        b.command(c).await;
    }
    tokio::join!(a.play_to(30), b.play_to(30));
    a.command(Command::Quit).await;
    tokio::join!(a.play_to(40), b.play_to(40));
    b.command(Command::Quit).await;
    for s in [&mut *a, &mut *b] {
        while !s.left {
            assert!(s.step(TIMEOUT).await);
        }
    }
    a.c.skip_to(&lobby(LobbyChange::RoomClosed { id: room }))
        .await;
    // The record is written as the game's task ends.
    let deadline = Instant::now() + Duration::from_secs(10);
    let file = loop {
        let found = std::fs::read_dir(&records).ok().and_then(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        });
        if let Some(f) = found {
            break f;
        }
        assert!(Instant::now() < deadline, "no record");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let (record, whole) = Record::read(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(whole, Completeness::Whole);
    assert_eq!(
        record.setup(),
        &setup(&texts, &room_slots(&[&*a, &*b])),
        "the set-up the server built the game from"
    );
    // Every command, at the turn it ran: each seat's every message is the
    // one the record's game tells it.
    let given: Vec<(PlayerId, i64, Command)> = record
        .turns()
        .iter()
        .flat_map(|t| {
            t.commands()
                .iter()
                .map(move |(p, c)| (*p, t.number() as i64 + 1, c.clone()))
        })
        .collect();
    let quits = given.iter().filter(|(_, _, c)| *c == Command::Quit);
    assert_eq!(quits.count(), 2);
    assert_eq!(given.len(), 6);
    check_against_host(&texts, &[&*a, &*b], &given);
    let replayed = Host::replay(&record, |_| std::ops::ControlFlow::Continue(())).unwrap();
    assert_eq!(replayed.record(), &record);
}

#[tokio::test]
async fn a_started_game_is_built_with_the_rooms_levels_and_incomes() {
    use soundrts_world::{ControllerKind, Income, Record, Skill};
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let server = hosting_server(|c| c.records = Some(records.clone()));
    let mut clients = clients(server.local_addr(), &["andrew"]).await;
    room(&mut clients, 1).await;
    let c = &mut clients[0];
    c.send(ClientMsg::SetSkill {
        slot: 1,
        skill: Skill::Level1,
    })
    .await;
    c.skip_until(|m| {
        matches!(
            m,
            ServerMsg::Room {
                change: RoomChange::Skill { .. },
                ..
            }
        )
    })
    .await;
    for (slot, percent) in [(0, 75), (1, 200)] {
        c.send(ClientMsg::SetIncome {
            slot,
            income: Income::new(percent).unwrap(),
        })
        .await;
        c.skip_until(|m| {
            matches!(
                m,
                ServerMsg::Room {
                    change: RoomChange::Income { .. },
                    ..
                }
            )
        })
        .await;
    }
    let texts = texts();
    let mut seats = start(clients, &texts).await;
    let a = &mut seats[0];
    a.play_to(2).await;
    // The computer is named at its level in the game.
    assert_eq!(
        a.view().game_start().player_names[1],
        soundrts_world::computer_name("easy", Skill::Level1)
    );
    a.command(Command::Quit).await;
    while !a.left {
        assert!(a.step(TIMEOUT).await);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let file = loop {
        let found = std::fs::read_dir(&records).ok().and_then(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        });
        if let Some(f) = found {
            break f;
        }
        assert!(Instant::now() < deadline, "no record");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let (record, _) = Record::read(&std::fs::read(&file).unwrap()).unwrap();
    let seats: Vec<_> = record
        .setup()
        .controllers
        .iter()
        .map(|c| (c.kind.clone(), c.income.percent()))
        .collect();
    assert_eq!(
        seats,
        [
            (
                ControllerKind::Human {
                    login: "andrew".into(),
                    local: true
                },
                75
            ),
            (
                ControllerKind::Computer {
                    ai_type: "easy".into(),
                    skill: Skill::Level1
                },
                200
            ),
        ]
    );
}
