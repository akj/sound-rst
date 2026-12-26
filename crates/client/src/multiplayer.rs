//! The multiplayer menus (`clientmain.multiplayer_menu`,
//! `clientservermenu.py`): finding a server or hosting one, the server's
//! lobby, the room of a game before it starts, and the game.
//!
//! The lobby and room menus are live: they are built again whenever the
//! server changes what they show, while the player moves through them.
//! The other menus are static and give up, as Escape would, when the
//! server interrupts them (see [`crate::net`]).

use std::cell::Cell;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use soundrts_protocol::{
    ClientMsg, Computer, Faction, GameText, GameTexts, Login, MAX_ALLIANCE, MapInfo,
    PROTOCOL_VERSION, Rejection, RoomSummary, ServerName, Slot, SlotIndex, SlotPlayer, Speed,
};
use soundrts_server::{ServerConfig, ServerHandle, UpnpOutcome};
use soundrts_world::Rules;
use soundrts_world::msg::{Cue, Msg, MsgPart, Phrase, comma, cue, msg, nb2msg, period};

use crate::client::Client;
use crate::config::DEFAULT_LOGIN;
use crate::input::{Event, InputPoint, Key};
use crate::mainmenu::modify_login;
use crate::mapfile::{Map, name_of, title_of};
use crate::menu::{Action, Choice, Exit, Flow, Menu, input_string, string_to_msg};
use crate::net::conn::{self, BadCertificate, ConnectError, Connection, ServerAddress, Transport};
use crate::net::lobby::{
    MapState, SeatSetting, computer_name, seat_name, seat_name_in_sentence, seat_settings,
};
use crate::net::servers::{self, ListedServer};
use crate::net::{self, Net, discovery};
use crate::session;

/// How long to wait for a server's welcome.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the menus wait for the network in silence, in seconds: longer
/// than most servers take to welcome a player, and than the local network is
/// asked. Escape gives up; the other keys pressed meanwhile go to what comes
/// next, and are dropped if that is the word that the wait is slow.
const QUIET_WAIT: f64 = 0.75;

/// How long to wait for servers of the local network to answer.
const DISCOVERY_WAIT: Duration = Duration::from_millis(500);

/// The multiplayer menu of the main menu: a server from a list, a server
/// by its address, or a server of one's own.
pub fn multiplayer_menu(cx: &mut Client) -> Result<(), Exit> {
    if cx.config.login.as_str() == DEFAULT_LOGIN {
        cx.voice.alert(&msg(Phrase::EnterNewLogin));
        modify_login(cx)?;
    }
    loop {
        let mut menu = Menu::new(
            msg(Phrase::MakeASelection),
            vec![
                Choice::new(
                    msg(Phrase::ChooseServerInList),
                    Action::run(|cx| server_list(cx).map(|()| Flow::CloseMenu)),
                ),
                Choice::new(
                    msg(Phrase::EnterServerIp),
                    Action::run(|cx| enter_address(cx).map(|()| Flow::CloseMenu)),
                ),
                Choice::explained(
                    msg(Phrase::Server),
                    Action::run(|cx| host(cx).map(|()| Flow::CloseMenu)),
                    msg(Phrase::ServerExplanation),
                ),
                Choice::new(
                    arrivals_label(cx),
                    Action::run(|cx| {
                        cx.config.announce_arrivals = !cx.config.announce_arrivals;
                        cx.save_config();
                        Ok(Flow::Stay)
                    }),
                ),
                Choice::new(msg(Phrase::Cancel), Action::CloseMenu),
            ],
        );
        menu.run(cx)?;
        if menu.ended() {
            return Ok(());
        }
    }
}

/// The arrivals option and its state.
fn arrivals_label(cx: &Client) -> Msg {
    let state = if cx.config.announce_arrivals {
        Phrase::TurnedOn
    } else {
        Phrase::TurnedOff
    };
    [msg(Phrase::AnnounceArrivals), comma(), msg(state)].concat()
}

/// Waits until `poll` gives something, while its own thread uses the network:
/// `None` if the player gives up first, with Escape, which drops `poll` at
/// once. After [`QUIET_WAIT`] it says `slow`, and every key does what it does
/// in a menu whose only item is cancel.
fn wait_for<T>(
    cx: &mut Client,
    slow: Option<Phrase>,
    mut poll: impl FnMut() -> Option<T>,
) -> Result<Option<T>, Exit> {
    let quiet_until = cx.clock.now() + QUIET_WAIT;
    let mut slow = slow;
    let mut menu = Menu::new(
        Vec::new(),
        vec![Choice::new(msg(Phrase::Cancel), Action::CloseMenu)],
    );
    while !menu.ended() {
        let quiet = cx.clock.now() < quiet_until;
        // All the events are looked at before any is handled: a menu drops
        // the keys that wait behind the one it handles.
        cx.input.input_point(InputPoint::Menu, cx.voice.is_idle());
        let mut events = cx.input.get_all();
        if events.contains(&Event::Quit) {
            return Err(Exit);
        }
        if let Some(escape) = events.iter().position(is_escape) {
            // Before the menu says so, which takes a moment.
            drop(poll);
            menu.handle(cx, Some(events.swap_remove(escape)))?;
            return Ok(None);
        }
        // The keys pressed before it do not cut it off, nor does Control or
        // Alt when it is released.
        if !quiet
            && !cx.input.control_or_alt_held()
            && let Some(phrase) = slow.take()
        {
            events.clear();
            cx.voice.item(&msg(phrase));
        }
        let mut events = events.into_iter();
        let next = if quiet { None } else { events.next() };
        events.for_each(|e| cx.input.post(e));
        menu.handle(cx, next)?;
        if !menu.ended()
            && let Some(result) = poll()
        {
            return Ok(Some(result));
        }
        cx.clock.sleep(0.01);
    }
    Ok(None)
}

