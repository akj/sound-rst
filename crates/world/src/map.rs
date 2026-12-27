//! Map definitions: parsing, building the squares and resources, placing
//! the players, and writing a map back (`World._parse_map`,
//! `World._build_map`, `World.populate_map`, `World.save_map`).
//!
//! A map may come from a server, so a map over one of the limits below, or
//! over the text limits of [`crate::defs`], is refused with a [`MapError`].
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use regex::Regex;

use crate::defs::{MAX_NUMBER, bounded, check_size, keyword_lines, preprocess_within_limits};
use crate::entity::{Place, PlayerId, SquareId};
use crate::msg::{Msg, MsgPart};
use crate::nofloat::{PRECISION, floordiv, py_float, py_int, to_int};
use crate::player::{Controller, ControllerKind, Player, PlayerKind, Upgrades};
use crate::rules::{AirGround, BaseClass};
use crate::square::Square;
use crate::triggers::{Expr, Trigger, is_trigger_name, list_to_tree};
use crate::world::World;

/// The map cannot be loaded. The message says why, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapError(pub String);

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MapError {}

/// The most lines (`nb_lines`) a map may have: square names have at most
/// two digits.
pub const MAX_LINES: i64 = 99;

/// The widest square a map may have (`square_width`). The maps of the
/// original use 26 at most.
pub const MAX_SQUARE_WIDTH: i64 = 100;

/// The most meadows a map may put on each square (`nb_meadows_by_square`).
/// The maps of the original put 12 at most.
pub const MAX_MEADOWS_BY_SQUARE: i64 = 50;

/// The most units that all the starts of a map may give together, counted
/// before the players are placed, and the most units one count of an
/// `add_units` action adds. The maps of the original give 1704 at most.
pub const MAX_START_UNITS: i64 = 10_000;

/// The most passages (paths and bridges) a map may have. Each is a pair of
/// exits, and finding a way goes through every exit of a square. The maps
/// of the original have 859 at most.
pub const MAX_PASSAGES: usize = 2000;

/// The most exits a square may have. Finding a way through a square goes
/// from each of its exits to each other. The squares of the original have
/// 4 at most.
pub const MAX_EXITS_BY_SQUARE: usize = 16;

/// The most starting places a map may have: `player`, `computer` and
/// `computer_only` lines and starting squares together. The maps of the
/// original have 42 at most.
pub const MAX_STARTS: usize = 200;

/// The most `trigger` lines a map may have. The maps of the original have 9
/// at most.
pub const MAX_TRIGGERS: usize = 1000;

/// The most words and lists the triggers may come to once each is copied
/// to every start it belongs to. A trigger for `players` is copied to every
/// player's start, and each copy is checked every turn. The maps of the
/// original come to 192 at most.
pub const MAX_COPIED_TRIGGER_SIZE: usize = 20_000;

fn formatted(line: &str, msg: &str) -> String {
    if line.is_empty() {
        msg.to_owned()
    } else {
        format!("{msg} (in \"{line}\")")
    }
}

fn map_error(line: &str, msg: &str) -> MapError {
    MapError(formatted(line, msg))
}

/// `n`, or an error if it is beyond [`MAX_NUMBER`].
fn number(line: &str, n: i64) -> Result<i64, MapError> {
    bounded(n).ok_or_else(|| map_error(line, &format!("{n} is beyond {MAX_NUMBER}")))
}

/// One item of a start: units of a type on a square, or a forbidden
/// technology.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartItem {
    Units {
        square: Option<String>,
        type_name: String,
        count: i64,
    },
    /// `-<type>`: the player may not build, train or research it.
    Forbidden(String),
}

/// A starting place: resources, units, and triggers of its player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub resources: Vec<i64>,
    pub items: Vec<StartItem>,
    pub(crate) triggers: Vec<Trigger>,
}

/// The lines of a map that the menus read too, before a game is built. A
/// later line of the same keyword takes the place of an earlier one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapHeader {
    /// What the `title` line names: phrases, sounds and counts.
    pub title: Msg,
    pub nb_players_min: i64,
    pub nb_players_max: i64,
}

impl Default for MapHeader {
    fn default() -> Self {
        MapHeader {
            title: Vec::new(),
            nb_players_min: 1,
            nb_players_max: 1,
        }
    }
}

impl MapHeader {
    /// The header of a map, and each of its lines that a later one replaces.
    /// What the map is refused for is told when a game is built: a line with
    /// a mistake says nothing here.
    pub fn read(map_definition: &str) -> (MapHeader, Vec<(usize, String)>) {
        let mut header = MapHeader::default();
        let keywords = ["title", "nb_players_min", "nb_players_max"];
        let lines = keyword_lines(map_definition, &keywords).unwrap_or_default();
        for (keyword, (_, value)) in &lines.last {
            let words: Vec<String> = value.split_whitespace().map(str::to_owned).collect();
            let _ = header.take(keyword, &words);
        }
        (header, lines.replaced)
    }

    /// Reads a line, if it is one of the header.
    fn take(&mut self, keyword: &str, args: &[String]) -> Option<Result<(), String>> {
        let count = || whole_number(keyword, args);
        Some(match keyword {
            "title" => named(args).map(|title| self.title = title),
            "nb_players_min" => count().map(|n| self.nb_players_min = n),
            "nb_players_max" => count().map(|n| self.nb_players_max = n),
            _ => return None,
        })
    }
}

/// What the words of a line name.
fn named(words: &[String]) -> Result<Msg, String> {
    MsgPart::all_named(words.iter().map(String::as_str))
        .map_err(|word| format!("{word} is not a name or a count"))
}

/// The number that a line of `keyword` holds.
fn whole_number(keyword: &str, args: &[String]) -> Result<i64, String> {
    let n = args.first().and_then(|x| py_int(x).ok());
    let n = n.ok_or_else(|| format!("{keyword} must be an integer"))?;
    bounded(n).ok_or_else(|| format!("{n} is beyond {MAX_NUMBER}"))
}

/// A map definition as parsed. Sizes are in squares here, except
/// `square_width`, which is multiplied by [`PRECISION`] when the map is
/// built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapDef {
    pub header: MapHeader,
    /// What the `objective` and `intro` lines name.
    pub objective: Msg,
    pub intro: Msg,
    pub timer_coefficient: i64,
    /// Square, deposit type, quantity as written.
    pub map_objects: Vec<(String, String, String)>,
    pub computers_starts: Vec<Start>,
    pub players_starts: Vec<Start>,
    pub starting_units: Vec<String>,
    /// As written, for the editor; `None` without a `starting_resources`
    /// line.
    pub starting_resources: Option<String>,
    /// The `player` and `computer_only` lines, for the editor.
    pub specific_starts: Vec<String>,
    pub square_width: i64,
    pub nb_lines: i64,
    pub nb_columns: i64,
    pub nb_rows: i64,
    pub nb_meadows_by_square: i64,
    /// Exit type and starting squares of west-east passages.
    pub west_east: Vec<(String, Vec<String>)>,
    pub south_north: Vec<(String, Vec<String>)>,
    pub terrain: BTreeMap<String, String>,
    pub terrain_speed: BTreeMap<String, (i64, i64)>,
    pub terrain_cover: BTreeMap<String, (i64, i64)>,
    pub water_squares: BTreeSet<String>,
    pub no_air_squares: BTreeSet<String>,
    pub ground_squares: BTreeSet<String>,
    pub starting_squares: Vec<String>,
    pub additional_meadows: Vec<String>,
    pub remove_meadows: Vec<String>,
    pub high_grounds: Vec<String>,
    pub scenario: i64,
    pub global_food_limit: i64,
}

