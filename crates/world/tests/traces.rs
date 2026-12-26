//! The recorded traces: the maps built and the games played from the cases
//! of `tests/traces/cases.txt` must match `tests/traces/expected` exactly.
//! With `UPDATE_EXPECTED=1` the tests write what the port computes there
//! instead. See `tests/traces/README.md`.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;

use soundrts_world::entity::{ActionKind, Entity, Place};
use soundrts_world::msg::MsgPart;
use soundrts_world::{
    AiScripts, Controller, ControllerKind, Event, PlayerId, Rules, World,
    multiplayer_default_triggers,
};

fn traces_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/traces")
}

struct Case {
    name: String,
    kind: String,
    map: String,
    rules: Vec<String>,
    ai: Vec<String>,
    seed: i64,
    triggers: String,
    players: String,
    scenario: String,
    ticks: usize,
}

fn cases() -> Vec<Case> {
    let text = std::fs::read_to_string(traces_dir().join("cases.txt")).unwrap();
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: BTreeMap<&str, &str> = line
            .split_whitespace()
            .filter_map(|x| x.split_once('='))
            .collect();
        let list = |k: &str, d: &str| {
            f.get(k)
                .copied()
                .unwrap_or(d)
                .split(',')
                .map(str::to_owned)
                .collect()
        };
        out.push(Case {
            name: f["name"].to_owned(),
            kind: f["kind"].to_owned(),
            map: f["map"].to_owned(),
            rules: list("rules", "res/rules.txt"),
            ai: list("ai", "res/ai.txt"),
            seed: f.get("seed").map_or(0, |s| s.parse().unwrap()),
            triggers: f.get("triggers").copied().unwrap_or("none").to_owned(),
            players: f.get("players").copied().unwrap_or("").to_owned(),
            scenario: f.get("scenario").copied().unwrap_or("").to_owned(),
            ticks: f.get("ticks").map_or(0, |s| s.parse().unwrap()),
        });
    }
    out
}

