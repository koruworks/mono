// SPDX-License-Identifier: MPL-2.0

//! **Moving one file or folder to the Recycle Bin.**
//!
//! Nothing is ever deleted outright: an item the Shell would remove rather
//! than recycle — a volume with no Recycle Bin, an item too large for it — is
//! refused before it is touched. Whatever was moved can be restored from the
//! Recycle Bin.
//!
//! This is the Shell's part and nothing else. Who may delete what, and
//! whether the thing moved was the thing meant, is the caller's to settle:
//! an external folder's item (`koru-api-gateway`) holds handles round this
//! call to know, and an app's folder (`koru-apps`) is Koru's own.
//!
//! Windows only, for now. Anywhere else the answer is
//! [`RecycleError::Unavailable`] and the item stays where it is.

use std::path::Path;

#[cfg(windows)]
mod shell;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecycleError {
    /// There is nothing at that path. The Shell's own words.
    Missing(String),
    /// The Shell was going to delete it outright, and was stopped. It is
    /// where it was.
    Refused,
    /// The Shell said it was done, and nothing is in the Recycle Bin.
    NotMoved,
    /// The thread that asked the Shell ended without an answer.
    NoAnswer,
    /// This system has no Recycle Bin this code knows how to use.
    Unavailable,
    /// Anything else the Shell said.
    Shell(String),
}

impl std::fmt::Display for RecycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(detail) | Self::Shell(detail) => f.write_str(detail),
            Self::Refused => f.write_str(
                "this item cannot be moved to the Recycle Bin from here, and was not deleted",
            ),
            Self::NotMoved => f.write_str("the item could not be moved to the Recycle Bin"),
            Self::NoAnswer => f.write_str("the Recycle Bin did not answer"),
            Self::Unavailable => f.write_str("there is no Recycle Bin to move it to here"),
        }
    }
}

impl std::error::Error for RecycleError {}

/// Whether [`recycle`] can do anything on this system. Where it cannot, a
/// delete that means "to the Recycle Bin" is not offered.
pub const AVAILABLE: bool = cfg!(windows);

/// Move the item at `path` to the Recycle Bin, or leave it where it is.
///
/// On Windows this runs on a thread of its own and waits for it: the Shell
/// wants a single-threaded apartment, and the caller's thread is not this
/// code's to initialise.
pub fn recycle(path: &Path) -> Result<(), RecycleError> {
    #[cfg(windows)]
    {
        shell::recycle(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err(RecycleError::Unavailable)
    }
}
