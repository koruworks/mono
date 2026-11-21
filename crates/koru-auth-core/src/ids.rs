// SPDX-License-Identifier: MPL-2.0

//! Identity values shared by auth, Store and device adapters.
//! Existing permissive UUID readers and serialized forms are preserved.

use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

/// A Profile is an offline-created persona. Its optional account is not its id.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProfileId(Uuid);

impl ProfileId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }

    pub fn as_uuid(&self) -> Uuid {
        self.0
    }

    /// The form stored in SQLite, in Loro, in `.koru` bundles and in
    /// URLs. One spelling everywhere: a hyphenated lowercase UUID.
    pub fn to_storage(&self) -> String {
        self.0.to_string()
    }

    pub fn parse(s: &str) -> Option<Self> {
        Uuid::parse_str(s).ok().map(Self)
    }
}

impl Default for ProfileId {
    fn default() -> Self {
        Self::new()
    }
}

/// Prefixed and truncated — ids appear in test failures constantly, and
/// a full UUID drowns the message.
impl fmt::Debug for ProfileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.0.simple().to_string();
        write!(f, "{}:{}", "prof", &s[..8])
    }
}

impl fmt::Display for ProfileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl serde::Serialize for ProfileId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_storage())
    }
}

impl<'de> serde::Deserialize<'de> for ProfileId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(concat!("not a ", stringify!(ProfileId))))
    }
}

/// **Written by hand because the serde above is.** `#[derive(JsonSchema)]`
/// reads a type's *fields*; this one serializes as a string through an
/// impl of its own, so a derive would describe the `Uuid` inside rather
/// than the string that actually crosses.
///
/// Behind the `schema` feature — the impl lives with the nominal type, so it
/// does not need a Store or wire dependency.
#[cfg(feature = "schema")]
impl schemars::JsonSchema for ProfileId {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed(stringify!(ProfileId))
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "format": "uuid",
            "description": concat!(
                stringify!(ProfileId),
                " — a client-minted v4 UUID, hyphenated and lowercase. \
                 Immutable, and never derived from a name or a path."
            ),
        })
    }
}

/// The blake3 hash of a binding reference's canonical bytes
/// (`profile_units::binding`). In governance format 3 the reference itself
/// travels in the unit's reference map under this id, and each membership
/// pins one. Never a local trust revision, new participant identity, or a
/// claim that workspace custody proves Profile trust.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BindingEvidenceId(pub [u8; 32]);

#[cfg(test)]
mod tests;
