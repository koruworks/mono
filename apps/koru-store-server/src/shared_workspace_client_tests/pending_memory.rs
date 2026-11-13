// SPDX-License-Identifier: MPL-2.0

//! Fixture-owned revision storage. Ordinary client tests exercise the real
//! immutable writer without writing an app outbox; ignored native proofs opt
//! into DiskFs separately.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use koru_workspace::store::revisions::{Entry, RevisionFs, RevisionFsFactory};

#[derive(Default)]
pub(super) struct Memory {
    files: BTreeMap<PathBuf, Vec<u8>>,
    dirs: BTreeSet<PathBuf>,
}

pub(super) fn factory(memory: Arc<Mutex<Memory>>) -> RevisionFsFactory {
    Arc::new(move || Box::new(Fs(memory.clone())))
}

struct Fs(Arc<Mutex<Memory>>);

fn missing(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, path.display().to_string())
}

impl RevisionFs for Fs {
    fn create_dir(&mut self, path: &Path) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        memory.dirs.extend(path.ancestors().map(Path::to_owned));
        Ok(())
    }
    fn write_file(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        if !path
            .parent()
            .is_some_and(|parent| memory.dirs.contains(parent))
        {
            return Err(missing(path));
        }
        memory.files.insert(path.to_owned(), bytes.to_vec());
        Ok(())
    }
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.publish(from, to)
    }
    fn publish(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        if memory.files.contains_key(to) || memory.dirs.contains(to) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "immutable name collision",
            ));
        }
        if let Some(bytes) = memory.files.remove(from) {
            memory.files.insert(to.to_owned(), bytes);
            return Ok(());
        }
        if !memory.dirs.contains(from) {
            return Err(missing(from));
        }
        let files: Vec<_> = memory
            .files
            .keys()
            .filter(|path| path.starts_with(from))
            .cloned()
            .collect();
        let dirs: Vec<_> = memory
            .dirs
            .iter()
            .filter(|path| path.starts_with(from))
            .cloned()
            .collect();
        for path in files {
            let bytes = memory.files.remove(&path).unwrap();
            memory
                .files
                .insert(to.join(path.strip_prefix(from).unwrap()), bytes);
        }
        for path in dirs {
            memory.dirs.remove(&path);
            memory
                .dirs
                .insert(to.join(path.strip_prefix(from).unwrap()));
        }
        Ok(())
    }
    fn sync_file(&mut self, path: &Path) -> io::Result<()> {
        self.0
            .lock()
            .unwrap()
            .files
            .contains_key(path)
            .then_some(())
            .ok_or_else(|| missing(path))
    }
    fn sync_directory(&mut self, path: &Path) -> io::Result<()> {
        self.0
            .lock()
            .unwrap()
            .dirs
            .contains(path)
            .then_some(())
            .ok_or_else(|| missing(path))
    }
    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        self.0
            .lock()
            .unwrap()
            .files
            .remove(path)
            .map(|_| ())
            .ok_or_else(|| missing(path))
    }
    fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        if memory.files.keys().any(|file| file.starts_with(path))
            || memory
                .dirs
                .iter()
                .any(|dir| dir != path && dir.starts_with(path))
        {
            return Err(io::Error::other("directory is not empty"));
        }
        memory
            .dirs
            .remove(path)
            .then_some(())
            .ok_or_else(|| missing(path))
    }
    fn read_file(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.0
            .lock()
            .unwrap()
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| missing(path))
    }
    fn list(&self, path: &Path) -> io::Result<Vec<Entry>> {
        let memory = self.0.lock().unwrap();
        Ok(memory
            .files
            .keys()
            .map(|path| (path, false))
            .chain(memory.dirs.iter().map(|path| (path, true)))
            .filter(|(entry, _)| entry.parent() == Some(path))
            .filter_map(|(entry, is_dir)| {
                Some(Entry {
                    name: entry.file_name()?.to_string_lossy().into_owned(),
                    is_dir,
                })
            })
            .collect())
    }
}
