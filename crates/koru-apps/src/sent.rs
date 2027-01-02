// SPDX-License-Identifier: MPL-2.0

//! What a chat sends to change an app: the arguments of `save_app`, read and
//! held to what an app may be before anything is tried or written.
//!
//! What is wrong is said in English, for the agent that sent it. It names a
//! file or a field of what was sent and never anything of a workspace.

use serde_json::Value;

use crate::store::{check_files, checked_name};
use crate::{Change, Files, MAX_APP_BYTES, StoreError};

/// The marks an app can have, by name. Those of the script engine's
/// `IconName`, spelled here because this crate does not link it; a test in
/// the app, which links both, holds the two lists to each other.
pub const ICONS: [&str; 14] = [
    "page",
    "folder",
    "folder_open",
    "task",
    "search",
    "calendar",
    "clock",
    "star",
    "tag",
    "plus",
    "check",
    "close",
    "info",
    "warning",
];

/// A whole app, as a chat sent it.
#[derive(Clone, PartialEq, Eq)]
pub struct Sent {
    /// What to call the app from now on. `None` keeps its name.
    pub name: Option<String>,
    pub icon: Option<String>,
    pub files: Files,
    /// The revision the sender changed.
    pub base_revision: u64,
}

/// An app's files are its own text. Nothing of them is printed.
impl std::fmt::Debug for Sent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Sent({} files on revision {})",
            self.files.len(),
            self.base_revision
        )
    }
}

impl Sent {
    /// Read the arguments of one call. `Err` is what to tell the sender.
    pub fn parse(arguments: &Value) -> Result<Self, String> {
        let Some(given) = arguments.as_object() else {
            return Err("The arguments are not an object.".into());
        };
        if let Some(other) = given
            .keys()
            .find(|key| !["name", "icon", "files", "base_revision"].contains(&key.as_str()))
        {
            return Err(format!(
                "`{other}` is not one of name, icon, files and base_revision."
            ));
        }
        let word = |field: &str| match given.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(word)) => Ok(Some(word.clone())),
            Some(_) => Err(format!("`{field}` is not a string.")),
        };
        let name = match word("name")? {
            Some(name) => Some(checked_name(&name).map_err(said)?),
            None => None,
        };
        let icon = word("icon")?;
        if let Some(icon) = &icon
            && !ICONS.contains(&icon.as_str())
        {
            return Err(format!("`icon` is one of: {}.", ICONS.join(", ")));
        }
        let Some(base_revision) = given.get("base_revision").and_then(Value::as_u64) else {
            return Err(
                "`base_revision` is missing: send the revision of the app you changed.".into(),
            );
        };
        let Some(sent) = given.get("files").and_then(Value::as_object) else {
            return Err("`files` is missing: an object of file name to the file's text.".into());
        };
        let mut files = Files::new();
        for (path, text) in sent {
            let Some(text) = text.as_str() else {
                return Err(format!("`files` has `{path}`, which is not a string."));
            };
            files.insert(path.clone(), text.as_bytes().to_vec());
        }
        check_files(&files).map_err(said)?;
        Ok(Self {
            name,
            icon,
            files,
            base_revision,
        })
    }

    /// What the store is asked to change.
    pub fn change(self) -> Change {
        Change {
            name: self.name,
            icon: self.icon,
            color: None,
            files: Some(self.files),
        }
    }
}

/// One of the store's rules, as a sentence for whoever sent the app.
fn said(error: StoreError) -> String {
    match error {
        StoreError::TooLarge { bytes } => {
            format!("The files add up to {bytes} bytes, and an app is at most {MAX_APP_BYTES}.")
        }
        // The name as it was sent: a capital would make it another file.
        StoreError::BadFile(path) => format!(
            "`{path}` is not a file an app can have. An app's files are .js scripts and \
             locales/<tag>.json, named with letters, digits, dots, dashes and underscores. \
             Koru writes manifest.json itself."
        ),
        other => {
            let mut words = other.to_string();
            if let Some(first) = words.get(..1) {
                let upper = first.to_uppercase();
                words.replace_range(..1, &upper);
            }
            format!("{words}.")
        }
    }
}

#[cfg(test)]
mod tests;
