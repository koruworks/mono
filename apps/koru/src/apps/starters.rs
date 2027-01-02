// SPDX-License-Identifier: MPL-2.0

//! What a new app starts from.
//!
//! A starter is a script and the words it says. The script is a file beside
//! this one; the words are Koru's own string table, written into the new
//! app as `locales/<tag>.json` for every language Koru speaks. So a starter
//! is translated where everything else is, and the app that comes of it is
//! whole: nothing in it points back here, and the person may change any of
//! it.

use koru_apps::{Draft, ENTRY, Files};
use koru_i18n::{Key, Lang, t};

pub(crate) struct Starter {
    /// What the Apps page calls it in a button's id: `starter:<key>`.
    pub key: &'static str,
    pub name: Key,
    /// One line on what it is for, beside its button.
    pub about: Key,
    pub icon: &'static str,
    pub color: &'static str,
    script: &'static str,
    /// What the script asks `koru.t` for, and the word Koru has for it.
    words: &'static [(&'static str, Key)],
}

/// The four on the Apps page, in the order they are listed.
pub(crate) const STARTERS: [Starter; 4] = [
    Starter {
        key: "today",
        name: Key::AppsStarterToday,
        about: Key::AppsStarterTodayAbout,
        icon: "calendar",
        color: "#2F6FED",
        script: include_str!("starters/today.js"),
        words: &[],
    },
    Starter {
        key: "planner",
        name: Key::AppsStarterPlanner,
        about: Key::AppsStarterPlannerAbout,
        icon: "task",
        color: "#1E9E6A",
        script: include_str!("starters/planner.js"),
        words: &[
            ("today", Key::A11yTaskBucketToday),
            ("next", Key::A11yTaskBucketNext),
            ("upcoming", Key::A11yTaskBucketUpcoming),
            ("later", Key::A11yTaskBucketLater),
            ("completed", Key::A11yTaskBucketCompleted),
        ],
    },
    Starter {
        key: "focus",
        name: Key::AppsStarterFocus,
        about: Key::AppsStarterFocusAbout,
        icon: "star",
        color: "#8A5CF5",
        script: include_str!("starters/focus.js"),
        words: &[
            ("pages", Key::AppsWordPages),
            ("filter", Key::AppsWordFindPage),
            ("hide", Key::AppsWordHideList),
            ("show", Key::AppsWordShowList),
            ("empty.title", Key::AppsWordNoPages),
            ("empty.body", Key::AppsWordNoPagesBody),
            ("nothing.title", Key::AppsWordNoneFound),
            ("nothing.body", Key::AppsWordNoneFoundBody),
        ],
    },
    Starter {
        key: "board",
        name: Key::AppsStarterBoard,
        about: Key::AppsStarterBoardAbout,
        icon: "folder",
        color: "#E0762B",
        script: include_str!("starters/board.js"),
        words: &[
            ("loose", Key::AppsWordNoFolder),
            ("none", Key::AppsWordEmptyFolder),
            ("earlier", Key::AppsWordEarlier),
            ("more", Key::AppsWordMore),
        ],
    },
];

/// What *New app* makes: an app with nothing in it.
pub(crate) const BLANK: Starter = Starter {
    key: "blank",
    name: Key::AppsNewApp,
    about: Key::AppsBlankBody,
    icon: "page",
    color: "#5B6B7F",
    script: include_str!("starters/blank.js"),
    words: &[("title", Key::AppsBlankTitle), ("body", Key::AppsBlankBody)],
};

/// The starter a button of the Apps page names.
pub(crate) fn by_key(key: &str) -> Option<&'static Starter> {
    STARTERS.iter().find(|starter| starter.key == key)
}

/// `words` in `lang`, as a locale file holds them.
pub(crate) fn locale(words: &[(&str, Key)], lang: Lang) -> Vec<u8> {
    let map: serde_json::Map<String, serde_json::Value> = words
        .iter()
        .map(|(word, key)| ((*word).to_owned(), t(lang, *key).into()))
        .collect();
    let mut bytes = serde_json::to_vec_pretty(&map).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

impl Starter {
    /// The app this starter makes, named in `lang`. Its words are there in
    /// every language, so it follows Koru into another one later.
    pub(crate) fn draft(&self, lang: Lang) -> Draft {
        let mut files = Files::from([(ENTRY.to_owned(), self.script.as_bytes().to_vec())]);
        if !self.words.is_empty() {
            for lang in Lang::ALL {
                files.insert(
                    format!("locales/{}.json", lang.tag()),
                    locale(self.words, lang),
                );
            }
        }
        Draft {
            name: t(lang, self.name).to_owned(),
            icon: self.icon.to_owned(),
            color: self.color.to_owned(),
            files,
        }
    }
}
