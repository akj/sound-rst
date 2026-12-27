//! The text conventions shared by the files that a person writes line by
//! line: `rules.txt`, `ai.txt`, `style.txt`, the key bindings, the help, the
//! maps and the files of a campaign; what is wrong with a line of any file
//! ([`Problem`]); and the limits on the size of the rules, scripts and maps,
//! which may come from a server.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};

/// The largest rules, scripts or map text, all layers together, in bytes.
/// The original's largest is a map of 15 KB.
pub const MAX_TEXT_BYTES: usize = 256 * 1024;

/// The most lines a rules, scripts or map text may have, all layers
/// together. The original's longest, `rules.txt` with a mod's, has 861.
pub const MAX_TEXT_LINES: usize = 10_000;

/// The longest line, once lines ending with a backslash are joined, in
/// bytes. The original's longest is a map line of 667 bytes.
pub const MAX_LINE_BYTES: usize = 4096;

/// The largest number, either way from zero, a rules or map text may hold
/// once read, decimals multiplied by [`crate::nofloat::PRECISION`]. The
/// original's largest is `inf`, read as 2147483000. The simulation adds and
/// multiplies these numbers in 64 bits, which hold the product of any two.
pub const MAX_NUMBER: i64 = i32::MAX as i64;

/// Where something is in the files: a line, or a file as a whole.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FileLine {
    /// The file's name, with its layer: `orc/rules.txt`. Empty if it has
    /// none.
    pub file: String,
    /// The line, counted from 1. None for the file as a whole.
    pub line: Option<usize>,
}

impl FileLine {
    pub fn new(file: impl Into<String>, line: usize) -> FileLine {
        FileLine {
            file: file.into(),
            line: Some(line),
        }
    }

    /// The file as a whole.
    pub fn whole(file: impl Into<String>) -> FileLine {
        FileLine {
            file: file.into(),
            line: None,
        }
    }
}

/// `orc/rules.txt, line 3`, or without the part that is not there.
impl fmt::Display for FileLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.file.as_str(), self.line) {
            ("", Some(line)) => write!(f, "line {line}"),
            (file, Some(line)) => write!(f, "{file}, line {line}"),
            (file, None) => f.write_str(file),
        }
    }
}

/// What is wrong with a file that a person wrote. A reader of a file gives
/// what it read and its problems, and its caller refuses the file, logs the
/// problems or prints them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Problem {
    pub at: FileLine,
    pub what: What,
}

/// What a [`Problem`] is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum What {
    Mistake(String),
    /// So many more mistakes of the file, which are not told.
    More(usize),
}

/// The most characters of what is wrong: it can quote a name or a line, and
/// one of these can fill its file.
const MAX_PROBLEM_CHARS: usize = 1000;

impl Problem {
    pub fn new(at: FileLine, what: impl Into<String>) -> Problem {
        let mut what = what.into();
        if let Some((end, _)) = what.char_indices().nth(MAX_PROBLEM_CHARS) {
            what.truncate(end);
            what.shrink_to_fit();
        }
        let what = What::Mistake(what);
        Problem { at, what }
    }

    /// How many mistakes it tells of.
    pub fn count(&self) -> usize {
        match self.what {
            What::Mistake(_) => 1,
            What::More(n) => n,
        }
    }
}

/// `orc/rules.txt, line 3: what is wrong`.
impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.at != FileLine::default() {
            write!(f, "{}: ", self.at)?;
        }
        match &self.what {
            What::Mistake(what) => f.write_str(what),
            What::More(1) => f.write_str("1 more mistake"),
            What::More(n) => write!(f, "{n} more mistakes"),
        }
    }
}

/// The start of a text that comes before what is wrong in a problem: a name
/// or a line can fill its file, and what is wrong has to stay.
pub fn start_of(text: &str, chars: usize) -> Cow<'_, str> {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}...", text.get(..end).unwrap_or_default()).into(),
        None => text.into(),
    }
}