fn is_escape(e: &Event) -> bool {
    matches!(e, Event::KeyDown(k) if k.key == Key::Escape)
}

/// The servers of the local network, of the public list, and the recent
/// and favorite ones.
fn server_list(cx: &mut Client) -> Result<(), Exit> {
    cx.voice.item(&msg(Phrase::Processing));
    let config = cx.net_config.clone();
    let targets = config.discovery_targets;
    let local = std::thread::spawn(move || discovery::discover(&targets, DISCOVERY_WAIT));
    let public = config
        .public_list_url
        .map(|url| std::thread::spawn(move || servers::public(&url)));
    let answered = || {
        let all = local.is_finished() && public.as_ref().is_none_or(|p| p.is_finished());
        all.then_some(())
    };
    if wait_for(cx, None, answered)?.is_none() {
        return Ok(());
    }
    let mut listed: Vec<(ListedServer, Phrase)> = Vec::new();
    for f in local.join().expect("the local network was asked") {
        let s = ListedServer {
            address: ServerAddress::from(f.addr),
            name: Some(f.name),
        };
        listed.push((s, Phrase::Local));
    }
    for s in servers::favorites(&cx.paths) {
        listed.push((s, Phrase::Favorite));
    }
    for s in servers::recent(&cx.paths) {
        listed.push((s, Phrase::Recent));
    }
    if let Some(public) = public {
        match public.join().expect("the public list was asked for") {
            Ok(list) => listed.extend(list.into_iter().map(|s| (s, Phrase::Internet))),
            Err(e) => cx.log.warning(format!("no public list of servers: {e}")),
        }
    }
    let mut menu = Menu::new(msg(Phrase::ChooseServerInList), Vec::new());
    let mut seen: Vec<ServerAddress> = Vec::new();
    for (s, kind) in listed {
        if seen.contains(&s.address) {
            continue;
        }
        seen.push(s.address.clone());
        let explanation = msg(kind);
        let label = vec![MsgPart::literal(s.label())];
        menu.append(
            label,
            Action::run(move |cx| connect(cx, &s.address, None).map(|()| Flow::Stay)),
            Some(explanation),
        );
    }
    if seen.is_empty() {
        cx.voice.item(&msg(Phrase::NoServerFound));
    }
    menu.append(
        msg(Phrase::CancelBack),
        Action::Nothing,
        Some(msg(Phrase::CancelBackExplanation)),
    );
    menu.run(cx)
}

/// The characters of a server address, `wss://` included.
fn address_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-' | '[' | ']' | '/')
}

fn enter_address(cx: &mut Client) -> Result<(), Exit> {
    if let Some(typed) = input_string(cx, &msg(Phrase::EnterServerIp), address_char, "", true)? {
        let typed = if typed.is_empty() {
            "localhost".to_owned()
        } else {
            typed
        };
        match ServerAddress::parse(&typed) {
            Some(address) => connect(cx, &address, None)?,
            None => {
                cx.log.warning(format!("not a server's address: {typed}"));
                cx.voice.alert(&msg(Phrase::ServerUnreachable));
            }
        }
    }
    Ok(())
}

/// Starts a server on this machine, says the address to give to the
/// other players and copies it, then joins it. The server stops when the
/// player leaves it.
fn host(cx: &mut Client) -> Result<(), Exit> {
    cx.voice.item(&msg(Phrase::Processing));
    let config = ServerConfig {
        name: ServerName::new(cx.config.login.as_str()).expect("a login is a server name"),
        ip: cx.net_config.host_ip,
        port: cx.net_config.host_port,
        upnp: cx.net_config.upnp,
        ..ServerConfig::default()
    };
    let server = match soundrts_server::start(config) {
        Ok(s) => s,
        Err(e) => {
            cx.log.warning(format!("cannot start the server: {e}"));
            cx.voice.alert(&msg(Phrase::ServerCouldNotStart));
            return Ok(());
        }
    };
    let local = server.local_addr();
    let shared = shared_address(&server);
    cx.log
        .info(format!("hosting on {local}, shared as {shared}"));
    let address = shared.to_string();
    cx.desktop.set_clipboard(&address);
    let mut said = [
        msg(Phrase::ShareAddress),
        string_to_msg(&address, true),
        period(),
        msg(Phrase::AddressCopied),
    ]
    .concat();
    if let UpnpOutcome::Failed { reason } = server.upnp() {
        cx.log.warning(format!("no port forwarding: {reason}"));
        said.extend(period());
        said.extend(msg(Phrase::NoPortForwarding));
    }
    cx.voice.important(&said);
    let to = SocketAddr::new(
        if local.ip().is_unspecified() {
            IpAddr::from([127, 0, 0, 1])
        } else {
            local.ip()
        },
        local.port(),
    );
    connect(cx, &ServerAddress::from(to), Some(server))
}

