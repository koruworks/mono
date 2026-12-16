// SPDX-License-Identifier: MPL-2.0

//! What a host hands the surface, and what the surface hands back.

use crate::*;

/// A result the person chose, in the ids the store minted.
///
/// **What the index said, and nothing about how a host opens it.** Turning this
/// into a document, a node and a tab is the host's, and the two hosts do it
/// differently — see the module note.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Target {
    Store {
        profile: ProfileId,
        workspace: WorkspaceId,
        /// Which document the hit is in. `None` is a workspace-level match — a hit
        /// on the workspace's own name — which has nothing more to open.
        document: Option<DocumentId>,
        /// The node within that document, as the index stores it. `None` for a hit
        /// on a document's **title**, which is mirrored from the manifest listing
        /// rather than read from a node in anybody's tree.
        node: Option<String>,
        /// Whether the document is in the bin. A host that shows a Trash screen
        /// opens that instead; one that does not may ignore it.
        ///
        /// **Not a "trash root".** The store's model has no such node — trash is a
        /// flag on the manifest entry, so it is a property of the document — and
        /// what a host keys its bin rows by is the host's business.
        trashed: bool,
        /// Authored evidence from the selected result, for placing a caret or a
        /// transient flash. Never used to find anything.
        match_text: Option<String>,
        disposition: Disposition,
    },
    /// A task list, to be opened as its page in Tasks.
    List {
        profile: ProfileId,
        workspace: WorkspaceId,
        /// The list's id in storage form. A string because this crate names
        /// no list model; the host parses it and refuses what does not parse.
        list: String,
        disposition: Disposition,
    },
    /// A task, to be opened **in Tasks, on the page where it is now** — which
    /// the host decides from the task as it is when it is opened, never from
    /// the hit. `document` and `node` are where the task is written, which is
    /// also where a host falls back to when the task is gone.
    Task {
        profile: ProfileId,
        workspace: WorkspaceId,
        document: DocumentId,
        /// The task's node: the hit's own, or the root of a page that is
        /// itself a task.
        node: String,
        match_text: Option<String>,
        disposition: Disposition,
    },
    Chat {
        chat: ChatId,
        message: MessageId,
        block: MessageBlockId,
        /// The profile the chat belongs to (AI schema 13), so a host that
        /// searched every profile opens it in that profile's window. `None`
        /// from an older service, or for a chat it has not placed yet.
        profile: Option<ProfileId>,
        disposition: Disposition,
    },
}

/// Where a chosen result should open.
///
/// Carried on the target rather than inferred by the host from keyboard state:
/// the mouse and the keyboard entry points produce the same object, and a host
/// stays independent of this surface's key bindings.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Disposition {
    CurrentWindow,
    NewWindow,
}

/// **A row the host offers above the results: what the typed text could
/// become.** The surface knows no document and no task; the host names the
/// thing (*New task*, *New document*), where it would land (the subtitle)
/// and the glyph, and the surface draws them as the first group, CREATE,
/// while there is a query. A host that supplies none sees no group — the
/// Agent's overlay is that host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateRow {
    pub icon: char,
    pub title: String,
    pub subtitle: String,
}

/// **A place the host can open that is in no index**: a built-in page with a
/// name, such as one of a task app's standing queues. The host names them;
/// the surface lists the ones whose name the query spells, first, as it
/// lists a task list, and hands the host back the `id` it was given
/// ([`Target::List`]'s `list`). The surface knows nothing of what they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The host's own name for it, returned untouched when it is chosen.
    pub id: String,
    /// The workspace it belongs to: offered while that workspace is searched.
    pub workspace: WorkspaceId,
    pub name: String,
    /// Drawn where a list draws its color square.
    pub glyph: char,
    /// **A face instead of the glyph** (`koru_draw::face`): a Bot is a place
    /// a person looks for by name, and its face is how they know it
    /// (2026-11-23). Drawn with the place's name as its initial.
    pub face: Option<u8>,
}

/// Where `query` spells `name`: every word typed begins a word of the name,
/// whatever the case. `None` when it does not, or nothing was typed.
pub(crate) fn place_spans(
    name: &str,
    query: &str,
) -> Option<Vec<koru_store_wire::search::MatchSpan>> {
    let mut words = Vec::new();
    let mut start = None;
    for (at, ch) in name.char_indices().chain([(name.len(), ' ')]) {
        match (ch.is_alphanumeric(), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                words.push((from, &name[from..at]));
                start = None;
            }
            _ => {}
        }
    }
    let mut spans = Vec::new();
    for word in query.split(|ch: char| !ch.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let wanted = word.to_lowercase();
        let (from, _) = words
            .iter()
            .find(|(_, candidate)| candidate.to_lowercase().starts_with(&wanted))?;
        let len: usize = name[*from..]
            .chars()
            .take(word.chars().count())
            .map(char::len_utf8)
            .sum();
        spans.push(koru_store_wire::search::MatchSpan {
            start: *from,
            end: from + len,
        });
    }
    (!spans.is_empty()).then_some(spans)
}

/// One chip of a host's footer line — a key and what it does. When a host
/// supplies any, they stand **in place of** the surface's own hint line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FooterChip {
    pub key: String,
    pub label: String,
}

/// What `↵` on a CREATE row asks for: which row, the typed text it is made
/// from, and where it opens. `Ctrl+↵` keeps meaning *in a window* here as
/// it does for a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Create {
    pub row: usize,
    pub query: String,
    pub disposition: Disposition,
}
