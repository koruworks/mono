// SPDX-License-Identifier: MPL-2.0

//! Bounded complete-state presence payloads. Identity and authority belong to
//! the authenticated carrier, not these unsigned, transient locations.
use loro::cursor::Cursor;
use uuid::Uuid;
pub mod envelope;
mod task;
pub use task::TaskCaret;
/// UUID representation shared by carrier/model without another dependency.
pub type PresenceId = Uuid;

#[cfg(test)]
mod tests;

pub const VERSION: u8 = 1;
/// The payload version that adds where a window is looking, its mouse
/// pointer and whom it follows ([`Presence`]). The envelopes stay at
/// [`VERSION`]; only the payload inside an Update carries this number.
pub const VIEW_VERSION: u8 = 2;
/// The payload version that adds where a window looks on a **canvas** (its
/// camera) and a pointer in canvas coordinates (package W17). Only a state
/// with a canvas view is encoded so; every other state keeps the bytes of
/// [`VERSION`] or [`VIEW_VERSION`], so a page reads exactly as before.
pub const CANVAS_VERSION: u8 = 3;
/// Same-build POC extension: the selected navigator beside a shared view.
pub const NAVIGATOR_VERSION: u8 = 4;
/// Workspace task/media destinations, with an independent sidebar.
pub const MEDIA_VERSION: u8 = 6;
/// Workspace task/media viewport and pointer state (transient, same-build).
pub const SURFACE_VERSION: u8 = 7;
/// Task field carets and semantic row landmarks, same-build transient payload.
pub const TASK_CARET_VERSION: u8 = 8;
/// Same-build POC extension: named lists and built-in task queues in the workspace room.
pub const TASK_LIST_VERSION: u8 = 5;
/// A canvas zoom on the wire is in thousandths: 1000 is 100 %.
pub const CANVAS_ZOOM_ONE: u16 = 1000;
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024;
pub const MAX_CURSOR_BYTES: usize = 512;
pub const MAX_BLOCKS: usize = 256;
pub const MAX_SESSIONS_PER_DOCUMENT: usize = 128;
pub const MAX_SOURCES_PER_CONNECTION: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidPresence;

/// What a reader of presence (a window of this device, or a peer's Store)
/// has said it reads of the payload, and so what it is sent
/// ([`Presence::read_as`]): never a version it would refuse whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// [`VERSION`] only (a build before following): the selection alone.
    FirstRung,
    /// Also [`VIEW_VERSION`] (W16): a member on a canvas reads as "away".
    Views,
    /// Canvas and the current same-build POC extensions: everything.
    Canvas,
}

/// A claimed text node and an actual pinned Loro cursor. The frontend must
/// still verify their container association against the current document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEndpoint {
    pub node: Uuid,
    cursor: Vec<u8>,
}

impl TextEndpoint {
    pub fn new(node: Uuid, cursor: &[u8]) -> Result<Self, InvalidPresence> {
        if cursor.is_empty() || cursor.len() > MAX_CURSOR_BYTES {
            return Err(InvalidPresence);
        }
        let decoded = Cursor::decode(cursor).map_err(|_| InvalidPresence)?;
        if decoded.encode() != cursor {
            return Err(InvalidPresence);
        }
        Ok(Self {
            node,
            cursor: cursor.to_vec(),
        })
    }

    pub fn cursor(&self) -> &[u8] {
        &self.cursor
    }

    /// Decode only the bytes validated by construction. Call at event landing,
    /// not during painting; the frontend then verifies actual node association.
    pub fn decode_cursor(&self) -> Cursor {
        Cursor::decode(&self.cursor).expect("validated presence cursor")
    }
}

/// Each Update replaces the previous state, including removal of selection
/// when OnlineOnly or SelectionUnavailable arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresenceV1 {
    OnlineOnly,
    Text {
        anchor: TextEndpoint,
        focus: TextEndpoint,
    },
    Blocks {
        nodes: Vec<Uuid>,
        focus: Option<Uuid>,
    },
    SelectionUnavailable,
}

impl PresenceV1 {
    pub fn encode(&self) -> Result<Vec<u8>, InvalidPresence> {
        let mut out = vec![VERSION];
        self.write(&mut out)?;
        if out.len() > MAX_PAYLOAD_BYTES {
            return Err(InvalidPresence);
        }
        Ok(out)
    }

