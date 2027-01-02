// SPDX-License-Identifier: MPL-2.0

//! The rules of an app's folder: what is listed, what a save is, and what
//! is refused.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::disk::{Disk, FsDisk, Held, Recycle};
use crate::{
    AppId, AppRecord, CAPABILITIES, ENTRY, FORMAT, Files, ICON_PREFIX, KEPT_VERSIONS,
    LAST_WORKSPACE, MANIFEST_FILE, MAX_APP_BYTES, MAX_FILES, MAX_NAME_CHARS, RECORD_FILE,
};

const VERSIONS: &str = "versions";
const LOCK: &str = "lock";
/// A save holds the lock for a few writes. Anything still holding it after
/// this long is not a save that is about to finish.
const LOCK_TRIES: u32 = 40;
const LOCK_WAIT: Duration = Duration::from_millis(5);

/// An app as it is kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: AppId,
    pub record: AppRecord,
}

/// One folder under the apps of a profile.
#[derive(Clone, Debug, PartialEq)]
pub enum Listed {
    App(Entry),
    /// Written by a newer Koru than this one. It is shown, so that nobody
    /// thinks it is gone; it is not opened and it is never written to.
    Newer {
        id: AppId,
        name: Option<String>,
    },
    /// A folder whose record cannot be read. It is shown so it can be
    /// deleted, and it does not hide the apps beside it.
    Broken {
        id: AppId,
    },
}

impl Listed {
    pub fn id(&self) -> &AppId {
        match self {
            Self::App(entry) => &entry.id,
            Self::Newer { id, .. } | Self::Broken { id } => id,
        }
    }

    /// What it is called, where that can be read.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::App(entry) => Some(&entry.record.name),
            Self::Newer { name, .. } => name.as_deref(),
            Self::Broken { .. } => None,
        }
    }
}

/// A new app.
#[derive(Clone, Debug)]
pub struct Draft {
    pub name: String,
    pub icon: String,
    pub color: String,
    pub files: Files,
}