/// The address the other players connect to: the router's if it forwards
/// the port, else this machine's on the local network.
fn shared_address(server: &ServerHandle) -> SocketAddr {
    let local = server.local_addr();
    match server.upnp() {
        UpnpOutcome::Mapped { external } => *external,
        _ if local.ip().is_unspecified() => {
            SocketAddr::new(lan_ip().unwrap_or(local.ip()), local.port())
        }
        _ => local,
    }
}

/// This machine's address on the local network: the one it would use to
/// reach the Internet. Nothing is sent.
fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// Connects to a server, unless the player gives up, and runs its menus until
/// the player leaves it or the connection is lost. `hosted` is the player's
/// own server, stopped at the end.
pub fn connect(
    cx: &mut Client,
    address: &ServerAddress,
    hosted: Option<ServerHandle>,
) -> Result<(), Exit> {
    let content = cx.res.content_hash();
    let login = Login::new(cx.config.login.as_str()).expect("a valid login");
    let hello = ClientMsg::Hello {
        protocol: PROTOCOL_VERSION,
        login,
        content: content.clone(),
    };
    let dialer = conn::Dialer {
        address: address.clone(),
        trust: cx.net_config.trust.clone(),
        hello,
        timeout: CONNECT_TIMEOUT,
        liveness: cx.net_config.liveness,
    };
    let mut opening = dialer.start();
    let (conn, snapshot) = match wait_for(cx, Some(Phrase::Processing), move || opening.poll())? {
        Some(Ok(opened)) => opened,
        None => return Ok(()),
        Some(Err(e)) => {
            cx.log
                .warning(format!("cannot connect to {address}: {e:?}"));
            cx.voice.alert(&connect_error_msg(&e));
            return Ok(());
        }
    };
    let favorite = hosted.is_none().then(|| ListedServer {
        address: address.clone(),
        name: Some(snapshot.server_name.clone()),
    });
    if let Some(s) = &favorite
        && let Err(e) = servers::add_recent(&cx.paths, s.clone())
    {
        cx.log
            .warning(format!("cannot save the recent servers: {e}"));
    }
    let redial = Box::new(move || dialer.start());
    let result = play_on(cx, conn, snapshot, content, favorite, redial);
    if let Some(server) = hosted {
        // The others hear that the player left before their server stops.
        conn::finish_closing();
        server.shutdown();
    }
    result
}

fn connect_error_msg(e: &ConnectError) -> Msg {
    match e {
        ConnectError::Unreachable(_) => msg(Phrase::ServerUnreachable),
        ConnectError::NotAServer(_) => msg(Phrase::UnexpectedReply),
        ConnectError::Certificate(why) => msg(match why {
            BadCertificate::OtherName => Phrase::CertificateForAnotherName,
            BadCertificate::OutOfDate => Phrase::CertificateOutOfDate,
            BadCertificate::NotTrusted => Phrase::CertificateNotTrusted,
        }),
        ConnectError::Rejected(Rejection::ProtocolMismatch { .. }) => msg(Phrase::VersionError),
        ConnectError::Rejected(Rejection::ServerFull) => msg(Phrase::ServerFull),
        ConnectError::Rejected(Rejection::NoHello) => [
            msg(Phrase::ConnectionRejected),
            msg(Phrase::OrLoginRejected),
        ]
        .concat(),
    }
}

/// The server's menus on an open connection, until the player leaves the
/// server or the connection is lost. The welcome says whether the
/// connection is encrypted, only when it is. `favorite` is the server as the
/// player can keep it among the favorites; `redial` opens the connection
/// again for a game the connection was lost in.
pub fn play_on(
    cx: &mut Client,
    conn: Connection,
    snapshot: soundrts_protocol::LobbySnapshot,
    content: soundrts_protocol::ContentHash,
    favorite: Option<ListedServer>,
    redial: net::Redial,
) -> Result<(), Exit> {
    let mut welcome = [
        msg(Phrase::Welcome),
        vec![MsgPart::literal(snapshot.you.as_str())],
        msg(Phrase::OnTheServerOf),
        vec![MsgPart::literal(snapshot.server_name.as_str())],
    ]
    .concat();
    if conn.transport() == Transport::Encrypted {
        welcome.extend(comma());
        welcome.extend(msg(Phrase::Encrypted));
    }
    cx.net = Some(Net::new(conn, snapshot, content, redial));
    cx.voice.important(&welcome);
    let result = lobby(cx, favorite.as_ref());
    // Closes the connection.
    cx.net = None;
    result
}

