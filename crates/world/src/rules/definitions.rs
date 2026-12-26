//! `rules.txt` as written: classes, each with its properties, before the
//! words of a property mean anything.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::words::{decimal, not_negative, one, whole};
use super::{
    MAX_ANCESTORS, MAX_DEFINITIONS, MAX_INHERITED_PROPERTIES, MAX_NAME_CHARS,
    MAX_NB_OF_RESOURCE_TYPES, MAX_PARENTS, MAX_PROPERTIES,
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
}

impl Mistakes {
    pub fn add(&mut self, line: usize, what: impl FnOnce() -> String) {
        self.by_line.entry(line).or_insert_with(what);
    }

    pub fn is_empty(&self) -> bool {
        self.by_line.is_empty()
    }

    /// Each mistake after its place in `source`, in the order of the text.
    pub fn sentences(&self, source: &Source) -> impl Iterator<Item = String> {
        self.by_line.iter().map(|(&line, what)| match line {
            0 => what.clone(),
            _ => format!("{}: {what}", source.place(line)),
        })
    }
}

/// What `parameters`, which is not a class, says.
#[derive(Clone, Debug)]
pub(super) struct Parameters {
    pub resource_types: usize,
    pub minimal_damage: i64,
}

impl Default for Parameters {
    fn default() -> Parameters {
        Parameters {
            resource_types: 2,
            minimal_damage: 17 * PRECISION / 100,
        }
    }
}

impl Parameters {
    /// Sets what a line says. `used` is whether a class above it already
    /// counts on the number of resource types.
    fn set(&mut self, property: &str, words: &[String], used: bool) -> Result<(), String> {
        match property {
            "nb_of_resource_types" => {
                let w = one(words)?;
                let n = usize::try_from(whole(w)?)
                    .ok()
                    .filter(|n| (1..=MAX_NB_OF_RESOURCE_TYPES).contains(n))
                    .ok_or_else(|| format!("{w} is not from 1 to {MAX_NB_OF_RESOURCE_TYPES}"))?;
                if used && n < self.resource_types {
                    let before = self.resource_types;
                    return Err(format!(
                        "{w} is less than the {before} that the rules above use"
                    ));
                }
                self.resource_types = n;
            }
            "minimal_damage" => {
                let w = one(words)?;
                self.minimal_damage = not_negative(w, decimal(w)?)?;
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
    /// How many resource types the rules had on that line. A later layer
    /// can add one, as the original's map `jl4` adds stone: a cost written
    /// before that is still complete. None can take one away.
    pub resource_types: usize,
}

/// A class of the rules.
#[derive(Debug, Default)]
pub(super) struct Definition {
    pub name: String,
    /// The line that last opened it.
    pub line: usize,
    /// Its own, then those it inherits, shared with the parent: hostile
    /// rules can give long ones to many children.
    pub properties: Vec<Rc<Property>>,
    /// Those of its own that a later definition gave again. A mistake in
    /// one is still a mistake, though it counts for nothing.
    pub replaced: Vec<Rc<Property>>,
    /// The parents, grandparents and so on, nearest first, once the class
    /// inherits.
    pub ancestors: Vec<String>,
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

    /// Sets a property. The error is that the class has too many.
    fn set(&mut self, new: Property, mistakes: &mut Mistakes) -> Result<(), String> {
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
        // Whether a class above counts on the number of resource types.
        let mut used = false;
        for &line in &source.unfinished {
            mistakes.add(line, || {
                "a backslash ends the last line of the file".to_owned()
            });
        }
        for (text_line, line) in s.split('\n').zip(source_lines(&source.text)) {
            let words: Vec<String> = text_line.split_whitespace().map(str::to_owned).collect();
            let Some((first, rest)) = words.split_first() else {
                continue;
            };
            let here = source.file_of(line);
            if here != file {
                file = here;
                open = Open::Nothing;
            }
            match first.as_str() {
                "clear" => {
                    if !rest.is_empty() {
                        mistakes.add(line, || "error in clear: it takes no value".to_owned());
                    }
                    d = Definitions::default();
                    used = false;
                    open = Open::Nothing;
                }
                "def" => {
                    open = match one(rest) {
                        Ok(name) if name.chars().count() > MAX_NAME_CHARS => {
                            mistakes.add(line, || {
                                format!("a name of more than {MAX_NAME_CHARS} characters")
                            });
                            Open::Mistaken
                        }
                        Ok(name) => d.open(name, line)?,
                        Err(e) => {
                            mistakes.add(line, || format!("error in def: {e}"));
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
                        resource_types: d.parameters.resource_types,
                    };
                    match open {
                        Open::Mistaken => {}
                        Open::Nothing => {
                            mistakes.add(line, || format!("{property} is before the first def"));
                            open = Open::Mistaken;
                        }
                        Open::Parameters => {
                            if let Err(e) = d.parameters.set(property, rest, used) {
                                new.mistake(&e, mistakes);
                            }
                            d.given.set(new, mistakes)?;
                        }
                        Open::Class(i) => {
                            used |= matches!(
                                property,
                                "cost"
                                    | "storage_bonus"
                                    | "storable_resource_types"
                                    | "resource_type"
                            );
                            if let Some(class) = d.classes.get_mut(i) {
                                class.set(new, mistakes)?;
                            }
                        }
                    }
                }
            }
        }
        d.check_inheritance()?;
        d.check_parents(mistakes);
        Ok(d)
    }

    fn open(&mut self, name: &str, line: usize) -> Result<Open, String> {
        if name == "parameters" {
            self.given.name = name.to_owned();
            self.given.line = line;
            return Ok(Open::Parameters);
        }
        if let Some(i) = self.index(name) {
            if let Some(class) = self.classes.get_mut(i) {
                class.line = line;
            }
            return Ok(Open::Class(i));
        }
        if self.classes.len() >= MAX_DEFINITIONS {
            return Err(format!("more than {MAX_DEFINITIONS} classes"));
        }
        self.classes.push(Definition {
            name: name.to_owned(),
            line,
            ..Definition::default()
        });
        Ok(Open::Class(self.classes.len().saturating_sub(1)))
    }

    fn index(&self, name: &str) -> Option<usize> {
        self.classes.iter().position(|c| c.name == name)
    }

    /// Refuses a class with more than [`MAX_PARENTS`] parents, more than
    /// [`MAX_ANCESTORS`] ancestors, or more than [`MAX_PROPERTIES`]
    /// properties once it inherits, and classes with more than
    /// [`MAX_INHERITED_PROPERTIES`] together, before inheritance is applied.
    fn check_inheritance(&self) -> Result<(), String> {
        let mut total: usize = 0;
        let by_name: BTreeMap<&str, &Definition> =
            self.classes.iter().map(|c| (c.name.as_str(), c)).collect();
        // Of every class first: the search below follows them all.
        for class in &self.classes {
            let parents = class.words("is_a").len();
            if parents > MAX_PARENTS {
                let name = &class.name;
                return Err(format!(
                    "{name} has {parents} parents, more than {MAX_PARENTS}"
                ));
            }
        }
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
                    is_a.mistake(&format!("{p} doesn't exist"), mistakes);
                }
            }
        }
    }

    /// Copies to each class the properties of its parents it does not have,
    /// and lists its ancestors, pass after pass until nothing changes.
    pub fn apply_inheritance(&mut self) {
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
                    let Some(pi) = self.index(parent) else {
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
