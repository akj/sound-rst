//! `rules.txt` as written: classes, each with its properties, before the
//! words of a property mean anything.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::words::{decimal_or_inf, not_negative, one, whole};
use super::{
    Kind, MAX_ANCESTORS, MAX_DEFINITIONS, MAX_FILES, MAX_INHERITED_PROPERTIES, MAX_NAME_CHARS,
    MAX_NB_OF_RESOURCE_TYPES, MAX_PARENTS, MAX_PROPERTIES, kind_of,
};
use crate::defs::{Source, preprocess_within_limits, source_lines};
use crate::nofloat::PRECISION;

/// Why the rules are refused: what is wrong with each line that has a
/// mistake, the first one found of each. A property that many classes
/// inherit is one mistake.
#[derive(Debug, Default)]
pub(super) struct Mistakes {
    /// Under 0, a mistake of the text as a whole: it is over a limit.
    by_line: BTreeMap<usize, String>,
    /// The first line that could not be read. It can make a line above it
    /// name what now does not exist.
    unread: Option<usize>,
}

impl Mistakes {
    pub fn add(&mut self, line: usize, what: impl FnOnce() -> String) {
        self.by_line.entry(line).or_insert_with(what);
    }

    /// Adds a line that cannot be read: what it was to define is not known.
    fn add_unread(&mut self, line: usize, what: impl FnOnce() -> String) {
        self.unread = Some(self.unread.map_or(line, |first| first.min(line)));
        self.add(line, what);
    }

    /// Whether the line already has a mistake, so that a line that many
    /// classes inherit is read once.
    pub fn has(&self, line: usize) -> bool {
        self.by_line.contains_key(&line)
    }

    pub fn is_empty(&self) -> bool {
        self.by_line.is_empty()
    }

    /// Each mistake after its place in `source`, in the order of the text.
    pub fn sentences(&self, source: &Source) -> Vec<String> {
        let all = self.by_line.iter();
        all.map(|(&line, what)| sentence(source, line, what))
            .collect()
    }

    /// The mistake to say when only one is: the first line that could not
    /// be read, else the first of all.
    pub fn first(&self, source: &Source) -> String {
        let unread = self
            .unread
            .and_then(|line| self.by_line.get_key_value(&line));
        let first = unread.or_else(|| self.by_line.first_key_value());
        first.map_or_else(String::new, |(&line, what)| sentence(source, line, what))
    }
}

fn sentence(source: &Source, line: usize, what: &str) -> String {
    match line {
        0 => what.to_owned(),
        _ => format!("{}: {what}", source.place(line)),
    }
}

/// The properties of `parameters`.
pub(super) const PARAMETERS: [&str; 2] = ["nb_of_resource_types", "minimal_damage"];

/// What `parameters`, which is not a class, says.
#[derive(Clone, Debug)]
pub(super) struct Parameters {
    pub resource_types: usize,
    /// How many resource types there are at the end of each file, by the
    /// number of the file.
    pub at_the_end_of: BTreeMap<usize, usize>,
    pub minimal_damage: i64,
}

impl Default for Parameters {
    fn default() -> Parameters {
        Parameters {
            resource_types: 2,
            at_the_end_of: BTreeMap::new(),
            minimal_damage: 17 * PRECISION / 100,
        }
    }
}

impl Parameters {
    /// Sets what a line says. `used` is how many resource types the classes
    /// above it use.
    fn set(&mut self, property: &str, words: &[String], used: usize) -> Result<(), String> {
        match property {
            "nb_of_resource_types" => {
                let w = one(words)?;
                let n = usize::try_from(whole(w)?)
                    .ok()
                    .filter(|n| (1..=MAX_NB_OF_RESOURCE_TYPES).contains(n))
                    .ok_or_else(|| format!("{w} is not from 1 to {MAX_NB_OF_RESOURCE_TYPES}"))?;
                if n < used {
                    return Err(format!(
                        "{w} is less than the {used} that the rules above use"
                    ));
                }
                self.resource_types = n;
            }
            "minimal_damage" => {
                let w = one(words)?;
                self.minimal_damage = not_negative(w, decimal_or_inf(w)?)?;
            }
            _ => return Err("parameters have no such property".to_owned()),
        }
        Ok(())
    }
}

