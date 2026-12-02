// SPDX-License-Identifier: MPL-2.0
//! **Moving a Bot's files to its new folder** (Steven, 2026-12-01: "add
//! support for moving bots to a new folder … once changed, everything else
//! moved and a new session handover happens").
//!
//! The rest of [`super`] only inspects and creates, and that stays true: this
//! is the one place Koru moves anything of a Bot's, and it is called only by
//! the gateway's *Move folder* command, off the engine's actor. Its rules are
//! the ones the person settled:
//!
//! - **Nothing is overwritten.** [`clashes`] names every entry the new folder
//!   already has; a move with any is refused before a file moves.
//! - **All or nothing.** [`move_all`] moves the old folder's entries one by
//!   one and, if one cannot move, puts back the ones that did.
//! - **Across drives too**: an entry that cannot be renamed onto another
//!   volume is copied, and the original removed only once the copy is whole.
//!   A link is never followed or copied: it refuses the move.
//! - **Past a busy folder** (2026-12-01: "I changed the root directory …
//!   and it doesn't work" — *Access is denied*): Windows refuses to rename
//!   a folder while a program holds it or anything in it. A refused rename
//!   is tried again for a moment, a scanner's hold being brief; a folder
//!   still refused moves entry by entry. What stays refused is named
//!   ([`Refused::in_use`]) so the person can close what holds it.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

/// How often, and how far apart, a refused rename is tried again.
const RENAME_TRIES: u32 = 5;
const RENAME_WAIT: Duration = Duration::from_millis(150);

/// **Why a move did not happen**, and the entry of the old folder it
/// stopped at. Nothing moved.
#[derive(Debug)]
pub struct Refused {
    pub error: io::Error,
    pub entry: OsString,
}

impl Refused {
    /// A program holds the entry, or something in it, open.
    pub fn in_use(&self) -> bool {
        busy(&self.error)
    }
}

/// **A program holds it**: *Access is denied*, or on Windows a sharing
/// violation (a file open without sharing) or a lock.
fn busy(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
        || error.kind() == io::ErrorKind::ResourceBusy
        || (cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)))
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.entry.to_string_lossy(), self.error)
    }
}

/// The names of `from`'s entries that `to` already holds, sorted.
pub fn clashes(from: &Path, to: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        if occupied(&to.join(&name))? {
            names.push(name.to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// **Move every entry of `from` into `to`**, or none: on a failure the
/// entries already moved go back. Returns the names moved, which
/// [`move_back`] takes to undo the move.
pub fn move_all(from: &Path, to: &Path) -> Result<Vec<OsString>, Refused> {
    let entries = fs::read_dir(from)
        .and_then(|entries| entries.collect::<io::Result<Vec<_>>>())
        .map_err(|error| Refused {
            error,
            entry: OsString::new(),
        })?;
    let mut moved = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry.file_name();
        if let Err(error) = move_one(&from.join(&name), &to.join(&name)) {
            // Best effort: the error the person sees is the first one.
            let _ = move_back(&moved, from, to);
            return Err(Refused { error, entry: name });
        }
        moved.push(name);
    }
    Ok(moved)
}

/// Put `names`, moved from `from` into `to`, back where they were.
pub fn move_back(names: &[OsString], from: &Path, to: &Path) -> io::Result<()> {
    let mut first = Ok(());
    for name in names.iter().rev() {
        if let Err(error) = move_one(&to.join(name), &from.join(name))
            && first.is_ok()
        {
            first = Err(error);
        }
    }
    first
}

/// **Koru's own files, when one folder holds the other** (Steven,
/// 2026-12-02: a Bot in `D:\projects\169\169.video` moved to
/// `D:\projects\169`). The person's files are already where the Bot will
/// work, or stay outside it on purpose, so none of them move: only the
/// handoff notes in `from`'s [`crate::handoff::FOLDER`] go to `to`'s, when
/// `from` has them and `to` has none. Returns whether they moved, which
/// [`move_handoffs_back`] takes to undo it.
pub fn move_handoffs(from: &Path, to: &Path) -> io::Result<bool> {
    let source = from.join(crate::handoff::FOLDER);
    let target = to.join(crate::handoff::FOLDER);
    if !source.is_dir() || occupied(&target)? {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    move_one(&source, &target)?;
    // The `.koru` the notes leave behind goes too, once nothing else is in it.
    if let Some(parent) = source.parent() {
        let _ = remove_if_empty(parent);
    }
    Ok(true)
}

/// Put handoff notes [`move_handoffs`] moved back where they were.
pub fn move_handoffs_back(from: &Path, to: &Path) -> io::Result<()> {
    let source = from.join(crate::handoff::FOLDER);
    if let Some(parent) = source.parent() {
        fs::create_dir_all(parent)?;
    }
    move_one(&to.join(crate::handoff::FOLDER), &source)
}

/// Remove `dir` if nothing is left in it; an occupied folder stays.
pub fn remove_if_empty(dir: &Path) -> io::Result<bool> {
    if fs::read_dir(dir)?.next().is_some() {
        return Ok(false);
    }
    fs::remove_dir(dir)?;
    Ok(true)
}

fn occupied(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// One entry, never onto anything: renamed where it can be, else copied
/// whole and only then removed.
fn move_one(from: &Path, to: &Path) -> io::Result<()> {
    if occupied(to)? {
        // An empty folder a move past a busy folder left behind is no
        // clash: a move back puts the entry where it was.
        if !empty_dir(to) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::remove_dir(to)?;
    }
    match rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            if let Err(error) = copy_tree(from, to) {
                // The copy is incomplete: it goes, the original stays.
                let _ = remove_tree(to);
                return Err(error);
            }
            remove_tree(from)
        }
        Err(error) if busy(&error) && from.is_dir() => move_contents(from, to),
        Err(error) => Err(error),
    }
}

/// A rename, tried again for a moment while it is refused: a scanner or an
/// indexer holds a file only briefly.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 1;
    loop {
        match fs::rename(from, to) {
            Err(error) if busy(&error) && tries < RENAME_TRIES => {
                tries += 1;
                std::thread::sleep(RENAME_WAIT);
            }
            result => return result,
        }
    }
}

/// **A folder Windows will not rename, moved entry by entry**: a new folder
/// of the same name, each entry into it, then the old one removed if
/// nothing holds it — an empty one left behind is harmless. All or nothing:
/// an entry that cannot move puts back those that did.
fn move_contents(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    let names = fs::read_dir(from)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    let mut moved: Vec<OsString> = Vec::with_capacity(names.len());
    for name in names {
        if let Err(error) = move_one(&from.join(&name), &to.join(&name)) {
            for back in moved.iter().rev() {
                let _ = move_one(&to.join(back), &from.join(back));
            }
            let _ = fs::remove_dir(to);
            return Err(error);
        }
        moved.push(name);
    }
    let _ = fs::remove_dir(from);
    Ok(())
}

fn empty_dir(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a link is not moved across drives",
        ));
    }
    if kind.is_dir() {
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let name = entry?.file_name();
            copy_tree(&from.join(&name), &to.join(&name))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ())
    }
}

fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