/// What a save changes. Whatever is `None` stays as it was.
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub name: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub files: Option<Files>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// There is no such app: it was deleted, here or in another window.
    Missing,
    Exists,
    /// A newer Koru wrote it.
    Newer,
    Broken,
    /// The app has changed since the revision this save started from.
    Stale {
        current: u64,
    },
    /// Somebody else is saving it.
    Busy,
    TooLarge {
        bytes: usize,
    },
    TooManyFiles,
    /// A file an app may not have, by its path.
    BadFile(String),
    /// There is no `frond.js`.
    NoEntry,
    BadName,
    BadIcon,
    BadColor,
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("there is no such app"),
            Self::Exists => f.write_str("there is already an app in that folder"),
            Self::Newer => f.write_str("the app was made by a newer Koru"),
            Self::Broken => f.write_str("the app's record cannot be read"),
            Self::Stale { current } => {
                write!(f, "the app has changed: it is at revision {current}")
            }
            Self::Busy => f.write_str("the app is being saved by another window"),
            Self::TooLarge { bytes } => write!(
                f,
                "the app's files add up to {bytes} bytes, and the most is {MAX_APP_BYTES}"
            ),
            Self::TooManyFiles => write!(f, "an app may have {MAX_FILES} files"),
            Self::BadFile(path) => write!(
                f,
                "{path}: an app's files are .js scripts and locales/<tag>.json, named with \
                 letters, digits, dots, dashes and underscores"
            ),
            Self::NoEntry => write!(f, "there is no {ENTRY}"),
            Self::BadName => write!(f, "a name is 1 to {MAX_NAME_CHARS} characters on one line"),
            Self::BadIcon => f.write_str("an icon is the name of one of Koru's icons"),
            Self::BadColor => f.write_str("a color is written #RRGGBB"),
            Self::Io(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// The apps of one profile.
#[derive(Clone)]
pub struct AppStore {
    disk: Arc<dyn Disk>,
    root: PathBuf,
}

impl AppStore {
    /// `root` is the folder the apps' folders are in: `<root>/apps/<profile>`.
    pub fn new(disk: Arc<dyn Disk>, root: impl Into<PathBuf>) -> Self {
        Self {
            disk,
            root: root.into(),
        }
    }

    pub fn on_disk(root: impl Into<PathBuf>, recycle: Recycle) -> Self {
        Self::new(Arc::new(FsDisk::new(recycle)), root)
    }

    pub fn disk(&self) -> &Arc<dyn Disk> {
        &self.disk
    }

    pub fn dir(&self, id: &AppId) -> PathBuf {
        self.root.join(id.as_str())
    }

    /// The folder one version's files are in. Nothing in it changes once the
    /// record names it.
    pub fn version_dir(&self, id: &AppId, version: u64) -> PathBuf {
        self.dir(id).join(VERSIONS).join(version.to_string())
    }

    fn record_path(&self, id: &AppId) -> PathBuf {
        self.dir(id).join(RECORD_FILE)
    }

    // ------------------------------------------- a window of the app's own

    /// The workspace the app was last opened with in a window of its own:
    /// what its pin on the taskbar opens. `None` when it never was, or the
    /// file holds something that is not an id.
    pub fn last_workspace(&self, id: &AppId) -> Option<String> {
        let raw = self.disk.read(&self.dir(id).join(LAST_WORKSPACE)).ok()?;
        let text = std::str::from_utf8(&raw).ok()?.trim();
        is_workspace(text).then(|| text.to_owned())
    }

    /// Keep `workspace` as the one the app's pin opens.
    ///
    /// **Only for an app that is there.** A window of a deleted app is still
    /// open when its folder goes to the Recycle Bin, and a write from it
    /// would make the folder again with nothing in it but this.
    pub fn set_last_workspace(&self, id: &AppId, workspace: &str) -> Result<(), StoreError> {
        if !is_workspace(workspace) {
            return Err(StoreError::Io("not a workspace's id".to_owned()));
        }
        if self.look(id).is_none() {
            return Err(StoreError::Missing);
        }
        if self.last_workspace(id).as_deref() == Some(workspace) {
            return Ok(());
        }
        Ok(self
            .disk
            .replace(&self.dir(id).join(LAST_WORKSPACE), workspace.as_bytes())?)
    }

    /// Where the taskbar's picture of the app is kept. `look` says what the
    /// picture shows, so another icon or color is another file: Windows
    /// remembers a picture by its path, and a pin made earlier still names
    /// the file it was made with.
    pub fn icon_path(&self, id: &AppId, look: &str) -> Option<PathBuf> {
        let named = !look.is_empty()
            && look.len() <= 32
            && look.bytes().all(|byte| byte.is_ascii_hexdigit());
        named.then(|| self.dir(id).join(format!("{ICON_PREFIX}{look}.ico")))
    }

    /// Whether the picture for `look` was written already.
    pub fn has_icon(&self, id: &AppId, look: &str) -> bool {
        self.icon_path(id, look)
            .is_some_and(|path| self.disk.read(&path).is_ok())
    }

    /// Write the picture for `look`, once. Returns where it is.
    pub fn put_icon(&self, id: &AppId, look: &str, bytes: &[u8]) -> Result<PathBuf, StoreError> {
        let path = self
            .icon_path(id, look)
            .ok_or_else(|| StoreError::Io("not a picture's name".to_owned()))?;
        if self.look(id).is_none() {
            return Err(StoreError::Missing);
        }
        match self.disk.write_new(&path, bytes) {
            Ok(()) => Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(path),
            Err(error) => Err(error.into()),
        }
    }

    // ------------------------------------------------------------ reading

    /// Every app of the profile, by name. A folder that is not an app's is
    /// not listed; one that is and cannot be read still is.
    pub fn list(&self) -> Vec<Listed> {
        let mut out: Vec<Listed> = self
            .disk
            .list(&self.root)
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, is_dir)| *is_dir)
            .filter_map(|(name, _)| AppId::parse(&name))
            .filter_map(|id| self.look(&id))
            .collect();
        out.sort_by_cached_key(|listed| {
            (
                // The ones with no name go last, together.
                listed.name().is_none(),
                listed.name().map(str::to_lowercase),
                listed.id().clone(),
            )
        });
        out
    }

    /// `None` for a folder with no record: what a create that never finished
    /// leaves, and nothing anybody made.
    fn look(&self, id: &AppId) -> Option<Listed> {
        let raw = match self.disk.read(&self.record_path(id)) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => return Some(Listed::Broken { id: id.clone() }),
        };
        Some(match parse(&raw) {
            Parsed::Ours(record) => Listed::App(Entry {
                id: id.clone(),
                record,
            }),
            Parsed::Newer(name) => Listed::Newer {
                id: id.clone(),
                name,
            },
            Parsed::Broken => Listed::Broken { id: id.clone() },
        })
    }

    pub fn read(&self, id: &AppId) -> Result<Entry, StoreError> {
        match self.look(id) {
            Some(Listed::App(entry)) => Ok(entry),
            Some(Listed::Newer { .. }) => Err(StoreError::Newer),
            Some(Listed::Broken { .. }) => Err(StoreError::Broken),
            None => Err(StoreError::Missing),
        }
    }

    /// The files of one version, without the manifest Koru wrote beside
    /// them: what a save was given.
    pub fn files(&self, id: &AppId, version: u64) -> Result<Files, StoreError> {
        let dir = self.version_dir(id, version);
        let mut files = Files::new();
        match self.walk(&dir, "", 0, &mut files) {
            // Pruned, or never written.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StoreError::Missing);
            }
            other => other?,
        }
        files.remove(MANIFEST_FILE);
        if files.is_empty() {
            return Err(StoreError::Missing);
        }
        Ok(files)
    }

    fn walk(&self, dir: &Path, prefix: &str, depth: usize, out: &mut Files) -> io::Result<()> {
        for (name, is_dir) in self.disk.list(dir)? {
            let path = format!("{prefix}{name}");
            if is_dir {
                if depth < MAX_DEPTH {
                    self.walk(&dir.join(&name), &format!("{path}/"), depth + 1, out)?;
                }
            } else {
                out.insert(path, self.disk.read(&dir.join(&name))?);
            }
        }
        Ok(())
    }

    /// The versions that are kept, oldest first. The last is the newest
    /// written, which is the one in use unless a save stopped half way.
    pub fn versions(&self, id: &AppId) -> Vec<u64> {
        let mut out: Vec<u64> = self
            .disk
            .list(&self.dir(id).join(VERSIONS))
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, is_dir)| *is_dir)
            .filter_map(|(name, _)| name.parse().ok())
            .collect();
        out.sort_unstable();
        out
    }

    // ------------------------------------------------------------ writing

    fn lock(&self, id: &AppId) -> Result<Held, StoreError> {
        let path = self.dir(id).join(LOCK);
        for attempt in 0..LOCK_TRIES {
            if let Some(held) = self.disk.lock(&path)? {
                return Ok(held);
            }
            if attempt + 1 < LOCK_TRIES {
                std::thread::sleep(LOCK_WAIT);
            }
        }
        Err(StoreError::Busy)
    }

    /// Write one version's files and the manifest the script engine reads.
    /// A half-written folder is taken away again: the record never named it.
    fn write_version(
        &self,
        id: &AppId,
        version: u64,
        name: &str,
        files: &Files,
    ) -> Result<(), StoreError> {
        let dir = self.version_dir(id, version);
        let written = (|| {
            for (path, bytes) in files {
                self.disk.write_new(&dir.join(path), bytes)?;
            }
            self.disk
                .write_new(&dir.join(MANIFEST_FILE), &manifest(id, name, version))
        })();
        if let Err(error) = written {
            let _ = self.disk.remove_dir(&dir);
            return Err(error.into());
        }
        Ok(())
    }

    fn put_record(&self, id: &AppId, record: &AppRecord) -> Result<(), StoreError> {
        let mut bytes =
            serde_json::to_vec_pretty(record).map_err(|error| StoreError::Io(error.to_string()))?;
        bytes.push(b'\n');
        Ok(self.disk.replace(&self.record_path(id), &bytes)?)
    }

    /// Make an app in a folder nobody has.
    pub fn create(&self, id: &AppId, draft: Draft, now_ms: u64) -> Result<Entry, StoreError> {
        let name = checked_name(&draft.name)?;
        check_icon(&draft.icon)?;
        check_color(&draft.color)?;
        check_files(&draft.files)?;
        let _held = self.lock(id)?;
        if self.look(id).is_some() {
            return Err(StoreError::Exists);
        }
        // Over whatever a create that never finished left here.
        let version = self.versions(id).last().copied().unwrap_or(0) + 1;
        self.write_version(id, version, &name, &draft.files)?;
        let record = AppRecord {
            format: FORMAT,
            revision: 1,
            version,
            name,
            icon: draft.icon,
            color: draft.color,
            created_ms: now_ms,
            changed_ms: now_ms,
            later: Default::default(),
        };
        self.put_record(id, &record)?;
        Ok(Entry {
            id: id.clone(),
            record,
        })
    }

    /// Change an app that is still at `base_revision`. Everything in
    /// `change` is there afterwards, or nothing is.
    pub fn save(
        &self,
        id: &AppId,
        base_revision: u64,
        change: Change,
        now_ms: u64,
    ) -> Result<Entry, StoreError> {
        let name = change.name.as_deref().map(checked_name).transpose()?;
        if let Some(icon) = &change.icon {
            check_icon(icon)?;
        }
        if let Some(color) = &change.color {
            check_color(color)?;
        }
        if let Some(files) = &change.files {
            check_files(files)?;
        }
        let _held = self.lock(id)?;
        // Read again under the lock: what this window last saw is not what
        // counts.
        let mut record = self.read(id)?.record;
        if record.revision != base_revision {
            return Err(StoreError::Stale {
                current: record.revision,
            });
        }
        if let Some(name) = name {
            record.name = name;
        }
        if let Some(icon) = change.icon {
            record.icon = icon;
        }
        if let Some(color) = change.color {
            record.color = color;
        }
        if let Some(files) = &change.files {
            // Past every folder there is, and not only the one in use: a
            // save that stopped half way may have left the next number.
            let newest = self.versions(id).last().copied().unwrap_or(0);
            let version = newest.max(record.version) + 1;
            self.write_version(id, version, &record.name, files)?;
            record.version = version;
        }
        record.revision += 1;
        record.changed_ms = now_ms;
        self.put_record(id, &record)?;
        if change.files.is_some() {
            self.prune(id, record.version);
        }
        Ok(Entry {
            id: id.clone(),
            record,
        })
    }

    /// Keep the version in use and the [`KEPT_VERSIONS`] before it. What
    /// cannot be removed now is tried again at the next save.
    fn prune(&self, id: &AppId, current: u64) {
        let versions = self.versions(id);
        let kept = versions.len().saturating_sub(KEPT_VERSIONS + 1);
        for version in &versions[..kept] {
            if *version != current {
                let _ = self.disk.remove_dir(&self.version_dir(id, *version));
            }
        }
    }

    /// A second app with the files, icon and color of the first, under a
    /// name the caller chose.
    pub fn duplicate(
        &self,
        from: &AppId,
        to: &AppId,
        name: &str,
        now_ms: u64,
    ) -> Result<Entry, StoreError> {
        let source = self.read(from)?;
        let files = self.files(from, source.record.version)?;
        self.create(
            to,
            Draft {
                name: name.to_owned(),
                icon: source.record.icon,
                color: source.record.color,
                files,
            },
            now_ms,
        )
    }

    /// Move an app's folder to the Recycle Bin. An app this build cannot
    /// read can still be deleted: it is the one thing to do with it.
    pub fn remove(&self, id: &AppId) -> Result<(), StoreError> {
        if self.look(id).is_none() {
            return Err(StoreError::Missing);
        }
        // Taken to find out that nobody is in the middle of a save, and let
        // go before the move: Windows does not move a folder that has an
        // open file in it.
        drop(self.lock(id)?);
        Ok(self.disk.recycle(&self.dir(id))?)
    }
}

