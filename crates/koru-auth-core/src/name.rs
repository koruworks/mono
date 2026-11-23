// SPDX-License-Identifier: MPL-2.0

//! The one rule every user-supplied name obeys, shared by governance facts
//! and Store. Store's `validate_name` maps [`NameError`] to its
//! `InvalidRequest` error with this exact text.

use std::fmt;

/// Characters, not bytes, a name may hold once trimmed.
const MAX_CHARS: usize = 200;

/// Why a name is refused, with the words the caller named it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    /// Nothing is left once the name is trimmed.
    Empty(&'static str),
    /// More than 200 characters once trimmed.
    TooLong(&'static str),
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty(what) => write!(f, "{what} is empty"),
            Self::TooLong(what) => write!(f, "{what} is longer than {MAX_CHARS} characters"),
        }
    }
}

impl std::error::Error for NameError {}

/// The one rule every user-supplied name obeys.
///
/// Length is counted in **characters, not bytes** — a 64-byte limit is 64
/// letters in English and 21 in Japanese, which is not a limit, it is a
/// different product in each language.
///
/// Nothing else is enforced. Names are not normalised, not case-folded, not
/// stripped of bidi controls: they are the person's, and the store is not the
/// place that decides what a name may look like.
pub fn validate_name(name: String, what: &'static str) -> Result<String, NameError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(NameError::Empty(what));
    }
    if trimmed.chars().count() > MAX_CHARS {
        return Err(NameError::TooLong(what));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests;
