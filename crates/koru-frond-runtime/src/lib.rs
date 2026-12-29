// SPDX-License-Identifier: MPL-2.0

//! **What runs a Frond**: a folder of JavaScript that describes a native Koru
//! interface. This crate reads the folder, runs the script in a sandbox on a
//! thread of its own, and hands back a tree of what to show.
//!
//! It knows nothing about a window, a Store or how anything is drawn, because
//! the phones are to run the same Fronds. `rquickjs` is sealed in here: no
//! type of it crosses the public API, so the engine can be replaced without
//! touching the desktop.
//!
//! ```text
//! source ─→ manifest, scripts ─→ runtime (QuickJS) ─→ tree ─→ the window
//!                                   ↑ events, workspace copy ───────┘
//! ```

pub mod capabilities;
pub mod check;
pub mod error;
pub mod event;
pub mod host_data;
pub mod manifest;
pub mod mock_host;
pub mod runtime;
pub mod source;
pub mod tree;
pub mod worker;

#[cfg(test)]
mod contract_tests;

pub use capabilities::{Capability, Granted};
pub use error::{Code, FrondError, Place};
pub use event::{FrondEvent, HostCommand, OpenedBy};
pub use host_data::{DocumentKind, DocumentRow, FrondWorkspaceSnapshot, WorkspaceInfo};
pub use source::{Bundle, FrondSource, FsFrondSource, MemoryFrondSource};
pub use worker::{FromWorker, FrondSnapshot, FrondWorker, Scope, Stage};
