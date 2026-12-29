// SPDX-License-Identifier: MPL-2.0

//! What went wrong with a Frond, as a stable code and two kinds of detail.
//!
//! **The two are kept apart because one of them may be logged and the other
//! may not.** `code` and `at` are ours: a fixed word and a place in a file.
//! `detail` can hold the text of a JavaScript exception, which can hold a
//! document's title, so it reaches the screen and the clipboard and never a
//! log. `Debug` leaves it out for the same reason: `?error` in a log line is
//! how it would get there by accident.

use std::fmt;

/// Every way a Frond is refused or stopped. The words are the contract an
/// author and `--frond-check` read, so they are never reworded.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Code {
    /// The folder, or a file it names, is not there or cannot be read.
    SourceUnreadable,
    /// A file resolves outside the Frond's own folder.
    PathEscape,
    /// The folder holds more code than a Frond may.
    BundleTooLarge,
    ManifestInvalid,
    ManifestVersionUnsupported,
    /// A module could not be parsed, or an import names nothing here.
    ScriptInvalid,
    /// A required export is missing or is not a function.
    ExportMissing,
    /// The script threw.
    ScriptThrew,
    /// The script ran past its time.
    TimedOut,
    OutOfMemory,
    CapabilityNotDeclared,
    /// `render` asked for something to be done. It only says what to show.
    CommandInRender,
    /// One call asked for more than it may.
    TooManyCommands,
    /// `render` returned something that is not a Frond tree.
    TreeInvalid,
    /// `render` returned a tree past one of the bounds.
    TreeTooLarge,
    /// A `HostSlot` was given a pair of settings, or one, that its part of
    /// Koru does not take.
    InvalidSlotProps,
    /// The engine itself could not be started.
    EngineUnavailable,
}

impl Code {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SourceUnreadable => "source_unreadable",
            Self::PathEscape => "path_escape",
            Self::BundleTooLarge => "bundle_too_large",
            Self::ManifestInvalid => "manifest_invalid",
            Self::ManifestVersionUnsupported => "manifest_version_unsupported",
            Self::ScriptInvalid => "script_invalid",
            Self::ExportMissing => "export_missing",
            Self::ScriptThrew => "script_threw",
            Self::TimedOut => "timed_out",
            Self::OutOfMemory => "out_of_memory",
            Self::CapabilityNotDeclared => "capability_not_declared",
            Self::CommandInRender => "command_in_render",
            Self::TooManyCommands => "too_many_commands",
            Self::TreeInvalid => "tree_invalid",
            Self::TreeTooLarge => "tree_too_large",
            Self::InvalidSlotProps => "invalid_slot_props",
            Self::EngineUnavailable => "engine_unavailable",
        }
    }

    /// Whether the engine this happened in may hold half-finished state. It
    /// was cut off in the middle of a call, so it is replaced, not reused.
    pub const fn poisons_the_engine(self) -> bool {
        matches!(self, Self::TimedOut | Self::OutOfMemory)
    }
}

/// A place in one of the Frond's own files. Lines and columns start at 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub file: String,
    pub line: u32,
    pub column: u32,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct FrondError {
    pub code: Code,
    /// For the person and for *Copy error*. **Never logged.**
    pub detail: String,
    pub at: Option<Place>,
}

impl FrondError {
    /// What a script threw can be any size, and it is drawn in a window: the
    /// first of it says as much.
    pub const MAX_DETAIL: usize = 2000;

    pub fn new(code: Code, detail: impl Into<String>) -> Self {
        let mut detail = detail.into();
        if detail.len() > Self::MAX_DETAIL {
            detail.truncate(detail.floor_char_boundary(Self::MAX_DETAIL));
            detail.push('…');
        }
        Self {
            code,
            detail,
            at: None,
        }
    }

    pub fn at(mut self, at: Option<Place>) -> Self {
        self.at = at;
        self
    }
}

impl fmt::Debug for FrondError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrondError")
            .field("code", &self.code.as_str())
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

/// The whole of it, for a screen, a terminal or the clipboard.
impl fmt::Display for FrondError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code.as_str())?;
        if let Some(at) = &self.at {
            write!(f, " ({at})")?;
        }
        if !self.detail.is_empty() {
            write!(f, ": {}", self.detail)?;
        }
        Ok(())
    }
}

impl std::error::Error for FrondError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_message_is_cut_between_characters() {
        let said = FrondError::new(Code::ScriptThrew, "é".repeat(5000)).detail;
        assert!(said.len() <= FrondError::MAX_DETAIL + '…'.len_utf8());
        assert!(said.ends_with('…'));
    }

    #[test]
    fn debug_never_carries_what_the_script_said() {
        let error =
            FrondError::new(Code::ScriptThrew, "no such page: Divorce papers").at(Some(Place {
                file: "frond.js".into(),
                line: 3,
                column: 7,
            }));
        assert!(!format!("{error:?}").contains("Divorce"));
        assert_eq!(
            error.to_string(),
            "script_threw (frond.js:3:7): no such page: Divorce papers"
        );
    }
}
