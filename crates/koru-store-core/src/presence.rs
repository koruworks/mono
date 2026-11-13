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
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024;
pub const MAX_CURSOR_BYTES: usize = 512;
pub const MAX_BLOCKS: usize = 256;
pub const MAX_SESSIONS_PER_DOCUMENT: usize = 128;
pub const MAX_SOURCES_PER_CONNECTION: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidPresence;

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
        if input.byte()? != VERSION {
            return Err(InvalidPresence);
        }
        let value = match input.byte()? {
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
        };
        if !input.0.is_empty() {
            return Err(InvalidPresence);
        }
        Ok(value)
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
    fn endpoint(&mut self) -> Result<TextEndpoint, InvalidPresence> {
        let node = self.uuid()?;
        let length = self.u16()? as usize;
        if length == 0 || length > MAX_CURSOR_BYTES {
            return Err(InvalidPresence);
        }
        TextEndpoint::new(node, self.take(length)?)
    }
}
