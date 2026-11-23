// SPDX-License-Identifier: MPL-2.0

//! Identity values shared by auth, Store and device adapters.
//! Existing permissive UUID readers and serialized forms are preserved.

use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

/// Declares a newtype over `Uuid` with the usual conversions.
///
/// **The same expansion as Store's `id_type!`**, which keeps declaring the
/// Store-only ids. These ids are shared by governance facts, so their one
/// nominal definition lives here and Store re-exports it; the macro is copied
/// rather than exported because exporting it would make every Store id a
/// neutral contract. The readers stay permissive (`Uuid::parse_str`): the
/// strict v4 reader would be a compatibility change, not an extraction.
macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident, $prefix:literal) => {
        $(#[$doc])*
        #[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(Uuid);

        impl $name {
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

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        /// Prefixed and truncated — ids appear in test failures constantly, and
        /// a full UUID drowns the message.
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                let s = self.0.simple().to_string();
                write!(f, "{}:{}", $prefix, &s[..8])
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&self.to_storage())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                Self::parse(&s).ok_or_else(|| {
                    serde::de::Error::custom(concat!("not a ", stringify!($name)))
                })
            }
        }

        /// **Written by hand because the serde above is.** `#[derive(JsonSchema)]`
        /// reads a type's *fields*; this one serializes as a string through an
        /// impl of its own, so a derive would describe the `Uuid` inside rather
        /// than the string that actually crosses.
        ///
        /// Behind the `schema` feature — the impl lives with the nominal type, so
        /// it does not need a Store or wire dependency.
        #[cfg(feature = "schema")]
        impl schemars::JsonSchema for $name {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                std::borrow::Cow::Borrowed(stringify!($name))
            }

            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({
                    "type": "string",
                    "format": "uuid",
                    "description": concat!(
                        stringify!($name),
                        " — a client-minted v4 UUID, hyphenated and lowercase. \
                         Immutable, and never derived from a name or a path."
                    ),
                })
            }
        }
    };
}

id_type!(
    /// A Profile is an offline-created persona. Its optional account is not its id.
    ProfileId,
    "prof"
);
id_type!(
    /// A workspace: the unit of export, backup and (later) sharing.
    ///
    /// Globally unique and **immutable**. The same logical workspace may exist
    /// as separate physical replicas in several channels and on several
    /// machines; they share this id and never share a database file.
    WorkspaceId,
    "ws"
);
id_type!(
    /// One Loro document inside a workspace — including the manifest, which is
    /// a document like any other so that the persistence layer has one case
    /// rather than two.
    DocumentId,
    "doc"
);
id_type!(
    /// One immutable signed resource invitation instance, never device pairing.
    AdmissionInvitationId,
    "invitation"
);
id_type!(
    /// One explicitly authorized coordinator transfer, not a consumption slot.
    AdmissionTransferId,
    "admission-transfer"
);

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