impl Default for MapDef {
    fn default() -> Self {
        MapDef {
            header: MapHeader::default(),
            objective: Vec::new(),
            intro: Vec::new(),
            timer_coefficient: 1,
            map_objects: Vec::new(),
            computers_starts: Vec::new(),
            players_starts: Vec::new(),
            starting_units: Vec::new(),
            starting_resources: None,
            specific_starts: Vec::new(),
            square_width: 12,
            nb_lines: 0,
            nb_columns: 0,
            nb_rows: 0,
            nb_meadows_by_square: 0,
            west_east: Vec::new(),
            south_north: Vec::new(),
            terrain: BTreeMap::new(),
            terrain_speed: BTreeMap::new(),
            terrain_cover: BTreeMap::new(),
            water_squares: BTreeSet::new(),
            no_air_squares: BTreeSet::new(),
            ground_squares: BTreeSet::new(),
            starting_squares: Vec::new(),
            additional_meadows: Vec::new(),
            remove_meadows: Vec::new(),
            high_grounds: Vec::new(),
            scenario: 0,
            global_food_limit: crate::world::GLOBAL_FOOD_LIMIT,
        }
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `convert_and_split_first_numbers`: the leading numbers (with
/// [`PRECISION`]) and the rest.
pub fn convert_and_split_first_numbers(words: &[String]) -> (Vec<i64>, Vec<String>) {
    let mut numbers = Vec::new();
    for (i, w) in words.iter().enumerate() {
        match to_int(w) {
            Ok(n) => numbers.push(n),
            Err(_) => return (numbers, words.get(i..).unwrap_or_default().to_vec()),
        }
    }
    (numbers, Vec::new())
}

/// The `trigger` lines of a map as trees, each with its words: owners,
/// condition and action.
type TriggerTrees = Vec<(Vec<Expr>, String)>;

/// The number of words and lists in a trigger expression.
fn expr_size(e: &Expr) -> usize {
    match e {
        Expr::Word(_) => 1,
        Expr::List(l) => l.iter().map(expr_size).fold(1, usize::saturating_add),
    }
}

struct Patterns {
    strip_lines: Regex,
    random_choice: Regex,
    resources: Regex,
    paths: Regex,
    bridges: Regex,
    valid_word: Regex,
    square_name: Regex,
}

#[expect(
    clippy::expect_used,
    reason = "the patterns are constant, and every map test builds them"
)]
fn patterns() -> &'static Patterns {
    static P: std::sync::OnceLock<Patterns> = std::sync::OnceLock::new();
    P.get_or_init(|| Patterns {
        strip_lines: Regex::new(r"\s*\n\s*").expect("valid"),
        random_choice: Regex::new(r"(?ms)^#random_choice\n(.*?)\n#end_random_choice$")
            .expect("valid"),
        resources: Regex::new(r"(?m)^(goldmine|wood)s\s+([0-9]+)\s+(.*)$").expect("valid"),
        paths: Regex::new(r"(south_north|west_east)_paths").expect("valid"),
        bridges: Regex::new(r"(south_north|west_east)_bridges").expect("valid"),
        valid_word: Regex::new(r"^([a-z]+[0-9]+|[0-9]+(.[0-9]*)?|.[0-9]+)$").expect("valid"),
        square_name: Regex::new(r"^[a-z]+[0-9]+$").expect("valid"),
    })
}

/// Up to `most` maps that `map_definition` can become, which together have
/// every choice of each `#random_choice`, and how many that takes. A map
/// without one is its only way.
pub fn random_ways(map_definition: &str, most: usize) -> (Vec<String>, usize) {
    let only = || (vec![map_definition.to_owned()], 1);
    let p = patterns();
    let Ok(s) = preprocess_within_limits(map_definition) else {
        return only();
    };
    let s = p.strip_lines.replace_all(&s, "\n").into_owned();
    let bodies = p.random_choice.captures_iter(&s);
    let bodies = bodies.filter_map(|c| c.get(1).map(|m| m.as_str()));
    let Some(count) = bodies.map(|b| choices(b).len()).max() else {
        return only();
    };
    let way = |n: usize| {
        let nth = |c: &regex::Captures| {
            let choices = choices(c.get(1).map_or("", |m| m.as_str()));
            choices
                .iter()
                .cycle()
                .nth(n)
                .copied()
                .unwrap_or_default()
                .to_owned()
        };
        p.random_choice.replace_all(&s, nth).into_owned()
    };
    ((0..count.min(most)).map(way).collect(), count)
}

/// The choices of the text inside a `#random_choice`.
fn choices(body: &str) -> Vec<&str> {
    body.split("\n#end_choice\n").collect()
}

impl World {
    /// The map definition, to change while the map loads.
    fn map_mut(&mut self) -> &mut MapDef {
        Arc::make_mut(&mut self.map)
    }

    fn check_squares(&mut self, line: &str, squares: &mut Vec<String>) {
        let mut kept = Vec::new();
        for sq in squares.drain(..) {
            if patterns().square_name.is_match(&sq) {
                kept.push(sq);
            } else {
                self.warn(formatted(line, &format!("{sq} is not a square name")));
            }
        }
        *squares = kept;
    }

    fn add_start_to(
        &self,
        resources: Vec<i64>,
        items: &[String],
        sq: Option<String>,
    ) -> Result<Start, MapError> {
        let mut sq = sq;
        let mut start = Vec::new();
        let mut multiplicator = 1;
        for x in items {
            let b = x.as_bytes();
            let first_letter = b.first().is_some_and(u8::is_ascii_alphabetic);
            let is_a_square = first_letter && {
                let Some(second) = b.get(1) else {
                    return Err(MapError(format!("{x}: a one-letter word")));
                };
                second.is_ascii_digit()
                    && (b.len() == 2 || (b.len() == 3 && b.get(2).is_some_and(u8::is_ascii_digit)))
            };
            if is_a_square {
                sq = Some(x.clone());
                multiplicator = 1;
            } else if x.starts_with('-') {
                start.push(StartItem::Forbidden(x.clone()));
            } else if is_digits(x) {
                multiplicator = py_int(x).map_err(|_| MapError(format!("invalid number: {x}")))?;
            } else {
                start.push(StartItem::Units {
                    square: sq.clone(),
                    type_name: x.clone(),
                    count: multiplicator,
                });
                multiplicator = 1;
            }
        }
        Ok(Start {
            resources,
            items: start,
            triggers: Vec::new(),
        })
    }

