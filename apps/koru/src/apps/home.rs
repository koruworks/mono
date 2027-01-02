// SPDX-License-Identifier: MPL-2.0

//! The Apps page: what an app is, and the ways to start one.
//!
//! **Written as an app**, and shown in the pane apps are shown in. So it is
//! drawn, read aloud, walked with the keyboard and turned round for Arabic
//! by the same code an app is, and it is made only of what an app can be
//! made of. Its script is `home/frond.js`; its words are Koru's string
//! table, handed over as the locale files an app would have.
//!
//! What it cannot do, being an app, is make one. Koru hears its buttons
//! ([`Press`]) and does that itself. Only this page is heard: an app of the
//! person's that named a button `new` would be pressing its own button.

use std::sync::Arc;

use koru_frond_runtime::MemoryFrondSource;
use koru_i18n::{Key, Lang};

use super::starters::{self, STARTERS, Starter};
use crate::frond_view::{Frond, Kind};

/// The page's own id, which no app of a person's can have: theirs are made
/// by Koru and start `app-`.
pub(crate) const ID: &str = "koru.apps";

const MANIFEST: &str = r#"{
  "manifest_version": 1,
  "id": "koru.apps",
  "name": "Apps",
  "version": "1",
  "entry": "frond.js",
  "capabilities": []
}"#;

/// What a button of the page asks Koru for.
#[derive(Clone, Copy)]
pub(crate) enum Press {
    /// *Start building*: an app with nothing in it.
    New,
    Starter(&'static Starter),
}

impl Press {
    /// The button's id, as the page's script wrote it.
    pub(crate) fn parse(id: &str) -> Option<Self> {
        match id.strip_prefix("starter:") {
            Some(key) => starters::by_key(key).map(Self::Starter),
            None => (id == "new").then_some(Self::New),
        }
    }
}

const WORDS: [(&str, Key); 4] = [
    ("title", Key::AppsHomeTitle),
    ("body", Key::AppsHomeBody),
    ("start", Key::AppsHomeStart),
    ("starters", Key::AppsHomeStarters),
];

fn files() -> Vec<(String, String)> {
    // The starters' names under the words the script asks for.
    let named: Vec<(String, Key)> = STARTERS
        .iter()
        .flat_map(|starter| {
            [
                (format!("starter.{}", starter.key), starter.name),
                (format!("starter.{}.about", starter.key), starter.about),
            ]
        })
        .collect();
    let words: Vec<(&str, Key)> = WORDS
        .iter()
        .copied()
        .chain(named.iter().map(|(word, key)| (word.as_str(), *key)))
        .collect();
    let mut files = vec![
        ("manifest.json".to_owned(), MANIFEST.to_owned()),
        (
            "frond.js".to_owned(),
            include_str!("home/frond.js").to_owned(),
        ),
    ];
    for lang in Lang::ALL {
        files.push((
            format!("locales/{}.json", lang.tag()),
            String::from_utf8(starters::locale(&words, lang)).unwrap_or_default(),
        ));
    }
    files
}

/// The page, as a tab runs it.
pub(crate) fn frond(lang: Lang) -> Frond {
    let files = files();
    Frond {
        id: ID.to_owned(),
        name: koru_i18n::t(lang, Key::AppsTitle).to_owned(),
        source: Arc::new(move || {
            Box::new(MemoryFrondSource::new(
                files
                    .iter()
                    .map(|(name, text)| (name.as_str(), text.as_str())),
            ))
        }),
        kind: Kind::Page,
        gone: Arc::default(),
    }
}
