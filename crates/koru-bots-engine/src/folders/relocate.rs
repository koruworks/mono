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

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;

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
pub fn move_all(from: &Path, to: &Path) -> io::Result<Vec<OsString>> {
    let entries = fs::read_dir(from)?.collect::<io::Result<Vec<_>>>()?;
    let mut moved = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry.file_name();
        if let Err(error) = move_one(&from.join(&name), &to.join(&name)) {
            // Best effort: the error the person sees is the first one.
            let _ = move_back(&moved, from, to);
            return Err(error);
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
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            if let Err(error) = copy_tree(from, to) {
                // The copy is incomplete: it goes, the original stays.
                let _ = remove_tree(to);
                return Err(error);
            }
            remove_tree(from)
        }
        Err(error) => Err(error),
    }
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