/// The problems of each file together, each once: those of its lines from
/// top to bottom, then those of the file as a whole, [`MAX_PROBLEMS`] of
/// each at most, then how many more there are. The files stay in the order
/// in which they come.
pub fn by_file(problems: Vec<Problem>) -> Vec<Problem> {
    #[derive(Default)]
    struct OfAFile {
        lines: BTreeMap<usize, Vec<Problem>>,
        whole: Vec<Problem>,
        more: usize,
    }
    let mut seen = HashSet::new();
    let mut names: Vec<String> = Vec::new();
    let mut files: BTreeMap<String, OfAFile> = BTreeMap::new();
    for problem in problems {
        let name = &problem.at.file;
        if !files.contains_key(name) {
            names.push(name.clone());
        }
        let file = files.entry(name.clone()).or_default();
        match (&problem.what, problem.at.line) {
            (What::More(n), _) => {
                file.more = file.more.saturating_add(*n);
            }
            (What::Mistake(_), _) if !seen.insert(problem.clone()) => {}
            (What::Mistake(_), Some(line)) => file.lines.entry(line).or_default().push(problem),
            (What::Mistake(_), None) => file.whole.push(problem),
        }
    }
    let mut all = Vec::new();
    for name in names {
        let file = files.remove(&name).unwrap_or_default();
        let mut lines = file.lines.into_values().flatten();
        all.extend(lines.by_ref().take(MAX_PROBLEMS));
        let mut whole = file.whole.into_iter();
        all.extend(whole.by_ref().take(MAX_PROBLEMS));
        let more = file.more.saturating_add(lines.count());
        let more = more.saturating_add(whole.count());
        if more > 0 {
            all.push(Problem {
                at: FileLine::whole(name),
                what: What::More(more),
            });
        }
    }
    all
}

/// The most problems that a reader gives of one file. A file can have a bad
/// line for each two of its bytes.
pub const MAX_PROBLEMS: usize = 100;

/// The problems of one file, as its reader finds them.
pub struct FileProblems<'a> {
    file: &'a str,
    problems: Vec<Problem>,
    /// A hash of each problem, so that it counts once.
    seen: HashSet<u64>,
    more: usize,
}

/// The most problems of a file that are compared with the others. Past
/// them, each counts.
const MAX_SEEN: usize = 100_000;

impl<'a> FileProblems<'a> {
    pub fn of(file: &'a str) -> FileProblems<'a> {
        FileProblems {
            file,
            problems: Vec::new(),
            seen: HashSet::new(),
            more: 0,
        }
    }

    /// Adds a problem of a line, once.
    pub fn add(&mut self, line: usize, what: String) {
        if self.seen.len() < MAX_SEEN {
            let mut hash = DefaultHasher::new();
            (line, &what).hash(&mut hash);
            if !self.seen.insert(hash.finish()) {
                return;
            }
        }
        if self.problems.len() < MAX_PROBLEMS {
            let at = FileLine::new(self.file, line);
            self.problems.push(Problem::new(at, what));
        } else {
            self.more = self.more.saturating_add(1);
        }
    }

    /// The first [`MAX_PROBLEMS`], then how many more there are.
    pub fn list(mut self) -> Vec<Problem> {
        if self.more > 0 {
            self.problems.push(Problem {
                at: FileLine::whole(self.file),
                what: What::More(self.more),
            });
        }
        self.problems
    }
}

/// Each problem as a sentence.
pub fn sentences(problems: &[Problem]) -> Vec<String> {
    problems.iter().map(Problem::to_string).collect()
}

/// The start of a comment line that names the file of the lines after it,
/// up to the next such line. Whoever joins the files of several layers into
/// the one text that the simulation takes writes it, so that a refusal can
/// name the file and the line in it. See [`with_file_name`].
const FILE_LINE: &str = "; file: ";

/// `text` under a line that names its file. The name keeps letters, digits,
/// spaces and `._-/`, so it cannot end the line or the comment. A comment of the
/// text that looks like such a line gets one more `;`, so that it names no
/// file.
pub fn with_file_name(file: &str, text: &str) -> String {
    let file = file_name(file);
    let mut out = format!("{FILE_LINE}{file}\n");
    for line in text.split_inclusive(['\n', '\r']) {
        if line.starts_with(FILE_LINE) {
            out.push(';');
        }
        out.push_str(line);
    }
    out
}

/// The characters of `name` that a file's name can have, 200 at most.
fn file_name(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ' '))
        .take(200)
        .collect()
}