/// A property of a class: its name and the words after it.
#[derive(Clone, Debug)]
pub(super) struct Property {
    /// The class it is written in, which others can inherit it from.
    pub class: String,
    pub name: String,
    pub words: Vec<String>,
    /// The line it was last set on.
    pub line: usize,
    /// The number of the file that holds the line.
    pub file: usize,
    /// The line of the `def` it is under.
    pub opened: usize,
    /// How many resource types the rules had on that line. A later layer
    /// can add one, as the original's map `jl4` adds stone: a cost written
    /// before that is still complete.
    pub resource_types: usize,
}

/// A class of the rules.
#[derive(Debug, Default)]
pub(super) struct Definition {
    pub name: String,
    /// The line that last opened it.
    pub line: usize,
    /// The number of the file that holds the line.
    pub file: usize,
    /// Its own, then those it inherits, shared with the parent: hostile
    /// rules can give long ones to many children.
    pub properties: Vec<Rc<Property>>,
    /// Those of its own that a later definition gave again. A mistake in
    /// one is still a mistake, though it counts for nothing.
    pub replaced: Vec<Rc<Property>>,
    /// The parents, grandparents and so on, nearest first, once the class
    /// inherits.
    pub ancestors: Vec<String>,
    /// Its kind at the end of each file in which that changed, with the
    /// number of the file.
    pub kinds: Vec<(usize, Kind)>,
}

impl Definition {
    fn property(&self, name: &str) -> Option<&Property> {
        self.properties
            .iter()
            .map(Rc::as_ref)
            .find(|p| p.name == name)
    }

    pub fn words(&self, name: &str) -> &[String] {
        self.property(name).map_or(&[], |p| &p.words)
    }

    /// The first line that gave the property called `name` the words it has: a
    /// later one that only repeats them changes nothing. `None` if the class
    /// does not have it, or inherits it.
    pub fn since(&self, name: &str) -> Option<&Rc<Property>> {
        let own = |p: &&Rc<Property>| p.name == name && p.class == self.name;
        let now = self.properties.iter().find(own)?;
        let before = self.replaced.iter().rev().filter(own);
        let alike = before.take_while(|p| p.words == now.words);
        Some(alike.last().unwrap_or(now))
    }

    /// Its kind at the end of a file.
    pub fn kind_at(&self, file: usize) -> Kind {
        let until = self.kinds.iter().rev().find(|(f, _)| *f <= file);
        until.map_or(Kind::Nothing, |(_, kind)| *kind)
    }

    /// The first file from which its kind is `wrong` to the last file.
    pub fn since_kind(&self, wrong: impl Fn(Kind) -> bool) -> Option<usize> {
        let run = self.kinds.iter().rev().take_while(|(_, kind)| wrong(*kind));
        run.last().map(|(file, _)| *file)
    }

    /// Its `class` and `is_a` lines, those replaced too, of a file.
    pub fn lines_of(&self, file: usize) -> impl Iterator<Item = &Property> {
        let all = self.properties.iter().chain(&self.replaced).map(Rc::as_ref);
        all.filter(move |p| p.file == file && p.class == self.name)
            .filter(|p| p.name == "class" || p.name == "is_a")
    }

    /// Sets a property. The error is that the class has too many, or too many
    /// parents.
    fn set(&mut self, new: Property, mistakes: &mut Mistakes) -> Result<(), String> {
        // Before any search follows them.
        let parents = new.words.len();
        if new.name == "is_a" && parents > MAX_PARENTS {
            let name = &self.name;
            return Err(format!(
                "{name} has {parents} parents, more than {MAX_PARENTS}"
            ));
        }
        // Set since the line that opened the class: not by an earlier layer,
        // which a later one may change.
        if self.property(&new.name).is_some_and(|p| p.line > self.line) {
            new.mistake("it is given twice in the same definition", mistakes);
        }
        if let Some(old) = self.properties.iter_mut().find(|p| p.name == new.name) {
            self.replaced.push(std::mem::replace(old, Rc::new(new)));
        } else if self.properties.len() < MAX_PROPERTIES {
            self.properties.push(Rc::new(new));
        } else {
            return Err(format!(
                "{} has more than {MAX_PROPERTIES} properties",
                self.name
            ));
        }
        Ok(())
    }
}