    /// The selection kind and body, without a version byte: shared by both
    /// payload versions, which frame the selection identically.
    fn write(&self, out: &mut Vec<u8>) -> Result<(), InvalidPresence> {
        match self {
            Self::OnlineOnly => out.push(0),
            Self::Text { anchor, focus } => {
                out.push(1);
                for endpoint in [anchor, focus] {
                    out.extend_from_slice(endpoint.node.as_bytes());
                    out.extend_from_slice(&(endpoint.cursor.len() as u16).to_be_bytes());
                    out.extend_from_slice(&endpoint.cursor);
                }
            }
            Self::Blocks { nodes, focus } => {
                if nodes.len() > MAX_BLOCKS
                    || (nodes.is_empty() && focus.is_none())
                    || nodes.windows(2).any(|w| w[0].as_bytes() >= w[1].as_bytes())
                {
                    return Err(InvalidPresence);
                }
                out.push(2);
                out.extend_from_slice(&(nodes.len() as u16).to_be_bytes());
                for node in nodes {
                    out.extend_from_slice(node.as_bytes());
                }
                out.push(u8::from(focus.is_some()));
                if let Some(node) = focus {
                    out.extend_from_slice(node.as_bytes());
                }
            }
            Self::SelectionUnavailable => out.push(3),
        }
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidPresence> {
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(InvalidPresence);
        }
        let mut input = Input(bytes);
        if input.byte()? != VERSION {
            return Err(InvalidPresence);
        }
        let value = Self::read(&mut input)?;
        if !input.0.is_empty() {
            return Err(InvalidPresence);
        }
        Ok(value)
    }

    fn read(input: &mut Input<'_>) -> Result<Self, InvalidPresence> {
        Ok(match input.byte()? {
            0 => Self::OnlineOnly,
            1 => Self::Text {
                anchor: input.endpoint()?,
                focus: input.endpoint()?,
            },
            2 => {
                let count = input.u16()? as usize;
                if count > MAX_BLOCKS || input.0.len() < count * 16 + 1 {
                    return Err(InvalidPresence);
                }
                let mut nodes = Vec::with_capacity(count);
                for _ in 0..count {
                    nodes.push(input.uuid()?);
                }
                let focus = match input.byte()? {
                    0 => None,
                    1 => Some(input.uuid()?),
                    _ => return Err(InvalidPresence),
                };
                if (nodes.is_empty() && focus.is_none())
                    || nodes.windows(2).any(|w| w[0].as_bytes() >= w[1].as_bytes())
                {
                    return Err(InvalidPresence);
                }
                Self::Blocks { nodes, focus }
            }
            3 => Self::SelectionUnavailable,
            _ => return Err(InvalidPresence),
        })
    }
}

/// Where a member's window is looking, as the room it is published in sees
/// it. Documents and named task lists belong to that room's own workspace;
/// a window looking anywhere else says [`View::Away`] and names nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// Nothing is said: a window that states no view, or a payload of
    /// [`VERSION`] 1 from a build without following.
    #[default]
    Unstated,
    /// This document, scrolled so that the top of `top`'s row sits `offset`
    /// logical pixels above the top of the window's viewport. A node, not a
    /// pixel scroll: windows of different sizes wrap differently.
    Here { top: Uuid, offset: i32 },
    /// This document, a canvas, looked at with the middle of the window's
    /// view on the canvas point (`center_x`, `center_y`), in canvas units,
    /// at `zoom` thousandths ([`CANVAS_ZOOM_ONE`] is 100 %). Canvas units,
    /// not pixels: windows of different sizes show more or less around the
    /// same middle. Payload [`CANVAS_VERSION`] or [`NAVIGATOR_VERSION`].
    Canvas {
        center_x: i32,
        center_y: i32,
        zoom: u16,
    },
    /// Another document of this room's workspace.
    Elsewhere { document: Uuid },
    /// A named list in this workspace. It carries no task content or selection.
    TaskList { list: Uuid },
    /// Shared file preview (no node), or an image/diagram in a shared document.
    Media { document: Uuid, node: Option<Uuid> },
    /// A built-in task queue, without any query, item or personal filter.
    TaskBucket { bucket: TaskBucket },
    /// Somewhere that cannot be named in this room: another workspace, a
    /// private view, a settings page. It carries no name, id or title.
    Away,
}

/// Built-in task destinations; independent of document ids and local dates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TaskBucket {
    Today = 1,
    Next = 2,
    Upcoming = 3,
    Later = 4,
    Completed = 5,
}

impl TaskBucket {
    fn read(value: u8) -> Result<Self, InvalidPresence> {
        Ok(match value {
            1 => Self::Today,
            2 => Self::Next,
            3 => Self::Upcoming,
            4 => Self::Later,
            5 => Self::Completed,
            _ => return Err(InvalidPresence),
        })
    }
}

impl View {
    /// Whether it says the window looks at this room's own document, as a
    /// page or as a canvas.
    pub fn is_here(&self) -> bool {
        matches!(self, Self::Here { .. } | Self::Canvas { .. })
    }
}