    /// Reads a trigger, and copies it to the starts of its owners. `copied`
    /// counts the size of the copies made so far, against
    /// [`MAX_COPIED_TRIGGER_SIZE`].
    fn add_trigger(
        &mut self,
        tree: Vec<Expr>,
        words_line: &str,
        copied: &mut usize,
    ) -> Result<(), MapError> {
        let [owners, condition, action]: [Expr; 3] = tree.try_into().map_err(|_| {
            MapError(format!(
                "a trigger needs owners, a condition and an action: {words_line}"
            ))
        })?;
        let owners: Vec<String> = match owners {
            Expr::Word(w) => vec![w],
            Expr::List(l) => l
                .into_iter()
                .map(|e| match e {
                    Expr::Word(w) => w,
                    Expr::List(_) => String::new(),
                })
                .collect(),
        };
        let size = expr_size(&condition).saturating_add(expr_size(&action));
        let context = format!("trigger {words_line}");
        let trigger =
            Trigger::read(self, &condition, &action).map_err(|e| map_error(&context, &e))?;
        let computers = self.map.computers_starts.len();
        let players = self.map.players_starts.len();
        for o in owners {
            // The starts of the computers and of the players it goes to.
            let (to_computers, to_players): (Range<usize>, Range<usize>) = match o.as_str() {
                "computers" => (0..computers, 0..0),
                "players" => (0..0, 0..players),
                "all" => (0..computers, 0..players),
                _ => {
                    // The last character, which may take more than one byte.
                    let last = o.char_indices().next_back().map_or(0, |(i, _)| i);
                    let (kind, digit) = o.split_at_checked(last).unwrap_or_default();
                    let one = |len: usize| -> Option<Range<usize>> {
                        let n = py_int(digit).ok()?.checked_sub(1)?;
                        let i = if n < 0 {
                            n.checked_add(i64::try_from(len).ok()?)?
                        } else {
                            n
                        };
                        let i = usize::try_from(i).ok().filter(|&i| i < len)?;
                        Some(i..i.saturating_add(1))
                    };
                    let target = match kind {
                        "computer" => one(computers).map(|r| (r, 0..0)),
                        "player" => one(players).map(|r| (0..0, r)),
                        _ => None,
                    };
                    let Some(target) = target else {
                        self.warn(formatted(&context, &format!("{o} is unknown")));
                        continue;
                    };
                    target
                }
            };
            let copies = to_computers.len().saturating_add(to_players.len());
            *copied = copied.saturating_add(size.saturating_mul(copies));
            if *copied > MAX_COPIED_TRIGGER_SIZE {
                return Err(map_error(
                    &context,
                    &format!(
                        "the triggers come to more than {MAX_COPIED_TRIGGER_SIZE} words and lists once copied to their starts"
                    ),
                ));
            }
            for s in self
                .map_mut()
                .computers_starts
                .get_mut(to_computers)
                .unwrap_or_default()
            {
                s.triggers.push(trigger.clone());
            }
            for s in self
                .map_mut()
                .players_starts
                .get_mut(to_players)
                .unwrap_or_default()
            {
                s.triggers.push(trigger.clone());
            }
        }
        Ok(())
    }