impl Property {
    /// Adds that the game has no property of its name. Perhaps it is a `def`
    /// misspelt.
    pub fn unknown(&self, mistakes: &mut Mistakes) {
        mistakes.add_unread(self.line, || {
            format!(
                "error in {}.{}: the game has no such property",
                self.class, self.name
            )
        });
    }

    /// Adds that `what` is wrong with it.
    pub fn mistake(&self, what: &str, mistakes: &mut Mistakes) {
        mistakes.add(self.line, || {
            format!("error in {}.{}: {what}", self.class, self.name)
        });
    }
}

/// The definitions of the layers, in definition order.
#[derive(Debug, Default)]
pub(super) struct Definitions {
    pub parameters: Parameters,
    /// The lines of `parameters`.
    given: Definition,
    pub classes: Vec<Definition>,
}

/// What the lines of a text now define.
enum Open {
    Nothing,
    /// What follows a line with a mistake: one mistake, not one a line.
    Mistaken,
    Parameters,
    /// The class at this index.
    Class(usize),
}

impl Definitions {
    /// Reads the files of every layer. A class defined again keeps its
    /// properties, and each one given again replaces the old one, as a mod
    /// changes a class of the game. No definition goes on in the next file.
    /// The error is a limit that the text is over: nothing more is read.
    pub fn read(source: &Source, mistakes: &mut Mistakes) -> Result<Definitions, String> {
        let s = preprocess_within_limits(&source.text)?;
        let mut d = Definitions::default();
        let mut open = Open::Nothing;
        let mut file = 0;
        // How many resource types the classes above use.
        let mut used = 0;
        let mut cleared_at = 0;
        for (text_line, line) in s.split('\n').zip(source_lines(&source.text)) {
            let words: Vec<String> = text_line.split_whitespace().map(str::to_owned).collect();
            let Some((first, rest)) = words.split_first() else {
                continue;
            };
            let here = source.file_of(line);
            if here != file {
                d.end_file(file)?;
                file = here;
                open = Open::Nothing;
            }
            match first.as_str() {
                // What is above it counts for nothing, and its mistakes too.
                "clear" => {
                    *mistakes = Mistakes::default();
                    cleared_at = line;
                    if !rest.is_empty() {
                        mistakes.add(line, || "error in clear: it takes no value".to_owned());
                    }
                    d = Definitions::default();
                    used = 0;
                    open = Open::Nothing;
                }
                "def" => {
                    open = match one(rest) {
                        Ok(name) if name.chars().count() > MAX_NAME_CHARS => {
                            mistakes.add_unread(line, || {
                                format!("a name of more than {MAX_NAME_CHARS} characters")
                            });
                            Open::Mistaken
                        }
                        Ok(name) => d.open(name, line, here)?,
                        Err(e) => {
                            mistakes.add_unread(line, || format!("error in def: {e}"));
                            Open::Mistaken
                        }
                    };
                }
                property => {
                    let class = match open {
                        Open::Class(i) => d.classes.get(i),
                        Open::Parameters => Some(&d.given),
                        Open::Nothing | Open::Mistaken => None,
                    };
                    let new = Property {
                        class: class.map(|c| c.name.clone()).unwrap_or_default(),
                        name: property.to_owned(),
                        words: rest.to_vec(),
                        line,
                        file: here,
                        opened: class.map_or(0, |c| c.line),
                        resource_types: d.parameters.resource_types,
                    };
                    match open {
                        Open::Mistaken => {}
                        Open::Nothing => {
                            mistakes
                                .add_unread(line, || format!("{property} is before the first def"));
                            open = Open::Mistaken;
                        }
                        Open::Parameters => {
                            if let Err(e) = d.parameters.set(property, rest, used) {
                                new.mistake(&e, mistakes);
                            }
                            d.given.set(new, mistakes)?;
                        }
                        Open::Class(i) => {
                            used = used.max(resource_types_used(property, rest));
                            if let Some(class) = d.classes.get_mut(i) {
                                class.set(new, mistakes)?;
                            }
                        }
                    }
                }
            }
        }
        d.end_file(file)?;
        for &line in source.unfinished.iter().filter(|&&l| l >= cleared_at) {
            mistakes.add_unread(line, || {
                "a backslash ends the last line of the file".to_owned()
            });
        }
        d.check_inheritance()?;
        d.check_parents(mistakes);
        Ok(d)
    }