fn net_ref(cx: &Client) -> &Net {
    cx.net.as_ref().expect("on a server")
}

fn net_mut(cx: &mut Client) -> &mut Net {
    cx.net.as_mut().expect("on a server")
}

fn closed(cx: &Client) -> bool {
    net_ref(cx).closed.is_some()
}

/// Runs a live menu until an item closes it (`true`) or `stop` holds
/// (`false`). The menu is built again each time the server changes what
/// it shows; the selected item stays selected if it is still there.
fn run_live(
    cx: &mut Client,
    build: &dyn Fn(&mut Client) -> Menu,
    stop: &dyn Fn(&Client) -> bool,
) -> Result<bool, Exit> {
    let live = |cx: &mut Client| {
        let mut m = build(cx);
        m.escape_on_interrupt = false;
        m
    };
    let mut menu = live(cx);
    let mut seen = net_ref(cx).version;
    loop {
        if stop(cx) {
            return Ok(false);
        }
        menu.step(cx)?;
        if menu.ended() {
            return Ok(true);
        }
        if stop(cx) {
            return Ok(false);
        }
        let version = net_ref(cx).version;
        if version != seen {
            seen = version;
            let new = live(cx);
            menu.update_menu(cx, new);
        }
        cx.clock.sleep(0.01);
    }
}

/// The lobby, until the player leaves the server or the connection is
/// lost.
fn lobby(cx: &mut Client, favorite: Option<&ListedServer>) -> Result<(), Exit> {
    let mut say_title = true;
    loop {
        if say_title {
            cx.voice.menu(&msg(Phrase::MakeASelectionReminder));
        }
        let build = |cx: &mut Client| build_lobby(cx, favorite);
        let stop = |cx: &Client| {
            let n = net_ref(cx);
            n.closed.is_some() || n.room.is_some() || n.started.is_some()
        };
        let left = run_live(cx, &build, &stop)?;
        if closed(cx) {
            cx.voice.alert(&msg(Phrase::ConnectionInterrupted));
            return Ok(());
        }
        // A game the server started while the player was leaving its room:
        // the server did not take the player out, so the game is theirs.
        if let Some(start) = net_mut(cx).started.take() {
            play(cx, start)?;
            say_title = false;
            continue;
        }
        if left {
            return Ok(());
        }
        say_title = !room(cx)?;
        if closed(cx) {
            cx.voice.alert(&msg(Phrase::ConnectionInterrupted));
            return Ok(());
        }
    }
}

fn join(room: soundrts_protocol::RoomId) -> Action {
    Action::run(move |cx| {
        net::send(cx, ClientMsg::JoinRoom { room });
        Ok(Flow::Stay)
    })
}

fn watch(room: soundrts_protocol::RoomId) -> Action {
    Action::run(move |cx| {
        net::send(cx, ClientMsg::Watch { room });
        Ok(Flow::Stay)
    })
}

fn build_lobby(cx: &mut Client, favorite: Option<&ListedServer>) -> Menu {
    let rooms = net_ref(cx).lobby.rooms.iter();
    let maps: Vec<MapInfo> = rooms.map(|r| r.map.clone()).collect();
    // The words of each map of the player are read once, however many rooms
    // the server lists on it.
    let mut titles: HashMap<_, Msg> = HashMap::new();
    for info in maps {
        titles
            .entry((info.hash.clone(), info.title.clone()))
            .or_insert_with(|| {
                let map = cx.res.map_with_words_for(&info);
                cx.res.room_title(&info, map.as_deref()).split_off(1)
            });
    }
    let title = |r: &RoomSummary| {
        let words = titles.get(&(r.map.hash.clone(), r.map.title.clone()));
        let words = words.cloned().unwrap_or_default();
        [vec![name_of(&r.map)], words].concat()
    };
    let net = net_ref(cx);
    let mut choices = Vec::new();
    for i in &net.invitations {
        if let Some(r) = net.lobby.room(i.room)
            && !r.started
        {
            let label = [
                msg(Phrase::AcceptInvitationFrom),
                vec![MsgPart::literal(i.by.as_str())],
                title(r),
            ]
            .concat();
            choices.push(Choice::new(label, join(i.room)));
        }
    }
    for r in &net.lobby.rooms {
        let can_join = r.open
            && !r.started
            && r.content == net.content
            && r.host != net.lobby.you
            && r.players.len() < usize::from(r.map.nb_players_max)
            && !net.invitations.iter().any(|i| i.room == r.id);
        if can_join {
            let label = [
                msg(Phrase::Join),
                vec![MsgPart::literal(r.host.as_str())],
                title(r),
            ]
            .concat();
            let explanation = [
                nb2msg(r.players.len() as i64),
                msg(Phrase::PlayersOn),
                nb2msg(i64::from(r.map.nb_players_max)),
            ]
            .concat();
            choices.push(Choice::explained(label, join(r.id), explanation));
        }
    }
    // Rooms and running games that take watchers: an open one, or one the
    // player is invited to before it starts.
    for r in &net.lobby.rooms {
        let invited = net.invitations.iter().any(|i| i.room == r.id);
        // A player whose game is over may watch it, its host too.
        let can_watch =
            r.takes_watchers && r.content == net.content && (r.open || (invited && !r.started));
        if can_watch {
            let label = [
                msg(Phrase::Watch),
                vec![MsgPart::literal(r.host.as_str())],
                title(r),
            ]
            .concat();
            let explanation = [
                nb2msg(r.players.len() as i64),
                msg(Phrase::PlayersOn),
                nb2msg(i64::from(r.map.nb_players_max)),
            ]
            .concat();
            choices.push(Choice::explained(label, watch(r.id), explanation));
        }
    }
    choices.push(Choice::new(
        msg(Phrase::StartAGameOn),
        Action::run(|cx| create_menu(cx, false).map(|()| Flow::Stay)),
    ));
    choices.push(Choice::new(
        msg(Phrase::StartAPublicGameOn),
        Action::run(|cx| create_menu(cx, true).map(|()| Flow::Stay)),
    ));
    if let Some(s) = favorite {
        let label = if servers::is_favorite(&cx.paths, &s.address) {
            Phrase::RemoveFromFavorites
        } else {
            Phrase::AddToFavorites
        };
        let s = s.clone();
        choices.push(Choice::new(
            msg(label),
            Action::run(move |cx| {
                if let Err(e) = servers::toggle_favorite(&cx.paths, s.clone()) {
                    cx.log.warning(format!("cannot save the favorites: {e}"));
                }
                net_mut(cx).version += 1;
                Ok(Flow::Stay)
            }),
        ));
    }
    choices.push(Choice::new(msg(Phrase::QuitMenuItem), Action::CloseMenu));
    Menu::new(Vec::new(), choices)
}