    /// Parses a map definition (`_parse_map`). The triggers are returned as
    /// trees with their lines, for [`World::add_triggers`] to read once the
    /// squares they name are built.
    pub(crate) fn parse_map(&mut self, map_definition: &str) -> Result<TriggerTrees, MapError> {
        let nb_res = self.rules.nb_of_resource_types();
        let mut triggers: Vec<Vec<String>> = Vec::new();
        let mut starting_resources = vec![0; nb_res];
        let p = patterns();
        let s = preprocess_within_limits(map_definition).map_err(MapError)?;
        let s = s.replace('(', " ( ").replace(')', " ) ");
        let s = p.strip_lines.replace_all(&s, "\n").into_owned();
        let s = p
            .random_choice
            .replace_all(&s, |c: &regex::Captures| {
                let body = c.get(1).map_or("", |m| m.as_str());
                let choices = choices(body);
                let i = self.random.choice_index(choices.len()).unwrap_or(0);
                choices.get(i).copied().unwrap_or_default().to_owned()
            })
            .into_owned();
        let s = p.resources.replace_all(&s, "${1} ${2} ${3}").into_owned();
        let s = p.paths.replace_all(&s, "${1} path").into_owned();
        let s = p.bridges.replace_all(&s, "${1} bridge").into_owned();
        let classnames: BTreeSet<String> = self
            .rules
            .classnames()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let ai_names: BTreeSet<String> = self
            .ai_scripts
            .names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        for line in s.split('\n') {
            let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            let Some((w, args)) = words.split_first() else {
                continue;
            };
            if w.starts_with(';') {
                continue;
            }
            let w = w.as_str();
            // The words after the first two.
            let rest = args.get(1..).unwrap_or_default();
            if !matches!(
                w,
                "south_north"
                    | "west_east"
                    | "terrain"
                    | "speed"
                    | "cover"
                    | "title"
                    | "objective"
                    | "intro"
            ) {
                // Inside an action that says something, each word names a
                // phrase or a sound, or is a count: `cut_scene`, and
                // `add_objective` after the objective's number. The words
                // of the action left before those.
                let mut says: Option<usize> = None;
                for word in args {
                    match (word.as_str(), says) {
                        ("add_objective", _) => says = Some(2),
                        ("cut_scene", _) => says = Some(1),
                        (")", _) => says = None,
                        (_, Some(0)) if MsgPart::named(word).is_none() => {
                            let error = format!("{word} is not a name or a count");
                            return Err(map_error(line, &error));
                        }
                        (_, Some(0)) => continue,
                        _ => {}
                    }
                    says = says.map(|n| n.saturating_sub(1));
                    for part in word.split(',') {
                        let part = part.strip_prefix('-').unwrap_or(part);
                        let known = p.valid_word.is_match(part)
                            || is_trigger_name(part)
                            || classnames.contains(part)
                            || ai_names.contains(part)
                            || matches!(part, "(" | ")" | "all" | "players" | "computers")
                            || crate::orders::Keyword::parse(part).is_some();
                        if !known {
                            return Err(map_error(line, &format!("unknown: {part}")));
                        }
                    }
                }
            }
            if let Some(read) = self.map_mut().header.take(w, args) {
                read.map_err(|e| map_error(line, &e))?;
                continue;
            }
            let named = |words| named(words).map_err(|e| map_error(line, &e));
            match w {
                "objective" => self.map_mut().objective = named(args)?,
                "intro" => self.map_mut().intro = named(args)?,
                "square_width"
                | "nb_rows"
                | "nb_columns"
                | "nb_lines"
                | "scenario"
                | "nb_meadows_by_square"
                | "global_food_limit"
                | "timer_coefficient" => {
                    let v = whole_number(w, args).map_err(|e| map_error(line, &e))?;
                    let m = self.map_mut();
                    match w {
                        "square_width" => m.square_width = v,
                        "nb_rows" => {
                            m.nb_rows = v;
                            m.nb_columns = v;
                        }
                        "nb_columns" => m.nb_columns = v,
                        "nb_lines" => m.nb_lines = v,
                        "scenario" => m.scenario = v,
                        "nb_meadows_by_square" => m.nb_meadows_by_square = v,
                        "global_food_limit" => m.global_food_limit = v,
                        _ => m.timer_coefficient = v,
                    }
                    if w == "nb_rows" {
                        self.warn("nb_rows is deprecated, use nb_columns instead");
                    }
                }
                "south_north" | "west_east" => {
                    let t = args
                        .first()
                        .cloned()
                        .ok_or_else(|| map_error(line, "no passage type"))?;
                    let mut squares = rest.to_vec();
                    self.check_squares(line, &mut squares);
                    if w == "south_north" {
                        self.map_mut().south_north.push((t, squares));
                    } else {
                        self.map_mut().west_east.push((t, squares));
                    }
                }
                "starting_squares" | "additional_meadows" | "remove_meadows" | "high_grounds" => {
                    let mut squares = args.to_vec();
                    self.check_squares(line, &mut squares);
                    let m = self.map_mut();
                    let list = match w {
                        "starting_squares" => &mut m.starting_squares,
                        "additional_meadows" => &mut m.additional_meadows,
                        "remove_meadows" => &mut m.remove_meadows,
                        _ => &mut m.high_grounds,
                    };
                    list.extend(squares);
                }
                "starting_resources" => {
                    self.map_mut().starting_resources = Some(args.join(" "));
                    starting_resources = Vec::new();
                    for c in args {
                        let v = to_int(c).map_err(|_| {
                            map_error(line, &format!("expected an integer but found {c}"))
                        })?;
                        starting_resources.push(number(line, v)?);
                    }
                }
                _ if self
                    .rules
                    .unit_type(w)
                    .is_some_and(|t| t.base == BaseClass::Deposit) =>
                {
                    let qty = args.first().cloned().unwrap_or_default();
                    for sq in rest {
                        self.map_mut()
                            .map_objects
                            .push((sq.clone(), w.to_owned(), qty.clone()));
                    }
                }
                "starting_units" => self.map_mut().starting_units.extend(args.iter().cloned()),
                "player" | "computer_only" | "computer" => {
                    self.check_starts(1)?;
                    self.map_mut().specific_starts.push(words.join(" "));
                    let (resources, units) = convert_and_split_first_numbers(args);
                    for &r in &resources {
                        number(line, r)?;
                    }
                    if resources.len() != nb_res {
                        self.warn(format!(
                            "the map have {} resources while the rules have {} resources",
                            resources.len(),
                            nb_res
                        ));
                    }
                    let start = self.add_start_to(resources, &units, None)?;
                    if w == "player" {
                        self.map_mut().players_starts.push(start);
                    } else {
                        self.map_mut().computers_starts.push(start);
                    }
                }
                "trigger" => {
                    if triggers.len() >= MAX_TRIGGERS {
                        return Err(map_error(
                            &words.join(" "),
                            &format!("more than {MAX_TRIGGERS} triggers"),
                        ));
                    }
                    triggers.push(args.to_vec());
                }
                "terrain" => {
                    let t = args
                        .first()
                        .cloned()
                        .ok_or_else(|| map_error(line, "no terrain type"))?;
                    let mut squares = rest.to_vec();
                    self.check_squares(line, &mut squares);
                    for sq in squares {
                        self.map_mut().terrain.insert(sq, t.clone());
                    }
                }
                "speed" | "cover" => {
                    let mut t = Vec::new();
                    for x in words.iter().skip(1).take(2) {
                        let f = py_float(x)
                            .map_err(|_| map_error(line, &format!("{x} is not a number")))?;
                        let v = crate::nofloat::float_to_int(f * 100.0)
                            .map_err(|_| map_error(line, "invalid value"))?;
                        t.push(number(line, v)?);
                    }
                    let [a, b] = t[..] else {
                        return Err(map_error(line, "two values are expected"));
                    };
                    let mut squares = words.iter().skip(3).cloned().collect();
                    self.check_squares(line, &mut squares);
                    let target = if w == "speed" {
                        &mut self.map_mut().terrain_speed
                    } else {
                        &mut self.map_mut().terrain_cover
                    };
                    for sq in squares {
                        target.insert(sq, (a, b));
                    }
                }
                "water" | "ground" | "no_air" => {
                    let mut squares = args.to_vec();
                    self.check_squares(line, &mut squares);
                    let m = self.map_mut();
                    let set = match w {
                        "water" => &mut m.water_squares,
                        "ground" => &mut m.ground_squares,
                        _ => &mut m.no_air_squares,
                    };
                    set.extend(squares);
                }
                _ => self.warn(formatted(line, &format!("unknown command: {w}"))),
            }
        }
        self.check_starts(self.map.starting_squares.len())?;
        let copied_units = self
            .map
            .starting_units
            .len()
            .saturating_mul(self.map.starting_squares.len());
        if i64::try_from(copied_units).unwrap_or(i64::MAX) > MAX_START_UNITS {
            return Err(MapError(format!(
                "{} starting units on {} starting squares, more than {MAX_START_UNITS}",
                self.map.starting_units.len(),
                self.map.starting_squares.len()
            )));
        }
        for sq in self.map.starting_squares.clone() {
            let units = self.map.starting_units.clone();
            let start = self.add_start_to(starting_resources.clone(), &units, Some(sq))?;
            self.map_mut().players_starts.push(start);
        }
        let passages = self
            .map
            .west_east
            .iter()
            .chain(&self.map.south_north)
            .map(|(_, squares)| squares.len())
            .fold(0, usize::saturating_add);
        if passages > MAX_PASSAGES {
            return Err(MapError(format!(
                "{passages} passages, more than {MAX_PASSAGES}"
            )));
        }
        if self.map.header.nb_players_min > self.map.header.nb_players_max {
            return Err(MapError("nb_players_min > nb_players_max".into()));
        }
        let start_units = self
            .map
            .players_starts
            .iter()
            .chain(&self.map.computers_starts)
            .flat_map(|s| &s.items)
            .map(|i| match i {
                StartItem::Units { count, .. } => *count,
                StartItem::Forbidden(_) => 0,
            })
            .fold(0, i64::saturating_add);
        if start_units > MAX_START_UNITS {
            return Err(MapError(format!(
                "the starts give {start_units} units, more than {MAX_START_UNITS}"
            )));
        }
        if (self.map.players_starts.len() as i64) < self.map.header.nb_players_max {
            return Err(MapError(
                "not enough starting places for nb_players_max".into(),
            ));
        }
        let trees: Vec<(Vec<Expr>, String)> =
            if triggers.is_empty() && !self.default_triggers.is_empty() {
                self.default_triggers
                    .iter()
                    .map(|t| {
                        let words = |l: &[String]| {
                            Expr::List(l.iter().map(|w| Expr::Word(w.clone())).collect())
                        };
                        (
                            vec![
                                Expr::Word(t.owners.clone()),
                                words(&t.condition),
                                words(&t.action),
                            ],
                            format!(
                                "{} ( {} ) ( {} )",
                                t.owners,
                                t.condition.join(" "),
                                t.action.join(" ")
                            ),
                        )
                    })
                    .collect()
            } else {
                let mut out = Vec::new();
                for t in &triggers {
                    let tree = list_to_tree(t)
                        .map_err(|e| MapError(format!("{e} in trigger {}", t.join(" "))))?;
                    out.push((tree, t.join(" ")));
                }
                out
            };
        Ok(trees)
    }

    /// Reads the triggers of the map, and copies each to the starts of its
    /// owners.
    fn add_triggers(&mut self, trees: TriggerTrees) -> Result<(), MapError> {
        let mut copied = 0;
        for (tree, line) in trees {
            self.add_trigger(tree, &line, &mut copied)?;
        }
        Ok(())
    }

    /// Refuses `more` starts if the map would have more than
    /// [`MAX_STARTS`].
    fn check_starts(&self, more: usize) -> Result<(), MapError> {
        let starts = self
            .map
            .players_starts
            .len()
            .saturating_add(self.map.computers_starts.len())
            .saturating_add(more);
        if starts > MAX_STARTS {
            return Err(MapError(format!(
                "{starts} starting places, more than {MAX_STARTS}"
            )));
        }
        Ok(())
    }

