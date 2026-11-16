// SPDX-License-Identifier: MPL-2.0

//! Bounded complete-state presence payloads. Identity and authority belong to
//! the authenticated carrier, not these unsigned, transient locations.
use loro::cursor::Cursor;
use uuid::Uuid;
pub mod envelope;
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
    /// Also [`CANVAS_VERSION`] (W17): everything.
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
/// it. Only ever a document of that room's own workspace: a window looking
/// at anything else says [`View::Away`] and names nothing.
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
    /// same middle. Payload [`CANVAS_VERSION`] only.
    Canvas {
        center_x: i32,
        center_y: i32,
        zoom: u16,
    },
    /// Another document of this room's workspace.
    Elsewhere { document: Uuid },
    /// Somewhere that cannot be named in this room: another workspace, a
    /// private view, a settings page. It carries no name, id or title.
    Away,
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
    /// Over a page: `x` logical pixels right of the start of `node`'s text
    /// column and `y` below the top of its row. Only with [`View::Here`].
    Row { node: Uuid, x: i16, y: i16 },
    /// Over a canvas, at a canvas point in canvas units. Only with
    /// [`View::Canvas`].
    Canvas { x: i32, y: i32 },
}

impl Pointer {
    /// Whether it may stand beside `view`: a row pointer over a page, a
    /// canvas pointer over a canvas, no pointer anywhere else.
    pub fn fits(&self, view: View) -> bool {
        matches!(
            (self, view),
            (Self::Row { .. }, View::Here { .. }) | (Self::Canvas { .. }, View::Canvas { .. })
        )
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
/// - pointer `u8` 0/1, then `node:16 | x:i16 | y:i16`; only with view here;
/// - follow `u8` 0/1, then `profile:16 | window:16`.
///
/// Version 3 ([`CANVAS_VERSION`], W17) is `03 | selection | view | pointer
/// | follow`, the same frame with one view kind and one pointer kind of its
/// own, and only those:
///
/// - view `u8` 4, canvas: `center_x:i32 | center_y:i32 | zoom:u16`, zoom
///   non-zero;
/// - pointer `u8` 0, or 2 then `x:i32 | y:i32` (a canvas point).
///
/// Every id is non-nil. A version-2 payload with nothing past the selection
/// is not canonical (it must be version 1) and is refused; so is a version-3
/// payload without a canvas view (it must be version 2), a canvas view or
/// pointer under version 2, unknown kinds, flags and trailing bytes. At
/// most 1,137 bytes with a text selection and 4,192 with the largest block
/// selection; a version-3 payload is shorter than the version-2 one with
/// the same selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presence {
    pub selection: PresenceV1,
    pub view: View,
    pub pointer: Option<Pointer>,
    pub following: Option<FollowTarget>,
}

impl From<PresenceV1> for Presence {
    fn from(selection: PresenceV1) -> Self {
        Self {
            selection,
            view: View::Unstated,
            pointer: None,
            following: None,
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
        self.view == View::Unstated && self.pointer.is_none() && self.following.is_none()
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
    /// whom it follows are kept. Every other state is unchanged. What a
    /// Store sends a window or a peer that has not said it reads
    /// [`CANVAS_VERSION`].
    pub fn without_canvas(&self) -> Self {
        if !self.is_canvas() {
            return self.clone();
        }
        Self {
            selection: self.selection.clone(),
            view: View::Away,
            pointer: None,
            following: self.following,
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
        let version = if self.is_canvas() {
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
            version @ (VIEW_VERSION | CANVAS_VERSION) => {
                let canvas = version == CANVAS_VERSION;
                let selection = PresenceV1::read(&mut input)?;
                // Each version carries only its own view kinds: a canvas
                // only under 3, everything else only under 2.
                let view = match (canvas, input.byte()?) {
                    (false, 0) => View::Unstated,
                    (false, 1) => View::Here {
                        top: input.id()?,
                        offset: input.i32()?,
                    },
                    (false, 2) => View::Elsewhere {
                        document: input.id()?,
                    },
                    (false, 3) => View::Away,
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
                    _ => return Err(InvalidPresence),
                };
                let following = match input.byte()? {
                    0 => None,
                    1 => Some(FollowTarget {
                        profile: input.id()?,
                        window: input.id()?,
                    }),
                    _ => return Err(InvalidPresence),
                };
                let value = Self {
                    selection,
                    view,
                    pointer,
                    following,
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