/// The mouse pointer over this document, in the terms of the view that
/// shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    /// Task row landmark: checkbox 0, title 1, menu 2, chip kinds 16..=31.
    /// x is a signed fraction in millionths of that landmark, including its gap.
    TaskPart {
        document: Uuid,
        node: Uuid,
        part: u8,
        x: i32,
        y: u16,
    },
    /// Fractions within a task row, identified independently of list order.
    Task {
        document: Uuid,
        node: Uuid,
        x: u16,
        y: u16,
    },
    /// Signed image/diagram fractions in millionths, including surrounding space.
    Media { x: i32, y: i32 },
    /// Over a page: `x` logical pixels right of the start of `node`'s text
    /// column and `y` below the top of its row. Only with [`View::Here`].
    Row { node: Uuid, x: i16, y: i16 },
    /// Over a canvas, at a canvas point in canvas units. Only with
    /// [`View::Canvas`].
    Canvas { x: i32, y: i32 },
    /// Blank space within this document's content viewport, never side panes.
    Surface { x: u16, y: u16 },
    /// Shared left navigator, independently of the open content. An optional
    /// visible row id anchors the fractions to that row rather than the pane.
    Sidebar {
        navigator: Navigator,
        node: Option<Uuid>,
        x: u16,
        y: u16,
    },
    /// Text position and small offset in 1/64 logical pixels, preserving the
    /// visual side of a wrapped boundary without publishing text.
    Text {
        node: Uuid,
        byte: u32,
        downstream: bool,
        x: i16,
        y: i16,
    },
    /// Fractions within a displayed picture, independent of its rendered size.
    Picture { node: Uuid, x: u16, y: u16 },
    /// Whitespace in the document column. Equal ids name row space; distinct
    /// ids name the gap between them. With one id, y is an offset before/after
    /// that row in 1/64 logical pixels; otherwise y is a fraction / 65535.
    /// x is a signed column fraction / 65535 (margins may extend beyond it).
    Whitespace {
        before: Option<Uuid>,
        after: Option<Uuid>,
        x: i32,
        y: i32,
    },
}

impl Pointer {
    /// Content pointers require their matching view. Public sidebar pointers
    /// may also accompany a workspace's Away/Elsewhere/Tasks state, but never
    /// Unstated or a private navigator section.
    pub fn fits(&self, view: View) -> bool {
        matches!(
            (self, view),
            (
                Self::Row { .. }
                    | Self::Text { .. }
                    | Self::Picture { .. }
                    | Self::Whitespace { .. },
                View::Here { .. }
            ) | (
                Self::Sidebar {
                    navigator: Navigator::Documents | Navigator::Files | Navigator::Tasks,
                    ..
                },
                View::Here { .. }
                    | View::Canvas { .. }
                    | View::Away
                    | View::Elsewhere { .. }
                    | View::TaskList { .. }
                    | View::TaskBucket { .. }
                    | View::Media { .. }
            ) | (Self::Canvas { .. }, View::Canvas { .. })
                | (
                    Self::Task { .. } | Self::TaskPart { .. },
                    View::TaskList { .. } | View::TaskBucket { .. }
                )
                | (Self::Media { .. }, View::Media { .. })
                | (
                    Self::Surface { .. },
                    View::Here { .. }
                        | View::Canvas { .. }
                        | View::TaskList { .. }
                        | View::TaskBucket { .. }
                )
        )
    }
}

/// The navigator selected beside a shared document. No private item or filter
/// is published; this is only the section, independent of the open document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Navigator {
    Documents = 1,
    Files = 2,
    Tasks = 3,
    Chats = 4,
    Home = 5,
    Agents = 6,
    Artifacts = 7,
    Canvases = 8,
    Socials = 9,
}

impl Navigator {
    fn read(value: u8) -> Result<Self, InvalidPresence> {
        Ok(match value {
            1 => Self::Documents,
            2 => Self::Files,
            3 => Self::Tasks,
            4 => Self::Chats,
            5 => Self::Home,
            6 => Self::Agents,
            7 => Self::Artifacts,
            8 => Self::Canvases,
            9 => Self::Socials,
            _ => return Err(InvalidPresence),
        })
    }
}

/// Whom a window follows: a member's Profile and one of their windows. A
/// statement about the sender's own view, never one made for the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FollowTarget {
    pub profile: Uuid,
    pub window: Uuid,
}