fn make_world(case: &Case) -> World {
    let joined = |paths: &[String]| {
        paths
            .iter()
            .map(|p| common::read(p))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let rules = Rules::load(&[joined(&case.rules)]).unwrap();
    let ai = AiScripts::load(&[joined(&case.ai)]);
    let triggers = if case.triggers == "multiplayer" {
        multiplayer_default_triggers()
    } else {
        Vec::new()
    };
    let mut w = World::new(rules, ai, triggers, case.seed);
    // The scenarios add units with `cmd add_units`.
    w.allow_cheatmode = true;
    w.load_and_build_map(&common::read(&case.map))
        .unwrap_or_else(|e| panic!("{}: {e}", case.map));
    w
}

fn dump_static(w: &World) -> Vec<String> {
    let m = &w.map;
    // The recorded dumps hold the numbers of the original. The maps now
    // hold the names that the import gave those numbers, so each name is
    // written as its number: the dump shows that the import kept the
    // original's title and objective.
    let number = |part: &MsgPart| match part {
        MsgPart::Name(name) => soundrts_import::names::names()
            .game_number(name)
            .unwrap_or_else(|| panic!("{name} is no name of the original"))
            .to_string(),
        MsgPart::Count(n) => n.to_string(),
        other => panic!("{other:?} in a map"),
    };
    let join = |v: &[MsgPart]| v.iter().map(number).collect::<Vec<_>>().join(",");
    let mut out = vec![format!(
        "map title={} objective={} players={}-{} starts={} computers={} food={}",
        join(&m.header.title),
        join(&m.objective),
        m.header.nb_players_min,
        m.header.nb_players_max,
        m.players_starts.len(),
        m.computers_starts.len(),
        m.global_food_limit
    )];
    for s in &w.squares {
        out.push(format!(
            "square {} id={} x={} y={} high={} water={} ground={} air={} terrain={} speed={},{} cover={},{}",
            s.name,
            s.id,
            s.x,
            s.y,
            u8::from(s.high_ground),
            u8::from(s.is_water),
            u8::from(s.is_ground),
            u8::from(s.is_air),
            s.type_name,
            s.terrain_speed.0,
            s.terrain_speed.1,
            s.terrain_cover.0,
            s.terrain_cover.1
        ));
        for &e in &s.exits {
            let x = w.entity(e).unwrap();
            let data = x.exit().unwrap();
            out.push(format!(
                "  exit {} {} {} {} {} other={} portal={}",
                x.id,
                x.type_name,
                x.x,
                x.y,
                x.o,
                data.other_side.map_or("None".to_owned(), |o| o.to_string()),
                u8::from(data.is_a_portal)
            ));
        }
        for &o in &s.objects {
            let x = w.entity(o).unwrap();
            out.push(format!(
                "  object {} {} {} {} qty={}",
                x.id, x.type_name, x.x, x.y, x.stats.qty
            ));
        }
    }
    // The saved map names its title and objective, as the game's maps do.
    let as_recorded = |line: &str| match line.split_once(' ') {
        Some((keyword @ ("title" | "objective"), words)) => {
            let parts: Vec<MsgPart> = words.split(' ').filter_map(MsgPart::named).collect();
            format!("{keyword} {}", join(&parts).replace(',', " "))
        }
        _ => line.to_owned(),
    };
    let mut saved: Vec<String> = w.save_map().lines().map(as_recorded).collect();
    saved.sort();
    out.extend(saved.into_iter().map(|l| format!("save {l}")));
    out
}

fn obj_line(w: &World, o: &Entity) -> String {
    let creature = o.creature();
    let hp = creature.map_or("-".into(), |c| c.hp.to_string());
    let mana = creature.map_or("-".into(), |c| c.mana.to_string());
    let player = o
        .player()
        .map_or("-".to_owned(), |p| w.player(p).obj_id.to_string());
    let orders = o
        .orders()
        .iter()
        .map(|x| x.keyword().as_str())
        .collect::<Vec<_>>()
        .join(",");
    let action = match creature.and_then(|c| c.action.as_ref()) {
        Some(a) => match a.kind {
            ActionKind::Plain => "Action",
            ActionKind::Move => "MoveAction",
            ActionKind::MoveXy => "MoveXYAction",
            ActionKind::Attack => "AttackAction",
        },
        None => "-",
    };
    format!(
        "{} {} {} {} {} hp={hp} mana={mana} qty={} player={player} orders={orders} action={action}",
        o.id, o.type_name, o.x, o.y, o.o, o.stats.qty
    )
}

fn dump_tick(w: &World) -> Vec<String> {
    let mut lines = vec![format!(
        "time {} random {:016x}",
        w.time,
        w.random.state_fingerprint()
    )];
    for &p in &w.players {
        let pl = w.player(p);
        lines.push(format!(
            "player {} res={} food={} used={} units={} upgrades={} perception={} memory={} observed={} victory={} defeat={}",
            pl.obj_id,
            pl.resources.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
            pl.food,
            pl.used_food,
            pl.units.len(),
            pl.upgrades
                .iter()
                .flat_map(|(t, n)| std::iter::repeat_n(w.rules.ty(t).name.as_str(), n as usize))
                .collect::<Vec<_>>()
                .join(","),
            pl.perception.len(),
            pl.memory.len(),
            pl.observed_squares.len(),
            u8::from(pl.has_victory),
            u8::from(pl.has_been_defeated)
        ));
    }
    for s in &w.squares {
        for &o in &s.objects {
            let e = w.entity(o).unwrap();
            lines.push(obj_line(w, e));
            if let Some(inside) = e.inside() {
                for &i in inside {
                    lines.push(format!("  in {}", obj_line(w, w.entity(i).unwrap())));
                }
            }
        }
    }
    lines
}

/// A scenario command with its placeholders resolved, or `None` when one of
/// them names nothing (the command is then skipped). `{u:<type>:<n>}` is a
/// unit of the player and `{eu:...}` one of the other player; `{here:...}`,
/// `{hn:...}` and `{there:...}` are the id and name of a unit's square;
/// `{at:<square>:<type>:<n>}` is an object of a square; `{mead:<n>}` and
/// `{loc:<type>:<n>}` are objects on the square of the player's first unit;
/// `{ids:<type>}` is a group of the player's units; `{sq:<square>}` is a
/// square's id.
fn resolve(w: &World, players: &[PlayerId], pi: usize, cmd: &str) -> Option<String> {
    let me = players[pi];
    let other = players
        .get(1 - pi.min(1))
        .copied()
        .filter(|_| players.len() > 1);
    let units = |p: PlayerId, t: &str| -> Vec<soundrts_world::EntityId> {
        w.player(p)
            .units
            .iter()
            .copied()
            .filter(|&u| &*w.entity(u).unwrap().type_name == t)
            .collect()
    };
    let square_id = |place: Option<Place>| match place? {
        Place::Square(s) => Some(w.square(s).id.to_string()),
        Place::Inside(_) => None,
    };
    let mut out = String::new();
    let mut rest = cmd;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let end = rest[start..].find('}')? + start;
        let parts: Vec<&str> = rest[start + 1..end].split(':').collect();
        let idx = |i: usize| parts.get(i).and_then(|s| s.parse::<usize>().ok());
        let value = match parts[0] {
            "u" => units(me, parts[1]).get(idx(2)?)?.to_string(),
            "eu" => units(other?, parts[1]).get(idx(2)?)?.to_string(),
            "here" => square_id(w.entity(*units(me, parts[1]).get(idx(2)?)?)?.place)?,
            "hn" => match w.entity(*units(me, parts[1]).get(idx(2)?)?)?.place? {
                Place::Square(s) => w.square(s).name.clone(),
                Place::Inside(_) => return None,
            },
            "there" => square_id(w.entity(*units(other?, parts[1]).get(idx(2)?)?)?.place)?,
            "at" => {
                let s = w.square_by_name(parts[1])?;
                let objs: Vec<_> = w
                    .square(s)
                    .objects
                    .iter()
                    .copied()
                    .filter(|&o| &*w.entity(o).unwrap().type_name == parts[2])
                    .collect();
                objs.get(idx(3)?)?.to_string()
            }
            "mead" | "loc" => {
                let (t, i) = match parts[0] {
                    "mead" => ("meadow", idx(1)?),
                    _ => (*parts.get(1)?, idx(2)?),
                };
                let first = *w.player(me).units.first()?;
                let Some(Place::Square(s)) = w.entity(first)?.place else {
                    return None;
                };
                let objs: Vec<_> = w
                    .square(s)
                    .objects
                    .iter()
                    .copied()
                    .filter(|&o| &*w.entity(o).unwrap().type_name == t)
                    .collect();
                objs.get(i)?.to_string()
            }
            "ids" => {
                let ids: Vec<i64> = units(me, parts[1]).iter().map(|u| i64::from(u.0)).collect();
                soundrts_world::group::encode(&ids)
            }
            "sq" => w.square(w.square_by_name(parts[1])?).id.to_string(),
            other => panic!("unknown placeholder {other}"),
        };
        out.push_str(&value);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// `login` or `ai_<type>`, then optionally `:<alliance>`.
fn controllers(spec: &str) -> Vec<Controller> {
    spec.split(',')
        .map(|s| {
            let (s, alliance) = match s.split_once(':') {
                Some((s, a)) => (s, Some(a)),
                None => (s, None),
            };
            let mut c = match s.strip_prefix("ai_") {
                Some(ai) => Controller::computer(ai),
                None => Controller::human(s, false),
            };
            if let Some(a) = alliance {
                c.alliance = Some(a.to_owned());
            }
            c
        })
        .collect()
}

/// Whether the tests write what the port produces to `expected/` instead of
/// comparing (`UPDATE_EXPECTED=1`).
fn updating() -> bool {
    std::env::var_os("UPDATE_EXPECTED").is_some_and(|v| v == "1")
}

/// Compares `actual` with the file `expected/<file>`, byte for byte. With
/// `UPDATE_EXPECTED=1`, writes `actual` to the file instead. On a
/// difference, returns the file's text (empty if the file is missing).
fn check_expected(file: &str, actual: &str) -> Result<(), String> {
    let path = traces_dir().join("expected").join(file);
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    if expected == actual {
        Ok(())
    } else if updating() {
        std::fs::write(&path, actual).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        Ok(())
    } else {
        Err(expected)
    }
}

/// Panics with the first line that differs between two texts that differ.
fn compare(name: &str, expected: &str, actual: &str) {
    let expected: Vec<&str> = expected.lines().collect();
    let actual: Vec<&str> = actual.lines().collect();
    for (i, (e, a)) in expected.iter().zip(&actual).enumerate() {
        if e != a {
            let tick = expected[..=i]
                .iter()
                .rev()
                .find(|l| l.starts_with("tick "))
                .cloned();
            let from = i.saturating_sub(3);
            panic!(
                "{name}: line {} differs ({tick:?})\nexpected: {e}\nactual:   {a}\ncontext (expected):\n{}\ncontext (actual):\n{}",
                i + 1,
                expected[from..(i + 3).min(expected.len())].join("\n"),
                actual[from..(i + 3).min(actual.len())].join("\n"),
            );
        }
    }
    assert_eq!(
        expected.len(),
        actual.len(),
        "{name}: not the same number of lines"
    );
    panic!("{name}: the same lines, but other line ends");
}

fn fnv64(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A scripted game as the port plays it.
struct Trace {
    /// One line per update: the turn, the hash of the full dump and the
    /// dump's first line.
    summary: Vec<String>,
    /// One line per update: the turn and [`World::digest_u64`].
    digests: Vec<String>,
    /// The dump of every update.
    full: Vec<String>,
}

/// Runs a scripted game.
fn run_trace(case: &Case) -> Trace {
    let mut w = make_world(case);
    let scenario = std::fs::read_to_string(traces_dir().join(&case.scenario)).unwrap();
    // `expect <player> <event>`: the player must hear, at some update, an
    // event of an entity whose `<type name> <event text>` starts with
    // `<event>`. The player then records events, which the dump and the
    // digest leave out.
    let mut expected: Vec<(usize, String, bool)> = Vec::new();
    for line in scenario.lines() {
        if let Some(rest) = line.trim().strip_prefix("expect ") {
            let (pi, event) = rest.split_once(' ').unwrap();
            expected.push((pi.parse().unwrap(), event.to_owned(), false));
        }
    }
    let mut controllers = controllers(&case.players);
    for &(pi, ..) in &expected {
        if let ControllerKind::Human { local, .. } = &mut controllers[pi].kind {
            *local = true;
        }
    }
    let players = w.populate_map(&controllers, true, true).unwrap();
    let mut by_tick: BTreeMap<usize, Vec<(usize, String)>> = BTreeMap::new();
    for line in scenario.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("expect ") {
            continue;
        }
        let mut it = line.splitn(3, ' ');
        let tick = it.next().unwrap().parse().unwrap();
        let pi = it.next().unwrap().parse().unwrap();
        by_tick
            .entry(tick)
            .or_default()
            .push((pi, it.next().unwrap().to_owned()));
    }
    let mut summary = Vec::new();
    let mut digests = Vec::new();
    let mut full = Vec::new();
    for t in 0..case.ticks {
        for (pi, cmd) in by_tick.get(&t).cloned().unwrap_or_default() {
            if let Some(r) = resolve(&w, &players, pi, &cmd)
                && w.players.contains(&players[pi])
            {
                w.queue_command(players[pi], &r);
            }
        }
        w.update();
        let mut heard: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for &(pi, ..) in &expected {
            heard.entry(pi).or_insert_with(|| {
                w.drain_events(players[pi])
                    .into_iter()
                    .filter_map(|e| match e {
                        Event::Entity { entity, event } => {
                            Some(format!("{} {}", entity.type_name, event.text()))
                        }
                        _ => None,
                    })
                    .collect()
            });
        }
        for (pi, event, seen) in &mut expected {
            *seen |= heard[pi].iter().any(|h| h.starts_with(event.as_str()));
        }
        let lines = dump_tick(&w);
        summary.push(format!(
            "tick {t} {} {}",
            fnv64(&lines.join("\n")),
            lines[0]
        ));
        digests.push(format!("tick {t} {:016x}", w.digest_u64()));
        full.push(format!("tick {t}"));
        full.extend(lines);
    }
    for (pi, event, seen) in &expected {
        assert!(
            *seen,
            "{}: player {pi} never heard {event:?}: the case no longer covers what it says",
            case.name
        );
    }
    Trace {
        summary,
        digests,
        full,
    }
}

/// Where the tests write the full dump of a case that differs.
fn actual_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/traces-actual")
}

/// Writes the full dump of a case to `target/traces-actual/<case>.txt`.
fn write_actual(name: &str, dump: &[String]) -> PathBuf {
    let dir = actual_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.txt"));
    std::fs::write(&path, dump.join("\n") + "\n").unwrap();
    path
}

const IF_INTENDED: &str = "If the change is intended, run the test again with UPDATE_EXPECTED=1 \
     and review the diff of tests/traces/expected (see tests/traces/README.md).";

/// The built maps: one line per static case, its name and the hash of its
/// dump, in `expected/static_hashes.txt`.
fn check_static() {
    let mut text = String::new();
    let mut dumps = Vec::new();
    for case in cases().into_iter().filter(|c| c.kind == "static") {
        let dump = dump_static(&make_world(&case));
        let line = format!("{} {}", case.name, fnv64(&dump.join("\n")));
        text.push_str(&line);
        text.push('\n');
        dumps.push((case.name, line, dump));
    }
    if let Err(expected) = check_expected("static_hashes.txt", &text) {
        let mut differ = Vec::new();
        for (name, line, dump) in &dumps {
            if !expected.lines().any(|l| l == line) {
                let path = write_actual(name, dump);
                differ.push(format!("{line} (full dump: {})", path.display()));
            }
        }
        panic!(
            "the built maps differ from expected/static_hashes.txt:\n{}\n{IF_INTENDED}",
            differ.join("\n")
        );
    }
}

/// The scripted games whose name starts with `prefix`: one line per update
/// in `expected/<case>.txt`, and the digest of the whole world after each
/// update in `expected/<case>.digest.txt`. The dump covers less than the
/// digest, but it stays the same when only the way the state is stored
/// changes.
fn check(prefix: &str) {
    let mut n = 0;
    for case in cases()
        .into_iter()
        .filter(|c| c.kind == "trace" && c.name.starts_with(prefix))
    {
        let trace = run_trace(&case);
        let text = trace.summary.join("\n") + "\n";
        if let Err(expected) = check_expected(&format!("{}.txt", case.name), &text) {
            let path = write_actual(&case.name, &trace.full);
            eprintln!("{}: the full dump is in {}", case.name, path.display());
            eprintln!("{IF_INTENDED}");
            compare(&case.name, &expected, &text);
        }
        let digests = trace.digests.join("\n") + "\n";
        let file = format!("{}.digest.txt", case.name);
        if let Err(expected) = check_expected(&file, &digests) {
            eprintln!("{IF_INTENDED}");
            compare(&file, &expected, &digests);
        }
        n += 1;
    }
    assert!(n > 0, "no case starting with {prefix}");
}

/// The comparison is not vacuous: another seed gives another game.
#[test]
fn a_different_seed_gives_a_different_trace() {
    let mut case = cases().into_iter().find(|c| c.name == "trace_jl1").unwrap();
    let first = run_trace(&case);
    case.seed += 1;
    let second = run_trace(&case);
    assert_eq!(first.summary.len(), case.ticks, "one line per update");
    assert_eq!(first.digests.len(), case.ticks, "one digest per update");
    assert_ne!(
        first.summary, second.summary,
        "a different seed gave the same trace"
    );
    assert_ne!(
        first.digests, second.digests,
        "a different seed gave the same digests"
    );
}

#[test]
fn built_maps_match_the_recording() {
    check_static();
}

#[test]
fn game_on_jl1_matches_the_recording_tick_by_tick() {
    check("trace_jl1");
}

#[test]
fn fight_on_jl7_matches_the_recording_tick_by_tick() {
    check("trace_jl7");
}

#[test]
fn campaign_mission_3_matches_the_recording_tick_by_tick() {
    check("trace_campaign3");
}

#[test]
fn portals_on_the_cyclic_map_match_the_recording_tick_by_tick() {
    check("trace_cyclic");
}

#[test]
fn boats_walls_spells_and_computer_orders_on_jl5_match_the_recording_tick_by_tick() {
    check("trace_jl5");
}

#[test]
fn campaign_mission_2_triggers_match_the_recording_tick_by_tick() {
    check("trace_campaign2");
}

#[test]
fn orders_no_other_case_gives_match_the_recording_tick_by_tick() {
    check("trace_orders");
}

#[test]
fn upgrades_spells_and_a_wall_on_an_exit_match_the_recording_tick_by_tick() {
    check("trace_spells");
}

/// `TRACES_ONLY=<prefix>` narrows the games with computer players to the
/// cases starting with it, to debug one of them.
#[test]
fn games_with_computer_players_match_the_recording_tick_by_tick() {
    let only = std::env::var("TRACES_ONLY").unwrap_or_default();
    check(&format!(
        "trace_ai_{}",
        only.trim_start_matches("trace_ai_")
    ));
}