/// The maps a game can be created on (map files only), then the speed.
/// `open`: anyone can join, else only the invited.
fn create_menu(cx: &mut Client, open: bool) -> Result<(), Exit> {
    let title = msg(if open {
        Phrase::StartAPublicGameOn
    } else {
        Phrase::StartAGameOn
    });
    let mut menu = Menu::remembering(cx, title.clone(), "mapmenu");
    for m in cx.res.multiplayer_maps() {
        if m.info().is_none() {
            continue;
        }
        let map_title = cx.res.map_title(&m);
        let speed_title = [title.clone(), map_title.clone()].concat();
        menu.append_map(
            &m.title.clone(),
            map_title,
            Action::run(move |cx| speed_menu(cx, m.clone(), open, &speed_title)),
        );
    }
    menu.append(msg(Phrase::Cancel), Action::Nothing, None);
    menu.run(cx)
}

/// The speeds a room can be created with, and whether it takes watchers:
/// yes unless the host says no.
fn speed_menu(cx: &mut Client, map: Arc<Map>, open: bool, title: &Msg) -> Result<Flow, Exit> {
    let watchers = Rc::new(Cell::new(true));
    let changed = Rc::new(Cell::new(false));
    let create = |speed: Speed| {
        let map = map.clone();
        let watchers = watchers.clone();
        Action::run(move |cx| {
            if let Some(info) = map.info() {
                net_mut(cx).creating = Some(net::Creating::new(map.clone()));
                net::send(
                    cx,
                    ClientMsg::CreateRoom {
                        map: info,
                        speed,
                        open,
                        watchers: watchers.get(),
                    },
                );
            }
            Ok(Flow::Stay)
        })
    };
    let welcome = |on: bool| {
        msg(if on {
            Phrase::AreWelcome
        } else {
            Phrase::AreNotWelcome
        })
    };
    let watchers_setting = {
        let (shown, set) = (watchers.clone(), watchers.clone());
        let changed = changed.clone();
        Choice::setting(
            msg(Phrase::Watchers),
            move |_| welcome(shown.get()),
            move |_| {
                set.set(!set.get());
                changed.set(true);
                Ok(welcome(set.get()))
            },
        )
    };
    let mut menu = Menu::new(
        title.clone(),
        vec![
            Choice::new(msg(Phrase::SetSpeedToSlow), create(Speed::Slow)),
            Choice::new(msg(Phrase::SetSpeedToNormal), create(Speed::Normal)),
            Choice::new(
                [msg(Phrase::SetSpeedToFast), nb2msg(2)].concat(),
                create(Speed::Fast2),
            ),
            Choice::new(
                [msg(Phrase::SetSpeedToFast), nb2msg(4)].concat(),
                create(Speed::Fast4),
            ),
            watchers_setting,
            Choice::new(msg(Phrase::Cancel), Action::Nothing),
        ],
    );
    menu.default_choice_index = 1;
    // The setting changes and the menu goes on; any other item ends it.
    loop {
        changed.set(false);
        menu.run(cx)?;
        if !changed.get() {
            return Ok(Flow::Stay);
        }
    }
}

