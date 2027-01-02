// SPDX-License-Identifier: MPL-2.0

//! Where a Frond's files come from, and the wall around them.
//!
//! The whole folder is read once, into a [`Bundle`], and the engine runs from
//! that. Nothing a script does can reach a file afterwards: an `import` is
//! looked up in the bundle and nowhere else.
//!
//! **The containment check is here, not in the disk reader.** Every file is
//! resolved to its canonical path and refused unless that is under the
//! canonical folder, so a symlink or a junction pointing out is caught however
//! it is spelled, and a test can prove it without a disk.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::error::{Code, FrondError};
use crate::manifest::{self, Manifest};

/// Everything a Frond's folder may add up to.
pub const MAX_BUNDLE_BYTES: usize = 512 * 1024;
/// How many files are read, and how deep the folder is walked. A Frond is a
/// handful of files; these stop a wrong folder from being crawled.
const MAX_FILES: usize = 256;
const MAX_DEPTH: usize = 6;

/// A place a Frond's files can be read from.
pub trait FrondSource: Send {
    /// The canonical folder.
    fn root(&self) -> Result<PathBuf, FrondError>;
    /// Every file the Frond may use, relative to the folder and with `/`
    /// between parts: scripts, JSON, and links to either.
    fn list(&self) -> Result<Vec<String>, FrondError>;
    /// Where a listed file really is, links followed.
    fn resolve(&self, file: &str) -> Result<PathBuf, FrondError>;
    /// Read a resolved file, stopping one byte past `limit`.
    fn read(&self, resolved: &Path, limit: usize) -> Result<Vec<u8>, FrondError>;
}

/// One Frond, read whole.
#[derive(Clone, Debug)]
pub struct Bundle {
    pub manifest: Manifest,
    /// Scripts by relative path.
    pub scripts: BTreeMap<String, String>,
    /// `locales/<tag>.json`, by tag.
    pub locales: BTreeMap<String, BTreeMap<String, String>>,
    /// What the files held, for noticing that they changed.
    pub digest: blake3::Hash,
}

fn is_ours(file: &str) -> bool {
    file == manifest::FILE
        || file.ends_with(".js")
        || (file.starts_with("locales/") && file.ends_with(".json"))
}

/// The files of a Frond and what they hold, contained and bounded.
fn read_all(source: &dyn FrondSource) -> Result<BTreeMap<String, Vec<u8>>, FrondError> {
    let root = source.root()?;
    let mut files = BTreeMap::new();
    let mut total = 0usize;
    for file in source.list()? {
        if !is_ours(&file) {
            continue;
        }
        let resolved = source.resolve(&file)?;
        if !resolved.starts_with(&root) {
            return Err(FrondError::new(
                Code::PathEscape,
                format!("{file} is outside the Frond's folder"),
            ));
        }
        let bytes = source.read(&resolved, MAX_BUNDLE_BYTES - total)?;
        total += bytes.len();
        if total > MAX_BUNDLE_BYTES || files.len() >= MAX_FILES {
            return Err(FrondError::new(
                Code::BundleTooLarge,
                format!("a Frond may hold {MAX_BUNDLE_BYTES} bytes in {MAX_FILES} files"),
            ));
        }
        files.insert(file, bytes);
    }
    Ok(files)
}

