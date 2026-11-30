// SPDX-License-Identifier: MPL-2.0

//! Sole owner of `auth.db` access and schema.
//!
//! The database holds one thing: each shared workspace's signed governance —
//! its genesis, the binding references its facts are signed under, every
//! accepted signed fact, and the first result of each governance command —
//! plus each admission auth has decided whose Store commit it has not yet
//! seen, held apart from the facts until it has (schema 2).
//! Members, roles, names and invitation state are derived from those on load
//! by `koru_auth_core::governance` and are never stored here. Sessions,
//! device keys and document content never come near it.
//!
//! It is device-local, opened by the auth worker inside the gateway process
//! at `<root>/auth/auth.db`, and follows the convention every Koru database
//! follows ([`koru_sqlite`]): `PRAGMA user_version` is read before any other
//! pragma, a file stamped by a newer build is refused and left exactly as it
//! was, WAL with `synchronous = FULL`.
//!
//! [`Repository`] is the SQLite implementation of
//! [`koru_auth_core::repository::FactRepository`]. It stores exact canonical
//! bytes and verifies nothing about what they claim: see that port.

mod db;
mod repository;

pub use db::{AUTH_SCHEMA_VERSION, OpenError};
pub use koru_sqlite::MemoryName;
pub use repository::Repository;

pub const DATABASE_FILE: &str = "auth.db";
