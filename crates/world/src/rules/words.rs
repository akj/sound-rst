//! How the words after a property are read. An error says what is wrong
//! with them, to be put after the place and the name of the property.

use crate::defs::bounded;
use crate::nofloat::{PRECISION, py_int, to_int};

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
    let n = py_int(w).map_err(|_| format!("{w} is not a whole number"))?;
    bounded(n).ok_or_else(|| format!("{w} is too large"))
}

/// A decimal, multiplied by [`PRECISION`], within
/// [`crate::defs::MAX_NUMBER`]. `inf` is the largest whole number of one.
pub(super) fn decimal(w: &str) -> Result<i64, String> {
    if w == "inf" {
        return Ok(INFINITE);
    }
    let n = to_int(w).map_err(|_| format!("{w} is not a number"))?;
    bounded(n).ok_or_else(|| format!("{w} is too large"))
}

/// `n`, read from `w`, if `w` is not below 0. A decimal just below 0 is
/// read as 0, so the sign counts too.
pub(super) fn not_negative(w: &str, n: i64) -> Result<i64, String> {
    if n < 0 || w.starts_with('-') {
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
