// SPDX-License-Identifier: MPL-2.0

//! The same in-memory filesystem used by revision interleaving tests and
//! dependency-level capture fixtures. No method can reach a native filesystem.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use super::{Entry, RevisionFs};

/// A filesystem as a map, with the semantics the disk machines rely on: a
/// parent must exist to write into, a directory must be empty to remove, a
/// rename moves a whole subtree atomically.
#[derive(Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct MemFs {
    pub(super) dirs: BTreeSet<PathBuf>,
    pub(super) files: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) sync_failure: Option<PathBuf>,
}

fn not_found(what: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, what.display().to_string())
}

impl MemFs {
    pub fn fail_sync_at(&mut self, path: Option<PathBuf>) {
        self.sync_failure = path;
    }

    fn has_dir(&self, dir: &Path) -> bool {
        self.dirs.contains(dir)
    }

    fn dir_is_empty(&self, dir: &Path) -> bool {
        !self.files.keys().any(|f| f.starts_with(dir) && f != dir)
            && !self.dirs.iter().any(|d| d.starts_with(dir) && d != dir)
    }
}

impl RevisionFs for MemFs {
    fn publish(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if self.dirs.contains(to) || self.files.contains_key(to) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "immutable name collision",
            ));
        }
        self.rename(from, to)
    }

    fn sync_file(&mut self, path: &Path) -> io::Result<()> {
        if self.sync_failure.as_deref() == Some(path) {
            return Err(io::Error::other("injected flush failure"));
        }
        if self.files.contains_key(path) {
            Ok(())
        } else {
            Err(not_found(path))
        }
    }

    fn sync_directory(&mut self, path: &Path) -> io::Result<()> {
        if self.dirs.contains(path) {
            Ok(())
        } else {
            Err(not_found(path))
        }
    }
    fn create_dir(&mut self, dir: &Path) -> io::Result<()> {
        for ancestor in dir.ancestors() {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            self.dirs.insert(ancestor.to_path_buf());
        }
        Ok(())
    }

    fn write_file(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let parent = path.parent().unwrap_or(Path::new(""));
        if !parent.as_os_str().is_empty() && !self.has_dir(parent) {
            return Err(not_found(parent));
        }
        self.files.insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if let Some(bytes) = self.files.remove(from) {
            self.files.insert(to.to_path_buf(), bytes);
            return Ok(());
        }
        if !self.dirs.remove(from) {
            return Err(not_found(from));
        }
        self.dirs.insert(to.to_path_buf());
        let moved: Vec<PathBuf> = self
            .dirs
            .iter()
            .filter(|d| d.starts_with(from))
            .cloned()
            .collect();
        for dir in moved {
            self.dirs.remove(&dir);
            self.dirs.insert(to.join(dir.strip_prefix(from).unwrap()));
        }
        let files: Vec<(PathBuf, Vec<u8>)> = self
            .files
            .iter()
            .filter(|(f, _)| f.starts_with(from))
            .map(|(f, b)| (f.clone(), b.clone()))
            .collect();
        for (file, bytes) in files {
            self.files.remove(&file);
            self.files
                .insert(to.join(file.strip_prefix(from).unwrap()), bytes);
        }
        Ok(())
    }

    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        self.files
            .remove(path)
            .map(|_| ())
            .ok_or_else(|| not_found(path))
    }

    fn remove_dir(&mut self, dir: &Path) -> io::Result<()> {
        if !self.has_dir(dir) {
            return Err(not_found(dir));
        }
        assert!(self.dir_is_empty(dir), "remove_dir on a non-empty {dir:?}");
        self.dirs.remove(dir);
        Ok(())
    }

    fn read_file(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.files.get(path).cloned().ok_or_else(|| not_found(path))
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let mut out = Vec::new();
        for d in &self.dirs {
            if d.parent() == Some(dir) {
                out.push(Entry {
                    name: d.file_name().unwrap().to_string_lossy().into_owned(),
                    is_dir: true,
                });
            }
        }
        for f in self.files.keys() {
            if f.parent() == Some(dir) {
                out.push(Entry {
                    name: f.file_name().unwrap().to_string_lossy().into_owned(),
                    is_dir: false,
                });
            }
        }
        Ok(out)
    }
}