/// A workspace's id as Koru writes one: letters and digits of a UUID. What
/// is read back is put on a command line, so nothing else is let through.
fn is_workspace(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

// ------------------------------------------------------------ the record

enum Parsed {
    Ours(AppRecord),
    Newer(Option<String>),
    Broken,
}

fn parse(raw: &[u8]) -> Parsed {
    // Editors on Windows still write one.
    let raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
    // The number is read on its own, so a newer record is known for what it
    // is and not called broken for a field this build has never heard of.
    let Ok(loose) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return Parsed::Broken;
    };
    let Some(format) = loose.get("format").and_then(serde_json::Value::as_u64) else {
        return Parsed::Broken;
    };
    if format > FORMAT {
        let name = loose.get("name").and_then(serde_json::Value::as_str);
        return Parsed::Newer(name.and_then(|name| checked_name(name).ok()));
    }
    match serde_json::from_slice::<AppRecord>(raw) {
        Ok(record)
            if record.format == FORMAT
                && record.revision > 0
                && record.version > 0
                && checked_name(&record.name).is_ok_and(|name| name == record.name) =>
        {
            Parsed::Ours(record)
        }
        _ => Parsed::Broken,
    }
}

/// The manifest of one version. The script engine holds it to its own rules
/// when it reads it; a test in the app holds the two to each other.
///
/// Public for whoever tries an app before it is kept: it is tried with the
/// manifest it would be kept with.
pub fn manifest(id: &AppId, name: &str, version: u64) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "manifest_version": 1,
        "id": id.as_str(),
        "name": name,
        "version": version.to_string(),
        "entry": ENTRY,
        "capabilities": CAPABILITIES,
    }))
    .unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

