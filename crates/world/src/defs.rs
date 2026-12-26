//! The text conventions shared by the definition files: `rules.txt`,
//! `ai.txt`, `style.txt` and the maps, and the limits on the size of the
//! rules, scripts and maps, which may come from a server.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::arithmetic_side_effects
)]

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

    /// Where line `line` is, counted from 1: `orc/rules.txt, line 3`, or
    /// `line 3` if its file has no name.
    pub fn place(&self, line: usize) -> String {
        let file = self.file_of(line).checked_sub(1);
        match file.and_then(|i| self.files.get(i)) {
            Some(f) if f.name.is_empty() => format!("line {}", line.saturating_sub(f.above)),
            Some(f) => format!("{}, line {}", f.name, line.saturating_sub(f.above)),
            None => format!("line {line}"),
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
    let (lines, (_, last)) = kept_lines(s);
    let mut out = String::with_capacity(s.len());
    for (_, line) in lines {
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

/// For each line of [`preprocess`] of `s`, the number of the line of `s`
/// it starts on, counted from 1.
pub fn source_lines(s: &str) -> Vec<usize> {
    let (lines, (last_number, _)) = kept_lines(s);
    let mut numbers = Vec::new();
    let mut start = None;
    for (n, line) in lines {
        let first = *start.get_or_insert(n);
        if joined(line).is_none() {
            numbers.push(first);
            start = None;
        }
    }
    numbers.push(start.unwrap_or(last_number));
    numbers
}

/// The lines of `s` without their comments, each with its number from 1,
/// without the blank ones; and apart, the last piece of the text, which has
/// no line end. A blank line goes together with its line end, so the last
/// piece stays.
fn kept_lines(s: &str) -> (Vec<(usize, &str)>, (usize, &str)) {
    let mut lines: Vec<(usize, &str)> = s
        .split('\n')
        .map(|line| line.split_once(';').map_or(line, |(code, _)| code))
        .enumerate()
        .map(|(i, line)| (i.saturating_add(1), line))
        .collect();
    let last = lines.pop().unwrap_or((1, ""));
    lines.retain(|(_, line)| !line.chars().all(|c| c == ' ' || c == '\t'));
    (lines, last)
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
        let s = "a\n; comment\n\nb \\\n; between\nc\nd";
        assert_eq!(preprocess(s), "a\nb  c\nd");
        assert_eq!(super::source_lines(s), [1, 4, 7]);
        assert_eq!(super::source_lines("a\n"), [1, 2]);
        assert_eq!(super::source_lines("a\\\n"), [1]);
    }

    #[test]
    fn a_line_is_placed_in_the_file_named_above_it() {
        use super::{Source, with_file_name};
        let orc = with_file_name("orc/rules.txt", "def a\nclass soldier\n");
        assert_eq!(orc, "; file: orc/rules.txt\ndef a\nclass soldier\n");
        let text = format!("def z\n{orc}{}", with_file_name("jl4/rules.txt", "def b\n"));
        let source = Source::new(&[text]);
        assert_eq!(source.place(1), "line 1");
        assert_eq!(source.place(3), "orc/rules.txt, line 1");
        assert_eq!(source.place(4), "orc/rules.txt, line 2");
        assert_eq!(source.place(6), "jl4/rules.txt, line 1");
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