    fn open(&mut self, name: &str, line: usize, file: usize) -> Result<Open, String> {
        if name == "parameters" {
            self.given.name = name.to_owned();
            self.given.line = line;
            return Ok(Open::Parameters);
        }
        if let Some(i) = self.index(name) {
            if let Some(class) = self.classes.get_mut(i) {
                class.line = line;
                class.file = file;
            }
            return Ok(Open::Class(i));
        }
        if self.classes.len() >= MAX_DEFINITIONS {
            return Err(format!("more than {MAX_DEFINITIONS} classes"));
        }
        self.classes.push(Definition {
            name: name.to_owned(),
            line,
            file,
            ..Definition::default()
        });
        Ok(Open::Class(self.classes.len().saturating_sub(1)))
    }

    /// Notes what holds at the end of a file. The error is that there are too
    /// many files.
    fn end_file(&mut self, file: usize) -> Result<(), String> {
        // Before the first line.
        if file == 0 {
            return Ok(());
        }
        let resource_types = self.parameters.resource_types;
        self.parameters.at_the_end_of.insert(file, resource_types);
        if self.parameters.at_the_end_of.len() > MAX_FILES {
            return Err(format!("more than {MAX_FILES} files"));
        }
        for (class, kind) in self.kinds().into_iter().enumerate() {
            let Some(class) = self.classes.get_mut(class) else {
                continue;
            };
            let kind = kind.unwrap_or(Kind::Nothing);
            if class.kinds.last().is_none_or(|(_, last)| *last != kind) {
                class.kinds.push((file, kind));
            }
        }
        Ok(())
    }

    /// The kind of each class as the rules are now: that of its `class`, or
    /// the one it inherits, found by the passes of `apply_inheritance`.
    fn kinds(&self) -> Vec<Option<Kind>> {
        let names = self.classes.iter().enumerate();
        let index: BTreeMap<&str, usize> = names.map(|(i, c)| (c.name.as_str(), i)).collect();
        let own = |c: &Definition| {
            let class = c.property("class")?;
            Some(kind_of(&class.words).unwrap_or(Kind::Mistaken))
        };
        let mut kinds: Vec<Option<Kind>> = self.classes.iter().map(own).collect();
        let parents_of = |c: &Definition| -> Vec<usize> {
            let parents = c.words("is_a").iter();
            parents
                .filter_map(|p| index.get(p.as_str()).copied())
                .collect()
        };
        let parents: Vec<Vec<usize>> = self.classes.iter().map(parents_of).collect();
        // A class further from its kind has too many ancestors.
        for _ in 0..=MAX_ANCESTORS {
            let mut modified = false;
            for (i, parents) in parents.iter().enumerate() {
                if kinds.get(i).is_some_and(Option::is_none) {
                    let found = parents
                        .iter()
                        .find_map(|&p| kinds.get(p).copied().flatten());
                    if let (Some(kind), Some(found)) = (kinds.get_mut(i), found) {
                        *kind = Some(found);
                        modified = true;
                    }
                }
            }
            if !modified {
                break;
            }
        }
        kinds
    }

    fn index(&self, name: &str) -> Option<usize> {
        self.classes.iter().position(|c| c.name == name)
    }

