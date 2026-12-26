//! `rules.txt` as written: classes, each with its properties, before the
//! words of a property mean anything.

use std::collections::{BTreeMap, BTreeSet};

use super::words::{decimal, not_negative, one, whole};
use super::{
    MAX_ANCESTORS, MAX_DEFINITIONS, MAX_INHERITED_PROPERTIES, MAX_NB_OF_RESOURCE_TYPES,
    MAX_PARENTS, MAX_PROPERTIES,
};
use crate::defs::{preprocess_within_limits, source_lines};
use crate::nofloat::PRECISION;

/// Why the rules are refused.
#[derive(Debug)]
pub(super) struct Mistake {
    /// The line of the text, counted from 1. `None` if the mistake is of
    /// the text as a whole, as when it is over a limit.
    pub line: Option<usize>,
    pub what: String,
}

impl From<String> for Mistake {
    fn from(what: String) -> Mistake {
        Mistake { line: None, what }
    }
}

/// `parameters`, which is not a class.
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
    fn set(&mut self, property: &str, words: &[String]) -> Result<(), String> {
        match property {
            "nb_of_resource_types" => {
                let w = one(words)?;
                self.resource_types = usize::try_from(whole(w)?)
                    .ok()
                    .filter(|n| (1..=MAX_NB_OF_RESOURCE_TYPES).contains(n))
                    .ok_or_else(|| format!("{w} is not from 1 to {MAX_NB_OF_RESOURCE_TYPES}"))?;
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
    pub name: String,
    pub words: Vec<String>,
    /// The line it was last set on.
    pub line: usize,
    /// How many resource types the rules had on that line. A later layer
    /// can add one, as the original's map `jl4` adds stone: a cost written
    /// before that is still complete.
    pub resource_types: usize,
}

/// A class of the rules.
#[derive(Debug)]
pub(super) struct Definition {
    pub name: String,
    /// The line that last opened it.
    pub line: usize,
    pub properties: Vec<Property>,
    /// The parents, grandparents and so on, nearest first, once the class
    /// inherits.
    pub ancestors: Vec<String>,
}

impl Definition {
    fn property(&self, name: &str) -> Option<&Property> {
        self.properties.iter().find(|p| p.name == name)
    }

    pub fn words(&self, name: &str) -> &[String] {
        self.property(name).map_or(&[], |p| &p.words)
    }

    fn set(&mut self, new: Property) -> Result<(), Mistake> {
        // Set since the line that opened the class: not by an earlier layer,
        // which a later one may change.
        if self.property(&new.name).is_some_and(|p| p.line > self.line) {
            return Err(self.mistake(&new, "it is given twice in the same definition"));
        }
        if let Some(old) = self.properties.iter_mut().find(|p| p.name == new.name) {
            *old = new;
        } else if self.properties.len() < MAX_PROPERTIES {
            self.properties.push(new);
        } else {
            let what = format!("{} has more than {MAX_PROPERTIES} properties", self.name);
            return Err(what.into());
        }
        Ok(())
    }

    /// `what` is wrong with `property`, its own or one it inherits.
    pub fn mistake(&self, property: &Property, what: &str) -> Mistake {
        Mistake {
            line: Some(property.line),
            what: format!("error in {}.{}: {what}", self.name, property.name),
        }
    }
}

/// The definitions of the layers, in definition order.
#[derive(Debug, Default)]
pub(super) struct Definitions {
    pub parameters: Parameters,
    pub classes: Vec<Definition>,
}

/// What the lines of a text now define.
enum Open {
    Nothing,
    Parameters,
    /// The class at this index.
    Class(usize),
}

impl Definitions {
    /// Reads the text of every layer, joined. A class defined again keeps
    /// its properties, and each one given again replaces the old one, as a
    /// mod changes a class of the game.
    pub fn read(text: &str) -> Result<Definitions, Mistake> {
        let s = preprocess_within_limits(text)?;
        let mut d = Definitions::default();
        let mut open = Open::Nothing;
        for (text_line, line) in s.split('\n').zip(source_lines(text)) {
            let mistake = |what: String| Mistake {
                line: Some(line),
                what,
            };
            let words: Vec<String> = text_line.split_whitespace().map(str::to_owned).collect();
            let Some((first, rest)) = words.split_first() else {
                continue;
            };
            match first.as_str() {
                "clear" => {
                    d = Definitions::default();
                    open = Open::Nothing;
                }
                "def" => {
                    let name = one(rest).map_err(|e| mistake(format!("error in def: {e}")))?;
                    open = d.open(name, line)?;
                }
                property => match open {
                    Open::Nothing => {
                        return Err(mistake(format!("{property} is before the first def")));
                    }
                    Open::Parameters => d
                        .parameters
                        .set(property, rest)
                        .map_err(|e| mistake(format!("error in parameters.{property}: {e}")))?,
                    Open::Class(i) => {
                        let resource_types = d.parameters.resource_types;
                        if let Some(class) = d.classes.get_mut(i) {
                            class.set(Property {
                                name: property.to_owned(),
                                words: rest.to_vec(),
                                line,
                                resource_types,
                            })?;
                        }
                    }
                },
            }
        }
        d.check_inheritance()?;
        d.check_parents()?;
        Ok(d)
    }

    fn open(&mut self, name: &str, line: usize) -> Result<Open, Mistake> {
        if name == "parameters" {
            return Ok(Open::Parameters);
        }
        if let Some(i) = self.index(name) {
            if let Some(class) = self.classes.get_mut(i) {
                class.line = line;
            }
            return Ok(Open::Class(i));
        }
        if self.classes.len() >= MAX_DEFINITIONS {
            return Err(format!("more than {MAX_DEFINITIONS} classes").into());
        }
        self.classes.push(Definition {
            name: name.to_owned(),
            line,
            properties: Vec::new(),
            ancestors: Vec::new(),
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
        for class in &self.classes {
            let name = &class.name;
            let mut queue: Vec<&String> = class.words("is_a").iter().collect();
            if queue.len() > MAX_PARENTS {
                return Err(format!(
                    "{name} has {} parents, more than {MAX_PARENTS}",
                    queue.len()
                ));
            }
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

    /// Refuses a parent that the rules lack.
    fn check_parents(&self) -> Result<(), Mistake> {
        let names: BTreeSet<&str> = self.classes.iter().map(|c| c.name.as_str()).collect();
        for class in &self.classes {
            let Some(is_a) = class.property("is_a") else {
                continue;
            };
            if let Some(p) = is_a.words.iter().find(|p| !names.contains(p.as_str())) {
                return Err(class.mistake(is_a, &format!("{p} doesn't exist")));
            }
        }
        Ok(())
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
                            child.properties.push(p.clone());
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
