// SPDX-License-Identifier: MPL-2.0

//! What a person did, as a Frond's `onEvent` hears it.

use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum FrondEvent {
    Click {
        id: String,
    },
    Select {
        id: String,
        item_id: String,
    },
    ToggleExpand {
        id: String,
        item_id: String,
        expanded: bool,
    },
    /// What is in a text field now. Said once for a run of quick typing, with
    /// the last of it.
    Input {
        id: String,
        value: String,
    },
    /// A tab was brought to the front. `id` is the strip's.
    TabSelected {
        id: String,
        document_id: String,
    },
    TabClosed {
        id: String,
        document_id: String,
    },
    /// Koru now shows another document in the editor. Not said for one that
    /// was already showing, so a Frond that answers this by opening it again
    /// does not go round.
    DocumentOpened {
        slot_id: String,
        document_id: String,
        source: OpenedBy,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenedBy {
    /// A link in the document that was showing.
    EditorLink,
    /// `koru.openDocument`.
    Command,
    /// A task pressed in the tasks view.
    TasksView,
}

/// What a Frond asked Koru to do. **Koru does it, in its own time**: nothing
/// here holds a document, and a Frond learns of the outcome as an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostCommand {
    OpenDocument(String),
}

/// The most one `init` or `onEvent` may ask for.
pub const MAX_COMMANDS: usize = 64;