fn digest(files: &BTreeMap<String, Vec<u8>>) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    for (name, bytes) in files {
        // Lengths first, so moving a byte from one file to the next is a change.
        hasher.update(&(name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hasher.finalize()
}

impl Bundle {
    /// What the folder holds now, without judging any of it.
    pub fn digest_of(source: &dyn FrondSource) -> Result<blake3::Hash, FrondError> {
        Ok(digest(&read_all(source)?))
    }

    pub fn load(source: &dyn FrondSource) -> Result<Self, FrondError> {
        let files = read_all(source)?;
        let digest = digest(&files);
        let raw = files.get(manifest::FILE).ok_or_else(|| {
            FrondError::new(
                Code::ManifestInvalid,
                format!("there is no {} in this folder", manifest::FILE),
            )
        })?;
        let manifest = Manifest::parse(raw)?;
        let mut scripts = BTreeMap::new();
        let mut locales = BTreeMap::new();
        for (name, bytes) in files {
            if name.ends_with(".js") {
                let text = String::from_utf8(bytes).map_err(|_| {
                    FrondError::new(Code::ScriptInvalid, format!("{name} is not UTF-8 text"))
                })?;
                scripts.insert(name, text);
            } else if let Some(tag) = name
                .strip_prefix("locales/")
                .and_then(|file| file.strip_suffix(".json"))
            {
                let words = serde_json::from_slice(&bytes).map_err(|error| {
                    FrondError::new(Code::ManifestInvalid, format!("{name}: {error}"))
                })?;
                locales.insert(tag.to_owned(), words);
            }
        }
        if !scripts.contains_key(&manifest.entry) {
            return Err(FrondError::new(
                Code::ManifestInvalid,
                format!("entry: there is no {} in this folder", manifest.entry),
            ));
        }
        Ok(Self {
            manifest,
            scripts,
            locales,
            digest,
        })
    }

    /// `key` in `lang`, then in English.
    pub fn word(&self, lang: &str, key: &str) -> Option<&str> {
        [lang, "en"]
            .into_iter()
            .find_map(|tag| self.locales.get(tag)?.get(key))
            .map(String::as_str)
    }
}

/// A folder on disk.
pub struct FsFrondSource {
    dir: PathBuf,
}

impl FsFrondSource {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn walk(&self, dir: &Path, prefix: &str, depth: usize, out: &mut Vec<String>) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // Tools leave folders of their own beside a script; none is ours.
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            let path = format!("{prefix}{name}");
            // Not following a linked folder: one can point back up at itself.
            if kind.is_dir() {
                if depth < MAX_DEPTH {
                    self.walk(&entry.path(), &format!("{path}/"), depth + 1, out);
                }
            } else {
                out.push(path);
            }
            if out.len() > MAX_FILES * 4 {
                return true;
            }
        }
        true
    }
}

impl FrondSource for FsFrondSource {
    fn root(&self) -> Result<PathBuf, FrondError> {
        self.dir
            .canonicalize()
            .map_err(|error| FrondError::new(Code::SourceUnreadable, error.to_string()))
    }

    fn list(&self) -> Result<Vec<String>, FrondError> {
        let mut out = Vec::new();
        if !self.walk(&self.dir, "", 0, &mut out) {
            return Err(FrondError::new(
                Code::SourceUnreadable,
                "the folder could not be read",
            ));
        }
        out.sort();
        Ok(out)
    }

    fn resolve(&self, file: &str) -> Result<PathBuf, FrondError> {
        self.dir
            .join(file)
            .canonicalize()
            .map_err(|error| FrondError::new(Code::SourceUnreadable, format!("{file}: {error}")))
    }

    fn read(&self, resolved: &Path, limit: usize) -> Result<Vec<u8>, FrondError> {
        let unreadable =
            |error: std::io::Error| FrondError::new(Code::SourceUnreadable, error.to_string());
        let mut bytes = Vec::new();
        std::fs::File::open(resolved)
            .map_err(unreadable)?
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(unreadable)?;
        Ok(bytes)
    }
}

/// A Frond held in memory: what the tests and the checks run on, so neither
/// touches a disk. Clones share the files, so a test can edit one while a
/// worker is running on it.
#[derive(Clone, Default)]
pub struct MemoryFrondSource {
    files: std::sync::Arc<std::sync::Mutex<Files>>,
}

#[derive(Default)]
struct Files {
    held: BTreeMap<String, Vec<u8>>,
    /// Links by name, to a canonical path.
    links: BTreeMap<String, PathBuf>,
    gone: bool,
    /// How often the folder was listed.
    looks: usize,
}

const MEMORY_ROOT: &str = "/frond";

impl MemoryFrondSource {
    pub fn new<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let source = Self::default();
        for (name, text) in files {
            source.write(name, text);
        }
        source
    }

    fn files(&self) -> std::sync::MutexGuard<'_, Files> {
        self.files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn write(&self, name: &str, text: &str) {
        self.files()
            .held
            .insert(name.to_owned(), text.as_bytes().to_vec());
    }

    /// Make `name` a link to `target`, a canonical path.
    pub fn link(&self, name: &str, target: &str) {
        self.files().links.insert(name.to_owned(), target.into());
    }

    /// How many hold these files: this one, and each worker still running.
    #[cfg(test)]
    pub(crate) fn handles(&self) -> usize {
        std::sync::Arc::strong_count(&self.files)
    }

    /// How often the folder was listed, which every look at it begins with.
    #[cfg(test)]
    pub(crate) fn looks(&self) -> usize {
        self.files().looks
    }

    /// The folder is deleted, or put back.
    pub fn set_gone(&self, gone: bool) {
        self.files().gone = gone;
    }
}

