// SPDX-License-Identifier: MPL-2.0

//! Where a pane stands: in a window of its own, or in one of Koru's tabs.
//!
//! The pane is the same in both. What differs is what stands round it, and
//! that is all this holds: a window has a caption with its buttons and a way
//! back to Classic Koru; a tab has Koru round it already, and needs only to be
//! told apart from a pane beside it.

use koru_window::WindowRequest;
use koru_workspace_host::accessibility::{ObjectKey, Occurrence, SemanticNode};
use uuid::Uuid;

pub(crate) enum Host {
    Window(WindowFrame),
    Tab(TabFrame),
}

/// What a window of its own keeps that a tab has no use for.
#[derive(Default)]
pub(crate) struct WindowFrame {
    pub maximized: bool,
    /// *Classic Koru* was pressed, and this window goes once the other is
    /// asked for.
    pub leaving: bool,
    pub outgoing: Option<WindowRequest>,
    /// The window is one of the person's own apps', started with `--app`:
    /// what it keeps beside the app.
    pub app: Option<Box<crate::apps::window::AppFrame>>,
}

/// A pane in one of Koru's tabs.
pub(crate) struct TabFrame {
    /// The tab's own identity. Two panes side by side show the same pages and
    /// tasks, and this is what keeps a screen reader from taking one pane's
    /// row for the other's.
    pub tab: u64,
    /// Where the pane's top left corner is in the window. The pane lays out
    /// from nothing; a screen reader is told where things are in the window.
    pub origin: (f32, f32),
}

impl TabFrame {
    /// What tells this tab's ids from another's. Made from the tab and
    /// nothing else, so it is the same for every publish.
    fn mask(&self) -> u128 {
        let mut hash = blake3::Hasher::new();
        hash.update(b"koru app pane");
        hash.update(&self.tab.to_le_bytes());
        let mut mask = [0; 16];
        mask.copy_from_slice(&hash.finalize().as_bytes()[..16]);
        u128::from_le_bytes(mask)
    }

    /// The name a screen reader is given for something in this pane.
    ///
    /// **Every id is turned by the tab's own mask**, and turned back by
    /// [`Self::own`]. Two apps side by side list the same pages and the same
    /// tasks; without this the two rows for one page would be one thing to a
    /// screen reader, in two places.
    ///
    /// **Every surface too, not only the pane's own.** What an app is made of
    /// brings surfaces of its own with it — a task list calls itself `tasks`
    /// wherever it stands — and two apps side by side each have one.
    pub fn told(&self, mut at: Occurrence) -> Occurrence {
        at.object = match at.object {
            ObjectKey::Surface(kind) => ObjectKey::Instance { kind, id: self.tab },
            ObjectKey::Model(id) => ObjectKey::Model(Uuid::from_u128(id.as_u128() ^ self.mask())),
            ObjectKey::Instance { kind, id } => ObjectKey::Instance {
                kind,
                id: id ^ self.mask() as u64,
            },
        };
        at
    }

    /// What this pane calls what a screen reader named: [`Self::told`], back.
    ///
    /// **A bare surface is nobody in this pane.** Nothing here is told as
    /// one, so a name that arrives as one belongs to something beside the
    /// pane — Koru's own Tasks page in the next split, say — and an app must
    /// not answer for it.
    pub fn own(&self, mut at: Occurrence) -> Option<Occurrence> {
        at.object = match at.object {
            ObjectKey::Instance { kind, id } if id == self.tab => ObjectKey::Surface(kind),
            ObjectKey::Model(id) => ObjectKey::Model(Uuid::from_u128(id.as_u128() ^ self.mask())),
            ObjectKey::Instance { kind, id } => ObjectKey::Instance {
                kind,
                id: id ^ self.mask() as u64,
            },
            ObjectKey::Surface(_) => return None,
        };
        Some(at)
    }

    /// Put a tree the pane made where the pane is: its ids turned, and its
    /// places moved from the pane's corner to the window's.
    pub fn place(&self, nodes: &mut [SemanticNode]) {
        for node in nodes {
            node.occurrence = self.told(node.occurrence);
            if let Some(bounds) = &mut node.bounds {
                bounds.x += self.origin.0;
                bounds.y += self.origin.1;
            }
            self.place(&mut node.children);
        }
    }
}

impl Host {
    pub fn window(&self) -> Option<&WindowFrame> {
        match self {
            Self::Window(frame) => Some(frame),
            Self::Tab(_) => None,
        }
    }

    pub fn window_mut(&mut self) -> Option<&mut WindowFrame> {
        match self {
            Self::Window(frame) => Some(frame),
            Self::Tab(_) => None,
        }
    }

    #[cfg(test)]
    pub fn tab(&self) -> Option<&TabFrame> {
        match self {
            Self::Tab(frame) => Some(frame),
            Self::Window(_) => None,
        }
    }

    pub fn tab_mut(&mut self) -> Option<&mut TabFrame> {
        match self {
            Self::Tab(frame) => Some(frame),
            Self::Window(_) => None,
        }
    }

    pub fn is_window(&self) -> bool {
        matches!(self, Self::Window(_))
    }
}