    /// Parses and builds a map from its definition text
    /// (`load_and_build_map`). The rules and computer scripts must already
    /// include the map's own, if it has any.
    pub fn load_and_build_map(&mut self, map_definition: &str) -> Result<(), MapError> {
        check_size(map_definition.len()).map_err(MapError)?;
        let text = map_definition.replace("\r\n", "\n").replace('\r', "\n");
        let triggers = self.parse_map(&text)?;
        let sw = self.map.square_width;
        if !(1..=MAX_SQUARE_WIDTH).contains(&sw) {
            return Err(MapError(format!(
                "a square width of {sw}, not from 1 to {MAX_SQUARE_WIDTH}"
            )));
        }
        self.map_mut().square_width = sw.saturating_mul(PRECISION);
        self.build_map()?;
        self.add_triggers(triggers)
    }

    fn build_map(&mut self) -> Result<(), MapError> {
        self.create_squares_and_grid()?;
        self.create_resources()?;
        self.arrange_all_resources_symmetrically();
        self.create_passages()?;
        if let Some(s) = self
            .squares
            .iter()
            .find(|s| s.exits.len() > MAX_EXITS_BY_SQUARE)
        {
            return Err(MapError(format!(
                "{} has {} exits, more than {MAX_EXITS_BY_SQUARE}",
                s.name,
                s.exits.len()
            )));
        }
        self.create_graphs();
        Ok(())
    }

    fn create_squares_and_grid(&mut self) -> Result<(), MapError> {
        let sw = self.map.square_width;
        if self.map.nb_columns > 26 {
            return Err(MapError("more than 26 columns".into()));
        }
        if self.map.nb_lines > MAX_LINES {
            return Err(MapError(format!(
                "{} lines, more than {MAX_LINES}",
                self.map.nb_lines
            )));
        }
        for col in 0..self.map.nb_columns {
            for row in 0..self.map.nb_lines {
                let id = self.get_next_id();
                let mut sq = Square::new(id, col, row, sw);
                let name = sq.name.clone();
                sq.high_ground = self.map.high_grounds.contains(&name);
                if let Some(t) = self.map.terrain.get(&name) {
                    sq.type_name = t.clone();
                }
                if let Some(&t) = self.map.terrain_speed.get(&name) {
                    sq.terrain_speed = t;
                }
                if let Some(&t) = self.map.terrain_cover.get(&name) {
                    sq.terrain_cover = t;
                }
                if self.map.water_squares.contains(&name) {
                    sq.is_water = true;
                    sq.is_ground = self.map.ground_squares.contains(&name);
                }
                if self.map.no_air_squares.contains(&name) {
                    sq.is_air = false;
                }
                let sid = SquareId(self.squares.len() as u32);
                self.grid_names.insert(name, sid);
                self.grid_xy.insert((col, row), sid);
                self.square_by_obj.insert(id, sid);
                self.squares.push(sq);
            }
        }
        let neighbors: Vec<(Vec<SquareId>, Vec<SquareId>)> = self
            .squares
            .iter()
            .map(|s| {
                let at = |&(dc, dr): &(i64, i64)| {
                    self.square_at(s.col.saturating_add(dc), s.row.saturating_add(dr))
                };
                let strict = [(0, 1), (0, -1), (1, 0), (-1, 0)]
                    .iter()
                    .filter_map(at)
                    .collect();
                let all = [
                    (0, 1),
                    (0, -1),
                    (1, 0),
                    (-1, 0),
                    (1, 1),
                    (1, -1),
                    (-1, 1),
                    (-1, -1),
                ]
                .iter()
                .filter_map(at)
                .collect();
                (strict, all)
            })
            .collect();
        for (s, (strict, all)) in self.squares.iter_mut().zip(neighbors) {
            s.strict_neighbors = strict;
            s.neighbors = all;
        }
        let res = World::collision_radius().saturating_mul(2) / 3;
        self.collision_ground = crate::collision::CollisionMatrix::new(res);
        self.collision_air = crate::collision::CollisionMatrix::new(res);
        Ok(())
    }

    fn meadow_squares(&self) -> Vec<String> {
        let mut m = Vec::new();
        for name in self.grid_names.keys() {
            for _ in 0..self.map.nb_meadows_by_square {
                m.push(name.clone());
            }
        }
        m.extend(self.map.additional_meadows.iter().cloned());
        // Each name of `remove_meadows` removes the first meadow left on its
        // square, in one pass.
        let mut removals: BTreeMap<&str, usize> = BTreeMap::new();
        for sq in &self.map.remove_meadows {
            let n = removals.entry(sq.as_str()).or_default();
            *n = n.saturating_add(1);
        }
        m.retain(|x| match removals.get_mut(x.as_str()) {
            Some(n) if *n > 0 => {
                *n = n.saturating_sub(1);
                false
            }
            _ => true,
        });
        m
    }

    fn create_resources(&mut self) -> Result<(), MapError> {
        if self.map.nb_meadows_by_square > MAX_MEADOWS_BY_SQUARE {
            return Err(MapError(format!(
                "{} meadows by square, more than {MAX_MEADOWS_BY_SQUARE}",
                self.map.nb_meadows_by_square
            )));
        }
        for (z, cls, n) in self.map.map_objects.clone() {
            let Some(s) = self.square_by_name(&z) else {
                self.warn(format!("{z} is not a valid coordinate"));
                continue;
            };
            let tid = self
                .rules
                .type_id(&cls)
                .ok_or_else(|| MapError(format!("unknown deposit type {cls}")))?;
            let q = to_int(&n);
            if let Ok(q) = q {
                number(&format!("{cls} {n}"), q)?;
            }
            // A quantity that is not a number is an error only where the
            // deposit is created.
            if self.can_receive(s, AirGround::Ground, None) {
                let q = q.map_err(|_| MapError(format!("{cls} {n}: not a quantity")))?;
                let d = self
                    .create_deposit(tid, s, q)
                    .map_err(|_| MapError(format!("no room for {cls} on {z}")))?;
                let m = self.create_meadow(s, None);
                // `d` is the deposit created above: the meadow is created
                // after it, to have the next id.
                if let Some(deposit) = self.em(d).deposit_mut() {
                    deposit.building_land = Some(m);
                }
                self.delete(m);
            }
        }
        for z in self.meadow_squares() {
            let s = self
                .square_by_name(&z)
                .ok_or_else(|| MapError(format!("no square {z}")))?;
            self.create_meadow(s, None);
        }
        Ok(())
    }

    fn arrange_all_resources_symmetrically(&mut self) {
        let xc = floordiv(self.map.nb_columns.saturating_mul(10), 2);
        let yc = floordiv(self.map.nb_lines.saturating_mul(10), 2);
        for i in 0..self.squares.len() {
            self.arrange_resources_symmetrically(SquareId(i as u32), xc, yc);
        }
    }

