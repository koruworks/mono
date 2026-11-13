// SPDX-License-Identifier: MPL-2.0

//! Shared access to the existing revision step-machine's memory filesystem.
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::store::revisions::{Entry, RevisionFs, RevisionFsFactory, tests::MemFs};

pub(crate) struct Root {
    path: PathBuf,
    fs: Arc<Mutex<MemFs>>,
}

impl Root {
    pub fn new() -> Self {
        Self {
            path: PathBuf::from("page-memory").join(koru_core::WorkspaceId::new().to_storage()),
            fs: Arc::new(Mutex::new(MemFs::default())),
        }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn fs(&self) -> Fs {
        Fs(self.fs.clone())
    }
    pub fn factory(&self) -> RevisionFsFactory {
        let fs = self.fs.clone();
        Arc::new(move || Box::new(Fs(fs.clone())))
    }
    pub fn exists(&self, path: &Path) -> bool {
        let fs = self.fs.lock().unwrap();
        fs.read_file(path).is_ok()
            || path.parent().is_some_and(|parent| {
                fs.list(parent)
                    .unwrap()
                    .iter()
                    .any(|entry| parent.join(&entry.name) == path)
            })
    }
}

pub(crate) struct Fs(Arc<Mutex<MemFs>>);
impl RevisionFs for Fs {
    fn create_dir(&mut self, path: &Path) -> io::Result<()> {
        self.0.lock().unwrap().create_dir(path)
    }
    fn write_file(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.0.lock().unwrap().write_file(path, bytes)
    }
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.0.lock().unwrap().rename(from, to)
    }
    fn publish(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        self.0.lock().unwrap().publish(from, to)
    }
    fn sync_file(&mut self, path: &Path) -> io::Result<()> {
        self.0.lock().unwrap().sync_file(path)
    }
    fn sync_directory(&mut self, path: &Path) -> io::Result<()> {
        self.0.lock().unwrap().sync_directory(path)
    }
    fn remove_file(&mut self, path: &Path) -> io::Result<()> {
        self.0.lock().unwrap().remove_file(path)
    }
    fn remove_dir(&mut self, path: &Path) -> io::Result<()> {
        self.0.lock().unwrap().remove_dir(path)
    }
    fn read_file(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.0.lock().unwrap().read_file(path)
    }
    fn list(&self, path: &Path) -> io::Result<Vec<Entry>> {
        self.0.lock().unwrap().list(path)
    }
}