/// The complete state of one source, replaced whole by each Update: the
/// first rung's selection, plus (payload [`VIEW_VERSION`]) where the window
/// is looking, its mouse pointer and whom it follows.
///
/// **Wire.** With no view, pointer or follow target it is encoded exactly
/// as the first rung, `01 | selection`, so a build without following reads
/// it. With a canvas view it is version 3 (below). Otherwise
/// `02 | selection | view | pointer | follow`, big-endian:
///
/// - selection: as [`PresenceV1`] after its version byte;
/// - view `u8`: 0 unstated (empty), 1 here (`top:16 | offset:i32`),
///   2 elsewhere (`document:16`), 3 away (empty);
/// - pointer `u8` 0 (none), 1 then `node:16 | x:i16 | y:i16` (row),
///   or 3 then `x:u16 | y:u16` (window surface); only with view here;
/// - follow `u8` 0/1, then `profile:16 | window:16`.
///
/// Version 3 ([`CANVAS_VERSION`], W17) is `03 | selection | view | pointer
/// | follow`, the same frame with one view kind and one pointer kind of its
/// own, and only those:
///
/// - view `u8` 4, canvas: `center_x:i32 | center_y:i32 | zoom:u16`, zoom
///   non-zero;
/// - pointer `u8` 0, 2 then `x:i32 | y:i32` (a canvas point),
///   or 3 then `x:u16 | y:u16` (window surface).
///
/// Version 4 ([`NAVIGATOR_VERSION`]) carries Here/Canvas or workspace Away/Elsewhere,
/// followed by the same pointer and follow fields, then one navigator byte
/// (1 Documents, 2 Files, 3 Tasks, 4 Chats, 5 Home, 6 Agents, 7 Artifacts,
/// 8 Canvases, 9 Socials). It is refused for Unstated and task destinations. It
/// contains no selected item, query, private title or saved setting.
///
/// Version 5 ([`TASK_LIST_VERSION`]) is `05 | 00 | 05 | list:uuid | 00 | following`:
/// online selection, a nonnil list id, no pointer, and the usual follow target
/// field. Built-in queues use `05 | 00 | 06 | bucket:u8 | 00 | following`,
/// with 1 Today, 2 Next, 3 Upcoming, 4 Later, 5 Completed. No navigator byte
/// follows either form; version 6 supplies an independent navigator.
///
/// Version 6 ([`MEDIA_VERSION`]) carries online selection and view kind 5/6
/// (tasks), or kind 7: document UUID, optional node flag/UUID. No node means a
/// workspace file preview; a node means an image/diagram in a shared document.
/// After pointer and following fields, an optional navigator flag/byte follows.
/// No filename, pixels, private location or viewer camera is transmitted.
///
/// Pointer kinds 3–6 and versions 4/5 are same-build POC extensions.
/// Kind 3 now names only a document viewport. Kind 4 is a public navigator
/// byte, optional row flag/id, and x/y u16 fractions; it also fits workspace
/// Away/Elsewhere and Tasks destinations. Kind 5 is node UUID, text byte u32,
/// downstream flag, and x/y i16 offsets in 1/64 logical pixels. Kind 6 is a
/// picture node UUID and x/y u16 fractions. Kinds 5/6 require a page view.
/// No private navigator identifiers or content strings are carried.
/// All participating apps and Stores must run this build. They add no
/// persisted data or new compatibility negotiation.
///
/// Every id is non-nil. A version-2 payload with nothing past the selection
/// is not canonical (it must be version 1) and is refused; so is a version-3
/// payload without a canvas view (it must be version 2), a canvas view or
/// pointer under version 2, unknown kinds, flags and trailing bytes. At
/// most 1,137 bytes with a text selection and 4,192 with the largest block
/// selection for versions 2/3; version 4 adds one navigator byte.
/// Viewport information for workspace surfaces. Never persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceViewport {
    Tasks {
        top: Option<(Uuid, Uuid)>,
        offset: i32,
    },
    /// Center in image millionths; zoom is thousandths of the fitted scale.
    Media { x: i32, y: i32, zoom: u32 },
}
impl SurfaceViewport {
    pub fn fits(self, view: View) -> bool {
        matches!(
            (self, view),
            (
                Self::Tasks { .. },
                View::TaskList { .. } | View::TaskBucket { .. }
            ) | (Self::Media { zoom: 1.., .. }, View::Media { .. })
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presence {
    pub selection: PresenceV1,
    pub view: View,
    pub pointer: Option<Pointer>,
    pub following: Option<FollowTarget>,
    pub navigator: Option<Navigator>,
    pub viewport: Option<SurfaceViewport>,
    pub task_caret: Option<TaskCaret>,
}

impl From<PresenceV1> for Presence {
    fn from(selection: PresenceV1) -> Self {
        Self {
            selection,
            view: View::Unstated,
            pointer: None,
            following: None,
            navigator: None,
            viewport: None,
            task_caret: None,
        }
    }
}

impl Presence {
    /// Online, with nothing else said.
    pub fn online() -> Self {
        PresenceV1::OnlineOnly.into()
    }

    /// Whether anything past the first rung's selection is said.
    pub fn is_first_rung(&self) -> bool {
        self.view == View::Unstated
            && self.pointer.is_none()
            && self.following.is_none()
            && self.navigator.is_none()
            && self.viewport.is_none()
            && self.task_caret.is_none()
    }

    /// The same state as a build without following understands it: the
    /// selection alone. What a Store sends a peer that has not said it
    /// reads [`VIEW_VERSION`].
    pub fn first_rung(&self) -> Self {
        self.selection.clone().into()
    }

    /// Whether it says the window looks at a canvas: what only a reader of
    /// [`CANVAS_VERSION`] understands.
    pub fn is_canvas(&self) -> bool {
        matches!(self.view, View::Canvas { .. })
    }

    /// The same state as a build with following but without canvases
    /// understands it (W16, payload [`VIEW_VERSION`]): a window looking at a
    /// canvas is "away", naming nothing, with no pointer; the selection and
    /// whom it follows are kept. The navigator is omitted too. What a
    /// Store sends a window or a peer that has not said it reads
    /// [`CANVAS_VERSION`].
    pub fn without_canvas(&self) -> Self {
        if !self.is_canvas()
            && !matches!(
                self.view,
                View::TaskList { .. } | View::TaskBucket { .. } | View::Media { .. }
            )
        {
            let mut state = self.clone();
            state.navigator = None;
            return state;
        }
        Self {
            selection: self.selection.clone(),
            view: View::Away,
            pointer: None,
            following: self.following,
            navigator: None,
            viewport: None,
            task_caret: None,
        }
    }

    /// The same state as `reads` understands it.
    pub fn read_as(&self, reads: Reads) -> Self {
        match reads {
            Reads::FirstRung => self.first_rung(),
            Reads::Views => self.without_canvas(),
            Reads::Canvas => self.clone(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, InvalidPresence> {
        if self.is_first_rung() {
            return self.selection.encode();
        }
        if self.pointer.is_some_and(|pointer| !pointer.fits(self.view)) {
            return Err(InvalidPresence);
        }
        if self.navigator.is_some()
            && !matches!(
                self.view,
                View::Here { .. }
                    | View::Canvas { .. }
                    | View::Away
                    | View::Elsewhere { .. }
                    | View::TaskList { .. }
                    | View::TaskBucket { .. }
                    | View::Media { .. }
            )
        {
            return Err(InvalidPresence);
        }
        let task_list = matches!(
            self.view,
            View::TaskList { .. } | View::TaskBucket { .. } | View::Media { .. }
        );
        if task_list && self.selection != PresenceV1::OnlineOnly {
            return Err(InvalidPresence);
        }
        if self
            .viewport
            .is_some_and(|viewport| !viewport.fits(self.view))
        {
            return Err(InvalidPresence);
        }
        if self
            .task_caret
            .as_ref()
            .is_some_and(|edit| !edit.fits(self.view))
        {
            return Err(InvalidPresence);
        }
        let version = if self.task_caret.is_some()
            || matches!(self.pointer, Some(Pointer::TaskPart { .. }))
        {
            TASK_CARET_VERSION
        } else if self.viewport.is_some()
            || matches!(
                self.pointer,
                Some(Pointer::Task { .. } | Pointer::Media { .. })
            )
            || (task_list && matches!(self.pointer, Some(Pointer::Surface { .. })))
        {
            SURFACE_VERSION
        } else if matches!(self.view, View::Media { .. }) || (task_list && self.navigator.is_some())
        {
            MEDIA_VERSION
        } else if task_list {
            TASK_LIST_VERSION
        } else if self.navigator.is_some() {
            NAVIGATOR_VERSION
        } else if self.is_canvas() {
            CANVAS_VERSION
        } else {
            VIEW_VERSION
        };
        let mut out = vec![version];
        self.selection.write(&mut out)?;
        match self.view {
            View::Unstated => out.push(0),
            View::Here { top, offset } => {
                nonzero(top)?;
                out.push(1);
                out.extend_from_slice(top.as_bytes());
                out.extend_from_slice(&offset.to_be_bytes());
            }
            View::Elsewhere { document } => {
                nonzero(document)?;
                out.push(2);
                out.extend_from_slice(document.as_bytes());
            }
            View::Away => out.push(3),
            View::Media { document, node } => {
                nonzero(document)?;
                out.push(7);
                out.extend_from_slice(document.as_bytes());
                out.push(u8::from(node.is_some()));
                if let Some(node) = node {
                    nonzero(node)?;
                    out.extend_from_slice(node.as_bytes());
                }
            }
            View::TaskBucket { bucket } => {
                out.extend_from_slice(&[6, bucket as u8]);
            }
            View::TaskList { list } => {
                nonzero(list)?;
                out.push(5);
                out.extend_from_slice(list.as_bytes());
            }
            View::Canvas {
                center_x,
                center_y,
                zoom,
            } => {
                if zoom == 0 {
                    return Err(InvalidPresence);
                }
                out.push(4);
                out.extend_from_slice(&center_x.to_be_bytes());
                out.extend_from_slice(&center_y.to_be_bytes());
                out.extend_from_slice(&zoom.to_be_bytes());
            }
        }
        match self.pointer {
            Some(Pointer::TaskPart {
                document,
                node,
                part,
                x,
                y,
            }) => {
                nonzero(document)?;
                nonzero(node)?;
                if !matches!(part, 0..=2 | 16..=31) {
                    return Err(InvalidPresence);
                }
                out.push(10);
                out.extend_from_slice(document.as_bytes());
                out.extend_from_slice(node.as_bytes());
                out.push(part);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Task {
                document,
                node,
                x,
                y,
            }) => {
                nonzero(document)?;
                nonzero(node)?;
                out.push(8);
                out.extend_from_slice(document.as_bytes());
                out.extend_from_slice(node.as_bytes());
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Media { x, y }) => {
                out.push(9);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            None => out.push(0),
            Some(Pointer::Row { node, x, y }) => {
                nonzero(node)?;
                out.push(1);
                out.extend_from_slice(node.as_bytes());
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Canvas { x, y }) => {
                out.push(2);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Surface { x, y }) => {
                out.push(3);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Sidebar {
                navigator,
                node,
                x,
                y,
            }) => {
                out.extend_from_slice(&[4, navigator as u8, u8::from(node.is_some())]);
                if let Some(node) = node {
                    nonzero(node)?;
                    out.extend_from_slice(node.as_bytes());
                }
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Text {
                node,
                byte,
                downstream,
                x,
                y,
            }) => {
                nonzero(node)?;
                out.push(5);
                out.extend_from_slice(node.as_bytes());
                out.extend_from_slice(&byte.to_be_bytes());
                out.push(u8::from(downstream));
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Whitespace {
                before,
                after,
                x,
                y,
            }) => {
                if before.is_none() && after.is_none() {
                    return Err(InvalidPresence);
                }
                out.push(7);
                for node in [before, after] {
                    out.push(u8::from(node.is_some()));
                    if let Some(node) = node {
                        nonzero(node)?;
                        out.extend_from_slice(node.as_bytes());
                    }
                }
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
            Some(Pointer::Picture { node, x, y }) => {
                nonzero(node)?;
                out.push(6);
                out.extend_from_slice(node.as_bytes());
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
            }
        }
        match self.following {
            None => out.push(0),
            Some(target) => {
                nonzero(target.profile)?;
                nonzero(target.window)?;
                out.push(1);
                out.extend_from_slice(target.profile.as_bytes());
                out.extend_from_slice(target.window.as_bytes());
            }
        }
        if matches!(
            version,
            MEDIA_VERSION | SURFACE_VERSION | TASK_CARET_VERSION
        ) {
            out.push(u8::from(self.navigator.is_some()));
        }
        if let Some(navigator) = self.navigator {
            out.push(navigator as u8);
        }
        if matches!(version, SURFACE_VERSION | TASK_CARET_VERSION) {
            match self.viewport {
                None => out.push(0),
                Some(SurfaceViewport::Tasks { top, offset }) => {
                    out.extend_from_slice(&[1, u8::from(top.is_some())]);
                    if let Some((document, node)) = top {
                        nonzero(document)?;
                        nonzero(node)?;
                        out.extend_from_slice(document.as_bytes());
                        out.extend_from_slice(node.as_bytes());
                    }
                    out.extend_from_slice(&offset.to_be_bytes());
                }
                Some(SurfaceViewport::Media { x, y, zoom }) => {
                    out.push(2);
                    out.extend_from_slice(&x.to_be_bytes());
                    out.extend_from_slice(&y.to_be_bytes());
                    out.extend_from_slice(&zoom.to_be_bytes());
                }
            }
        }
        if version == TASK_CARET_VERSION {
            out.push(u8::from(self.task_caret.is_some()));
            if let Some(edit) = &self.task_caret {
                edit.write(&mut out)?;
            }
        }
        if out.len() > MAX_PAYLOAD_BYTES {
            return Err(InvalidPresence);
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidPresence> {
        if bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(InvalidPresence);
        }
        let mut input = Input(bytes);
        match input.byte()? {
            VERSION => {
                let selection = PresenceV1::read(&mut input)?;
                if !input.0.is_empty() {
                    return Err(InvalidPresence);
                }
                Ok(selection.into())
            }
            version @ (VIEW_VERSION | CANVAS_VERSION | NAVIGATOR_VERSION | TASK_LIST_VERSION
            | MEDIA_VERSION | SURFACE_VERSION | TASK_CARET_VERSION) => {
                let selection = PresenceV1::read(&mut input)?;
                let kind = input.byte()?;
                let canvas = kind == 4;
                if (matches!(
                    version,
                    TASK_LIST_VERSION | MEDIA_VERSION | SURFACE_VERSION | TASK_CARET_VERSION
                )) != matches!(kind, 5 | 6 | 7)
                    || (kind == 7
                        && !matches!(
                            version,
                            MEDIA_VERSION | SURFACE_VERSION | TASK_CARET_VERSION
                        ))
                    || (matches!(kind, 5 | 6 | 7) && selection != PresenceV1::OnlineOnly)
                {
                    return Err(InvalidPresence);
                }
                if (version == CANVAS_VERSION && !canvas) || (version == VIEW_VERSION && canvas) {
                    return Err(InvalidPresence);
                }
                let view = match (canvas, kind) {
                    (false, 0) => View::Unstated,
                    (false, 1) => View::Here {
                        top: input.id()?,
                        offset: input.i32()?,
                    },
                    (false, 2) => View::Elsewhere {
                        document: input.id()?,
                    },
                    (false, 3) => View::Away,
                    (false, 7) => View::Media {
                        document: input.id()?,
                        node: match input.byte()? {
                            0 => None,
                            1 => Some(input.id()?),
                            _ => return Err(InvalidPresence),
                        },
                    },
                    (false, 5) => View::TaskList { list: input.id()? },
                    (false, 6) => View::TaskBucket {
                        bucket: TaskBucket::read(input.byte()?)?,
                    },
                    (true, 4) => View::Canvas {
                        center_x: input.i32()?,
                        center_y: input.i32()?,
                        zoom: match input.u16()? {
                            0 => return Err(InvalidPresence),
                            zoom => zoom,
                        },
                    },
                    _ => return Err(InvalidPresence),
                };
                let pointer = match input.byte()? {
                    10 if version == TASK_CARET_VERSION => {
                        let document = input.id()?;
                        let node = input.id()?;
                        let part = input.byte()?;
                        if !matches!(part, 0..=2 | 16..=31) {
                            return Err(InvalidPresence);
                        }
                        Some(Pointer::TaskPart {
                            document,
                            node,
                            part,
                            x: input.i32()?,
                            y: input.u16()?,
                        })
                    }
                    8 if matches!(version, SURFACE_VERSION | TASK_CARET_VERSION) => {
                        Some(Pointer::Task {
                            document: input.id()?,
                            node: input.id()?,
                            x: input.u16()?,
                            y: input.u16()?,
                        })
                    }
                    9 if matches!(version, SURFACE_VERSION | TASK_CARET_VERSION) => {
                        Some(Pointer::Media {
                            x: input.i32()?,
                            y: input.i32()?,
                        })
                    }
                    0 => None,
                    1 if matches!(view, View::Here { .. }) => Some(Pointer::Row {
                        node: input.id()?,
                        x: input.i16()?,
                        y: input.i16()?,
                    }),
                    2 if matches!(view, View::Canvas { .. }) => Some(Pointer::Canvas {
                        x: input.i32()?,
                        y: input.i32()?,
                    }),
                    3 if view.is_here()
                        || matches!(view, View::TaskList { .. } | View::TaskBucket { .. }) =>
                    {
                        Some(Pointer::Surface {
                            x: input.u16()?,
                            y: input.u16()?,
                        })
                    }
                    4 => Some(Pointer::Sidebar {
                        navigator: Navigator::read(input.byte()?)?,
                        node: match input.byte()? {
                            0 => None,
                            1 => Some(input.id()?),
                            _ => return Err(InvalidPresence),
                        },
                        x: input.u16()?,
                        y: input.u16()?,
                    }),
                    5 if matches!(view, View::Here { .. }) => Some(Pointer::Text {
                        node: input.id()?,
                        byte: u32::from_be_bytes(
                            input.take(4)?.try_into().map_err(|_| InvalidPresence)?,
                        ),
                        downstream: match input.byte()? {
                            0 => false,
                            1 => true,
                            _ => return Err(InvalidPresence),
                        },
                        x: input.i16()?,
                        y: input.i16()?,
                    }),
                    7 if matches!(view, View::Here { .. }) => {
                        let mut ids = [None, None];
                        for id in &mut ids {
                            *id = match input.byte()? {
                                0 => None,
                                1 => Some(input.id()?),
                                _ => return Err(InvalidPresence),
                            };
                        }
                        if ids == [None, None] {
                            return Err(InvalidPresence);
                        }
                        Some(Pointer::Whitespace {
                            before: ids[0],
                            after: ids[1],
                            x: input.i32()?,
                            y: input.i32()?,
                        })
                    }
                    6 if matches!(view, View::Here { .. }) => Some(Pointer::Picture {
                        node: input.id()?,
                        x: input.u16()?,
                        y: input.u16()?,
                    }),
                    _ => return Err(InvalidPresence),
                };
                if pointer.is_some_and(|pointer| !pointer.fits(view)) {
                    return Err(InvalidPresence);
                }
                let following = match input.byte()? {
                    0 => None,
                    1 => Some(FollowTarget {
                        profile: input.id()?,
                        window: input.id()?,
                    }),
                    _ => return Err(InvalidPresence),
                };
                let navigator = if matches!(
                    version,
                    MEDIA_VERSION | SURFACE_VERSION | TASK_CARET_VERSION
                ) {
                    match input.byte()? {
                        0 => None,
                        1 => Some(Navigator::read(input.byte()?)?),
                        _ => return Err(InvalidPresence),
                    }
                } else if version == NAVIGATOR_VERSION {
                    if !matches!(
                        view,
                        View::Here { .. }
                            | View::Canvas { .. }
                            | View::Away
                            | View::Elsewhere { .. }
                            | View::TaskList { .. }
                            | View::TaskBucket { .. }
                            | View::Media { .. }
                    ) {
                        return Err(InvalidPresence);
                    }
                    Some(Navigator::read(input.byte()?)?)
                } else {
                    None
                };
                let viewport = if matches!(version, SURFACE_VERSION | TASK_CARET_VERSION) {
                    match input.byte()? {
                        0 => None,
                        1 => Some(SurfaceViewport::Tasks {
                            top: match input.byte()? {
                                0 => None,
                                1 => Some((input.id()?, input.id()?)),
                                _ => return Err(InvalidPresence),
                            },
                            offset: input.i32()?,
                        }),
                        2 => Some(SurfaceViewport::Media {
                            x: input.i32()?,
                            y: input.i32()?,
                            zoom: u32::from_be_bytes(
                                input.take(4)?.try_into().map_err(|_| InvalidPresence)?,
                            ),
                        }),
                        _ => return Err(InvalidPresence),
                    }
                } else {
                    None
                };
                if viewport.is_some_and(|viewport| !viewport.fits(view)) {
                    return Err(InvalidPresence);
                }
                let task_caret = if version == TASK_CARET_VERSION {
                    match input.byte()? {
                        0 => None,
                        1 => Some(TaskCaret::read(&mut input)?),
                        _ => return Err(InvalidPresence),
                    }
                } else {
                    None
                };
                if task_caret.as_ref().is_some_and(|edit| !edit.fits(view)) {
                    return Err(InvalidPresence);
                }
                let value = Self {
                    task_caret,
                    viewport,
                    selection,
                    view,
                    pointer,
                    following,
                    navigator,
                };
                if !input.0.is_empty() || value.is_first_rung() {
                    return Err(InvalidPresence);
                }
                Ok(value)
            }
            _ => Err(InvalidPresence),
        }
    }
}

fn nonzero(id: Uuid) -> Result<(), InvalidPresence> {
    if id.is_nil() {
        Err(InvalidPresence)
    } else {
        Ok(())
    }
}

struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], InvalidPresence> {
        let value = self.0.get(..len).ok_or(InvalidPresence)?;
        self.0 = &self.0[len..];
        Ok(value)
    }
    fn byte(&mut self) -> Result<u8, InvalidPresence> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, InvalidPresence> {
        Ok(u16::from_be_bytes(
            self.take(2)?.try_into().map_err(|_| InvalidPresence)?,
        ))
    }
    fn uuid(&mut self) -> Result<Uuid, InvalidPresence> {
        Uuid::from_slice(self.take(16)?).map_err(|_| InvalidPresence)
    }
    /// A non-nil id, as every id after the selection must be.
    fn id(&mut self) -> Result<Uuid, InvalidPresence> {
        let id = self.uuid()?;
        nonzero(id)?;
        Ok(id)
    }
    fn i32(&mut self) -> Result<i32, InvalidPresence> {
        Ok(i32::from_be_bytes(
            self.take(4)?.try_into().map_err(|_| InvalidPresence)?,
        ))
    }
    fn i16(&mut self) -> Result<i16, InvalidPresence> {
        Ok(i16::from_be_bytes(
            self.take(2)?.try_into().map_err(|_| InvalidPresence)?,
        ))
    }
    fn endpoint(&mut self) -> Result<TextEndpoint, InvalidPresence> {
        let node = self.uuid()?;
        let length = self.u16()? as usize;
        if length == 0 || length > MAX_CURSOR_BYTES {
            return Err(InvalidPresence);
        }
        TextEndpoint::new(node, self.take(length)?)
    }
}