    fn create_passages(&mut self) -> Result<(), MapError> {
        const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyz";
        for (t, squares) in self.map.west_east.clone() {
            for i in squares {
                let mut portal = false;
                let first = i.chars().next().unwrap_or(' ');
                let mut col = ALPHABET.find(first).map_or(0, |c| c.saturating_add(1));
                if i64::try_from(col) == Ok(self.map.nb_columns) {
                    col = 0;
                    portal = true;
                }
                let letter = ALPHABET
                    .chars()
                    .nth(col)
                    .ok_or_else(|| MapError(format!("no column after {i}")))?;
                let j = format!("{letter}{}", i.get(1..).unwrap_or_default());
                let si = self
                    .square_by_name(&i)
                    .ok_or_else(|| MapError(format!("no square {i}")))?;
                match self.square_by_name(&j) {
                    None => self.warn(format!(
                        "couldn't create a west-east passage from {i} to {j}"
                    )),
                    Some(sj) => {
                        let (a, b) = (self.square(si).east_side(), self.square(sj).west_side());
                        self.passage((si, a.0, a.1, a.2), (sj, b.0, b.1, b.2), portal, &t);
                    }
                }
            }
        }
        for (t, squares) in self.map.south_north.clone() {
            for i in squares {
                let mut portal = false;
                let mut line = py_int(i.get(1..).unwrap_or_default())
                    .ok()
                    .and_then(|l| l.checked_add(1))
                    .ok_or_else(|| MapError(format!("invalid square {i}")))?;
                if line == self.map.nb_lines.saturating_add(1) {
                    line = 1;
                    portal = true;
                }
                let j = format!("{}{line}", i.get(..1).unwrap_or_default());
                let si = self
                    .square_by_name(&i)
                    .ok_or_else(|| MapError(format!("no square {i}")))?;
                match self.square_by_name(&j) {
                    None => self.warn(format!(
                        "couldn't create a south-north passage from {i} to {j}"
                    )),
                    Some(sj) => {
                        let (a, b) = (self.square(si).north_side(), self.square(sj).south_side());
                        self.passage((si, a.0, a.1, a.2), (sj, b.0, b.1, b.2), portal, &t);
                    }
                }
            }
        }
        Ok(())
    }

    // players

    /// Creates the player of a controller (`create_player`).
    fn create_player(&mut self, controller: &Controller) -> Result<PlayerId, MapError> {
        let pid = self.new_player(controller)?;
        self.players.push(pid);
        Ok(pid)
    }

    /// Creates a player without adding it to the players in the game, as
    /// the original's player classes do when called directly.
    pub(crate) fn new_player(&mut self, controller: &Controller) -> Result<PlayerId, MapError> {
        let kind = match &controller.kind {
            ControllerKind::Human { .. } => PlayerKind::Human,
            ControllerKind::Computer { ai_type, .. } if ai_type == crate::ai::RANDOM_AI_TYPE => {
                PlayerKind::Computer2
            }
            ControllerKind::Computer { ai_type, skill } => PlayerKind::Computer {
                ai_type: ai_type.clone(),
                skill: *skill,
            },
            // A computer the map makes, whose script a trigger may set.
            ControllerKind::Neutral => PlayerKind::Computer {
                ai_type: "timers".into(),
                skill: self.computer_skill,
            },
        };
        let faction = if controller.faction == "random_faction" {
            let factions = self.rules.factions().len();
            let f = self
                .random
                .choice_index(factions)
                .and_then(|i| self.rules.faction_at(i))
                .ok_or_else(|| MapError("the rules have no faction to choose".into()))?;
            Some(f)
        } else {
            self.rules.faction_id(&controller.faction)
        };
        let number = if controller.is_neutral() {
            None
        } else {
            Some(self.get_next_player_number())
        };
        let obj_id = self.get_next_id();
        let mut player = Player::new(obj_id, kind.clone(), controller.clone(), faction);
        player.number = number;
        let pid = self.add_player(player);
        self.plm(pid).allied = vec![pid];
        self.plm(pid).allied_control = vec![pid];
        if matches!(kind, PlayerKind::Computer { .. }) {
            self.new_computer(pid);
        }
        Ok(pid)
    }

    /// `faction_ai_type`: the faction's own version of an AI type.
    pub(crate) fn faction_ai_type(&self, p: PlayerId, ai_type: &str) -> String {
        self.rules.equivalent_name(self.pl(p).faction, ai_type)
    }

    fn init_alliance(&mut self, p: PlayerId) {
        let alliance = self.pl(p).controller.alliance.clone();
        let Some(a) = alliance.filter(|a| a != "None") else {
            return;
        };
        for op in self.players.clone() {
            if op != p && self.pl(op).controller.alliance.as_deref() == Some(a.as_str()) {
                self.plm(p).allied.push(op);
            }
        }
    }

    /// `populate_map`: creates the players of the controllers (with
    /// `random_starts`, at random starting places), their alliances, a
    /// neutral player for each `computer_only` start, and their units. With
    /// `equivalents`, the factions replace start units with their own.
    pub fn populate_map(
        &mut self,
        controllers: &[Controller],
        random_starts: bool,
        equivalents: bool,
    ) -> Result<Vec<PlayerId>, MapError> {
        let starts: Vec<Start> = if random_starts {
            self.random
                .sample(&self.map.players_starts.clone(), controllers.len())
                .ok_or_else(|| MapError("Sample larger than population or is negative".into()))?
        } else {
            self.map
                .players_starts
                .iter()
                .take(controllers.len())
                .cloned()
                .collect()
        };
        let mut created = Vec::new();
        for c in controllers {
            created.push(self.create_player(c)?);
        }
        for p in self.players.clone() {
            self.init_alliance(p);
        }
        for _ in 0..self.map.computers_starts.len() {
            self.create_player(&Controller::neutral())?;
        }
        let all_starts: Vec<Start> = starts
            .into_iter()
            .chain(self.map.computers_starts.clone())
            .collect();
        for (p, start) in self.players.clone().into_iter().zip(all_starts) {
            self.init_position(p, &start, equivalents)?;
        }
        Ok(created)
    }

    fn init_position(
        &mut self,
        p: PlayerId,
        start: &Start,
        equivalents: bool,
    ) -> Result<(), MapError> {
        let faction = self.pl(p).faction;
        let resources = self.rules.normalized_cost_or_resources(&start.resources);
        let mut units: Vec<(SquareId, i64, String)> = Vec::new();
        let mut upgrades = Upgrades::default();
        let mut forbidden = BTreeSet::new();
        for item in &start.items {
            match item {
                // A name of no type forbids nothing: no unit can be told to
                // make what the rules do not have.
                StartItem::Forbidden(t) => {
                    forbidden.extend(self.rules.type_id(t.strip_prefix('-').unwrap_or(t)))
                }
                StartItem::Units {
                    square,
                    type_name,
                    count,
                } => {
                    let mut t = type_name.clone();
                    if equivalents && let Some(id) = self.rules.type_id(&t) {
                        t.clone_from(&self.rules.ty(self.rules.equivalent(faction, id)).name);
                    }
                    match self.rules.type_id(&t) {
                        Some(id) if self.rules.ty(id).is_upgrade() => upgrades.add(id),
                        None => self.warn("couldn't create an initial unit"),
                        Some(_) => {
                            let s = square
                                .as_deref()
                                .and_then(|n| self.square_by_name(n))
                                .ok_or_else(|| {
                                    MapError(format!(
                                        "no square {}",
                                        square.as_deref().unwrap_or("")
                                    ))
                                })?;
                            units.push((s, *count, t));
                        }
                    }
                }
            }
        }
        {
            let pl = self.plm(p);
            pl.upgrades = upgrades;
            pl.forbidden_techs = forbidden;
            pl.resources = resources.clone();
            for (i, &q) in resources.iter().enumerate() {
                pl.stats.add(
                    crate::player::StatEvent::Gathered,
                    crate::player::StatTarget::Resource(i),
                    q,
                );
            }
        }
        for (s, n, t) in units {
            for _ in 0..n {
                self.add_start_unit(p, &t, s);
            }
        }
        self.plm(p).triggers = start.triggers.clone();
        Ok(())
    }

