// SPDX-License-Identifier: MPL-2.0

//! What the host lets a Frond read: a copy, taken when something changed, and
//! never a handle on anything live.

use std::collections::HashSet;

use serde::Serialize;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WorkspaceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DocumentKind {
    Page,
    Folder,
}

/// One row of the workspace's listing, in the listing's own order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRow {
    pub id: String,
    pub parent_id: Option<String>,
    pub ordinal: u32,
    pub title: String,
    pub kind: DocumentKind,
}

/// The workspace as a Frond sees it, and the language it is read in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrondWorkspaceSnapshot {
    pub workspace: WorkspaceInfo,
    pub documents: Vec<DocumentRow>,
    /// Documents in the trash, so opening one can say so.
    pub trashed: HashSet<String>,
    /// The BCP 47 tag of Koru's language.
    pub locale: String,
    pub rtl: bool,
    /// Koru's own words, by token, already in that language.
    pub host_labels: Vec<(&'static str, String)>,
}
