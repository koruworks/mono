// SPDX-License-Identifier: MPL-2.0

//! Correlation and projections for work that has not answered this window yet.

use koru_store_core::ids::{ProfileId, WorkspaceId};

/// Unique within one window controller; never reused after settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CommandId(pub(crate) u64);

pub(crate) enum Pending {
    /// An ordinary or embedded creation; its reply always gets an outcome.
    Create {
        request: koru_api_client::creation::Request,
        reply: std::sync::mpsc::Sender<koru_api_client::creation::Outcome>,
    },
    Pin {
        workspace: WorkspaceId,
        pinned: bool,
    },
    Order {
        owner: ProfileId,
        ids: Vec<WorkspaceId>,
    },
    Appearance,
    ReconcileListing(WorkspaceId),
    KeepProfile(ProfileId),
    EnsureLive {
        owner: ProfileId,
        attempt: u64,
        reply: std::sync::mpsc::Sender<
            koru_store_core::errors::Result<koru_api_client::EnsuredWorkspace>,
        >,
    },
    /// A Profile deletion batch being restored; the answer words the notice.
    RestoreProfile(ProfileId),
    /// A workspace being restored into a Profile; the answer words the
    /// notice, which names both.
    RestoreTo {
        workspace: WorkspaceId,
        to: ProfileId,
        name: String,
    },
}