/// The files of several layers joined into one text, and where each file
/// is in it.
pub(crate) struct Source {
    /// The texts joined with a line break, line ends converted to `\n`.
    pub text: String,
    files: Vec<File>,
    /// The last line of each file that ended with a backslash, which is
    /// taken off: it would have joined the first line of the next file.
    pub unfinished: Vec<usize>,
}

/// Takes off the backslash that ends the last line of the last of `files`,
/// comments and blank lines aside, and adds the line to `unfinished`.
fn finish(lines: &mut [String], files: &[File], unfinished: &mut Vec<usize>) {
    let above = files.last().map_or(0, |f| f.above);
    let code = |line: &str| {
        line.split_once(';')
            .map_or(line.len(), |(code, _)| code.len())
    };
    let of_the_file = lines.iter_mut().enumerate().skip(above).rev();
    let mut of_the_file = of_the_file.map(|(i, line)| (i, code(line), line));
    let last = of_the_file.find(|(_, end, line)| {
        let code = line.get(..*end).unwrap_or_default();
        !code.trim().is_empty()
    });
    if let Some((i, end, line)) = last {
        let mut whole = line.get(..end).unwrap_or_default();
        while let Some(shorter) = joined(whole) {
            whole = shorter;
        }
        if joined(line.get(..end).unwrap_or_default()).is_some() {
            *line = whole.to_owned();
            unfinished.push(i.saturating_add(1));
        }
    }
}

struct File {
    /// Its name, or `text 2`, or nothing for the only text.
    name: String,
    /// How many lines of the joined text are above its first line.
    above: usize,
}

impl Source {
    /// The texts of the layers. A line [`with_file_name`] wrote starts a
    /// file, and so does each text.
    pub fn new<S: AsRef<str>>(texts: &[S]) -> Source {
        let mut joined: Vec<String> = Vec::new();
        let mut files: Vec<File> = Vec::new();
        let mut unfinished = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            let name = match texts.len() {
                1 => String::new(),
                _ => format!("text {}", i.saturating_add(1)),
            };
            finish(&mut joined, &files, &mut unfinished);
            files.push(File {
                name,
                above: joined.len(),
            });
            for line in text.as_ref().replace("\r\n", "\n").split(['\n', '\r']) {
                let name = line.strip_prefix(FILE_LINE);
                if name.is_some() {
                    finish(&mut joined, &files, &mut unfinished);
                }
                joined.push(line.to_owned());
                if let Some(name) = name {
                    files.push(File {
                        name: file_name(name),
                        above: joined.len(),
                    });
                }
            }
        }
        finish(&mut joined, &files, &mut unfinished);
        Source {
            text: joined.join("\n"),
            files,
            unfinished,
        }
    }

    /// The number of the file that holds line `line`, counted from 1.
    pub fn file_of(&self, line: usize) -> usize {
        self.files.partition_point(|f| f.above < line)
    }

    /// Where line `line` is in its file, counted from 1.
    pub fn place(&self, line: usize) -> FileLine {
        let file = self.file_of(line).checked_sub(1);
        match file.and_then(|i| self.files.get(i)) {
            Some(f) => FileLine::new(f.name.as_str(), line.saturating_sub(f.above)),
            None => FileLine::new("", line),
        }
    }
}

/// `n`, if it is within [`MAX_NUMBER`].
pub fn bounded(n: i64) -> Option<i64> {
    (n.unsigned_abs() <= MAX_NUMBER.unsigned_abs()).then_some(n)
}

/// Refuses a text of more than [`MAX_TEXT_BYTES`] bytes.
pub fn check_size(bytes: usize) -> Result<(), String> {
    if bytes > MAX_TEXT_BYTES {
        return Err(format!("{bytes} bytes, more than {MAX_TEXT_BYTES}"));
    }
    Ok(())
}

