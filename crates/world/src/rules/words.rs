//! How the words after a property are read. An error says what is wrong
//! with them, to be put after the place and the name of the property.

use crate::defs::bounded;
use crate::nofloat::{PRECISION, py_float, py_int, to_int};

/// `inf`, or `anywhere` for a range.
pub(super) const INFINITE: i64 = 2_147_483 * PRECISION;

/// The only word of a property that takes one.
pub(super) fn one(words: &[String]) -> Result<&str, String> {
    match words {
        [w] => Ok(w),
        [] => Err("a value is missing".to_owned()),
        _ => Err(format!("it takes one value, not {}", words.len())),
    }
}

/// A whole number, within [`crate::defs::MAX_NUMBER`].
pub(super) fn whole(w: &str) -> Result<i64, String> {
    let digits = w.strip_prefix(['-', '+']).unwrap_or(w);
    let whole = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    let n = py_int(w).map_err(|_| match whole {
        true => format!("{w} is too large"),
        false => format!("{w} is not a whole number"),
    })?;
    bounded(n).ok_or_else(|| format!("{w} is too large"))
}

/// A decimal, multiplied by [`PRECISION`], within
/// [`crate::defs::MAX_NUMBER`].
pub(super) fn decimal(w: &str) -> Result<i64, String> {
    let n = to_int(w).map_err(|_| match is_number(w) {
        true => format!("{w} is too large"),
        false => format!("{w} is not a number"),
    })?;
    bounded(n).ok_or_else(|| format!("{w} is too large"))
}

/// The decimal of a property that takes one, which can be `inf`.
pub(super) fn decimal_or_inf(w: &str) -> Result<i64, String> {
    match w {
        "inf" => Ok(INFINITE),
        _ => decimal(w),
    }
}

/// Whether `w` is a number, of any size.
pub(super) fn is_number(w: &str) -> bool {
    w.contains(|c: char| c.is_ascii_digit()) && py_float(w).is_ok()
}

/// `n`, read from `w`, if `w` is not below 0. A decimal just below 0 is
/// read as 0, so its digits count too.
pub(super) fn not_negative(w: &str, n: i64) -> Result<i64, String> {
    let digits = w.split(['e', 'E']).next().unwrap_or_default();
    if n < 0 || (w.starts_with('-') && digits.contains(|c: char| matches!(c, '1'..='9'))) {
        return Err(format!("{w} is below 0"));
    }
    Ok(n)
}

/// Each word as the kind that `parse` knows.
pub(super) fn known<T>(
    words: &[String],
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Vec<T>, String> {
    words
        .iter()
        .map(|w| parse(w).ok_or_else(|| unknown(w)))
        .collect()
}

/// What is wrong with a word that is none of those a property takes.
pub(super) fn unknown(w: &str) -> String {
    format!("{w} is not a word that this property takes")
}