    // save

    /// The map as a definition text (`save_map`), for the map editor.
    pub fn save_map(&self) -> String {
        use std::fmt::Write;
        let sorted = |mut names: Vec<String>| -> Vec<String> {
            names.sort_by_key(|n| {
                let (letter, number) = n.split_at_checked(1).unwrap_or_default();
                (letter.to_owned(), py_int(number).unwrap_or(0))
            });
            names
        };
        let join = |m: &Msg| {
            m.iter()
                .map(MsgPart::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut f = String::new();
        let m = &self.map;
        let _ = writeln!(f, "title {}", join(&m.header.title));
        let _ = writeln!(f, "objective {}", join(&m.objective));
        f.push('\n');
        let _ = writeln!(f, "square_width {}", floordiv(m.square_width, PRECISION));
        let _ = writeln!(f, "nb_columns {}", m.nb_columns);
        let _ = writeln!(f, "nb_lines {}", m.nb_lines);
        f.push('\n');
        let _ = writeln!(f, "nb_players_min {}", m.header.nb_players_min);
        let _ = writeln!(f, "nb_players_max {}", m.header.nb_players_max);
        let _ = writeln!(
            f,
            "starting_squares {}",
            sorted(m.starting_squares.clone()).join(" ")
        );
        let _ = writeln!(f, "starting_units {}", m.starting_units.join(" "));
        // The original's attribute is an empty list until the map sets it.
        let _ = writeln!(
            f,
            "starting_resources {}",
            m.starting_resources.as_deref().unwrap_or("[]")
        );
        let _ = writeln!(f, "global_food_limit {}", m.global_food_limit);
        for line in &m.specific_starts {
            let _ = writeln!(f, "{line}");
        }
        f.push('\n');
        let mut res: BTreeSet<(String, i64)> = BTreeSet::new();
        for s in &self.squares {
            for &o in &s.objects {
                let e = self.e(o);
                if e.type_id()
                    .and_then(|t| self.rules.ty(t).resource_type)
                    .is_some()
                {
                    res.insert((e.type_name.to_string(), floordiv(e.stats.qty, PRECISION)));
                }
            }
        }
        let mut res: Vec<(String, i64)> = res.into_iter().collect();
        res.sort_by(|a, b| (a.0.as_str(), b.1).cmp(&(b.0.as_str(), a.1)));
        for (t, q) in res {
            let mut names = Vec::new();
            for s in &self.squares {
                for &o in &s.objects {
                    let e = self.e(o);
                    if *e.type_name == *t && floordiv(e.stats.qty, PRECISION) == q {
                        names.push(s.name.clone());
                    }
                }
            }
            let _ = writeln!(f, "{t} {q} {}", sorted(names).join(" "));
        }
        let _ = writeln!(f, "\nnb_meadows_by_square 0");
        let counts: BTreeSet<usize> = (0..self.squares.len())
            .map(|i| self.nb_meadows(SquareId(i as u32)))
            .filter(|&n| n > 0)
            .collect();
        for n in counts {
            let names = sorted(
                self.squares
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| self.nb_meadows(SquareId(i as u32)) == n)
                    .map(|(_, s)| s.name.clone())
                    .collect(),
            );
            if n == 1 {
                let _ = writeln!(f, "; 1 meadow");
            } else {
                let _ = writeln!(f, "; {n} meadows");
            }
            for _ in 0..n {
                let _ = writeln!(f, "additional_meadows {}", names.join(" "));
            }
        }
        f.push('\n');
        let types: BTreeSet<&str> = self
            .squares
            .iter()
            .map(|s| s.type_name.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        for t in types {
            let names = sorted(
                self.squares
                    .iter()
                    .filter(|s| s.type_name == t)
                    .map(|s| s.name.clone())
                    .collect(),
            );
            let _ = writeln!(f, "terrain {t} {}", names.join(" "));
        }
        let names_where = |pred: &dyn Fn(&Square) -> bool| {
            sorted(
                self.squares
                    .iter()
                    .filter(|s| pred(s))
                    .map(|s| s.name.clone())
                    .collect(),
            )
            .join(" ")
        };
        let _ = writeln!(f, "high_grounds {}", names_where(&|s| s.high_ground));
        let _ = writeln!(f, "water {}", names_where(&|s| s.is_water));
        let _ = writeln!(f, "ground {}", names_where(&|s| s.is_ground && s.is_water));
        let _ = writeln!(f, "no_air {}", names_where(&|s| !s.is_air));
        let pyf = |x: i64| {
            let v = x as f64 / 100.0;
            if v.fract() == 0.0 {
                format!("{v:.1}")
            } else {
                format!("{v}")
            }
        };
        let covers: BTreeSet<(i64, i64)> = self
            .squares
            .iter()
            .map(|s| s.terrain_cover)
            .filter(|&c| c != (0, 0))
            .collect();
        for c in covers {
            let names = names_where(&|s| s.terrain_cover == c);
            let _ = writeln!(f, "cover {} {} {names}", pyf(c.0), pyf(c.1));
        }
        let speeds: BTreeSet<(i64, i64)> = self
            .squares
            .iter()
            .map(|s| s.terrain_speed)
            .filter(|&c| c != (100, 100))
            .collect();
        for c in speeds {
            let names = names_where(&|s| s.terrain_speed == c);
            let _ = writeln!(f, "speed {} {} {names}", pyf(c.0), pyf(c.1));
        }
        f.push('\n');
        let mut we: Vec<(String, Vec<String>)> = Vec::new();
        let mut sn: Vec<(String, Vec<String>)> = Vec::new();
        for s in &self.squares {
            for &e in &s.exits {
                let Some(os) = self.exit_other_side(e) else {
                    continue;
                };
                let Some(Place::Square(o)) = self.e(os).place else {
                    continue;
                };
                let o = self.square(o);
                let delta = (o.col.saturating_sub(s.col), o.row.saturating_sub(s.row));
                let list = match delta {
                    (1, 0) => &mut we,
                    (0, 1) => &mut sn,
                    _ => continue,
                };
                let tn = self.e(e).type_name.to_string();
                match list.iter_mut().find(|(k, _)| *k == tn) {
                    Some((_, v)) => v.push(s.name.clone()),
                    None => list.push((tn, vec![s.name.clone()])),
                }
            }
        }
        for (tn, v) in we {
            let _ = writeln!(f, "west_east {tn} {}", sorted(v).join(" "));
        }
        for (tn, v) in sn {
            let _ = writeln!(f, "south_north {tn} {}", sorted(v).join(" "));
        }
        f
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
    use crate::triggers::Action;
    use crate::{AiScripts, Rules};

    /// The parts of what a map says, each with the first word of the line
    /// it is on: `title`, `objective`, `intro` or `trigger`.
    type Said = Vec<(String, MsgPart)>;

    /// The order the loader keeps the parts of a map in.
    const KINDS: [&str; 4] = ["title", "objective", "intro", "trigger"];

    /// What the importer takes for said in a map: the words it rewrites
    /// from a number to a name, each with its line. The loader keeps the
    /// title, the objective and the intro apart from the triggers, so the
    /// words are put in that order; within each, they keep the order of
    /// the file.
    fn said_by_the_importer(text: &str) -> Vec<(usize, String, MsgPart)> {
        let lines: Vec<&str> = text.split('\n').collect();
        let mut said: Vec<_> = soundrts_import::words_a_map_says(text)
            .into_iter()
            .map(|(line, word)| {
                // A said line inside `#random_choice`, or one continued
                // with a backslash, gets the wrong kind here: the test
                // then fails falsely, and never passes falsely.
                let first = lines[line - 1].split_whitespace().next().unwrap_or("");
                let part = MsgPart::named(&word).unwrap_or(MsgPart::Literal(word));
                (line, first.to_owned(), part)
            })
            .collect();
        said.sort_by_key(|(_, kind, _)| KINDS.iter().position(|k| k == kind));
        said
    }

    /// Where the two lists first differ, in one sentence; `None` if they
    /// are the same.
    fn first_difference(importer: &[(usize, String, MsgPart)], loader: &Said) -> Option<String> {
        let at = (0..importer.len().max(loader.len())).find(|&i| {
            importer.get(i).map(|(_, kind, part)| (kind, part))
                != loader.get(i).map(|(kind, part)| (kind, part))
        })?;
        let importer_has = importer
            .get(at)
            .map_or("nothing more".to_owned(), |(line, kind, part)| {
                format!("{part:?} in a {kind} line on line {line}")
            });
        let loader_has = loader
            .get(at)
            .map_or("nothing more".to_owned(), |(kind, part)| {
                format!("{part:?} in a {kind} line")
            });
        Some(format!(
            "at said word {}, the importer has {importer_has}, and the loader has {loader_has}",
            at + 1
        ))
    }

    /// What the loader takes for said in a map: its title, objective and
    /// intro, then the words that the action of each trigger says, in the
    /// order of the file.
    fn said_by_the_loader(rules: &[String], ai: &[String], text: &str) -> Result<Said, String> {
        let world = || {
            World::new(
                Rules::load(rules).unwrap(),
                AiScripts::load(ai),
                Vec::new(),
                0,
            )
        };
        // Built as a game builds it, so that the actions can name squares.
        let mut w = world();
        w.load_and_build_map(text).map_err(|e| e.0)?;
        // The built world keeps each trigger once for each of its owners;
        // the trees keep each once, in the order of the file.
        let trees = world().parse_map(text).map_err(|e| e.0)?;
        let mut said: Said = Vec::new();
        for (kind, m) in [
            ("title", &w.map.header.title),
            ("objective", &w.map.objective),
            ("intro", &w.map.intro),
        ] {
            said.extend(m.iter().map(|p| (kind.to_owned(), p.clone())));
        }
        for (tree, line) in trees {
            let [_owners, _condition, action] = &tree[..] else {
                return Err(format!("not a trigger: {line}"));
            };
            match Action::read(&w, action)? {
                Action::CutScene(m) | Action::AddObjective { description: m, .. } => {
                    said.extend(m.into_iter().map(|p| ("trigger".to_owned(), p)));
                }
                _ => {}
            }
        }
        Ok(said)
    }

    /// The game's data, imported from the original.
    fn game_data() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/game-data")
    }

    fn read(path: &std::path::Path) -> String {
        let bytes = std::fs::read(path)
            .unwrap_or_else(|e| panic!("{}: {e}: run cargo fetch-upstream", path.display()));
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn sorted_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Each map of the game, with the rules and the computer players it is
    /// played with: those of the game, then those of its campaign or of its
    /// package. A cut scene of a campaign is no map: the client reads it.
    fn maps() -> Vec<(String, Vec<String>, Vec<String>, String)> {
        let root = game_data();
        let (rules, ai) = (
            read(&root.join("res/rules.txt")),
            read(&root.join("res/ai.txt")),
        );
        let mut maps = Vec::new();
        for name in sorted_names(&root.join("res/multi")) {
            let path = root.join("res/multi").join(&name);
            if name.ends_with(".txt") {
                maps.push((name, vec![rules.clone()], vec![ai.clone()], read(&path)));
            } else if name.ends_with(".zip") {
                let files = soundrts_import::read_zip(&std::fs::read(&path).unwrap()).unwrap();
                let text = |f: &str| {
                    files
                        .get(f)
                        .map(|b| String::from_utf8_lossy(b).into_owned())
                };
                let layer = |base: &String, f| [Some(base.clone()), text(f)].into_iter().flatten();
                maps.push((
                    name,
                    layer(&rules, "rules.txt").collect(),
                    layer(&ai, "ai.txt").collect(),
                    text("map.txt").unwrap(),
                ));
            }
        }
        for campaign in sorted_names(&root.join("single")) {
            let dir = root.join("single").join(&campaign);
            let layer = |base: &String, f: &str| {
                let own = dir.join(f);
                [Some(base.clone()), own.is_file().then(|| read(&own))]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
            };
            for n in 0.. {
                let path = dir.join(format!("{n}.txt"));
                if !path.is_file() {
                    break;
                }
                let text = read(&path);
                if !text.starts_with("cut_scene_chapter\n") {
                    let name = format!("{campaign}/{n}.txt");
                    maps.push((name, layer(&rules, "rules.txt"), layer(&ai, "ai.txt"), text));
                }
            }
        }
        maps
    }

    /// The importer rewrites a number to a name where it believes a map
    /// says a phrase or a sound, and the loader reads a name where it
    /// believes so. Where the importer misses a word, a phrase stays a
    /// number and is said as a count; where it takes a word too many, a
    /// count becomes a name. Either way the two lists below differ.
    #[test]
    fn the_importer_and_the_loader_agree_on_the_words_each_map_says() {
        let (mut files, mut words) = (0, 0);
        for (name, rules, ai, text) in maps() {
            let loader = said_by_the_loader(&rules, &ai, &text)
                .unwrap_or_else(|e| panic!("{name}: the loader refuses it: {e}"));
            if let Some(difference) = first_difference(&said_by_the_importer(&text), &loader) {
                panic!("{name}: {difference}");
            }
            files += 1;
            words += loader.len();
        }
        // 88 text maps and 1 package of the game, 12 missions of the
        // campaign and 1 of the orc campaign; the names and counts that
        // their titles, objectives, intros and triggers say.
        assert_eq!((files, words), (102, 563), "maps and words compared");
    }

    /// An objective's identifier is any word, a negative number too: it is
    /// neither said nor checked as a name, and only the words after it are
    /// said. No map of the game has such an identifier.
    #[test]
    fn an_objective_named_minus_one_says_only_the_words_after_it() {
        let root = game_data();
        let rules = [read(&root.join("res/rules.txt"))];
        let ai = [read(&root.join("res/ai.txt"))];
        let text = "square_width 12
nb_columns 1
nb_lines 1
nb_meadows_by_square 9
nb_players_min 1
nb_players_max 1
starting_squares a1
starting_units townhall farm peasant
starting_resources 10 10
trigger player1 (timer 0) (add_objective -1 chapter)
";
        let loader = said_by_the_loader(&rules, &ai, text).unwrap();
        let chapter = MsgPart::Name("chapter".to_owned());
        assert_eq!(loader, [("trigger".to_owned(), chapter.clone())]);
        assert_eq!(
            said_by_the_importer(text),
            [(10, "trigger".to_owned(), chapter)]
        );
    }
}