// -------------------------------------------------------- what is allowed

const MAX_DEPTH: usize = 4;

/// The name as it is kept: without the space around it.
pub(crate) fn checked_name(name: &str) -> Result<String, StoreError> {
    let name = name.trim();
    let ok = !name.is_empty()
        && name.chars().count() <= MAX_NAME_CHARS
        && !name.chars().any(char::is_control);
    if ok {
        Ok(name.to_owned())
    } else {
        Err(StoreError::BadName)
    }
}

fn check_icon(icon: &str) -> Result<(), StoreError> {
    let ok = (1..=48).contains(&icon.len())
        && icon
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if ok { Ok(()) } else { Err(StoreError::BadIcon) }
}

fn check_color(color: &str) -> Result<(), StoreError> {
    let ok = color.len() == 7
        && color.starts_with('#')
        && color[1..].chars().all(|c| c.is_ascii_hexdigit());
    if ok {
        Ok(())
    } else {
        Err(StoreError::BadColor)
    }
}

/// Names Windows keeps for itself, whatever comes after the dot.
const RESERVED: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Decided from the spelling alone, before anything is written: no way up,
/// no root, no drive, and only the two kinds of file the script engine reads.
fn is_app_file(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let spelled = parts.len() <= MAX_DEPTH
        && path.len() <= 120
        && parts.iter().all(|part| {
            let stem = part.split('.').next().unwrap_or_default();
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
                && !RESERVED.contains(&stem.to_ascii_lowercase().as_str())
        });
    let locale = parts.len() == 2 && parts[0] == "locales" && path.ends_with(".json");
    spelled && (path.ends_with(".js") || locale)
}

pub(crate) fn check_files(files: &Files) -> Result<(), StoreError> {
    if files.len() > MAX_FILES {
        return Err(StoreError::TooManyFiles);
    }
    let mut seen = BTreeSet::new();
    for path in files.keys() {
        // Two names that differ only by case are one file on Windows.
        if !is_app_file(path) || !seen.insert(path.to_ascii_lowercase()) {
            return Err(StoreError::BadFile(path.clone()));
        }
    }
    if !files.contains_key(ENTRY) {
        return Err(StoreError::NoEntry);
    }
    let bytes = files.values().map(Vec::len).sum();
    if bytes > MAX_APP_BYTES {
        return Err(StoreError::TooLarge { bytes });
    }
    Ok(())
}