/// [`preprocess`], for a text that must stay within [`MAX_TEXT_BYTES`],
/// [`MAX_TEXT_LINES`] and [`MAX_LINE_BYTES`]. The error names the limit and
/// quotes the start of a line too long.
pub fn preprocess_within_limits(s: &str) -> Result<String, String> {
    check_size(s.len())?;
    let lines = s.split('\n').count();
    if lines > MAX_TEXT_LINES {
        return Err(format!("{lines} lines, more than {MAX_TEXT_LINES}"));
    }
    let out = preprocess(s);
    if let Some(line) = out.split('\n').find(|l| l.len() > MAX_LINE_BYTES) {
        let start: String = line.chars().take(40).collect();
        return Err(format!(
            "a line of {} bytes, more than {MAX_LINE_BYTES} (in \"{start}...\")",
            line.len()
        ));
    }
    Ok(out)
}

/// Prepares a definition file for line by line reading.
///
/// Removes `;` comments, then lines left blank, then joins each line ending
/// with a backslash to the next one, with a space in place of the backslash.
/// A comment line between two joined lines does not break the join.
///
/// Expects `\n` line ends. Whoever reads the file converts them first.
pub fn preprocess(s: &str) -> String {
    let (lines, last) = kept_lines(s);
    let mut out = String::with_capacity(s.len());
    for line in lines {
        match joined(line) {
            Some(joined) => {
                out.push_str(joined);
                out.push(' ');
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out.push_str(last);
    out
}

/// The lines of a text without comments, joined where a backslash ends them
/// (see [`preprocess`]), each with the number of the line it starts on,
/// counted from 1. No line is blank. The text is read as the lines are
/// taken.
pub fn code_lines(text: &str) -> impl Iterator<Item = (usize, String)> {
    let mut rest = (1_usize..).zip(text.split('\n')).peekable();
    std::iter::from_fn(move || {
        let mut start = None;
        let mut whole = String::new();
        while let Some((number, line)) = rest.next() {
            let code = line.split_once(';').map_or(line, |(code, _)| code);
            if is_blank(code) {
                continue;
            }
            start.get_or_insert(number);
            // The last line has none to join, and keeps its backslash.
            if let Some(joined) = joined(code).filter(|_| rest.peek().is_some()) {
                whole.push_str(joined);
                whole.push(' ');
                continue;
            }
            whole.push_str(code);
            if !whole.trim().is_empty() {
                break;
            }
            (start, whole) = (None, String::new());
        }
        let start = start.filter(|_| !whole.trim().is_empty())?;
        Some((start, whole))
    })
}

/// [`code_lines`], for a text that must stay within the limits of
/// [`preprocess_within_limits`].
pub fn code_lines_within_limits(
    text: &str,
) -> Result<impl Iterator<Item = (usize, String)>, String> {
    preprocess_within_limits(text)?;
    Ok(code_lines(text))
}

/// The lines of a text that start with a keyword, by keyword.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KeywordLines {
    /// The number of the last line of each keyword, and what is after it.
    pub last: BTreeMap<&'static str, (usize, String)>,
    /// Each line of a keyword that a later line replaces.
    pub replaced: Vec<(usize, String)>,
    /// Each line that starts with another word.
    pub others: Vec<usize>,
}

/// The lines of `keywords` in a text. A text of more than
/// [`MAX_TEXT_BYTES`] has none, and is the error.
///
/// Of the choices of a `#random_choice` of a map, only one is in a game, so
/// `replaced` leaves out their lines, though the last line still counts.
pub fn keyword_lines(text: &str, keywords: &[&'static str]) -> Result<KeywordLines, String> {
    check_size(text.len())?;
    let mut lines = KeywordLines::default();
    let mut in_a_choice = false;
    let mut always: BTreeMap<&str, usize> = BTreeMap::new();
    for (number, line) in code_lines(text) {
        let line = line.trim();
        match line {
            "#random_choice" => in_a_choice = true,
            "#end_random_choice" => in_a_choice = false,
            _ => {}
        }
        let (first, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let Some(&keyword) = keywords.iter().find(|k| **k == first) else {
            lines.others.push(number);
            continue;
        };
        let value = value.trim_start().to_owned();
        lines.last.insert(keyword, (number, value));
        if in_a_choice {
            continue;
        }
        if let Some(earlier) = always.insert(keyword, number) {
            let what = format!("the {keyword} line below, line {number}, replaces it");
            lines.replaced.push((earlier, what));
        }
    }
    // Told from top to bottom.
    lines.replaced.sort();
    Ok(lines)
}

/// The lines of `s` without their comments and without the blank ones; and
/// apart, the last piece of the text, which has no line end. A blank line
/// goes together with its line end, so the last piece stays.
fn kept_lines(s: &str) -> (Vec<&str>, &str) {
    let mut lines: Vec<&str> = s
        .split('\n')
        .map(|line| line.split_once(';').map_or(line, |(code, _)| code))
        .collect();
    let last = lines.pop().unwrap_or("");
    lines.retain(|line| !is_blank(line));
    (lines, last)
}

fn is_blank(line: &str) -> bool {
    line.chars().all(|c| c == ' ' || c == '\t')
}

/// A line ending with a backslash, without it: it joins the next one.
fn joined(line: &str) -> Option<&str> {
    line.trim_end_matches([' ', '\t']).strip_suffix('\\')
}

#[cfg(test)]
mod tests {
    use super::{MAX_TEXT_BYTES, MAX_TEXT_LINES, preprocess};

    #[test]
    fn a_comment_is_removed_up_to_the_line_end() {
        assert_eq!(preprocess(";aaa"), "");
        assert_eq!(preprocess("eeeee;aaa\nzzzzz"), "eeeee\nzzzzz");
    }

    #[test]
    fn a_blank_line_is_removed() {
        assert_eq!(preprocess("a\n \t\n\nb\n"), "a\nb\n");
    }

    #[test]
    fn a_line_ending_with_a_backslash_joins_the_next_one() {
        assert_eq!(preprocess("a\\\na"), "a a");
        assert_eq!(preprocess("a\\   \na"), "a a");
    }

    #[test]
    fn a_text_over_a_limit_is_an_error() {
        use super::preprocess_within_limits as p;
        assert_eq!(p("a\\\nb"), Ok("a b".to_owned()));
        assert_eq!(
            p(&" ".repeat(MAX_TEXT_BYTES + 1)),
            Err("262145 bytes, more than 262144".to_owned())
        );
        assert_eq!(
            p(&"\n".repeat(MAX_TEXT_LINES)),
            Err("10001 lines, more than 10000".to_owned())
        );
        // Lines joined by backslashes count as one.
        assert_eq!(
            p(&"é \\\n".repeat(2000)),
            Err("a line of 8000 bytes, more than 4096 (in \"é  é  é  é  é  é  é  é  é  é  é  é  é  é...\")".to_owned())
        );
    }

    #[test]
    fn each_line_left_knows_the_line_it_starts_on() {
        let lines = |s: &str| -> Vec<(usize, String)> { super::code_lines(s).collect() };
        let s = "a\n; comment\n\nb \\\n; between\nc\nd";
        assert_eq!(preprocess(s), "a\nb  c\nd");
        let line = |n: usize, s: &str| (n, s.to_owned());
        assert_eq!(lines(s), [line(1, "a"), line(4, "b  c"), line(7, "d")]);
        assert_eq!(lines("a\n"), [line(1, "a")]);
        assert_eq!(lines("\\\n\na\\\n"), [line(1, " a ")]);
        assert_eq!(lines(" \\\n;a\n"), []);
    }

    #[test]
    fn a_line_is_placed_in_the_file_named_above_it() {
        use super::{Source, with_file_name};
        let orc = with_file_name("orc/rules.txt", "def a\nclass soldier\n");
        assert_eq!(orc, "; file: orc/rules.txt\ndef a\nclass soldier\n");
        let text = format!("def z\n{orc}{}", with_file_name("jl4/rules.txt", "def b\n"));
        let source = Source::new(&[text]);
        assert_eq!(source.place(1).to_string(), "line 1");
        assert_eq!(source.place(3).to_string(), "orc/rules.txt, line 1");
        assert_eq!(source.place(4).to_string(), "orc/rules.txt, line 2");
        assert_eq!(source.place(6).to_string(), "jl4/rules.txt, line 1");
        // A name cannot end its line, and the text stays a comment.
        assert_eq!(
            with_file_name("a\ndef evil ; x", ""),
            "; file: adef evil  x\n"
        );
        assert_eq!(super::preprocess(&orc), "def a\nclass soldier\n");
    }

    #[test]
    fn a_backslash_inside_a_line_stays() {
        assert_eq!(preprocess("a\\b\nc"), "a\\b\nc");
    }
}
