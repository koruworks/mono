// SPDX-License-Identifier: MPL-2.0

//! The few things the app store asks of a disk, so its rules can be tested
//! without one.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A lock that is let go when this is dropped.
pub type Held = Box<dyn Send>;

/// How a folder is moved to the Recycle Bin. The Shell does it on Windows,
/// and the Shell is the app's to call, not this crate's.
pub type Recycle = fn(&Path) -> io::Result<()>;

pub trait Disk: Send + Sync {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// What is directly inside `dir`: each name, and whether it is a folder.
    fn list(&self, dir: &Path) -> io::Result<Vec<(String, bool)>>;
    /// Write a file that is not there yet, with the folders above it.
    fn write_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    /// Put `bytes` at `path` in one step: a reader sees what was there
    /// before or what is there after, and never a part of either.
    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn remove_dir(&self, dir: &Path) -> io::Result<()>;
    /// Move a folder to the Recycle Bin, where it can be brought back from.
    fn recycle(&self, dir: &Path) -> io::Result<()>;
    /// Take the lock at `path` if nobody holds it. `None` when somebody does.
    fn lock(&self, path: &Path) -> io::Result<Option<Held>>;
    /// Where `path` really is, links followed: what a reader compares with
    /// the folder it meant to stay inside.
    fn canonical(&self, path: &Path) -> io::Result<PathBuf>;
}

// ------------------------------------------------------------- a real disk

pub struct FsDisk {
    recycle: Recycle,
}

impl FsDisk {
    pub fn new(recycle: Recycle) -> Self {
        Self { recycle }
    }
}

struct FileLock(std::fs::File);

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

impl Disk for FsDisk {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<(String, bool)>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            // A name that is not Unicode is nobody's app and nobody's file.
            if let Ok(name) = entry.file_name().into_string() {
                out.push((name, entry.file_type()?.is_dir()));
            }
        }
        out.sort();
        Ok(out)
    }

    fn write_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(".part");
        let part = path.with_file_name(name);
        let mut file = std::fs::File::create(&part)?;
        file.write_all(bytes)?;
        // On the disk before it is given the name: a crash after the rename
        // must not leave the name on an empty file.
        file.sync_all()?;
        drop(file);
        // One step on every system Koru runs on: `rename` replaces.
        std::fs::rename(&part, path)
    }

    fn remove_dir(&self, dir: &Path) -> io::Result<()> {
        std::fs::remove_dir_all(dir)
    }

    fn recycle(&self, dir: &Path) -> io::Result<()> {
        (self.recycle)(dir)
    }

    fn lock(&self, path: &Path) -> io::Result<Option<Held>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(Some(Box::new(FileLock(file)))),
            Err(error) if error.kind() == fs2::lock_contended_error().kind() => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn canonical(&self, path: &Path) -> io::Result<PathBuf> {
        path.canonicalize()
    }
}

// ------------------------------------------------------- a disk in memory

/// A disk held in memory, for the tests of everything that keeps apps.
/// Clones share it, as two windows share a real one.
#[derive(Clone, Default)]
pub struct MemoryDisk(Arc<Mutex<Memory>>);

#[derive(Default)]
struct Memory {
    files: BTreeMap<PathBuf, Vec<u8>>,
    locked: BTreeSet<PathBuf>,
    recycled: Vec<PathBuf>,
    /// Fail the write that would be this many from now, as a disk that fills
    /// or a process that ends does.
    fail_in: Option<usize>,
}

struct MemoryLock(Arc<Mutex<Memory>>, PathBuf);

impl Drop for MemoryLock {
    fn drop(&mut self) {
        if let Ok(mut memory) = self.0.lock() {
            memory.locked.remove(&self.1);
        }
    }
}

impl MemoryDisk {
    pub fn new() -> Self {
        Self::default()
    }

    /// Put a file there, as something other than the store would.
    pub fn put(&self, path: impl Into<PathBuf>, bytes: impl Into<Vec<u8>>) {
        self.0
            .lock()
            .unwrap()
            .files
            .insert(path.into(), bytes.into());
    }

    pub fn has(&self, path: &Path) -> bool {
        self.0.lock().unwrap().files.contains_key(path)
    }

    /// Every file, for a test that says what must be left.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.0.lock().unwrap().files.keys().cloned().collect()
    }

    /// The folders that went to the Recycle Bin.
    pub fn recycled(&self) -> Vec<PathBuf> {
        self.0.lock().unwrap().recycled.clone()
    }

    /// Let `writes` more writes happen, and fail the one after them.
    pub fn fail_after(&self, writes: usize) {
        self.0.lock().unwrap().fail_in = Some(writes);
    }

    fn writing(memory: &mut Memory) -> io::Result<()> {
        match &mut memory.fail_in {
            Some(0) => {
                memory.fail_in = None;
                Err(io::Error::other("the disk is full"))
            }
            Some(left) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

impl Disk for MemoryDisk {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let memory = self.0.lock().unwrap();
        memory
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<(String, bool)>> {
        let memory = self.0.lock().unwrap();
        let mut out = BTreeMap::new();
        for path in memory.files.keys() {
            let Ok(rest) = path.strip_prefix(dir) else {
                continue;
            };
            let mut parts = rest.components();
            if let Some(first) = parts.next() {
                let name = first.as_os_str().to_string_lossy().into_owned();
                let is_dir = parts.next().is_some();
                let entry = out.entry(name).or_insert(false);
                *entry |= is_dir;
            }
        }
        if out.is_empty() {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        Ok(out.into_iter().collect())
    }

    fn write_new(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        Self::writing(&mut memory)?;
        if memory.files.contains_key(path) {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        memory.files.insert(path.to_owned(), bytes.to_owned());
        Ok(())
    }

    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        Self::writing(&mut memory)?;
        memory.files.insert(path.to_owned(), bytes.to_owned());
        Ok(())
    }

    fn remove_dir(&self, dir: &Path) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        memory.files.retain(|path, _| !path.starts_with(dir));
        Ok(())
    }

    fn recycle(&self, dir: &Path) -> io::Result<()> {
        let mut memory = self.0.lock().unwrap();
        if memory.locked.iter().any(|lock| lock.starts_with(dir)) {
            return Err(io::Error::other("a file in the folder is open"));
        }
        memory.files.retain(|path, _| !path.starts_with(dir));
        memory.recycled.push(dir.to_owned());
        Ok(())
    }

    fn lock(&self, path: &Path) -> io::Result<Option<Held>> {
        let mut memory = self.0.lock().unwrap();
        if !memory.locked.insert(path.to_owned()) {
            return Ok(None);
        }
        Ok(Some(Box::new(MemoryLock(self.0.clone(), path.to_owned()))))
    }

    fn canonical(&self, path: &Path) -> io::Result<PathBuf> {
        let memory = self.0.lock().unwrap();
        if memory.files.keys().any(|file| file.starts_with(path)) {
            Ok(path.to_owned())
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    }
}

#[cfg(test)]
mod tests;