impl FrondSource for MemoryFrondSource {
    fn root(&self) -> Result<PathBuf, FrondError> {
        if self.files().gone {
            return Err(FrondError::new(Code::SourceUnreadable, "no such folder"));
        }
        Ok(PathBuf::from(MEMORY_ROOT))
    }

    fn list(&self) -> Result<Vec<String>, FrondError> {
        let mut files = self.files();
        files.looks += 1;
        Ok(files
            .held
            .keys()
            .chain(files.links.keys())
            .cloned()
            .collect())
    }

    fn resolve(&self, file: &str) -> Result<PathBuf, FrondError> {
        Ok(match self.files().links.get(file) {
            Some(target) => target.clone(),
            None => Path::new(MEMORY_ROOT).join(file),
        })
    }

    fn read(&self, resolved: &Path, limit: usize) -> Result<Vec<u8>, FrondError> {
        let files = self.files();
        let bytes = files
            .held
            .iter()
            .find(|(name, _)| Path::new(MEMORY_ROOT).join(name) == resolved)
            .map(|(_, bytes)| bytes)
            .ok_or_else(|| FrondError::new(Code::SourceUnreadable, "no such file"))?;
        Ok(bytes[..bytes.len().min(limit + 1)].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"{"manifest_version":1,"id":"koru.test","name":"Test","version":"0.1.0","entry":"frond.js","capabilities":[]}"#;

    fn frond() -> MemoryFrondSource {
        MemoryFrondSource::new([(manifest::FILE, MANIFEST), ("frond.js", "export {}")])
    }

    fn code(source: &MemoryFrondSource) -> Code {
        Bundle::load(source).unwrap_err().code
    }

    #[test]
    fn a_link_that_leaves_the_folder_is_refused() {
        for target in ["/etc/passwd.js", "/frond-other/x.js", "/x.js"] {
            let source = frond();
            source.link("helper.js", target);
            assert_eq!(code(&source), Code::PathEscape, "{target}");
        }
        // The entry itself is no exception.
        let source = MemoryFrondSource::new([(manifest::FILE, MANIFEST)]);
        source.link("frond.js", "/elsewhere/frond.js");
        assert_eq!(code(&source), Code::PathEscape);
    }

    #[test]
    fn a_link_that_stays_inside_is_only_another_name() {
        let source = frond();
        source.link("again.js", "/frond/frond.js");
        assert_eq!(Bundle::load(&source).unwrap().scripts.len(), 2);
    }

    #[test]
    fn a_folder_past_the_limit_is_refused() {
        let source = frond();
        source.write("big.js", &"x".repeat(MAX_BUNDLE_BYTES));
        assert_eq!(code(&source), Code::BundleTooLarge);
        let source = frond();
        for n in 0..MAX_FILES {
            source.write(&format!("m{n}.js"), "");
        }
        assert_eq!(code(&source), Code::BundleTooLarge);
    }

    #[test]
    fn files_that_are_not_a_fronds_are_not_read() {
        let source = frond();
        let before = Bundle::load(&source).unwrap().digest;
        source.write("photo.png", &"x".repeat(MAX_BUNDLE_BYTES * 2));
        source.write("README.md", "hello");
        assert_eq!(Bundle::load(&source).unwrap().digest, before);
        source.write("frond.js", "export {};");
        assert_ne!(Bundle::load(&source).unwrap().digest, before);
    }

    #[test]
    fn a_missing_folder_manifest_or_entry_says_which() {
        let source = frond();
        source.set_gone(true);
        assert_eq!(code(&source), Code::SourceUnreadable);
        let source = MemoryFrondSource::new([("frond.js", "")]);
        assert_eq!(code(&source), Code::ManifestInvalid);
        let source = MemoryFrondSource::new([(manifest::FILE, MANIFEST)]);
        assert!(
            Bundle::load(&source)
                .unwrap_err()
                .detail
                .contains("frond.js")
        );
    }

    #[test]
    fn a_word_falls_back_to_english() {
        let source = frond();
        source.write("locales/en.json", r#"{"a":"one","b":"two"}"#);
        source.write("locales/de.json", r#"{"a":"eins"}"#);
        let bundle = Bundle::load(&source).unwrap();
        assert_eq!(bundle.word("de", "a"), Some("eins"));
        assert_eq!(bundle.word("de", "b"), Some("two"));
        assert_eq!(bundle.word("de", "c"), None);
    }
}