    /// Refuses a class with more than [`MAX_ANCESTORS`] ancestors, or more than [`MAX_PROPERTIES`]
    /// properties once it inherits, and classes with more than
    /// [`MAX_INHERITED_PROPERTIES`] together, before inheritance is applied.
    fn check_inheritance(&self) -> Result<(), String> {
        let mut total: usize = 0;
        let by_name: BTreeMap<&str, &Definition> =
            self.classes.iter().map(|c| (c.name.as_str(), c)).collect();
        for class in &self.classes {
            let name = &class.name;
            let mut queue: Vec<&String> = class.words("is_a").iter().collect();
            let mut ancestors = BTreeSet::new();
            let mut properties = class.properties.len();
            let mut next = 0;
            while let Some(&parent) = queue.get(next) {
                next = next.saturating_add(1);
                let Some(parent) = by_name.get(parent.as_str()) else {
                    continue;
                };
                if !ancestors.insert(parent.name.as_str()) {
                    continue;
                }
                if ancestors.len() > MAX_ANCESTORS {
                    return Err(format!("{name} has more than {MAX_ANCESTORS} ancestors"));
                }
                properties = properties.saturating_add(parent.properties.len());
                queue.extend(parent.words("is_a"));
            }
            if properties > MAX_PROPERTIES {
                return Err(format!(
                    "{name} has {properties} properties with those it inherits, more than {MAX_PROPERTIES}"
                ));
            }
            total = total.saturating_add(properties);
            if total > MAX_INHERITED_PROPERTIES {
                return Err(format!(
                    "the classes have more than {MAX_INHERITED_PROPERTIES} properties with those they inherit"
                ));
            }
        }
        Ok(())
    }

    /// Adds each parent that the rules lack.
    fn check_parents(&self, mistakes: &mut Mistakes) {
        let names: BTreeSet<&str> = self.classes.iter().map(|c| c.name.as_str()).collect();
        for class in &self.classes {
            let given = class.properties.iter().chain(&class.replaced);
            for is_a in given.filter(|p| p.name == "is_a") {
                if let Some(p) = is_a.words.iter().find(|p| !names.contains(p.as_str())) {
                    // What nothing derives from any more may be above it.
                    mistakes.add_unread(is_a.line, || {
                        format!("error in {}.is_a: {p} doesn't exist", is_a.class)
                    });
                }
            }
        }
    }

    /// Copies to each class the properties of its parents it does not have,
    /// and lists its ancestors, pass after pass until nothing changes.
    pub fn apply_inheritance(&mut self) {
        let names = self.classes.iter().enumerate();
        let index: BTreeMap<String, usize> = names.map(|(i, c)| (c.name.clone(), i)).collect();
        for _ in 0..1000 {
            let mut modified = false;
            for ci in 0..self.classes.len() {
                let Some(child) = self.classes.get_mut(ci) else {
                    continue;
                };
                let is_a = child.words("is_a").to_vec();
                if child.ancestors.is_empty() && !is_a.is_empty() {
                    child.ancestors.clone_from(&is_a);
                    modified = true;
                }
                let mut has: BTreeSet<String> =
                    child.properties.iter().map(|p| p.name.clone()).collect();
                for parent in &is_a {
                    let Some(&pi) = index.get(parent) else {
                        continue;
                    };
                    // A class that is its own parent has nothing to copy.
                    let Ok([child, parent]) = self.classes.get_disjoint_mut([ci, pi]) else {
                        continue;
                    };
                    for ancestor in &parent.ancestors {
                        if !child.ancestors.contains(ancestor) {
                            child.ancestors.push(ancestor.clone());
                            modified = true;
                        }
                    }
                    for p in &parent.properties {
                        if has.insert(p.name.clone()) {
                            child.properties.push(Rc::clone(p));
                            modified = true;
                        }
                    }
                }
            }
            if !modified {
                break;
            }
        }
    }
}

/// How many resource types a property takes for granted: one for each
/// amount, or all up to the one it names.
fn resource_types_used(property: &str, words: &[String]) -> usize {
    let numbers = words
        .iter()
        .filter_map(|w| usize::try_from(whole(w).ok()?).ok());
    match property {
        "cost" | "storage_bonus" => words.len().min(MAX_NB_OF_RESOURCE_TYPES),
        "storable_resource_types" | "resource_type" => numbers
            .max()
            .map_or(0, |n| n.saturating_add(1))
            .min(MAX_NB_OF_RESOURCE_TYPES),
        _ => 0,
    }
}