/// The room the player entered, until they leave it, are removed, or its
/// game is played. `true` if a game was played (its end said the menu).
fn room(cx: &mut Client) -> Result<bool, Exit> {
    // Those who join hear whether the room takes watchers; its host chose.
    let n = net_ref(cx);
    let title = n
        .room
        .as_ref()
        .map(|r| {
            if r.is_host(&n.lobby.you) {
                r.title(&cx.res)
            } else {
                r.welcome(&cx.res)
            }
        })
        .unwrap_or_default();
    cx.voice.menu(&title);
    // Refused rules have no faction to choose: starting the game says why.
    let factions =
        Rules::load(&[cx.res.rules_text()]).map_or_else(|_| Vec::new(), |r| r.factions());
    let build = |cx: &mut Client| build_room(cx, &factions);
    let stop = |cx: &Client| {
        let n = net_ref(cx);
        n.closed.is_some() || n.room.is_none() || n.started.is_some()
    };
    let left = run_live(cx, &build, &stop)?;
    // A game that starts wins over a leave the server has not heard of.
    net::pump(cx);
    if left && net_ref(cx).started.is_none() {
        net::send(cx, ClientMsg::LeaveRoom);
        let n = net_mut(cx);
        n.room = None;
        n.version += 1;
        return Ok(false);
    }
    match net_mut(cx).started.take() {
        Some(start) => {
            play(cx, start)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

fn send_action(m: ClientMsg) -> Action {
    Action::run(move |cx| {
        net::send(cx, m.clone());
        Ok(Flow::Stay)
    })
}

/// The slot of the player an item was built for, now: the room may have
/// changed between the menu and the choice. A human is found wherever
/// they are; a computer only where it was, if it is the same kind, at any
/// level.
fn slot_now(cx: &Client, index: SlotIndex, player: &SlotPlayer) -> Option<SlotIndex> {
    let slots = &net_ref(cx).room.as_ref()?.state.slots;
    match player {
        SlotPlayer::Human(_) => slots.iter().position(|s| s.player == *player),
        SlotPlayer::Computer(c) => match &slots.get(index)?.player {
            SlotPlayer::Computer(now) if now.ai_type() == c.ai_type() => Some(index),
            _ => None,
        },
    }
}

/// An item acting on the slot of `player` (at `index` when the menu was
/// built); nothing happens if that player is no longer there.
fn slot_action(
    index: SlotIndex,
    player: &SlotPlayer,
    make: impl Fn(SlotIndex) -> ClientMsg + 'static,
) -> Action {
    let player = player.clone();
    Action::run(move |cx| {
        if let Some(slot) = slot_now(cx, index, &player) {
            net::send(cx, make(slot));
        }
        Ok(Flow::Stay)
    })
}

fn faction_choices(cx: &Client, index: usize, slot: &Slot, factions: &[String]) -> Vec<Choice> {
    let name = seat_name_in_sentence(slot);
    let player = &slot.player;
    if factions.len() <= 1 {
        return Vec::new();
    }
    std::iter::once("random_faction".to_owned())
        .chain(factions.iter().cloned())
        .filter(|f| f != slot.faction.as_str())
        .filter_map(|f| {
            let faction = Faction::new(f.as_str()).ok()?;
            let label = [name.clone(), cx.res.style().get(&f).title_msg()].concat();
            Some(Choice::new(
                label,
                slot_action(index, player, move |slot| ClientMsg::SetFaction {
                    slot,
                    faction: faction.clone(),
                }),
            ))
        })
        .collect()
}

/// The organizer's choices of a seat's level and income, which the server
/// makes.
fn level_and_income_choices(index: usize, slot: &Slot) -> Vec<Choice> {
    seat_settings(slot)
        .into_iter()
        .map(|(label, setting)| {
            let action = slot_action(index, &slot.player, move |slot| match setting {
                SeatSetting::Skill(skill) => ClientMsg::SetSkill { slot, skill },
                SeatSetting::Income(income) => ClientMsg::SetIncome { slot, income },
            });
            Choice::new(label, action)
        })
        .collect()
}

fn build_room(cx: &mut Client, factions: &[String]) -> Menu {
    let net = net_ref(cx);
    let Some(room) = &net.room else {
        return Menu::new(
            Vec::new(),
            vec![Choice::new(msg(Phrase::QuitMenuItem), Action::CloseMenu)],
        );
    };
    let you = net.lobby.you.clone();
    let slots = &room.state.slots;
    let map = &room.state.map;
    let mut choices = Vec::new();
    if room.is_host(&you) {
        if slots.len() < usize::from(map.nb_players_max) {
            for p in net.lobby.available_players() {
                let label = [msg(Phrase::Invite), vec![MsgPart::literal(p.as_str())]].concat();
                choices.push(Choice::new(
                    label,
                    send_action(ClientMsg::Invite { login: p }),
                ));
            }
            for computer in Computer::NORMAL {
                let label = [msg(Phrase::Invite), computer_name(computer)].concat();
                choices.push(Choice::new(
                    label,
                    send_action(ClientMsg::AddComputer { computer }),
                ));
            }
        }
        if slots.len() >= usize::from(map.nb_players_min) {
            choices.push(Choice::new(msg(Phrase::Start), Action::run(start_game)));
        }
        for (i, slot) in slots.iter().enumerate() {
            let name = seat_name_in_sentence(slot);
            let alliances = slots.len().min(usize::from(MAX_ALLIANCE));
            for a in 1..=alliances as u8 {
                if a != slot.alliance {
                    let label = [
                        msg(Phrase::Move),
                        name.clone(),
                        msg(Phrase::ToAlliance),
                        nb2msg(i64::from(a)),
                    ]
                    .concat();
                    choices.push(Choice::new(
                        label,
                        slot_action(i, &slot.player, move |slot| ClientMsg::SetAlliance {
                            slot,
                            alliance: a,
                        }),
                    ));
                }
            }
            let mine = slot.player == SlotPlayer::Human(you.clone());
            if mine || matches!(slot.player, SlotPlayer::Computer(_)) {
                choices.extend(faction_choices(cx, i, slot, factions));
            }
            choices.extend(level_and_income_choices(i, slot));
        }
        for (i, slot) in slots.iter().enumerate() {
            if slot.player != SlotPlayer::Human(you.clone()) {
                let label = [msg(Phrase::Remove), seat_name(slot)].concat();
                choices.push(Choice::new(
                    label,
                    slot_action(i, &slot.player, |slot| ClientMsg::RemoveSlot { slot }),
                ));
            }
        }
    } else {
        if let Some(i) = room.slot_of(&you) {
            let slot = &slots[i];
            choices.extend(faction_choices(cx, i, slot, factions));
            choices.push(match room.map {
                MapState::Downloading => Choice::new(msg(Phrase::Downloading), Action::Nothing),
                MapState::Refused => Choice::new(msg(Phrase::GameCannotStart), Action::Nothing),
                MapState::Ready(_) if slot.ready => Choice::new(
                    msg(Phrase::IAmNotReady),
                    send_action(ClientMsg::SetReady { ready: false }),
                ),
                MapState::Ready(_) => Choice::new(
                    msg(Phrase::IAmReady),
                    send_action(ClientMsg::SetReady { ready: true }),
                ),
            });
        }
    }
    choices.push(Choice::new(
        [msg(Phrase::QuitMenuItem), msg(Phrase::LeaveThisGame)].concat(),
        Action::CloseMenu,
    ));
    // Entering the room said the title. It never changes here: a new one
    // would cut off the item being said.
    Menu::new(title_of(&room.state.map), choices)
}

/// Asks the server to start the room's game: the room's host only. The
/// server builds the game from the texts this client has: the rules and
/// computer players of its layers with the map's own, and the map.
fn start_game(cx: &mut Client) -> Result<Flow, Exit> {
    let texts = net_ref(cx)
        .room
        .as_ref()
        .and_then(|r| r.map())
        .and_then(|map| game_texts(cx, &map));
    match texts {
        Some(texts) => net::send(cx, ClientMsg::Start { texts }),
        None => cx
            .voice
            .alert(&[cue(Cue::Beep), msg(Phrase::GameCannotStart)].concat()),
    }
    Ok(Flow::Stay)
}

/// The texts a server builds the game on `map` from, as this client has
/// them. `None` if one is too long to send.
pub fn game_texts(cx: &mut Client, map: &Map) -> Option<GameTexts> {
    cx.res.set_map(Some(map));
    let rules = cx.res.rules_text();
    let ai = cx.res.ai_text();
    cx.res.set_map(None);
    let texts = (|| {
        Ok::<_, soundrts_protocol::Invalid>(GameTexts {
            rules: GameText::new(rules)?,
            ai: GameText::new(ai)?,
            map: GameText::new(map.definition.clone())?,
        })
    })();
    texts
        .map_err(|e| cx.log.warning(format!("cannot send the game: {e}")))
        .ok()
}

/// Plays or watches the game the server started, from the room's map. A
/// game whose map is missing is left. A watcher who joins a game that runs
/// may still be downloading its map: a menu waits for it, from which they
/// can leave the game, while its turns wait to be taken.
fn play(cx: &mut Client, seated: net::Seated) -> Result<(), Exit> {
    let build = |_: &mut Client| {
        let leave = [msg(Phrase::QuitMenuItem), msg(Phrase::LeaveThisGame)].concat();
        Menu::new(
            msg(Phrase::Downloading),
            vec![Choice::new(leave, Action::CloseMenu)],
        )
    };
    let stop = |cx: &Client| {
        let n = net_ref(cx);
        n.closed.is_some() || !n.downloading()
    };
    net::pump(cx);
    let left = run_live(cx, &build, &stop)?;
    let room_map = net_ref(cx)
        .room
        .as_ref()
        .and_then(|r| r.map())
        .filter(|m| m.hash().as_ref() == Some(&seated.map.hash));
    let map = room_map.or_else(|| cx.res.find_multiplayer_map(&seated.map.hash));
    let result = match map {
        _ if left => {
            net::leave_game(cx);
            cx.voice.menu(&msg(Phrase::MakeASelectionReminder));
            Ok(())
        }
        Some(map) => session::play_on_server(cx, &map, &seated),
        // The lobby says so.
        None if closed(cx) => Ok(()),
        None => {
            cx.log.warning("cannot play the game: no map");
            crate::net::leave_game(cx);
            cx.voice
                .alert(&[cue(Cue::Beep), msg(Phrase::GameCannotStart)].concat());
            Ok(())
        }
    };
    let n = net_mut(cx);
    n.room = None;
    n.game = None;
    n.version += 1;
    result
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::clock::Clock;
    use crate::input::Mods;
    use crate::testkit::{FakeServer, Harness, Script, snapshot};
    use crate::voice::{UtteranceLog, VoiceEvent};

    /// The player of `script` connects to a server that welcomes them after
    /// `answer` seconds, on the test clock.
    fn with_an_answer_after(answer: f64, script: Script) -> Harness {
        let mut h = Harness::new("en", script);
        let clock = h.clock.clone();
        let cx = &mut h.client;
        let welcomed = wait_for(cx, Some(Phrase::Processing), || {
            (clock.now() >= answer).then_some(())
        });
        if welcomed == Ok(Some(())) {
            let (server, conn) = FakeServer::new(clock.clone());
            let lobby = snapshot("andrew", &[]);
            let content = cx.res.content_hash();
            // The script ends by closing the window.
            let left = play_on(cx, conn, lobby, content, None, server.redial());
            assert_eq!(left, Err(Exit));
        }
        h
    }

    #[test]
    fn a_key_typed_before_a_quick_server_answers_skips_its_welcome() {
        let script = Script::new()
            .at(0.2)
            .tap(Key::Down)
            .at(30.0)
            .tap(Key::LShift);
        let h = with_an_answer_after(0.5, script);
        assert_eq!(
            h.said_since(0),
            [
                "welcome andrew on the server of test",
                "please make a selection",
            ]
        );
        let started: Vec<f64> = h
            .utterance_log
            .events_from(0)
            .iter()
            .filter_map(|e| match e {
                VoiceEvent::Started { time, .. } => Some(*time),
                VoiceEvent::Cut { .. } => None,
            })
            .collect();
        // The welcome takes more than a second to say.
        assert!(started[1] - started[0] < 0.2, "{started:?}");
    }

    #[test]
    fn escape_before_a_quick_server_answers_gives_it_up() {
        let script = Script::new()
            .at(0.3)
            .tap(Key::Escape)
            .at(30.0)
            .tap(Key::LShift);
        assert_eq!(with_an_answer_after(0.5, script).said_since(0), ["cancel"]);
    }

    /// Control is the key that silences a screen reader. It acts when it is
    /// released: here also after "processing" is due.
    #[test]
    fn a_key_typed_before_a_slow_server_answers_does_not_cut_off_processing() {
        for (key, up) in [(Key::LCtrl, 0.3), (Key::LCtrl, 0.8), (Key::Down, 0.3)] {
            let script = Script::new()
                .at(0.2)
                .key_down(key)
                .at(up)
                .key_up(key)
                .at(30.0)
                .tap(Key::LShift);
            let h = with_an_answer_after(3.0, script);
            assert_eq!(
                h.said_since(0)[..2],
                ["processing", "welcome andrew on the server of test"]
            );
            let events = h.utterance_log.events_from(0);
            assert!(!matches!(events[1], VoiceEvent::Cut { .. }), "{events:?}");
        }
    }

    #[test]
    fn escape_pressed_with_another_key_gives_up_a_slow_server() {
        let script = Script::new()
            .at(0.9)
            .tap(Key::Down)
            .tap(Key::Escape)
            .at(30.0)
            .tap(Key::LShift);
        assert_eq!(
            with_an_answer_after(1.5, script).said_since(0),
            ["processing", "cancel"]
        );
    }

    /// Else the server could still hear of a player who gave up.
    #[test]
    fn escape_drops_the_connection_before_the_menu_says_cancel() {
        struct Opening(Rc<Cell<usize>>, UtteranceLog);
        impl Drop for Opening {
            fn drop(&mut self) {
                self.0.set(self.1.events_from(0).len());
            }
        }
        let mut h = Harness::new("en", Script::new().keep_open());
        h.press(Key::Escape, Mods::NONE);
        let said_before = Rc::new(Cell::new(usize::MAX));
        let opening = Opening(said_before.clone(), h.utterance_log.clone());
        let given_up = wait_for(&mut h.client, None, move || {
            let _ = &opening;
            None::<()>
        });
        assert_eq!((given_up, said_before.get()), (Ok(None), 0));
        assert_eq!(h.said_since(0), ["cancel"]);
    }

    #[test]
    fn closing_the_window_ends_the_wait_though_escape_is_pressed_too() {
        let mut h = Harness::new("en", Script::new().keep_open());
        h.client.input.post(Event::Quit);
        h.press(Key::Escape, Mods::NONE);
        assert_eq!(wait_for(&mut h.client, None, || Some(())), Err(Exit));
    }
}
